use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use harness_core::{
    HarnessError, MemoryCategory, MemoryEngine, MemoryRecord, NotesEngine, Tool, ToolPreview,
    ToolResult,
};

pub struct SaveMemoryTool {
    engine: Arc<dyn MemoryEngine>,
}

impl SaveMemoryTool {
    pub fn new(engine: Arc<dyn MemoryEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl Tool for SaveMemoryTool {
    fn name(&self) -> &str {
        "save_memory"
    }

    fn description(&self) -> &str {
        "Save a high-signal durable record into persistent memory with its rationale. Use structured fields (`object`, `why`, optional `instead_of`, `rule`). Rejects bare trivia like version numbers or project names with no rationale. Long-form docs, architectures, audits, and dossiers belong in `save_note`."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "subject": { "type": "string", "description": "Entity scope or subject (e.g. 'project.luna.stack', 'user.stack', 'user.preference')" },
                "predicate": { "type": "string", "description": "Specific attribute or decision key (e.g. 'web_embed', 'local_checks', 'voice')" },
                "object": { "type": "string", "description": "Substantive fact, stack choice, preference, or decision (also accepts content/value)" },
                "why": { "type": "string", "description": "Why this matters, was chosen, or should be followed" },
                "instead_of": { "type": "string", "description": "Optional rejected alternative or replaced approach" },
                "rule": { "type": "string", "description": "Optional rule stating when/how future sessions must apply this" },
                "name": { "type": "string", "description": "Optional friendly project/entity name" },
                "path": { "type": "string", "description": "Optional absolute project or file path" },
                "category": {
                    "type": "string",
                    "enum": ["user_profile", "code_pattern", "workflow_rule", "fact"],
                    "description": "Optional category (default: inferred from subject/predicate)"
                },
                "confidence": { "type": "number", "description": "Confidence score from 0.0 to 1.0 (default 1.0)" }
            },
            "required": ["subject", "object"]
        })
    }

    /// Writes a durable memory record: gated by the approval prompt when
    /// `agent.require_hitl_for_mutation` is on.
    fn is_mutating(&self) -> bool {
        true
    }

    /// The subject/predicate the call would record.
    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        Some(ToolPreview {
            target: Some(format!(
                "{}: {}",
                args.get("subject").and_then(|s| s.as_str()).unwrap_or("?"),
                args.get("predicate")
                    .and_then(|p| p.as_str())
                    .unwrap_or("profile")
            )),
            diff: None,
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let raw_subject = args
            .get("subject")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .trim();
        let raw_predicate = args
            .get("predicate")
            .and_then(|p| p.as_str())
            .map(str::trim)
            .unwrap_or_default();
        let (subject, predicate) = normalize_subject_predicate(raw_subject, raw_predicate);
        let raw_object = args
            .get("object")
            .or_else(|| args.get("content"))
            .or_else(|| args.get("value"))
            .and_then(|o| o.as_str())
            .unwrap_or_default()
            .trim();
        let why = args.get("why").and_then(|v| v.as_str());
        let instead_of = args.get("instead_of").and_then(|v| v.as_str());
        let rule = args.get("rule").and_then(|v| v.as_str());
        let object = compose_memory_object(raw_object, why, instead_of, rule);
        if object.is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "Missing required 'object' content.",
            ));
        }

        let name = args
            .get("name")
            .and_then(|n| n.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let path = args
            .get("path")
            .and_then(|p| p.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if is_bare_trivia_card(&subject, &predicate, &object, name.as_deref()) {
            return Ok(ToolResult::error(
                call_id,
                "Rejected bare trivia (e.g. version number or bare name with no rationale). Include `why` (rationale), `instead_of` (rejected option), or `rule` (when it applies), or skip saving facts trivially readable from repo files.",
            ));
        }

        let cat_opt = args.get("category").and_then(|c| c.as_str());
        let category = parse_memory_category(cat_opt, &subject, &predicate);
        let confidence = args
            .get("confidence")
            .and_then(|c| c.as_f64())
            .unwrap_or(1.0) as f32;

        let id = derive_memory_id(&subject, &predicate);
        let raw_content = format!("{} {} {}", subject, predicate, object);

        let record = MemoryRecord {
            id: id.clone(),
            subject: subject.clone(),
            predicate: predicate.clone(),
            object: object.clone(),
            name,
            path,
            raw_content,
            category,
            confidence,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            is_active: true,
            superseded_by: None,
        };

        self.engine.save(&record).await?;
        Ok(ToolResult::success(
            call_id,
            json!({
                "status": "saved",
                "memory_id": id,
                "subject": subject,
                "predicate": predicate,
                "object": object,
            })
            .to_string(),
        ))
    }
}

/// Compose a structured memory `object` string embedding `why`, `instead_of`, and `rule`
/// without duplicating clauses already present in `object`.
pub(crate) fn compose_memory_object(
    object: &str,
    why: Option<&str>,
    instead_of: Option<&str>,
    rule: Option<&str>,
) -> String {
    let base = object.trim();
    if base.is_empty() {
        return String::new();
    }
    let lower = base.to_ascii_lowercase();
    let mut extras: Vec<String> = Vec::new();
    if let Some(w) = why.map(str::trim).filter(|s| !s.is_empty()) {
        if !lower.contains("why:") {
            extras.push(format!("Why: {w}"));
        }
    }
    if let Some(alt) = instead_of.map(str::trim).filter(|s| !s.is_empty()) {
        if !lower.contains("instead of:") {
            extras.push(format!("Instead of: {alt}"));
        }
    }
    if let Some(r) = rule.map(str::trim).filter(|s| !s.is_empty()) {
        if !lower.contains("rule:") {
            extras.push(format!("Rule: {r}"));
        }
    }
    if extras.is_empty() {
        base.to_string()
    } else {
        format!("{base} — {}", extras.join(" | "))
    }
}

/// Reject obvious bare trivia (version-only strings, bare names matching `subject`/`name`)
/// unless paired with rationale (`why:`, `because`, `instead of:`, `rule:`).
pub(crate) fn is_bare_trivia_card(
    subject: &str,
    predicate: &str,
    object: &str,
    name: Option<&str>,
) -> bool {
    let obj = object.trim();
    if obj.is_empty() {
        return true;
    }
    let lower = obj.to_ascii_lowercase();
    let has_rationale = lower.contains("why:")
        || lower.contains("instead of:")
        || lower.contains("rule:")
        || lower.contains("because ")
        || lower.contains("avoid ")
        || lower.contains("never ")
        || lower.contains("always ");
    if has_rationale {
        return false;
    }

    let pred_l = predicate.trim().to_ascii_lowercase();
    // Reject bare version/name trivia unless rationale is included.
    if matches!(pred_l.as_str(), "version" | "app_version" | "pkg_version") && obj.len() <= 24 {
        return true;
    }
    let words: Vec<&str> = obj.split_whitespace().collect();
    if words.len() <= 2 {
        let looks_like_version = words.iter().all(|w| {
            let trimmed = w.trim_start_matches('v');
            trimmed
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '_')
                && trimmed.chars().any(|c| c.is_ascii_digit())
        });
        if looks_like_version {
            return true;
        }
        // Reject `"<name> <version>"` (e.g. "luna 0.1.9")
        if words.len() == 2 {
            let second = words[1].trim_start_matches('v');
            let second_is_ver = second
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
                && second.chars().any(|c| c.is_ascii_digit())
                && second.contains('.');
            if second_is_ver {
                return true;
            }
        }
    }

    // Reject bare self-repetition (object equals subject or display name).
    if lower == subject.trim().to_ascii_lowercase() {
        return true;
    }
    if let Some(n) = name {
        if !n.trim().is_empty() && lower == n.trim().to_ascii_lowercase() {
            return true;
        }
    }
    false
}

/// Normalizes `(subject, predicate)` pairs so models that emit `predicate = "="` with a dotted
/// subject (`subject = "user.preference.voice"`) or repeat the predicate at the end of the subject
/// produce clean `(subject, predicate)` keys and domain/topic placements.
fn normalize_subject_predicate(subject: &str, predicate: &str) -> (String, String) {
    let sub = subject.trim();
    let pred = predicate.trim();
    let pred_has_alnum = pred.chars().any(|c| c.is_alphanumeric());
    let pred_is_placeholder = !pred_has_alnum
        || matches!(
            pred.to_ascii_lowercase().as_str(),
            "=" | "==" | ":" | "-" | "is" | "equals"
        );

    if pred_is_placeholder {
        if let Some((prefix, suffix)) = sub.rsplit_once('.') {
            let prefix_trimmed = prefix.trim();
            let suffix_trimmed = suffix.trim();
            if !prefix_trimmed.is_empty()
                && !suffix_trimmed.is_empty()
                && suffix_trimmed.chars().any(|c| c.is_alphanumeric())
            {
                return (prefix_trimmed.to_string(), suffix_trimmed.to_string());
            }
        }
        return (sub.to_string(), "profile".to_string());
    }

    let suffix_dot = format!(".{}", pred);
    if sub.len() > suffix_dot.len()
        && sub
            .to_ascii_lowercase()
            .ends_with(&suffix_dot.to_ascii_lowercase())
    {
        let stripped = sub[..sub.len() - suffix_dot.len()].trim();
        if !stripped.is_empty() {
            return (stripped.to_string(), pred.to_string());
        }
    }

    (sub.to_string(), pred.to_string())
}

/// Maps category strings and common model aliases (such as `"preference"`, `"habit"`, `"workflow"`,
/// `"style"`) onto `MemoryCategory`, inferring `UserProfile` / `WorkflowRule` / `CodePattern` when
/// the category is omitted or left as `"fact"` on a user/preference/workflow subject.
fn parse_memory_category(cat_str: Option<&str>, subject: &str, predicate: &str) -> MemoryCategory {
    let norm_cat = cat_str.unwrap_or_default().trim().to_ascii_lowercase();
    match norm_cat.as_str() {
        "user_profile" | "user-profile" | "profile" | "preference" | "preferences"
        | "user_preference" | "user-preference" | "like" | "likes" | "dislike" | "dislikes"
        | "boundary" | "identity" => return MemoryCategory::UserProfile,
        "workflow_rule" | "workflow-rule" | "workflow" | "habit" | "habits" | "rule" | "rules"
        | "command" | "process" | "runbook" => return MemoryCategory::WorkflowRule,
        "code_pattern" | "code-pattern" | "pattern" | "patterns" | "convention" | "conventions"
        | "style" | "coding_style" | "architecture" => return MemoryCategory::CodePattern,
        "note_pointer" | "note-pointer" => return MemoryCategory::NotePointer,
        "transcript" => return MemoryCategory::Transcript,
        _ => {}
    }

    let sub_lower = subject.trim().to_ascii_lowercase();
    let pred_lower = predicate.trim().to_ascii_lowercase();
    if sub_lower.starts_with("user")
        || sub_lower.starts_with("preference")
        || sub_lower.contains(".preference")
    {
        MemoryCategory::UserProfile
    } else if sub_lower.starts_with("workflow")
        || sub_lower.contains(".workflow")
        || sub_lower.contains("habit")
        || matches!(
            pred_lower.as_str(),
            "workflow"
                | "habit"
                | "rule"
                | "build-command"
                | "build_command"
                | "test-command"
                | "test_command"
                | "run-command"
                | "run_command"
                | "runbook"
        )
    {
        MemoryCategory::WorkflowRule
    } else if sub_lower.contains("pattern")
        || sub_lower.contains("convention")
        || matches!(pred_lower.as_str(), "pattern" | "convention" | "style")
    {
        MemoryCategory::CodePattern
    } else {
        MemoryCategory::Fact
    }
}

fn derive_memory_id(subject: &str, predicate: &str) -> String {
    let s_sub = subject
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    let s_pred = predicate
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    if !s_sub.is_empty() && !s_pred.is_empty() {
        format!("{}.{}", s_sub, s_pred)
    } else if !s_sub.is_empty() {
        s_sub
    } else {
        format!("mem_{}", &uuid::Uuid::new_v4().to_string()[..8])
    }
}

pub struct UpdateMemoryTool {
    engine: Arc<dyn MemoryEngine>,
}

impl UpdateMemoryTool {
    pub fn new(engine: Arc<dyn MemoryEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl Tool for UpdateMemoryTool {
    fn name(&self) -> &str {
        "update_memory"
    }

    fn description(&self) -> &str {
        "Update or edit an existing memory record with high-signal structured context. Accepts memory_id (or topic/subject) and any fields to update (object, why, instead_of, rule, name, path). Omitted fields are preserved from the existing record. Creates the record if missing."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "memory_id": {
                    "type": "string",
                    "description": "ID or topic of memory record to update (e.g. 'user.stack', 'project.luna.stack')"
                },
                "object": {
                    "type": "string",
                    "description": "Updated fact, stack choice, preference, or decision"
                },
                "why": { "type": "string", "description": "Optional rationale / why this matters or was chosen" },
                "instead_of": { "type": "string", "description": "Optional rejected alternative" },
                "rule": { "type": "string", "description": "Optional rule stating when/how to apply this" },
                "name": {
                    "type": "string",
                    "description": "Optional updated display name"
                },
                "path": {
                    "type": "string",
                    "description": "Optional updated absolute project or file path"
                },
                "subject": {
                    "type": "string",
                    "description": "Optional entity topic (preserved from existing record if omitted)"
                },
                "predicate": {
                    "type": "string",
                    "description": "Optional property qualifier (preserved from existing record if omitted)"
                },
                "category": {
                    "type": "string",
                    "enum": ["user_profile", "code_pattern", "workflow_rule", "fact"],
                    "description": "Optional category (preserved from existing record if omitted)"
                }
            },
            "required": ["memory_id"]
        })
    }

    /// Supersedes an existing memory record: gated like `save_memory`.
    fn is_mutating(&self) -> bool {
        true
    }

    /// The id of the record the call would supersede.
    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        Some(ToolPreview {
            target: args
                .get("memory_id")
                .or_else(|| args.get("id"))
                .or_else(|| args.get("target"))
                .or_else(|| args.get("topic"))
                .or_else(|| args.get("subject"))
                .and_then(|i| i.as_str())
                .map(str::to_string),
            diff: None,
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let old_id = args
            .get("memory_id")
            .or_else(|| args.get("id"))
            .or_else(|| args.get("target"))
            .or_else(|| args.get("topic"))
            .or_else(|| args.get("subject"))
            .and_then(|id| id.as_str())
            .unwrap_or_default()
            .trim();

        if old_id.is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "Missing required parameter 'memory_id'",
            ));
        }

        let existing = self.engine.get_record(old_id).await?;

        let raw_subject = args
            .get("subject")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                existing
                    .as_ref()
                    .map(|r| r.subject.clone())
                    .unwrap_or_else(|| old_id.to_string())
            });

        let raw_predicate = args
            .get("predicate")
            .and_then(|p| p.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                existing
                    .as_ref()
                    .map(|r| r.predicate.clone())
                    .unwrap_or_else(|| "profile".to_string())
            });

        let (subject, predicate) = normalize_subject_predicate(&raw_subject, &raw_predicate);

        let raw_object = args
            .get("object")
            .or_else(|| args.get("content"))
            .or_else(|| args.get("value"))
            .or_else(|| args.get("text"))
            .or_else(|| args.get("description"))
            .and_then(|o| o.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                existing
                    .as_ref()
                    .map(|r| r.object.clone())
                    .unwrap_or_default()
            });
        let object = compose_memory_object(
            &raw_object,
            args.get("why").and_then(|v| v.as_str()),
            args.get("instead_of").and_then(|v| v.as_str()),
            args.get("rule").and_then(|v| v.as_str()),
        );

        let name = args
            .get("name")
            .and_then(|n| n.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| existing.as_ref().and_then(|r| r.name.clone()));

        let path = args
            .get("path")
            .and_then(|p| p.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| existing.as_ref().and_then(|r| r.path.clone()));

        let category = if let Some(cat_str) = args.get("category").and_then(|c| c.as_str()) {
            parse_memory_category(Some(cat_str), &subject, &predicate)
        } else if let Some(ref ex) = existing {
            ex.category
        } else {
            parse_memory_category(None, &subject, &predicate)
        };

        let new_id = if let Some(ref ex) = existing {
            if args.get("subject").is_none() && args.get("predicate").is_none() {
                ex.id.clone()
            } else {
                derive_memory_id(&subject, &predicate)
            }
        } else {
            derive_memory_id(&subject, &predicate)
        };

        let raw_content = format!("{} {} {}", subject, predicate, object);

        let record = MemoryRecord {
            id: new_id.clone(),
            subject,
            predicate,
            object,
            name,
            path,
            raw_content,
            category,
            confidence: 1.0,
            created_at: existing
                .as_ref()
                .map(|r| r.created_at)
                .unwrap_or_else(Utc::now),
            updated_at: Utc::now(),
            is_active: true,
            superseded_by: None,
        };

        if let Some(ref ex) = existing {
            self.engine.update(&ex.id, &record).await?;
        } else {
            // No existing record: create it (the tool promises creation when missing).
            if record.object.is_empty() {
                return Ok(ToolResult::error(
                    call_id,
                    "Cannot create a new memory without 'object' content (no existing record to preserve)",
                ));
            }
            self.engine.save(&record).await?;
        }

        Ok(ToolResult::success(
            call_id,
            json!({
                "status": "updated",
                "old_memory_id": old_id,
                "new_memory_id": new_id,
                "subject": record.subject,
                "object": record.object,
            })
            .to_string(),
        ))
    }
}

pub struct ForgetMemoryTool {
    engine: Arc<dyn MemoryEngine>,
}

impl ForgetMemoryTool {
    pub fn new(engine: Arc<dyn MemoryEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl Tool for ForgetMemoryTool {
    fn name(&self) -> &str {
        "forget_memory"
    }

    fn description(&self) -> &str {
        "Delete or deactivate memory records. Use when the user asks to delete, forget, or clear memory. Accepts 'all' (or '*') to delete all memories, a specific ID, a topic/subject, multiple IDs separated by commas or semicolons, or a wildcard ('user.*')."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "memory_id": {
                    "type": "string",
                    "description": "ID, topic/subject, comma-separated IDs, wildcard ('user.*'), or 'all' to delete all memories"
                }
            },
            "required": ["memory_id"]
        })
    }

    /// Deactivates an existing memory record: gated like `save_memory`.
    fn is_mutating(&self) -> bool {
        true
    }

    /// The id of the record the call would deactivate.
    async fn preview(&self, args: &serde_json::Value) -> Option<ToolPreview> {
        Some(ToolPreview {
            target: args
                .get("memory_id")
                .or_else(|| args.get("id"))
                .or_else(|| args.get("target"))
                .or_else(|| args.get("query"))
                .or_else(|| args.get("subject"))
                .and_then(|i| i.as_str())
                .map(str::to_string),
            diff: None,
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let raw_id = args
            .get("memory_id")
            .or_else(|| args.get("id"))
            .or_else(|| args.get("target"))
            .or_else(|| args.get("query"))
            .or_else(|| args.get("subject"))
            .and_then(|id| id.as_str())
            .unwrap_or_default()
            .trim();

        if raw_id.is_empty() {
            return Ok(ToolResult::error(
                call_id,
                "Missing memory identifier to forget. Pass memory_id, or 'all' to delete all memories.",
            ));
        }

        self.engine.forget(raw_id).await?;
        Ok(ToolResult::success(
            call_id,
            json!({
                "status": "forgotten",
                "target": raw_id,
            })
            .to_string(),
        ))
    }
}

pub struct MemorySearchTool {
    engine: Arc<dyn MemoryEngine>,
    /// When attached, one query also searches note bodies. A note's pointer card is often only
    /// its title, so without this a note is effectively write-only unless the model guesses
    /// `search_notes`; recall should not depend on that guess.
    notes: Option<Arc<dyn NotesEngine>>,
    notes_gate: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl MemorySearchTool {
    pub fn new(engine: Arc<dyn MemoryEngine>) -> Self {
        Self {
            engine,
            notes: None,
            notes_gate: None,
        }
    }

    pub fn with_notes(mut self, notes: Arc<dyn NotesEngine>) -> Self {
        self.notes = Some(notes);
        self
    }

    pub fn with_notes_gate(mut self, gate: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.notes_gate = Some(gate);
        self
    }
}

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str {
        "memory_search"
    }

    fn description(&self) -> &str {
        "Search persistent memory and stored notes before answering about people, projects, prior decisions, past work, preferences, or anything that may already be stored. Returns verbatim record text plus full matching notes. Quote it; never paraphrase stored facts. Do not use for pure greenfield coding with no memory relevance."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Short keywords or a question; not a pasted conversation or system prompt"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum records to return (default 5, max 20)"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(
        &self,
        call_id: &str,
        args: &serde_json::Value,
        _cancel_token: &CancellationToken,
    ) -> Result<ToolResult, HarnessError> {
        let query = args
            .get("query")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim();
        if query.is_empty() {
            return Ok(ToolResult::error(call_id, "Missing search query."));
        }
        let limit = args
            .get("limit")
            .and_then(|value| value.as_u64())
            .unwrap_or(5)
            .clamp(1, 20) as usize;
        let records = self.engine.retrieve(query, limit).await?;
        let results: Vec<serde_json::Value> = records
            .iter()
            .map(|record| {
                // Search results are model-context-bound: credential-shaped values are
                // redacted here (direct get-by-id stays verbatim for the owner).
                json!({
                    "id": record.id,
                    "category": record.category.to_string(),
                    "subject": record.subject,
                    "predicate": record.predicate,
                    "object": crate::saver::evidence::redact_secrets(&record.object),
                    "name": record.name,
                    "path": record.path,
                    "text": crate::saver::evidence::redact_secrets(&record.raw_content),
                    "confidence": record.confidence,
                    "updated_at": record.updated_at,
                })
            })
            .collect();

        // A note body is authoritative and verbatim; return the whole thing so one search can
        // answer "what is the build command?" without a second round trip.
        const MAX_SEARCH_NOTE_BODY_CHARS: usize = 8_000;
        let notes_allowed = self
            .notes_gate
            .as_ref()
            .map(|g| g.load(std::sync::atomic::Ordering::SeqCst))
            .unwrap_or(true);
        let notes = if notes_allowed {
            match &self.notes {
                Some(engine) => match engine.search_notes(query, limit).await {
                    Ok(notes) => notes,
                    Err(error) => {
                        tracing::warn!("memory_search could not search notes: {}", error);
                        Vec::new()
                    }
                },
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let note_results: Vec<serde_json::Value> = notes
            .iter()
            .filter(|note| note.parent_id.is_none())
            .map(|note| {
                let text = if note.content.chars().count() > MAX_SEARCH_NOTE_BODY_CHARS {
                    let truncated: String = note
                        .content
                        .chars()
                        .take(MAX_SEARCH_NOTE_BODY_CHARS)
                        .collect();
                    format!(
                        "{}\n\n...(truncated, use read_note with id '{}' for full body)",
                        truncated, note.id
                    )
                } else {
                    note.content.clone()
                };
                json!({
                    "id": note.id,
                    "title": note.title,
                    "summary_pointer": note.summary_pointer,
                    "tags": note.tags,
                    "text": text,
                    "updated_at": note.updated_at,
                })
            })
            .collect();

        Ok(ToolResult::success(
            call_id,
            json!({
                "query": query,
                "results": results,
                "notes": note_results,
                "count": results.len() + note_results.len(),
            })
            .to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteMemoryEngine;
    use harness_notes::FileNotesEngine;

    #[tokio::test]
    async fn save_memory_normalizes_equals_predicate_and_preference_category() {
        let memory = Arc::new(SqliteMemoryEngine::in_memory().expect("memory"));
        let tool = SaveMemoryTool::new(memory.clone());
        let output = tool
            .execute(
                "call-save-1",
                &json!({
                    "subject": "user.preference.stickman_images",
                    "predicate": "=",
                    "object": "manual via Firefox Gemini",
                    "category": "preference"
                }),
                &CancellationToken::new(),
            )
            .await
            .expect("saves memory");
        assert!(!output.is_error, "{}", output.content);
        let cards = memory
            .retrieve_cards("", 10)
            .await
            .expect("retrieves cards");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "user_preference.stickman_images");
        assert_eq!(cards[0].subject, "user.preference");
        assert_eq!(cards[0].predicate, "stickman_images");
        assert_eq!(cards[0].category, MemoryCategory::UserProfile);
    }

    #[tokio::test]
    async fn memory_search_returns_matching_note_bodies_when_notes_are_attached() {
        let memory = Arc::new(SqliteMemoryEngine::in_memory().expect("memory"));
        let notes = Arc::new(FileNotesEngine::in_memory().expect("notes"));
        let note = notes
            .save_note(
                "pure-gpt repository brief",
                "Build with `cargo build --release`.\n\nRun the suite with `cargo test --all`.",
                &["pure-gpt".to_string()],
            )
            .await
            .expect("saves the note");
        memory
            .add_note_pointer(&note.id, "pure-gpt repository brief")
            .await
            .expect("saves the pointer");

        let tool = MemorySearchTool::new(memory).with_notes(notes);
        let output = tool
            .execute(
                "call-1",
                &json!({"query": "build command"}),
                &CancellationToken::new(),
            )
            .await
            .expect("searches");

        assert!(!output.is_error, "{}", output.content);
        let body: serde_json::Value = serde_json::from_str(&output.content).expect("json");
        let notes = body["notes"].as_array().expect("notes array");
        assert_eq!(notes.len(), 1, "{body}");
        assert_eq!(notes[0]["id"], note.id);
        assert!(
            notes[0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("cargo test --all"),
            "the full verbatim note body must come back, not just a pointer: {body}"
        );
        // The pointer card's own text is only the note title, which does not match
        // "build command"; search no longer fills results with recent records, so
        // the count is the note alone (its body is what answers the query).
        assert_eq!(
            body["count"], 1,
            "note only, no filler pointer card: {body}"
        );
    }

    #[tokio::test]
    async fn memory_search_without_notes_does_not_silently_claim_note_results() {
        let memory = Arc::new(SqliteMemoryEngine::in_memory().expect("memory"));
        let tool = MemorySearchTool::new(memory);
        let output = tool
            .execute(
                "call-1",
                &json!({"query": "anything"}),
                &CancellationToken::new(),
            )
            .await
            .expect("searches");
        let body: serde_json::Value = serde_json::from_str(&output.content).expect("json");
        assert!(body["notes"].as_array().expect("notes array").is_empty());
    }
}

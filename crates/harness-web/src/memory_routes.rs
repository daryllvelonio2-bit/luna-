//! Markdown memory-store REST endpoints (`luna memory …` parity).
//!
//! The store itself lives in `harness-memory`; these handlers are the thinnest
//! HTTP rendering of the CLI handlers in `harness-cli/src/commands/memory.rs`
//! (same field names in JSON, same defaults). Opening the store ensures its
//! layout exists, exactly as every CLI invocation does.
//!
//! Deliberately desktop-only (no route here): `mine`, `export`, `migrate`
//! (server-filesystem paths as input), `daemon start/stop/jobs/wait`, `mcp`,
//! `serve`, `hook run`, and `events wait` (blocking poll; mobile receives
//! events over the WebSocket instead). See `docs/mobile-parity.md`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;

use harness_memory::store::{MemoryStore, Record, SearchFilter};
use harness_memory::{render_shared_brain_rules, run_instructions, store_config};

use crate::state::WebState;

pub fn memory_router() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/memory/init", post(init_store))
        .route("/api/memory/status", get(get_status))
        .route("/api/memory/domains", get(get_domains))
        .route("/api/memory/audit", get(get_audit))
        .route("/api/memory/context", get(get_context))
        .route("/api/memory/search", get(search_records))
        .route("/api/memory/records/{record_id}", get(get_record))
        .route("/api/memory/forget", post(forget_record))
        .route("/api/memory/reindex", post(reindex_store))
        .route("/api/memory/instructions", get(get_instructions))
        .route("/api/memory/rules", get(get_rules))
        .route("/api/memory/kg", get(kg_query).post(kg_add))
        .route("/api/memory/kg/invalidate", post(kg_invalidate))
        .route("/api/memory/kg/supersede", post(kg_supersede))
        .route("/api/memory/kg/timeline", get(kg_timeline))
        .route("/api/memory/kg/stats", get(kg_stats))
        .route("/api/memory/links", get(list_links))
        .route("/api/memory/links/prune", post(prune_links))
        .route("/api/memory/crosslinks", get(list_crosslinks))
        .route("/api/memory/crosslinks/propose", post(propose_crosslinks))
        .route("/api/memory/crosslinks/apply", post(apply_crosslinks))
        .route("/api/memory/crosslinks/prune", post(prune_crosslinks))
        .route("/api/memory/traverse", get(traverse_graph))
        .route("/api/memory/bridges", get(find_bridges))
        .route("/api/memory/journal", get(read_journal).post(write_journal))
        .route("/api/memory/events", get(list_events).post(append_event))
        .route("/api/memory/events/ack", post(ack_event))
        .route("/api/memory/artifacts", post(put_artifact))
        .route("/api/memory/artifacts/{artifact_id}", get(get_artifact))
}

type ApiResult<T> = Result<T, (StatusCode, String)>;

fn err500<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn open_store(state: &WebState) -> ApiResult<MemoryStore> {
    let cfg = state.config.read().await.clone();
    MemoryStore::open(store_config(&cfg)).map_err(err500)
}

fn parse_time(text: &str) -> ApiResult<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&chrono::Utc))
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid timestamp '{text}': {e}"),
            )
        })
}

fn record_json(record: &Record) -> serde_json::Value {
    // Mirrors `luna memory show --json`.
    serde_json::json!({
        "id": record.id,
        "domain": record.domain,
        "topic": record.topic,
        "subject": record.subject,
        "predicate": record.predicate,
        "object": record.object,
        "category": record.category.to_string(),
        "confidence": record.confidence,
        "is_active": record.is_active,
        "superseded_by": record.superseded_by,
        "source_file": record.source_file,
        "line_start": record.line_start,
        "line_end": record.line_end,
        "created_at": record.created_at.to_rfc3339(),
        "updated_at": record.updated_at.to_rfc3339(),
        "body": record.body,
    })
}

// ---------------------------------------------------------------------------
// Store lifecycle / status
// ---------------------------------------------------------------------------

async fn init_store(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    Ok(Json(serde_json::json!({ "root": store.root() })))
}

async fn get_status(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let status = store.status().map_err(err500)?;
    // Mirrors `luna memory status --json`.
    let domains: serde_json::Value = status
        .by_domain
        .iter()
        .map(|(domain, topics)| {
            (
                domain.clone(),
                serde_json::Value::Object(
                    topics
                        .iter()
                        .map(|(topic, count)| (topic.clone(), serde_json::json!(count)))
                        .collect(),
                ),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    Ok(Json(serde_json::json!({
        "root": status.root,
        "embedder": status.embedder,
        "records": status.records,
        "domains": domains,
    })))
}

async fn get_domains(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let status = store.status().map_err(err500)?;
    let domains: Vec<serde_json::Value> = status
        .by_domain
        .iter()
        .map(|(domain, topics)| {
            serde_json::json!({
                "domain": domain,
                "topics": topics
                    .iter()
                    .map(|(topic, count)| serde_json::json!({ "topic": topic, "count": count }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "root": status.root,
        "domains": domains,
    })))
}

async fn get_audit(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let report = store.audit().map_err(err500)?;
    // Mirrors `luna memory audit --json`.
    Ok(Json(serde_json::json!({
        "records": report.records,
        "inactive": report.inactive,
        "invalid": report.invalid,
        "unreadable": report.unreadable,
        "empty_bodies": report.empty_bodies,
        "dangling_supersessions": report.dangling_supersessions,
        "duplicate_active": report.duplicate_active,
    })))
}

#[derive(Deserialize)]
struct ContextQuery {
    limit: Option<usize>,
}

async fn get_context(
    State(state): State<Arc<WebState>>,
    Query(query): Query<ContextQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let text = store
        .context_block(query.limit.unwrap_or(12))
        .map_err(err500)?;
    Ok(Json(serde_json::json!({ "text": text })))
}

async fn reindex_store(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let count = store.reindex().map_err(err500)?;
    Ok(Json(serde_json::json!({ "records": count })))
}

// ---------------------------------------------------------------------------
// Records: search / show / forget
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct MemorySearchQuery {
    q: Option<String>,
    domain: Option<String>,
    topic: Option<String>,
    limit: Option<usize>,
    since: Option<String>,
    before: Option<String>,
}

async fn search_records(
    State(state): State<Arc<WebState>>,
    Query(query): Query<MemorySearchQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let q = query.q.unwrap_or_default();
    let since = query.since.as_deref().map(parse_time).transpose()?;
    let before = query.before.as_deref().map(parse_time).transpose()?;
    let filter = SearchFilter {
        domain: query.domain,
        topic: query.topic,
        since,
        before,
        exclude_category: None,
    };
    let limit = query.limit.unwrap_or(8).clamp(1, 200);
    let results = store.search(&q, &filter, limit).map_err(err500)?;
    // Mirrors `luna memory search --json` (`query` is the CLI positional).
    let values: Vec<serde_json::Value> = results
        .iter()
        .map(|result| {
            serde_json::json!({
                "id": result.record.id,
                "domain": result.record.domain,
                "topic": result.record.topic,
                "subject": result.record.subject,
                "predicate": result.record.predicate,
                "object": result.record.object,
                "source_file": result.record.source_file,
                "line_start": result.record.line_start,
                "line_end": result.record.line_end,
                "score": result.score,
                "vector_score": result.vector,
                "bm25_score": result.lexical,
                "index_boost": result.index_boost,
                "matched_via": result.matched_via,
                "index_preview": result.index_preview,
                "excerpt": result.excerpt,
                "path": result.path,
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "query": q,
        "results": values,
        "truncated": false,
    })))
}

async fn get_record(
    State(state): State<Arc<WebState>>,
    Path(record_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let record = store
        .get_record(&record_id)
        .map_err(err500)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("no record matching '{record_id}'"),
            )
        })?;
    Ok(Json(record_json(&record)))
}

#[derive(Deserialize)]
struct ForgetReq {
    id: String,
}

async fn forget_record(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<ForgetReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    if payload.id.eq_ignore_ascii_case("all") {
        let count = store.delete_all_records().map_err(err500)?;
        return Ok(Json(serde_json::json!({ "deleted": count })));
    }
    if store.delete_record(&payload.id).map_err(err500)? {
        Ok(Json(serde_json::json!({ "deleted": 1, "id": payload.id })))
    } else {
        Err((
            StatusCode::NOT_FOUND,
            format!("no record matching '{}'", payload.id),
        ))
    }
}

// ---------------------------------------------------------------------------
// Skill instructions / shared-brain rules (`luna memory instructions|rules`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct InstructionsQuery {
    name: Option<String>,
}

async fn get_instructions(
    Query(query): Query<InstructionsQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let text = run_instructions(query.name.as_deref().unwrap_or("help")).map_err(err500)?;
    Ok(Json(serde_json::json!({ "text": text })))
}

#[derive(Deserialize)]
struct RulesQuery {
    host: Option<String>,
    harness: Option<String>,
    project: Option<String>,
    mcp: Option<String>,
}

async fn get_rules(Query(query): Query<RulesQuery>) -> ApiResult<Json<serde_json::Value>> {
    let text = render_shared_brain_rules(
        query.host.as_deref().unwrap_or("local"),
        query.harness.as_deref().unwrap_or("claude-code"),
        query.project.as_deref().unwrap_or("luna"),
        query.mcp.as_deref().unwrap_or("full"),
    )
    .map_err(err500)?;
    Ok(Json(serde_json::json!({ "text": text })))
}

// ---------------------------------------------------------------------------
// Knowledge graph triples (`luna memory kg …`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct KgQueryParams {
    entity: String,
    as_of: Option<String>,
    direction: Option<String>,
}

async fn kg_query(
    State(state): State<Arc<WebState>>,
    Query(query): Query<KgQueryParams>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let direction = query.direction.as_deref().unwrap_or("both");
    let res = store
        .kg_query(&query.entity, query.as_of.as_deref(), Some(direction))
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&res).map_err(err500)?))
}

#[derive(Deserialize)]
struct KgAddReq {
    subject: String,
    predicate: String,
    object: String,
    valid_from: Option<String>,
    valid_to: Option<String>,
    confidence: Option<f32>,
    source_record: Option<String>,
    source_file: Option<String>,
}

async fn kg_add(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<KgAddReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let triple_id = store
        .kg_add_triple(
            &payload.subject,
            &payload.predicate,
            &payload.object,
            payload.valid_from.as_deref(),
            payload.valid_to.as_deref(),
            payload.confidence,
            payload.source_record.as_deref(),
            payload.source_file.as_deref(),
            None,
            None,
        )
        .map_err(err500)?;
    Ok(Json(serde_json::json!({ "triple_id": triple_id })))
}

#[derive(Deserialize)]
struct KgInvalidateReq {
    subject: String,
    predicate: String,
    object: String,
    ended: Option<String>,
}

async fn kg_invalidate(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<KgInvalidateReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let count = store
        .kg_invalidate(
            &payload.subject,
            &payload.predicate,
            &payload.object,
            payload.ended.as_deref(),
        )
        .map_err(err500)?;
    Ok(Json(serde_json::json!({ "invalidated": count })))
}

#[derive(Deserialize)]
struct KgSupersedeReq {
    subject: String,
    predicate: String,
    old_object: String,
    new_object: String,
    at: Option<String>,
    confidence: Option<f32>,
}

async fn kg_supersede(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<KgSupersedeReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let triple_id = store
        .kg_supersede(
            &payload.subject,
            &payload.predicate,
            &payload.old_object,
            &payload.new_object,
            payload.at.as_deref(),
            payload.confidence,
            None,
            None,
            None,
            None,
        )
        .map_err(err500)?;
    Ok(Json(serde_json::json!({ "triple_id": triple_id })))
}

#[derive(Deserialize)]
struct KgTimelineQuery {
    entity: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn kg_timeline(
    State(state): State<Arc<WebState>>,
    Query(query): Query<KgTimelineQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let facts = store
        .kg_timeline(
            query.entity.as_deref(),
            query.limit.unwrap_or(100),
            query.offset.unwrap_or(0),
        )
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&facts).map_err(err500)?))
}

async fn kg_stats(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let stats = store.kg_stats().map_err(err500)?;
    Ok(Json(serde_json::to_value(&stats).map_err(err500)?))
}

// ---------------------------------------------------------------------------
// Links / crosslinks / traverse / bridges
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LinksQuery {
    domain: Option<String>,
    // No `min_count`: like the CLI `links` list, it only applies to pruning.
}

async fn list_links(
    State(state): State<Arc<WebState>>,
    Query(query): Query<LinksQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    // Mirrors the CLI: a domain computes its links; no domain lists stored ones.
    let links = match query.domain.as_deref() {
        Some(domain) => store.compute_links(domain),
        None => store.list_links(None),
    }
    .map_err(err500)?;
    Ok(Json(serde_json::to_value(&links).map_err(err500)?))
}

#[derive(Deserialize)]
struct PruneLinksReq {
    domain: Option<String>,
    min_count: Option<usize>,
}

async fn prune_links(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<PruneLinksReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let pruned = store
        .prune_links(payload.domain.as_deref(), payload.min_count.unwrap_or(2))
        .map_err(err500)?;
    Ok(Json(serde_json::json!({ "pruned": pruned })))
}

async fn list_crosslinks(State(state): State<Arc<WebState>>) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let links = store.list_crosslinks().map_err(err500)?;
    Ok(Json(serde_json::to_value(&links).map_err(err500)?))
}

#[derive(Deserialize)]
struct ProposeCrosslinksReq {
    max: Option<usize>,
}

async fn propose_crosslinks(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<ProposeCrosslinksReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let proposals = store
        .crosslinks_propose(payload.max.unwrap_or(60))
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&proposals).map_err(err500)?))
}

async fn apply_crosslinks(
    State(state): State<Arc<WebState>>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let applied = store.crosslinks_apply().map_err(err500)?;
    Ok(Json(serde_json::json!({ "applied": applied })))
}

async fn prune_crosslinks(
    State(state): State<Arc<WebState>>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let pruned = store.crosslinks_prune().map_err(err500)?;
    Ok(Json(serde_json::json!({ "pruned": pruned })))
}

#[derive(Deserialize)]
struct TraverseQuery {
    start: Option<String>,
    max_hops: Option<usize>,
}

async fn traverse_graph(
    State(state): State<Arc<WebState>>,
    Query(query): Query<TraverseQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let start = query
        .start
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "start is required".to_string()))?;
    let store = open_store(&state).await?;
    let steps = store
        .traverse(&start, query.max_hops.unwrap_or(2))
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&steps).map_err(err500)?))
}

#[derive(Deserialize)]
struct BridgesQuery {
    domain_a: Option<String>,
    domain_b: Option<String>,
}

async fn find_bridges(
    State(state): State<Arc<WebState>>,
    Query(query): Query<BridgesQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let bridges = store
        .find_cross_links(query.domain_a.as_deref(), query.domain_b.as_deref())
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&bridges).map_err(err500)?))
}

// ---------------------------------------------------------------------------
// Journal / coordination events / byte artifacts
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct JournalReadQuery {
    agent: Option<String>,
    date: Option<String>,
    limit: Option<usize>,
}

async fn read_journal(
    State(state): State<Arc<WebState>>,
    Query(query): Query<JournalReadQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let entries = store
        .journal_read(
            query.agent.as_deref().unwrap_or("luna"),
            query.date.as_deref(),
            Some(query.limit.unwrap_or(10)),
        )
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&entries).map_err(err500)?))
}

#[derive(Deserialize)]
struct JournalWriteReq {
    content: String,
    agent: Option<String>,
}

async fn write_journal(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<JournalWriteReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let entry = store
        .journal_write(
            payload.agent.as_deref().unwrap_or("luna"),
            &payload.content,
            None,
        )
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&entry).map_err(err500)?))
}

#[derive(Deserialize)]
struct EventsQuery {
    stream: Option<String>,
    since: Option<String>,
    unacked_by: Option<String>,
    limit: Option<usize>,
}

async fn list_events(
    State(state): State<Arc<WebState>>,
    Query(query): Query<EventsQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let since = query.since.as_deref().map(parse_time).transpose()?;
    let events = store
        .event_list(
            query.stream.as_deref().unwrap_or("main"),
            since,
            Some(query.limit.unwrap_or(50)),
            query.unacked_by.as_deref(),
        )
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&events).map_err(err500)?))
}

#[derive(Deserialize)]
struct AppendEventReq {
    body: String,
    #[serde(default = "default_stream")]
    stream: String,
    #[serde(rename = "type", default = "default_event_type")]
    event_type: String,
    from: String,
    to: Option<String>,
    correlation_id: Option<String>,
    corr: Option<String>,
    status: Option<String>,
}

fn default_stream() -> String {
    "main".to_string()
}

fn default_event_type() -> String {
    "delegation".to_string()
}

async fn append_event(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<AppendEventReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let correlation_id = payload
        .correlation_id
        .as_deref()
        .or(payload.corr.as_deref());
    let event = store
        .event_append(
            &payload.stream,
            &payload.event_type,
            &payload.from,
            payload.to.as_deref(),
            &payload.body,
            correlation_id,
            payload.status.as_deref(),
        )
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(&event).map_err(err500)?))
}

#[derive(Deserialize)]
struct AckEventReq {
    event_id: String,
    agent: String,
    #[serde(default = "default_stream")]
    stream: String,
}

async fn ack_event(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<AckEventReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    store
        .event_ack(&payload.stream, &payload.agent, &payload.event_id)
        .map_err(err500)?;
    Ok(Json(serde_json::json!({
        "event_id": payload.event_id,
        "agent": payload.agent,
        "stream": payload.stream,
        "acknowledged": true,
    })))
}

// ---------------------------------------------------------------------------
// Byte artifacts (`luna memory artifact put|get`). The CLI moves files on the
// server filesystem; over HTTP the payload travels base64 instead.
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PutArtifactReq {
    content_base64: String,
    id: Option<String>,
    extra: Option<HashMap<String, String>>,
}

async fn put_artifact(
    State(state): State<Arc<WebState>>,
    Json(payload): Json<PutArtifactReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.content_base64.as_bytes())
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid content_base64: {e}"),
            )
        })?;
    let store = open_store(&state).await?;
    let artifact_id = store
        .artifact_put(
            payload.id.as_deref(),
            &bytes,
            payload.extra.unwrap_or_default(),
        )
        .map_err(err500)?;
    Ok(Json(serde_json::json!({
        "id": artifact_id,
        "size_bytes": bytes.len(),
    })))
}

async fn get_artifact(
    State(state): State<Arc<WebState>>,
    Path(artifact_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let store = open_store(&state).await?;
    let (bytes, meta) = store
        .artifact_get(&artifact_id)
        .map_err(err500)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("artifact not found: {artifact_id}"),
            )
        })?;
    Ok(Json(serde_json::json!({
        "id": meta.id,
        "content_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        "size_bytes": meta.size_bytes,
        "created_at": meta.created_at.to_rfc3339(),
        "extra": meta.extra,
    })))
}

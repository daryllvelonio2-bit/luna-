//! Priority instructions: user-defined rules persisted next to the profile/config dir.
//!
//! The same active list feeds three consumers: the main agent's system prompt (as top-priority
//! instructions), the `auto` approval decider (which judges mutating calls against them), and the
//! `/instructions` editors in every UI. Storage lives in core so the TUI, the classic REPL, and
//! the web runtime all read/write one file through one path rule.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::HarnessError;

/// One user-defined priority instruction. `active` is the single switch: inactive entries are
/// neither shown to the agent nor enforced by the approval decider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PriorityInstruction {
    pub id: String,
    pub body: String,
    pub active: bool,
}

pub fn next_instruction_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("inst_{nanos:x}")
}

/// `instructions.json` sits beside the profiles dir's parent (the Luna home dir), so it survives
/// profile switches and stays where `luna instructions`-adjacent tooling already looks.
pub fn instructions_path(config: &Config) -> PathBuf {
    let base = config
        .paths
        .profiles_dir
        .parent()
        .unwrap_or(&config.paths.profiles_dir);
    base.join("instructions.json")
}

pub fn load_instructions(config: &Config) -> Vec<PriorityInstruction> {
    let path = instructions_path(config);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_instructions(
    config: &Config,
    items: &[PriorityInstruction],
) -> Result<(), HarnessError> {
    let path = instructions_path(config);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(items)
        .map_err(|e| HarnessError::ConfigurationError(format!("serialize instructions: {e}")))?;
    crate::fsutil::write_private(&path, json.as_bytes())?;
    Ok(())
}

/// Bodies of the active, non-blank instructions, in file order.
pub fn active_instruction_bodies(config: &Config) -> Vec<String> {
    active_bodies(&load_instructions(config))
}

pub fn active_bodies(items: &[PriorityInstruction]) -> Vec<String> {
    items
        .iter()
        .filter(|item| item.active && !item.body.trim().is_empty())
        .map(|item| item.body.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_round_trip_and_filter_active() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.profiles_dir = dir.path().join("profiles");

        let items = vec![
            PriorityInstruction {
                id: "1".to_string(),
                body: "Always reply in bullet points.".to_string(),
                active: true,
            },
            PriorityInstruction {
                id: "2".to_string(),
                body: "Inactive rule".to_string(),
                active: false,
            },
            PriorityInstruction {
                id: "3".to_string(),
                body: "   ".to_string(),
                active: true,
            },
        ];
        save_instructions(&config, &items).unwrap();

        let loaded = load_instructions(&config);
        assert_eq!(loaded, items);
        assert_eq!(
            active_instruction_bodies(&config),
            vec!["Always reply in bullet points.".to_string()]
        );
    }
}

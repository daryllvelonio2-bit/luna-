//! Session-scoped command bans.
//!
//! A ban pattern is a literal command fragment: any shell command whose text contains the
//! pattern is refused before spawning, and a matching command already in flight is cancelled.
//! Both checks live here so the registry, the terminal tool, and the host share one list.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct BanState {
    patterns: Vec<String>,
    active: HashMap<u64, ActiveBan>,
}

struct ActiveBan {
    command: String,
    token: CancellationToken,
}

/// Shared ban list plus cancellation tokens for matching calls currently running.
#[derive(Clone, Default)]
pub struct CommandBans {
    state: Arc<Mutex<BanState>>,
    next_id: Arc<AtomicU64>,
    /// Queues to notify when a ban lands, so detached/background jobs (whose
    /// per-call guard already dropped) are killed too. Weak refs: a queue
    /// outliving its session must not keep bans alive.
    queues: Arc<Mutex<Vec<std::sync::Weak<crate::tasks::BackgroundTaskQueue>>>>,
}

impl CommandBans {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a literal command fragment to the ban list. Returns `true` when it was new.
    pub fn ban(&self, pattern: &str) -> bool {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return false;
        }
        let to_cancel: Vec<CancellationToken> = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.patterns.iter().any(|p| p == pattern) {
                return false;
            }
            state.patterns.push(pattern.to_string());
            state
                .active
                .values()
                .filter(|active| command_matches(&active.command, pattern))
                .map(|active| active.token.clone())
                .collect()
        };
        for token in to_cancel {
            token.cancel();
        }
        // Detached/background jobs outlive their per-call guard; kill any
        // still running on a registered queue.
        let queues: Vec<Arc<crate::tasks::BackgroundTaskQueue>> = {
            let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
            queues.retain(|weak| weak.upgrade().is_some());
            queues
                .iter()
                .filter_map(|weak| weak.upgrade())
                .collect()
        };
        for queue in &queues {
            queue.kill_matching(pattern);
        }
        true
    }

    /// Register a background queue so future bans kill its matching running
    /// jobs. Weak: the queue drops out when its host drops it.
    pub fn register_queue(&self, queue: &Arc<crate::tasks::BackgroundTaskQueue>) {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues.push(Arc::downgrade(queue));
    }

    /// Remove an exact pattern from the ban list. Returns `true` when it was present.
    pub fn unban(&self, pattern: &str) -> bool {
        let pattern = pattern.trim();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let before = state.patterns.len();
        state.patterns.retain(|p| p != pattern);
        state.patterns.len() != before
    }

    pub fn patterns(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .patterns
            .clone()
    }

    /// The first ban pattern contained in `command`, if any.
    pub fn matching(&self, command: &str) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .patterns
            .iter()
            .find(|pattern| command_matches(command, pattern))
            .cloned()
    }

    /// Register a running call so a later ban can cancel it. The returned guard unregisters it
    /// on drop.
    pub fn register_active(&self, command: &str) -> ActiveBanGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let token = CancellationToken::new();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .insert(
                id,
                ActiveBan {
                    command: command.to_string(),
                    token: token.clone(),
                },
            );
        ActiveBanGuard {
            bans: self.clone(),
            id,
            token,
        }
    }

    fn unregister(&self, id: u64) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .remove(&id);
    }
}

/// Keeps a call registered as active until it finishes; exposes the token a ban flips.
pub struct ActiveBanGuard {
    bans: CommandBans,
    id: u64,
    token: CancellationToken,
}

impl ActiveBanGuard {
    pub fn token(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for ActiveBanGuard {
    fn drop(&mut self) {
        self.bans.unregister(self.id);
    }
}

fn command_matches(command: &str, pattern: &str) -> bool {
    let command = command.trim();
    let pattern = pattern.trim();
    !pattern.is_empty() && command.contains(pattern)
}

/// Agent-facing refusal used by both the registry gate and the terminal tool.
pub fn banned_result(call_id: &str, command: &str, pattern: &str) -> crate::types::ToolResult {
    crate::types::ToolResult::error(
        call_id,
        format!(
            "Command blocked: the user banned commands matching `{pattern}` for this session. \
             Refused command: `{}`. Do not retry it or work around the ban; explain what you \
             need and ask the user or take a different approach.",
            command.trim()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ban_matches_literal_substrings_and_reports_first() {
        let bans = CommandBans::new();
        assert!(bans.ban("cargo publish"));
        assert!(!bans.ban("cargo publish"));
        assert_eq!(
            bans.matching("cd repo && cargo publish --dry-run"),
            Some("cargo publish".to_string())
        );
        assert_eq!(bans.matching("cargo test"), None);
    }

    #[test]
    fn banning_cancels_matching_active_calls_only() {
        let bans = CommandBans::new();
        let matching = bans.register_active("npm install");
        let other = bans.register_active("cargo test");
        bans.ban("npm");
        assert!(matching.token().is_cancelled());
        assert!(!other.token().is_cancelled());
    }

    #[test]
    fn unban_removes_exact_pattern() {
        let bans = CommandBans::new();
        bans.ban("rm -rf");
        assert!(bans.unban("rm -rf"));
        assert!(!bans.unban("rm -rf"));
        assert_eq!(bans.matching("rm -rf /"), None);
    }
}

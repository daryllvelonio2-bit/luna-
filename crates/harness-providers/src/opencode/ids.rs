use rand::Rng;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

const BASE62_CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ID_CEILING: u64 = 1 << 48;

static CACHED_SESSION_ID: RwLock<Option<String>> = RwLock::new(None);

/// Per-Luna-session Zen session ids, minted lazily per key and stable for that session.
static SESSION_IDS: RwLock<Option<HashMap<String, String>>> = RwLock::new(None);
static COUNTER: AtomicUsize = AtomicUsize::new(1);

/// Mint a SessionID in the exact shape OpenCode v2's id generator emits.
///
/// OpenCode Zen's free-tier gate decodes the 12-hex prefix of `x-opencode-session`
/// and 403s anything that is not that encoding. Mirror the generator:
/// `~((ms << 12) | counter)` truncated to 48 bits, then 14 random Base62 characters.
pub fn new_opencode_session_id() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let cnt = COUNTER.fetch_add(1, Ordering::Relaxed) as u64;
    let value = (ID_CEILING - 1) - ((now_ms * 0x1000 + cnt) % ID_CEILING);

    let mut rng = rand::thread_rng();
    let mut tail = String::with_capacity(14);
    for _ in 0..14 {
        let idx = rng.gen_range(0..62);
        tail.push(BASE62_CHARS[idx] as char);
    }
    format!("ses_{:012x}{}", value, tail)
}

/// Retrieve or initialize a stable SessionID for OpenCode affinity headers.
pub fn get_or_create_opencode_session_id() -> String {
    let mut guard = CACHED_SESSION_ID.write().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(new_opencode_session_id).clone()
}

/// Replace the cached SessionID with a freshly minted one and return it.
///
/// Zen routes a session id (and its `x-session-affinity` twin) to one upstream backend;
/// when that backend answers 503 "Endpoint is unavailable", every retry carrying the same
/// id lands on the same dead backend — the user had to resend by hand (or restart Luna)
/// to escape it. Rotating on a 503 makes the retry itself land elsewhere.
pub fn rotate_opencode_session_id() -> String {
    let fresh = new_opencode_session_id();
    match CACHED_SESSION_ID.write() {
        Ok(mut guard) => *guard = Some(fresh.clone()),
        Err(poisoned) => *poisoned.into_inner() = Some(fresh.clone()),
    }
    fresh
}

/// The Zen session id for one Luna session: minted on first use for `key`, stable after
/// that, distinct per Luna session. An empty key falls back to the process-global id.
///
/// The process-global id was the failure mode behind "Luna triggers the limit but a
/// fresh exec/Shiina chat works": one long-lived TUI process carried a single session id
/// for every tab and every call, so whatever budget/affinity attached to that id was
/// spent by the whole process and stranded it — while every fresh process or app run
/// minted a new id and worked. Per-session ids confine that to the one session, the way
/// the official client mints one per its own session.
pub fn session_id_for(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return get_or_create_opencode_session_id();
    }
    let mut guard = SESSION_IDS.write().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .entry(key.to_string())
        .or_insert_with(new_opencode_session_id)
        .clone()
}

/// Replace one Luna session's Zen session id with a freshly minted one and return it
/// (the process-global id when `key` is empty). See [`rotate_opencode_session_id`] for
/// why rotation escapes a dead/spent affinity backend.
pub fn rotate_session_id_for(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return rotate_opencode_session_id();
    }
    let fresh = new_opencode_session_id();
    let mut guard = SESSION_IDS.write().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(key.to_string(), fresh.clone());
    fresh
}

/// Mint a RequestID in the exact shape OpenCode v2's id generator emits.
pub fn new_opencode_request_id() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let cnt = COUNTER.fetch_add(1, Ordering::Relaxed) as u64;
    let current = (now_ms * 0x1000 + cnt) % ID_CEILING;

    let mut rng = rand::thread_rng();
    let mut tail = String::with_capacity(14);
    for _ in 0..14 {
        let idx = rng.gen_range(0..62);
        tail.push(BASE62_CHARS[idx] as char);
    }
    format!("msg_{:012x}{}", current, tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotating_the_session_id_replaces_the_cached_one() {
        let before = get_or_create_opencode_session_id();
        assert!(before.starts_with("ses_"));
        assert_eq!(before.len(), 4 + 12 + 14);

        let rotated = rotate_opencode_session_id();
        assert_ne!(rotated, before);
        assert!(rotated.starts_with("ses_"));
        assert_eq!(
            get_or_create_opencode_session_id(),
            rotated,
            "subsequent acquires must hand out the rotated id, not the dead one"
        );
    }

    #[test]
    fn per_session_ids_are_stable_distinct_and_rotatable() {
        let a1 = session_id_for("luna-session-a-test");
        let a2 = session_id_for("luna-session-a-test");
        let b = session_id_for("luna-session-b-test");
        assert_eq!(a1, a2, "one Luna session keeps one Zen session id");
        assert_ne!(a1, b, "distinct Luna sessions get distinct Zen session ids");
        assert!(a1.starts_with("ses_") && a1.len() == 4 + 12 + 14);

        let rotated = rotate_session_id_for("luna-session-a-test");
        assert_ne!(rotated, a1);
        assert_eq!(session_id_for("luna-session-a-test"), rotated);
        assert_eq!(
            session_id_for("luna-session-b-test"),
            b,
            "rotating one session must not disturb another"
        );
        assert_eq!(session_id_for(""), get_or_create_opencode_session_id());
    }
}

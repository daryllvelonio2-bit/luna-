use chrono::{DateTime, Utc};
use rand::Rng;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::warn;

use harness_core::HarnessError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RotationStrategy {
    #[default]
    RoundRobin,
    FillFirst,
    Random,
    LeastUsed,
    #[serde(alias = "none", alias = "no_rotation", alias = "never_rotate")]
    Never,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CredentialEntry {
    pub id: String,
    pub label: String,
    /// API key. Stored in the OS keyring when available (then blank in the file with
    /// `encrypted_in_keyring = Some(true)`); otherwise plaintext in the owner-only
    /// (0600) credential file.
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_in_keyring: Option<bool>,
    pub is_priority: bool,
    pub usage_count: u64,
    pub last_used: Option<DateTime<Utc>>,
    pub is_temporarily_disabled: bool,
    /// Quota cooldown: do not hand this credential out again until this instant (the
    /// provider's own allowance reset, when known). Unlike `is_temporarily_disabled`
    /// this IS persisted — "used up until Dec 23" is a fact about the account, not
    /// about this process, so a restart must not resurrect the key and re-burn a
    /// request (or a whole failover chain) discovering it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for CredentialEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Redact the key: a stray `{:?}` log of a credential must not print the secret.
        f.debug_struct("CredentialEntry")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("api_key", &"***")
            .field("encrypted_in_keyring", &self.encrypted_in_keyring)
            .field("is_priority", &self.is_priority)
            .field("usage_count", &self.usage_count)
            .field("last_used", &self.last_used)
            .field("is_temporarily_disabled", &self.is_temporarily_disabled)
            .field("cooldown_until", &self.cooldown_until)
            .finish()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderAuthState {
    pub strategy: RotationStrategy,
    pub credentials: Vec<CredentialEntry>,
    pub current_round_robin_index: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LunaAuthStorage {
    pub providers: HashMap<String, ProviderAuthState>,
}

/// File name of the credential store, under `$HOME/.luna`.
const CREDENTIALS_FILE: &str = "credentials.json";

#[cfg(unix)]
struct StoreLock {
    fd: std::os::unix::io::RawFd,
}

#[cfg(unix)]
impl Drop for StoreLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.fd, libc::LOCK_UN);
            libc::close(self.fd);
        }
    }
}

#[cfg(not(unix))]
struct StoreLock {
    path: PathBuf,
    /// Random ownership token written into the lock file. A holder that runs past the
    /// stale-takeover threshold loses its lock to a successor; without the token its
    /// `Drop` would delete the successor's lock file and a third writer could enter.
    token: String,
}

#[cfg(not(unix))]
impl Drop for StoreLock {
    fn drop(&mut self) {
        // Only unlink while the file is still ours.
        if let Ok(current) = fs::read_to_string(&self.path) {
            if current.trim() == self.token {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

/// Keyring helpers: service per provider, user = credential id.
fn keyring_entry(provider: &str, credential_id: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(&format!("luna-{provider}"), credential_id).ok()
}

fn keyring_set(provider: &str, credential_id: &str, key: &str) -> bool {
    match keyring_entry(provider, credential_id) {
        Some(entry) => entry.set_password(key).is_ok(),
        None => false,
    }
}

fn keyring_get(provider: &str, credential_id: &str) -> Option<String> {
    keyring_entry(provider, credential_id).and_then(|e| e.get_password().ok())
}

/// Store a key in the OS keyring and confirm it reads back verbatim.
///
/// On Windows Credential Manager (and flaky SecretService setups), `set_password` can return `Ok`
/// while a subsequent `get_password` fails or returns nothing. Without read-back verification,
/// blanking `api_key` in `credentials.json` silently destroys the stored key.
fn keyring_store_verified(provider: &str, credential_id: &str, key: &str) -> bool {
    keyring_set(provider, credential_id, key)
        && keyring_get(provider, credential_id).as_deref() == Some(key)
}

pub struct CredentialManager {
    storage_path: PathBuf,
    state: RwLock<LunaAuthStorage>,
    session_priorities: std::sync::RwLock<HashMap<(String, String), String>>,
    /// `(mtime, len)` of the credential file as last seen by this process. Acquire runs per
    /// request, and used to re-read, re-parse, and re-hydrate the whole store from disk on
    /// every call; when the stamp is unchanged that work is skipped entirely.
    disk_stamp: std::sync::Mutex<Option<(std::time::SystemTime, u64)>>,
}

/// The one store key for `provider`: lowercased, junk-suffix-repaired, and alias-folded (see
/// [`crate::catalog::canonical_provider_key`]). Every lookup and write goes through this, so
/// `opencode-zen`, `opencode-agent`, and a legacy `opencode) [connected]` key are one pool.
fn canonical_key(provider: &str) -> String {
    crate::catalog::canonical_provider_key(provider)
}

/// The catalog id of the direct Zen free-tier route.
const OPENCODE_FREE_PROVIDER: &str = "opencode-free";

/// The keyless token the Zen free tier answers to.
const OPENCODE_FREE_TOKEN: &str = "public";

/// Whether a pool row is the keyless Zen free-tier token rather than a real account key.
///
/// Detection labels it `opencode-free`; a store written before that label existed still carries
/// the token itself, so both spellings are matched.
fn is_free_tier_credential(cred: &CredentialEntry) -> bool {
    cred.api_key == OPENCODE_FREE_TOKEN || cred.label == OPENCODE_FREE_PROVIDER
}

/// The pool a canonical provider id actually reads. `opencode-free` is its own catalog route
/// (so descriptor lookup stays distinct from the daemon's), but OpenCode import registers the
/// account key and the `public` free fallback under `opencode`; until a pool of its own holds
/// credentials, the free route reads that pool instead of reporting "no credentials".
///
/// A pool entry under the free id with no credentials does not count as its own: setting a
/// strategy or a priority on the free id writes one, and letting an empty entry win would strand
/// the route on a pool that can never hand out a key.
///
/// A shared pool is why the free route cannot just take the pool's priority row: the priority
/// row is the metered account key, and spending it on this route bills the account for models
/// the free tier covers. [`acquire_credential_inner`] therefore picks the free token by name
/// from whatever pool this resolves to.
///
/// [`acquire_credential_inner`]: CredentialManager::acquire_credential_inner
fn pool_key_with_fallback(
    providers: &std::collections::HashMap<String, ProviderAuthState>,
    canonical: &str,
) -> String {
    if canonical == OPENCODE_FREE_PROVIDER {
        let has_own_pool = providers
            .get(canonical)
            .is_some_and(|p| !p.credentials.is_empty());
        if !has_own_pool && providers.contains_key("opencode") {
            return "opencode".to_string();
        }
    }
    canonical.to_string()
}

/// Whether a quota cooldown is still running for this credential.
fn cooldown_active(cred: &CredentialEntry, now: DateTime<Utc>) -> bool {
    cred.cooldown_until.is_some_and(|until| until > now)
}

/// Whether this credential may be handed out right now: not retired by failover and
/// not inside a quota cooldown.
fn credential_usable(cred: &CredentialEntry, now: DateTime<Utc>) -> bool {
    !cred.is_temporarily_disabled && !cooldown_active(cred, now)
}

/// The indices of the credentials that have not been retired and are not cooling down.
fn active_credential_indices(provider_state: &ProviderAuthState) -> Vec<usize> {
    let now = Utc::now();
    provider_state
        .credentials
        .iter()
        .enumerate()
        .filter(|(_, c)| credential_usable(c, now))
        .map(|(i, _)| i)
        .collect()
}

/// Pick the credential the provider's rotation strategy names.
fn select_credential_index(
    provider_state: &mut ProviderAuthState,
    active_credentials: &[usize],
) -> usize {
    match provider_state.strategy {
        RotationStrategy::Never => {
            // Never rotate: strictly pick the priority credential while it is usable, or the
            // first active one if none is explicitly marked priority. A priority credential
            // inside a quota cooldown is not usable — handing it out anyway only re-earns the
            // same 429 — so in that case (and only then) the first active key serves instead.
            if let Some(idx) = active_credentials
                .iter()
                .copied()
                .find(|&i| provider_state.credentials[i].is_priority)
            {
                idx
            } else {
                active_credentials[0]
            }
        }
        RotationStrategy::FillFirst => {
            // Priority credential first, otherwise first active credential
            if let Some(idx) = active_credentials
                .iter()
                .copied()
                .find(|&i| provider_state.credentials[i].is_priority)
            {
                idx
            } else {
                active_credentials[0]
            }
        }
        RotationStrategy::RoundRobin => {
            let count = active_credentials.len();
            // Per provider, and persisted: the position survives a restart (t_29ea5d7c). A
            // process-local counter restarted from 0 in every new process, so round_robin
            // always opened on the same key, and `current_round_robin_index` sat dead in the
            // file. The counter advances even when the provider later rejects the pick —
            // which is fine: it only decides *who goes next*, unlike LeastUsed, which must
            // count real traffic.
            let consumed = provider_state.current_round_robin_index;
            provider_state.current_round_robin_index = consumed.wrapping_add(1) % count.max(1);
            active_credentials[consumed % count]
        }
        RotationStrategy::Random => {
            let mut rng = rand::thread_rng();
            let idx = rng.gen_range(0..active_credentials.len());
            active_credentials[idx]
        }
        RotationStrategy::LeastUsed => {
            let mut min_idx = active_credentials[0];
            let mut min_usage = provider_state.credentials[min_idx].usage_count;
            for &idx in &active_credentials[1..] {
                if provider_state.credentials[idx].usage_count < min_usage {
                    min_usage = provider_state.credentials[idx].usage_count;
                    min_idx = idx;
                }
            }
            min_idx
        }
    }
}

impl CredentialManager {
    /// Load the credential store, failing loudly if it exists but cannot be read.
    ///
    /// A corrupt store used to be `unwrap_or_default()`'d into "the user has no credentials",
    /// and the next write persisted that emptiness over every registered key (t_24375a7e).
    pub fn new(storage_path: Option<PathBuf>) -> Result<Arc<Self>, HarnessError> {
        let path = match storage_path {
            Some(path) => path,
            None => Self::default_storage_path(Some(
                harness_core::config::home_dir()
                    .to_string_lossy()
                    .into_owned(),
            ))?,
        };

        let state = Self::load_from_disk(&path)?;
        Ok(Arc::new(Self {
            storage_path: path.clone(),
            state: RwLock::new(state),
            session_priorities: std::sync::RwLock::new(HashMap::new()),
            disk_stamp: std::sync::Mutex::new(Self::disk_stamp_for(&path)),
        }))
    }

    /// `$HOME/.luna/credentials.json` (`%USERPROFILE%` on Windows). A missing home is an error
    /// rather than a `"."` fallback, which silently relocated every credential to the current
    /// directory.
    fn default_storage_path(home: Option<String>) -> Result<PathBuf, HarnessError> {
        let home = home.filter(|h| !h.is_empty()).ok_or_else(|| {
            HarnessError::ConfigurationError(format!(
                "HOME/USERPROFILE is not set: cannot locate the credential store \
                 ($HOME/.luna/{CREDENTIALS_FILE})"
            ))
        })?;
        Ok(PathBuf::from(home).join(".luna").join(CREDENTIALS_FILE))
    }

    #[cfg(unix)]
    fn acquire_store_lock(&self) -> Result<StoreLock, HarnessError> {
        use std::os::unix::ffi::OsStrExt;
        let lock_path = self.storage_path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                HarnessError::Io(format!(
                    "cannot create the credential store directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let c_path = std::ffi::CString::new(lock_path.as_os_str().as_bytes())
            .map_err(|e| HarnessError::Io(e.to_string()))?;
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CREAT, 0o600) };
        if fd < 0 {
            return Err(HarnessError::Io(
                "failed to open credential lock file".into(),
            ));
        }
        let res = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if res != 0 {
            unsafe {
                libc::close(fd);
            }
            return Err(HarnessError::Io(
                "failed to acquire flock on credential store".into(),
            ));
        }
        Ok(StoreLock { fd })
    }

    #[cfg(not(unix))]
    fn acquire_store_lock(&self) -> Result<StoreLock, HarnessError> {
        // No windows-sys dependency: exclusive-create lock file (the same cooperative pattern
        // harness-memory uses), with stale takeover so a crashed holder cannot wedge the store.
        let lock_path = self.storage_path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                HarnessError::Io(format!(
                    "cannot create the credential store directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    use std::io::Write;
                    let token = uuid::Uuid::new_v4().to_string();
                    if let Err(error) = file.write_all(token.as_bytes()) {
                        let _ = fs::remove_file(&lock_path);
                        return Err(HarnessError::Io(format!(
                            "failed to stamp credential lock file {}: {error}",
                            lock_path.display()
                        )));
                    }
                    return Ok(StoreLock {
                        path: lock_path,
                        token,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = fs::metadata(&lock_path) {
                        if let Ok(mtime) = meta.modified() {
                            if mtime.elapsed().map(|d| d.as_secs() > 30).unwrap_or(false) {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(HarnessError::Io(
                            "timed out acquiring credential store lock".into(),
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => {
                    return Err(HarnessError::Io(format!(
                        "failed to open credential lock file {}: {e}",
                        lock_path.display()
                    )))
                }
            }
        }
    }

    fn load_from_disk(path: &Path) -> Result<LunaAuthStorage, HarnessError> {
        if !path.exists() {
            return Ok(LunaAuthStorage::default());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|error| {
                HarnessError::Io(format!(
                    "cannot restrict credential store {} to its owner: {error}",
                    path.display()
                ))
            })?;
        }
        let data = fs::read_to_string(path).map_err(|e| {
            HarnessError::Io(format!(
                "cannot read credential store {}: {e}",
                path.display()
            ))
        })?;
        let mut state: LunaAuthStorage = serde_json::from_str(&data).map_err(|e| {
            HarnessError::SerializationError(format!(
                "credential store {} is not valid JSON ({e}); refusing to start from an empty \
                 credential set, which the next write would persist over your keys — repair the \
                 file or move it aside",
                path.display()
            ))
        })?;
        // Hydrate keyring-backed secrets (blank in the file) into memory first, under the id
        // the row was stored with: that is the keyring service the secret was written under.
        for (provider_id, p) in state.providers.iter_mut() {
            for cred in &mut p.credentials {
                if cred.encrypted_in_keyring == Some(true) && cred.api_key.is_empty() {
                    if let Some(key) = keyring_get(provider_id, &cred.id) {
                        cred.api_key = key;
                    } else {
                        warn!("credential {} for {provider_id} is keyring-backed but unavailable; key left blank", cred.label);
                    }
                }
            }
        }
        // Every row the store hands out comes through here, so this is the single place the
        // one-account-one-row invariant holds. A store written by an older build already has a
        // row per token refresh, and the load path is otherwise a plain deserialize: without
        // this, the in-memory state starts stacked and the fast path in `get_credentials`
        // returns the stack unexamined. Folding also merges alias pools (`opencode-zen`,
        // `opencode-agent`, junk `opencode) [connected]`) written before ids were canonicalized
        // on write; the next store write persists the folded keys, cleaning the file.
        Self::fold_provider_keys(&mut state);
        Ok(state)
    }

    /// Rewrite the store file from `bytes`. Shared tail of every persist path.
    fn write_store(&self, bytes: &str) -> Result<(), HarnessError> {
        if let Some(parent) = self.storage_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                HarnessError::Io(format!(
                    "cannot create credential store directory {}: {e}",
                    parent.display()
                ))
            })?;
        }
        if let Ok(meta) = self.storage_path.metadata() {
            if meta.is_dir() {
                return Err(HarnessError::Io(format!(
                    "credential store path {} is a directory; a file is expected there",
                    self.storage_path.display()
                )));
            }
        }

        let tmp_path = self
            .storage_path
            .with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true).mode(0o600);
            let mut file = options.open(&tmp_path).map_err(|e| {
                HarnessError::Io(format!(
                    "cannot open temp credential store {}: {e}",
                    tmp_path.display()
                ))
            })?;
            file.write_all(bytes.as_bytes()).map_err(|e| {
                // Best effort: the temp file never became the store; remove it if we can, but the
                // write error is what the caller needs to see.
                let _ = fs::remove_file(&tmp_path);
                HarnessError::Io(format!(
                    "cannot write temp credential store {}: {e}",
                    tmp_path.display()
                ))
            })?;
            file.sync_all().map_err(|e| {
                // Best effort: see the write_all error path above.
                let _ = fs::remove_file(&tmp_path);
                HarnessError::Io(format!(
                    "cannot sync temp credential store {}: {e}",
                    tmp_path.display()
                ))
            })?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&tmp_path, bytes).map_err(|e| {
                HarnessError::Io(format!(
                    "cannot write temp credential store {}: {e}",
                    tmp_path.display()
                ))
            })?;
        }

        harness_core::fsutil::replace_file(&tmp_path, &self.storage_path).map_err(|e| {
            // Best effort: the rename failed, so the temp file is garbage. The rename error is the
            // one that explains why the store was not updated.
            let _ = fs::remove_file(&tmp_path);
            HarnessError::Io(format!(
                "cannot rename credential store {} to {}: {e}",
                tmp_path.display(),
                self.storage_path.display()
            ))
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.storage_path, fs::Permissions::from_mode(0o600)).map_err(
                |error| {
                    HarnessError::Io(format!(
                        "cannot restrict credential store {} to its owner: {error}",
                        self.storage_path.display()
                    ))
                },
            )?;
        }

        Ok(())
    }

    /// Apply one change to the credential store on disk and write it back.
    ///
    /// The file is the source of truth for WHICH credentials exist and which of them is the
    /// priority one: another Luna process (a chat session, an `luna auth` command) may have
    /// changed it while this process was running. Every write therefore starts from what is on
    /// disk and applies only this process's own change, so an edit made elsewhere is never
    /// undone by a write made here. Writing this process's whole in-memory view back instead is
    /// what brought deleted credentials back from the dead and silently demoted the key the
    /// user had just promoted.
    async fn mutate_store_on_disk<F>(&self, mutate: F) -> Result<LunaAuthStorage, HarnessError>
    where
        F: FnOnce(&mut LunaAuthStorage),
    {
        let _lock = self.acquire_store_lock()?;
        let mut disk = Self::load_from_disk(&self.storage_path)?;
        mutate(&mut disk);
        Self::fold_provider_keys(&mut disk);
        // Persist keyring-backed secrets as references only: blank them in the stored copy
        // (the in-memory `disk` keeps the real key). Where no keyring is available, the
        // owner-only file keeps the key as before.
        let mut stored = disk.clone();
        for (provider_id, p) in stored.providers.iter_mut() {
            for cred in &mut p.credentials {
                if !cred.api_key.is_empty()
                    && keyring_store_verified(provider_id, &cred.id, &cred.api_key)
                {
                    cred.api_key = String::new();
                    cred.encrypted_in_keyring = Some(true);
                } else if cred.api_key.is_empty() {
                    // Already keyring-backed (or genuinely empty): keep the stored flag.
                } else {
                    cred.encrypted_in_keyring = None;
                }
            }
        }
        let bytes = serde_json::to_string_pretty(&stored)
            .map_err(|e| HarnessError::SerializationError(e.to_string()))?;
        self.write_store(&bytes)?;
        Ok(disk)
    }

    /// Adopt the on-disk state in memory, keeping this process's failover flags.
    ///
    /// `is_temporarily_disabled` is deliberately process-local: a key retired here because it
    /// was rate-limited stays retired for the rest of this run, but it is never written to the
    /// file. Everything else (which credentials exist, which one is the priority one) is
    /// whatever the file says, because another process may have changed it.
    async fn sync_memory_from_disk(&self, disk: &LunaAuthStorage) {
        let mut state = self.state.write().await;
        for (p_id, disk_state) in &disk.providers {
            let disabled: Vec<String> = state
                .providers
                .get(p_id)
                .map(|p| {
                    p.credentials
                        .iter()
                        .filter(|c| c.is_temporarily_disabled)
                        .map(|c| c.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            // Cooldowns are persisted, so the disk copy normally already carries this
            // process's setting; keep the later of the two anyway, so a cooldown set by
            // a concurrent process (or this one, before its last write landed) is never
            // shortened by a stale snapshot.
            let cooldowns: Vec<(String, DateTime<Utc>)> = state
                .providers
                .get(p_id)
                .map(|p| {
                    p.credentials
                        .iter()
                        .filter_map(|c| c.cooldown_until.map(|u| (c.id.clone(), u)))
                        .collect()
                })
                .unwrap_or_default();
            let mut disk_state = disk_state.clone();
            for cred in &mut disk_state.credentials {
                cred.is_temporarily_disabled = disabled.contains(&cred.id);
                if let Some((_, mem_until)) = cooldowns.iter().find(|(id, _)| id == &cred.id) {
                    cred.cooldown_until = Some(match cred.cooldown_until {
                        Some(disk_until) => disk_until.max(*mem_until),
                        None => *mem_until,
                    });
                }
            }
            state.providers.insert(canonical_key(p_id), disk_state);
        }
    }

    /// Collapse rows that describe the same account, keeping the one that carries the most
    /// history.
    ///
    /// `add_credential` now keys an account by its label, but that reached the code after stores
    /// had already stacked a row per token refresh: the label stayed the same while the key
    /// rotated, so a single Gmail account had as many rows as it had refreshes. Dedupe by label
    /// on the way to disk, otherwise every write re-persists the rows forever.
    ///
    /// The winner is the most recently used row, which for an OAuth account holds the live
    /// token; chronological ties break on `usage_count`, and the surviving row keeps its own `id`
    /// so the rotation code's `current_round_robin_index` still points at something real.
    /// Returns how many rows were dropped.
    fn dedupe_by_label(p: &mut ProviderAuthState) -> usize {
        let before = p.credentials.len();
        let mut deduped: Vec<CredentialEntry> = Vec::with_capacity(before);
        for cred in std::mem::take(&mut p.credentials) {
            if let Some(kept) = deduped.iter_mut().find(|k| k.label == cred.label) {
                // Most recently used wins first. For an OAuth account that is the only correct
                // rule: the stacked rows are the same account after each token refresh, so the
                // newest row holds the live token and the older ones are already expired.
                // `usage_count` alone would keep the oldest row, which is exactly backwards.
                let newer = cred.last_used.is_some()
                    && (kept.last_used.is_none() || cred.last_used > kept.last_used);
                let more_used = cred.last_used.is_none() == kept.last_used.is_none()
                    && cred.usage_count > kept.usage_count;
                if newer || more_used {
                    *kept = cred;
                }
            } else {
                deduped.push(cred);
            }
        }
        p.credentials = deduped;
        before - p.credentials.len()
    }

    /// Merge every provider pool whose stored id canonicalizes to the same key into one pool
    /// under that key, then dedupe each pool by label.
    ///
    /// Stores written before ids were canonicalized on write hold separate pools per alias
    /// (`opencode`, `opencode-zen`, `opencode-agent`, …) and per junk key; left alone they
    /// resurface as phantom `Custom (...)` providers in every picker. Folding here — the load
    /// path every read funnels through — repairs them once, and the next write persists the
    /// folded store. Keys are visited in sorted order so the merge does not depend on hash-map
    /// iteration order. A merged-in pool only replaces the strategy when the canonical pool
    /// still carries the default.
    fn fold_provider_keys(store: &mut LunaAuthStorage) {
        let old = std::mem::take(&mut store.providers);
        let mut entries: Vec<(String, ProviderAuthState)> = old.into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (id, state) in entries {
            let key = canonical_key(&id);
            match store.providers.entry(key) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(state);
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    let target = entry.get_mut();
                    if matches!(target.strategy, RotationStrategy::RoundRobin)
                        && !matches!(state.strategy, RotationStrategy::RoundRobin)
                    {
                        target.strategy = state.strategy;
                    }
                    target.credentials.extend(state.credentials);
                }
            }
        }
        for p in store.providers.values_mut() {
            Self::dedupe_by_label(p);
        }
    }

    /// Persist the rotation state: the per-provider round-robin position must survive a
    /// restart (t_29ea5d7c) or rotation restarts from the same key in every new process, and
    /// the `usage_count`/`last_used` recorded by [`Self::note_credential_success`] must reach
    /// disk or `luna auth list` shows `Used: 0` forever.
    ///
    /// The file is the source of truth for the credential set and the priority flags; only the
    /// rotation counters come from memory. Writing this process's whole view back instead is
    /// what made `luna auth remove` and `luna auth priority` look like they did nothing: the
    /// next request from a session that was already running wrote its stale view over the
    /// change, and the credential the user had just deleted came back.
    ///
    /// Deliberately NOT persisted (process-local by design, per t_d79b9293): the
    /// `is_temporarily_disabled` failover flag. A key retired because it was rate-limited must
    /// be retried on the next run, so the file is written with those flags cleared.
    /// Persistence failures are logged, not returned: a full disk must not turn a working API
    /// key into a failed request.
    async fn persist_state(&self) {
        let memory = self.state.read().await.clone();

        // Hold the same file lock as every mutation for the whole read-merge-write. Without it a
        // usage write can land after a deletion elsewhere and resurrect the removed credential,
        // and concurrent acquires lose each other's counters.
        let _lock = match self.acquire_store_lock() {
            Ok(lock) => lock,
            Err(e) => {
                warn!(error = %e, "cannot lock the credential store; skipping rotation persist");
                return;
            }
        };

        let mut disk = match Self::load_from_disk(&self.storage_path) {
            Ok(disk) => disk,
            Err(e) => {
                warn!(error = %e, "cannot read the credential store; persisting the in-memory view");
                memory.clone()
            }
        };

        for (p_id, mem_state) in &memory.providers {
            let Some(disk_state) = disk.providers.get_mut(p_id) else {
                // The provider is not on disk at all: keep this process's rows for it.
                disk.providers.insert(p_id.clone(), mem_state.clone());
                continue;
            };
            disk_state.current_round_robin_index = mem_state.current_round_robin_index;
            for mem_cred in &mem_state.credentials {
                if let Some(disk_cred) = disk_state.credentials.iter_mut().find(|d| {
                    d.id == mem_cred.id
                        || (d.api_key == mem_cred.api_key && d.label == mem_cred.label)
                }) {
                    disk_cred.usage_count = mem_cred.usage_count;
                    disk_cred.last_used = mem_cred.last_used;
                    // The quota cooldown is persisted state (unlike the process-local
                    // disabled flag cleared below): merge it, keeping the later expiry so
                    // a concurrent process's longer cooldown is not shortened here.
                    disk_cred.cooldown_until =
                        match (mem_cred.cooldown_until, disk_cred.cooldown_until) {
                            (Some(mem), Some(disk)) => Some(mem.max(disk)),
                            (Some(mem), None) => Some(mem),
                            (None, disk) => disk,
                        };
                }
            }
        }

        Self::fold_provider_keys(&mut disk);
        for p in disk.providers.values_mut() {
            for cred in &mut p.credentials {
                cred.is_temporarily_disabled = false;
            }
        }
        let bytes = match serde_json::to_string_pretty(&disk) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!(error = %e, "cannot serialize credential rotation state; skipping persist");
                return;
            }
        };
        if let Err(e) = self.write_store(&bytes) {
            warn!(
                path = %self.storage_path.display(),
                error = %e,
                "cannot persist credential rotation state; usage counts may reset on restart"
            );
        } else {
            // We just wrote the file; the stamp keeps the next absorb on the fast path.
            self.stamp_disk_seen();
        }
    }

    pub async fn add_credential(
        &self,
        provider: &str,
        label: &str,
        key: &str,
        is_priority: bool,
    ) -> Result<String, HarnessError> {
        let provider_lower = canonical_key(provider);
        let mut new_id = String::new();

        // The change is applied to the file, not to this process's view of it: the file is what
        // every other Luna process reads, and it may hold rows this process has never seen.
        let disk = self
            .mutate_store_on_disk(|store| {
                let provider_state = store.providers.entry(provider_lower.clone()).or_default();

                // One account is one entry, keyed by the label the account is known by.
                // Re-registering an account (after a token refresh, or re-adding the same
                // provider/label) used to append a second row with a fresh UUID, so a single
                // account accumulated a row per refresh. The token itself rotates, so neither
                // `id` nor `api_key` could identify the account; the label is the only stable
                // handle on it.
                let existing = provider_state
                    .credentials
                    .iter_mut()
                    .find(|c| c.label == label);

                let id = match existing {
                    Some(cred) => {
                        // Refresh in place: keep the identity, the usage history and the
                        // priority flag, so a token rotation does not reset the usage counters
                        // or drop the account back out of the rotation order.
                        cred.api_key = key.to_string();
                        if is_priority {
                            cred.is_priority = true;
                        }
                        cred.is_temporarily_disabled = false;
                        // A freshly registered key is a new secret: any cooldown was
                        // earned by the old one.
                        cred.cooldown_until = None;
                        cred.id.clone()
                    }
                    None => {
                        let id = uuid::Uuid::new_v4().to_string();
                        let entry = CredentialEntry {
                            id: id.clone(),
                            label: label.to_string(),
                            api_key: key.to_string(),
                            encrypted_in_keyring: None,
                            is_priority,
                            usage_count: 0,
                            last_used: None,
                            is_temporarily_disabled: false,
                            cooldown_until: None,
                        };
                        provider_state.credentials.push(entry);
                        id
                    }
                };

                if is_priority {
                    for cred in &mut provider_state.credentials {
                        cred.is_priority = false;
                    }
                    if let Some(cred) = provider_state.credentials.iter_mut().find(|c| c.id == id) {
                        cred.is_priority = true;
                    }
                }
                new_id = id;
            })
            .await?;

        self.sync_memory_from_disk(&disk).await;
        Ok(new_id)
    }

    pub async fn remove_credential(
        &self,
        provider: &str,
        label_or_id: &str,
    ) -> Result<bool, HarnessError> {
        let provider_lower = canonical_key(provider);
        let mut removed = false;

        let disk = self
            .mutate_store_on_disk(|store| {
                if let Some(provider_state) = store.providers.get_mut(&provider_lower) {
                    let initial_len = provider_state.credentials.len();
                    provider_state
                        .credentials
                        .retain(|c| c.id != label_or_id && c.label != label_or_id);
                    removed = provider_state.credentials.len() < initial_len;
                }
            })
            .await?;

        self.sync_memory_from_disk(&disk).await;
        Ok(removed)
    }

    /// Remove an entire provider pool (all credentials + strategy). Used to
    /// delete stale custom providers so they stop surfacing in pickers.
    pub async fn remove_provider_pool(&self, provider: &str) -> Result<bool, HarnessError> {
        let provider_lower = canonical_key(provider);
        let mut removed = false;
        let disk = self
            .mutate_store_on_disk(|store| {
                removed = store.providers.remove(&provider_lower).is_some();
            })
            .await?;
        self.sync_memory_from_disk(&disk).await;
        Ok(removed)
    }

    pub async fn set_rotation_strategy(
        &self,
        provider: &str,
        strategy: RotationStrategy,
    ) -> Result<(), HarnessError> {
        let provider_lower = canonical_key(provider);
        let disk = self
            .mutate_store_on_disk(|store| {
                // The strategy belongs to the pool the route reads: naming the free id sets the
                // strategy of the `opencode` pool it shares rather than an empty pool of its own.
                let key = pool_key_with_fallback(&store.providers, &provider_lower);
                store.providers.entry(key).or_default().strategy = strategy;
            })
            .await?;
        self.sync_memory_from_disk(&disk).await;
        Ok(())
    }

    pub async fn set_priority_credential(
        &self,
        provider: &str,
        label_or_id: &str,
    ) -> Result<bool, HarnessError> {
        let provider_lower = canonical_key(provider);
        let mut found = false;

        let disk = self
            .mutate_store_on_disk(|store| {
                let key = pool_key_with_fallback(&store.providers, &provider_lower);
                if let Some(provider_state) = store.providers.get_mut(&key) {
                    for cred in &mut provider_state.credentials {
                        if cred.id == label_or_id || cred.label == label_or_id {
                            cred.is_priority = true;
                            found = true;
                        } else {
                            cred.is_priority = false;
                        }
                    }
                }
            })
            .await?;

        self.sync_memory_from_disk(&disk).await;
        Ok(found)
    }

    /// Take the priority flag away from one credential.
    ///
    /// `set_priority_credential` can only move the flag onto a key, but a pool can hold a
    /// fallback key that must never be handed out first: the metered free tier of a provider is
    /// one. Clearing it needs its own path.
    pub async fn clear_priority_credential(
        &self,
        provider: &str,
        label_or_id: &str,
    ) -> Result<bool, HarnessError> {
        let provider_lower = canonical_key(provider);
        let mut found = false;

        let disk = self
            .mutate_store_on_disk(|store| {
                let key = pool_key_with_fallback(&store.providers, &provider_lower);
                if let Some(provider_state) = store.providers.get_mut(&key) {
                    for cred in &mut provider_state.credentials {
                        if cred.id == label_or_id || cred.label == label_or_id {
                            cred.is_priority = false;
                            found = true;
                        }
                    }
                }
            })
            .await?;

        self.sync_memory_from_disk(&disk).await;
        Ok(found)
    }

    /// Set a session-specific priority credential for a provider.
    pub fn set_session_priority_credential(
        &self,
        session_id: &str,
        provider: &str,
        label_or_id: &str,
    ) {
        let mut priorities = self
            .session_priorities
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let canonical = crate::catalog::canonicalize_provider_id(provider).to_lowercase();
        let raw = provider.to_lowercase();
        priorities.insert(
            (session_id.to_string(), canonical.clone()),
            label_or_id.to_string(),
        );
        if raw != canonical {
            priorities.insert((session_id.to_string(), raw), label_or_id.to_string());
        }
    }

    /// Retrieve the session-specific priority credential for a provider if configured.
    pub fn get_session_priority_credential(
        &self,
        session_id: &str,
        provider: &str,
    ) -> Option<String> {
        let priorities = self
            .session_priorities
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let canonical = crate::catalog::canonicalize_provider_id(provider).to_lowercase();
        let raw = provider.to_lowercase();
        priorities
            .get(&(session_id.to_string(), canonical))
            .or_else(|| priorities.get(&(session_id.to_string(), raw)))
            .cloned()
    }

    /// Clear the session-specific priority credential for a provider.
    pub fn clear_session_priority_credential(&self, session_id: &str, provider: &str) -> bool {
        let mut priorities = self
            .session_priorities
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let canonical = crate::catalog::canonicalize_provider_id(provider).to_lowercase();
        let raw = provider.to_lowercase();
        let r1 = priorities
            .remove(&(session_id.to_string(), canonical))
            .is_some();
        let r2 = priorities.remove(&(session_id.to_string(), raw)).is_some();
        r1 || r2
    }

    /// Atomically updates a credential's secret (used for OAuth token rotation).
    pub async fn update_credential_key(
        &self,
        provider: &str,
        old_key: &str,
        new_key: &str,
    ) -> Result<bool, HarnessError> {
        let provider_lower = canonical_key(provider);
        let mut found = false;

        let disk = self
            .mutate_store_on_disk(|store| {
                if let Some(pool) = store.providers.get_mut(&provider_lower) {
                    for cred in &mut pool.credentials {
                        if cred.api_key == old_key {
                            cred.api_key = new_key.to_string();
                            found = true;
                            break;
                        }
                    }
                }
            })
            .await?;

        self.sync_memory_from_disk(&disk).await;
        Ok(found)
    }

    /// `(mtime, len)` of the credential file right now, or `None` when it does not exist.
    fn disk_stamp_for(path: &Path) -> Option<(std::time::SystemTime, u64)> {
        let metadata = fs::metadata(path).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    }

    /// Record the current on-disk stamp as seen (after a load or our own write).
    fn stamp_disk_seen(&self) {
        let stamp = Self::disk_stamp_for(&self.storage_path);
        *self.disk_stamp.lock().unwrap_or_else(|e| e.into_inner()) = stamp;
    }

    /// Fold the on-disk store into the in-memory one, in place. Every load path funnels through
    /// this so the two never disagree about which rows exist.
    ///
    /// Fast path: when the file's `(mtime, len)` stamp is unchanged since this process last
    /// loaded or wrote it, the in-memory view is already current and the full load (read,
    /// parse, dedupe, keyring hydration per keyring-backed row) is skipped. A write by
    /// another process changes the stamp and the next absorb reloads as before.
    async fn absorb_disk_state(&self) -> Result<(), HarnessError> {
        let current = Self::disk_stamp_for(&self.storage_path);
        {
            // The stamp is `Copy`, so deref the guard to read it (no clone needed).
            let known = *self.disk_stamp.lock().unwrap_or_else(|e| e.into_inner());
            if known == current {
                return Ok(());
            }
        }
        let disk = Self::load_from_disk(&self.storage_path)?;
        self.sync_memory_from_disk(&disk).await;
        // Stamp the value captured *before* the load: a concurrent external write during
        // the load changes the stamp again, so the next absorb reloads instead of
        // mistaking this snapshot for current.
        *self.disk_stamp.lock().unwrap_or_else(|e| e.into_inner()) = current;
        Ok(())
    }

    pub async fn get_credentials(&self, provider: &str) -> Vec<CredentialEntry> {
        let p_lower = canonical_key(provider);
        // The file first: `luna auth list` must show what the user last arranged, not what this
        // process happened to load when it started.
        if let Err(e) = self.absorb_disk_state().await {
            tracing::warn!("Failed to absorb credentials from disk: {}", e);
        }
        let state = self.state.read().await;
        state
            .providers
            .get(&p_lower)
            .map(|p| p.credentials.clone())
            .unwrap_or_default()
    }

    /// Return the set of provider IDs that currently have at least one credential,
    /// absorbing disk state once rather than per provider.
    pub async fn configured_providers_snapshot(&self) -> std::collections::HashSet<String> {
        if let Err(e) = self.absorb_disk_state().await {
            tracing::warn!("Failed to absorb credentials from disk: {}", e);
        }
        let state = self.state.read().await;
        state
            .providers
            .iter()
            .filter(|(_, pool)| !pool.credentials.is_empty())
            .map(|(id, _)| canonical_key(id))
            .collect()
    }

    /// Return the secret for one specific credential row by id or label without altering rotation state.
    pub async fn get_credential_secret_by_id(
        &self,
        provider: &str,
        credential_id: &str,
    ) -> Result<SecretString, HarnessError> {
        let p_lower = canonical_key(provider);
        if let Err(error) = self.absorb_disk_state().await {
            tracing::warn!("could not absorb credential disk state: {error}");
        }
        let state = self.state.read().await;
        let pool_key = pool_key_with_fallback(&state.providers, &p_lower);
        let pool =
            state
                .providers
                .get(&pool_key)
                .ok_or_else(|| HarnessError::AuthenticationFailed {
                    provider: provider.to_string(),
                    message: "No credentials registered for provider in Luna Auth".to_string(),
                })?;
        let cred = pool
            .credentials
            .iter()
            .find(|c| c.id == credential_id || c.label == credential_id)
            .ok_or_else(|| HarnessError::AuthenticationFailed {
                provider: provider.to_string(),
                message: format!("Credential '{credential_id}' not found for '{provider}'"),
            })?;
        Ok(SecretString::new(cred.api_key.clone()))
    }

    pub async fn acquire_credential(&self, provider: &str) -> Result<SecretString, HarnessError> {
        self.acquire_credential_inner(provider, None).await
    }

    /// Acquire the credential for a provider, prioritizing any session-specific priority credential.
    pub async fn acquire_credential_for_session(
        &self,
        provider: &str,
        session_id: &str,
    ) -> Result<SecretString, HarnessError> {
        self.acquire_credential_inner(provider, Some(session_id))
            .await
    }

    async fn acquire_credential_inner(
        &self,
        provider: &str,
        session_id: Option<&str>,
    ) -> Result<SecretString, HarnessError> {
        let p_lower = canonical_key(provider);
        let session_override = match session_id {
            Some(sid) => self.get_session_priority_credential(sid, &p_lower),
            None => None,
        };
        // The file is the source of truth: another process may have added, removed or promoted a
        // credential since this process last looked, and the key it hands out must be the one
        // the user last arranged. A stale in-memory view is how a deleted key kept coming back
        // and a promoted key kept losing its place.
        if let Err(error) = self.absorb_disk_state().await {
            // Fall back to the in-memory view rather than failing the acquire: the credential
            // may still be valid, and the error is logged so the cause is not invisible.
            tracing::warn!("could not absorb credential disk state: {error}");
        }
        let mut state = self.state.write().await;
        // The direct free route (`opencode-free`) spends the pool OpenCode import creates
        // (`opencode`: the account key, with `public` as fallback) unless the user keeps a
        // pool of its own under the free id.
        let free_route = p_lower == OPENCODE_FREE_PROVIDER;
        let p_lower = pool_key_with_fallback(&state.providers, &p_lower);
        let provider_state = state.providers.get_mut(&p_lower).ok_or_else(|| {
            HarnessError::AuthenticationFailed {
                provider: provider.to_string(),
                message: "No credentials registered for provider in Luna Auth".to_string(),
            }
        })?;

        let active_credentials = active_credential_indices(provider_state);

        if active_credentials.is_empty() {
            // Recovery hatch, kept deliberately: `is_temporarily_disabled` is part of the persisted
            // credential file, so a file whose keys were all retired (by an older build, or by
            // hand) would otherwise leave the provider permanently unusable with no way back from
            // `luna auth`. The failover path itself never gets here — `mark_credential_failed`
            // refuses to retire the last active key.
            for c in &mut provider_state.credentials {
                c.is_temporarily_disabled = false;
            }
            return Err(HarnessError::AuthenticationFailed {
                provider: provider.to_string(),
                message: "All credentials for provider are exhausted or disabled".to_string(),
            });
        }

        let selected_index = if let Some(ref target) = session_override {
            if let Some(idx) = provider_state.credentials.iter().position(|c| {
                &c.id == target
                    || &c.label == target
                    || c.id.eq_ignore_ascii_case(target)
                    || c.label.eq_ignore_ascii_case(target)
            }) {
                if cooldown_active(&provider_state.credentials[idx], Utc::now()) {
                    // The pinned account is quota-exhausted until a known reset time.
                    // Serving every request from it would loop on the same 429 forever
                    // (the pin used to clear the retired flag and re-pick it every
                    // time), so the pin yields to the pool until the cooldown expires.
                    // The pin itself is kept: once the reset passes, this session
                    // returns to its chosen account on its own.
                    warn!(
                        provider = %provider,
                        label = %provider_state.credentials[idx].label,
                        cooldown_until = %provider_state.credentials[idx]
                            .cooldown_until
                            .map(|u| u.to_rfc3339())
                            .unwrap_or_default(),
                        "Session-pinned credential is in quota cooldown; serving from the pool until it resets"
                    );
                    select_credential_index(provider_state, &active_credentials)
                } else {
                    provider_state.credentials[idx].is_temporarily_disabled = false;
                    idx
                }
            } else {
                return Err(HarnessError::AuthenticationFailed {
                    provider: provider.to_string(),
                    message: format!(
                        "Session priority account '{target}' for provider '{provider}' was not found. \
                         Refusing fallback to protect other accounts from unintended use."
                    ),
                });
            }
        } else if free_route {
            // The free route is the one route whose whole point is the free tier: it sends the
            // keyless token, and the account key answers only when the free tier is done (the
            // token retired after a 429, or a store too old to carry it).
            let now = Utc::now();
            match provider_state
                .credentials
                .iter()
                .position(|c| credential_usable(c, now) && is_free_tier_credential(c))
            {
                Some(idx) => idx,
                None => select_credential_index(provider_state, &active_credentials),
            }
        } else {
            select_credential_index(provider_state, &active_credentials)
        };

        // Acquiring picks a credential; it does not count as using it. `usage_count` and
        // `last_used` move only on a successful request ([`Self::note_credential_success`]):
        // counting here charged every failed attempt, retry, and discovery probe as usage
        // even when no turn ever completed.
        let raw_key = provider_state.credentials[selected_index].api_key.clone();

        // The write lock guards the whole read-modify-write, so acquires cannot interleave.
        // Persist after dropping it so the round-robin position survives a restart
        // (t_29ea5d7c); the usage counters are no longer written here.
        drop(state);
        self.persist_state().await;

        Ok(SecretString::new(raw_key))
    }

    /// Whether the pool for `provider` currently holds a credential an acquire could hand
    /// out, without handing one out: no rotation advance, no usage tick, no write.
    ///
    /// Discovery's "worth asking?" probe used to acquire a credential just to test this,
    /// which counted phantom usage for requests that never happened — and, on the free
    /// route, could tick the shared `public` token on every catalog refresh.
    pub async fn has_usable_credential(&self, provider: &str) -> bool {
        if let Err(error) = self.absorb_disk_state().await {
            tracing::warn!("could not absorb credential disk state: {error}");
        }
        let state = self.state.read().await;
        let pool_key = pool_key_with_fallback(&state.providers, &canonical_key(provider));
        let now = Utc::now();
        state
            .providers
            .get(&pool_key)
            .is_some_and(|p| p.credentials.iter().any(|c| credential_usable(c, now)))
    }

    /// Count one successful use of the credential carrying `api_key`.
    ///
    /// The caller only ever holds the secret it was handed, so the row is matched by key
    /// value — the same match [`Self::mark_credential_failed_with_cooldown`] retires by.
    /// This is the one place `usage_count`/`last_used` move; acquires, probes, retries and
    /// rejected attempts leave them alone.
    pub async fn note_credential_success(&self, provider: &str, api_key: &str) {
        if api_key.is_empty() {
            return;
        }
        {
            let mut state = self.state.write().await;
            let pool_key = pool_key_with_fallback(&state.providers, &canonical_key(provider));
            let Some(p) = state.providers.get_mut(&pool_key) else {
                return;
            };
            let Some(cred) = p.credentials.iter_mut().find(|c| c.api_key == api_key) else {
                return;
            };
            cred.usage_count = cred.usage_count.saturating_add(1);
            cred.last_used = Some(Utc::now());
        }
        self.persist_state().await;
    }

    /// Retire the credential that just failed so the next [`acquire_credential`] fails over.
    ///
    /// The caller only ever holds the secret it was handed, so the credential is matched by key
    /// value — not by position, and not by strategy: a revoked or rate-limited key must be
    /// retired whatever the rotation strategy is.
    ///
    /// Returns `true` when a credential was retired. The last usable distinct key is never
    /// retired for a bare failure: retiring it would leave the provider with nothing to hand
    /// out, which is worse than a key that keeps failing. The flag is process-local (never
    /// written back to disk), so a key that was only rate-limited is retried on the next run.
    ///
    /// [`acquire_credential`]: CredentialManager::acquire_credential
    pub async fn mark_credential_failed(&self, provider: &str, api_key: &str) -> bool {
        self.mark_credential_failed_with_cooldown(provider, api_key, None)
            .await
    }

    /// Like [`Self::mark_credential_failed`], but for a quota rejection that carries the
    /// provider's own reset time: every row carrying this key value is retired AND put on a
    /// persisted cooldown until `cooldown_until`.
    ///
    /// Two differences from the bare failure path, both because a quota-exhausted key is a
    /// known-dead key rather than a maybe-dead one:
    ///
    /// - ALL rows with this key value are retired, not just the first. A pool can hold the
    ///   same account key under two labels (re-registration), and retiring one row left the
    ///   duplicate row handing the same exhausted key straight back out.
    /// - Even the sole usable distinct key is retired when a reset time is known. Acquire
    ///   then reports "all credentials exhausted" until the reset instead of looping on the
    ///   same 429 — the honest outcome for a spent pool.
    ///
    /// [`mark_credential_failed`]: CredentialManager::mark_credential_failed
    pub async fn mark_credential_failed_with_cooldown(
        &self,
        provider: &str,
        api_key: &str,
        cooldown_until: Option<DateTime<Utc>>,
    ) -> bool {
        if api_key.is_empty() {
            return false;
        }
        let mut state = self.state.write().await;
        let pool_key = pool_key_with_fallback(&state.providers, &canonical_key(provider));
        let Some(p) = state.providers.get_mut(&pool_key) else {
            return false;
        };

        if p.strategy == RotationStrategy::Never {
            warn!(
                provider = %provider,
                "Rotation strategy is Never; keeping priority credential selected instead of rotating"
            );
            return false;
        }

        let now = Utc::now();
        let has_target = p
            .credentials
            .iter()
            .any(|c| c.api_key == api_key && credential_usable(c, now));
        if !has_target {
            return false;
        }
        let other_usable = p
            .credentials
            .iter()
            .any(|c| c.api_key != api_key && credential_usable(c, now));
        if !other_usable && cooldown_until.is_none() {
            warn!(
                provider = %provider,
                "Sole usable credential failed; keeping it selected instead of retiring it"
            );
            return false;
        }

        let mut retired_labels: Vec<String> = Vec::new();
        for cred in p.credentials.iter_mut().filter(|c| c.api_key == api_key) {
            cred.is_temporarily_disabled = true;
            if let Some(until) = cooldown_until {
                cred.cooldown_until = Some(match cred.cooldown_until {
                    Some(prev) => prev.max(until),
                    None => until,
                });
            }
            retired_labels.push(cred.label.clone());
        }
        warn!(
            provider = %provider,
            labels = %retired_labels.join(", "),
            cooldown_until = ?cooldown_until,
            "Credential retired after a provider error; failing over to another key"
        );
        drop(state);
        if cooldown_until.is_some() {
            // The cooldown is persisted state: write it through now so another process
            // (or this one after a restart) skips this key until the reset.
            self.persist_state().await;
        }
        true
    }

    /// Set (or clear, with `None`) the persisted quota cooldown of credentials matched by id.
    ///
    /// This is the proactive half of quota handling: an allowance poll that finds an account
    /// exhausted records its reset time here, so acquire skips the key BEFORE a request burns
    /// a 429 discovering it. Matching is by credential id because the caller just fetched the
    /// allowance per credential. Returns how many rows changed.
    pub async fn apply_credential_cooldowns(
        &self,
        provider: &str,
        updates: &[(String, Option<DateTime<Utc>>)],
    ) -> usize {
        if updates.is_empty() {
            return 0;
        }
        let mut changed = 0usize;
        {
            let mut state = self.state.write().await;
            let pool_key = pool_key_with_fallback(&state.providers, &canonical_key(provider));
            let Some(p) = state.providers.get_mut(&pool_key) else {
                return 0;
            };
            for cred in &mut p.credentials {
                if let Some((_, until)) = updates.iter().find(|(id, _)| id == &cred.id) {
                    if cred.cooldown_until != *until {
                        cred.cooldown_until = *until;
                        changed += 1;
                    }
                }
            }
        }
        if changed > 0 {
            // Write the exact update to disk instead of the acquire-time merge in
            // `persist_state`, which keeps the later expiry and would resurrect a
            // cooldown this call just cleared (allowance usable again) on reload.
            if let Err(error) = self
                .mutate_store_on_disk(|store| {
                    let pool_key =
                        pool_key_with_fallback(&store.providers, &canonical_key(provider));
                    if let Some(p) = store.providers.get_mut(&pool_key) {
                        for cred in &mut p.credentials {
                            if let Some((_, until)) = updates.iter().find(|(id, _)| id == &cred.id)
                            {
                                cred.cooldown_until = *until;
                            }
                        }
                    }
                })
                .await
            {
                warn!(error = %error, "cannot persist credential cooldowns; they apply to this process only");
            }
        }
        changed
    }

    /// Get the configured rotation strategy for a provider.
    pub async fn get_rotation_strategy(&self, provider: &str) -> RotationStrategy {
        let state = self.state.read().await;
        let key = pool_key_with_fallback(&state.providers, &canonical_key(provider));
        state
            .providers
            .get(&key)
            .map(|p| p.strategy)
            .unwrap_or_default()
    }

    /// Reset cooldowns / temporary disabled flags for a provider, or for all providers if None.
    pub async fn reset_cooldowns(&self, provider: Option<&str>) -> Result<usize, HarnessError> {
        let mut state = self.state.write().await;
        let mut reset_count = 0;

        let targets: Vec<String> = if let Some(p) = provider {
            vec![pool_key_with_fallback(&state.providers, &canonical_key(p))]
        } else {
            state.providers.keys().cloned().collect()
        };

        for p in &targets {
            if let Some(p_state) = state.providers.get_mut(p) {
                for c in &mut p_state.credentials {
                    if c.is_temporarily_disabled || c.cooldown_until.is_some() {
                        c.is_temporarily_disabled = false;
                        c.cooldown_until = None;
                        reset_count += 1;
                    }
                }
            }
        }

        drop(state);
        // The disabled flags are process-local in the current build and are always written to
        // the file cleared, so a flag-only reset needs no write. Quota cooldowns ARE persisted,
        // though: once any were cleared, the file must be cleared too, or the next process
        // would resurrect the cooldown this reset just lifted.
        if reset_count > 0 {
            self.mutate_store_on_disk(|store| {
                for p in &targets {
                    if let Some(p_state) = store.providers.get_mut(p) {
                        for c in &mut p_state.credentials {
                            c.is_temporarily_disabled = false;
                            c.cooldown_until = None;
                        }
                    }
                }
            })
            .await?;
        }
        Ok(reset_count)
    }

    /// Returns provider IDs that have registered credentials, sorted with active keys first.
    pub async fn get_loaded_providers(&self) -> Vec<String> {
        if let Err(e) = self.absorb_disk_state().await {
            tracing::warn!("Failed to absorb credentials from disk: {}", e);
        }
        let state = self.state.read().await;
        // Fold defensively: a stale in-memory alias pool (loaded before a fold) must not
        // surface as a second provider next to its canonical id.
        let mut folded: HashMap<String, (u64, bool)> = HashMap::new();
        for (id, p) in &state.providers {
            if p.credentials.is_empty() {
                continue;
            }
            let total_used: u64 = p.credentials.iter().map(|c| c.usage_count).sum();
            let has_active = p.credentials.iter().any(|c| !c.is_temporarily_disabled);
            let entry = folded.entry(canonical_key(id)).or_insert((0, false));
            entry.0 += total_used;
            entry.1 |= has_active;
        }
        let mut list: Vec<(String, u64, bool)> = folded
            .into_iter()
            .map(|(id, (total_used, has_active))| (id, total_used, has_active))
            .collect();

        // Sort active first, then most used
        list.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));
        list.into_iter().map(|(id, _, _)| id).collect()
    }

    /// Returns the primary loaded provider from the credential pool, if any.
    pub async fn get_default_loaded_provider(&self) -> Option<String> {
        self.get_loaded_providers().await.into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    #[test]
    fn a_missing_home_is_an_error_not_a_cwd_relocation() {
        let err = CredentialManager::default_storage_path(None).unwrap_err();
        assert!(
            err.to_string().contains("HOME/USERPROFILE is not set"),
            "{err}"
        );
        // An empty HOME is the same failure, not a path under the empty string.
        assert!(CredentialManager::default_storage_path(Some(String::new())).is_err());
    }

    #[test]
    fn the_default_store_is_absolute_under_home() {
        let path = CredentialManager::default_storage_path(Some("/home/tester".to_string()))
            .expect("HOME set");
        assert_eq!(path, PathBuf::from("/home/tester/.luna/credentials.json"));
    }

    fn cred(label: &str, key: &str, used: u64) -> CredentialEntry {
        CredentialEntry {
            id: uuid::Uuid::new_v4().to_string(),
            label: label.to_string(),
            api_key: key.to_string(),
            encrypted_in_keyring: None,
            is_priority: false,
            usage_count: used,
            last_used: None,
            is_temporarily_disabled: false,
            cooldown_until: None,
        }
    }

    /// The reported bug: `luna auth antigravity copy` re-registers the same Gmail account after
    /// each token refresh. The label is identical, the key is not, so every stacked row survived
    /// both the id and the api_key dedupe in the merge path and landed in `luna auth list`.
    #[tokio::test]
    async fn re_registering_one_account_does_not_stack_a_row_per_refresh() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        for key in ["token-a", "token-b", "token-c"] {
            mgr.add_credential("antigravity", "daryllvelonio9@gmail.com", key, false)
                .await
                .expect("add");
        }
        let rows = mgr.get_credentials("antigravity").await;
        assert_eq!(
            rows.len(),
            1,
            "one Gmail account must be one list entry, got {} rows: {:?}",
            rows.len(),
            rows.iter().map(|c| c.label.as_str()).collect::<Vec<_>>()
        );
        // The refresh must take effect on the surviving row, not be dropped alongside it.
        assert_eq!(rows[0].api_key, "token-c");
    }

    /// A store that accumulated the duplicates before the fix must heal on read, not only on
    /// write: `luna auth list` reads what is merged out of the file.
    #[tokio::test]
    async fn a_store_that_already_stacked_the_rows_collapses_on_read() {
        let path = temp_store_path();
        let mut stacked = LunaAuthStorage::default();
        stacked.providers.insert(
            "antigravity".to_string(),
            ProviderAuthState {
                strategy: RotationStrategy::default(),
                credentials: vec![
                    CredentialEntry {
                        last_used: Some("2026-10-18T16:07:35Z".parse().expect("timestamp")),
                        ..cred("daryllvelonio9@gmail.com", "token-old", 88)
                    },
                    CredentialEntry {
                        last_used: Some("2026-10-18T17:45:41Z".parse().expect("timestamp")),
                        ..cred("daryllvelonio9@gmail.com", "token-fresh", 87)
                    },
                ],
                current_round_robin_index: 0,
            },
        );
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&stacked).expect("serialize"),
        )
        .unwrap();

        let mgr = CredentialManager::new(Some(path)).expect("manager");
        let rows = mgr.get_credentials("antigravity").await;
        assert_eq!(
            rows.len(),
            1,
            "an already-stacked store must collapse to one entry, got {}",
            rows.len()
        );
        // The most recently used row survives: it carries the live OAuth token. Picking by
        // `usage_count` would keep the older token, which the provider has already rotated away.
        assert_eq!(rows[0].api_key, "token-fresh");
        assert_eq!(rows[0].usage_count, 87);
    }

    /// Two genuinely different accounts must both survive — the collapse is per label, not a
    /// "keep only the first row of the provider".
    #[tokio::test]
    async fn two_distinct_accounts_both_survive_the_collapse() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        mgr.add_credential("antigravity", "one@gmail.com", "key-1", false)
            .await
            .expect("add");
        mgr.add_credential("antigravity", "two@gmail.com", "key-2", false)
            .await
            .expect("add");
        assert_eq!(mgr.get_credentials("antigravity").await.len(), 2);
    }

    #[tokio::test]
    async fn remove_credential_persists_deletion_without_resurrecting_from_disk() {
        let path = temp_store_path();
        let mgr = CredentialManager::new(Some(path.clone())).expect("manager");
        mgr.add_credential("antigravity", "keep@gmail.com", "key-keep", false)
            .await
            .expect("add 1");
        mgr.add_credential("antigravity", "delete-me", "key-del", false)
            .await
            .expect("add 2");

        assert_eq!(mgr.get_credentials("antigravity").await.len(), 2);

        let removed = mgr
            .remove_credential("antigravity", "delete-me")
            .await
            .expect("remove");
        assert!(removed, "credential should be reported removed");

        // Create a completely new manager reading the disk file to ensure it wasn't resurrected
        let fresh_mgr = CredentialManager::new(Some(path)).expect("fresh manager");
        let remaining = fresh_mgr.get_credentials("antigravity").await;
        assert_eq!(
            remaining.len(),
            1,
            "only 1 credential should survive on disk"
        );
        assert_eq!(remaining[0].label, "keep@gmail.com");
    }

    /// Holding the store lock blocks a usage persist instead of letting it slip past.
    ///
    /// Unix-only: the cross-process credential-store lock is `flock`, which Windows has no
    /// equivalent for in std; there the store is written atomically and without a lock.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn persist_state_waits_for_the_store_lock() {
        let path = temp_store_path();
        let mgr = Arc::new(CredentialManager::new(Some(path)).expect("manager"));
        mgr.add_credential("antigravity", "one@gmail.com", "key-1", false)
            .await
            .expect("add");

        // Holding the mutation lock must block a usage persist, not let it slip past.
        let held = mgr.acquire_store_lock().expect("lock");
        let for_persist = mgr.clone();
        let persist = tokio::spawn(async move { for_persist.persist_state().await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!persist.is_finished(), "persist ran without the store lock");

        drop(held);
        tokio::time::timeout(std::time::Duration::from_secs(5), persist)
            .await
            .expect("persist should finish once the lock is released")
            .expect("join");
    }

    /// Legacy stores hold one pool per alias (`opencode-zen`, `opencode-agent`) and per junk
    /// key (`opencode) [connected]`). Loading must fold them into the canonical pool, and
    /// writes under an alias must land there too — otherwise every picker grows a phantom
    /// `Custom (...)` provider per alias.
    #[tokio::test]
    async fn alias_and_junk_pools_fold_into_the_canonical_pool_on_load() {
        let path = temp_store_path();
        let mut legacy = LunaAuthStorage::default();
        legacy.providers.insert(
            "opencode".to_string(),
            ProviderAuthState {
                credentials: vec![cred("opencode-account", "sk-account", 1)],
                ..Default::default()
            },
        );
        legacy.providers.insert(
            "opencode-zen".to_string(),
            ProviderAuthState {
                credentials: vec![cred("opencode-agent-1", "sk-zen", 2)],
                ..Default::default()
            },
        );
        legacy.providers.insert(
            "opencode) [connected]".to_string(),
            ProviderAuthState {
                credentials: vec![cred("mahiru", "sk-junk", 3)],
                ..Default::default()
            },
        );
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&legacy).expect("serialize"),
        )
        .expect("write legacy store");

        let mgr = CredentialManager::new(Some(path.clone())).expect("manager");
        let loaded = mgr.get_loaded_providers().await;
        assert_eq!(loaded, vec!["opencode".to_string()], "{loaded:?}");

        // Every alias spelling reads the same folded pool.
        for spelling in ["opencode", "opencode-zen", "opencode-agent"] {
            assert_eq!(
                mgr.get_credentials(spelling).await.len(),
                3,
                "{spelling} must see the folded pool"
            );
        }

        // A write under an alias lands in the canonical pool, not in a new one.
        mgr.add_credential("opencode-local", "opencode-local-1", "sk-local", false)
            .await
            .expect("add under alias");
        let labels: Vec<String> = mgr
            .get_credentials("opencode")
            .await
            .iter()
            .map(|c| c.label.clone())
            .collect();
        assert!(
            labels.contains(&"opencode-local-1".to_string()),
            "{labels:?}"
        );
        assert_eq!(
            mgr.get_loaded_providers().await,
            vec!["opencode".to_string()]
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The free route reads the `opencode` pool when it has none of its own — but it spends the
    /// keyless free token out of that pool, not the pool's priority account key. The account key
    /// belongs to the `opencode` agent routes; sending it on the free route bills the account for
    /// models the free tier covers.
    #[tokio::test]
    async fn the_free_route_spends_the_free_token_not_the_shared_pools_account_key() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        mgr.add_credential("opencode", "opencode-free", "public", false)
            .await
            .expect("free token");
        mgr.add_credential("opencode", "opencode-account", "sk-account", true)
            .await
            .expect("account");
        // Import sets FillFirst, so the pool's priority row leads for the routes that read it.
        mgr.set_rotation_strategy("opencode", RotationStrategy::FillFirst)
            .await
            .expect("strategy");

        let secret = mgr
            .acquire_credential("opencode-free")
            .await
            .expect("free route acquires from the opencode pool");
        assert_eq!(
            secret.expose_secret(),
            "public",
            "the free route must send the keyless free token, not the account key"
        );

        // Only the free route is rerouted: the agent route keeps the priority account key.
        let secret = mgr
            .acquire_credential("opencode")
            .await
            .expect("account route acquires");
        assert_eq!(secret.expose_secret(), "sk-account");

        // An explicit credential id still resolves through the same fallback pool.
        let by_id = mgr
            .get_credential_secret_by_id("opencode-free", "opencode-account")
            .await
            .expect("by-id lookup follows the fallback pool");
        assert_eq!(by_id.expose_secret(), "sk-account");
    }

    /// A store that predates the free token (or one the user pruned) must still answer on the
    /// free route instead of reporting "no credentials", and a pool under the free id takes
    /// precedence over the shared one.
    #[tokio::test]
    async fn the_free_route_reads_the_opencode_pool_until_it_has_its_own() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        mgr.add_credential("opencode", "opencode-account", "sk-account", true)
            .await
            .expect("account");

        let secret = mgr
            .acquire_credential("opencode-free")
            .await
            .expect("no free token in the pool: the account key is what is left to send");
        assert_eq!(secret.expose_secret(), "sk-account");

        // A pool under the free id wins over the fallback pool.
        mgr.add_credential("opencode-free", "free-own", "sk-own", true)
            .await
            .expect("own pool");
        let secret = mgr
            .acquire_credential("opencode-free")
            .await
            .expect("own pool acquires");
        assert_eq!(secret.expose_secret(), "sk-own");
    }

    /// The free tier is metered: a 429 retires the token for the rest of the run, and the free
    /// route then hands the request to the account key rather than re-sending a throttled token.
    #[tokio::test]
    async fn a_retired_free_token_hands_the_free_route_to_the_account_key() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        mgr.add_credential("opencode", "opencode-free", "public", false)
            .await
            .expect("free token");
        mgr.add_credential("opencode", "opencode-account", "sk-account", true)
            .await
            .expect("account");

        assert!(
            mgr.mark_credential_failed("opencode-free", "public").await,
            "the rate-limited free token must be retired for this run"
        );
        let secret = mgr
            .acquire_credential("opencode-free")
            .await
            .expect("the account key answers once the free token is retired");
        assert_eq!(secret.expose_secret(), "sk-account");
    }

    /// Setting a strategy (or a priority) on the free id before OpenCode has credentials writes an
    /// empty pool entry for it. An empty entry is not a pool: it must not shadow the `opencode`
    /// pool the route reads, or naming the free id once would leave the route reporting "no
    /// credentials" for good.
    #[tokio::test]
    async fn an_empty_pool_under_the_free_id_does_not_strand_the_free_route() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        mgr.set_rotation_strategy("opencode-free", RotationStrategy::Never)
            .await
            .expect("strategy on the free id with no pool behind it");
        mgr.add_credential("opencode", "opencode-free", "public", false)
            .await
            .expect("free token");
        mgr.add_credential("opencode", "opencode-account", "sk-account", true)
            .await
            .expect("account");

        assert_eq!(
            mgr.get_rotation_strategy("opencode-free").await,
            mgr.get_rotation_strategy("opencode").await,
            "the free id reports the strategy of the pool its route reads"
        );
        assert!(
            mgr.set_priority_credential("opencode-free", "opencode-free")
                .await
                .expect("priority by the free id"),
            "the free id resolves to the pool that holds the credentials"
        );

        let secret = mgr
            .acquire_credential("opencode-free")
            .await
            .expect("the free token is still reachable");
        assert_eq!(secret.expose_secret(), "public");
    }

    /// Acquiring — and peeking — must not charge the credential: only a request the
    /// provider accepted counts, via `note_credential_success`. This was the mechanism
    /// behind "credential used up with no turns done": every failed attempt, retry, and
    /// discovery probe ticked `usage_count` before any outcome was known.
    #[tokio::test]
    async fn acquire_and_peek_do_not_count_usage_only_success_does() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        mgr.add_credential("openai", "first", "sk-11111", false)
            .await
            .expect("first");
        mgr.add_credential("openai", "second", "sk-22222", false)
            .await
            .expect("second");

        assert!(mgr.has_usable_credential("openai").await);
        let secret = mgr.acquire_credential("openai").await.expect("acquire");
        let counts: Vec<u64> = mgr
            .get_credentials("openai")
            .await
            .iter()
            .map(|c| c.usage_count)
            .collect();
        assert_eq!(
            counts,
            vec![0, 0],
            "neither peek nor acquire may tick usage"
        );

        mgr.note_credential_success("openai", secret.expose_secret())
            .await;
        let rows = mgr.get_credentials("openai").await;
        let total: u64 = rows.iter().map(|c| c.usage_count).sum();
        assert_eq!(total, 1, "one accepted request counts exactly once");
        assert!(
            rows.iter().any(|c| c.last_used.is_some()),
            "the successful credential records when it was used"
        );
    }

    #[tokio::test]
    async fn has_usable_credential_is_false_for_an_unknown_provider() {
        let mgr = CredentialManager::new(Some(temp_store_path())).expect("manager");
        assert!(!mgr.has_usable_credential("openai").await);
    }

    fn temp_store_path() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("luna-test-{}.json", uuid::Uuid::new_v4()));
        let _ = std::fs::remove_file(&path);
        path
    }
}

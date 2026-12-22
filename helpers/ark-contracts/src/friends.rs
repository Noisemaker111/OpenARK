//! Cluster-wide friends whitelist contract, atomic locked JSON store, blinded app pre-check,
//! and Steam-verified join decision engine shared by `arkfix`, `livemods`, `panel`, `ark-render`,
//! and `installer`.
//!
//! Security model:
//! - Entries are keyed exclusively by SteamID64 (`0x0110_0001_xxxx_xxxx`), never display name.
//! - Whitelist password bypass is ONLY evaluated after Steamworks (`OnClientApprove`) has
//!   cryptographically confirmed the connecting player's SteamID64.
//! - Removed friends remain recorded as `Removed` so a saved password in the app or plain ARK
//!   cannot re-admit them until an owner explicitly allows them again.
//! - Changing the server password never affects existing `Allowed` friends.
//! - If the list file is damaged or unreadable, the gate fails safe to stock password-only mode
//!   (never opens the server to strangers, never locks out password holders, never overwrites the
//!   damaged file).
use crate::kv::{json_escape, now_unix_s};
use crate::sha256::{Sha256, hex_lower};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Default shared cluster friends list file on the Linux game host (mode 0600).
pub const DEFAULT_FRIENDS_FILE: &str = "/srv/ark/friends.json";
/// Filename inside `ark_dir` (e.g. `/srv/ark/friends.json`).
pub const FRIENDS_FILE_NAME: &str = "friends.json";
/// Lock file beside `friends.json` for cross-process `flock` serialization across all 6 maps + panel.
pub const FRIENDS_LOCK_NAME: &str = "friends.lock";
/// Environment override for testmaps and offline tests.
pub const ENV_FRIENDS_FILE: &str = "ARKFIX_FRIENDS_FILE";
/// Steam `A2S_RULES` key advertising friends-list support and the non-secret blinding salt.
pub const ARKWL_A2S_KEY: &str = "ARKWL_s";

/// Exact UE4/ARK failure strings (preserves plain ARK and OpenARK client error handling).
pub const MSG_EMPTY_PASSWORD: &str = "Invalid Server Password(Empty Password Field).";
pub const MSG_WRONG_PASSWORD: &str = "Invalid Server Password.";
pub const MSG_REMOVED: &str =
    "You were removed from this server's friends list. Ask the server owner to allow you again.";
pub const MSG_INVALID_AUTH: &str = "Invalid authentication token.";
pub const MSG_SERVER_FULL: &str = "Server full.";

pub const FRIENDS_SCHEMA_VERSION: u32 = 1;

/// Steam64 individual account high-32 prefix (`k_EUniversePublic | k_EAccountTypeIndividual | instance 1`).
const STEAM64_HI: u64 = 0x0110_0001;

/// True when `id` is a valid public individual SteamID64 (`76561197960265729..=76561202255233023`).
#[inline]
pub const fn is_valid_steam64(id: u64) -> bool {
    (id >> 32) == STEAM64_HI && (id & 0xffff_ffff) != 0
}

/// Constant-time byte-slice equality so password comparisons do not leak length/prefix timing.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = (a.len() ^ b.len()) as u64;
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= u64::from(ba ^ bb);
    }
    diff == 0
}

/// Sanitizes a player display name (strips control chars, trims, caps at 64 chars).
pub fn sanitize_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Status of a player on the cluster friends list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum FriendStatus {
    Allowed,
    Removed,
}

impl FriendStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Removed => "removed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allowed" => Some(Self::Allowed),
            "removed" => Some(Self::Removed),
            _ => None,
        }
    }
}

/// One player record on the shared cluster friends list.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct FriendEntry {
    pub steam_id: u64,
    pub name: String,
    pub status: FriendStatus,
    pub added_at: u64,
    pub added_by: String,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub added_map: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub last_played_at: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub last_map: Option<String>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub removed_at: Option<u64>,
    #[cfg_attr(any(feature = "serde", test), serde(default))]
    pub removed_by: Option<String>,
}

/// Cluster-wide friends list shared across all maps and the web panel.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct FriendsList {
    pub version: u32,
    pub salt: String,
    pub entries: Vec<FriendEntry>,
}

impl Default for FriendsList {
    fn default() -> Self {
        Self::new()
    }
}

impl FriendsList {
    pub fn new() -> Self {
        Self {
            version: FRIENDS_SCHEMA_VERSION,
            salt: generate_salt(),
            entries: Vec::new(),
        }
    }

    pub fn find(&self, steam_id: u64) -> Option<&FriendEntry> {
        self.entries.iter().find(|e| e.steam_id == steam_id)
    }

    pub fn find_mut(&mut self, steam_id: u64) -> Option<&mut FriendEntry> {
        self.entries.iter_mut().find(|e| e.steam_id == steam_id)
    }

    /// Ensures a non-empty 16-hex-char blinding salt exists.
    pub fn ensure_salt(&mut self) -> bool {
        if valid_salt(&self.salt) {
            return false;
        }
        self.salt = generate_salt();
        true
    }

    /// Adds or re-allows a player (owner action or first-join auto-add).
    /// Returns `true` if the list was modified.
    pub fn upsert_allowed(
        &mut self,
        steam_id: u64,
        name: &str,
        added_by: &str,
        map: Option<&str>,
        now_unix: u64,
        touch_last_played: bool,
    ) -> Result<bool, String> {
        if !is_valid_steam64(steam_id) {
            return Err("invalid SteamID64".into());
        }
        let clean_name = sanitize_name(name);
        let clean_by = sanitize_name(added_by);
        let clean_map = map.map(sanitize_name).filter(|s| !s.is_empty());

        if let Some(entry) = self.find_mut(steam_id) {
            let mut changed = false;
            if entry.status != FriendStatus::Allowed {
                entry.status = FriendStatus::Allowed;
                entry.removed_at = None;
                entry.removed_by = None;
                entry.added_at = now_unix;
                entry.added_by = if clean_by.is_empty() { "owner".into() } else { clean_by };
                if clean_map.is_some() {
                    entry.added_map = clean_map.clone();
                }
                changed = true;
            }
            if !clean_name.is_empty() && entry.name != clean_name {
                entry.name = clean_name;
                changed = true;
            }
            if touch_last_played {
                if entry.last_played_at != Some(now_unix) {
                    entry.last_played_at = Some(now_unix);
                    changed = true;
                }
                if clean_map.is_some() && entry.last_map != clean_map {
                    entry.last_map = clean_map;
                    changed = true;
                }
            }
            return Ok(changed);
        }

        self.entries.push(FriendEntry {
            steam_id,
            name: if clean_name.is_empty() { steam_id.to_string() } else { clean_name },
            status: FriendStatus::Allowed,
            added_at: now_unix,
            added_by: if clean_by.is_empty() { "owner".into() } else { clean_by },
            added_map: clean_map.clone(),
            last_played_at: touch_last_played.then_some(now_unix),
            last_map: if touch_last_played { clean_map } else { None },
            removed_at: None,
            removed_by: None,
        });
        Ok(true)
    }

    /// Updates `last_played_at`, `last_map`, and latest display name for an already-`Allowed` friend.
    /// Never flips a `Removed` friend back to `Allowed`.
    pub fn touch_allowed_play(
        &mut self,
        steam_id: u64,
        name: &str,
        map: &str,
        now_unix: u64,
    ) -> bool {
        let Some(entry) = self.find_mut(steam_id) else {
            return false;
        };
        if entry.status != FriendStatus::Allowed {
            return false;
        }
        let mut changed = false;
        let clean_name = sanitize_name(name);
        if !clean_name.is_empty() && entry.name != clean_name {
            entry.name = clean_name;
            changed = true;
        }
        let clean_map = sanitize_name(map);
        if !clean_map.is_empty() && entry.last_map.as_deref() != Some(clean_map.as_str()) {
            entry.last_map = Some(clean_map);
            changed = true;
        }
        if entry.last_played_at != Some(now_unix) {
            entry.last_played_at = Some(now_unix);
            changed = true;
        }
        changed
    }

    /// Marks a friend as `Removed` (so a saved password cannot re-admit them until re-allowed).
    /// Returns `true` if an existing entry was transitioned to `Removed`.
    pub fn remove_friend(&mut self, steam_id: u64, removed_by: &str, now_unix: u64) -> bool {
        let Some(entry) = self.find_mut(steam_id) else {
            return false;
        };
        if entry.status == FriendStatus::Removed {
            return false;
        }
        entry.status = FriendStatus::Removed;
        entry.removed_at = Some(now_unix);
        let by = sanitize_name(removed_by);
        entry.removed_by = Some(if by.is_empty() { "owner".into() } else { by });
        true
    }

    /// Re-allows a previously `Removed` friend. Returns `true` if transitioned back to `Allowed`.
    pub fn allow_again(&mut self, steam_id: u64, allowed_by: &str, now_unix: u64) -> bool {
        let Some(entry) = self.find_mut(steam_id) else {
            return false;
        };
        if entry.status == FriendStatus::Allowed {
            return false;
        }
        entry.status = FriendStatus::Allowed;
        entry.removed_at = None;
        entry.removed_by = None;
        entry.added_at = now_unix;
        let by = sanitize_name(allowed_by);
        entry.added_by = if by.is_empty() { "owner".into() } else { by };
        true
    }

    /// Serializes to pretty deterministic JSON without requiring `serde_json`.
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(256 + self.entries.len() * 200);
        out.push_str("{\n");
        out.push_str(&format!("  \"version\": {},\n", self.version));
        out.push_str(&format!("  \"salt\": \"{}\",\n", json_escape(&self.salt)));
        out.push_str("  \"entries\": [");
        for (i, e) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("\n    {");
            out.push_str(&format!("\"steam_id\":{},", e.steam_id));
            out.push_str(&format!("\"name\":\"{}\",", json_escape(&e.name)));
            out.push_str(&format!("\"status\":\"{}\",", e.status.as_str()));
            out.push_str(&format!("\"added_at\":{},", e.added_at));
            out.push_str(&format!("\"added_by\":\"{}\",", json_escape(&e.added_by)));
            write_opt_str(&mut out, "added_map", e.added_map.as_deref(), true);
            write_opt_u64(&mut out, "last_played_at", e.last_played_at, true);
            write_opt_str(&mut out, "last_map", e.last_map.as_deref(), true);
            write_opt_u64(&mut out, "removed_at", e.removed_at, true);
            write_opt_str(&mut out, "removed_by", e.removed_by.as_deref(), false);
            out.push('}');
        }
        if !self.entries.is_empty() {
            out.push('\n');
            out.push_str("  ");
        }
        out.push_str("]\n}\n");
        out
    }

    /// Strict zero-dependency JSON parser. Rejects truncated, corrupt, or invalid-schema input
    /// so damaged files trigger fail-safe password fallback instead of silently emptying the list.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let mut p = JsonParser::new(raw);
        let val = p.parse_value()?;
        p.skip_ws();
        if !p.eof() {
            return Err("trailing characters after JSON object".into());
        }
        let obj = val.as_object().ok_or("root must be a JSON object")?;
        let version = obj
            .get("version")
            .and_then(JVal::as_u64)
            .ok_or("missing or invalid version")? as u32;
        if version != FRIENDS_SCHEMA_VERSION {
            return Err(format!("unsupported friends schema version {version}"));
        }
        let salt = obj
            .get("salt")
            .and_then(JVal::as_str)
            .ok_or("missing salt")?
            .to_string();
        if !valid_salt(&salt) {
            return Err("invalid salt format".into());
        }
        let arr = obj
            .get("entries")
            .and_then(JVal::as_array)
            .ok_or("missing entries array")?;
        let mut entries = Vec::with_capacity(arr.len());
        let mut seen = std::collections::HashSet::with_capacity(arr.len());
        for item in arr {
            let eo = item.as_object().ok_or("entry must be a JSON object")?;
            let steam_id = eo
                .get("steam_id")
                .and_then(JVal::as_u64)
                .ok_or("entry missing steam_id")?;
            if !is_valid_steam64(steam_id) {
                return Err(format!("invalid steam_id {steam_id}"));
            }
            if !seen.insert(steam_id) {
                return Err(format!("duplicate steam_id {steam_id}"));
            }
            let name = eo
                .get("name")
                .and_then(JVal::as_str)
                .ok_or("entry missing name")?
                .to_string();
            let status_s = eo
                .get("status")
                .and_then(JVal::as_str)
                .ok_or("entry missing status")?;
            let status = FriendStatus::parse(status_s)
                .ok_or_else(|| format!("unknown status '{status_s}'"))?;
            let added_at = eo
                .get("added_at")
                .and_then(JVal::as_u64)
                .ok_or("entry missing added_at")?;
            let added_by = eo
                .get("added_by")
                .and_then(JVal::as_str)
                .ok_or("entry missing added_by")?
                .to_string();
            let added_map = opt_str(eo.get("added_map"))?;
            let last_played_at = opt_u64(eo.get("last_played_at"))?;
            let last_map = opt_str(eo.get("last_map"))?;
            let removed_at = opt_u64(eo.get("removed_at"))?;
            let removed_by = opt_str(eo.get("removed_by"))?;
            entries.push(FriendEntry {
                steam_id,
                name,
                status,
                added_at,
                added_by,
                added_map,
                last_played_at,
                last_map,
                removed_at,
                removed_by,
            });
        }
        Ok(Self { version, salt, entries })
    }
}

fn write_opt_str(out: &mut String, key: &str, val: Option<&str>, comma: bool) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    match val {
        Some(s) => {
            out.push('"');
            out.push_str(&json_escape(s));
            out.push('"');
        }
        None => out.push_str("null"),
    }
    if comma {
        out.push(',');
    }
}

fn write_opt_u64(out: &mut String, key: &str, val: Option<u64>, comma: bool) {
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    match val {
        Some(n) => out.push_str(&n.to_string()),
        None => out.push_str("null"),
    }
    if comma {
        out.push(',');
    }
}

fn opt_str(v: Option<&JVal>) -> Result<Option<String>, String> {
    match v {
        None | Some(JVal::Null) => Ok(None),
        Some(JVal::Str(s)) => Ok(Some(s.clone())),
        _ => Err("expected string or null".into()),
    }
}

fn opt_u64(v: Option<&JVal>) -> Result<Option<u64>, String> {
    match v {
        None | Some(JVal::Null) => Ok(None),
        Some(JVal::Num(n)) => Ok(Some(*n)),
        _ => Err("expected integer or null".into()),
    }
}

/// True when `salt` is 16..=64 lowercase hex characters.
pub fn valid_salt(salt: &str) -> bool {
    (16..=64).contains(&salt.len())
        && salt.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Generates a 16-hex-char cluster salt from OS randomness (or high-entropy fallback).
pub fn generate_salt() -> String {
    let mut seed = [0u8; 32];
    let got_os = read_os_random(&mut seed);
    if !got_os {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let c = COUNTER.fetch_add(1, Ordering::Relaxed);
        let t = crate::kv::now_unix_ms();
        let pid = std::process::id();
        let mut h = Sha256::new();
        h.update(&t.to_le_bytes());
        h.update(&pid.to_le_bytes());
        h.update(&c.to_le_bytes());
        seed = h.finish_bytes();
    }
    hex_lower(&seed[..8])
}

#[cfg(unix)]
fn read_os_random(buf: &mut [u8]) -> bool {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .is_ok()
}

#[cfg(not(unix))]
fn read_os_random(_buf: &mut [u8]) -> bool {
    false
}

/// Outcome of loading `friends.json` from disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    /// File does not exist yet (valid empty initial state).
    Missing,
    /// File loaded and validated cleanly.
    Loaded(FriendsList),
    /// File exists but is unreadable, damaged, corrupt, or lock failed.
    Unreadable(String),
}

/// Resolves the shared friends list path (`ARKFIX_FRIENDS_FILE` override, else `/srv/ark/friends.json`).
pub fn resolve_friends_path() -> PathBuf {
    if let Ok(p) = std::env::var(ENV_FRIENDS_FILE) {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from(DEFAULT_FRIENDS_FILE)
}

fn lock_path_for(path: &Path) -> PathBuf {
    path.with_file_name(FRIENDS_LOCK_NAME)
}

#[cfg(target_os = "linux")]
struct FileLockGuard {
    fd: libc::c_int,
}

#[cfg(target_os = "linux")]
impl Drop for FileLockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.fd, libc::LOCK_UN);
            libc::close(self.fd);
        }
    }
}

#[cfg(target_os = "linux")]
fn acquire_lock(path: &Path, exclusive: bool) -> Result<FileLockGuard, String> {
    use std::ffi::CString;
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let lpath = lock_path_for(path);
    let cpath = CString::new(lpath.as_os_str().as_encoded_bytes())
        .map_err(|e| format!("invalid lock path: {e}"))?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC, 0o600) };
    if fd < 0 {
        return Err(format!("open lock {}: {}", lpath.display(), std::io::Error::last_os_error()));
    }
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    loop {
        let rc = unsafe { libc::flock(fd, op) };
        if rc == 0 {
            return Ok(FileLockGuard { fd });
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        unsafe { libc::close(fd) };
        return Err(format!("flock {}: {err}", lpath.display()));
    }
}

#[cfg(not(target_os = "linux"))]
struct FileLockGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(not(target_os = "linux"))]
fn acquire_lock(path: &Path, _exclusive: bool) -> Result<FileLockGuard, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _ = lock_path_for(path);
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(FileLockGuard { _guard: g })
}

fn write_private_atomic(path: &Path, body: &str) -> Result<(), String> {
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("friends.json");
    let tmp = path.with_file_name(format!(".{name}.tmp.{}.{seq}", std::process::id()));
    std::fs::write(&tmp, body.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), path.display())
    })
}

/// Loads `friends.json` under a shared lock. Distinguishes `Missing` vs `Unreadable` (corrupt/IO).
pub fn load_locked(path: &Path) -> LoadOutcome {
    let _guard = match acquire_lock(path, false) {
        Ok(g) => g,
        Err(e) => return LoadOutcome::Unreadable(e),
    };
    load_unlocked(path)
}

fn load_unlocked(path: &Path) -> LoadOutcome {
    match std::fs::read_to_string(path) {
        Ok(raw) => match FriendsList::from_json(&raw) {
            Ok(list) => LoadOutcome::Loaded(list),
            Err(e) => LoadOutcome::Unreadable(format!("corrupt {}: {e}", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => LoadOutcome::Missing,
        Err(e) => LoadOutcome::Unreadable(format!("read {}: {e}", path.display())),
    }
}

/// Runs an atomic read-modify-write under an exclusive lock (`flock(LOCK_EX)` on Linux).
/// Refuses to overwrite a damaged/unreadable file so owner data is never silently wiped.
pub fn update_locked<R, F>(path: &Path, f: F) -> Result<R, String>
where
    F: FnOnce(&mut FriendsList) -> Result<(bool, R), String>,
{
    let _guard = acquire_lock(path, true)?;
    let (mut list, was_missing) = match load_unlocked(path) {
        LoadOutcome::Loaded(l) => (l, false),
        LoadOutcome::Missing => (FriendsList::new(), true),
        LoadOutcome::Unreadable(e) => return Err(e),
    };
    let salt_fixed = list.ensure_salt();
    let (dirty, res) = f(&mut list)?;
    if dirty || salt_fixed || (was_missing && !list.entries.is_empty()) {
        write_private_atomic(path, &list.to_json())?;
    }
    Ok(res)
}

/// Ensures `friends.json` exists with a valid salt (creates an empty list if missing, preserves
/// existing valid list, and refuses to overwrite a damaged file).
pub fn ensure_initialized(path: &Path) -> Result<FriendsList, String> {
    let _guard = acquire_lock(path, true)?;
    match load_unlocked(path) {
        LoadOutcome::Loaded(mut list) => {
            if list.ensure_salt() {
                write_private_atomic(path, &list.to_json())?;
            }
            Ok(list)
        }
        LoadOutcome::Missing => {
            let list = FriendsList::new();
            write_private_atomic(path, &list.to_json())?;
            Ok(list)
        }
        LoadOutcome::Unreadable(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Pure Steam-verified join decision engine
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinAttempt<'a> {
    pub steam_id: u64,
    /// MUST only be `true` when Steamworks (`OnClientApprove`) cryptographically confirmed `steam_id`.
    pub steam_verified: bool,
    pub player_name: &'a str,
    pub submitted_password: &'a str,
    pub server_password: &'a str,
    pub map: &'a str,
    pub now_unix: u64,
    pub server_full: bool,
    /// True when the player bypasses MaxPlayers (e.g. `PlayersJoinNoCheckList.txt`).
    pub is_join_no_check: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllowKind {
    OpenServer,
    FriendWhitelisted,
    PasswordAutoAdded,
    PasswordFallbackUnreadableStore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectKind {
    ServerFull,
    InvalidAuth,
    RemovedFromFriends,
    EmptyPassword,
    WrongPassword,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinDecision {
    Allow {
        kind: AllowKind,
        auto_add: bool,
        touch_last_played: bool,
    },
    Reject {
        kind: RejectKind,
        message: &'static str,
    },
}

/// Decides whether an incoming connection may enter the server.
///
/// Key invariants:
/// 1. Full server rejects (unless capacity-exempt via `is_join_no_check`).
/// 2. Passwordless/open server allows as today.
/// 3. On any passworded server, unverified Steam identity is ALWAYS rejected with
///    `InvalidAuth` before consulting the friends list or password.
/// 4. If the friends list cannot be read (damaged/corrupt/IO error), falls back to exact
///    stock password checking (never opens to strangers, never locks out password holders).
/// 5. A `Removed` friend is ALWAYS rejected even if they submit the current password.
/// 6. An `Allowed` friend is ALWAYS allowed regardless of password (empty, old, or changed).
/// 7. A new verified player with the right password is allowed and marked `auto_add: true`.
pub fn decide_join(attempt: &JoinAttempt<'_>, store: &LoadOutcome) -> JoinDecision {
    if attempt.server_full && !attempt.is_join_no_check {
        return JoinDecision::Reject {
            kind: RejectKind::ServerFull,
            message: MSG_SERVER_FULL,
        };
    }

    if attempt.server_password.is_empty() {
        return JoinDecision::Allow {
            kind: AllowKind::OpenServer,
            auto_add: false,
            touch_last_played: false,
        };
    }

    if !attempt.steam_verified || !is_valid_steam64(attempt.steam_id) {
        return JoinDecision::Reject {
            kind: RejectKind::InvalidAuth,
            message: MSG_INVALID_AUTH,
        };
    }

    let check_pw = |fallback: bool| {
        if ct_eq(attempt.submitted_password.as_bytes(), attempt.server_password.as_bytes()) {
            JoinDecision::Allow {
                kind: if fallback {
                    AllowKind::PasswordFallbackUnreadableStore
                } else {
                    AllowKind::PasswordAutoAdded
                },
                auto_add: !fallback,
                touch_last_played: !fallback,
            }
        } else if attempt.submitted_password.is_empty() {
            JoinDecision::Reject {
                kind: RejectKind::EmptyPassword,
                message: MSG_EMPTY_PASSWORD,
            }
        } else {
            JoinDecision::Reject {
                kind: RejectKind::WrongPassword,
                message: MSG_WRONG_PASSWORD,
            }
        }
    };

    match store {
        LoadOutcome::Unreadable(_) => check_pw(true),
        LoadOutcome::Missing => check_pw(false),
        LoadOutcome::Loaded(list) => match list.find(attempt.steam_id) {
            Some(entry) if entry.status == FriendStatus::Removed => JoinDecision::Reject {
                kind: RejectKind::RemovedFromFriends,
                message: MSG_REMOVED,
            },
            Some(_) => JoinDecision::Allow {
                kind: AllowKind::FriendWhitelisted,
                auto_add: false,
                touch_last_played: true,
            },
            None => check_pw(false),
        },
    }
}

/// Evaluates `attempt` against `path` under an exclusive lock and atomically persists any
/// auto-add or `last_played_at` update so concurrent joins across maps or concurrent removals
/// on the site never race.
///
/// If `path` is damaged or unreadable, fails safe to stock password-only mode without modifying
/// the file on disk.
pub fn evaluate_and_commit_join(path: &Path, attempt: &JoinAttempt<'_>) -> JoinDecision {
    // Pre-checks that never need disk I/O.
    if attempt.server_full && !attempt.is_join_no_check {
        return JoinDecision::Reject {
            kind: RejectKind::ServerFull,
            message: MSG_SERVER_FULL,
        };
    }
    if attempt.server_password.is_empty() {
        return JoinDecision::Allow {
            kind: AllowKind::OpenServer,
            auto_add: false,
            touch_last_played: false,
        };
    }
    if !attempt.steam_verified || !is_valid_steam64(attempt.steam_id) {
        return JoinDecision::Reject {
            kind: RejectKind::InvalidAuth,
            message: MSG_INVALID_AUTH,
        };
    }

    let _guard = match acquire_lock(path, true) {
        Ok(g) => g,
        Err(e) => return decide_join(attempt, &LoadOutcome::Unreadable(e)),
    };
    let outcome = load_unlocked(path);
    let decision = decide_join(attempt, &outcome);

    if let JoinDecision::Allow { auto_add, touch_last_played, .. } = decision
        && (auto_add || touch_last_played)
    {
        let mut list = match outcome {
            LoadOutcome::Loaded(l) => l,
            LoadOutcome::Missing => FriendsList::new(),
            LoadOutcome::Unreadable(_) => return decision,
        };
        let salt_fixed = list.ensure_salt();
        let now = if attempt.now_unix > 0 { attempt.now_unix } else { now_unix_s() };
        let changed = if auto_add {
            list.upsert_allowed(
                attempt.steam_id,
                attempt.player_name,
                "password",
                Some(attempt.map),
                now,
                true,
            )
            .unwrap_or(false)
        } else {
            list.touch_allowed_play(attempt.steam_id, attempt.player_name, attempt.map, now)
        };
        if changed || salt_fixed {
            let _ = write_private_atomic(path, &list.to_json());
        }
    }

    decision
}

// ---------------------------------------------------------------------------
// ARK wire string parsers (mirrors stock AShooterGameSession::ApproveLogin)
// ---------------------------------------------------------------------------

/// Splits `UNetConnection::ClientResponse` (`<SteamID64>|<HexTicket>|||<Password>`) into
/// `(auth_token, password)`, matching stock `AShooterGameSession::ApproveLogin` (`0xec30a8`).
pub fn split_client_response_password(raw: &str) -> (&str, &str) {
    if let Some((tok, rest)) = raw.split_once("|||") {
        (tok, rest.trim_start_matches('|'))
    } else if let Some((tok, rest)) = raw.split_once("||") {
        (tok, rest.trim_start_matches('|'))
    } else {
        (raw, "")
    }
}

/// Extracts `Name=<player>` from ARK's `RequestURL` / `Options` (`?Name=Alice?SplitscreenCount=1`).
pub fn extract_options_player_name(options: &str) -> String {
    for part in options.split('?') {
        if let Some((k, v)) = part.split_once('=')
            && k.eq_ignore_ascii_case("Name")
        {
            return sanitize_name(v);
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// Blinded pre-join status check for the OpenARK app (zero raw SteamIDs on wire)
// ---------------------------------------------------------------------------

/// A2S_RULES advertisement (`ARKWL_s=v1|<salt>`). Contains ZERO player names, SteamIDs, or passwords.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
pub struct FriendsAdvertise {
    pub salt: String,
}

impl FriendsAdvertise {
    pub fn encode_a2s(&self) -> Option<String> {
        valid_salt(&self.salt).then(|| format!("v1|{}", self.salt))
    }

    pub fn decode_a2s(raw: &str) -> Option<Self> {
        let salt = raw.trim().strip_prefix("v1|")?;
        valid_salt(salt).then(|| Self { salt: salt.to_string() })
    }
}

/// Computes the blinded 64-hex-char SHA-256 token for `POST /api/friends/check`.
/// Neither the HTTP request nor reverse-proxy logs ever contain a raw SteamID64.
pub fn friend_check_token(salt: &str, steam_id: u64) -> String {
    let mut h = Sha256::new();
    h.update(b"openark-friends-check-v1:");
    h.update(salt.as_bytes());
    h.update(b":");
    h.update(steam_id.to_string().as_bytes());
    h.finish_hex()
}

/// True when `token` is a valid 64-char lowercase hex SHA-256 digest.
pub fn is_valid_check_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Response status for `POST /api/friends/check` (consumed by Ask 90's OpenARK app join screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(rename_all = "snake_case"))]
pub enum FriendCheckStatus {
    /// Player is on the friends list: launch straight in with no password prompt.
    Allowed,
    /// Player is not on the friends list yet: prompt once for the cluster password.
    PasswordRequired,
    /// Player was removed by the server owner: explain clearly, do not ask for password.
    Removed,
    /// Server has no password configured.
    Open,
    /// Friends list is unreachable or damaged: fall back to today's password flow.
    Unavailable,
}

impl FriendCheckStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::PasswordRequired => "password_required",
            Self::Removed => "removed",
            Self::Open => "open",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Evaluates a blinded check token against the loaded friends store.
pub fn check_blinded_token(
    store: &LoadOutcome,
    server_password_set: bool,
    token_hex: &str,
) -> FriendCheckStatus {
    if !server_password_set {
        return FriendCheckStatus::Open;
    }
    if !is_valid_check_token(token_hex) {
        return FriendCheckStatus::PasswordRequired;
    }
    match store {
        LoadOutcome::Unreadable(_) => FriendCheckStatus::Unavailable,
        LoadOutcome::Missing => FriendCheckStatus::PasswordRequired,
        LoadOutcome::Loaded(list) => {
            if !valid_salt(&list.salt) {
                return FriendCheckStatus::Unavailable;
            }
            for entry in &list.entries {
                let candidate = friend_check_token(&list.salt, entry.steam_id);
                if ct_eq(candidate.as_bytes(), token_hex.as_bytes()) {
                    return match entry.status {
                        FriendStatus::Allowed => FriendCheckStatus::Allowed,
                        FriendStatus::Removed => FriendCheckStatus::Removed,
                    };
                }
            }
            FriendCheckStatus::PasswordRequired
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal strict JSON parser (zero external deps so arkfix/livemods stay lean)
// ---------------------------------------------------------------------------

enum JVal {
    Null,
    Num(u64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(std::collections::BTreeMap<String, JVal>),
}

impl JVal {
    fn as_object(&self) -> Option<&std::collections::BTreeMap<String, JVal>> {
        match self {
            Self::Obj(m) => Some(m),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[JVal]> {
        match self {
            Self::Arr(v) => Some(v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), i: 0 }
    }
    fn eof(&self) -> bool {
        self.i >= self.b.len()
    }
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn parse_value(&mut self) -> Result<JVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JVal::Str),
            Some(b'n') => self.parse_null(),
            Some(b'0'..=b'9') => self.parse_u64().map(JVal::Num),
            Some(c) => Err(format!("unexpected byte '{}' at {}", c as char, self.i)),
            None => Err("unexpected EOF".into()),
        }
    }
    fn parse_null(&mut self) -> Result<JVal, String> {
        if self.b[self.i..].starts_with(b"null") {
            self.i += 4;
            Ok(JVal::Null)
        } else {
            Err(format!("invalid literal at {}", self.i))
        }
    }
    fn parse_u64(&mut self) -> Result<u64, String> {
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).map_err(|_| "bad utf8")?;
        s.parse::<u64>().map_err(|e| format!("invalid integer '{s}': {e}"))
    }
    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at {}", self.i));
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            if c == b'"' {
                return Ok(out);
            }
            if c == b'\\' {
                if self.i >= self.b.len() {
                    return Err("unterminated escape".into());
                }
                let esc = self.b[self.i];
                self.i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if self.i + 4 > self.b.len() {
                            return Err("truncated \\u escape".into());
                        }
                        let hex = std::str::from_utf8(&self.b[self.i..self.i + 4])
                            .map_err(|_| "bad \\u hex")?;
                        self.i += 4;
                        let code = u32::from_str_radix(hex, 16).map_err(|_| "invalid \\u hex")?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    other => return Err(format!("unknown escape \\{}", other as char)),
                }
            } else if c < 0x20 {
                return Err(format!("unescaped control char 0x{c:02x}"));
            } else {
                // Multi-byte UTF-8 sequence.
                let start = self.i - 1;
                let width = if c < 0x80 {
                    1
                } else if c & 0xE0 == 0xC0 {
                    2
                } else if c & 0xF0 == 0xE0 {
                    3
                } else if c & 0xF8 == 0xF0 {
                    4
                } else {
                    return Err("invalid utf8 lead byte".into());
                };
                if start + width > self.b.len() {
                    return Err("truncated utf8 sequence".into());
                }
                let ch_str = std::str::from_utf8(&self.b[start..start + width])
                    .map_err(|_| "invalid utf8 sequence")?;
                out.push_str(ch_str);
                self.i = start + width;
            }
        }
        Err("unterminated string".into())
    }
    fn parse_array(&mut self) -> Result<JVal, String> {
        self.i += 1; // '['
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(JVal::Arr(arr));
        }
        loop {
            arr.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(JVal::Arr(arr));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.i)),
            }
        }
    }
    fn parse_object(&mut self) -> Result<JVal, String> {
        self.i += 1; // '{'
        let mut map = std::collections::BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(JVal::Obj(map));
        }
        loop {
            self.skip_ws();
            let k = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at {}", self.i));
            }
            self.i += 1;
            let v = self.parse_value()?;
            map.insert(k, v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(JVal::Obj(map));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.i)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: [&str; 6] = [
        "TheIsland",
        "Ragnarok",
        "Aberration_P",
        "Extinction",
        "Genesis",
        "Gen2",
    ];

    fn sid(n: u32) -> u64 {
        (STEAM64_HI << 32) | u64::from(n)
    }

    fn tmp_friends_path(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let k = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("openark-friends-{tag}-{}-{k}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(FRIENDS_FILE_NAME)
    }

    #[test]
    fn json_roundtrip_and_strict_corruption_rejection() {
        let mut list = FriendsList::new();
        list.upsert_allowed(sid(101), "Alice \"Ace\"\n", "password", Some("TheIsland"), 1_700_000_001, true).unwrap();
        list.upsert_allowed(sid(102), "Bob_🎮", "Owner", None, 1_700_000_002, false).unwrap();
        list.remove_friend(sid(102), "Owner", 1_700_000_050);

        let raw = list.to_json();
        let parsed = FriendsList::from_json(&raw).expect("valid json must parse");
        assert_eq!(parsed, list);

        // Serde compatibility check (panel uses serde on the same file).
        let serde_parsed: FriendsList = serde_json::from_str(&raw).expect("serde must parse our json");
        assert_eq!(serde_parsed, list);

        // Corrupt / truncated / wrong-version / duplicate-id payloads must all fail strictly.
        for bad in [
            "",
            "{",
            "[]",
            r#"{"version":99,"salt":"0123456789abcdef","entries":[]}"#,
            r#"{"version":1,"salt":"bad","entries":[]}"#,
            r#"{"version":1,"salt":"0123456789abcdef","entries":[{"steam_id":123,"name":"x","status":"allowed","added_at":1,"added_by":"p"}]}"#,
            &raw[..raw.len() - 5],
        ] {
            assert!(FriendsList::from_json(bad).is_err(), "must reject corrupt input: {bad:?}");
        }
    }

    #[test]
    fn wire_parsers_match_stock_approve_login() {
        assert_eq!(split_client_response_password("76561198000000001|deadbeef|||my-pass"), ("76561198000000001|deadbeef", "my-pass"));
        assert_eq!(split_client_response_password("76561198000000001|deadbeef||||my-pass"), ("76561198000000001|deadbeef", "my-pass"));
        assert_eq!(split_client_response_password("76561198000000001|deadbeef||my-pass"), ("76561198000000001|deadbeef", "my-pass"));
        assert_eq!(split_client_response_password("76561198000000001|deadbeef"), ("76561198000000001|deadbeef", ""));
        assert_eq!(extract_options_player_name("?Name=SurvivorOne?SplitscreenCount=1"), "SurvivorOne");
        assert_eq!(extract_options_player_name("?SplitscreenCount=1"), "");
    }

    /// Full multi-map cluster simulator with adversarial attackers:
    /// - First join with password auto-adds across all 6 maps
    /// - Subsequent joins on any of the 6 maps succeed without password
    /// - Attacker copying a friend's exact name (different verified SteamID) -> REJECTED
    /// - Attacker forging a friend's SteamID with missing/invalid/replayed Steam ticket -> REJECTED
    /// - Attacker forging a friend's SteamID even WITH the right password -> REJECTED
    /// - Removed friend attempting rejoin WITH saved password -> REJECTED until owner allows again
    /// - Password change does NOT throw existing friends off the list
    /// - Full server rejects with clear ServerFull (while join-no-check bypasses capacity)
    /// - Damaged/corrupt/unreadable friends list falls back to stock password mode (0 strangers in,
    ///   0 password-holders locked out, damaged file never overwritten)
    #[test]
    fn cluster_simulator_adversarial_and_all_join_modes() {
        let path = tmp_friends_path("cluster-sim");
        let mut server_pw = "ClusterPass-One".to_string();

        let alice = sid(1001);
        let bob = sid(1002);
        let carol_preadded = sid(1003);
        let attacker_name_copy = sid(9001);
        let attacker_stranger = sid(9002);

        // 0. Owner pre-adds Carol ahead of time on the site.
        ensure_initialized(&path).unwrap();
        update_locked(&path, |l| {
            let ch = l.upsert_allowed(carol_preadded, "Carol", "Owner", None, 1000, false)?;
            Ok((ch, ()))
        })
        .unwrap();

        // Carol joins Gen2 with NO password on her very first join -> ALLOWED!
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: carol_preadded,
                steam_verified: true,
                player_name: "Carol",
                submitted_password: "",
                server_password: &server_pw,
                map: "Gen2",
                now_unix: 1010,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(
            d,
            JoinDecision::Allow { kind: AllowKind::FriendWhitelisted, auto_add: false, touch_last_played: true }
        );

        // 1. Alice joins TheIsland with wrong password -> REJECTED.
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: alice,
                steam_verified: true,
                player_name: "Alice",
                submitted_password: "wrong",
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1020,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(d, JoinDecision::Reject { kind: RejectKind::WrongPassword, message: MSG_WRONG_PASSWORD });

        // 2. Alice joins TheIsland with empty password -> REJECTED.
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: alice,
                steam_verified: true,
                player_name: "Alice",
                submitted_password: "",
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1021,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(d, JoinDecision::Reject { kind: RejectKind::EmptyPassword, message: MSG_EMPTY_PASSWORD });

        // 3. Alice joins TheIsland with the right password ONCE -> ALLOWED + AUTO-ADDED for all 6 maps!
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: alice,
                steam_verified: true,
                player_name: "Alice",
                submitted_password: &server_pw,
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1025,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(
            d,
            JoinDecision::Allow { kind: AllowKind::PasswordAutoAdded, auto_add: true, touch_last_played: true }
        );

        // 4. Alice now joins ALL 6 maps (including obelisk transfers & crash reconnects) with NO password!
        for (i, map) in MAPS.iter().enumerate() {
            let d = evaluate_and_commit_join(
                &path,
                &JoinAttempt {
                    steam_id: alice,
                    steam_verified: true,
                    player_name: "AliceRenamed", // Steam display name changed!
                    submitted_password: "",
                    server_password: &server_pw,
                    map,
                    now_unix: 1030 + i as u64,
                    server_full: false,
                    is_join_no_check: false,
                },
            );
            assert_eq!(
                d,
                JoinDecision::Allow { kind: AllowKind::FriendWhitelisted, auto_add: false, touch_last_played: true },
                "Alice must join {map} without password"
            );
        }

        // 5. ATTACK: Stranger copies Alice's exact display name ("AliceRenamed" / "Alice") with their own real Steam ticket -> REJECTED!
        for stolen_name in ["Alice", "AliceRenamed", "Carol"] {
            let d = evaluate_and_commit_join(
                &path,
                &JoinAttempt {
                    steam_id: attacker_name_copy,
                    steam_verified: true,
                    player_name: stolen_name,
                    submitted_password: "",
                    server_password: &server_pw,
                    map: "Ragnarok",
                    now_unix: 1050,
                    server_full: false,
                    is_join_no_check: false,
                },
            );
            assert_eq!(d, JoinDecision::Reject { kind: RejectKind::EmptyPassword, message: MSG_EMPTY_PASSWORD });
        }

        // 6. ATTACK: Faked/spoofed SteamID claiming to be Alice with missing/replayed/invalid Steam ticket -> REJECTED (even with right password)!
        for pw in ["", "wrong", server_pw.as_str()] {
            let d = evaluate_and_commit_join(
                &path,
                &JoinAttempt {
                    steam_id: alice,
                    steam_verified: false, // Steam ticket failed / replayed / missing!
                    player_name: "Alice",
                    submitted_password: pw,
                    server_password: &server_pw,
                    map: "TheIsland",
                    now_unix: 1060,
                    server_full: false,
                    is_join_no_check: false,
                },
            );
            assert_eq!(d, JoinDecision::Reject { kind: RejectKind::InvalidAuth, message: MSG_INVALID_AUTH });
        }

        // 7. Bob joins with password, gets auto-added, then Owner REMOVES Bob.
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: bob,
                steam_verified: true,
                player_name: "Bob",
                submitted_password: &server_pw,
                server_password: &server_pw,
                map: "Aberration_P",
                now_unix: 1070,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(d, JoinDecision::Allow { kind: AllowKind::PasswordAutoAdded, auto_add: true, touch_last_played: true });
        update_locked(&path, |l| Ok((l.remove_friend(bob, "Owner", 1080), ()))).unwrap();

        // Bob tries to rejoin on EVERY map WITH his app's saved password AND without password -> REJECTED!
        for map in MAPS {
            for pw in [server_pw.as_str(), ""] {
                let d = evaluate_and_commit_join(
                    &path,
                    &JoinAttempt {
                        steam_id: bob,
                        steam_verified: true,
                        player_name: "Bob",
                        submitted_password: pw,
                        server_password: &server_pw,
                        map,
                        now_unix: 1090,
                        server_full: false,
                        is_join_no_check: false,
                    },
                );
                assert_eq!(d, JoinDecision::Reject { kind: RejectKind::RemovedFromFriends, message: MSG_REMOVED });
            }
        }

        // Owner explicitly allows Bob again -> Bob can join without password!
        update_locked(&path, |l| Ok((l.allow_again(bob, "Owner", 1100), ()))).unwrap();
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: bob,
                steam_verified: true,
                player_name: "Bob",
                submitted_password: "",
                server_password: &server_pw,
                map: "Extinction",
                now_unix: 1110,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(d, JoinDecision::Allow { kind: AllowKind::FriendWhitelisted, auto_add: false, touch_last_played: true });

        // 8. Owner changes the cluster password -> Alice, Bob, Carol ALL stay allowed with no password (or stale saved password)!
        server_pw = "BrandNewPassword-2026".into();
        for (id, pw) in [(alice, ""), (bob, "ClusterPass-One"), (carol_preadded, "")] {
            let d = evaluate_and_commit_join(
                &path,
                &JoinAttempt {
                    steam_id: id,
                    steam_verified: true,
                    player_name: "Friend",
                    submitted_password: pw,
                    server_password: &server_pw,
                    map: "Genesis",
                    now_unix: 1120,
                    server_full: false,
                    is_join_no_check: false,
                },
            );
            assert_eq!(d, JoinDecision::Allow { kind: AllowKind::FriendWhitelisted, auto_add: false, touch_last_played: true });
        }
        // Old password no longer lets strangers in!
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: attacker_stranger,
                steam_verified: true,
                player_name: "Stranger",
                submitted_password: "ClusterPass-One",
                server_password: &server_pw,
                map: "Genesis",
                now_unix: 1121,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(d, JoinDecision::Reject { kind: RejectKind::WrongPassword, message: MSG_WRONG_PASSWORD });

        // 9. Full server -> clear ServerFull reason; join-no-check bypasses capacity.
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: alice,
                steam_verified: true,
                player_name: "Alice",
                submitted_password: "",
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1130,
                server_full: true,
                is_join_no_check: false,
            },
        );
        assert_eq!(d, JoinDecision::Reject { kind: RejectKind::ServerFull, message: MSG_SERVER_FULL });
        let d = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: alice,
                steam_verified: true,
                player_name: "Alice",
                submitted_password: "",
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1131,
                server_full: true,
                is_join_no_check: true,
            },
        );
        assert_eq!(d, JoinDecision::Allow { kind: AllowKind::FriendWhitelisted, auto_add: false, touch_last_played: true });

        // 10. Damaged / corrupt friends.json -> fail-safe stock password fallback (never opens to strangers,
        //     never locks out password holders, never clobbers the damaged file).
        std::fs::write(&path, "{damaged json!!!").unwrap();
        let d_stranger = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: attacker_stranger,
                steam_verified: true,
                player_name: "Stranger",
                submitted_password: "",
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1140,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(d_stranger, JoinDecision::Reject { kind: RejectKind::EmptyPassword, message: MSG_EMPTY_PASSWORD });

        let d_pw = evaluate_and_commit_join(
            &path,
            &JoinAttempt {
                steam_id: alice,
                steam_verified: true,
                player_name: "Alice",
                submitted_password: &server_pw,
                server_password: &server_pw,
                map: "TheIsland",
                now_unix: 1141,
                server_full: false,
                is_join_no_check: false,
            },
        );
        assert_eq!(
            d_pw,
            JoinDecision::Allow { kind: AllowKind::PasswordFallbackUnreadableStore, auto_add: false, touch_last_played: false }
        );
        // Damaged file must remain intact on disk for owner recovery!
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{damaged json!!!");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Randomized/held-out multi-player, multi-map, concurrent stress simulation:
    /// 40 varied players + 20 attackers across all 6 maps with concurrent threads, password rotations,
    /// removals, re-allows, copied names, spoofed tickets, and blinded app pre-checks.
    /// Strict oracle invariant: ZERO strangers ever admitted, ZERO eligible friends ever locked out.
    #[test]
    fn held_out_randomized_concurrent_cluster_simulation() {
        let path = tmp_friends_path("stress-sim");
        ensure_initialized(&path).unwrap();

        // Concurrent two-map joins at the exact same instant (8 threads across all 6 maps).
        let pw = "SyncPass-99";
        let handles: Vec<_> = (0..16u32)
            .map(|i| {
                let p = path.clone();
                std::thread::spawn(move || {
                    let map = MAPS[(i as usize) % MAPS.len()];
                    let res = evaluate_and_commit_join(
                        &p,
                        &JoinAttempt {
                            steam_id: sid(2000 + i),
                            steam_verified: true,
                            player_name: &format!("Friend{i}"),
                            submitted_password: pw,
                            server_password: pw,
                            map,
                            now_unix: 2000 + u64::from(i),
                            server_full: false,
                            is_join_no_check: false,
                        },
                    );
                    assert!(matches!(res, JoinDecision::Allow { .. }), "concurrent friend {i} failed: {res:?}");
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let LoadOutcome::Loaded(after_concurrent) = load_locked(&path) else {
            panic!("store must remain valid after concurrent multi-map writes");
        };
        assert_eq!(after_concurrent.entries.len(), 16, "zero lost writes across concurrent joins");

        // Now run 250 deterministic pseudo-random events across 60 identities (30 friends, 30 attackers)
        // checking an independent ground-truth model at every single step.
        let mut model: std::collections::BTreeMap<u64, FriendStatus> = (0..16u32)
            .map(|i| (sid(2000 + i), FriendStatus::Allowed))
            .collect();
        let mut cur_pw = pw.to_string();
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
        let next_u64 = |state: &mut u64| -> u64 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            *state
        };

        for step in 0..250u64 {
            let roll = next_u64(&mut rng) % 100;
            let map = MAPS[(next_u64(&mut rng) as usize) % MAPS.len()];
            let now = 3000 + step;

            if roll < 10 {
                // Rotate server password: existing friends stay allowed.
                cur_pw = format!("RotatedPw-{step}");
                continue;
            }
            if roll < 22 {
                // Owner adds a pre-approved friend or removes / re-allows someone.
                let idx = (next_u64(&mut rng) % 30) as u32;
                let id = sid(2000 + idx);
                let action = next_u64(&mut rng) % 3;
                match action {
                    0 => {
                        update_locked(&path, |l| {
                            Ok((l.upsert_allowed(id, &format!("Friend{idx}"), "Owner", None, now, false)?, ()))
                        })
                        .unwrap();
                        model.insert(id, FriendStatus::Allowed);
                    }
                    1 => {
                        let changed = update_locked(&path, |l| {
                            let c = l.remove_friend(id, "Owner", now);
                            Ok((c, c))
                        })
                        .unwrap();
                        if model.get(&id) == Some(&FriendStatus::Allowed) {
                            assert!(changed);
                            model.insert(id, FriendStatus::Removed);
                        }
                    }
                    _ => {
                        let changed = update_locked(&path, |l| {
                            let c = l.allow_again(id, "Owner", now);
                            Ok((c, c))
                        })
                        .unwrap();
                        if model.get(&id) == Some(&FriendStatus::Removed) {
                            assert!(changed);
                            model.insert(id, FriendStatus::Allowed);
                        }
                    }
                }
                continue;
            }

            // Pick a player or attacker.
            let is_attacker = roll >= 60;
            let (steam_id, steam_verified, name, submitted_pw) = if is_attacker {
                let kind = next_u64(&mut rng) % 4;
                match kind {
                    // Copied name of a real friend, attacker's own verified SteamID, no/wrong password.
                    0 => (sid(5000 + (next_u64(&mut rng) % 30) as u32), true, "Friend0".to_string(), String::new()),
                    // Spoofed friend's SteamID with bad/replayed/missing Steam ticket, even with right password.
                    1 => (sid(2000 + (next_u64(&mut rng) % 30) as u32), false, "Friend0".to_string(), cur_pw.clone()),
                    // Invalid SteamID64 (0 or non-individual).
                    2 => (0, true, "Ghost".to_string(), cur_pw.clone()),
                    // Stranger with wrong password.
                    _ => (sid(5000 + (next_u64(&mut rng) % 30) as u32), true, "Rando".to_string(), "wrong-pw".to_string()),
                }
            } else {
                let idx = (next_u64(&mut rng) % 30) as u32;
                let id = sid(2000 + idx);
                let has_pw = match model.get(&id) {
                    Some(FriendStatus::Allowed) => false, // whitelisted friend joins without password!
                    Some(FriendStatus::Removed) => true,  // removed friend tries with saved password!
                    None => (next_u64(&mut rng) % 2) == 0, // half first-joins supply right password, half blank
                };
                (
                    id,
                    true,
                    format!("Friend{idx}_v{step}"),
                    if has_pw { cur_pw.clone() } else { String::new() },
                )
            };

            let decision = evaluate_and_commit_join(
                &path,
                &JoinAttempt {
                    steam_id,
                    steam_verified,
                    player_name: &name,
                    submitted_password: &submitted_pw,
                    server_password: &cur_pw,
                    map,
                    now_unix: now,
                    server_full: false,
                    is_join_no_check: false,
                },
            );

            // Verify against independent oracle!
            if !steam_verified || !is_valid_steam64(steam_id) {
                assert_eq!(decision, JoinDecision::Reject { kind: RejectKind::InvalidAuth, message: MSG_INVALID_AUTH });
            } else {
                match model.get(&steam_id) {
                    Some(FriendStatus::Removed) => {
                        assert_eq!(
                            decision,
                            JoinDecision::Reject { kind: RejectKind::RemovedFromFriends, message: MSG_REMOVED },
                            "removed player must NEVER get back in even with password"
                        );
                    }
                    Some(FriendStatus::Allowed) => {
                        assert!(
                            matches!(decision, JoinDecision::Allow { kind: AllowKind::FriendWhitelisted, .. }),
                            "allowed friend must NEVER be locked out: {decision:?}"
                        );
                    }
                    None => {
                        if submitted_pw == cur_pw {
                            assert!(
                                matches!(decision, JoinDecision::Allow { kind: AllowKind::PasswordAutoAdded, auto_add: true, .. }),
                                "first join with right password must auto-add"
                            );
                            model.insert(steam_id, FriendStatus::Allowed);
                        } else {
                            assert!(
                                matches!(decision, JoinDecision::Reject { kind: RejectKind::EmptyPassword | RejectKind::WrongPassword, .. }),
                                "stranger without password must NEVER get in: {decision:?}"
                            );
                        }
                    }
                }
            }

            // Also verify blinded app pre-check agrees with the oracle for every valid SteamID!
            if is_valid_steam64(steam_id) {
                let outcome = load_locked(&path);
                if let LoadOutcome::Loaded(ref list) = outcome {
                    let tok = friend_check_token(&list.salt, steam_id);
                    let status = check_blinded_token(&outcome, true, &tok);
                    let expected = match model.get(&steam_id) {
                        Some(FriendStatus::Allowed) => FriendCheckStatus::Allowed,
                        Some(FriendStatus::Removed) => FriendCheckStatus::Removed,
                        None => FriendCheckStatus::PasswordRequired,
                    };
                    assert_eq!(status, expected, "blinded check mismatch for {steam_id}");
                }
            }
        }

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a2s_advertise_and_blinded_check_never_leak_raw_steam_ids() {
        let mut list = FriendsList::new();
        let friend = sid(777);
        let removed = sid(888);
        let stranger = sid(999);
        list.upsert_allowed(friend, "Pal", "password", Some("TheIsland"), 10, true).unwrap();
        list.upsert_allowed(removed, "ExPal", "password", Some("TheIsland"), 11, true).unwrap();
        list.remove_friend(removed, "Owner", 12);

        let adv = FriendsAdvertise { salt: list.salt.clone() };
        let encoded = adv.encode_a2s().unwrap();
        assert!(encoded.starts_with("v1|"));
        assert!(!encoded.contains(&friend.to_string()));
        assert_eq!(FriendsAdvertise::decode_a2s(&encoded), Some(adv));

        let tok_friend = friend_check_token(&list.salt, friend);
        let tok_removed = friend_check_token(&list.salt, removed);
        let tok_stranger = friend_check_token(&list.salt, stranger);
        assert!(is_valid_check_token(&tok_friend));
        assert!(!tok_friend.contains(&friend.to_string()));

        let loaded = LoadOutcome::Loaded(list);
        assert_eq!(check_blinded_token(&loaded, true, &tok_friend), FriendCheckStatus::Allowed);
        assert_eq!(check_blinded_token(&loaded, true, &tok_removed), FriendCheckStatus::Removed);
        assert_eq!(check_blinded_token(&loaded, true, &tok_stranger), FriendCheckStatus::PasswordRequired);
        assert_eq!(check_blinded_token(&loaded, false, &tok_stranger), FriendCheckStatus::Open);
        assert_eq!(check_blinded_token(&LoadOutcome::Unreadable("boom".into()), true, &tok_friend), FriendCheckStatus::Unavailable);
    }
}

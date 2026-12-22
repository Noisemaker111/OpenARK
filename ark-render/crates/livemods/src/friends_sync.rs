//! Cluster friends-list A2S salt advertisement and OpenARK client status notification in `liblivemods.so`.
//!
//! - Periodically reads the non-secret cluster blinding salt from `friends.json` (never player
//!   names, SteamIDs, or passwords) and publishes `ARKWL_s=v1|<salt>` via Steam `A2S_RULES`.
//! - When an OpenARK-capable client sends `arkmods hello`, notifies it of `friends_status allowed`
//!   if its SteamID64 is `Allowed` in `friends.json`.
//! - Hot-swap safe: 0 threads, 0 extra fds, clean reset in `deactivate()`.

use ark_contracts::friends::{
    FriendStatus, FriendsAdvertise, LoadOutcome, load_locked, resolve_friends_path,
};
#[cfg(target_os = "linux")]
use ark_contracts::friends::ARKWL_A2S_KEY;
#[cfg(target_os = "linux")]
use ark_contracts::paths::is_prod_map;
use std::path::Path;
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const REFRESH_EVERY: Duration = Duration::from_secs(5);

static CURRENT_A2S: Mutex<Option<String>> = Mutex::new(None);

#[cfg(target_os = "linux")]
thread_local! {
    static LAST_REFRESH: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static FORCE_REFRESH_PASSES: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Computes the `ARKWL_s` A2S value (`v1|<salt>`) from a loaded friends store.
/// Never includes player names, SteamIDs, or passwords.
pub fn compute_a2s_value(store: &LoadOutcome) -> Option<String> {
    match store {
        LoadOutcome::Loaded(list) => FriendsAdvertise { salt: list.salt.clone() }.encode_a2s(),
        LoadOutcome::Missing | LoadOutcome::Unreadable(_) => None,
    }
}

/// Computes the `arkmods` client status command for a connecting OpenARK client.
pub fn client_status_cmd(store: &LoadOutcome, steam_id: u64) -> Option<&'static str> {
    match store {
        LoadOutcome::Loaded(list) => match list.find(steam_id) {
            Some(e) if e.status == FriendStatus::Allowed => Some("friends_status allowed"),
            _ => None,
        },
        LoadOutcome::Missing | LoadOutcome::Unreadable(_) => None,
    }
}

/// Returns the currently advertised `ARKWL_s` payload, if active.
pub fn current_a2s() -> Option<String> {
    CURRENT_A2S.lock().ok().and_then(|g| g.clone())
}

/// Resets module state cleanly before `liblivemods.so` hot-swap.
pub fn deactivate() {
    if let Ok(mut g) = CURRENT_A2S.lock() {
        *g = None;
    }
    #[cfg(target_os = "linux")]
    {
        LAST_REFRESH.with(|c| c.set(None));
        FORCE_REFRESH_PASSES.with(|c| c.set(0));
    }
}

/// Re-asserts `ARKWL_s` after `UpdatePublishedSession` / `ClearAllKeyValues`.
#[cfg(target_os = "linux")]
pub fn force_refresh() -> bool {
    let Some(val) = current_a2s() else {
        return false;
    };
    FORCE_REFRESH_PASSES.with(|c| c.set(10));
    let ok = ark_server_abi::steam::set_key_value(ARKWL_A2S_KEY, &val);
    LAST_REFRESH.with(|c| c.set(Some(Instant::now())));
    ok
}

/// Sends `friends_status allowed` to an OpenARK client after `arkmods hello` if whitelisted.
#[cfg(target_os = "linux")]
pub fn sync_player(state_dir: &Path, p: crate::players::Player) -> bool {
    if !enabled_for(state_dir) {
        return false;
    }
    let sid = crate::players::steam_id(p);
    if sid == 0 {
        return false;
    }
    let outcome = load_locked(&resolve_friends_path());
    if let Some(cmd) = client_status_cmd(&outcome, sid) {
        return crate::players::send(p, cmd);
    }
    false
}

#[cfg(target_os = "linux")]
fn enabled_for(state_dir: &Path) -> bool {
    std::env::var(ark_contracts::friends::ENV_FRIENDS_FILE)
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        || is_prod_map(Some(state_dir))
}

/// 100 ms periodic pass (reads disk at most once every 5 s).
#[cfg(target_os = "linux")]
pub fn tick(state_dir: &Path) {
    if !enabled_for(state_dir) {
        return;
    }
    let now = Instant::now();
    let forced = FORCE_REFRESH_PASSES.with(|c| {
        let n = c.get();
        if n > 0 {
            c.set(n - 1);
            true
        } else {
            false
        }
    });
    let due = forced
        || LAST_REFRESH.with(|c| c.get().is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY));
    if !due {
        return;
    }
    LAST_REFRESH.with(|c| c.set(Some(now)));

    let outcome = load_locked(&resolve_friends_path());
    let next = compute_a2s_value(&outcome);
    if let Ok(mut g) = CURRENT_A2S.lock() {
        *g = next.clone();
    }
    if let Some(val) = next {
        let _ = ark_server_abi::steam::set_key_value(ARKWL_A2S_KEY, &val);
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
pub fn tick(_state_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::friends::FriendsList;

    #[test]
    fn a2s_value_contains_only_version_and_salt_never_pii() {
        let mut list = FriendsList::new();
        list.salt = "0123456789abcdef".into();
        list.upsert_allowed(76561198000000101, "SecretPlayerName", "owner", None, 100, false)
            .unwrap();

        let store = LoadOutcome::Loaded(list);
        let a2s = compute_a2s_value(&store).unwrap();
        assert_eq!(a2s, "v1|0123456789abcdef");
        assert!(!a2s.contains("SecretPlayerName"));
        assert!(!a2s.contains("76561198000000101"));

        assert_eq!(client_status_cmd(&store, 76561198000000101), Some("friends_status allowed"));
        assert_eq!(client_status_cmd(&store, 76561198000000999), None);
        assert_eq!(compute_a2s_value(&LoadOutcome::Missing), None);
        assert_eq!(compute_a2s_value(&LoadOutcome::Unreadable("corrupt".into())), None);
    }
}

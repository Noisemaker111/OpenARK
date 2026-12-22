//! Blinded pre-join friends-list check for the OpenARK app (`POST /api/friends/check`).
//!
//! Privacy & fail-safe contract:
//! - Only a 64-hex-char SHA-256 blinded token (`friend_check_token(salt, steam_id)`) is ever
//!   sent over HTTPS; the player's raw SteamID64 never leaves the PC.
//! - Bounded to a 1.5 s network timeout; any network error, timeout, or non-200 status fails
//!   safe to `FriendCheckStatus::Unavailable` so the app falls back to today's password flow.

use ark_contracts::friends::{
    FriendCheckStatus, friend_check_token, is_valid_steam64, valid_salt,
};

/// Default panel origin for Jon's cluster friends pre-check.
pub const DEFAULT_FRIENDS_PANEL_ORIGIN: &str = "https://gameservers.noisemakerjon.com";

/// Builds the blinded JSON request body (`{"token":"<64-hex>"}`). Never contains the raw SteamID.
pub fn build_check_request_body(salt: &str, steam_id: u64) -> Option<String> {
    if !valid_salt(salt) || !is_valid_steam64(steam_id) {
        return None;
    }
    let token = friend_check_token(salt, steam_id);
    Some(format!("{{\"token\":\"{token}\"}}"))
}

/// Parses the JSON status returned by `POST /api/friends/check`.
pub fn parse_check_response(status_code: u16, body: &str) -> FriendCheckStatus {
    if status_code != 200 {
        return FriendCheckStatus::Unavailable;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return FriendCheckStatus::Unavailable;
    };
    match v.get("status").and_then(|s| s.as_str()) {
        Some("allowed") => FriendCheckStatus::Allowed,
        Some("password_required") => FriendCheckStatus::PasswordRequired,
        Some("removed") => FriendCheckStatus::Removed,
        Some("open") => FriendCheckStatus::Open,
        _ => FriendCheckStatus::Unavailable,
    }
}

/// Queries `{panel_origin}/api/friends/check` with a blinded token so the OpenARK app only
/// prompts for the server password when the player isn't on the cluster friends list yet.
pub fn check_cluster_friend_status(
    panel_origin: &str,
    salt: &str,
    steam_id: u64,
) -> FriendCheckStatus {
    let Some(body) = build_check_request_body(salt, steam_id) else {
        return FriendCheckStatus::Unavailable;
    };
    let origin = panel_origin.trim().trim_end_matches('/');
    if !origin.starts_with("https://") && !origin.starts_with("http://127.0.0.1") {
        return FriendCheckStatus::Unavailable;
    }
    #[cfg(windows)]
    {
        use std::time::Duration;
        let url = format!("{origin}/api/friends/check");
        let cfg = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(1500)))
            .http_status_as_error(false)
            .build();
        let agent: ureq::Agent = cfg.into();
        let Ok(mut resp) = agent
            .post(&url)
            .header("Content-Type", "application/json")
            .send(body.as_bytes())
        else {
            return FriendCheckStatus::Unavailable;
        };
        let code = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        parse_check_response(code, &text)
    }
    #[cfg(not(windows))]
    {
        let _ = (origin, body);
        FriendCheckStatus::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_body_is_blinded_and_never_contains_raw_steam_id() {
        let sid = 76561198000000101u64;
        let body = build_check_request_body("0123456789abcdef", sid).unwrap();
        assert!(!body.contains(&sid.to_string()));
        assert!(body.starts_with("{\"token\":\"") && body.ends_with("\"}"));
        assert_eq!(body.len(), "{\"token\":\"".len() + 64 + "\"}".len());
        assert!(build_check_request_body("bad", sid).is_none());
        assert!(build_check_request_body("0123456789abcdef", 12345).is_none());
    }

    #[test]
    fn parses_all_statuses_and_fails_safe_to_unavailable() {
        assert_eq!(parse_check_response(200, r#"{"status":"allowed"}"#), FriendCheckStatus::Allowed);
        assert_eq!(
            parse_check_response(200, r#"{"status":"password_required"}"#),
            FriendCheckStatus::PasswordRequired
        );
        assert_eq!(parse_check_response(200, r#"{"status":"removed"}"#), FriendCheckStatus::Removed);
        assert_eq!(parse_check_response(200, r#"{"status":"open"}"#), FriendCheckStatus::Open);
        assert_eq!(parse_check_response(503, r#"{"status":"unavailable"}"#), FriendCheckStatus::Unavailable);
        assert_eq!(parse_check_response(429, r#"{"error":"rate"}"#), FriendCheckStatus::Unavailable);
        assert_eq!(parse_check_response(200, "not-json"), FriendCheckStatus::Unavailable);
    }
}

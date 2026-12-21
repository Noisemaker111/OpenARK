use super::*;
use crate::config::tests::sample_config;

fn client_body(extra_summary: &str) -> Vec<u8> {
    json!({
        "schema": 1,
        "source": "client",
        "install_id": "dr-0123456789abcdef",
        "app_version": "v0.1.0",
        "payload_version": 1014,
        "mode": "tiny",
        "sent_at": 1,
        "events": [{ "kind": "crash", "at": 1, "summary": format!("access violation {extra_summary}"), "frames": ["ShooterGame.exe+0x22a45f8"] }]
    })
    .to_string()
    .into_bytes()
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ark-panel-diag-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn accept_checks_size_schema_source_and_scrubs_again() {
    let r = accept(&client_body("at 10.1.2.3 C:\\Users\\Bob\\x 76561198012345678 ?Password=pw word")).unwrap(); // public-leak: ok
    // A URL-option password is redacted up to the next `?` (spaces included).
    let s = &r.events[0].summary;
    assert_eq!(s, "access violation at <ip> <user>\\x <steamid> ?Password=<redacted>");

    let big = client_body(&"x".repeat(MAX_REPORT_BYTES));
    assert_eq!(accept(&big).unwrap_err().0, StatusCode::PAYLOAD_TOO_LARGE);
    let unknown = String::from_utf8(client_body("")).unwrap().replacen('{', r#"{"ip":"1.2.3.4","#, 1);
    assert_eq!(accept(unknown.as_bytes()).unwrap_err().0, StatusCode::BAD_REQUEST);
    let server = String::from_utf8(client_body("")).unwrap().replace(r#""source":"client""#, r#""source":"server""#);
    assert_eq!(accept(server.as_bytes()).unwrap_err().0, StatusCode::BAD_REQUEST);
    let bad_kind = String::from_utf8(client_body("")).unwrap().replace(r#""kind":"crash""#, r#""kind":"keylog""#);
    assert_eq!(accept(bad_kind.as_bytes()).unwrap_err().0, StatusCode::BAD_REQUEST);
    assert_eq!(accept(b"not json").unwrap_err().0, StatusCode::BAD_REQUEST);
}

#[test]
fn rate_limit_is_per_address_per_hour() {
    let ip: IpAddr = "203.0.113.77".parse().unwrap();
    let other: IpAddr = "203.0.113.78".parse().unwrap();
    let t = 5_000_000;
    for _ in 0..PER_IP_PER_HOUR {
        assert!(allow(ip, t));
    }
    assert!(!allow(ip, t + 10));
    assert!(allow(other, t + 10));
    assert!(allow(ip, t + 3600));
}

#[test]
fn append_read_filter_and_prune() {
    let dir = temp_dir("store");
    let day = 86_400u64;
    let t = 1_765_000_000u64;
    let crash = accept(&client_body("")).unwrap();
    let mut hitch = crash.clone();
    hitch.events[0].kind = "hitches".into();
    append(&dir, &crash, t - 2 * day).unwrap();
    append(&dir, &hitch, t - 60).unwrap();
    append(&dir, &crash, t).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

    let all = read_filtered(&dir, t - 3 * day, false, None, 100);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0]["received_at"], t);
    assert_eq!(read_filtered(&dir, t - 3600, false, None, 100).len(), 2);
    assert_eq!(read_filtered(&dir, t - 3 * day, true, None, 100).len(), 2);
    assert_eq!(read_filtered(&dir, 0, false, None, 1).len(), 1);
    // Stored line never carries the sender's address.
    let text = std::fs::read_to_string(dir.join(day_name(t))).unwrap();
    assert!(!text.contains("203.0.113") && text.contains("\"received_at\""));

    // A new day's first write prunes files past KEEP_DAYS.
    append(&dir, &crash, t + (KEEP_DAYS as u64 + 1) * day).unwrap();
    assert_eq!(read_filtered(&dir, 0, false, None, 100).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn daily_cap_fails_closed() {
    let dir = temp_dir("cap");
    std::fs::create_dir_all(&dir).unwrap();
    let t = 1_765_000_000u64;
    let f = std::fs::File::create(dir.join(day_name(t))).unwrap();
    f.set_len(MAX_DAY_BYTES - 10).unwrap();
    assert!(append(&dir, &accept(&client_body("")).unwrap(), t).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn server_restart_reports_skip_requested_stops() {
    let c = sample_config();
    assert!(restart_report(&c, "TheIsland", "stopped", None, true, 9).is_none());
    let r = restart_report(&c, "TheIsland", "starting", Some("Signal 11 caught. from 1.2.3.4".into()), true, 9).unwrap();
    assert_eq!((r.source.as_str(), r.mode.as_str()), ("server", "server"));
    assert_eq!(r.validate(), Ok(()));
    assert!(r.has_crash());
    assert_eq!(r.events[0].summary, "TheIsland crashed: Signal 11 caught. from <ip>");
    let r = restart_report(&c, "Ragnarok", "stopped", None, false, 9).unwrap();
    assert_eq!(r.events[0].detail.as_deref(), Some("unexpected"));
    assert!(!r.has_crash());
}

#[test]
fn since_accepts_durations_and_unix_times() {
    assert_eq!(parse_since("24h", 100_000), Ok(100_000 - 86_400));
    assert_eq!(parse_since("7d", 1_000_000), Ok(1_000_000 - 7 * 86_400));
    assert_eq!(parse_since("90m", 10_000), Ok(10_000 - 5400));
    assert_eq!(parse_since("1765000000", 5), Ok(1_765_000_000));
    assert!(parse_since("soon", 5).is_err());
    assert!(parse_since("3w", 5).is_err());
}

#[test]
fn accept_handles_old_client_and_new_kinds_and_filters_by_install() {
    // Old v0.1.17 payload (minimal fields, legacy kind) still passes unchanged.
    let old = json!({
        "schema": 1,
        "source": "client",
        "install_id": "dr-0000000000000001",
        "app_version": "v0.1.17",
        "mode": "tiny",
        "sent_at": 100,
        "events": [{ "kind": "hitches", "at": 100, "summary": "2 hitches" }]
    })
    .to_string();
    let old_r = accept(old.as_bytes()).unwrap();
    assert_eq!(old_r.app_version, "v0.1.17");

    // New client payload with all new kinds passes and scrubs.
    let new = json!({
        "schema": 1,
        "source": "client",
        "install_id": "dr-0000000000000002",
        "app_version": "v0.1.18",
        "mode": "app",
        "sent_at": 105,
        "events": [
            { "kind": "app_step", "at": 101, "summary": "Diagnostics enabled", "detail": "switch_on" },
            { "kind": "app_error", "at": 102, "summary": "fail at 10.0.0.1" },
            { "kind": "app_freeze", "at": 103, "summary": "UI thread blocked 2.4 s", "stats": { "blocked_ms": 2400.0 } },
            { "kind": "join_stage", "at": 104, "map": "TheIsland", "summary": "loading_map", "detail": "loading_map" },
            { "kind": "mods_progress", "at": 105, "summary": "2/8 ready", "detail": "progress" }
        ]
    })
    .to_string();
    let new_r = accept(new.as_bytes()).unwrap();
    assert_eq!(new_r.events[1].summary, "fail at <ip>");

    let dir = temp_dir("install-filter");
    let t = 1_765_000_000u64;
    append(&dir, &old_r, t).unwrap();
    append(&dir, &new_r, t + 5).unwrap();
    let only_new = read_filtered(&dir, t - 60, false, Some("dr-0000000000000002"), 100);
    assert_eq!(only_new.len(), 1);
    assert_eq!(only_new[0]["report"]["install_id"], "dr-0000000000000002");
    let _ = std::fs::remove_dir_all(&dir);
}

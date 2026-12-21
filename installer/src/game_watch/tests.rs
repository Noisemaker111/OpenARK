//! game_watch model tests: recorded diag lines driven through each stage and error.

use super::*;

mod crash;
mod events;

fn watch(dir: &Path) -> Watch {
    Watch::new(
        WatchConfig { win64: dir.to_path_buf(), steamapps_dirs: vec![] },
        Some(42),
        Some("full"),
        Some("TheIsland".into()),
    )
}

fn recorded_session() -> Vec<&'static str> {
    vec![
        r#"{"t_ms":120,"kind":"payload_loaded","msg":"payload v1001 loaded","version":1001}"#,
        r#"{"t_ms":9000,"kind":"heartbeat","msg":"10s frame & thread telemetry","map":"MainMenu","loading":false,"in_body":false}"#,
        r#"{"t_ms":9100,"kind":"stream_stats","msg":"stream milestone main_menu","milestone":"main_menu","map":"MainMenu","wire_fetched_bytes":500000,"files_opened":12}"#,
        r#"{"t_ms":20000,"kind":"modsync_start","msg":"111,222,333,444,555,666,777"}"#,
        r#"{"t_ms":26000,"kind":"modsync_progress","msg":"2/7 ready, 140 MB","ready":2,"mb":140}"#,
        r#"{"t_ms":40000,"kind":"modsync_ready","msg":"all 7 server mods ready in 20.0 s","seconds":20.0}"#,
        r#"{"t_ms":41000,"kind":"join","msg":"open play.example:7783"}"#,
        r#"{"t_ms":43000,"kind":"heartbeat","msg":"hb","map":"TheIsland","loading":true,"in_body":false}"#,
        r#"{"t_ms":45000,"kind":"stream_stats","msg":"streaming","milestone":"streaming","map":"TheIsland","wire_fetched_bytes":12000000,"files_opened":300}"#,
        r#"{"t_ms":60000,"kind":"heartbeat","msg":"hb","map":"TheIsland","loading":false,"in_body":true}"#,
        r#"{"t_ms":60100,"kind":"stream_stats","msg":"stream milestone world_spawn","milestone":"world_spawn","map":"TheIsland","wire_fetched_bytes":25000000,"files_opened":900}"#,
    ]
}

#[test]
fn model_walks_starting_to_in_game() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now();
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::Starting);
    assert!(s.line.starts_with("Starting ARK"));

    let lines = recorded_session();
    w.feed_lines(&lines[..3], t0);
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::Menu, "{s:?}");
    assert_eq!(s.payload_version, Some(1001));

    w.feed_lines(&lines[3..5], t0);
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::InstallingMods);
    assert_eq!((s.mods_ready, s.mods_total, s.mods_mb), (Some(2), Some(7), Some(140)));
    assert!(s.line.contains("2/7"), "{}", s.line);
    assert!(!s.mods_stalled);

    w.feed_lines(&lines[5..8], t0);
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::LoadingMap, "{s:?}");
    assert_eq!(s.mods_ready, Some(7));

    w.feed_lines(&lines[8..], t0);
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::InGame, "{s:?}");
    assert_eq!(s.map.as_deref(), Some("TheIsland"));
    assert_eq!(s.stream_bytes, Some(25_000_000));
}

#[test]
fn stalled_mods_say_the_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now() - Duration::from_secs(90);
    w.feed_lines(
        &[
            r#"{"kind":"modsync_start","msg":"1,2,3,4,5,6,7"}"#,
            r#"{"kind":"modsync_progress","msg":"2/7 ready, 140 MB","ready":2,"mb":140}"#,
        ],
        t0,
    );
    let s = w.poll(Poll { running: true, exit_code: None }, Instant::now());
    assert_eq!(s.stage, Stage::InstallingMods);
    assert!(s.mods_stalled, "{s:?}");
    assert!(s.next_step.as_deref().unwrap_or("").contains("OpenARK installs the server's mods"), "{s:?}");
    assert!(s.display_line().contains("Next:"));
}

#[test]
fn travel_failure_is_an_error_with_a_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now();
    w.feed_lines(
        &[r#"{"kind":"travel_failure","msg":"ModDLCNotInstalled: missing mod","code":11,"type":"ModDLCNotInstalled"}"#],
        t0,
    );
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::Error);
    assert!(s.error.as_deref().unwrap_or("").contains("ModDLCNotInstalled"));
    assert!(s.next_step.as_deref().unwrap_or("").contains("Steam > Downloads"), "{s:?}");
}

#[test]
fn silent_start_times_out_to_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    let s = w.poll(
        Poll { running: true, exit_code: None },
        Instant::now() + Duration::from_secs(STARTING_TIMEOUT_SECS + 5),
    );
    assert_eq!(s.stage, Stage::Error, "{s:?}");
    assert!(s.line.contains("did not answer"));
    assert!(s.next_step.is_some());
}

#[test]
fn closed_crash_shows_exit_code_and_breadcrumb() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(CRASH_BREADCRUMB), "loading TheIsland timed out at travel\nmore detail\n").unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now();
    w.feed_lines(&recorded_session()[..3], t0);
    let s = w.poll(Poll { running: false, exit_code: Some(-1_073_741_819) }, t0);
    assert_eq!(s.stage, Stage::Closed);
    assert_eq!(s.exit_code, Some(-1_073_741_819));
    assert!(s.line.contains("exit code -1073741819"), "{}", s.line);
    assert!(s.detail.as_deref().unwrap_or("").contains("loading TheIsland timed out"), "{s:?}");
    assert!(s.next_step.as_deref().unwrap_or("").contains("OpenARK.exe logs"));
}

#[test]
fn payload_refused_is_soft_and_clears_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now();
    w.feed_lines(&[r#"{"kind":"payload_refused","msg":"bad signature","active_version":17}"#], t0);
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::Starting, "{s:?}");
    assert!(s.error.as_deref().unwrap_or("").contains("bad signature"));
    w.feed_lines(&[r#"{"kind":"payload_loaded","msg":"ok","version":1001}"#], t0);
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::PayloadLoaded);
    assert!(s.error.is_none() && s.next_step.is_none());
}

#[test]
fn incremental_read_skips_old_lines_and_joins_split_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DIAG_LOG);
    std::fs::write(&path, "{\"kind\":\"payload_loaded\",\"version\":999}\n").unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now();
    // Seeded at EOF: the old payload_loaded must not count for this run.
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::Starting);
    assert!(s.payload_version.is_none());

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"kind\":\"modsync_sta")
        .unwrap();
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::Starting, "partial line must not apply: {s:?}");

    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"rt\",\"msg\":\"1,2,3\"}\n")
        .unwrap();
    let s = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s.stage, Stage::InstallingMods, "{s:?}");
    assert_eq!(s.mods_total, Some(3));
}

#[test]
fn snapshot_from_files_replays_the_session_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DIAG_LOG);
    // An older run first, then this run's session.
    let mut body = String::from("{\"t_ms\":10,\"kind\":\"payload_loaded\",\"version\":1}\n");
    for line in recorded_session() {
        body.push_str(line);
        body.push('\n');
    }
    std::fs::write(&path, body).unwrap();
    let cfg = WatchConfig { win64: dir.path().to_path_buf(), steamapps_dirs: vec![] };
    let s = snapshot_from_files(&cfg, Some(42), true);
    assert_eq!(s.stage, Stage::InGame, "{s:?}");
    assert_eq!(s.payload_version, Some(1001), "only the latest session counts");
    assert_eq!(s.map.as_deref(), Some("TheIsland"));

    let s = snapshot_from_files(&cfg, None, false);
    assert_eq!(s.stage, Stage::Closed, "{s:?}");
    assert!(s.line.contains("closed"), "{}", s.line);
}

#[test]
fn snapshot_from_missing_files_is_idle() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = WatchConfig { win64: dir.path().to_path_buf(), steamapps_dirs: vec![] };
    let s = snapshot_from_files(&cfg, None, false);
    assert_eq!(s.stage, Stage::Idle);
    assert_eq!(s.line, "ARK is closed.");
}

#[test]
fn legacy_watch_clears_prior_error_when_new_join_starts() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    let t0 = Instant::now();
    w.feed_lines(
        &[r#"{"kind":"net_failure","msg":"Invalid Server Password","type":"InvalidPassword"}"#],
        t0,
    );
    let s1 = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s1.stage, Stage::Error);
    assert!(s1.error.is_some());

    // Starting a new join clears Stage::Error instead of latching it forever.
    w.feed_lines(&[r#"{"kind":"arkjoin_ipc_received","msg":"203.0.113.166:7777"}"#], t0);
    let s2 = w.poll(Poll { running: true, exit_code: None }, t0);
    assert_eq!(s2.stage, Stage::Joining);
    assert!(s2.error.is_none());
}

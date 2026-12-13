use super::collect::{self, Window};
use super::queue::{DiagState, MAX_QUEUED, MAX_SENDS_PER_DAY, MIN_SEND_GAP_SECS};
use super::*;
use ark_contracts::diag_report::{DiagEvent, MAX_EVENTS, MAX_REPORT_BYTES};
use serde_json::json;
use std::io::Write;

fn lines(v: &[serde_json::Value]) -> Vec<serde_json::Value> {
    v.to_vec()
}

#[test]
fn window_summarizes_join_failures_hitches_and_stream() {
    let mut w = Window::default();
    w.feed(
        &lines(&[
            json!({"kind":"payload_loaded","version":1014}),
            json!({"kind":"heartbeat","map":"/Game/Maps/TheIslandSubMaps/TheIsland?Name=Jk101","frame_ms":16.0}),
            json!({"kind":"hitch","frame_ms":120}),
            json!({"kind":"hitch","frame_ms":700}),
            json!({"kind":"heartbeat","frame_ms":18.0}),
            json!({"kind":"stream_stats","milestone":"world_spawn","wire_fetched_bytes":5242880,"files_opened":12,"tid":9}),
            json!({"kind":"net_failure","type":"ConnectionTimeout","msg":"lost 147.135.6.166:7777"}),
            json!({"kind":"payload_rollback","msg":"v1015 crashed at boot"}),
            json!({"kind":"chat","msg":"hello from a player"}),
        ]),
        100,
    );
    let w = w.finish(200);
    assert_eq!(w.payload_version, Some(1014));
    let kinds: Vec<&str> = w.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["join_failure", "payload_error", "hitches", "stream"]);
    let join = &w.events[0];
    assert_eq!((join.detail.as_deref(), join.map.as_deref()), (Some("ConnectionTimeout"), Some("TheIsland")));
    let h = &w.events[2];
    assert_eq!((h.stats["count"], h.stats["max_ms"], h.stats["over_100ms"], h.stats["over_500ms"]), (2.0, 700.0, 2.0, 1.0));
    assert_eq!((h.stats["mean_ms"], h.stats["avg_frame_ms"]), (410.0, 17.0));
    let s = &w.events[3];
    assert_eq!((s.detail.as_deref(), s.stats["files_opened"], s.stats.contains_key("tid")), (Some("world_spawn"), 12.0, false));
    assert_eq!(s.summary, "streamed 5.0 MB");
}

#[test]
fn heartbeats_without_hitches_send_nothing() {
    let mut w = Window::default();
    w.feed(&lines(&[json!({"kind":"heartbeat","map":"TheIsland","frame_ms":16.0})]), 1);
    assert!(w.finish(2).events.is_empty());
}

#[test]
fn parse_lines_keeps_partial_tail_for_next_time() {
    let (v, used) = collect::parse_lines(b"{\"kind\":\"a\"}\nnot json\n{\"kind\":\"b\"}\n{\"kind\":");
    assert_eq!(v.len(), 2);
    assert_eq!(used, b"{\"kind\":\"a\"}\nnot json\n{\"kind\":\"b\"}\n".len());
}

fn temp_win64(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("openark-diag-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let win64 = root.join("ShooterGame").join("Binaries").join("Win64");
    std::fs::create_dir_all(&win64).unwrap();
    win64
}

fn append(win64: &Path, text: &str) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(win64.join(crate::game_watch::DIAG_LOG)).unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

#[test]
fn diag_cursor_reads_only_new_lines_and_survives_truncation() {
    let w = temp_win64("cursor");
    append(&w, "{\"kind\":\"old\"}\n");
    let start = collect::diag_len(&w);
    append(&w, "{\"kind\":\"new\"}\n{\"kind\":\"half");
    let (v, next) = collect::read_new_diag(&w, start);
    assert_eq!((v.len(), v[0]["kind"].as_str()), (1, Some("new")));
    append(&w, "\"}\n");
    let (v, next2) = collect::read_new_diag(&w, next);
    assert_eq!((v.len(), v[0]["kind"].as_str(), next2), (1, Some("half"), collect::diag_len(&w)));
    // A new game session rewrote the log shorter than the cursor: read from the start.
    std::fs::write(w.join(crate::game_watch::DIAG_LOG), "{\"kind\":\"fresh\"}\n").unwrap();
    let (v, _) = collect::read_new_diag(&w, next2);
    assert_eq!(v[0]["kind"].as_str(), Some("fresh"));
    let _ = std::fs::remove_dir_all(w.parent().unwrap().parent().unwrap().parent().unwrap());
}

#[test]
fn opt_in_never_sends_history_and_reports_are_scrubbed() {
    let w = temp_win64("e2e");
    append(&w, "{\"kind\":\"net_failure\",\"type\":\"ConnectionLost\",\"msg\":\"before consent\"}\n");
    let insts = [Install { win64: w.clone(), mode: "tiny" }];
    let mut st = DiagState::default();
    turn_on(&mut st, &insts, now_unix());
    assert!(ark_contracts::diag_report::valid_install_id(&st.install_id));
    let scrub = Scrubber::new(["Jk101"]);
    assert!(collect_into(&mut st, &insts, &scrub, SystemTime::now(), true).is_empty());

    append(
        &w,
        "{\"kind\":\"travel_failure\",\"type\":\"PendingConnectionFailure\",\"msg\":\"Jk101 at C:\\\\Users\\\\Jk101\\\\x 10.0.0.2 ?Password=hunter2 76561198012345678\"}\n",
    );
    // Dry run leaves the cursor; the real pass consumes the line once.
    assert_eq!(collect_into(&mut st, &insts, &scrub, SystemTime::now(), false).len(), 1);
    let built = collect_into(&mut st, &insts, &scrub, SystemTime::now(), true);
    assert_eq!(built.len(), 1);
    assert!(collect_into(&mut st, &insts, &scrub, SystemTime::now(), true).is_empty());
    let r = &built[0];
    assert_eq!((r.source.as_str(), r.mode.as_str(), r.install_id.as_str()), ("client", "tiny", st.install_id.as_str()));
    assert_eq!(r.validate(), Ok(()));
    let text = serde_json::to_string(r).unwrap();
    for leak in ["Jk101", "10.0.0.2", "hunter2", "76561198012345678", "Users"] {
        assert!(!text.contains(leak), "{leak} leaked: {text}");
    }
    assert!(text.contains("PendingConnectionFailure"));
    let _ = std::fs::remove_dir_all(w.parent().unwrap().parent().unwrap().parent().unwrap());
}

#[test]
fn crash_events_carry_frames_but_no_file_paths() {
    use crate::game_watch::crash::{Crash, Frame};
    let c = Crash {
        crashstack: Some(PathBuf::from(r"C:\Users\Jk101\ARK\Saved\Logs\12.13-14.55.03.crashstack")),
        dump: None,
        exception_code: Some(0xC000_0005),
        exception: Some("access violation (0xC0000005)".into()),
        fault_addr: None,
        exe_base: Some(0x7ff7_0ac8_0000),
        frames: vec![Frame { module: "ShooterGame.exe".into(), addr: 0x7ff7_0cf2_45f8, rva: Some(0x22a_45f8), symbol: None, repeat: 9 }],
        symbolized: false,
        fault: None,
    };
    let e = collect::crash_event(&c, 5);
    assert_eq!(e.summary, "access violation (0xC0000005) in ShooterGame.exe+0x22a45f8 x9");
    assert_eq!((e.detail.as_deref(), e.frames.len()), (Some("0xC0000005"), 1));
    assert!(!serde_json::to_string(&e).unwrap().contains("Users"));
}

fn rep(n: usize, mode: &str) -> DiagReport {
    DiagReport {
        schema: 1,
        source: "client".into(),
        install_id: "dr-0123456789abcdef".into(),
        mode: mode.into(),
        events: (0..n).map(|i| DiagEvent::new("hitches", i as u64, format!("event {i}"))).collect(),
        ..Default::default()
    }
}

#[test]
fn enqueue_batches_into_capped_reports() {
    let mut st = DiagState::default();
    st.enqueue(rep(3, "tiny"));
    st.enqueue(rep(2, "tiny"));
    assert_eq!((st.queue.len(), st.queued_events()), (1, 5));
    st.enqueue(rep(1, "full"));
    assert_eq!(st.queue.len(), 2);
    st.enqueue(rep(MAX_EVENTS * 2, "full"));
    assert!(st.queue.iter().all(|r| r.events.len() <= MAX_EVENTS));
    assert_eq!(st.queued_events(), 5 + 1 + MAX_EVENTS * 2);
    // Big events split by size, every report fits the panel cap.
    let mut big = rep(MAX_EVENTS, "tiny");
    for e in &mut big.events {
        e.summary = "x".repeat(400);
        e.frames = vec!["y".repeat(160); 12];
    }
    st.enqueue(big);
    assert!(st.queue.iter().all(|r| serde_json::to_vec(r).unwrap().len() <= MAX_REPORT_BYTES));
    for _ in 0..40 {
        st.enqueue(rep(MAX_EVENTS, "server-ish"));
    }
    assert_eq!(st.queue.len(), MAX_QUEUED);
}

#[test]
fn rate_limit_gap_and_daily_budget() {
    let mut st = DiagState::default();
    for i in 0..30 {
        st.enqueue(rep(MAX_EVENTS, if i % 2 == 0 { "tiny" } else { "full" }));
    }
    let t0 = 1_000_000;
    assert_eq!(st.send_budget(t0), MAX_QUEUED.min(MAX_SENDS_PER_DAY));
    st.record_attempt(10, None, t0);
    assert_eq!(st.send_budget(t0 + 1), 0);
    assert_eq!(st.wait_secs(t0 + 1), MIN_SEND_GAP_SECS - 1);
    for i in 0..20 {
        st.enqueue(rep(MAX_EVENTS, if i % 2 == 0 { "tiny" } else { "full" }));
    }
    let left = MAX_SENDS_PER_DAY - 10;
    assert!(left <= st.queue.len());
    assert_eq!(st.send_budget(t0 + MIN_SEND_GAP_SECS), left);
    st.record_attempt(left, None, t0 + 100);
    assert_eq!((st.sends_last_day(t0 + 100), st.send_budget(t0 + 200)), (MAX_SENDS_PER_DAY, 0));
    assert_eq!(st.wait_secs(t0 + 200), 86_400 - 200);
    // A failed attempt keeps the queue and still spaces retries.
    let queued = st.queue.len();
    st.record_attempt(0, Some("offline".into()), t0 + 86_500);
    assert_eq!((st.queue.len(), st.last_error.as_deref()), (queued, Some("offline")));
    assert_eq!(st.send_budget(t0 + 86_501), 0);
    assert_eq!(st.sent_total, MAX_SENDS_PER_DAY as u64);
}

#[test]
fn turning_off_drops_the_queue_and_cursors() {
    let mut st = DiagState::default();
    st.enabled = true;
    st.enqueue(rep(2, "tiny"));
    st.cursors.insert("w".into(), 5);
    st.turn_off();
    assert!(!st.enabled && st.queue.is_empty() && st.cursors.is_empty());
}

#[test]
fn steam_login_names_from_loginusers_vdf() {
    let vdf = "\"users\"\n{\n\t\"76561198012345678\"\n\t{\n\t\t\"AccountName\"\t\t\"jonacct\"\n\t\t\"PersonaName\"\t\t\"Noisemaker Jon\"\n\t\t\"RememberPassword\"\t\t\"1\"\n\t}\n}\n";
    assert_eq!(steam_login_names(vdf), ["jonacct", "Noisemaker Jon"]);
}

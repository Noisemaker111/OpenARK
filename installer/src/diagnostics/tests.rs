use super::collect::{self, Window};
use super::queue::{DiagState, StageWatch, MAX_QUEUED, MAX_SENDS_PER_DAY, MIN_SEND_GAP_SECS, MIN_URGENT_GAP_SECS};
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
            json!({"ts":101,"kind":"payload_loaded","version":1014}),
            json!({"ts":102,"kind":"heartbeat","map":"/Game/Maps/TheIslandSubMaps/TheIsland?Name=Jk101","frame_ms":16.0}),
            json!({"ts":103,"kind":"join_stage","stage":"loading_map","map":"TheIsland","msg":"loading_map TheIsland (prev loading_mods 2.0s, total 12.0s)","elapsed_ms":12000,"prev_ms":2000,"bytes_read":10485760,"stream_wire_bytes":4194304,"stream_rate_bps":524288}),
            json!({"ts":104,"kind":"modsync_start","msg":"111,222,333"}),
            json!({"ts":105,"kind":"modsync_progress","msg":"1/3 ready, 40 MB","ready":1,"mb":40}),
            json!({"ts":106,"kind":"modsync_ready","msg":"all 3 server mods ready in 2.0 s","seconds":2.0}),
            json!({"ts":107,"kind":"hitch","frame_ms":120,"bottleneck":"game_thread"}),
            json!({"ts":108,"kind":"hitch","frame_ms":2700,"bottleneck":"game_thread","gt_chains":["LoadMap > Serialize (90%)"]}),
            json!({"ts":109,"kind":"heartbeat","frame_ms":18.0}),
            json!({"ts":110,"kind":"stream_stats","milestone":"loading_map","wire_fetched_bytes":2097152,"raw_served_bytes":4194304,"files_opened":6,"hit_rate_pct":50.0,"tid":9}),
            json!({"ts":111,"kind":"stream_stats","milestone":"world_spawn","wire_fetched_bytes":5242880,"files_opened":12,"tid":9}),
            json!({"ts":112,"kind":"net_failure","type":"ConnectionTimeout","reason":"connection to the host has been lost","msg":"lost 147.135.6.166:7777","stage":"loading_map","elapsed_ms":551000,"stage_ms":120000,"bytes_read":130547712,"stream_wire_bytes":5242880,"stream_rate_bps":262144,"mods_state":"3/3 ready","mods_ready":3,"mods_total":3,"mods_mb":40}),
            json!({"ts":113,"kind":"payload_rollback","msg":"v1015 crashed at boot"}),
            json!({"ts":114,"kind":"chat","msg":"hello from a player"}),
        ]),
        200,
    );
    let w = w.finish(200);
    assert_eq!(w.payload_version, Some(1014));
    let kinds: Vec<&str> = w.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "join_stage",
            "join_stage",
            "mods_progress",
            "mods_progress",
            "mods_progress",
            "hitches",
            "stream",
            "stream",
            "join_failure",
            "payload_error",
        ]
    );
    // Exact per-event UTC timestamps preserved and sorted.
    assert!(w.events.windows(2).all(|p| p[0].at <= p[1].at));
    let h = w.events.iter().find(|e| e.kind == "hitches").unwrap();
    assert_eq!((h.stats["count"], h.stats["max_ms"], h.stats["over_100ms"], h.stats["over_500ms"], h.stats["over_2000ms"]), (2.0, 2700.0, 2.0, 1.0, 1.0));
    assert_eq!((h.stats["mean_ms"], h.stats["avg_frame_ms"]), (1410.0, 17.0));
    assert_eq!(h.detail.as_deref(), Some("game_thread"));
    assert_eq!(h.frames, vec!["LoadMap > Serialize (90%)"]);

    // Both distinct stream milestones kept in order.
    let streams: Vec<&DiagEvent> = w.events.iter().filter(|e| e.kind == "stream").collect();
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[0].detail.as_deref(), Some("loading_map"));
    assert!(streams[0].summary.contains("loading_map: streamed 2.0 MB wire (4.0 MB served, 6 files, 50% hit)"));
    assert_eq!((streams[1].detail.as_deref(), streams[1].stats["files_opened"], streams[1].stats.contains_key("tid")), (Some("world_spawn"), 12.0, false));

    // Unified join_failure includes stage, elapsed, bytes read, stream rate, mods state, server reason.
    let join = w.events.iter().find(|e| e.kind == "join_failure").unwrap();
    assert_eq!((join.detail.as_deref(), join.map.as_deref()), (Some("ConnectionTimeout"), Some("TheIsland")));
    assert!(join.summary.contains("at loading_map after 551.0s"));
    assert!(join.summary.contains("connection to the host has been lost"));
    assert!(join.summary.contains("mods 3/3 ready"));
    assert_eq!((join.stats["elapsed_ms"], join.stats["bytes_read"], join.stats["stream_rate_bps"]), (551000.0, 130547712.0, 262144.0));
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
    for _ in 0..(MAX_QUEUED + 10) {
        st.enqueue(rep(MAX_EVENTS, "server-ish"));
    }
    assert_eq!(st.queue.len(), MAX_QUEUED);
}

#[test]
fn rate_limit_gap_urgent_override_and_daily_budget() {
    let mut st = DiagState::default();
    for i in 0..10 {
        st.enqueue(rep(MAX_EVENTS, if i % 2 == 0 { "tiny" } else { "full" }));
    }
    let t0 = 1_000_000;
    assert_eq!(st.send_budget(t0), 10);
    st.record_attempt(4, None, t0);
    // Routine events wait 60 s.
    assert_eq!(st.send_budget(t0 + 1), 0);
    assert_eq!(st.wait_secs(t0 + 1), MIN_SEND_GAP_SECS - 1);
    assert_eq!(st.send_budget(t0 + MIN_SEND_GAP_SECS), 6);

    // An urgent event (error/crash/freeze/switch_on) sends after the 5 s floor instead of 60 s.
    let mut urgent = rep(1, "app");
    urgent.events[0] = DiagEvent::new("app_freeze", t0 + 2, "UI thread blocked 2.5 s");
    st.enqueue(urgent);
    assert_eq!(st.send_budget(t0 + 1), 0);
    assert_eq!(st.wait_secs(t0 + 1), MIN_URGENT_GAP_SECS - 1);
    assert!(st.send_budget(t0 + MIN_URGENT_GAP_SECS) > 0);

    // Daily budget enforces MAX_SENDS_PER_DAY.
    st.sent_at = vec![t0 + 100; MAX_SENDS_PER_DAY];
    assert_eq!((st.sends_last_day(t0 + 100), st.send_budget(t0 + 200)), (MAX_SENDS_PER_DAY, 0));
    assert_eq!(st.wait_secs(t0 + 200), 86_400 - 100);
    // A failed attempt keeps the queue and still spaces retries.
    let queued = st.queue.len();
    st.record_attempt(0, Some("offline".into()), t0 + 86_500);
    assert_eq!((st.queue.len(), st.last_error.as_deref()), (queued, Some("offline")));
    assert_eq!(st.send_budget(t0 + 86_501), 0);
}

#[test]
fn app_log_collects_steps_errors_freezes_and_scrubs() {
    let dir = std::env::temp_dir().join(format!("openark-applog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("app.log");
    std::fs::write(&log, "100 start v0.1.17\n").unwrap();

    let mut st = DiagState { enabled: true, install_id: "dr-0123456789abcdef".into(), ..Default::default() };
    let scrub = Scrubber::new(["Jk101"]);
    // First pass when app_log_cursor is None initializes cursor at EOF (no old history sent).
    assert!(collect_app_log(&mut st, &log, &scrub, 200, true).is_none());

    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    writeln!(f, "201 click TinyAction on Unlock").unwrap();
    writeln!(f, "202 ERROR [ui] Failed for Jk101 at C:\\Users\\Jk101\\x 10.0.0.2").unwrap();
    writeln!(f, "205 FREEZE blocked_ms=3200 ongoing=1 last=click Join").unwrap();
    writeln!(f, "209 CRASH panic boom").unwrap();

    let rep = collect_app_log(&mut st, &log, &scrub, 210, true).unwrap();
    let kinds: Vec<&str> = rep.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["app_step", "app_error", "app_freeze"]);
    assert_eq!(rep.events[0].at, 201);
    assert_eq!(rep.events[1].detail.as_deref(), Some("ui"));
    assert_eq!((rep.events[2].stats["blocked_ms"], rep.events[2].stats["ongoing"]), (3200.0, 1.0));
    assert_eq!(rep.events[2].detail.as_deref(), Some("click Join"));
    assert!(rep.is_urgent());
    let text = serde_json::to_string(&rep).unwrap();
    for leak in ["Jk101", "10.0.0.2", "Users"] {
        assert!(!text.contains(leak), "{leak} leaked: {text}");
    }
    assert_eq!(rep.validate(), Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stuck_stage_and_stalled_mods_emit_urgent_events() {
    let mut w = StageWatch {
        stage: "connecting".into(),
        map: Some("TheIsland".into()),
        join_started_at: 100,
        entered_at: 100,
        last_progress_at: 100,
        mods_active: true,
        mods_ready: 0,
        mods_total: 8,
        mods_mb: 12,
        last_bytes_read: 5_242_880,
        last_stream_rate_bps: 0,
        ..Default::default()
    };
    assert!(collect::check_stuck(&mut w, false, 300).is_empty());
    let evs = collect::check_stuck(&mut w, true, 150);
    assert_eq!(evs.len(), 1);
    assert_eq!((evs[0].kind.as_str(), evs[0].detail.as_deref()), ("mods_progress", Some("stalled")));
    assert!(evs[0].is_urgent());

    let evs2 = collect::check_stuck(&mut w, true, 200);
    assert_eq!(evs2.len(), 1);
    assert_eq!((evs2[0].kind.as_str(), evs2[0].detail.as_deref()), ("join_stage", Some("stuck")));
    assert!(evs2[0].is_urgent());
    // Throttled for 120 s so it does not spam every 5 s tick.
    assert!(collect::check_stuck(&mut w, true, 205).is_empty());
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

//! Agent event stream: payload diag lines -> join model + `AgentEvent`s.

use super::super::events::{dialog_failure, from_diag, recent, EventStream};
use super::*;
use ark_contracts::agent_ui::{event_matches, UiDialog};
use std::io::Write;

fn append(dir: &Path, lines: &[&str]) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(DIAG_LOG)).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

const PASSWORD_DIALOG: &str = r#"{"t_ms":5000,"kind":"ui_dialog","msg":"password","dialog":{"kind":"password","title":"Error","message":"Invalid Server Password (Empty Password Field)","buttons":["ok"],"fields":[]}}"#;

#[test]
fn diag_lines_become_agent_events() {
    let ev = |l: &str| from_diag(&serde_json::from_str(l).unwrap());
    let s = ev(r#"{"t_ms":1,"kind":"ui_screen","msg":"server_browser","screen":"server_browser","from":"main_menu","top":"UI_ListSessions"}"#).unwrap();
    assert_eq!((s.kind.as_str(), s.value.as_deref(), s.from.as_deref(), s.t_ms), ("screen", Some("server_browser"), Some("main_menu"), Some(1)));
    let d = ev(PASSWORD_DIALOG).unwrap();
    assert_eq!(d.kind, "dialog");
    assert!(event_matches(&d, "dialog:password"));
    assert!(d.text.unwrap().contains("Empty Password Field"));
    let n = ev(r#"{"kind":"net_failure","msg":"Connection TIMED OUT","type":"ConnectionTimeout"}"#).unwrap();
    assert_eq!((n.kind.as_str(), n.value.as_deref()), ("disconnected", Some("ConnectionTimeout")));
    let m = ev(r#"{"kind":"modsync_progress","msg":"2/7 ready, 140 MB","ready":2,"mb":140}"#).unwrap();
    assert_eq!((m.kind.as_str(), m.ready, m.total), ("mods", Some(2), Some(7)));
    let m = ev(r#"{"kind":"modsync_start","msg":"111,222,333"}"#).unwrap();
    assert_eq!((m.ready, m.total), (Some(0), Some(3)));
    assert_eq!(ev(r#"{"kind":"payload_hotswapped","msg":"v1 -> v2"}"#).unwrap().kind, "swap");
    assert_eq!(ev(r#"{"kind":"player_death","map":"TheIsland"}"#).unwrap().map.as_deref(), Some("TheIsland"));
    assert_eq!(ev(r#"{"kind":"world_disconnected","map":"TheIsland","reason":"Connection lost"}"#).unwrap().text.as_deref(), Some("Connection lost"));
    assert_eq!(ev(r#"{"kind":"chat_message","msg":"hi"}"#).unwrap().kind, "chat");
    assert!(ev(r#"{"kind":"heartbeat","map":"TheIsland"}"#).is_none());
}

#[test]
fn a_password_dialog_ends_a_join_with_the_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    w.mark_joining();
    w.feed_lines(&[PASSWORD_DIALOG], Instant::now());
    let s = w.poll(Poll { running: true, exit_code: None }, Instant::now());
    assert_eq!(s.stage, Stage::Error);
    assert!(s.error.unwrap().contains("Invalid Server Password"));
    assert!(s.next_step.unwrap().contains("--password-stdin"));
    // The same dialog at the menu (no join running) is not an error.
    let mut idle = watch(dir.path());
    idle.feed_lines(&[r#"{"kind":"payload_loaded","version":1}"#, PASSWORD_DIALOG], Instant::now());
    assert_ne!(idle.poll(Poll { running: true, exit_code: None }, Instant::now()).stage, Stage::Error);
    assert!(dialog_failure(&UiDialog { kind: "confirm".into(), ..UiDialog::default() }).is_none());
}

#[test]
fn loading_screen_and_world_connected_drive_the_join_without_heartbeats() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = watch(dir.path());
    w.mark_joining();
    w.feed_lines(&[r#"{"kind":"ui_screen","screen":"loading","from":"main_menu"}"#], Instant::now());
    assert_eq!(w.poll(Poll { running: true, exit_code: None }, Instant::now()).stage, Stage::LoadingMap);
    w.feed_lines(&[r#"{"kind":"world_connected","map":"TheIsland"}"#], Instant::now());
    let s = w.poll(Poll { running: true, exit_code: None }, Instant::now());
    assert_eq!((s.stage, s.map.as_deref()), (Stage::InGame, Some("TheIsland")));
    w.feed_lines(&[r#"{"kind":"world_disconnected","map":"TheIsland","reason":""}"#], Instant::now());
    assert_eq!(w.poll(Poll { running: true, exit_code: None }, Instant::now()).stage, Stage::Menu);
}

#[test]
fn event_stream_follows_the_file_with_stages_and_exit() {
    let dir = tempfile::tempdir().unwrap();
    append(dir.path(), &[r#"{"t_ms":1,"kind":"payload_loaded","msg":"old session","version":1}"#]);
    let cfg = WatchConfig { win64: dir.path().to_path_buf(), steamapps_dirs: vec![] };
    let mut st = EventStream::new(cfg.clone(), Some(42));
    let run = Poll { running: true, exit_code: None };
    let (_, evs) = st.poll(run, Instant::now());
    assert!(evs.is_empty(), "lines before the stream started are not replayed: {evs:?}");
    append(dir.path(), &[
        r#"{"t_ms":10,"kind":"arkjoin_ipc_received","msg":"h:7777 (agent)"}"#,
        r#"{"t_ms":20,"kind":"ui_screen","screen":"loading","from":"main_menu"}"#,
        r#"{"t_ms":30,"kind":"world_connected","map":"TheIsland"}"#,
    ]);
    let (snap, evs) = st.poll(run, Instant::now());
    assert_eq!(snap.stage, Stage::InGame);
    let kinds: Vec<_> = evs.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["screen", "connected", "join_stage"]);
    assert!(event_matches(evs.last().unwrap(), "join_stage:in_game"));
    let (_, evs) = st.poll(Poll { running: false, exit_code: Some(0) }, Instant::now());
    assert_eq!(evs.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["closed"]);
    // `recent` replays this session's events from the tail.
    let r = recent(&cfg, 2);
    assert_eq!(r.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["screen", "connected"]);
}

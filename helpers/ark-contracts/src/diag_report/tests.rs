use super::scrub::Scrubber;
use super::*;

fn s(text: &str) -> String {
    Scrubber::new(["JonPC", "jdoe", "NoisemakerJon"]).scrub(text)
}

#[test]
fn user_paths_lose_the_user_name() {
    assert_eq!(s(r"C:\Users\jdoe\AppData\Local\OpenARK"), r"<user>\AppData\Local\OpenARK"); // public-leak: ok
    assert_eq!(s(r"open D:\Users\Jon Smith\ark.log failed"), r"open <user>\ark.log failed"); // public-leak: ok
    assert_eq!(s(r#"{"path":"C:\\Users\\Someone\\Saved\\Logs"}"#), r#"{"path":"<user>\\Saved\\Logs"}"#); // public-leak: ok
    assert_eq!(s("/home/ark/ShooterGame/x.so"), "<user>/ShooterGame/x.so"); // public-leak: ok
    assert_eq!(s(r"E:\SteamLibrary\steamapps\common\ARK"), r"E:\SteamLibrary\steamapps\common\ARK");
}

#[test]
fn secrets_and_player_names_in_key_values() {
    assert_eq!(
        s("TheIsland?listen?Name=Jon Smith?ServerPassword=hunter2?AdminPassword=x"),
        "TheIsland?listen?Name=<player>?ServerPassword=<redacted>?AdminPassword=<redacted>"
    );
    assert_eq!(s(r#"{"password":"p@ss word","map":"TheIsland"}"#), r#"{"password":"<redacted>","map":"TheIsland"}"#);
    assert_eq!(s("join -password=abc123 now"), "join -password=<redacted> now");
    assert_eq!(s("auth token: deadbeef, ok"), "auth token: <redacted>, ok");
    assert_eq!(s("player_name=Bob kicked"), "player_name=<player> kicked");
    assert_eq!(s("steam ticket=14000000abcdef"), "steam ticket=<redacted>");
    // Non-sensitive keys and times stay.
    assert_eq!(s("map=TheIsland at 12:30:45 frame_ms=210"), "map=TheIsland at 12:30:45 frame_ms=210");
}

#[test]
fn known_names_ids_ips_and_emails() {
    assert_eq!(s("Welcome NoisemakerJon on JONPC"), "Welcome <name> on <name>");
    assert_eq!(s("JonPCX is a different word"), "JonPCX is a different word");
    assert_eq!(s("kicked 76561198012345678 (id 7656119801234567)"), "kicked <steamid> (id 7656119801234567)");
    assert_eq!(s("connect 203.0.113.166:7777 failed."), "connect <ip>:7777 failed.");
    assert_eq!(s("v1.2.3 ok; 999.1.1.1 not an ip"), "v1.2.3 ok; 999.1.1.1 not an ip");
    assert_eq!(s("bound [fe80::1c2:3]:27015 and ::1"), "bound [<ip>]:27015 and <ip>");
    assert_eq!(s("UWorld::Tick+0x1c (ShooterGame.exe)"), "UWorld::Tick+0x1c (ShooterGame.exe)");
    assert_eq!(s("mail jon.doe+ark@example.com."), "mail <email>.");
}

#[test]
fn scrub_is_idempotent_and_handles_unicode() {
    let once = s(r"C:\Users\jdoe\x Name=Zoë 10.0.0.1 ünïcode 76561198012345678"); // public-leak: ok
    assert_eq!(once, s(&once));
    assert_eq!(Scrubber::new(["Zoë"]).scrub("hi zoë!"), "hi <name>!");
}

fn report() -> DiagReport {
    DiagReport {
        schema: SCHEMA,
        source: "client".into(),
        install_id: "dr-0123456789abcdef".into(),
        app_version: "v0.1.0".into(),
        mode: "tiny".into(),
        events: vec![DiagEvent::new("crash", 1, "access violation")],
        ..Default::default()
    }
}

#[test]
fn validate_accepts_known_shapes_only() {
    assert_eq!(report().validate(), Ok(()));
    let mut r = report();
    r.source = "toaster".into();
    assert!(r.validate().is_err());
    let mut r = report();
    r.install_id = "PLAYER-PC".into();
    assert!(r.validate().is_err());
    let mut r = report();
    r.events.clear();
    assert!(r.validate().is_err());
    let mut r = report();
    r.events[0].kind = "keylog".into();
    assert!(r.validate().is_err());
}

#[test]
fn sanitize_caps_and_scrubs_every_text_field() {
    let mut r = report();
    r.payload_sha = Some("not-a-sha".into());
    let mut e = DiagEvent::new("join_failure", 2, format!("Join failed for jdoe at 10.1.2.3 {}", "x".repeat(2000)));
    e.map = Some("TheIsland?Name=jdoe".into());
    e.frames = (0..40).map(|i| format!(r"C:\Users\jdoe\f{i}")).collect(); // public-leak: ok
    e.stats = (0..50).map(|i| (format!("k{i:02}"), i as f64)).collect();
    e.stats.insert("bad key!".into(), 1.0);
    e.stats.insert("nan".into(), f64::NAN);
    r.events = vec![e; MAX_EVENTS + 40];
    r.sanitize(&Scrubber::new(["jdoe"]));
    assert_eq!(r.payload_sha, None);
    assert_eq!(r.events.len(), MAX_EVENTS);
    let e = &r.events[0];
    assert!(e.summary.starts_with("Join failed for <name> at <ip> x") && e.summary.len() <= MAX_TEXT);
    assert_eq!(e.map.as_deref(), Some("TheIsland?Name=<player>"));
    assert_eq!((e.frames.len(), e.frames[0].as_str()), (MAX_FRAMES, r"<user>\f0"));
    assert_eq!(e.stats.len(), MAX_STATS);
    assert!(!e.stats.contains_key("bad key!") && !e.stats.contains_key("nan"));
    assert_eq!(r.validate(), Ok(()));
}

#[test]
fn new_kinds_validate_and_urgency_rules() {
    let mut r = report();
    r.events = vec![
        DiagEvent::new("app_step", 1, "click Join"),
        DiagEvent::new("app_error", 2, "Steam not running"),
        DiagEvent::new("app_freeze", 3, "UI thread blocked 2.4 s"),
        DiagEvent::new("join_stage", 4, "loading_map TheIsland"),
        DiagEvent::new("mods_progress", 5, "2/8 ready, 140 MB"),
    ];
    assert_eq!(r.validate(), Ok(()));
    assert!(!r.events[0].is_urgent());
    assert!(r.events[1].is_urgent());
    assert!(r.events[2].is_urgent());
    assert!(!r.events[3].is_urgent());
    assert!(!r.events[4].is_urgent());

    let mut switch_on = DiagEvent::new("app_step", 6, "Diagnostics enabled");
    switch_on.detail = Some("switch_on".into());
    assert!(switch_on.is_urgent());

    let mut stuck = DiagEvent::new("join_stage", 7, "stuck in connecting");
    stuck.detail = Some("stuck".into());
    assert!(stuck.is_urgent());

    let mut stalled = DiagEvent::new("mods_progress", 8, "mods stalled at 0/8");
    stalled.detail = Some("stalled".into());
    assert!(stalled.is_urgent());

    let mut big_hitch = DiagEvent::new("hitches", 9, "1 hitches, worst 103900 ms");
    big_hitch.stats.insert("max_ms".into(), 103_900.0);
    assert!(big_hitch.is_urgent());
}

#[cfg(feature = "serde")]
#[test]
fn json_roundtrip_rejects_unknown_fields() {
    let text = serde_json::to_string(&report()).unwrap();
    assert_eq!(serde_json::from_str::<DiagReport>(&text).unwrap(), report());
    let extra = text.replacen('{', r#"{"ip":"1.2.3.4","#, 1);
    assert!(serde_json::from_str::<DiagReport>(&extra).is_err());
}

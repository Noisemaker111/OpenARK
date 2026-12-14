//! Agent event stream, payload side: every 250 ms on the game thread, sample the screen
//! (`ui::snapshot`), the phase, the map and whether the player has a body, diff it with the
//! last sample ([`diff`], pure) and write each change to the diag log
//! (`ark_contracts::agent_ui::diag_kind`). OpenARK tails that log (`game events`), so the
//! stream needs no pipe round-trip and survives crashes and hot-swaps.

use ark_contracts::agent_ui::{UiDialog, diag_kind};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_millis(250);

/// What one sample saw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub screen: String,
    pub top: Option<String>,
    pub dialog: Option<UiDialog>,
    pub phase: String,
    pub map: String,
    pub pawn: bool,
}

/// Session facts the diff carries between samples.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracker {
    /// The joined world's map while the player is in it.
    pub connected: Option<String>,
    pub dead: bool,
    /// Last error-like dialog text, given as the reason of a following disconnect.
    pub last_error: Option<String>,
}

/// One diag event to write: kind, message, extra fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Emit {
    pub kind: &'static str,
    pub msg: String,
    pub extra: Value,
}

fn is_menu_map(map: &str) -> bool {
    map.is_empty() || map.eq_ignore_ascii_case("MainMenu") || map.eq_ignore_ascii_case("Entry")
}

fn emit(kind: &'static str, msg: impl Into<String>, extra: Value) -> Emit {
    Emit { kind, msg: msg.into(), extra }
}

fn dialog_key(d: &Option<UiDialog>) -> Option<(&str, &str, &str)> {
    d.as_ref().map(|d| (d.kind.as_str(), d.title.as_str(), d.message.as_str()))
}

/// Events between two samples. `prev = None` is the first sample of this payload (start or
/// hot-swap): it reports the screen as `initial` and adopts an existing world silently, so a
/// swap never looks like a fresh connect.
pub fn diff(prev: Option<&Sample>, next: &Sample, t: &mut Tracker) -> Vec<Emit> {
    let mut out = Vec::new();
    let in_world = next.pawn && next.phase == "in_world" && !is_menu_map(&next.map);
    let Some(prev) = prev else {
        out.push(emit(diag_kind::SCREEN, next.screen.clone(), json!({ "screen": next.screen, "top": next.top, "initial": true })));
        if let Some(d) = &next.dialog {
            out.push(emit(diag_kind::DIALOG, d.kind.clone(), json!({ "dialog": d })));
        }
        if in_world {
            t.connected = Some(next.map.clone());
        }
        return out;
    };
    if prev.screen != next.screen {
        out.push(emit(diag_kind::SCREEN, next.screen.clone(), json!({ "screen": next.screen, "from": prev.screen, "top": next.top })));
    }
    if dialog_key(&prev.dialog) != dialog_key(&next.dialog) {
        match &next.dialog {
            Some(d) => {
                if matches!(d.kind.as_str(), "error" | "timeout" | "mod_mismatch" | "password") {
                    t.last_error = Some(format!("{} {}", d.title, d.message).trim().to_string());
                }
                out.push(emit(diag_kind::DIALOG, d.kind.clone(), json!({ "dialog": d })));
            }
            None => {
                let kind = prev.dialog.as_ref().map(|d| d.kind.clone()).unwrap_or_default();
                out.push(emit(diag_kind::DIALOG_CLOSED, kind.clone(), json!({ "dialog_kind": kind })));
            }
        }
    }
    match &t.connected {
        None if in_world => {
            t.connected = Some(next.map.clone());
            t.dead = false;
            t.last_error = None;
            out.push(emit(diag_kind::CONNECTED, next.map.clone(), json!({ "map": next.map })));
        }
        Some(map) if is_menu_map(&next.map) && next.phase != "loading" => {
            let reason = t.last_error.take().unwrap_or_default();
            out.push(emit(diag_kind::DISCONNECTED, reason.clone(), json!({ "map": map, "reason": reason })));
            t.connected = None;
            t.dead = false;
        }
        Some(map) if *map == next.map && next.phase != "loading" => {
            if prev.pawn && !next.pawn && !t.dead {
                t.dead = true;
                out.push(emit(diag_kind::DEATH, map.clone(), json!({ "map": map })));
            } else if t.dead && next.pawn {
                t.dead = false;
                out.push(emit(diag_kind::RESPAWN, map.clone(), json!({ "map": map })));
            }
        }
        Some(map) if *map != next.map && !is_menu_map(&next.map) && in_world => {
            // Server travel (another map of the cluster) without a menu in between.
            out.push(emit(diag_kind::DISCONNECTED, "travel", json!({ "map": map, "reason": "travel" })));
            out.push(emit(diag_kind::CONNECTED, next.map.clone(), json!({ "map": next.map })));
            t.connected = Some(next.map.clone());
            t.dead = false;
        }
        _ => {}
    }
    out
}

/// The `extra_json_fields` string `diag::event` wants: the object's fields without braces.
pub fn extra_fields(v: &Value) -> String {
    let s = v.to_string();
    s.strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or("").to_string()
}

/// True after the tracker saw the player die in this world and before a pawn
/// returns (Stage 56: the spawn widget then means respawn, not first spawn).
pub fn survivor_died_here() -> bool {
    STATE.try_lock().map(|st| st.tracker.dead).unwrap_or(false)
}

/// The screen key of the last UI sample (`engrams`, `inventory`, `in_world`...), if any.
pub fn current_screen() -> Option<String> {
    STATE.try_lock().ok().and_then(|st| st.last.as_ref().map(|l| l.screen.clone())).filter(|s| !s.is_empty())
}

struct State {
    last: Option<Sample>,
    tracker: Tracker,
    at: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { last: None, tracker: Tracker { connected: None, dead: false, last_error: None }, at: None });

/// Game-thread sampler, called every tick from `agent::on_game_tick`; `view` gives
/// (phase, map, has pawn, local controller) and runs only when a sample is due.
pub fn on_tick(view: impl FnOnce() -> (&'static str, String, bool, usize)) {
    let Ok(mut st) = STATE.try_lock() else { return };
    if st.at.is_some_and(|t| t.elapsed() < PERIOD) {
        return;
    }
    st.at = Some(Instant::now());
    let (phase, map, pawn, pc) = view();
    let map = map.as_str();
    if st.last.as_ref().is_some_and(|l| l.map != map) {
        super::ui::forget_classes();
    }
    let ui = super::ui::snapshot(phase, pc);
    let next = Sample { screen: ui.screen, top: ui.top, dialog: ui.dialog, phase: phase.to_string(), map: map.to_string(), pawn };
    let State { last, tracker, .. } = &mut *st;
    for e in diff(last.as_ref(), &next, tracker) {
        crate::diag::event(e.kind, &e.msg, &extra_fields(&e.extra));
    }
    *last = Some(next);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(screen: &str, phase: &str, map: &str, pawn: bool) -> Sample {
        Sample { screen: screen.into(), phase: phase.into(), map: map.into(), pawn, ..Sample::default() }
    }

    fn kinds(v: &[Emit]) -> Vec<&'static str> {
        v.iter().map(|e| e.kind).collect()
    }

    #[test]
    fn a_join_then_death_respawn_and_disconnect() {
        let mut t = Tracker::default();
        let menu = s("main_menu", "main_menu", "MainMenu", false);
        assert_eq!(kinds(&diff(None, &menu, &mut t)), ["ui_screen"]);
        let loading = s("loading", "loading", "TheIsland", false);
        assert_eq!(kinds(&diff(Some(&menu), &loading, &mut t)), ["ui_screen"]);
        let spawn = s("character_creation", "character_creation", "TheIsland", false);
        assert_eq!(kinds(&diff(Some(&loading), &spawn, &mut t)), ["ui_screen"]);
        let world = s("in_world", "in_world", "TheIsland", true);
        let e = diff(Some(&spawn), &world, &mut t);
        assert_eq!(kinds(&e), ["ui_screen", "world_connected"]);
        assert_eq!(e[1].extra["map"], "TheIsland");
        let dead = s("character_creation", "character_creation", "TheIsland", false);
        assert_eq!(kinds(&diff(Some(&world), &dead, &mut t)), ["ui_screen", "player_death"]);
        assert_eq!(kinds(&diff(Some(&dead), &dead, &mut t)), Vec::<&str>::new(), "no repeat");
        assert_eq!(kinds(&diff(Some(&dead), &world, &mut t)), ["ui_screen", "player_respawn"]);
        let mut err = menu.clone();
        err.screen = "dialog".into();
        err.dialog = Some(UiDialog { kind: "error".into(), title: "Network Error".into(), message: "Connection lost".into(), ..UiDialog::default() });
        let e = diff(Some(&world), &err, &mut t);
        assert_eq!(kinds(&e), ["ui_screen", "ui_dialog", "world_disconnected"]);
        assert_eq!(e[2].extra["reason"], "Network Error Connection lost");
        assert_eq!(kinds(&diff(Some(&err), &menu, &mut t)), ["ui_screen", "ui_dialog_closed"]);
        assert_eq!(t, Tracker::default());
    }

    #[test]
    fn a_hot_swap_mid_game_is_not_a_new_connect() {
        let mut t = Tracker::default();
        let world = s("in_world", "in_world", "TheIsland", true);
        let e = diff(None, &world, &mut t);
        assert_eq!(kinds(&e), ["ui_screen"]);
        assert_eq!(e[0].extra["initial"], true);
        assert_eq!(t.connected.as_deref(), Some("TheIsland"));
        assert!(diff(Some(&world), &world, &mut t).is_empty());
    }

    #[test]
    fn loading_between_maps_is_travel_not_death() {
        let mut t = Tracker { connected: Some("TheIsland".into()), ..Tracker::default() };
        let world = s("in_world", "in_world", "TheIsland", true);
        let loading = s("loading", "loading", "TheIsland", false);
        assert_eq!(kinds(&diff(Some(&world), &loading, &mut t)), ["ui_screen"], "loading is not death");
        let rag = s("in_world", "in_world", "Ragnarok", true);
        assert_eq!(kinds(&diff(Some(&loading), &rag, &mut t)), ["ui_screen", "world_disconnected", "world_connected"]);
        assert_eq!(t.connected.as_deref(), Some("Ragnarok"));
    }

    #[test]
    fn dialog_text_changes_are_new_dialog_events() {
        let mut t = Tracker::default();
        let mut a = s("dialog", "main_menu", "MainMenu", false);
        a.dialog = Some(UiDialog { kind: "notice".into(), message: "one".into(), ..UiDialog::default() });
        let mut b = a.clone();
        b.dialog.as_mut().unwrap().message = "two".into();
        let e = diff(Some(&a), &b, &mut t);
        assert_eq!(kinds(&e), ["ui_dialog"]);
        assert_eq!(e[0].extra["dialog"]["message"], "two");
    }

    #[test]
    fn extra_fields_strip_the_braces() {
        assert_eq!(extra_fields(&json!({ "map": "TheIsland" })), "\"map\":\"TheIsland\"");
        assert_eq!(extra_fields(&json!({})), "");
    }
}

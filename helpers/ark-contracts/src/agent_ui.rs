//! What the agent sees on ARK's screen, and the event stream it reacts to (Stage 35).
//!
//! Screens: the payload walks `UShooterGameViewportClient::ViewportContentStack` (every open
//! `UPrimalUI`, bottom to top), names each widget's native `UUI_*` class, and folds in the
//! game phase (`agent::GameState::phase`) to pick one [`SCREENS`] key with
//! [`classify_screen`]. A dialog on top (confirmation, notification, text entry, the
//! browser's password panel, the main menu's connecting panel) is reported as a
//! [`UiDialog`] with its text and buttons.
//!
//! Events: the payload writes `ui_*` / `player_*` / `world_*` lines to its diag log
//! (`ark-render-diag.jsonl`, the same bus `game status` reads), so the stream survives
//! crashes and hot-swaps. OpenARK folds those lines, the launch/join stage model and the
//! crash/exit checks into [`AgentEvent`]s (`OpenARK.exe game events`).

/// Every screen key [`classify_screen`] can return (Stage 56 adds `dead`,
/// `mod_download` and `unknown`; drivers refuse on `unknown` with the raw
/// widget list instead of guessing a screen name).
pub const SCREENS: [&str; 18] = [
    "dialog",
    "password",
    "connecting",
    "loading",
    "mod_download",
    "server_browser",
    "main_menu",
    "character_creation",
    "dead",
    "inventory",
    "engrams",
    "tribe",
    "map",
    "pause",
    "options",
    "chat",
    "in_world",
    "unknown",
];

/// Diag-log kinds the payload writes for the agent stream (`ark-render` `agent::events`).
pub mod diag_kind {
    /// The screen changed. Fields: `screen`, `from`, `top` (native class on top).
    pub const SCREEN: &str = "ui_screen";
    /// A dialog appeared or its text changed. Fields: `dialog` (a [`super::UiDialog`]).
    pub const DIALOG: &str = "ui_dialog";
    /// The dialog went away. Fields: `dialog_kind`.
    pub const DIALOG_CLOSED: &str = "ui_dialog_closed";
    /// The player has a body in a joined world (first time per world). Fields: `map`.
    pub const CONNECTED: &str = "world_connected";
    /// Back at the main menu after being in a joined world. Fields: `map`, `reason`.
    pub const DISCONNECTED: &str = "world_disconnected";
    /// The body died or was lost in the same world. Fields: `map`.
    pub const DEATH: &str = "player_death";
    /// A body again after a death. Fields: `map`.
    pub const RESPAWN: &str = "player_respawn";
}

/// One open widget, bottom to top.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct UiWidget {
    /// Object class name (often a Blueprint, e.g. `MainMenu_C`).
    pub class: String,
    /// First native `UI_*` class in its chain (`UI_MainMenu`), or the class when none.
    pub native: String,
    pub visible: bool,
}

/// A dialog the player would have to answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct UiDialog {
    /// See [`dialog_kind`].
    pub kind: String,
    pub title: String,
    pub message: String,
    /// Names accepted by `UiClick` while this dialog is up.
    pub buttons: Vec<String>,
    /// Names accepted by `UiFill`.
    pub fields: Vec<String>,
}

/// One visible control on any open panel (Stage 56): what `UiClick`/`UiFill`
/// accept, with a stable id so drivers never have to guess from pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct UiControl {
    /// Stable id: `<panel native class>:<name>`, e.g. `UI_ListSessions:join`.
    pub id: String,
    /// Display label (the control's agent name; dialog text rides on the dialog).
    pub label: String,
    /// `button` or `field`.
    pub kind: String,
    /// The widget exists on its panel right now (not merely declared).
    pub enabled: bool,
    /// Native panel class the control belongs to.
    pub panel: String,
}

/// `AgentRequest::Ui` answer (`AgentResponse::ui`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct UiState {
    /// One of [`SCREENS`]; dialogs are `dialog` with the kind/title in `dialog`.
    pub screen: String,
    /// `GameState::phase` the screen was classified with.
    pub phase: String,
    /// Native class of the top visible widget.
    pub top: Option<String>,
    pub widgets: Vec<UiWidget>,
    pub dialog: Option<UiDialog>,
    /// Clickable on the current screen (`UiClick`), dialog buttons first.
    pub buttons: Vec<String>,
    /// Fillable on the current screen (`UiFill`).
    pub fields: Vec<String>,
    /// Every visible control across all open panels (Stage 56; empty when an
    /// older payload answers, where `buttons`/`fields` still apply).
    pub controls: Vec<UiControl>,
}

/// What the payload knows besides the widget stack, for [`classify_screen`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenFacts<'a> {
    /// `GameState::phase`: main_menu | loading | character_creation | in_world.
    pub phase: &'a str,
    /// A dialog kind from [`dialog_kind`] when one is up.
    pub dialog: Option<&'a str>,
    /// `UUI_Hub::ActiveSubMenuType` (`EHubSubMenu`: 0 inventory, 1 engrams, 2 tribe, ...).
    pub hub_tab: Option<i32>,
    pub chat_open: bool,
    pub map_open: bool,
    /// The survivor died and the spawn/respawn widget is showing (the payload
    /// tracks pawn loss inside a joined world).
    pub dead: bool,
    /// Loading with mods still downloading (the loading screen's
    /// "Installing N mod(s)…" status, read by the payload's mod panel).
    pub mod_download: bool,
}

/// One [`SCREENS`] key from the visible widgets' native classes (bottom to top) and facts.
/// Dialogs win, then loading, then the topmost widget that names a screen, then the phase.
pub fn classify_screen(natives: &[&str], facts: ScreenFacts<'_>) -> &'static str {
    match facts.dialog {
        Some("password") => return "password",
        Some("connecting") => return "connecting",
        Some(_) => return "dialog",
        None => {}
    }
    if facts.phase == "loading" {
        return if facts.mod_download { "mod_download" } else { "loading" };
    }
    for native in natives.iter().rev() {
        let screen = match *native {
            "UI_ListSessions" | "UI_ClusterServersListSessions" => "server_browser",
            "UI_Spawn" => {
                if facts.dead {
                    "dead"
                } else {
                    "character_creation"
                }
            }
            "UI_Hub" | "UI_Inventory" => match facts.hub_tab {
                Some(1) => "engrams",
                Some(2) => "tribe",
                _ => "inventory",
            },
            "UI_EngramsMenu" => "engrams",
            "UI_TribeManager" => "tribe",
            "UI_OptionsMenu" => "options",
            "UI_PauseMenu" => "pause",
            "UI_MainMenu" => "main_menu",
            _ => continue,
        };
        return screen;
    }
    if facts.map_open {
        return "map";
    }
    if facts.chat_open {
        return "chat";
    }
    match facts.phase {
        "in_world" => "in_world",
        "dead" => "dead",
        "character_creation" if natives.is_empty() => "character_creation",
        // Widgets are open but none names a known screen: say so (the raw
        // widget list rides in `UiState::widgets`) instead of guessing.
        _ if !natives.is_empty() => "unknown",
        _ => "main_menu",
    }
}

/// Dialog kind from its native class and text: `password`, `mod_mismatch`, `timeout`,
/// `error`, `connecting`, `text_entry`, `confirm` or `notice`.
pub fn dialog_kind(native: &str, title: &str, message: &str) -> &'static str {
    let text = format!("{title} {message}").to_ascii_lowercase();
    if native == "UI_ListSessions" || text.contains("password") {
        return "password";
    }
    if text.contains("mod") && (text.contains("mismatch") || text.contains("version") || text.contains("missing")) {
        return "mod_mismatch";
    }
    if native == "UI_MainMenu" {
        return "connecting";
    }
    // Stage 56: a connection timeout gets its own kind so goal drivers can
    // apply the retry-once rule instead of guessing from the title text.
    if text.contains("timed out") || text.contains("timeout") {
        return "timeout";
    }
    const ERROR_WORDS: [&str; 5] = ["error", "failed", "lost", "kicked", "banned"];
    if ERROR_WORDS.iter().any(|w| text.contains(w)) {
        return "error";
    }
    match native {
        "UI_TextEntry" | "UI_PinEntry" => "text_entry",
        "UI_GenericConfirmationDialog" => "confirm",
        _ => "notice",
    }
}

/// One event of `OpenARK.exe game events`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct AgentEvent {
    /// Payload clock (ms since the game started) when the payload wrote it.
    pub t_ms: Option<u64>,
    /// See [`EVENT_KINDS`].
    pub kind: String,
    /// `screen`: the new screen; `join_stage`: the stage key.
    pub value: Option<String>,
    /// `screen`: the previous screen.
    pub from: Option<String>,
    pub dialog: Option<UiDialog>,
    pub map: Option<String>,
    /// Human text (status line, failure reason, chat text, crash headline).
    pub text: Option<String>,
    /// `mods`: ready / total.
    pub ready: Option<u64>,
    pub total: Option<u64>,
}

/// Every [`AgentEvent::kind`] OpenARK emits.
pub const EVENT_KINDS: [&str; 15] = [
    "screen",
    "dialog",
    "dialog_closed",
    "join_stage",
    "connected",
    "disconnected",
    "death",
    "respawn",
    "chat",
    "mods",
    "mods_ready",
    "mods_failed",
    "swap",
    "crash",
    "closed",
];

/// Whether `ev` satisfies a `--until` spec: `kind` or `kind:value`. The value matches the
/// event's `value` (screen or stage), its dialog kind, or (case-insensitively) a word in its
/// text. `any` matches every event. Unknown kinds never match ([`until_is_valid`] says so).
pub fn event_matches(ev: &AgentEvent, spec: &str) -> bool {
    let spec = spec.trim();
    if spec == "any" {
        return true;
    }
    let (kind, want) = match spec.split_once(':') {
        Some((k, v)) => (k.trim(), Some(v.trim())),
        None => (spec, None),
    };
    if ev.kind != kind {
        return false;
    }
    let Some(want) = want.filter(|w| !w.is_empty()) else { return true };
    ev.value.as_deref() == Some(want)
        || ev.dialog.as_ref().is_some_and(|d| d.kind == want)
        || ev.text.as_deref().is_some_and(|t| t.to_ascii_lowercase().contains(&want.to_ascii_lowercase()))
}

/// `Err` with the valid kinds when a `--until` spec names no known event kind.
pub fn until_is_valid(spec: &str) -> Result<(), String> {
    let kind = spec.trim().split(':').next().unwrap_or("").trim();
    if kind == "any" || EVENT_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(format!("unknown event '{kind}'; use any, or one of: {} (optionally kind:value, e.g. screen:main_menu)", EVENT_KINDS.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(phase: &str) -> ScreenFacts<'_> {
        ScreenFacts { phase, ..ScreenFacts::default() }
    }

    #[test]
    fn screens_follow_the_top_widget_then_the_phase() {
        assert_eq!(classify_screen(&["UI_MainMenu"], facts("main_menu")), "main_menu");
        assert_eq!(classify_screen(&["UI_MainMenu", "UI_ListSessions"], facts("main_menu")), "server_browser");
        assert_eq!(classify_screen(&["UI_MainMenu", "UI_ListSessions"], facts("loading")), "loading");
        assert_eq!(classify_screen(&["UI_HudOverlay", "UI_Spawn"], facts("character_creation")), "character_creation");
        assert_eq!(classify_screen(&["UI_HudOverlay"], facts("in_world")), "in_world");
        assert_eq!(classify_screen(&["UI_HudOverlay", "UI_PauseMenu", "UI_OptionsMenu"], facts("in_world")), "options");
        assert_eq!(classify_screen(&[], facts("character_creation")), "character_creation");
        assert_eq!(classify_screen(&[], facts("")), "main_menu");
    }

    #[test]
    fn hub_tabs_map_and_chat_are_told_apart() {
        let hub = |tab| ScreenFacts { phase: "in_world", hub_tab: Some(tab), ..ScreenFacts::default() };
        assert_eq!(classify_screen(&["UI_Hub"], hub(0)), "inventory");
        assert_eq!(classify_screen(&["UI_Hub"], hub(1)), "engrams");
        assert_eq!(classify_screen(&["UI_Hub"], hub(2)), "tribe");
        let map = ScreenFacts { phase: "in_world", map_open: true, chat_open: true, ..ScreenFacts::default() };
        assert_eq!(classify_screen(&["UI_HudOverlay"], map), "map");
        let chat = ScreenFacts { phase: "in_world", chat_open: true, ..ScreenFacts::default() };
        assert_eq!(classify_screen(&["UI_HudOverlay"], chat), "chat");
    }

    #[test]
    fn dialogs_win_over_everything() {
        let with = |d| ScreenFacts { phase: "main_menu", dialog: Some(d), ..ScreenFacts::default() };
        assert_eq!(classify_screen(&["UI_MainMenu", "UI_ListSessions"], with("password")), "password");
        assert_eq!(classify_screen(&["UI_MainMenu"], with("connecting")), "connecting");
        assert_eq!(classify_screen(&["UI_MainMenu"], with("mod_mismatch")), "dialog");
        for s in ["password", "connecting", "dialog", "loading", "in_world", "map", "chat"] {
            assert!(SCREENS.contains(&s), "{s}");
        }
    }

    #[test]
    fn dialog_kinds_read_class_and_text() {
        assert_eq!(dialog_kind("UI_ListSessions", "", ""), "password");
        assert_eq!(dialog_kind("UI_GenericConfirmationDialog", "Server Password", "Enter the password"), "password");
        assert_eq!(dialog_kind("UI_Notification", "Error", "Invalid Server Password (Empty Password Field)"), "password");
        assert_eq!(dialog_kind("UI_Notification", "Mods", "Mod version mismatch with the server"), "mod_mismatch");
        assert_eq!(dialog_kind("UI_Notification", "Network Error", "Connection timed out"), "timeout");
        assert_eq!(dialog_kind("UI_Notification", "Host Connection Timeout", "Lost connection to host"), "timeout");
        assert_eq!(dialog_kind("UI_MainMenu", "", "Joining..."), "connecting");
        assert_eq!(dialog_kind("UI_GenericConfirmationDialog", "Quit", "Are you sure?"), "confirm");
        assert_eq!(dialog_kind("UI_TextEntry", "Name", "Rename"), "text_entry");
        assert_eq!(dialog_kind("UI_Notification", "Welcome", "Hello"), "notice");
    }

    #[test]
    fn until_specs_match_kind_value_dialog_and_text() {
        let screen = AgentEvent { kind: "screen".into(), value: Some("main_menu".into()), ..AgentEvent::default() };
        assert!(event_matches(&screen, "screen"));
        assert!(event_matches(&screen, "screen:main_menu"));
        assert!(!event_matches(&screen, "screen:in_world"));
        assert!(event_matches(&screen, "any"));
        let dialog = AgentEvent {
            kind: "dialog".into(),
            dialog: Some(UiDialog { kind: "mod_mismatch".into(), ..UiDialog::default() }),
            ..AgentEvent::default()
        };
        assert!(event_matches(&dialog, "dialog:mod_mismatch"));
        let gone = AgentEvent { kind: "disconnected".into(), text: Some("Connection TIMED OUT".into()), ..AgentEvent::default() };
        assert!(event_matches(&gone, "disconnected:timed out"));
        assert!(!event_matches(&gone, "connected"));
        assert!(until_is_valid("screen:main_menu").is_ok());
        assert!(until_is_valid("any").is_ok());
        assert!(until_is_valid("bogus").unwrap_err().contains("screen, dialog"));
    }

    #[test]
    fn dead_mod_download_and_unknown_screens_are_named_not_guessed() {
        // Death shows the spawn widget for a survivor who had a body: `dead`.
        let dead = ScreenFacts { phase: "character_creation", dead: true, ..ScreenFacts::default() };
        assert_eq!(classify_screen(&["UI_HudOverlay", "UI_Spawn"], dead), "dead");
        assert_eq!(classify_screen(&[], ScreenFacts { phase: "dead", ..ScreenFacts::default() }), "dead");
        // Loading while mods download is told apart from a plain load.
        let mods = ScreenFacts { phase: "loading", mod_download: true, ..ScreenFacts::default() };
        assert_eq!(classify_screen(&["UI_MainMenu"], mods), "mod_download");
        assert_eq!(classify_screen(&["UI_MainMenu"], facts("loading")), "loading");
        // Open widgets that name no known screen are `unknown`, never a guess;
        // an empty stack still falls back to the phase (boot before the menu).
        assert_eq!(classify_screen(&["UI_MysteryWidget"], facts("main_menu")), "unknown");
        assert_eq!(classify_screen(&["UI_MysteryWidget"], facts("character_creation")), "unknown");
        assert_eq!(classify_screen(&["UI_HudOverlay"], facts("in_world")), "in_world", "in-world hud widgets stay in_world");
        for s in ["dead", "mod_download", "unknown"] {
            assert!(SCREENS.contains(&s), "{s}");
        }
    }

    #[test]
    fn controls_round_trip_and_old_payloads_default_empty() {
        let ui = UiState {
            screen: "server_browser".into(),
            controls: vec![UiControl {
                id: "UI_ListSessions:join".into(),
                label: "join".into(),
                kind: "button".into(),
                enabled: true,
                panel: "UI_ListSessions".into(),
            }],
            ..UiState::default()
        };
        let line = serde_json::to_string(&ui).unwrap();
        assert_eq!(serde_json::from_str::<UiState>(&line).unwrap(), ui);
        // A protocol-2 payload has no `controls`: it must still parse (empty).
        let old: UiState = serde_json::from_str(r#"{"screen":"main_menu","phase":"main_menu","widgets":[],"buttons":[],"fields":[]}"#).unwrap();
        assert!(old.controls.is_empty());
    }

    #[test]
    fn shapes_round_trip_as_json() {
        let ui = UiState {
            screen: "password".into(),
            phase: "main_menu".into(),
            top: Some("UI_ListSessions".into()),
            widgets: vec![UiWidget { class: "ListSessions_C".into(), native: "UI_ListSessions".into(), visible: true }],
            dialog: Some(UiDialog { kind: "password".into(), buttons: vec!["accept".into(), "cancel".into()], fields: vec!["password".into()], ..UiDialog::default() }),
            buttons: vec!["accept".into()],
            fields: vec!["password".into()],
            controls: Vec::new(),
        };
        let line = serde_json::to_string(&ui).unwrap();
        assert_eq!(serde_json::from_str::<UiState>(&line).unwrap(), ui);
        let ev: AgentEvent = serde_json::from_str(r#"{"kind":"death","map":"TheIsland"}"#).unwrap();
        assert_eq!(ev.map.as_deref(), Some("TheIsland"));
    }
}

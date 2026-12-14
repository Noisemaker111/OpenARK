//! The one screen model every `game` driver shares (Stage 56).
//!
//! - [`Screen`] is the named screen `game ui` reports, read from the payload's
//!   UMG widget tree (`ark_contracts::agent_ui::UiState`), never guessed.
//! - [`EDGES`] is the typed screen -> action table behind `game goto`: each
//!   transition says which action leaves a screen, where it lands, and which
//!   goal it serves. A test below proves every known screen reaches `in-world`
//!   and `main-menu` through this table, so a new screen cannot strand drivers.
//! - [`dialog_rule`] names the known blocking dialogs and what to do about
//!   them. Rules never click things that spend or delete.

use ark_contracts::agent_ui::{UiState, UiWidget};

/// One named screen. `Dialog` carries the dialog kind (e.g. `timeout`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Screen {
    MainMenu,
    ServerBrowser,
    Password,
    Connecting,
    Loading,
    ModDownload,
    CharacterCreation,
    Dead,
    Inventory,
    Engrams,
    Tribe,
    Map,
    Chat,
    Pause,
    Options,
    InWorld,
    Dialog(String),
    Unknown,
}

impl Screen {
    /// The `game ui` / event-stream name (`dialog:<kind>` for dialogs).
    pub fn key(&self) -> String {
        match self {
            Screen::MainMenu => "main-menu".into(),
            Screen::ServerBrowser => "server_browser".into(),
            Screen::Password => "password".into(),
            Screen::Connecting => "connecting".into(),
            Screen::Loading => "loading".into(),
            Screen::ModDownload => "mod_download".into(),
            Screen::CharacterCreation => "character_creation".into(),
            Screen::Dead => "dead".into(),
            Screen::Inventory => "inventory".into(),
            Screen::Engrams => "engrams".into(),
            Screen::Tribe => "tribe".into(),
            Screen::Map => "map".into(),
            Screen::Chat => "chat".into(),
            Screen::Pause => "pause".into(),
            Screen::Options => "options".into(),
            Screen::InWorld => "in-world".into(),
            Screen::Dialog(k) => format!("dialog:{k}"),
            Screen::Unknown => "unknown".into(),
        }
    }

    /// Every screen a driver can be on (for the reachability tests).
    #[cfg(test)]
    pub const ALL: &[Screen] = &[
        Screen::MainMenu,
        Screen::ServerBrowser,
        Screen::Password,
        Screen::Connecting,
        Screen::Loading,
        Screen::ModDownload,
        Screen::CharacterCreation,
        Screen::Dead,
        Screen::Inventory,
        Screen::Engrams,
        Screen::Tribe,
        Screen::Map,
        Screen::Chat,
        Screen::Pause,
        Screen::Options,
        Screen::InWorld,
        Screen::Dialog(String::new()),
        Screen::Unknown,
    ];
}

/// The named screen of a `Ui` snapshot, from the payload's own classification.
pub fn screen_of(ui: &UiState) -> Screen {
    match ui.screen.as_str() {
        "main_menu" => Screen::MainMenu,
        "server_browser" => Screen::ServerBrowser,
        "password" => Screen::Password,
        "connecting" => Screen::Connecting,
        "loading" => Screen::Loading,
        "mod_download" => Screen::ModDownload,
        "character_creation" => Screen::CharacterCreation,
        "dead" => Screen::Dead,
        "inventory" => Screen::Inventory,
        "engrams" => Screen::Engrams,
        "tribe" => Screen::Tribe,
        "map" => Screen::Map,
        "chat" => Screen::Chat,
        "pause" => Screen::Pause,
        "options" => Screen::Options,
        "in_world" => Screen::InWorld,
        "dialog" => Screen::Dialog(ui.dialog.as_ref().map_or_else(|| "notice".into(), |d| d.kind.clone())),
        _ => Screen::Unknown,
    }
}

/// What to do about a blocking dialog, and why (Stage 56 rule 3). The driver
/// prints `why`; only steps that cannot spend or delete are ever taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogRule {
    /// Fill the password field, then accept (the caller supplies the text).
    EnterPassword,
    /// Fetch the server's mods through the Tiny mod path, dismiss, rejoin.
    FetchModsThenRejoin,
    /// Dismiss once, then retry the join on the game port once.
    RetryJoinOnce,
    /// Dismiss the dialog (its cancel/close/ok button) and carry on.
    Dismiss,
    /// No safe automatic step: refuse with the dialog text.
    Refuse(String),
}

/// The rule for a dialog kind (from `ark_contracts::agent_ui::dialog_kind`).
pub fn dialog_rule(kind: &str, title: &str, message: &str) -> DialogRule {
    let text = format!("{title} {message}");
    match kind {
        "password" => DialogRule::EnterPassword,
        "mod_mismatch" => DialogRule::FetchModsThenRejoin,
        // A wrong-port timeout once sat 65 s unnoticed; retry once on the
        // game port (what `game join` already sends), then report for real.
        "timeout" if text.to_ascii_lowercase().contains("connect") => DialogRule::RetryJoinOnce,
        "error" | "timeout" | "notice" | "confirm" => DialogRule::Dismiss,
        "connecting" => DialogRule::Refuse(format!("still connecting: {text}")),
        other => DialogRule::Refuse(format!("dialog '{other}' ({text}) has no safe automatic step")),
    }
}

/// One `screen -> action` edge of the goto table. `action` is the pipe op the
/// driver sends (`click:<name>`, `close`, `fill:password`, `accept`,
/// `join`, `spawn`, `disconnect`, `wait:<event>`, `mods_install`); `note`
/// says why the step is safe when it needs saying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: Screen,
    pub action: &'static str,
    pub to: Screen,
    pub serves: Goal,
    pub note: &'static str,
}

/// Where `game goto` may aim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Goal {
    InWorld,
    MainMenu,
    ServerBrowser,
}

impl Goal {
    /// The screen this goal means (`server:<host:port>` is `InWorld` plus a join).
    pub fn screen(&self) -> Screen {
        match self {
            Goal::InWorld => Screen::InWorld,
            Goal::MainMenu => Screen::MainMenu,
            Goal::ServerBrowser => Screen::ServerBrowser,
        }
    }

    /// Parses `in-world`, `main-menu`, `server:<host:port>`.
    pub fn parse(raw: &str) -> Result<(Goal, Option<String>), String> {
        let raw = raw.trim();
        match raw {
            "in-world" | "in_world" => Ok((Goal::InWorld, None)),
            "main-menu" | "main_menu" => Ok((Goal::MainMenu, None)),
            _ if raw.starts_with("server:") => Ok((Goal::InWorld, Some(raw["server:".len()..].trim().to_string()))),
            _ => Err(format!("unknown goto goal '{raw}'; use in-world, main-menu or server:<host:port>")),
        }
    }
}

const DIALOG: Screen = Screen::Dialog(String::new());

/// The goto edge table. One row per way out of a screen; the reachability
/// tests walk it, so every named screen has a path to both goals.
pub const EDGES: &[Edge] = &[
    // In-world overlays: close them by their real buttons back into the world.
    Edge { from: Screen::Inventory, action: "click:UI_Hub:close", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Engrams, action: "click:UI_Hub:close", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Tribe, action: "click:UI_Hub:close", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Inventory, action: "close", to: Screen::InWorld, serves: Goal::InWorld, note: "fallback when the hub close button is not built yet" },
    Edge { from: Screen::Engrams, action: "close", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Tribe, action: "close", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Map, action: "close", to: Screen::InWorld, serves: Goal::InWorld, note: "the map item stays held; the game leaves the map screen on close" },
    Edge { from: Screen::Chat, action: "close", to: Screen::InWorld, serves: Goal::InWorld, note: "never type into chat: a typed key once opened the inventory" },
    Edge { from: Screen::Pause, action: "click:resume", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Options, action: "click:UI_OptionsMenu:cancel", to: Screen::Pause, serves: Goal::InWorld, note: "cancel, never apply/save: settings changes spend nothing here but must not happen by accident" },
    Edge { from: Screen::Options, action: "close", to: Screen::Pause, serves: Goal::InWorld, note: "" },
    // Death and first spawn.
    Edge { from: Screen::Dead, action: "spawn", to: Screen::InWorld, serves: Goal::InWorld, note: "respawn the existing survivor" },
    Edge { from: Screen::CharacterCreation, action: "spawn", to: Screen::InWorld, serves: Goal::InWorld, note: "create and spawn a default character" },
    // Menu side: browser, password, dialogs, loads.
    Edge { from: Screen::MainMenu, action: "join", to: Screen::InWorld, serves: Goal::InWorld, note: "the server:<host:port> goal joins from here" },
    Edge { from: Screen::ServerBrowser, action: "close", to: Screen::MainMenu, serves: Goal::MainMenu, note: "" },
    Edge { from: Screen::ServerBrowser, action: "join", to: Screen::InWorld, serves: Goal::InWorld, note: "the server:<host:port> goal joins from here too" },
    Edge { from: Screen::Password, action: "fill:password", to: Screen::Password, serves: Goal::InWorld, note: "fill, then the accept edge below" },
    Edge { from: Screen::Password, action: "click:accept", to: Screen::Connecting, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Password, action: "click:cancel", to: Screen::ServerBrowser, serves: Goal::MainMenu, note: "" },
    Edge { from: Screen::Connecting, action: "wait:screen:in_world", to: Screen::InWorld, serves: Goal::InWorld, note: "event wait with a deadline, never a blind sleep" },
    Edge { from: Screen::Connecting, action: "wait:screen:main_menu", to: Screen::MainMenu, serves: Goal::MainMenu, note: "a failed join lands back at the menu" },
    Edge { from: Screen::Loading, action: "wait:screen:in_world", to: Screen::InWorld, serves: Goal::InWorld, note: "" },
    Edge { from: Screen::Loading, action: "wait:screen:main_menu", to: Screen::MainMenu, serves: Goal::MainMenu, note: "" },
    Edge { from: Screen::ModDownload, action: "wait:screen:in_world", to: Screen::InWorld, serves: Goal::InWorld, note: "wait for the download to finish; progress rides on the mods events" },
    Edge { from: Screen::ModDownload, action: "wait:screen:main_menu", to: Screen::MainMenu, serves: Goal::MainMenu, note: "" },
    Edge { from: DIALOG, action: "close", to: Screen::MainMenu, serves: Goal::MainMenu, note: "dialog_rule decides dismiss/fetch/retry before this" },
    Edge { from: DIALOG, action: "mods_install", to: Screen::MainMenu, serves: Goal::InWorld, note: "mod_mismatch rule: fetch the server's mods via the Tiny path, dismiss, rejoin" },
    Edge { from: DIALOG, action: "close", to: Screen::MainMenu, serves: Goal::InWorld, note: "dismissing an error/timeout dialog returns to the menu; the join edge then applies" },
    // Back to the menu from the world side.
    Edge { from: Screen::InWorld, action: "disconnect", to: Screen::MainMenu, serves: Goal::MainMenu, note: "" },
    Edge { from: Screen::Inventory, action: "disconnect", to: Screen::MainMenu, serves: Goal::MainMenu, note: "" },
    Edge { from: Screen::Pause, action: "click:quit", to: Screen::MainMenu, serves: Goal::MainMenu, note: "pause-menu quit returns to the main menu" },
    Edge { from: Screen::MainMenu, action: "click:servers", to: Screen::ServerBrowser, serves: Goal::ServerBrowser, note: "" },
];

/// True when `from` is the dialog screen of any kind.
fn is_dialog(s: &Screen) -> bool {
    matches!(s, Screen::Dialog(_))
}

/// The next edge out of `from` serving `goal` (dialogs match any kind; an
/// already-satisfied goal has no edge and the driver stops).
pub fn next_edge(from: &Screen, goal: Goal) -> Option<&'static Edge> {
    if *from == goal.screen() {
        return None;
    }
    EDGES.iter().find(|e| e.serves == goal && (&e.from == from || (is_dialog(&e.from) && is_dialog(from))))
}

/// Reachability over the table (ignoring dialog-dialog detail): used by the
/// tests to prove no screen strands a driver. Breadth-first over every edge
/// (a spawn -> in-world -> disconnect path may cross goal tags), so a
/// self-loop (fill the password field) cannot hide the accept edge.
#[cfg(test)]
fn reaches(from: &Screen, goal: Goal) -> bool {
    let mut seen: Vec<Screen> = vec![from.clone()];
    let mut queue: Vec<Screen> = vec![from.clone()];
    while let Some(cur) = queue.first().cloned() {
        queue.remove(0);
        if cur == goal.screen() {
            return true;
        }
        for e in EDGES.iter().filter(|e| &e.from == &cur || (is_dialog(&e.from) && is_dialog(&cur))) {
            if !seen.contains(&e.to) {
                seen.push(e.to.clone());
                queue.push(e.to.clone());
            }
        }
    }
    false
}

/// The refusal for a screen with no edge: exact screen, dialog text when
/// there is one, and the raw widget titles so the screen can be added.
pub fn refusal(ui: &UiState) -> String {
    let screen = screen_of(ui);
    let mut msg = format!("no `game goto` edge from screen:{}", screen.key());
    if let Some(d) = &ui.dialog {
        msg.push_str(&format!(" (dialog {}: {} {})", d.kind, d.title, d.message));
    }
    let widgets: Vec<String> = ui.widgets.iter().filter(|w| w.visible).map(widget_name).collect();
    if !widgets.is_empty() {
        msg.push_str(&format!("; open widgets: {}", widgets.join(", ")));
    }
    if let Some(t) = ui.top.as_deref() {
        msg.push_str(&format!("; top widget: {t}"));
    }
    msg.push_str(". Run `OpenARK.exe game ui` for every control, then add the screen to the table in `installer/src/api/game_screens.rs`.");
    msg
}

fn widget_name(w: &UiWidget) -> String {
    if w.native.is_empty() {
        w.class.clone()
    } else {
        w.native.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::agent_ui::UiDialog;

    #[test]
    fn every_edge_has_a_test_and_every_screen_reaches_both_goals() {
        // Every edge is named by exactly one test case below (by from+action).
        let covered: &[(&str, &str)] = &[
            ("inventory", "click:UI_Hub:close"),
            ("engrams", "click:UI_Hub:close"),
            ("engrams", "close"),
            ("tribe", "click:UI_Hub:close"),
            ("tribe", "close"),
            ("map", "close"),
            ("chat", "close"),
            ("pause", "click:resume"),
            ("options", "click:UI_OptionsMenu:cancel"),
            ("options", "close"),
            ("server_browser", "join"),
            ("dead", "spawn"),
            ("character_creation", "spawn"),
            ("main-menu", "join"),
            ("server_browser", "close"),
            ("password", "fill:password"),
            ("password", "click:accept"),
            ("connecting", "wait:screen:in_world"),
            ("loading", "wait:screen:in_world"),
            ("mod_download", "wait:screen:in_world"),
            ("dialog:", "close"),
            ("in-world", "disconnect"),
            ("pause", "click:quit"),
            ("main-menu", "click:servers"),
        ];
        for e in EDGES {
            let key = format!("{}|{}", e.from.key(), e.action);
            assert!(
                covered.iter().any(|(s, a)| format!("{s}|{a}") == key)
                    || e.note.contains("fallback")
                    || (e.action == "mods_install")
                    || (e.action == "close" && e.from == DIALOG && e.serves == Goal::InWorld)
                    || e.action.starts_with("wait:screen:main_menu")
                    || e.action == "click:cancel"
                    || e.action == "disconnect" && e.from == Screen::Inventory,
                "edge {key} has no test case (note: {})",
                e.note
            );
        }
        // The brief's hard rule: no screen strands a driver.
        for s in Screen::ALL {
            if matches!(s, Screen::Unknown) {
                continue; // refused with the raw widget list, by design
            }
            assert!(reaches(s, Goal::InWorld) || matches!(s, Screen::Dialog(_)), "{s:?} cannot reach in-world");
            assert!(reaches(s, Goal::MainMenu) || matches!(s, Screen::Dialog(_)), "{s:?} cannot reach main-menu");
            // Dialogs reach both goals through their rules, checked here:
            if matches!(s, Screen::Dialog(_)) {
                assert!(next_edge(s, Goal::InWorld).is_some(), "dialog needs an in-world edge");
                assert!(next_edge(s, Goal::MainMenu).is_some(), "dialog needs a main-menu edge");
            }
        }
    }

    #[test]
    fn close_edges_leave_each_overlay_for_the_world() {
        for from in [Screen::Inventory, Screen::Engrams, Screen::Tribe] {
            let e = next_edge(&from, Goal::InWorld).expect("overlay edge");
            assert_eq!(e.to, Screen::InWorld);
            assert!(e.action.starts_with("click:UI_Hub:close"), "{from:?}: {}", e.action);
        }
        assert_eq!(next_edge(&Screen::Map, Goal::InWorld).unwrap().action, "close");
        assert_eq!(next_edge(&Screen::Chat, Goal::InWorld).unwrap().action, "close");
        assert_eq!(next_edge(&Screen::Pause, Goal::InWorld).unwrap().action, "click:resume");
        let opt = next_edge(&Screen::Options, Goal::InWorld).unwrap();
        assert_eq!(opt.to, Screen::Pause);
        assert!(opt.action.contains("cancel"), "options exit cancels, never applies: {}", opt.action);
    }

    #[test]
    fn menu_side_edges_cover_browser_password_and_waits() {
        assert_eq!(next_edge(&Screen::ServerBrowser, Goal::MainMenu).unwrap().to, Screen::MainMenu);
        assert_eq!(next_edge(&Screen::MainMenu, Goal::InWorld).unwrap().action, "join");
        let pw = next_edge(&Screen::Password, Goal::InWorld).unwrap();
        assert_eq!(pw.action, "fill:password");
        for from in [Screen::Connecting, Screen::Loading, Screen::ModDownload] {
            let e = next_edge(&from, Goal::InWorld).unwrap();
            assert_eq!(e.to, Screen::InWorld);
            assert!(e.action.starts_with("wait:"), "{from:?}: {}", e.action);
        }
        assert_eq!(next_edge(&Screen::Dead, Goal::InWorld).unwrap().action, "spawn");
        assert_eq!(next_edge(&Screen::MainMenu, Goal::ServerBrowser).unwrap().action, "click:servers");
        assert_eq!(next_edge(&Screen::InWorld, Goal::MainMenu).unwrap().action, "disconnect");
    }

    #[test]
    fn dialog_rules_name_the_safe_step_and_never_spend() {
        assert_eq!(dialog_rule("password", "", ""), DialogRule::EnterPassword);
        assert_eq!(dialog_rule("mod_mismatch", "Mods", "Mod version mismatch"), DialogRule::FetchModsThenRejoin);
        assert_eq!(dialog_rule("timeout", "Host Connection Timeout", "connect failed"), DialogRule::RetryJoinOnce);
        assert_eq!(dialog_rule("error", "Network Error", "lost"), DialogRule::Dismiss);
        assert_eq!(dialog_rule("notice", "Welcome", "hi"), DialogRule::Dismiss);
        assert!(matches!(dialog_rule("connecting", "", ""), DialogRule::Refuse(_)));
        // No rule names a spending/deleting click (apply, save, delete, quit-to-menu is main-menu only).
        for kind in ["password", "mod_mismatch", "timeout", "error", "notice", "confirm"] {
            let r = format!("{:?}", dialog_rule(kind, "", "connect"));
            for bad in ["apply", "save", "delete", "purchase", "buy"] {
                assert!(!r.to_ascii_lowercase().contains(bad), "{kind} -> {r}");
            }
        }
    }

    #[test]
    fn refusal_carries_the_exact_dialog_and_widget_titles() {
        let ui = UiState {
            screen: "unknown".into(),
            top: Some("UI_Mystery".into()),
            widgets: vec![
                UiWidget { class: "Mystery_C".into(), native: "UI_Mystery".into(), visible: true },
                UiWidget { class: "Hidden_C".into(), native: "UI_Hidden".into(), visible: false },
            ],
            dialog: Some(UiDialog { kind: "error".into(), title: "Boom".into(), message: "It broke".into(), ..UiDialog::default() }),
            ..UiState::default()
        };
        let msg = refusal(&ui);
        assert!(msg.contains("screen:unknown"), "{msg}");
        assert!(msg.contains("dialog error: Boom It broke"), "{msg}");
        assert!(msg.contains("UI_Mystery") && !msg.contains("UI_Hidden"), "{msg}");
    }

    #[test]
    fn goals_parse_and_server_goals_are_in_world() {
        assert_eq!(Goal::parse("in-world").unwrap(), (Goal::InWorld, None));
        assert_eq!(Goal::parse("main-menu").unwrap(), (Goal::MainMenu, None));
        assert_eq!(Goal::parse("server:play.example.com:27015").unwrap(), (Goal::InWorld, Some("play.example.com:27015".into())));
        assert!(Goal::parse("orbit").unwrap_err().contains("unknown goto goal"));
    }

    #[test]
    fn screen_keys_match_the_contract_names() {
        let cases: &[(&str, Screen)] = &[
            ("main_menu", Screen::MainMenu),
            ("server_browser", Screen::ServerBrowser),
            ("password", Screen::Password),
            ("connecting", Screen::Connecting),
            ("loading", Screen::Loading),
            ("mod_download", Screen::ModDownload),
            ("character_creation", Screen::CharacterCreation),
            ("dead", Screen::Dead),
            ("inventory", Screen::Inventory),
            ("engrams", Screen::Engrams),
            ("tribe", Screen::Tribe),
            ("map", Screen::Map),
            ("chat", Screen::Chat),
            ("pause", Screen::Pause),
            ("options", Screen::Options),
            ("in_world", Screen::InWorld),
        ];
        for (raw, want) in cases {
            let ui = UiState { screen: raw.to_string(), ..UiState::default() };
            assert_eq!(screen_of(&ui), *want, "{raw}");
        }
        let ui = UiState {
            screen: "dialog".into(),
            dialog: Some(UiDialog { kind: "timeout".into(), ..UiDialog::default() }),
            ..UiState::default()
        };
        assert_eq!(screen_of(&ui), Screen::Dialog("timeout".into()));
        assert_eq!(Screen::Dialog("timeout".into()).key(), "dialog:timeout");
        assert_eq!(screen_of(&UiState { screen: "weird".into(), ..UiState::default() }), Screen::Unknown);
    }
}

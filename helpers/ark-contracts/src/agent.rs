//! Agent channel between OpenARK (CLI/MCP) and the in-game payload.
//!
//! Transport: the payload serves a Windows named pipe `\\.\pipe\openark-agent-<pid>` (one per
//! ShooterGame process; `<pid>` lets OpenARK find the live game). Each message is one line of
//! JSON (UTF-8, `\n`-terminated): the client writes an [`AgentRequest`], the payload answers
//! one [`AgentResponse`] line. Requests run on the game thread (queued from the pipe thread,
//! drained in the engine tick), never on the pipe thread.
//!
//! Long actions (join, wait-*) answer when done or when `timeout_ms` elapses, whichever first.
//! Secrets (server passwords) must never be logged or echoed in a response.

/// Server-browser filter names accepted by `BrowserList.filter` and `game browser --filter`,
/// with their `EListSessionStatus` (ShooterGame.pdb `enum EListSessionStatus::Type`) codes.
pub const BROWSER_FILTERS: [(&str, i32); 9] = [
    ("official", 0),
    ("unofficial", 1),
    ("history", 2),
    ("favorites", 3),
    ("friends", 4),
    ("lan", 5),
    ("listen", 6),
    ("unofficial-pc", 7),
    ("official-legacy", 8),
];

/// The accepted filter names joined for error/help text.
pub const BROWSER_FILTER_LIST: &str = "official, unofficial, history, favorites, friends, lan, listen, unofficial-pc, official-legacy";

/// Resolves a browser filter name to its `EListSessionStatus` code. `None`/empty means
/// `unofficial` (1); `_` and spaces count as `-`, case does not matter. Unknown names: `None`.
pub fn browser_search_type(filter: Option<&str>) -> Option<i32> {
    let raw = filter.unwrap_or("").trim();
    if raw.is_empty() {
        return Some(1);
    }
    let normalized: String = raw.chars().map(|c| if c == '_' || c == ' ' { '-' } else { c.to_ascii_lowercase() }).collect();
    BROWSER_FILTERS.iter().find(|(name, _)| *name == normalized).map(|(_, code)| *code)
}

/// Pipe name for a game process.
pub fn pipe_name(pid: u32) -> String {
    format!(r"\\.\pipe\openark-agent-{pid}")
}

/// Bumped on any change to the request/response shapes. 2: `Ui`/`UiClick`/`UiFill`/`UiClose`
/// and `AgentResponse::ui` (Stage 35); a protocol-1 payload answers those ops "bad request".
pub const AGENT_PROTOCOL: u32 = 2;

/// Movement/look input held for `ms` milliseconds (client-side, as a player would press it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct MoveInput {
    /// -1..1 forward/back.
    pub forward: f32,
    /// -1..1 right/left.
    pub right: f32,
    /// Degrees added to yaw / pitch over the hold.
    pub yaw: f32,
    pub pitch: f32,
    pub sprint: bool,
    pub jump: bool,
    pub crouch: bool,
    pub ms: u32,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(tag = "op", rename_all = "snake_case"))]
pub enum AgentRequest {
    /// Protocol version, payload version, pid.
    Hello,
    /// Snapshot: see [`GameState`].
    State,
    /// Run a console command as the local player controller (e.g. `stat fps`, `r.ScreenPercentage 80`).
    Console { command: String },
    /// Read game user settings (resolution, quality, FOV, sensitivity...) as key/value pairs.
    SettingsGet,
    /// Change settings by key (keys as returned by `SettingsGet`); applied and saved.
    SettingsSet { values: Vec<(String, String)> },
    /// Main-menu server browser: open it, optionally search, return the listed rows.
    /// `filter` is a server type (see [`browser_search_type`]); `None` means unofficial,
    /// because ASE's official servers are shut down and that list is always empty.
    /// `show_password`: `None`/`Some(true)` also lists password-protected servers (the
    /// default, so agents can find a passworded cluster); `Some(false)` hides them.
    /// `search` is also written into the browser's name-filter box, so the game's own
    /// row filter keeps only matching servers.
    BrowserList { filter: Option<String>, search: Option<String>, max_rows: Option<u32>, show_password: Option<bool>, timeout_ms: Option<u32> },
    /// Join a server, password optional; answers once the player has a pawn or on failure.
    /// With `query_port`, `address` is the game address (`host:game_port`; `host:0` means
    /// "read the game port from A2S_INFO on `query_port`"). Without it (older clients),
    /// `address` is `host:query_port` and the game port always comes from A2S_INFO.
    /// Optional `join_id` preserves one continuous join identifier from App/CLI into Payload.
    Join {
        address: String,
        password: Option<String>,
        timeout_ms: Option<u32>,
        query_port: Option<u16>,
        #[cfg_attr(any(feature = "serde", test), serde(default, skip_serializing_if = "Option::is_none"))]
        join_id: Option<String>,
    },
    /// Character creation: spawn a default character (first region) if not already in the world.
    Spawn { timeout_ms: Option<u32> },
    /// Return to the main menu.
    Disconnect,
    /// Hold movement/look input.
    Move(MoveInput),
    /// Look at an absolute rotation (degrees).
    Look { yaw: f32, pitch: f32 },
    /// Spend one level-up point on a stat (names as in [`PlayerStats`] keys, e.g. "health", "stamina", "weight").
    LevelUp { stat: String },
    /// Engrams: list (optionally only learnable now).
    Engrams { learnable_only: bool },
    /// Learn an engram by display name or blueprint path.
    LearnEngram { name: String },
    /// Named player action: "use", "reload", "fire", "inventory", "pickup", "eat", "drink",
    /// "suicide", "emote:<n>", "hotbar:<0-9>" ... Unknown names answer an error listing known ones.
    Action { name: String },
    /// Wait until a condition: "world", "menu", "pawn", "loading_done".
    WaitFor { what: String, timeout_ms: Option<u32> },
    /// Save a screenshot (PNG) of the game window to `path`.
    Screenshot { path: String },
    /// What is on screen: see [`crate::agent_ui::UiState`] (in `AgentResponse::ui`).
    Ui,
    /// Click a button by name as listed in `UiState::buttons` (e.g. "accept", "cancel",
    /// "join", "refresh", "respawn"). Answers with the `UiState` after the click.
    UiClick { target: String },
    /// Type `text` into a field listed in `UiState::fields` (e.g. "password", "name",
    /// "search"). The text is never logged or echoed (it may be a password).
    UiFill { field: String, text: String },
    /// Close the top dialog or menu (its close/cancel/ok button).
    UiClose,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct PlayerStats {
    pub level: u32,
    pub xp: f32,
    pub unspent_points: u32,
    pub engram_points: u32,
    /// Current / max per stat ("health", "stamina", "oxygen", "food", "water", "weight", "melee", "speed", "fortitude", "torpidity").
    pub stats: Vec<(String, f32, f32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct GameState {
    /// "main_menu" | "loading" | "character_creation" | "in_world" | "dead".
    pub phase: String,
    pub map: String,
    pub server: Option<String>,
    pub location: Option<[f32; 3]>,
    pub rotation: Option<[f32; 3]>,
    pub player: Option<PlayerStats>,
    pub fps: f32,
    #[cfg_attr(any(feature = "serde", test), serde(default, skip_serializing_if = "Option::is_none"))]
    pub join: Option<crate::join::JoinSnapshot>,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct ServerRow {
    pub name: String,
    pub address: String,
    pub map: String,
    pub players: u32,
    pub max_players: u32,
    pub ping: u32,
    pub password: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct EngramRow {
    pub name: String,
    pub blueprint: String,
    pub level: u32,
    pub cost: u32,
    pub learned: bool,
    pub learnable: bool,
}

/// One response line. `ok=false` carries `error` (plain words + next step).
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(any(feature = "serde", test), derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(any(feature = "serde", test), serde(default))]
pub struct AgentResponse {
    pub ok: bool,
    pub error: Option<String>,
    /// Free text: console output, action result, hello info.
    pub text: Option<String>,
    pub state: Option<GameState>,
    pub settings: Option<Vec<(String, String)>>,
    pub servers: Option<Vec<ServerRow>>,
    pub engrams: Option<Vec<EngramRow>>,
    pub ui: Option<crate::agent_ui::UiState>,
}

impl AgentResponse {
    pub fn ok() -> Self {
        Self { ok: true, ..Self::default() }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, error: Some(msg.into()), ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_as_one_json_line() {
        let reqs = [
            AgentRequest::State,
            AgentRequest::Console { command: "stat fps".into() },
            AgentRequest::Move(MoveInput { forward: 1.0, ms: 500, ..MoveInput::default() }),
            AgentRequest::LearnEngram { name: "Stone Pick".into() },
            AgentRequest::SettingsSet { values: vec![("FOV".into(), "90".into())] },
            AgentRequest::BrowserList { filter: Some("unofficial".into()), search: Some("Noisemakerjon".into()), max_rows: Some(10), show_password: Some(false), timeout_ms: None },
            AgentRequest::Ui,
            AgentRequest::UiClick { target: "accept".into() },
            AgentRequest::UiFill { field: "password".into(), text: "x".into() },
            AgentRequest::UiClose,
        ];
        for r in reqs {
            let line = serde_json::to_string(&r).unwrap();
            assert!(!line.contains('\n'));
            assert_eq!(serde_json::from_str::<AgentRequest>(&line).unwrap(), r);
        }
        let parsed: AgentRequest = serde_json::from_str(r#"{"op":"move","forward":1,"ms":300}"#).unwrap();
        assert_eq!(parsed, AgentRequest::Move(MoveInput { forward: 1.0, ms: 300, ..MoveInput::default() }));
    }

    #[test]
    fn browser_filter_names_map_to_pdb_search_types() {
        // EListSessionStatus::Type in ShooterGame.pdb: 0 SearchingOfficial, 1 SearchingUnofficial,
        // 2 History, 3 Favorites, 4 Friends, 5 LAN, 6 ListenServers, 7 UnOfficialPCServer, 8 OfficialLegacy.
        for (name, code) in BROWSER_FILTERS {
            assert_eq!(browser_search_type(Some(name)), Some(code), "{name}");
        }
        assert_eq!(browser_search_type(None), Some(1), "default is unofficial (official ASE is shut down)");
        assert_eq!(browser_search_type(Some("  ")), Some(1));
        assert_eq!(browser_search_type(Some("UNOFFICIAL_PC")), Some(7));
        assert_eq!(browser_search_type(Some("official legacy")), Some(8));
        assert_eq!(browser_search_type(Some("bogus")), None);
    }

    #[test]
    fn browser_list_without_filter_field_still_parses() {
        // Pre-filter payloads/clients: a missing `filter` field reads as None (= unofficial),
        // and a missing `show_password` reads as None (= show passworded servers).
        let req: AgentRequest = serde_json::from_str(r#"{"op":"browser_list","search":"x"}"#).unwrap();
        assert_eq!(req, AgentRequest::BrowserList { filter: None, search: Some("x".into()), max_rows: None, show_password: None, timeout_ms: None });
        let req: AgentRequest = serde_json::from_str(r#"{"op":"browser_list","show_password":false}"#).unwrap();
        assert_eq!(req, AgentRequest::BrowserList { filter: None, search: None, max_rows: None, show_password: Some(false), timeout_ms: None });
    }

    #[test]
    fn join_query_port_and_join_id_are_optional_on_the_wire() {
        // Older CLIs send no query_port or join_id: the address is host:query_port (payload resolves A2S).
        let old: AgentRequest = serde_json::from_str(r#"{"op":"join","address":"h:27015"}"#).unwrap();
        assert_eq!(old, AgentRequest::Join { address: "h:27015".into(), password: None, timeout_ms: None, query_port: None, join_id: None });
        let new = AgentRequest::Join {
            address: "h:7777".into(),
            password: None,
            timeout_ms: Some(5),
            query_port: Some(27015),
            join_id: Some("j-app-42".into()),
        };
        let line = serde_json::to_string(&new).unwrap();
        assert!(line.contains("\"query_port\":27015"), "{line}");
        assert!(line.contains("\"join_id\":\"j-app-42\""), "{line}");
        assert_eq!(serde_json::from_str::<AgentRequest>(&line).unwrap(), new);
    }

    #[test]
    fn game_state_join_snapshot_round_trips_and_defaults_to_none() {
        let old: GameState = serde_json::from_str(r#"{"phase":"main_menu","map":"MainMenu","fps":60.0}"#).unwrap();
        assert!(old.join.is_none());

        let snap = crate::join::JoinSnapshot {
            schema: crate::join::JOIN_STATE_SCHEMA,
            join_id: "j-state-1".into(),
            seq: 7,
            owner: crate::join::JoinOwner::Payload,
            source: crate::join::JoinSource::AgentPipe,
            stage: crate::join::JoinStage::LoadGameData,
            map: Some("TheIsland".into()),
            ..Default::default()
        };
        let state = GameState {
            phase: "loading".into(),
            map: "TheIsland".into(),
            server: Some("TheIsland".into()),
            location: None,
            rotation: None,
            player: None,
            fps: 42.0,
            join: Some(snap.clone()),
        };
        let line = serde_json::to_string(&state).unwrap();
        assert!(!line.contains('\n'));
        let decoded: GameState = serde_json::from_str(&line).unwrap();
        assert_eq!(decoded, state);
        assert_eq!(decoded.join, Some(snap));
    }

    #[test]
    fn pipe_is_per_process() {
        assert_eq!(pipe_name(42), r"\\.\pipe\openark-agent-42");
    }
}

// cli.rs — argv -> GUI launch, API command (`crate::api::COMMANDS`), MCP server, help or version.
// Global flags (paths, --json) may appear anywhere; everything else belongs to the command.

use crate::api::{self, Ctx, Entry};
use crate::game::Game;
use crate::patcher::PatcherConfig;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum LaunchMode {
    Gui(GuiLaunchArgs),
    Cli(ApiCall),
    Mcp(Globals),
    Help,
    CommandHelp(&'static Entry),
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiLaunchArgs {
    pub initial_game: Game,
    pub steam_root: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub stream_dir: Option<PathBuf>,
    pub payload_dir: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
    pub screenshot_path: Option<PathBuf>,
    pub screenshot_tab: u8,
    pub steam_running_override: Option<bool>,
}

/// Flags shared by every mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Globals {
    pub game: Option<Game>,
    pub json: bool,
    pub steam_root: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub stream_dir: Option<PathBuf>,
    pub payload_dir: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
    pub steam_running_override: Option<bool>,
}

impl Globals {
    pub fn config(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: self.steam_root.clone(),
            game_dir_override: self.game_dir.clone(),
            stream_dir_override: self.stream_dir.clone(),
            payload_dir_override: self.payload_dir.clone(),
            stream_origin_url: self.stream_origin_url.clone(),
            ram_mb: None,
            steam_running_override: self.steam_running_override,
        }
    }
    pub fn ctx(&self, stdin_free: bool) -> Ctx {
        Ctx::new(self.config(), self.game.unwrap_or(Game::Ase), stdin_free)
    }
}

/// One parsed API command: the table row plus its JSON args (deserialized by the command).
#[derive(Debug, Clone)]
pub struct ApiCall {
    pub command: &'static Entry,
    pub args: Value,
    pub globals: Globals,
}

pub const GLOBAL_FLAGS: &[&str] = &[
    "--game", "--json", "--cli", "--steam-root", "--game-dir", "--stream-dir", "--payload-dir", "--stream-url",
    "--simulate-steam-running", "--simulate-steam-stopped", "--screenshot", "--screenshot-tab",
];

pub fn usage() -> String {
    format!(
        "\
OpenARK {} — launcher and patcher for ARK: Survival Evolved

Usage:
  OpenARK.exe                       open the app
  OpenARK.exe <command> [args] [--json]
  OpenARK.exe <command> --help      arguments of one command
  OpenARK.exe mcp                   MCP server on stdio (same commands as tools)

Commands:
{}
Global flags (any command): --json  --steam-root <dir>  --game-dir <dir>  --stream-dir <dir>
  --payload-dir <dir>  --stream-url <url>  --game ase
GUI flags: --screenshot <png> [--screenshot-tab home|servers|mods|mod-details|password]
",
        crate::releases::VERSION,
        api::commands_help()
    )
}

pub fn parse_args(args: &[String]) -> Result<LaunchMode, String> {
    let mut g = Globals::default();
    let mut screenshot_tab = 0;
    let mut screenshot_path: Option<PathBuf> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut help = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut value = |flag: &str| -> Result<String, String> {
            i += 1;
            args.get(i).cloned().ok_or_else(|| format!("Missing value for {flag}"))
        };
        match a {
            "-h" | "--help" | "help" => help = true,
            "-V" | "--version" => return Ok(LaunchMode::Version),
            "--cli" => {}
            "--json" => g.json = true,
            "--game" => {
                let v = value(a)?;
                g.game = Some(Game::parse(&v).ok_or_else(|| format!("Invalid --game '{v}' (expected ase)"))?);
            }
            "--steam-root" => g.steam_root = Some(PathBuf::from(value(a)?)),
            "--game-dir" => g.game_dir = Some(PathBuf::from(value(a)?)),
            "--stream-dir" => g.stream_dir = Some(PathBuf::from(value(a)?)),
            "--payload-dir" => g.payload_dir = Some(PathBuf::from(value(a)?)),
            "--stream-url" => g.stream_origin_url = Some(value(a)?),
            "--screenshot-tab" => {
                screenshot_tab = match value(a)?.as_str() {
                    "home" => 0,
                    "servers" => 1,
                    "mods" => 2,
                    "mod-details" => 3,
                    "password" => 4,
                    _ => return Err("Expected home, servers, mods, mod-details, or password".into()),
                }
            }
            "--screenshot" => screenshot_path = Some(PathBuf::from(value(a)?)),
            "--simulate-steam-running" => g.steam_running_override = Some(true),
            "--simulate-steam-stopped" => g.steam_running_override = Some(false),
            // Native Rune tooling flags pass straight through to the GUI entrypoint.
            "--snap" | "--scene" | "--size" | "--scale" | "--script" | "--tree" | "--html" => {
                let _ = value(a)?;
            }
            "--scenes" | "--a11y" | "--headless" => {}
            _ => rest.push(a.to_string()),
        }
        i += 1;
    }

    if rest.first().map(String::as_str) == Some("mcp") {
        if rest.len() > 1 {
            return Err(format!("Unexpected argument after mcp: {}", rest[1]));
        }
        return Ok(LaunchMode::Mcp(g));
    }
    if rest.is_empty() {
        if help {
            return Ok(LaunchMode::Help);
        }
        if g.json || args.iter().any(|a| a == "--cli") {
            // Legacy `--cli [--json]` with no command meant status.
            return Ok(LaunchMode::Cli(ApiCall { command: api::find("status").expect("status"), args: Value::Object(Default::default()), globals: g }));
        }
        return Ok(LaunchMode::Gui(GuiLaunchArgs {
            initial_game: g.game.unwrap_or(Game::Ase),
            steam_root: g.steam_root,
            game_dir: g.game_dir,
            stream_dir: g.stream_dir,
            payload_dir: g.payload_dir,
            stream_origin_url: g.stream_origin_url,
            screenshot_path,
            screenshot_tab,
            steam_running_override: g.steam_running_override,
        }));
    }
    let words: Vec<&str> = rest.iter().map(String::as_str).take_while(|w| !w.starts_with('-')).collect();
    let (command, n) = api::match_words(&words).ok_or_else(|| format!("Unknown command '{}'\n\n{}", words.join(" "), usage()))?;
    if help {
        return Ok(LaunchMode::CommandHelp(command));
    }
    let args = api::parse_command_args(command.args, &rest[n..])
        .map_err(|e| format!("{e}\n\nUsage: OpenARK.exe {}", command.usage_line()))?;
    command.check(args.clone())?;
    Ok(LaunchMode::Cli(ApiCall { command, args, globals: g }))
}

/// Run one command; `Ok` is what goes to stdout (JSON with `--json`, text otherwise).
pub fn run_cli(call: &ApiCall) -> Result<String, String> {
    let ctx = call.globals.ctx(true);
    let out = call.command.call(&ctx, call.args.clone())?;
    if call.globals.json {
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    } else {
        Ok(call.command.text(&out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn screenshot_tab_accepts_password() {
        match parse_args(&argv(&["--screenshot", "shot.png", "--screenshot-tab", "password"])).unwrap() {
            LaunchMode::Gui(gui) => assert_eq!(gui.screenshot_tab, 4),
            other => panic!("expected GUI launch, got {other:?}"),
        }
        assert_eq!(
            parse_args(&argv(&["--screenshot-tab", "bogus"])).unwrap_err(),
            "Expected home, servers, mods, mod-details, or password"
        );
    }

    #[test]
    fn commands_parse_with_globals_anywhere() {
        let LaunchMode::Cli(call) = parse_args(&argv(&["--steam-root", "S", "tiny", "status", "--json"])).unwrap() else {
            panic!()
        };
        assert_eq!(call.command.name, "tiny status");
        assert!(call.globals.json && call.globals.steam_root == Some(PathBuf::from("S")));

        let LaunchMode::Cli(call) = parse_args(&argv(&["join", "Ragnarok", "--password-stdin", "--game-dir", "G"])).unwrap() else {
            panic!()
        };
        assert_eq!(call.args, serde_json::json!({ "server": "Ragnarok", "password_stdin": true }));
        assert_eq!(call.globals.game_dir, Some(PathBuf::from("G")));

        let LaunchMode::Cli(call) = parse_args(&argv(&["logs", "--tail=5", "--tiny"])).unwrap() else { panic!() };
        assert_eq!(call.args, serde_json::json!({ "tail": 5, "tiny": true }));

        // `--no-launch` on launch/join: preflight (patch install/repair) without starting anything.
        let LaunchMode::Cli(call) = parse_args(&argv(&["launch", "--no-launch"])).unwrap() else { panic!() };
        assert_eq!(call.command.name, "launch");
        assert_eq!(call.args, serde_json::json!({ "no_launch": true }));
        let LaunchMode::Cli(call) = parse_args(&argv(&["join", "TheIsland", "--no-launch"])).unwrap() else { panic!() };
        assert_eq!(call.args, serde_json::json!({ "server": "TheIsland", "no_launch": true }));

        // Legacy spellings keep working (tools/prove-standalone.ts).
        let LaunchMode::Cli(call) = parse_args(&argv(&["--cli", "install", "--perf", "--simulate-steam-stopped", "--json"])).unwrap() else {
            panic!()
        };
        assert_eq!((call.command.name, call.globals.steam_running_override), ("install", Some(false)));
        assert!(matches!(parse_args(&argv(&["--cli"])).unwrap(), LaunchMode::Cli(c) if c.command.name == "status"));

        assert!(parse_args(&argv(&["join"])).unwrap_err().starts_with("Missing <server>"));
        assert!(parse_args(&argv(&["logs", "--tail", "x"])).is_err());
        assert!(parse_args(&argv(&["status", "--bogus"])).is_err());
        assert!(parse_args(&argv(&["frobnicate"])).unwrap_err().starts_with("Unknown command"));
        assert!(matches!(parse_args(&argv(&["mcp"])).unwrap(), LaunchMode::Mcp(_)));
        assert!(matches!(parse_args(&argv(&["--help"])).unwrap(), LaunchMode::Help));
        assert!(matches!(parse_args(&argv(&["tiny", "install", "--help"])).unwrap(), LaunchMode::CommandHelp(e) if e.name == "tiny install"));
        assert!(matches!(parse_args(&argv(&[])).unwrap(), LaunchMode::Gui(_)));
    }

    #[test]
    fn help_lists_every_command() {
        let text = usage();
        for e in api::COMMANDS {
            assert!(text.contains(&e.usage_line()), "help misses {}", e.name);
        }
    }

    #[test]
    fn command_args_never_shadow_global_flags() {
        for e in api::COMMANDS {
            for a in e.args {
                assert!(!GLOBAL_FLAGS.contains(&format!("--{}", a.name).as_str()), "{} --{}", e.name, a.name);
            }
        }
    }
}

//! OpenARK's command API. One table (`COMMANDS`) drives both front ends:
//! - CLI: `OpenARK.exe <command> [args] [--json]` (`crate::cli` parses argv against `Arg` specs),
//! - MCP: `OpenARK.exe mcp` (stdio JSON-RPC, `tools/list` + `tools/call`, see `mcp.rs`).
//!
//! Adding a command = one `Command` impl (typed `Args`, typed `Output`) + one `entry::<C>()` row
//! below. Help text, CLI parsing, MCP tool names and input schemas all come from that row.

mod args;
mod game;
pub(crate) mod game_agent;
mod game_screens;
mod install;
pub(crate) mod launch;
mod game_log;
mod logs;
mod mods;
pub mod mcp;
pub(crate) mod preflight;
pub(crate) mod paths;
pub mod process;
mod servers;
mod status;
mod tiny;
mod update;

use crate::game::Game;
use crate::patcher::PatcherConfig;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

pub use args::{parse_command_args, render_text, Arg, ArgKind};

/// Everything a command needs besides its own args: the resolved install paths and whether
/// stdin is free for a password (CLI) or carries the protocol (MCP).
#[derive(Debug, Clone)]
pub struct Ctx {
    pub cfg: PatcherConfig,
    pub game: Game,
    pub stdin_free: bool,
}

impl Ctx {
    /// `stream_dir_override` falls back to the Tiny folder the GUI remembered, like the GUI does.
    pub fn new(mut cfg: PatcherConfig, game: Game, stdin_free: bool) -> Self {
        if cfg.stream_dir_override.is_none() {
            cfg.stream_dir_override = paths::saved_tiny_folder();
        }
        Ctx { cfg, game, stdin_free }
    }
}

/// One API command. `Args` is deserialized from the CLI flags or the MCP `arguments` object
/// (JSON keys = `Arg::key()`), so both front ends share one typed struct.
pub trait Command {
    type Args: DeserializeOwned;
    type Output: Serialize;
    /// CLI words (`"tiny status"`); MCP tool name replaces spaces and dashes with `_`.
    const NAME: &'static str;
    const SUMMARY: &'static str;
    const ARGS: &'static [Arg];
    fn run(ctx: &Ctx, args: Self::Args) -> Result<Self::Output, String>;
    /// Human text for the CLI without `--json`. Default: a generic key/value rendering.
    fn text(out: &Value) -> String {
        render_text(out)
    }
}

/// Type-erased table row.
pub struct Entry {
    pub name: &'static str,
    pub summary: &'static str,
    pub args: &'static [Arg],
    call: fn(&Ctx, Value) -> Result<Value, String>,
    check: fn(Value) -> Result<(), String>,
    text: fn(&Value) -> String,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Entry({})", self.name)
    }
}

fn typed<C: Command>(v: Value) -> Result<C::Args, String> {
    serde_json::from_value(v).map_err(|e| format!("{}: invalid arguments ({e})", C::NAME))
}

fn call<C: Command>(ctx: &Ctx, v: Value) -> Result<Value, String> {
    let out = C::run(ctx, typed::<C>(v)?)?;
    serde_json::to_value(out).map_err(|e| e.to_string())
}

fn check<C: Command>(v: Value) -> Result<(), String> {
    typed::<C>(v).map(|_| ())
}

const fn entry<C: Command>() -> Entry {
    Entry {
        name: C::NAME,
        summary: C::SUMMARY,
        args: C::ARGS,
        call: call::<C>,
        check: check::<C>,
        text: C::text,
    }
}

impl Entry {
    pub fn mcp_name(&self) -> String {
        self.name.replace([' ', '-'], "_")
    }
    pub fn call(&self, ctx: &Ctx, args: Value) -> Result<Value, String> {
        (self.call)(ctx, args)
    }
    /// Deserialize `args` into the typed struct without running the command.
    pub fn check(&self, args: Value) -> Result<(), String> {
        (self.check)(args)
    }
    pub fn text(&self, out: &Value) -> String {
        (self.text)(out)
    }
    /// One help line per arg (CLI form).
    pub fn usage_line(&self) -> String {
        let mut line = self.name.to_string();
        for a in self.args {
            line.push(' ');
            line.push_str(&a.cli_form());
        }
        line
    }
    /// MCP `inputSchema` (JSON Schema object) generated from the arg specs.
    pub fn input_schema(&self) -> Value {
        args::input_schema(self.args)
    }
}

/// The whole API. Order = help order.
pub static COMMANDS: &[Entry] = &[
    entry::<status::Status>(),
    entry::<servers::Servers>(),
    entry::<launch::Join>(),
    entry::<launch::Launch>(),
    entry::<launch::Stop>(),
    entry::<tiny::TinyStatus>(),
    entry::<tiny::TinyInstall>(),
    entry::<mods::ModsStatus>(),
    entry::<mods::ModsInstall>(),
    entry::<logs::Logs>(),
    entry::<logs::StreamStats>(),
    entry::<game::GameStatus>(),
    entry::<game::GameCrash>(),
    entry::<game_log::GameLog>(),
    entry::<game_agent::Hello>(),
    entry::<game_agent::State>(),
    entry::<game_agent::Ui>(),
    entry::<game_agent::Click>(),
    entry::<game_agent::Fill>(),
    entry::<game_agent::Close>(),
    entry::<game_agent::Goto>(),
    entry::<game_agent::Events>(),
    entry::<game_agent::Console>(),
    entry::<game_agent::Settings>(),
    entry::<game_agent::Browser>(),
    entry::<game_agent::Join>(),
    entry::<game_agent::Spawn>(),
    entry::<game_agent::Disconnect>(),
    entry::<game_agent::Move>(),
    entry::<game_agent::Look>(),
    entry::<game_agent::LevelUp>(),
    entry::<game_agent::Engrams>(),
    entry::<game_agent::Learn>(),
    entry::<game_agent::Action>(),
    entry::<game_agent::Wait>(),
    entry::<game_agent::Screenshot>(),
    entry::<install::Verify>(),
    entry::<install::Repair>(),
    entry::<install::Install>(),
    entry::<install::Uninstall>(),
    entry::<update::UpdateCheck>(),
    entry::<update::UpdateInstall>(),
    entry::<update::UpdateLive>(),
    entry::<update::UpdateAuto>(),
    entry::<crate::diagnostics::api::DiagStatus>(),
    entry::<crate::diagnostics::api::DiagOn>(),
    entry::<crate::diagnostics::api::DiagOff>(),
    entry::<crate::diagnostics::api::DiagSendNow>(),
];

pub fn find(name: &str) -> Option<&'static Entry> {
    COMMANDS.iter().find(|e| e.name == name)
}

pub fn find_mcp(name: &str) -> Option<&'static Entry> {
    COMMANDS.iter().find(|e| e.mcp_name() == name)
}

/// The command whose words are the longest prefix of `words` (`["tiny", "status", ...]`).
pub fn match_words(words: &[&str]) -> Option<(&'static Entry, usize)> {
    COMMANDS
        .iter()
        .filter_map(|e| {
            let n = e.name.split(' ').count();
            (words.len() >= n && e.name.split(' ').eq(words[..n].iter().copied())).then_some((e, n))
        })
        .max_by_key(|(_, n)| *n)
}

/// `OpenARK.exe --help` body for the command list.
pub fn commands_help() -> String {
    let width = COMMANDS.iter().map(|e| e.usage_line().len()).max().unwrap_or(0);
    let mut out = String::new();
    for e in COMMANDS {
        out.push_str(&format!("  {:<width$}  {}\n", e.usage_line(), e.summary));
    }
    out
}

/// `OpenARK.exe <command> --help`.
pub fn command_help(e: &Entry) -> String {
    let mut out = format!("{}\n\nUsage: OpenARK.exe {} [--json]\n", e.summary, e.usage_line());
    if !e.args.is_empty() {
        out.push_str("\nArguments:\n");
        for a in e.args {
            out.push_str(&format!("  {:<24} {}\n", a.cli_form(), a.help));
        }
    }
    out.push_str(&format!("\nMCP tool: {}\n", e.mcp_name()));
    out
}

#[cfg(test)]
mod tests;

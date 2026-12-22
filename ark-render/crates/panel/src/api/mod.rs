//! The server's command API. One table (`COMMANDS`) is every owner action, and it drives:
//! - HTTP: `GET /api/v1` (the table with arg specs), `POST /api/v1/<words>` (`http.rs`),
//! - CLI: `ark <words> [args] [--json]` on the box (`cli.rs`),
//! - MCP: `ark mcp` on the box (`mcp.rs`) and `openark server mcp` on the PC
//!   (`tools/server-mcp.ts`, which reads `GET /api/v1` over HTTPS),
//! - the website: its owner-action routes are adapters onto the same entries (`routes/table.rs`).
//!
//! Adding an action = one `Command` impl (typed `Args`, typed `Output`) or one `shell` row
//! below. Help, CLI parsing, HTTP paths, MCP tool names and schemas all come from the row.
//! `tests::website_routes_and_cli_verbs_go_through_the_table` fails on a bypass.

pub mod args;
pub mod cli;
mod cmds;
pub mod http;
pub mod mcp;

use crate::auth::{Role, Session};
use crate::config::Config;
use crate::state::Shared;
use axum::http::StatusCode;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;

pub use args::{Arg, ArgKind, parse_command_args, render_argv, render_text};

/// A command's failure: the HTTP status the website/API answers with and the message.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiError { status, message: message.into() }
    }
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::bad(message)
    }
}

impl From<&str> for ApiError {
    fn from(message: &str) -> Self {
        Self::bad(message)
    }
}

/// What a command needs; each role has some of these (`people::Role::allows`).
pub use crate::people::Perm as Access;

/// What a panel command runs with: the website process and the person asking.
#[derive(Clone)]
pub struct Ctx {
    pub app: Shared,
    pub who: Session,
    /// The website session cookie of the caller (empty for the Bearer token).
    pub token: String,
}

impl Ctx {
    pub fn cfg(&self) -> Config {
        self.app.cfg()
    }
    pub fn owner(&self) -> bool {
        self.who.role == Role::Owner
    }
    pub fn audit(&self, action: &str) {
        self.app.audit(&self.who, action);
    }
}

pub type CmdResult = Result<Value, ApiError>;
type BoxFut = Pin<Box<dyn Future<Output = CmdResult> + Send>>;

/// One command that runs inside the panel (jobs, live status, sessions).
/// `Args` deserializes from the CLI flags, the HTTP body or the MCP `arguments` alike.
pub trait Command: 'static {
    type Args: DeserializeOwned + Send;
    type Output: Serialize;
    /// CLI words (`"settings set"`); HTTP path `/api/v1/settings/set`; MCP tool `settings_set`.
    const NAME: &'static str;
    const SUMMARY: &'static str;
    const ARGS: &'static [Arg];
    const ACCESS: Access = Access::Own;
    /// The output is `{ ok, job }`: the CLI/PC client follows the job (`job wait`) to its end.
    const JOB: bool = false;
    fn run(ctx: Ctx, args: Self::Args) -> impl Future<Output = Result<Self::Output, ApiError>> + Send;
    /// Text for the CLI without `--json`. Default: a generic key/value rendering.
    fn text(out: &Value) -> String {
        render_text(out)
    }
}

/// How an entry runs.
#[derive(Clone, Copy)]
pub enum Exec {
    /// Inside the panel process (`ark` on the box calls it over localhost HTTP).
    Panel(fn(Ctx, Value) -> BoxFut),
    /// As an `ark` process: works with the website down and prints progress as it goes
    /// (gate, testmaps, waits). The CLI runs it in-process; HTTP/MCP spawn `ark <words> <argv>`
    /// and return its output. `remote: false` entries are CLI-only (they need a terminal).
    Shell { run: fn(&Config, &[&str]) -> Result<(), String>, remote: bool },
}

/// Type-erased table row.
pub struct Entry {
    pub name: &'static str,
    pub summary: &'static str,
    pub args: &'static [Arg],
    pub access: Access,
    pub job: bool,
    pub exec: Exec,
    pub text: fn(&Value) -> String,
}

fn call<C: Command>(ctx: Ctx, v: Value) -> BoxFut {
    Box::pin(async move {
        let v = if v.is_null() { json!({}) } else { v };
        let a: C::Args = serde_json::from_value(v).map_err(|e| ApiError::bad(format!("{}: invalid arguments ({e})", C::NAME)))?;
        let out = C::run(ctx, a).await?;
        serde_json::to_value(out).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    })
}

pub const fn entry<C: Command>() -> Entry {
    Entry { name: C::NAME, summary: C::SUMMARY, args: C::ARGS, access: C::ACCESS, job: C::JOB, exec: Exec::Panel(call::<C>), text: C::text }
}

/// An owner command that runs as an `ark` process (see `Exec::Shell`).
pub const fn shell(name: &'static str, summary: &'static str, args: &'static [Arg], run: fn(&Config, &[&str]) -> Result<(), String>) -> Entry {
    Entry { name, summary, args, access: Access::Own, job: false, exec: Exec::Shell { run, remote: true }, text: shell_text }
}

/// A shell command that only makes sense in a terminal (follows a log, holds a testmap open).
pub const fn terminal(name: &'static str, summary: &'static str, args: &'static [Arg], run: fn(&Config, &[&str]) -> Result<(), String>) -> Entry {
    Entry { name, summary, args, access: Access::Own, job: false, exec: Exec::Shell { run, remote: false }, text: shell_text }
}

fn shell_text(out: &Value) -> String {
    out["output"].as_str().map(|s| s.trim_end().to_string()).unwrap_or_else(|| render_text(out))
}

impl Entry {
    pub fn mcp_name(&self) -> String {
        self.name.replace([' ', '-'], "_")
    }
    pub fn http_path(&self) -> String {
        format!("/api/v1/{}", self.name.replace(' ', "/"))
    }
    pub fn remote(&self) -> bool {
        !matches!(self.exec, Exec::Shell { remote: false, .. })
    }
    pub fn usage_line(&self) -> String {
        let mut line = format!("ark {}", self.name);
        for a in self.args {
            line.push(' ');
            line.push_str(&a.cli_form());
        }
        line
    }
    pub fn input_schema(&self) -> Value {
        args::input_schema(self.args)
    }
    pub fn allowed(&self, who: &Session, c: &Config) -> bool {
        // The two things above a Manager that an old-list friend already had.
        if crate::people::kept_friend(c, who) && ((self.name == "run" && c.friends_can_use_console) || self.name == "template delete") {
            return true;
        }
        who.role.allows(self.access)
    }
    /// The lowest role that may run it.
    pub fn least_role(&self) -> Role {
        [Role::Helper, Role::Manager].into_iter().find(|r| r.allows(self.access)).unwrap_or(Role::Owner)
    }
    /// The row as `GET /api/v1` lists it (the PC client parses CLI args from `args`).
    pub fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "path": self.http_path(),
            "mcp": self.mcp_name(),
            "summary": self.summary,
            "usage": self.usage_line(),
            "access": self.least_role().name().to_lowercase(),
            "job": self.job,
            "runs": match self.exec { Exec::Panel(_) => "panel", Exec::Shell { .. } => "process" },
            "remote": self.remote(),
            "args": self.args.iter().map(|a| json!({ "name": a.name, "key": a.key(), "kind": a.kind_name(), "help": a.help })).collect::<Vec<_>>(),
            "inputSchema": self.input_schema(),
        })
    }
}

/// The whole API. Order = help order.
pub use cmds::COMMANDS;

pub fn find(name: &str) -> Option<&'static Entry> {
    COMMANDS.iter().find(|e| e.name == name)
}

pub fn find_mcp(name: &str) -> Option<&'static Entry> {
    COMMANDS.iter().find(|e| e.mcp_name() == name)
}

/// The command whose words are the longest prefix of `words` (`["settings", "set", ...]`).
pub fn match_words(words: &[&str]) -> Option<(&'static Entry, usize)> {
    COMMANDS
        .iter()
        .filter_map(|e| {
            let n = e.name.split(' ').count();
            (words.len() >= n && e.name.split(' ').eq(words[..n].iter().copied())).then_some((e, n))
        })
        .max_by_key(|(_, n)| *n)
}

pub fn table_json() -> Value {
    json!({ "version": 1, "commands": COMMANDS.iter().map(Entry::describe).collect::<Vec<_>>() })
}

/// Generated `ark help`.
pub fn help() -> String {
    let mut out = String::from("ark                          the cluster at a glance (same as `ark status`)\n");
    for e in COMMANDS {
        let usage = e.usage_line();
        let pad = 29usize.saturating_sub(usage.len()).max(1);
        if usage.len() > 28 {
            out.push_str(&format!("{usage}\n{:29}{}\n", "", e.summary));
        } else {
            out.push_str(&format!("{usage}{}{}\n", " ".repeat(pad), e.summary));
        }
    }
    out.push_str(&format!(
        "{}\nEvery command also runs as POST /api/v1/<words> (Bearer owner token) and as an MCP tool (`ark mcp`).\n\
         Add --json for raw output. Maps can be named loosely (island, ragnarok, gen2...) or by testmap name.",
        crate::PROCESS_HELP
    ));
    out
}

#[cfg(test)]
mod tests;

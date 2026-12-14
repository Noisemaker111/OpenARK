//! `game ui | click | fill | close`: read the screen ARK shows (menu, server browser,
//! password / error / mod-mismatch dialogs, loading, spawn, world, inventory, map, pause)
//! and act on it by button or field name (`ark_contracts::agent_ui`). Filled text is never
//! echoed or logged (it may be a password).

use super::{call, non_empty, resp_text, Arg, Command, Ctx, PID_ARG, TIMEOUT_ARG};
use ark_contracts::agent::{AgentRequest, AgentResponse};
use serde::Deserialize;
use serde_json::Value;

/// Text lines for an `AgentResponse::ui`: the named screen, dialog text,
/// every control with its stable `<panel>:<name>` id and enabled state,
/// then the plain button/field names (what `game click`/`game fill`
/// accept). Stage 56: an unknown screen still lists everything visible.
pub(super) fn ui_lines(ui: &Value) -> Vec<String> {
    if !ui.is_object() {
        return Vec::new();
    }
    let list = |k: &str| ui[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
    let mut lines = vec![format!("screen: {} · phase: {}", ui["screen"].as_str().unwrap_or("-"), ui["phase"].as_str().unwrap_or("-"))];
    let d = &ui["dialog"];
    if d.is_object() {
        lines.push(format!("dialog ({}): {} {}", d["kind"].as_str().unwrap_or("-"), d["title"].as_str().unwrap_or(""), d["message"].as_str().unwrap_or("")).trim_end().to_string());
    }
    for c in ui["controls"].as_array().into_iter().flatten() {
        lines.push(format!(
            "control: {} ({}, {}, {})",
            c["id"].as_str().unwrap_or("-"),
            c["kind"].as_str().unwrap_or("-"),
            c["label"].as_str().unwrap_or("-"),
            if c["enabled"].as_bool() == Some(true) { "enabled" } else { "not built yet" }
        ));
    }
    for (label, key) in [("buttons", "buttons"), ("fields", "fields")] {
        let v = list(key);
        if !v.is_empty() {
            lines.push(format!("{label}: {v}"));
        }
    }
    let widgets: Vec<String> = ui["widgets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["visible"] == true)
        .map(|w| w["native"].as_str().unwrap_or("-").to_string())
        .collect();
    if !widgets.is_empty() {
        lines.push(format!("open: {}", widgets.join(" > ")));
    }
    lines
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct UiArgs {
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

/// `game ui`
pub struct Ui;
impl Command for Ui {
    type Args = UiArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game ui";
    const SUMMARY: &'static str = "What ARK shows: named screen (menu, browser, password/timeout/mod dialogs, loading, mod download, spawn/death, world, inventory, map, chat, pause, options), dialog text, and every control with its stable id, kind and enabled state";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: UiArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::Ui, 10)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ClickArgs {
    pub target: String,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

/// `game click <button>`
pub struct Click;
impl Command for Click {
    type Args = ClickArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game click";
    const SUMMARY: &'static str = "Click a button on the current screen by name (as `game ui` lists: accept, cancel, ok, join, refresh, servers, respawn, ...)";
    const ARGS: &'static [Arg] = &[Arg::positional("target", "Button name from `game ui`"), PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: ClickArgs) -> Result<AgentResponse, String> {
        let target = non_empty("Button name", &a.target)?;
        call(ctx, a.pid, a.timeout, AgentRequest::UiClick { target }, 10)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct FillArgs {
    pub field: String,
    pub text: Option<String>,
    pub text_stdin: bool,
    pub pid: Option<u64>,
    pub timeout: Option<u64>,
}

/// `game fill <field> (--text <t> | --text-stdin)`
pub struct Fill;
impl Command for Fill {
    type Args = FillArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game fill";
    const SUMMARY: &'static str = "Type text into a field on the current screen (password, search, address, name, text); never echoed";
    const ARGS: &'static [Arg] = &[
        Arg::positional("field", "Field name from `game ui`"),
        Arg::text("text", "Text to type (MCP; for a password the CLI prefers --text-stdin)"),
        Arg::flag("text-stdin", "Read the text from one line of stdin (CLI only)"),
        PID_ARG,
        TIMEOUT_ARG,
    ];
    fn run(ctx: &Ctx, a: FillArgs) -> Result<AgentResponse, String> {
        let field = non_empty("Field name", &a.field)?;
        let mut text = match (a.text, a.text_stdin) {
            (Some(_), true) => return Err("Pick --text or --text-stdin, not both.".into()),
            (Some(t), false) => t,
            (None, true) => read_line(ctx)?,
            (None, false) => return Err("Give the text with --text (or --text-stdin on the CLI).".into()),
        };
        let r = call(ctx, a.pid, a.timeout, AgentRequest::UiFill { field, text: text.clone() }, 10);
        crate::gui::passwords::wipe(&mut text);
        r
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

fn read_line(ctx: &Ctx) -> Result<String, String> {
    if !ctx.stdin_free {
        return Err("--text-stdin is CLI only (MCP uses stdin for the protocol).".into());
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| format!("Could not read the text: {e}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// `game close`
pub struct Close;
impl Command for Close {
    type Args = UiArgs;
    type Output = AgentResponse;
    const NAME: &'static str = "game close";
    const SUMMARY: &'static str = "Close the top dialog or menu (its cancel/close/ok/back button)";
    const ARGS: &'static [Arg] = &[PID_ARG, TIMEOUT_ARG];
    fn run(ctx: &Ctx, a: UiArgs) -> Result<AgentResponse, String> {
        call(ctx, a.pid, a.timeout, AgentRequest::UiClose, 10)
    }
    fn text(v: &Value) -> String {
        resp_text(v)
    }
}

//! `ark mcp`: a Model Context Protocol server over stdio (newline-delimited JSON-RPC 2.0) on
//! the box. `tools/list` and `tools/call` come from `COMMANDS`; calls go through the local
//! panel's `/api/v1`, like every other front end. From the PC, `openark server mcp`
//! (`tools/server-mcp.ts`) serves the same tools over HTTPS.
use super::{COMMANDS, Entry, find_mcp};
use super::cli::Panel;
use serde_json::{Value, json};
use std::io::{BufRead, Write};

const PROTOCOL_VERSION: &str = "2025-06-18";

pub const INSTRUCTIONS: &str = "Run the ARK: Survival Evolved cluster: status, players, start/stop/restart/save maps, say, run (admin command with output), logs, \
settings get/set (live on running maps; --dry-run first), mods add/remove/status, dinos, backups, testmaps, stage/promote/release/rollback through the production gate. \
Commands that start a job wait for it and return its log.";

pub fn tools_list() -> Value {
    let tools: Vec<Value> = COMMANDS
        .iter()
        .filter(|e| e.remote())
        .map(|e| json!({ "name": e.mcp_name(), "title": format!("ark {}", e.name), "description": e.summary, "inputSchema": e.input_schema() }))
        .collect();
    json!({ "tools": tools })
}

/// Runs one tool through `call` (the panel's `/api/v1`); a job is followed to its end.
pub fn tool_result(e: &Entry, args: Value, call: &dyn Fn(&str, &Value) -> Result<Value, String>) -> Value {
    let run = || -> Result<Value, String> {
        let mut out = call(&e.http_path(), &args)?;
        if let Some(id) = out["job"].as_u64().filter(|_| e.job) {
            let mut log = Vec::new();
            let mut shown = 0u64;
            loop {
                let j = call("/api/v1/job/wait", &json!({ "id": id.to_string(), "since": shown, "timeout_s": 25 }))?;
                log.extend(j["log"].as_array().cloned().unwrap_or_default());
                shown = j["shown"].as_u64().unwrap_or(shown);
                if j["running"] != true {
                    out = json!({ "job": id, "name": j["name"], "ok": j["ok"], "log": log });
                    if j["ok"] != true {
                        return Err(format!("{} failed:\n{}", j["name"].as_str().unwrap_or("job"), log.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")));
                    }
                    break;
                }
            }
        }
        Ok(out)
    };
    match run() {
        Ok(out) => json!({
            "content": [{ "type": "text", "text": (e.text)(&out) }],
            "structuredContent": if out.is_object() { out.clone() } else { json!({ "result": out }) },
            "isError": false,
        }),
        Err(x) => json!({ "content": [{ "type": "text", "text": x }], "isError": true }),
    }
}

/// Handle one JSON-RPC message. `None` for notifications (no reply).
pub fn handle(msg: &Value, call: &dyn Fn(&str, &Value) -> Result<Value, String>) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "ark-server", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools_list()),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            match find_mcp(name).filter(|e| e.remote()) {
                Some(e) => Ok(tool_result(e, if msg["params"]["arguments"].is_null() { json!({}) } else { msg["params"]["arguments"].clone() }, call)),
                None => Err((-32602, format!("Unknown tool: {name}"))),
            }
        }
        _ => Err((-32601, format!("Method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    })
}

/// Serve until stdin closes.
pub fn serve(c: &crate::config::Config) -> Result<(), String> {
    let p = Panel::connect(c)?;
    let call = |path: &str, body: &Value| p.post(path, body);
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg, &call),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("Parse error: {e}") } })),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}").map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

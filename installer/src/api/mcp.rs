//! `OpenARK.exe mcp`: a Model Context Protocol server over stdio (newline-delimited JSON-RPC 2.0).
//! `tools/list` and `tools/call` are generated from `COMMANDS`; nothing here names a command.
//!
//! Register with an agent, e.g. Claude Code: `claude mcp add openark -- C:\path\OpenARK.exe mcp`.

use super::{find_mcp, Ctx, COMMANDS};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const PROTOCOL_VERSION: &str = "2025-06-18";

pub fn tools_list() -> Value {
    let tools: Vec<Value> = COMMANDS
        .iter()
        .map(|e| {
            json!({
                "name": e.mcp_name(),
                "title": format!("OpenARK {}", e.name),
                "description": e.summary,
                "inputSchema": e.input_schema(),
            })
        })
        .collect();
    json!({ "tools": tools })
}

fn tool_call(ctx: &Ctx, params: &Value) -> Result<Value, (i64, String)> {
    let name = params["name"].as_str().ok_or((-32602, "tools/call needs a tool name".to_string()))?;
    let entry = find_mcp(name).ok_or_else(|| (-32602, format!("Unknown tool: {name}")))?;
    let args = match &params["arguments"] {
        Value::Null => json!({}),
        v => v.clone(),
    };
    // Tool failures are results with isError (the model sees them), not protocol errors.
    Ok(match entry.call(ctx, args) {
        Ok(out) => json!({
            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&out).unwrap_or_default() }],
            "structuredContent": if out.is_object() { out.clone() } else { json!({ "result": out }) },
            "isError": false,
        }),
        Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
    })
}

/// Handle one JSON-RPC message. `None` for notifications (no reply).
pub fn handle(ctx: &Ctx, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "openark", "version": crate::releases::VERSION },
            "instructions": "Drive OpenARK (ARK: Survival Evolved launcher): status, servers, join, launch (detached), stop, game status (live launch progress/errors), tiny status/install, logs, stream_stats, verify, repair. In a running game: game_ui shows the screen (menus, server browser, password/error/mod dialogs, loading, spawn, world, inventory, map, pause) with its buttons and fields; game_click / game_fill / game_close act on it; game_events (until=kind[:value]) waits for the next screen, dialog, join stage, connect/disconnect, death, chat, mods, swap or crash instead of polling.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools_list()),
        "tools/call" => tool_call(ctx, &msg["params"]),
        _ => Err((-32601, format!("Method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    })
}

/// Serve until stdin closes.
pub fn serve(ctx: &Ctx, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(ctx, &msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("Parse error: {e}") } })),
        };
        if let Some(r) = reply {
            writeln!(output, "{r}")?;
            output.flush()?;
        }
    }
    Ok(())
}

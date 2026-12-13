//! Table tests: every command reaches the CLI and MCP identically, and args round-trip into the
//! typed structs. Commands run here only against an empty fake install (nothing is launched).

use super::*;
use serde_json::json;

/// A sample JSON value for every arg, and the CLI tokens that must parse to the same JSON.
fn sample(e: &Entry) -> (Value, Vec<String>) {
    let mut obj = serde_json::Map::new();
    let mut tokens = Vec::new();
    for a in e.args {
        match a.kind {
            ArgKind::Positional => {
                obj.insert(a.key(), json!("Ragnarok"));
                tokens.insert(0, "Ragnarok".to_string());
            }
            ArgKind::Flag => {
                obj.insert(a.key(), json!(true));
                tokens.push(format!("--{}", a.name));
            }
            ArgKind::Text => {
                obj.insert(a.key(), json!("TheIsland"));
                tokens.extend([format!("--{}", a.name), "TheIsland".into()]);
            }
            ArgKind::Number => {
                obj.insert(a.key(), json!(7));
                tokens.extend([format!("--{}", a.name), "7".into()]);
            }
        }
    }
    (Value::Object(obj), tokens)
}

#[test]
fn cli_and_mcp_expose_the_same_commands_and_args() {
    let tools = mcp::tools_list();
    let tools = tools["tools"].as_array().unwrap();
    assert_eq!(tools.len(), COMMANDS.len());
    let mut names = std::collections::HashSet::new();
    for e in COMMANDS {
        assert!(names.insert(e.name), "duplicate command {}", e.name);
        let tool = tools.iter().find(|t| t["name"] == e.mcp_name().as_str()).unwrap_or_else(|| panic!("MCP misses {}", e.name));
        assert!(e.mcp_name().chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        assert_eq!(tool["description"], e.summary);
        let props = tool["inputSchema"]["properties"].as_object().unwrap();
        let keys: Vec<String> = e.args.iter().map(Arg::key).collect();
        assert_eq!(props.keys().cloned().collect::<std::collections::BTreeSet<_>>(), keys.iter().cloned().collect());
        assert_eq!(find_mcp(&e.mcp_name()).unwrap().name, e.name);

        // CLI words resolve back to this row and its sample args parse to the MCP JSON.
        let words: Vec<&str> = e.name.split(' ').collect();
        assert_eq!(match_words(&words).unwrap().0.name, e.name);
        let (want, tokens) = sample(e);
        assert_eq!(parse_command_args(e.args, &tokens).unwrap(), want, "{}", e.name);
        // ... and both deserialize into the command's typed args.
        e.check(want.clone()).unwrap_or_else(|err| panic!("{err}"));
        e.check(json!({})).or_else(|err| if e.args.iter().any(|a| a.kind == ArgKind::Positional) { Ok(()) } else { Err(err) }).unwrap();
        assert!(e.check(json!({ "bogus_arg": 1 })).is_err(), "{} accepts unknown args", e.name);
        assert!(commands_help().contains(&e.usage_line()));
        assert!(command_help(e).contains(&e.mcp_name()));
    }
}

fn fake_ctx(root: &std::path::Path) -> Ctx {
    let steam = root.join("Steam");
    std::fs::create_dir_all(steam.join("steamapps")).unwrap();
    let cfg = PatcherConfig {
        steam_root_override: Some(steam),
        game_dir_override: Some(root.join("NoGame")),
        stream_dir_override: Some(root.join("Tiny")),
        payload_dir_override: Some(root.join("payloads")),
        stream_origin_url: None,
        ram_mb: None,
        steam_running_override: Some(false),
    };
    Ctx::new(cfg, Game::Ase, false)
}

#[test]
fn mcp_protocol_lists_and_calls_tools() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fake_ctx(dir.path());
    let input = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "verify", "arguments": {} } }),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "tiny_status" } }),
        json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "join", "arguments": { "server": "Ragnarok", "password_stdin": true } } }),
        json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "nope" } }),
        json!({ "jsonrpc": "2.0", "id": 7, "method": "bogus" }),
    ]
    .iter()
    .map(|v| v.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let mut out = Vec::new();
    mcp::serve(&ctx, std::io::Cursor::new(input + "\nnot json\n"), &mut out).unwrap();
    let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 8, "one reply per request, none for the notification");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "openark");
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), COMMANDS.len());
    assert_eq!(replies[2]["result"]["isError"], false);
    assert_eq!(replies[2]["result"]["structuredContent"]["ok"], true);
    assert_eq!(replies[3]["result"]["structuredContent"]["next_step"], "unlock_in_steam");
    // Over MCP stdin is the protocol: a password must not be read from it.
    assert_eq!(replies[4]["result"]["isError"], true);
    assert!(replies[4]["result"]["content"][0]["text"].as_str().unwrap().contains("CLI only"));
    assert_eq!(replies[5]["error"]["code"], -32602);
    assert_eq!(replies[6]["error"]["code"], -32601);
    assert_eq!(replies[7]["error"]["code"], -32700);
}

#[test]
fn verify_names_changed_files_and_the_repair() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fake_ctx(dir.path());
    let v = serde_json::to_value(install::verify(&ctx)).unwrap();
    assert_eq!(v["ok"], true);
    assert!(v["checks"].as_str().unwrap().contains("SHA-256"));
    let text = find("verify").unwrap().text(&v);
    assert!(text.contains("ok: yes"), "{text}");
}

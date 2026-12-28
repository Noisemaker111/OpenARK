//! The table is the only way in: website routes, `ark` verbs and MCP tools all come from it.
use super::*;
use serde_json::json;
use std::collections::HashSet;

/// Every website route path with the handler text that serves it, from `routes/mod.rs`.
fn website_routes() -> Vec<(String, String)> {
    let src = include_str!("../routes/mod.rs");
    let mut out = Vec::new();
    for line in src.lines().map(str::trim).filter(|l| l.starts_with(".route(")) {
        let rest = &line[".route(".len()..];
        let (path, handler) = match rest.strip_prefix('"') {
            Some(r) => {
                let end = r.find('"').expect("closing quote");
                (r[..end].to_string(), r[end + 1..].to_string())
            }
            // A path from a constant (the diagnostics ingest path).
            None => {
                let end = rest.find(',').expect("comma");
                let name = rest[..end].trim();
                assert_eq!(name, "ark_contracts::diag_report::INGEST_PATH", "unknown route constant {name}");
                (ark_contracts::diag_report::INGEST_PATH.to_string(), rest[end..].to_string())
            }
        };
        out.push((path, handler));
    }
    assert!(out.len() > 40, "route scan found only {} routes", out.len());
    out
}

/// Command names `routes/table.rs` passes to `via`.
fn adapter_commands() -> Vec<String> {
    let src = include_str!("../routes/table.rs");
    let mut names = Vec::new();
    // `via(&app, &h, "status", ...)` and the `name`/`cmd` matches that feed `via`.
    for part in src.split('"').skip(1).step_by(2) {
        names.push(part.to_string());
    }
    names
}

#[test]
fn website_routes_and_cli_verbs_go_through_the_table() {
    let not_commands = crate::routes::NOT_COMMANDS;
    for (path, handler) in website_routes() {
        let exempt = not_commands.iter().any(|(p, _)| *p == path || (p.len() > 1 && p.ends_with('/') && path.starts_with(p)));
        let via_table = handler.contains("table::") || handler.contains("api::http::");
        assert!(
            via_table ^ exempt,
            "route {path} ({handler}) must be a `table::` adapter onto api::COMMANDS or be listed in routes::NOT_COMMANDS with a reason (not both)"
        );
        if via_table {
            assert!(!handler.contains("cluster::") && !handler.contains("settings::") && !handler.contains("auth::"), "{path} mixes table and direct handlers: {handler}");
        }
    }
    // Every handler in routes/table.rs only maps its request onto `via`.
    let table_src = include_str!("../routes/table.rs");
    for f in table_src.split("pub async fn ").skip(1) {
        let name = f.split('(').next().unwrap_or("");
        assert!(f.contains("via(&app, &h,"), "routes/table.rs::{name} must call via()");
        for direct in ["server::", "gate::", "handover::", "settings::", "auth::", "rcon"] {
            let body = f.split("\npub ").next().unwrap_or(f);
            assert!(!body.contains(direct), "routes/table.rs::{name} calls {direct} directly; put the logic in a command");
        }
    }
    // Every quoted command name in the adapters exists (paths and JSON keys are skipped).
    let known: HashSet<&str> = COMMANDS.iter().map(|e| e.name).collect();
    let words: HashSet<&str> = COMMANDS.iter().flat_map(|e| e.name.split(' ')).collect();
    for n in adapter_commands() {
        let looks_like_command = n.split(' ').all(|w| words.contains(w)) && !n.contains('-');
        if looks_like_command && n.contains(' ') {
            assert!(known.contains(n.as_str()), "routes/table.rs names unknown command `{n}`");
        }
    }
    for n in ["status", "start", "stop", "restart", "save", "update", "backup", "run", "say", "dinos", "backups", "logs", "password"] {
        assert!(known.contains(n), "{n}");
    }

    // `main` only handles process verbs; every other `ark` word goes to `api::cli`.
    let main_src = include_str!("../main.rs");
    let arms: Vec<&str> = main_src.lines().map(str::trim).filter(|l| l.starts_with("Some(\"") && l.contains("=>")).collect();
    assert!(arms.len() >= 5, "main.rs match arms not found");
    for arm in arms {
        let verb = arm["Some(\"".len()..].split('"').next().unwrap_or("");
        assert!(crate::PROCESS_VERBS.contains(&verb), "main.rs handles `ark {verb}` itself; add it to the command table instead");
    }
    for v in crate::PROCESS_VERBS {
        assert!(find(v).is_none(), "{v} is both a process verb and a command");
    }
}

#[test]
fn every_former_ark_invocation_still_parses() {
    let calls: &[&[&str]] = &[
        &["status"],
        &["env", "--json"],
        &["start", "island"],
        &["start", "all"],
        &["stop", "all"],
        &["restart", "running"],
        &["restart", "gen2"],
        &["save", "The", "Island"],
        &["wait", "island", "ready"],
        &["wait", "island", "players", "--count", "2"],
        &["wait", "island", "players", "--empty"],
        &["players"],
        &["dinos", "island", "--all"],
        &["say", "server", "restarts", "in", "5"],
        &["run", "island", "ListPlayers"],
        &["run", "all", "SaveWorld"],
        &["logs", "island"],
        &["logs", "follow", "island"],
        &["diag-reports", "--since", "24h", "--crash", "--json"],
        &["testmap", "hold", "bench", "--map", "TheIsland"],
        &["testmap", "up", "bench", "--map", "TheIsland", "--no-dinos", "--wait"],
        &["testmap", "down", "bench", "--purge"],
        &["testmap", "list"],
        &["testmap", "status", "bench", "--json"],
        &["staging", "status", "--json"],
        &["stage", "mod", "731604991", "--map", "TheIsland"],
        &["stage", "all", "--map", "TheIsland", "--dry-run"],
        &["promote", "all", "--dry-run", "--json"],
        &["promote", "livemods", "/tmp/l.so", "--maps", "all"],
        &["release", "status", "--json"],
        &["rollback", "web"],
        &["rollback", "island"],
        &["gate"],
        &["gate", "log", "20"],
        &["vigil", "status"],
        &["restore", "creature", "Biscuit", "island", "--list"],
        &["save-census", "a.ark", "b.ark"],
        &["backup"],
        &["backup", "offsite"],
        &["backups"],
        &["restore-map", "island"],
        &["restore-map", "island", "latest"],
        &["update"],
        &["password", "owner", "longenough"],
        &["settings", "set", "TamingSpeedMultiplier", "3", "--map", "island", "--dry-run"],
        &["mods", "add", "731604991", "--dry-run"],
    ];
    for call in calls {
        let (e, n) = match_words(call).unwrap_or_else(|| panic!("ark {} matches no command", call.join(" ")));
        let rest: Vec<&str> = call[n..].iter().copied().filter(|t| *t != "--json" || e.args.iter().any(|a| a.name == "json" || a.kind == ArgKind::Rest)).collect();
        parse_command_args(e.args, &rest).unwrap_or_else(|x| panic!("ark {}: {x}", call.join(" ")));
    }
    let (e, _) = match_words(&["settings", "set", "X", "1"]).unwrap();
    assert_eq!(e.name, "settings set");
    let (e, _) = match_words(&["gate", "status"]).unwrap();
    assert_eq!(e.name, "gate", "`ark gate status` keeps printing text");
}

#[test]
fn table_rows_are_unique_and_generate_every_surface() {
    let mut names = HashSet::new();
    let mut mcp = HashSet::new();
    for e in COMMANDS {
        assert!(names.insert(e.name), "duplicate command {}", e.name);
        assert!(mcp.insert(e.mcp_name()), "duplicate MCP name {}", e.mcp_name());
        assert!(!e.summary.is_empty(), "{} has no summary", e.name);
        assert!(e.http_path().starts_with("/api/v1/"));
        let schema = e.input_schema();
        assert_eq!(schema["type"], "object");
        let keys: HashSet<String> = e.args.iter().map(|a| a.key()).collect();
        assert_eq!(keys.len(), e.args.len(), "{} has duplicate args", e.name);
        if let Exec::Shell { .. } = e.exec {
            assert_eq!(e.access, Access::Own, "{} runs a process; owner only", e.name);
        }
    }
    let t = table_json();
    assert_eq!(t["commands"].as_array().unwrap().len(), COMMANDS.len());
    let listed = mcp::tools_list();
    assert_eq!(listed["tools"].as_array().unwrap().len(), COMMANDS.iter().filter(|e| e.remote()).count());
    assert!(help().contains("ark settings set <name> <value> [--map <map>] [--dry-run]"));
}

#[test]
fn settings_names_resolve_and_values_are_checked() {
    let (key, entry) = cmds_settings::resolve_setting("tamingspeedmultiplier").unwrap();
    assert_eq!(key, "GameUserSettings.ini|ServerSettings|TamingSpeedMultiplier");
    assert_eq!(cmds_settings::setting_value(&entry, "3").unwrap().as_deref(), Some("3"));
    assert_eq!(cmds_settings::setting_value(&entry, "default").unwrap(), None);
    assert!(cmds_settings::setting_value(&entry, "fast").unwrap_err().contains("needs a number"));
    assert!(cmds_settings::resolve_setting("TamingSpeedMultiplierr").is_err());
    assert!(cmds_settings::resolve_setting("TamingSpeed").unwrap_err().contains("TamingSpeedMultiplier"));
}

#[test]
fn mcp_calls_go_through_http_and_follow_jobs() {
    let calls = std::cell::RefCell::new(Vec::new());
    let fake = |path: &str, body: &Value| -> Result<Value, String> {
        calls.borrow_mut().push((path.to_string(), body.clone()));
        Ok(match path {
            "/api/v1/start" => json!({ "ok": true, "job": 7 }),
            "/api/v1/job/wait" if body["since"] == 0 => json!({ "running": true, "log": ["starting"], "shown": 1, "name": "start The Island" }),
            "/api/v1/job/wait" => json!({ "running": false, "ok": true, "log": ["online"], "shown": 2, "name": "start The Island" }),
            _ => json!({ "ok": true, "dry_run": true, "note": "Dry run, nothing saved." }),
        })
    };
    let reply = mcp::handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "start", "arguments": { "map": "island" } } }), &fake).unwrap();
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(reply["result"]["structuredContent"]["log"], json!(["starting", "online"]));
    assert_eq!(calls.borrow().len(), 3);
    let reply = mcp::handle(
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "settings_set", "arguments": { "name": "TamingSpeedMultiplier", "value": "3", "map": "island", "dry_run": true } } }),
        &fake,
    )
    .unwrap();
    assert_eq!(calls.borrow().last().unwrap().0, "/api/v1/settings/set");
    assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("Dry run"));
    let none = mcp::handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "testmap_hold" } }), &fake).unwrap();
    assert_eq!(none["error"]["code"], -32602, "terminal-only commands are not tools");
}

#[test]
fn process_commands_render_their_args_back_to_argv() {
    let e = find("wait").unwrap();
    let argv = render_argv(e.args, &json!({ "map": "island", "until": "players", "count": 2 })).unwrap();
    assert_eq!(argv, ["island", "players", "--count", "2"]);
    let e = find("stage").unwrap();
    let argv = render_argv(e.args, &json!({ "kind": "mod", "args": ["731604991", "--map", "TheIsland"] })).unwrap();
    assert_eq!(argv, ["mod", "731604991", "--map", "TheIsland"]);
    assert!(!find("testmap hold").unwrap().remote());
}

use super::cmds::settings as cmds_settings;

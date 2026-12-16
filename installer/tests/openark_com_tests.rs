#![cfg(windows)]

use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn stage_pair() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let gui_dst = dir.path().join("OpenARK.exe");
    let com_dst = dir.path().join("OpenARK.com");
    std::fs::copy(env!("CARGO_BIN_EXE_ark-patcher"), &gui_dst).expect("copy OpenARK.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_openark-com"), &com_dst).expect("copy OpenARK.com");
    (dir, gui_dst, com_dst)
}

#[test]
fn openark_com_forwards_version_and_exit_code() {
    let (_dir, _gui, com) = stage_pair();
    let out = Command::new(&com)
        .arg("--version")
        .output()
        .expect("run OpenARK.com --version");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.trim().starts_with("ark-patcher "),
        "unexpected stdout: {stdout:?}"
    );
}

#[test]
fn openark_com_preserves_nonzero_exit_code() {
    let (_dir, _gui, com) = stage_pair();
    let out = Command::new(&com)
        .arg("--definitely-unknown-flag-12345")
        .output()
        .expect("run OpenARK.com with invalid flag");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.trim().is_empty(), "expected error message on stderr");
}

#[test]
fn openark_com_preserves_piped_mcp_stdio_roundtrip() {
    let (_dir, _gui, com) = stage_pair();
    let mut child = Command::new(&com)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn OpenARK.com mcp");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"test","version":"1.0"}}}}}}"#
        )
        .expect("write initialize");
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#)
            .expect("write tools/list");
    }

    let out = child.wait_with_output().expect("wait OpenARK.com mcp");
    assert_eq!(out.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "expected 2 JSON-RPC lines, got: {stdout:?}");

    let init: Value = serde_json::from_str(lines[0]).expect("parse initialize");
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "openark");

    let list: Value = serde_json::from_str(lines[1]).expect("parse tools/list");
    assert_eq!(list["id"], 2);
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert!(!tools.is_empty(), "tools/list must be non-empty");
}

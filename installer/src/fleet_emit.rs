// fleet-telemetry v1 - minimal fleet telemetry emitter (tokens-and-context tools/telemetry).
// Appends one JSON line per event to the local fleet store
// (~/.local/share/fleet-telemetry/events.jsonl, override FLEET_TELEMETRY_STORE).
// Best-effort only: never panics, sends nothing anywhere.
// (std::fs paths fully qualified: braced-import order differs between rustfmt editions.
// HOME falls back to USERPROFILE: a GUI-launched process may not inherit HOME on Windows.)
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROJECT: &str = "OpenARK";

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub fn emit(event: &str, note: &str) {
    let _ = emit_inner(event, note);
}

fn emit_inner(event: &str, note: &str) -> std::io::Result<()> {
    let store = match std::env::var("FLEET_TELEMETRY_STORE") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            let mut p = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            p.push(".local/share/fleet-telemetry/events.jsonl");
            p
        }
    };
    if let Some(parent) = store.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!(
        "{{\"v\":1,\"ts\":{secs},\"project\":\"{}\",\"event\":\"{}\",\"note\":\"{}\"}}\n",
        json_escape(PROJECT),
        json_escape(event),
        json_escape(note)
    );
    let mut fh = std::fs::OpenOptions::new().create(true).append(true).open(store)?;
    fh.write_all(line.as_bytes())
}

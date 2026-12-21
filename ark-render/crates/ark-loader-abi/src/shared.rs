//! Pure-Rust utilities and constants shared across `ark-loader` and `ark-render` (CLI switches, JSON escaping, telemetry config, UTF-16 helpers, PE bounds, cluster constants).

use std::path::Path;

// `DEFAULT_CLUSTER_HOST` / `DEFAULT_CLUSTER_OCTETS`: the cluster's public IPv4, baked in by build.rs
// (`OPENARK_CLUSTER_HOST`, else the public game hostname resolved at build time; `none` offline).
include!(concat!(env!("OUT_DIR"), "/cluster.rs"));
pub const PANEL_HOST: &str = "gameservers.noisemakerjon.com";
pub const PANEL_PORT: u16 = 443;

/// A2S_RULES key carrying the server's desired signed client payload version.
pub const ARKPAYLOAD_I_KEY: &str = "ARKPAYLOAD_i";
pub const ARKPAYLOAD_S_KEY: &str = "ARKPAYLOAD_s";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exe {
    Client,
    Server,
}

/// Identifies whether a full module path is ARK's client or dedicated server exe.
pub fn classify_exe_path(path: &str) -> Option<Exe> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with("\\shootergame.exe") || lower.ends_with("/shootergame.exe") {
        Some(Exe::Client)
    } else if lower.ends_with("\\shootergameserver.exe") || lower.ends_with("/shootergameserver.exe") {
        Some(Exe::Server)
    } else {
        None
    }
}

/// Null-terminated UTF-16 encoding for Win32 `*W` APIs and UE4 `TCHAR*`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Escapes a UTF-8 string for embedding inside a JSON string literal.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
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

/// True if `cmd_line` contains the exact whitespace-delimited switch `name` (ASCII case-insensitive).
pub fn has_switch_in(cmd_line: &str, name: &str) -> bool {
    let needle = name.to_ascii_lowercase();
    cmd_line
        .to_ascii_lowercase()
        .split_whitespace()
        .any(|a| a == needle)
}

/// Value of `-name=val` (case-insensitive prefix, optional quotes around `val`).
pub fn switch_value_in(cmd_line: &str, prefix: &str) -> Option<String> {
    let p_low = prefix.to_ascii_lowercase();
    for tok in cmd_line.split_whitespace() {
        let stripped = tok.trim_matches('"');
        if stripped.len() > p_low.len() && stripped[..p_low.len()].eq_ignore_ascii_case(&p_low) {
            let v = stripped[p_low.len()..].trim_matches('"');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Value of `+name <value>` (Steam-style launch switch, quote-aware and case-preserving for value).
pub fn parse_plus_switch_in(cmd_line: &str, name: &str) -> Option<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in cmd_line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    for pair in tokens.windows(2) {
        if pair[0].eq_ignore_ascii_case(name) && !pair[1].is_empty() {
            return Some(pair[1].clone());
        }
    }
    None
}

/// Reads `SizeOfImage` from an in-memory PE64 header at `base`.
///
/// # Safety
/// `base` must be 0 or point to the mapped MZ/PE image header of a loaded Windows module.
pub unsafe fn pe_image_size(base: usize) -> usize {
    if base == 0 {
        return 0;
    }
    unsafe {
        let pe = base + *((base + 0x3c) as *const u32) as usize;
        *((pe + 24 + 56) as *const u32) as usize
    }
}

/// Parsed `<exe_dir>/ark-telemetry.txt` configuration installed with JonsPatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryConfig {
    pub url: String,
    pub token: String,
    pub label: Option<String>,
}

pub fn parse_telemetry_config(raw: &str) -> TelemetryConfig {
    let mut url = String::new();
    let mut token = String::new();
    let mut label = None;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "url" => url = v.to_string(),
                "token" => token = v.to_string(),
                "label" if !v.is_empty() => label = Some(v.to_string()),
                _ => {}
            }
        }
    }
    TelemetryConfig { url, token, label }
}

pub fn read_telemetry_config(exe_dir: &Path) -> Option<TelemetryConfig> {
    let raw = std::fs::read_to_string(exe_dir.join("ark-telemetry.txt")).ok()?;
    Some(parse_telemetry_config(&raw))
}

/// Sanitizes `label` (or `COMPUTERNAME` fallback) to <= 32 safe ASCII chars.
pub fn sanitize_machine_name(label: Option<&str>) -> String {
    let raw = label
        .map(str::to_string)
        .unwrap_or_else(|| std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into()));
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_' | ' '))
        .take(32)
        .collect();
    if clean.is_empty() { "PC".into() } else { clean }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_switches_and_telemetry_parse_cleanly() {
        let cmd = r#"ShooterGame.exe -ARKOffline -arkpinhost="1.2.3.4" +connect 198.51.100.253:27015 +password "my pass""#;
        assert!(has_switch_in(cmd, "-arkoffline"));
        assert!(!has_switch_in(cmd, "-arkbench"));
        assert_eq!(switch_value_in(cmd, "-arkpinhost=").as_deref(), Some("1.2.3.4"));
        assert_eq!(parse_plus_switch_in(cmd, "+connect").as_deref(), Some("198.51.100.253:27015"));
        assert_eq!(parse_plus_switch_in(cmd, "+password").as_deref(), Some("my pass"));

        let cfg = parse_telemetry_config("# comment\nurl = https://example.com/r\ntoken=abc123\nlabel = Jon's PC!\n");
        assert_eq!(cfg.url, "https://example.com/r");
        assert_eq!(cfg.token, "abc123");
        assert_eq!(sanitize_machine_name(cfg.label.as_deref()), "Jons PC");
    }

    #[test]
    fn cluster_host_matches_octets() {
        // The pinned server-browser query and the autojoin "our cluster" check key off these
        // constants; build.rs derives both from one address, so they must always agree.
        if DEFAULT_CLUSTER_HOST == "none" {
            assert_eq!(DEFAULT_CLUSTER_OCTETS, [0; 4]);
        } else {
            let octets: Vec<String> = DEFAULT_CLUSTER_OCTETS.iter().map(u8::to_string).collect();
            assert_eq!(octets.join("."), DEFAULT_CLUSTER_HOST);
        }
    }

    #[test]
    fn json_escape_and_exe_classification() {
        assert_eq!(json_escape("a\"b\\c\n\x01"), "a\\\"b\\\\c\\n\\u0001");
        assert_eq!(classify_exe_path(r"C:\ARK\ShooterGame.exe"), Some(Exe::Client));
        assert_eq!(classify_exe_path(r"C:\ARK\ShooterGameServer.exe"), Some(Exe::Server));
        assert_eq!(classify_exe_path(r"C:\Windows\notepad.exe"), None);
    }
}

//! Key=value parsing, JSON string escaping, timestamps, and logged atomic file writes.
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn kv_get<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    raw.lines().find_map(|l| {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') {
            return None;
        }
        let (k, v) = t.split_once('=')?;
        (k.trim() == key).then(|| v.trim())
    })
}

pub fn parse_kv(raw: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            m.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    m
}

pub fn json_escape(s: &str) -> String {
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

pub fn json_quote(s: &str) -> String {
    format!("\"{}\"", json_escape(s))
}

/// Flattens newlines and escapes quotes/backslashes for single-line status/error JSON fields.
pub fn json_clean(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "'").replace(['\r', '\n'], " ")
}

/// Extracts a string value for `"key": "..."` from a simple flat JSON object without serde.
pub fn json_get_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = json[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            return Some(out);
        }
        if c == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    None
}

pub fn atomic_write_bytes(path: &Path, body: &[u8]) -> Result<(), String> {
    if let Some(p) = path.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), path.display())
    })
}

pub fn atomic_write(path: &Path, body: &str) -> Result<(), String> {
    atomic_write_bytes(path, body.as_bytes())
}

pub fn atomic_write_logged(tag: &str, path: &Path, body: &str) {
    if let Err(e) = atomic_write(path, body) {
        eprintln!("{tag}: atomic write failed: {e}");
    }
}

pub fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn file_mtime(path: &Path) -> Option<(u64, u32)> {
    let m = std::fs::metadata(path).ok()?;
    let dur = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kv_get_and_parse_skip_comments_and_trim_whitespace() {
        let raw = "# header\n  kind = arkfix \nclient_connected=true\n\nreason = a = b\n";
        assert_eq!(kv_get(raw, "kind"), Some("arkfix"));
        assert_eq!(kv_get(raw, "client_connected"), Some("true"));
        assert_eq!(kv_get(raw, "reason"), Some("a = b"));
        assert_eq!(kv_get(raw, "missing"), None);
        let map = parse_kv(raw);
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn json_escape_and_get_str_roundtrip() {
        let s = "say \"hi\"\nline\\2";
        let doc = format!("{{\"msg\":{}}}", json_quote(s));
        assert_eq!(json_get_str(&doc, "msg").as_deref(), Some(s));
    }
}

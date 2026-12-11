// vucas_bridge.rs — Persistent multi-container `KERNEL32.dll` IAT virtual `.ucas`/`.pak` handle table
// owned by `asa-client-loader` (`VERSION.dll`).
// Supports:
//   - Multi-container `Vec<VirtualFileTarget>` keyed by basename (`pakchunk0-Windows.ucas`, `pakchunk0optional-Windows.ucas`,
//     `pakchunk98-Windows.ucas`, `pakchunk99-Windows.ucas`, `pakchunk0-Windows.pak`) + per-handle `target_idx: u8`.
//   - 100% backward compatibility with legacy single-container `ASA_VIRTUAL_UCAS_URL` / `ASA_VIRTUAL_UCAS_FILE` and
//     zero overhead when neither env vars nor sibling `ark-stream.json` enable streaming.
//   - Zero-CLI sibling `<exe_dir>/ark-stream.json` discovery + fail-closed validation + background auto-spawn of
//     `asa-client-stream.exe --from-config <ark-stream.json> --watch-pid <pid>` strictly outside `DllMain` loader lock.
//   - Per-`.ucas` `LocalCasReader` (`MapViewOfFile`) against shared multi-container `ASACAS01` `lru_index.bin`.
// Open Win32 handles, 64-bit cursors, and IAT thunks live permanently in `asa-client-loader` across payload hot-reloads.

use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::host_abi::{VucasProbeSizeFn, VucasReadAtFn};
use crate::local_cas::{LocalCasOutcome, LocalCasReader};
use crate::win32::{GetModuleHandleW, PAGE_READWRITE, SetEvent, SetLastError, VirtualProtect};

pub const DEFAULT_VIRTUAL_UCAS_FILE: &str = "pakchunk99-Windows.ucas";
pub const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
pub const STREAM_DAEMON_EXE: &str = "asa-client-stream.exe";
pub const DEFAULT_STREAM_LISTEN_ADDR: &str = "127.0.0.1:18791";
pub const DEFAULT_CACHE_DIR_NAME: &str = "ark-stream-cache";

/// High-byte multiplexing constants preserving `CLIENT_HOST_ABI_VERSION = 1` (`VucasReadAtFn` / `VucasProbeSizeFn`).
/// Real UE5 `.ucas`/`.pak` offsets are 40-bit (`< 1 TiB`), so target `0` passes raw offsets unchanged (100% legacy compatible)
/// while targets `1..=255` carry `target_idx` in bits `56..64`.
const TARGET_OFFSET_SHIFT: u32 = 56;
const TARGET_OFFSET_MASK: u64 = 0x00FF_FFFF_FFFF_FFFF;
const PROBE_TARGET_MAGIC_MASK: u64 = 0xFFFF_FFFF_FFFF_FF00;
const PROBE_TARGET_MAGIC: u64 = 0x5655_4341_5447_5400; // "VUCATGT\0"

const VHANDLE_TAG_MASK: usize = 0xFFFF_FFFF_0000_0000;
const VHANDLE_TAG: usize = 0x5655_4341_0000_0000;

const WIN32_GENERIC_WRITE: u32 = 0x4000_0000;
const WIN32_FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const WIN32_INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;
const WIN32_FILE_BEGIN: u32 = 0;
const WIN32_FILE_CURRENT: u32 = 1;
const WIN32_FILE_END: u32 = 2;
const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
const WIN32_ERROR_INVALID_HANDLE: u32 = 6;
const WIN32_ERROR_READ_FAULT: u32 = 30;
const WIN32_ERROR_HANDLE_EOF: u32 = 38;
const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;
const WIN32_ERROR_NEGATIVE_SEEK: u32 = 131;
const WIN32_STATUS_END_OF_FILE: usize = 0xC000_0011;
const WIN32_STATUS_UNSUCCESSFUL: usize = 0xC000_0001;
const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
const INVALID_SET_FILE_POINTER: u32 = 0xFFFF_FFFF;
const VIRTUAL_FILETIME_LOW: u32 = 0x22A6_0000;
const VIRTUAL_FILETIME_HIGH: u32 = 0x01DC_7B0C;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Encode `(target_idx, offset)` into a `u64` for `VucasReadAtFn` while keeping `target_idx == 0` bit-identical to `offset`.
#[inline]
pub fn encode_target_offset(target_idx: u8, offset: u64) -> u64 {
    if target_idx == 0 {
        offset
    } else {
        ((target_idx as u64) << TARGET_OFFSET_SHIFT) | (offset & TARGET_OFFSET_MASK)
    }
}

/// Decode `(target_idx, offset)` packed by `encode_target_offset`.
#[inline]
pub fn decode_target_offset(encoded: u64) -> (u8, u64) {
    let idx = (encoded >> TARGET_OFFSET_SHIFT) as u8;
    let off = if idx == 0 {
        encoded
    } else {
        encoded & TARGET_OFFSET_MASK
    };
    (idx, off)
}

/// Encode `target_idx` into the initial `*out_size` hint passed to `VucasProbeSizeFn` (`target_idx == 0` -> `0`).
#[inline]
pub fn encode_probe_target_hint(target_idx: u8) -> u64 {
    if target_idx == 0 {
        0
    } else {
        PROBE_TARGET_MAGIC | (target_idx as u64)
    }
}

/// Decode `target_idx` from the initial `*out_size` hint passed to `VucasProbeSizeFn`.
#[inline]
pub fn decode_probe_target_hint(hint: u64) -> u8 {
    if (hint & PROBE_TARGET_MAGIC_MASK) == PROBE_TARGET_MAGIC {
        (hint & 0xFF) as u8
    } else {
        0
    }
}

/// Normalize a virtual target specification (`pakchunk0-Windows`, `pakchunk0-Windows.ucas`, `pakchunk0-Windows.pak`)
/// into a clean Win32 basename. Bare stems without an extension default to `.ucas`.
pub fn normalize_target_filename(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '\0');
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed)
        .trim();
    if base.is_empty() {
        return None;
    }
    if base.contains('.') {
        Some(base.to_string())
    } else {
        Some(format!("{base}.ucas"))
    }
}

/// Derive the default `asa-client-stream.exe` HTTP path for a virtual target filename:
/// `.pak` -> `/file/<filename>`, `.ucas` (or any other IoStore container) -> `/ucas/<filename>`.
pub fn default_http_path_for_target(filename: &str) -> String {
    if filename.to_ascii_lowercase().ends_with(".pak") {
        format!("/file/{filename}")
    } else {
        format!("/ucas/{filename}")
    }
}

/// Parse a comma- or semicolon-separated `ASA_VIRTUAL_UCAS_FILES` list into deduplicated basenames.
pub fn parse_virtual_files_csv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for tok in raw.split([',', ';']) {
        if let Some(name) = normalize_target_filename(tok) {
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&name)) {
                out.push(name);
            }
        }
    }
    out
}

fn dedup_target_names(names: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in names {
        if let Some(name) = normalize_target_filename(&raw) {
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&name)) {
                out.push(name);
                if out.len() >= 255 {
                    break;
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Strict, zero-dependency RFC 8259 JSON parser for fail-closed `ark-stream.json` & `/health`
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<JsonVal>),
    Object(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn as_object(&self) -> Option<&[(String, JsonVal)]> {
        match self {
            JsonVal::Object(entries) => Some(entries),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&JsonVal> {
        self.as_object()?
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_root(mut self) -> Result<JsonVal, String> {
        // Strip optional UTF-8 BOM
        if self.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            self.pos = 3;
        }
        self.skip_ws();
        let val = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("trailing garbage at byte {}", self.pos));
        }
        Ok(val)
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonVal, String> {
        if depth > 32 {
            return Err("JSON nesting too deep".into());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonVal::Str),
            Some(b't') => self.expect_literal(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.expect_literal(b"false", JsonVal::Bool(false)),
            Some(b'n') => self.expect_literal(b"null", JsonVal::Null),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(c) => Err(format!("unexpected byte 0x{c:02X} at {}", self.pos)),
            None => Err("unexpected EOF in JSON".into()),
        }
    }

    fn expect_literal(&mut self, lit: &[u8], out: JsonVal) -> Result<JsonVal, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(out)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at byte {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated string escape".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "truncated \\u escape".to_string())?;
                            let hex_str = std::str::from_utf8(hex)
                                .map_err(|_| "invalid utf8 in \\u escape".to_string())?;
                            let code = u32::from_str_radix(hex_str, 16)
                                .map_err(|_| format!("invalid hex in \\u{hex_str}"))?;
                            self.pos += 4;
                            let ch = char::from_u32(code)
                                .ok_or_else(|| format!("invalid unicode scalar 0x{code:04X}"))?;
                            out.push(ch);
                        }
                        other => return Err(format!("invalid escape \\x{other:02X}")),
                    }
                }
                0x00..=0x1F => return Err("unescaped control character in JSON string".into()),
                _ => {
                    // Preserve multi-byte UTF-8 sequences cleanly.
                    let start = self.pos - 1;
                    let s = std::str::from_utf8(&self.bytes[start..])
                        .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                    let ch = s.chars().next().ok_or("unexpected EOF in UTF-8")?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at byte {start}")),
        }
        if self.pos == int_start {
            return Err(format!("invalid number at byte {start}"));
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(format!("missing fraction digits at byte {}", self.pos));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(format!("missing exponent digits at byte {}", self.pos));
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number utf8".to_string())?;
        if is_float {
            let f = raw
                .parse::<f64>()
                .map_err(|e| format!("invalid float '{raw}': {e}"))?;
            Ok(JsonVal::Float(f))
        } else {
            let i = raw
                .parse::<i64>()
                .map_err(|e| format!("invalid int '{raw}': {e}"))?;
            Ok(JsonVal::Int(i))
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' after key '{key}' at byte {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Object(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
            }
        }
    }
}

fn parse_listen_addr_no_dns(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let host_port = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    if host_port.is_empty() || host_port.contains('/') {
        return Err(format!(
            "invalid listen_addr '{raw}': expected host:port (e.g. {DEFAULT_STREAM_LISTEN_ADDR})"
        ));
    }
    let addr = if let Ok(sa) = host_port.parse::<SocketAddr>() {
        sa
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        if h.eq_ignore_ascii_case("localhost") {
            let port = p
                .parse::<u16>()
                .map_err(|_| format!("invalid port in listen_addr '{raw}'"))?;
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
        } else {
            return Err(format!(
                "invalid listen_addr '{raw}': expected IP:port or localhost:port"
            ));
        }
    } else {
        return Err(format!("invalid listen_addr '{raw}': missing port"));
    };
    let normalized_ip = match addr.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    };
    Ok(SocketAddr::new(normalized_ip, addr.port()))
}

fn is_valid_origin_url(raw: &str) -> bool {
    let t = raw.trim();
    let rest = if t.len() >= 7 && t[..7].eq_ignore_ascii_case("http://") {
        &t[7..]
    } else if t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://") {
        &t[8..]
    } else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    !host.is_empty() && !host.chars().any(char::is_whitespace)
}

fn resolve_rel_path(base: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

/// Fail-closed parsed sibling `ark-stream.json` configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArkStreamConfig {
    pub config_path: PathBuf,
    pub origin_url: String,
    pub listen_addr: SocketAddr,
    pub cache_dir: PathBuf,
    pub paks_dir: Option<PathBuf>,
    pub utoc_path: Option<PathBuf>,
    pub utoc_paths: Vec<PathBuf>,
    pub virtual_containers: Vec<String>,
}

/// Strictly parse and validate `ark-stream.json` (fail-closed on malformed JSON, wrong types,
/// unsupported `schema_version != 1`, `stream_enabled: false`, missing/invalid `origin_url`, or invalid `listen_addr`).
pub fn parse_ark_stream_json(raw: &str, config_path: &Path) -> Result<ArkStreamConfig, String> {
    if raw.trim().is_empty() {
        return Err(format!("malformed {}: file is empty", config_path.display()));
    }
    let root = JsonParser::new(raw)
        .parse_root()
        .map_err(|e| format!("malformed {}: {e}", config_path.display()))?;
    if root.as_object().is_none() {
        return Err(format!(
            "malformed {}: root JSON value must be an object",
            config_path.display()
        ));
    }

    if let Some(sv) = root.get("schema_version") {
        match sv {
            JsonVal::Int(1) => {}
            JsonVal::Int(other) => {
                return Err(format!(
                    "unsupported {} schema_version={other} (expected 1)",
                    config_path.display()
                ));
            }
            _ => {
                return Err(format!(
                    "malformed {}: schema_version must be integer 1",
                    config_path.display()
                ));
            }
        }
    }

    if let Some(se) = root.get("stream_enabled") {
        match se {
            JsonVal::Bool(true) => {}
            JsonVal::Bool(false) => {
                return Err(format!(
                    "{} has stream_enabled=false",
                    config_path.display()
                ));
            }
            _ => {
                return Err(format!(
                    "malformed {}: stream_enabled must be boolean",
                    config_path.display()
                ));
            }
        }
    }

    let origin_url = match root.get("origin_url") {
        Some(JsonVal::Str(s)) if is_valid_origin_url(s) => s.trim().to_string(),
        Some(JsonVal::Str(s)) => {
            return Err(format!(
                "malformed {}: invalid origin_url '{s}'",
                config_path.display()
            ));
        }
        Some(_) => {
            return Err(format!(
                "malformed {}: origin_url must be a string",
                config_path.display()
            ));
        }
        None => {
            return Err(format!(
                "malformed {}: missing required origin_url",
                config_path.display()
            ));
        }
    };

    let listen_addr = match root.get("listen_addr") {
        None | Some(JsonVal::Null) => parse_listen_addr_no_dns(DEFAULT_STREAM_LISTEN_ADDR)?,
        Some(JsonVal::Str(s)) if !s.trim().is_empty() => parse_listen_addr_no_dns(s)?,
        Some(_) => {
            return Err(format!(
                "malformed {}: listen_addr must be a non-empty host:port string",
                config_path.display()
            ));
        }
    };

    let base_dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let cache_dir = match root.get("cache_dir") {
        None | Some(JsonVal::Null) => base_dir.join(DEFAULT_CACHE_DIR_NAME),
        Some(JsonVal::Str(s)) if !s.trim().is_empty() => resolve_rel_path(base_dir, s.trim()),
        Some(JsonVal::Str(_)) => base_dir.join(DEFAULT_CACHE_DIR_NAME),
        Some(_) => {
            return Err(format!(
                "malformed {}: cache_dir must be a string",
                config_path.display()
            ));
        }
    };

    let paks_dir = match root.get("paks_dir") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Str(s)) if !s.trim().is_empty() => Some(resolve_rel_path(base_dir, s.trim())),
        Some(JsonVal::Str(_)) => None,
        Some(_) => {
            return Err(format!(
                "malformed {}: paks_dir must be a string",
                config_path.display()
            ));
        }
    };

    let utoc_path = match root.get("utoc_path") {
        None | Some(JsonVal::Null) => None,
        Some(JsonVal::Str(s)) if !s.trim().is_empty() => Some(resolve_rel_path(base_dir, s.trim())),
        Some(JsonVal::Str(_)) => None,
        Some(_) => {
            return Err(format!(
                "malformed {}: utoc_path must be a string",
                config_path.display()
            ));
        }
    };

    let mut utoc_paths = Vec::new();
    if let Some(up) = root.get("utoc_paths") {
        match up {
            JsonVal::Null => {}
            JsonVal::Array(arr) => {
                for item in arr {
                    match item {
                        JsonVal::Str(s) if !s.trim().is_empty() => {
                            utoc_paths.push(resolve_rel_path(base_dir, s.trim()));
                        }
                        JsonVal::Str(_) => {}
                        _ => {
                            return Err(format!(
                                "malformed {}: utoc_paths elements must be strings",
                                config_path.display()
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(format!(
                    "malformed {}: utoc_paths must be an array of strings",
                    config_path.display()
                ));
            }
        }
    }

    let mut raw_containers = Vec::new();
    if let Some(vc_arr) = root.get("virtual_containers") {
        match vc_arr {
            JsonVal::Null => {}
            JsonVal::Array(arr) => {
                for item in arr {
                    match item {
                        JsonVal::Str(s) => {
                            if !s.trim().is_empty() {
                                raw_containers.push(s.clone());
                            }
                        }
                        _ => {
                            return Err(format!(
                                "malformed {}: virtual_containers elements must be strings",
                                config_path.display()
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(format!(
                    "malformed {}: virtual_containers must be an array of strings",
                    config_path.display()
                ));
            }
        }
    }

    if raw_containers.is_empty() {
        if let Some(vc) = root.get("virtual_container") {
            match vc {
                JsonVal::Null => {}
                JsonVal::Str(s) => {
                    if !s.trim().is_empty() {
                        raw_containers.push(s.clone());
                    }
                }
                _ => {
                    return Err(format!(
                        "malformed {}: virtual_container must be a string",
                        config_path.display()
                    ));
                }
            }
        }
    }

    let mut virtual_containers = dedup_target_names(raw_containers);
    if virtual_containers.is_empty() {
        virtual_containers.push(DEFAULT_VIRTUAL_UCAS_FILE.to_string());
    }

    Ok(ArkStreamConfig {
        config_path: config_path.to_path_buf(),
        origin_url,
        listen_addr,
        cache_dir,
        paks_dir,
        utoc_path,
        utoc_paths,
        virtual_containers,
    })
}

/// Daemon auto-spawn specification built from sibling `ark-stream.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonAutoSpawnConfig {
    pub config_path: PathBuf,
    pub daemon_exe: PathBuf,
    pub listen_addr: SocketAddr,
    pub expected_origin_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonEnsureOutcome {
    AlreadyRunning,
    SpawnedReady(u32),
    ReusedExisting,
}

/// Probe `GET /health` on `addr` and verify HTTP 200 + valid JSON `{"ok": true}` (and if `"service"`
/// is present, verify `"asa-client-stream"`). Returns `Ok(true)` when healthy, `Ok(false)` when
/// unreachable/unready, or `Err` when another unrelated HTTP service responded.
pub fn probe_daemon_health(addr: SocketAddr, timeout: Duration) -> Result<bool, String> {
    let stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(_) => return Ok(false),
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return Ok(false),
    };
    let req = format!(
        "GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    );
    if writer.write_all(req.as_bytes()).is_err() || writer.flush().is_err() {
        return Ok(false);
    }

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line).unwrap_or(0) == 0 {
        return Ok(false);
    }
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status != 200 {
        return Err(format!("non-200 /health status {status} on {addr}"));
    }

    let mut content_len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap_or(0);
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().ok();
            }
        }
    }

    let mut body = Vec::new();
    if let Some(cl) = content_len {
        let clamped = cl.min(16 * 1024);
        body.resize(clamped, 0);
        if reader.read_exact(&mut body).is_err() {
            return Ok(false);
        }
    } else {
        let _ = reader.take(16 * 1024).read_to_end(&mut body);
    }

    let Ok(body_str) = std::str::from_utf8(&body) else {
        return Err(format!("non-UTF8 /health response on {addr}"));
    };
    let parsed = JsonParser::new(body_str)
        .parse_root()
        .map_err(|e| format!("non-JSON /health response on {addr}: {e}"))?;
    let ok = matches!(parsed.get("ok"), Some(JsonVal::Bool(true)));
    if !ok {
        return Err(format!("/health on {addr} reported ok!=true"));
    }
    if let Some(JsonVal::Str(svc)) = parsed.get("service") {
        if svc != "asa-client-stream" {
            return Err(format!(
                "/health on {addr} belongs to unexpected service '{svc}'"
            ));
        }
    }
    Ok(true)
}

/// Ensure sibling `asa-client-stream.exe` is listening on `cfg.listen_addr/health`.
/// MUST ONLY be called outside `DllMain` loader lock (e.g. from a background thread).
pub fn ensure_stream_daemon(
    cfg: &DaemonAutoSpawnConfig,
    current_pid: u32,
    wait_timeout: Duration,
) -> Result<DaemonEnsureOutcome, String> {
    let probe_timeout = Duration::from_millis(150);
    if probe_daemon_health(cfg.listen_addr, probe_timeout)? {
        return Ok(DaemonEnsureOutcome::AlreadyRunning);
    }

    if !cfg.daemon_exe.is_file() {
        return Err(format!(
            "stream daemon executable not found at {}",
            cfg.daemon_exe.display()
        ));
    }

    let mut cmd = Command::new(&cfg.daemon_exe);
    cmd.arg("--from-config")
        .arg(&cfg.config_path)
        .arg("--watch-pid")
        .arg(current_pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "failed to spawn {} --from-config {} --watch-pid {}: {e}",
            cfg.daemon_exe.display(),
            cfg.config_path.display(),
            current_pid
        )
    })?;
    let child_pid = child.id();

    let deadline = Instant::now() + wait_timeout;
    loop {
        if probe_daemon_health(cfg.listen_addr, probe_timeout)? {
            return Ok(DaemonEnsureOutcome::SpawnedReady(child_pid));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    if probe_daemon_health(cfg.listen_addr, probe_timeout)? {
                        return Ok(DaemonEnsureOutcome::ReusedExisting);
                    }
                    return Err(format!(
                        "stream daemon (pid {child_pid}) exited 0 without healthy listener on {}",
                        cfg.listen_addr
                    ));
                }
                return Err(format!(
                    "stream daemon (pid {child_pid}) exited prematurely with {status}"
                ));
            }
            Ok(None) => {}
            Err(e) => {
                return Err(format!("try_wait on stream daemon failed: {e}"));
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting {:?} for stream daemon /health on {}",
                wait_timeout, cfg.listen_addr
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Debug, Clone)]
enum DaemonGateState {
    Pending,
    Ready(DaemonEnsureOutcome),
    Failed(String),
}

/// Lock-free-fast-path background readiness gate for `asa-client-stream.exe` auto-spawn.
/// Once ready, `wait_ready()` is a single `AtomicBool::load(Acquire)` with zero lock contention.
pub struct DaemonReadyGate {
    done: AtomicBool,
    state: (Mutex<DaemonGateState>, Condvar),
}

impl DaemonReadyGate {
    pub fn spawn_background(
        cfg: DaemonAutoSpawnConfig,
        current_pid: u32,
        wait_timeout: Duration,
    ) -> Arc<Self> {
        let gate = Arc::new(Self {
            done: AtomicBool::new(false),
            state: (Mutex::new(DaemonGateState::Pending), Condvar::new()),
        });
        let bg = gate.clone();
        let spawn_res = std::thread::Builder::new()
            .name("asa-stream-daemon-init".into())
            .spawn(move || {
                let res = ensure_stream_daemon(&cfg, current_pid, wait_timeout);
                bg.finish(res);
            });
        if let Err(e) = spawn_res {
            gate.finish(Err(format!("failed to spawn daemon init thread: {e}")));
        }
        gate
    }

    pub fn already_ready() -> Arc<Self> {
        Arc::new(Self {
            done: AtomicBool::new(true),
            state: (
                Mutex::new(DaemonGateState::Ready(DaemonEnsureOutcome::AlreadyRunning)),
                Condvar::new(),
            ),
        })
    }

    fn finish(&self, res: Result<DaemonEnsureOutcome, String>) {
        if let Ok(mut g) = self.state.0.lock() {
            *g = match res {
                Ok(outcome) => DaemonGateState::Ready(outcome),
                Err(err) => DaemonGateState::Failed(err),
            };
            self.done.store(true, Ordering::Release);
            self.state.1.notify_all();
        }
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub fn wait_ready(&self, max_wait: Duration) -> Result<DaemonEnsureOutcome, String> {
        if self.done.load(Ordering::Acquire) {
            return match self.state.0.lock() {
                Ok(g) => match &*g {
                    DaemonGateState::Ready(o) => Ok(o.clone()),
                    DaemonGateState::Failed(e) => Err(e.clone()),
                    DaemonGateState::Pending => Err("daemon gate inconsistent".into()),
                },
                Err(_) => Err("daemon gate poisoned".into()),
            };
        }
        let Ok(mut guard) = self.state.0.lock() else {
            return Err("daemon gate poisoned".into());
        };
        let deadline = Instant::now() + max_wait;
        while matches!(*guard, DaemonGateState::Pending) {
            let now = Instant::now();
            if now >= deadline {
                return Err("timed out waiting for stream daemon startup".into());
            }
            let Ok((g, _)) = self
                .state
                .1
                .wait_timeout(guard, deadline.saturating_duration_since(now))
            else {
                return Err("daemon gate poisoned".into());
            };
            guard = g;
        }
        match &*guard {
            DaemonGateState::Ready(o) => Ok(o.clone()),
            DaemonGateState::Failed(e) => Err(e.clone()),
            DaemonGateState::Pending => Err("timed out waiting for stream daemon startup".into()),
        }
    }
}

/// Startup configuration resolved in `DllMain` (pure env + optional sibling `ark-stream.json` read; zero threads/network).
#[derive(Debug, Clone)]
pub struct ResolvedBridgeStartup {
    pub targets: Vec<(String, String, u64)>, // (filename, http_path, explicit_size)
    pub stream_config: Option<ArkStreamConfig>,
}

/// Resolve virtual streaming targets from env (`ASA_VIRTUAL_UCAS_URL` + `ASA_VIRTUAL_UCAS_FILES`/`ASA_VIRTUAL_UCAS_FILE`)
/// OR sibling `<exe_dir>/ark-stream.json` (or `ASA_STREAM_CONFIG`).
/// Returns `Ok(None)` when streaming is not enabled (zero overhead).
/// Returns `Err(...)` (fail-closed) when `ark-stream.json` exists but is malformed or `stream_enabled: false`.
pub fn resolve_startup_from_env_and_dir<F>(
    exe_dir: &Path,
    get_env: F,
) -> Result<Option<ResolvedBridgeStartup>, String>
where
    F: Fn(&str) -> Option<String>,
{
    let env_non_empty = |k: &str| {
        get_env(k)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let explicit_size = env_non_empty("ASA_VIRTUAL_UCAS_SIZE")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    if env_non_empty("ASA_VIRTUAL_UCAS_URL").is_some() {
        let names = if let Some(csv) = env_non_empty("ASA_VIRTUAL_UCAS_FILES") {
            let parsed = parse_virtual_files_csv(&csv);
            if parsed.is_empty() {
                vec![DEFAULT_VIRTUAL_UCAS_FILE.to_string()]
            } else {
                parsed
            }
        } else if let Some(single) = env_non_empty("ASA_VIRTUAL_UCAS_FILE") {
            vec![normalize_target_filename(&single).unwrap_or_else(|| DEFAULT_VIRTUAL_UCAS_FILE.to_string())]
        } else {
            vec![DEFAULT_VIRTUAL_UCAS_FILE.to_string()]
        };

        let targets = names
            .into_iter()
            .enumerate()
            .map(|(i, fname)| {
                let path = default_http_path_for_target(&fname);
                let sz = if i == 0 { explicit_size } else { 0 };
                (fname, path, sz)
            })
            .collect();
        return Ok(Some(ResolvedBridgeStartup {
            targets,
            stream_config: None,
        }));
    }

    let cfg_path = env_non_empty("ASA_STREAM_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| exe_dir.join(STREAM_CONFIG_FILENAME));

    if !cfg_path.is_file() {
        return Ok(None);
    }

    let raw = std::fs::read_to_string(&cfg_path)
        .map_err(|e| format!("failed reading {}: {e}", cfg_path.display()))?;
    let stream_cfg = parse_ark_stream_json(&raw, &cfg_path)?;

    let names = if let Some(csv) = env_non_empty("ASA_VIRTUAL_UCAS_FILES") {
        let parsed = parse_virtual_files_csv(&csv);
        if parsed.is_empty() {
            stream_cfg.virtual_containers.clone()
        } else {
            parsed
        }
    } else if let Some(single) = env_non_empty("ASA_VIRTUAL_UCAS_FILE") {
        vec![normalize_target_filename(&single).unwrap_or_else(|| DEFAULT_VIRTUAL_UCAS_FILE.to_string())]
    } else {
        stream_cfg.virtual_containers.clone()
    };

    let targets = names
        .into_iter()
        .enumerate()
        .map(|(i, fname)| {
            let path = default_http_path_for_target(&fname);
            let sz = if i == 0 { explicit_size } else { 0 };
            (fname, path, sz)
        })
        .collect();

    Ok(Some(ResolvedBridgeStartup {
        targets,
        stream_config: Some(stream_cfg),
    }))
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Win32FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Win32FileAttributeData {
    dw_file_attributes: u32,
    ft_creation_time: Win32FileTime,
    ft_last_access_time: Win32FileTime,
    ft_last_write_time: Win32FileTime,
    n_file_size_high: u32,
    n_file_size_low: u32,
}

#[repr(C)]
struct Win32Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut c_void,
}

impl Win32Overlapped {
    #[inline]
    fn byte_offset(&self) -> u64 {
        (self.offset as u64) | ((self.offset_high as u64) << 32)
    }
}

#[inline]
pub fn is_virtual_handle(handle: *mut c_void) -> bool {
    ((handle as usize) & VHANDLE_TAG_MASK) == VHANDLE_TAG
}

#[inline]
fn encode_virtual_handle(slot_idx: usize, generation: u16) -> usize {
    VHANDLE_TAG | ((generation as usize) << 16) | (slot_idx & 0xFFFF)
}

#[inline]
fn decode_virtual_handle(handle: usize) -> Option<(usize, u16)> {
    if (handle & VHANDLE_TAG_MASK) != VHANDLE_TAG {
        return None;
    }
    let slot_idx = handle & 0xFFFF;
    let generation = ((handle >> 16) & 0xFFFF) as u16;
    if slot_idx == 0 {
        return None;
    }
    Some((slot_idx, generation))
}

pub fn matches_virtual_filename(path: &str, target_filename: &str) -> bool {
    let trimmed = path.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if trimmed.is_empty() || target_filename.is_empty() {
        return false;
    }
    let basename = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed);
    basename.eq_ignore_ascii_case(target_filename)
}

/// One virtualized container or raw file (e.g. `pakchunk0-Windows.ucas`, `pakchunk99-Windows.ucas`, `pakchunk0-Windows.pak`).
pub struct VirtualFileTarget {
    pub filename: String,
    pub http_path: String,
    pub cached_size: AtomicU64,
    local_cas: RwLock<Option<Arc<LocalCasReader>>>,
    overlay_range: RwLock<Option<(u64, u64)>>,
}

impl VirtualFileTarget {
    pub fn new(filename: String, http_path: String, explicit_size: u64) -> Self {
        Self {
            filename,
            http_path,
            cached_size: AtomicU64::new(explicit_size),
            local_cas: RwLock::new(None),
            overlay_range: RwLock::new(None),
        }
    }

    pub fn from_filename(filename: String, explicit_size: u64) -> Self {
        let http_path = default_http_path_for_target(&filename);
        Self::new(filename, http_path, explicit_size)
    }

    pub fn is_pak(&self) -> bool {
        self.filename.to_ascii_lowercase().ends_with(".pak")
    }

    /// Container stem for `.ucas` files (e.g. `"pakchunk0-Windows.ucas"` -> `Some("pakchunk0-Windows")`).
    /// Returns `None` for raw `.pak` files (which have no `.utoc` and serve over `/file/<name>`).
    pub fn ucas_stem(&self) -> Option<&str> {
        if self.filename.len() > 5
            && self.filename[self.filename.len() - 5..].eq_ignore_ascii_case(".ucas")
        {
            Some(&self.filename[..self.filename.len() - 5])
        } else {
            None
        }
    }

    #[inline]
    fn overlaps_overlay(&self, offset: u64, len: u64) -> bool {
        let Ok(g) = self.overlay_range.read() else {
            return false;
        };
        let Some((ov_start, ov_end)) = *g else {
            return false;
        };
        let req_end = offset.saturating_add(len);
        offset < ov_end && req_end > ov_start
    }
}

struct HandleSlot {
    active: bool,
    generation: u16,
    target_idx: u8,
    cursor: AtomicU64,
    overlapped: bool,
}

impl HandleSlot {
    fn inactive() -> Self {
        Self {
            active: false,
            generation: 1,
            target_idx: 0,
            cursor: AtomicU64::new(0),
            overlapped: false,
        }
    }
}

#[derive(Clone, Copy)]
struct RegisteredReader {
    ctx: usize,
    read_at: VucasReadAtFn,
    probe_size: Option<VucasProbeSizeFn>,
}

/// Lock-free 512-sample microsecond latency ring for direct CAS vs HTTP fallback telemetry.
struct LatencyRing {
    samples: [AtomicU64; 512],
    cursor: AtomicUsize,
}

impl LatencyRing {
    fn new() -> Self {
        Self {
            samples: std::array::from_fn(|_| AtomicU64::new(0)),
            cursor: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn record(&self, us: u64) {
        let idx = self.cursor.fetch_add(1, Ordering::Relaxed) & 511;
        self.samples[idx].store(us, Ordering::Relaxed);
    }

    fn reset(&self) {
        self.cursor.store(0, Ordering::Release);
        for s in &self.samples {
            s.store(0, Ordering::Relaxed);
        }
    }

    fn percentiles(&self) -> (u64, u64) {
        let count = self.cursor.load(Ordering::Acquire).min(512);
        if count == 0 {
            return (0, 0);
        }
        let mut buf = [0u64; 512];
        for (i, dst) in buf[..count].iter_mut().enumerate() {
            *dst = self.samples[i].load(Ordering::Relaxed);
        }
        buf[..count].sort_unstable();
        let p50 = buf[count / 2];
        let p95 = buf[((count * 95) / 100).min(count - 1)];
        (p50, p95)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalCasStats {
    pub cas_direct_hits: u64,
    pub cas_direct_bytes: u64,
    pub http_fallback_reads: u64,
    pub http_fallback_bytes: u64,
    pub cas_p50_us: u64,
    pub cas_p95_us: u64,
    pub http_p50_us: u64,
    pub http_p95_us: u64,
    pub cas_reloads: u64,
    pub cas_resident_blocks: u64,
}

/// Persistent multi-container handle table & reader bridge owned by `asa-client-loader` across payload reloads.
pub struct PersistentVucasBridge {
    targets: RwLock<Vec<Arc<VirtualFileTarget>>>,
    handles: RwLock<Vec<HandleSlot>>,
    reader: RwLock<Option<RegisteredReader>>,
    stream_config: RwLock<Option<ArkStreamConfig>>,
    daemon_gate: RwLock<Option<Arc<DaemonReadyGate>>>,
    swapping: (Mutex<bool>, Condvar),
    cas_direct_hits: AtomicU64,
    cas_direct_bytes: AtomicU64,
    http_fallback_reads: AtomicU64,
    http_fallback_bytes: AtomicU64,
    cas_latency: LatencyRing,
    http_latency: LatencyRing,
}

impl Default for PersistentVucasBridge {
    fn default() -> Self {
        Self::new(DEFAULT_VIRTUAL_UCAS_FILE.to_string(), 0)
    }
}

impl PersistentVucasBridge {
    pub fn new(target_filename: String, explicit_size: u64) -> Self {
        Self::new_multi(vec![VirtualFileTarget::from_filename(
            target_filename,
            explicit_size,
        )])
    }

    pub fn new_multi(targets: Vec<VirtualFileTarget>) -> Self {
        let arc_targets: Vec<Arc<VirtualFileTarget>> = targets.into_iter().map(Arc::new).collect();
        Self {
            targets: RwLock::new(arc_targets),
            handles: RwLock::new(vec![HandleSlot::inactive()]),
            reader: RwLock::new(None),
            stream_config: RwLock::new(None),
            daemon_gate: RwLock::new(None),
            swapping: (Mutex::new(false), Condvar::new()),
            cas_direct_hits: AtomicU64::new(0),
            cas_direct_bytes: AtomicU64::new(0),
            http_fallback_reads: AtomicU64::new(0),
            http_fallback_bytes: AtomicU64::new(0),
            cas_latency: LatencyRing::new(),
            http_latency: LatencyRing::new(),
        }
    }

    pub fn configure(&self, target_filename: String, explicit_size: u64) {
        self.configure_targets(vec![VirtualFileTarget::from_filename(
            target_filename,
            explicit_size,
        )]);
    }

    pub fn configure_targets(&self, targets: Vec<VirtualFileTarget>) {
        let arc_targets: Vec<Arc<VirtualFileTarget>> = targets.into_iter().map(Arc::new).collect();
        if let Ok(mut g) = self.targets.write() {
            *g = arc_targets;
        }
    }

    pub fn target_count(&self) -> usize {
        self.targets.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn target_filenames(&self) -> Vec<String> {
        self.targets
            .read()
            .map(|g| g.iter().map(|t| t.filename.clone()).collect())
            .unwrap_or_default()
    }

    fn get_target(&self, target_idx: u8) -> Option<Arc<VirtualFileTarget>> {
        self.targets
            .read()
            .ok()
            .and_then(|g| g.get(target_idx as usize).cloned())
    }

    pub fn match_target_index(&self, path: &str) -> Option<u8> {
        let g = self.targets.read().ok()?;
        for (idx, target) in g.iter().enumerate() {
            if matches_virtual_filename(path, &target.filename) {
                return u8::try_from(idx).ok();
            }
        }
        None
    }

    pub fn handle_target_idx(&self, handle: usize) -> Option<u8> {
        let (slot_idx, generation) = decode_virtual_handle(handle)?;
        let table = self.handles.read().ok()?;
        let slot = table.get(slot_idx)?;
        if slot.active && slot.generation == generation {
            Some(slot.target_idx)
        } else {
            None
        }
    }

    pub fn set_daemon_gate(&self, gate: Option<Arc<DaemonReadyGate>>) {
        if let Ok(mut g) = self.daemon_gate.write() {
            *g = gate;
        }
    }

    pub fn wait_daemon_ready(&self) -> Result<(), String> {
        let gate_opt = self.daemon_gate.read().ok().and_then(|g| g.clone());
        if let Some(gate) = gate_opt {
            gate.wait_ready(Duration::from_secs(6)).map(|_| ())
        } else {
            Ok(())
        }
    }

    /// Attach an in-process read-only local CAS fast-path (`MapViewOfFile`) for a specific target index.
    /// Must be called strictly outside `DllMain` loader lock.
    pub fn configure_local_cas_for_target(
        &self,
        target_idx: u8,
        cache_dir: &Path,
        utoc_path: &Path,
        container_name: Option<&str>,
    ) -> Result<(), String> {
        let target = self
            .get_target(target_idx)
            .ok_or_else(|| format!("invalid virtual target index {target_idx}"))?;
        let explicit_size = target.cached_size.load(Ordering::Acquire);
        let effective_name = container_name.or_else(|| target.ucas_stem());
        let reader = LocalCasReader::open(cache_dir, utoc_path, effective_name, explicit_size)?;
        let sz = reader.virtual_ucas_size();
        if explicit_size == 0 && sz > 0 {
            target.cached_size.store(sz, Ordering::Release);
        }
        if let Ok(mut g) = target.local_cas.write() {
            *g = Some(Arc::new(reader));
        }
        Ok(())
    }

    /// Attach an in-process read-only local CAS fast-path (`MapViewOfFile`) matching `container_name`
    /// or `utoc_path` stem (falling back to target `0` for backward compatibility).
    pub fn configure_local_cas(
        &self,
        cache_dir: &Path,
        utoc_path: &Path,
        container_name: Option<&str>,
    ) -> Result<(), String> {
        let stem_hint = container_name
            .map(str::to_string)
            .or_else(|| {
                utoc_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            });
        let target_idx = if let Some(ref stem) = stem_hint {
            let fname = format!("{stem}.ucas");
            self.match_target_index(&fname).unwrap_or(0)
        } else {
            0
        };
        self.configure_local_cas_for_target(target_idx, cache_dir, utoc_path, container_name)
    }

    /// Open one `LocalCasReader` per `.ucas` target from `paks_dir/<stem>.utoc` against the shared
    /// multi-container `ASACAS01` `lru_index.bin` in `cache_dir`. Raw `.pak` targets are cleanly skipped.
    /// Returns the number of `.ucas` targets that successfully attached local CAS.
    pub fn init_local_cas_for_dir(&self, cache_dir: &Path, paks_dir: &Path) -> usize {
        let targets = match self.targets.read() {
            Ok(g) => g.clone(),
            Err(_) => return 0,
        };
        let mut attached = 0usize;
        for (idx, target) in targets.iter().enumerate() {
            let Some(stem) = target.ucas_stem() else {
                continue; // .pak has no .utoc; served over HTTP /file/<name>
            };
            let utoc_path = paks_dir.join(format!("{stem}.utoc"));
            if !utoc_path.is_file() {
                continue;
            }
            if let Ok(tidx) = u8::try_from(idx) {
                match self.configure_local_cas_for_target(tidx, cache_dir, &utoc_path, Some(stem)) {
                    Ok(()) => attached += 1,
                    Err(e) => {
                        crate::log(&format!(
                            "local CAS fast-path init skipped for {}: {e}",
                            target.filename
                        ));
                    }
                }
            }
        }
        attached
    }

    pub fn clear_local_cas(&self) {
        if let Ok(targets) = self.targets.read() {
            for target in targets.iter() {
                if let Ok(mut g) = target.local_cas.write() {
                    *g = None;
                }
                if let Ok(mut g) = target.overlay_range.write() {
                    *g = None;
                }
            }
        }
    }

    pub fn set_overlay_range(&self, start: u64, len: u64) {
        let target_idx = self
            .match_target_index(DEFAULT_VIRTUAL_UCAS_FILE)
            .unwrap_or(0);
        if let Some(target) = self.get_target(target_idx) {
            if let Ok(mut g) = target.overlay_range.write() {
                *g = if len > 0 {
                    Some((start, start.saturating_add(len)))
                } else {
                    None
                };
            }
        }
    }

    /// Initialize local CAS fast-path (for every `.ucas` target), optional overlay bypass, AND
    /// background `asa-client-stream.exe --watch-pid` auto-spawn when configured via sibling `ark-stream.json`.
    /// Must be called strictly outside `DllMain` loader lock (called from `lifecycle::init_loader_once()`).
    pub fn init_local_cas_from_env(&self) -> bool {
        let stream_cfg = self.stream_config.read().ok().and_then(|g| g.clone());

        // 1. If launched via sibling `ark-stream.json`, ensure `asa-client-stream.exe` is running on a background thread.
        if let Some(ref scfg) = stream_cfg {
            let daemon_exe = std::env::var("ASA_STREAM_DAEMON_EXE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    scfg.config_path
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(STREAM_DAEMON_EXE)
                });
            let spawn_cfg = DaemonAutoSpawnConfig {
                config_path: scfg.config_path.clone(),
                daemon_exe,
                listen_addr: scfg.listen_addr,
                expected_origin_url: scfg.origin_url.clone(),
            };
            let gate = DaemonReadyGate::spawn_background(
                spawn_cfg,
                std::process::id(),
                Duration::from_secs(5),
            );
            self.set_daemon_gate(Some(gate));
        }

        // 2. Optional synthetic overlay bypass range.
        if let (Some(ov_path), Some(ov_off)) = (
            std::env::var("ASA_VIRTUAL_UCAS_OVERLAY_PATH")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            std::env::var("ASA_VIRTUAL_UCAS_OVERLAY_OFFSET")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok()),
        ) {
            if let Ok(meta) = std::fs::metadata(&ov_path) {
                self.set_overlay_range(ov_off, meta.len());
            } else {
                self.set_overlay_range(ov_off, u64::MAX.saturating_sub(ov_off));
            }
        }

        // 3. Resolve shared L2 CAS cache directory (`env > ark-stream.json`).
        let cache_dir = std::env::var("ASA_VIRTUAL_UCAS_CACHE_DIR")
            .ok()
            .or_else(|| std::env::var("ASA_STREAM_CACHE_DIR").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| stream_cfg.as_ref().map(|c| c.cache_dir.clone()));

        let Some(cdir) = cache_dir else {
            return false;
        };

        // 4. Open explicit `.utoc` (legacy single-container env) and/or multi-container `paks_dir`.
        let mut attached = 0usize;
        let explicit_utoc = std::env::var("ASA_VIRTUAL_UCAS_UTOC_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| stream_cfg.as_ref().and_then(|c| c.utoc_path.clone()));

        let paks_dir = std::env::var("ASA_STREAM_PAKS_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| stream_cfg.as_ref().and_then(|c| c.paks_dir.clone()))
            .or_else(|| {
                explicit_utoc
                    .as_deref()
                    .and_then(|p| p.parent())
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                let exe_dir = crate::exe_dir();
                exe_dir
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|sg| sg.join("Content").join("Paks"))
                    .filter(|p| p.is_dir())
            });

        if let Some(ref pdir) = paks_dir {
            attached += self.init_local_cas_for_dir(&cdir, pdir);
        }

        if attached == 0 {
            if let Some(ref upath) = explicit_utoc {
                let stem = upath
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string);
                match self.configure_local_cas(&cdir, upath, stem.as_deref()) {
                    Ok(()) => attached += 1,
                    Err(e) => {
                        crate::log(&format!("local CAS fast-path init skipped: {e}"));
                    }
                }
            }
        }

        attached > 0
    }

    pub fn cas_stats(&self) -> LocalCasStats {
        let (cas_p50_us, cas_p95_us) = self.cas_latency.percentiles();
        let (http_p50_us, http_p95_us) = self.http_latency.percentiles();
        let (mut cas_reloads, mut cas_resident_blocks) = (0u64, 0u64);
        if let Ok(targets) = self.targets.read() {
            for target in targets.iter() {
                if let Ok(g) = target.local_cas.read() {
                    if let Some(ref c) = *g {
                        cas_reloads = cas_reloads.saturating_add(c.reload_count());
                        cas_resident_blocks =
                            cas_resident_blocks.saturating_add(c.resident_blocks() as u64);
                    }
                }
            }
        }
        LocalCasStats {
            cas_direct_hits: self.cas_direct_hits.load(Ordering::Acquire),
            cas_direct_bytes: self.cas_direct_bytes.load(Ordering::Acquire),
            http_fallback_reads: self.http_fallback_reads.load(Ordering::Acquire),
            http_fallback_bytes: self.http_fallback_bytes.load(Ordering::Acquire),
            cas_p50_us,
            cas_p95_us,
            http_p50_us,
            http_p95_us,
            cas_reloads,
            cas_resident_blocks,
        }
    }

    pub fn reset_cas_stats(&self) {
        self.cas_direct_hits.store(0, Ordering::Release);
        self.cas_direct_bytes.store(0, Ordering::Release);
        self.http_fallback_reads.store(0, Ordering::Release);
        self.http_fallback_bytes.store(0, Ordering::Release);
        self.cas_latency.reset();
        self.http_latency.reset();
    }

    pub fn matches_path(&self, path: &str) -> bool {
        self.match_target_index(path).is_some()
    }

    /// Enter swap barrier: pause incoming reads and drain ALL in-flight reads before unloading v1!
    pub fn begin_swap(&self) {
        if let Ok(mut s) = self.swapping.0.lock() {
            *s = true;
        }
        if let Ok(mut r) = self.reader.write() {
            *r = None;
        }
    }

    /// Exit swap barrier: wake any `ReadFile` threads paused during the ~5 ms hot-swap!
    pub fn end_swap(&self) {
        if let Ok(mut s) = self.swapping.0.lock() {
            *s = false;
            self.swapping.1.notify_all();
        }
    }

    pub fn set_reader(
        &self,
        ctx: *mut c_void,
        read_at: Option<VucasReadAtFn>,
        probe_size: Option<VucasProbeSizeFn>,
    ) {
        if let Ok(mut r) = self.reader.write() {
            *r = read_at.map(|f| RegisteredReader {
                ctx: ctx as usize,
                read_at: f,
                probe_size,
            });
        }
    }

    fn wait_while_swapping(&self) {
        if let Ok(mut guard) = self.swapping.0.lock() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while *guard {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let Ok((g, _)) = self
                    .swapping
                    .1
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                else {
                    break;
                };
                guard = g;
            }
        }
    }

    pub fn open(&self, path: &str, desired_access: u32, flags_and_attrs: u32) -> Result<Option<usize>, u32> {
        let Some(target_idx) = self.match_target_index(path) else {
            return Ok(None);
        };
        if (desired_access & WIN32_GENERIC_WRITE) != 0 {
            return Err(WIN32_ERROR_ACCESS_DENIED);
        }
        let is_overlapped = (flags_and_attrs & 0x4000_0000) != 0;
        let mut table = self.handles.write().map_err(|_| WIN32_ERROR_ACCESS_DENIED)?;
        for (idx, slot) in table.iter_mut().enumerate().skip(1) {
            if !slot.active {
                slot.active = true;
                slot.target_idx = target_idx;
                slot.cursor.store(0, Ordering::Release);
                slot.overlapped = is_overlapped;
                return Ok(Some(encode_virtual_handle(idx, slot.generation)));
            }
        }
        let idx = table.len();
        if idx >= 0xFFFF {
            return Err(WIN32_ERROR_ACCESS_DENIED);
        }
        table.push(HandleSlot {
            active: true,
            generation: 1,
            target_idx,
            cursor: AtomicU64::new(0),
            overlapped: is_overlapped,
        });
        Ok(Some(encode_virtual_handle(idx, 1)))
    }

    pub fn close(&self, handle: usize) -> bool {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return false;
        };
        let Ok(mut table) = self.handles.write() else {
            return false;
        };
        let Some(slot) = table.get_mut(slot_idx) else {
            return false;
        };
        if !slot.active || slot.generation != generation {
            return false;
        }
        slot.active = false;
        slot.target_idx = 0;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        slot.cursor.store(0, Ordering::Release);
        true
    }

    pub fn open_handle_count(&self) -> usize {
        self.handles
            .read()
            .map(|t| t.iter().skip(1).filter(|s| s.active).count())
            .unwrap_or(0)
    }

    pub fn is_valid_open_handle(&self, handle: usize) -> bool {
        self.handle_target_idx(handle).is_some()
    }

    pub fn file_size_for_target(&self, target_idx: u8) -> Result<u64, u32> {
        let target = self
            .get_target(target_idx)
            .ok_or(WIN32_ERROR_INVALID_HANDLE)?;
        let existing = target.cached_size.load(Ordering::Acquire);
        if existing > 0 {
            return Ok(existing);
        }
        if let Ok(g) = target.local_cas.read() {
            if let Some(ref cas) = *g {
                let sz = cas.virtual_ucas_size();
                if sz > 0 {
                    target.cached_size.store(sz, Ordering::Release);
                    return Ok(sz);
                }
            }
        }
        let _ = self.wait_daemon_ready();
        self.wait_while_swapping();
        let guard = self.reader.read().map_err(|_| WIN32_ERROR_READ_FAULT)?;
        let Some(rdr) = *guard else {
            return Err(WIN32_ERROR_READ_FAULT);
        };
        let Some(probe) = rdr.probe_size else {
            return Err(WIN32_ERROR_READ_FAULT);
        };
        let mut sz = encode_probe_target_hint(target_idx);
        let rc = unsafe { probe(rdr.ctx as *mut c_void, &mut sz) };
        if rc == 0 && sz > 0 {
            target.cached_size.store(sz, Ordering::Release);
            Ok(sz)
        } else {
            Err(WIN32_ERROR_READ_FAULT)
        }
    }

    pub fn file_size_for_handle(&self, handle: usize) -> Result<u64, u32> {
        let target_idx = self
            .handle_target_idx(handle)
            .ok_or(WIN32_ERROR_INVALID_HANDLE)?;
        self.file_size_for_target(target_idx)
    }

    pub fn file_size_for_path(&self, path: &str) -> Option<Result<u64, u32>> {
        let target_idx = self.match_target_index(path)?;
        Some(self.file_size_for_target(target_idx))
    }

    pub fn file_size(&self) -> Result<u64, u32> {
        self.file_size_for_target(0)
    }

    pub fn seek(&self, handle: usize, distance: i64, move_method: u32) -> Result<u64, u32> {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        };
        let base_pos: i64 = match move_method {
            WIN32_FILE_BEGIN => 0,
            WIN32_FILE_CURRENT => {
                let table = self.handles.read().map_err(|_| WIN32_ERROR_INVALID_HANDLE)?;
                let slot = table.get(slot_idx).ok_or(WIN32_ERROR_INVALID_HANDLE)?;
                if !slot.active || slot.generation != generation {
                    return Err(WIN32_ERROR_INVALID_HANDLE);
                }
                slot.cursor.load(Ordering::Acquire) as i64
            }
            WIN32_FILE_END => {
                let target_idx = self
                    .handle_target_idx(handle)
                    .ok_or(WIN32_ERROR_INVALID_HANDLE)?;
                self.file_size_for_target(target_idx)? as i64
            }
            _ => return Err(WIN32_ERROR_INVALID_PARAMETER),
        };
        let target = base_pos
            .checked_add(distance)
            .ok_or(WIN32_ERROR_NEGATIVE_SEEK)?;
        if target < 0 {
            return Err(WIN32_ERROR_NEGATIVE_SEEK);
        }
        let table = self.handles.read().map_err(|_| WIN32_ERROR_INVALID_HANDLE)?;
        let slot = table.get(slot_idx).ok_or(WIN32_ERROR_INVALID_HANDLE)?;
        if !slot.active || slot.generation != generation {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        }
        slot.cursor.store(target as u64, Ordering::Release);
        Ok(target as u64)
    }

    pub fn read_at(&self, handle: usize, offset: u64, dst: &mut [u8]) -> Result<Option<usize>, u32> {
        let Some(target_idx) = self.handle_target_idx(handle) else {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        };
        if dst.is_empty() {
            return Ok(Some(0));
        }
        let Some(target) = self.get_target(target_idx) else {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        };

        // Fast-path: zero-IPC in-process read-only `MapViewOfFile` local CAS read for this target
        // (bypasses localhost HTTP AND stays uninterrupted even while payload v1 -> v2 is hot-swapping!).
        if !target.overlaps_overlay(offset, dst.len() as u64) {
            let cas_opt = target.local_cas.read().ok().and_then(|g| g.clone());
            if let Some(cas) = cas_opt {
                let t0 = Instant::now();
                match cas.try_read_range(offset, dst) {
                    LocalCasOutcome::Hit(n) => {
                        let us = t0.elapsed().as_micros() as u64;
                        self.cas_direct_hits.fetch_add(1, Ordering::Relaxed);
                        self.cas_direct_bytes.fetch_add(n as u64, Ordering::Relaxed);
                        self.cas_latency.record(us);
                        return Ok(Some(n));
                    }
                    LocalCasOutcome::Eof => return Ok(None),
                    LocalCasOutcome::Miss => {}
                }
            }
        }

        // Fallback: localhost HTTP/1.1 Range proxy for cold cache misses / raw `.pak` files / overlays.
        let t0 = Instant::now();
        let _ = self.wait_daemon_ready();
        self.wait_while_swapping();
        let guard = self.reader.read().map_err(|_| WIN32_ERROR_READ_FAULT)?;
        let Some(rdr) = *guard else {
            return Err(WIN32_ERROR_READ_FAULT);
        };
        let encoded_offset = encode_target_offset(target_idx, offset);
        let mut bytes_read = 0usize;
        let rc = unsafe {
            (rdr.read_at)(
                rdr.ctx as *mut c_void,
                encoded_offset,
                dst.as_mut_ptr(),
                dst.len(),
                &mut bytes_read,
            )
        };
        if rc == 0 {
            let us = t0.elapsed().as_micros() as u64;
            self.http_fallback_reads.fetch_add(1, Ordering::Relaxed);
            self.http_fallback_bytes
                .fetch_add(bytes_read as u64, Ordering::Relaxed);
            self.http_latency.record(us);
            Ok(Some(bytes_read))
        } else if rc == 1 {
            Ok(None) // EOF
        } else {
            Err((-rc) as u32)
        }
    }

    pub fn read_sync(&self, handle: usize, dst: &mut [u8]) -> Result<usize, u32> {
        let Some((slot_idx, generation)) = decode_virtual_handle(handle) else {
            return Err(WIN32_ERROR_INVALID_HANDLE);
        };
        let offset = {
            let table = self.handles.read().map_err(|_| WIN32_ERROR_INVALID_HANDLE)?;
            let slot = table.get(slot_idx).ok_or(WIN32_ERROR_INVALID_HANDLE)?;
            if !slot.active || slot.generation != generation {
                return Err(WIN32_ERROR_INVALID_HANDLE);
            }
            slot.cursor.load(Ordering::Acquire)
        };
        if dst.is_empty() {
            return Ok(0);
        }
        match self.read_at(handle, offset, dst)? {
            Some(n) => {
                if let Ok(table) = self.handles.read() {
                    if let Some(slot) = table.get(slot_idx) {
                        if slot.active && slot.generation == generation {
                            slot.cursor
                                .store(offset.saturating_add(n as u64), Ordering::Release);
                        }
                    }
                }
                Ok(n)
            }
            None => Ok(0),
        }
    }
}

static GLOBAL_BRIDGE: std::sync::OnceLock<PersistentVucasBridge> = std::sync::OnceLock::new();
static IAT_INSTALLED: AtomicBool = AtomicBool::new(false);
static HOOKED_SLOTS: AtomicUsize = AtomicUsize::new(0);

static ORIG_CREATE_FILE_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_READ_FILE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_OVERLAPPED_RESULT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_FILE_SIZE_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_FILE_SIZE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_FILE_ATTRIBUTES_EX_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_FILE_ATTRIBUTES_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_FILE_POINTER_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_FILE_POINTER: AtomicUsize = AtomicUsize::new(0);
static ORIG_CLOSE_HANDLE: AtomicUsize = AtomicUsize::new(0);

pub fn bridge() -> &'static PersistentVucasBridge {
    GLOBAL_BRIDGE.get_or_init(PersistentVucasBridge::default)
}

pub fn hooked_slots() -> usize {
    HOOKED_SLOTS.load(Ordering::Acquire)
}

fn read_wide_z(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while len < 4096 && *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

unsafe fn read_cstr(ptr: *const u8) -> &'static str {
    if ptr.is_null() {
        return "";
    }
    let mut len = 0usize;
    unsafe {
        while len < 256 && *ptr.add(len) != 0 {
            len += 1;
        }
        std::str::from_utf8(std::slice::from_raw_parts(ptr, len)).unwrap_or("")
    }
}

unsafe fn patch_iat_slot(slot: *mut usize, detour: usize, orig_out: &AtomicUsize) -> bool {
    let mut old_prot = 0u32;
    if unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        )
    } == 0
    {
        return false;
    }
    let prev = unsafe { std::ptr::read_volatile(slot) };
    orig_out.store(prev, Ordering::Release);
    unsafe { std::ptr::write_volatile(slot, detour) };
    let mut _ign = 0u32;
    unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            old_prot,
            &mut _ign,
        )
    };
    true
}

unsafe extern "system" fn hook_create_file_w(
    lp_file_name: *const u16,
    dw_desired_access: u32,
    dw_share_mode: u32,
    lp_security_attributes: *mut c_void,
    dw_creation_disposition: u32,
    dw_flags_and_attributes: u32,
    h_template_file: *mut c_void,
) -> *mut c_void {
    if !lp_file_name.is_null() {
        let path = read_wide_z(lp_file_name);
        match bridge().open(&path, dw_desired_access, dw_flags_and_attributes) {
            Ok(Some(h)) => return h as *mut c_void,
            Err(e) => {
                unsafe { SetLastError(e) };
                return INVALID_HANDLE_VALUE;
            }
            Ok(None) => {}
        }
    }
    let orig: unsafe extern "system" fn(
        *const u16,
        u32,
        u32,
        *mut c_void,
        u32,
        u32,
        *mut c_void,
    ) -> *mut c_void = unsafe { std::mem::transmute(ORIG_CREATE_FILE_W.load(Ordering::Acquire)) };
    unsafe {
        orig(
            lp_file_name,
            dw_desired_access,
            dw_share_mode,
            lp_security_attributes,
            dw_creation_disposition,
            dw_flags_and_attributes,
            h_template_file,
        )
    }
}

unsafe extern "system" fn hook_read_file(
    h_file: *mut c_void,
    lp_buffer: *mut c_void,
    n_bytes: u32,
    lp_bytes_read: *mut u32,
    lp_overlapped: *mut Win32Overlapped,
) -> i32 {
    if is_virtual_handle(h_file) {
        if n_bytes > 0 && lp_buffer.is_null() {
            unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
            return 0;
        }
        let dst = if n_bytes == 0 {
            &mut [][..]
        } else {
            unsafe { std::slice::from_raw_parts_mut(lp_buffer.cast::<u8>(), n_bytes as usize) }
        };
        if !lp_overlapped.is_null() {
            let ov = unsafe { &mut *lp_overlapped };
            let offset = ov.byte_offset();
            return match bridge().read_at(h_file as usize, offset, dst) {
                Ok(Some(n)) => {
                    ov.internal = 0;
                    ov.internal_high = n;
                    if !lp_bytes_read.is_null() {
                        unsafe { *lp_bytes_read = n as u32 };
                    }
                    if !ov.h_event.is_null() {
                        unsafe { SetEvent(ov.h_event) };
                    }
                    1
                }
                Ok(None) => {
                    ov.internal = WIN32_STATUS_END_OF_FILE;
                    ov.internal_high = 0;
                    if !lp_bytes_read.is_null() {
                        unsafe { *lp_bytes_read = 0 };
                    }
                    if !ov.h_event.is_null() {
                        unsafe { SetEvent(ov.h_event) };
                    }
                    unsafe { SetLastError(WIN32_ERROR_HANDLE_EOF) };
                    0
                }
                Err(err) => {
                    ov.internal = WIN32_STATUS_UNSUCCESSFUL;
                    ov.internal_high = 0;
                    if !lp_bytes_read.is_null() {
                        unsafe { *lp_bytes_read = 0 };
                    }
                    unsafe { SetLastError(err) };
                    0
                }
            };
        }
        return match bridge().read_sync(h_file as usize, dst) {
            Ok(n) => {
                if !lp_bytes_read.is_null() {
                    unsafe { *lp_bytes_read = n as u32 };
                }
                1
            }
            Err(err) => {
                if !lp_bytes_read.is_null() {
                    unsafe { *lp_bytes_read = 0 };
                }
                unsafe { SetLastError(err) };
                0
            }
        };
    }
    let orig: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *mut u32,
        *mut Win32Overlapped,
    ) -> i32 = unsafe { std::mem::transmute(ORIG_READ_FILE.load(Ordering::Acquire)) };
    unsafe { orig(h_file, lp_buffer, n_bytes, lp_bytes_read, lp_overlapped) }
}

unsafe extern "system" fn hook_get_overlapped_result(
    h_file: *mut c_void,
    lp_overlapped: *mut Win32Overlapped,
    lp_bytes: *mut u32,
    b_wait: i32,
) -> i32 {
    if is_virtual_handle(h_file) {
        if lp_overlapped.is_null() || lp_bytes.is_null() {
            unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
            return 0;
        }
        let ov = unsafe { &*lp_overlapped };
        unsafe { *lp_bytes = ov.internal_high as u32 };
        if ov.internal == WIN32_STATUS_END_OF_FILE {
            unsafe { SetLastError(WIN32_ERROR_HANDLE_EOF) };
            return 0;
        }
        if ov.internal != 0 {
            unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
            return 0;
        }
        return 1;
    }
    let orig: unsafe extern "system" fn(*mut c_void, *mut Win32Overlapped, *mut u32, i32) -> i32 =
        unsafe { std::mem::transmute(ORIG_GET_OVERLAPPED_RESULT.load(Ordering::Acquire)) };
    unsafe { orig(h_file, lp_overlapped, lp_bytes, b_wait) }
}

unsafe extern "system" fn hook_get_file_size_ex(h_file: *mut c_void, lp_size: *mut i64) -> i32 {
    if is_virtual_handle(h_file) {
        if lp_size.is_null() {
            unsafe { SetLastError(WIN32_ERROR_INVALID_PARAMETER) };
            return 0;
        }
        return match bridge().file_size_for_handle(h_file as usize) {
            Ok(sz) => {
                unsafe { *lp_size = sz as i64 };
                1
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                0
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32 =
        unsafe { std::mem::transmute(ORIG_GET_FILE_SIZE_EX.load(Ordering::Acquire)) };
    unsafe { orig(h_file, lp_size) }
}

unsafe extern "system" fn hook_get_file_size(h_file: *mut c_void, lp_high: *mut u32) -> u32 {
    if is_virtual_handle(h_file) {
        return match bridge().file_size_for_handle(h_file as usize) {
            Ok(sz) => {
                if !lp_high.is_null() {
                    unsafe { *lp_high = (sz >> 32) as u32 };
                }
                unsafe { SetLastError(0) };
                (sz & 0xFFFF_FFFF) as u32
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                u32::MAX
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, *mut u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_GET_FILE_SIZE.load(Ordering::Acquire)) };
    unsafe { orig(h_file, lp_high) }
}

unsafe extern "system" fn hook_get_file_attributes_ex_w(
    lp_file_name: *const u16,
    level: u32,
    lp_info: *mut c_void,
) -> i32 {
    if level == 0 && !lp_file_name.is_null() && !lp_info.is_null() {
        let path = read_wide_z(lp_file_name);
        if let Some(res) = bridge().file_size_for_path(&path) {
            return match res {
                Ok(sz) => {
                    let ft = Win32FileTime {
                        dw_low_date_time: VIRTUAL_FILETIME_LOW,
                        dw_high_date_time: VIRTUAL_FILETIME_HIGH,
                    };
                    unsafe {
                        *(lp_info as *mut Win32FileAttributeData) = Win32FileAttributeData {
                            dw_file_attributes: WIN32_FILE_ATTRIBUTE_NORMAL,
                            ft_creation_time: ft,
                            ft_last_access_time: ft,
                            ft_last_write_time: ft,
                            n_file_size_high: (sz >> 32) as u32,
                            n_file_size_low: (sz & 0xFFFF_FFFF) as u32,
                        };
                    }
                    1
                }
                Err(e) => {
                    unsafe { SetLastError(e) };
                    0
                }
            };
        }
    }
    let orig: unsafe extern "system" fn(*const u16, u32, *mut c_void) -> i32 =
        unsafe { std::mem::transmute(ORIG_GET_FILE_ATTRIBUTES_EX_W.load(Ordering::Acquire)) };
    unsafe { orig(lp_file_name, level, lp_info) }
}

unsafe extern "system" fn hook_get_file_attributes_w(lp_file_name: *const u16) -> u32 {
    if !lp_file_name.is_null() {
        let path = read_wide_z(lp_file_name);
        if bridge().matches_path(&path) {
            return WIN32_FILE_ATTRIBUTE_NORMAL;
        }
    }
    let orig_addr = ORIG_GET_FILE_ATTRIBUTES_W.load(Ordering::Acquire);
    if orig_addr == 0 {
        return WIN32_INVALID_FILE_ATTRIBUTES;
    }
    let orig: unsafe extern "system" fn(*const u16) -> u32 = unsafe { std::mem::transmute(orig_addr) };
    unsafe { orig(lp_file_name) }
}

unsafe extern "system" fn hook_set_file_pointer_ex(
    h_file: *mut c_void,
    dist: i64,
    lp_new: *mut i64,
    method: u32,
) -> i32 {
    if is_virtual_handle(h_file) {
        return match bridge().seek(h_file as usize, dist, method) {
            Ok(pos) => {
                if !lp_new.is_null() {
                    unsafe { *lp_new = pos as i64 };
                }
                1
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                0
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, i64, *mut i64, u32) -> i32 =
        unsafe { std::mem::transmute(ORIG_SET_FILE_POINTER_EX.load(Ordering::Acquire)) };
    unsafe { orig(h_file, dist, lp_new, method) }
}

unsafe extern "system" fn hook_set_file_pointer(
    h_file: *mut c_void,
    dist_lo: i32,
    lp_dist_hi: *mut i32,
    method: u32,
) -> u32 {
    if is_virtual_handle(h_file) {
        let dist = if !lp_dist_hi.is_null() {
            let hi = unsafe { *lp_dist_hi } as i64;
            (hi << 32) | ((dist_lo as u32) as i64)
        } else {
            dist_lo as i64
        };
        return match bridge().seek(h_file as usize, dist, method) {
            Ok(pos) => {
                if !lp_dist_hi.is_null() {
                    unsafe { *lp_dist_hi = (pos >> 32) as i32 };
                }
                unsafe { SetLastError(0) };
                (pos & 0xFFFF_FFFF) as u32
            }
            Err(e) => {
                unsafe { SetLastError(e) };
                INVALID_SET_FILE_POINTER
            }
        };
    }
    let orig: unsafe extern "system" fn(*mut c_void, i32, *mut i32, u32) -> u32 =
        unsafe { std::mem::transmute(ORIG_SET_FILE_POINTER.load(Ordering::Acquire)) };
    unsafe { orig(h_file, dist_lo, lp_dist_hi, method) }
}

unsafe extern "system" fn hook_close_handle(h_object: *mut c_void) -> i32 {
    if is_virtual_handle(h_object) {
        if bridge().close(h_object as usize) {
            return 1;
        }
        unsafe { SetLastError(WIN32_ERROR_INVALID_HANDLE) };
        return 0;
    }
    let orig: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(ORIG_CLOSE_HANDLE.load(Ordering::Acquire)) };
    unsafe { orig(h_object) }
}

unsafe fn patch_exe_kernel32_iat(base: usize) -> usize {
    if base == 0 {
        return 0;
    }
    let dos_sig = unsafe { std::ptr::read_unaligned(base as *const u16) };
    if dos_sig != 0x5A4D {
        return 0;
    }
    let pe_off = unsafe { std::ptr::read_unaligned((base + 0x3C) as *const u32) } as usize;
    if pe_off == 0 || pe_off > 0x1000 {
        return 0;
    }
    if unsafe { std::ptr::read_unaligned((base + pe_off) as *const u32) } != 0x0000_4550 {
        return 0;
    }
    let opt = base + pe_off + 24;
    if unsafe { std::ptr::read_unaligned(opt as *const u16) } != 0x020B {
        return 0;
    }
    let imp_rva = unsafe { std::ptr::read_unaligned((opt + 112 + 8) as *const u32) } as usize;
    let imp_size = unsafe { std::ptr::read_unaligned((opt + 112 + 12) as *const u32) } as usize;
    if imp_rva == 0 || imp_size < 20 {
        return 0;
    }

    let mut patched = 0usize;
    let mut idx = 0usize;
    loop {
        let desc = base + imp_rva + idx * 20;
        let oft_rva = unsafe { std::ptr::read_unaligned(desc as *const u32) } as usize;
        let name_rva = unsafe { std::ptr::read_unaligned((desc + 12) as *const u32) } as usize;
        let ft_rva = unsafe { std::ptr::read_unaligned((desc + 16) as *const u32) } as usize;
        if oft_rva == 0 && name_rva == 0 && ft_rva == 0 {
            break;
        }
        idx += 1;

        let dll_name = unsafe { read_cstr((base + name_rva) as *const u8) };
        if !dll_name.eq_ignore_ascii_case("kernel32.dll") {
            continue;
        }

        let lookup_rva = if oft_rva != 0 { oft_rva } else { ft_rva };
        let mut j = 0usize;
        loop {
            let thunk = unsafe { std::ptr::read_unaligned((base + lookup_rva + j * 8) as *const u64) };
            if thunk == 0 {
                break;
            }
            let iat_slot = (base + ft_rva + j * 8) as *mut usize;
            j += 1;
            if (thunk & (1u64 << 63)) != 0 {
                continue;
            }
            let fn_name = unsafe { read_cstr((base + thunk as usize + 2) as *const u8) };
            let target: Option<(usize, &AtomicUsize)> = match fn_name {
                "CreateFileW" => Some((hook_create_file_w as *const () as usize, &ORIG_CREATE_FILE_W)),
                "ReadFile" => Some((hook_read_file as *const () as usize, &ORIG_READ_FILE)),
                "GetOverlappedResult" => Some((
                    hook_get_overlapped_result as *const () as usize,
                    &ORIG_GET_OVERLAPPED_RESULT,
                )),
                "GetFileSizeEx" => Some((hook_get_file_size_ex as *const () as usize, &ORIG_GET_FILE_SIZE_EX)),
                "GetFileSize" => Some((hook_get_file_size as *const () as usize, &ORIG_GET_FILE_SIZE)),
                "GetFileAttributesExW" => Some((
                    hook_get_file_attributes_ex_w as *const () as usize,
                    &ORIG_GET_FILE_ATTRIBUTES_EX_W,
                )),
                "GetFileAttributesW" => Some((
                    hook_get_file_attributes_w as *const () as usize,
                    &ORIG_GET_FILE_ATTRIBUTES_W,
                )),
                "SetFilePointerEx" => Some((
                    hook_set_file_pointer_ex as *const () as usize,
                    &ORIG_SET_FILE_POINTER_EX,
                )),
                "SetFilePointer" => Some((
                    hook_set_file_pointer as *const () as usize,
                    &ORIG_SET_FILE_POINTER,
                )),
                "CloseHandle" => Some((hook_close_handle as *const () as usize, &ORIG_CLOSE_HANDLE)),
                _ => None,
            };
            if let Some((detour, orig_slot)) = target {
                if unsafe { patch_iat_slot(iat_slot, detour, orig_slot) } {
                    patched += 1;
                }
            }
        }
    }
    patched
}

/// Loader-lock safe: installs the permanent `KERNEL32.dll` IAT hooks in `ArkAscended.exe`
/// when `ASA_VIRTUAL_UCAS_URL` OR a valid sibling `<exe_dir>/ark-stream.json` (`stream_enabled: true`)
/// enables streaming. Zero threads, zero Winsock/network calls, zero `CreateProcess` under loader lock!
/// Open handles then survive every payload hot-reload.
pub fn ensure_iat_installed_in_dllmain() {
    let exe_dir = crate::exe_dir();
    let startup = match resolve_startup_from_env_and_dir(&exe_dir, |k| std::env::var(k).ok()) {
        Ok(Some(s)) => s,
        Ok(None) => return, // Neither env nor ark-stream.json enables streaming: zero overhead.
        Err(_) => return,   // Fail-closed on malformed ark-stream.json or stream_enabled=false.
    };
    if IAT_INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let targets: Vec<VirtualFileTarget> = startup
        .targets
        .into_iter()
        .map(|(fname, http_path, sz)| VirtualFileTarget::new(fname, http_path, sz))
        .collect();
    bridge().configure_targets(targets);
    if let Ok(mut sc) = bridge().stream_config.write() {
        *sc = startup.stream_config;
    }
    let exe_base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let count = unsafe { patch_exe_kernel32_iat(exe_base) };
    HOOKED_SLOTS.store(count, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_cas::{CAS_BIN_INDEX_FILENAME, CAS_BIN_MAGIC, CAS_BIN_VERSION, TOC_MAGIC};
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::thread;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "asa_vucas_bridge_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fnv1a_64(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        h
    }

    fn build_synthetic_utoc(blocks: &[(u64, u32)]) -> Vec<u8> {
        let mut hdr = vec![0u8; 144];
        hdr[0..16].copy_from_slice(TOC_MAGIC);
        hdr[16] = 8;
        hdr[20..24].copy_from_slice(&144u32.to_le_bytes());
        hdr[28..32].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
        hdr[32..36].copy_from_slice(&12u32.to_le_bytes());
        hdr[44..48].copy_from_slice(&65536u32.to_le_bytes());
        let mut out = hdr;
        for &(off, sz) in blocks {
            let mut rec = [0u8; 12];
            rec[0] = (off & 0xFF) as u8;
            rec[1] = ((off >> 8) & 0xFF) as u8;
            rec[2] = ((off >> 16) & 0xFF) as u8;
            rec[3] = ((off >> 24) & 0xFF) as u8;
            rec[4] = ((off >> 32) & 0xFF) as u8;
            rec[5] = (sz & 0xFF) as u8;
            rec[6] = ((sz >> 8) & 0xFF) as u8;
            rec[7] = ((sz >> 16) & 0xFF) as u8;
            rec[8] = (sz & 0xFF) as u8;
            rec[9] = ((sz >> 8) & 0xFF) as u8;
            rec[10] = ((sz >> 16) & 0xFF) as u8;
            out.extend_from_slice(&rec);
        }
        out
    }

    fn encode_multi_container_bin_index(
        cas_filename: &str,
        containers: &[&str],
        write_cursor: u64,
        entries: &[(u32, u32, u32, u64)], // (cid, block_idx, size_bytes, disk_offset)
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(CAS_BIN_MAGIC);
        buf.extend_from_slice(&CAS_BIN_VERSION.to_le_bytes());
        buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        buf.extend_from_slice(&1u64.to_le_bytes());
        buf.extend_from_slice(&write_cursor.to_le_bytes());
        buf.extend_from_slice(&(cas_filename.len() as u32).to_le_bytes());
        buf.extend_from_slice(cas_filename.as_bytes());
        buf.extend_from_slice(&(containers.len() as u32).to_le_bytes());
        for c in containers {
            buf.extend_from_slice(&(c.len() as u32).to_le_bytes());
            buf.extend_from_slice(c.as_bytes());
        }
        for &(cid, bi, sz, off) in entries {
            buf.extend_from_slice(&cid.to_le_bytes());
            buf.extend_from_slice(&bi.to_le_bytes());
            buf.extend_from_slice(&sz.to_le_bytes());
            buf.extend_from_slice(&off.to_le_bytes());
        }
        let h = fnv1a_64(&buf);
        buf.extend_from_slice(&h.to_le_bytes());
        buf
    }

    #[test]
    fn target_offset_and_probe_hint_multiplexing_keeps_target0_legacy_compatible() {
        // Target 0 must preserve exact raw offset and probe hint 0 for legacy callbacks.
        assert_eq!(encode_target_offset(0, 0x000D_BFF0_1234), 0x000D_BFF0_1234);
        assert_eq!(decode_target_offset(0x000D_BFF0_1234), (0, 0x000D_BFF0_1234));
        assert_eq!(encode_probe_target_hint(0), 0);
        assert_eq!(decode_probe_target_hint(0), 0);

        // Targets 1..=255 round-trip >4 GiB 64-bit offsets cleanly.
        for tidx in [1u8, 2, 3, 4, 255] {
            let off = (12u64 << 32) + 0x1234_5678;
            let enc = encode_target_offset(tidx, off);
            assert_eq!(decode_target_offset(enc), (tidx, off));
            let hint = encode_probe_target_hint(tidx);
            assert_eq!(decode_probe_target_hint(hint), tidx);
        }
    }

    #[test]
    fn multi_container_handle_slot_isolation_and_routing_across_ucas_and_pak() {
        struct MultiReader {
            sizes: [u64; 4],
            tags: [u8; 4],
        }
        unsafe extern "C" fn read_cb(
            ctx: *mut c_void,
            encoded_offset: u64,
            dst: *mut u8,
            len: usize,
            out_read: *mut usize,
        ) -> i32 {
            let r = unsafe { &*(ctx as *const MultiReader) };
            let (tidx, off) = decode_target_offset(encoded_offset);
            let sz = r.sizes[tidx as usize];
            if off >= sz {
                unsafe { *out_read = 0 };
                return 1;
            }
            let avail = len.min((sz - off) as usize);
            let slice = unsafe { std::slice::from_raw_parts_mut(dst, avail) };
            let tag = r.tags[tidx as usize];
            for (i, b) in slice.iter_mut().enumerate() {
                *b = tag ^ (((off + i as u64) & 0xFF) as u8);
            }
            unsafe { *out_read = avail };
            0
        }
        unsafe extern "C" fn probe_cb(ctx: *mut c_void, out_size: *mut u64) -> i32 {
            let r = unsafe { &*(ctx as *const MultiReader) };
            let tidx = decode_probe_target_hint(unsafe { *out_size });
            unsafe { *out_size = r.sizes[tidx as usize] };
            0
        }

        let bridge = PersistentVucasBridge::new_multi(vec![
            VirtualFileTarget::from_filename("pakchunk0-Windows.ucas".into(), 0),
            VirtualFileTarget::from_filename("pakchunk98-Windows.ucas".into(), 0),
            VirtualFileTarget::from_filename("pakchunk99-Windows.ucas".into(), 0),
            VirtualFileTarget::from_filename("pakchunk0-Windows.pak".into(), 0),
        ]);
        let rdr = Box::new(MultiReader {
            sizes: [24_430_478_336, 28_836_416, 59_049_790_432, 1_619_996_098],
            tags: [0x10, 0x20, 0x30, 0x40],
        });
        bridge.set_reader(
            (&*rdr as *const MultiReader) as *mut c_void,
            Some(read_cb),
            Some(probe_cb),
        );

        let h0 = bridge
            .open(r"\\?\C:\Paks\pakchunk0-Windows.ucas", 0x8000_0000, 0)
            .unwrap()
            .unwrap();
        let h98 = bridge
            .open(r"C:/Paks/PAKCHUNK98-WINDOWS.UCAS", 0x8000_0000, 0)
            .unwrap()
            .unwrap();
        let h99 = bridge
            .open(r"C:\Paks\pakchunk99-Windows.ucas", 0x8000_0000, 0)
            .unwrap()
            .unwrap();
        let hpak = bridge
            .open(r"C:\Paks\pakchunk0-Windows.pak", 0x8000_0000, 0)
            .unwrap()
            .unwrap();

        // Non-virtual files (e.g. global.ucas and .utoc) must pass through untouched!
        assert_eq!(bridge.open(r"C:\Paks\global.ucas", 0x8000_0000, 0).unwrap(), None);
        assert_eq!(
            bridge
                .open(r"C:\Paks\pakchunk0-Windows.utoc", 0x8000_0000, 0)
                .unwrap(),
            None
        );

        assert_eq!(bridge.handle_target_idx(h0), Some(0));
        assert_eq!(bridge.handle_target_idx(h98), Some(1));
        assert_eq!(bridge.handle_target_idx(h99), Some(2));
        assert_eq!(bridge.handle_target_idx(hpak), Some(3));

        // Per-handle & per-path file sizes resolve independently!
        assert_eq!(bridge.file_size_for_handle(h0).unwrap(), 24_430_478_336);
        assert_eq!(bridge.file_size_for_handle(h98).unwrap(), 28_836_416);
        assert_eq!(bridge.file_size_for_handle(h99).unwrap(), 59_049_790_432);
        assert_eq!(bridge.file_size_for_handle(hpak).unwrap(), 1_619_996_098);
        assert_eq!(
            bridge
                .file_size_for_path(r"C:\Paks\pakchunk0-Windows.pak")
                .unwrap()
                .unwrap(),
            1_619_996_098
        );

        // Interleaved reads & FILE_END seeks stay 100% isolated per target!
        let mut b0 = [0u8; 32];
        let mut b98 = [0u8; 32];
        let mut b99 = [0u8; 32];
        let mut bpak = [0u8; 32];
        assert_eq!(bridge.read_at(h0, 0x1_0000_0100, &mut b0).unwrap(), Some(32));
        assert_eq!(bridge.read_at(h98, 4096, &mut b98).unwrap(), Some(32));
        assert_eq!(bridge.read_at(h99, 0x5_0000_0200, &mut b99).unwrap(), Some(32));
        assert_eq!(bridge.read_at(hpak, 1024, &mut bpak).unwrap(), Some(32));
        assert_eq!(b0[0], 0x10);
        assert_eq!(b98[0], 0x20);
        assert_eq!(b99[0], 0x30);
        assert_eq!(bpak[0], 0x40);

        // FILE_END seek on pakchunk0-Windows.pak uses pak's size, not pakchunk0.ucas's size!
        assert_eq!(
            bridge.seek(hpak, -16, WIN32_FILE_END).unwrap(),
            1_619_996_098 - 16
        );
        let mut tail = [0u8; 64];
        assert_eq!(bridge.read_sync(hpak, &mut tail).unwrap(), 16);

        assert!(bridge.close(h0));
        assert!(bridge.close(h98));
        assert!(bridge.close(h99));
        assert!(bridge.close(hpak));
        assert_eq!(bridge.open_handle_count(), 0);
    }

    #[test]
    fn multi_container_local_cas_serves_distinct_ucas_from_shared_asacas01_index() {
        let dir = temp_dir("multi_cas");
        let paks_dir = dir.join("Paks");
        let cache_dir = dir.join("cache");
        std::fs::create_dir_all(&paks_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let utoc0 = build_synthetic_utoc(&[(0, 4096)]);
        let utoc99 = build_synthetic_utoc(&[(0, 4096)]);
        std::fs::write(paks_dir.join("pakchunk0-Windows.utoc"), &utoc0).unwrap();
        std::fs::write(paks_dir.join("pakchunk99-Windows.utoc"), &utoc99).unwrap();

        let blk0 = vec![0xA5u8; 4096];
        let blk99 = vec![0x5Au8; 4096];
        let mut cas = Vec::new();
        cas.extend_from_slice(&blk0);
        cas.extend_from_slice(&blk99);
        std::fs::write(cache_dir.join("blocks.cas"), &cas).unwrap();

        let idx = encode_multi_container_bin_index(
            "blocks.cas",
            &["pakchunk0-Windows", "pakchunk99-Windows"],
            cas.len() as u64,
            &[(0, 0, 4096, 0), (1, 0, 4096, 4096)],
        );
        std::fs::write(cache_dir.join(CAS_BIN_INDEX_FILENAME), &idx).unwrap();

        let bridge = PersistentVucasBridge::new_multi(vec![
            VirtualFileTarget::from_filename("pakchunk0-Windows.ucas".into(), 0),
            VirtualFileTarget::from_filename("pakchunk99-Windows.ucas".into(), 0),
            VirtualFileTarget::from_filename("pakchunk0-Windows.pak".into(), 0),
        ]);
        // Only the two `.ucas` targets attach LocalCasReader (`.pak` cleanly skipped).
        assert_eq!(bridge.init_local_cas_for_dir(&cache_dir, &paks_dir), 2);

        let h0 = bridge.open("pakchunk0-Windows.ucas", 0x8000_0000, 0).unwrap().unwrap();
        let h99 = bridge.open("pakchunk99-Windows.ucas", 0x8000_0000, 0).unwrap().unwrap();

        let mut out0 = vec![0u8; 512];
        let mut out99 = vec![0u8; 512];
        assert_eq!(bridge.read_at(h0, 128, &mut out0).unwrap(), Some(512));
        assert_eq!(bridge.read_at(h99, 128, &mut out99).unwrap(), Some(512));
        assert!(out0.iter().all(|&b| b == 0xA5));
        assert!(out99.iter().all(|&b| b == 0x5A));

        let stats = bridge.cas_stats();
        assert_eq!(stats.cas_direct_hits, 2);
        assert_eq!(stats.http_fallback_reads, 0);
        assert_eq!(stats.cas_resident_blocks, 2);

        bridge.clear_local_cas();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sibling_ark_stream_json_discovery_and_fail_closed_validation() {
        let dir = temp_dir("ark_stream_json");
        let no_env = |_: &str| -> Option<String> { None };

        // 1. Neither env nor ark-stream.json -> Ok(None) (zero overhead!)
        assert!(resolve_startup_from_env_and_dir(&dir, no_env).unwrap().is_none());

        // 2. Valid multi-container sibling ark-stream.json -> resolves all 5 targets & listen_addr!
        let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
        std::fs::write(
            &cfg_path,
            r#"{
                "schema_version": 1,
                "stream_enabled": true,
                "origin_url": "http://127.0.0.1:8088",
                "listen_addr": "0.0.0.0:18799",
                "virtual_containers": [
                    "pakchunk0-Windows.ucas",
                    "pakchunk0optional-Windows.ucas",
                    "pakchunk98-Windows.ucas",
                    "pakchunk99-Windows.ucas",
                    "pakchunk0-Windows.pak"
                ]
            }"#,
        )
        .unwrap();
        let resolved = resolve_startup_from_env_and_dir(&dir, no_env)
            .unwrap()
            .expect("should enable from ark-stream.json");
        assert_eq!(resolved.targets.len(), 5);
        assert_eq!(resolved.targets[0].0, "pakchunk0-Windows.ucas");
        assert_eq!(resolved.targets[0].1, "/ucas/pakchunk0-Windows.ucas");
        assert_eq!(resolved.targets[4].0, "pakchunk0-Windows.pak");
        assert_eq!(resolved.targets[4].1, "/file/pakchunk0-Windows.pak");
        let sc = resolved.stream_config.unwrap();
        // Wildcard 0.0.0.0 normalizes cleanly to 127.0.0.1 for client connect!
        assert_eq!(sc.listen_addr, "127.0.0.1:18799".parse::<SocketAddr>().unwrap());

        // 3. Fail-closed on stream_enabled: false
        std::fs::write(
            &cfg_path,
            r#"{"schema_version": 1, "stream_enabled": false, "origin_url": "http://127.0.0.1:8088"}"#,
        )
        .unwrap();
        assert!(resolve_startup_from_env_and_dir(&dir, no_env).is_err());

        // 4. Fail-closed on malformed JSON / unsupported schema_version / non-object root / bad field types
        for bad in [
            "",
            "{not json",
            "[]",
            r#"{"schema_version": 2, "origin_url": "http://127.0.0.1:8088"}"#,
            r#"{"schema_version": 1, "origin_url": "ftp://bad"}"#,
            r#"{"schema_version": 1, "origin_url": "http://127.0.0.1:8088", "virtual_containers": "not-an-array"}"#,
            r#"{"schema_version": 1, "origin_url": "http://127.0.0.1:8088", "listen_addr": "bad-addr"}"#,
        ] {
            std::fs::write(&cfg_path, bad).unwrap();
            assert!(
                resolve_startup_from_env_and_dir(&dir, no_env).is_err(),
                "must fail closed on malformed ark-stream.json: {bad}"
            );
        }

        // 5. Legacy single-container env mode works independently of ark-stream.json!
        let mut env = HashMap::new();
        env.insert(
            "ASA_VIRTUAL_UCAS_URL",
            "http://127.0.0.1:8088/ucas/pakchunk99-Windows".to_string(),
        );
        env.insert("ASA_VIRTUAL_UCAS_SIZE", "59049790432".to_string());
        let legacy = resolve_startup_from_env_and_dir(&dir, |k| env.get(k).cloned())
            .unwrap()
            .unwrap();
        assert_eq!(legacy.targets.len(), 1);
        assert_eq!(legacy.targets[0].0, "pakchunk99-Windows.ucas");
        assert_eq!(legacy.targets[0].2, 59_049_790_432);
        assert!(legacy.stream_config.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn health_probe_and_background_daemon_gate_reuse_healthy_listener_and_fail_closed_on_missing_exe() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        listener.set_nonblocking(true).unwrap();

        let srv = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut writer = stream.try_clone().unwrap();
                        let mut reader = BufReader::new(stream);
                        let mut line = String::new();
                        while reader.read_line(&mut line).unwrap_or(0) > 0 {
                            if line == "\r\n" || line == "\n" {
                                break;
                            }
                            line.clear();
                        }
                        let body = r#"{"ok":true,"service":"asa-client-stream","pid":42}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = writer.write_all(resp.as_bytes());
                        let _ = writer.flush();
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        assert!(probe_daemon_health(addr, Duration::from_millis(250)).unwrap());

        // Background gate immediately detects existing healthy daemon without spawning a duplicate!
        let gate = DaemonReadyGate::spawn_background(
            DaemonAutoSpawnConfig {
                config_path: PathBuf::from("nonexistent.json"),
                daemon_exe: PathBuf::from("nonexistent-asa-client-stream.exe"),
                listen_addr: addr,
                expected_origin_url: "http://127.0.0.1:8088".into(),
            },
            std::process::id(),
            Duration::from_secs(2),
        );
        assert_eq!(
            gate.wait_ready(Duration::from_secs(2)).unwrap(),
            DaemonEnsureOutcome::AlreadyRunning
        );

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        let _ = srv.join();

        // When no daemon is listening and binary is missing, fail closed immediately!
        let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);
        let fail_gate = DaemonReadyGate::spawn_background(
            DaemonAutoSpawnConfig {
                config_path: PathBuf::from("ark-stream.json"),
                daemon_exe: PathBuf::from("definitely_missing_asa_client_stream.exe"),
                listen_addr: dead_addr,
                expected_origin_url: "http://127.0.0.1:8088".into(),
            },
            std::process::id(),
            Duration::from_secs(1),
        );
        let err = fail_gate.wait_ready(Duration::from_secs(2)).unwrap_err();
        assert!(err.contains("not found"), "unexpected err: {err}");
    }

    #[test]
    fn daemon_autospawn_fails_closed_fast_on_premature_child_exit_and_unrelated_http_service() {
        // 1. Real OS Command::spawn against a process that exits non-zero on `--from-config`
        //    (current test binary!) must fail closed immediately via `try_wait()`, NOT wait out the 5 s timeout!
        let dead_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);

        let t0 = Instant::now();
        let err = ensure_stream_daemon(
            &DaemonAutoSpawnConfig {
                config_path: PathBuf::from("ark-stream.json"),
                daemon_exe: std::env::current_exe().unwrap(),
                listen_addr: dead_addr,
                expected_origin_url: "http://127.0.0.1:8088".into(),
            },
            std::process::id(),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            err.contains("exited prematurely"),
            "expected premature exit diagnostic, got: {err}"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "must fail fast on child exit instead of waiting out 5 s timeout (took {:?})",
            t0.elapsed()
        );

        // 2. Unrelated HTTP service returning 200 HTML on /health must be rejected (fail closed!).
        let bad_srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad_addr = bad_srv.local_addr().unwrap();
        let j = thread::spawn(move || {
            if let Ok((stream, _)) = bad_srv.accept() {
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let _ = writer.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<html></html>",
                );
                let _ = writer.flush();
            }
        });
        let health_err = probe_daemon_health(bad_addr, Duration::from_millis(500)).unwrap_err();
        assert!(
            health_err.contains("non-JSON"),
            "expected non-JSON rejection, got: {health_err}"
        );
        let _ = j.join();
    }
}

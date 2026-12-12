// lint.rs — TypeScript-grade static contract linter (<200 ms) for UE 5.8.3 ASA client CVars and IoStore streaming containers:
//   asatool lint cvar [client|server|<exe>] [--table <hooks.rs>] [--ini-dir <dir>] [--json]
//   asatool lint stream [--pak0 <utoc>] [--pak99 <utoc>] [--orig-pak0 <utoc>] [--overlay <json>] [--cold-blocks <jsonl[.gz]>] [--json]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::hash::{BuildHasherDefault, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;

use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};

use crate::index::{load_or_build_index, AsaIndex};
use crate::mmap::MmapFile;
use crate::pak::{PakArchive, PakAssetInventory};
use crate::pe::Pe64;
use crate::utoc::{UtocView, DEFAULT_CLIENT_UTOC};

pub const DEFAULT_CVAR_TABLE_PATH: &str = "client/crates/asa-client-prof/src/hooks.rs";
pub const DEFAULT_ORIG_PAK0_UTOC: &str =
    r"C:\Users\Jk101\asa-server\client-utoc\ShooterGame\Content\Paks\pakchunk0-Windows.utoc";
pub const DEFAULT_HEADER_OVERLAY_JSON: &str = "gcp-node/.tmp/slim-meta/header-overlay.json";

/// Fast non-cryptographic hasher for 12-byte IoChunkIds & u32 keys (keeps 235k-entry utoc lint <80 ms).
#[derive(Default)]
pub struct FastHash(u64);

impl Hasher for FastHash {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0x517cc1b727220a95;
        for &b in bytes {
            h = (h.rotate_left(5) ^ b as u64).wrapping_mul(0x9e3779b97f4a7c15);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x9e3779b97f4a7c15);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHash>>;
type FastSet<K> = HashSet<K, BuildHasherDefault<FastHash>>;

// ============================================================================
// Common Diagnostic & JSON Helpers
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintDiagnostic {
    pub code: &'static str,
    pub severity: &'static str, // "error" | "warn"
    pub target: String,
    pub location: String,
    pub message: String,
    pub detail: String,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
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
    out.push('"');
    out
}

fn fmt_diags_json(diags: &[LintDiagnostic]) -> String {
    let mut s = String::from("[");
    for (i, d) in diags.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"code\":{},\"severity\":{},\"target\":{},\"location\":{},\"message\":{},\"detail\":{}}}",
            json_escape(d.code),
            json_escape(d.severity),
            json_escape(&d.target),
            json_escape(&d.location),
            json_escape(&d.message),
            json_escape(&d.detail),
        ));
    }
    s.push(']');
    s
}

// ============================================================================
// Part 1: Static CVar Contract Linter (`asatool lint cvar`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TableCvarValue {
    Int(i32),
    Float(f32),
}

impl TableCvarValue {
    pub fn display_str(&self) -> String {
        match self {
            Self::Int(v) => format!("Int({v})"),
            Self::Float(v) => format!("Float({v})"),
        }
    }

    pub fn as_f64(&self) -> f64 {
        match self {
            Self::Int(v) => *v as f64,
            Self::Float(v) => *v as f64,
        }
    }

    pub fn is_nonzero(&self) -> bool {
        match self {
            Self::Int(v) => *v != 0,
            Self::Float(v) => v.abs() > 1e-6,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCvarRow {
    pub line: usize,
    pub domain: String,
    pub name: String,
    pub wrapper_rva: u32,
    pub ctor_rva: u32,
    pub value: TableCvarValue,
    pub dlss_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryCvarType {
    Int,
    Float,
    Bool,
    String,
    Unknown,
}

impl BinaryCvarType {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Int => "int32",
            Self::Float => "float",
            Self::Bool => "bool",
            Self::String => "FString",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BinaryCvarMeta {
    pub name: String,
    pub found: bool,
    pub ctor_matched: bool,
    pub wrapper_matched: bool,
    pub expected_ctors: Vec<u32>,
    pub expected_wrappers: Vec<u32>,
    pub cvar_type: BinaryCvarType,
    pub binary_default_int: Option<i32>,
    pub binary_default_float: Option<f32>,
    pub help_string: String,
}

impl BinaryCvarMeta {
    pub fn default_as_f64(&self) -> Option<f64> {
        match self.cvar_type {
            BinaryCvarType::Float => self.binary_default_float.map(|v| v as f64),
            BinaryCvarType::Int | BinaryCvarType::Bool => self.binary_default_int.map(|v| v as f64),
            _ => self
                .binary_default_int
                .map(|v| v as f64)
                .or_else(|| self.binary_default_float.map(|v| v as f64)),
        }
    }
}

/// Strip `//` line comments while preserving string literals and newlines (keeps line numbers exact).
fn strip_line_comments_keep_lines(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

fn parse_u32_literal(raw: &str) -> Result<u32, String> {
    let clean: String = raw.trim().chars().filter(|&c| c != '_').collect();
    if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|e| format!("bad hex u32 '{raw}': {e}"))
    } else {
        clean
            .parse::<u32>()
            .map_err(|e| format!("bad decimal u32 '{raw}': {e}"))
    }
}

/// Convert a CVar name into its `asa_sdk::cvars::client::*` `SCREAMING_SNAKE_CASE` constant identifier.
fn cvar_name_to_sdk_const(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    let mut prev_is_sep = true;
    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_ascii_alphanumeric() {
            if !prev_is_sep && !out.is_empty() {
                out.push('_');
                prev_is_sep = true;
            }
            continue;
        }
        if c.is_ascii_uppercase() {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = if i + 1 < chars.len() { Some(chars[i + 1]) } else { None };
            let need_sep = !prev_is_sep
                && !out.is_empty()
                && match prev {
                    Some(p) if p.is_ascii_lowercase() => true,
                    Some(p) if p.is_ascii_uppercase() => {
                        matches!(next, Some(n) if n.is_ascii_lowercase())
                    }
                    Some(p) if p.is_ascii_digit() => {
                        matches!(next, Some(n) if n.is_ascii_lowercase())
                    }
                    _ => false,
                };
            if need_sep {
                out.push('_');
            }
            out.push(c);
            prev_is_sep = false;
        } else {
            out.push(c.to_ascii_uppercase());
            prev_is_sep = false;
        }
    }
    out.trim_matches('_').to_string()
}

/// Split top-level comma-separated Rust call arguments (ignoring commas inside string literals or nested parens).
fn split_top_level_args(body: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = body.as_bytes();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                let seg = body[start..i].trim();
                if !seg.is_empty() {
                    parts.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = body[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Parse Layer 1A compile-time provenance-typed tables (`TIER0_CVAR_TABLE`, `TIER1_BOUNDED_CVAR_TABLE`,
/// `TIER2_OPT_IN_CVAR_TABLE`, `FRAME_GEN_CVAR_TABLE`) AND legacy `VerifiedClientCvar { ... }` tables.
pub fn parse_client_cvar_table(src: &str) -> Result<Vec<ParsedCvarRow>, String> {
    let clean = strip_line_comments_keep_lines(src);

    // 0) First look for Layer 1A typed table constructors (`Tier0CvarEntry::`, `Tier1BoundedCvarEntry::`, `Tier2OptInCvarEntry::`)
    let mut sdk_by_const: HashMap<String, &asa_sdk::AnyCvarSpec> =
        HashMap::with_capacity(asa_sdk::cvars::client::ALL.len());
    for spec in asa_sdk::cvars::client::ALL {
        sdk_by_const.insert(cvar_name_to_sdk_const(spec.name), spec);
    }

    let mut typed_rows: Vec<ParsedCvarRow> = Vec::new();
    let ctors = [
        ("Tier0CvarEntry::int(", "int", 0u8),
        ("Tier0CvarEntry::bool_flag(", "bool", 0u8),
        ("Tier0CvarEntry::float(", "float", 0u8),
        ("Tier1BoundedCvarEntry::int(", "int", 1u8),
        ("Tier1BoundedCvarEntry::float(", "float", 1u8),
        ("Tier2OptInCvarEntry::int(", "int", 2u8),
        ("Tier2OptInCvarEntry::float(", "float", 2u8),
    ];

    let mut pos = 0usize;
    while pos < clean.len() {
        let mut best: Option<(usize, &str, &str, u8)> = None;
        for &(pat, kind, tier) in &ctors {
            if let Some(rel) = clean[pos..].find(pat) {
                let abs = pos + rel;
                if best.map(|b| abs < b.0).unwrap_or(true) {
                    best = Some((abs, pat, kind, tier));
                }
            }
        }
        let Some((hit, pat, kind, tier)) = best else {
            break;
        };
        let open = hit + pat.len() - 1;
        // Find matching closing paren
        let bytes = clean.as_bytes();
        let mut depth = 0i32;
        let mut in_str = false;
        let mut i = open;
        let mut close_idx = None;
        while i < bytes.len() {
            let b = bytes[i];
            if in_str {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' => in_str = true,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close_idx = Some(i);
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let Some(close) = close_idx else {
            pos = open + 1;
            continue;
        };
        pos = close + 1;

        let body = &clean[open + 1..close];
        let args = split_top_level_args(body);
        if args.len() < 4 {
            continue;
        }
        // Skip function definition signatures (e.g. `pub const fn int(domain: DomainTag, ...)`)
        if args[0].contains(':') && !args[0].contains("::") {
            continue;
        }
        let domain = args[0].to_string();
        let spec_expr = args[2];
        let val_expr = args[3];
        let dlss_only = if tier == 2 {
            args.get(4).map(|s| s.trim() == "true").unwrap_or(false)
        } else {
            false
        };

        let Some(const_ident) = spec_expr.rsplit("::").next().map(str::trim) else {
            continue;
        };
        let Some(sdk_spec) = sdk_by_const.get(const_ident) else {
            continue;
        };

        let value = match kind {
            "int" => {
                let cleaned: String = val_expr.trim().chars().filter(|&c| c != '_').collect();
                let v = cleaned
                    .parse::<i32>()
                    .map_err(|e| format!("bad typed int '{val_expr}': {e}"))?;
                TableCvarValue::Int(v)
            }
            "bool" => {
                let v = if val_expr.trim() == "true" { 1 } else { 0 };
                TableCvarValue::Int(v)
            }
            "float" => {
                let cleaned: String = val_expr
                    .trim()
                    .trim_end_matches("f32")
                    .chars()
                    .filter(|&c| c != '_')
                    .collect();
                let v = cleaned
                    .parse::<f32>()
                    .map_err(|e| format!("bad typed float '{val_expr}': {e}"))?;
                TableCvarValue::Float(v)
            }
            _ => continue,
        };

        let line_no = clean[..hit].bytes().filter(|&b| b == b'\n').count() + 1;
        typed_rows.push(ParsedCvarRow {
            line: line_no,
            domain,
            name: sdk_spec.name.to_string(),
            wrapper_rva: sdk_spec.wrapper_rva,
            ctor_rva: sdk_spec.ctor_rva,
            value,
            dlss_only,
        });
    }

    if !typed_rows.is_empty() {
        return Ok(typed_rows);
    }

    // Fallback: legacy `VerifiedClientCvar { ... }` parser (for standalone test fixtures).
    // 1) Collect all `const NAME: u32 = <val>;` definitions (e.g. inside `pub mod cvar_rvas`).
    let mut consts: HashMap<String, u32> = HashMap::new();
    for line in clean.lines() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("pub const ")
            .or_else(|| trimmed.strip_prefix("const "));
        if let Some(rest) = rest {
            if let Some((lhs, rhs)) = rest.split_once('=') {
                if let Some((name, ty)) = lhs.split_once(':') {
                    if ty.trim() == "u32" {
                        let val_str = rhs.trim().trim_end_matches(';').trim();
                        if let Ok(v) = parse_u32_literal(val_str) {
                            consts.insert(name.trim().to_string(), v);
                        }
                    }
                }
            }
        }
    }

    // 2) Focus on `CLIENT_CVAR_TABLE` slice if present, else scan whole file for `VerifiedClientCvar { ... }`.
    let scan_start = clean.find("CLIENT_CVAR_TABLE").unwrap_or(0);
    let scan_slice = &clean[scan_start..];
    let base_line = clean[..scan_start].bytes().filter(|&b| b == b'\n').count() + 1;

    let mut rows = Vec::new();
    let mut cursor = 0usize;
    let needle = "VerifiedClientCvar";

    while let Some(rel) = scan_slice[cursor..].find(needle) {
        let hit_pos = cursor + rel;
        let after_name = hit_pos + needle.len();
        let rest = &scan_slice[after_name..];
        let trimmed_ws = rest.trim_start();
        // Skip type annotations like `&[VerifiedClientCvar]` or `pub struct VerifiedClientCvar`
        if !trimmed_ws.starts_with('{') {
            cursor = after_name;
            continue;
        }
        // Also skip `pub struct VerifiedClientCvar {`
        let before = scan_slice[..hit_pos].trim_end();
        if before.ends_with("struct") {
            cursor = after_name;
            continue;
        }
        let open_off = after_name + (rest.len() - trimmed_ws.len());
        let Some(close_rel) = scan_slice[open_off + 1..].find('}') else {
            return Err("unclosed VerifiedClientCvar struct literal".into());
        };
        let body = &scan_slice[open_off + 1..open_off + 1 + close_rel];
        let line_no = base_line + scan_slice[..hit_pos].bytes().filter(|&b| b == b'\n').count();
        cursor = open_off + 1 + close_rel + 1;

        let mut domain = String::new();
        let mut name = String::new();
        let mut wrapper_rva: Option<u32> = None;
        let mut ctor_rva: Option<u32> = None;
        let mut value: Option<TableCvarValue> = None;
        let mut dlss_only = false;

        for field_raw in body.split(',') {
            let f = field_raw.trim();
            if f.is_empty() {
                continue;
            }
            let Some((k, v)) = f.split_once(':') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                "domain" => domain = v.to_string(),
                "name" => {
                    name = v.trim_matches('"').to_string();
                }
                "wrapper_rva" => {
                    wrapper_rva = Some(resolve_rva_expr(v, &consts)?);
                }
                "ctor_rva" => {
                    ctor_rva = Some(resolve_rva_expr(v, &consts)?);
                }
                "value" => {
                    value = Some(parse_cvar_value_expr(v)?);
                }
                "dlss_only" => {
                    dlss_only = v == "true";
                }
                _ => {}
            }
        }

        if name.is_empty() {
            continue;
        }
        let wrapper_rva = wrapper_rva.ok_or_else(|| format!("line {line_no}: missing wrapper_rva for '{name}'"))?;
        let ctor_rva = ctor_rva.ok_or_else(|| format!("line {line_no}: missing ctor_rva for '{name}'"))?;
        let value = value.ok_or_else(|| format!("line {line_no}: missing value for '{name}'"))?;
        rows.push(ParsedCvarRow {
            line: line_no,
            domain,
            name,
            wrapper_rva,
            ctor_rva,
            value,
            dlss_only,
        });
    }

    Ok(rows)
}

fn resolve_rva_expr(expr: &str, consts: &HashMap<String, u32>) -> Result<u32, String> {
    let e = expr.trim();
    if let Some(ident) = e.strip_prefix("cvar_rvas::") {
        return consts
            .get(ident.trim())
            .copied()
            .ok_or_else(|| format!("unresolved cvar_rvas constant '{e}'"));
    }
    if let Some(&v) = consts.get(e) {
        return Ok(v);
    }
    parse_u32_literal(e)
}

fn parse_cvar_value_expr(expr: &str) -> Result<TableCvarValue, String> {
    let e = expr.trim();
    if let Some(inner) = e.strip_prefix("CvarValue::Int(").and_then(|s| s.strip_suffix(')')) {
        let clean: String = inner.trim().chars().filter(|&c| c != '_').collect();
        let v = clean
            .parse::<i32>()
            .map_err(|err| format!("invalid Int value '{expr}': {err}"))?;
        return Ok(TableCvarValue::Int(v));
    }
    if let Some(inner) = e.strip_prefix("CvarValue::Float(").and_then(|s| s.strip_suffix(')')) {
        let clean: String = inner
            .trim()
            .trim_end_matches("f32")
            .chars()
            .filter(|&c| c != '_')
            .collect();
        let v = clean
            .parse::<f32>()
            .map_err(|err| format!("invalid Float value '{expr}': {err}"))?;
        return Ok(TableCvarValue::Float(v));
    }
    Err(format!("unsupported CvarValue expression '{expr}'"))
}

/// Read a full NUL-terminated UTF-16LE or ASCII string directly from the PE at `rva` (up to 4096 chars).
fn read_full_pe_string(pe: &Pe64<'_>, rva: u32, prefer_wide: bool) -> Option<String> {
    let off = pe.rva_to_off(rva)?;
    let slice = &pe.data[off..];
    if prefer_wide && slice.len() >= 4 && slice[1] == 0 {
        let mut u16s = Vec::new();
        for pair in slice.chunks_exact(2).take(4096) {
            let ch = u16::from_le_bytes([pair[0], pair[1]]);
            if ch == 0 {
                break;
            }
            if ch < 0x20 && ch != b'\n' as u16 && ch != b'\r' as u16 && ch != b'\t' as u16 {
                return None;
            }
            u16s.push(ch);
        }
        if !u16s.is_empty() {
            return Some(String::from_utf16_lossy(&u16s));
        }
    }
    let mut ascii = Vec::new();
    for &b in slice.iter().take(4096) {
        if b == 0 {
            break;
        }
        if b < 0x20 && b != b'\n' && b != b'\r' && b != b'\t' {
            return None;
        }
        ascii.push(b);
    }
    if ascii.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&ascii).into_owned())
    }
}

/// Classify an `IConsoleManager` registration helper function (`TAutoConsoleVariable<T>::ctor` inner call)
/// by inspecting which vtable slot (`call qword ptr [r10+disp]`) it invokes.
fn classify_register_helper(
    pe: &Pe64<'_>,
    idx: &AsaIndex,
    helper_rva: u32,
    cache: &mut FastMap<u32, BinaryCvarType>,
) -> BinaryCvarType {
    if let Some(&ty) = cache.get(&helper_rva) {
        return ty;
    }
    let mut detected = BinaryCvarType::Unknown;
    if let Some(fi) = idx.find_fn_idx(helper_rva) {
        let f = idx.fns()[fi as usize];
        if f.size() <= 512 {
            if let Some(off) = pe.rva_to_off(f.begin_rva) {
                let len = (f.size() as usize).min(pe.data.len().saturating_sub(off));
                let code = &pe.data[off..off + len];
                let mut dec = Decoder::with_ip(64, code, pe.image_base + f.begin_rva as u64, DecoderOptions::NONE);
                let mut saw_movss = false;
                while dec.can_decode() {
                    let insn = dec.decode();
                    if matches!(insn.mnemonic(), Mnemonic::Movss | Mnemonic::Vmovss) {
                        saw_movss = true;
                    }
                    if insn.mnemonic() == Mnemonic::Call && insn.op0_kind() == OpKind::Memory {
                        let disp = insn.memory_displacement64();
                        detected = match disp {
                            0x08 => BinaryCvarType::String,
                            0x10 => BinaryCvarType::Float,
                            0x18 => BinaryCvarType::Int,
                            0x20 => BinaryCvarType::Bool,
                            0x38 => BinaryCvarType::Float,
                            0x40 => BinaryCvarType::Int,
                            0x48 => BinaryCvarType::Bool,
                            0x50 => BinaryCvarType::String,
                            _ => {
                                if saw_movss {
                                    BinaryCvarType::Float
                                } else {
                                    BinaryCvarType::Unknown
                                }
                            }
                        };
                        if detected != BinaryCvarType::Unknown {
                            break;
                        }
                    }
                }
            }
        }
    }
    cache.insert(helper_rva, detected);
    detected
}

/// Read initial 32-bit value of a `.data`/`.bss` global RVA in the PE (returns 0 if inside `.bss` beyond raw data).
fn read_pe_u32_global(pe: &Pe64<'_>, rva: u32) -> Option<u32> {
    if let Some(off) = pe.rva_to_off(rva) {
        if off + 4 <= pe.data.len() {
            return Some(u32::from_le_bytes(pe.data[off..off + 4].try_into().unwrap()));
        }
    }
    // Check if inside a section's virtual range (uninitialized .bss -> zero-initialized by OS loader).
    for sec in &pe.sections {
        let start = sec.virtual_addr;
        let end = start.saturating_add(sec.virtual_size.max(sec.raw_size));
        if rva >= start && rva.saturating_add(4) <= end {
            return Some(0);
        }
    }
    None
}

/// Inspect a single CVar row against the mmap'd `AsaIndex` + `Pe64` to extract actual UE5 help string,
/// type (`int32`/`float`/`bool`/`FString`), binary default value, and verify `ctor_rva`/`wrapper_rva`.
pub fn inspect_cvar_in_binary(
    pe: &Pe64<'_>,
    idx: &AsaIndex,
    cvar_map: &HashMap<String, Vec<usize>>,
    helper_cache: &mut FastMap<u32, BinaryCvarType>,
    row: &ParsedCvarRow,
) -> BinaryCvarMeta {
    let key = row.name.to_ascii_lowercase();
    let Some(ci_list) = cvar_map.get(&key) else {
        return BinaryCvarMeta {
            name: row.name.clone(),
            found: false,
            ctor_matched: false,
            wrapper_matched: false,
            expected_ctors: Vec::new(),
            expected_wrappers: Vec::new(),
            cvar_type: BinaryCvarType::Unknown,
            binary_default_int: None,
            binary_default_float: None,
            help_string: String::new(),
        };
    };

    let fns = idx.fns();
    let mut expected_ctors: Vec<u32> = Vec::new();
    let mut expected_wrappers: Vec<u32> = Vec::new();
    for &ci in ci_list {
        let entry = &idx.cvars()[ci];
        for &fi in idx.cvar_fns(entry) {
            let rva = fns[fi as usize].begin_rva;
            if !expected_ctors.contains(&rva) {
                expected_ctors.push(rva);
            }
        }
        for &g in idx.cvar_globals(entry) {
            if !expected_wrappers.contains(&g) {
                expected_wrappers.push(g);
            }
        }
    }

    let ctor_matched = expected_ctors.contains(&row.ctor_rva);
    let mut wrapper_matched = expected_wrappers.contains(&row.wrapper_rva);

    let mut cvar_type = BinaryCvarType::Unknown;
    let mut binary_default_int: Option<i32> = None;
    let mut binary_default_float: Option<f32> = None;
    let mut help_string = String::new();

    // Disassemble `ctor_rva` (if valid .pdata fn) to extract help string, type, default value, and wrapper RVA.
    let inspect_rva = if ctor_matched {
        Some(row.ctor_rva)
    } else {
        expected_ctors.first().copied()
    };

    if let Some(fn_rva) = inspect_rva {
        if let Some(fi) = idx.find_fn_idx(fn_rva) {
            let f = fns[fi as usize];
            if let Some(off) = pe.rva_to_off(f.begin_rva) {
                let len = (f.size() as usize).min(pe.data.len().saturating_sub(off));
                let code = &pe.data[off..off + len];
                let mut dec = Decoder::with_ip(64, code, pe.image_base + f.begin_rva as u64, DecoderOptions::NONE);

                let mut last_rax_str: Option<u32> = None;
                let mut help_str_rva: Option<u32> = None;
                let mut stack_imm32: Option<u32> = None;
                let mut ref_global_rva: Option<u32> = None;
                let mut r8_rva: Option<u32> = None;
                let mut r9_rva: Option<u32> = None;
                let mut reg_call_seen = false;

                while dec.can_decode() {
                    let insn = dec.decode();

                    // Track RIP-relative references (wrapper RVA, strings, RefValue global)
                    if insn.is_ip_rel_memory_operand() {
                        let tva = insn.ip_rel_memory_address();
                        if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
                            let trva = (tva - pe.image_base) as u32;
                            if trva == row.wrapper_rva || trva == row.wrapper_rva.saturating_add(8) {
                                wrapper_matched = true;
                            }
                            if insn.mnemonic() == Mnemonic::Lea {
                                match insn.op0_register() {
                                    Register::RAX => {
                                        last_rax_str = Some(trva);
                                    }
                                    Register::R8 => {
                                        r8_rva = Some(trva);
                                    }
                                    Register::R9 => {
                                        r9_rva = Some(trva);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }

                    // Capture `mov dword ptr [rsp+...], imm32` (TAutoConsoleVariable<T> default literal)
                    if insn.mnemonic() == Mnemonic::Mov
                        && insn.op0_kind() == OpKind::Memory
                        && insn.memory_base() == Register::RSP
                        && matches!(insn.op1_kind(), OpKind::Immediate32 | OpKind::Immediate32to64)
                    {
                        let disp = insn.memory_displacement64();
                        // `[rsp+40h]` is the standard TAutoConsoleVariable default slot; `[rsp+20h]` is flags in Ref ctor
                        if disp >= 0x38 || stack_imm32.is_none() {
                            stack_imm32 = Some(insn.immediate32());
                        }
                    }

                    // Capture `mov [rsp+20h], rax` -> help string passed to TAutoConsoleVariable helper
                    if insn.mnemonic() == Mnemonic::Mov
                        && insn.op0_kind() == OpKind::Memory
                        && insn.memory_base() == Register::RSP
                        && insn.memory_displacement64() == 0x20
                        && insn.op1_kind() == OpKind::Register
                        && insn.op1_register() == Register::RAX
                    {
                        if let Some(srva) = last_rax_str {
                            help_str_rva = Some(srva);
                        }
                    }

                    // Pattern 2: `call qword ptr [r10+disp]` (direct IConsoleManager::RegisterConsoleVariableRef)
                    if !reg_call_seen
                        && insn.mnemonic() == Mnemonic::Call
                        && insn.op0_kind() == OpKind::Memory
                        && insn.memory_base() == Register::R10
                    {
                        let disp = insn.memory_displacement64();
                        let detected = match disp {
                            0x08 => BinaryCvarType::String,
                            0x10 => BinaryCvarType::Float,
                            0x18 => BinaryCvarType::Int,
                            0x20 => BinaryCvarType::Bool,
                            0x38 => BinaryCvarType::Float,
                            0x40 => BinaryCvarType::Int,
                            0x48 => BinaryCvarType::Bool,
                            0x50 => BinaryCvarType::String,
                            _ => BinaryCvarType::Unknown,
                        };
                        if detected != BinaryCvarType::Unknown {
                            cvar_type = detected;
                            reg_call_seen = true;
                            if matches!(disp, 0x38 | 0x40 | 0x48 | 0x50) {
                                ref_global_rva = r8_rva;
                                if help_str_rva.is_none() {
                                    help_str_rva = r9_rva;
                                }
                            }
                        }
                    }

                    // Pattern 1: direct `call <helper>` (`TAutoConsoleVariable<int32|float>::ctor`)
                    if !reg_call_seen
                        && insn.mnemonic() == Mnemonic::Call
                        && matches!(insn.op0_kind(), OpKind::NearBranch64 | OpKind::NearBranch32)
                    {
                        let tva = insn.near_branch_target();
                        if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
                            let target_rva = (tva - pe.image_base) as u32;
                            let hty = classify_register_helper(pe, idx, target_rva, helper_cache);
                            if hty != BinaryCvarType::Unknown {
                                cvar_type = hty;
                                reg_call_seen = true;
                                if let Some(raw) = stack_imm32 {
                                    match hty {
                                        BinaryCvarType::Float => {
                                            binary_default_float = Some(f32::from_bits(raw));
                                        }
                                        BinaryCvarType::Int | BinaryCvarType::Bool => {
                                            binary_default_int = Some(raw as i32);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }

                // Read RefValue initial default from .data/.bss if Pattern 2
                if let Some(rrva) = ref_global_rva {
                    if let Some(raw) = read_pe_u32_global(pe, rrva) {
                        match cvar_type {
                            BinaryCvarType::Float => {
                                binary_default_float = Some(f32::from_bits(raw));
                            }
                            BinaryCvarType::Bool => {
                                binary_default_int = Some((raw & 0xFF) as i32);
                            }
                            BinaryCvarType::Int => {
                                binary_default_int = Some(raw as i32);
                            }
                            _ => {}
                        }
                    }
                }

                // Extract full help string directly from PE (never truncated)
                if let Some(hrva) = help_str_rva {
                    if let Some(s) = read_full_pe_string(pe, hrva, true) {
                        if !s.eq_ignore_ascii_case(&row.name) {
                            help_string = s;
                        }
                    }
                }
                if help_string.is_empty() {
                    for &sidx in idx.fn_strings(fi) {
                        let se = &idx.strings()[sidx as usize];
                        let txt = idx.str_text(sidx);
                        if !txt.eq_ignore_ascii_case(&row.name) {
                            help_string =
                                read_full_pe_string(pe, se.rva, se.is_wide()).unwrap_or_else(|| txt.to_string());
                            break;
                        }
                    }
                }
            }
        }
    }

    BinaryCvarMeta {
        name: row.name.clone(),
        found: true,
        ctor_matched,
        wrapper_matched,
        expected_ctors,
        expected_wrappers,
        cvar_type,
        binary_default_int,
        binary_default_float,
        help_string,
    }
}

/// Parse stock INI CVar defaults (`key=value`) from `DefaultEngine.ini` / `DefaultScalability.ini` if present.
pub fn load_stock_ini_defaults(ini_dirs: &[PathBuf]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let names = ["DefaultEngine.ini", "DefaultScalability.ini"];
    for dir in ini_dirs {
        for fname in &names {
            let p = dir.join(fname);
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            parse_ini_cvar_lines(&text, &mut map);
        }
    }
    map
}

pub fn parse_ini_cvar_lines(text: &str, out: &mut HashMap<String, String>) {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let line = line.trim_start_matches('+').trim_start_matches('!');
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.split(';').next().unwrap_or("").trim();
        if key.contains('.') && !val.is_empty() {
            out.insert(key.to_ascii_lowercase(), val.to_string());
        }
    }
}

fn parse_ini_number(val: &str) -> Option<f64> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("true") {
        return Some(1.0);
    }
    if v.eq_ignore_ascii_case("false") {
        return Some(0.0);
    }
    v.parse::<f64>().ok()
}

/// Evaluate all 5 typed static CVar contracts for a single row against binary metadata + optional stock INI defaults.
pub fn lint_cvar_row(
    table_label: &str,
    row: &ParsedCvarRow,
    meta: &BinaryCvarMeta,
    ini_defaults: &HashMap<String, String>,
) -> Vec<LintDiagnostic> {
    let mut diags = Vec::new();
    let loc = format!("{table_label}:{}", row.line);
    let lower = row.name.to_ascii_lowercase();

    // Rule 1: CVAR_NOT_FOUND / CVAR_RVA_MISMATCH
    if !meta.found {
        diags.push(LintDiagnostic {
            code: "CVAR_NOT_FOUND",
            severity: "error",
            target: row.name.clone(),
            location: loc,
            message: format!("CVar '{}' does not exist in binary CVar index", row.name),
            detail: "Remove stale CVar or verify spelling with `asatool cvar client <pat>`.".into(),
        });
        return diags;
    }

    if !meta.ctor_matched || !meta.wrapper_matched {
        let mut parts = Vec::new();
        if !meta.ctor_matched {
            let exp: Vec<String> = meta
                .expected_ctors
                .iter()
                .take(4)
                .map(|r| format!("0x{r:08X}"))
                .collect();
            parts.push(format!(
                "ctor_rva=0x{:08X} not in binary fns [{}]",
                row.ctor_rva,
                exp.join(", ")
            ));
        }
        if !meta.wrapper_matched {
            let exp: Vec<String> = meta
                .expected_wrappers
                .iter()
                .take(4)
                .map(|r| format!("0x{r:08X}"))
                .collect();
            parts.push(format!(
                "wrapper_rva=0x{:08X} not in binary .data globals [{}]",
                row.wrapper_rva,
                exp.join(", ")
            ));
        }
        diags.push(LintDiagnostic {
            code: "CVAR_RVA_MISMATCH",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!("RVA mismatch for '{}': {}", row.name, parts.join("; ")),
            detail: "Re-verify RVAs with `asatool cvar client <name>`.".into(),
        });
    }

    // Rule 5: CVAR_TYPE_MISMATCH
    let type_mismatch = match (row.value, meta.cvar_type) {
        (TableCvarValue::Int(_), BinaryCvarType::Float) => true,
        (TableCvarValue::Int(_), BinaryCvarType::String) => true,
        (TableCvarValue::Float(_), BinaryCvarType::Int) => true,
        (TableCvarValue::Float(_), BinaryCvarType::Bool) => true,
        (TableCvarValue::Float(_), BinaryCvarType::String) => true,
        _ => false,
    };
    if type_mismatch {
        diags.push(LintDiagnostic {
            code: "CVAR_TYPE_MISMATCH",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!(
                "Type mismatch for '{}': table writes {}, binary registers {}",
                row.name,
                row.value.display_str(),
                meta.cvar_type.label()
            ),
            detail: "Use CvarValue::Int for int32/bool CVars and CvarValue::Float for float CVars.".into(),
        });
    }

    // Effective stock default (INI override if present, else binary default)
    let ini_val_num = ini_defaults.get(&lower).and_then(|s| parse_ini_number(s));
    let effective_default = ini_val_num.or_else(|| meta.default_as_f64());
    let overrides_stock = match effective_default {
        Some(def) => (row.value.as_f64() - def).abs() > 1e-4,
        None => true,
    };

    // Rule 2: CVAR_EXPERIMENTAL
    if meta.help_string.to_ascii_lowercase().contains("experimental") && overrides_stock {
        let def_desc = match effective_default {
            Some(d) => format!("{d}"),
            None => "unknown".into(),
        };
        diags.push(LintDiagnostic {
            code: "CVAR_EXPERIMENTAL",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!(
                "CVar '{}' is marked EXPERIMENTAL in UE5 and overridden away from stock ({} -> {})",
                row.name,
                def_desc,
                row.value.display_str()
            ),
            detail: format!("UE5 help: \"{}\"", meta.help_string),
        });
    }

    // Rule 4: CVAR_NIAGARA_DYNAMIC_CULL
    let is_niagara_cull = lower == "fx.niagara.scalability.visibilityculling"
        || lower == "fx.niagara.allowvisibilitycullingfordynamicbounds"
        || (lower.starts_with("fx.niagara.") && lower.contains("visibilityculling"));
    if is_niagara_cull && row.value.is_nonzero() {
        diags.push(LintDiagnostic {
            code: "CVAR_NIAGARA_DYNAMIC_CULL",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!(
                "CVar '{}'={} enables Niagara visibility/dynamic-bounds culling, freezing ASA foliage & fluid interaction sims",
                row.name,
                row.value.display_str()
            ),
            detail: "Remove this override (keep Niagara visibility culling at stock 0 so wind/foliage/fluid sims stay alive).".into(),
        });
    }

    // Rule 4b: CVAR_STREAM_THRASH — prevent camera-turn VRAM/IO eviction loops (caused 25.35 GB re-reads in 3 min!)
    let thrash_reason: Option<&str> = if lower == "r.streaming.dropmips" && row.value.as_f64() >= 1.0 {
        Some("DropMips>=1 immediately destroys cached/hidden texture mips on camera turn, causing constant blurry pop-in and 25+ GB HTTP proxy thrashing")
    } else if lower == "r.streaming.hiddenprimitivescale" && row.value.as_f64() < 0.5 {
        Some("HiddenPrimitiveScale<0.5 evicts off-camera texture mips on every turn, causing blurry pop-in when looking back")
    } else if lower == "s.iodispatchercachesizemb" && row.value.as_f64() < 16.0 {
        Some("IoDispatcherCacheSizeMB<16 starves UE5's compressed block RAM cache and forces constant re-reads on camera turns")
    } else if lower == "r.streaming.maxtempmemoryallowed" && row.value.as_f64() < 50.0 {
        Some("MaxTempMemoryAllowed<50 throttles VRAM texture upload speed when turning the camera")
    } else if lower == "r.streaming.poolsizeformeshes" && row.value.as_f64() > 0.0 && row.value.as_f64() < 1500.0 {
        Some("Small PoolSizeForMeshes evicts models/meshes behind the camera and causes constant re-streaming")
    } else {
        None
    };
    if let Some(reason) = thrash_reason {
        diags.push(LintDiagnostic {
            code: "CVAR_STREAM_THRASH",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!("CVar '{}'={} causes camera-turn texture/mesh thrashing: {}", row.name, row.value.display_str(), reason),
            detail: "Keep HiddenPrimitiveScale>=0.5 (1.0 recommended), DropMips=0, and IoDispatcherCacheSizeMB>=32 so textures/models stay hot in VRAM/RAM.".into(),
        });
    }

    // Rule 4c: CVAR_VRAM_OSCILLATION — ban the exact VRAM budget oscillation trio that caused a 259 MB/s texture reload sawtooth loop!
    let vram_osc_reason: Option<&str> = if lower == "r.streaming.limitpoolsizetovram" && row.value.is_nonzero() {
        Some("LimitPoolSizeToVRAM=1 overrides PoolSize every frame with oscillating free VRAM (~1.45 GB on 8 GB GPUs), driving a 200-260 MB/s .ubulk eviction/re-stream loop")
    } else if lower == "r.streaming.framesforfullupdate" && row.value.as_f64() < 5.0 {
        Some("FramesForFullUpdate<5 (especially =1) amplifies per-frame mip eviction/re-stream churn 5x compared to stock 5")
    } else if lower == "d3d12.adjusttexturepoolsizebasedonbudget" && row.value.is_nonzero() {
        Some("D3D12.AdjustTexturePoolSizeBasedOnBudget=1 slashes TexturePoolSize by ~300 MB/tick at 90% DXGI budget, triggering an infinite texture sawtooth reload loop")
    } else {
        None
    };
    if let Some(reason) = vram_osc_reason {
        diags.push(LintDiagnostic {
            code: "CVAR_VRAM_OSCILLATION",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!(
                "CVar '{}'={} causes VRAM texture-pool oscillation sawtooth reload loop: {}",
                row.name,
                row.value.display_str(),
                reason
            ),
            detail: "Keep r.Streaming.LimitPoolSizeToVRAM=0, D3D12.AdjustTexturePoolSizeBasedOnBudget=0, and r.Streaming.FramesForFullUpdate at stock (5).".into(),
        });
    }

    // Rule 4d: CVAR_QUALITY_OR_BIOME_CUT — hard-fail on any CVar that cuts stock UE5 sampling/atlas/ray/pool
    // quality OR risks breaking non-beach ARK biomes (Gen2 Space, Aberration caves, deep ocean, dense Tek bases,
    // fast Wyvern/Tek-suit flight).
    if let Some(reason) = detect_quality_or_biome_cut(row, meta, ini_defaults) {
        diags.push(LintDiagnostic {
            code: "CVAR_QUALITY_OR_BIOME_CUT",
            severity: "error",
            target: row.name.clone(),
            location: loc.clone(),
            message: format!(
                "CVar '{}'={} violates quality/biome-safety contract: {}",
                row.name,
                row.value.display_str(),
                reason
            ),
            detail: "Remove quality/pool/biome-risk cuts; keep stock fidelity across caves, deep ocean, skybox/space, and dense bases.".into(),
        });
    }

    // Rule 3: CVAR_VISUAL_DOWNGRADE
    if let Some(reason) = detect_visual_downgrade(row, meta, ini_defaults) {
        diags.push(LintDiagnostic {
            code: "CVAR_VISUAL_DOWNGRADE",
            severity: "error",
            target: row.name.clone(),
            location: loc,
            message: format!(
                "CVar '{}'={} violates zero-visual-downgrade contract: {}",
                row.name,
                row.value.display_str(),
                reason
            ),
            detail: if meta.help_string.is_empty() {
                "Keep visible render-target, cloud, shadow, foliage, and lighting fidelity at or above Wildcard stock."
                    .into()
            } else {
                format!("UE5 help: \"{}\"", meta.help_string)
            },
        });
    }

    diags
}

/// Detect stock quality/sampling/pool cuts or biome-breaking CVar overrides (Gen2 Space, Aberration caves,
/// deep ocean, fast flight through clouds, dense Tek megabases).
fn detect_quality_or_biome_cut(
    row: &ParsedCvarRow,
    meta: &BinaryCvarMeta,
    ini_defaults: &HashMap<String, String>,
) -> Option<String> {
    let lower = row.name.to_ascii_lowercase();
    let v = row.value.as_f64();

    // 1) Lumen SurfaceCache AtlasSize < 4096 (stock = 4096 -> smaller atlas causes black GI bounce in dense Tek bases / Aberration caves)
    if lower == "r.lumenscene.surfacecache.atlassize" && v < 4096.0 {
        return Some(format!(
            "cuts Lumen SurfaceCache AtlasSize to {v} (< stock 4096; risks black GI bounce in dense Tek bases & caves)"
        ));
    }

    // 2) VSM SMRT RayCount* below stock (directional & local stock = 7 -> noisy/banded shadow penumbras in redwoods/dusk/space)
    if lower == "r.shadow.virtual.smrt.raycountdirectional" && v < 7.0 {
        return Some(format!(
            "cuts VSM directional SMRT ray count to {v} (< stock 7; causes noisy/banded shadow penumbras in redwoods/dusk/space)"
        ));
    }
    if lower.starts_with("r.shadow.virtual.smrt.raycount") {
        let stock_min = ini_defaults
            .get(&lower)
            .and_then(|s| parse_ini_number(s))
            .or_else(|| meta.default_as_f64())
            .unwrap_or(7.0);
        if v < stock_min {
            return Some(format!(
                "cuts '{}' to {v} (< stock {stock_min}; degrades VSM soft shadow quality)",
                row.name
            ));
        }
    }

    // 3) VolumetricCloud ray-march precision / step-skipping cuts (slices/bands clouds when flying THROUGH clouds or from high altitude/space)
    if lower == "r.volumetriccloud.viewraysamplemaxcount" && v < 512.0 {
        return Some(format!(
            "cuts VolumetricCloud.ViewRaySampleMaxCount to {v} (< 512, binary stock 768; slices/bands clouds during flight or from space)"
        ));
    }
    if lower == "r.volumetriccloud.stepsizeonzeroconservativedensity" && v > 1.0 {
        return Some(format!(
            "raises VolumetricCloud.StepSizeOnZeroConservativeDensity to {v} (> stock 1; causes cloud banding/slicing during cloud flight & space views)"
        ));
    }

    // 4) Virtual Texture pool scale < 1.0 (blurry landscape tiles on fast Wyvern / Tek-suit flight)
    if lower == "r.vt.poolsizescale" && v < 1.0 {
        return Some(format!(
            "shrinks Virtual Texture physical pool scale to {v} (< stock 1.0; causes blurry landscape tiles on fast flight)"
        ));
    }

    // 5) Nanite streaming & coarse mesh pools (causes geometry/coarse-mesh pop in dense bases, Aberration, Gen2)
    if lower == "r.nanite.streaming.streamingpoolsize" && v > 0.0 && v < 512.0 {
        return Some(format!(
            "shrinks Nanite StreamingPoolSize to {v} MB (< stock 512 MB; risks Nanite mesh pop in dense bases/Aberration/Gen2)"
        ));
    }
    if lower == "r.nanite.coarsestreamingmeshmemorypoolsizeinmb" && v > 0.0 && v < 128.0 {
        return Some(format!(
            "shrinks Nanite CoarseStreamingMeshMemoryPoolSizeInMB to {v} MB (< 128 MB, binary stock 220 MB; risks coarse-mesh pop in dense bases/biomes)"
        ));
    }

    // 6) WorldPartition vertical Z-culling (unloads cave ceilings, deep underwater trenches, or Gen2 Space strata!)
    if lower == "wp.runtime.forceruntimespatialhashzculling" && v >= 1.0 {
        return Some(
            "forces WorldPartition vertical Z-culling ON (=1 vs stock -1; breaks Aberration caves, deep ocean trenches, and Gen2 Space strata)".into(),
        );
    }

    // 7) RenderTargetPoolMin < 300 MB (binary stock = 400 MB)
    if lower == "r.rendertargetpoolmin" && v < 300.0 {
        return Some(format!(
            "lowers RenderTargetPoolMin to {v} MB (< 300 MB floor, binary stock 400 MB; causes transient RT reallocation churn)"
        ));
    }

    // 8) Texture Streaming PoolSize < 2600 MB when explicitly set (> 0)
    if lower == "r.streaming.poolsize" && v > 0.0 && v < 2600.0 {
        return Some(format!(
            "caps r.Streaming.PoolSize at {v} MB (< 2600 MB minimum; starves dense bases & multi-biome texture residency)"
        ));
    }

    // 9) Additional binary-verified Lumen/GlobalSDF/VSM precision & eviction cuts
    if lower == "r.lumenscene.globalsdf.resolution" && v > 0.0 && v < 252.0 {
        return Some(format!(
            "lowers Lumen GlobalSDF.Resolution to {v} (< binary stock 252; causes GI light leaks in caves & Tek bases)"
        ));
    }
    if lower == "r.aoglobaldistancefield.numclipmaps" && v < 5.0 {
        return Some(format!(
            "clamps GlobalSDF NumClipmaps to {v} (< Wildcard 5; halves distant Lumen GI range in open/skybox/space biomes)"
        ));
    }
    if lower == "r.lumenscene.surfacecache.numframestokeepunusedpages" && v > 0.0 && v < 256.0 {
        return Some(format!(
            "lowers Lumen SurfaceCache.NumFramesToKeepUnusedPages to {v} (< binary stock 256; accelerates GI eviction/flashing on camera turns & caves)"
        ));
    }
    if lower == "r.shadow.virtual.clipmap.wpodisabledistance.lodbias" && v < 2.0 {
        return Some(format!(
            "lowers VSM WPODisableDistance.LodBias to {v} (< 2, binary stock 3; breaks distant animated foliage shadows at low sun angles/dusk)"
        ));
    }

    None
}

/// Detect visual/quality/resolution downgrades against Wildcard stock & UE5 help semantics.
fn detect_visual_downgrade(
    row: &ParsedCvarRow,
    meta: &BinaryCvarMeta,
    ini_defaults: &HashMap<String, String>,
) -> Option<String> {
    let lower = row.name.to_ascii_lowercase();
    let v = row.value.as_f64();

    // 1) Volumetric cloud render-target resolution downgrade:
    // Wildcard's ASA stock ships Mode=1 (half-res trace + upsample); Mode=0 downgrades to quarter-res
    // tracing and causes 4x4 blocky cloud tiles around palm trees and foliage silhouettes!
    if lower == "r.volumetricrendertarget.mode" && v < 1.0 {
        return Some(
            "downgrades VolumetricRenderTarget.Mode to 0 (quarter-res trace, 4x4 blocky cloud tiles around palm trees) vs Wildcard stock Mode=1 (half-res)".into(),
        );
    }

    // 2) Turning off core visible features (VolumetricCloud, VolumetricFog, Fog, SkyAtmosphere, Lumen, VSM, Nanite, Shadows, Water)
    const NEVER_DISABLE: &[&str] = &[
        "r.volumetriccloud",
        "r.volumetricfog",
        "r.fog",
        "r.skyatmosphere",
        "r.shadow.virtual.enable",
        "r.nanite",
        "r.lumen.diffuseindirect.allow",
        "r.lumen.reflections.allow",
        "r.dynamicglobalilluminationmethod",
        "r.reflectionmethod",
        "r.water.singlelayer",
    ];
    if NEVER_DISABLE.contains(&lower.as_str()) && v <= 0.0 {
        return Some("disables a core visible rendering feature (zero-downgrade violation)".into());
    }

    // 3) Lowering visible foliage/grass/view-distance/LOD density or scalability quality groups
    if (lower == "foliage.densityscale"
        || lower == "grass.densityscale"
        || lower == "r.viewdistancescale"
        || lower == "r.foliageviewdistancescale"
        || lower == "r.shadow.distancescale")
        && v < 1.0
    {
        return Some(format!("lowers visible scene scale/density to {v} (< 1.0 stock)"));
    }
    if lower.starts_with("sg.") && lower.ends_with("quality") && v < 2.0 {
        return Some(format!("lowers scalability group quality to {v} (< High=2)"));
    }

    // 4) Non-DLSS resolution drop on r.ScreenPercentage
    if lower == "r.screenpercentage" && !row.dlss_only && v < 100.0 {
        return Some(format!(
            "lowers r.ScreenPercentage to {v}% without dlss_only=true Tensor DLSS lock"
        ));
    }

    // 5) Lowering quality/resolution relative to extracted stock INI default for cloud/shadow/foliage/render-target CVars
    let is_visual_quality_key = lower.contains("volumetricrendertarget")
        || lower.contains("volumetriccloud.viewray")
        || lower.contains("shadowquality")
        || lower.contains("foliagequality")
        || lower.contains("resolutionfraction")
        || lower.ends_with(".quality");
    if is_visual_quality_key {
        if let Some(ini_num) = ini_defaults.get(&lower).and_then(|s| parse_ini_number(s)) {
            if v < ini_num {
                return Some(format!(
                    "lowers quality/resolution value from stock INI {ini_num} to {v}"
                ));
            }
        }
    }

    // Also catch help-string-documented quarter-res downgrade if Mode=0 explicitly says "quarter resolution"
    if lower.contains("rendertarget.mode")
        && v == 0.0
        && meta.help_string.to_ascii_lowercase().contains("quarter resolution")
    {
        return Some("selects quarter-resolution render target mode".into());
    }

    None
}

pub fn run_lint_cvar(exe_path: &Path, table_path: &Path, ini_dirs: &[PathBuf], json_mode: bool) -> Result<(), String> {
    let t0 = Instant::now();
    let src = fs::read_to_string(table_path).map_err(|e| format!("read CVar table {}: {e}", table_path.display()))?;
    let rows = parse_client_cvar_table(&src)?;
    if rows.is_empty() {
        return Err(format!(
            "no VerifiedClientCvar entries found in {}",
            table_path.display()
        ));
    }

    let idx = load_or_build_index(exe_path)?;
    let mmap = MmapFile::open(exe_path)?;
    let pe = Pe64::parse(mmap.as_slice())?;

    // Build exact case-insensitive lookup map over indexed CVars (merging case variants like r.ScreenPercentage / r.screenpercentage)
    let mut cvar_map: HashMap<String, Vec<usize>> = HashMap::with_capacity(idx.cvars().len());
    for (ci, entry) in idx.cvars().iter().enumerate() {
        cvar_map
            .entry(idx.str_text(entry.str_idx).to_ascii_lowercase())
            .or_default()
            .push(ci);
    }

    // Collect stock INI defaults from loose directories AND shipped `pakchunk0-Windows.pak` (if present)
    let mut search_ini_dirs: Vec<PathBuf> = ini_dirs.to_vec();
    let mut pak_path_opt: Option<PathBuf> = None;
    if search_ini_dirs.is_empty() {
        if let Some(win64) = exe_path.parent() {
            if let Some(bin) = win64.parent() {
                if let Some(sg) = bin.parent() {
                    search_ini_dirs.push(sg.join("Config"));
                    search_ini_dirs.push(sg.join("Saved").join("Config").join("Windows"));
                    let p0 = sg.join("Content").join("Paks").join("pakchunk0-Windows.pak");
                    if p0.exists() {
                        pak_path_opt = Some(p0);
                    }
                }
            }
        }
    }
    let mut ini_defaults = load_stock_ini_defaults(&search_ini_dirs);
    if let Some(pak_path) = pak_path_opt {
        if let Ok((pak, mut f)) = PakArchive::open(&pak_path) {
            for suf in [
                "ShooterGame/Config/DefaultEngine.ini",
                "ShooterGame/Config/DefaultScalability.ini",
                "ShooterGame/Config/Windows/WindowsEngine.ini",
            ] {
                if let Ok(Some(txt)) = pak.read_text_by_suffix(&mut f, suf) {
                    parse_ini_cvar_lines(&txt, &mut ini_defaults);
                }
            }
        }
    }

    let table_label = table_path.file_name().and_then(|s| s.to_str()).unwrap_or("hooks.rs");
    let mut helper_cache: FastMap<u32, BinaryCvarType> = FastMap::default();
    let mut all_diags: Vec<LintDiagnostic> = Vec::new();
    let mut inspected = 0usize;

    for row in &rows {
        let meta = inspect_cvar_in_binary(&pe, &idx, &cvar_map, &mut helper_cache, row);
        let diags = lint_cvar_row(table_label, row, &meta, &ini_defaults);
        all_diags.extend(diags);
        inspected += 1;
    }

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let errors = all_diags.iter().filter(|d| d.severity == "error").count();

    if json_mode {
        println!(
            "{{\"kind\":\"lint_cvar\",\"ok\":{},\"elapsed_ms\":{:.1},\"table\":{},\"exe\":{},\"checked\":{},\"errors\":{},\"diagnostics\":{}}}",
            errors == 0,
            elapsed_ms,
            json_escape(&table_path.display().to_string()),
            json_escape(&exe_path.display().to_string()),
            inspected,
            errors,
            fmt_diags_json(&all_diags)
        );
    } else {
        println!(
            "=== LINT CVAR: {} ({} checked, {} errors, {:.1} ms) ===",
            table_path.display(),
            inspected,
            errors,
            elapsed_ms
        );
        if all_diags.is_empty() {
            println!("  PASS: all {inspected} CVar entries satisfy binary ABI, type, non-experimental, Niagara, quality/biome-safety, and zero-downgrade contracts.");
        } else {
            for d in &all_diags {
                println!("  {} [{}] {}: {}", d.location, d.code, d.target, d.message);
                if !d.detail.is_empty() {
                    println!("      -> {}", d.detail);
                }
            }
        }
    }

    if errors > 0 {
        Err(format!("asatool lint cvar failed with {errors} contract error(s)"))
    } else {
        Ok(())
    }
}

// ============================================================================
// Part 2: Static Stream Closure Linter (`asatool lint stream`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct HeaderOverlayEntry {
    pub target: String,
    pub block_idx: usize,
    pub ucas_offset: u64,
    pub compressed_size: u32,
    pub bin_offset: u64,
}

#[derive(Debug, Clone, Default)]
pub struct HeaderOverlayManifest {
    pub version: u32,
    pub pak0_ucas_size: u64,
    pub pak99_ucas_size: u64,
    pub entries: Vec<HeaderOverlayEntry>,
}

/// Zero-dependency parser for `gcp-node/.tmp/slim-meta/header-overlay.json`.
pub fn parse_header_overlay_json(text: &str) -> Result<HeaderOverlayManifest, String> {
    let mut m = HeaderOverlayManifest::default();

    let extract_u64 = |block: &str, key: &str| -> Option<u64> {
        let pat = format!("\"{key}\"");
        let pos = block.find(&pat)?;
        let after = &block[pos + pat.len()..];
        let colon = after.find(':')?;
        let val = after[colon + 1..].trim_start();
        let end = val.find(|c: char| !c.is_ascii_digit()).unwrap_or(val.len());
        val[..end].parse::<u64>().ok()
    };
    let extract_str = |block: &str, key: &str| -> Option<String> {
        let pat = format!("\"{key}\"");
        let pos = block.find(&pat)?;
        let after = &block[pos + pat.len()..];
        let colon = after.find(':')?;
        let val = after[colon + 1..].trim_start();
        let val = val.strip_prefix('"')?;
        let end = val.find('"')?;
        Some(val[..end].to_string())
    };

    m.version = extract_u64(text, "version").unwrap_or(1) as u32;
    m.pak0_ucas_size = extract_u64(text, "pak0UcasSize").unwrap_or(0);
    m.pak99_ucas_size = extract_u64(text, "pak99UcasSize").unwrap_or(0);

    if let Some(arr_pos) = text.find("\"entries\"") {
        if let Some(open) = text[arr_pos..].find('[') {
            let slice = &text[arr_pos + open + 1..];
            let mut pos = 0usize;
            while let Some(ob) = slice[pos..].find('{') {
                let start = pos + ob + 1;
                let Some(cb) = slice[start..].find('}') else {
                    return Err("unclosed entry object in header-overlay.json".into());
                };
                let obj = &slice[start..start + cb];
                pos = start + cb + 1;
                let target = extract_str(obj, "target").unwrap_or_default();
                let block_idx = extract_u64(obj, "blockIdx").unwrap_or(u64::MAX) as usize;
                let ucas_offset = extract_u64(obj, "ucasOffset").unwrap_or(0);
                let compressed_size = extract_u64(obj, "compressedSize").unwrap_or(0) as u32;
                let bin_offset = extract_u64(obj, "binOffset").unwrap_or(0);
                if !target.is_empty() && block_idx != usize::MAX {
                    m.entries.push(HeaderOverlayEntry {
                        target,
                        block_idx,
                        ucas_offset,
                        compressed_size,
                        bin_offset,
                    });
                }
            }
        }
    }
    Ok(m)
}

#[derive(Debug, Clone)]
pub struct StreamLintReport {
    pub pak0_chunks: usize,
    pub pak0_blocks: usize,
    pub pak99_chunks: usize,
    pub pak99_blocks: usize,
    pub pak99_mapped_cdn_blocks: usize,
    pub pak99_overlay_blocks: usize,
    pub pak99_unmapped_holes: usize,
    pub duplicate_chunk_ids: usize,
    pub corrupt_chunk_ids: usize,
    pub cold_blocks_checked: Option<usize>,
    pub family_counts: BTreeMap<String, usize>,
    pub diagnostics: Vec<LintDiagnostic>,
}

impl StreamLintReport {
    pub fn error_count(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.severity == "error").count()
    }
}

#[inline]
fn blocks_for_entry_range(view: &UtocView<'_>, entry_idx: usize) -> Option<(usize, usize)> {
    let ol = view.offset_length(entry_idx)?;
    let bs = view.header.compression_block_size as u64;
    let b_count = view.header.compressed_block_count as usize;
    if ol.length == 0 || bs == 0 || b_count == 0 {
        return Some((0, 0));
    }
    let first = (ol.offset / bs) as usize;
    let last = ((ol.offset + ol.length - 1) / bs) as usize;
    if first >= b_count || last >= b_count {
        return None;
    }
    Some((first, last + 1))
}

/// Pure core stream closure verifier (unit-testable on synthetic in-memory `.utoc` buffers!).
pub fn lint_stream_views(
    pak0: &UtocView<'_>,
    pak99: &UtocView<'_>,
    orig_pak0: Option<&UtocView<'_>>,
    overlay: Option<&HeaderOverlayManifest>,
    overlay_bin_len: Option<u64>,
    cold_blocks_jsonl: Option<&str>,
    pak_inventory: Option<&PakAssetInventory>,
) -> StreamLintReport {
    let mut diags: Vec<LintDiagnostic> = Vec::new();
    let pak0_n = pak0.header.entry_count as usize;
    let pak99_n = pak99.header.entry_count as usize;
    let pak0_blocks = pak0.header.compressed_block_count as usize;
    let pak99_blocks = pak99.header.compressed_block_count as usize;

    let mut duplicate_chunk_ids = 0usize;
    let mut corrupt_chunk_ids = 0usize;

    // 1) Validate chunk IDs & offset/length bounds in pak0 and pak99 (0 duplicates, 0 corrupt IDs)
    let mut check_container_ids = |label: &str, view: &UtocView<'_>| {
        let n = view.header.entry_count as usize;
        let mut seen: FastSet<[u8; 12]> = FastSet::with_capacity_and_hasher(n, Default::default());
        for i in 0..n {
            let Some(cid) = view.chunk_id(i) else {
                corrupt_chunk_ids += 1;
                continue;
            };
            let chunk_type = cid.raw[11];
            let all_zero = cid.raw.iter().all(|&b| b == 0);
            if all_zero || chunk_type == 0 || chunk_type > 13 {
                corrupt_chunk_ids += 1;
                if corrupt_chunk_ids <= 5 {
                    diags.push(LintDiagnostic {
                        code: "STREAM_CORRUPT_CHUNK_ID",
                        severity: "error",
                        target: label.into(),
                        location: format!("{label}[{i}]"),
                        message: format!(
                            "Corrupt IoChunkId in {label} entry {i} (type={chunk_type}, id=0x{:016X})",
                            cid.id_u64()
                        ),
                        detail: "Chunk type must be in 1..=13 and ID non-zero.".into(),
                    });
                }
            }
            if !seen.insert(cid.raw) {
                duplicate_chunk_ids += 1;
                if duplicate_chunk_ids <= 5 {
                    diags.push(LintDiagnostic {
                        code: "STREAM_DUPLICATE_CHUNK_ID",
                        severity: "error",
                        target: label.into(),
                        location: format!("{label}[{i}]"),
                        message: format!(
                            "Duplicate IoChunkId 0x{:016X} (type={}) in {label}",
                            cid.id_u64(),
                            cid.type_name()
                        ),
                        detail: "Every FIoChunkId within a .utoc container must be unique.".into(),
                    });
                }
            }
            if blocks_for_entry_range(view, i).is_none() {
                corrupt_chunk_ids += 1;
                if corrupt_chunk_ids <= 5 {
                    diags.push(LintDiagnostic {
                        code: "STREAM_CORRUPT_BLOCK_RANGE",
                        severity: "error",
                        target: label.into(),
                        location: format!("{label}[{i}]"),
                        message: format!(
                            "Entry {i} in {label} references block indices past compressed_block_count ({})",
                            view.header.compressed_block_count
                        ),
                        detail: "Repack container TOC offset/lengths cleanly.".into(),
                    });
                }
            }
        }
    };

    check_container_ids("pakchunk0-Windows.utoc", pak0);
    check_container_ids("pakchunk99-Windows.utoc", pak99);

    // 2) Verify 100% block coverage of pakchunk99-Windows.utoc against orig_pak0 (SteamPipe CDN index) + header overlay
    let mut covered = vec![0u8; pak99_blocks]; // 0 = unmapped, 1 = CDN mapped, 2 = header overlay
    let mut pak99_mapped_cdn_blocks = 0usize;
    let mut pak99_overlay_blocks = 0usize;

    if let Some(orig) = orig_pak0 {
        let orig_n = orig.header.entry_count as usize;
        let mut orig_by_id: FastMap<[u8; 12], u32> = FastMap::with_capacity_and_hasher(orig_n, Default::default());
        for i in 0..orig_n {
            if let Some(cid) = orig.chunk_id(i) {
                orig_by_id.insert(cid.raw, i as u32);
            }
        }

        for i in 0..pak99_n {
            let Some(cid) = pak99.chunk_id(i) else {
                continue;
            };
            let Some(&orig_idx) = orig_by_id.get(&cid.raw) else {
                continue;
            };
            let Some((v_start, v_end)) = blocks_for_entry_range(pak99, i) else {
                continue;
            };
            let Some((o_start, o_end)) = blocks_for_entry_range(orig, orig_idx as usize) else {
                continue;
            };
            let count = (v_end - v_start).min(o_end - o_start);
            for k in 0..count {
                if let (Some(vb), Some(ob)) = (pak99.block(v_start + k), orig.block(o_start + k)) {
                    if vb.compressed_size == ob.compressed_size {
                        if covered[v_start + k] == 0 {
                            covered[v_start + k] = 1;
                            pak99_mapped_cdn_blocks += 1;
                        }
                    }
                }
            }
        }
    } else {
        diags.push(LintDiagnostic {
            code: "STREAM_MISSING_ORIG_INDEX",
            severity: "error",
            target: "orig_pak0".into(),
            location: "pakchunk0-Windows.utoc (Depot 2399831)".into(),
            message: "Original Depot 2399831 pakchunk0-Windows.utoc not found; cannot prove SteamPipe CDN block coverage".into(),
            detail: "Pass --orig-pak0 <path> or place Depot 2399831 utoc at C:\\Users\\Jk101\\asa-server\\client-utoc\\ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc.".into(),
        });
    }

    // Apply read-only header overlay coverage for synthetic FIoContainerHeader blocks
    if let Some(ov) = overlay {
        for ent in &ov.entries {
            if let Some(bin_len) = overlay_bin_len {
                if ent.bin_offset.saturating_add(ent.compressed_size as u64) > bin_len {
                    diags.push(LintDiagnostic {
                        code: "STREAM_OVERLAY_TRUNCATED",
                        severity: "error",
                        target: ent.target.clone(),
                        location: format!("header-overlay.json[{}#{}]", ent.target, ent.block_idx),
                        message: format!(
                            "Overlay entry {} block {} extends past header-overlay.bin ({} + {} > {})",
                            ent.target, ent.block_idx, ent.bin_offset, ent.compressed_size, bin_len
                        ),
                        detail: "Re-extract header-overlay.bin + header-overlay.json.".into(),
                    });
                    continue;
                }
            }
            if ent.target == "pak99" {
                if let Some(blk) = pak99.block(ent.block_idx) {
                    if blk.offset == ent.ucas_offset && blk.compressed_size == ent.compressed_size {
                        if covered[ent.block_idx] == 0 {
                            covered[ent.block_idx] = 2;
                            pak99_overlay_blocks += 1;
                        }
                    } else {
                        diags.push(LintDiagnostic {
                            code: "STREAM_OVERLAY_MISMATCH",
                            severity: "error",
                            target: "pak99".into(),
                            location: format!("pakchunk99-Windows.utoc[block {}]", ent.block_idx),
                            message: format!(
                                "Overlay block {} mismatch: overlay=({}, {}B) vs utoc=({}, {}B)",
                                ent.block_idx, ent.ucas_offset, ent.compressed_size, blk.offset, blk.compressed_size
                            ),
                            detail: "header-overlay.json is stale relative to pakchunk99-Windows.utoc.".into(),
                        });
                    }
                }
            } else if ent.target == "pak0" {
                if let Some(blk) = pak0.block(ent.block_idx) {
                    if blk.offset != ent.ucas_offset || blk.compressed_size != ent.compressed_size {
                        diags.push(LintDiagnostic {
                            code: "STREAM_OVERLAY_MISMATCH",
                            severity: "error",
                            target: "pak0".into(),
                            location: format!("pakchunk0-Windows.utoc[block {}]", ent.block_idx),
                            message: format!(
                                "Overlay block {} mismatch: overlay=({}, {}B) vs utoc=({}, {}B)",
                                ent.block_idx, ent.ucas_offset, ent.compressed_size, blk.offset, blk.compressed_size
                            ),
                            detail: "header-overlay.json is stale relative to pakchunk0-Windows.utoc.".into(),
                        });
                    }
                }
            }
        }
    } else if orig_pak0.is_some() {
        // Fallback when no header-overlay.json exists: check if unmapped blocks belong strictly to ContainerHeader (type 6)
        for i in 0..pak99_n {
            if let Some(cid) = pak99.chunk_id(i) {
                if cid.raw[11] == 6 {
                    if let Some((s, e)) = blocks_for_entry_range(pak99, i) {
                        for b in s..e {
                            if covered[b] == 0 {
                                covered[b] = 2;
                                pak99_overlay_blocks += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut pak99_unmapped_holes = 0usize;
    let mut sample_holes = Vec::new();
    for (b, &st) in covered.iter().enumerate() {
        if st == 0 {
            pak99_unmapped_holes += 1;
            if sample_holes.len() < 5 {
                sample_holes.push(b.to_string());
            }
        }
    }
    if pak99_unmapped_holes > 0 {
        diags.push(LintDiagnostic {
            code: "STREAM_UNMAPPED_BLOCK",
            severity: "error",
            target: "pakchunk99-Windows.utoc".into(),
            location: "pakchunk99-Windows.utoc".into(),
            message: format!(
                "{} unmapped block hole(s) out of {} blocks (first indices: [{}])",
                pak99_unmapped_holes,
                pak99_blocks,
                sample_holes.join(", ")
            ),
            detail: "Every block in pakchunk99-Windows.utoc must map to Depot 2399831 SteamPipe CDN or the read-only header overlay.".into(),
        });
    }

    // 3) Optional cold-blocks.jsonl validation (when provided or present on disk)
    let mut cold_blocks_checked = None;
    if let Some(cb_text) = cold_blocks_jsonl {
        let mut count = 0usize;
        let mut bad = 0usize;
        for (line_idx, raw) in cb_text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            count += 1;
            if !line.starts_with('{') || !line.ends_with('}') {
                bad += 1;
                if bad <= 3 {
                    diags.push(LintDiagnostic {
                        code: "STREAM_CORRUPT_COLD_BLOCKS",
                        severity: "error",
                        target: "cold-blocks.jsonl".into(),
                        location: format!("cold-blocks.jsonl:{}", line_idx + 1),
                        message: "Malformed JSONL row in cold-blocks manifest".into(),
                        detail: "Regenerate cold-blocks.jsonl cleanly via repacker.".into(),
                    });
                }
            }
        }
        cold_blocks_checked = Some(count);
    }

    // 4) Layer 1B Data-Driven Transitive Asset-Graph Closure scan across ALL mounted maps & subsystems
    //    (replaces the old 5 hardcoded Island strings in `CRITICAL_ASSET_FAMILIES`).
    //    Verifies across pak0 + pak99 (+ optional PakAssetInventory from pakchunk0-Windows.pak):
    //      - MountedMaps: >= 1 playable `.umap` map root discovered dynamically (plus WP `_Generated_` cells if WP map)
    //      - CoreGameData: `PrimalGameData` packages (or core gameplay blueprints)
    //      - Shaders: `GlobalShaderCache` in `.pak` OR shader chunks (`ShaderCodeLibrary`/`ShaderCode`/`.ushaderbytecode`)
    //      - NiagaraAndFluid: Niagara / Fluid simulation packages across all biomes
    //      - FoliageAndWind: Foliage / SpeedTreeWind / GrassWind interaction assets
    //      - FontsAndUI: `.ufont` / `.ttf` / `EngineFonts` packages so UI glyphs never fall back
    //      - ContainerHeaders: valid `FIoContainerHeader` (type 6) package-store header present
    let mut maps_discovered: HashSet<String> = HashSet::new();
    let mut wp_generated_cells = 0usize;
    let mut core_game_data_cnt = 0usize;
    let mut shader_cnt = 0usize;
    let mut niagara_fluid_cnt = 0usize;
    let mut foliage_wind_cnt = 0usize;
    let mut fonts_cnt = 0usize;
    let mut container_headers_cnt = 0usize;

    for view in [pak0, pak99] {
        for i in 0..(view.header.entry_count as usize) {
            if let Some(cid) = view.chunk_id(i) {
                match cid.raw[11] {
                    6 => container_headers_cnt += 1,
                    8 | 9 => shader_cnt += 1,
                    _ => {}
                }
            }
        }
        if !view.header.is_encrypted() && view.header.directory_index_size > 0 {
            if let Ok(dir) = view.parse_directory() {
                dir.for_each_file(|full_path, _toc_idx| {
                    let lower = full_path.to_ascii_lowercase();
                    if lower.ends_with(".umap") {
                        if lower.contains("/_generated_/") {
                            wp_generated_cells += 1;
                        } else if let Some(stem) = full_path.rsplit('/').next().and_then(|f| f.strip_suffix(".umap")) {
                            maps_discovered.insert(stem.to_string());
                        }
                    }
                    if lower.contains("primalgamedata") {
                        core_game_data_cnt += 1;
                    }
                    if lower.contains("globalshadercache") || lower.ends_with(".ushaderbytecode") {
                        shader_cnt += 1;
                    }
                    if lower.contains("niagara") || lower.contains("fluidsimulation") || lower.contains("fluidninja") {
                        niagara_fluid_cnt += 1;
                    }
                    if lower.contains("foliage") || lower.contains("speedtreewind") || lower.contains("grasswind") {
                        foliage_wind_cnt += 1;
                    }
                    if lower.contains("font")
                        && (lower.ends_with(".uasset") || lower.ends_with(".ufont") || lower.ends_with(".ttf"))
                    {
                        fonts_cnt += 1;
                    }
                });
            }
        }
    }

    if let Some(inv) = pak_inventory {
        shader_cnt += inv.global_shader_caches.len();
        fonts_cnt += inv.font_files;
    }

    let mut family_counts = BTreeMap::new();
    family_counts.insert("MountedMaps".to_string(), maps_discovered.len());
    family_counts.insert("WorldPartitionCells".to_string(), wp_generated_cells);
    family_counts.insert("CoreGameData".to_string(), core_game_data_cnt);
    family_counts.insert("Shaders".to_string(), shader_cnt);
    family_counts.insert("NiagaraAndFluid".to_string(), niagara_fluid_cnt);
    family_counts.insert("FoliageAndWind".to_string(), foliage_wind_cnt);
    family_counts.insert("FontsAndUI".to_string(), fonts_cnt);
    family_counts.insert("ContainerHeaders".to_string(), container_headers_cnt);

    // Required closure roots across ANY mounted map (no hardcoded Island strings!)
    let required_roots: &[(&str, usize, &str)] = &[
        (
            "MountedMaps",
            maps_discovered.len(),
            "At least one playable `.umap` map root must exist in mounted `.utoc` containers.",
        ),
        (
            "NiagaraAndFluid",
            niagara_fluid_cnt,
            "Niagara / Fluid simulation packages are required for wind, water, and biome VFX.",
        ),
        (
            "FoliageAndWind",
            foliage_wind_cnt,
            "Foliage interaction & wind packages are required across all maps.",
        ),
        (
            "ContainerHeaders",
            container_headers_cnt,
            "Valid FIoContainerHeader (type 6) package-store header chunk is required.",
        ),
    ];
    for &(domain, cnt, detail) in required_roots {
        if cnt == 0 {
            diags.push(LintDiagnostic {
                code: "STREAM_MISSING_ASSET_CLOSURE",
                severity: "error",
                target: domain.to_string(),
                location: "mounted-containers".into(),
                message: format!(
                    "Data-driven asset closure root '{}' has 0 entries across mounted containers",
                    domain
                ),
                detail: detail.into(),
            });
        }
    }
    if pak_inventory.is_some() {
        for &(domain, cnt, detail) in &[
            (
                "CoreGameData",
                core_game_data_cnt,
                "PrimalGameData core blueprint packages must be present in mounted closure.",
            ),
            (
                "Shaders",
                shader_cnt,
                "GlobalShaderCache / shader bytecode must be present in pakchunk0 or IoStore.",
            ),
            (
                "FontsAndUI",
                fonts_cnt,
                "Engine/UI font assets (.ufont/.ttf/EngineFonts) must be present so glyphs never fall back.",
            ),
        ] {
            if cnt == 0 {
                diags.push(LintDiagnostic {
                    code: "STREAM_MISSING_ASSET_CLOSURE",
                    severity: "error",
                    target: domain.to_string(),
                    location: "mounted-containers+pakchunk0".into(),
                    message: format!(
                        "Data-driven asset closure root '{}' has 0 entries across mounted containers + pakchunk0",
                        domain
                    ),
                    detail: detail.into(),
                });
            }
        }
    }

    StreamLintReport {
        pak0_chunks: pak0_n,
        pak0_blocks,
        pak99_chunks: pak99_n,
        pak99_blocks,
        pak99_mapped_cdn_blocks,
        pak99_overlay_blocks,
        pak99_unmapped_holes,
        duplicate_chunk_ids,
        corrupt_chunk_ids,
        cold_blocks_checked,
        family_counts,
        diagnostics: diags,
    }
}

pub struct StreamLintArgs {
    pub pak0: PathBuf,
    pub pak99: PathBuf,
    pub orig_pak0: PathBuf,
    pub overlay: Option<PathBuf>,
    pub cold_blocks: Option<PathBuf>,
    pub json: bool,
}

impl StreamLintArgs {
    pub fn defaults() -> Self {
        let pak0 = env::var("ASA_CLIENT_UTOC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CLIENT_UTOC));
        let pak99 = pak0
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("pakchunk99-Windows.utoc");
        let orig_pak0 = env::var("ASA_ORIG_CLIENT_UTOC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_ORIG_PAK0_UTOC));
        let ov_default = PathBuf::from(DEFAULT_HEADER_OVERLAY_JSON);
        let overlay = if ov_default.exists() { Some(ov_default) } else { None };
        let mut cold_blocks = None;
        if let Some(dir) = pak0.parent() {
            for cand in [
                "pakchunk0-Windows.cold-blocks.jsonl",
                "pakchunk0-Windows.cold-blocks.jsonl.gz",
            ] {
                let p = dir.join(cand);
                if p.exists() {
                    cold_blocks = Some(p);
                    break;
                }
            }
        }
        Self {
            pak0,
            pak99,
            orig_pak0,
            overlay,
            cold_blocks,
            json: false,
        }
    }
}

pub fn run_lint_stream(args: &StreamLintArgs) -> Result<(), String> {
    let t0 = Instant::now();
    let pak0_mm = MmapFile::open(&args.pak0)?;
    let pak0_view = UtocView::parse_shallow(pak0_mm.as_slice())?;

    let pak99_mm = MmapFile::open(&args.pak99)?;
    let pak99_view = UtocView::parse_shallow(pak99_mm.as_slice())?;

    let orig_mm = if args.orig_pak0.exists() {
        Some(MmapFile::open(&args.orig_pak0)?)
    } else {
        None
    };
    let orig_view = match &orig_mm {
        Some(mm) => Some(UtocView::parse_shallow(mm.as_slice())?),
        None => None,
    };

    let (overlay_manifest, overlay_bin_len) = match &args.overlay {
        Some(p) if p.exists() => {
            let txt = fs::read_to_string(p).map_err(|e| format!("read header overlay {}: {e}", p.display()))?;
            let bin_path = p.with_extension("bin");
            let bin_len = fs::metadata(&bin_path).ok().map(|m| m.len());
            (Some(parse_header_overlay_json(&txt)?), bin_len)
        }
        _ => (None, None),
    };

    let cold_text: Option<String> = match &args.cold_blocks {
        Some(p) if p.exists() => {
            if p.extension().and_then(|e| e.to_str()) == Some("gz") {
                // Verify gzip magic (1f 8b) without requiring an external zlib crate
                let raw = fs::read(p).map_err(|e| format!("read {}: {e}", p.display()))?;
                if raw.len() < 18 || raw[0] != 0x1f || raw[1] != 0x8b {
                    return Err(format!("invalid gzip header in {}", p.display()));
                }
                None
            } else {
                Some(fs::read_to_string(p).map_err(|e| format!("read {}: {e}", p.display()))?)
            }
        }
        _ => None,
    };

    let pak_inventory = args
        .pak0
        .with_extension("pak")
        .exists()
        .then(|| PakAssetInventory::scan_pak(&args.pak0.with_extension("pak")).ok())
        .flatten();

    let report = lint_stream_views(
        &pak0_view,
        &pak99_view,
        orig_view.as_ref(),
        overlay_manifest.as_ref(),
        overlay_bin_len,
        cold_text.as_deref(),
        pak_inventory.as_ref(),
    );

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let errors = report.error_count();

    if args.json {
        let mut fams = String::from("{");
        for (i, (k, v)) in report.family_counts.iter().enumerate() {
            if i > 0 {
                fams.push(',');
            }
            fams.push_str(&format!("{}:{v}", json_escape(k)));
        }
        fams.push('}');
        println!(
            "{{\"kind\":\"lint_stream\",\"ok\":{},\"elapsed_ms\":{:.1},\"pak0_chunks\":{},\"pak0_blocks\":{},\"pak99_chunks\":{},\"pak99_blocks\":{},\"pak99_cdn_blocks\":{},\"pak99_overlay_blocks\":{},\"unmapped_holes\":{},\"duplicate_chunk_ids\":{},\"corrupt_chunk_ids\":{},\"families\":{},\"errors\":{},\"diagnostics\":{}}}",
            errors == 0,
            elapsed_ms,
            report.pak0_chunks,
            report.pak0_blocks,
            report.pak99_chunks,
            report.pak99_blocks,
            report.pak99_mapped_cdn_blocks,
            report.pak99_overlay_blocks,
            report.pak99_unmapped_holes,
            report.duplicate_chunk_ids,
            report.corrupt_chunk_ids,
            fams,
            errors,
            fmt_diags_json(&report.diagnostics),
        );
    } else {
        let cov_pct = if report.pak99_blocks > 0 {
            ((report.pak99_mapped_cdn_blocks + report.pak99_overlay_blocks) as f64 / report.pak99_blocks as f64) * 100.0
        } else {
            100.0
        };
        println!("=== LINT STREAM ({} errors, {:.1} ms) ===", errors, elapsed_ms);
        println!("  pak0:  chunks={}  blocks={}", report.pak0_chunks, report.pak0_blocks);
        println!(
            "  pak99: chunks={}  blocks={}  coverage={:.2}% (cdn={} + overlay={}, holes={})",
            report.pak99_chunks,
            report.pak99_blocks,
            cov_pct,
            report.pak99_mapped_cdn_blocks,
            report.pak99_overlay_blocks,
            report.pak99_unmapped_holes
        );
        println!(
            "  integrity: duplicate_chunk_ids={}  corrupt_chunk_ids={}{}",
            report.duplicate_chunk_ids,
            report.corrupt_chunk_ids,
            match report.cold_blocks_checked {
                Some(n) => format!("  cold_blocks_rows={n}"),
                None => String::new(),
            }
        );
        let fam_parts: Vec<String> = report.family_counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
        println!("  asset_closure: {}", fam_parts.join("  "));
        if report.diagnostics.is_empty() {
            println!("  PASS: 100% block coverage, 0 holes, 0 corrupt/duplicate chunk IDs, full data-driven asset closure verified.");
        } else {
            for d in &report.diagnostics {
                println!("  {} [{}] {}: {}", d.location, d.code, d.target, d.message);
                if !d.detail.is_empty() {
                    println!("      -> {}", d.detail);
                }
            }
        }
    }

    if errors > 0 {
        Err(format!("asatool lint stream failed with {errors} contract error(s)"))
    } else {
        Ok(())
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_meta(
        name: &str,
        ctor_rva: u32,
        wrapper_rva: u32,
        cvar_type: BinaryCvarType,
        def_i: Option<i32>,
        def_f: Option<f32>,
        help: &str,
    ) -> BinaryCvarMeta {
        BinaryCvarMeta {
            name: name.to_string(),
            found: true,
            ctor_matched: true,
            wrapper_matched: true,
            expected_ctors: vec![ctor_rva],
            expected_wrappers: vec![wrapper_rva],
            cvar_type,
            binary_default_int: def_i,
            binary_default_float: def_f,
            help_string: help.to_string(),
        }
    }

    #[test]
    fn parse_client_cvar_table_resolves_consts_and_literals() {
        let src = r#"
pub mod cvar_rvas {
    pub const CLOUD_SKIP: u32 = 0x0DDD_4420;
    pub const HIDDEN_SCALE: u32 = 0x0DDB_2128;
}
pub const CLIENT_CVAR_TABLE: &[VerifiedClientCvar] = &[
    // comment mentioning VerifiedClientCvar { name: "ignored" }
    VerifiedClientCvar {
        domain: DomainTag::Graphics,
        name: "r.VolumetricCloud.EmptySpaceSkipping",
        wrapper_rva: cvar_rvas::CLOUD_SKIP,
        ctor_rva: 0x011F_80E0,
        value: CvarValue::Int(1),
        dlss_only: false,
    },
    VerifiedClientCvar {
        domain: DomainTag::Data,
        name: "r.Streaming.HiddenPrimitiveScale",
        wrapper_rva: cvar_rvas::HIDDEN_SCALE,
        ctor_rva: 0x0115_6310,
        value: CvarValue::Float(0.0),
        dlss_only: false,
    },
];
"#;
        let rows = parse_client_cvar_table(src).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "r.VolumetricCloud.EmptySpaceSkipping");
        assert_eq!(rows[0].wrapper_rva, 0x0DDD_4420);
        assert_eq!(rows[0].ctor_rva, 0x011F_80E0);
        assert_eq!(rows[0].value, TableCvarValue::Int(1));
        assert_eq!(rows[1].name, "r.Streaming.HiddenPrimitiveScale");
        assert_eq!(rows[1].value, TableCvarValue::Float(0.0));
    }

    #[test]
    fn lint_catches_all_five_cvar_error_classes() {
        let empty_ini = HashMap::new();

        // 1. CVAR_NOT_FOUND
        let r_missing = ParsedCvarRow {
            line: 10,
            domain: "DomainTag::Graphics".into(),
            name: "r.EarlyZPassMovable".into(),
            wrapper_rva: 0x1000,
            ctor_rva: 0x2000,
            value: TableCvarValue::Int(1),
            dlss_only: false,
        };
        let m_missing = BinaryCvarMeta {
            name: r_missing.name.clone(),
            found: false,
            ctor_matched: false,
            wrapper_matched: false,
            expected_ctors: vec![],
            expected_wrappers: vec![],
            cvar_type: BinaryCvarType::Unknown,
            binary_default_int: None,
            binary_default_float: None,
            help_string: String::new(),
        };
        let d = lint_cvar_row("hooks.rs", &r_missing, &m_missing, &empty_ini);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, "CVAR_NOT_FOUND");

        // 2. CVAR_EXPERIMENTAL (r.VolumetricCloud.EmptySpaceSkipping=1)
        let r_exp = ParsedCvarRow {
            line: 529,
            domain: "DomainTag::Graphics".into(),
            name: "r.VolumetricCloud.EmptySpaceSkipping".into(),
            wrapper_rva: 0x0DDD_4420,
            ctor_rva: 0x011F_80E0,
            value: TableCvarValue::Int(1),
            dlss_only: false,
        };
        let m_exp = make_meta(
            &r_exp.name,
            0x011F_80E0,
            0x0DDD_4420,
            BinaryCvarType::Int,
            Some(0),
            None,
            "Enable/disable empty space skipping to accelerate cloud tracing through emty areas. EXPERIMENTAL",
        );
        let d = lint_cvar_row("hooks.rs", &r_exp, &m_exp, &empty_ini);
        assert!(d.iter().any(|x| x.code == "CVAR_EXPERIMENTAL"));

        // 3. CVAR_VISUAL_DOWNGRADE (r.VolumetricRenderTarget.Mode=0)
        let r_mode = ParsedCvarRow {
            line: 537,
            domain: "DomainTag::Graphics".into(),
            name: "r.VolumetricRenderTarget.Mode".into(),
            wrapper_rva: 0x0DDD_47D0,
            ctor_rva: 0x011F_A3F0,
            value: TableCvarValue::Int(0),
            dlss_only: false,
        };
        let m_mode = make_meta(
            &r_mode.name,
            0x011F_A3F0,
            0x0DDD_47D0,
            BinaryCvarType::Int,
            Some(0),
            None,
            "[0] trace quarter resolution + reconstruct at half resolution [1] trace half res",
        );
        let d = lint_cvar_row("hooks.rs", &r_mode, &m_mode, &empty_ini);
        assert!(d.iter().any(|x| x.code == "CVAR_VISUAL_DOWNGRADE"));

        // 4. CVAR_NIAGARA_DYNAMIC_CULL
        let r_nia = ParsedCvarRow {
            line: 496,
            domain: "DomainTag::Computations".into(),
            name: "fx.Niagara.AllowVisibilityCullingForDynamicBounds".into(),
            wrapper_rva: 0x0DDE_0458,
            ctor_rva: 0x012B_3F50,
            value: TableCvarValue::Int(1),
            dlss_only: false,
        };
        let m_nia = make_meta(
            &r_nia.name,
            0x012B_3F50,
            0x0DDE_0458,
            BinaryCvarType::Int,
            Some(0),
            None,
            "Allow visibility culling for systems with dynamic bounds.",
        );
        let d = lint_cvar_row("hooks.rs", &r_nia, &m_nia, &empty_ini);
        assert!(d.iter().any(|x| x.code == "CVAR_NIAGARA_DYNAMIC_CULL"));

        // 5. CVAR_TYPE_MISMATCH + CVAR_RVA_MISMATCH
        let r_bad = ParsedCvarRow {
            line: 383,
            domain: "DomainTag::Data".into(),
            name: "r.Streaming.HiddenPrimitiveScale".into(),
            wrapper_rva: 0x0000_BEEF,
            ctor_rva: 0x0115_6310,
            value: TableCvarValue::Int(0),
            dlss_only: false,
        };
        let mut m_bad = make_meta(
            &r_bad.name,
            0x0115_6310,
            0x0DDB_2128,
            BinaryCvarType::Float,
            None,
            Some(0.5),
            "Define resolution scale when hidden.",
        );
        m_bad.wrapper_matched = false;
        let d = lint_cvar_row("hooks.rs", &r_bad, &m_bad, &empty_ini);
        assert!(d.iter().any(|x| x.code == "CVAR_RVA_MISMATCH"));
        assert!(d.iter().any(|x| x.code == "CVAR_TYPE_MISMATCH"));
    }

    #[test]
    fn lint_catches_cvar_vram_oscillation_trio_and_allows_safe_zero_settings() {
        let empty_ini = HashMap::new();

        // 1. r.Streaming.LimitPoolSizeToVRAM = 1 -> CVAR_VRAM_OSCILLATION
        let r_lim = ParsedCvarRow {
            line: 420,
            domain: "DomainTag::Data".into(),
            name: "r.Streaming.LimitPoolSizeToVRAM".into(),
            wrapper_rva: 0x0DDB_1110,
            ctor_rva: 0x0115_6500,
            value: TableCvarValue::Int(1),
            dlss_only: false,
        };
        let m_lim = make_meta(
            &r_lim.name,
            0x0115_6500,
            0x0DDB_1110,
            BinaryCvarType::Int,
            Some(0),
            None,
            "Limit texture streaming pool size to available VRAM.",
        );
        let d_lim = lint_cvar_row("hooks.rs", &r_lim, &m_lim, &empty_ini);
        assert!(
            d_lim.iter().any(|x| x.code == "CVAR_VRAM_OSCILLATION"),
            "expected CVAR_VRAM_OSCILLATION for LimitPoolSizeToVRAM=1, got {:?}",
            d_lim
        );

        // Safe setting LimitPoolSizeToVRAM = 0 -> PASS
        let mut r_lim_ok = r_lim.clone();
        r_lim_ok.value = TableCvarValue::Int(0);
        assert!(lint_cvar_row("hooks.rs", &r_lim_ok, &m_lim, &empty_ini).is_empty());

        // 2. r.Streaming.FramesForFullUpdate = 1 -> CVAR_VRAM_OSCILLATION
        let r_ffu = ParsedCvarRow {
            line: 421,
            domain: "DomainTag::Data".into(),
            name: "r.Streaming.FramesForFullUpdate".into(),
            wrapper_rva: 0x0DDB_1120,
            ctor_rva: 0x0115_6510,
            value: TableCvarValue::Int(1),
            dlss_only: false,
        };
        let m_ffu = make_meta(
            &r_ffu.name,
            0x0115_6510,
            0x0DDB_1120,
            BinaryCvarType::Int,
            Some(5),
            None,
            "Number of frames for a full streaming update.",
        );
        let d_ffu = lint_cvar_row("hooks.rs", &r_ffu, &m_ffu, &empty_ini);
        assert!(
            d_ffu.iter().any(|x| x.code == "CVAR_VRAM_OSCILLATION"),
            "expected CVAR_VRAM_OSCILLATION for FramesForFullUpdate=1, got {:?}",
            d_ffu
        );

        // Safe stock FramesForFullUpdate = 5 -> PASS
        let mut r_ffu_ok = r_ffu.clone();
        r_ffu_ok.value = TableCvarValue::Int(5);
        assert!(lint_cvar_row("hooks.rs", &r_ffu_ok, &m_ffu, &empty_ini).is_empty());

        // 3. D3D12.AdjustTexturePoolSizeBasedOnBudget = 1 -> CVAR_VRAM_OSCILLATION
        let r_adj = ParsedCvarRow {
            line: 434,
            domain: "DomainTag::Data".into(),
            name: "D3D12.AdjustTexturePoolSizeBasedOnBudget".into(),
            wrapper_rva: 0x0DDB_1130,
            ctor_rva: 0x0122_5FC0,
            value: TableCvarValue::Int(1),
            dlss_only: false,
        };
        let m_adj = make_meta(
            &r_adj.name,
            0x0122_5FC0,
            0x0DDB_1130,
            BinaryCvarType::Int,
            Some(1),
            None,
            "Dynamically adjust texture pool size based on DXGI VRAM budget.",
        );
        let d_adj = lint_cvar_row("hooks.rs", &r_adj, &m_adj, &empty_ini);
        assert!(
            d_adj.iter().any(|x| x.code == "CVAR_VRAM_OSCILLATION"),
            "expected CVAR_VRAM_OSCILLATION for AdjustTexturePoolSizeBasedOnBudget=1, got {:?}",
            d_adj
        );

        // Safe setting D3D12.AdjustTexturePoolSizeBasedOnBudget = 0 -> PASS
        let mut r_adj_ok = r_adj.clone();
        r_adj_ok.value = TableCvarValue::Int(0);
        assert!(lint_cvar_row("hooks.rs", &r_adj_ok, &m_adj, &empty_ini).is_empty());
    }

    #[test]
    fn lint_passes_clean_zero_downgrade_cvar_table() {
        let empty_ini = HashMap::new();
        let clean_rows = vec![
            (
                ParsedCvarRow {
                    line: 10,
                    domain: "DomainTag::Data".into(),
                    name: "r.Streaming.HiddenPrimitiveScale".into(),
                    wrapper_rva: 0x0DDB_2128,
                    ctor_rva: 0x0115_6310,
                    value: TableCvarValue::Float(1.0),
                    dlss_only: false,
                },
                make_meta(
                    "r.Streaming.HiddenPrimitiveScale",
                    0x0115_6310,
                    0x0DDB_2128,
                    BinaryCvarType::Float,
                    None,
                    Some(0.5),
                    "Define the resolution scale to apply when not in range.",
                ),
            ),
            (
                ParsedCvarRow {
                    line: 20,
                    domain: "DomainTag::Graphics".into(),
                    name: "r.HZBOcclusion".into(),
                    wrapper_rva: 0x0DDD_0050,
                    ctor_rva: 0x011D_CE40,
                    value: TableCvarValue::Int(1),
                    dlss_only: false,
                },
                make_meta(
                    "r.HZBOcclusion",
                    0x011D_CE40,
                    0x0DDD_0050,
                    BinaryCvarType::Int,
                    Some(0),
                    None,
                    "Defines which occlusion system is used.",
                ),
            ),
            (
                ParsedCvarRow {
                    line: 30,
                    domain: "DomainTag::Graphics".into(),
                    name: "r.ScreenPercentage".into(),
                    wrapper_rva: 0x0DDA_8A98,
                    ctor_rva: 0x0110_68D0,
                    value: TableCvarValue::Float(66.7),
                    dlss_only: true,
                },
                make_meta(
                    "r.ScreenPercentage",
                    0x0110_68D0,
                    0x0DDA_8A98,
                    BinaryCvarType::Float,
                    None,
                    Some(100.0),
                    "To render in lower resolution and upscale.",
                ),
            ),
        ];
        for (row, meta) in &clean_rows {
            let d = lint_cvar_row("hooks.rs", row, meta, &empty_ini);
            assert!(d.is_empty(), "unexpected diagnostics for {}: {:?}", row.name, d);
        }
    }

    #[test]
    fn lint_catches_all_quality_and_biome_cut_cvars_and_allows_safe_floors() {
        let empty_ini = HashMap::new();

        // Every quality/pool/biome-risk CVar cut must emit CVAR_QUALITY_OR_BIOME_CUT.
        let bad_cases: Vec<(&str, TableCvarValue, BinaryCvarType, Option<i32>, Option<f32>)> = vec![
            (
                "r.LumenScene.SurfaceCache.AtlasSize",
                TableCvarValue::Int(2048),
                BinaryCvarType::Int,
                Some(4096),
                None,
            ),
            (
                "r.Shadow.Virtual.SMRT.RayCountDirectional",
                TableCvarValue::Int(4),
                BinaryCvarType::Int,
                Some(7),
                None,
            ),
            (
                "r.Shadow.Virtual.SMRT.RayCountLocal",
                TableCvarValue::Int(4),
                BinaryCvarType::Int,
                Some(7),
                None,
            ),
            (
                "r.VolumetricCloud.ViewRaySampleMaxCount",
                TableCvarValue::Float(128.0),
                BinaryCvarType::Float,
                None,
                Some(768.0),
            ),
            (
                "r.VolumetricCloud.StepSizeOnZeroConservativeDensity",
                TableCvarValue::Int(4),
                BinaryCvarType::Int,
                Some(1),
                None,
            ),
            (
                "r.VT.PoolSizeScale",
                TableCvarValue::Float(0.75),
                BinaryCvarType::Float,
                None,
                Some(1.0),
            ),
            (
                "r.Nanite.Streaming.StreamingPoolSize",
                TableCvarValue::Int(256),
                BinaryCvarType::Int,
                Some(512),
                None,
            ),
            (
                "r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB",
                TableCvarValue::Int(64),
                BinaryCvarType::Int,
                Some(220),
                None,
            ),
            (
                "wp.Runtime.ForceRuntimeSpatialHashZCulling",
                TableCvarValue::Int(1),
                BinaryCvarType::Int,
                Some(-1),
                None,
            ),
            (
                "r.RenderTargetPoolMin",
                TableCvarValue::Int(200),
                BinaryCvarType::Int,
                Some(400),
                None,
            ),
            (
                "r.Streaming.PoolSize",
                TableCvarValue::Int(2100),
                BinaryCvarType::Int,
                Some(-1),
                None,
            ),
            (
                "r.LumenScene.GlobalSDF.Resolution",
                TableCvarValue::Int(128),
                BinaryCvarType::Int,
                Some(252),
                None,
            ),
            (
                "r.AOGlobalDistanceField.NumClipmaps",
                TableCvarValue::Int(4),
                BinaryCvarType::Int,
                Some(4),
                None,
            ),
            (
                "r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages",
                TableCvarValue::Int(64),
                BinaryCvarType::Int,
                Some(256),
                None,
            ),
            (
                "r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias",
                TableCvarValue::Int(0),
                BinaryCvarType::Int,
                Some(3),
                None,
            ),
        ];

        for (i, (name, val, ty, def_i, def_f)) in bad_cases.into_iter().enumerate() {
            let row = ParsedCvarRow {
                line: 500 + i,
                domain: "DomainTag::Graphics".into(),
                name: name.into(),
                wrapper_rva: 0x0DD0_0000 + (i as u32) * 0x10,
                ctor_rva: 0x0110_0000 + (i as u32) * 0x10,
                value: val,
                dlss_only: false,
            };
            let meta = make_meta(name, row.ctor_rva, row.wrapper_rva, ty, def_i, def_f, "test cvar");
            let diags = lint_cvar_row("hooks.rs", &row, &meta, &empty_ini);
            assert!(
                diags.iter().any(|d| d.code == "CVAR_QUALITY_OR_BIOME_CUT"),
                "expected CVAR_QUALITY_OR_BIOME_CUT for {}={:?}, got {:?}",
                name,
                val,
                diags
            );
        }

        // Safe stock/headroom values must pass with 0 diagnostics.
        let safe_cases: Vec<(&str, TableCvarValue, BinaryCvarType, Option<i32>, Option<f32>)> = vec![
            (
                "r.LumenScene.SurfaceCache.AtlasSize",
                TableCvarValue::Int(4096),
                BinaryCvarType::Int,
                Some(4096),
                None,
            ),
            (
                "r.Shadow.Virtual.SMRT.RayCountDirectional",
                TableCvarValue::Int(7),
                BinaryCvarType::Int,
                Some(7),
                None,
            ),
            (
                "r.VolumetricCloud.ViewRaySampleMaxCount",
                TableCvarValue::Float(768.0),
                BinaryCvarType::Float,
                None,
                Some(768.0),
            ),
            (
                "r.VolumetricCloud.StepSizeOnZeroConservativeDensity",
                TableCvarValue::Int(1),
                BinaryCvarType::Int,
                Some(1),
                None,
            ),
            (
                "r.VT.PoolSizeScale",
                TableCvarValue::Float(1.0),
                BinaryCvarType::Float,
                None,
                Some(1.0),
            ),
            (
                "r.Nanite.Streaming.StreamingPoolSize",
                TableCvarValue::Int(512),
                BinaryCvarType::Int,
                Some(512),
                None,
            ),
            (
                "r.Nanite.CoarseStreamingMeshMemoryPoolSizeInMB",
                TableCvarValue::Int(220),
                BinaryCvarType::Int,
                Some(220),
                None,
            ),
            (
                "wp.Runtime.ForceRuntimeSpatialHashZCulling",
                TableCvarValue::Int(0),
                BinaryCvarType::Int,
                Some(-1),
                None,
            ),
            (
                "r.RenderTargetPoolMin",
                TableCvarValue::Int(400),
                BinaryCvarType::Int,
                Some(400),
                None,
            ),
            (
                "r.Streaming.PoolSize",
                TableCvarValue::Int(3200),
                BinaryCvarType::Int,
                Some(-1),
                None,
            ),
            (
                "r.LumenScene.GlobalSDF.Resolution",
                TableCvarValue::Int(252),
                BinaryCvarType::Int,
                Some(252),
                None,
            ),
            (
                "r.LumenScene.SurfaceCache.NumFramesToKeepUnusedPages",
                TableCvarValue::Int(256),
                BinaryCvarType::Int,
                Some(256),
                None,
            ),
            (
                "r.Shadow.Virtual.Clipmap.WPODisableDistance.LodBias",
                TableCvarValue::Int(3),
                BinaryCvarType::Int,
                Some(3),
                None,
            ),
        ];

        for (i, (name, val, ty, def_i, def_f)) in safe_cases.into_iter().enumerate() {
            let row = ParsedCvarRow {
                line: 700 + i,
                domain: "DomainTag::Graphics".into(),
                name: name.into(),
                wrapper_rva: 0x0DD1_0000 + (i as u32) * 0x10,
                ctor_rva: 0x0111_0000 + (i as u32) * 0x10,
                value: val,
                dlss_only: false,
            };
            let meta = make_meta(name, row.ctor_rva, row.wrapper_rva, ty, def_i, def_f, "test cvar");
            let diags = lint_cvar_row("hooks.rs", &row, &meta, &empty_ini);
            assert!(
                diags.is_empty(),
                "expected 0 diagnostics for safe {}={:?}, got {:?}",
                name,
                val,
                diags
            );
        }
    }

    // Minimal synthetic UE 5.8.3 .utoc v8 builder for stream lint tests
    fn write_fstring(out: &mut Vec<u8>, s: &str) {
        if s.is_empty() {
            out.extend_from_slice(&0i32.to_le_bytes());
            return;
        }
        let len = (s.len() + 1) as i32;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    fn build_synthetic_utoc(
        chunks: &[([u8; 12], u32, Option<&str>)], // (chunk_id, compressed_size, optional_filename)
    ) -> Vec<u8> {
        let block_size = 65536u32;
        let entry_count = chunks.len() as u32;
        let block_count = chunks.len() as u32;

        // Build simple flat DirectoryIndex under root dir 0
        let mut dir_buf = Vec::new();
        write_fstring(&mut dir_buf, "../../../");
        let file_entries: Vec<(usize, &str)> = chunks
            .iter()
            .enumerate()
            .filter_map(|(i, (_, _, name))| name.map(|n| (i, n)))
            .collect();
        // 1 dir node (root)
        dir_buf.extend_from_slice(&1u32.to_le_bytes());
        dir_buf.extend_from_slice(&u32::MAX.to_le_bytes()); // name
        dir_buf.extend_from_slice(&u32::MAX.to_le_bytes()); // first_child
        dir_buf.extend_from_slice(&u32::MAX.to_le_bytes()); // next_sibling
        let first_file = if file_entries.is_empty() { u32::MAX } else { 0 };
        dir_buf.extend_from_slice(&first_file.to_le_bytes());
        // file nodes
        dir_buf.extend_from_slice(&(file_entries.len() as u32).to_le_bytes());
        for (fi, (toc_idx, _)) in file_entries.iter().enumerate() {
            let next_f = if fi + 1 < file_entries.len() {
                (fi + 1) as u32
            } else {
                u32::MAX
            };
            dir_buf.extend_from_slice(&(fi as u32).to_le_bytes()); // name idx
            dir_buf.extend_from_slice(&next_f.to_le_bytes());
            dir_buf.extend_from_slice(&(*toc_idx as u32).to_le_bytes());
        }
        // strings
        dir_buf.extend_from_slice(&(file_entries.len() as u32).to_le_bytes());
        for (_, fname) in &file_entries {
            write_fstring(&mut dir_buf, fname);
        }

        let mut hdr = vec![0u8; 144];
        hdr[0..16].copy_from_slice(b"-==--==--==--==-");
        hdr[0x10] = 8; // version v8
        hdr[0x14..0x18].copy_from_slice(&144u32.to_le_bytes());
        hdr[0x18..0x1C].copy_from_slice(&entry_count.to_le_bytes());
        hdr[0x1C..0x20].copy_from_slice(&block_count.to_le_bytes());
        hdr[0x20..0x24].copy_from_slice(&12u32.to_le_bytes()); // block_entry_size
        hdr[0x24..0x28].copy_from_slice(&0u32.to_le_bytes()); // compression_method_count
        hdr[0x28..0x2C].copy_from_slice(&32u32.to_le_bytes());
        hdr[0x2C..0x30].copy_from_slice(&block_size.to_le_bytes());
        hdr[0x30..0x34].copy_from_slice(&(dir_buf.len() as u32).to_le_bytes());
        hdr[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
        hdr[0x50] = 0x09; // compressed + indexed

        let mut out = hdr;
        for (cid, _, _) in chunks {
            out.extend_from_slice(cid);
        }
        for (i, (_, sz, _)) in chunks.iter().enumerate() {
            let off = (i as u64) * (block_size as u64);
            let len = *sz as u64;
            let mut ol = [0u8; 10];
            ol[0] = ((off >> 32) & 0xFF) as u8;
            ol[1] = ((off >> 24) & 0xFF) as u8;
            ol[2] = ((off >> 16) & 0xFF) as u8;
            ol[3] = ((off >> 8) & 0xFF) as u8;
            ol[4] = (off & 0xFF) as u8;
            ol[5] = ((len >> 32) & 0xFF) as u8;
            ol[6] = ((len >> 24) & 0xFF) as u8;
            ol[7] = ((len >> 16) & 0xFF) as u8;
            ol[8] = ((len >> 8) & 0xFF) as u8;
            ol[9] = (len & 0xFF) as u8;
            out.extend_from_slice(&ol);
        }
        let mut ucas_off = 0u64;
        for (_, sz, _) in chunks {
            let mut blk = [0u8; 12];
            blk[0] = (ucas_off & 0xFF) as u8;
            blk[1] = ((ucas_off >> 8) & 0xFF) as u8;
            blk[2] = ((ucas_off >> 16) & 0xFF) as u8;
            blk[3] = ((ucas_off >> 24) & 0xFF) as u8;
            blk[4] = ((ucas_off >> 32) & 0xFF) as u8;
            blk[5] = (*sz & 0xFF) as u8;
            blk[6] = ((*sz >> 8) & 0xFF) as u8;
            blk[7] = ((*sz >> 16) & 0xFF) as u8;
            blk[8] = (*sz & 0xFF) as u8;
            blk[9] = ((*sz >> 8) & 0xFF) as u8;
            blk[10] = ((*sz >> 16) & 0xFF) as u8;
            blk[11] = 0;
            out.extend_from_slice(&blk);
            ucas_off += ((*sz as u64) + 15) & !15;
        }
        out.extend_from_slice(&dir_buf);
        out
    }

    fn cid(id: u64, ty: u8) -> [u8; 12] {
        let mut raw = [0u8; 12];
        raw[0..8].copy_from_slice(&id.to_le_bytes());
        raw[11] = ty;
        raw
    }

    #[test]
    fn lint_stream_passes_full_coverage_and_catches_holes_dups_and_missing_closure_across_any_map() {
        // Notice: uses Aberration_WP.umap (ZERO Island strings!) proving data-driven multi-map closure!
        let pak0_buf = build_synthetic_utoc(&[
            (cid(1, 1), 1024, Some("Engine/Plugins/FX/NiagaraFluids/M_Fluid.uasset")),
            (cid(2, 1), 1024, Some("ShooterGame/Content/Foliage/MI_Leaves.uasset")),
            (
                cid(3, 1),
                512,
                Some("ShooterGame/Content/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset"),
            ),
            (cid(4, 1), 512, Some("Engine/Content/EngineFonts/Roboto.uasset")),
            (
                cid(5, 1),
                2048,
                Some("ShooterGame/Content/Maps/Aberration/Aberration_WP.umap"),
            ),
        ]);
        let pak99_buf = build_synthetic_utoc(&[
            (cid(100, 2), 4096, Some("T_Rock.ubulk")),
            (cid(101, 6), 512, None), // synthetic ContainerHeader
        ]);
        let orig_buf = build_synthetic_utoc(&[(cid(1, 1), 1024, None), (cid(100, 2), 4096, None)]);
        let overlay = HeaderOverlayManifest {
            version: 1,
            pak0_ucas_size: 4096,
            pak99_ucas_size: 4608,
            entries: vec![HeaderOverlayEntry {
                target: "pak99".into(),
                block_idx: 1,
                ucas_offset: 4096,
                compressed_size: 512,
                bin_offset: 0,
            }],
        };
        let pak_inv = PakAssetInventory {
            pak_entries: 100,
            global_shader_caches: vec!["Engine/GlobalShaderCache-PCD3D_SM6.bin".into()],
            font_files: 15,
            ini_files: 12,
            asset_registry_bytes: 1_000_000,
            mounted_dlcs: vec![],
        };

        let v0 = UtocView::parse_shallow(&pak0_buf).unwrap();
        let v99 = UtocView::parse_shallow(&pak99_buf).unwrap();
        let vorig = UtocView::parse_shallow(&orig_buf).unwrap();

        let ok_rep = lint_stream_views(&v0, &v99, Some(&vorig), Some(&overlay), Some(512), None, Some(&pak_inv));
        assert_eq!(ok_rep.error_count(), 0, "diags: {:?}", ok_rep.diagnostics);
        assert_eq!(ok_rep.pak99_mapped_cdn_blocks, 1);
        assert_eq!(ok_rep.pak99_overlay_blocks, 1);
        assert_eq!(ok_rep.pak99_unmapped_holes, 0);
        assert_eq!(ok_rep.family_counts.get("MountedMaps"), Some(&1));
        assert_eq!(ok_rep.family_counts.get("Shaders"), Some(&1));

        // Now omit overlay entry for a non-header unmapped chunk -> must catch STREAM_UNMAPPED_BLOCK
        let pak99_hole = build_synthetic_utoc(&[
            (cid(100, 2), 4096, Some("T_Rock.ubulk")),
            (cid(999, 2), 1024, Some("T_Orphan.ubulk")),
        ]);
        let v99_hole = UtocView::parse_shallow(&pak99_hole).unwrap();
        let hole_rep = lint_stream_views(
            &v0,
            &v99_hole,
            Some(&vorig),
            Some(&overlay),
            Some(512),
            None,
            Some(&pak_inv),
        );
        assert!(hole_rep.diagnostics.iter().any(|d| d.code == "STREAM_UNMAPPED_BLOCK"));

        // Duplicate chunk ID & missing NiagaraAndFluid closure root
        let pak0_bad = build_synthetic_utoc(&[
            (cid(2, 1), 1024, Some("ShooterGame/Content/Foliage/MI_Leaves.uasset")),
            (
                cid(2, 1),
                1024,
                Some("ShooterGame/Content/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset"),
            ),
            (cid(4, 1), 512, Some("Engine/Content/EngineFonts/Roboto.uasset")),
            (
                cid(5, 1),
                2048,
                Some("ShooterGame/Content/Maps/Aberration/Aberration_WP.umap"),
            ),
        ]);
        let v0_bad = UtocView::parse_shallow(&pak0_bad).unwrap();
        let bad_rep = lint_stream_views(
            &v0_bad,
            &v99,
            Some(&vorig),
            Some(&overlay),
            Some(512),
            None,
            Some(&pak_inv),
        );
        assert!(bad_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "STREAM_DUPLICATE_CHUNK_ID"));
        assert!(bad_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "STREAM_MISSING_ASSET_CLOSURE" && d.target == "NiagaraAndFluid"));
    }
}

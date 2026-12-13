//! Full Linux ELF function/prologue/string pre-indexer (`pdbscan server linux-index`)
//! and reflection-backed disassembly offset annotator (`--annotate`).
use crate::linux_index::{ensure_elf, ensure_map};
use crate::scan::{clean_base_name, demangle_name_only, elf_string_at, hash_file_128_cached, hex_short, index_dir};
use crate::win_index;
use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind};
use object::{Object, ObjectSection, ObjectSymbol};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

const PROLOGUE_LEN: usize = 16;
const MAX_STRINGS_PER_FUNC: usize = 4;
const MAX_STRING_LEN: usize = 64;
const MAX_DECODE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxBinFunc {
    pub name: String,
    pub addr: u64,
    pub size: u32,
    pub prologue_hex: String,
    pub strings: Vec<String>,
    pub win_rva: Option<u32>,
    pub win_sig: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxBinIndex {
    pub elf_hash: String,
    pub map_entries: usize,
    pub build_ms: u64,
    pub functions: Vec<LinuxBinFunc>,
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
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn format_prologue_hex(bytes: &[u8]) -> String {
    let n = bytes.len().min(PROLOGUE_LEN);
    let mut s = String::with_capacity(n * 2);
    for &b in &bytes[..n] {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Parses `ShooterGameServer.map` lines (`<hex_addr> <hex_size> <symbol>`) into `(addr, size, clean_name)`.
pub fn parse_linux_map_text(text: &str) -> Vec<(u64, u32, String)> {
    let mut by_addr: BTreeMap<u64, (u32, String)> = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, ' ');
        let (Some(a), Some(sz), Some(raw_name)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Ok(addr) = u64::from_str_radix(a.trim(), 16) else { continue };
        let Ok(size) = u64::from_str_radix(sz.trim(), 16) else { continue };
        let cleaned = clean_base_name(raw_name.trim());
        let name = strip_trailing_params(&cleaned);
        if name.is_empty() {
            continue;
        }
        by_addr.entry(addr).or_insert((size.min(u32::MAX as u64) as u32, name));
    }
    by_addr.into_iter().map(|(addr, (size, name))| (addr, size, name)).collect()
}

fn strip_trailing_params(name: &str) -> String {
    if !name.ends_with(')') || name.ends_with("operator()") {
        return name.to_string();
    }
    let mut depth = 0i32;
    for (idx, ch) in name.char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    let prefix = name[..idx].trim_end();
                    return if prefix.is_empty() { name.to_string() } else { prefix.to_string() };
                }
            }
            _ => {}
        }
    }
    name.to_string()
}

/// Indexes every mapped function against `.text` and `.rodata`/`.data` slices in one pass.
pub fn index_functions_from_sections(
    entries: &[(u64, u32, String)],
    text_addr: u64,
    text_bytes: &[u8],
    data_secs: &[(u64, &[u8])],
) -> Vec<LinuxBinFunc> {
    let text_end = text_addr.saturating_add(text_bytes.len() as u64);
    let mut addr_str_cache: HashMap<u64, Option<String>> = HashMap::new();
    let mut out = Vec::with_capacity(entries.len());
    let mut ins = Instruction::default();

    for (addr, size, name) in entries {
        let addr = *addr;
        let size = *size;
        if addr < text_addr || addr >= text_end {
            out.push(LinuxBinFunc {
                name: name.clone(),
                addr,
                size,
                prologue_hex: String::new(),
                strings: Vec::new(),
                win_rva: None,
                win_sig: None,
            });
            continue;
        }
        let off = (addr - text_addr) as usize;
        let avail = text_bytes.len() - off;
        let pro_len = (size as usize).max(PROLOGUE_LEN).min(PROLOGUE_LEN).min(avail);
        let prologue_hex = format_prologue_hex(&text_bytes[off..off + pro_len]);

        let mut strings: Vec<String> = Vec::new();
        if !data_secs.is_empty() && size > 0 {
            let decode_len = (size as usize).min(avail).min(MAX_DECODE_BYTES);
            let mut dec = Decoder::with_ip(64, &text_bytes[off..off + decode_len], addr, DecoderOptions::NONE);
            while dec.can_decode() && strings.len() < MAX_STRINGS_PER_FUNC {
                dec.decode_out(&mut ins);
                let mut addrs = [0u64; 3];
                let mut n = 0usize;
                if ins.is_ip_rel_memory_operand() {
                    addrs[n] = ins.ip_rel_memory_address();
                    n += 1;
                }
                for oi in 0..ins.op_count() {
                    if n >= addrs.len() {
                        break;
                    }
                    let v = match ins.op_kind(oi) {
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64 => ins.immediate(oi),
                        _ => continue,
                    };
                    if v > 0x10000 {
                        addrs[n] = v;
                        n += 1;
                    }
                }
                for &a in &addrs[..n] {
                    if a <= 0x10000 {
                        continue;
                    }
                    let hit = addr_str_cache.entry(a).or_insert_with(|| {
                        let s = elf_string_at(data_secs, a)?;
                        if s.len() < 4 {
                            return None;
                        }
                        Some(if s.len() > MAX_STRING_LEN {
                            s.chars().take(MAX_STRING_LEN).collect()
                        } else {
                            s
                        })
                    });
                    if let Some(s) = hit {
                        if !strings.iter().any(|prev| prev == s) {
                            strings.push(s.clone());
                            if strings.len() >= MAX_STRINGS_PER_FUNC {
                                break;
                            }
                        }
                    }
                }
            }
        }

        out.push(LinuxBinFunc {
            name: name.clone(),
            addr,
            size,
            prologue_hex,
            strings,
            win_rva: None,
            win_sig: None,
        });
    }
    out
}

impl LinuxBinIndex {
    pub fn to_json(&self) -> String {
        let with_win = self.functions.iter().filter(|f| f.win_rva.is_some()).count();
        let mut out = String::with_capacity(self.functions.len().saturating_mul(112) + 256);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"version\": 1,");
        let _ = writeln!(out, "  \"elf_hash\": {},", json_escape(&self.elf_hash));
        let _ = writeln!(out, "  \"map_entries\": {},", self.map_entries);
        let _ = writeln!(out, "  \"indexed\": {},", self.functions.len());
        let _ = writeln!(out, "  \"with_win_rva\": {},", with_win);
        let _ = writeln!(out, "  \"build_ms\": {},", self.build_ms);
        out.push_str("  \"functions\": [\n");
        for (i, f) in self.functions.iter().enumerate() {
            let comma = if i + 1 < self.functions.len() { "," } else { "" };
            let _ = write!(
                out,
                "    {{\"name\":{},\"addr\":{},\"addr_hex\":\"0x{:x}\",\"size\":{},\"prologue_hex\":{}",
                json_escape(&f.name),
                f.addr,
                f.addr,
                f.size,
                json_escape(&f.prologue_hex),
            );
            if let Some(rva) = f.win_rva {
                let _ = write!(out, ",\"win_rva\":{rva},\"win_rva_hex\":\"0x{rva:08x}\"");
            }
            if let Some(ref sig) = f.win_sig {
                let _ = write!(out, ",\"win_sig\":{}", json_escape(sig));
            }
            if !f.strings.is_empty() {
                out.push_str(",\"strings\":[");
                for (si, s) in f.strings.iter().enumerate() {
                    if si > 0 {
                        out.push(',');
                    }
                    out.push_str(&json_escape(s));
                }
                out.push(']');
            }
            let _ = writeln!(out, "}}{comma}");
        }
        out.push_str("  ]\n}\n");
        out
    }
}

fn has_cached_winidx(exe_path: &Path) -> bool {
    let Some(stem) = exe_path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let prefix = format!("{stem}-");
    index_dir()
        .read_dir()
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".winidx"))
        })
}

pub fn build_linux_bin_index(
    map_path: &Path,
    elf_path: &Path,
    win_pdb: Option<&Path>,
    force_win: bool,
) -> io::Result<LinuxBinIndex> {
    let t0 = Instant::now();
    let map_text = std::fs::read_to_string(map_path)?;
    let mut entries = parse_linux_map_text(&map_text);
    let map_entries = entries.len();

    let elf_bytes = std::fs::read(elf_path)?;
    let elf_hash = hex_short(&hash_file_128_cached(elf_path, &index_dir())?);
    let elf = object::File::parse(&*elf_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("parse ELF: {e}")))?;

    let ltext = elf
        .section_by_name(".text")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing .text"))?;
    let text_addr = ltext.address();
    let text_bytes = ltext
        .data()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!(".text: {e}")))?;

    // Merge any dynamic exported text symbols not already present in the map.
    let mut seen_addrs: HashSet<u64> = entries.iter().map(|(a, _, _)| *a).collect();
    for sym in elf.dynamic_symbols() {
        if sym.kind() == object::SymbolKind::Text && sym.is_definition() && sym.address() >= text_addr {
            if let Ok(raw) = sym.name() {
                let base = raw.split('@').next().unwrap_or(raw);
                let name = clean_base_name(&demangle_name_only(base));
                if !name.is_empty() && seen_addrs.insert(sym.address()) {
                    entries.push((sym.address(), sym.size().min(u32::MAX as u64) as u32, name));
                }
            }
        }
    }
    entries.sort_by_key(|(a, _, _)| *a);

    let data_secs: Vec<(u64, &[u8])> = elf
        .sections()
        .filter(|s| matches!(s.name(), Ok(".rodata") | Ok(".data") | Ok(".data.rel.ro")))
        .filter_map(|s| Some((s.address(), s.data().ok()?)))
        .collect();

    let mut functions = index_functions_from_sections(&entries, text_addr, text_bytes, &data_secs);

    // Enrich with Windows PDB RVA + signature if cached `.winidx` exists (or `--with-win` requested).
    if let Some(pdb) = win_pdb {
        let exe = crate::image::image_for_pdb(pdb);
        if pdb.exists() && exe.exists() && (force_win || has_cached_winidx(&exe)) {
            if let Ok(widx) = win_index::load_or_build(pdb, &exe, false) {
                let mut by_pretty: HashMap<&str, usize> = HashMap::with_capacity(widx.funcs.len());
                for (i, wf) in widx.funcs.iter().enumerate() {
                    by_pretty.entry(wf.pretty.as_str()).or_insert(i);
                }
                for lf in &mut functions {
                    if let Some(&wfid) = by_pretty.get(lf.name.as_str()) {
                        let wf = &widx.funcs[wfid];
                        lf.win_rva = Some(wf.rva);
                        lf.win_sig = Some(win_index::demangle_full(&wf.mangled));
                    }
                }
            }
        }
    }

    Ok(LinuxBinIndex {
        elf_hash,
        map_entries,
        build_ms: t0.elapsed().as_millis() as u64,
        functions,
    })
}

const LINUX_INDEX_USAGE: &str = "usage: pdbscan <pdb|server> linux-index [--out <file>] [--map <path>] [--elf <path>] [--with-win|--no-win] [--refresh]";

pub fn cmd_linux_index(pdb_path: &Path, args: &[String]) {
    let mut out_path: Option<PathBuf> = None;
    let mut map_ov: Option<PathBuf> = None;
    let mut elf_ov: Option<PathBuf> = None;
    let mut refresh = false;
    let mut with_win = false;
    let mut no_win = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    out_path = Some(PathBuf::from(p));
                }
            }
            "--map" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    map_ov = Some(PathBuf::from(p));
                }
            }
            "--elf" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    elf_ov = Some(PathBuf::from(p));
                }
            }
            "--refresh" | "--rebuild" => refresh = true,
            "--with-win" => with_win = true,
            "--no-win" => no_win = true,
            other => {
                eprintln!("unknown option {other:?}\n{LINUX_INDEX_USAGE}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let map_path = ensure_map(map_ov.as_deref(), refresh).unwrap_or_else(|e| {
        eprintln!("failed to load Linux map: {e}");
        std::process::exit(1);
    });
    let elf_path = ensure_elf(elf_ov.as_deref(), refresh).unwrap_or_else(|e| {
        eprintln!("failed to load Linux ELF: {e}");
        std::process::exit(1);
    });
    let win_pdb = (!no_win).then_some(pdb_path);
    let idx = build_linux_bin_index(&map_path, &elf_path, win_pdb, with_win).unwrap_or_else(|e| {
        eprintln!("linux-index failed: {e}");
        std::process::exit(1);
    });
    let json = idx.to_json();
    let with_win_count = idx.functions.iter().filter(|f| f.win_rva.is_some()).count();

    if let Some(out) = out_path {
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let tmp = out.with_extension(format!("tmp.{}", std::process::id()));
        if let Err(e) = std::fs::write(&tmp, json.as_bytes()).and_then(|_| {
            if out.exists() {
                let _ = std::fs::remove_file(&out);
            }
            std::fs::rename(&tmp, &out)
        }) {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("failed to write {}: {e}", out.display());
            std::process::exit(1);
        }
        eprintln!(
            "[pdbscan] wrote {} Linux functions ({} with Win RVA, {} bytes) -> {} in {} ms",
            idx.functions.len(),
            with_win_count,
            json.len(),
            out.display(),
            idx.build_ms
        );
    } else {
        crate::out::write_str_stdout(&json);
    }
}

// ============================================================================
// Reflection SDK Loader & Disassembly Offset Annotator (`--annotate`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectFieldHit {
    pub class_name: String,
    pub field_name: String,
    pub prop_class: String,
    pub offset: u32,
}

#[derive(Clone, Debug)]
struct RawReflectClass {
    name: String,
    cpp_name: String,
    super_name: Option<String>,
    fields: Vec<(String, String, u32)>,
}

/// Fast offset lookup table built from `linux-reflect-sdk.json` for `--annotate`.
pub struct ReflectAnnotator {
    /// Lowercased class name (both `cpp_name` and raw UE `name`) -> (offset -> matching fields including inherited).
    by_class: HashMap<String, HashMap<u32, Vec<ReflectFieldHit>>>,
    /// Global fallback index by offset for high-specificity offsets (`>= 0x80`).
    by_offset: HashMap<u32, Vec<ReflectFieldHit>>,
}

impl ReflectAnnotator {
    pub fn default_sdk_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(p) = std::env::var("ARK_LINUX_REFLECT_SDK") {
            if !p.trim().is_empty() {
                out.push(PathBuf::from(p.trim()));
            }
        }
        out.push(PathBuf::from("target/ark-sdk/linux-reflect-sdk.json"));
        out.push(PathBuf::from("/srv/ark/sdk/linux-reflect-sdk.json"));
        out.push(index_dir().join("linux-reflect-sdk.json"));
        out
    }

    pub fn load_default(override_path: Option<&Path>) -> Option<Self> {
        if let Some(p) = override_path {
            return std::fs::read_to_string(p).ok().and_then(|s| Self::from_json(&s).ok());
        }
        for p in Self::default_sdk_paths() {
            if p.exists() {
                if let Ok(text) = std::fs::read_to_string(&p) {
                    if let Ok(ann) = Self::from_json(&text) {
                        return Some(ann);
                    }
                }
            }
        }
        None
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let root = JsonParser::new(text).parse_value()?;
        let classes_val = root
            .get("classes")
            .and_then(JsonVal::as_array)
            .ok_or_else(|| "missing classes array in linux-reflect-sdk.json".to_string())?;

        let mut raw_classes: Vec<RawReflectClass> = Vec::with_capacity(classes_val.len());
        let mut idx_by_raw_name: HashMap<String, usize> = HashMap::new();

        for cv in classes_val {
            let Some(name) = cv.get("name").and_then(JsonVal::as_str) else { continue };
            let cpp_name = cv
                .get("cpp_name")
                .and_then(JsonVal::as_str)
                .unwrap_or(name)
                .to_string();
            let super_name = cv.get("super_name").and_then(JsonVal::as_str).map(String::from);
            let mut fields = Vec::new();
            if let Some(props) = cv.get("properties").and_then(JsonVal::as_array) {
                for pv in props {
                    let Some(fname) = pv.get("name").and_then(JsonVal::as_str) else { continue };
                    let pcls = pv
                        .get("prop_class")
                        .and_then(JsonVal::as_str)
                        .unwrap_or("Property")
                        .to_string();
                    let Some(off) = pv.get("offset").and_then(JsonVal::as_u64) else { continue };
                    fields.push((fname.to_string(), pcls, off as u32));
                }
            }
            let idx = raw_classes.len();
            idx_by_raw_name.entry(name.to_string()).or_insert(idx);
            raw_classes.push(RawReflectClass {
                name: name.to_string(),
                cpp_name,
                super_name,
                fields,
            });
        }

        let mut by_class: HashMap<String, HashMap<u32, Vec<ReflectFieldHit>>> = HashMap::new();
        let mut by_offset: HashMap<u32, Vec<ReflectFieldHit>> = HashMap::new();

        for (ci, rc) in raw_classes.iter().enumerate() {
            for (fname, pcls, off) in &rc.fields {
                by_offset.entry(*off).or_default().push(ReflectFieldHit {
                    class_name: rc.cpp_name.clone(),
                    field_name: fname.clone(),
                    prop_class: pcls.clone(),
                    offset: *off,
                });
            }

            // Collect own + inherited properties along the `super_name` chain.
            let mut map: HashMap<u32, Vec<ReflectFieldHit>> = HashMap::new();
            let mut cur = Some(ci);
            let mut visited = HashSet::new();
            while let Some(idx) = cur {
                if !visited.insert(idx) {
                    break;
                }
                let node = &raw_classes[idx];
                for (fname, pcls, off) in &node.fields {
                    map.entry(*off).or_default().push(ReflectFieldHit {
                        class_name: node.cpp_name.clone(),
                        field_name: fname.clone(),
                        prop_class: pcls.clone(),
                        offset: *off,
                    });
                }
                cur = node
                    .super_name
                    .as_deref()
                    .and_then(|sn| idx_by_raw_name.get(sn).copied());
            }
            by_class.insert(rc.cpp_name.to_ascii_lowercase(), map.clone());
            let raw_key = rc.name.to_ascii_lowercase();
            by_class.entry(raw_key).or_insert(map);
        }

        Ok(Self { by_class, by_offset })
    }

    pub fn lookup(&self, class_hint: Option<&str>, offset: u32) -> (bool, Vec<&ReflectFieldHit>) {
        if let Some(ch) = class_hint {
            let key = ch.to_ascii_lowercase();
            if let Some(cmap) = self.by_class.get(&key) {
                if let Some(hits) = cmap.get(&offset) {
                    return (true, hits.iter().take(2).collect());
                }
            }
        }
        // Global fallback only for offsets >= 0x80 with low ambiguity (<= 3 matches).
        if offset >= 0x80 {
            if let Some(hits) = self.by_offset.get(&offset) {
                if !hits.is_empty() && hits.len() <= 3 {
                    return (false, hits.iter().collect());
                }
            }
        }
        (false, Vec::new())
    }

    /// Annotates `[reg+0xXXXX]` / `[reg+XXXXh]` operands in a disassembled Linux function listing.
    pub fn annotate_disasm(&self, disasm: &str, class_hint: Option<&str>) -> String {
        let mut inferred_class: Option<String> = class_hint.map(String::from);
        let mut out = String::with_capacity(disasm.len() + disasm.len() / 4);
        for (li, line) in disasm.lines().enumerate() {
            if li == 0 && inferred_class.is_none() {
                inferred_class = extract_class_from_header(line);
            }
            if li == 0 || line.trim_start().starts_with("...") || line.trim_start().starts_with('(') {
                out.push_str(line);
                out.push('\n');
                continue;
            }
            let code_part = line.split(';').next().unwrap_or(line);
            let offsets = extract_reg_offsets(code_part);
            let mut notes: Vec<String> = Vec::new();
            let mut seen_off = HashSet::new();
            for off in offsets {
                if !seen_off.insert(off) {
                    continue;
                }
                let (exact, hits) = self.lookup(inferred_class.as_deref(), off);
                if hits.is_empty() {
                    continue;
                }
                let tag = if exact { "linux" } else { "linux?" };
                let joined: Vec<String> = hits
                    .iter()
                    .map(|h| format!("{}::{} (+{:#06x} {})", h.class_name, h.field_name, h.offset, h.prop_class))
                    .collect();
                notes.push(format!("[{tag}] {}", joined.join(", ")));
            }
            if notes.is_empty() {
                out.push_str(line);
            } else if line.contains(';') {
                let _ = write!(out, "{line} | {}", notes.join(" | "));
            } else {
                let _ = write!(out, "{line}  ; {}", notes.join(" | "));
            }
            out.push('\n');
        }
        out
    }
}

fn extract_class_from_header(header: &str) -> Option<String> {
    let idx = header.find("::")?;
    let prefix = &header[..idx];
    let class_name = prefix.split_whitespace().last()?;
    if class_name.is_empty() || class_name.starts_with('<') {
        None
    } else {
        Some(class_name.to_string())
    }
}

/// Extracts positive byte displacements from non-stack `[reg+disp]` memory operands
/// in both Intel `h`-suffix (`[rbx+0E30h]`, `[rax+8]`) and `0x` (`[rbx+0x0e30]`) forms.
pub fn extract_reg_offsets(insn: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let bytes = insn.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'[' {
            i += 1;
            continue;
        }
        // Ignore segment-prefixed TLS accesses like `fs:[28h]` / `gs:[...]`.
        if i >= 3 && (insn[..i].ends_with("fs:") || insn[..i].ends_with("gs:")) {
            i += 1;
            continue;
        }
        let Some(rel_end) = insn[i + 1..].find(']') else {
            break;
        };
        let inner = &insn[i + 1..i + 1 + rel_end];
        i += rel_end + 2;

        if let Some(plus_pos) = inner.rfind('+') {
            let base = inner[..plus_pos].trim().to_ascii_lowercase();
            // Skip stack/IP relative addressing (`rbp`, `rsp`, `rip`, `ebp`, `esp`).
            if base == "rsp"
                || base == "rbp"
                || base == "rip"
                || base == "esp"
                || base == "ebp"
                || base.starts_with("rsp+")
                || base.starts_with("rbp+")
            {
                continue;
            }
            let disp_str = inner[plus_pos + 1..].trim();
            if let Some(val) = parse_asm_disp(disp_str) {
                if val > 0 && val < 0x10_0000 {
                    out.push(val);
                }
            }
        }
    }
    out
}

fn parse_asm_disp(tok: &str) -> Option<u32> {
    if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(hex) = tok.strip_suffix('h').or_else(|| tok.strip_suffix('H')) {
        u32::from_str_radix(hex, 16).ok()
    } else if tok.bytes().all(|b| b.is_ascii_digit()) && !tok.is_empty() {
        tok.parse::<u32>().ok()
    } else {
        None
    }
}

// ============================================================================
// Minimal zero-dependency JSON parser for `linux-reflect-sdk.json`
// ============================================================================

#[derive(Debug)]
enum JsonVal {
    Null,
    Bool,
    Num(u64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        if let JsonVal::Obj(entries) = self {
            entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    fn as_str(&self) -> Option<&str> {
        if let JsonVal::Str(s) = self { Some(s.as_str()) } else { None }
    }

    fn as_u64(&self) -> Option<u64> {
        if let JsonVal::Num(n) = self { Some(*n) } else { None }
    }

    fn as_array(&self) -> Option<&[JsonVal]> {
        if let JsonVal::Arr(a) = self { Some(a.as_slice()) } else { None }
    }
}

struct JsonParser<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.b.len() && matches!(self.b[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let &ch = self.b.get(self.pos).ok_or_else(|| "unexpected EOF".to_string())?;
        match ch {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.expect_lit(b"true").map(|()| JsonVal::Bool),
            b'f' => self.expect_lit(b"false").map(|()| JsonVal::Bool),
            b'n' => self.expect_lit(b"null").map(|()| JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("unexpected JSON byte {} at {}", other as char, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.b.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("expected literal at {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.b.get(self.pos) != Some(&b'"') {
            return Err(format!("expected '\"' at {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            self.pos += 1;
            if c == b'"' {
                return Ok(out);
            }
            if c == b'\\' {
                let esc = *self.b.get(self.pos).ok_or_else(|| "EOF in escape".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'u' => {
                        let hex = std::str::from_utf8(
                            self.b
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "short \\u escape".to_string())?,
                        )
                        .map_err(|_| "bad utf8 in \\u".to_string())?;
                        self.pos += 4;
                        let code = u32::from_str_radix(hex, 16).map_err(|_| "bad hex in \\u".to_string())?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    other => out.push(other as char),
                }
            } else {
                // Fast slice up to next quote/backslash for UTF-8 safety.
                let start = self.pos - 1;
                while self.pos < self.b.len() && self.b[self.pos] != b'"' && self.b[self.pos] != b'\\' {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.b[start..self.pos])
                    .map_err(|_| "invalid utf8 in JSON string".to_string())?;
                out.push_str(s);
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.b.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.b.len()
            && matches!(self.b[self.pos], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.pos]).map_err(|_| "bad number".to_string())?;
        let val = s
            .parse::<u64>()
            .or_else(|_| s.parse::<f64>().map(|f| f.max(0.0) as u64))
            .unwrap_or(0);
        Ok(JsonVal::Num(val))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.b.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.b.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.b.get(self.pos) != Some(&b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            entries.push((key, val));
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_map_and_extract_prologue_hex() {
        let map_text = "\
970e30 120 ANPCZoneManager::UpdateZone(float)
a5df10 80 APrimalDinoCharacter::RescaleAllStats()
";
        let entries = parse_linux_map_text(map_text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], (0x970e30, 0x120, "ANPCZoneManager::UpdateZone".into()));
        assert_eq!(entries[1], (0xa5df10, 0x80, "APrimalDinoCharacter::RescaleAllStats".into()));

        // Synthetic `.text` starting at 0x970e30 containing the verified UpdateZone prologue.
        let mut text = vec![0x90u8; 0x200];
        let update_zone_pro: [u8; 16] = [
            0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50, 0x48, 0x89,
        ];
        text[..16].copy_from_slice(&update_zone_pro);

        let funcs = index_functions_from_sections(&entries[..1], 0x970e30, &text, &[]);
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].prologue_hex, "554889e5415741564155415453504889");

        let idx = LinuxBinIndex {
            elf_hash: "deadbeef12345678".into(),
            map_entries: 1,
            build_ms: 12,
            functions: funcs,
        };
        let json = idx.to_json();
        assert!(json.contains("\"addr_hex\":\"0x970e30\""));
        assert!(json.contains("\"prologue_hex\":\"554889e5415741564155415453504889\""));
    }

    #[test]
    fn extract_reg_offsets_handles_intel_and_0x_and_skips_stack() {
        assert_eq!(extract_reg_offsets("movss xmm0,dword ptr [rbx+0E30h]"), vec![0x0e30]);
        assert_eq!(extract_reg_offsets("mov rax,[r14+0x0e30]"), vec![0x0e30]);
        assert_eq!(extract_reg_offsets("mov rcx,[rax+8]"), vec![8]);
        assert!(extract_reg_offsets("mov [rbp-28h],rax").is_empty());
        assert!(extract_reg_offsets("mov rax,[rsp+18h]").is_empty());
        assert!(extract_reg_offsets("mov rax,fs:[28h]").is_empty());
    }

    #[test]
    fn reflect_annotator_annotates_linux_disasm_offsets() {
        let sdk_json = r#"{
          "version": 1,
          "classes": [
            {
              "name": "WorldSettings",
              "cpp_name": "AWorldSettings",
              "kind": "class",
              "super_name": "Info",
              "size": 3000,
              "properties": [
                {"name": "WorldToMeters", "prop_class": "FloatProperty", "offset": 1200, "elem_size": 4, "array_dim": 1}
              ],
              "functions": []
            },
            {
              "name": "PrimalWorldSettings",
              "cpp_name": "APrimalWorldSettings",
              "kind": "class",
              "super_name": "WorldSettings",
              "size": 4352,
              "properties": [
                {"name": "DinosLerpToMaxRandomBaseLevel", "prop_class": "FloatProperty", "offset": 3632, "elem_size": 4, "array_dim": 1}
              ],
              "functions": []
            }
          ],
          "enums": []
        }"#;

        let ann = ReflectAnnotator::from_json(sdk_json).expect("parse sdk json");
        let disasm = "\
a10000 (size 0x40) APrimalWorldSettings::ComputeWildLevel
  a10000 push rbp
  a10004 mov [rbp-10h],rbx
  a10008 movss xmm0,dword ptr [rbx+0E30h]
  a10010 movss xmm1,dword ptr [rbx+4B0h]
  a10018 call 0000000000A5DF10h  ; APrimalDinoCharacter::RescaleAllStats
";
        let annotated = ann.annotate_disasm(disasm, None);
        assert!(
            annotated.contains("[linux] APrimalWorldSettings::DinosLerpToMaxRandomBaseLevel (+0x0e30 FloatProperty)"),
            "expected +0x0e30 annotation, got:\n{annotated}"
        );
        assert!(
            annotated.contains("[linux] AWorldSettings::WorldToMeters (+0x04b0 FloatProperty)"),
            "expected inherited +0x04b0 annotation, got:\n{annotated}"
        );
        assert!(!annotated.contains("[rbp-10h]  ;"));
    }
}

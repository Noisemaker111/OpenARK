//! Persistent, hash-invalidated binary index for Win64 PE + PDB files.
//!
//! Indexes functions (.pdata + PDB publics), pre-demangled names, bidirectional call graph,
//! string literals and xrefs, notable float/int constants, vtables, and field-offset accesses
//! once per exe build and saves the result under `target/pdbscan-index/`.

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use object::{Object, ObjectSection, SectionKind};
use pdb::{FallibleIterator, PDB};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAGIC: &[u8; 8] = b"ARKWIN03";
const VERSION: u32 = 3;

pub const RW_READ: u8 = 1;
pub const RW_WRITE: u8 = 2;
pub const RW_ADDR: u8 = 4;

pub const CONST_INT: u8 = 0;
pub const CONST_F32: u8 = 1;
pub const CONST_F64: u8 = 2;

#[derive(Clone, Debug)]
pub struct FuncEntry {
    pub rva: u32,
    pub size: u32,
    pub mangled: String,
    pub pretty: String,
    pub callees_start: u32,
    pub callees_len: u32,
    pub callers_start: u32,
    pub callers_len: u32,
    pub strings_start: u32,
    pub strings_len: u32,
    pub consts_start: u32,
    pub consts_len: u32,
}

#[derive(Clone, Debug)]
pub struct LiteralEntry {
    pub rva: u32,
    pub text: String,
    pub is_wide: bool,
    pub xrefs_start: u32,
    pub xrefs_len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConstEntry {
    pub kind: u8,
    pub bits: u64,
}

#[derive(Clone, Debug)]
pub struct VtableEntry {
    pub rva: u32,
    pub name: String,
    pub class_name: String,
    pub slots_start: u32,
    pub slots_len: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct FieldDispBucket {
    pub disp: u32,
    pub start: u32,
    pub count: u32,
}

pub struct WinIndex {
    pub exe_hash: [u8; 16],
    pub pdb_fp: [u8; 16],
    pub image_base: u64,
    pub funcs: Vec<FuncEntry>,
    pub callees: Vec<u32>,
    pub callers: Vec<u32>,
    pub literals: Vec<LiteralEntry>,
    pub func_strings: Vec<u32>,
    /// Flat (func_id, ins_rva) pairs referenced by `LiteralEntry::xrefs_*`.
    pub lit_xrefs: Vec<(u32, u32)>,
    /// Flat constants referenced by `FuncEntry::consts_*`.
    pub consts: Vec<ConstEntry>,
    /// Sorted by `disp`.
    pub field_buckets: Vec<FieldDispBucket>,
    /// Packed `(func_id << 3) | (rw_flags & 7)`.
    pub field_refs: Vec<u32>,
    pub vtables: Vec<VtableEntry>,
    pub vtable_slots: Vec<u32>,
}

impl WinIndex {
    pub fn func_callees(&self, id: usize) -> &[u32] {
        let f = &self.funcs[id];
        let s = f.callees_start as usize;
        &self.callees[s..s + f.callees_len as usize]
    }

    pub fn func_callers(&self, id: usize) -> &[u32] {
        let f = &self.funcs[id];
        let s = f.callers_start as usize;
        &self.callers[s..s + f.callers_len as usize]
    }

    pub fn func_strings(&self, id: usize) -> &[u32] {
        let f = &self.funcs[id];
        let s = f.strings_start as usize;
        &self.func_strings[s..s + f.strings_len as usize]
    }

    pub fn func_consts(&self, id: usize) -> &[ConstEntry] {
        let f = &self.funcs[id];
        let s = f.consts_start as usize;
        &self.consts[s..s + f.consts_len as usize]
    }

    pub fn lit_xrefs(&self, lit_id: usize) -> &[(u32, u32)] {
        let l = &self.literals[lit_id];
        let s = l.xrefs_start as usize;
        &self.lit_xrefs[s..s + l.xrefs_len as usize]
    }

    pub fn vtable_slots(&self, vt_id: usize) -> &[u32] {
        let v = &self.vtables[vt_id];
        let s = v.slots_start as usize;
        &self.vtable_slots[s..s + v.slots_len as usize]
    }

    /// Binary search for exact function start RVA.
    pub fn func_by_rva(&self, rva: u32) -> Option<usize> {
        self.funcs.binary_search_by_key(&rva, |f| f.rva).ok()
    }

    /// Function containing `rva`, if any.
    pub fn owner_of_rva(&self, rva: u32) -> Option<usize> {
        let idx = self.funcs.partition_point(|f| f.rva <= rva).checked_sub(1)?;
        let f = &self.funcs[idx];
        (rva < f.rva.saturating_add(f.size.max(1))).then_some(idx)
    }

    /// All `(func_id, rw_flags)` accessing any displacement in `[start_disp, end_disp)`.
    pub fn field_refs_range(&self, start_disp: u32, end_disp: u32) -> HashMap<u32, u8> {
        let mut out: HashMap<u32, u8> = HashMap::new();
        let lo = self.field_buckets.partition_point(|b| b.disp < start_disp);
        for b in &self.field_buckets[lo..] {
            if b.disp >= end_disp {
                break;
            }
            let s = b.start as usize;
            for &packed in &self.field_refs[s..s + b.count as usize] {
                let fid = packed >> 3;
                let flags = (packed & 7) as u8;
                *out.entry(fid).or_default() |= flags;
            }
        }
        out
    }

    /// Reverse map from `func_id` to `(vtable_id, slot_index)` pairs.
    pub fn vtables_for_func(&self, func_id: u32) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (vi, vt) in self.vtables.iter().enumerate() {
            for (slot, &fid) in self.vtable_slots(vi).iter().enumerate() {
                if fid == func_id {
                    out.push((vi, slot));
                }
            }
            let _ = vt;
        }
        out
    }

    /// Resolve a user query (0xRVA, exact pretty name, exact mangled name, or substring) to matching func IDs.
    pub fn resolve_funcs(&self, query: &str, max: usize) -> Vec<usize> {
        if let Some(hex) = query.strip_prefix("0x").or_else(|| query.strip_prefix("0X")) {
            if let Ok(rva) = u32::from_str_radix(hex, 16) {
                if let Some(id) = self.func_by_rva(rva).or_else(|| self.owner_of_rva(rva)) {
                    return vec![id];
                }
            }
        }
        let clean_q = clean_base_name(query);
        // 1. Exact mangled match
        let exact_mangled: Vec<usize> = self
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| f.mangled == query)
            .map(|(i, _)| i)
            .take(max)
            .collect();
        if !exact_mangled.is_empty() {
            return exact_mangled;
        }
        // 2. Exact pretty / clean base name match
        let exact_pretty: Vec<usize> = self
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| f.pretty == query || f.pretty == clean_q)
            .map(|(i, _)| i)
            .take(max)
            .collect();
        if !exact_pretty.is_empty() {
            return exact_pretty;
        }
        // 3. Suffix match on `::Method` or exact case-insensitive match
        let ql = query.to_ascii_lowercase();
        let exact_ci: Vec<usize> = self
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| f.pretty.to_ascii_lowercase() == ql)
            .map(|(i, _)| i)
            .take(max)
            .collect();
        if !exact_ci.is_empty() {
            return exact_ci;
        }
        // 4. Case-sensitive substring on pretty or mangled
        let sub: Vec<usize> = self
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| f.pretty.contains(query) || f.mangled.contains(query))
            .map(|(i, _)| i)
            .take(max)
            .collect();
        if !sub.is_empty() {
            return sub;
        }
        // 5. Case-insensitive substring on pretty or mangled
        self.funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.pretty.to_ascii_lowercase().contains(&ql)
                    || f.mangled.to_ascii_lowercase().contains(&ql)
            })
            .map(|(i, _)| i)
            .take(max)
            .collect()
    }
}

/// Normalize a demangled C++ function name to `Namespace::Class::Function` matching `symxfer.rs`.
pub fn clean_base_name(s: &str) -> String {
    s.split('@')
        .next()
        .unwrap_or("")
        .replace("class ", "")
        .replace("struct ", "")
        .replace(", ", ",")
        .replace(" >", ">")
        .trim()
        .to_string()
}

pub fn demangle_name_only(mangled: &str) -> String {
    if mangled.starts_with('?') {
        let s = msvc_demangler::demangle(mangled, msvc_demangler::DemangleFlags::NAME_ONLY)
            .unwrap_or_else(|_| mangled.to_string());
        clean_base_name(&s)
    } else if mangled.starts_with("_Z") {
        let s = cpp_demangle::Symbol::new(mangled)
            .ok()
            .and_then(|s| {
                s.demangle(
                    &cpp_demangle::DemangleOptions::new()
                        .no_params()
                        .no_return_type(),
                )
                .ok()
            })
            .unwrap_or_else(|| mangled.to_string());
        clean_base_name(&s)
    } else {
        mangled.to_string()
    }
}

pub fn demangle_full(mangled: &str) -> String {
    if mangled.starts_with('?') {
        msvc_demangler::demangle(mangled, msvc_demangler::DemangleFlags::llvm())
            .unwrap_or_else(|_| mangled.to_string())
    } else {
        mangled.to_string()
    }
}

/// Extract owning class name from a demangled `??_7` vtable symbol.
fn vtable_class_name(mangled: &str) -> String {
    let full = demangle_full(mangled);
    // e.g. "const ANPCZoneManager::`vftable'" or "const AShooterPlayerController::`vftable'{for `AActor'}"
    if let Some(rest) = full.strip_prefix("const ") {
        if let Some(pos) = rest.find("::`vftable'") {
            return clean_base_name(&rest[..pos]);
        }
    }
    if let Some(pos) = full.find("::`vftable'") {
        return clean_base_name(&full[..pos]);
    }
    mangled.to_string()
}

/// Directory for saved binary indexes: `<target>/pdbscan-index` (next to the target dir / inside target).
pub fn index_dir() -> PathBuf {
    if let Ok(d) = std::env::var("PDBSCAN_INDEX_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.file_name().and_then(|n| n.to_str()) == Some("target") {
                return anc.join("pdbscan-index");
            }
        }
    }
    PathBuf::from("target").join("pdbscan-index")
}

/// Fast 128-bit full-content hash of a file (two independent 64-bit lanes mixed per 8-byte word).
pub fn hash_file_128(path: &Path) -> io::Result<[u8; 16]> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut h1: u64 = 0xcbf29ce484222325 ^ len;
    let mut h2: u64 = 0x9e3779b97f4a7c15 ^ len.rotate_left(31);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        let chunks = slice.chunks_exact(8);
        let rem = chunks.remainder();
        for c in chunks {
            let w = u64::from_le_bytes(c.try_into().unwrap());
            h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
            h2 ^= h2 >> 29;
        }
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            let w = u64::from_le_bytes(tail);
            h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
        }
    }
    h1 ^= h1 >> 33;
    h1 = h1.wrapping_mul(0xff51afd7ed558ccd);
    h1 ^= h1 >> 33;
    h2 ^= h2 >> 33;
    h2 = h2.wrapping_mul(0xc4ceb9fe1a85ec53);
    h2 ^= h2 >> 33;
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&h1.to_le_bytes());
    out[8..].copy_from_slice(&h2.to_le_bytes());
    Ok(out)
}

/// Fast fingerprint for a huge PDB (size + mtime + first & last 64 KiB).
pub fn pdb_fingerprint(path: &Path) -> io::Result<[u8; 16]> {
    let mut f = File::open(path)?;
    let meta = f.metadata()?;
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut h1: u64 = 0xcbf29ce484222325 ^ len;
    let mut h2: u64 = 0x9e3779b97f4a7c15 ^ mtime;
    let mut buf = vec![0u8; 65536];
    let n1 = f.read(&mut buf)?;
    for c in buf[..n1].chunks_exact(8) {
        let w = u64::from_le_bytes(c.try_into().unwrap());
        h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
    }
    if len > 65536 {
        f.seek(SeekFrom::End(-65536))?;
        let n2 = f.read(&mut buf)?;
        for c in buf[..n2].chunks_exact(8) {
            let w = u64::from_le_bytes(c.try_into().unwrap());
            h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
        }
    }
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&h1.to_le_bytes());
    out[8..].copy_from_slice(&h2.to_le_bytes());
    Ok(out)
}

pub fn hex_short(h: &[u8; 16]) -> String {
    let mut s = String::with_capacity(16);
    for b in &h[..8] {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// String literal at RVA in PE data sections (UTF-16LE or ASCII, >= 3 printable chars).
pub fn pe_string_at(data_secs: &[(u32, &[u8])], rva: u32) -> Option<(String, bool)> {
    let &(sec_rva, bytes) = data_secs
        .iter()
        .find(|&&(a, b)| rva >= a && (rva - a) < b.len() as u32)?;
    let b = &bytes[(rva - sec_rva) as usize..];
    let printable = |c: u32| (0x20..0x7f).contains(&c) || c == 9 || c == 10;

    // Try UTF-16LE first (UE4 TCHAR on Windows)
    let mut wide = Vec::new();
    for ch in b.chunks_exact(2).take(240) {
        let c = u16::from_le_bytes([ch[0], ch[1]]);
        if c == 0 {
            if wide.len() >= 3 {
                return Some((String::from_utf16_lossy(&wide), true));
            }
            break;
        }
        if !printable(c as u32) {
            break;
        }
        wide.push(c);
    }

    // Fallback to ASCII
    let mut narrow = Vec::new();
    for &c in b.iter().take(240) {
        if c == 0 {
            if narrow.len() >= 3 {
                return Some((String::from_utf8_lossy(&narrow).into_owned(), false));
            }
            break;
        }
        if !printable(c as u32) {
            break;
        }
        narrow.push(c);
    }
    None
}

pub fn pe_read_bytes<'a>(secs: &'a [(u32, &'a [u8])], rva: u32, len: usize) -> Option<&'a [u8]> {
    let &(sec_rva, bytes) = secs
        .iter()
        .find(|&&(a, b)| rva >= a && ((rva - a) as usize + len) <= b.len())?;
    let off = (rva - sec_rva) as usize;
    Some(&bytes[off..off + len])
}

fn is_f32_load_mnemonic(m: Mnemonic) -> bool {
    matches!(
        m,
        Mnemonic::Movss
            | Mnemonic::Addss
            | Mnemonic::Subss
            | Mnemonic::Mulss
            | Mnemonic::Divss
            | Mnemonic::Comiss
            | Mnemonic::Ucomiss
            | Mnemonic::Maxss
            | Mnemonic::Minss
            | Mnemonic::Sqrtss
            | Mnemonic::Cvtss2sd
            | Mnemonic::Vmovss
            | Mnemonic::Vaddss
            | Mnemonic::Vsubss
            | Mnemonic::Vmulss
            | Mnemonic::Vdivss
            | Mnemonic::Vcomiss
            | Mnemonic::Vucomiss
            | Mnemonic::Vmaxss
            | Mnemonic::Vminss
    )
}

fn is_f64_load_mnemonic(m: Mnemonic) -> bool {
    matches!(
        m,
        Mnemonic::Movsd
            | Mnemonic::Addsd
            | Mnemonic::Subsd
            | Mnemonic::Mulsd
            | Mnemonic::Divsd
            | Mnemonic::Comisd
            | Mnemonic::Ucomisd
            | Mnemonic::Maxsd
            | Mnemonic::Minsd
            | Mnemonic::Sqrtsd
            | Mnemonic::Cvtsd2ss
            | Mnemonic::Vmovsd
            | Mnemonic::Vaddsd
            | Mnemonic::Vsubsd
            | Mnemonic::Vmulsd
            | Mnemonic::Vdivsd
            | Mnemonic::Vcomisd
            | Mnemonic::Vucomisd
            | Mnemonic::Vmaxsd
            | Mnemonic::Vminsd
    )
}

pub fn is_notable_int_const(v: u64) -> bool {
    let signed = v as i64;
    if (-16..=64).contains(&signed) {
        return false;
    }
    // Skip common powers of two / alignments / page sizes <= 65536
    if v <= 65536 && v.is_power_of_two() {
        return false;
    }
    // Skip common sign-mask / 32-bit all-ones / debug fill
    if matches!(
        v,
        0x7fff_ffff
            | 0x8000_0000
            | 0xffff_ffff
            | 0xffff_ffff_ffff_ffff
            | 0x7fff_ffff_ffff_ffff
            | 0x8000_0000_0000_0000
            | 0xcccc_cccc
            | 0xcccc_cccc_cccc_cccc
    ) {
        return false;
    }
    true
}

pub fn is_notable_f32(f: f32) -> bool {
    f.is_finite() && f != 0.0 && f.abs() >= 1e-7 && f.abs() <= 1e15
}

pub fn is_notable_f64(f: f64) -> bool {
    f.is_finite() && f != 0.0 && f.abs() >= 1e-12 && f.abs() <= 1e18
}

/// Fast approximate read/write/addr classification for indexing (exact classification uses `InstructionInfoFactory` at query time).
fn classify_mem_rw_fast(ins: &Instruction) -> u8 {
    let m = ins.mnemonic();
    if m == Mnemonic::Lea {
        return RW_ADDR;
    }
    if ins.op_count() > 0 && ins.op0_kind() == OpKind::Memory {
        match m {
            Mnemonic::Cmp
            | Mnemonic::Test
            | Mnemonic::Bt
            | Mnemonic::Push
            | Mnemonic::Call
            | Mnemonic::Jmp
            | Mnemonic::Comiss
            | Mnemonic::Comisd
            | Mnemonic::Ucomiss
            | Mnemonic::Ucomisd
            | Mnemonic::Prefetcht0
            | Mnemonic::Prefetcht1
            | Mnemonic::Prefetcht2
            | Mnemonic::Prefetchnta
            | Mnemonic::Prefetchw
            | Mnemonic::Clflush => RW_READ,
            Mnemonic::Add
            | Mnemonic::Sub
            | Mnemonic::Adc
            | Mnemonic::Sbb
            | Mnemonic::And
            | Mnemonic::Or
            | Mnemonic::Xor
            | Mnemonic::Inc
            | Mnemonic::Dec
            | Mnemonic::Neg
            | Mnemonic::Not
            | Mnemonic::Shl
            | Mnemonic::Shr
            | Mnemonic::Sar
            | Mnemonic::Rol
            | Mnemonic::Ror
            | Mnemonic::Bts
            | Mnemonic::Btr
            | Mnemonic::Btc
            | Mnemonic::Xadd
            | Mnemonic::Cmpxchg
            | Mnemonic::Cmpxchg8b
            | Mnemonic::Cmpxchg16b
            | Mnemonic::Xchg => RW_READ | RW_WRITE,
            _ => RW_WRITE,
        }
    } else {
        RW_READ
    }
}

/// Load a valid cached WinIndex for `(pdb_path, exe_path)`, or build and save it atomically.
pub fn load_or_build(pdb_path: &Path, exe_path: &Path, force_rebuild: bool) -> io::Result<WinIndex> {
    let exe_hash = hash_file_128(exe_path)?;
    let pdb_fp = pdb_fingerprint(pdb_path)?;
    let stem = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("binary");
    let dir = index_dir();
    let idx_path = dir.join(format!("{stem}-{}.winidx", hex_short(&exe_hash)));

    if !force_rebuild && idx_path.exists() {
        if let Ok(idx) = load_from_file(&idx_path, &exe_hash, &pdb_fp) {
            return Ok(idx);
        }
    }

    let t0 = std::time::Instant::now();
    eprintln!(
        "[pdbscan] building index for {} -> {} (one-time)...",
        exe_path.file_name().and_then(|s| s.to_str()).unwrap_or("exe"),
        idx_path.display()
    );
    let idx = build_win_index(pdb_path, exe_path, exe_hash, pdb_fp)?;
    std::fs::create_dir_all(&dir)?;
    // Clean up older index files for the same stem
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let prefix = format!("{stem}-");
        for e in entries.flatten() {
            let p = e.path();
            if p != idx_path {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with(&prefix) && name.ends_with(".winidx") {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
    save_to_file(&idx, &idx_path)?;
    eprintln!(
        "[pdbscan] indexed {} funcs, {} strings, {} field offsets in {:.2}s",
        idx.funcs.len(),
        idx.literals.len(),
        idx.field_buckets.len(),
        t0.elapsed().as_secs_f64()
    );
    Ok(idx)
}

fn build_win_index(
    pdb_path: &Path,
    exe_path: &Path,
    exe_hash: [u8; 16],
    pdb_fp: [u8; 16],
) -> io::Result<WinIndex> {
    let exe_bytes = std::fs::read(exe_path)?;
    let pe = object::read::pe::PeFile64::parse(&*exe_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("parse PE: {e}")))?;
    let base = pe.relative_address_base();

    let mut pdb = PDB::open(File::open(pdb_path)?)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("open PDB: {e}")))?;
    let addr_map = pdb
        .address_map()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("PDB addr map: {e}")))?;

    let mut pub_funcs: HashMap<u32, String> = HashMap::new();
    let mut vtable_syms: Vec<(u32, String)> = Vec::new();
    {
        let syms = pdb
            .global_symbols()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("PDB syms: {e}")))?;
        let mut it = syms.iter();
        while let Some(s) = it
            .next()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("PDB sym iter: {e}")))?
        {
            if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                let Some(r) = p.offset.to_rva(&addr_map) else { continue };
                let name = p.name.to_string().into_owned();
                if p.function {
                    pub_funcs.entry(r.0).or_insert(name);
                } else if name.starts_with("??_7") {
                    vtable_syms.push((r.0, name));
                }
            }
        }
    }

    // Parse .pdata for exact function bounds.
    let mut pdata_map: HashMap<u32, u32> = HashMap::new();
    if let Some(psec) = pe.section_by_name(".pdata") {
        if let Ok(pd) = psec.data() {
            for c in pd.chunks_exact(12) {
                let start = u32::from_le_bytes(c[0..4].try_into().unwrap());
                let end = u32::from_le_bytes(c[4..8].try_into().unwrap());
                if end > start {
                    pdata_map
                        .entry(start)
                        .and_modify(|e| *e = (*e).max(end))
                        .or_insert(end);
                }
            }
        }
    }

    let text_sec = pe
        .section_by_name(".text")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing .text"))?;
    let text_rva = (text_sec.address() - base) as u32;
    let text_data = text_sec
        .data()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("read .text: {e}")))?;
    let text_end_rva = text_rva + text_data.len() as u32;

    // Collect sorted named functions in .text
    let mut raw_funcs: Vec<(u32, String)> = pub_funcs
        .into_iter()
        .filter(|&(r, _)| r >= text_rva && r < text_end_rva)
        .collect();
    raw_funcs.sort_unstable_by_key(|(r, _)| *r);

    // Compute exact bounds for each function using .pdata (merging any chained .pdata chunks
    // before the next named function).
    let mut pdata_sorted: Vec<(u32, u32)> = pdata_map.iter().map(|(&s, &e)| (s, e)).collect();
    pdata_sorted.sort_unstable_by_key(|(s, _)| *s);

    let mut funcs: Vec<FuncEntry> = Vec::with_capacity(raw_funcs.len());
    let mut rva_to_func: HashMap<u32, u32> = HashMap::with_capacity(raw_funcs.len());
    for (i, (rva, mangled)) in raw_funcs.iter().enumerate() {
        let next_rva = raw_funcs
            .get(i + 1)
            .map(|(r, _)| *r)
            .unwrap_or(text_end_rva);
        let end = if let Some(&pe_end) = pdata_map.get(rva) {
            // Extend through contiguous/chained .pdata blocks that fall before next_rva
            let mut cur_end = pe_end.min(next_rva);
            let mut pi = pdata_sorted.partition_point(|&(s, _)| s <= *rva);
            while pi < pdata_sorted.len() {
                let (ps, pe_e) = pdata_sorted[pi];
                if ps >= next_rva {
                    break;
                }
                if ps <= cur_end.saturating_add(16) {
                    cur_end = cur_end.max(pe_e.min(next_rva));
                }
                pi += 1;
            }
            cur_end
        } else {
            next_rva.min(rva.saturating_add(0x4000))
        };
        let size = end.saturating_sub(*rva);
        let pretty = demangle_name_only(mangled);
        rva_to_func.insert(*rva, i as u32);
        funcs.push(FuncEntry {
            rva: *rva,
            size,
            mangled: mangled.clone(),
            pretty,
            callees_start: 0,
            callees_len: 0,
            callers_start: 0,
            callers_len: 0,
            strings_start: 0,
            strings_len: 0,
            consts_start: 0,
            consts_len: 0,
        });
    }

    // Data sections for string & float constant lookups
    let data_secs: Vec<(u32, &[u8])> = pe
        .sections()
        .filter(|s| s.kind() != SectionKind::Text)
        .filter_map(|s| {
            let d = s.data().ok()?;
            Some(((s.address() - base) as u32, d))
        })
        .collect();

    // Parse vtables (stop at the next vtable RVA so adjacent /GR- vtables never bleed into each other)
    let mut vtables: Vec<VtableEntry> = Vec::new();
    let mut vtable_slots: Vec<u32> = Vec::new();
    vtable_syms.sort_unstable_by_key(|(r, _)| *r);
    vtable_syms.dedup_by_key(|(r, _)| *r);
    for (vi, (vrva, vname)) in vtable_syms.iter().enumerate() {
        let next_vrva = vtable_syms.get(vi + 1).map(|(r, _)| *r).unwrap_or(u32::MAX);
        let start_slot = vtable_slots.len() as u32;
        let mut cur = *vrva;
        while cur < next_vrva {
            let Some(bytes) = pe_read_bytes(&data_secs, cur, 8) else { break };
            let ptr = u64::from_le_bytes(bytes.try_into().unwrap());
            let target_rva = ptr.wrapping_sub(base) as u32;
            if ptr >= base {
                if let Some(&fid) = rva_to_func.get(&target_rva) {
                    vtable_slots.push(fid);
                    cur = cur.wrapping_add(8);
                    continue;
                }
            }
            break;
        }
        let len = vtable_slots.len() as u32 - start_slot;
        if len >= 2 {
            let class_name = vtable_class_name(vname);
            vtables.push(VtableEntry {
                rva: *vrva,
                name: vname.clone(),
                class_name,
                slots_start: start_slot,
                slots_len: len,
            });
        }
    }

    // Single pass decoding every function in .text
    let mut callees: Vec<u32> = Vec::with_capacity(funcs.len() * 6);
    let mut caller_lists: Vec<Vec<u32>> = vec![Vec::new(); funcs.len()];
    let mut func_strings: Vec<u32> = Vec::with_capacity(funcs.len() * 2);
    let mut consts: Vec<ConstEntry> = Vec::with_capacity(funcs.len() * 2);

    let mut lit_cache: HashMap<u32, Option<u32>> = HashMap::new();
    let mut literals: Vec<LiteralEntry> = Vec::new();
    let mut lit_xref_lists: Vec<Vec<(u32, u32)>> = Vec::new();

    // Flat (disp, packed_func_flags)
    let mut raw_field_refs: Vec<(u32, u32)> = Vec::with_capacity(funcs.len() * 8);

    let mut cur_callees: Vec<u32> = Vec::new();
    let mut cur_strings: Vec<u32> = Vec::new();
    let mut cur_consts: Vec<ConstEntry> = Vec::new();
    let mut cur_disps: HashMap<u32, u8> = HashMap::new();
    let mut ins = Instruction::default();

    for fid in 0..funcs.len() {
        let rva = funcs[fid].rva;
        let size = funcs[fid].size;
        if size == 0 || rva < text_rva {
            continue;
        }
        let off = (rva - text_rva) as usize;
        let end_off = (off + size as usize).min(text_data.len());
        if off >= end_off {
            continue;
        }
        let code = &text_data[off..end_off];

        cur_callees.clear();
        cur_strings.clear();
        cur_consts.clear();
        cur_disps.clear();

        let mut dec = Decoder::with_ip(64, code, base + rva as u64, DecoderOptions::NONE);
        while dec.can_decode() {
            dec.decode_out(&mut ins);
            let ins_rva = ins.ip().wrapping_sub(base) as u32;

            // 1. Direct calls & tail-call jumps
            if ins.is_call_near() || ins.is_jmp_near() {
                let target = ins.near_branch_target();
                if target >= base {
                    let trva = (target - base) as u32;
                    if let Some(&target_fid) = rva_to_func.get(&trva) {
                        if target_fid as usize != fid && !cur_callees.contains(&target_fid) {
                            cur_callees.push(target_fid);
                        }
                    }
                }
            }

            // 2. RIP-relative operands (strings + float/double constants)
            if ins.is_ip_rel_memory_operand() {
                let target = ins.ip_rel_memory_address();
                if target >= base {
                    let trva = (target - base) as u32;
                    // Check string literal (cached by RVA)
                    let lit_opt = *lit_cache.entry(trva).or_insert_with(|| {
                        let (text, is_wide) = pe_string_at(&data_secs, trva)?;
                        let id = literals.len() as u32;
                        literals.push(LiteralEntry {
                            rva: trva,
                            text,
                            is_wide,
                            xrefs_start: 0,
                            xrefs_len: 0,
                        });
                        lit_xref_lists.push(Vec::new());
                        Some(id)
                    });
                    if let Some(lid) = lit_opt {
                        lit_xref_lists[lid as usize].push((fid as u32, ins_rva));
                        if !cur_strings.contains(&lid) {
                            cur_strings.push(lid);
                        }
                    } else if cur_consts.len() < 48 {
                        let m = ins.mnemonic();
                        if is_f32_load_mnemonic(m) {
                            if let Some(b) = pe_read_bytes(&data_secs, trva, 4) {
                                let bits = u32::from_le_bytes(b.try_into().unwrap());
                                let v = f32::from_bits(bits);
                                if is_notable_f32(v) {
                                    let ce = ConstEntry {
                                        kind: CONST_F32,
                                        bits: bits as u64,
                                    };
                                    if !cur_consts.contains(&ce) {
                                        cur_consts.push(ce);
                                    }
                                }
                            }
                        } else if is_f64_load_mnemonic(m) {
                            if let Some(b) = pe_read_bytes(&data_secs, trva, 8) {
                                let bits = u64::from_le_bytes(b.try_into().unwrap());
                                let v = f64::from_bits(bits);
                                if is_notable_f64(v) {
                                    let ce = ConstEntry {
                                        kind: CONST_F64,
                                        bits,
                                    };
                                    if !cur_consts.contains(&ce) {
                                        cur_consts.push(ce);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 3. Notable integer immediates
            if cur_consts.len() < 48 {
                for oi in 0..ins.op_count() {
                    let val = match ins.op_kind(oi) {
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64 => {
                            ins.immediate(oi)
                        }
                        _ => continue,
                    };
                    if is_notable_int_const(val) {
                        let ce = ConstEntry {
                            kind: CONST_INT,
                            bits: val,
                        };
                        if !cur_consts.contains(&ce) {
                            cur_consts.push(ce);
                        }
                    }
                }
            }

            // 4. Field-offset memory / LEA accesses
            let base_reg = ins.memory_base();
            if !matches!(
                base_reg,
                Register::None
                    | Register::RSP
                    | Register::RBP
                    | Register::RIP
                    | Register::ESP
                    | Register::EBP
                    | Register::EIP
            ) {
                let disp = ins.memory_displacement64() as i64;
                if disp > 0 && disp < 0x100_000 {
                    let flags = classify_mem_rw_fast(&ins);
                    *cur_disps.entry(disp as u32).or_default() |= flags;
                }
            }
        }

        // Flush per-function arrays
        funcs[fid].callees_start = callees.len() as u32;
        funcs[fid].callees_len = cur_callees.len() as u32;
        for &c in &cur_callees {
            callees.push(c);
            caller_lists[c as usize].push(fid as u32);
        }

        funcs[fid].strings_start = func_strings.len() as u32;
        funcs[fid].strings_len = cur_strings.len() as u32;
        func_strings.extend_from_slice(&cur_strings);

        funcs[fid].consts_start = consts.len() as u32;
        funcs[fid].consts_len = cur_consts.len() as u32;
        consts.extend_from_slice(&cur_consts);

        for (disp, flags) in cur_disps.drain() {
            raw_field_refs.push((disp, ((fid as u32) << 3) | (flags as u32 & 7)));
        }
    }

    // Flatten callers
    let mut callers: Vec<u32> = Vec::with_capacity(callees.len());
    for (fid, list) in caller_lists.into_iter().enumerate() {
        funcs[fid].callers_start = callers.len() as u32;
        funcs[fid].callers_len = list.len() as u32;
        callers.extend_from_slice(&list);
    }

    // Flatten literal xrefs
    let mut lit_xrefs: Vec<(u32, u32)> = Vec::new();
    for (lid, list) in lit_xref_lists.into_iter().enumerate() {
        literals[lid].xrefs_start = lit_xrefs.len() as u32;
        literals[lid].xrefs_len = list.len() as u32;
        lit_xrefs.extend_from_slice(&list);
    }

    // Build sorted field displacement buckets
    raw_field_refs.sort_unstable();
    let mut field_buckets: Vec<FieldDispBucket> = Vec::new();
    let mut field_refs: Vec<u32> = Vec::with_capacity(raw_field_refs.len());
    let mut i = 0;
    while i < raw_field_refs.len() {
        let disp = raw_field_refs[i].0;
        let start = field_refs.len() as u32;
        while i < raw_field_refs.len() && raw_field_refs[i].0 == disp {
            field_refs.push(raw_field_refs[i].1);
            i += 1;
        }
        let count = field_refs.len() as u32 - start;
        field_buckets.push(FieldDispBucket { disp, start, count });
    }

    Ok(WinIndex {
        exe_hash,
        pdb_fp,
        image_base: base,
        funcs,
        callees,
        callers,
        literals,
        func_strings,
        lit_xrefs,
        consts,
        field_buckets,
        field_refs,
        vtables,
        vtable_slots,
    })
}

// ---- Binary serialization ----

fn write_u32(w: &mut impl Write, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u64(w: &mut impl Write, v: u64) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    let b = s.as_bytes();
    write_u32(w, b.len() as u32)?;
    w.write_all(b)
}

fn save_to_file(idx: &WinIndex, path: &Path) -> io::Result<()> {
    let tmp = path.with_extension(format!("winidx.tmp.{}", std::process::id()));
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(MAGIC)?;
        write_u32(&mut w, VERSION)?;
        w.write_all(&idx.exe_hash)?;
        w.write_all(&idx.pdb_fp)?;
        write_u64(&mut w, idx.image_base)?;

        // Funcs
        write_u32(&mut w, idx.funcs.len() as u32)?;
        for f in &idx.funcs {
            write_u32(&mut w, f.rva)?;
            write_u32(&mut w, f.size)?;
            write_u32(&mut w, f.callees_start)?;
            write_u32(&mut w, f.callees_len)?;
            write_u32(&mut w, f.callers_start)?;
            write_u32(&mut w, f.callers_len)?;
            write_u32(&mut w, f.strings_start)?;
            write_u32(&mut w, f.strings_len)?;
            write_u32(&mut w, f.consts_start)?;
            write_u32(&mut w, f.consts_len)?;
            write_str(&mut w, &f.mangled)?;
            write_str(&mut w, &f.pretty)?;
        }

        // Callees / callers / func_strings
        write_u32(&mut w, idx.callees.len() as u32)?;
        for &c in &idx.callees {
            write_u32(&mut w, c)?;
        }
        write_u32(&mut w, idx.callers.len() as u32)?;
        for &c in &idx.callers {
            write_u32(&mut w, c)?;
        }
        write_u32(&mut w, idx.func_strings.len() as u32)?;
        for &s in &idx.func_strings {
            write_u32(&mut w, s)?;
        }

        // Literals
        write_u32(&mut w, idx.literals.len() as u32)?;
        for l in &idx.literals {
            write_u32(&mut w, l.rva)?;
            w.write_all(&[l.is_wide as u8])?;
            write_u32(&mut w, l.xrefs_start)?;
            write_u32(&mut w, l.xrefs_len)?;
            write_str(&mut w, &l.text)?;
        }

        // Lit xrefs
        write_u32(&mut w, idx.lit_xrefs.len() as u32)?;
        for &(fid, rva) in &idx.lit_xrefs {
            write_u32(&mut w, fid)?;
            write_u32(&mut w, rva)?;
        }

        // Consts
        write_u32(&mut w, idx.consts.len() as u32)?;
        for c in &idx.consts {
            w.write_all(&[c.kind])?;
            write_u64(&mut w, c.bits)?;
        }

        // Field buckets & refs
        write_u32(&mut w, idx.field_buckets.len() as u32)?;
        for b in &idx.field_buckets {
            write_u32(&mut w, b.disp)?;
            write_u32(&mut w, b.start)?;
            write_u32(&mut w, b.count)?;
        }
        write_u32(&mut w, idx.field_refs.len() as u32)?;
        for &r in &idx.field_refs {
            write_u32(&mut w, r)?;
        }

        // Vtables
        write_u32(&mut w, idx.vtables.len() as u32)?;
        for v in &idx.vtables {
            write_u32(&mut w, v.rva)?;
            write_u32(&mut w, v.slots_start)?;
            write_u32(&mut w, v.slots_len)?;
            write_str(&mut w, &v.name)?;
            write_str(&mut w, &v.class_name)?;
        }
        write_u32(&mut w, idx.vtable_slots.len() as u32)?;
        for &s in &idx.vtable_slots {
            write_u32(&mut w, s)?;
        }
        w.flush()?;
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.pos + n > self.buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated index"));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn str(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        let b = self.take(len)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }
}

fn load_from_file(path: &Path, expected_exe: &[u8; 16], expected_pdb: &[u8; 16]) -> io::Result<WinIndex> {
    let data = std::fs::read(path)?;
    let mut c = Cursor { buf: &data, pos: 0 };
    if c.take(8)? != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad magic"));
    }
    if c.u32()? != VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "version mismatch"));
    }
    let exe_hash: [u8; 16] = c.take(16)?.try_into().unwrap();
    let pdb_fp: [u8; 16] = c.take(16)?.try_into().unwrap();
    if &exe_hash != expected_exe || &pdb_fp != expected_pdb {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "hash mismatch"));
    }
    let image_base = c.u64()?;

    let nfuncs = c.u32()? as usize;
    let mut funcs = Vec::with_capacity(nfuncs);
    for _ in 0..nfuncs {
        funcs.push(FuncEntry {
            rva: c.u32()?,
            size: c.u32()?,
            callees_start: c.u32()?,
            callees_len: c.u32()?,
            callers_start: c.u32()?,
            callers_len: c.u32()?,
            strings_start: c.u32()?,
            strings_len: c.u32()?,
            consts_start: c.u32()?,
            consts_len: c.u32()?,
            mangled: c.str()?,
            pretty: c.str()?,
        });
    }

    let read_u32_vec = |c: &mut Cursor| -> io::Result<Vec<u32>> {
        let n = c.u32()? as usize;
        let raw = c.take(n * 4)?;
        Ok(raw
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect())
    };

    let callees = read_u32_vec(&mut c)?;
    let callers = read_u32_vec(&mut c)?;
    let func_strings = read_u32_vec(&mut c)?;

    let nlits = c.u32()? as usize;
    let mut literals = Vec::with_capacity(nlits);
    for _ in 0..nlits {
        literals.push(LiteralEntry {
            rva: c.u32()?,
            is_wide: c.u8()? != 0,
            xrefs_start: c.u32()?,
            xrefs_len: c.u32()?,
            text: c.str()?,
        });
    }

    let nxrefs = c.u32()? as usize;
    let mut lit_xrefs = Vec::with_capacity(nxrefs);
    for _ in 0..nxrefs {
        lit_xrefs.push((c.u32()?, c.u32()?));
    }

    let nconsts = c.u32()? as usize;
    let mut consts = Vec::with_capacity(nconsts);
    for _ in 0..nconsts {
        consts.push(ConstEntry {
            kind: c.u8()?,
            bits: c.u64()?,
        });
    }

    let nbuckets = c.u32()? as usize;
    let mut field_buckets = Vec::with_capacity(nbuckets);
    for _ in 0..nbuckets {
        field_buckets.push(FieldDispBucket {
            disp: c.u32()?,
            start: c.u32()?,
            count: c.u32()?,
        });
    }
    let field_refs = read_u32_vec(&mut c)?;

    let nvt = c.u32()? as usize;
    let mut vtables = Vec::with_capacity(nvt);
    for _ in 0..nvt {
        vtables.push(VtableEntry {
            rva: c.u32()?,
            slots_start: c.u32()?,
            slots_len: c.u32()?,
            name: c.str()?,
            class_name: c.str()?,
        });
    }
    let vtable_slots = read_u32_vec(&mut c)?;

    Ok(WinIndex {
        exe_hash,
        pdb_fp,
        image_base,
        funcs,
        callees,
        callers,
        literals,
        func_strings,
        lit_xrefs,
        consts,
        field_buckets,
        field_refs,
        vtables,
        vtable_slots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_hash_invalidation() {
        let exe_h = [1u8; 16];
        let pdb_h = [2u8; 16];
        let idx = WinIndex {
            exe_hash: exe_h,
            pdb_fp: pdb_h,
            image_base: 0x140000000,
            funcs: vec![
                FuncEntry {
                    rva: 0x1000,
                    size: 0x80,
                    mangled: "?BeginPlay@ANPCZoneManager@@UEAAXXZ".into(),
                    pretty: "ANPCZoneManager::BeginPlay".into(),
                    callees_start: 0,
                    callees_len: 1,
                    callers_start: 0,
                    callers_len: 0,
                    strings_start: 0,
                    strings_len: 1,
                    consts_start: 0,
                    consts_len: 1,
                },
                FuncEntry {
                    rva: 0x2000,
                    size: 0x40,
                    mangled: "?UpdateZone@ANPCZoneManager@@QEAAXXZ".into(),
                    pretty: "ANPCZoneManager::UpdateZone".into(),
                    callees_start: 1,
                    callees_len: 0,
                    callers_start: 0,
                    callers_len: 1,
                    strings_start: 1,
                    strings_len: 0,
                    consts_start: 1,
                    consts_len: 0,
                },
            ],
            callees: vec![1],
            callers: vec![0],
            literals: vec![LiteralEntry {
                rva: 0x9000,
                text: "NoDinos".into(),
                is_wide: true,
                xrefs_start: 0,
                xrefs_len: 1,
            }],
            func_strings: vec![0],
            lit_xrefs: vec![(0, 0x1034)],
            consts: vec![ConstEntry { kind: CONST_F32, bits: 1.2f32.to_bits() as u64 }],
            field_buckets: vec![FieldDispBucket { disp: 0x590, start: 0, count: 2 }],
            field_refs: vec![(0 << 3) | (RW_READ | RW_WRITE) as u32, (1 << 3) | RW_READ as u32],
            vtables: vec![VtableEntry {
                rva: 0x8000,
                name: "??_7ANPCZoneManager@@6B@".into(),
                class_name: "ANPCZoneManager".into(),
                slots_start: 0,
                slots_len: 1,
            }],
            vtable_slots: vec![0],
        };

        let tmp = std::env::temp_dir().join(format!("arkpdb_test_{}.winidx", std::process::id()));
        save_to_file(&idx, &tmp).expect("save");
        let loaded = load_from_file(&tmp, &exe_h, &pdb_h).expect("load matching hash");
        assert_eq!(loaded.funcs.len(), 2);
        assert_eq!(loaded.resolve_funcs("ANPCZoneManager::BeginPlay", 4), vec![0]);
        assert_eq!(loaded.func_callees(0), &[1]);
        assert_eq!(loaded.func_callers(1), &[0]);
        let frefs = loaded.field_refs_range(0x590, 0x594);
        assert_eq!(frefs.get(&0), Some(&(RW_READ | RW_WRITE)));
        assert_eq!(frefs.get(&1), Some(&RW_READ));
        assert_eq!(loaded.vtables_for_func(0), vec![(0, 0)]);

        // Hash mismatch must invalidate
        let bad_exe_h = [9u8; 16];
        assert!(load_from_file(&tmp, &bad_exe_h, &pdb_h).is_err());
        let _ = std::fs::remove_file(&tmp);
    }
}

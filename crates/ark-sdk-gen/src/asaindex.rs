// asaindex.rs — Zero-copy `.asaindex` (ASAIDX01 v1) CVar extractor with fast seek-only PE64 ctor type & wrapper verifier.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::mem::{align_of, size_of};
use std::path::Path;

use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};

use crate::pak::ShippedIniGroundTruth;
use crate::provenance::{classify_cvar_provenance, ProvenanceDecision, ProvenanceInput};

pub const INDEX_MAGIC: [u8; 8] = *b"ASAIDX01";
pub const INDEX_VERSION: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexHeader {
    pub magic: [u8; 8],
    pub version: u32,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub entry_point_rva: u32,
    pub image_base: u64,
    pub exe_file_size: u64,
    pub num_fns: u32,
    pub num_strings: u32,
    pub str_blob_len: u32,
    pub num_str_to_fn_edges: u32,
    pub num_fn_to_str_edges: u32,
    pub num_call_edges: u32,
    pub num_caller_edges: u32,
    pub num_cvars: u32,
    pub num_cvar_fns: u32,
    pub num_cvar_globals: u32,
    pub fns_off: u64,
    pub strings_off: u64,
    pub str_blob_off: u64,
    pub str_to_fn_off: u64,
    pub str_to_fn_edges_off: u64,
    pub fn_to_str_off: u64,
    pub fn_to_str_edges_off: u64,
    pub calls_off: u64,
    pub calls_edges_off: u64,
    pub callers_off: u64,
    pub callers_edges_off: u64,
    pub cvars_off: u64,
    pub cvar_fns_off: u64,
    pub cvar_globals_off: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FnEntry {
    pub begin_rva: u32,
    pub end_rva: u32,
}

impl FnEntry {
    #[inline]
    pub fn size(&self) -> u32 {
        self.end_rva.saturating_sub(self.begin_rva)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrEntry {
    pub rva: u32,
    pub blob_off: u32,
    pub len: u16,
    pub flags: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CvarEntry {
    pub str_idx: u32,
    pub fn_start: u32,
    pub fn_count: u32,
    pub global_start: u32,
    pub global_count: u32,
}

const _: () = {
    assert!(size_of::<IndexHeader>() == 192);
    assert!(align_of::<IndexHeader>() == 8);
    assert!(size_of::<FnEntry>() == 8);
    assert!(size_of::<StrEntry>() == 12);
    assert!(size_of::<CvarEntry>() == 20);
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CvarRustType {
    I32,
    F32,
    Bool,
}

impl CvarRustType {
    pub fn rust_ty(&self) -> &'static str {
        match self {
            Self::I32 => "i32",
            Self::F32 => "f32",
            Self::Bool => "bool",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCvar {
    pub name: String,
    pub str_rva: u32,
    pub wrapper_rva: u32,
    pub ctor_rva: u32,
    pub ref_global_rva: u32,
    pub value_type: CvarRustType,
    pub ecvf_flags: u32,
    pub help_text: String,
    pub write_controller_rvas: Vec<u32>,
    pub provenance: ProvenanceDecision,
}

fn align8_vec(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.is_empty() || (bytes.as_ptr() as usize) % 8 == 0 {
        return bytes;
    }
    let mut aligned: Vec<u64> = vec![0; (bytes.len() + 7) / 8];
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            aligned.as_mut_ptr() as *mut u8,
            bytes.len(),
        );
    }
    let ptr = aligned.as_mut_ptr() as *mut u8;
    let cap = aligned.capacity() * 8;
    std::mem::forget(aligned);
    unsafe { Vec::from_raw_parts(ptr, bytes.len(), cap) }
}

fn cast_slice<T: Copy>(buf: &[u8], off: u64, count: usize) -> Result<&[T], String> {
    let off = usize::try_from(off).map_err(|_| "offset overflow")?;
    let byte_len = count
        .checked_mul(size_of::<T>())
        .ok_or("section byte length overflow")?;
    let end = off.checked_add(byte_len).ok_or("section end overflow")?;
    if end > buf.len() {
        return Err(format!(
            "corrupt index: section [0x{off:X}..0x{end:X}] exceeds file len 0x{:X}",
            buf.len()
        ));
    }
    if count == 0 {
        return Ok(&[]);
    }
    let slice = &buf[off..end];
    if (slice.as_ptr() as usize) % align_of::<T>() != 0 {
        return Err(format!(
            "misaligned section at 0x{off:X} (need align {})",
            align_of::<T>()
        ));
    }
    Ok(unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const T, count) })
}

pub struct AsaIndexReader {
    buf: Vec<u8>,
    pub header: IndexHeader,
}

impl AsaIndexReader {
    pub fn open(path: &Path) -> Result<Self, String> {
        let raw = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::from_bytes(raw)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let buf = align8_vec(bytes);
        if buf.len() < size_of::<IndexHeader>() {
            return Err("index file too small for header".into());
        }
        let header = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const IndexHeader) };
        if header.magic != INDEX_MAGIC {
            return Err("bad .asaindex magic".into());
        }
        if header.version != INDEX_VERSION {
            return Err(format!(
                "unsupported .asaindex version {} (expected {})",
                header.version, INDEX_VERSION
            ));
        }
        let _ = cast_slice::<FnEntry>(&buf, header.fns_off, header.num_fns as usize)?;
        let _ = cast_slice::<StrEntry>(&buf, header.strings_off, header.num_strings as usize)?;
        let _ = cast_slice::<u8>(&buf, header.str_blob_off, header.str_blob_len as usize)?;
        let _ = cast_slice::<u32>(&buf, header.fn_to_str_off, header.num_fns as usize + 1)?;
        let _ = cast_slice::<u32>(
            &buf,
            header.fn_to_str_edges_off,
            header.num_fn_to_str_edges as usize,
        )?;
        let _ = cast_slice::<CvarEntry>(&buf, header.cvars_off, header.num_cvars as usize)?;
        let _ = cast_slice::<u32>(&buf, header.cvar_fns_off, header.num_cvar_fns as usize)?;
        let _ = cast_slice::<u32>(&buf, header.cvar_globals_off, header.num_cvar_globals as usize)?;
        Ok(Self { buf, header })
    }

    pub fn fns(&self) -> &[FnEntry] {
        cast_slice(&self.buf, self.header.fns_off, self.header.num_fns as usize).unwrap()
    }

    pub fn strings(&self) -> &[StrEntry] {
        cast_slice(&self.buf, self.header.strings_off, self.header.num_strings as usize).unwrap()
    }

    pub fn str_blob(&self) -> &[u8] {
        cast_slice(&self.buf, self.header.str_blob_off, self.header.str_blob_len as usize).unwrap()
    }

    pub fn str_text(&self, str_idx: u32) -> &str {
        let e = &self.strings()[str_idx as usize];
        let s = e.blob_off as usize;
        let len = e.len as usize;
        std::str::from_utf8(&self.str_blob()[s..s + len]).unwrap_or("")
    }

    pub fn cvars(&self) -> &[CvarEntry] {
        cast_slice(&self.buf, self.header.cvars_off, self.header.num_cvars as usize).unwrap()
    }

    pub fn cvar_fns(&self, entry: &CvarEntry) -> &[u32] {
        let all: &[u32] =
            cast_slice(&self.buf, self.header.cvar_fns_off, self.header.num_cvar_fns as usize)
                .unwrap();
        let s = entry.fn_start as usize;
        &all[s..s + entry.fn_count as usize]
    }

    pub fn cvar_globals(&self, entry: &CvarEntry) -> &[u32] {
        let all: &[u32] = cast_slice(
            &self.buf,
            self.header.cvar_globals_off,
            self.header.num_cvar_globals as usize,
        )
        .unwrap();
        let s = entry.global_start as usize;
        &all[s..s + entry.global_count as usize]
    }

    pub fn fn_strings(&self, fn_idx: u32) -> &[u32] {
        let offs: &[u32] = cast_slice(
            &self.buf,
            self.header.fn_to_str_off,
            self.header.num_fns as usize + 1,
        )
        .unwrap();
        let edges: &[u32] = cast_slice(
            &self.buf,
            self.header.fn_to_str_edges_off,
            self.header.num_fn_to_str_edges as usize,
        )
        .unwrap();
        let s = offs[fn_idx as usize] as usize;
        let e = offs[fn_idx as usize + 1] as usize;
        &edges[s..e]
    }

    /// Count how many distinct CVar entries reference each function index across the entire binary.
    /// Non-ctor functions referencing `>= 3` distinct CVars (or `>= 1000 B` in `.text`) are
    /// runtime settings/biome CVar controllers (e.g. `0x06492B70`, `0x064D2857`, `0x06497AA0`).
    fn build_fn_cvar_ref_counts(&self) -> HashMap<u32, u32> {
        let mut counts: HashMap<u32, u32> = HashMap::new();
        for c in self.cvars() {
            for &fi in self.cvar_fns(c) {
                *counts.entry(fi).or_insert(0) += 1;
            }
        }
        counts
    }

    pub fn find_fn_idx(&self, rva: u32) -> Option<u32> {
        let fns = self.fns();
        let pos = fns.partition_point(|f| f.begin_rva <= rva);
        if pos == 0 {
            return None;
        }
        let idx = pos - 1;
        if rva < fns[idx].end_rva {
            Some(idx as u32)
        } else {
            None
        }
    }

    /// Build exact lowercase-name -> CvarEntry indices map (preserving exact-case priority).
    pub fn cvar_name_map(&self) -> HashMap<String, Vec<usize>> {
        let mut map: HashMap<String, Vec<usize>> = HashMap::with_capacity(self.cvars().len());
        for (i, c) in self.cvars().iter().enumerate() {
            let txt = self.str_text(c.str_idx);
            map.entry(txt.to_ascii_lowercase()).or_default().push(i);
        }
        map
    }

    /// Resolve a requested list of `(cvar_name, fallback_type)` entries directly from `.asaindex`,
    /// seek-only PE64 ctor disassembly, and shipped Pak INI ground truth, computing Layer 1A
    /// provenance for every CVar with zero hardcoded blacklists.
    pub fn resolve_cvars(
        &self,
        wanted: &[(&str, CvarRustType)],
        exe_path: Option<&Path>,
        ini_gt: &ShippedIniGroundTruth,
    ) -> Vec<ResolvedCvar> {
        let cvar_map = self.cvar_name_map();
        let fn_cvar_counts = self.build_fn_cvar_ref_counts();
        let mut pe = exe_path.and_then(|p| PeSeekReader::open(p).ok());
        // Verify PE matches index timestamp before disassembling
        if let Some(ref p) = pe {
            if p.timestamp != self.header.timestamp || p.size_of_image != self.header.size_of_image
            {
                pe = None;
            }
        }
        let mut helper_cache: HashMap<u32, Option<CvarRustType>> = HashMap::new();
        let fns = self.fns();
        let strings = self.strings();
        let mut out = Vec::with_capacity(wanted.len());

        for &(name, fallback_ty) in wanted {
            let key = name.to_ascii_lowercase();
            let Some(indices) = cvar_map.get(&key) else {
                continue;
            };
            // Prefer exact-case entry, then entry with smallest static ctor fn
            let best_idx = indices
                .iter()
                .copied()
                .min_by_key(|&ci| {
                    let e = &self.cvars()[ci];
                    let exact = if self.str_text(e.str_idx) == name { 0u32 } else { 1u32 };
                    let first_fn_rva = self
                        .cvar_fns(e)
                        .first()
                        .map(|&fi| fns[fi as usize].begin_rva)
                        .unwrap_or(u32::MAX);
                    (exact, first_fn_rva)
                })
                .unwrap();

            let entry = &self.cvars()[best_idx];
            let str_rva = strings[entry.str_idx as usize].rva;
            let fn_list = self.cvar_fns(entry);
            let globals = self.cvar_globals(entry);

            // Pick the static initializer ctor (lowest RVA / compact size <= 320B)
            let ctor_fi = fn_list
                .iter()
                .copied()
                .min_by_key(|&fi| {
                    let f = fns[fi as usize];
                    let is_small = if f.size() <= 320 { 0u32 } else { 1u32 };
                    (is_small, f.begin_rva)
                });
            let Some(ctor_fi) = ctor_fi else {
                continue;
            };
            let ctor_fn = fns[ctor_fi as usize];
            let ctor_rva = ctor_fn.begin_rva;

            // Auto-discover runtime `.text` write-controller xrefs across ALL case variants of this CVar
            // (e.g. `r.ScreenPercentage` + `r.screenpercentage`, `0x06492B70`, `0x064D2857`, `0x06497AA0`).
            let mut controller_set: BTreeSet<u32> = BTreeSet::new();
            for &ci in indices {
                let e = &self.cvars()[ci];
                for &fi in self.cvar_fns(e) {
                    if fi == ctor_fi {
                        continue;
                    }
                    let f = fns[fi as usize];
                    let refs = fn_cvar_counts.get(&fi).copied().unwrap_or(0);
                    // Non-ctor runtime controllers are large functions (>= 1000B) or touch >= 3 CVars
                    // (small 80-350B engine helpers reading 1 CVar are NOT Wildcard settings controllers).
                    if f.size() >= 1000 || refs >= 3 {
                        controller_set.insert(f.begin_rva);
                    }
                }
            }
            let write_controller_rvas: Vec<u32> = controller_set.into_iter().collect();

            let mut wrapper_rva = infer_wrapper_from_globals(globals);
            let mut ref_global_rva = 0u32;
            let mut detected_ty: Option<CvarRustType> = None;
            let mut ecvf_flags = 0u32;
            let mut help_text = String::new();

            if let Some(ref mut pe_reader) = pe {
                if let Some(info) =
                    analyze_ctor_pe(pe_reader, self, ctor_fi, ctor_fn, name, globals, &mut helper_cache)
                {
                    if info.wrapper_rva != 0 {
                        wrapper_rva = info.wrapper_rva;
                    }
                    ref_global_rva = info.ref_global_rva;
                    detected_ty = info.value_type;
                    ecvf_flags = info.ecvf_flags;
                    help_text = info.help_text;
                }
            }
            if help_text.is_empty() {
                for &sidx in self.fn_strings(ctor_fi) {
                    let txt = self.str_text(sidx);
                    if !txt.eq_ignore_ascii_case(name) {
                        help_text = txt.to_owned();
                        break;
                    }
                }
            }

            if wrapper_rva == 0 {
                continue;
            }

            let provenance = classify_cvar_provenance(
                &ProvenanceInput {
                    name,
                    ecvf_flags,
                    help_text: &help_text,
                    write_controller_rvas: &write_controller_rvas,
                },
                ini_gt,
            );

            out.push(ResolvedCvar {
                name: name.to_owned(),
                str_rva,
                wrapper_rva,
                ctor_rva,
                ref_global_rva,
                value_type: detected_ty.unwrap_or(fallback_ty),
                ecvf_flags,
                help_text,
                write_controller_rvas,
                provenance,
            });
        }

        out
    }
}

/// Fallback heuristic when the PE file isn't on disk:
/// `FAutoConsoleVariableRef` writes `(wrapper, wrapper + 8)` into `cvar_globals`;
/// `TAutoConsoleVariable<T>` writes `[wrapper, ...]` where `wrapper` is 8-byte aligned.
fn infer_wrapper_from_globals(globals: &[u32]) -> u32 {
    if globals.is_empty() {
        return 0;
    }
    // Check for an explicit `(g, g + 8)` pair (FAutoConsoleVariableRef vtable + IConsoleVariable* slot).
    for &g in globals {
        if g % 8 == 0 && globals.contains(&g.saturating_add(8)) {
            return g;
        }
    }
    // Otherwise pick the first 8-byte-aligned global.
    for &g in globals {
        if g % 8 == 0 {
            return g;
        }
    }
    globals[0]
}

struct Section {
    virtual_addr: u32,
    virtual_size: u32,
    raw_ptr: u32,
    raw_size: u32,
}

struct PeSeekReader {
    file: File,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub image_base: u64,
    sections: Vec<Section>,
}

impl PeSeekReader {
    fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut hdr = vec![0u8; 4096];
        let n = file
            .read(&mut hdr)
            .map_err(|e| format!("read header {}: {e}", path.display()))?;
        hdr.truncate(n);
        if hdr.len() < 0x100 || &hdr[0..2] != b"MZ" {
            return Err("not a PE file".into());
        }
        let pe_off = u32::from_le_bytes(hdr[0x3C..0x40].try_into().unwrap()) as usize;
        if pe_off + 24 + 240 > hdr.len() || &hdr[pe_off..pe_off + 4] != b"PE\0\0" {
            return Err("invalid PE header".into());
        }
        let coff = pe_off + 4;
        let num_sections = u16::from_le_bytes(hdr[coff + 2..coff + 4].try_into().unwrap()) as usize;
        let timestamp = u32::from_le_bytes(hdr[coff + 4..coff + 8].try_into().unwrap());
        let opt_size = u16::from_le_bytes(hdr[coff + 16..coff + 18].try_into().unwrap()) as usize;
        let opt = coff + 20;
        if u16::from_le_bytes(hdr[opt..opt + 2].try_into().unwrap()) != 0x20B {
            return Err("not PE32+".into());
        }
        let image_base = u64::from_le_bytes(hdr[opt + 24..opt + 32].try_into().unwrap());
        let size_of_image = u32::from_le_bytes(hdr[opt + 56..opt + 60].try_into().unwrap());

        let sec_off = opt + opt_size;
        let mut sections = Vec::with_capacity(num_sections);
        for i in 0..num_sections {
            let s = sec_off + i * 40;
            if s + 40 > hdr.len() {
                break;
            }
            sections.push(Section {
                virtual_size: u32::from_le_bytes(hdr[s + 8..s + 12].try_into().unwrap()),
                virtual_addr: u32::from_le_bytes(hdr[s + 12..s + 16].try_into().unwrap()),
                raw_size: u32::from_le_bytes(hdr[s + 16..s + 20].try_into().unwrap()),
                raw_ptr: u32::from_le_bytes(hdr[s + 20..s + 24].try_into().unwrap()),
            });
        }
        Ok(Self {
            file,
            timestamp,
            size_of_image,
            image_base,
            sections,
        })
    }

    fn rva_to_off(&self, rva: u32) -> Option<u64> {
        for s in &self.sections {
            let span = s.raw_size.max(s.virtual_size);
            if rva >= s.virtual_addr && rva < s.virtual_addr.saturating_add(span) {
                let delta = rva - s.virtual_addr;
                if delta < s.raw_size {
                    return Some(s.raw_ptr as u64 + delta as u64);
                }
            }
        }
        None
    }

    fn read_rva(&mut self, rva: u32, len: usize) -> Option<Vec<u8>> {
        let off = self.rva_to_off(rva)?;
        self.file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0u8; len];
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    fn read_full_string(&mut self, rva: u32) -> Option<String> {
        let off = self.rva_to_off(rva)?;
        self.file.seek(SeekFrom::Start(off)).ok()?;
        let mut buf = vec![0u8; 2048];
        let n = self.file.read(&mut buf).ok()?;
        buf.truncate(n);
        if buf.len() >= 4 && buf[1] == 0 {
            let mut u16s = Vec::new();
            for pair in buf.chunks_exact(2) {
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
        for &b in &buf {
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
}

struct CtorInfo {
    wrapper_rva: u32,
    ref_global_rva: u32,
    value_type: Option<CvarRustType>,
    ecvf_flags: u32,
    help_text: String,
}

fn classify_register_helper(
    pe: &mut PeSeekReader,
    idx: &AsaIndexReader,
    helper_rva: u32,
    cache: &mut HashMap<u32, Option<CvarRustType>>,
) -> Option<CvarRustType> {
    if let Some(&cached) = cache.get(&helper_rva) {
        return cached;
    }
    let mut detected = None;
    if let Some(fi) = idx.find_fn_idx(helper_rva) {
        let f = idx.fns()[fi as usize];
        if f.size() > 0 && f.size() <= 512 {
            if let Some(code) = pe.read_rva(f.begin_rva, f.size() as usize) {
                let mut dec = Decoder::with_ip(
                    64,
                    &code,
                    pe.image_base + f.begin_rva as u64,
                    DecoderOptions::NONE,
                );
                let mut saw_movss = false;
                while dec.can_decode() {
                    let insn = dec.decode();
                    if matches!(insn.mnemonic(), Mnemonic::Movss | Mnemonic::Vmovss) {
                        saw_movss = true;
                    }
                    if insn.mnemonic() == Mnemonic::Call && insn.op0_kind() == OpKind::Memory {
                        let disp = insn.memory_displacement64();
                        detected = match disp {
                            0x10 | 0x38 => Some(CvarRustType::F32),
                            0x18 | 0x40 => Some(CvarRustType::I32),
                            0x20 | 0x48 => Some(CvarRustType::Bool),
                            _ if saw_movss => Some(CvarRustType::F32),
                            _ => None,
                        };
                        if detected.is_some() {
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

fn analyze_ctor_pe(
    pe: &mut PeSeekReader,
    idx: &AsaIndexReader,
    ctor_fi: u32,
    ctor_fn: FnEntry,
    cvar_name: &str,
    globals: &[u32],
    helper_cache: &mut HashMap<u32, Option<CvarRustType>>,
) -> Option<CtorInfo> {
    let size = (ctor_fn.size() as usize).min(512);
    if size == 0 {
        return None;
    }
    let code = pe.read_rva(ctor_fn.begin_rva, size)?;
    let mut dec = Decoder::with_ip(
        64,
        &code,
        pe.image_base + ctor_fn.begin_rva as u64,
        DecoderOptions::NONE,
    );

    let mut rcx_rva: Option<u32> = None;
    let mut r8_rva: Option<u32> = None;
    let mut r9_rva: Option<u32> = None;
    let mut last_rax_rva: Option<u32> = None;
    let mut help_str_rva: Option<u32> = None;
    let mut edx_flags: Option<u32> = None;
    let mut rsp20_flags: Option<u32> = None;
    let mut icvar_store_rva: Option<u32> = None;
    let mut ref_global_rva = 0u32;
    let mut value_type: Option<CvarRustType> = None;
    let mut reg_call_seen = false;
    let mut is_ref_ctor = false;

    while dec.can_decode() {
        let insn = dec.decode();

        // Capture `mov edx, imm32` / `xor edx, edx` (TAutoConsoleVariable<T> flags parameter)
        if !reg_call_seen {
            if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Register
                && insn.op0_register() == Register::EDX
                && matches!(insn.op1_kind(), OpKind::Immediate32 | OpKind::Immediate32to64)
            {
                edx_flags = Some(insn.immediate32());
            } else if insn.mnemonic() == Mnemonic::Xor
                && insn.op0_kind() == OpKind::Register
                && insn.op0_register() == Register::EDX
                && insn.op1_kind() == OpKind::Register
                && insn.op1_register() == Register::EDX
            {
                edx_flags = Some(0);
            }
            // Capture `mov dword ptr [rsp+20h], imm32` (FAutoConsoleVariableRef flags parameter)
            if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Memory
                && insn.memory_base() == Register::RSP
                && insn.memory_displacement64() == 0x20
                && matches!(insn.op1_kind(), OpKind::Immediate32 | OpKind::Immediate32to64)
            {
                rsp20_flags = Some(insn.immediate32());
            }
            // Capture `mov [rsp+20h], rax` -> help string passed to TAutoConsoleVariable helper
            if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Memory
                && insn.memory_base() == Register::RSP
                && insn.memory_displacement64() == 0x20
                && insn.op1_kind() == OpKind::Register
                && insn.op1_register() == Register::RAX
            {
                if let Some(srva) = last_rax_rva {
                    help_str_rva = Some(srva);
                }
            }
        }

        if insn.is_ip_rel_memory_operand() {
            let tva = insn.ip_rel_memory_address();
            if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
                let trva = (tva - pe.image_base) as u32;
                if insn.mnemonic() == Mnemonic::Lea {
                    match insn.op0_register() {
                        Register::RAX => {
                            last_rax_rva = Some(trva);
                        }
                        Register::RCX if rcx_rva.is_none() && globals.contains(&trva) => {
                            rcx_rva = Some(trva);
                        }
                        Register::R8 => {
                            r8_rva = Some(trva);
                        }
                        Register::R9 => {
                            r9_rva = Some(trva);
                        }
                        _ => {}
                    }
                } else if reg_call_seen
                    && insn.mnemonic() == Mnemonic::Mov
                    && insn.op0_kind() == OpKind::Memory
                    && insn.op1_kind() == OpKind::Register
                    && insn.op1_register() == Register::RAX
                    && icvar_store_rva.is_none()
                    && globals.contains(&trva)
                {
                    icvar_store_rva = Some(trva);
                }
            }
        }

        // Pattern 2: `call qword ptr [r10+disp]` (FAutoConsoleVariableRef inline registration)
        if !reg_call_seen
            && insn.mnemonic() == Mnemonic::Call
            && insn.op0_kind() == OpKind::Memory
            && insn.memory_base() == Register::R10
        {
            let disp = insn.memory_displacement64();
            let detected = match disp {
                0x10 | 0x38 => Some(CvarRustType::F32),
                0x18 | 0x40 => Some(CvarRustType::I32),
                0x20 | 0x48 => Some(CvarRustType::Bool),
                _ => None,
            };
            if detected.is_some() {
                value_type = detected;
                reg_call_seen = true;
                is_ref_ctor = true;
                if matches!(disp, 0x38 | 0x40 | 0x48 | 0x50) {
                    if let Some(r8) = r8_rva {
                        ref_global_rva = r8;
                    }
                    if help_str_rva.is_none() {
                        help_str_rva = r9_rva;
                    }
                }
            }
        }

        // Pattern 1: direct `call <helper>` (`TAutoConsoleVariable<T>::ctor`)
        if !reg_call_seen
            && insn.mnemonic() == Mnemonic::Call
            && matches!(
                insn.op0_kind(),
                OpKind::NearBranch64 | OpKind::NearBranch32
            )
        {
            let tva = insn.near_branch_target();
            if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
                let target_rva = (tva - pe.image_base) as u32;
                if let Some(hty) = classify_register_helper(pe, idx, target_rva, helper_cache) {
                    value_type = Some(hty);
                    reg_call_seen = true;
                }
            }
        }
    }

    let wrapper_rva = if let Some(slot) = icvar_store_rva {
        let base = slot.saturating_sub(8);
        if globals.contains(&base) {
            base
        } else {
            rcx_rva.unwrap_or_else(|| infer_wrapper_from_globals(globals))
        }
    } else if let Some(rcx) = rcx_rva {
        rcx
    } else {
        infer_wrapper_from_globals(globals)
    };

    let ecvf_flags = if is_ref_ctor {
        rsp20_flags.unwrap_or(0)
    } else {
        edx_flags.or(rsp20_flags).unwrap_or(0)
    };

    let mut help_text = String::new();
    if let Some(hrva) = help_str_rva {
        if let Some(s) = pe.read_full_string(hrva) {
            if !s.eq_ignore_ascii_case(cvar_name) {
                help_text = s;
            }
        }
    }
    if help_text.is_empty() {
        for &sidx in idx.fn_strings(ctor_fi) {
            let txt = idx.str_text(sidx);
            if !txt.eq_ignore_ascii_case(cvar_name) {
                let srva = idx.strings()[sidx as usize].rva;
                help_text = pe
                    .read_full_string(srva)
                    .unwrap_or_else(|| txt.to_owned());
                break;
            }
        }
    }

    Some(CtorInfo {
        wrapper_rva,
        ref_global_rva,
        value_type,
        ecvf_flags,
        help_text,
    })
}

//! Persistent Linux ELF index + `/srv/ark/ShooterGameServer.map` loader and
//! multi-signal Windows-to-Linux function matcher (strings, call shape, vtables, constants).

use crate::index::{
    clean_base_name, demangle_name_only, hash_file_128, hex_short, index_dir, is_notable_f32,
    is_notable_f64, is_notable_int_const, ConstEntry, WinIndex, CONST_F32, CONST_F64, CONST_INT,
};
use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter, Mnemonic, OpKind};
use object::{Object, ObjectSection, ObjectSymbol};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const MAGIC: &[u8; 8] = b"ARKELF02";
const VERSION: u32 = 2;

const REMOTE_MAP: &str = "ark:/srv/ark/ShooterGameServer.map";
const REMOTE_ELF: &str = "ark:/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer";

#[derive(Clone, Debug)]
pub struct LinuxFunc {
    pub addr: u64,
    pub size: u32,
    pub exported: String,
    pub callees_start: u32,
    pub callees_len: u32,
    pub callers_start: u32,
    pub callers_len: u32,
    pub strings_start: u32,
    pub strings_len: u32,
    pub consts_start: u32,
    pub consts_len: u32,
}

pub struct LinuxIndex {
    pub elf_hash: [u8; 16],
    pub funcs: Vec<LinuxFunc>,
    pub callees: Vec<u32>,
    pub callers: Vec<u32>,
    pub literals: Vec<String>,
    pub func_strings: Vec<u32>,
    pub consts: Vec<ConstEntry>,
    pub vtables: Vec<(u32, u32)>, // (slots_start, slots_len)
    pub vtable_slots: Vec<u32>,
}

impl LinuxIndex {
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

    pub fn vtable_slots(&self, vt: usize) -> &[u32] {
        let (s, l) = self.vtables[vt];
        &self.vtable_slots[s as usize..(s + l) as usize]
    }

    pub fn func_by_addr(&self, addr: u64) -> Option<usize> {
        self.funcs.binary_search_by_key(&addr, |f| f.addr).ok()
    }

    pub fn owner_of_addr(&self, addr: u64) -> Option<usize> {
        let i = self.funcs.partition_point(|f| f.addr <= addr).checked_sub(1)?;
        let f = &self.funcs[i];
        (addr < f.addr + f.size.max(1) as u64).then_some(i)
    }
}

pub struct LinuxMap {
    pub by_addr: HashMap<u64, (u64, String)>,
    pub by_name: HashMap<String, Vec<(u64, u64)>>,
}

impl LinuxMap {
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut by_addr = HashMap::new();
        let mut by_name: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for line in text.lines() {
            let mut parts = line.splitn(3, ' ');
            let (Some(a), Some(sz), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let Ok(addr) = u64::from_str_radix(a, 16) else { continue };
            let Ok(size) = u64::from_str_radix(sz, 16) else { continue };
            let clean = clean_base_name(name);
            by_addr.insert(addr, (size, clean.clone()));
            by_name.entry(clean).or_default().push((addr, size));
        }
        Ok(Self { by_addr, by_name })
    }
}

pub fn default_map_path() -> PathBuf {
    index_dir().join("ShooterGameServer.map")
}

pub fn default_elf_path() -> PathBuf {
    index_dir().join("ShooterGameServer.elf")
}

fn scp_fetch(remote: &str, dest: &Path) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension(format!("part.{}", std::process::id()));
    eprintln!("[pdbscan] fetching {remote} -> {} (one-time)...", dest.display());
    let status = Command::new("scp")
        .arg("-q")
        .arg(remote)
        .arg(&tmp)
        .status()?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("scp {remote} failed with {status}"),
        ));
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn ensure_map(override_path: Option<&Path>, refresh: bool) -> io::Result<PathBuf> {
    if let Some(p) = override_path {
        return Ok(p.to_path_buf());
    }
    let p = default_map_path();
    if refresh || !p.exists() {
        scp_fetch(REMOTE_MAP, &p)?;
    }
    Ok(p)
}

pub fn ensure_elf(override_path: Option<&Path>, refresh: bool) -> io::Result<PathBuf> {
    if let Some(p) = override_path {
        return Ok(p.to_path_buf());
    }
    let p = default_elf_path();
    if refresh || !p.exists() {
        scp_fetch(REMOTE_ELF, &p)?;
    }
    Ok(p)
}

pub fn load_or_build_linux(elf_path: &Path, force_rebuild: bool) -> io::Result<LinuxIndex> {
    let elf_hash = hash_file_128(elf_path)?;
    let dir = index_dir();
    let idx_path = dir.join(format!("ShooterGameServer-{}.elfidx", hex_short(&elf_hash)));
    if !force_rebuild && idx_path.exists() {
        if let Ok(idx) = load_linux_index(&idx_path, &elf_hash) {
            return Ok(idx);
        }
    }
    let t0 = std::time::Instant::now();
    eprintln!(
        "[pdbscan] building Linux ELF index -> {} (one-time)...",
        idx_path.display()
    );
    let idx = build_linux_index(elf_path, elf_hash)?;
    std::fs::create_dir_all(&dir)?;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p != idx_path {
                if let Some(n) = p.file_name().and_then(|s| s.to_str()) {
                    if n.starts_with("ShooterGameServer-") && n.ends_with(".elfidx") {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
    save_linux_index(&idx, &idx_path)?;
    eprintln!(
        "[pdbscan] indexed {} Linux funcs, {} strings, {} vtables in {:.2}s",
        idx.funcs.len(),
        idx.literals.len(),
        idx.vtables.len(),
        t0.elapsed().as_secs_f64()
    );
    Ok(idx)
}

fn read_text_unit(bytes: &[u8], unit: usize) -> Option<String> {
    let printable = |c: u32| (0x20..0x7f).contains(&c) || c == 9 || c == 10;
    let mut out = String::new();
    for ch in bytes.chunks_exact(unit).take(240) {
        let c = match unit {
            1 => ch[0] as u32,
            2 => u16::from_le_bytes([ch[0], ch[1]]) as u32,
            _ => u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]),
        };
        if c == 0 {
            return (out.len() >= 3).then_some(out);
        }
        if !printable(c) {
            return None;
        }
        out.push(c as u8 as char);
    }
    None
}

fn elf_string_at(data_secs: &[(u64, &[u8])], addr: u64) -> Option<String> {
    let &(base, bytes) = data_secs
        .iter()
        .find(|&&(a, b)| addr >= a && addr < a + b.len() as u64)?;
    let rest = &bytes[(addr - base) as usize..];
    read_text_unit(rest, 4).or_else(|| read_text_unit(rest, 1))
}

fn elf_read_bytes<'a>(secs: &'a [(u64, &'a [u8])], addr: u64, len: usize) -> Option<&'a [u8]> {
    let &(base, bytes) = secs
        .iter()
        .find(|&&(a, b)| addr >= a && ((addr - a) as usize + len) <= b.len())?;
    let off = (addr - base) as usize;
    Some(&bytes[off..off + len])
}

fn is_f32_load(m: Mnemonic) -> bool {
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
            | Mnemonic::Vmovss
            | Mnemonic::Vaddss
            | Mnemonic::Vsubss
            | Mnemonic::Vmulss
            | Mnemonic::Vdivss
            | Mnemonic::Vcomiss
            | Mnemonic::Vucomiss
    )
}

fn is_f64_load(m: Mnemonic) -> bool {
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
            | Mnemonic::Vmovsd
            | Mnemonic::Vaddsd
            | Mnemonic::Vsubsd
            | Mnemonic::Vmulsd
            | Mnemonic::Vdivsd
            | Mnemonic::Vcomisd
            | Mnemonic::Vucomisd
    )
}

fn build_linux_index(elf_path: &Path, elf_hash: [u8; 16]) -> io::Result<LinuxIndex> {
    let bytes = std::fs::read(elf_path)?;
    let elf = object::File::parse(&*bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("parse ELF: {e}")))?;

    let mut exported: HashMap<u64, String> = HashMap::new();
    for s in elf.dynamic_symbols() {
        if s.kind() == object::SymbolKind::Text && s.is_definition() {
            if let Ok(n) = s.name() {
                let raw = n.split('@').next().unwrap_or(n);
                exported.insert(s.address(), demangle_name_only(raw));
            }
        }
    }

    let hdr = elf
        .section_by_name(".eh_frame_hdr")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing .eh_frame_hdr"))?;
    let (ha, hd) = (
        hdr.address(),
        hdr.data()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("eh_frame_hdr: {e}")))?,
    );
    if hd.len() < 12 || (hd[0], hd[2], hd[3]) != (1, 0x03, 0x3b) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected .eh_frame_hdr encodings",
        ));
    }
    let count = u32::from_le_bytes(hd[8..12].try_into().unwrap()) as usize;
    let mut starts_v: Vec<u64> = (0..count)
        .map(|i| {
            (ha as i64 + i32::from_le_bytes(hd[12 + i * 8..16 + i * 8].try_into().unwrap()) as i64)
                as u64
        })
        .collect();
    starts_v.sort_unstable();
    starts_v.dedup();

    let ltext = elf
        .section_by_name(".text")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing .text"))?;
    let (lta, ltd) = (
        ltext.address(),
        ltext
            .data()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!(".text: {e}")))?,
    );
    let lend = lta + ltd.len() as u64;

    let bounds: Vec<(u64, u64)> = starts_v
        .iter()
        .enumerate()
        .filter(|(_, s)| **s >= lta && **s < lend)
        .map(|(i, &s)| (s, starts_v.get(i + 1).copied().unwrap_or(lend).min(lend)))
        .collect();

    let data_secs: Vec<(u64, &[u8])> = elf
        .sections()
        .filter(|s| matches!(s.name(), Ok(".rodata") | Ok(".data") | Ok(".data.rel.ro")))
        .filter_map(|s| Some((s.address(), s.data().ok()?)))
        .collect();

    let addr_to_func: HashMap<u64, u32> = bounds
        .iter()
        .enumerate()
        .map(|(i, (s, _))| (*s, i as u32))
        .collect();

    let mut funcs: Vec<LinuxFunc> = bounds
        .iter()
        .map(|&(s, e)| LinuxFunc {
            addr: s,
            size: (e - s) as u32,
            exported: exported.get(&s).cloned().unwrap_or_default(),
            callees_start: 0,
            callees_len: 0,
            callers_start: 0,
            callers_len: 0,
            strings_start: 0,
            strings_len: 0,
            consts_start: 0,
            consts_len: 0,
        })
        .collect();

    // Vtables in .data.rel.ro / .rodata
    let mut vtables: Vec<(u32, u32)> = Vec::new();
    let mut vtable_slots: Vec<u32> = Vec::new();
    for s in elf
        .sections()
        .filter(|s| matches!(s.name(), Ok(".data.rel.ro") | Ok(".rodata")))
    {
        let Ok(d) = s.data() else { continue };
        let mut cur: Vec<u32> = Vec::new();
        for c in d.chunks_exact(8) {
            let v = u64::from_le_bytes(c.try_into().unwrap());
            match addr_to_func.get(&v) {
                Some(&f) => cur.push(f),
                None => {
                    if cur.len() >= 2 {
                        let start = vtable_slots.len() as u32;
                        vtable_slots.extend_from_slice(&cur);
                        vtables.push((start, cur.len() as u32));
                    }
                    cur.clear();
                }
            }
        }
        if cur.len() >= 2 {
            let start = vtable_slots.len() as u32;
            vtable_slots.extend_from_slice(&cur);
            vtables.push((start, cur.len() as u32));
        }
    }

    // Single pass decoding .text
    let mut callees: Vec<u32> = Vec::with_capacity(funcs.len() * 6);
    let mut caller_lists: Vec<Vec<u32>> = vec![Vec::new(); funcs.len()];
    let mut literals: Vec<String> = Vec::new();
    let mut lit_ids: HashMap<String, u32> = HashMap::new();
    let mut addr_str_cache: HashMap<u64, Option<u32>> = HashMap::new();
    let mut func_strings: Vec<u32> = Vec::with_capacity(funcs.len() * 2);
    let mut consts: Vec<ConstEntry> = Vec::with_capacity(funcs.len() * 2);

    let mut cur_callees: Vec<u32> = Vec::new();
    let mut cur_strings: Vec<u32> = Vec::new();
    let mut cur_consts: Vec<ConstEntry> = Vec::new();
    let mut ins = Instruction::default();

    for fid in 0..funcs.len() {
        let start = funcs[fid].addr;
        let size = funcs[fid].size as usize;
        let off = (start - lta) as usize;
        let code = &ltd[off..off + size];
        cur_callees.clear();
        cur_strings.clear();
        cur_consts.clear();

        let mut dec = Decoder::with_ip(64, code, start, DecoderOptions::NONE);
        while dec.can_decode() {
            dec.decode_out(&mut ins);

            if ins.is_call_near() || ins.is_jmp_near() {
                let t = ins.near_branch_target();
                if let Some(&tf) = addr_to_func.get(&t) {
                    if tf as usize != fid && !cur_callees.contains(&tf) {
                        cur_callees.push(tf);
                    }
                }
            }

            // Collect candidate data addresses (RIP-rel and absolute immediates, since non-PIE ELF uses imm32/64 for .rodata strings!)
            let mut str_addrs = [0u64; 3];
            let mut n_addrs = 0usize;
            if ins.is_ip_rel_memory_operand() {
                let a = ins.ip_rel_memory_address();
                str_addrs[n_addrs] = a;
                n_addrs += 1;

                // Float/double constants
                if cur_consts.len() < 48 {
                    let m = ins.mnemonic();
                    if is_f32_load(m) {
                        if let Some(b) = elf_read_bytes(&data_secs, a, 4) {
                            let bits = u32::from_le_bytes(b.try_into().unwrap());
                            if is_notable_f32(f32::from_bits(bits)) {
                                let ce = ConstEntry { kind: CONST_F32, bits: bits as u64 };
                                if !cur_consts.contains(&ce) {
                                    cur_consts.push(ce);
                                }
                            }
                        }
                    } else if is_f64_load(m) {
                        if let Some(b) = elf_read_bytes(&data_secs, a, 8) {
                            let bits = u64::from_le_bytes(b.try_into().unwrap());
                            if is_notable_f64(f64::from_bits(bits)) {
                                let ce = ConstEntry { kind: CONST_F64, bits };
                                if !cur_consts.contains(&ce) {
                                    cur_consts.push(ce);
                                }
                            }
                        }
                    }
                }
            }
            for oi in 0..ins.op_count() {
                let val = match ins.op_kind(oi) {
                    OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64 => {
                        ins.immediate(oi)
                    }
                    _ => continue,
                };
                if val > 0x10000 && n_addrs < str_addrs.len() {
                    str_addrs[n_addrs] = val;
                    n_addrs += 1;
                }
                if cur_consts.len() < 48 && is_notable_int_const(val) {
                    // Don't record ELF code/data pointers as integer constants
                    if !(val >= 0x400000 && val < 0x8000000) {
                        let ce = ConstEntry { kind: CONST_INT, bits: val };
                        if !cur_consts.contains(&ce) {
                            cur_consts.push(ce);
                        }
                    }
                }
            }

            for &a in &str_addrs[..n_addrs] {
                if a <= 0x10000 {
                    continue;
                }
                let lid_opt = *addr_str_cache.entry(a).or_insert_with(|| {
                    let s = elf_string_at(&data_secs, a)?;
                    if let Some(&id) = lit_ids.get(&s) {
                        Some(id)
                    } else {
                        let id = literals.len() as u32;
                        literals.push(s.clone());
                        lit_ids.insert(s, id);
                        Some(id)
                    }
                });
                if let Some(lid) = lid_opt {
                    if !cur_strings.contains(&lid) {
                        cur_strings.push(lid);
                    }
                }
            }
        }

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
    }

    let mut callers: Vec<u32> = Vec::with_capacity(callees.len());
    for (fid, list) in caller_lists.into_iter().enumerate() {
        funcs[fid].callers_start = callers.len() as u32;
        funcs[fid].callers_len = list.len() as u32;
        callers.extend_from_slice(&list);
    }

    Ok(LinuxIndex {
        elf_hash,
        funcs,
        callees,
        callers,
        literals,
        func_strings,
        consts,
        vtables,
        vtable_slots,
    })
}

// ---- Multi-signal Windows -> Linux Matcher ----

#[derive(Clone, Debug)]
pub struct MatchCandidate {
    pub linux_fid: usize,
    pub addr: u64,
    pub size: u32,
    pub score: f64,
    pub in_map_as: Option<String>,
    pub exact_map_hit: bool,
    pub shared_strings: Vec<String>,
    pub shared_callees: Vec<String>,
    pub shared_callers: Vec<String>,
    pub shared_consts: Vec<ConstEntry>,
    pub vtable_note: Option<String>,
    pub locality_note: Option<String>,
}

pub fn format_const(c: ConstEntry) -> String {
    match c.kind {
        CONST_F32 => format!("{:?}f", f32::from_bits(c.bits as u32)),
        CONST_F64 => format!("{:?}", f64::from_bits(c.bits)),
        _ => {
            if c.bits > 0xffff {
                format!("{:#x}", c.bits)
            } else {
                format!("{} ({:#x})", c.bits, c.bits)
            }
        }
    }
}

pub fn match_win_to_linux(
    widx: &WinIndex,
    wfid: usize,
    lidx: &LinuxIndex,
    lmap: &LinuxMap,
    top_n: usize,
) -> Vec<MatchCandidate> {
    let wf = &widx.funcs[wfid];
    let wname = &wf.pretty;

    // Map known names <-> Linux func IDs from ShooterGameServer.map + dynamic exports
    let mut name_to_lfunc: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut lfunc_to_name: HashMap<usize, String> = HashMap::new();
    for (i, lf) in lidx.funcs.iter().enumerate() {
        if let Some((_, mname)) = lmap.by_addr.get(&lf.addr) {
            lfunc_to_name.insert(i, mname.clone());
            name_to_lfunc.entry(mname.as_str()).or_default().push(i);
        } else if !lf.exported.is_empty() {
            lfunc_to_name.insert(i, lf.exported.clone());
            name_to_lfunc.entry(lf.exported.as_str()).or_default().push(i);
        }
    }

    // Build string -> Linux func IDs map ONLY for strings referenced by wf
    let w_strs: Vec<&str> = widx
        .func_strings(wfid)
        .iter()
        .map(|&lid| widx.literals[lid as usize].text.as_str())
        .filter(|s| s.len() >= 4)
        .collect();
    let w_str_set: HashSet<&str> = w_strs.iter().copied().collect();
    let mut str_to_lfuncs: HashMap<&str, Vec<usize>> = HashMap::new();
    if !w_str_set.is_empty() {
        let mut target_lit_ids: HashMap<u32, &str> = HashMap::new();
        for (lid, text) in lidx.literals.iter().enumerate() {
            if let Some(&s) = w_str_set.get(text.as_str()) {
                target_lit_ids.insert(lid as u32, s);
            }
        }
        if !target_lit_ids.is_empty() {
            for (lfid, _) in lidx.funcs.iter().enumerate() {
                for &lid in lidx.func_strings(lfid) {
                    if let Some(&s) = target_lit_ids.get(&lid) {
                        str_to_lfuncs.entry(s).or_default().push(lfid);
                    }
                }
            }
        }
    }

    // Mapped Windows callees & callers -> Linux func IDs
    let mut w_mapped_callees: Vec<(usize, &str)> = Vec::new();
    for &c in widx.func_callees(wfid) {
        let cname = widx.funcs[c as usize].pretty.as_str();
        if let Some(lfs) = name_to_lfunc.get(cname) {
            for &lf in lfs {
                w_mapped_callees.push((lf, cname));
            }
        }
    }
    let mut w_mapped_callers: Vec<(usize, &str)> = Vec::new();
    for &p in widx.func_callers(wfid) {
        let pname = widx.funcs[p as usize].pretty.as_str();
        if let Some(lfs) = name_to_lfunc.get(pname) {
            for &lf in lfs {
                w_mapped_callers.push((lf, pname));
            }
        }
    }

    // Vtable anchor votes
    let mut vtable_votes: HashMap<usize, (f64, String)> = HashMap::new();
    let w_vts = widx.vtables_for_func(wfid as u32);
    if !w_vts.is_empty() {
        // Build lslot index lazily only when the target is a virtual method
        let mut lslot: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
        for (ti, _) in lidx.vtables.iter().enumerate() {
            for (k, &f) in lidx.vtable_slots(ti).iter().enumerate() {
                lslot.entry(f).or_default().push((ti, k));
            }
        }
        for (wvt_id, wslot) in w_vts {
            let wt = widx.vtable_slots(wvt_id);
            let mut cand_vt: HashMap<usize, u32> = HashMap::new();
            for &w in wt {
                let wn = widx.funcs[w as usize].pretty.as_str();
                if let Some(lfs) = name_to_lfunc.get(wn) {
                    if lfs.len() == 1 {
                        if let Some(hits) = lslot.get(&(lfs[0] as u32)) {
                            for &(ti, _) in hits {
                                *cand_vt.entry(ti).or_default() += 1;
                            }
                        }
                    }
                }
            }
            let Some((&best_lt, &votes)) = cand_vt.iter().max_by_key(|(_, v)| **v) else {
                continue;
            };
            if votes < 2 {
                continue;
            }
            let lt = lidx.vtable_slots(best_lt);
            let mut anchors: Vec<(usize, i64)> = Vec::new();
            for (k, &w) in wt.iter().enumerate() {
                let wn = widx.funcs[w as usize].pretty.as_str();
                if let Some(lfs) = name_to_lfunc.get(wn) {
                    if lfs.len() == 1 {
                        let lf = lfs[0] as u32;
                        if let Some(p) = lt.iter().position(|&x| x == lf) {
                            anchors.push((k, p as i64 - k as i64));
                        }
                    }
                }
            }
            let before = anchors.iter().rev().find(|(i, _)| *i <= wslot).map(|a| a.1);
            let after = anchors.iter().find(|(i, _)| *i >= wslot).map(|a| a.1);
            let (shift, bonus) = match (before, after) {
                (Some(b), Some(a)) if a == b => (Some(b), 45.0),
                (Some(b), _) => (Some(b), 22.0),
                (_, Some(a)) => (Some(a), 22.0),
                _ => (None, 0.0),
            };
            if let Some(sh) = shift {
                let pos = wslot as i64 + sh;
                if pos >= 0 && (pos as usize) < lt.len() {
                    let lfid = lt[pos as usize] as usize;
                    let note = format!(
                        "{}[{}] -> Linux vtable[{}] ({votes} anchors)",
                        widx.vtables[wvt_id].class_name, wslot, pos
                    );
                    vtable_votes
                        .entry(lfid)
                        .and_modify(|e| {
                            if bonus > e.0 {
                                *e = (bonus, note.clone());
                            }
                        })
                        .or_insert((bonus, note));
                }
            }
        }
    }

    // Gather candidate set
    let mut candidates: HashSet<usize> = HashSet::new();
    // 1. Exact .map hits
    let mut exact_map_set: HashSet<usize> = HashSet::new();
    if let Some(hits) = lmap.by_name.get(wname) {
        for &(addr, _) in hits {
            if let Some(lfid) = lidx.func_by_addr(addr) {
                candidates.insert(lfid);
                exact_map_set.insert(lfid);
            }
        }
    }
    // 2. String matches
    for lfs in str_to_lfuncs.values() {
        if lfs.len() <= 200 {
            for &lfid in lfs {
                candidates.insert(lfid);
            }
        }
    }
    // 3. Callers of mapped callees (skip ultra-ubiquitous helpers with > 2000 callers)
    for &(callee_lf, _) in &w_mapped_callees {
        let callers = lidx.func_callers(callee_lf);
        if callers.len() <= 2000 {
            for &c in callers {
                candidates.insert(c as usize);
            }
        }
    }
    // 4. Callees of mapped callers
    for &(caller_lf, _) in &w_mapped_callers {
        for &c in lidx.func_callees(caller_lf) {
            candidates.insert(c as usize);
        }
    }
    // 5. Vtable anchors
    for &lfid in vtable_votes.keys() {
        candidates.insert(lfid);
    }

    let w_consts: HashSet<ConstEntry> = widx.func_consts(wfid).iter().copied().collect();

    // If still very few candidates and we have rare constants, scan Linux funcs for shared rare constants
    if candidates.len() < 10 && !w_consts.is_empty() {
        for (lfid, _) in lidx.funcs.iter().enumerate() {
            let mut hits = 0usize;
            for c in lidx.func_consts(lfid) {
                if w_consts.contains(c) {
                    hits += 1;
                }
            }
            if hits >= 2 || (hits == 1 && w_consts.len() == 1) {
                candidates.insert(lfid);
            }
        }
    }

    // Same-class translation-unit address cluster in Linux (methods of the same class link together)
    let w_class_prefix: Option<String> = wname.rfind("::").map(|p| format!("{}::", &wname[..p]));
    let mut class_linux_addrs: Vec<u64> = Vec::new();
    if let Some(ref cp) = w_class_prefix {
        for (mname, addrs) in &lmap.by_name {
            if mname.starts_with(cp.as_str()) {
                for &(a, _) in addrs {
                    class_linux_addrs.push(a);
                }
            }
        }
        class_linux_addrs.sort_unstable();
    }

    // Score every candidate
    let mut scored: Vec<MatchCandidate> = Vec::with_capacity(candidates.len());
    for lfid in candidates {
        let lf = &lidx.funcs[lfid];
        let mut score = 0.0f64;

        let exact_map_hit = exact_map_set.contains(&lfid);
        if exact_map_hit {
            score += 30.0;
        }

        // Strings
        let mut shared_strings = Vec::new();
        for &lid in lidx.func_strings(lfid) {
            let s = lidx.literals[lid as usize].as_str();
            if w_str_set.contains(s) {
                let df = str_to_lfuncs.get(s).map(|v| v.len()).unwrap_or(1);
                score += 28.0 / (1.0 + (df as f64).ln());
                shared_strings.push(s.to_string());
            }
        }

        // Callees
        let l_callees: HashSet<u32> = lidx.func_callees(lfid).iter().copied().collect();
        let mut shared_callees = Vec::new();
        for &(clf, cname) in &w_mapped_callees {
            if l_callees.contains(&(clf as u32)) {
                let df = lidx.func_callers(clf).len().max(1);
                score += 14.0 / (1.0 + (df as f64).ln());
                if !shared_callees.iter().any(|x| x == cname) {
                    shared_callees.push(cname.to_string());
                }
            }
        }

        // Callers
        let l_callers: HashSet<u32> = lidx.func_callers(lfid).iter().copied().collect();
        let mut shared_callers = Vec::new();
        for &(plf, pname) in &w_mapped_callers {
            if l_callers.contains(&(plf as u32)) {
                let df = lidx.func_callees(plf).len().max(1);
                score += 12.0 / (1.0 + (df as f64).ln());
                if !shared_callers.iter().any(|x| x == pname) {
                    shared_callers.push(pname.to_string());
                }
            }
        }

        // Vtable
        let vtable_note = if let Some((bonus, note)) = vtable_votes.get(&lfid) {
            score += *bonus;
            Some(note.clone())
        } else {
            None
        };

        // Same-class locality in Linux .text (methods of the same .cpp sit within ~64 KiB)
        let mut locality_note = None;
        if !class_linux_addrs.is_empty() {
            let pos = class_linux_addrs.partition_point(|&a| a < lf.addr);
            let mut min_dist = u64::MAX;
            if pos < class_linux_addrs.len() {
                min_dist = min_dist.min(class_linux_addrs[pos].saturating_sub(lf.addr));
            }
            if pos > 0 {
                min_dist = min_dist.min(lf.addr.saturating_sub(class_linux_addrs[pos - 1]));
            }
            if min_dist <= 0x10000 {
                let bonus = 18.0 * (1.0 - (min_dist as f64 / 0x18000 as f64));
                score += bonus;
                if let Some(ref cp) = w_class_prefix {
                    locality_note = Some(format!(
                        "{} cluster (+{min_dist:#x} from mapped sibling)",
                        cp.trim_end_matches("::")
                    ));
                }
            }
        }

        // Constants
        let mut shared_consts = Vec::new();
        for &c in lidx.func_consts(lfid) {
            if w_consts.contains(&c) {
                let w = match c.kind {
                    CONST_F32 => {
                        let v = f32::from_bits(c.bits as u32);
                        if matches!(v, 1.0 | -1.0 | 0.5 | 2.0 | 0.0) { 1.5 } else { 6.0 }
                    }
                    CONST_F64 => {
                        let v = f64::from_bits(c.bits);
                        if matches!(v, 1.0 | -1.0 | 0.5 | 2.0 | 0.0) { 1.5 } else { 6.0 }
                    }
                    _ => 3.0,
                };
                score += w;
                shared_consts.push(c);
            }
        }

        // Size & call-degree tie-breaker
        if wf.size > 0 && lf.size > 0 {
            let ratio = (lf.size as f64) / (wf.size as f64);
            if (0.35..=3.0).contains(&ratio) {
                score += 2.5 - (ratio.ln().abs() * 1.2).min(2.0);
            }
        }
        let w_deg = widx.func_callees(wfid).len() as f64;
        let l_deg = lidx.func_callees(lfid).len() as f64;
        if w_deg > 0.0 && l_deg > 0.0 {
            let dr = (l_deg + 1.0) / (w_deg + 1.0);
            if (0.4..=2.5).contains(&dr) {
                score += 1.5;
            }
        }

        let in_map_as = lfunc_to_name.get(&lfid).cloned();
        if !exact_map_hit {
            if let Some(ref other) = in_map_as {
                // Penalize candidates already mapped to an unrelated class
                let same_class = w_class_prefix
                    .as_ref()
                    .is_some_and(|cp| other.starts_with(cp.as_str()));
                if !same_class {
                    score -= 4.5;
                }
            }
        }
        scored.push(MatchCandidate {
            linux_fid: lfid,
            addr: lf.addr,
            size: lf.size,
            score,
            in_map_as,
            exact_map_hit,
            shared_strings,
            shared_callees,
            shared_callers,
            shared_consts,
            vtable_note,
            locality_note,
        });
    }

    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.addr.cmp(&b.addr))
    });
    scored.truncate(top_n);
    scored
}

/// Disassemble a Linux function locally from the cached ELF with calls named from `ShooterGameServer.map`
/// and strings/floats resolved from `.rodata`.
pub fn disasm_linux_func(
    elf_path: &Path,
    lidx: &LinuxIndex,
    lmap: &LinuxMap,
    addr: u64,
    max_insns: usize,
) -> io::Result<String> {
    let bytes = std::fs::read(elf_path)?;
    let elf = object::File::parse(&*bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("parse ELF: {e}")))?;
    let ltext = elf
        .section_by_name(".text")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing .text"))?;
    let (lta, ltd) = (ltext.address(), ltext.data().unwrap());
    let data_secs: Vec<(u64, &[u8])> = elf
        .sections()
        .filter(|s| matches!(s.name(), Ok(".rodata") | Ok(".data") | Ok(".data.rel.ro")))
        .filter_map(|s| Some((s.address(), s.data().ok()?)))
        .collect();

    let (start, size) = if let Some(fid) = lidx.func_by_addr(addr).or_else(|| lidx.owner_of_addr(addr)) {
        (lidx.funcs[fid].addr, lidx.funcs[fid].size as usize)
    } else {
        (addr, 0x400)
    };
    if start < lta || (start - lta) as usize >= ltd.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "address outside .text"));
    }
    let off = (start - lta) as usize;
    let code = &ltd[off..(off + size).min(ltd.len())];

    let mut out = String::new();
    let label = lmap
        .by_addr
        .get(&start)
        .map(|(_, n)| n.as_str())
        .unwrap_or("<unmapped>");
    use std::fmt::Write as _;
    let _ = writeln!(out, "{start:x} (size {size:#x}) {label}");

    let mut dec = Decoder::with_ip(64, code, start, DecoderOptions::NONE);
    let mut fmt = IntelFormatter::new();
    let mut ins = Instruction::default();
    let mut text = String::new();
    for n in 0..max_insns {
        if !dec.can_decode() {
            break;
        }
        dec.decode_out(&mut ins);
        text.clear();
        fmt.format(&ins, &mut text);
        let mut note = String::new();
        if ins.is_call_near() || ins.is_jmp_near() {
            let t = ins.near_branch_target();
            if let Some((_, name)) = lmap.by_addr.get(&t) {
                note = format!("  ; {name}");
            } else if let Some(fid) = lidx.func_by_addr(t) {
                if !lidx.funcs[fid].exported.is_empty() {
                    note = format!("  ; {}", lidx.funcs[fid].exported);
                }
            }
        } else if ins.is_ip_rel_memory_operand() {
            let t = ins.ip_rel_memory_address();
            if let Some(s) = elf_string_at(&data_secs, t) {
                note = format!("  ; {s:?}");
            } else if is_f32_load(ins.mnemonic()) {
                if let Some(b) = elf_read_bytes(&data_secs, t, 4) {
                    let v = f32::from_bits(u32::from_le_bytes(b.try_into().unwrap()));
                    if v.is_finite() {
                        note = format!("  ; {v:?}f");
                    }
                }
            } else if is_f64_load(ins.mnemonic()) {
                if let Some(b) = elf_read_bytes(&data_secs, t, 8) {
                    let v = f64::from_bits(u64::from_le_bytes(b.try_into().unwrap()));
                    if v.is_finite() {
                        note = format!("  ; {v:?}");
                    }
                }
            }
        } else {
            for oi in 0..ins.op_count() {
                if matches!(
                    ins.op_kind(oi),
                    OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64
                ) {
                    let v = ins.immediate(oi);
                    if v > 0x10000 {
                        if let Some(s) = elf_string_at(&data_secs, v) {
                            note = format!("  ; {s:?}");
                            break;
                        }
                    }
                }
            }
        }
        let _ = writeln!(out, "  {:x} {text}{note}", ins.ip());
        if n + 1 == max_insns && dec.can_decode() {
            let _ = writeln!(out, "  ... (truncated at {max_insns} instructions)");
        }
    }
    Ok(out)
}

// ---- Binary serialization for LinuxIndex ----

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

fn save_linux_index(idx: &LinuxIndex, path: &Path) -> io::Result<()> {
    let tmp = path.with_extension(format!("elfidx.tmp.{}", std::process::id()));
    {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        w.write_all(MAGIC)?;
        write_u32(&mut w, VERSION)?;
        w.write_all(&idx.elf_hash)?;

        write_u32(&mut w, idx.funcs.len() as u32)?;
        for f in &idx.funcs {
            write_u64(&mut w, f.addr)?;
            write_u32(&mut w, f.size)?;
            write_u32(&mut w, f.callees_start)?;
            write_u32(&mut w, f.callees_len)?;
            write_u32(&mut w, f.callers_start)?;
            write_u32(&mut w, f.callers_len)?;
            write_u32(&mut w, f.strings_start)?;
            write_u32(&mut w, f.strings_len)?;
            write_u32(&mut w, f.consts_start)?;
            write_u32(&mut w, f.consts_len)?;
            write_str(&mut w, &f.exported)?;
        }

        write_u32(&mut w, idx.callees.len() as u32)?;
        for &c in &idx.callees {
            write_u32(&mut w, c)?;
        }
        write_u32(&mut w, idx.callers.len() as u32)?;
        for &c in &idx.callers {
            write_u32(&mut w, c)?;
        }
        write_u32(&mut w, idx.literals.len() as u32)?;
        for s in &idx.literals {
            write_str(&mut w, s)?;
        }
        write_u32(&mut w, idx.func_strings.len() as u32)?;
        for &s in &idx.func_strings {
            write_u32(&mut w, s)?;
        }
        write_u32(&mut w, idx.consts.len() as u32)?;
        for c in &idx.consts {
            w.write_all(&[c.kind])?;
            write_u64(&mut w, c.bits)?;
        }
        write_u32(&mut w, idx.vtables.len() as u32)?;
        for &(s, l) in &idx.vtables {
            write_u32(&mut w, s)?;
            write_u32(&mut w, l)?;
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
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated elfidx"));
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

fn load_linux_index(path: &Path, expected_hash: &[u8; 16]) -> io::Result<LinuxIndex> {
    let data = std::fs::read(path)?;
    let mut c = Cursor { buf: &data, pos: 0 };
    if c.take(8)? != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad magic"));
    }
    if c.u32()? != VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "version mismatch"));
    }
    let elf_hash: [u8; 16] = c.take(16)?.try_into().unwrap();
    if &elf_hash != expected_hash {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "hash mismatch"));
    }

    let nfuncs = c.u32()? as usize;
    let mut funcs = Vec::with_capacity(nfuncs);
    for _ in 0..nfuncs {
        funcs.push(LinuxFunc {
            addr: c.u64()?,
            size: c.u32()?,
            callees_start: c.u32()?,
            callees_len: c.u32()?,
            callers_start: c.u32()?,
            callers_len: c.u32()?,
            strings_start: c.u32()?,
            strings_len: c.u32()?,
            consts_start: c.u32()?,
            consts_len: c.u32()?,
            exported: c.str()?,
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
    let nlits = c.u32()? as usize;
    let mut literals = Vec::with_capacity(nlits);
    for _ in 0..nlits {
        literals.push(c.str()?);
    }
    let func_strings = read_u32_vec(&mut c)?;
    let nconsts = c.u32()? as usize;
    let mut consts = Vec::with_capacity(nconsts);
    for _ in 0..nconsts {
        consts.push(ConstEntry {
            kind: c.u8()?,
            bits: c.u64()?,
        });
    }
    let nvt = c.u32()? as usize;
    let mut vtables = Vec::with_capacity(nvt);
    for _ in 0..nvt {
        vtables.push((c.u32()?, c.u32()?));
    }
    let vtable_slots = read_u32_vec(&mut c)?;

    Ok(LinuxIndex {
        elf_hash,
        funcs,
        callees,
        callers,
        literals,
        func_strings,
        consts,
        vtables,
        vtable_slots,
    })
}

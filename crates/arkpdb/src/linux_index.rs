//! Persistent Linux stripped-ELF binary index model, builder, and SCP cache loader.
use crate::codec::{write_str, write_u32, write_u64, Cursor};
pub use crate::matcher::{disasm_linux_func, format_const, match_win_to_linux, MatchCandidate};
use crate::scan::{
    clean_base_name, demangle_name_only, elf_read_bytes, elf_string_at, hash_file_128_cached,
    hex_short, index_dir, is_f32_load_mnemonic as is_f32_load, is_f64_load_mnemonic as is_f64_load,
    is_notable_f32, is_notable_f64, is_notable_int_const,
};
use crate::win_index::{ConstEntry, CONST_F32, CONST_F64, CONST_INT};
use iced_x86::{Decoder, DecoderOptions, Instruction, OpKind};
use object::{Object, ObjectSection, ObjectSymbol};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const MAGIC: &[u8; 8] = b"ARKELF02";
const VERSION: u32 = 2;

const LOCAL_MAP: &str = "/srv/ark/ShooterGameServer.map";
const LOCAL_ELF: &str = "/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer";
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
    let local = Path::new(LOCAL_MAP);
    if local.exists() {
        return local.to_path_buf();
    }
    index_dir().join("ShooterGameServer.map")
}

pub fn default_elf_path() -> PathBuf {
    let local = Path::new(LOCAL_ELF);
    if local.exists() {
        return local.to_path_buf();
    }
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
    let local = Path::new(LOCAL_MAP);
    if local.exists() {
        return Ok(local.to_path_buf());
    }
    let p = index_dir().join("ShooterGameServer.map");
    if refresh || !p.exists() {
        scp_fetch(REMOTE_MAP, &p)?;
    }
    Ok(p)
}

pub fn ensure_elf(override_path: Option<&Path>, refresh: bool) -> io::Result<PathBuf> {
    if let Some(p) = override_path {
        return Ok(p.to_path_buf());
    }
    let local = Path::new(LOCAL_ELF);
    if local.exists() {
        return Ok(local.to_path_buf());
    }
    let p = index_dir().join("ShooterGameServer.elf");
    if refresh || !p.exists() {
        scp_fetch(REMOTE_ELF, &p)?;
    }
    Ok(p)
}

pub fn load_or_build_linux(elf_path: &Path, force_rebuild: bool) -> io::Result<LinuxIndex> {
    let dir = index_dir();
    let elf_hash = hash_file_128_cached(elf_path, &dir)?;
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


fn load_linux_index(path: &Path, expected_hash: &[u8; 16]) -> io::Result<LinuxIndex> {
    let data = std::fs::read(path)?;
    let mut c = Cursor::new(&data);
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

//! Multi-signal Windows-to-Linux function matcher and annotated Linux ELF disassembler.
use crate::linux_index::{LinuxIndex, LinuxMap};
use crate::scan::{elf_read_bytes, elf_string_at, is_f32_load_mnemonic as is_f32_load, is_f64_load_mnemonic as is_f64_load};
use crate::win_index::{ConstEntry, WinIndex, CONST_F32, CONST_F64};
use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter, OpKind};
use object::{Object, ObjectSection};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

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
    let filter = crate::filter::DisasmFilter::count(max_insns);
    disasm_linux_func_filtered(elf_path, lidx, lmap, addr, &filter)
}

/// Disassemble a Linux function from the cached ELF and apply `--lines` / `--match` / `--context`.
pub fn disasm_linux_func_filtered(
    elf_path: &Path,
    lidx: &LinuxIndex,
    lmap: &LinuxMap,
    addr: u64,
    filter: &crate::filter::DisasmFilter,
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
    let mut decoded_lines: Vec<String> = Vec::new();
    let decode_cap = filter.decode_limit();
    let mut stopped_early = false;

    while dec.can_decode() {
        if let Some(cap) = decode_cap {
            if decoded_lines.len() >= cap {
                stopped_early = true;
                break;
            }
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
        decoded_lines.push(format!("  {:x} {text}{note}", ins.ip()));
    }

    let filtered = filter.apply(&decoded_lines);
    for line in &filtered.lines {
        let _ = writeln!(out, "{line}");
    }
    if filter.pattern.is_some() && filtered.total_matches == 0 {
        let _ = writeln!(
            out,
            "  (no instructions matched {:?} out of {} decoded)",
            filter.pattern.as_deref().unwrap_or(""),
            filtered.total_lines
        );
    } else if stopped_early || filtered.truncated {
        let _ = writeln!(
            out,
            "  ... (truncated at {} lines)",
            filtered.lines.len()
        );
    }
    Ok(out)
}


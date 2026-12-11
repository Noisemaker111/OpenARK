// query.rs — Instant (<50 ms) mmap-indexed query subcommands: index, find, fn, crash, calls, callers, cvar, abi-match.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use iced_x86::{Decoder, DecoderOptions, Formatter, IntelFormatter, Mnemonic, OpKind};

use crate::disasm::try_read_string_at_rva;
use crate::index::{build_or_refresh_index, AsaIndex};
use crate::mmap::MmapFile;
use crate::pe::Pe64;

#[inline]
fn eq_ignore_ascii_case_bytes(a: &[u8], b_lower: &[u8]) -> bool {
    if a.len() != b_lower.len() {
        return false;
    }
    for i in 0..a.len() {
        if a[i].to_ascii_lowercase() != b_lower[i] {
            return false;
        }
    }
    true
}

#[inline]
fn contains_ignore_ascii_case(hay: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.len() > hay.len() {
        return false;
    }
    let first = needle_lower[0];
    let last = needle_lower[needle_lower.len() - 1];
    let nlen = needle_lower.len();
    let limit = hay.len() - nlen + 1;
    for i in 0..limit {
        if hay[i].to_ascii_lowercase() == first
            && hay[i + nlen - 1].to_ascii_lowercase() == last
            && eq_ignore_ascii_case_bytes(&hay[i..i + nlen], needle_lower)
        {
            return true;
        }
    }
    false
}

/// Fast single-pass case-insensitive substring search over the NUL-separated `str_blob`.
/// Returns matching `str_idx`s (all `patterns` must match, case-insensitive).
pub fn search_indexed_strings(idx: &AsaIndex, patterns: &[String]) -> Vec<u32> {
    if patterns.is_empty() {
        return Vec::new();
    }
    let lowered: Vec<Vec<u8>> = patterns
        .iter()
        .map(|p| p.as_bytes().iter().map(|b| b.to_ascii_lowercase()).collect())
        .collect();

    // Pick the longest pattern as the primary blob scan needle to minimize candidate checks.
    let (primary_i, primary) = lowered
        .iter()
        .enumerate()
        .max_by_key(|(_, p)| p.len())
        .unwrap();
    if primary.is_empty() {
        return Vec::new();
    }

    let blob = idx.str_blob();
    let nlen = primary.len();
    if nlen > blob.len() {
        return Vec::new();
    }
    let first_lo = primary[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let last_lo = primary[nlen - 1];
    let last_hi = last_lo.to_ascii_uppercase();

    let mut matches = Vec::new();
    let end = blob.len() - nlen + 1;
    let mut i = 0usize;
    while i < end {
        let b = blob[i];
        if b == first_lo || b == first_hi {
            let bl = blob[i + nlen - 1];
            if (bl == last_lo || bl == last_hi)
                && eq_ignore_ascii_case_bytes(&blob[i..i + nlen], primary)
            {
                if let Some(sidx) = idx.find_str_by_blob_pos(i as u32) {
                    let se = &idx.strings()[sidx as usize];
                    let sbytes = idx.str_bytes(sidx);
                    // Verify match stayed inside this string (didn't cross NUL) and matches all other patterns
                    let str_end = se.blob_off as usize + se.len as usize;
                    if i + nlen <= str_end {
                        let all_ok = lowered.iter().enumerate().all(|(pi, pat)| {
                            pi == primary_i || contains_ignore_ascii_case(sbytes, pat)
                        });
                        if all_ok {
                            matches.push(sidx);
                        }
                    }
                    // Jump directly past this string's NUL terminator so we never match it twice
                    i = str_end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    matches
}

pub fn run_index(exe_path: &Path, force: bool) -> Result<(), String> {
    let stats = build_or_refresh_index(exe_path, force)?;
    println!(
        "INDEX {}: {} ({:.2} MB, {:.1} ms)",
        if stats.cached { "CACHED" } else { "BUILT" },
        stats.index_path.display(),
        stats.index_bytes as f64 / (1024.0 * 1024.0),
        stats.build_ms
    );
    println!(
        "  fns={}  strings={} ({:.2} MB blob)  str_xrefs={}  call_edges={}  cvars={}",
        stats.num_fns,
        stats.num_strings,
        stats.str_blob_len as f64 / (1024.0 * 1024.0),
        stats.num_str_xrefs,
        stats.num_call_edges,
        stats.num_cvars
    );
    Ok(())
}

pub fn run_find_with_index(idx: &AsaIndex, patterns: &[String], limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let mut hits = search_indexed_strings(idx, patterns);
    let total = hits.len();

    // Sort: strings with xrefs first, then exact/shorter matches, then higher ref count
    let pat0_len = patterns.first().map(|p| p.len()).unwrap_or(0);
    hits.sort_unstable_by(|&a, &b| {
        let ra = idx.str_refs(a).len();
        let rb = idx.str_refs(b).len();
        let has_a = ra > 0;
        let has_b = rb > 0;
        let ea = idx.strings()[a as usize];
        let eb = idx.strings()[b as usize];
        let exact_a = ea.len as usize == pat0_len;
        let exact_b = eb.len as usize == pat0_len;
        has_b
            .cmp(&has_a)
            .then_with(|| exact_b.cmp(&exact_a))
            .then_with(|| rb.cmp(&ra))
            .then_with(|| ea.len.cmp(&eb.len))
            .then_with(|| ea.rva.cmp(&eb.rva))
    });

    println!(
        "=== FIND [{}] ({} matches, showing {}, {:.1} ms) ===",
        patterns.join(" "),
        total,
        total.min(limit),
        t0.elapsed().as_secs_f64() * 1000.0
    );
    let fns = idx.fns();
    for &sidx in hits.iter().take(limit) {
        let se = &idx.strings()[sidx as usize];
        let tag = if se.is_wide() { "W" } else { "A" };
        let refs = idx.str_refs(sidx);
        let txt = idx.str_text(sidx);
        let preview = if txt.len() > 96 { &txt[..96] } else { txt };
        let fn_list: Vec<String> = refs
            .iter()
            .take(6)
            .map(|&fi| format!("0x{:08X}", fns[fi as usize].begin_rva))
            .collect();
        let extra = if refs.len() > 6 {
            format!(" (+{} more)", refs.len() - 6)
        } else {
            String::new()
        };
        if fn_list.is_empty() {
            println!("  0x{:08X} [{tag}] refs={:<4} \"{preview}\"", se.rva, refs.len());
        } else {
            println!(
                "  0x{:08X} [{tag}] refs={:<4} \"{preview}\"  fns=[{}{extra}]",
                se.rva,
                refs.len(),
                fn_list.join(", ")
            );
        }
    }
    Ok(())
}

pub fn run_fn_with_index(
    idx: &AsaIndex,
    exe_path: &Path,
    rva: u32,
    disasm_count: Option<usize>,
    pe_mmap: Option<&MmapFile>,
) -> Result<(), String> {
    let t0 = Instant::now();
    let Some(fn_idx) = idx.find_fn_idx(rva) else {
        return Err(format!("RVA 0x{rva:08X} is not inside any .pdata function"));
    };
    let fns = idx.fns();
    let f = fns[fn_idx as usize];
    let strs = idx.fn_strings(fn_idx);
    let calls = idx.fn_calls(fn_idx);
    let callers = idx.fn_callers(fn_idx);

    println!(
        "=== FN 0x{:08X} [0x{:08X}..0x{:08X}] size={}B (offset +0x{:X}, {:.1} ms) ===",
        f.begin_rva,
        f.begin_rva,
        f.end_rva,
        f.size(),
        rva - f.begin_rva,
        t0.elapsed().as_secs_f64() * 1000.0
    );
    println!("  strings ({}):", strs.len());
    for &sidx in strs.iter().take(24) {
        let se = &idx.strings()[sidx as usize];
        let tag = if se.is_wide() { "W" } else { "A" };
        println!("    0x{:08X} [{tag}] \"{}\"", se.rva, idx.str_text(sidx));
    }
    if strs.len() > 24 {
        println!("    ... (+{} more)", strs.len() - 24);
    }

    println!("  calls ({}):", calls.len());
    for &ci in calls.iter().take(24) {
        let cf = fns[ci as usize];
        let hints = idx.fn_hint_strings(ci, 2);
        let hstr = if hints.is_empty() {
            String::new()
        } else {
            format!("  {}", hints.join(" | "))
        };
        println!("    0x{:08X} ({}B){hstr}", cf.begin_rva, cf.size());
    }
    if calls.len() > 24 {
        println!("    ... (+{} more)", calls.len() - 24);
    }

    println!("  callers ({}):", callers.len());
    for &pi in callers.iter().take(24) {
        let pf = fns[pi as usize];
        let hints = idx.fn_hint_strings(pi, 2);
        let hstr = if hints.is_empty() {
            String::new()
        } else {
            format!("  {}", hints.join(" | "))
        };
        println!("    0x{:08X} ({}B){hstr}", pf.begin_rva, pf.size());
    }
    if callers.len() > 24 {
        println!("    ... (+{} more)", callers.len() - 24);
    }

    if let Some(max_insns) = disasm_count {
        let owned_mmap;
        let mmap = match pe_mmap {
            Some(m) => m,
            None => {
                owned_mmap = MmapFile::open(exe_path)?;
                &owned_mmap
            }
        };
        let pe = Pe64::parse(mmap.as_slice())?;
        let start_rva = rva;
        let off = pe
            .rva_to_off(start_rva)
            .ok_or_else(|| format!("RVA 0x{start_rva:08X} not mapped in PE"))?;
        let len = (f.end_rva.saturating_sub(start_rva) as usize)
            .min(pe.data.len().saturating_sub(off));
        let code = &pe.data[off..off + len];
        println!("  disasm ({} max insns from 0x{start_rva:08X}):", max_insns);
        let mut decoder = Decoder::with_ip(64, code, pe.image_base + start_rva as u64, DecoderOptions::NONE);
        let mut fmt = IntelFormatter::new();
        let mut text = String::new();
        let mut n = 0usize;
        while decoder.can_decode() && n < max_insns {
            let insn = decoder.decode();
            text.clear();
            fmt.format(&insn, &mut text);
            let irva = (insn.ip() - pe.image_base) as u32;
            let rel = (irva - start_rva) as usize;
            let ib = &code[rel..rel + insn.len()];
            let hex: String = ib.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
            let note = annotate_insn(&pe, &idx, &insn, Some(fn_idx));
            println!("    0x{irva:08X}  {hex:<26}  {text}{note}");
            n += 1;
        }
    }
    Ok(())
}

/// Decoded instruction record used for exact crash-site centering.
#[derive(Debug, Clone)]
pub struct DecodedLine {
    pub rva: u32,
    pub len: u8,
    pub hex: String,
    pub text: String,
    pub note: String,
}

/// Given decoded instructions of a function, select a centered window of `window_size` instructions
/// around `target_rva`, returning `(window_slice, fault_index_in_window)`.
pub fn center_instructions(
    insns: &[DecodedLine],
    target_rva: u32,
    window_size: usize,
) -> (&[DecodedLine], Option<usize>) {
    if insns.is_empty() || window_size == 0 {
        return (&[], None);
    }
    let hit = insns
        .iter()
        .position(|ins| target_rva >= ins.rva && target_rva < ins.rva.saturating_add(ins.len as u32))
        .or_else(|| insns.iter().position(|ins| ins.rva >= target_rva));
    let Some(hi) = hit else {
        let start = insns.len().saturating_sub(window_size);
        return (&insns[start..], None);
    };
    let half = window_size / 2;
    let mut start = hi.saturating_sub(half);
    let mut end = (start + window_size).min(insns.len());
    if end - start < window_size && start > 0 {
        start = end.saturating_sub(window_size);
    }
    end = (start + window_size).min(insns.len());
    (&insns[start..end], Some(hi - start))
}

fn annotate_insn(
    pe: &Pe64<'_>,
    idx: &AsaIndex,
    insn: &iced_x86::Instruction,
    cur_fn_idx: Option<u32>,
) -> String {
    if insn.is_ip_rel_memory_operand() {
        let tva = insn.ip_rel_memory_address();
        if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
            let trva = (tva - pe.image_base) as u32;
            if let Some(sidx) = idx.find_str_by_rva(trva) {
                let se = &idx.strings()[sidx as usize];
                let q = if se.is_wide() { "L" } else { "" };
                let s = idx.str_text(sidx);
                let clipped = if s.len() > 80 { &s[..80] } else { s };
                return format!(" ; str 0x{trva:X} {q}\"{clipped}\"");
            }
            if let Some(s) = try_read_string_at_rva(pe, trva) {
                return format!(" ; str 0x{trva:X} {s}");
            }
            return format!(" ; rva 0x{trva:X}");
        }
    } else if matches!(insn.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
        && matches!(
            insn.op0_kind(),
            OpKind::NearBranch64 | OpKind::NearBranch32 | OpKind::NearBranch16
        )
    {
        let tva = insn.near_branch_target();
        if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
            let trva = (tva - pe.image_base) as u32;
            if let Some(ci) = idx.find_fn_idx(trva) {
                if insn.mnemonic() == Mnemonic::Jmp && cur_fn_idx == Some(ci) {
                    return String::new();
                }
                let cf = idx.fns()[ci as usize];
                let hints = idx.fn_hint_strings(ci, 1);
                let h = hints.first().map(|s| format!(" {s}")).unwrap_or_default();
                return format!(" ; fn 0x{:X} ({}B){h}", cf.begin_rva, cf.size());
            }
            return format!(" ; rva 0x{trva:X}");
        }
    }
    String::new()
}

pub fn run_crash_with_index(
    idx: &AsaIndex,
    exe_path: &Path,
    rva: u32,
    pe_mmap: Option<&MmapFile>,
) -> Result<(), String> {
    let t0 = Instant::now();
    let owned_mmap;
    let mmap = match pe_mmap {
        Some(m) => m,
        None => {
            owned_mmap = MmapFile::open(exe_path)?;
            &owned_mmap
        }
    };
    let pe = Pe64::parse(mmap.as_slice())?;
    let fns = idx.fns();

    let fn_idx = idx.find_fn_idx(rva);
    let (decode_start, decode_end) = match fn_idx {
        Some(fi) => {
            let f = fns[fi as usize];
            println!(
                "=== CRASH TRIAGE 0x{:08X} in fn [0x{:08X}..0x{:08X}] (size={}B, +0x{:X}) ===",
                rva,
                f.begin_rva,
                f.end_rva,
                f.size(),
                rva - f.begin_rva
            );
            (f.begin_rva, f.end_rva)
        }
        None => {
            println!("=== CRASH TRIAGE 0x{:08X} (no .pdata function) ===", rva);
            (rva.saturating_sub(64), rva.saturating_add(128))
        }
    };

    if let Some(fi) = fn_idx {
        let strs = idx.fn_strings(fi);
        if !strs.is_empty() {
            println!("  strings ({}):", strs.len());
            for &sidx in strs.iter().take(16) {
                let se = &idx.strings()[sidx as usize];
                let tag = if se.is_wide() { "W" } else { "A" };
                println!("    0x{:08X} [{tag}] \"{}\"", se.rva, idx.str_text(sidx));
            }
            if strs.len() > 16 {
                println!("    ... (+{} more)", strs.len() - 16);
            }
        } else {
            println!("  strings (0)");
        }

        let callers = idx.fn_callers(fi);
        println!("  top callers ({}):", callers.len());
        for &pi in callers.iter().take(12) {
            let pf = fns[pi as usize];
            let hints = idx.fn_hint_strings(pi, 2);
            let hstr = if hints.is_empty() {
                String::new()
            } else {
                format!("  {}", hints.join(" | "))
            };
            println!("    0x{:08X} ({}B){hstr}", pf.begin_rva, pf.size());
        }
        if callers.len() > 12 {
            println!("    ... (+{} more)", callers.len() - 12);
        }
    }

    // Decode exact instructions from function start until 20 instructions past `rva` (exact x64 sync)
    let off = pe
        .rva_to_off(decode_start)
        .ok_or_else(|| format!("RVA 0x{decode_start:08X} not mapped in PE"))?;
    let max_span = (decode_end.saturating_sub(decode_start) as usize)
        .min(pe.data.len().saturating_sub(off));
    let code = &pe.data[off..off + max_span];
    let mut decoder =
        Decoder::with_ip(64, code, pe.image_base + decode_start as u64, DecoderOptions::NONE);
    let mut fmt = IntelFormatter::new();
    let mut text = String::new();
    let mut decoded: Vec<DecodedLine> = Vec::new();
    let mut past_target = 0usize;

    while decoder.can_decode() {
        let insn = decoder.decode();
        let irva = (insn.ip() - pe.image_base) as u32;
        if irva > rva {
            past_target += 1;
            if past_target > 20 {
                break;
            }
        }
        // Only format lines close enough to potentially land in the 30-instruction window
        if irva + 512 >= rva {
            text.clear();
            fmt.format(&insn, &mut text);
            let rel = (irva - decode_start) as usize;
            let ib = &code[rel..rel + insn.len()];
            let hex: String = ib
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            let note = annotate_insn(&pe, &idx, &insn, fn_idx);
            decoded.push(DecodedLine {
                rva: irva,
                len: insn.len() as u8,
                hex,
                text: text.clone(),
                note,
            });
        }
    }

    let (window, fault_idx) = center_instructions(&decoded, rva, 30);
    println!(
        "  instructions ({} centered around 0x{:08X}, {:.1} ms):",
        window.len(),
        rva,
        t0.elapsed().as_secs_f64() * 1000.0
    );
    for (i, line) in window.iter().enumerate() {
        let marker = if fault_idx == Some(i) { ">>>" } else { "   " };
        println!(
            "  {marker} 0x{:08X}  {:<26}  {}{}",
            line.rva, line.hex, line.text, line.note
        );
    }
    Ok(())
}

pub fn run_call_graph_with_index(
    idx: &AsaIndex,
    rva: u32,
    depth: usize,
    reverse: bool,
) -> Result<(), String> {
    let t0 = Instant::now();
    let Some(root_idx) = idx.find_fn_idx(rva) else {
        return Err(format!("RVA 0x{rva:08X} is not inside any .pdata function"));
    };
    let fns = idx.fns();
    let rf = fns[root_idx as usize];
    let dir_label = if reverse { "CALLERS" } else { "CALLS" };
    let depth = depth.clamp(1, 3);
    let edges_root = if reverse {
        idx.fn_callers(root_idx)
    } else {
        idx.fn_calls(root_idx)
    };
    println!(
        "=== {dir_label} of 0x{:08X} ({}B, {} direct, depth={}, {:.1} ms) ===",
        rf.begin_rva,
        rf.size(),
        edges_root.len(),
        depth,
        t0.elapsed().as_secs_f64() * 1000.0
    );
    let root_hints = idx.fn_hint_strings(root_idx, 3);
    if !root_hints.is_empty() {
        println!("  root strings: {}", root_hints.join(" | "));
    }

    let mut visited = HashSet::new();
    visited.insert(root_idx);
    let mut printed = 0usize;
    const MAX_LINES: usize = 120;

    fn dfs(
        idx: &AsaIndex,
        cur: u32,
        cur_depth: usize,
        max_depth: usize,
        reverse: bool,
        visited: &mut HashSet<u32>,
        printed: &mut usize,
    ) {
        let fns = idx.fns();
        let neighbors = if reverse {
            idx.fn_callers(cur)
        } else {
            idx.fn_calls(cur)
        };
        let cap = if cur_depth == 1 { 40 } else { 12 };
        for &nb in neighbors.iter().take(cap) {
            if *printed >= MAX_LINES {
                return;
            }
            let nf = fns[nb as usize];
            let indent = "  ".repeat(cur_depth);
            let arrow = if reverse { "<-" } else { "->" };
            let hints = idx.fn_hint_strings(nb, 2);
            let hstr = if hints.is_empty() {
                String::new()
            } else {
                format!("  {}", hints.join(" | "))
            };
            let deg = if reverse {
                idx.fn_callers(nb).len()
            } else {
                idx.fn_calls(nb).len()
            };
            let seen_tag = if visited.contains(&nb) { " (seen)" } else { "" };
            println!(
                "{indent}{arrow} 0x{:08X} ({}B, deg={deg}){seen_tag}{hstr}",
                nf.begin_rva,
                nf.size()
            );
            *printed += 1;
            if cur_depth < max_depth && visited.insert(nb) {
                dfs(idx, nb, cur_depth + 1, max_depth, reverse, visited, printed);
            }
        }
        if neighbors.len() > cap && *printed < MAX_LINES {
            let indent = "  ".repeat(cur_depth);
            println!("{indent}... (+{} more)", neighbors.len() - cap);
        }
    }

    dfs(&idx, root_idx, 1, depth, reverse, &mut visited, &mut printed);
    Ok(())
}

pub fn run_cvar_with_index(idx: &AsaIndex, pattern: &str, limit: usize) -> Result<(), String> {
    let t0 = Instant::now();
    let pat_lower: Vec<u8> = pattern
        .as_bytes()
        .iter()
        .map(|b| b.to_ascii_lowercase())
        .collect();
    let cvars = idx.cvars();
    let fns = idx.fns();
    let mut hits: Vec<usize> = Vec::new();
    for (ci, entry) in cvars.iter().enumerate() {
        let sbytes = idx.str_bytes(entry.str_idx);
        if contains_ignore_ascii_case(sbytes, &pat_lower) {
            hits.push(ci);
        }
    }
    // Exact match first, then shorter names first
    hits.sort_unstable_by(|&a, &b| {
        let sa = idx.str_bytes(cvars[a].str_idx);
        let sb = idx.str_bytes(cvars[b].str_idx);
        let exact_a = eq_ignore_ascii_case_bytes(sa, &pat_lower);
        let exact_b = eq_ignore_ascii_case_bytes(sb, &pat_lower);
        exact_b
            .cmp(&exact_a)
            .then_with(|| sa.len().cmp(&sb.len()))
            .then_with(|| sa.cmp(sb))
    });

    println!(
        "=== CVAR \"{}\" ({} matches across {} indexed cvars, showing {}, {:.1} ms) ===",
        pattern,
        hits.len(),
        cvars.len(),
        hits.len().min(limit),
        t0.elapsed().as_secs_f64() * 1000.0
    );
    for &ci in hits.iter().take(limit) {
        let entry = &cvars[ci];
        let se = &idx.strings()[entry.str_idx as usize];
        let name = idx.str_text(entry.str_idx);
        let cfns = idx.cvar_fns(entry);
        let cglobals = idx.cvar_globals(entry);
        let fn_str: Vec<String> = cfns
            .iter()
            .take(6)
            .map(|&fi| format!("0x{:08X}({}B)", fns[fi as usize].begin_rva, fns[fi as usize].size()))
            .collect();
        let g_str: Vec<String> = cglobals
            .iter()
            .take(6)
            .map(|&g| format!("0x{g:08X}"))
            .collect();
        println!("  {name}  (str=0x{:08X})", se.rva);
        println!(
            "    fns ({}): [{}]",
            cfns.len(),
            fn_str.join(", ")
        );
        if !g_str.is_empty() {
            println!("    .data globals ({}): [{}]", cglobals.len(), g_str.join(", "));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct AbiMatchCandidate {
    #[allow(dead_code)]
    pub dst_fn_idx: u32,
    pub dst_begin_rva: u32,
    pub dst_size: u32,
    pub score: f64,
    pub direct_str_hits: usize,
    pub caller_str_hits: usize,
    pub callee_str_hits: usize,
    pub dst_calls: usize,
    pub dst_callers: usize,
    pub evidence: Vec<String>,
}

/// Cross-binary function matcher using direct string IDF signatures + 1-hop caller/callee string voting
/// + function size & call-graph degree shape similarity.
pub fn score_abi_matches(
    src: &AsaIndex,
    dst: &AsaIndex,
    src_fn_idx: u32,
    top_n: usize,
) -> Vec<AbiMatchCandidate> {
    let src_fn = src.fns()[src_fn_idx as usize];
    let src_size = src_fn.size();
    let src_direct_strs = src.fn_strings(src_fn_idx);
    let src_calls = src.fn_calls(src_fn_idx);
    let src_callers = src.fn_callers(src_fn_idx);

    // 1) Collect unique string bytes from: direct, 1-hop callers, 1-hop callees
    // Tag each unique string with its role(s)
    #[derive(Default)]
    struct QueryStr {
        direct: bool,
        from_callers: bool,
        from_callees: bool,
        text: String,
    }
    let mut query_map: HashMap<&[u8], usize> = HashMap::new();
    let mut query_strs: Vec<QueryStr> = Vec::new();

    fn add_str<'a>(
        query_map: &mut HashMap<&'a [u8], usize>,
        query_strs: &mut Vec<QueryStr>,
        bytes: &'a [u8],
        direct: bool,
        caller: bool,
        callee: bool,
    ) {
        if bytes.len() < 4 {
            return;
        }
        let id = match query_map.get(bytes) {
            Some(&id) => id,
            None => {
                let id = query_strs.len();
                query_map.insert(bytes, id);
                query_strs.push(QueryStr {
                    direct: false,
                    from_callers: false,
                    from_callees: false,
                    text: String::from_utf8_lossy(bytes).into_owned(),
                });
                id
            }
        };
        if direct {
            query_strs[id].direct = true;
        }
        if caller {
            query_strs[id].from_callers = true;
        }
        if callee {
            query_strs[id].from_callees = true;
        }
    }

    for &si in src_direct_strs {
        add_str(&mut query_map, &mut query_strs, src.str_bytes(si), true, false, false);
    }
    for &pi in src_callers.iter().take(24) {
        for &si in src.fn_strings(pi).iter().take(24) {
            add_str(&mut query_map, &mut query_strs, src.str_bytes(si), false, true, false);
        }
    }
    for &ci in src_calls.iter().take(48) {
        for &si in src.fn_strings(ci).iter().take(16) {
            add_str(&mut query_map, &mut query_strs, src.str_bytes(si), false, false, true);
        }
    }

    // If still zero strings at 1 hop, expand 1 more hop into callers-of-callers
    if query_strs.is_empty() {
        for &pi in src_callers.iter().take(16) {
            for &ppi in src.fn_callers(pi).iter().take(16) {
                for &si in src.fn_strings(ppi).iter().take(12) {
                    add_str(&mut query_map, &mut query_strs, src.str_bytes(si), false, true, false);
                }
            }
        }
    }

    if query_strs.is_empty() {
        return Vec::new();
    }

    // 2) Single fast pass over dst.strings() to map query strings -> dst str_idx list (~2-4 ms)
    let mut len_ok = [false; 257];
    let mut first_ok = [false; 256];
    for &bytes in query_map.keys() {
        if bytes.len() <= 256 {
            len_ok[bytes.len()] = true;
            first_ok[bytes[0] as usize] = true;
        }
    }

    let dst_strs = dst.strings();
    let dst_blob = dst.str_blob();
    let mut matched_dst_strs: Vec<Vec<u32>> = vec![Vec::new(); query_strs.len()];
    for (dsi, se) in dst_strs.iter().enumerate() {
        let len = se.len as usize;
        if len > 256 || !len_ok[len] {
            continue;
        }
        let off = se.blob_off as usize;
        if !first_ok[dst_blob[off] as usize] {
            continue;
        }
        let sbytes = &dst_blob[off..off + len];
        if let Some(&qid) = query_map.get(sbytes) {
            matched_dst_strs[qid].push(dsi as u32);
        }
    }

    // 3) Vote for candidate dst functions using direct strings + 1-hop caller/callee projection
    #[derive(Default)]
    struct Vote {
        score: f64,
        direct_hits: BTreeSet<usize>,
        caller_hits: BTreeSet<usize>,
        callee_hits: BTreeSet<usize>,
    }
    let mut votes: HashMap<u32, Vote> = HashMap::new();

    let mut q_df: Vec<usize> = vec![usize::MAX; query_strs.len()];

    for (qid, dst_sidxs) in matched_dst_strs.iter().enumerate() {
        if dst_sidxs.is_empty() {
            continue;
        }
        // Gather unique dst fns referencing this string
        let mut ref_fns: Vec<u32> = Vec::new();
        for &dsi in dst_sidxs {
            ref_fns.extend_from_slice(dst.str_refs(dsi));
        }
        ref_fns.sort_unstable();
        ref_fns.dedup();
        if ref_fns.is_empty() {
            continue;
        }
        q_df[qid] = ref_fns.len();
        let df = ref_fns.len() as f64;
        let idf = 1.0 / (1.0 + df.ln());
        let qs = &query_strs[qid];

        // Direct string match: vote directly for ref_fns
        if qs.direct && ref_fns.len() <= 256 {
            for &dfi in &ref_fns {
                let v = votes.entry(dfi).or_default();
                if v.direct_hits.insert(qid) {
                    v.score += 50.0 * idf;
                }
            }
        }

        // Caller string match: a caller of src_fn has this string -> vote for callees of dst_caller!
        if qs.from_callers && ref_fns.len() <= 32 {
            for &dst_caller in &ref_fns {
                let callees = dst.fn_calls(dst_caller);
                if callees.len() > 256 {
                    continue;
                }
                let fan_w = 1.0 / (1.0 + (callees.len() as f64).ln());
                for &cand in callees {
                    let v = votes.entry(cand).or_default();
                    if v.caller_hits.insert(qid) {
                        v.score += 24.0 * idf * fan_w;
                    }
                }
            }
        }

        // Callee string match: a callee of src_fn has this string -> vote for callers of dst_callee!
        if qs.from_callees && ref_fns.len() <= 32 {
            for &dst_callee in &ref_fns {
                let callers = dst.fn_callers(dst_callee);
                if callers.len() > 128 {
                    continue;
                }
                let fan_w = 1.0 / (1.0 + (callers.len() as f64).ln());
                for &cand in callers {
                    let v = votes.entry(cand).or_default();
                    if v.callee_hits.insert(qid) {
                        v.score += 18.0 * idf * fan_w;
                    }
                }
            }
        }
    }

    if votes.is_empty() {
        return Vec::new();
    }

    // 4) Combine string/graph votes with structural similarity (size, out-degree, in-degree)
    let dst_fns = dst.fns();
    let src_out = src_calls.len() as f64;
    let src_in = src_callers.len() as f64;

    let mut ranked: Vec<AbiMatchCandidate> = votes
        .into_iter()
        .map(|(dfi, v)| {
            let df = dst_fns[dfi as usize];
            let dst_size = df.size();
            let dst_out = dst.fn_calls(dfi).len();
            let dst_in = dst.fn_callers(dfi).len();

            let max_sz = src_size.max(dst_size).max(32) as f64;
            let sz_diff = (src_size as f64 - dst_size as f64).abs();
            let size_sim = (1.0 - (sz_diff / max_sz)).max(0.0);

            let out_sim = 1.0 / (1.0 + (src_out - dst_out as f64).abs() / src_out.max(4.0));
            let in_sim = 1.0 / (1.0 + (src_in - dst_in as f64).abs() / src_in.max(2.0));

            // Structural bonus scales with vote support so random size matches never beat real string hits
            let multi_signal_bonus = if !v.caller_hits.is_empty() && !v.callee_hits.is_empty() {
                12.0
            } else {
                0.0
            };
            let struct_bonus = 18.0 * size_sim + 10.0 * out_sim + 6.0 * in_sim;
            let total_score = v.score + struct_bonus + multi_signal_bonus;

            let mut evidence = Vec::new();
            let mut dir_sorted: Vec<usize> = v.direct_hits.iter().copied().collect();
            dir_sorted.sort_unstable_by_key(|&qid| (q_df[qid], std::cmp::Reverse(query_strs[qid].text.len())));
            for &qid in dir_sorted.iter().take(3) {
                evidence.push(format!("str:\"{}\"", clip_str(&query_strs[qid].text, 40)));
            }
            let mut caller_sorted: Vec<usize> = v.caller_hits.iter().copied().collect();
            caller_sorted.sort_unstable_by_key(|&qid| (q_df[qid], std::cmp::Reverse(query_strs[qid].text.len())));
            for &qid in caller_sorted.iter().take(2) {
                evidence.push(format!("caller:\"{}\"", clip_str(&query_strs[qid].text, 36)));
            }
            let mut callee_sorted: Vec<usize> = v.callee_hits.iter().copied().collect();
            callee_sorted.sort_unstable_by_key(|&qid| (q_df[qid], std::cmp::Reverse(query_strs[qid].text.len())));
            for &qid in callee_sorted.iter().take(2) {
                evidence.push(format!("callee:\"{}\"", clip_str(&query_strs[qid].text, 36)));
            }

            AbiMatchCandidate {
                dst_fn_idx: dfi,
                dst_begin_rva: df.begin_rva,
                dst_size,
                score: total_score,
                direct_str_hits: v.direct_hits.len(),
                caller_str_hits: v.caller_hits.len(),
                callee_str_hits: v.callee_hits.len(),
                dst_calls: dst_out,
                dst_callers: dst_in,
                evidence,
            }
        })
        .collect();

    ranked.sort_unstable_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.dst_begin_rva.cmp(&b.dst_begin_rva))
    });
    ranked.truncate(top_n);
    ranked
}

fn clip_str(s: &str, max: usize) -> &str {
    if s.len() > max {
        &s[..max]
    } else {
        s
    }
}

pub fn run_abi_match_with_indices(
    src: &AsaIndex,
    dst: &AsaIndex,
    dst_exe: &Path,
    src_rva: u32,
    top_n: usize,
) -> Result<(), String> {
    let t0 = Instant::now();
    let Some(src_fn_idx) = src.find_fn_idx(src_rva) else {
        return Err(format!("src RVA 0x{src_rva:08X} is not inside any .pdata function"));
    };
    let sf = src.fns()[src_fn_idx as usize];
    let matches = score_abi_matches(src, dst, src_fn_idx, top_n);

    println!(
        "=== ABI-MATCH 0x{:08X} ({}B, strs={}, calls={}, callers={}) -> {} ({:.1} ms) ===",
        sf.begin_rva,
        sf.size(),
        src.fn_strings(src_fn_idx).len(),
        src.fn_calls(src_fn_idx).len(),
        src.fn_callers(src_fn_idx).len(),
        dst_exe.file_name().and_then(|s| s.to_str()).unwrap_or("dst"),
        t0.elapsed().as_secs_f64() * 1000.0
    );
    if matches.is_empty() {
        println!("  (no candidate matches found)");
        return Ok(());
    }
    for (rank, m) in matches.iter().enumerate() {
        println!(
            "  #{:<2} 0x{:08X}  score={:6.2}  size={:<5}B  calls={:<3} callers={:<3}  hits(dir={},caller={},callee={})  [{}]",
            rank + 1,
            m.dst_begin_rva,
            m.score,
            m.dst_size,
            m.dst_calls,
            m.dst_callers,
            m.direct_str_hits,
            m.caller_str_hits,
            m.callee_str_hits,
            m.evidence.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{build_index_bytes, is_cvar_name, resolve_target, AsaIndex};
    use std::path::PathBuf;

    /// Build a minimal valid x86-64 PE64 image in memory with `.text`, `.rdata`, `.data`, and `.pdata`
    /// so we can test the full indexer, serializer, mmap/reader, CSR call graph, CVars, crash centering, and abi-match offline.
    fn make_synthetic_pe(timestamp: u32, rva_shift: u32) -> Vec<u8> {
        // Layout (file offsets == RVAs for simplicity):
        // 0x0000..0x0400: DOS + PE64 headers + 4 section headers
        // 0x1000..0x2000: .text   (executable code)
        // 0x2000..0x3000: .rdata  (strings)
        // 0x3000..0x4000: .data   (writable globals)
        // 0x4000..0x5000: .pdata  (RUNTIME_FUNCTION entries)
        let mut buf = vec![0u8; 0x5000];
        let text_va = 0x1000 + rva_shift;
        let rdata_va = 0x2000 + rva_shift;
        let data_va = 0x3000 + rva_shift;
        let pdata_va = 0x4000 + rva_shift;

        // DOS header
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());

        // PE header at 0x80
        let pe = 0x80usize;
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        let coff = pe + 4;
        buf[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
        buf[coff + 2..coff + 4].copy_from_slice(&4u16.to_le_bytes()); // 4 sections
        buf[coff + 4..coff + 8].copy_from_slice(&timestamp.to_le_bytes());
        buf[coff + 16..coff + 18].copy_from_slice(&240u16.to_le_bytes()); // OptionalHeader size

        let opt = coff + 20;
        buf[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes()); // PE32+
        buf[opt + 16..opt + 20].copy_from_slice(&text_va.to_le_bytes()); // EntryPoint
        buf[opt + 24..opt + 32].copy_from_slice(&0x0000_0001_4000_0000u64.to_le_bytes()); // ImageBase
        buf[opt + 56..opt + 60].copy_from_slice(&(0x6000 + rva_shift).to_le_bytes()); // SizeOfImage
        buf[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes

        // DataDirectory[3] = Exception Table (.pdata): 4 entries * 12 = 48 bytes
        let dd3 = opt + 112 + 3 * 8;
        buf[dd3..dd3 + 4].copy_from_slice(&pdata_va.to_le_bytes());
        buf[dd3 + 4..dd3 + 8].copy_from_slice(&48u32.to_le_bytes());

        // Sections
        let sec_base = opt + 240;
        let write_sec = |b: &mut [u8], idx: usize, name: &[u8], va: u32, raw_ptr: u32, chars: u32| {
            let o = sec_base + idx * 40;
            b[o..o + name.len()].copy_from_slice(name);
            b[o + 8..o + 12].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualSize
            b[o + 12..o + 16].copy_from_slice(&va.to_le_bytes());
            b[o + 16..o + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // RawSize
            b[o + 20..o + 24].copy_from_slice(&raw_ptr.to_le_bytes());
            b[o + 36..o + 40].copy_from_slice(&chars.to_le_bytes());
        };
        write_sec(&mut buf, 0, b".text", text_va, 0x1000, 0x6000_0020);
        write_sec(&mut buf, 1, b".rdata", rdata_va, 0x2000, 0x4000_0040);
        write_sec(&mut buf, 2, b".data", data_va, 0x3000, 0xC000_0040);
        write_sec(&mut buf, 3, b".pdata", pdata_va, 0x4000, 0x4000_0040);

        // Strings in .rdata (raw 0x2000):
        // +0x00: UTF-16LE "AHibernationManager\0"
        let s0_rva = rdata_va + 0x00;
        let mut cur = 0x2000usize;
        for u in "AHibernationManager".encode_utf16().chain(std::iter::once(0)) {
            buf[cur..cur + 2].copy_from_slice(&u.to_le_bytes());
            cur += 2;
        }
        // +0x40: UTF-16LE "r.EarlyZPassMovable\0"
        let s1_rva = rdata_va + 0x40;
        cur = 0x2040;
        for u in "r.EarlyZPassMovable".encode_utf16().chain(std::iter::once(0)) {
            buf[cur..cur + 2].copy_from_slice(&u.to_le_bytes());
            cur += 2;
        }
        // +0x80: ASCII "UniqueCalleeAnchor\0"
        let s2_rva = rdata_va + 0x80;
        buf[0x2080..0x2080 + 19].copy_from_slice(b"UniqueCalleeAnchor\0");
        // +0xB0: UTF-16LE "UseHighestPriority\0"
        let s3_rva = rdata_va + 0xB0;
        cur = 0x20B0;
        for u in "UseHighestPriority".encode_utf16().chain(std::iter::once(0)) {
            buf[cur..cur + 2].copy_from_slice(&u.to_le_bytes());
            cur += 2;
        }

        // Helper to emit `48 8D 0D disp32` (LEA rcx, [rip + target])
        let emit_lea = |b: &mut [u8], off: usize, insn_rva: u32, target_rva: u32| {
            let disp = target_rva.wrapping_sub(insn_rva + 7) as i32;
            b[off] = 0x48;
            b[off + 1] = 0x8D;
            b[off + 2] = 0x0D;
            b[off + 3..off + 7].copy_from_slice(&disp.to_le_bytes());
        };
        let emit_call = |b: &mut [u8], off: usize, insn_rva: u32, target_rva: u32| {
            let disp = target_rva.wrapping_sub(insn_rva + 5) as i32;
            b[off] = 0xE8;
            b[off + 1..off + 5].copy_from_slice(&disp.to_le_bytes());
        };
        let emit_jmp = |b: &mut [u8], off: usize, insn_rva: u32, target_rva: u32| {
            let disp = target_rva.wrapping_sub(insn_rva + 5) as i32;
            b[off] = 0xE9;
            b[off + 1..off + 5].copy_from_slice(&disp.to_le_bytes());
        };

        // 4 functions in .text:
        // fn0 [text+0x00 .. +0x40]: caller — refs s3 ("UseHighestPriority"), calls fn1
        let fn0 = text_va + 0x00;
        let fn1 = text_va + 0x40;
        let fn2 = text_va + 0xA0;
        let fn3 = text_va + 0x100;

        // fn0: LEA s3; CALL fn1; RET
        emit_lea(&mut buf, 0x1000, fn0, s3_rva);
        emit_call(&mut buf, 0x1007, fn0 + 7, fn1);
        buf[0x100C] = 0xC3;

        // fn1 (0-direct-string target like 0x05A15A50!): CALL fn2; JMP fn3 (tail call)
        emit_call(&mut buf, 0x1040, fn1, fn2);
        emit_jmp(&mut buf, 0x1045, fn1 + 5, fn3);

        // fn2: refs s2 ("UniqueCalleeAnchor") + s0 ("AHibernationManager")
        emit_lea(&mut buf, 0x10A0, fn2, s2_rva);
        emit_lea(&mut buf, 0x10A7, fn2 + 7, s0_rva);
        buf[0x10AE] = 0xC3;

        // fn3: CVar registrar — refs s1 ("r.EarlyZPassMovable") + .data global (data_va + 0x10)
        emit_lea(&mut buf, 0x1100, fn3, s1_rva);
        emit_lea(&mut buf, 0x1107, fn3 + 7, data_va + 0x10);
        buf[0x110E] = 0xC3;

        // .pdata entries
        let pdata_entries = [
            (fn0, fn0 + 0x40),
            (fn1, fn1 + 0x60),
            (fn2, fn2 + 0x60),
            (fn3, fn3 + 0x40),
        ];
        for (i, &(b, e)) in pdata_entries.iter().enumerate() {
            let o = 0x4000 + i * 12;
            buf[o..o + 4].copy_from_slice(&b.to_le_bytes());
            buf[o + 4..o + 8].copy_from_slice(&e.to_le_bytes());
            buf[o + 8..o + 12].copy_from_slice(&0u32.to_le_bytes());
        }
        buf
    }

    #[test]
    fn roundtrip_index_strings_csr_and_cvars() {
        let pe_bytes = make_synthetic_pe(0x1122_3344, 0);
        let pe = Pe64::parse(&pe_bytes).unwrap();
        let (idx_bytes, hdr) = build_index_bytes(&pe, pe_bytes.len() as u64).unwrap();
        assert_eq!(hdr.num_fns, 4);
        assert_eq!(hdr.num_strings, 4);
        assert_eq!(hdr.num_cvars, 1);

        let idx = AsaIndex::from_bytes(idx_bytes).unwrap();
        assert_eq!(idx.header.timestamp, 0x1122_3344);

        // String lookup (case-insensitive)
        let hits = search_indexed_strings(&idx, &["ahibernationmanager".into()]);
        assert_eq!(hits.len(), 1);
        assert_eq!(idx.str_text(hits[0]), "AHibernationManager");
        assert_eq!(idx.str_refs(hits[0]), &[2]); // fn2

        // Call graph: fn0 -> fn1, fn1 -> {fn2, fn3} (including tail-call JMP 0xE9!)
        assert_eq!(idx.fn_calls(0), &[1]);
        assert_eq!(idx.fn_calls(1), &[2, 3]);
        assert_eq!(idx.fn_callers(1), &[0]);
        assert_eq!(idx.fn_callers(2), &[1]);
        assert_eq!(idx.fn_callers(3), &[1]);

        // CVar lookup + discovered .data global
        let cvars = idx.cvars();
        assert_eq!(cvars.len(), 1);
        assert_eq!(idx.str_text(cvars[0].str_idx), "r.EarlyZPassMovable");
        assert_eq!(idx.cvar_fns(&cvars[0]), &[3]);
        assert_eq!(idx.cvar_globals(&cvars[0]), &[0x3010]);
    }

    #[test]
    fn abi_match_finds_zero_string_fn_via_caller_and_callee_signatures() {
        let srv_bytes = make_synthetic_pe(0xAAAA_0001, 0);
        let cli_bytes = make_synthetic_pe(0xBBBB_0002, 0x20_0000);
        let srv_pe = Pe64::parse(&srv_bytes).unwrap();
        let cli_pe = Pe64::parse(&cli_bytes).unwrap();
        let (srv_raw, _) = build_index_bytes(&srv_pe, srv_bytes.len() as u64).unwrap();
        let (cli_raw, _) = build_index_bytes(&cli_pe, cli_bytes.len() as u64).unwrap();
        let srv = AsaIndex::from_bytes(srv_raw).unwrap();
        let cli = AsaIndex::from_bytes(cli_raw).unwrap();

        // fn1 has ZERO direct strings, but caller fn0 has "UseHighestPriority" and callees have unique strings!
        assert!(srv.fn_strings(1).is_empty());
        let matches = score_abi_matches(&srv, &cli, 1, 5);
        assert!(!matches.is_empty());
        assert_eq!(matches[0].dst_fn_idx, 1);
        assert_eq!(matches[0].dst_begin_rva, 0x20_1040);
        assert!(matches[0].caller_str_hits >= 1);
        assert!(matches[0].callee_str_hits >= 1);
    }

    #[test]
    fn crash_centering_selects_30_instructions_with_exact_fault_marker() {
        let lines: Vec<DecodedLine> = (0..80)
            .map(|i| DecodedLine {
                rva: 0x1000 + i * 4,
                len: 4,
                hex: "90 90 90 90".into(),
                text: "nop".into(),
                note: String::new(),
            })
            .collect();

        // Middle of function
        let (win, fault) = center_instructions(&lines, 0x1000 + 40 * 4 + 2, 30);
        assert_eq!(win.len(), 30);
        assert_eq!(fault, Some(15));
        assert_eq!(win[fault.unwrap()].rva, 0x1000 + 40 * 4);

        // Near start of function
        let (win_start, fault_start) = center_instructions(&lines, 0x1000 + 3 * 4, 30);
        assert_eq!(win_start.len(), 30);
        assert_eq!(fault_start, Some(3));
        assert_eq!(win_start[0].rva, 0x1000);

        // Near end of function
        let (win_end, fault_end) = center_instructions(&lines, 0x1000 + 78 * 4, 30);
        assert_eq!(win_end.len(), 30);
        assert_eq!(win_end[fault_end.unwrap()].rva, 0x1000 + 78 * 4);
    }

    #[test]
    fn cvar_classifier_filters_assets_and_accepts_ue5_cvars() {
        assert!(is_cvar_name("r.EarlyZPassMovable"));
        assert!(is_cvar_name("wp.Runtime.EnableServerStreaming"));
        assert!(is_cvar_name("gc.TimeBetweenPurgingPendingKillObjects"));
        assert!(is_cvar_name("ark.MaxHibernatedDinos"));
        assert!(!is_cvar_name("r.shader.ush"));
        assert!(!is_cvar_name("game.ini"));
        assert!(!is_cvar_name("NoDotHere"));
        assert!(!is_cvar_name("foo bar.baz"));
    }

    #[test]
    fn target_alias_resolution_handles_server_client_and_explicit_paths() {
        let s = resolve_target("server");
        assert!(s.to_string_lossy().ends_with("ArkAscendedServer.exe"));
        let c = resolve_target("client");
        assert!(c.to_string_lossy().ends_with("ArkAscended.exe"));
        let explicit = resolve_target(r"D:\custom\MyGame.exe");
        assert_eq!(explicit, PathBuf::from(r"D:\custom\MyGame.exe"));
    }

    #[test]
    fn mmap_file_roundtrip_and_multi_pattern_find() {
        let pe_bytes = make_synthetic_pe(0xDEAD_BEEF, 0);
        let pe = Pe64::parse(&pe_bytes).unwrap();
        let (idx_bytes, _) = build_index_bytes(&pe, pe_bytes.len() as u64).unwrap();
        let tmp = std::env::temp_dir().join(format!(
            "asatool_test_{}_{}.asaindex",
            std::process::id(),
            0xDEAD_BEEFu32
        ));
        std::fs::write(&tmp, &idx_bytes).unwrap();
        let idx = AsaIndex::open(&tmp).unwrap();
        let hits = search_indexed_strings(&idx, &["EarlyZ".into(), "Movable".into()]);
        assert_eq!(hits.len(), 1);
        assert_eq!(idx.str_text(hits[0]), "r.EarlyZPassMovable");
        let empty = search_indexed_strings(&idx, &["EarlyZ".into(), "NonExistent".into()]);
        assert!(empty.is_empty());
        drop(idx);
        let _ = std::fs::remove_file(&tmp);
    }
}

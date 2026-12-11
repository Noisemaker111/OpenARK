// disasm.rs — x86-64 disassembly with UTF-16/ASCII string & .pdata call annotations, RVA/prologue verification, and stack-profile symbolizer.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use asa_abi::{EXPECTED_ENTRY_RVA, EXPECTED_IMAGE_SIZE, EXPECTED_TIMESTAMP, VERIFIED_TARGETS};
use iced_x86::{Decoder, DecoderOptions, Formatter, IntelFormatter, Mnemonic, OpKind};

use crate::pe::{find_containing_fn, Pe64, RuntimeFn};

pub fn parse_hex_rva(s: &str) -> Result<u32, String> {
    let trimmed = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u32::from_str_radix(trimmed, 16).map_err(|_| format!("invalid hex RVA: {s}"))
}

/// Try to read a printable UTF-16LE or ASCII string at `rva` (only in read-only/data sections).
pub fn try_read_string_at_rva(pe: &Pe64<'_>, rva: u32) -> Option<String> {
    let sec = pe
        .sections
        .iter()
        .find(|s| rva >= s.virtual_addr && rva < s.virtual_addr + s.raw_size.max(s.virtual_size))?;
    if sec.name == ".text" || sec.name == ".pdata" || sec.name == ".reloc" {
        return None;
    }
    let off = pe.rva_to_off(rva)?;
    let bytes = &pe.data[off..];
    if bytes.len() < 4 {
        return None;
    }

    // Try UTF-16LE first (common in UE5): printable ASCII followed by 0x00 high byte
    if (0x20..=0x7E).contains(&bytes[0]) && bytes[1] == 0 {
        let mut s = String::new();
        let mut i = 0usize;
        while i + 2 <= bytes.len() && s.len() < 110 {
            let ch = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
            if ch == 0 {
                break;
            }
            if (0x20..=0x7E).contains(&ch) {
                s.push(ch as u8 as char);
            } else if ch == 9 || ch == 10 || ch == 13 {
                s.push(' ');
            } else {
                s.clear();
                break;
            }
            i += 2;
        }
        if s.len() >= 3 {
            return Some(format!("L\"{s}\""));
        }
    }

    // Try ASCII
    if (0x20..=0x7E).contains(&bytes[0]) {
        let mut s = String::new();
        for &b in bytes.iter().take(110) {
            if b == 0 {
                break;
            }
            if (0x20..=0x7E).contains(&b) {
                s.push(b as char);
            } else if b == 9 || b == 10 || b == 13 {
                s.push(' ');
            } else {
                s.clear();
                break;
            }
        }
        if s.len() >= 4 {
            return Some(format!("\"{s}\""));
        }
    }
    None
}

/// Extract referenced strings and direct call targets from a `.pdata` function using exact x64 decoding.
pub fn analyze_fn(pe: &Pe64<'_>, fns: &[RuntimeFn], rva: u32) -> (Option<RuntimeFn>, Vec<String>, Vec<u32>, Vec<u32>) {
    let rf = find_containing_fn(fns, rva);
    let (begin, end) = match &rf {
        Some(f) => (f.begin_rva, f.end_rva),
        None => (rva, rva.saturating_add(0x200)),
    };
    let Some(off) = pe.rva_to_off(begin) else {
        return (rf, Vec::new(), Vec::new(), Vec::new());
    };
    let len = ((end - begin) as usize).min(pe.data.len().saturating_sub(off));
    let code = &pe.data[off..off + len];
    let mut decoder = Decoder::with_ip(64, code, pe.image_base + begin as u64, DecoderOptions::NONE);

    let data_ranges: Vec<(u32, u32)> = pe
        .sections
        .iter()
        .filter(|s| (s.characteristics & 0x8000_0000) != 0)
        .map(|s| (s.virtual_addr, s.virtual_addr + s.virtual_size.max(s.raw_size)))
        .collect();
    let text_range = pe
        .section(".text")
        .map(|s| (s.virtual_addr, s.virtual_addr + s.virtual_size))
        .unwrap_or((0, 0));

    let mut strings = BTreeSet::new();
    let mut calls = BTreeSet::new();
    let mut globals = BTreeSet::new();

    while decoder.can_decode() {
        let insn = decoder.decode();
        if insn.is_invalid() {
            continue;
        }
        if insn.is_ip_rel_memory_operand() {
            let target_va = insn.ip_rel_memory_address();
            if target_va >= pe.image_base && target_va < pe.image_base + pe.size_of_image as u64 {
                let trva = (target_va - pe.image_base) as u32;
                if let Some(s) = try_read_string_at_rva(pe, trva) {
                    strings.insert(s);
                } else if data_ranges.iter().any(|&(a, b)| trva >= a && trva < b) {
                    globals.insert(trva);
                }
            }
        }
        if matches!(insn.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
            && matches!(
                insn.op0_kind(),
                OpKind::NearBranch64 | OpKind::NearBranch32 | OpKind::NearBranch16
            )
        {
            let target_va = insn.near_branch_target();
            if target_va >= pe.image_base && target_va < pe.image_base + pe.size_of_image as u64 {
                let trva = (target_va - pe.image_base) as u32;
                if trva >= text_range.0 && trva < text_range.1 && (trva < begin || trva >= end) {
                    calls.insert(trva);
                }
            }
        }
    }

    (
        rf,
        strings.into_iter().collect(),
        calls.into_iter().collect(),
        globals.into_iter().collect(),
    )
}

pub fn run_disasm(exe_path: &Path, rva: u32, max_insns: usize) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();
    let rf = find_containing_fn(&fns, rva);
    let end_rva = match &rf {
        Some(f) => {
            println!(
                "=== DISASM 0x{:08X} in fn [0x{:08X}..0x{:08X}] ({} bytes) ===",
                rva,
                f.begin_rva,
                f.end_rva,
                f.end_rva - f.begin_rva
            );
            f.end_rva
        }
        None => {
            println!("=== DISASM 0x{:08X} (no .pdata entry) ===", rva);
            rva.saturating_add(512)
        }
    };
    let off = pe
        .rva_to_off(rva)
        .ok_or_else(|| format!("RVA 0x{rva:X} not mapped in PE"))?;
    let len = ((end_rva.saturating_sub(rva)) as usize)
        .min(pe.data.len().saturating_sub(off))
        .max(64.min(pe.data.len().saturating_sub(off)));
    let code = &pe.data[off..off + len];

    let mut decoder = Decoder::with_ip(64, code, pe.image_base + rva as u64, DecoderOptions::NONE);
    let mut fmt = IntelFormatter::new();
    let mut text = String::new();
    let mut n = 0usize;

    while decoder.can_decode() && n < max_insns {
        let insn = decoder.decode();
        text.clear();
        fmt.format(&insn, &mut text);
        let irva = (insn.ip() - pe.image_base) as u32;
        let ib = &code[(irva - rva) as usize..(irva - rva) as usize + insn.len()];
        let hex: String = ib.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");

        let mut note = String::new();
        if insn.is_ip_rel_memory_operand() {
            let tva = insn.ip_rel_memory_address();
            if tva >= pe.image_base && tva < pe.image_base + pe.size_of_image as u64 {
                let trva = (tva - pe.image_base) as u32;
                if let Some(s) = try_read_string_at_rva(&pe, trva) {
                    note = format!(" ; str 0x{trva:X} {s}");
                } else {
                    note = format!(" ; rva 0x{trva:X}");
                }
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
                if let Some(tf) = find_containing_fn(&fns, trva) {
                    note = format!(" ; fn 0x{:X} ({}B)", tf.begin_rva, tf.end_rva - tf.begin_rva);
                } else {
                    note = format!(" ; rva 0x{trva:X}");
                }
            }
        }
        println!("  0x{irva:08X}  {hex:<26}  {text}{note}");
        n += 1;
    }
    Ok(())
}

pub fn run_fn_info(exe_path: &Path, rvas: &[u32], show_callers: bool) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();

    let caller_map: HashMap<u32, Vec<u32>> = if show_callers {
        find_direct_callers(&pe, &fns, rvas)
    } else {
        HashMap::new()
    };

    for &rva in rvas {
        let (rf, strings, calls, globals) = analyze_fn(&pe, &fns, rva);
        let begin = rf.as_ref().map(|f| f.begin_rva).unwrap_or(rva);
        let size = rf.as_ref().map(|f| f.end_rva - f.begin_rva).unwrap_or(0);
        println!("=== fn 0x{begin:08X} (req 0x{rva:08X}, size={size}B) ===");
        if let Some(off) = pe.rva_to_off(begin) {
            let pb = &pe.data[off..(off + 20).min(pe.data.len())];
            let hex: String = pb.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
            println!("  prologue[20]: {hex}");
        }
        if !strings.is_empty() {
            println!("  strings ({}):", strings.len());
            for s in strings.iter().take(15) {
                println!("    {s}");
            }
        }
        if !globals.is_empty() {
            let gs: Vec<String> = globals.iter().take(12).map(|g| format!("0x{g:X}")).collect();
            println!("  globals ({}): {}", globals.len(), gs.join(", "));
        }
        if !calls.is_empty() {
            let cs: Vec<String> = calls.iter().take(16).map(|c| format!("0x{c:X}")).collect();
            println!("  callees ({}): {}", calls.len(), cs.join(", "));
        }
        if show_callers {
            if let Some(cs) = caller_map.get(&begin) {
                println!("  direct callers ({}):", cs.len());
                for &caller in cs.iter().take(12) {
                    let (_, cstrs, _, _) = analyze_fn(&pe, &fns, caller);
                    let preview = cstrs.first().cloned().unwrap_or_default();
                    println!("    0x{caller:08X}  {preview}");
                }
            }
        }
    }
    Ok(())
}

fn find_direct_callers(pe: &Pe64<'_>, fns: &[RuntimeFn], targets: &[u32]) -> HashMap<u32, Vec<u32>> {
    let mut target_set: HashMap<u32, BTreeSet<u32>> = HashMap::new();
    for &r in targets {
        let begin = find_containing_fn(fns, r).map(|f| f.begin_rva).unwrap_or(r);
        target_set.insert(begin, BTreeSet::new());
    }
    let Some(text) = pe.section(".text") else {
        return HashMap::new();
    };
    let start = text.raw_ptr as usize;
    let end = (start + text.raw_size as usize).min(pe.data.len());
    let base_rva = text.virtual_addr;
    let slice = &pe.data[start..end];
    for i in 0..slice.len().saturating_sub(5) {
        if slice[i] == 0xE8 || slice[i] == 0xE9 {
            let disp = i32::from_le_bytes([slice[i + 1], slice[i + 2], slice[i + 3], slice[i + 4]]);
            let insn_rva = base_rva + i as u32;
            let dest = insn_rva.wrapping_add(5).wrapping_add(disp as u32);
            if let Some(callers) = target_set.get_mut(&dest) {
                if let Some(cf) = find_containing_fn(fns, insn_rva) {
                    callers.insert(cf.begin_rva);
                }
            }
        }
    }
    target_set
        .into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

pub fn run_verify(exe_path: &Path) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();

    let mut failures = Vec::new();
    if pe.timestamp != EXPECTED_TIMESTAMP {
        failures.push(format!(
            "TimeDateStamp mismatch: got 0x{:08X}, expected 0x{:08X}",
            pe.timestamp, EXPECTED_TIMESTAMP
        ));
    }
    if pe.size_of_image != EXPECTED_IMAGE_SIZE {
        failures.push(format!(
            "SizeOfImage mismatch: got 0x{:X}, expected 0x{:X}",
            pe.size_of_image, EXPECTED_IMAGE_SIZE
        ));
    }
    if pe.entry_point_rva != EXPECTED_ENTRY_RVA {
        failures.push(format!(
            "EntryPointRVA mismatch: got 0x{:X}, expected 0x{:X}",
            pe.entry_point_rva, EXPECTED_ENTRY_RVA
        ));
    }

    for t in VERIFIED_TARGETS {
        match pe.rva_to_off(t.rva) {
            None => failures.push(format!("{}: RVA 0x{:X} unmapped", t.name, t.rva)),
            Some(off) => {
                let got = pe.data.get(off..off + t.expected_bytes.len());
                if got != Some(t.expected_bytes) {
                    failures.push(format!(
                        "{} @ 0x{:X}: bytes mismatch (got {:02X?}, expected {:02X?})",
                        t.name, t.rva, got, t.expected_bytes
                    ));
                } else {
                    let rf = find_containing_fn(&fns, t.rva);
                    println!(
                        "  OK  {:32} @ 0x{:08X} ({}B verified, fn={:?})",
                        t.name,
                        t.rva,
                        t.expected_bytes.len(),
                        rf.map(|f| format!("0x{:X}..0x{:X}", f.begin_rva, f.end_rva))
                    );
                }
            }
        }
    }

    if !failures.is_empty() {
        for f in &failures {
            eprintln!("VERIFY FAIL: {f}");
        }
        return Err(format!("{} verification failure(s)", failures.len()));
    }
    println!(
        "VERIFY OK: ArkAscendedServer.exe identity (ts=0x{:08X}, size=0x{:X}, ep=0x{:X}) + {} target(s) matched",
        pe.timestamp,
        pe.size_of_image,
        pe.entry_point_rva,
        VERIFIED_TARGETS.len()
    );
    Ok(())
}

/// Annotate every unique `0xXXXXXXXX` RVA appearing in a profiler JSON file with .pdata size + referenced strings!
pub fn run_annotate_profile(exe_path: &Path, profile_json: &Path) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();
    let txt = fs::read_to_string(profile_json).map_err(|e| format!("read {}: {e}", profile_json.display()))?;

    // Collect all unique 0xXXXXXXXX hex RVAs mentioned in the JSON
    let bytes = txt.as_bytes();
    let mut rvas = BTreeSet::new();
    let mut i = 0usize;
    while i + 10 <= bytes.len() {
        if bytes[i] == b'0' && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 2..i + 10]) {
                if hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                    if let Ok(v) = u32::from_str_radix(hex_str, 16) {
                        if v >= 0x1000 && v < pe.size_of_image {
                            rvas.insert(v);
                        }
                    }
                    i += 10;
                    continue;
                }
            }
        }
        i += 1;
    }

    println!(
        "=== ANNOTATING {} UNIQUE RVAs FROM {} ===",
        rvas.len(),
        profile_json.display()
    );
    for rva in rvas {
        let (rf, strings, calls, _) = analyze_fn(&pe, &fns, rva);
        let size = rf.as_ref().map(|f| f.end_rva - f.begin_rva).unwrap_or(0);
        // If function itself has no strings, look 1 hop into its direct callees for hint strings
        let mut hints = strings;
        if hints.is_empty() {
            for &c in calls.iter().take(6) {
                let (_, cs, _, _) = analyze_fn(&pe, &fns, c);
                for s in cs.into_iter().take(2) {
                    hints.push(format!("->0x{c:X}:{s}"));
                }
                if hints.len() >= 4 {
                    break;
                }
            }
        }
        let preview: Vec<String> = hints.into_iter().take(4).collect();
        println!(
            "  0x{rva:08X} ({:6}B)  {}",
            size,
            if preview.is_empty() {
                "(no direct strings)".to_string()
            } else {
                preview.join(" | ")
            }
        );
    }
    Ok(())
}

/// Search `.rdata` / `.data` for 8-byte absolute VA references to `rva` (finds FNativeFunctionRegistrar names & vtables!).
pub fn run_ptr_xref(exe_path: &Path, rvas: &[u32]) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    for &rva in rvas {
        let va = (pe.image_base + rva as u64).to_le_bytes();
        println!("=== PTR-XREF 0x{rva:08X} (VA=0x{:X}) ===", pe.image_base + rva as u64);
        let mut hits = 0usize;
        for sec in &pe.sections {
            if sec.name == ".text" || sec.name == ".pdata" || sec.name == ".reloc" {
                continue;
            }
            let start = sec.raw_ptr as usize;
            let end = (start + sec.raw_size as usize).min(pe.data.len());
            let mut off = start;
            while off + 8 <= end {
                if &pe.data[off..off + 8] == &va {
                    let hit_rva = pe.off_to_rva(off).unwrap_or(0);
                    // Check adjacent QWORDs (-8 and +8) for string pointers or .text function pointers
                    let mut notes = Vec::new();
                    for delta in [-8isize, 8isize, -16isize, 16isize] {
                        let p = (off as isize + delta) as usize;
                        if p + 8 <= end {
                            let v = u64::from_le_bytes(pe.data[p..p + 8].try_into().unwrap());
                            if v >= pe.image_base && v < pe.image_base + pe.size_of_image as u64 {
                                let nrva = (v - pe.image_base) as u32;
                                if let Some(s) = try_read_string_at_rva(&pe, nrva) {
                                    notes.push(format!("[{delta:+}]={s}"));
                                } else {
                                    notes.push(format!("[{delta:+}]=0x{nrva:08X}"));
                                }
                            }
                        }
                    }
                    println!("  {} @ 0x{hit_rva:08X}  {}", sec.name, notes.join(" "));
                    hits += 1;
                    if hits >= 16 {
                        break;
                    }
                }
                off += 8;
            }
        }
        if hits == 0 {
            println!("  (no 8-byte VA references in data sections)");
        }
    }
    Ok(())
}

/// Fast `.text` scan for RIP-relative LEA/MOV/CMP instructions referencing any target RVA.
pub fn run_rip_xref(exe_path: &Path, rvas: &[u32]) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();
    let text = pe.section(".text").ok_or("missing .text")?;
    let t_start = text.raw_ptr as usize;
    let t_len = text.raw_size as usize;
    let slice = &pe.data[t_start..t_start + t_len];
    let t_va = text.virtual_addr as i64;
    let targets: HashMap<u32, usize> = rvas.iter().enumerate().map(|(i, &r)| (r, i)).collect();
    let mut results: Vec<Vec<(u32, Option<RuntimeFn>)>> = vec![Vec::new(); rvas.len()];

    // Scan for RIP-relative ModRM (mod=00, rm=101 => (modrm & 0xC7) == 0x05) followed by disp32.
    for i in 1..t_len.saturating_sub(5) {
        let modrm = slice[i];
        if (modrm & 0xC7) != 0x05 {
            continue;
        }
        let op = slice[i - 1];
        // Common RIP-rel opcodes: 8D (LEA), 8B/89 (MOV), 8A/88 (MOV8), 3B/39/38/80/81/83 (CMP), 0F xx, C6/C7, F6/F7, FF (CALL/JMP), 01/03/29/2B
        if !matches!(
            op,
            0x8D | 0x8B
                | 0x89
                | 0x8A
                | 0x88
                | 0x3B
                | 0x39
                | 0x38
                | 0x80
                | 0x81
                | 0x83
                | 0xC6
                | 0xC7
                | 0xF6
                | 0xF7
                | 0xFF
                | 0x01
                | 0x03
                | 0x29
                | 0x2B
                | 0xB6
                | 0xB7
                | 0xBE
                | 0xBF
                | 0x10
                | 0x11
                | 0x2E
                | 0x2F
        ) {
            continue;
        }
        let disp = i32::from_le_bytes(slice[i + 1..i + 5].try_into().unwrap()) as i64;
        // For imm8/imm32 forms (e.g. C7 mov [rip+d], imm32), next_ip is i+5+imm_len, check both 0,1,4
        let base_next = t_va + (i as i64) + 5;
        for extra in [0i64, 1, 4] {
            let tgt = base_next + extra + disp;
            if tgt > 0 && tgt < pe.size_of_image as i64 {
                if let Some(&idx) = targets.get(&(tgt as u32)) {
                    let hit_rva = (t_va + i as i64 - 1) as u32;
                    let rf = find_containing_fn(&fns, hit_rva);
                    if results[idx].len() < 32 {
                        results[idx].push((hit_rva, rf));
                    }
                    break;
                }
            }
        }
    }

    for (idx, &rva) in rvas.iter().enumerate() {
        println!("=== RIP-XREF 0x{rva:08X} ===");
        if results[idx].is_empty() {
            println!("  (no .text RIP-rel references found)");
        } else {
            for (hit, rf) in &results[idx] {
                match rf {
                    Some(f) => println!(
                        "  0x{hit:08X}  in fn [0x{:08X}..0x{:08X}] ({}B)",
                        f.begin_rva,
                        f.end_rva,
                        f.end_rva - f.begin_rva
                    ),
                    None => println!("  0x{hit:08X}  (no .pdata fn)"),
                }
            }
        }
    }
    Ok(())
}

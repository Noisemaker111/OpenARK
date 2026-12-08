// globals.rs — Targeted UE5.8.3 global & core function RVA finder via verified string/code anchors.
use crate::pe::{find_containing_fn, r_i32, Pe64, RuntimeFn};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;

fn encode_utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn find_all_bytes(hay: &[u8], needle: &[u8], limit: usize) -> Vec<usize> {
    let mut res = Vec::new();
    if needle.is_empty() || needle.len() > hay.len() {
        return res;
    }
    let first = needle[0];
    let last = needle[needle.len() - 1];
    let nlen = needle.len();
    let end = hay.len() - nlen + 1;
    let mut i = 0usize;
    while i < end {
        if hay[i] == first && hay[i + nlen - 1] == last && &hay[i..i + nlen] == needle {
            res.push(i);
            if res.len() >= limit {
                break;
            }
            i += nlen;
        } else {
            i += 1;
        }
    }
    res
}

fn find_enclosing_strings(pe: &Pe64<'_>, substr: &str, wide: bool, limit: usize) -> Vec<(u32, String)> {
    let needle = if wide {
        encode_utf16le(substr)
    } else {
        substr.as_bytes().to_vec()
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for sec in &pe.sections {
        if sec.name == ".text" || sec.name == ".pdata" || sec.name == ".reloc" || sec.name == ".rsrc" {
            continue;
        }
        let start = sec.raw_ptr as usize;
        let end = (start + sec.raw_size as usize).min(pe.data.len());
        let slice = &pe.data[start..end];
        for rel in find_all_bytes(slice, &needle, limit * 4) {
            let abs = start + rel;
            let mut s0 = abs;
            if wide {
                while s0 >= start + 2 {
                    let ch = u16::from_le_bytes([pe.data[s0 - 2], pe.data[s0 - 1]]);
                    if ch == 0 || ch > 0x7E || (ch < 0x20 && ch != 9 && ch != 10 && ch != 13) {
                        break;
                    }
                    s0 -= 2;
                    if abs - s0 > 240 {
                        break;
                    }
                }
            } else {
                while s0 > start {
                    let ch = pe.data[s0 - 1];
                    if ch == 0 || ch > 0x7E || (ch < 0x20 && ch != 9 && ch != 10 && ch != 13) {
                        break;
                    }
                    s0 -= 1;
                    if abs - s0 > 180 {
                        break;
                    }
                }
            }
            if let Some(rva) = pe.off_to_rva(s0) {
                if seen.insert(rva) {
                    let mut txt = String::new();
                    if wide {
                        let mut p = s0;
                        while p + 2 <= end && txt.len() < 120 {
                            let ch = u16::from_le_bytes([pe.data[p], pe.data[p + 1]]);
                            if ch == 0 {
                                break;
                            }
                            if (0x20..=0x7E).contains(&ch) {
                                txt.push(ch as u8 as char);
                            }
                            p += 2;
                        }
                    } else {
                        let mut p = s0;
                        while p < end && txt.len() < 120 {
                            let ch = pe.data[p];
                            if ch == 0 {
                                break;
                            }
                            if (0x20..=0x7E).contains(&ch) {
                                txt.push(ch as char);
                            }
                            p += 1;
                        }
                    }
                    out.push((rva, txt));
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
    }
    out
}

fn scan_nearby_data_refs(pe: &Pe64<'_>, rf: &RuntimeFn, around_rva: u32, window: u32) -> Vec<(u32, &'static str, u32)> {
    let lo = rf.begin_rva.max(around_rva.saturating_sub(window));
    let hi = rf.end_rva.min(around_rva.saturating_add(window));
    let Some(start) = pe.rva_to_off(lo) else {
        return Vec::new();
    };
    let len = (hi - lo) as usize;
    if start + len > pe.data.len() {
        return Vec::new();
    }
    let code = &pe.data[start..start + len];
    let data_ranges: Vec<(u32, u32)> = pe
        .sections
        .iter()
        .filter(|s| (s.characteristics & 0x8000_0000) != 0)
        .map(|s| (s.virtual_addr, s.virtual_addr + s.virtual_size.max(s.raw_size)))
        .collect();
    let in_data = |rva: u32| data_ranges.iter().any(|&(a, b)| rva >= a && rva < b);

    let mut out = Vec::new();
    for i in 0..code.len().saturating_sub(7) {
        let b0 = code[i];
        let b1 = code[i + 1];
        let b2 = code[i + 2];
        if (b0 == 0x48 || b0 == 0x4C) && matches!(b1, 0x8B | 0x8D | 0x89) && (b2 & 0xC7) == 0x05 {
            if let Some(disp) = r_i32(code, i + 3) {
                let insn = lo + i as u32;
                let target = insn.wrapping_add(7).wrapping_add(disp as u32);
                if in_data(target) {
                    let op = match b1 {
                        0x8B => "MOV_LOAD",
                        0x8D => "LEA_ADDR",
                        0x89 => "MOV_STORE",
                        _ => "?",
                    };
                    out.push((insn, op, target));
                }
            }
        }
    }
    out
}

pub fn run_strings(exe_path: &Path, patterns: &[String]) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    for pat in patterns {
        println!("=== {pat} (wide) ===");
        for (rva, text) in find_enclosing_strings(&pe, pat, true, 15) {
            println!("  0x{rva:08X}  {text}");
        }
        let ascii = find_enclosing_strings(&pe, pat, false, 8);
        if !ascii.is_empty() {
            println!("=== {pat} (ascii) ===");
            for (rva, text) in ascii {
                println!("  0x{rva:08X}  {text}");
            }
        }
    }
    Ok(())
}

pub fn run_globals(exe_path: &Path) -> Result<(), String> {
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();

    let probes: &[(&str, &str, bool)] = &[
        ("GUObjectArray", "Maximum number of UObjects", true),
        ("GUObjectArray", "GUObjectArray", true),
        ("FNamePool", "ByteProperty", false),
        ("FNamePool", "FNamePool.DuplicateHardcodedName", true),
        ("GWorld", "SeamlessTravel FlushLevelStreaming", true),
        ("GWorld", "World %s not cleaned up", true),
        ("GWorld", "Failed to load map", true),
        ("GMalloc", "Memory allocator:", true),
        ("GMalloc", "Forcing Ansi malloc", true),
        ("GMalloc", "FMallocBinned2", true),
        ("GMalloc", "FMallocBinned3", false),
        ("UWorld::Tick", "TG_PrePhysics", true),
        ("UWorld::Tick", "TickTime", true),
        ("UWorld::Tick", "bTickNewlySpawned", true),
        ("FChaosScene", "ChaosScene", true),
        ("FChaosScene", "PBDRigidsSolver", true),
        ("StartupLog", "has successfully started", true),
        ("StartupLog", "Full Startup:", true),
        ("StartupLog", "Server: \"", true),
        ("ServerFPS", "Average FPS", true),
        ("ServerFPS", "ServerFPS", true),
        ("RCON", "RCONEnabled", true),
        ("RCON", "RCONPort", true),
    ];

    let mut targets: HashMap<u32, (String, String)> = HashMap::new();
    for &(cat, needle, wide) in probes {
        for (rva, text) in find_enclosing_strings(&pe, needle, wide, 4) {
            targets.entry(rva).or_insert_with(|| (cat.to_string(), text));
        }
    }

    // Single linear pass over .text for LEA r64, [RIP+disp32]
    let Some(text) = pe.section(".text") else {
        return Err("missing .text".into());
    };
    let start = text.raw_ptr as usize;
    let end = (start + text.raw_size as usize).min(pe.data.len());
    let base_rva = text.virtual_addr;
    let slice = &pe.data[start..end];
    let mut hits: BTreeMap<String, Vec<(u32, String, u32)>> = BTreeMap::new();
    for i in 0..slice.len().saturating_sub(7) {
        let b0 = slice[i];
        if (b0 == 0x48 || b0 == 0x4C) && slice[i + 1] == 0x8D && (slice[i + 2] & 0xC7) == 0x05 {
            let disp = i32::from_le_bytes([slice[i + 3], slice[i + 4], slice[i + 5], slice[i + 6]]);
            let insn_rva = base_rva + i as u32;
            let target = insn_rva.wrapping_add(7).wrapping_add(disp as u32);
            if let Some((cat, preview)) = targets.get(&target) {
                hits.entry(cat.clone())
                    .or_default()
                    .push((target, preview.clone(), insn_rva));
            }
        }
    }

    for (cat, list) in &hits {
        println!("=== {cat} ({} xrefs) ===", list.len());
        for (str_rva, preview, code_rva) in list.iter().take(5) {
            if let Some(rf) = find_containing_fn(&fns, *code_rva) {
                let refs = scan_nearby_data_refs(&pe, &rf, *code_rva, 0x180);
                let ref_str: Vec<String> = refs
                    .iter()
                    .take(8)
                    .map(|(_, op, t)| format!("{op}:0x{t:X}"))
                    .collect();
                println!(
                    "  str=0x{:X} \"{}\" <- 0x{:X} in fn [0x{:X}..0x{:X}] ({}B)\n    nearby_data: [{}]",
                    str_rva,
                    preview,
                    code_rva,
                    rf.begin_rva,
                    rf.end_rva,
                    rf.end_rva - rf.begin_rva,
                    ref_str.join(", ")
                );
            } else {
                println!("  str=0x{:X} \"{}\" <- 0x{:X} (no .pdata fn)", str_rva, preview, code_rva);
            }
        }
    }
    Ok(())
}

// recon.rs — Deep PE64, UE5 version, allocator, physics, proxy-DLL, and RIP-relative string/global xref scanner.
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

/// Fast byte-slice substring finder returning all offsets (capped).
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

fn read_utf16le_context(data: &[u8], off: usize, max_chars: usize) -> String {
    // Walk back to start of UTF-16LE printable string
    let mut start = off;
    while start >= 2 {
        let ch = u16::from_le_bytes([data[start - 2], data[start - 1]]);
        if (0x20..=0x7E).contains(&ch) {
            start -= 2;
            if off - start >= 120 {
                break;
            }
        } else {
            break;
        }
    }
    let mut chars = Vec::new();
    let mut pos = start;
    while pos + 2 <= data.len() && chars.len() < max_chars {
        let ch = u16::from_le_bytes([data[pos], data[pos + 1]]);
        if (0x20..=0x7E).contains(&ch) {
            chars.push(ch as u8 as char);
            pos += 2;
        } else {
            break;
        }
    }
    chars.into_iter().collect()
}

fn read_ascii_context(data: &[u8], off: usize, max_chars: usize) -> String {
    let mut start = off;
    while start > 0 && (0x20..=0x7E).contains(&data[start - 1]) {
        start -= 1;
        if off - start >= 80 {
            break;
        }
    }
    let mut end = off;
    while end < data.len() && (0x20..=0x7E).contains(&data[end]) && end - start < max_chars {
        end += 1;
    }
    String::from_utf8_lossy(&data[start..end]).into_owned()
}

/// Build an index mapping target_rva -> list of .text instruction RVAs that execute `LEA r64, [RIP+disp32]`.
/// Scans the whole .text section ONCE in linear time (~0.15s for 150 MB).
fn index_rip_leas(pe: &Pe64<'_>, targets: &HashMap<u32, String>) -> HashMap<u32, Vec<u32>> {
    let mut hits: HashMap<u32, Vec<u32>> = HashMap::new();
    if targets.is_empty() {
        return hits;
    }
    let Some(text) = pe.section(".text") else {
        return hits;
    };
    let start = text.raw_ptr as usize;
    let end = (start + text.raw_size as usize).min(pe.data.len());
    let base_rva = text.virtual_addr;
    let slice = &pe.data[start..end];
    if slice.len() < 7 {
        return hits;
    }
    let limit = slice.len() - 7;
    for i in 0..limit {
        let b0 = slice[i];
        // REX.W (0x48) or REX.WR (0x4C) followed by LEA (0x8D) and ModRM rip-rel (mod=00, rm=101 => (modrm & 0xC7) == 0x05)
        if (b0 == 0x48 || b0 == 0x4C) && slice[i + 1] == 0x8D && (slice[i + 2] & 0xC7) == 0x05 {
            let disp = i32::from_le_bytes([slice[i + 3], slice[i + 4], slice[i + 5], slice[i + 6]]);
            let insn_rva = base_rva + i as u32;
            let next_rip = insn_rva.wrapping_add(7);
            let target = next_rip.wrapping_add(disp as u32);
            if targets.contains_key(&target) {
                hits.entry(target).or_default().push(insn_rva);
            }
        }
    }
    hits
}

/// Given a function range in .text, scan for RIP-relative data references pointing into .data/.bss (candidate globals)
/// and direct CALL rel32 targets.
fn scan_fn_globals_and_calls(pe: &Pe64<'_>, rf: &RuntimeFn) -> (Vec<u32>, Vec<u32>) {
    let Some(start) = pe.rva_to_off(rf.begin_rva) else {
        return (Vec::new(), Vec::new());
    };
    let len = (rf.end_rva - rf.begin_rva) as usize;
    if start + len > pe.data.len() {
        return (Vec::new(), Vec::new());
    }
    let code = &pe.data[start..start + len];
    let data_ranges: Vec<(u32, u32)> = pe
        .sections
        .iter()
        .filter(|s| (s.characteristics & 0x8000_0000) != 0) // IMAGE_SCN_MEM_WRITE (.data, .bss)
        .map(|s| (s.virtual_addr, s.virtual_addr + s.virtual_size.max(s.raw_size)))
        .collect();
    let in_data = |rva: u32| data_ranges.iter().any(|&(a, b)| rva >= a && rva < b);

    let mut globals = BTreeSet::new();
    let mut calls = BTreeSet::new();

    for i in 0..code.len().saturating_sub(7) {
        let b0 = code[i];
        let b1 = code[i + 1];
        let b2 = code[i + 2];
        // REX.W/WR + MOV/LEA/CMP/TEST with ModRM rip-rel
        if (b0 == 0x48 || b0 == 0x4C || b0 == 0x44)
            && matches!(b1, 0x8B | 0x8D | 0x89 | 0x39 | 0x3B | 0x85)
            && (b2 & 0xC7) == 0x05
        {
            if let Some(disp) = r_i32(code, i + 3) {
                let target = rf.begin_rva + i as u32 + 7;
                let target = target.wrapping_add(disp as u32);
                if in_data(target) {
                    globals.insert(target);
                }
            }
        }
        // E8 rel32 call
        if b0 == 0xE8 && i + 5 <= code.len() {
            if let Some(disp) = r_i32(code, i + 1) {
                let target = (rf.begin_rva + i as u32 + 5).wrapping_add(disp as u32);
                if let Some(text) = pe.section(".text") {
                    if target >= text.virtual_addr && target < text.virtual_addr + text.virtual_size {
                        calls.insert(target);
                    }
                }
            }
        }
    }
    (
        globals.into_iter().take(12).collect(),
        calls.into_iter().take(12).collect(),
    )
}

fn find_string_containing_rvas(pe: &Pe64<'_>, substr: &str, wide: bool, limit: usize) -> Vec<(u32, String)> {
    let needle = if wide {
        encode_utf16le(substr)
    } else {
        substr.as_bytes().to_vec()
    };
    let mut out = Vec::new();
    let mut seen_rvas = BTreeSet::new();
    for sec in &pe.sections {
        if sec.name == ".text" || sec.name == ".pdata" || sec.name == ".reloc" || sec.name == ".rsrc" {
            continue;
        }
        let start = sec.raw_ptr as usize;
        let end = (start + sec.raw_size as usize).min(pe.data.len());
        let slice = &pe.data[start..end];
        for rel in find_all_bytes(slice, &needle, limit * 4) {
            let abs = start + rel;
            // Walk back to the NUL terminator of the enclosing string
            let mut str_start = abs;
            if wide {
                while str_start >= start + 2 {
                    let ch = u16::from_le_bytes([pe.data[str_start - 2], pe.data[str_start - 1]]);
                    if ch == 0 || ch > 0x7E || (ch < 0x20 && ch != 0x09 && ch != 0x0A && ch != 0x0D) {
                        break;
                    }
                    str_start -= 2;
                    if abs - str_start > 240 {
                        break;
                    }
                }
            } else {
                while str_start > start {
                    let ch = pe.data[str_start - 1];
                    if ch == 0 || ch > 0x7E || (ch < 0x20 && ch != 0x09 && ch != 0x0A && ch != 0x0D) {
                        break;
                    }
                    str_start -= 1;
                    if abs - str_start > 160 {
                        break;
                    }
                }
            }
            if let Some(rva) = pe.off_to_rva(str_start) {
                if seen_rvas.insert(rva) {
                    let text = if wide {
                        read_utf16le_context(pe.data, str_start, 96)
                    } else {
                        read_ascii_context(pe.data, str_start, 96)
                    };
                    out.push((rva, text));
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
    }
    out
}

pub fn run_recon(exe_path: &Path) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    let data = fs::read(exe_path).map_err(|e| format!("read {}: {e}", exe_path.display()))?;
    let pe = Pe64::parse(&data)?;
    let fns = pe.runtime_functions();

    println!("=== PE64 HEADER ===");
    println!("Path:           {}", exe_path.display());
    println!(
        "FileSize:       {} bytes ({:.2} MB)",
        data.len(),
        data.len() as f64 / (1024.0 * 1024.0)
    );
    println!("ImageBase:      0x{:016X}", pe.image_base);
    println!(
        "SizeOfImage:    0x{:X} ({:.2} MB)",
        pe.size_of_image,
        pe.size_of_image as f64 / (1024.0 * 1024.0)
    );
    println!("TimeDateStamp:  0x{:08X} ({})", pe.timestamp, pe.timestamp);
    println!("EntryPointRVA:  0x{:X}", pe.entry_point_rva);
    println!("RuntimeFns:     {} (.pdata entries)", fns.len());

    println!("\n=== SECTIONS ===");
    for s in &pe.sections {
        println!(
            "  {:8} RVA=0x{:08X} VSize={:9.2} MB RawSize={:9.2} MB Flags=0x{:08X}",
            s.name,
            s.virtual_addr,
            s.virtual_size as f64 / (1024.0 * 1024.0),
            s.raw_size as f64 / (1024.0 * 1024.0),
            s.characteristics
        );
    }

    println!("\n=== DEBUG / SYMBOLS ===");
    let pdbs = pe.debug_pdbs();
    if pdbs.is_empty() {
        println!("  No RSDS CodeView debug directory");
    } else {
        for p in &pdbs {
            println!("  RSDS PDB: {} (GUID={} Age={})", p.path, p.guid, p.age);
        }
    }
    let dir = exe_path.parent().unwrap_or(Path::new("."));
    let mut sibling_dlls = Vec::new();
    let mut sibling_pdbs = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let sz = ent.metadata().map(|m| m.len()).unwrap_or(0);
            let low = name.to_ascii_lowercase();
            if low.ends_with(".pdb") || low.ends_with(".dbg") {
                sibling_pdbs.push((name, sz));
            } else if low.ends_with(".dll") || low.ends_with(".exe") {
                sibling_dlls.push((name, sz));
            }
        }
    }
    sibling_dlls.sort();
    sibling_pdbs.sort();
    println!(
        "  Sibling PDBs on disk: {}",
        if sibling_pdbs.is_empty() {
            "NONE".to_string()
        } else {
            format!("{sibling_pdbs:?}")
        }
    );
    println!("  Sibling DLLs/EXEs in Win64 ({}):", sibling_dlls.len());
    for (n, sz) in &sibling_dlls {
        println!("    {:44} {:8.2} MB", n, *sz as f64 / (1024.0 * 1024.0));
    }

    let (exp_count, exp_sample) = pe.exports();
    println!("\n=== EXPORTS ===");
    println!("  Count: {exp_count}");
    for s in exp_sample.iter().take(20) {
        println!("    {s}");
    }

    let imports = pe.imports();
    println!("\n=== STATIC IMPORTS ({} DLLs) ===", imports.len());
    let mut sorted_imp: Vec<(&String, &Vec<String>)> = imports.iter().collect();
    sorted_imp.sort_by_key(|(dll, fns)| (fns.len(), dll.to_ascii_lowercase()));
    for (dll, fns) in &sorted_imp {
        let sample = if fns.len() <= 8 {
            fns.join(", ")
        } else {
            format!("{}, ... (+{})", fns[..4].join(", "), fns.len() - 4)
        };
        println!("  {:36} {:4} imports  [{}]", dll, fns.len(), sample);
    }

    let delay = pe.delay_imports();
    println!("\n=== DELAY-LOAD IMPORTS ({} DLLs) ===", delay.len());
    for (dll, fns) in &delay {
        let sample = if fns.len() <= 6 {
            fns.join(", ")
        } else {
            format!("{}, ... (+{})", fns[..4].join(", "), fns.len() - 4)
        };
        println!("  {:36} {:4} imports  [{}]", dll, fns.len(), sample);
    }

    // UE5 version & build markers
    println!("\n=== ENGINE VERSION & BUILD MARKERS ===");
    for pat in [
        "++UE5+Release-",
        "++UE5+",
        "++ARK",
        "EngineVersion",
        "BuildVersion",
        "ShooterGame",
    ] {
        let wide = encode_utf16le(pat);
        let mut seen = BTreeSet::new();
        for off in find_all_bytes(&data, &wide, 12) {
            let ctx = read_utf16le_context(&data, off, 140);
            if ctx.len() >= pat.len() && seen.insert(ctx.clone()) {
                println!("  [UTF16 {pat}] {ctx}");
            }
        }
        let mut seen_a = BTreeSet::new();
        for off in find_all_bytes(&data, pat.as_bytes(), 8) {
            let ctx = read_ascii_context(&data, off, 120);
            if ctx.len() >= pat.len() + 2 && seen_a.insert(ctx.clone()) {
                if seen_a.len() <= 4 {
                    println!("  [ASCII {pat}] {ctx}");
                }
            }
        }
    }

    // Subsystems & Allocators
    println!("\n=== ALLOCATOR / PHYSICS / NET / ANTICHEAT SIGNATURES ===");
    let probes = [
        (
            "Allocators",
            &[
                "FMallocMimalloc",
                "FMallocBinned2",
                "FMallocBinned3",
                "FMallocTBB",
                "FMallocAnsi",
                "FMallocStomp",
                "mimalloc",
                "tbbmalloc",
                "MallocBinned2",
                "MallocBinned3",
                "ForceAnsiMalloc",
                "ForceMimalloc",
                "UseBinned3",
            ][..],
        ),
        (
            "Physics",
            &[
                "FChaosScene",
                "PBDRigidsSolver",
                "ChaosSolvers",
                "PhysX",
                "PxScene",
                "Chaos.Solver",
                "p.Chaos.",
                "bEnableChaos",
            ][..],
        ),
        (
            "Networking & Replication",
            &[
                "UIris",
                "ReplicationGraph",
                "UReplicationGraph",
                "UNetDriver",
                "NetServerMaxTickRate",
                "EOSSDK",
                "OnlineSubsystemEOS",
                "PlayFab",
                "SteamSockets",
                "BattlEye",
                "CrashReportClient",
                "ReplicationSystem",
                "bUseIrisReplication",
            ][..],
        ),
        (
            "WorldPartition & Save",
            &[
                "WorldPartition",
                "UWorldPartition",
                "SaveWorld",
                "LoadWorld",
                "CollectGarbage",
                "IncrementalPurgeGarbage",
                "FAsyncLoadingThread2",
                "IoDispatcher",
                "FZenLoader",
                "TheIsland_WP",
            ][..],
        ),
    ];
    for (group, needles) in probes {
        println!("  [{group}]");
        for &n in needles {
            let w_hits = find_all_bytes(&data, &encode_utf16le(n), 500).len();
            let a_hits = find_all_bytes(&data, n.as_bytes(), 500).len();
            if w_hits > 0 || a_hits > 0 {
                println!("    {:28} wide={:3} ascii={:3}", n, w_hits, a_hits);
            }
        }
    }

    // RTTI check (.?AV...)
    let rtti_hits = find_all_bytes(&data, b".?AVUWorld@@", 4);
    let rtti_actor = find_all_bytes(&data, b".?AVAActor@@", 4);
    let rtti_dino = find_all_bytes(&data, b".?AVAPrimalDinoCharacter@@", 4);
    let rtti_chaos = find_all_bytes(&data, b".?AVFChaosScene@@", 4);
    println!("\n=== MSVC RTTI CHECK ===");
    println!("  .?AVUWorld@@:               {} hits", rtti_hits.len());
    println!("  .?AVAActor@@:               {} hits", rtti_actor.len());
    println!("  .?AVAPrimalDinoCharacter@@: {} hits", rtti_dino.len());
    println!("  .?AVFChaosScene@@:          {} hits", rtti_chaos.len());

    // Substring string anchor -> enclosing string RVA -> .text LEA RIP-relative xrefs -> containing function + candidate globals
    println!("\n=== KEY ENGINE GLOBALS & ENTRY POINT XREFS ===");
    let anchor_specs: &[(&str, bool)] = &[
        ("MaxObjectsNotConsideredByGC", true),
        ("MaxObjectsInGame", true),
        ("UObjectArray", true),
        ("FNameEntryAllocator", true),
        ("FNamePool", true),
        ("GWorld", true),
        ("Memory allocator:", true),
        ("FMallocBinned2", true),
        ("FMallocBinned3", false),
        ("MallocBinned2", true),
        ("Mimalloc", true),
        ("UWorld::Tick", true),
        ("World::Tick", true),
        ("TickTaskManager", true),
        ("TickTaskLevel", true),
        ("FChaosScene", false),
        ("Chaos.Solver.SleepEnabled", true),
        ("p.Chaos.Solver.Iterations", true),
        ("SaveWorld", true),
        ("World Save Complete", true),
        ("Full Startup:", true),
        ("CollectGarbage", true),
        ("gc.TimeBetweenPurgingPendingKillObjects", true),
        ("NetServerMaxTickRate", true),
        ("bUseIrisReplication", true),
        ("UReplicationGraph", true),
        ("WorldPartition", true),
        ("AltSaveDirectoryName=", true),
    ];

    let mut targets: HashMap<u32, String> = HashMap::new();
    let mut target_texts: HashMap<u32, String> = HashMap::new();
    for &(label, wide) in anchor_specs {
        let hits = find_string_containing_rvas(&pe, label, wide, 6);
        for (rva, text) in hits {
            targets.insert(rva, format!("{}({})", label, if wide { "W" } else { "A" }));
            target_texts.insert(rva, text);
        }
    }
    let lea_hits = index_rip_leas(&pe, &targets);

    let mut by_label: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    for (str_rva, label) in &targets {
        if let Some(code_rvas) = lea_hits.get(str_rva) {
            for &c in code_rvas {
                by_label.entry(label.clone()).or_default().push((*str_rva, c));
            }
        }
    }
    for (label, pairs) in &by_label {
        println!("  Anchor {label}: {} xrefs", pairs.len());
        for &(str_rva, code_rva) in pairs.iter().take(3) {
            let preview = target_texts.get(&str_rva).map(|s| s.as_str()).unwrap_or("");
            if let Some(rf) = find_containing_fn(&fns, code_rva) {
                let (globs, calls) = scan_fn_globals_and_calls(&pe, &rf);
                let g_str: Vec<String> = globs.iter().take(6).map(|g| format!("0x{g:X}")).collect();
                let c_str: Vec<String> = calls.iter().take(4).map(|c| format!("0x{c:X}")).collect();
                println!(
                    "    str=0x{:X} \"{}\" <- code=0x{:X} in fn [0x{:X}..0x{:X}] ({}B) globals=[{}] calls=[{}]",
                    str_rva,
                    preview,
                    code_rva,
                    rf.begin_rva,
                    rf.end_rva,
                    rf.end_rva - rf.begin_rva,
                    g_str.join(","),
                    c_str.join(",")
                );
            } else {
                println!(
                    "    str=0x{:X} \"{}\" <- code=0x{:X} (no .pdata fn)",
                    str_rva, preview, code_rva
                );
            }
        }
    }

    // Interesting server command-line switches (wide strings containing known ARK/UE5 flags)
    println!("\n=== VERIFIED COMMAND-LINE SWITCHES IN BINARY ===");
    let switch_probes = [
        "AltSaveDirectoryName=",
        "NoBattlEye",
        "NoHangDetection",
        "NoTransferFromFiltering",
        "ClusterId=",
        "ClusterDirOverride=",
        "ServerGameLog",
        "ServerRCONOutputTribeLogs",
        "UseDynamicConfig",
        "ActiveEvent=",
        "ForceRespawnDinos",
        "PreventHibernation",
        "NoDinos",
        "WinLiveMaxPlayers=",
        "MaxPlayers=",
        "ServerAdminPassword=",
        "Port=",
        "QueryPort=",
        "RCONPort=",
        "RCONEnabled=",
        "mods=",
        "automanagedmods",
        "DisableDinoDecayPvE",
        "UseCache",
        "nosteamclient",
        "NoCrashDialog",
        "unattended",
        "log",
        "nullrhi",
        "ansimalloc",
        "mimalloc",
        "binnedmalloc2",
        "binnedmalloc3",
        "tbbmalloc",
        "MallocStomp",
        "EnableIdlePlayerKick",
        "crossplay",
        "ServerPlatform=",
        "NoWildBabies",
    ];
    let mut found_sw = Vec::new();
    let mut missing_sw = Vec::new();
    for sw in switch_probes {
        let hits = find_all_bytes(&data, &encode_utf16le(sw), 2).len();
        if hits > 0 {
            found_sw.push(sw);
        } else {
            missing_sw.push(sw);
        }
    }
    println!("  PRESENT ({}): {}", found_sw.len(), found_sw.join(", "));
    println!("  ABSENT  ({}): {}", missing_sw.len(), missing_sw.join(", "));

    println!("\nRecon completed in {:.2}s", t0.elapsed().as_secs_f64());
    Ok(())
}

//! Cross-platform Windows-to-Linux function lookup and disassembly query.
use crate::filter::DisasmFilter;
use crate::linux_bin_index::ReflectAnnotator;
use crate::linux_index::{ensure_elf, ensure_map, load_or_build_linux, LinuxMap};
use crate::matcher::{disasm_linux_func_filtered, format_const, match_win_to_linux};
use crate::outln;
use crate::win_index::WinIndex;
use std::path::Path;

pub fn cmd_linux(
    widx: &WinIndex,
    query: &str,
    map_override: Option<&Path>,
    elf_override: Option<&Path>,
    disasm_filter: Option<&DisasmFilter>,
    annotator: Option<&ReflectAnnotator>,
    refresh: bool,
) {
    let map_path = ensure_map(map_override, refresh).unwrap_or_else(|e| {
        eprintln!("failed to load Linux map: {e}");
        std::process::exit(1);
    });
    let lmap = LinuxMap::load(&map_path).unwrap_or_else(|e| {
        eprintln!("failed to parse Linux map {}: {e}", map_path.display());
        std::process::exit(1);
    });
    let elf_path = ensure_elf(elf_override, refresh).unwrap_or_else(|e| {
        eprintln!("failed to load Linux ELF: {e}");
        std::process::exit(1);
    });
    let lidx = load_or_build_linux(&elf_path, refresh).unwrap_or_else(|e| {
        eprintln!("failed to index Linux ELF: {e}");
        std::process::exit(1);
    });

    // Reverse lookup when given a Linux hex address (`0x...`)
    if let Some(hex) = query.strip_prefix("0x").or_else(|| query.strip_prefix("0X")) {
        if let Ok(addr) = u64::from_str_radix(hex, 16) {
            if let Some(lfid) = lidx.func_by_addr(addr).or_else(|| lidx.owner_of_addr(addr)) {
                let lf = &lidx.funcs[lfid];
                let mname = lmap
                    .by_addr
                    .get(&lf.addr)
                    .map(|(_, n)| n.as_str())
                    .or_else(|| (!lf.exported.is_empty()).then_some(lf.exported.as_str()))
                    .unwrap_or("<unmapped>");
                outln!(
                    "Linux {:#x} (size {:#x})  {}",
                    lf.addr, lf.size, mname
                );
                let strs: Vec<&str> = lidx
                    .func_strings(lfid)
                    .iter()
                    .take(10)
                    .map(|&lid| lidx.literals[lid as usize].as_str())
                    .collect();
                if !strs.is_empty() {
                    outln!("  strings: {:?}", strs);
                }
                let mapped_callees: Vec<String> = lidx
                    .func_callees(lfid)
                    .iter()
                    .filter_map(|&c| {
                        let a = lidx.funcs[c as usize].addr;
                        lmap.by_addr.get(&a).map(|(_, n)| n.clone())
                    })
                    .take(15)
                    .collect();
                if !mapped_callees.is_empty() {
                    outln!("  mapped callees: {}", mapped_callees.join(", "));
                }
                let mapped_callers: Vec<String> = lidx
                    .func_callers(lfid)
                    .iter()
                    .filter_map(|&p| {
                        let a = lidx.funcs[p as usize].addr;
                        lmap.by_addr.get(&a).map(|(_, n)| n.clone())
                    })
                    .take(15)
                    .collect();
                if !mapped_callers.is_empty() {
                    outln!("  mapped callers: {}", mapped_callers.join(", "));
                }
                if let Some(df) = disasm_filter {
                    match disasm_linux_func_filtered(&elf_path, &lidx, &lmap, lf.addr, df) {
                        Ok(d) => {
                            let d = annotator.map_or(d.clone(), |ann| ann.annotate_disasm(&d, None));
                            outln!("\n{d}");
                        }
                        Err(e) => eprintln!("disasm error: {e}"),
                    }
                }
                return;
            }
        }
    }

    let whits = widx.resolve_funcs(query, 3);
    if whits.is_empty() {
        // Fallback: search ShooterGameServer.map directly by substring
        let ql = query.to_ascii_lowercase();
        let mut map_hits: Vec<(&str, u64, u64)> = Vec::new();
        for (name, addrs) in &lmap.by_name {
            if name.to_ascii_lowercase().contains(&ql) {
                for &(a, sz) in addrs {
                    map_hits.push((name.as_str(), a, sz));
                }
            }
        }
        map_hits.sort_by_key(|x| x.1);
        if map_hits.is_empty() {
            eprintln!("no Windows or Linux map function matches {query:?}");
            std::process::exit(1);
        }
        outln!("Linux map substring matches for {query:?}:");
        for (n, a, sz) in map_hits.iter().take(25) {
            outln!("  {a:x}  size {sz:#x}  {n}");
        }
        return;
    }

    for (hi, &wfid) in whits.iter().take(2).enumerate() {
        if hi > 0 {
            outln!();
        }
        let wf = &widx.funcs[wfid];
        outln!(
            "Win  {:08x} (size {:#x})  {}  [{} strings, {} callees, {} callers, {} consts]",
            wf.rva,
            wf.size,
            wf.pretty,
            widx.func_strings(wfid).len(),
            widx.func_callees(wfid).len(),
            widx.func_callers(wfid).len(),
            widx.func_consts(wfid).len()
        );

        let cands = match_win_to_linux(widx, wfid, &lidx, &lmap, 5);
        if cands.is_empty() {
            outln!("  no Linux candidates found (no shared strings, mapped calls, vtable anchors, or constants)");
            continue;
        }
        for (ci, c) in cands.iter().enumerate() {
            let status = if c.exact_map_hit {
                "[MAP EXACT]".to_string()
            } else if let Some(ref other) = c.in_map_as {
                format!("[in map as: {other}]")
            } else {
                "[UNMAPPED]".to_string()
            };
            outln!(
                "  #{}  Linux {:#x} (size {:#x})  score={:.1}  {status}",
                ci + 1,
                c.addr,
                c.size,
                c.score
            );
            let mut ev: Vec<String> = Vec::new();
            if let Some(ref vt) = c.vtable_note {
                ev.push(format!("vtable: {vt}"));
            }
            if let Some(ref loc) = c.locality_note {
                ev.push(format!("locality: {loc}"));
            }
            if !c.shared_strings.is_empty() {
                let s: Vec<String> = c.shared_strings.iter().take(4).map(|x| format!("{x:?}")).collect();
                ev.push(format!("strings({}): {}", c.shared_strings.len(), s.join(", ")));
            }
            if !c.shared_callees.is_empty() {
                let s: Vec<&str> = c.shared_callees.iter().take(5).map(|x| x.as_str()).collect();
                ev.push(format!("callees({}): {}", c.shared_callees.len(), s.join(", ")));
            }
            if !c.shared_callers.is_empty() {
                let s: Vec<&str> = c.shared_callers.iter().take(4).map(|x| x.as_str()).collect();
                ev.push(format!("callers({}): {}", c.shared_callers.len(), s.join(", ")));
            }
            if !c.shared_consts.is_empty() {
                let s: Vec<String> = c.shared_consts.iter().take(5).map(|&x| format_const(x)).collect();
                ev.push(format!("consts({}): {}", c.shared_consts.len(), s.join(", ")));
            }
            if !ev.is_empty() {
                outln!("      evidence: {}", ev.join(" | "));
            }
        }

        if let Some(df) = disasm_filter {
            if let Some(best) = cands.first() {
                let class_hint = wf.pretty.split("::").next().filter(|_| wf.pretty.contains("::"));
                outln!("\n--- Linux disasm of top match {:#x} ---", best.addr);
                match disasm_linux_func_filtered(&elf_path, &lidx, &lmap, best.addr, df) {
                    Ok(d) => {
                        let d = annotator.map_or(d.clone(), |ann| ann.annotate_disasm(&d, class_hint));
                        outln!("{d}");
                    }
                    Err(e) => eprintln!("disasm error: {e}"),
                }
            }
        }
    }
}


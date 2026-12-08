//! Direct and transitive call-graph traversal (`calls`, `callers`, `cg`).
use super::is_boilerplate;
use crate::win_index::WinIndex;
use std::collections::HashSet;

pub fn cmd_callgraph(
    idx: &WinIndex,
    query: &str,
    want_callers: bool,
    want_callees: bool,
    depth: usize,
    show_all: bool,
) {
    let hits = idx.resolve_funcs(query, 8);
    if hits.is_empty() {
        eprintln!("no function matches {query:?}");
        std::process::exit(1);
    }
    let query_is_bp = is_boilerplate(&idx.funcs[hits[0]].pretty);
    let include_bp = show_all || query_is_bp;

    for (hi, &fid) in hits.iter().take(4).enumerate() {
        if hi > 0 {
            println!();
        }
        let f = &idx.funcs[fid];
        println!("{:08x}  {}  (size {:#x})", f.rva, f.pretty, f.size);

        if want_callers {
            let vts = idx.vtables_for_func(fid as u32);
            if !vts.is_empty() {
                let mut vt_strs: Vec<String> = vts
                    .iter()
                    .take(6)
                    .map(|&(vi, slot)| format!("{}[{}] (+{:#x})", idx.vtables[vi].class_name, slot, slot * 8))
                    .collect();
                if vts.len() > 6 {
                    vt_strs.push(format!("+{} more", vts.len() - 6));
                }
                println!("  vtable: {}", vt_strs.join(", "));
            }
            let direct = idx.func_callers(fid);
            println!("  callers ({}):", direct.len());
            if direct.is_empty() {
                println!("    (none direct)");
            } else {
                let mut visited = HashSet::new();
                visited.insert(fid);
                print_cg_tree(idx, fid, true, depth.max(1), 1, include_bp, &mut visited);
            }
        }

        if want_callees {
            let direct = idx.func_callees(fid);
            println!("  callees ({}):", direct.len());
            if direct.is_empty() {
                println!("    (none direct)");
            } else {
                let mut visited = HashSet::new();
                visited.insert(fid);
                print_cg_tree(idx, fid, false, depth.max(1), 1, include_bp, &mut visited);
            }
        }
    }
    if hits.len() > 4 {
        println!("\n... ({} total functions matched {query:?}; narrow query for exact match)", hits.len());
    }
}

fn print_cg_tree(
    idx: &WinIndex,
    fid: usize,
    is_callers: bool,
    max_depth: usize,
    cur_depth: usize,
    include_bp: bool,
    visited: &mut HashSet<usize>,
) {
    let list = if is_callers {
        idx.func_callers(fid)
    } else {
        idx.func_callees(fid)
    };
    let indent = "  ".repeat(cur_depth + 1);
    let mut hidden_bp = 0usize;
    let mut shown = 0usize;
    let limit = if cur_depth == 1 { 60 } else { 20 };

    for &next_u32 in list {
        let next = next_u32 as usize;
        let nf = &idx.funcs[next];
        if !include_bp && is_boilerplate(&nf.pretty) {
            hidden_bp += 1;
            continue;
        }
        if shown >= limit {
            println!("{indent}... (+{} more)", list.len() - shown - hidden_bp);
            break;
        }
        shown += 1;
        let arrow = if is_callers { "<-" } else { "->" };
        let cycle = visited.contains(&next);
        println!(
            "{indent}{arrow} {:08x}  {}{}",
            nf.rva,
            nf.pretty,
            if cycle { "  [cycle]" } else { "" }
        );
        if !cycle && cur_depth < max_depth {
            visited.insert(next);
            print_cg_tree(idx, next, is_callers, max_depth, cur_depth + 1, include_bp, visited);
            visited.remove(&next);
        }
    }
    if hidden_bp > 0 && cur_depth == 1 {
        println!("{indent}(+ {hidden_bp} runtime/container helpers hidden; pass --all to include)");
    }
}


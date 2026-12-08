//! Config/INI key and property reference query.
use super::{format_rw, func_class};
use crate::types::Types;
use crate::win_index::{WinIndex, RW_WRITE};

pub fn cmd_ini(idx: &WinIndex, types: &Types, query: &str, show_all: bool) {
    let ql = query.to_ascii_lowercase();

    // Part A: Matching string literals and classified xrefs
    let mut runtime_refs: Vec<(String, String, u32, u32, &'static str)> = Vec::new();
    let mut prop_refs: Vec<(String, String, u32)> = Vec::new();
    let mut matched_lits = 0usize;

    for (lid, lit) in idx.literals.iter().enumerate() {
        if !lit.text.to_ascii_lowercase().contains(&ql) {
            continue;
        }
        matched_lits += 1;
        let display_lit = if lit.is_wide {
            format!("L{:?}", lit.text)
        } else {
            format!("{:?}", lit.text)
        };
        let xrefs = idx.lit_xrefs(lid);
        for &(fid_u32, ins_rva) in xrefs {
            let fid = fid_u32 as usize;
            let f = &idx.funcs[fid];
            if f.pretty.starts_with("Z_Construct_")
                || f.pretty.starts_with("StaticRegisterNatives")
                || f.pretty.contains("::exec")
            {
                prop_refs.push((display_lit.clone(), f.pretty.clone(), f.rva));
                continue;
            }
            let tag = classify_ini_func(idx, fid);
            runtime_refs.push((display_lit.clone(), f.pretty.clone(), f.rva, ins_rva - f.rva, tag));
        }
    }

    // Sort runtime refs: GConfig & FParse first, then code, then UI
    runtime_refs.sort_by(|a, b| {
        let rank = |t: &str| match t {
            "GConfig" => 0,
            "FParse" => 1,
            "code" => 2,
            "UI" => 3,
            _ => 4,
        };
        rank(a.4)
            .cmp(&rank(b.4))
            .then(a.1.cmp(&b.1))
            .then(a.3.cmp(&b.3))
    });
    runtime_refs.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1 && a.3 == b.3);

    println!("ini/property lookup for {query:?}: {matched_lits} string literals");

    if !runtime_refs.is_empty() {
        println!("\n[string xrefs in runtime code]");
        let lim = if show_all { 200 } else { 35 };
        for (lit, fname, frva, foff, tag) in runtime_refs.iter().take(lim) {
            println!("  [{tag:7}] {:08x}+{foff:#x}  {fname}  <-  {lit}", frva);
        }
        if runtime_refs.len() > lim {
            println!("  ... (+{} more; pass --all)", runtime_refs.len() - lim);
        }
    }

    if !prop_refs.is_empty() {
        prop_refs.sort();
        prop_refs.dedup();
        println!("\n[UProperty / reflection registration ({})]", prop_refs.len());
        let lim = if show_all { 60 } else { 10 };
        for (lit, fname, frva) in prop_refs.iter().take(lim) {
            println!("  {:08x}  {fname}  ({lit})", frva);
        }
        if prop_refs.len() > lim {
            println!("  ... (+{} more; pass --all)", prop_refs.len() - lim);
        }
    }

    // Part B: Matching PDB struct fields + top C++ readers/writers
    let mut fields = types.search_fields(query);
    // Prioritize key gameplay/config classes first
    let class_priority = |c: &str| -> u8 {
        if c == "AShooterGameMode" || c == "APrimalWorldSettings" || c == "UShooterGameUserSettings" {
            0
        } else if c == "ANPCZoneManager" || c == "AShooterGameState" || c == "UPrimalCharacterStatusComponent" {
            1
        } else if c.starts_with("AShooter") || c.starts_with("APrimal") || c.starts_with("UPrimal") {
            2
        } else {
            3
        }
    };
    fields.sort_by(|a, b| {
        let a_exact = a.1.name.eq_ignore_ascii_case(query);
        let b_exact = b.1.name.eq_ignore_ascii_case(query);
        b_exact
            .cmp(&a_exact)
            .then(class_priority(&a.0).cmp(&class_priority(&b.0)))
            .then(a.0.cmp(&b.0))
            .then(a.1.offset.cmp(&b.1.offset))
    });

    if !fields.is_empty() {
        println!("\n[matching struct fields ({})]", fields.len());
        let lim = if show_all { 25 } else { 8 };
        for (cname, f, bf, sz) in fields.iter().take(lim) {
            let bf_s = bf
                .map(|(p, l)| format!(" bit {p}..{}", p + l - 1))
                .unwrap_or_default();
            println!(
                "  {cname}::{}  +{:#06x}  {}  ({sz} bytes){bf_s}",
                f.name,
                f.offset,
                types.name(f.ty)
            );
            // Show top readers/writers from field index
            let disp = f.offset as u32;
            let span = (*sz as u32).max(1).min(128);
            let refs = idx.field_refs_range(disp, disp + span);
            let derived = types.derived_classes(cname);
            let is_gm = cname.contains("GameMode");
            let template_pat = format!("<{cname}>");
            let mut top: Vec<(u8, u8, usize)> = Vec::new();
            for (fid_u32, flags) in refs {
                let fid = fid_u32 as usize;
                let func = &idx.funcs[fid];
                let tier = if func_class(&func.pretty).is_some_and(|fc| derived.contains(fc)) {
                    0
                } else if func.mangled.contains(cname.as_str())
                    || idx.func_callees(fid).iter().any(|&c| {
                        let cp = &idx.funcs[c as usize].pretty;
                        func_class(cp).is_some_and(|fc| derived.contains(fc))
                            || cp.contains(&template_pat)
                            || (is_gm && cp.contains("GetAuthGameMode"))
                    })
                {
                    1
                } else {
                    2
                };
                if tier <= 1 {
                    top.push((tier, flags, fid));
                }
            }
            top.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then(((b.1 & RW_WRITE) != 0).cmp(&((a.1 & RW_WRITE) != 0)))
                    .then(idx.funcs[a.2].pretty.cmp(&idx.funcs[b.2].pretty))
            });
            for (_, flags, fid) in top.iter().take(6) {
                println!(
                    "      {} {:08x}  {}",
                    format_rw(*flags),
                    idx.funcs[*fid].rva,
                    idx.funcs[*fid].pretty
                );
            }
            if top.len() > 6 {
                println!("      ... (+{} more; run `field {cname}::{}`)", top.len() - 6, f.name);
            }
        }
        if fields.len() > lim {
            println!("  ... (+{} more fields; pass --all)", fields.len() - lim);
        }
    }
}

fn classify_ini_func(idx: &WinIndex, fid: usize) -> &'static str {
    let f = &idx.funcs[fid];
    if f.pretty.starts_with("UUI_") {
        return "UI";
    }
    let mut has_config = false;
    let mut has_parse = false;
    for &c in idx.func_callees(fid) {
        let cp = &idx.funcs[c as usize].pretty;
        if cp.contains("FConfigCacheIni") || cp.contains("LoadConfig") || cp.contains("GConfig") {
            has_config = true;
        }
        if cp.starts_with("FParse::") || cp.starts_with("FCommandLine::") {
            has_parse = true;
        }
    }
    if has_config {
        "GConfig"
    } else if has_parse {
        "FParse"
    } else {
        "code"
    }
}


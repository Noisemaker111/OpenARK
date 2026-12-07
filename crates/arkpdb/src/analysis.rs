//! High-level binary-analysis queries built on top of `WinIndex`, `LinuxIndex`, and `Types`:
//! `field`, `calls`, `callers`, `cg`, `ini`, `summary`, and `linux`.

use crate::index::{
    demangle_full, is_notable_f32, is_notable_f64, is_notable_int_const, pe_read_bytes,
    pe_string_at, WinIndex, RW_ADDR, RW_READ, RW_WRITE,
};
use crate::linux_index::{
    default_map_path, disasm_linux_func, ensure_elf, ensure_map, format_const, load_or_build_linux,
    match_win_to_linux, LinuxMap,
};
use crate::types::{InheritedField, Types};
use iced_x86::{
    Decoder, DecoderOptions, Formatter, Instruction, InstructionInfoFactory, IntelFormatter,
    Mnemonic, OpAccess, OpKind, Register,
};
use object::{Object, ObjectSection, SectionKind};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Extract owning class name from `Namespace::Class::Method` -> `Class`.
pub fn func_class(pretty: &str) -> Option<&str> {
    let pos = pretty.rfind("::")?;
    let prefix = &pretty[..pos];
    // Handle `Outer::Inner::Method` -> `Inner` or `Outer::Inner`
    Some(prefix.rsplit("::").next().unwrap_or(prefix))
}

/// True for ubiquitous C++/UE runtime & container helpers that drown call graphs.
pub fn is_boilerplate(pretty: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "FMemory::",
        "FString::",
        "TArray<",
        "TMap<",
        "TSet<",
        "TSparseArray<",
        "TBitArray<",
        "TSharedPtr<",
        "TSharedRef<",
        "TWeakPtr<",
        "TWeakObjectPtr<",
        "FWeakObjectPtr::",
        "FName::FName",
        "FText::",
        "FArchive::",
        "FOutputDevice::",
        "FMsg::",
        "FDebug::",
        "FGenericPlatformMemory::",
        "FWindowsPlatformMemory::",
        "FPlatformMemory::",
        "FCriticalSection::",
        "FScopeLock::",
        "std::",
        "__security_",
        "_RTC_",
        "__Cxx",
        "_Cxx",
    ];
    if PREFIXES.iter().any(|p| pretty.starts_with(p)) {
        return true;
    }
    matches!(
        pretty,
        "operator new"
            | "operator delete"
            | "operator new[]"
            | "operator delete[]"
            | "memcpy"
            | "memmove"
            | "memset"
            | "memcmp"
            | "wcslen"
            | "strlen"
            | "__GSHandlerCheck"
            | "_purecall"
            | "free"
            | "malloc"
            | "realloc"
    ) || pretty.contains("::~")
        || pretty.starts_with("`scalar deleting destructor'")
        || pretty.starts_with("`vector deleting destructor'")
}

fn format_rw(flags: u8) -> &'static str {
    match (flags & RW_READ != 0, flags & RW_WRITE != 0, flags & RW_ADDR != 0) {
        (true, true, _) => "RW",
        (false, true, _) => "W ",
        (true, false, _) => "R ",
        (false, false, true) => "& ",
        _ => "? ",
    }
}

/// Canonical 64-bit general-purpose register normalization (`eax` -> `rax`, `r14d` -> `r14`).
fn norm_reg(r: Register) -> Register {
    match r {
        Register::AL | Register::AH | Register::AX | Register::EAX | Register::RAX => Register::RAX,
        Register::BL | Register::BH | Register::BX | Register::EBX | Register::RBX => Register::RBX,
        Register::CL | Register::CH | Register::CX | Register::ECX | Register::RCX => Register::RCX,
        Register::DL | Register::DH | Register::DX | Register::EDX | Register::RDX => Register::RDX,
        Register::SIL | Register::SI | Register::ESI | Register::RSI => Register::RSI,
        Register::DIL | Register::DI | Register::EDI | Register::RDI => Register::RDI,
        Register::BPL | Register::BP | Register::EBP | Register::RBP => Register::RBP,
        Register::SPL | Register::SP | Register::ESP | Register::RSP => Register::RSP,
        Register::R8L | Register::R8W | Register::R8D | Register::R8 => Register::R8,
        Register::R9L | Register::R9W | Register::R9D | Register::R9 => Register::R9,
        Register::R10L | Register::R10W | Register::R10D | Register::R10 => Register::R10,
        Register::R11L | Register::R11W | Register::R11D | Register::R11 => Register::R11,
        Register::R12L | Register::R12W | Register::R12D | Register::R12 => Register::R12,
        Register::R13L | Register::R13W | Register::R13D | Register::R13 => Register::R13,
        Register::R14L | Register::R14W | Register::R14D | Register::R14 => Register::R14,
        Register::R15L | Register::R15W | Register::R15D | Register::R15 => Register::R15,
        other => other,
    }
}

fn exact_mem_rw(factory: &mut InstructionInfoFactory, ins: &Instruction) -> u8 {
    if ins.mnemonic() == Mnemonic::Lea {
        return RW_ADDR;
    }
    let info = factory.info(ins);
    let mut flags = 0u8;
    for m in info.used_memory() {
        match m.access() {
            OpAccess::Read | OpAccess::CondRead => flags |= RW_READ,
            OpAccess::Write | OpAccess::CondWrite => flags |= RW_WRITE,
            OpAccess::ReadWrite | OpAccess::ReadCondWrite => flags |= RW_READ | RW_WRITE,
            _ => {}
        }
    }
    if flags == 0 {
        flags = RW_READ;
    }
    flags
}

fn pe_func_slice<'a>(pe: &'a object::read::pe::PeFile64<'a>, base: u64, rva: u32, size: u32) -> Option<&'a [u8]> {
    let sec = pe.sections().find(|s| {
        let a = (s.address() - base) as u32;
        rva >= a && rva < a + s.size() as u32
    })?;
    let d = sec.data().ok()?;
    let off = (rva - (sec.address() - base) as u32) as usize;
    let len = (size as usize).min(d.len().saturating_sub(off));
    Some(&d[off..off + len])
}

// ============================================================================
// 1. FIELD-OFFSET XREF: `pdbscan <pdb> field [exe] <Class::Field | Class+0xOff> [--all]`
// ============================================================================

pub fn cmd_field(
    idx: &WinIndex,
    types: &Types,
    exe_path: &Path,
    spec: &str,
    field_opt: Option<&str>,
    show_all: bool,
) {
    // Parse Class::Field, Class+0xOff, or two-arg Class Field
    let (raw_class, raw_field, explicit_off) = if let Some(f) = field_opt {
        (spec, Some(f), None)
    } else if let Some((c, f)) = spec.rsplit_once("::") {
        (c, Some(f), None)
    } else if let Some((c, off_s)) = spec.split_once('+') {
        let off = parse_hex_or_dec(off_s).unwrap_or_else(|| {
            eprintln!("invalid offset {off_s:?}");
            std::process::exit(2);
        });
        (c, None, Some(off))
    } else {
        eprintln!("expected <Class::Field>, <Class+0xOff>, or <Class> <Field>");
        std::process::exit(2);
    };

    let Some((class_name, class_ti)) = types.find_class(raw_class) else {
        eprintln!("class {raw_class:?} not found in PDB");
        std::process::exit(1);
    };
    let all_fields = types.all_fields(class_ti);

    let (disp, span, header_desc, bitfield_note) = if let Some(off) = explicit_off {
        let matches: Vec<&InheritedField> = all_fields
            .iter()
            .filter(|f| off >= f.offset && off < f.offset + f.size.max(1))
            .collect();
        if let Some(f) = matches.first() {
            let bf = f.bitfield.map(|(p, l)| format!(" bit {p}..{} (mask {:#x})", p + l - 1, ((1u64 << l) - 1) << p));
            (
                off as u32,
                (f.size.max(1) as u32).min(256),
                format!(
                    "{class_name}::{}  +{:#06x}  {}  ({} bytes)  [owner: {}]",
                    f.name, f.offset, f.ty_name, f.size, f.owner
                ),
                bf,
            )
        } else {
            (
                off as u32,
                1,
                format!("{class_name}+{:#06x}  (no exact named field at offset)", off),
                None,
            )
        }
    } else {
        let fname = raw_field.unwrap();
        let fl = fname.to_ascii_lowercase();
        let found = all_fields
            .iter()
            .find(|f| f.name == fname)
            .or_else(|| all_fields.iter().find(|f| f.name.to_ascii_lowercase() == fl))
            .or_else(|| {
                let subs: Vec<&InheritedField> = all_fields
                    .iter()
                    .filter(|f| f.name.to_ascii_lowercase().contains(&fl))
                    .collect();
                if subs.len() == 1 {
                    Some(subs[0])
                } else if subs.len() > 1 {
                    println!("Multiple fields on {class_name} match {fname:?}:");
                    for s in subs.iter().take(20) {
                        println!("  +{:#06x}  {} {}  [{}]", s.offset, s.ty_name, s.name, s.owner);
                    }
                    std::process::exit(0);
                } else {
                    None
                }
            });
        let Some(f) = found else {
            eprintln!("field {fname:?} not found on {class_name} (including base classes)");
            std::process::exit(1);
        };
        let bf = f.bitfield.map(|(p, l)| format!(" bit {p}..{} (mask {:#x})", p + l - 1, ((1u64 << l) - 1) << p));
        (
            f.offset as u32,
            (f.size.max(1) as u32).min(256),
            format!(
                "{class_name}::{}  +{:#06x}  {}  ({} bytes)  [owner: {}]",
                f.name, f.offset, f.ty_name, f.size, f.owner
            ),
            bf,
        )
    };

    println!("{header_desc}{}", bitfield_note.as_deref().unwrap_or(""));

    let raw_hits = idx.field_refs_range(disp, disp + span);
    if raw_hits.is_empty() {
        println!("no functions access +{disp:#x}..+{:#x}", disp + span);
        return;
    }

    let derived = types.derived_classes(&class_name);
    let is_gamemode = class_name.contains("GameMode");

    let mut tier1: Vec<(usize, u8)> = Vec::new();
    let mut tier2: Vec<(usize, u8)> = Vec::new();
    let mut tier3: Vec<(usize, u8)> = Vec::new();

    for (fid_u32, flags) in raw_hits {
        let fid = fid_u32 as usize;
        let f = &idx.funcs[fid];
        if let Some(fc) = func_class(&f.pretty) {
            if derived.contains(fc) {
                tier1.push((fid, flags));
                continue;
            }
        }
        // Tier 2: mentions class in signature, calls/called-by class/derived method, Cast<Class>, or GetAuthGameMode
        let template_pat = format!("<{class_name}>");
        let related = f.mangled.contains(&class_name)
            || idx.func_callees(fid).iter().any(|&c| {
                let cp = &idx.funcs[c as usize].pretty;
                func_class(cp).is_some_and(|fc| derived.contains(fc))
                    || cp.contains(&template_pat)
                    || (is_gamemode && cp.contains("GetAuthGameMode"))
            })
            || idx.func_callers(fid).iter().any(|&p| {
                let pp = &idx.funcs[p as usize].pretty;
                func_class(pp).is_some_and(|fc| derived.contains(fc))
            });
        if related {
            tier2.push((fid, flags));
        } else {
            tier3.push((fid, flags));
        }
    }

    let sort_tier = |v: &mut Vec<(usize, u8)>| {
        v.sort_by(|a, b| {
            let aw = (a.1 & RW_WRITE) != 0;
            let bw = (b.1 & RW_WRITE) != 0;
            bw.cmp(&aw)
                .then(idx.funcs[a.0].pretty.cmp(&idx.funcs[b.0].pretty))
        });
    };
    sort_tier(&mut tier1);
    sort_tier(&mut tier2);
    sort_tier(&mut tier3);

    println!(
        "hits: {} own/derived, {} related, {} other  (offset +{disp:#x}{})",
        tier1.len(),
        tier2.len(),
        tier3.len(),
        if span > 1 { format!("..+{:#x}", disp + span - 1) } else { String::new() }
    );

    let exe_bytes = std::fs::read(exe_path).ok();
    let pe = exe_bytes
        .as_deref()
        .and_then(|b| object::read::pe::PeFile64::parse(b).ok());

    let mut factory = InstructionInfoFactory::new();
    let mut fmt = IntelFormatter::new();
    let mut text = String::new();

    let mut print_group = |label: &str, list: &[(usize, u8)], limit: usize, show_insns: bool| {
        if list.is_empty() {
            return;
        }
        println!("\n[{label}]");
        for &(fid, flags) in list.iter().take(limit) {
            let f = &idx.funcs[fid];
            println!("  {}  {:08x}  {}", format_rw(flags), f.rva, f.pretty);
            if show_insns {
                if let Some(ref pe) = pe {
                    if let Some(code) = pe_func_slice(pe, idx.image_base, f.rva, f.size) {
                        let mut dec = Decoder::with_ip(
                            64,
                            code,
                            idx.image_base + f.rva as u64,
                            DecoderOptions::NONE,
                        );
                        let mut ins = Instruction::default();
                        let mut shown = 0usize;
                        let mut total = 0usize;
                        while dec.can_decode() {
                            dec.decode_out(&mut ins);
                            let base_reg = ins.memory_base();
                            if matches!(
                                base_reg,
                                Register::None
                                    | Register::RSP
                                    | Register::RBP
                                    | Register::RIP
                                    | Register::ESP
                                    | Register::EBP
                                    | Register::EIP
                            ) {
                                continue;
                            }
                            let d = ins.memory_displacement64() as i64;
                            if d >= disp as i64 && d < (disp + span) as i64 {
                                total += 1;
                                if shown < 4 {
                                    let rw = exact_mem_rw(&mut factory, &ins);
                                    text.clear();
                                    fmt.format(&ins, &mut text);
                                    let off_in_fn = ins.ip().wrapping_sub(idx.image_base) as u32 - f.rva;
                                    println!("        {} +{:#05x}  {text}", format_rw(rw), off_in_fn);
                                    shown += 1;
                                }
                            }
                        }
                        if total > shown {
                            println!("        ... (+{} more accesses in this function)", total - shown);
                        }
                    }
                }
            }
        }
        if list.len() > limit {
            println!("  ... (+{} more in [{label}]; pass --all to list)", list.len() - limit);
        }
    };

    let lim1 = if show_all { usize::MAX } else { 30 };
    let lim2 = if show_all { usize::MAX } else { 25 };
    print_group("own/derived class", &tier1, lim1, true);
    print_group("related functions", &tier2, lim2, true);

    let show_tier3 = show_all || (tier1.len() + tier2.len() < 8 && tier3.len() <= 30);
    if show_tier3 {
        let lim3 = if show_all { 200 } else { 20 };
        print_group("other functions at same offset", &tier3, lim3, tier1.len() + tier2.len() < 5);
    } else if !tier3.is_empty() {
        println!(
            "\n(+ {} other unrelated functions touch +{disp:#x}; pass --all to show)",
            tier3.len()
        );
    }
}

// ============================================================================
// 2. CALL GRAPH: `calls`, `callers`, `cg`
// ============================================================================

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

// ============================================================================
// 3. CONFIG / INI / PROPERTY LOOKUP: `pdbscan <pdb> ini [exe] <query>`
// ============================================================================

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

// ============================================================================
// 4. FUNCTION SUMMARY: `pdbscan <pdb> summary [exe] <fn> [--class A,B] [--all]`
// ============================================================================

struct ClassLayout {
    name: String,
    fields: Vec<InheritedField>,
    virtuals: HashMap<u32, String>,
    /// offset -> pointee class name for 1-hop pointer type propagation
    ptr_fields: HashMap<u64, String>,
}

fn load_class_layout(types: &Types, name: &str) -> Option<ClassLayout> {
    let (resolved, ti) = types.find_class(name)?;
    let fields = types.all_fields(ti);
    let virtuals = types.all_virtuals(ti);
    let mut ptr_fields = HashMap::new();
    for f in &fields {
        if let Some(target) = types.pointee_class(f.ty) {
            ptr_fields.insert(f.offset, target);
        }
    }
    Some(ClassLayout {
        name: resolved,
        fields,
        virtuals,
        ptr_fields,
    })
}

fn field_label(layout: &ClassLayout, disp: u64) -> Option<String> {
    // Prefer exact offset match; else enclosing array/struct field
    let matches: Vec<&InheritedField> = layout
        .fields
        .iter()
        .filter(|f| f.offset == disp)
        .collect();
    if !matches.is_empty() {
        if matches.len() == 1 {
            let f = matches[0];
            return Some(format!("{} ({})", f.name, f.ty_name));
        }
        // Multiple bitfields sharing the same byte/word offset
        let names: Vec<String> = matches
            .iter()
            .take(4)
            .map(|f| {
                if let Some((p, _)) = f.bitfield {
                    format!("{}:b{p}", f.name)
                } else {
                    f.name.clone()
                }
            })
            .collect();
        let more = if matches.len() > 4 { format!("+{}", matches.len() - 4) } else { String::new() };
        return Some(format!("[{}{more}]", names.join("|")));
    }
    // Enclosing array / embedded struct field
    if let Some(f) = layout
        .fields
        .iter()
        .find(|f| disp > f.offset && disp < f.offset + f.size)
    {
        return Some(format!("{}+{:#x} ({})", f.name, disp - f.offset, f.ty_name));
    }
    None
}

/// Infer pointer parameter classes from a demangled MSVC signature.
fn parse_sig_param_classes(full_sig: &str, is_member: bool) -> Vec<(Register, String)> {
    let Some(l) = full_sig.find('(') else { return vec![] };
    let Some(r) = full_sig.rfind(')') else { return vec![] };
    let inside = full_sig[l + 1..r].trim();
    if inside.is_empty() || inside == "void" {
        return vec![];
    }
    let regs: &[Register] = if is_member {
        &[Register::RDX, Register::R8, Register::R9]
    } else {
        &[Register::RCX, Register::RDX, Register::R8, Register::R9]
    };
    let mut out = Vec::new();
    // Split top-level commas (respecting <...>)
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut params = Vec::new();
    for (i, ch) in inside.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                params.push(inside[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    params.push(inside[start..].trim());

    for (pi, p) in params.iter().enumerate() {
        let Some(&reg) = regs.get(pi) else { break };
        if p.contains('*') || p.contains('&') {
            // Look for `class Foo *` or `struct Bar &`
            for kw in ["class ", "struct "] {
                if let Some(pos) = p.find(kw) {
                    let rest = &p[pos + kw.len()..];
                    let cname: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
                        .collect();
                    if !cname.is_empty() && !cname.starts_with("TArray") && !cname.starts_with("TMap") {
                        out.push((reg, cname));
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Infer return class from `Cast<T>`, `CastChecked<T>`, and well-known UE4/ARK getters.
fn infer_callee_return_class(pretty: &str) -> Option<String> {
    for prefix in ["Cast<", "CastChecked<", "ExactCast<", "DynamicCast<"] {
        if let Some(rest) = pretty.strip_prefix(prefix) {
            if let Some(end) = rest.find(|c| c == '>' || c == ',') {
                let t = rest[..end].trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    if pretty.ends_with("::GetAuthGameMode") || pretty.contains("GetAuthGameMode<") {
        return Some("AShooterGameMode".to_string());
    }
    if pretty.ends_with("::GetWorld") {
        return Some("UWorld".to_string());
    }
    if pretty.ends_with("::GetGameState") {
        return Some("AShooterGameState".to_string());
    }
    if pretty.ends_with("::GetGameInstance") {
        return Some("UShooterGameInstance".to_string());
    }
    if pretty.ends_with("::GetCharacterStatusComponent")
        || pretty.ends_with("::GetMyCharacterStatusComponent")
        || pretty.ends_with("::GetDefaultCharacterStatusComponent")
    {
        return Some("UPrimalCharacterStatusComponent".to_string());
    }
    if pretty.ends_with("::GetWorldSettings") {
        return Some("APrimalWorldSettings".to_string());
    }
    if pretty.ends_with("::GetFirstPlayerController") || pretty.ends_with("::GetPlayerController") {
        return Some("AShooterPlayerController".to_string());
    }
    if pretty.ends_with("::GetOwner") {
        return Some("AActor".to_string());
    }
    None
}

fn get_layout<'a>(
    cache: &'a mut HashMap<String, Option<ClassLayout>>,
    types: &Types,
    name: &str,
) -> Option<&'a ClassLayout> {
    if !cache.contains_key(name) {
        cache.insert(name.to_string(), load_class_layout(types, name));
    }
    cache.get(name).and_then(|o| o.as_ref())
}

pub fn cmd_summary(
    idx: &WinIndex,
    types: &Types,
    exe_path: &Path,
    query: &str,
    extra_classes: &[String],
    show_all: bool,
) {
    let hits = idx.resolve_funcs(query, 3);
    if hits.is_empty() {
        eprintln!("no function matches {query:?}");
        std::process::exit(1);
    }

    let exe_bytes = std::fs::read(exe_path).expect("read exe");
    let pe = object::read::pe::PeFile64::parse(&*exe_bytes).expect("parse PE");
    let data_secs: Vec<(u32, &[u8])> = pe
        .sections()
        .filter(|s| s.kind() != SectionKind::Text)
        .filter_map(|s| Some(((s.address() - idx.image_base) as u32, s.data().ok()?)))
        .collect();

    // Load cached Linux map if inspecting ShooterGameServer and map exists
    let linux_map = if exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("ShooterGameServer.exe"))
    {
        LinuxMap::load(&default_map_path()).ok()
    } else {
        None
    };

    let mut layout_cache: HashMap<String, Option<ClassLayout>> = HashMap::new();

    for (hi, &fid) in hits.iter().take(2).enumerate() {
        if hi > 0 {
            println!("\n{}", "=".repeat(72));
        }
        let f = &idx.funcs[fid];
        let full_sig = demangle_full(&f.mangled);
        let is_static = full_sig.contains("static ");
        let this_class = if !is_static {
            func_class(&f.pretty).map(|s| s.to_string())
        } else {
            None
        };

        let Some(code) = pe_func_slice(&pe, idx.image_base, f.rva, f.size) else {
            eprintln!("could not slice bytes for {:08x}", f.rva);
            continue;
        };

        // Decode all instructions once
        let mut insns: Vec<Instruction> = Vec::new();
        {
            let mut dec = Decoder::with_ip(64, code, idx.image_base + f.rva as u64, DecoderOptions::NONE);
            let mut ins = Instruction::default();
            while dec.can_decode() {
                dec.decode_out(&mut ins);
                insns.push(ins);
            }
        }

        // Pre-load layouts for this_class + signature params + extra_classes
        if let Some(ref tc) = this_class {
            let _ = get_layout(&mut layout_cache, types, tc);
        }
        let param_classes = parse_sig_param_classes(&full_sig, this_class.is_some());
        for (_, pc) in &param_classes {
            let _ = get_layout(&mut layout_cache, types, pc);
        }
        for ec in extra_classes {
            let _ = get_layout(&mut layout_cache, types, ec);
        }

        // Initial register type environment + RSP/RBP frame tracking (essential for /Od ARK functions
        // that spill RCX into [rsp+8] before `sub rsp, N` and reload it from [rsp+N+8]).
        let mut reg_ty: HashMap<Register, String> = HashMap::new();
        let mut spill_ty: HashMap<i64, String> = HashMap::new();
        let mut rsp_delta: i64 = 0;
        let mut rbp_delta: Option<i64> = None;
        let mut prologue_eax_imm: Option<i64> = None;
        if let Some(ref tc) = this_class {
            if get_layout(&mut layout_cache, types, tc).is_some() {
                reg_ty.insert(Register::RCX, tc.clone());
            }
        }
        for (reg, pc) in &param_classes {
            if get_layout(&mut layout_cache, types, pc).is_some() {
                reg_ty.insert(*reg, pc.clone());
            }
        }

        let mut factory = InstructionInfoFactory::new();

        // Collected summary facts
        let mut strings_seen: Vec<(u32, String)> = Vec::new();
        let mut strings_dedup: HashSet<String> = HashSet::new();
        let mut consts_seen: Vec<(u32, String)> = Vec::new();
        let mut consts_dedup: HashSet<String> = HashSet::new();

        // (class_name, disp) -> (rw_flags, field_label, offsets)
        let mut field_accesses: BTreeMap<(String, u32), (u8, String, Vec<u32>)> = BTreeMap::new();
        let mut untyped_accesses: BTreeMap<u32, (u8, Vec<u32>)> = BTreeMap::new();

        // Ordered calls: (first_off, name, count, is_bp)
        let mut call_order: Vec<String> = Vec::new();
        let mut call_meta: HashMap<String, (u32, usize, bool)> = HashMap::new();

        // Branches & loops
        let mut branch_count = 0usize;
        let mut loops: Vec<(u32, u32)> = Vec::new(); // (header_off, backedge_off)
        let mut guards: Vec<String> = Vec::new();

        let mut last_field_read: Option<String> = None;
        let mut last_call_name: Option<String> = None;

        for ins in &insns {
            let ins_rva = ins.ip().wrapping_sub(idx.image_base) as u32;
            let foff = ins_rva - f.rva;
            let m = ins.mnemonic();

            // --- Track branches & loops ---
            if ins.is_jcc_short_or_near() {
                branch_count += 1;
                let target_rva = ins.near_branch_target().wrapping_sub(idx.image_base) as u32;
                if target_rva >= f.rva && target_rva < f.rva + f.size {
                    let toff = target_rva - f.rva;
                    if toff < foff {
                        loops.push((toff, foff));
                    } else if guards.len() < 18 {
                        if let Some(ref fld) = last_field_read {
                            guards.push(format!("+{foff:#05x}  {m:?} -> +{toff:#x}  (after {fld})"));
                            last_field_read = None;
                        } else if let Some(ref cn) = last_call_name {
                            guards.push(format!("+{foff:#05x}  {m:?} -> +{toff:#x}  (after call {cn})"));
                            last_call_name = None;
                        }
                    }
                }
            }

            // --- Track RIP-rel strings & float/double constants ---
            if ins.is_ip_rel_memory_operand() {
                let target = ins.ip_rel_memory_address();
                if target >= idx.image_base {
                    let trva = (target - idx.image_base) as u32;
                    if let Some((s, is_wide)) = pe_string_at(&data_secs, trva) {
                        let disp_s = if is_wide { format!("L{s:?}") } else { format!("{s:?}") };
                        if strings_dedup.insert(disp_s.clone()) {
                            strings_seen.push((foff, disp_s));
                        }
                    } else if matches!(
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
                    ) {
                        if let Some(b) = pe_read_bytes(&data_secs, trva, 4) {
                            let v = f32::from_bits(u32::from_le_bytes(b.try_into().unwrap()));
                            if is_notable_f32(v) {
                                let s = format!("{v:?}f");
                                if consts_dedup.insert(s.clone()) {
                                    consts_seen.push((foff, s));
                                }
                            }
                        }
                    } else if matches!(
                        m,
                        Mnemonic::Movsd
                            | Mnemonic::Addsd
                            | Mnemonic::Subsd
                            | Mnemonic::Mulsd
                            | Mnemonic::Divsd
                            | Mnemonic::Comisd
                            | Mnemonic::Ucomisd
                            | Mnemonic::Vmovsd
                    ) {
                        if let Some(b) = pe_read_bytes(&data_secs, trva, 8) {
                            let v = f64::from_bits(u64::from_le_bytes(b.try_into().unwrap()));
                            if is_notable_f64(v) {
                                let s = format!("{v:?}");
                                if consts_dedup.insert(s.clone()) {
                                    consts_seen.push((foff, s));
                                }
                            }
                        }
                    }
                }
            }

            // Notable int immediates
            if consts_seen.len() < 32 {
                for oi in 0..ins.op_count() {
                    if matches!(
                        ins.op_kind(oi),
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64
                    ) {
                        let v = ins.immediate(oi);
                        if is_notable_int_const(v) {
                            let s = if v > 0xffff {
                                format!("{v:#x}")
                            } else {
                                format!("{v} ({v:#x})")
                            };
                            if consts_dedup.insert(s.clone()) {
                                consts_seen.push((foff, s));
                            }
                        }
                    }
                }
            }

            // --- Direct calls & tail jumps ---
            if ins.is_call_near() || ins.is_jmp_near() {
                let target = ins.near_branch_target();
                if target >= idx.image_base {
                    let trva = (target - idx.image_base) as u32;
                    if let Some(tfid) = idx.func_by_rva(trva) {
                        if tfid != fid {
                            let cname = idx.funcs[tfid].pretty.clone();
                            let bp = is_boilerplate(&cname);
                            if let Some(entry) = call_meta.get_mut(&cname) {
                                entry.1 += 1;
                            } else {
                                call_order.push(cname.clone());
                                call_meta.insert(cname.clone(), (foff, 1, bp));
                            }
                            if !bp {
                                last_call_name = Some(cname.clone());
                                last_field_read = None;
                            }
                            // Volatile registers clobbered; set RAX if known getter
                            for vr in [
                                Register::RAX,
                                Register::RCX,
                                Register::RDX,
                                Register::R8,
                                Register::R9,
                                Register::R10,
                                Register::R11,
                            ] {
                                reg_ty.remove(&vr);
                            }
                            if let Some(ret_c) = infer_callee_return_class(&cname) {
                                if get_layout(&mut layout_cache, types, &ret_c).is_some() {
                                    reg_ty.insert(Register::RAX, ret_c);
                                }
                            }
                            continue;
                        }
                    }
                }
            }

            // --- Indirect virtual calls `call [reg + disp]` ---
            if m == Mnemonic::Call && ins.op0_kind() == OpKind::Memory {
                let breg = norm_reg(ins.memory_base());
                let disp = ins.memory_displacement64();
                let mut vname: Option<String> = None;
                // Pattern: vtable pointer in `breg` was loaded from `[obj+0]`; if `breg` carries the object's class, look up slot!
                if let Some(cname) = reg_ty.get(&breg).cloned() {
                    if disp % 8 == 0 {
                        if let Some(lay) = get_layout(&mut layout_cache, types, &cname) {
                            if let Some(vm) = lay.virtuals.get(&((disp / 8) as u32)) {
                                vname = Some(format!("vcall {vm} [+{disp:#x}]"));
                            }
                        }
                    }
                }
                let label = vname.unwrap_or_else(|| format!("vcall [+{disp:#x}]"));
                if let Some(entry) = call_meta.get_mut(&label) {
                    entry.1 += 1;
                } else {
                    call_order.push(label.clone());
                    call_meta.insert(label.clone(), (foff, 1, false));
                }
                last_call_name = Some(label);
                for vr in [
                    Register::RAX,
                    Register::RCX,
                    Register::RDX,
                    Register::R8,
                    Register::R9,
                    Register::R10,
                    Register::R11,
                ] {
                    reg_ty.remove(&vr);
                }
                continue;
            }

            // --- Track RSP/RBP prologue adjustments so stack spills match across `sub rsp, N` ---
            if foff < 0x50 {
                if m == Mnemonic::Push {
                    rsp_delta -= 8;
                    continue;
                }
                if m == Mnemonic::Mov
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RAX
                    && matches!(
                        ins.op1_kind(),
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64
                    )
                {
                    prologue_eax_imm = Some(ins.immediate(1) as i64);
                }
                if m == Mnemonic::Sub
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RSP
                {
                    if matches!(
                        ins.op1_kind(),
                        OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate32
                    ) {
                        rsp_delta -= ins.immediate(1) as i64;
                        continue;
                    } else if ins.op1_kind() == OpKind::Register
                        && norm_reg(ins.op1_register()) == Register::RAX
                    {
                        if let Some(imm) = prologue_eax_imm.take() {
                            rsp_delta -= imm;
                            continue;
                        }
                    }
                }
                if m == Mnemonic::Lea
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RBP
                    && norm_reg(ins.memory_base()) == Register::RSP
                {
                    rbp_delta = Some(rsp_delta + ins.memory_displacement64() as i64);
                    continue;
                }
                if m == Mnemonic::Mov
                    && ins.op_count() == 2
                    && ins.op0_kind() == OpKind::Register
                    && norm_reg(ins.op0_register()) == Register::RBP
                    && ins.op1_kind() == OpKind::Register
                    && norm_reg(ins.op1_register()) == Register::RSP
                {
                    rbp_delta = Some(rsp_delta);
                    continue;
                }
            }

            // --- Field accesses + register type propagation ---
            let base_reg = norm_reg(ins.memory_base());
            let disp_i = ins.memory_displacement64() as i64;

            // Stack spill / reload tracking using canonical entry-relative RSP slots
            if matches!(base_reg, Register::RSP | Register::RBP) {
                let slot = if base_reg == Register::RSP {
                    Some(rsp_delta + disp_i)
                } else {
                    rbp_delta.map(|d| d + disp_i)
                };
                if let Some(slot) = slot {
                    if m == Mnemonic::Mov && ins.op_count() == 2 {
                        if ins.op0_kind() == OpKind::Memory && ins.op1_kind() == OpKind::Register {
                            let src = norm_reg(ins.op1_register());
                            if let Some(t) = reg_ty.get(&src).cloned() {
                                spill_ty.insert(slot, t);
                            } else {
                                spill_ty.remove(&slot);
                            }
                        } else if ins.op0_kind() == OpKind::Register && ins.op1_kind() == OpKind::Memory {
                            let dst = norm_reg(ins.op0_register());
                            if let Some(t) = spill_ty.get(&slot).cloned() {
                                reg_ty.insert(dst, t);
                            } else {
                                reg_ty.remove(&dst);
                            }
                        }
                    }
                }
                continue;
            }

            // Record struct field access when base is a GPR and disp > 0
            if !matches!(base_reg, Register::None | Register::RIP | Register::EIP)
                && disp_i > 0
                && disp_i < 0x100_000
            {
                let disp = disp_i as u32;
                let rw = exact_mem_rw(&mut factory, ins);
                let mut resolved_owner: Option<(String, String)> = None;

                if let Some(cname) = reg_ty.get(&base_reg).cloned() {
                    if let Some(lay) = get_layout(&mut layout_cache, types, &cname) {
                        if let Some(lbl) = field_label(lay, disp as u64) {
                            resolved_owner = Some((lay.name.clone(), lbl));
                        }
                    }
                }
                // Fallback: try user-provided `--class` hints if reg wasn't tracked
                if resolved_owner.is_none() && !extra_classes.is_empty() {
                    for ec in extra_classes {
                        if let Some(lay) = get_layout(&mut layout_cache, types, ec) {
                            if let Some(lbl) = field_label(lay, disp as u64) {
                                resolved_owner = Some((format!("?{}", lay.name), lbl));
                                break;
                            }
                        }
                    }
                }

                if let Some((owner, lbl)) = resolved_owner {
                    let entry = field_accesses
                        .entry((owner.clone(), disp))
                        .or_insert_with(|| (0, lbl.clone(), Vec::new()));
                    entry.0 |= rw;
                    if entry.2.len() < 5 {
                        entry.2.push(foff);
                    }
                    if (rw & RW_READ) != 0 {
                        last_field_read = Some(format!("{owner}::{lbl}"));
                    }
                } else if disp >= 0x20 {
                    let entry = untyped_accesses
                        .entry(disp)
                        .or_insert_with(|| (0, Vec::new()));
                    entry.0 |= rw;
                    if entry.1.len() < 4 {
                        entry.1.push(foff);
                    }
                }
            }

            // Propagate register types on `mov` / `lea`
            if ins.op_count() >= 2 && ins.op0_kind() == OpKind::Register {
                let dst = norm_reg(ins.op0_register());
                if m == Mnemonic::Mov {
                    if ins.op1_kind() == OpKind::Register {
                        let src = norm_reg(ins.op1_register());
                        if let Some(t) = reg_ty.get(&src).cloned() {
                            reg_ty.insert(dst, t);
                        } else {
                            reg_ty.remove(&dst);
                        }
                    } else if ins.op1_kind() == OpKind::Memory && !matches!(base_reg, Register::None | Register::RIP) {
                        if disp_i == 0 {
                            // `mov rax, [rcx]` -> loading vtable pointer; keep class on `dst` so `call [rax+slot*8]` resolves!
                            if let Some(t) = reg_ty.get(&base_reg).cloned() {
                                reg_ty.insert(dst, t);
                            } else {
                                reg_ty.remove(&dst);
                            }
                        } else if disp_i > 0 {
                            // 1-hop pointer field dereference: `mov rax, [rbx+0x3d0]`
                            let next_ty = reg_ty.get(&base_reg).cloned().and_then(|cname| {
                                get_layout(&mut layout_cache, types, &cname)
                                    .and_then(|lay| lay.ptr_fields.get(&(disp_i as u64)).cloned())
                            });
                            if let Some(nt) = next_ty {
                                if get_layout(&mut layout_cache, types, &nt).is_some() {
                                    reg_ty.insert(dst, nt);
                                } else {
                                    reg_ty.remove(&dst);
                                }
                            } else {
                                reg_ty.remove(&dst);
                            }
                        } else {
                            reg_ty.remove(&dst);
                        }
                    } else {
                        reg_ty.remove(&dst);
                    }
                } else if matches!(
                    m,
                    Mnemonic::Xor | Mnemonic::Lea | Mnemonic::Pop | Mnemonic::Movzx | Mnemonic::Movsx
                ) {
                    reg_ty.remove(&dst);
                }
            }
        }

        // ---- Print concise summary ----
        println!("{:08x}  {full_sig}", f.rva);
        println!(
            "  size: {:#x} ({} insns, {} branches, {} loops)",
            f.size,
            insns.len(),
            branch_count,
            loops.len()
        );
        if let Some(ref lmap) = linux_map {
            if let Some(lhits) = lmap.by_name.get(&f.pretty) {
                let s: Vec<String> = lhits
                    .iter()
                    .map(|(a, sz)| format!("{a:#x} (size {sz:#x})"))
                    .collect();
                println!("  linux map: {}", s.join(", "));
            }
        }

        // Callers & vtable
        let callers = idx.func_callers(fid);
        let vts = idx.vtables_for_func(fid as u32);
        if !vts.is_empty() {
            let s: Vec<String> = vts
                .iter()
                .take(4)
                .map(|&(vi, slot)| format!("{}[{slot}]", idx.vtables[vi].class_name))
                .collect();
            println!("  vtable: {}", s.join(", "));
        }
        if !callers.is_empty() {
            let names: Vec<&str> = callers
                .iter()
                .take(6)
                .map(|&c| idx.funcs[c as usize].pretty.as_str())
                .collect();
            let more = if callers.len() > 6 {
                format!(" (+{} more)", callers.len() - 6)
            } else {
                String::new()
            };
            println!("  callers ({}): {}{more}", callers.len(), names.join(", "));
        }

        // Strings
        if !strings_seen.is_empty() {
            println!("\n  strings ({}):", strings_seen.len());
            for (off, s) in strings_seen.iter().take(if show_all { 100 } else { 16 }) {
                println!("    +{off:#05x}  {s}");
            }
            if !show_all && strings_seen.len() > 16 {
                println!("    ... (+{} more)", strings_seen.len() - 16);
            }
        }

        // Constants
        if !consts_seen.is_empty() {
            println!("\n  constants ({}):", consts_seen.len());
            let items: Vec<String> = consts_seen
                .iter()
                .take(if show_all { 60 } else { 18 })
                .map(|(off, s)| format!("{s} @+{off:#x}"))
                .collect();
            println!("    {}", items.join(", "));
        }

        // Field accesses by name
        if !field_accesses.is_empty() {
            println!("\n  fields ({}):", field_accesses.len());
            for ((owner, disp), (rw, lbl, offs)) in &field_accesses {
                let off_s: Vec<String> = offs.iter().map(|o| format!("+{o:#x}")).collect();
                println!(
                    "    {}  {owner}  +{disp:#06x}  {lbl}  @ {}",
                    format_rw(*rw),
                    off_s.join(",")
                );
            }
        }
        if !untyped_accesses.is_empty() && (field_accesses.len() < 6 || show_all) {
            let lim = if show_all { 40 } else { 12 };
            let items: Vec<String> = untyped_accesses
                .iter()
                .take(lim)
                .map(|(d, (rw, _))| format!("{}+{d:#x}", format_rw(*rw).trim()))
                .collect();
            println!(
                "\n  untyped offsets ({}, pass --class <Type> to name): {}",
                untyped_accesses.len(),
                items.join(", ")
            );
        }

        // Calls
        let visible_calls: Vec<(&String, u32, usize)> = call_order
            .iter()
            .filter_map(|c| {
                let &(off, cnt, bp) = call_meta.get(c)?;
                if show_all || !bp {
                    Some((c, off, cnt))
                } else {
                    None
                }
            })
            .collect();
        let hidden_bp = call_order.len() - visible_calls.len();
        if !visible_calls.is_empty() || hidden_bp > 0 {
            println!("\n  calls ({} shown, {hidden_bp} boilerplate hidden):", visible_calls.len());
            let lim = if show_all { 200 } else { 35 };
            for (cname, off, cnt) in visible_calls.iter().take(lim) {
                let mult = if *cnt > 1 { format!("  x{cnt}") } else { String::new() };
                println!("    +{off:#05x}  {cname}{mult}");
            }
            if visible_calls.len() > lim {
                println!("    ... (+{} more; pass --all)", visible_calls.len() - lim);
            }
        }

        // Loops & branch guards
        if !loops.is_empty() || !guards.is_empty() {
            println!("\n  control flow:");
            for (hdr, back) in loops.iter().take(8) {
                println!("    loop  +{hdr:#05x}..+{back:#05x}");
            }
            for g in guards.iter().take(if show_all { 30 } else { 10 }) {
                println!("    {g}");
            }
        }
    }
}

// ============================================================================
// 5. LINUX STRIPPED SERVER MATCHER: `pdbscan <pdb> linux [exe] <fn|0xaddr> ...`
// ============================================================================

pub fn cmd_linux(
    widx: &WinIndex,
    query: &str,
    map_override: Option<&Path>,
    elf_override: Option<&Path>,
    disasm_lines: Option<usize>,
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
                println!(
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
                    println!("  strings: {:?}", strs);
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
                    println!("  mapped callees: {}", mapped_callees.join(", "));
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
                    println!("  mapped callers: {}", mapped_callers.join(", "));
                }
                if let Some(n) = disasm_lines {
                    match disasm_linux_func(&elf_path, &lidx, &lmap, lf.addr, n) {
                        Ok(d) => println!("\n{d}"),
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
        println!("Linux map substring matches for {query:?}:");
        for (n, a, sz) in map_hits.iter().take(25) {
            println!("  {a:x}  size {sz:#x}  {n}");
        }
        return;
    }

    for (hi, &wfid) in whits.iter().take(2).enumerate() {
        if hi > 0 {
            println!();
        }
        let wf = &widx.funcs[wfid];
        println!(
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
            println!("  no Linux candidates found (no shared strings, mapped calls, vtable anchors, or constants)");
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
            println!(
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
                println!("      evidence: {}", ev.join(" | "));
            }
        }

        if let Some(n) = disasm_lines {
            if let Some(best) = cands.first() {
                println!("\n--- Linux disasm of top match {:#x} ---", best.addr);
                match disasm_linux_func(&elf_path, &lidx, &lmap, best.addr, n) {
                    Ok(d) => println!("{d}"),
                    Err(e) => eprintln!("disasm error: {e}"),
                }
            }
        }
    }
}

fn parse_hex_or_dec(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else if let Some(h) = s.strip_suffix('h').or_else(|| s.strip_suffix('H')) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infer_return_and_param_classes() {
        assert_eq!(
            infer_callee_return_class("Cast<AShooterGameMode>").as_deref(),
            Some("AShooterGameMode")
        );
        assert_eq!(
            infer_callee_return_class("CastChecked<APhysicsVolume>").as_deref(),
            Some("APhysicsVolume")
        );
        assert_eq!(
            infer_callee_return_class("UWorld::GetAuthGameMode").as_deref(),
            Some("AShooterGameMode")
        );
        let params = parse_sig_param_classes(
            "public: void __cdecl UUI_ListSessions::DoFindSessions(class AShooterGameSession *, enum EListSessionStatus::Type)",
            true,
        );
        assert_eq!(params, vec![(Register::RDX, "AShooterGameSession".to_string())]);
    }
}

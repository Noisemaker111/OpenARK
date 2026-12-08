//! PDB class/field offset xref query across indexed Win64 functions.
use super::{exact_mem_rw, format_rw, func_class, parse_hex_or_dec, pe_func_slice};
use crate::types::{InheritedField, Types};
use crate::win_index::{WinIndex, RW_WRITE};
use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, InstructionInfoFactory, IntelFormatter, Register};
use std::path::Path;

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


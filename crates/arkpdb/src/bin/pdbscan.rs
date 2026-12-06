//! Reads ShooterGame.pdb and answers "what is linked into the exe, and where".
//! Run with no arguments for the list of commands.
use arkpdb::types;
use pdb::{FallibleIterator, PDB};
use std::collections::BTreeMap;
use std::fs::File;

const USAGE: &str = "pdbscan <pdb> <command>
  modules                          object files grouped by engine module
  find <text>                      public symbols (RVA + name) containing the text
  class <Name>                     a class's fields with offsets and sizes
  enum <Name>                      an enum's values
  vtable <exe> <vtable symbol>     each slot of a vtable and the method in it
  disasm <exe> <symbol text> [n]   disassembly of up to n matching functions, calls and strings named
  xref <exe> <text>                every function that uses a string containing the text
  gen                              (build use) generated bindings";

/// The text of a string literal at this RVA, UTF-16 or ANSI, if it looks like one.
fn string_at(pe: &object::read::pe::PeFile64, base: u64, rva: u32) -> Option<String> {
    use object::{Object, ObjectSection};
    let sec = pe.sections().find(|s| {
        let a = (s.address() - base) as u32;
        rva >= a && rva < a + s.size() as u32
    })?;
    let d = sec.data().ok()?;
    // Past the section's file data (zero-filled at load) there is no literal.
    let b = d.get((rva - (sec.address() - base) as u32) as usize..)?;
    let printable = |c: u32| (0x20..0x7f).contains(&c) || c == 9 || c == 10;
    let wide: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).take(200).collect();
    if wide.len() >= 3 && wide.iter().all(|&c| printable(c as u32)) {
        return Some(format!("L\"{}\"", String::from_utf16_lossy(&wide)));
    }
    let narrow: Vec<u8> = b.iter().copied().take_while(|&c| c != 0).take(200).collect();
    (narrow.len() >= 3 && narrow.iter().all(|&c| printable(c as u32))).then(|| format!("\"{}\"", String::from_utf8_lossy(&narrow)))
}

fn main() -> pdb::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let need = |n: usize| {
        if args.len() <= n {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let mut pdb = PDB::open(File::open(&args[1])?)?;
    match args[2].as_str() {
        "modules" => {
            let dbi = pdb.debug_information()?;
            let mut by_dir: BTreeMap<String, usize> = BTreeMap::new();
            let mut it = dbi.modules()?;
            while let Some(m) = it.next()? {
                let name = m.object_file_name().to_string().replace('\\', "/");
                // UE object paths look like .../Intermediate/Build/Win64/ShooterGame/Shipping/<Module>/...
                let key = name
                    .split("/Shipping/")
                    .nth(1)
                    .and_then(|r| r.split('/').next())
                    .unwrap_or_else(|| name.rsplit('/').next().unwrap_or(&name))
                    .to_string();
                *by_dir.entry(key).or_default() += 1;
            }
            for (k, v) in by_dir {
                println!("{v:6} {k}");
            }
        }
        "find" => {
            need(3);
            let needle = &args[3];
            let map = pdb.address_map()?;
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    let n = p.name.to_string();
                    if n.contains(needle.as_str()) {
                        let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                        println!("{rva:08x} {n}");
                    }
                }
            }
        }
        // `pdbscan <pdb> vtable <exe> <vtable-symbol>`: each slot of a vtable with the
        // method it points at, so the Rust side can be generated from the real layout.
        "vtable" => {
            need(4);
            let exe = std::fs::read(&args[3]).expect("read exe");
            let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse pe");
            use object::{Object, ObjectSection};
            let base = pe.relative_address_base();
            let map = pdb.address_map()?;
            let mut names: std::collections::HashMap<u32, String> = Default::default();
            let mut vt_rva = None;
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                    let n = p.name.to_string().to_string();
                    if n == args[4] {
                        vt_rva = Some(rva);
                    }
                    if p.function {
                        names.entry(rva).or_insert(n);
                    }
                }
            }
            let vt = vt_rva.expect("vtable symbol not found") as u64;
            let read_u64 = |rva: u64| -> Option<u64> {
                for sec in pe.sections() {
                    let (a, sz) = (sec.address() - base, sec.size());
                    if rva >= a && rva + 8 <= a + sz {
                        let d = sec.data().ok()?;
                        let o = (rva - a) as usize;
                        return Some(u64::from_le_bytes(d[o..o + 8].try_into().ok()?));
                    }
                }
                None
            };
            for slot in 0.. {
                let Some(ptr) = read_u64(vt + slot * 8) else { break };
                let Some(name) = names.get(&(ptr.wrapping_sub(base) as u32)) else {
                    break;
                };
                let pretty = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::llvm())
                    .unwrap_or_else(|_| name.clone());
                println!("{slot:4} {pretty}");
            }
        }
        // `pdbscan <pdb> class <Name>`: size, bases, fields and the virtual methods the
        // class introduces, each with its vtable slot and full signature.
        "class" => {
            let info = pdb.type_information()?;
            let t = types::Types::new(&info)?;
            let Some(c) = t.def(&args[3]) else {
                eprintln!("no class {}", args[3]);
                return Ok(());
            };
            println!("{} size={:?}", args[3], t.size(c));
            for (off, b) in t.bases(c) {
                println!("  base +{off:#x} {}", t.name(b));
            }
            for f in t.fields(c) {
                println!("  +{:#06x} {} {}  ({:?} bytes)", f.offset, t.name(f.ty), f.name, t.size(f.ty));
            }
            for m in t.introduced_virtuals(c) {
                let a: Vec<String> = m.args.iter().map(|&a| t.name(a)).collect();
                println!("  [{:3}] {} {}({})", m.slot, t.name(m.ret), m.name, a.join(", "));
            }
        }
        // `pdbscan <pdb> enum <Name>`: each enumerator and its value.
        "enum" => {
            let info = pdb.type_information()?;
            let t = types::Types::new(&info)?;
            match t.def(&args[3]) {
                Some(e) => t.enumerators(e).iter().for_each(|(n, v)| println!("{v:6} {n}")),
                None => eprintln!("no enum {}", args[3]),
            }
        }
        // `pdbscan <pdb> gen`: the generated Rust bindings, as the build writes them.
        "gen" => {
            let info = pdb.type_information()?;
            let t = types::Types::new(&info)?;
            match arkpdb::bindings::generate(&t) {
                Ok(s) => print!("{s}"),
                Err(e) => eprintln!("{e}"),
            }
        }
        // `pdbscan <pdb> disasm <exe> <symbol substring> [max]`: disassembles every public
        // function whose name contains the substring, with call and jump targets named, so
        // engine behaviour can be read from the shipped binary instead of guessed.
        "disasm" => {
            need(4);
            use iced_x86::{Decoder, DecoderOptions, Formatter, Instruction, IntelFormatter};
            use object::{Object, ObjectSection};
            let exe = std::fs::read(&args[3]).expect("read exe");
            let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse pe");
            let base = pe.relative_address_base();
            let map = pdb.address_map()?;
            let mut funcs: BTreeMap<u32, String> = BTreeMap::new();
            let mut all: Vec<u32> = Vec::new();
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
                    all.push(rva);
                    funcs.entry(rva).or_insert_with(|| p.name.to_string().to_string());
                }
            }
            all.sort_unstable();
            all.dedup();
            let pretty = |n: &str| {
                msvc_demangler::demangle(n, msvc_demangler::DemangleFlags::llvm()).unwrap_or_else(|_| n.to_string())
            };
            let max: usize = args.get(5).and_then(|m| m.parse().ok()).unwrap_or(4);
            let hits: Vec<(u32, String)> = if let Some(hex) = args[4].strip_prefix("0x").or_else(|| args[4].strip_prefix("0X")) {
                let rva = u32::from_str_radix(hex, 16).expect("valid hex rva");
                let label = funcs.get(&rva).cloned().unwrap_or_else(|| format!("sub_{rva:08x}"));
                vec![(rva, label)]
            } else {
                funcs.iter().filter(|(_, n)| n.contains(args[4].as_str())).map(|(r, n)| (*r, n.clone())).take(max).collect()
            };
            for (rva, name) in hits {
                let end = all.iter().find(|&&r| r > rva).copied().unwrap_or(rva + 0x1000).min(rva + 0x4000);
                let Some(sec) = pe.sections().find(|s| {
                    let a = (s.address() - base) as u32;
                    rva >= a && rva < a + s.size() as u32
                }) else { continue };
                let d = sec.data().expect("section");
                let off = (rva - (sec.address() - base) as u32) as usize;
                let len = ((end - rva) as usize).min(d.len() - off);
                println!("\n{rva:08x} {}", pretty(&name));
                let mut dec = Decoder::with_ip(64, &d[off..off + len], base + rva as u64, DecoderOptions::NONE);
                let mut f = IntelFormatter::new();
                let mut text = String::new();
                let mut ins = Instruction::default();
                while dec.can_decode() {
                    dec.decode_out(&mut ins);
                    text.clear();
                    f.format(&ins, &mut text);
                    let mut note = String::new();
                    let target = if ins.is_call_near() || ins.is_jmp_near() {
                        Some(ins.near_branch_target())
                    } else if ins.is_ip_rel_memory_operand() {
                        Some(ins.ip_rel_memory_address())
                    } else {
                        None
                    };
                    if let Some(t) = target {
                        let tr = t.wrapping_sub(base) as u32;
                        if let Some(text) = ins.is_ip_rel_memory_operand().then(|| string_at(&pe, base, tr)).flatten() {
                            note = format!("  ; {text}");
                        } else if let Some(n) = funcs.get(&tr) {
                            note = format!("  ; {}", pretty(n));
                        } else if ins.is_ip_rel_memory_operand() {
                            if let Some(ptr) = pe.sections().find_map(|s| {
                                let a = (s.address() - base) as u32;
                                (tr >= a && tr + 8 <= a + s.size() as u32).then(|| {
                                    let sd = s.data().ok()?;
                                    let o = (tr - a) as usize;
                                    sd.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                                })?
                            }) {
                                if let Some(n) = funcs.get(&(ptr.wrapping_sub(base) as u32)) {
                                    note = format!("  ; -> {}", pretty(n));
                                }
                            }
                        }
                    }
                    println!("  {:08x} {text}{note}", ins.ip().wrapping_sub(base));
                    if ins.mnemonic() == iced_x86::Mnemonic::Int3 {
                        break;
                    }
                }
            }
        }
        // `pdbscan <pdb> xref <exe> <text>`: every string literal containing the text, and
        // each function whose code points at it, e.g. which function produces an error
        // message the game showed.
        "xref" => {
            need(4);
            use iced_x86::{Decoder, DecoderOptions, Instruction};
            use object::{Object, ObjectSection, SectionKind};
            let exe = std::fs::read(&args[3]).expect("read exe");
            let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse pe");
            let base = pe.relative_address_base();
            let needle = args[4].as_str();
            let wide: Vec<u8> = needle.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
            let mut targets: BTreeMap<u32, String> = BTreeMap::new();
            for sec in pe.sections().filter(|s| s.kind() != SectionKind::Text) {
                let Ok(d) = sec.data() else { continue };
                let a = (sec.address() - base) as u32;
                for pat in [needle.as_bytes(), &wide[..]] {
                    let mut i = 0;
                    while let Some(at) = d[i..].windows(pat.len()).position(|w| w == pat) {
                        let hit = i + at;
                        // Back to the start of the literal, in the same width.
                        let wide_pat = pat.len() == wide.len() && pat.as_ptr() == wide.as_ptr();
                        let text = |c: u8| (0x20..0x7f).contains(&c) || c == 9 || c == 10;
                        let mut start = hit;
                        if wide_pat {
                            while start >= 2 && text(d[start - 2]) && d[start - 1] == 0 {
                                start -= 2;
                            }
                        } else {
                            while start >= 1 && text(d[start - 1]) {
                                start -= 1;
                            }
                        }
                        let rva = a + start as u32;
                        if let Some(text) = string_at(&pe, base, rva) {
                            targets.insert(rva, text);
                        }
                        i = hit + pat.len();
                    }
                }
            }
            if targets.is_empty() {
                println!("no string contains {needle:?}");
                return Ok(());
            }
            let map = pdb.address_map()?;
            let mut publics: Vec<(u32, String)> = Vec::new();
            let syms = pdb.global_symbols()?;
            let mut it = syms.iter();
            while let Some(s) = it.next()? {
                if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
                    if let Some(r) = p.offset.to_rva(&map) {
                        publics.push((r.0, p.name.to_string().to_string()));
                    }
                }
            }
            publics.sort_unstable();
            let owner = |rva: u32| {
                let i = publics.partition_point(|(r, _)| *r <= rva);
                i.checked_sub(1).map(|i| {
                    let (r, n) = &publics[i];
                    let n = msvc_demangler::demangle(n, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_else(|_| n.clone());
                    format!("{n}+{:#x}", rva - r)
                }).unwrap_or_default()
            };
            let mut found: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            for sec in pe.sections().filter(|s| s.kind() == SectionKind::Text) {
                let d = sec.data().expect("section");
                let mut dec = Decoder::with_ip(64, d, sec.address(), DecoderOptions::NONE);
                let mut ins = Instruction::default();
                while dec.can_decode() {
                    dec.decode_out(&mut ins);
                    if ins.is_ip_rel_memory_operand() {
                        let t = ins.ip_rel_memory_address().wrapping_sub(base) as u32;
                        if targets.contains_key(&t) {
                            found.entry(t).or_default().push(ins.ip().wrapping_sub(base) as u32);
                        }
                    }
                }
            }
            for (rva, text) in &targets {
                println!("{rva:08x} {text}");
                for at in found.get(rva).map(|v| v.as_slice()).unwrap_or(&[]) {
                    println!("  {at:08x} {}", owner(*at));
                }
            }
        }
        other => {
            eprintln!("unknown command {other}\n{USAGE}");
            std::process::exit(2);
        }
    }
    Ok(())
}

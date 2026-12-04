//! Reads ShooterGame.pdb and answers "what is linked into the exe, and where".
//! `pdbscan <pdb> modules`          -> object files grouped by engine module
//! `pdbscan <pdb> find <substring>` -> public symbols (RVA + name) containing it
use arkpdb::types;
use pdb::{FallibleIterator, PDB};
use std::collections::BTreeMap;
use std::fs::File;

fn main() -> pdb::Result<()> {
    let args: Vec<String> = std::env::args().collect();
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
            let hits: Vec<(u32, String)> =
                funcs.iter().filter(|(_, n)| n.contains(args[4].as_str())).map(|(r, n)| (*r, n.clone())).take(max).collect();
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
                        if let Some(n) = funcs.get(&tr) {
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
        other => eprintln!("unknown command {other}"),
    }
    Ok(())
}

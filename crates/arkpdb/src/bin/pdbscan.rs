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
        // `pdbscan <pdb> gen`: the generated Rust bindings, as the build writes them.
        "gen" => {
            let info = pdb.type_information()?;
            let t = types::Types::new(&info)?;
            match arkpdb::bindings::generate(&t) {
                Ok(s) => print!("{s}"),
                Err(e) => eprintln!("{e}"),
            }
        }
        other => eprintln!("unknown command {other}"),
    }
    Ok(())
}

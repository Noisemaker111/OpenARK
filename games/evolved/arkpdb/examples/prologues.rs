//! `prologues <Win64 dir> <list.tsv>`: the bytes each hook expects at its target, compared with
//! `ShooterGame.exe` at the PDB's RVA for that symbol. Driven by `ark-render/tools/prologues.ts`,
//! which finds every `*PROLOGUE*` const in the payload source and writes one line per hook:
//! `name <TAB> file:line <TAB> symbol <TAB> offset <TAB> hex bytes`.
//!
//! Prints `ok` / `BAD` per hook with the real bytes, and exits 1 on any mismatch.
use object::{Object, ObjectSection};
use pdb::FallibleIterator;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

struct Hook {
    name: String,
    at: String,
    sym: String,
    offset: u64,
    want: Vec<u8>,
}

fn parse(list: &str) -> Vec<Hook> {
    list.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            assert_eq!(f.len(), 5, "bad line: {l}");
            Hook {
                name: f[0].into(),
                at: f[1].into(),
                sym: f[2].into(),
                offset: f[3].parse().expect("offset"),
                want: (0..f[4].len()).step_by(2).map(|i| u8::from_str_radix(&f[4][i..i + 2], 16).expect("hex")).collect(),
            }
        })
        .collect()
}

/// RVAs of the public symbols in `wanted`.
fn rvas(pdb_path: &PathBuf, wanted: &HashSet<&str>) -> HashMap<String, u32> {
    let mut pdb = pdb::PDB::open(std::fs::File::open(pdb_path).expect("open pdb")).expect("read pdb");
    let map = pdb.address_map().expect("address map");
    let syms = pdb.global_symbols().expect("global symbols");
    let mut out = HashMap::new();
    let mut it = syms.iter();
    while let Some(s) = it.next().expect("symbol") {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            let name = p.name.to_string();
            if wanted.contains(name.as_ref()) {
                if let Some(rva) = p.offset.to_rva(&map) {
                    out.insert(name.into_owned(), rva.0);
                }
            }
        }
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:#04x}")).collect::<Vec<_>>().join(", ")
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (bin, list) = (PathBuf::from(&a[1]), std::fs::read_to_string(&a[2]).expect("read list"));
    let hooks = parse(&list);
    let wanted: HashSet<&str> = hooks.iter().map(|h| h.sym.as_str()).collect();
    let rva = rvas(&bin.join("ShooterGame.pdb"), &wanted);
    let exe = std::fs::read(bin.join("ShooterGame.exe")).expect("read exe");
    let pe = object::read::pe::PeFile64::parse(&*exe).expect("parse exe");
    let base = pe.relative_address_base();
    let bytes_at = |rva: u64, len: usize| -> Option<Vec<u8>> {
        let sec = pe.sections().find(|s| (s.address() - base..s.address() - base + s.size()).contains(&rva))?;
        let off = (rva - (sec.address() - base)) as usize;
        Some(sec.data().ok()?.get(off..off + len)?.to_vec())
    };
    let mut bad = 0;
    for h in &hooks {
        let target = if h.offset == 0 { h.sym.clone() } else { format!("{} + {:#x}", h.sym, h.offset) };
        let Some(&r) = rva.get(&h.sym) else {
            bad += 1;
            println!("BAD  {} ({}): symbol not in ShooterGame.pdb: {}", h.name, h.at, h.sym);
            continue;
        };
        let real = bytes_at(r as u64 + h.offset, h.want.len()).unwrap_or_default();
        if real == h.want {
            println!("ok   {} ({}B at {target})", h.name, h.want.len());
            continue;
        }
        bad += 1;
        println!("BAD  {} ({}) at {target}, RVA {:#x}", h.name, h.at, r as u64 + h.offset);
        println!("     expected [{}]", hex(&h.want));
        println!("     exe has  [{}]", hex(&real));
        println!(
            "     fix: set {} in {} to the exe's bytes, cut on an instruction boundary \
             (`target/release/pdbscan.exe client disasm {:#x} 1`)",
            h.name,
            h.at,
            r as u64 + h.offset
        );
    }
    println!("{} of {} hook prologues match ShooterGame.exe", hooks.len() - bad, hooks.len());
    std::process::exit(if bad == 0 { 0 } else { 1 });
}

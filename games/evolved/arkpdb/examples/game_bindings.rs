//! `game_bindings <ShooterGame.pdb>`: resolves every curated client binding (`GAME_FIELDS`,
//! `GAME_SIZES`, `GAME_VIRTUALS` in `arkpdb::bindings`) against the PDB exactly as the payload's
//! build.rs does, in seconds instead of a payload build. Driven by `openark mod check`.
//!
//! Prints `BAD <reason>` (with did-you-mean candidates) per class, field or virtual the PDB lacks
//! and exits 1 on any; otherwise `ok <n> bindings`.
use std::fs::File;

fn main() {
    let Some(pdb_path) = std::env::args().nth(1) else {
        eprintln!("usage: game_bindings <ShooterGame.pdb>");
        std::process::exit(2);
    };
    let file = File::open(&pdb_path).unwrap_or_else(|e| panic!("{pdb_path}: {e}"));
    let mut pdb = pdb::PDB::open(file).expect("read pdb");
    let raw_tpi = arkpdb::types::read_raw_tpi(&mut pdb).expect("raw type stream");
    let info = pdb.type_information().expect("type stream");
    let types = arkpdb::types::Types::new(&info, raw_tpi).expect("types");
    match arkpdb::bindings::generate_game(&types) {
        Ok(src) => println!("ok {} bindings", src.lines().filter(|l| l.trim_start().starts_with("pub const")).count()),
        Err(e) => {
            // "generate_game failed with N error(s):" then "  1. <error>" per line.
            for line in e.lines().skip(1).filter(|l| !l.trim().is_empty()) {
                let l = line.trim();
                println!("BAD {}", l.split_once(". ").filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit())).map_or(l, |(_, r)| r));
            }
            std::process::exit(1);
        }
    }
}

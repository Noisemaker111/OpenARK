//! `benchcheck <ARK dir> [scripts...]`: checks, without running the game, that what
//! `-arkbench` relies on is where the build says it is in the installed exe.
//!
//! Maps ShooterGame.exe as data and reads the shipped vtables: the engine's Tick slot,
//! the player controller's ConsoleCommand and SetControlRotation slots must hold the
//! methods the PDB names. Then parses every benchmark script given.
use pdb::FallibleIterator;
use std::collections::HashMap;

#[allow(dead_code, non_snake_case)]
mod game {
    include!(concat!(env!("OUT_DIR"), "/game.rs"));
}
#[allow(dead_code)]
#[path = "../src/bench_script.rs"]
mod bench_script;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let bin = std::path::PathBuf::from(&a[1]).join(r"ShooterGame\Binaries\Win64");
    let mut pdb = pdb::PDB::open(std::fs::File::open(bin.join("ShooterGame.pdb")).expect("pdb")).expect("pdb");
    let map = pdb.address_map().unwrap();
    let syms = pdb.global_symbols().unwrap();
    let mut by_name: HashMap<String, u32> = HashMap::new();
    let mut by_rva: HashMap<u32, String> = HashMap::new();
    let mut it = syms.iter();
    while let Some(s) = it.next().unwrap() {
        if let Ok(pdb::SymbolData::Public(p)) = s.parse() {
            let rva = p.offset.to_rva(&map).map(|r| r.0).unwrap_or(0);
            let n = p.name.to_string().into_owned();
            if p.function {
                by_rva.entry(rva).or_insert_with(|| n.clone());
            }
            by_name.insert(n, rva);
        }
    }
    let exe = std::fs::read(bin.join("ShooterGame.exe")).expect("exe");
    let pe = object::read::pe::PeFile64::parse(&*exe).expect("pe");
    use object::{Object, ObjectSection};
    let image_base = pe.relative_address_base();
    let entry = |vtable: &str, slot: usize| -> Option<String> {
        let rva = *by_name.get(vtable)? as u64 + slot as u64 * 8;
        let sec = pe.sections().find(|s| (s.address() - image_base..s.address() - image_base + s.size()).contains(&rva))?;
        let off = (rva - (sec.address() - image_base)) as usize;
        let ptr = u64::from_le_bytes(sec.data().ok()?[off..off + 8].try_into().ok()?);
        by_rva.get(&((ptr - image_base) as u32)).cloned()
    };
    let checks = [
        ("??_7UShooterEngine@@6BUObject@@@", game::slot::UEngine_Tick, "?Tick@UGameEngine@@"),
        // The primary table (the object's first vptr) is named after its AActor base.
        ("??_7AShooterPlayerController@@6BAActor@@@", game::slot::APlayerController_ConsoleCommand, "?ConsoleCommand@AShooterPlayerController@@"),
        ("??_7AShooterPlayerController@@6BAActor@@@", game::slot::AController_SetControlRotation, "SetControlRotation@"),
    ];
    let mut bad = 0;
    for (vt, slot, want) in checks {
        let got = entry(vt, slot).unwrap_or_else(|| "<nothing>".into());
        let ok = got.contains(want);
        bad += !ok as usize;
        // The profiler's reports print names this way.
        let short = msvc_demangler::demangle(&got, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_default();
        println!("{} {vt} slot {slot}: {short}", if ok { "ok  " } else { "BAD " });
    }
    for f in &a[2..] {
        match std::fs::read_to_string(f).map_err(|e| e.to_string()).and_then(|t| bench_script::parse(&t)) {
            Ok(s) => println!("ok   {f}: {} steps", s.len()),
            Err(e) => {
                bad += 1;
                println!("BAD  {f}: {e}");
            }
        }
    }
    println!("field offsets: AController::Pawn {:#x}, ControlRotation {:#x}", game::field::AController_Pawn, game::field::AController_ControlRotation);
    std::process::exit(bad as i32);
}

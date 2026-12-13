//! Generates the renderer interface (both GDynamicRHI tables) from the installed game's
//! ShooterGame.pdb, so the Rust side always matches the exe it loads into.
use std::path::PathBuf;

const DEFAULT_GAME: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK";

fn main() {
    println!("cargo:rerun-if-env-changed=ARK_DIR");
    // Tiny-only PCs have no Steam install: fall back to the dev copy fetched from Steam's CDN
    // (`cargo run -p steam-content --example fetch_files -- <manifest> ~/.openark/ase-dev/ARK ...pdb ...exe`).
    let game = std::env::var("ARK_DIR").unwrap_or_else(|_| {
        let dev = std::env::var("USERPROFILE").map(|h| PathBuf::from(h).join(".openark").join("ase-dev").join("ARK"));
        let has_pdb = |g: &std::path::Path| g.join("ShooterGame/Binaries/Win64/ShooterGame.pdb").is_file();
        match dev {
            Ok(d) if !has_pdb(std::path::Path::new(DEFAULT_GAME)) && has_pdb(&d) => d.display().to_string(),
            _ => DEFAULT_GAME.into(),
        }
    });
    let pdb_path = PathBuf::from(&game).join("ShooterGame").join("Binaries").join("Win64").join("ShooterGame.pdb");
    println!("cargo:rerun-if-changed={}", pdb_path.display());
    let file = std::fs::File::open(&pdb_path)
        .unwrap_or_else(|e| panic!("{}: {e}. Set ARK_DIR to the game folder.", pdb_path.display()));
    let mut pdb = pdb::PDB::open(file).expect("read pdb");
    let raw_tpi = arkpdb::types::read_raw_tpi(&mut pdb).expect("raw type stream");
    let info = pdb.type_information().expect("type stream");
    let types = arkpdb::types::Types::new(&info, raw_tpi).expect("types");
    let src = arkpdb::bindings::generate(&types).expect("generate bindings");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("rhi.rs"), src).unwrap();
    let game = arkpdb::bindings::generate_game(&types).expect("generate game bindings");
    std::fs::write(out.join("game.rs"), game).unwrap();
}

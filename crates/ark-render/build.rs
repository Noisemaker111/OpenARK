//! Generates the renderer interface (both GDynamicRHI tables) from the installed game's
//! ShooterGame.pdb, so the Rust side always matches the exe it loads into.
use std::path::PathBuf;

const DEFAULT_GAME: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK";

fn main() {
    println!("cargo:rerun-if-env-changed=ARK_DIR");
    let game = std::env::var("ARK_DIR").unwrap_or_else(|_| DEFAULT_GAME.into());
    let pdb_path = PathBuf::from(&game).join(r"ShooterGame\Binaries\Win64\ShooterGame.pdb");
    println!("cargo:rerun-if-changed={}", pdb_path.display());
    let file = std::fs::File::open(&pdb_path)
        .unwrap_or_else(|e| panic!("{}: {e}. Set ARK_DIR to the game folder.", pdb_path.display()));
    let mut pdb = pdb::PDB::open(file).expect("read pdb");
    let info = pdb.type_information().expect("type stream");
    let types = arkpdb::types::Types::new(&info).expect("types");
    let src = arkpdb::bindings::generate(&types).expect("generate bindings");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("rhi.rs"), src).unwrap();
    let game = arkpdb::bindings::generate_game(&types).expect("generate game bindings");
    std::fs::write(out.join("game.rs"), game).unwrap();

    // The dedicated server is a separate build with its own PDB; the benchmark reads the
    // same fields there, so they come from that PDB.
    let server_pdb = pdb_path.with_file_name("ShooterGameServer.pdb");
    println!("cargo:rerun-if-changed={}", server_pdb.display());
    let file = std::fs::File::open(&server_pdb).unwrap_or_else(|e| panic!("{}: {e}", server_pdb.display()));
    let mut pdb = pdb::PDB::open(file).expect("read server pdb");
    let info = pdb.type_information().expect("server type stream");
    let types = arkpdb::types::Types::new(&info).expect("server types");
    let game = arkpdb::bindings::generate_game(&types).expect("generate server game bindings");
    std::fs::write(out.join("game_server.rs"), game).unwrap();
}

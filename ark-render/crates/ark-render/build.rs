//! Generates the renderer interface (both GDynamicRHI tables) from the installed game's
//! ShooterGame.pdb, so the Rust side always matches the exe it loads into.
//! Falls back to checked-in `src/generated/{rhi,game,renderer_bridge}.rs` when ShooterGame.pdb
//! is absent (e.g. CI builds without a local Steam install).
use std::path::{Path, PathBuf};

const DEFAULT_GAME: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK";

fn write_lf(path: &Path, content: &str) {
    let normalized = content.replace("\r\n", "\n");
    std::fs::write(path, normalized).unwrap();
}

fn main() {
    println!("cargo:rerun-if-env-changed=ARK_DIR");
    println!("cargo:rerun-if-env-changed=ARK_USE_GENERATED_BINDINGS");
    println!("cargo:rerun-if-env-changed=ARK_UPDATE_GENERATED_BINDINGS");

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let gen_dir = manifest_dir.join("generated");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let game = std::env::var("ARK_DIR").unwrap_or_else(|_| DEFAULT_GAME.into());
    let pdb_path = PathBuf::from(&game)
        .join("ShooterGame")
        .join("Binaries")
        .join("Win64")
        .join("ShooterGame.pdb");
    let force_generated = std::env::var("ARK_USE_GENERATED_BINDINGS").as_deref() == Ok("1");
    let update_generated = std::env::var("ARK_UPDATE_GENERATED_BINDINGS").as_deref() == Ok("1");

    if !force_generated && pdb_path.is_file() {
        println!("cargo:rerun-if-changed={}", pdb_path.display());
        let file = std::fs::File::open(&pdb_path)
            .unwrap_or_else(|e| panic!("{}: {e}. Set ARK_DIR to the game folder.", pdb_path.display()));
        let mut pdb = pdb::PDB::open(file).expect("read pdb");
        let info = pdb.type_information().expect("type stream");
        let types = arkpdb::types::Types::new(&info).expect("types");
        let rhi = arkpdb::bindings::generate(&types).expect("generate bindings");
        let game_rs = arkpdb::bindings::generate_game(&types).expect("generate game bindings");
        let bridge = arkpdb::bindings::generate_renderer_bridge(&types, &mut pdb)
            .expect("generate ASE renderer bridge bindings");

        write_lf(&out.join("rhi.rs"), &rhi);
        write_lf(&out.join("game.rs"), &game_rs);
        write_lf(&out.join("renderer_bridge.rs"), &bridge);

        if update_generated {
            std::fs::create_dir_all(&gen_dir).unwrap();
            write_lf(&gen_dir.join("rhi.rs"), &rhi);
            write_lf(&gen_dir.join("game.rs"), &game_rs);
            write_lf(&gen_dir.join("renderer_bridge.rs"), &bridge);
        }
        return;
    }

    for name in ["rhi.rs", "game.rs", "renderer_bridge.rs"] {
        let src = gen_dir.join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        let body = std::fs::read_to_string(&src).unwrap_or_else(|e| {
            panic!(
                "{} not found ({e}) and ShooterGame.pdb absent at {}. Set ARK_DIR to the game folder.",
                src.display(),
                pdb_path.display()
            )
        });
        write_lf(&out.join(name), &body);
    }
}

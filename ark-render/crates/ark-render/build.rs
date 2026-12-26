//! Generates the renderer interface (both GDynamicRHI tables) from the installed game's
//! ShooterGame.pdb, so the Rust side always matches the exe it loads into.
use std::path::PathBuf;

const DEFAULT_GAME: &str = r"C:\Program Files (x86)\Steam\steamapps\common\ARK";

fn main() {
    println!("cargo:rerun-if-env-changed=ARK_DIR");
    println!("cargo:rerun-if-env-changed=ARK_PDB_SHA256");
    println!("cargo:rerun-if-env-changed=ARK_PREGEN_BINDINGS_DIR");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    pack_mods(&out);
    if let Some(dir) = pregen_bindings_dir() {
        let rhi = dir.join("rhi.rs");
        let game = dir.join("game.rs");
        println!("cargo:rerun-if-changed={}", rhi.display());
        println!("cargo:rerun-if-changed={}", game.display());
        std::fs::copy(&rhi, out.join("rhi.rs")).expect("copy pregen rhi.rs");
        std::fs::copy(&game, out.join("game.rs")).expect("copy pregen game.rs");
        return;
    }
    let pdb_path = pinned_pdb().unwrap_or_else(installed_pdb);
    println!("cargo:rerun-if-changed={}", pdb_path.display());
    let file = std::fs::File::open(&pdb_path)
        .unwrap_or_else(|e| panic!("{}: {e}. Set ARK_DIR to the game folder.", pdb_path.display()));
    let mut pdb = pdb::PDB::open(file).expect("read pdb");
    let raw_tpi = arkpdb::types::read_raw_tpi(&mut pdb).expect("raw type stream");
    let info = pdb.type_information().expect("type stream");
    let types = arkpdb::types::Types::new(&info, raw_tpi).expect("types");
    let src = arkpdb::bindings::generate(&types).expect("generate bindings");
    std::fs::write(out.join("rhi.rs"), src).unwrap();
    let game = arkpdb::bindings::generate_game(&types).expect("generate game bindings");
    std::fs::write(out.join("game.rs"), game).unwrap();
}

/// Packs the built-in mods into one array for a section of its own, with room to grow: a release that changes only a mod
/// swaps these bytes in the payload already released instead of compiling it (tools/payload-mods.ts, same layout).
fn pack_mods(out: &std::path::Path) {
    const DIST: &str = "../../tools/mod/spell-book/dist";
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={DIST}");
    fn walk(dir: &std::path::Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) {
        for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let entry = entry.expect("mod file");
            let name = format!("{prefix}{}", entry.file_name().to_str().expect("mod file name"));
            if entry.path().is_dir() {
                walk(&entry.path(), &format!("{name}/"), files);
            } else {
                files.push((name, entry.path()));
            }
        }
    }
    let mut files = Vec::new();
    walk(std::path::Path::new(DIST), "", &mut files);
    files.sort();
    let mut pack = b"OAMODS01".to_vec();
    pack.extend((files.len() as u32).to_le_bytes());
    for (name, path) in &files {
        let bytes = std::fs::read(path).expect("read mod file");
        pack.extend((name.len() as u32).to_le_bytes());
        pack.extend((bytes.len() as u32).to_le_bytes());
        pack.extend(name.as_bytes());
        pack.extend(bytes);
    }
    const STEP: usize = 256 * 1024;
    pack.resize((pack.len() + STEP / 2).next_multiple_of(STEP), 0);
    std::fs::write(out.join("mods.pack"), &pack).expect("write mods.pack");
    std::fs::write(
        out.join("mods_pack.rs"),
        format!(
            "#[used]\n#[unsafe(link_section = \".oamods\")]\nstatic PACK: [u8; {}] = *include_bytes!(concat!(env!(\"OUT_DIR\"), \"/mods.pack\"));\n",
            pack.len()
        ),
    )
    .expect("write mods_pack.rs");
}

/// Fast off-PC check path (`openark dev-check`): reuses the tiny generated `rhi.rs` + `game.rs`
/// produced from the exact local ShooterGame.pdb + `arkpdb/src/bindings.rs`, avoiding 336 MB PDB transfers.
fn pregen_bindings_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var("ARK_PREGEN_BINDINGS_DIR").ok()?);
    if dir.join("rhi.rs").is_file() && dir.join("game.rs").is_file() {
        Some(dir)
    } else {
        None
    }
}

/// Off-PC builds (`openark dev` through `compute --inputs`) have no game install: the PC pins its
/// ShooterGame.pdb by SHA-256 and compute caches it under `$COMPUTE_INPUTS/<sha256>`.
fn pinned_pdb() -> Option<PathBuf> {
    println!("cargo:rerun-if-env-changed=COMPUTE_INPUTS");
    let Ok(sha) = std::env::var("ARK_PDB_SHA256") else { return runner_pdb() };
    let dir = std::env::var("COMPUTE_INPUTS").ok()?;
    let p = PathBuf::from(dir).join(sha.trim());
    assert!(p.is_file(), "ARK_PDB_SHA256 is set but {} is missing (run through `compute --inputs`)", p.display());
    Some(p)
}

/// A build runner's own copy of the pinned PDB (`openark client-compile provision` puts it there), for a plain `cargo check` on it.
fn runner_pdb() -> Option<PathBuf> {
    let spec = std::fs::read_to_string("../../../tools/gate/windows-client.json").ok()?;
    let sha = spec.split_once("\"pdbSha256\"")?.1.split('"').nth(1)?;
    let p = PathBuf::from(std::env::var("HOME").ok()?).join(".cache/compute-pool/inputs-v1").join(sha);
    p.is_file().then_some(p)
}

fn installed_pdb() -> PathBuf {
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
    PathBuf::from(&game).join("ShooterGame").join("Binaries").join("Win64").join("ShooterGame.pdb")
}

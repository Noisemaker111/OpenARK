//! Builds the mods written in Blood that this add-on carries (`src/blood_mods.rs`) as C-ABI libraries.
//! The Linux server alone runs them.

use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

/// Each mod's folder, and what every one of them is written against.
const LIBRARIES: [(&str, &str); 1] = [("dino-books", "../../../blood-mods/dino-books")];
const WRITTEN_AGAINST: &str = "../../../blood-mods/mod";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={WRITTEN_AGAINST}");
    for (_, folder) in LIBRARIES {
        println!("cargo:rerun-if-changed={folder}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let here = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let tools = Command::new("bash").arg(here.join("../../../tools/blood-path.sh")).output().expect("bash runs");
    assert!(tools.status.success(), "Blood is not here and could not be put here: {}", String::from_utf8_lossy(&tools.stderr));
    let path = String::from_utf8(tools.stdout).expect("a path");
    for (name, folder) in LIBRARIES {
        let library = out.join(format!("{name}.so"));
        let built = Command::new("blood")
            .args(["build", "--release", "--emit", "cdylib", "-o"])
            .arg(&library)
            .current_dir(here.join(folder))
            .env("PATH", path.trim())
            .output()
            .expect("blood runs");
        let said = [built.stdout, built.stderr].concat();
        assert!(built.status.success() && fs::metadata(&library).is_ok(), "{name} does not build:\n{}", String::from_utf8_lossy(&said));
    }
}

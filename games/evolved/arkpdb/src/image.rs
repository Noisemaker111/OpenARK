//! Which PDB a `pdbscan <pdb|client|server|payload>` argument means, and the PE image it describes.
//!
//! ShooterGame.pdb pairs with ShooterGame.exe, ark_payload.pdb with ark_payload.dll. Pairing used to
//! assume `.exe`, so agents copied ark_payload.dll to ark_payload.exe before every payload query.
use std::path::{Path, PathBuf};

/// The image beside `pdb`: `<stem>.exe`, else `<stem>.dll`, else the `.exe` path (callers report it missing).
pub fn image_for_pdb(pdb: &Path) -> PathBuf {
    ["exe", "dll"]
        .iter()
        .map(|ext| pdb.with_extension(ext))
        .find(|p| p.exists())
        .unwrap_or_else(|| pdb.with_extension("exe"))
}

/// True for an argument naming an image file (`.exe` / `.dll`).
pub fn is_image_path(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    (lower.ends_with(".exe") || lower.ends_with(".dll")) && Path::new(arg).exists()
}

/// `client` / `server` / `payload` or a PDB path.
pub fn resolve_pdb_arg(arg: &str) -> PathBuf {
    match arg {
        "client" => resolve_named_pdb("ShooterGame.pdb", "/srv/ark/winclient/game"),
        "server" => resolve_named_pdb("ShooterGameServer.pdb", "/srv/ark/server"),
        "payload" => payload_pdb(),
        other => PathBuf::from(other),
    }
}

/// `ark_payload.pdb` from the cargo profile dir this pdbscan was built in (`target/release`), else
/// the sibling profiles. The pdb and dll come from the same `cargo build`, so they always match.
fn payload_pdb() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let here = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut dirs = vec![here.clone()];
    if let Some(target) = here.parent() {
        dirs.extend(["release", "fast", "debug"].iter().map(|p| target.join(p)));
    }
    if let Some(d) = std::env::var_os("OPENARK_PAYLOAD_DIR") {
        dirs.insert(0, PathBuf::from(d));
    }
    dirs.iter()
        .map(|d| d.join("ark_payload.pdb"))
        .find(|p| p.exists())
        .unwrap_or_else(|| here.join("ark_payload.pdb"))
}

/// `$ARK_DIR`, the host paths, Steam libraries, then the Tiny dev copy in `~/.openark/ase-dev/ARK`
/// (Tiny PCs have no Steam ASE; that folder holds the CDN-fetched ShooterGame.exe + .pdb).
fn resolve_named_pdb(pdb_filename: &str, prefer_dir: &str) -> PathBuf {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("ARK_DIR").filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(d));
    }
    for cand in [
        prefer_dir,
        "/srv/ark/winclient/game",
        "/srv/ark/server",
        r"C:\Program Files (x86)\Steam\steamapps\common\ARK",
        r"D:\SteamLibrary\steamapps\common\ARK",
        r"E:\SteamLibrary\steamapps\common\ARK",
    ] {
        dirs.push(PathBuf::from(cand));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        dirs.push(PathBuf::from(home).join(".openark").join("ase-dev").join("ARK"));
    }
    let win64 = |d: &PathBuf| d.join("ShooterGame").join("Binaries").join("Win64").join(pdb_filename);
    dirs.iter().map(win64).find(|p| p.exists()).unwrap_or_else(|| win64(&dirs[0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_pdb_with_dll_when_no_exe() {
        let dir = std::env::temp_dir().join(format!("arkpdb-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdb = dir.join("ark_payload.pdb");
        assert_eq!(image_for_pdb(&pdb), dir.join("ark_payload.exe"));
        std::fs::write(dir.join("ark_payload.dll"), b"MZ").unwrap();
        assert_eq!(image_for_pdb(&pdb), dir.join("ark_payload.dll"));
        std::fs::write(dir.join("ark_payload.exe"), b"MZ").unwrap();
        assert_eq!(image_for_pdb(&pdb), dir.join("ark_payload.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

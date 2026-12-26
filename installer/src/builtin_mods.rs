//! Built-in OpenARK mods embedded directly in `OpenARK.exe` (`999000095` — Dino Books).
//!
//! Stages the exact same checked-in ~25 KB bundle that `ark-render` embeds into
//! `<game>/ShooterGame/Content/Mods/` for both full Steam and Tiny installs, so players
//! never hit missing-mod or `ModMisMatch` errors even on a fresh install.

use std::path::Path;

pub const DINO_BOOKS_MOD_ID: u64 = 999_000_095;

const DINO_BOOKS_DOT_MOD: &[u8] = include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095.mod");

const DINO_BOOKS_FILES: &[(&str, &[u8])] = &[
    (
        "PrimalItem_DinoBook_Metal.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/PrimalItem_DinoBook_Metal.uasset"),
    ),
    (
        "EngramEntry_DinoBook_Metal.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/EngramEntry_DinoBook_Metal.uasset"),
    ),
    (
        "PrimalItem_DinoBook_Fab.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/PrimalItem_DinoBook_Fab.uasset"),
    ),
    (
        "EngramEntry_DinoBook_Fab.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/EngramEntry_DinoBook_Fab.uasset"),
    ),
    (
        "PrimalItem_DinoBook_Tek.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/PrimalItem_DinoBook_Tek.uasset"),
    ),
    (
        "EngramEntry_DinoBook_Tek.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/EngramEntry_DinoBook_Tek.uasset"),
    ),
    (
        "PrimalGameData_BP_OpenARKSpellBook.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/PrimalGameData_BP_OpenARKSpellBook.uasset"),
    ),
    (
        "T_DinoTome_Metal.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/T_DinoTome_Metal.uasset"),
    ),
    (
        "T_DinoCodex_Fabricator.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/T_DinoCodex_Fabricator.uasset"),
    ),
    (
        "T_DinoGrimoire_Tek.uasset",
        include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/T_DinoGrimoire_Tek.uasset"),
    ),
    ("mod.info", include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/mod.info")),
    ("modmeta.info", include_bytes!("../../ark-render/tools/mod/spell-book/dist/999000095/modmeta.info")),
];

pub fn is_builtin(id: u64) -> bool {
    id == DINO_BOOKS_MOD_ID
}

fn is_up_to_date(mods_dir: &Path) -> bool {
    let mod_dir = mods_dir.join(DINO_BOOKS_MOD_ID.to_string());
    if std::fs::read(mods_dir.join(format!("{DINO_BOOKS_MOD_ID}.mod"))).ok().as_deref() != Some(DINO_BOOKS_DOT_MOD) {
        return false;
    }
    DINO_BOOKS_FILES
        .iter()
        .all(|(name, bytes)| std::fs::read(mod_dir.join(name)).ok().as_deref() == Some(*bytes))
}

/// Ensures `999000095/` and `999000095.mod` match the embedded bundle on disk, writing atomically
/// with `999000095.mod` last. Returns `Ok(true)` when files were written, `Ok(false)` when current.
pub fn ensure_installed(mods_dir: &Path) -> Result<bool, String> {
    if is_up_to_date(mods_dir) {
        return Ok(false);
    }
    let e = |err: std::io::Error| format!("builtin mod {DINO_BOOKS_MOD_ID}: {err}");
    std::fs::create_dir_all(mods_dir).map_err(e)?;
    let staging = mods_dir.join(format!(".{DINO_BOOKS_MOD_ID}.staging"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(e)?;
    for (name, bytes) in DINO_BOOKS_FILES {
        std::fs::write(staging.join(name), bytes).map_err(|err| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("builtin mod {DINO_BOOKS_MOD_ID} ({name}): {err}")
        })?;
    }
    let dest = mods_dir.join(DINO_BOOKS_MOD_ID.to_string());
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|err| {
            let _ = std::fs::remove_dir_all(&staging);
            format!("builtin mod {DINO_BOOKS_MOD_ID} remove old: {err}")
        })?;
    }
    std::fs::rename(&staging, &dest).map_err(|err| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("builtin mod {DINO_BOOKS_MOD_ID} rename dir: {err}")
    })?;
    let tmp_mod = mods_dir.join(format!(".{DINO_BOOKS_MOD_ID}.mod.tmp"));
    let dst_mod = mods_dir.join(format!("{DINO_BOOKS_MOD_ID}.mod"));
    std::fs::write(&tmp_mod, DINO_BOOKS_DOT_MOD).map_err(e)?;
    let _ = std::fs::remove_file(&dst_mod);
    std::fs::rename(&tmp_mod, &dst_mod).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_mod);
        format!("builtin mod {DINO_BOOKS_MOD_ID} rename .mod: {err}")
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_dino_books_bundle_atomically_and_idempotently() {
        let root = std::env::temp_dir().join(format!("openark-installer-builtin-mod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("ShooterGame/Content/Mods");
        assert!(ensure_installed(&mods).unwrap());
        assert!(crate::workshop_install::local_mod_installed(&mods, DINO_BOOKS_MOD_ID));
        assert!(!ensure_installed(&mods).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }
}

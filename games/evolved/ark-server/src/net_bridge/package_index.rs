//! ASE ships a package name index even when individual cooked files have
//! not yet been streamed. This supplies network names only, never CDO facts.
use super::NetworkRuntime;
use ark_world::World;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use ue_archive::Reader;

impl NetworkRuntime {
    pub(crate) fn add_saved_package_names(&mut self, content: &Path, world: &World) {
        let Some(root) = content.parent().and_then(Path::parent) else {
            return;
        };
        let missing: HashSet<_> = world
            .names()
            .entries()
            .iter()
            .filter_map(|name| {
                let name = name.to_string_lossy();
                let stem = name.strip_suffix("_C")?.to_ascii_lowercase();
                (!self.class_vpaths.contains_key(&stem)).then_some(stem)
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        let Ok(bytes) = std::fs::read(root.join("PackageInfo.bin")) else {
            return;
        };
        match saved_packages(&bytes, &missing) {
            Ok(paths) => self.class_vpaths.extend(paths),
            Err(e) => eprintln!("net: ignoring unsupported PackageInfo.bin: {e}"),
        }
    }
}

pub fn visit_package_index(bytes: &[u8], mut visit: impl FnMut(&str, [u8; 16])) -> Result<(), String> {
    let mut reader = Reader::new(bytes);
    for _ in 0..reader.count()? {
        let package = reader.string()?.to_string_lossy();
        // ASE package entry: FString, GUID and 64-bit file size.
        let guid = reader.bytes(16)?.try_into().map_err(|_| "invalid package GUID")?;
        reader.bytes(8)?;
        visit(&package, guid);
    }
    if reader.remaining() != 0 {
        return Err("unexpected trailing package data".into());
    }
    Ok(())
}

fn saved_packages(bytes: &[u8], missing: &HashSet<String>) -> Result<HashMap<String, String>, String> {
    let mut found = HashMap::new();
    let mut ambiguous = HashSet::new();
    visit_package_index(bytes, |package, _| {
        let Some(path) = package.strip_prefix("/GAME/") else { return };
        let Some(leaf) = path.rsplit('/').next() else { return };
        let stem = leaf.to_ascii_lowercase();
        if !missing.contains(&stem) {
            return;
        }
        let path = format!("/Game/{path}");
        if let Some(previous) = found.insert(stem.clone(), path.clone())
            && previous != path
        {
            ambiguous.insert(stem);
        }
    })?;
    found.retain(|stem, _| !ambiguous.contains(stem));
    Ok(found)
}

#[test]
fn missing_package_names_require_a_unique_complete_index() {
    use ue_archive::{ArkStr, Writer};
    let mut w = Writer::default();
    w.u32(4);
    for path in ["/GAME/A/RECIPE", "/GAME/B/RECIPE", "/GAME/A/TOOL", "/GAME/A/MOUNTED"] {
        w.string(&ArkStr::new(path));
        w.bytes(&[0; 24]);
    }
    let missing = HashSet::from(["recipe".into(), "tool".into()]);
    let bytes = w.as_slice();
    assert_eq!(
        saved_packages(bytes, &missing).unwrap(),
        HashMap::from([("tool".into(), "/Game/A/TOOL".into())])
    );
    assert!(saved_packages(&bytes[..bytes.len() - 1], &missing).is_err());
}

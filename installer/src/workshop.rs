//! Read-only inventory. Steam owns subscriptions, downloads and removal.
use crate::vdf::{VdfDoc, VdfValue};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

#[derive(Default, Debug)]
pub struct Mod {
    pub id: u64,
    pub name: String,
    pub bytes: u64,
    pub updated: u64,
    pub installed: bool,
    pub downloaded: bool,
    pub outdated: bool,
}
impl Mod {
    pub fn status(&self) -> &'static str {
        if self.outdated {
            "Update available"
        } else if self.installed && self.downloaded {
            "Installed"
        } else if self.installed {
            "Local copy"
        } else if self.downloaded {
            "Downloaded"
        } else {
            "Pending"
        }
    }
}

fn mod_name(bytes: &[u8]) -> Option<String> {
    let len = i32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let name = match len {
        1..=1024 => String::from_utf8_lossy(bytes.get(4..4 + len as usize)?).to_string(),
        -512..=-1 => String::from_utf16_lossy(
            &bytes
                .get(4..4 + (-len * 2) as usize)?
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        ),
        _ => return None,
    };
    Some(name.chars().filter(|c| !c.is_control()).take(128).collect())
}

fn manifest(text: &str, items: &mut BTreeMap<u64, Mod>) {
    let Ok(doc) = VdfDoc::parse(text) else { return };
    for (_, root) in doc.entries {
        let VdfValue::Map(groups) = root else { continue };
        for (section, group) in groups {
            let VdfValue::Map(rows) = group else { continue };
            if !matches!(section.as_str(), "WorkshopItemsInstalled" | "WorkshopItemDetails") {
                continue;
            }
            for (id, row) in rows {
                let (Ok(id), VdfValue::Map(fields)) = (id.parse::<u64>(), row) else {
                    continue;
                };
                let get = |key: &str| {
                    fields.iter().find_map(|(k, v)| match v {
                        VdfValue::Str(s) if k == key => Some(s.as_str()),
                        _ => None,
                    })
                };
                let item = items.entry(id).or_insert_with(|| Mod {
                    id,
                    ..Default::default()
                });
                if section == "WorkshopItemsInstalled" {
                    item.downloaded = true;
                    item.bytes = get("size").and_then(|s| s.parse().ok()).unwrap_or(0);
                    item.updated = get("timeupdated").and_then(|s| s.parse().ok()).unwrap_or(0);
                } else {
                    item.outdated =
                        matches!((get("manifest"),get("latest_manifest")),(Some(a),Some(b)) if a!=b && b!="0");
                }
            }
        }
    }
}
pub fn inventory(game: Option<&Path>, steam: Option<&Path>) -> Vec<Mod> {
    let mut items = BTreeMap::new();
    let apps = game
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|d| d.ends_with("steamapps"))
        .map(Path::to_path_buf)
        .or_else(|| steam.map(|s| s.join("steamapps")));
    if let Some(dir) = &apps {
        if let Ok(raw) = fs::read_to_string(dir.join("workshop/appworkshop_346110.acf")) {
            manifest(&raw, &mut items);
        }
    }
    if let Some(game) = game {
        let mods = game.join("ShooterGame/Content/Mods");
        for file in fs::read_dir(&mods).into_iter().flatten().flatten() {
            let p = file.path();
            if p.extension().and_then(|v| v.to_str()) != Some("mod") {
                continue;
            }
            let Some(id) = p
                .file_stem()
                .and_then(|v| v.to_str())
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            let m = items.entry(id).or_insert_with(|| Mod {
                id,
                ..Default::default()
            });
            m.installed = mods.join(id.to_string()).is_dir();
            m.name = read_name(&p, 8);
        }
    }
    for m in items.values_mut() {
        if m.name.is_empty() {
            if let Some(dir) = &apps {
                m.name = read_name(&dir.join(format!("workshop/content/346110/{}/mod.info", m.id)), 0);
            }
        }
        if m.name.is_empty() {
            m.name = format!("Workshop item {}", m.id);
        }
    }
    let mut list: Vec<_> = items.into_values().collect();
    list.sort_by_key(|m| (!m.outdated, m.name.to_lowercase()));
    list
}
fn read_name(path: &Path, offset: usize) -> String {
    let mut bytes = vec![];
    if let Ok(f) = fs::File::open(path) {
        let _ = f.take(1040).read_to_end(&mut bytes);
    }
    bytes.get(offset..).and_then(mod_name).unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_names_and_pending_updates() {
        assert_eq!(mod_name(b"\x04\0\0\0Ark\0").unwrap(), "Ark");
        assert!(mod_name(&i32::MIN.to_le_bytes()).is_none());
        let mut items = BTreeMap::new();
        manifest(
            r#""AppWorkshop" { "WorkshopItemsInstalled" {"7" {"size" "500"}} "WorkshopItemDetails" {"7" {"manifest" "8" "latest_manifest" "9"}}}"#,
            &mut items,
        );
        assert_eq!(items[&7].bytes, 500);
        assert!(items[&7].outdated);
    }
}

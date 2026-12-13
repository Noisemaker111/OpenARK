//! Steam Workshop state for an app, as the player's local Steam client writes it:
//! subscriptions and manifest gids in `steamapps/workshop/appworkshop_<app>.acf`,
//! downloaded item trees in `steamapps/workshop/content/<app>/<id>/`, and the item
//! manifests Steam cached in `depotcache/<app>_<gid>.manifest` while downloading.
//!
//! What Steam will and will not do (measured 2026-12-12 on the Vale PC):
//! - While app 346110 is uninstalled, `logs/workshop_log.txt` loads the workshop with
//!   "(0 installed, 0 needed)": subscribed items are dropped from the download graph
//!   and stay undownloaded, silently. The same load with the app install merely
//!   present reports "(0 installed, 7 needed)". A paused app download suspends the
//!   workshop downloads with it. So Steam itself is the only fetcher that works, and
//!   only while ARK's own install is active; nothing here impersonates it.
//! - The CDN manifest endpoint (`{host}/depot/346110/manifest/<gid>`) answers 404 to
//!   anonymous requests (control check: depot 346111's current gid 404s too), so
//!   manifest bytes must come from the local depotcache copy Steam wrote. Chunk GETs
//!   are the usual unauthenticated SteamPipe form.
//! - `hcontent_file` from the public `ISteamRemoteStorage/GetPublishedFileDetails`
//!   API equals the acf `latest_manifest` gid, and its `file_size` is the item's
//!   download size; `file_url` is empty for SteamPipe-hosted items (ARK mods).

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::{Error, Result, SteamRoot, io_err, vdf::{self, Value}};

/// The Workshop depot of an app is the app id itself (346110 for ASE).
pub const WORKSHOP_DEPOT_ID: u32 = crate::ASE_APP_ID;

/// One subscribed Workshop item from `appworkshop_<app>.acf`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkshopItem {
    pub id: u64,
    /// Installed manifest gid (0 when never downloaded by this Steam client).
    pub manifest_gid: u64,
    /// Newest manifest gid Steam knows about ("latest_manifest").
    pub latest_manifest_gid: u64,
    pub time_updated: u64,
    pub latest_time_updated: u64,
    pub installed_size: u64,
    pub installed_time_updated: u64,
    pub subscribed_by: u64,
}

impl WorkshopItem {
    /// The gid whose bytes are the current item version.
    pub fn current_gid(&self) -> u64 {
        if self.latest_manifest_gid != 0 {
            self.latest_manifest_gid
        } else {
            self.manifest_gid
        }
    }

    pub fn downloaded(&self) -> bool {
        self.installed_size > 0 || self.manifest_gid != 0
    }

    pub fn outdated(&self) -> bool {
        self.manifest_gid != 0
            && self.latest_manifest_gid != 0
            && self.manifest_gid != self.latest_manifest_gid
    }
}

fn num(v: Option<&Value<'_>>) -> u64 {
    v.and_then(Value::str).and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// Parse one `appworkshop_<app>.acf` document (pure; testable offline).
pub fn parse_appworkshop(text: &str) -> Result<Vec<WorkshopItem>> {
    let doc = vdf::parse(text)?;
    let root = doc.get("AppWorkshop").unwrap_or(&doc);
    let mut items: BTreeMap<u64, WorkshopItem> = BTreeMap::new();
    if let Some(installed) = root.get("WorkshopItemsInstalled") {
        for (id, fields) in installed.children() {
            let Ok(id) = id.parse::<u64>() else { continue };
            let item = items.entry(id).or_insert_with(|| WorkshopItem { id, ..Default::default() });
            item.manifest_gid = num(fields.get("manifest"));
            item.installed_size = num(fields.get("size"));
            item.installed_time_updated = num(fields.get("timeupdated"));
        }
    }
    if let Some(details) = root.get("WorkshopItemDetails") {
        for (id, fields) in details.children() {
            let Ok(id) = id.parse::<u64>() else { continue };
            let item = items.entry(id).or_insert_with(|| WorkshopItem { id, ..Default::default() });
            // Details."manifest" is not proof of a download: only a
            // WorkshopItemsInstalled row is (it carries manifest+size).
            item.latest_manifest_gid = num(fields.get("latest_manifest"));
            item.time_updated = num(fields.get("timeupdated"));
            item.latest_time_updated = num(fields.get("latest_timeupdated"));
            item.subscribed_by = num(fields.get("subscribedby"));
        }
    }
    Ok(items.into_values().collect())
}

impl SteamRoot {
    /// `steamapps/workshop/appworkshop_<app>.acf` in whichever library holds it.
    pub fn appworkshop_path(&self, app: u32) -> Result<PathBuf> {
        let name = format!("appworkshop_{app}.acf");
        self.library_dirs()
            .into_iter()
            .map(|l| l.join("steamapps").join("workshop").join(&name))
            .find(|p| p.is_file())
            .ok_or_else(|| Error::NotFound(format!("{name} in any Steam library workshop folder")))
    }

    /// Every subscribed item for `app`, merged across libraries (installed rows win).
    pub fn workshop_items(&self, app: u32) -> Result<Vec<WorkshopItem>> {
        let name = format!("appworkshop_{app}.acf");
        let mut merged: BTreeMap<u64, WorkshopItem> = BTreeMap::new();
        let mut found = false;
        for lib in self.library_dirs() {
            let path = lib.join("steamapps").join("workshop").join(&name);
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            found = true;
            for item in parse_appworkshop(&text)? {
                merged
                    .entry(item.id)
                    .and_modify(|old| {
                        let preferred = merge_item(old, &item);
                        *old = preferred;
                    })
                    .or_insert(item);
            }
        }
        if !found {
            return Err(Error::NotFound(format!("{name} in any Steam library workshop folder")));
        }
        Ok(merged.into_values().collect())
    }

    /// `<library>/steamapps/workshop/content/<app>/<id>` when Steam downloaded the item there.
    pub fn workshop_content_dir(&self, app: u32, id: u64) -> Option<PathBuf> {
        self.library_dirs()
            .into_iter()
            .map(|l| {
                l.join("steamapps")
                    .join("workshop")
                    .join("content")
                    .join(app.to_string())
                    .join(id.to_string())
            })
            .find(|p| p.is_dir())
    }

    /// Raw `depotcache/<app>_<gid>.manifest` bytes for a Workshop item (the app id is
    /// the workshop depot id), as Steam cached them while downloading the item.
    pub fn cached_workshop_manifest(&self, app: u32, gid: u64) -> Result<Vec<u8>> {
        let path = self.path().join("depotcache").join(format!("{app}_{gid}.manifest"));
        if !path.is_file() {
            return Err(Error::NotFound(format!("cached workshop manifest {}", path.display())));
        }
        std::fs::read(&path).map_err(|e| io_err(&path, e))
    }
}

/// Prefer the row that describes more of the item: installed beats subscribed-only,
/// newer latest gid beats older.
fn merge_item(old: &WorkshopItem, new: &WorkshopItem) -> WorkshopItem {
    let score = |i: &WorkshopItem| {
        (
            i.downloaded() as u8 * 2 + (i.latest_manifest_gid != 0) as u8,
            i.latest_time_updated.max(i.time_updated),
            i.installed_time_updated,
        )
    };
    if score(new) > score(old) {
        let mut out = new.clone();
        if out.manifest_gid == 0 {
            out.manifest_gid = old.manifest_gid;
        }
        if out.installed_size == 0 {
            out.installed_size = old.installed_size;
        }
        out
    } else {
        let mut out = old.clone();
        if out.latest_manifest_gid == 0 {
            out.latest_manifest_gid = new.latest_manifest_gid;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shaped like the real 346110 acf (7 subscribed items, none downloaded).
    const REAL_ACF: &str = r#""AppWorkshop"
{
	"appid"		"346110"
	"SizeOnDisk"		"0"
	"WorkshopItemsInstalled"
	{
	}
	"WorkshopItemDetails"
	{
		"562231559"
		{
			"manifest"		"2695186346546327458"
			"timeupdated"		"1449190404"
			"subscribedby"		"130483399"
			"latest_timeupdated"		"1449190404"
			"latest_manifest"		"2695186346546327458"
		}
		"2863707757"
		{
			"manifest"		"5976860394001611684"
			"timeupdated"		"1676474458"
			"latest_timeupdated"		"1676474458"
			"latest_manifest"		"5976860394001611684"
		}
	}
}
"#;

    #[test]
    fn parses_subscribed_items_without_downloads() {
        let items = parse_appworkshop(REAL_ACF).unwrap();
        assert_eq!(items.len(), 2);
        let first = &items[0];
        assert_eq!(first.id, 562_231_559);
        assert_eq!(first.current_gid(), 2_695_186_346_546_327_458);
        assert_eq!(first.subscribed_by, 130_483_399);
        assert!(!first.downloaded() && !first.outdated());
    }

    #[test]
    fn installed_rows_merge_with_details_and_flag_outdated() {
        let text = r#""AppWorkshop" {
	"appid" "346110"
	"WorkshopItemsInstalled" { "7" { "size" "500" "timeupdated" "42" "manifest" "8" } }
	"WorkshopItemDetails" { "7" { "manifest" "8" "latest_manifest" "9" "timeupdated" "40" "latest_timeupdated" "50" } }
}"#;
        let items = parse_appworkshop(text).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].installed_size, 500);
        assert_eq!(items[0].installed_time_updated, 42);
        assert!(items[0].downloaded() && items[0].outdated());
        assert_eq!(items[0].current_gid(), 9);
    }

    #[test]
    fn finds_items_content_and_manifests_across_libraries() {
        let dir = std::env::temp_dir().join(format!(
            "steam-content-workshop-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let lib2 = dir.join("lib2");
        std::fs::create_dir_all(dir.join("steamapps/workshop")).unwrap();
        std::fs::create_dir_all(dir.join("depotcache")).unwrap();
        std::fs::create_dir_all(lib2.join("steamapps/workshop/content/346110/562231559/WindowsNoEditor")).unwrap();
        std::fs::write(dir.join("steamapps/libraryfolders.vdf"), format!(
            "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{}\" }} }}",
            dir.display().to_string().replace('\\', "\\\\"),
            lib2.display().to_string().replace('\\', "\\\\")
        )).unwrap();
        std::fs::write(dir.join("steamapps/workshop/appworkshop_346110.acf"), REAL_ACF).unwrap();
        std::fs::write(dir.join("depotcache/346110_2695186346546327458.manifest"), b"bytes").unwrap();
        let steam = SteamRoot::at(&dir);
        assert!(steam.appworkshop_path(346110).unwrap().is_file());
        assert_eq!(steam.workshop_items(346110).unwrap().len(), 2);
        assert_eq!(
            steam.workshop_content_dir(346110, 562_231_559).unwrap(),
            lib2.join("steamapps/workshop/content/346110/562231559")
        );
        assert!(steam.workshop_content_dir(346110, 1).is_none());
        assert_eq!(steam.cached_workshop_manifest(346110, 2_695_186_346_546_327_458).unwrap(), b"bytes");
        assert!(merge_item(
            &WorkshopItem { id: 1, latest_manifest_gid: 5, ..Default::default() },
            &WorkshopItem { id: 1, ..Default::default() }
        ).latest_manifest_gid == 5);
        let _ = std::fs::remove_dir_all(dir);
    }
}

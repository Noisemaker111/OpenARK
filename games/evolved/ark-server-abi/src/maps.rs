//! Every official ASE map in one typed table: the name the server loads, the client DLC app, where
//! the server keeps its content, whether the live cluster runs it and whether a testmap can host it.
//!
//! Workers dug through rig.ts, testmap-lease.ts, panel provision.rs and Steam manifests to learn
//! this (F9, ~5 min). Measured Dec 14 2026 on the game host: the dedicated server app (376030,
//! depot 376031) ships every map below; the official "mod" maps live under
//! `ShooterGame/Content/Mods/<dir>` (no numeric `.mod` id: they are not Workshop items, so
//! `?GameModIds` never names them), the story maps under `Content/Maps/`. The live cluster runs the
//! maps in `/srv/ark/maps/` (panel `DEFAULT_MAPS`). `ark testmap up <name> --map <Map>` (panel
//! `resolve_map`) takes any map in the panel's `MAPS`, which is this table minus Aquatica.
//! Client side: base game app 346110 (depot 346111) boots every map with Tiny streaming; a DLC map
//! needs its DLC app (`dlc_app`) owned. Other copies (keep in step until they read this one):
//! `ark-render/crates/panel/src/config.rs` `MAPS` (port order) and
//! `ark-render/crates/ark-stream/src/maps.rs` `ALL_13_MAPS` (client paths).

/// One official map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AseMap {
    /// Map package the server loads and `openark vps` verbs take (`TheIsland`, `Aberration_P`).
    pub package: &'static str,
    pub display: &'static str,
    /// Steam DLC app id a client must own (`None`: base game).
    pub dlc_app: Option<u32>,
    /// Server content folder under `ShooterGame/Content/` on the host.
    pub server_dir: &'static str,
    /// Runs on the live cluster (`/srv/ark/maps/<package>`, Dec 14 2026).
    pub on_cluster: bool,
    /// `ark testmap up --map <package>` accepts it (panel `MAPS`).
    pub testmap: bool,
}

const fn m(package: &'static str, display: &'static str, dlc_app: Option<u32>, server_dir: &'static str, on_cluster: bool, testmap: bool) -> AseMap {
    AseMap { package, display, dlc_app, server_dir, on_cluster, testmap }
}

/// In the panel's port order (a map's index fixes its ports), Aquatica last.
pub const ASE_MAPS: &[AseMap] = &[
    m("TheIsland", "The Island", None, "Maps/TheIslandSubMaps", true, true),
    m("TheCenter", "The Center", Some(473_850), "Mods/TheCenter", false, true),
    m("ScorchedEarth_P", "Scorched Earth", Some(512_540), "Maps/ScorchedEarth", false, true),
    m("Ragnarok", "Ragnarok", Some(642_250), "Mods/Ragnarok", true, true),
    m("Aberration_P", "Aberration", Some(708_770), "Maps/Aberration", true, true),
    m("Extinction", "Extinction", Some(887_380), "Maps/Extinction", true, true),
    m("Valguero_P", "Valguero", Some(1_100_810), "Mods/Valguero", false, true),
    m("Genesis", "Genesis Part 1", Some(1_112_810), "Maps/Genesis", true, true),
    m("CrystalIsles", "Crystal Isles", Some(1_270_830), "Mods/CrystalIsles", false, true),
    m("Gen2", "Genesis Part 2", Some(1_113_410), "Maps/Genesis2", true, true),
    m("LostIsland", "Lost Island", Some(1_691_800), "Mods/LostIsland", false, true),
    m("Fjordur", "Fjordur", Some(1_887_560), "Mods/FjordurOfficial", false, true),
    m("Aquatica", "Aquatica", Some(3_537_070), "", false, false),
];

/// The map for a package name or display name, any case (`theisland`, `The Island`).
pub fn find_map(name: &str) -> Option<&'static AseMap> {
    let n = name.trim();
    ASE_MAPS.iter().find(|m| m.package.eq_ignore_ascii_case(n) || m.display.eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cluster_maps_match_the_host_and_every_cluster_map_can_be_a_testmap() {
        let live: Vec<_> = ASE_MAPS.iter().filter(|m| m.on_cluster).map(|m| m.package).collect();
        assert_eq!(live, ["TheIsland", "Ragnarok", "Aberration_P", "Extinction", "Genesis", "Gen2"]);
        assert!(ASE_MAPS.iter().filter(|m| m.on_cluster).all(|m| m.testmap));
        assert_eq!(ASE_MAPS.iter().filter(|m| m.testmap).count(), 12, "panel MAPS has 12 entries");
    }

    #[test]
    fn mod_maps_live_under_content_mods_and_only_the_island_is_base_game() {
        for m in ASE_MAPS.iter().filter(|m| m.testmap) {
            assert!(m.server_dir.starts_with("Maps/") || m.server_dir.starts_with("Mods/"), "{}", m.package);
        }
        assert_eq!(ASE_MAPS.iter().filter(|m| m.dlc_app.is_none()).count(), 1);
        assert_eq!(find_map("the island").map(|m| m.package), Some("TheIsland"));
        assert_eq!(find_map("aberration_p").map(|m| m.dlc_app), Some(Some(708_770)));
        assert!(find_map("Nowhere").is_none());
    }
}

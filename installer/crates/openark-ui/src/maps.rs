//! ARK maps: display names and the official Steam screenshot shown for each.
//!
//! Pictures are Studio Wildcard's store screenshots, fetched by the app from
//! Steam's public CDN at runtime and cached on the player's PC; none ship in
//! the repo or the exe.

pub struct Map {
    /// Name a server reports (`A2S_INFO`).
    pub id: &'static str,
    pub name: &'static str,
    /// `<steam app id>/<screenshot file without size suffix>`.
    pub shot: &'static str,
}

macro_rules! map {
    ($id:literal, $name:literal, $shot:literal) => {
        Map { id: $id, name: $name, shot: $shot }
    };
}

pub const MAPS: &[Map] = &[
    map!("TheIsland", "The Island", "346110/ss_1a7f5508e5384a759ccc83fa484db04513213698"),
    map!("ScorchedEarth_P", "Scorched Earth", "512540/ss_da2fafbc21fb9bea765b56a441d6eca61160147b"),
    map!("Aberration_P", "Aberration", "708770/ss_77fea5ed5d217d43f9348a6d33f39bdc402edf9d"),
    map!("Extinction", "Extinction", "887380/ss_1ec990f55089299b3dfd087bb6128a667d741925"),
    map!("Genesis", "Genesis", "1113410/ss_c9f039a55e8d70bebcd9b0ed726da99d56a94fcc"),
    map!("Gen2", "Genesis Part 2", "1113410/ss_7398cefedc3a4d135cbbe863538f51cf1ba29add"),
    map!("TheCenter", "The Center", "473850/ss_f13c4990d4609d3fc89174f71858835a9f09aaa3"),
    map!("Ragnarok", "Ragnarok", "642250/ss_5c8cd820436e6d0fd078441441ee7fcef27e6bc3"),
    map!("Valguero_P", "Valguero", "1100810/ss_82ee00007d8958775510f9ef621c09c77212272a"),
    map!("CrystalIsles", "Crystal Isles", "1270830/ss_7aa3a74684a0468d779b943da4eb329fdc879f2c"),
    map!("LostIsland", "Lost Island", "1691800/ss_fc1234a73f8771dc9b55a974b17f3710050b346d"),
    map!("Fjordur", "Fjordur", "1887560/ss_ef07d941b0397530bf5d5aa994407edacde674be"),
];

pub fn find(id: &str) -> Option<&'static Map> {
    let id = id.trim_end_matches('_');
    MAPS.iter().find(|m| {
        m.id.eq_ignore_ascii_case(id)
            || m.name.eq_ignore_ascii_case(id)
            || m.id.strip_suffix("_P").is_some_and(|s| s.eq_ignore_ascii_case(id))
            || (m.id == "Gen2" && id.eq_ignore_ascii_case("Genesis 2"))
    })
}

/// Display name for a reported map; modded maps show their own name, tidied.
pub fn display(id: &str) -> String {
    if let Some(m) = find(id) {
        return m.name.to_string();
    }
    let tidy = id.trim_end_matches('_').trim_end_matches("_P").replace('_', " ").trim().to_string();
    if tidy.is_empty() { "Unknown map".into() } else { tidy }
}

/// Art key and CDN URL for a map's picture. `wide` picks the full-screen size.
/// Modded maps borrow nothing: they get no picture rather than a wrong one.
pub fn art(id: &str, wide: bool) -> Option<(String, String)> {
    let m = find(id)?;
    let (app, file) = m.shot.split_once('/')?;
    let size = if wide { "1920x1080" } else { "600x338" };
    Some((
        art_key(m.id, wide),
        format!("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{app}/{file}.{size}.jpg"),
    ))
}

pub fn art_key(map_id: &str, wide: bool) -> String {
    let id = find(map_id).map_or(map_id, |m| m.id);
    format!("map-{id}-{}", if wide { "wide" } else { "thumb" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_names_find_their_map() {
        assert_eq!(display("TheIsland"), "The Island");
        assert_eq!(display("aberration"), "Aberration");
        assert_eq!(display("Gen2"), "Genesis Part 2");
        assert_eq!(display("Genesis 2"), "Genesis Part 2");
        assert_eq!(display("Svartalfheim_P"), "Svartalfheim");
        assert_eq!(display(""), "Unknown map");
        assert!(art("Svartalfheim", true).is_none(), "modded map must not borrow another map's picture");
        let (key, url) = art("ScorchedEarth_P", false).unwrap();
        assert_eq!(key, "map-ScorchedEarth_P-thumb");
        assert!(url.ends_with(".600x338.jpg") && url.starts_with("https://shared.fastly.steamstatic.com/"));
    }
}

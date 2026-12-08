//! Pure-Rust server filter, DLC map classifier, version parser, natural compare, and 8-mode sorter.
use super::*;

/// Parses IPv4 address (host byte order) and connection port from `(host, port)`.
/// `host` may be `"1.2.3.4"` or `"1.2.3.4:7777"`. Matches `FInternetAddrBSD::SetIp`
/// + `GetPort` semantics while also honoring an explicit `port` string when `host`
/// has no `:port` suffix.
pub(crate) fn parse_host_port(host: &str, port: &str) -> Option<(u32, u16)> {
    let trimmed = host.trim();
    let (ip_part, inline_port) = match trimmed.split_once(':') {
        Some((ip, p)) => (ip.trim(), Some(p.trim())),
        None => (trimmed, None),
    };
    let mut octets = [0u8; 4];
    let mut count = 0usize;
    for part in ip_part.split('.') {
        if count >= 4 {
            return None;
        }
        octets[count] = part.parse::<u8>().ok()?;
        count += 1;
    }
    if count != 4 {
        return None;
    }
    let ip_host = u32::from_be_bytes(octets);
    let conn_port = inline_port
        .and_then(|p| p.parse::<u16>().ok())
        .or_else(|| port.trim().parse::<u16>().ok())
        .unwrap_or(0);
    Some((ip_host, conn_port))
}

/// Exact stock map-prefix filter (`UUI_ListSessions::OnFoundSession` / `RefreshSlotButtons`).
/// Known prefixes map to DLC codes 1..=14. Unknown/custom mod maps return `None` and
/// PASS for all `dlc_type` values (matching ARK's exact behavior).
pub(crate) fn classify_map_dlc(map_name: &str) -> Option<i32> {
    let lower = map_name.to_ascii_lowercase();
    const PREFIXES: [(&str, i32); 14] = [
        ("theisland", 1),
        ("thecenter", 2),
        ("ragnarok", 3),
        ("lostisland", 4),
        ("fjordur", 5),
        ("crystalisles", 6),
        ("valguero", 7),
        ("scorchedearth", 8),
        ("aberration", 9),
        ("extinction", 10),
        ("genesis", 11),
        ("gen2", 12),
        ("pgark", 13),
        ("aquatica", 14),
    ];
    for (prefix, code) in PREFIXES {
        if lower.starts_with(prefix) {
            return Some(code);
        }
    }
    None
}

pub(crate) fn passes_map_filter(map_name: &str, dlc_type: i32) -> bool {
    if dlc_type == 0 {
        return true;
    }
    match classify_map_dlc(map_name) {
        Some(code) => code == dlc_type,
        None => true,
    }
}

pub(crate) fn passes_gamemode_filter(is_pve: bool, gamemode_type: i32) -> bool {
    match gamemode_type {
        1 => !is_pve,
        2 => is_pve,
        _ => true,
    }
}

/// Exact stock version suffix parser (`AddSessionEntry` at `0x0155e23c`..`0x0155ed2a`).
/// Input: `"Noisemakerjon - TheIsland - (v361.8)"`, `lobby_build_id`.
/// Returns `(display_name, build_str, major_build)`.
pub(crate) fn parse_session_version(game_name: &str, lobby_build_id: i32) -> (String, String, i32) {
    if game_name.ends_with(')') {
        if let Some(pos) = game_name.rfind(" - (v") {
            if pos + 7 < game_name.len() {
                let ver = &game_name[pos + 5..game_name.len() - 1];
                let mut parts = ver.split('.');
                if let (Some(p0), Some(p1), None) = (parts.next(), parts.next(), parts.next()) {
                    if !p0.is_empty()
                        && !p1.is_empty()
                        && p0.bytes().all(|b| b.is_ascii_digit())
                        && p1.bytes().all(|b| b.is_ascii_digit())
                    {
                        if let Ok(major) = p0.parse::<i32>() {
                            return (game_name[..pos].to_string(), ver.to_string(), major);
                        }
                    }
                }
            }
        }
    }
    if lobby_build_id > 0 {
        return (game_name.to_string(), lobby_build_id.to_string(), lobby_build_id);
    }
    (game_name.to_string(), String::new(), 0)
}

/// ASCII case-insensitive substring check without allocating.
pub(crate) fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Natural string-number comparison matching ARK's `CustomStringNumberCompare`
/// (case-insensitive ASCII text, numeric comparison on embedded digit runs).
pub(crate) fn natural_compare(a: &str, b: &str) -> CmpOrdering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let mut ai = i;
            while ai < ab.len() && ab[ai] == b'0' {
                ai += 1;
            }
            let mut a_end = ai;
            while a_end < ab.len() && ab[a_end].is_ascii_digit() {
                a_end += 1;
            }
            let mut bj = j;
            while bj < bb.len() && bb[bj] == b'0' {
                bj += 1;
            }
            let mut b_end = bj;
            while b_end < bb.len() && bb[b_end].is_ascii_digit() {
                b_end += 1;
            }
            let a_sig = &ab[ai..a_end];
            let b_sig = &bb[bj..b_end];
            match a_sig.len().cmp(&b_sig.len()).then_with(|| a_sig.cmp(b_sig)) {
                CmpOrdering::Equal => {
                    // Preserve deterministic tie-break on leading zero count only after suffix
                    i = a_end;
                    j = b_end;
                }
                ord => return ord,
            }
        } else {
            let ca = ab[i].to_ascii_lowercase();
            let cb = bb[j].to_ascii_lowercase();
            match ca.cmp(&cb) {
                CmpOrdering::Equal => {
                    i += 1;
                    j += 1;
                }
                ord => return ord,
            }
        }
    }
    ab.len().cmp(&bb.len())
}

/// Compact representation of a filtered row ready for sorting and UI materialization.
#[derive(Clone, Debug)]
pub(crate) struct RowSpec {
    pub raw_idx: usize,
    pub display_name: String,
    pub build_str: String,
    pub map_name: String,
    pub day_time: String,
    pub unique_id: String,
    pub num_players: i32,
    pub max_players: i32,
    pub ping: i32,
    pub tc_id: u64,
    pub is_fav: bool,
    pub is_last_played: bool,
    pub is_pinned: bool,
    pub is_official_row: bool,
    pub has_password: bool,
    pub identifier: [u8; 16],
}

/// Exact comparator matching all 8 stock `SortList` comparators verified in `ShooterGame.exe`:
/// - `is_last_played == true` is ALWAYS pinned first regardless of `sort_asc`.
/// - then our own servers (`is_pinned`), then everything else.
/// - `sort_type == 0` (Name): `sort_asc=true` -> ascending, `false` -> descending.
/// - `sort_type == 1` (Players): non-TC (`tc_id == 0`) BEFORE TC (`tc_id != 0`), then
///   **`sort_asc=true` -> DESCENDING (fullest first)**, `false` -> ASCENDING (verified at
///   `0x01556a70` vs `0x01556b20`!).
/// - `sort_type == 2` (Ping): non-TC BEFORE TC, then `sort_asc=true` -> ascending (lowest
///   ping first), `false` -> descending.
/// - `sort_type == 3` (Day): `sort_asc=true` -> natural ascending, `false` -> descending.
pub(crate) fn compare_rows(a: &RowSpec, b: &RowSpec, sort_type: i32, sort_asc: bool) -> CmpOrdering {
    match (a.is_last_played, b.is_last_played) {
        (true, false) => return CmpOrdering::Less,
        (false, true) => return CmpOrdering::Greater,
        _ => {}
    }
    match (a.is_pinned, b.is_pinned) {
        (true, false) => return CmpOrdering::Less,
        (false, true) => return CmpOrdering::Greater,
        _ => {}
    }
    let ord = match sort_type {
        1 => {
            let tc_ord = (a.tc_id != 0).cmp(&(b.tc_id != 0));
            if tc_ord != CmpOrdering::Equal {
                return tc_ord;
            }
            if sort_asc {
                b.num_players.cmp(&a.num_players)
            } else {
                a.num_players.cmp(&b.num_players)
            }
        }
        2 => {
            let tc_ord = (a.tc_id != 0).cmp(&(b.tc_id != 0));
            if tc_ord != CmpOrdering::Equal {
                return tc_ord;
            }
            if sort_asc {
                a.ping.cmp(&b.ping)
            } else {
                b.ping.cmp(&a.ping)
            }
        }
        3 => {
            let c = natural_compare(&a.day_time, &b.day_time);
            if sort_asc { c } else { c.reverse() }
        }
        _ => {
            let c = natural_compare(&a.display_name, &b.display_name);
            if sort_asc { c } else { c.reverse() }
        }
    };
    ord.then_with(|| a.raw_idx.cmp(&b.raw_idx))
}

#[derive(Clone, Debug)]
pub(crate) struct FilterParams<'a> {
    pub search_type: i32,
    pub dlc_type: i32,
    pub gamemode_type: i32,
    pub show_protected: bool,
    pub search_text: &'a str,
    pub client_build_id: i32,
    pub show_hidden_servers: bool,
    pub official_ips: Option<&'a HashSet<String>>,
    pub last_joined_name: Option<&'a str>,
    /// Our own server host: its servers are listed first and never hidden for having a password.
    pub pinned_host: Option<&'a str>,
}

/// What a session that passes the filters shows as.
#[derive(Debug, PartialEq)]
pub(crate) struct Passed {
    pub display_name: String,
    pub build_str: String,
    pub unique_id: String,
    pub is_last_played: bool,
    pub is_pinned: bool,
}

/// Evaluates whether one session passes all active browser filters and computes how it shows.
#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_session_fields(
    params: &FilterParams<'_>,
    raw_game_name: &str,
    map_name: &str,
    host_addr: &str,
    host_addr_with_port: &str,
    session_id: &str,
    is_official_flag: bool,
    is_legacy: bool,
    has_password: bool,
    is_pve: bool,
    lobby_build_id: i32,
) -> Option<Passed> {
    let is_pinned = params.pinned_host.is_some_and(|h| h == host_addr);
    // 1. Official / Official Legacy flags
    if params.search_type == 0 && is_official_flag && is_legacy {
        return None;
    }
    if params.search_type == 8 && !is_legacy {
        return None;
    }
    // 2. Game mode (PvP / PvE) and Map/DLC prefix
    if !passes_gamemode_filter(is_pve, params.gamemode_type) {
        return None;
    }
    if !passes_map_filter(map_name, params.dlc_type) {
        return None;
    }
    // 3. Search box substring against raw GameName (matches stock AddSessionEntry)
    if !params.search_text.is_empty() && !contains_ascii_ci(raw_game_name, params.search_text) {
        return None;
    }
    // 4. Version / major build match
    let (display_name, build_str, major_build) = parse_session_version(raw_game_name, lobby_build_id);
    if major_build != 0 && params.client_build_id != 0 && major_build != params.client_build_id {
        return None;
    }
    // 5. Password Protected checkbox (only active on Unofficial=1 and Unofficial PC=7);
    //    our own servers all have a join password and show either way.
    if (params.search_type == 1 || params.search_type == 7) && !is_pinned {
        if params.show_protected && !has_password {
            return None;
        }
        if !params.show_protected && has_password {
            return None;
        }
    }
    // 6. Official IP whitelist (only when search_type == 0)
    if params.search_type == 0 {
        if let Some(ips) = params.official_ips {
            if !ips.contains(host_addr) {
                return None;
            }
        }
    }
    // 7. "OfficialHidden" filter
    if !params.show_hidden_servers && display_name.eq_ignore_ascii_case("OfficialHidden") {
        return None;
    }
    // 8. Unique dedupe key (SessionId for Non-Dedicated=6, else HostAddrWithPort)
    let unique_id = if params.search_type == 6 {
        session_id.to_string()
    } else {
        host_addr_with_port.to_string()
    };
    let is_last_played = params
        .last_joined_name
        .is_some_and(|last| !last.is_empty() && display_name == last);
    Some(Passed { display_name, build_str, unique_id, is_last_played, is_pinned })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_host_port_handles_plain_and_colon_formats() {
        assert_eq!(parse_host_port("192.168.1.42:7777", ""), Some((0xC0A8012A, 7777)));
        assert_eq!(parse_host_port("192.168.1.42:7777", "7778"), Some((0xC0A8012A, 7777)));
        assert_eq!(parse_host_port("10.0.0.1", "27015"), Some((0x0A000001, 27015)));
        assert_eq!(parse_host_port("127.0.0.1", ""), Some((0x7F000001, 0)));
        assert_eq!(parse_host_port("bad.ip", "7777"), None);
        assert_eq!(parse_host_port("999.0.0.1:7777", ""), None);
    }

    #[test]
    fn search_text_becomes_a_steam_name_match() {
        assert_eq!(name_match_value("  Noisemakerjon "), Some("*Noisemakerjon*".to_string()));
        assert_eq!(name_match_value("a\\b*c"), Some("*abc*".to_string()));
        assert_eq!(name_match_value("   "), None);
    }

    #[test]
    fn search_asks_for_what_the_list_will_show() {
        assert_eq!(expected_shown(0, 0, 60, 0, 0, 0), 60.0);
        let est_half = expected_shown(100, 200, 300, 0, 0, 0);
        assert!(est_half > 140.0 && est_half < 160.0, "est_half={est_half}");
        assert!(expected_shown(100, 200, 400, 0, 0, 0) > est_half);
        let est_asking = expected_shown(99, 99, 99, 0, 30, 299);
        assert!(est_asking > 105.0 && est_asking < 115.0, "est_asking={est_asking}");
        assert!(pass_rate(0, 5000) > 0.0);
    }

    #[test]
    fn map_filter_matches_all_14_dlc_maps_and_passes_custom_mod_maps() {
        assert_eq!(classify_map_dlc("TheIsland"), Some(1));
        assert_eq!(classify_map_dlc("TheCenter"), Some(2));
        assert_eq!(classify_map_dlc("Ragnarok"), Some(3));
        assert_eq!(classify_map_dlc("LostIsland"), Some(4));
        assert_eq!(classify_map_dlc("Fjordur"), Some(5));
        assert_eq!(classify_map_dlc("CrystalIsles"), Some(6));
        assert_eq!(classify_map_dlc("Valguero_P"), Some(7));
        assert_eq!(classify_map_dlc("ScorchedEarth_P"), Some(8));
        assert_eq!(classify_map_dlc("Aberration_P"), Some(9));
        assert_eq!(classify_map_dlc("Extinction"), Some(10));
        assert_eq!(classify_map_dlc("Genesis"), Some(11));
        assert_eq!(classify_map_dlc("Gen2"), Some(12));
        assert_eq!(classify_map_dlc("PGARK1"), Some(13));
        assert_eq!(classify_map_dlc("Aquatica"), Some(14));
        assert_eq!(classify_map_dlc("Caballus_P"), None);

        assert!(passes_map_filter("TheIsland", 0));
        assert!(passes_map_filter("TheIsland", 1));
        assert!(!passes_map_filter("TheIsland", 3));
        // Custom mod maps pass every DLC filter in stock ARK.
        assert!(passes_map_filter("Caballus_P", 0));
        assert!(passes_map_filter("Caballus_P", 3));
    }

    #[test]
    fn version_parser_strips_noisemakerjon_suffix_and_extracts_major_build() {
        let (name, ver, major) = parse_session_version("Noisemakerjon - TheIsland - (v361.8)", 0);
        assert_eq!(name, "Noisemakerjon - TheIsland");
        assert_eq!(ver, "361.8");
        assert_eq!(major, 361);

        let (name2, ver2, major2) = parse_session_version("Noisemakerjon - Ragnarok", 361);
        assert_eq!(name2, "Noisemakerjon - Ragnarok");
        assert_eq!(ver2, "361");
        assert_eq!(major2, 361);

        let (name3, ver3, major3) = parse_session_version("BadSuffix - (vabc.1)", 0);
        assert_eq!(name3, "BadSuffix - (vabc.1)");
        assert_eq!(ver3, "");
        assert_eq!(major3, 0);
    }

    #[test]
    fn natural_compare_sorts_server_numbers_and_days_naturally() {
        assert_eq!(natural_compare("Server 2", "Server 10"), CmpOrdering::Less);
        assert_eq!(natural_compare("Day 99", "Day 100"), CmpOrdering::Less);
        assert_eq!(natural_compare("noisemakerjon", "NOISEMAKERJON"), CmpOrdering::Equal);
        assert_eq!(natural_compare("Alpha 02", "Alpha 10"), CmpOrdering::Less);
    }

    fn mk_row(idx: usize, name: &str, players: i32, ping: i32, day: &str, tc: u64, last: bool) -> RowSpec {
        RowSpec {
            raw_idx: idx,
            display_name: name.to_string(),
            build_str: "361.8".to_string(),
            map_name: "TheIsland".to_string(),
            day_time: day.to_string(),
            unique_id: format!("1.2.3.{idx}:7777"),
            num_players: players,
            max_players: 70,
            ping,
            tc_id: tc,
            is_fav: false,
            is_last_played: last,
            is_pinned: false,
            is_official_row: false,
            has_password: false,
            identifier: [idx as u8; 16],
        }
    }

    #[test]
    fn sort_comparators_match_all_8_modes_plus_last_played_and_tc() {
        let rows = [
            mk_row(0, "Server 10", 5, 40, "100", 0, false),
            mk_row(1, "Server 2", 25, 80, "20", 0, false),
            mk_row(2, "LastPlayed", 1, 200, "5", 999, true),
            mk_row(3, "TCServer", 50, 10, "300", 12345, false),
        ];

        // LastPlayed is ALWAYS index 0 regardless of sort_type / sort_asc
        for sort_type in 0..=3 {
            for sort_asc in [true, false] {
                let mut v = rows.to_vec();
                v.sort_unstable_by(|a, b| compare_rows(a, b, sort_type, sort_asc));
                assert_eq!(v[0].display_name, "LastPlayed", "type={sort_type} asc={sort_asc}");
            }
        }

        // Our servers come right after last-played in every sort.
        let mut with_ours = rows.to_vec();
        with_ours[3].is_pinned = true;
        for sort_type in 0..=3 {
            for sort_asc in [true, false] {
                let mut v = with_ours.clone();
                v.sort_unstable_by(|a, b| compare_rows(a, b, sort_type, sort_asc));
                assert_eq!(v[1].display_name, "TCServer", "type={sort_type} asc={sort_asc}");
            }
        }

        // Players (type=1): non-TC before TC, sort_asc=true => FULLEST first (25, 5, then TC 50)
        let mut p_asc = rows.to_vec();
        p_asc.sort_unstable_by(|a, b| compare_rows(a, b, 1, true));
        assert_eq!(
            p_asc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 2", "Server 10", "TCServer"]
        );

        // Players (type=1): sort_asc=false => EMPTIEST first (5, 25, then TC 50)
        let mut p_desc = rows.to_vec();
        p_desc.sort_unstable_by(|a, b| compare_rows(a, b, 1, false));
        assert_eq!(
            p_desc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 10", "Server 2", "TCServer"]
        );

        // Ping (type=2): non-TC before TC, sort_asc=true => LOWEST ping first (40, 80, then TC 10)
        let mut ping_asc = rows.to_vec();
        ping_asc.sort_unstable_by(|a, b| compare_rows(a, b, 2, true));
        assert_eq!(
            ping_asc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 10", "Server 2", "TCServer"]
        );

        // Name (type=0): natural ascending (Server 2, Server 10, TCServer)
        let mut name_asc = rows.to_vec();
        name_asc.sort_unstable_by(|a, b| compare_rows(a, b, 0, true));
        assert_eq!(
            name_asc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 2", "Server 10", "TCServer"]
        );

        // Day (type=3): natural descending (300, 100, 20)
        let mut day_desc = rows.to_vec();
        day_desc.sort_unstable_by(|a, b| compare_rows(a, b, 3, false));
        assert_eq!(
            day_desc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "TCServer", "Server 10", "Server 2"]
        );
    }

    #[test]
    fn filter_passes_noisemakerjon_passworded_unofficial_server() {
        let params = FilterParams {
            search_type: 1, // Unofficial
            dlc_type: 1,    // TheIsland
            gamemode_type: 2, // PvE
            show_protected: true,
            search_text: "noisemaker",
            client_build_id: 361,
            show_hidden_servers: false,
            official_ips: None,
            last_joined_name: Some("Noisemakerjon - TheIsland"),
            pinned_host: None,
        };
        let res = filter_session_fields(
            &params,
            "Noisemakerjon - TheIsland - (v361.8)",
            "TheIsland",
            "1.2.3.4",
            "1.2.3.4:7777",
            "sess1",
            false,
            false,
            true,
            true,
            361,
        );
        let p = res.expect("server should pass");
        assert_eq!(p.display_name, "Noisemakerjon - TheIsland");
        assert_eq!(p.build_str, "361.8");
        assert_eq!(p.unique_id, "1.2.3.4:7777");
        assert!(p.is_last_played);
        assert!(!p.is_pinned);

        // Same server rejected when Show Password Protected is unchecked on Unofficial tab
        let mut p2 = params.clone();
        p2.show_protected = false;
        assert!(
            filter_session_fields(
                &p2,
                "Noisemakerjon - TheIsland - (v361.8)",
                "TheIsland",
                "1.2.3.4",
                "1.2.3.4:7777",
                "sess1",
                false,
                false,
                true,
                true,
                361,
            )
            .is_none()
        );

        // Our own host's servers show with the checkbox unticked, and are marked to go on top.
        let mut ours = p2.clone();
        ours.pinned_host = Some("1.2.3.4");
        let pinned = filter_session_fields(
            &ours,
            "Noisemakerjon - TheIsland - (v361.8)",
            "TheIsland",
            "1.2.3.4",
            "1.2.3.4:7777",
            "sess1",
            false,
            false,
            true,
            true,
            361,
        )
        .expect("our server shows without ticking Password Protected");
        assert!(pinned.is_pinned);

        // On Favorites tab (search_type=3), password checkbox does NOT filter out passworded servers
        let mut p3 = p2;
        p3.search_type = 3;
        assert!(
            filter_session_fields(
                &p3,
                "Noisemakerjon - TheIsland - (v361.8)",
                "TheIsland",
                "1.2.3.4",
                "1.2.3.4:7777",
                "sess1",
                false,
                false,
                true,
                true,
                361,
            )
            .is_some()
        );
    }
}

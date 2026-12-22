//! Launch the installed Steam client. Store preferences, never server passwords.
use crate::vdf::{VdfDoc, VdfValue};
use serde::{Deserialize, Serialize};
use std::{fs, net::SocketAddrV4, path::Path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub address: String,
    pub query: u16,
    pub map: String,
    pub last_played: u64,
}

pub fn cluster() -> Vec<Server> {
    [
        ("The Island", 7777, 27015),
        ("Ragnarok", 7783, 27018),
        ("Aberration", 7785, 27019),
        ("Extinction", 7787, 27020),
        ("Genesis", 7791, 27022),
        ("Genesis 2", 7795, 27024),
    ]
    .into_iter()
    .map(|(map, port, query)| Server {
        name: "Noisemakerjon".into(),
        map: map.into(),
        last_played: 0,
        address: format!("play.ark.noisemakerjon.com:{port}"),
        query,
    })
    .collect()
}

#[derive(Serialize, Deserialize, Clone, Copy)]
pub struct Preferences {
    #[serde(default)]
    pub tiny_install: bool,
    pub skip_intro: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            tiny_install: false,
            skip_intro: true,
        }
    }
}

pub fn launch_args(prefs: Preferences, server: Option<&Server>) -> Vec<String> {
    let mut args = vec!["-NoBattlEye".into()];
    if prefs.skip_intro {
        args.push("-nosplash".into());
    }
    if let Some(s) = server {
        args.push(format!("-arkjoin={}", s.address));
        args.push(format!("-arkqport={}", s.query));
    }
    args
}
impl Server {
    pub fn key(&self) -> String {
        format!("{}|{}", self.address, self.query)
    }
    pub fn is_cluster(&self) -> bool {
        cluster()
            .iter()
            .any(|s| s.address == self.address && s.query == self.query)
    }
}

fn records(items: &[(String, VdfValue)], out: &mut Vec<(u64, Server)>, require_last_played: bool) {
    for (_, item) in items {
        let VdfValue::Map(fields) = item else { continue };
        let value = |field: &str| {
            fields
                .iter()
                .find_map(|(k, v)| match v {
                    VdfValue::Str(s) if k.eq_ignore_ascii_case(field) => Some(s.as_str()),
                    _ => None,
                })
                .unwrap_or("")
        };
        if value("appid") != "346110" {
            continue;
        }
        let Ok(addr) = value("address").parse::<SocketAddrV4>() else {
            continue;
        };
        // History entries must have actually been played. Steam favorites are
        // starred by hand, so their LastPlayed may be zero or missing entirely.
        let time = value("LastPlayed").parse::<u64>().unwrap_or(0);
        if (require_last_played && time == 0) || addr.port() == 0 {
            continue;
        }
        let name: String = value("name").chars().filter(|c| !c.is_control()).take(80).collect();
        // Steam history has the query port. The payload resolves the game port from A2S.
        out.push((
            time,
            Server {
                name: if name.is_empty() { addr.to_string() } else { name },
                address: format!("{}:0", addr.ip()),
                query: addr.port(),
                map: String::new(),
                last_played: time,
            },
        ));
    }
}

/// Steam's server browser history and favourites for the last signed-in account.
fn browser_history(steam: &Path) -> Option<VdfDoc> {
    let newest = fs::read_dir(steam.join("userdata"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|d| d.path().join("7/remote/serverbrowser_hist.vdf"))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())?;
    fs::read_to_string(newest).ok().and_then(|s| VdfDoc::parse(&s).ok())
}

/// Entries of one section (`history` or `favorites`).
fn section(doc: VdfDoc, name: &str, out: &mut Vec<(u64, Server)>, require_last_played: bool) {
    for (_, v) in doc.entries {
        if let VdfValue::Map(sections) = v {
            for (k, v) in sections {
                if let VdfValue::Map(items) = v {
                    if k.eq_ignore_ascii_case(name) {
                        records(&items, out, require_last_played);
                    }
                }
            }
        }
    }
}

/// Keys of the ARK servers the player starred in Steam.
pub fn steam_favorites(steam: Option<&Path>) -> Vec<String> {
    let mut entries = Vec::new();
    if let Some(doc) = steam.and_then(browser_history) {
        section(doc, "favorites", &mut entries, false);
    }
    entries.into_iter().map(|(_, s)| s.key()).collect()
}

pub fn recent(game: Option<&Path>, steam: Option<&Path>) -> Vec<Server> {
    let mut result = Vec::new();
    // ARK stores names only. Only resolve exact matches against our known endpoints.
    if let Some(ini) = game
        .and_then(|p| fs::read_to_string(p.join("ShooterGame/Saved/Config/WindowsNoEditor/GameUserSettings.ini")).ok())
    {
        for line in ini.lines() {
            if let Some(s) = line.trim().strip_prefix("LastJoinedSessionPerCategory=").and_then(|v| {
                cluster()
                    .into_iter()
                    .find(|s| format!("{} - {}", s.name, s.map).eq_ignore_ascii_case(v.trim().trim_matches('"')))
            }) {
                if !result.contains(&s) {
                    result.push(s)
                }
            }
        }
    }
    let mut entries = Vec::new();
    if let Some(root) = steam {
        if let Some(doc) = browser_history(root) {
            section(doc, "history", &mut entries, true);
        }
        if let Some(doc) = browser_history(root) {
            section(doc, "favorites", &mut entries, false);
        }
    }
    entries.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    for (_, s) in entries {
        if !result.iter().any(|r| r.address == s.address && r.query == s.query) {
            result.push(s)
        }
    }
    result.sort_by_key(|s| std::cmp::Reverse(s.last_played));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiny_is_opt_in_and_persists_without_changing_other_preferences() {
        let mut prefs: Preferences = serde_json::from_str(r#"{"auto_update":true,"skip_intro":false}"#).unwrap();
        assert!(!prefs.tiny_install);
        prefs.tiny_install = true;
        let saved: Preferences = serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
        // An old prefs file's "auto_update" is ignored: OpenARK never updates itself.
        assert!(saved.tiny_install && !saved.skip_intro);
    }
    #[test]
    fn launch_and_rejoin() {
        let servers = cluster();
        assert_eq!(servers.len(), 6);
        assert_eq!(
            launch_args(Preferences::default(), Some(&servers[1])),
            [
                "-NoBattlEye",
                "-nosplash",
                "-arkjoin=play.ark.noisemakerjon.com:7783",
                "-arkqport=27018"
            ]
        );
        assert_eq!(
            launch_args(
                Preferences {
                    tiny_install: false,
                    skip_intro: false
                },
                None
            ),
            ["-NoBattlEye"]
        );
    }
    #[test]
    fn steam_history_filters_other_games_and_untrusted_addresses() {
        let doc = VdfDoc::parse(
            r#""1" { "appid" "346110" "address" "192.0.2.7:27015" "LastPlayed" "111" }
        "2" { "appid" "0" "address" "192.0.2.9:27015" "LastPlayed" "115" }
        "3" { "appid" "346110" "address" "-bad" "LastPlayed" "119" }"#,
        )
        .unwrap();
        let mut found = vec![];
        records(&doc.entries, &mut found, true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.address, "192.0.2.7:0");
    }
    #[test]
    fn steam_favorites_include_zero_or_missing_last_played() {
        let favorites = VdfDoc::parse(
            r#""1" { "appid" "346110" "address" "192.0.2.11:27015" }
        "2" { "appid" "346110" "address" "192.0.2.12:27016" "LastPlayed" "0" }
        "3" { "appid" "346110" "address" "192.0.2.13:27017" "LastPlayed" "99" }
        "4" { "appid" "0" "address" "192.0.2.14:27018" }"#,
        )
        .unwrap();
        let mut found = vec![];
        records(&favorites.entries, &mut found, false);
        assert_eq!(found.len(), 3);
        // The same entries under history rules keep only the played one.
        let mut history = vec![];
        records(&favorites.entries, &mut history, true);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].1.address, "192.0.2.13:0");
    }
}

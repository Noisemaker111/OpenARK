//! Persistent settings change history and one-tap undo (`<ark_dir>/settings-history.jsonl`).
use crate::config::Config;
use crate::util;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{OpenOptions, read_to_string};
use std::io::Write;
use std::path::{Path, PathBuf};

const HISTORY_FILE: &str = "settings-history.jsonl";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryChange {
    pub key: String,
    pub name: String,
    /// `"cluster"` or a map name (e.g. `"TheIsland"`).
    pub scope: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub ts: u64,
    pub who: String,
    pub scope: String,
    pub maps: Vec<String>,
    pub changes: Vec<HistoryChange>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub undone_at: Option<u64>,
    #[serde(default)]
    pub undone_by: Option<String>,
}

pub fn history_path(ark_dir: &Path) -> PathBuf {
    ark_dir.join(HISTORY_FILE)
}

/// Computes structured setting diffs between `old` and `new` configs (both cluster-wide and per-map).
pub fn diff_settings(old: &Config, new: &Config) -> Vec<HistoryChange> {
    let mut out = Vec::new();
    let cluster_keys: BTreeSet<&String> = old.settings.keys().chain(new.settings.keys()).collect();
    for k in cluster_keys {
        let a = old.settings.get(k).cloned().unwrap_or_default();
        let b = new.settings.get(k).cloned().unwrap_or_default();
        if a != b {
            out.push(HistoryChange {
                key: k.clone(),
                name: k.rsplit('|').next().unwrap_or(k).to_string(),
                scope: "cluster".into(),
                from: a,
                to: b,
            });
        }
    }
    let map_names: BTreeSet<&String> = old.map_settings.keys().chain(new.map_settings.keys()).collect();
    let empty = BTreeMap::new();
    for m in map_names {
        let om = old.map_settings.get(m).unwrap_or(&empty);
        let nm = new.map_settings.get(m).unwrap_or(&empty);
        let keys: BTreeSet<&String> = om.keys().chain(nm.keys()).collect();
        for k in keys {
            let a = om.get(k).cloned().unwrap_or_default();
            let b = nm.get(k).cloned().unwrap_or_default();
            if a != b {
                out.push(HistoryChange {
                    key: k.clone(),
                    name: k.rsplit('|').next().unwrap_or(k).to_string(),
                    scope: m.clone(),
                    from: a,
                    to: b,
                });
            }
        }
    }
    out
}

pub fn record(
    ark_dir: &Path,
    who: &str,
    maps: Vec<String>,
    changes: Vec<HistoryChange>,
    note: &str,
) -> Option<HistoryEntry> {
    if changes.is_empty() {
        return None;
    }
    let scopes: BTreeSet<&str> = changes.iter().map(|c| c.scope.as_str()).collect();
    let scope = if scopes.len() == 1 {
        scopes.into_iter().next().unwrap_or("cluster").to_string()
    } else {
        "mixed".to_string()
    };
    let entry = HistoryEntry {
        id: format!("chg-{}-{}", util::now_unix(), util::random_token(4)),
        ts: util::now_unix(),
        who: who.to_string(),
        scope,
        maps,
        changes,
        note: note.to_string(),
        undone_at: None,
        undone_by: None,
    };
    let path = history_path(ark_dir);
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        if let Ok(line) = serde_json::to_string(&entry) {
            let _ = writeln!(f, "{line}");
        }
    }
    Some(entry)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawRow {
    Entry(HistoryEntry),
    Undone(UndoneMarker),
}

#[derive(Serialize, Deserialize)]
struct UndoneMarker {
    undo_of: String,
    undone_at: u64,
    undone_by: String,
}

/// Reads all recorded history entries (newest first) with undo markers applied.
pub fn list(ark_dir: &Path, limit: usize) -> Vec<HistoryEntry> {
    let Ok(text) = read_to_string(history_path(ark_dir)) else {
        return Vec::new();
    };
    let mut entries: Vec<HistoryEntry> = Vec::new();
    let mut undone: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<RawRow>(line) {
            Ok(RawRow::Entry(e)) => entries.push(e),
            Ok(RawRow::Undone(u)) => {
                undone.insert(u.undo_of, (u.undone_at, u.undone_by));
            }
            Err(_) => {}
        }
    }
    for e in &mut entries {
        if let Some((at, by)) = undone.get(&e.id) {
            e.undone_at = Some(*at);
            e.undone_by = Some(by.clone());
        }
    }
    entries.reverse();
    if limit > 0 && entries.len() > limit {
        entries.truncate(limit);
    }
    entries
}

/// Builds the exact inverse `apply_settings` patch for a history entry (or latest non-undone entry).
pub fn undo_plan(ark_dir: &Path, id: Option<&str>) -> Result<(HistoryEntry, Value), String> {
    let entries = list(ark_dir, 200);
    let target = match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(want) => entries
            .into_iter()
            .find(|e| e.id == want)
            .ok_or_else(|| format!("history entry `{want}` not found"))?,
        None => entries
            .into_iter()
            .find(|e| e.undone_at.is_none())
            .ok_or_else(|| "no settings change available to undo".to_string())?,
    };
    if target.undone_at.is_some() {
        return Err(format!("change `{}` was already undone", target.id));
    }
    let mut cluster = Map::new();
    let mut by_map: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for c in &target.changes {
        if c.scope == "cluster" {
            cluster.insert(c.key.clone(), json!(c.from));
        } else {
            by_map.entry(c.scope.clone()).or_default().insert(c.key.clone(), json!(c.from));
        }
    }
    let mut patch = Map::new();
    if !cluster.is_empty() {
        patch.insert("settings".into(), Value::Object(cluster));
    }
    if !by_map.is_empty() {
        let ms: Map<String, Value> = by_map.into_iter().map(|(m, kv)| (m, Value::Object(kv))).collect();
        patch.insert("map_settings".into(), Value::Object(ms));
    }
    Ok((target, Value::Object(patch)))
}

pub fn mark_undone(ark_dir: &Path, id: &str, by: &str) {
    let path = history_path(ark_dir);
    let marker = UndoneMarker {
        undo_of: id.to_string(),
        undone_at: util::now_unix(),
        undone_by: by.to_string(),
    };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        if let Ok(line) = serde_json::to_string(&marker) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("ark-history-{tag}-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn record_list_and_undo_roundtrip() {
        let dir = tmp_dir("roundtrip");
        let e1 = record(
            &dir,
            "Jon",
            vec!["TheIsland".into()],
            vec![
                HistoryChange {
                    key: "Game.ini|/script/shootergame.shootergamemode|MaxFallSpeedMultiplier".into(),
                    name: "MaxFallSpeedMultiplier".into(),
                    scope: "cluster".into(),
                    from: "1.0".into(),
                    to: "1.4".into(),
                },
                HistoryChange {
                    key: "Game.ini|/script/shootergame.shootergamemode|ResourceNoReplenishRadiusStructures".into(),
                    name: "ResourceNoReplenishRadiusStructures".into(),
                    scope: "TheIsland".into(),
                    from: "".into(),
                    to: "0.25".into(),
                },
            ],
            "Applied live",
        )
        .unwrap();

        let items = list(&dir, 10);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, e1.id);
        assert!(items[0].undone_at.is_none());

        let (target, patch) = undo_plan(&dir, None).unwrap();
        assert_eq!(target.id, e1.id);
        assert_eq!(
            patch["settings"]["Game.ini|/script/shootergame.shootergamemode|MaxFallSpeedMultiplier"],
            json!("1.0")
        );
        assert_eq!(
            patch["map_settings"]["TheIsland"]["Game.ini|/script/shootergame.shootergamemode|ResourceNoReplenishRadiusStructures"],
            json!("")
        );

        mark_undone(&dir, &e1.id, "Jon");
        let items2 = list(&dir, 10);
        assert!(items2[0].undone_at.is_some());
        assert_eq!(items2[0].undone_by.as_deref(), Some("Jon"));
        assert!(undo_plan(&dir, None).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

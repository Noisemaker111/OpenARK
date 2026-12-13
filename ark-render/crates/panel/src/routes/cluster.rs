//! The map atlas route (map art data with creature metadata). Cluster actions are commands
//! in `api::cmds::cluster`.
use crate::bob;
use crate::state::{Shared, err};
use ark_contracts::paths::MAP_ATLAS_JSON;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

fn creature_meta_index() -> &'static HashMap<String, Value> {
    static INDEX: OnceLock<HashMap<String, Value>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        for item in bob::creatures() {
            let meta = json!({
                "diet": item.diet,
                "flyer": item.flyer,
                "rideable": item.rideable,
                "icon": item.icon,
                "violent": item.violent,
                "passive": item.passive,
            });
            map.insert(item.name.to_ascii_lowercase(), meta);
        }
        map
    })
}

/// Reads `<map_dir>/map-atlas.json` (written by `livemods/atlas.rs`) and enriches any species
/// entries with static `creatures.json` metadata when helpful. Returns `None` if not yet generated.
pub fn load_map_atlas(map_dir: &Path, map: &str, title: &str) -> Result<Option<Value>, String> {
    let path = map_dir.join(MAP_ATLAS_JSON);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut val: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid {MAP_ATLAS_JSON}: {e}"))?;
    let index = creature_meta_index();
    if let Some(obj) = val.as_object_mut() {
        obj.entry("map").or_insert_with(|| json!(map));
        obj.entry("title").or_insert_with(|| json!(title));
        for list_key in ["dinos", "species", "creatures", "spawns"] {
            if let Some(arr) = obj.get_mut(list_key).and_then(|v| v.as_array_mut()) {
                for entry in arr {
                    let Some(eo) = entry.as_object_mut() else { continue };
                    let cname = eo
                        .get("species")
                        .or_else(|| eo.get("name"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_ascii_lowercase());
                    if let Some(meta) = cname.and_then(|k| index.get(&k)).and_then(|m| m.as_object()) {
                        for (mk, mv) in meta {
                            eo.entry(mk.clone()).or_insert_with(|| mv.clone());
                        }
                    }
                }
            }
        }
    }
    Ok(Some(val))
}

pub async fn map_atlas(State(app): State<Shared>, h: HeaderMap, UrlPath(map): UrlPath<String>) -> Response {
    let c = app.cfg();
    let info = match c.map_info(&map).or_else(|| c.resolve_map(&map).ok()) {
        Some(i) => i,
        None => return err(StatusCode::NOT_FOUND, "that map isn't in the cluster"),
    };
    match load_map_atlas(&c.map_dir(&info.map), &info.map, &info.title) {
        Ok(Some(v)) => crate::routes::gzip_json(&h, "no-cache", &v),
        Ok(None) => err(StatusCode::NOT_FOUND, format!("map atlas not yet generated for {}", info.title)),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_map_atlas_returns_none_when_missing_and_merges_creatures_metadata() {
        let dir = std::env::temp_dir().join(format!("ark-panel-atlas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(load_map_atlas(&dir, "TheIsland", "The Island").unwrap(), None);

        std::fs::write(
            dir.join(MAP_ATLAS_JSON),
            r#"{"bounds":{"min_x":-400000,"max_x":400000},"species":[{"name":"Rex","count":14},{"name":"UnknownModDino","count":2}]}"#,
        )
        .unwrap();
        let atlas = load_map_atlas(&dir, "TheIsland", "The Island").unwrap().unwrap();
        assert_eq!(atlas["map"], "TheIsland");
        assert_eq!(atlas["title"], "The Island");
        assert_eq!(atlas["bounds"]["min_x"], -400000);
        assert_eq!(atlas["species"][0]["diet"], "carnivore");
        assert_eq!(atlas["species"][0]["rideable"], true);
        assert_eq!(atlas["species"][0]["icon"], "rex");
        assert_eq!(atlas["species"][0]["count"], 14);
        assert_eq!(atlas["species"][1]["name"], "UnknownModDino");
        assert!(atlas["species"][1].get("diet").is_none());

        // Also verify livemods v2 `dinos` array enrichment (matching by `species` or `name`).
        std::fs::write(
            dir.join(MAP_ATLAS_JSON),
            r#"{"version":2,"dinos":[{"species":"Rex","name":"Rex","wild_count":31},{"species":"Argentavis","wild_count":18},{"species":"CustomModDino","wild_count":4}]}"#,
        )
        .unwrap();
        let v2 = load_map_atlas(&dir, "TheIsland", "The Island").unwrap().unwrap();
        assert_eq!(v2["dinos"][0]["diet"], "carnivore");
        assert_eq!(v2["dinos"][0]["rideable"], true);
        assert_eq!(v2["dinos"][0]["icon"], "rex");
        assert_eq!(v2["dinos"][1]["flyer"], true);
        assert_eq!(v2["dinos"][1]["rideable"], true);
        assert!(v2["dinos"][2].get("diet").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

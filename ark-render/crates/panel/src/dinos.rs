//! Live wild dino census reader via `liblivemods.so` (`dino-census.req` -> `dino-census.json`) using inotify.
use crate::config::Config;
use crate::util;
use crate::wait::wait_until_in_dir;
use ark_contracts::kv::file_mtime;
use ark_contracts::paths::{DINO_CENSUS_JSON, DINO_CENSUS_REQ};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const FRESH_SECS: u64 = 5;
const WAIT_TIMEOUT: Duration = Duration::from_secs(4);

pub async fn read_census(c: &Config, map: &str, force_refresh: bool) -> Result<Value, String> {
    let info = c.map_info(map).ok_or_else(|| format!("unknown map {map}"))?;
    let running = crate::server::running(c).await;
    if !running.iter().any(|m| m == map) {
        return Err(format!("{} is stopped — start it to read its wild dino census.", info.title));
    }
    let dir = c.ark_dir.join("maps").join(map);
    read_from_dir(&dir, &info.map, &info.title, force_refresh).await
}

async fn read_from_dir(dir: &Path, map: &str, title: &str, force_refresh: bool) -> Result<Value, String> {
    let census_path = dir.join(DINO_CENSUS_JSON);
    let req_path = dir.join(DINO_CENSUS_REQ);

    let prev = file_mtime(&census_path);
    let is_fresh = prev.is_some_and(|(s, _)| util::now_unix().saturating_sub(s) <= FRESH_SECS);
    let mut stale = false;

    if force_refresh || !is_fresh {
        let _ = std::fs::write(&req_path, format!("{}\n", util::now_unix()));
        let dir_owned = dir.to_path_buf();
        let census_owned = census_path.clone();
        let updated = tokio::task::spawn_blocking(move || {
            wait_until_in_dir(&dir_owned, &[DINO_CENSUS_JSON], WAIT_TIMEOUT, || {
                let cur = file_mtime(&census_owned)?;
                (prev != Some(cur)).then_some(())
            })
            .is_some()
        })
        .await
        .unwrap_or(false);

        if !updated {
            let _ = std::fs::remove_file(&req_path);
            if prev.is_some() {
                stale = true;
            } else {
                return Err(format!(
                    "{title} did not write a wild dino census yet — wait a moment after deploy or check server logs."
                ));
            }
        }
    }

    let raw = std::fs::read_to_string(&census_path)
        .map_err(|e| format!("couldn't read dino census for {title}: {e}"))?;
    let mut val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid dino census json for {title}: {e}"))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("map".into(), json!(map));
        obj.insert("title".into(), json!(title));
        obj.insert("stale".into(), json!(stale));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn triggers_req_and_reads_updated_census() {
        let dir = std::env::temp_dir().join(format!("ark-panel-dinos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let responder_dir = dir.clone();
        let handle = tokio::spawn(async move {
            let req = responder_dir.join(DINO_CENSUS_REQ);
            let dst = responder_dir.join(DINO_CENSUS_JSON);
            let d = responder_dir.clone();
            let _ = tokio::task::spawn_blocking(move || {
                wait_until_in_dir(&d, &[DINO_CENSUS_REQ], Duration::from_secs(2), || {
                    req.exists().then_some(())
                })
            })
            .await;
            let _ = std::fs::remove_file(responder_dir.join(DINO_CENSUS_REQ));
            std::fs::write(&dst, r#"{"total_wild":42,"species":[],"zones":[]}"#).unwrap();
        });

        let v = read_from_dir(&dir, "TheIsland", "The Island", true).await.unwrap();
        handle.await.unwrap();
        assert_eq!(v["total_wild"], 42);
        assert_eq!(v["map"], "TheIsland");
        assert_eq!(v["title"], "The Island");
        assert_eq!(v["stale"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

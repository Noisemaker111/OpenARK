//! Live wild dino census reader for the panel API and `ark dinos <map>` CLI.
//! Requests an on-demand single-pass scan from `liblivemods.so` via `dino-census.req`
//! in the map's state directory and reads back `dino-census.json`.
use crate::config::Config;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FRESH_SECS: u64 = 5;
const WAIT_TIMEOUT: Duration = Duration::from_secs(4);
const POLL_STEP: Duration = Duration::from_millis(50);

fn mtime(p: &Path) -> Option<(u64, u32)> {
    let d = std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((d.as_secs(), d.subsec_nanos()))
}

fn now_unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Reads a fresh wild dino census from a running map's state directory, triggering an
/// on-demand scan in `liblivemods.so` when `force_refresh` is set or the cached file is
/// older than `FRESH_SECS`.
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
    let census_path = dir.join("dino-census.json");
    let req_path = dir.join("dino-census.req");

    let prev = mtime(&census_path);
    let is_fresh = prev.is_some_and(|(s, _)| now_unix_s().saturating_sub(s) <= FRESH_SECS);
    let mut stale = false;

    if force_refresh || !is_fresh {
        let _ = std::fs::write(&req_path, format!("{}\n", now_unix_s()));
        let deadline = Instant::now() + WAIT_TIMEOUT;
        let mut updated = false;
        while Instant::now() < deadline {
            if let Some(cur) = mtime(&census_path) {
                if prev != Some(cur) {
                    updated = true;
                    break;
                }
            }
            tokio::time::sleep(POLL_STEP).await;
        }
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
            let req = responder_dir.join("dino-census.req");
            let dst = responder_dir.join("dino-census.json");
            for _ in 0..40 {
                if req.exists() {
                    let _ = std::fs::remove_file(&req);
                    std::fs::write(&dst, r#"{"total_wild":42,"species":[],"zones":[]}"#).unwrap();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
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

use super::*;
// Steam embeds a second JSON document in renderContext.queryData. Links in
// descriptions point at unrelated mods and must never become results.
pub(super) fn steam_results(html: &str, local: &[Mod]) -> Option<Vec<Mod>> {
    use serde_json::Value;
    let raw = html
        .split_once("id=\"valve-ssr-data\"")?
        .1
        .split_once('>')?
        .1
        .split_once("</script>")?
        .0;
    let page: Value = serde_json::from_str(raw).ok()?;
    let data: Value = serde_json::from_str(page["renderContext"]["queryData"].as_str()?).ok()?;
    let rows = data["queries"]
        .as_array()?
        .iter()
        .map(|q| &q["state"]["data"])
        .find(|v| v["current_page"].is_number() && v["results"].is_array())?;
    Some(
        rows["results"]
            .as_array()?
            .iter()
            .filter_map(|row| {
                if row["consumer_appid"] != 346110 || row["banned"] == true {
                    return None;
                }
                let id: u64 = row["publishedfileid"].as_str()?.parse().ok()?;
                let mut item = local.iter().find(|m| m.id == id).cloned().unwrap_or_default();
                item.id = id;
                item.name = row["title"]
                    .as_str()?
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(160)
                    .collect();
                item.preview_url = row["preview_url"].as_str().map(str::to_owned);
                item.download_bytes = row["file_size"]
                    .as_str()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_default();
                item.summary = row["short_description"]
                    .as_str()
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(700)
                    .collect();
                item.categories = row["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tag| tag["display_name"].as_str())
                    .filter(|s| *s != "Mod")
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" · ");
                item.favorites = row["favorited"].as_u64().unwrap_or_default();
                item.subscribers = row["subscriptions"].as_u64().unwrap_or_default();
                item.published = row["time_created"].as_u64().unwrap_or_default();
                item.updated = row["time_updated"].as_u64().unwrap_or(item.updated);
                Some(item)
            })
            .collect(),
    )
}

// A Workshop response has 30 records. Reuse it while paging through the
// five-row launcher view. Keep one public page in memory, never HTML on disk.
#[cfg(windows)]
pub(super) fn page(url: &str) -> Result<String, String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(String, Instant, String)>> = Mutex::new(None);
    if let Some((key, when, html)) = LAST.lock().unwrap().as_ref() {
        if key == url && when.elapsed() < Duration::from_secs(120) {
            return Ok(html.clone());
        }
    }
    let html = fetch_text(url, MAX_HTML)?;
    if !html.contains("valve-ssr-data") && !html.contains("workshopItemTitle") {
        return Err("Workshop unavailable. Try My mods.".into());
    }
    *LAST.lock().unwrap() = Some((url.to_owned(), Instant::now(), html.clone()));
    Ok(html)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steam_ssr_uses_only_ase_records_and_preserves_local_install() {
        let data = serde_json::json!({"queries":[{"state":{"data":{"current_page":1,"results":[
            {"publishedfileid":"123","title":"Build","consumer_appid":346110,"file_size":"60532","time_created":1704067200,
            "short_description":"See filedetails/?id=666","subscriptions":140,"tags":[{"display_name":"Structures"}]},
            {"publishedfileid":"99","consumer_appid":999,"title":"Wrong game"}
        ]}}}]});
        let page = serde_json::json!({"renderContext":{"queryData":data.to_string()}});
        let html = format!(r#"<script id="valve-ssr-data">{page}</script>"#);
        let items = parse_browse_html(
            &html,
            &[Mod {
                id: 123,
                installed: true,
                bytes: 77,
                ..Default::default()
            }],
        );
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(
            (
                item.id,
                item.bytes,
                item.download_bytes,
                item.published,
                item.subscribers
            ),
            (123, 77, 60532, 1704067200, 140)
        );
        assert!(item.installed);
        assert_eq!(item.categories, "Structures");
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "real public Steam Workshop network request"]
    fn workshop_live() {
        for query in ["", "structures"] {
            let list = browse(vec![], query, 1).unwrap();
            assert!(!list.is_empty());
            assert!(list
                .iter()
                .any(|m| m.published > 0 && m.download_bytes > 0 && m.preview.is_some()));
            let next = browse(vec![], query, 2).unwrap();
            assert!(next.iter().all(|m| !list.iter().any(|a| a.id == m.id)));
            println!(
                "{} mods with {} previews for {query:?}",
                list.len(),
                list.iter().filter(|m| m.preview.is_some()).count()
            );
        }
    }
}

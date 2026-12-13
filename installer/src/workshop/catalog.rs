use super::*;
// Steam embeds a second JSON document in renderContext.queryData. Links in
// descriptions point at unrelated mods and must never become results.
/// Total result count Steam reports for the query (`total_count`), when
/// present, so callers can tell a real last page from a full one: a page of
/// exactly 5 is not proof another page exists.
pub(super) fn steam_results(html: &str, local: &[Mod]) -> Option<(Vec<Mod>, Option<u64>)> {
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
    let total = rows["total_count"].as_u64();
    Some((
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
        total,
    ))
}

// A Workshop response has 30 records. Reuse it while paging through the
// five-row launcher view, in either direction: keep the last few public
// pages in memory (never HTML on disk) instead of only the latest one, so
// paging forward six pages and back does not refetch the first page.
// Measured before: page 1 again after page 7 cost a fresh ~350 ms fetch.
#[cfg(windows)]
pub(super) fn page(url: &str) -> Result<String, String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    const KEEP: usize = 8;
    static CACHE: Mutex<Vec<(String, Instant, String)>> = Mutex::new(Vec::new());
    if let Some((_, _, html)) = CACHE
        .lock()
        .unwrap()
        .iter()
        .find(|(key, when, _)| key == url && when.elapsed() < Duration::from_secs(120))
    {
        return Ok(html.clone());
    }
    let html = fetch_text(url, MAX_HTML)?;
    if !html.contains("valve-ssr-data") && !html.contains("workshopItemTitle") {
        return Err("Workshop unavailable. Try My mods.".into());
    }
    let mut cache = CACHE.lock().unwrap();
    cache.retain(|(_, when, _)| when.elapsed() < Duration::from_secs(120));
    cache.push((url.to_owned(), Instant::now(), html.clone()));
    if cache.len() > KEEP {
        let drop = cache.len() - KEEP;
        cache.drain(0..drop);
    }
    Ok(html)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steam_ssr_uses_only_ase_records_and_preserves_local_install() {
        let data = serde_json::json!({"queries":[{"state":{"data":{"current_page":1,"total_count":12,"results":[
            {"publishedfileid":"123","title":"Build","consumer_appid":346110,"file_size":"60532","time_created":1704067200,
            "short_description":"See filedetails/?id=666","subscriptions":140,"tags":[{"display_name":"Structures"}]},
            {"publishedfileid":"99","consumer_appid":999,"title":"Wrong game"}
        ]}}}]});
        let page = serde_json::json!({"renderContext":{"queryData":data.to_string()}});
        let html = format!(r#"<script id="valve-ssr-data">{page}</script>"#);
        let items = parse_browse_page(
            &html,
            &[Mod {
                id: 123,
                installed: true,
                bytes: 77,
                ..Default::default()
            }],
        )
        .0;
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
        // The reported total is kept so the last five-row page can be told
        // apart from a full page that merely looks identical.
        assert_eq!(parse_browse_page(&html, &[]).1, Some(12));
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "real public Steam Workshop network request"]
    fn workshop_live() {
        for query in ["", "structures"] {
            // browse returns rows as soon as the catalog page is parsed;
            // thumbnails fill in through fetch_thumbnails afterwards.
            let (list, _) = browse(vec![], query, 1).unwrap();
            assert!(!list.is_empty());
            assert!(list
                .iter()
                .any(|m| m.published > 0 && m.download_bytes > 0 && m.preview_url.is_some()));
            let (next, _) = browse(vec![], query, 2).unwrap();
            assert!(next.iter().all(|m| !list.iter().any(|a| a.id == m.id)));
            println!(
                "{} mods with {} previews for {query:?}",
                list.len(),
                list.iter().filter(|m| m.preview.is_some()).count()
            );
        }
    }
}

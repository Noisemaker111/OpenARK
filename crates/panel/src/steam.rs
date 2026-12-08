//! Steam Workshop metadata lookup, browse search, and SteamID64 profile XML resolution.
use crate::config;
use crate::http::{curl_escape, curl_stdin, http_call};
use serde_json::{Value, json};

pub async fn workshop_details(ids: Vec<String>) -> Result<Vec<Value>, String> {
    let ids: Vec<String> = ids.into_iter().filter(|i| config::valid_mod_id(i)).take(100).collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut cfg = String::from(
        "request = \"POST\"\nurl = \"https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/\"\n",
    );
    cfg.push_str(&format!("data = \"itemcount={}\"\n", ids.len()));
    for (i, id) in ids.iter().enumerate() {
        cfg.push_str(&format!("data = \"publishedfileids[{i}]={}\"\n", curl_escape(id)));
    }
    let out = curl_stdin(&cfg, 15).await?;
    let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    Ok(v["response"]["publishedfiledetails"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|d| {
                    json!({
                        "id": d["publishedfileid"],
                        "title": d["title"],
                        "preview": d["preview_url"],
                        "app": d["consumer_app_id"],
                        "size_mb": d["file_size"].as_u64().map(|b| b / 1048576),
                        "updated": d["time_updated"],
                        "subscribers": d["lifetime_subscriptions"],
                        "found": d["result"] == 1,
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

pub fn parse_workshop_search_ids(page: &str, limit: usize) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for part in page.split("filedetails/?id=").skip(1) {
        let id: String = part.chars().take_while(char::is_ascii_digit).collect();
        if config::valid_mod_id(&id) && !ids.contains(&id) {
            ids.push(id);
            if ids.len() >= limit {
                break;
            }
        }
    }
    ids
}

/// ARK Workshop items matching a search, most relevant first: IDs come from the Workshop's
/// search page (Steam's search API needs a key), details from the public API.
pub async fn workshop_search(query: &str) -> Result<Vec<Value>, String> {
    let q: String = query.chars().filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-').take(80).collect();
    if q.trim().is_empty() {
        return Ok(vec![]);
    }
    let url = format!(
        "https://steamcommunity.com/workshop/browse/?appid=346110&browsesort=textsearch&section=readytouseitems&searchtext={}",
        q.trim().replace(' ', "+")
    );
    let (_status, out) = http_call("GET", &url, None, None, None, 15).await?;
    let page = String::from_utf8_lossy(&out);
    let ids = parse_workshop_search_ids(&page, 12);
    workshop_details(ids).await
}

/// Resolves a SteamID64, `steamcommunity.com/profiles/<id>`, or `steamcommunity.com/id/<vanity>`
/// into `(steam_id_64, display_name)`.
pub async fn resolve_steam_player(raw_input: &str) -> Result<(String, String), String> {
    let s = raw_input.trim();
    if s.is_empty() {
        return Err("Enter a SteamID64, Steam profile URL, or Steam vanity name.".into());
    }
    if let Some(id) = extract_steam64(s) {
        let name = fetch_steam_xml_name(&format!("https://steamcommunity.com/profiles/{id}/?xml=1"))
            .await
            .map(|(_, n)| n)
            .unwrap_or_default();
        return Ok((id, name));
    }
    let vanity = if let Some(pos) = s.to_ascii_lowercase().find("steamcommunity.com/id/") {
        let rest = &s[pos + "steamcommunity.com/id/".len()..];
        rest.split(['/', '?', '#']).next().unwrap_or("").trim()
    } else if !s.contains(' ') && !s.contains('/') && s.len() <= 40 {
        s
    } else {
        return Err("Could not parse Steam ID or profile URL.".into());
    };
    if vanity.is_empty() || !vanity.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err("Invalid Steam vanity name.".into());
    }
    let url = format!("https://steamcommunity.com/id/{vanity}/?xml=1");
    fetch_steam_xml_name(&url)
        .await
        .ok_or_else(|| format!("Could not find Steam profile '{vanity}'. Try pasting their 17-digit SteamID64."))
}

pub fn extract_steam64(s: &str) -> Option<String> {
    if s.len() == 17 && s.starts_with("7656") && s.bytes().all(|b| b.is_ascii_digit()) {
        return Some(s.to_string());
    }
    if let Some(pos) = s.to_ascii_lowercase().find("steamcommunity.com/profiles/") {
        let rest = &s[pos + "steamcommunity.com/profiles/".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() == 17 {
            return Some(digits);
        }
    }
    None
}

async fn fetch_steam_xml_name(url: &str) -> Option<(String, String)> {
    let (status, out) = http_call("GET", url, None, None, None, 10).await.ok()?;
    if status >= 400 {
        return None;
    }
    parse_steam_profile_xml(&String::from_utf8_lossy(&out))
}

pub fn parse_steam_profile_xml(xml: &str) -> Option<(String, String)> {
    let id = extract_xml_tag(xml, "steamID64")?;
    if id.len() != 17 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let name = extract_xml_tag(xml, "steamID").unwrap_or_default();
    Some((id, name))
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let inner = xml[start..end].trim();
    let un = inner
        .strip_prefix("<![CDATA[")
        .and_then(|x| x.strip_suffix("]]>"))
        .unwrap_or(inner)
        .trim();
    Some(un.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_steam64_from_raw_and_profile_url() {
        assert_eq!(extract_steam64("76561198090749127").as_deref(), Some("76561198090749127"));
        assert_eq!(
            extract_steam64("https://steamcommunity.com/profiles/76561198090749127/home").as_deref(),
            Some("76561198090749127")
        );
        assert_eq!(extract_steam64("https://steamcommunity.com/id/jon"), None);
        assert_eq!(extract_steam64("12345"), None);
    }

    #[test]
    fn parses_steam_profile_xml_with_cdata() {
        let xml = r#"<profile><steamID64>76561198090749127</steamID64><steamID><![CDATA[Jon]]></steamID></profile>"#;
        assert_eq!(
            parse_steam_profile_xml(xml),
            Some(("76561198090749127".into(), "Jon".into()))
        );
        assert_eq!(parse_steam_profile_xml("<response><error>Not found</error></response>"), None);
    }

    #[test]
    fn parses_unique_workshop_ids_from_browse_html() {
        let html = r#"<a href="filedetails/?id=731604991&searchtext=s"><a href="filedetails/?id=731604991"><a href="filedetails/?id=1404697612">"#;
        assert_eq!(parse_workshop_search_ids(html, 12), vec!["731604991", "1404697612"]);
    }
}

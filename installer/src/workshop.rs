//! Read-only inventory plus public Steam Workshop browse metadata.
//! Steam owns subscriptions, downloads and removal; this module only reads.
//! `bytes` is the local on-disk size from the local manifest. `download_bytes`
//! is the Steam-published file size from the item page. They are never mixed.

use crate::vdf::{VdfDoc, VdfValue};
use std::{collections::BTreeMap, fs, io::Read, path::{Path, PathBuf}};

pub const APP_ID: u64 = 346110;
const PAGE_SIZE: usize = 5;
const MAX_HTML: u64 = 2 * 1024 * 1024;
const MAX_THUMB: u64 = 1024 * 1024;

#[derive(Default, Debug, Clone)]
pub struct Mod {
    pub id: u64,
    pub name: String,
    /// Local downloaded size in bytes (0 when not downloaded locally).
    pub bytes: u64,
    pub updated: u64,
    pub installed: bool,
    pub downloaded: bool,
    pub outdated: bool,
    /// Cached thumbnail file (real image bytes, usable by GDI+), if fetched.
    pub preview: Option<PathBuf>,
    /// Remote preview image URL the thumbnail came from, when known.
    pub preview_url: Option<String>,
    /// Steam "Posted" time, Unix seconds (0 when unknown).
    pub published: u64,
    /// Steam-published file size in bytes (0 when unknown). Not local bytes.
    pub download_bytes: u64,
    /// Subscriber count from Steam (0 when unknown).
    pub subscribers: u64,
    pub summary: String,
    pub categories: String,
    pub favorites: u64,
}
impl Mod {
    pub fn status(&self) -> &'static str {
        if self.outdated {
            "Update available"
        } else if self.installed && self.downloaded {
            "Installed"
        } else if self.installed {
            "Local copy"
        } else if self.downloaded {
            "Downloaded"
        } else {
            "Pending"
        }
    }
    fn is_generic_name(&self) -> bool {
        self.name.is_empty() || self.name == format!("Workshop item {}", self.id)
    }
}

fn mod_name(bytes: &[u8]) -> Option<String> {
    let len = i32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let name = match len {
        1..=1024 => String::from_utf8_lossy(bytes.get(4..4 + len as usize)?).to_string(),
        -512..=-1 => String::from_utf16_lossy(
            &bytes
                .get(4..4 + (-len * 2) as usize)?
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        ),
        _ => return None,
    };
    Some(name.chars().filter(|c| !c.is_control()).take(128).collect())
}

fn manifest(text: &str, items: &mut BTreeMap<u64, Mod>) {
    let Ok(doc) = VdfDoc::parse(text) else { return };
    for (_, root) in doc.entries {
        let VdfValue::Map(groups) = root else { continue };
        for (section, group) in groups {
            let VdfValue::Map(rows) = group else { continue };
            if !matches!(section.as_str(), "WorkshopItemsInstalled" | "WorkshopItemDetails") {
                continue;
            }
            for (id, row) in rows {
                let (Ok(id), VdfValue::Map(fields)) = (id.parse::<u64>(), row) else {
                    continue;
                };
                let get = |key: &str| {
                    fields.iter().find_map(|(k, v)| match v {
                        VdfValue::Str(s) if k == key => Some(s.as_str()),
                        _ => None,
                    })
                };
                let item = items.entry(id).or_insert_with(|| Mod {
                    id,
                    ..Default::default()
                });
                if section == "WorkshopItemsInstalled" {
                    item.downloaded = true;
                    item.bytes = get("size").and_then(|s| s.parse().ok()).unwrap_or(0);
                    item.updated = get("timeupdated").and_then(|s| s.parse().ok()).unwrap_or(0);
                } else {
                    item.outdated =
                        matches!((get("manifest"),get("latest_manifest")),(Some(a),Some(b)) if a!=b && b!="0");
                }
            }
        }
    }
}
pub fn inventory(game: Option<&Path>, steam: Option<&Path>) -> Vec<Mod> {
    let mut items = BTreeMap::new();
    let apps = game
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|d| d.ends_with("steamapps"))
        .map(Path::to_path_buf)
        .or_else(|| steam.map(|s| s.join("steamapps")));
    if let Some(dir) = &apps {
        if let Ok(raw) = fs::read_to_string(dir.join("workshop/appworkshop_346110.acf")) {
            manifest(&raw, &mut items);
        }
    }
    if let Some(game) = game {
        let mods = game.join("ShooterGame/Content/Mods");
        for file in fs::read_dir(&mods).into_iter().flatten().flatten() {
            let p = file.path();
            if p.extension().and_then(|v| v.to_str()) != Some("mod") {
                continue;
            }
            let Some(id) = p
                .file_stem()
                .and_then(|v| v.to_str())
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            let m = items.entry(id).or_insert_with(|| Mod {
                id,
                ..Default::default()
            });
            m.installed = mods.join(id.to_string()).is_dir();
            m.name = read_name(&p, 8);
        }
    }
    for m in items.values_mut() {
        if m.name.is_empty() {
            if let Some(dir) = &apps {
                m.name = read_name(&dir.join(format!("workshop/content/346110/{}/mod.info", m.id)), 0);
            }
        }
        if m.name.is_empty() {
            m.name = format!("Workshop item {}", m.id);
        }
    }
    let mut list: Vec<_> = items.into_values().collect();
    list.sort_by_key(|m| (!m.outdated, m.name.to_lowercase()));
    list
}
fn read_name(path: &Path, offset: usize) -> String {
    let mut bytes = vec![];
    if let Ok(f) = fs::File::open(path) {
        let _ = f.take(1040).read_to_end(&mut bytes);
    }
    bytes.get(offset..).and_then(mod_name).unwrap_or_default()
}

// --- Public Steam Workshop browse (no API key; community HTML over HTTPS) ---

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Real public browse endpoint: most-popular/trending sort for ASE (346110).
fn browse_url(query: &str, page: u32) -> String {
    let page = page.max(1).div_ceil(6);
    let mut url = format!(
        "https://steamcommunity.com/workshop/browse/?appid={APP_ID}&browsesort=trend&section=readytouseitems&p={page}&numperpage=30"
    );
    let query = query.trim();
    if !query.is_empty() {
        url.push_str(&format!("&searchtext={}", percent_encode(query)));
    }
    url
}

fn detail_url(id: u64) -> String {
    format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}")
}

fn paginate(items: &[Mod], page: u32) -> Vec<Mod> {
    let start = (page.max(1) as usize - 1) * PAGE_SIZE;
    items.iter().skip(start).take(PAGE_SIZE).cloned().collect()
}

/// Local-only fallback page: query-filtered, subscribers/name ordered,
/// plus whether a further page exists in the filtered local list.
fn local_page_more(local: &[Mod], query: &str, page: u32) -> (Vec<Mod>, bool) {
    let q = query.trim().to_lowercase();
    let mut items: Vec<Mod> = local
        .iter()
        .filter(|m| q.is_empty() || m.name.to_lowercase().contains(&q) || m.id.to_string() == q)
        .cloned()
        .collect();
    items.sort_by(|a, b| {
        b.subscribers
            .cmp(&a.subscribers)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let more = (page.max(1) as usize) * PAGE_SIZE < items.len();
    (paginate(&items, page), more)
}

/// Browse popular Workshop items (or a search), 5 per page, 1-based.
/// Returns the rows plus whether a next page exists. Local inventory state
/// is merged by id; Steam metadata stays separate. On any network failure,
/// falls back to the local inventory page.
///
/// Rows return as soon as the catalog page is parsed, with already-cached
/// thumbnails attached; missing ones fill in later via `fetch_thumbnails`.
pub fn browse(local: Vec<Mod>, query: &str, page: u32) -> Result<(Vec<Mod>, bool), String> {
    #[cfg(windows)]
    {
        match catalog::page(&browse_url(query, page)) {
            Ok(html) => {
                let (all, total) = parse_browse_page(&html, &local);
                let mut items = paginate(&all, (page.max(1)-1)%6+1);
                // A full page of 5 is not proof of a next one when Steam
                // reports the total; a query of exactly 30 ends at page 6.
                let shown = (page.max(1) as u64) * PAGE_SIZE as u64;
                let more = match total {
                    Some(total) => shown < total,
                    // No reported total: a full Steam page may be followed
                    // by another; a short one ends within this page.
                    None => all.len() == 30 || shown < all.len() as u64,
                };
                if items.is_empty() {
                    // Empty result for this page/query is a real answer, not an error.
                    return Ok((items, false));
                }
                for item in &mut items {
                    if item.preview.is_none() {
                        item.preview = cached_preview(item.id);
                    }
                }
                return Ok((items, more));
            }
            Err(e) => {
                let (fallback, more) = local_page_more(&local, query, page);
                if !fallback.is_empty() {
                    return Ok((fallback, more));
                }
                return Err(e);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let (fallback, more) = local_page_more(&local, query, page);
        if fallback.is_empty() {
            Err("Steam Workshop browse unavailable on this platform.".into())
        } else {
            Ok((fallback, more))
        }
    }
}

/// Download thumbnails for rows that have a URL but no cached image yet, in
/// parallel, returning `(mod id, cached path)` for each success. Runs on a
/// background thread; the caller merges paths into the rows by id.
#[cfg(windows)]
pub fn fetch_thumbnails(items: &[Mod]) -> Vec<(u64, PathBuf)> {
    let agent = agent();
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .iter()
            .filter(|m| m.preview.is_none() && m.preview_url.is_some())
            .map(|m| {
                let agent = &agent;
                scope.spawn(move || fetch_thumbnail(agent, m).map(|p| (m.id, p)))
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten())
            .collect()
    })
}

/// Fill missing Steam metadata (posted date, published size, subscribers,
/// preview) for local items from their public detail pages. Best-effort:
/// failures leave the item unchanged. Also adopts any cached thumbnail.
pub fn enrich(items: &mut [Mod]) {
    for m in items.iter_mut() {
        if m.preview.is_none() {
            m.preview = cached_preview(m.id);
        }
    }
    #[cfg(windows)]
    {
        let agent = agent();
        for m in items.iter_mut() {
            let needed = m.published == 0
                || m.download_bytes == 0
                || m.subscribers == 0
                || (m.preview_url.is_none() && m.preview.is_none());
            if needed {
                if let Ok(html) = fetch_text_with(&agent, &detail_url(m.id), MAX_HTML) {
                    let d = parse_detail_html(&html);
                    if m.published == 0 {
                        m.published = d.published;
                    }
                    if m.download_bytes == 0 {
                        m.download_bytes = d.download_bytes;
                    }
                    if m.subscribers == 0 {
                        m.subscribers = d.subscribers;
                    }
                    if m.updated == 0 {
                        m.updated = d.updated;
                    }
                    if m.preview_url.is_none() {
                        m.preview_url = d.preview_url;
                    }
                    if m.is_generic_name() {
                        if let Some(t) = d.title {
                            if !t.is_empty() {
                                m.name = t;
                            }
                        }
                    }
                }
            }
            if m.preview.is_none() {
                download_thumbnail(&agent, m);
            }
        }
    }
}

/// Fill one mod's missing Steam detail fields from its public detail page
/// and return the fresh copy, for merging into rows already on screen.
#[cfg(windows)]
pub fn enrich_one(item: &Mod) -> Mod {
    let mut item = item.clone();
    if item.preview.is_none() {
        item.preview = cached_preview(item.id);
    }
    let agent = agent();
    let needed = item.published == 0
        || item.download_bytes == 0
        || item.subscribers == 0
        || item.summary.is_empty()
        || (item.preview_url.is_none() && item.preview.is_none());
    if needed {
        if let Ok(html) = fetch_text_with(&agent, &detail_url(item.id), MAX_HTML) {
            let d = parse_detail_html(&html);
            if item.published == 0 {
                item.published = d.published;
            }
            if item.download_bytes == 0 {
                item.download_bytes = d.download_bytes;
            }
            if item.subscribers == 0 {
                item.subscribers = d.subscribers;
            }
            if item.updated == 0 {
                item.updated = d.updated;
            }
            if item.preview_url.is_none() {
                item.preview_url = d.preview_url;
            }
            if item.is_generic_name() {
                if let Some(t) = d.title {
                    if !t.is_empty() {
                        item.name = t;
                    }
                }
            }
            if item.summary.is_empty() {
                item.summary = detail_summary(&html);
            }
        }
    }
    if item.preview.is_none() {
        download_thumbnail(&agent, &mut item);
    }
    item
}

/// Short description from a detail page, whitespace-collapsed and capped.
fn detail_summary(html: &str) -> String {
    let s = attr_after(html, "og:description", "content")
        .or_else(|| text_after(html, "workshopDescription"))
        .unwrap_or_default();
    strip_tags(&s).chars().take(700).collect()
}

// --- HTML parsing (pure, offline-testable) ---

#[derive(Default, Debug)]
struct Detail {
    title: Option<String>,
    published: u64,
    updated: u64,
    download_bytes: u64,
    subscribers: u64,
    preview_url: Option<String>,
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let ent = &tail[1..end];
        let replacement: Option<String> = match ent {
            "amp" => Some("&".into()),
            "lt" => Some("<".into()),
            "gt" => Some(">".into()),
            "quot" => Some("\"".into()),
            "apos" => Some("'".into()),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32).map(|c| c.to_string())
            }
            _ if ent.starts_with('#') => {
                ent[1..].parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string())
            }
            _ => None,
        };
        match replacement {
            Some(r) => {
                out.push_str(&r);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text content after `marker`, up to the next '<'.
fn text_after(html: &str, marker: &str) -> Option<String> {
    let start = html.find(marker)? + marker.len();
    let mut tail = &html[start..];
    // Marker is usually inside a class attribute: skip to the tag's '>'.
    if let Some(gt) = tail.find('>') {
        if tail.find('<').map(|lt| gt < lt).unwrap_or(true) {
            tail = &tail[gt + 1..];
        }
    }
    let end = tail.find('<')?;
    let text = decode_entities(tail[..end].trim()).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn attr_after(html: &str, marker: &str, attr: &str) -> Option<String> {
    let start = html.find(marker)? + marker.len();
    let tail = &html[start..];
    let needle = format!("{attr}=\"");
    let vstart = tail.find(&needle)? + needle.len();
    let value = &tail[vstart..];
    let vend = value.find('"')?;
    let value = decode_entities(&value[..vend]);
    (!value.is_empty()).then_some(value)
}

fn first_number(chunk: &str) -> Option<u64> {
    let mut digits = String::new();
    for c in chunk.chars() {
        if c.is_ascii_digit() || c == ',' {
            digits.push(c);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.trim_matches(',').replace(',', "").parse().ok()
}

fn subscribers_near(chunk: &str) -> u64 {
    let lower = chunk.to_lowercase();
    let Some(i) = lower.find("subscriber") else {
        return 0;
    };
    let from = i.saturating_sub(96);
    let to = (i + 32).min(chunk.len());
    // Char-boundary safe slice.
    let from = (from..=i).rev().find(|&k| chunk.is_char_boundary(k)).unwrap_or(i);
    first_number(&chunk[from..to]).unwrap_or(0)
}

fn preview_url_in(chunk: &str) -> Option<String> {
    for host in ["images.steamusercontent.com", "shared.akamai.steamstatic.com", "steamusercontent.com"] {
        if let Some(i) = chunk.find(host) {
            let start = chunk[..i].rfind("https://").unwrap_or(i);
            let tail = &chunk[start..];
            let end = tail.find(|c: char| c == '"' || c == '\'' || c == '<' || c.is_whitespace()).unwrap_or(tail.len());
            let url = &tail[..end];
            if url.starts_with("https://") && url.len() > 20 {
                return Some(decode_entities(url));
            }
        }
    }
    // Generic fallback: first https <img src> in the chunk.
    let lower = chunk.to_lowercase();
    if let Some(i) = lower.find("<img") {
        if let Some(url) = attr_after(&chunk[i..], "<img", "src") {
            if url.starts_with("https://") {
                return Some(url);
            }
        }
    }
    None
}

/// Parse one browse page. Local state (installed/downloaded/bytes/updated/
/// outdated) is merged by id; remote-only fields never overwrite local bytes.
mod catalog;
use catalog::steam_results;

/// One browse page plus Steam's reported total count for the query, when
/// the SSR payload carries one.
fn parse_browse_page(html: &str, local: &[Mod]) -> (Vec<Mod>, Option<u64>) {
    if html.contains("valve-ssr-data") { return steam_results(html,local).unwrap_or_default(); }
    let mut marks: Vec<(usize, u64)> = Vec::new();
    for needle in ["data-publishedfileid=\"", "data-publishedfileid='"] {
        let mut from = 0;
        while let Some(rel) = html[from..].find(needle) {
            let at = from + rel;
            let digits: String = html[at + needle.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u64>() {
                if id > 0 {
                    marks.push((at, id));
                }
            }
            from = at + needle.len();
        }
    }
    if marks.is_empty() {
        // Fallback: filedetails links, de-duplicated in order.
        let mut seen = std::collections::HashSet::new();
        let needle = "filedetails/?id=";
        let mut from = 0;
        while let Some(rel) = html[from..].find(needle) {
            let at = from + rel;
            let digits: String = html[at + needle.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u64>() {
                if id > 0 && seen.insert(id) {
                    marks.push((at, id));
                }
            }
            from = at + needle.len();
        }
    }
    marks.sort_by_key(|(at, _)| *at);
    marks.dedup_by_key(|(_, id)| *id);

    let mut out = Vec::new();
    for (idx, (at, id)) in marks.iter().enumerate() {
        let end = marks.get(idx + 1).map(|(n, _)| *n).unwrap_or(html.len()).min(at + 8192);
        let chunk = &html[*at..end];
        let mut item = Mod {
            id: *id,
            name: text_after(chunk, "workshopItemTitle").unwrap_or_default(),
            preview_url: preview_url_in(chunk),
            subscribers: subscribers_near(chunk),
            ..Default::default()
        };
        if item.name.is_empty() {
            item.name = format!("Workshop item {id}");
        }
        if let Some(l) = local.iter().find(|m| m.id == *id) {
            item.installed = l.installed;
            item.downloaded = l.downloaded;
            item.outdated = l.outdated;
            item.bytes = l.bytes;
            item.updated = if l.updated != 0 { l.updated } else { item.updated };
            item.preview = l.preview.clone();
            if item.is_generic_name() && !l.is_generic_name() {
                item.name = l.name.clone();
            }
        }
        out.push(item);
    }
    (out, None)
}

/// Value paired with a detailsStatLeft label, e.g. Posted / File Size.
fn stat_right(html: &str, label: &str) -> Option<String> {
    let index = html.split("detailsStatLeft").skip(1).position(|part| {
        part.split_once('>').and_then(|(_,t)|t.split_once('<')).is_some_and(|(v,_)|v.trim()==label)
    })?;
    let seg = html.split("detailsStatRight").nth(index+1)?;
    let gt = seg.find('>')? + 1;
    let rest = &seg[gt..];
    let end = rest.find('<')?;
    let text = decode_entities(rest[..end].trim()).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn parse_detail_html(html: &str) -> Detail {
    let mut d = Detail::default();
    d.published = stat_right(html, "Posted").and_then(|s| parse_steam_date(&s)).unwrap_or(0);
    d.updated = stat_right(html, "Updated").and_then(|s| parse_steam_date(&s)).unwrap_or(0);
    d.download_bytes = stat_right(html, "File Size").and_then(|s| parse_size(&s)).unwrap_or(0);
    d.subscribers = stat_right(html, "Subscribers").and_then(|s| first_number(&s)).unwrap_or(0);
    if d.subscribers==0 {
        d.subscribers=html.split_once("Current Subscribers").and_then(|(before,_)|
            before.rsplit_once("</td>").and_then(|(t,_)|t.rsplit_once('>')).and_then(|(_,n)|first_number(n))
        ).unwrap_or_default();
    }
    d.preview_url = attr_after(html, "og:image", "content").or_else(|| preview_url_in(html));
    if let Some(t) = attr_after(html, "og:title", "content") {
        let t = t.strip_prefix("Steam Workshop::").map(|x| x.trim().to_string()).unwrap_or(t);
        if !t.is_empty() {
            d.title = Some(t);
        }
    }
    if d.title.is_none() {
        d.title = text_after(html, "workshopTitle")
            .or_else(|| text_after(html, "workshopItemTitle"))
            .map(|t| strip_tags(&t));
    }
    d
}

/// "123.456 MB" / "45.67 KB" / "1.5 GB" / plain byte counts -> bytes.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.replace(',', "");
    let mut parts = s.split_whitespace();
    let value: f64 = parts.next()?.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let unit = parts.next().unwrap_or("B").to_uppercase();
    let mult: f64 = match unit.as_str() {
        "B" | "BYTE" | "BYTES" => 1.0,
        "KB" | "KIB" => 1_000.0,
        "MB" | "MIB" => 1_000_000.0,
        "GB" | "GIB" => 1_000_000_000.0,
        "TB" | "TIB" => 1_000_000_000_000.0,
        _ => return None,
    };
    Some((value * mult).round() as u64)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Steam date like "12 Jan, 2020 @ 3:04pm" -> Unix seconds (UTC). 0 on failure.
fn parse_steam_date(s: &str) -> Option<u64> {
    fn month(name: &str) -> Option<u32> {
        Some(match &name.get(..3)?.to_lowercase()[..] {
            "jan" => 1, "feb" => 2, "mar" => 3, "apr" => 4, "may" => 5, "jun" => 6,
            "jul" => 7, "aug" => 8, "sep" => 9, "oct" => 10, "nov" => 11, "dec" => 12,
            _ => return None,
        })
    }
    let clean: String = s.chars().filter(|c| *c != '@' && *c != ',').collect();
    let toks: Vec<&str> = clean.split_whitespace().collect();
    if toks.len() < 3 {
        return None;
    }
    // toks: [day, Mon, year, time(am|pm)]
    let (day,mon):(u32,u32) = if let Some(mon)=month(toks[0]) {
        (toks[1].parse().ok()?,mon)
    } else { (toks[0].parse().ok()?,month(toks[1])?) };
    let year: i64 = if toks[2].contains(':') {
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()/86400;
        (1970..=2200).rev().find(|&y|days_from_civil(y,1,1)<=now as i64)?
    } else {toks[2].parse().ok()?};
    if !(1970..=2200).contains(&year) || !(1..=31).contains(&day){return None;}
    let (mut hh, mut mm) = (0i64, 0i64);
    if let Some(t) = toks.get(3) {
        let lower = t.to_lowercase();
        let (digits, pm) = if let Some(x) = lower.strip_suffix("pm") {
            (x, true)
        } else if let Some(x) = lower.strip_suffix("am") {
            (x, false)
        } else {
            (lower.as_str(), false)
        };
        let mut it = digits.split(':');
        hh = it.next()?.parse().ok()?;
        mm = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        if pm && hh < 12 {
            hh += 12;
        } else if !pm && hh == 12 {
            hh = 0;
        }
    }
    let secs = days_from_civil(year, mon, day) * 86_400 + hh * 3600 + mm * 60;
    u64::try_from(secs).ok().filter(|v| *v > 0)
}

// --- Thumbnail cache (bounded, real image bytes only) ---

fn preview_cache_dir() -> PathBuf {
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("OpenARK").join("workshop-cache");
    }
    std::env::temp_dir().join("openark-workshop-cache")
}

pub fn cached_preview_path(id: u64) -> Option<PathBuf> {
    cached_preview(id)
}

fn cached_preview(id: u64) -> Option<PathBuf> {
    let dir = preview_cache_dir();
    for ext in ["jpg", "png", "webp", "gif"] {
        let p = dir.join(format!("{id}.{ext}"));
        if fs::metadata(&p).map(|m| m.len() > 0).unwrap_or(false) {
            return Some(p);
        }
    }
    None
}

fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("png")
    } else if bytes.starts_with(b"GIF8") {
        Some("gif")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn thumbnail_url_allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split('/').next().unwrap_or("");
    host == "images.steamusercontent.com"
        || host.ends_with(".steamusercontent.com")
        || host == "shared.akamai.steamstatic.com"
        || host.ends_with(".steamstatic.com")
}

// --- HTTPS fetch (Windows only; ureq is a Windows dependency) ---

#[cfg(windows)]
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_global(Some(std::time::Duration::from_secs(12)))
        .build()
        .into()
}

#[cfg(windows)]
fn fetch_bytes_with(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    agent
        .get(url)
        .header("User-Agent", "OpenARK-launcher")
        .call()
        .map_err(|_| "Steam Workshop request failed.".to_string())?
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|_| "Steam Workshop response incomplete.".to_string())
}

#[cfg(windows)]
fn fetch_text_with(agent: &ureq::Agent, url: &str, limit: u64) -> Result<String, String> {
    let bytes = fetch_bytes_with(agent, url, limit)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(windows)]
fn fetch_text(url: &str, limit: u64) -> Result<String, String> {
    fetch_text_with(&agent(), url, limit)
}

#[cfg(windows)]
fn download_thumbnail(agent: &ureq::Agent, item: &mut Mod) {
    if let Some(p) = fetch_thumbnail(agent, item) {
        item.preview = Some(p);
    }
}

/// Fetch and cache one thumbnail without mutating the row, for use from
/// parallel background threads. The on-disk cache keeps repeat visits free.
#[cfg(windows)]
fn fetch_thumbnail(agent: &ureq::Agent, item: &Mod) -> Option<PathBuf> {
    if let Some(p) = &item.preview {
        return Some(p.clone());
    }
    if let Some(p) = cached_preview(item.id) {
        return Some(p);
    }
    let url = item.preview_url.as_ref()?;
    if !thumbnail_url_allowed(url) {
        return None;
    }
    let url = format!("{}?imw=160&imh=160&ima=fit&impolicy=Letterbox",url.split('?').next().unwrap_or(url));
    let bytes = fetch_bytes_with(agent, &url, MAX_THUMB).ok()?;
    let ext = image_ext(&bytes)?;
    let dir = preview_cache_dir();
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.{ext}", item.id));
    fs::write(&path, &bytes).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROWSE_FIXTURE: &str = r##"
    <div class="workshopItem" data-publishedfileid="111">
      <a class="igm" href="https://steamcommunity.com/sharedfiles/filedetails/?id=111">
      <img class="workshopItemPreviewImage" src="https://images.steamusercontent.com/ugc/1/ABC/?imw=256">
      </a>
      <div class="workshopItemTitle ellipsis">Ark &amp; Co</div>
      <div class="subscribers">1,234 Subscribers</div>
    </div>
    <div class="workshopItem" data-publishedfileid="222">
      <img class="workshopItemPreviewImage" src="https://images.steamusercontent.com/ugc/2/DEF/?imw=256">
      <div class="workshopItemTitle ellipsis">Second Mod</div>
    </div>
    "##;

    const DETAIL_FIXTURE: &str = r##"
    <meta property="og:title" content="Steam Workshop::Ark &amp; Co">
    <meta property="og:image" content="https://images.steamusercontent.com/ugc/1/ABC/?imw=500">
    <div class="detailsStatLeft">Posted</div><div class="detailsStatRight">12 Jan, 2020 @ 3:04pm</div>
    <div class="detailsStatLeft">Updated</div><div class="detailsStatRight">13 Jan, 2020 @ 3:04pm</div>
    <div class="detailsStatLeft">File Size</div><div class="detailsStatRight">123.456 MB</div>
    <div class="detailsStatLeft">Subscribers</div><div class="detailsStatRight">1,234</div>
    "##;

    #[test]
    fn reads_names_and_pending_updates() {
        assert_eq!(mod_name(b"\x04\0\0\0Ark\0").unwrap(), "Ark");
        assert!(mod_name(&i32::MIN.to_le_bytes()).is_none());
        let mut items = BTreeMap::new();
        manifest(
            r#""AppWorkshop" { "WorkshopItemsInstalled" {"7" {"size" "500"}} "WorkshopItemDetails" {"7" {"manifest" "8" "latest_manifest" "9"}}}"#,
            &mut items,
        );
        assert_eq!(items[&7].bytes, 500);
        assert!(items[&7].outdated);
    }

    #[test]
    fn parses_browse_fixture_and_merges_local_without_mixing_sizes() {
        let local = vec![Mod {
            id: 111,
            name: "Ark & Co".into(),
            bytes: 999,
            installed: true,
            downloaded: true,
            ..Default::default()
        }];
        let items = parse_browse_page(BROWSE_FIXTURE, &local).0;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, 111);
        assert_eq!(items[0].name, "Ark & Co");
        assert_eq!(items[0].subscribers, 1234);
        assert!(items[0].preview_url.as_deref().unwrap().contains("steamusercontent"));
        // Local bytes stay local; Steam size is unknown from browse alone.
        assert_eq!(items[0].bytes, 999);
        assert_eq!(items[0].download_bytes, 0);
        assert!(items[0].installed && items[0].downloaded);
        assert_eq!(items[1].id, 222);
        assert_eq!(items[1].bytes, 0);
    }

    #[test]
    fn parses_detail_fixture() {
        let d = parse_detail_html(DETAIL_FIXTURE);
        assert_eq!(d.title.as_deref(), Some("Ark & Co"));
        assert_eq!(d.published, 1_578_841_440); // 2020-01-12 15:04 UTC
        assert_eq!(d.updated, 1_578_927_840);
        assert_eq!(d.download_bytes, 123_456_000);
        assert_eq!(d.subscribers, 1234);
        assert!(d.preview_url.unwrap().contains("steamusercontent"));
    }

    #[test]
    fn parses_sizes_and_dates_gracefully() {
        assert_eq!(parse_size("45.67 KB"), Some(45_670));
        assert_eq!(parse_size("1.5 GB"), Some(1_500_000_000));
        assert_eq!(parse_size("42"), Some(42));
        assert_eq!(parse_size("bogus"), None);
        assert_eq!(parse_steam_date("12 Jan, 2020 @ 3:04pm"), Some(1_578_841_440));
        assert_eq!(parse_steam_date("1 Feb, 2021 @ 12:00am"), Some(1_612_137_600));
        assert_eq!(parse_steam_date("nonsense"), None);
    }

    #[test]
    fn browse_url_is_real_public_endpoint_with_paging_and_search() {
        let u = browse_url("", 7);
        assert!(u.starts_with("https://steamcommunity.com/workshop/browse/?appid=346110&"));
        assert!(u.contains("browsesort=trend"));
        assert!(u.contains("p=2"));
        assert!(u.contains("numperpage=30"));
        let s = browse_url("s p+", 0);
        assert!(s.contains("p=1"));
        assert!(s.contains("searchtext=s%20p%2B"));
    }

    #[test]
    fn pagination_is_five_per_page_one_based() {
        let items: Vec<Mod> = (0..12u64).map(|id| Mod { id, ..Default::default() }).collect();
        assert_eq!(paginate(&items, 1).iter().map(|m| m.id).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);
        assert_eq!(paginate(&items, 2).iter().map(|m| m.id).collect::<Vec<_>>(), vec![5, 6, 7, 8, 9]);
        assert_eq!(paginate(&items, 3).len(), 2);
        assert!(paginate(&items, 4).is_empty());
        assert_eq!(paginate(&items, 0).len(), 5);
    }

    #[test]
    fn local_more_knows_the_last_page() {
        let local: Vec<Mod> = (0..12u64).map(|id| Mod { id, name: format!("m{id}"), ..Default::default() }).collect();
        assert!(local_page_more(&local, "", 1).1);
        assert!(local_page_more(&local, "", 2).1);
        let (last, more) = local_page_more(&local, "", 3);
        assert_eq!(last.len(), 2);
        assert!(!more);
        // Exactly five filtered results fill one page and have no next.
        assert!(!local_page_more(&local[..5], "", 1).1);
    }

    #[test]
    fn detail_summary_comes_from_the_page() {
        let html = r#"<meta property="og:description" content="Adds  &amp;  things."><div class="workshopDescription">Long text</div>"#;
        assert_eq!(detail_summary(html), "Adds & things.");
        assert_eq!(detail_summary("<p>nothing</p>"), "");
    }

    #[test]
    fn local_fallback_filters_by_query() {
        let local = vec![
            Mod { id: 1, name: "Ark Alpha".into(), subscribers: 5, ..Default::default() },
            Mod { id: 2, name: "Other".into(), ..Default::default() },
        ];
        let page = local_page_more(&local, "ark", 1).0;
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, 1);
        assert!(local_page_more(&local, "zzz", 1).0.is_empty());
    }

    #[test]
    fn thumbnail_rules_reject_non_images_and_foreign_hosts() {
        assert_eq!(image_ext(&[0xFF, 0xD8, 0xFF, 0x00]), Some("jpg"));
        assert_eq!(image_ext(&[0x89, b'P', b'N', b'G']), Some("png"));
        assert_eq!(image_ext(b"<html>nope"), None);
        assert!(thumbnail_url_allowed("https://images.steamusercontent.com/ugc/x"));
        assert!(!thumbnail_url_allowed("http://images.steamusercontent.com/ugc/x"));
        assert!(!thumbnail_url_allowed("https://example.com/x.jpg"));
    }
}

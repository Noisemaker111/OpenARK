// Browser rows keep the original server index, even when filtered or sorted.
// Stage 137: segmented filter bars (All/Tiny/OpenARK, All/Installed/Updates),
// rich Server/Mod cards on the frozen UiCtx API, responsive at any width.
use super::super::scroll::{filtered_servers, visible_range_vh};
use super::super::ui::{BadgeTone, ButtonStyle, Rect, UiCtx};
use super::*;
use windows_sys::Win32::Graphics::GdiPlus::GdipDrawImageRectI;

fn size(bytes: u64) -> String {
    match bytes {
        0 => "—".into(),
        1..=999 => format!("{bytes} B"),
        1000..=999_999 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..=9_999_999 => format!("{:.2} MB", bytes as f64 / 1e6),
        _ => crate::game::format_stream_bytes(bytes),
    }
}

fn is_leap(y: u32) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// UTC (year, month 1-12, day) for a unix timestamp.
fn civil(ts: u64) -> Option<(u32, u32, u32)> {
    if ts == 0 {
        return None;
    }
    let mut days = ts / 86400;
    let mut y = 1970u32;
    loop {
        let n = if is_leap(y) { 366 } else { 365 };
        if days < n {
            break;
        }
        days -= n;
        y += 1;
        if y > 2200 {
            return None;
        }
    }
    let leap = is_leap(y);
    let months: [(u32, u32); 12] = [
        (1, 31),
        (2, if leap { 29 } else { 28 }),
        (3, 31),
        (4, 30),
        (5, 31),
        (6, 30),
        (7, 31),
        (8, 31),
        (9, 30),
        (10, 31),
        (11, 30),
        (12, 31),
    ];
    for (m, n) in months {
        let n = n as u64;
        if days < n {
            return Some((y, m, (days + 1) as u32));
        }
        days -= n;
    }
    None
}

#[allow(dead_code)]
fn year(ts: u64) -> Option<u32> {
    civil(ts).map(|(y, _, _)| y)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Honest "Mon YYYY" for a unix timestamp ("—" when unknown).
fn mon_year(ts: u64) -> String {
    match civil(ts) {
        Some((y, m, _)) => format!("{} {}", MONTHS[(m - 1) as usize], y),
        None => "—".into(),
    }
}

/// Honest size label: local bytes read "on disk", Steam-published bytes
/// read "download" — never mixed (see workshop.rs).
fn honest_size(m: &crate::workshop::Mod) -> String {
    if m.bytes > 0 {
        format!("{} on disk", size(m.bytes))
    } else if m.download_bytes > 0 {
        format!("{} download", size(m.download_bytes))
    } else {
        "—".into()
    }
}

/// Unified status badge (text, tone) for a mod row/detail.
fn mod_status_badge(m: &crate::workshop::Mod) -> (&'static str, BadgeTone) {
    match m.status() {
        "Update available" => ("Update available", BadgeTone::Warning),
        "Installed" => ("Installed", BadgeTone::Accent),
        "Local copy" => ("Local copy", BadgeTone::Success),
        "Downloaded" => ("Downloaded", BadgeTone::Success),
        _ => ("Pending", BadgeTone::Muted),
    }
}

fn count_label(n: u64) -> String {
    match n {
        0 => "—".into(),
        1_000_000.. => format!("{:.2}M", n as f64 / 1e6),
        1_000.. => format!("{},{:03}", n / 1000, n % 1000),
        _ => n.to_string(),
    }
}

// ---- Responsive layout (pure, unit-tested at 560 and 900 px wide) ----------

/// Filter bar geometry: search row on top, segmented pills + count below.
/// Fixed-width controls never overlap; the search box flexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FilterLayout {
    pub search: Rect,
    pub pills: [Rect; 3],
    /// Servers: Sort button (search row). Mods: ModSort button (pills row).
    pub sort: Rect,
    /// Right-most search-row button (Refresh / Workshop-My mods mode).
    pub right_btn: Rect,
    /// Middle search-row button (Mods: Search). Zero-width on Servers.
    pub mid_btn: Rect,
    pub count: Rect,
}

pub(super) fn filter_layout(view_w: i32, mods: bool) -> FilterLayout {
    let sbx = scrollbar_x(view_w);
    let row_right = (sbx - 4).max(220);
    let left = 20;
    let row1_y = 158;
    let row_h = 30;
    let pill_y = 192;
    let pill_h = 26;
    let pill_ws: [i32; 3] = if mods { [56, 86, 88] } else { [56, 56, 88] };
    let mut pills = [Rect::new(0, pill_y, 0, pill_h); 3];
    let mut px = left;
    for (i, w) in pill_ws.iter().enumerate() {
        pills[i] = Rect::new(px, pill_y, *w, pill_h);
        px += *w + 6;
    }
    // Count sits right-aligned after the pills (and, on Mods, after the
    // ModSort button that shares the pills row) — never overlapping either.
    let count_x = (row_right - 210).max(px + if mods { 118 } else { 0 });
    let count = Rect::new(count_x, pill_y, (row_right - count_x).max(0), pill_h);
    if mods {
        let mode_w = 112;
        let search_btn_w = 76;
        let right_btn = Rect::new(row_right - mode_w, row1_y, mode_w, row_h);
        let mid_btn = Rect::new(right_btn.x - 8 - search_btn_w, row1_y, search_btn_w, row_h);
        let search = Rect::new(left, row1_y, (mid_btn.x - 8 - left).max(80), row_h);
        let sort = Rect::new(px + 2, pill_y, 110, pill_h);
        FilterLayout { search, pills, sort, right_btn, mid_btn, count }
    } else {
        let refresh_w = 85;
        let sort_w = 110;
        let right_btn = Rect::new(row_right - refresh_w, row1_y, refresh_w, row_h);
        let sort = Rect::new(right_btn.x - 8 - sort_w, row1_y, sort_w, row_h);
        let search = Rect::new(left, row1_y, (sort.x - 8 - left).max(80), row_h);
        let mid_btn = Rect::new(0, row1_y, 0, row_h);
        FilterLayout { search, pills, sort, right_btn, mid_btn, count }
    }
}

/// Server card internals: dot + accent bar left, flexible middle, Join right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ServerCardLayout {
    pub card: Rect,
    pub dot_cx: i32,
    pub dot_cy: i32,
    pub accent: Rect,
    pub middle: Rect,
    pub join: Rect,
}

pub(super) fn server_card_layout(card: Rect) -> ServerCardLayout {
    let join_w = 76;
    let join = Rect::new(card.right() - 10 - join_w, card.y + (card.h - 32) / 2, join_w, 32);
    let middle = Rect::new(card.x + 36, card.y + 7, (join.x - 10 - (card.x + 36)).max(40), card.h - 14);
    ServerCardLayout {
        card,
        dot_cx: card.x + 17,
        dot_cy: card.y + card.h / 2,
        accent: Rect::new(card.x + 1, card.y + 9, 4, card.h - 18),
        middle,
        join,
    }
}

/// Mod card internals: 48x48 thumbnail left, flexible middle, Steam right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ModCardLayout {
    pub card: Rect,
    pub thumb: Rect,
    pub middle: Rect,
    pub steam: Rect,
}

pub(super) fn mod_card_layout(card: Rect) -> ModCardLayout {
    let steam_w = 84;
    let steam = Rect::new(card.right() - 10 - steam_w, card.y + (card.h - 32) / 2, steam_w, 32);
    let thumb = Rect::new(card.x + 8, card.y + (card.h - 48) / 2, 48, 48);
    let middle = Rect::new(thumb.right() + 10, card.y + 7, (steam.x - 10 - (thumb.right() + 10)).max(40), card.h - 14);
    ModCardLayout { card, thumb, middle, steam }
}

/// Pixel offset of displayed row `i` (virtualized-range index), so only the
/// viewport rows are painted and hit-tested no matter how long the list is.
fn row_y(lib: &Library, i: usize) -> i32 {
    LIST_TOP + i as i32 * ROW_H - lib.scroll_px
}

/// Scrollbar thumb (top, height in logical px) for `total` rows, or None
/// when everything fits (no bar drawn then).
pub(crate) fn scrollbar_thumb(scroll_px: i32, total: usize, view_h: i32) -> Option<(i32, i32)> {
    let vh = view_h.max(ROW_H);
    let content = total as i32 * ROW_H;
    if content <= vh {
        return None;
    }
    let thumb_h = (vh as i64 * vh as i64 / content as i64).clamp(18, vh as i64) as i32;
    let max_scroll = (content - vh).max(1);
    let clamped = (scroll_px as i64).clamp(0, max_scroll as i64);
    let top = LIST_TOP + (clamped * (vh - thumb_h) as i64 / max_scroll as i64) as i32;
    Some((top, thumb_h))
}

/// Default-height wrapper kept for tests/callers without a live window.
#[allow(dead_code)]
pub(crate) fn scrollbar_thumb_default(scroll_px: i32, total: usize) -> Option<(i32, i32)> {
    scrollbar_thumb(scroll_px, total, VIEW_H)
}

fn map_colors(name: &str) -> (u32, u32, u32) {
    match name {
        "The Island" | "TheIsland" => (0xff60c5c4, 0xff298d82, 0xff144d50),
        "Ragnarok" => (0xffa8d1ed, 0xff547fa1, 0xff263d65),
        "Aberration" => (0xffcd94fe, 0xff8142aa, 0xff41295b),
        "Extinction" => (0xfff7ad77, 0xffb75c45, 0xff592f36),
        "Genesis" => (0xff64c9ec, 0xff397eb1, 0xff21456b),
        _ => (0xff90d69c, 0xff469080, 0xff1e5156),
    }
}

fn icon(g: *mut GpGraphics, dpi: u32, x: i32, y: i32, side: i32, name: &str) {
    let s = |n| sc(n, dpi);
    let (sky, ridge, land) = map_colors(name);
    unsafe {
        fill_round_rect(g, s(x), s(y), s(side), s(side), s(8) as f32, sky);
        fill_round_rect(g, s(x + side * 7 / 12), s(y + 7), s(11), s(11), s(6) as f32, 0xfffff3c4);
        let seed = name.bytes().fold(0i32, |a, c| a + c as i32);
        for (color, base, shift) in [(ridge, side * 2 / 5, seed % 13), (land, side * 3 / 5, seed % 19 + 13)] {
            for i in 0..side {
                let height = y + base + ((i + shift) % 32 - 16).abs() * 2 / 3;
                let inset = (5 - i.min(side - 1 - i)).max(0);
                fill_rect(
                    g,
                    s(x + i),
                    s(height),
                    s(x + i + 1) - s(x + i),
                    s(y + side - inset) - s(height),
                    color,
                );
            }
        }
        fill_round_rect(g, s(x + 9), s(y + side - 10), s(21), s(2), s(1) as f32, sky);
        fill_round_rect(g, s(x + 16), s(y + side - 6), s(9), s(1), s(1) as f32, sky);
    }
}

fn thumbnail(g: *mut GpGraphics, dpi: u32, x: i32, y: i32, side: i32, preview: Option<std::path::PathBuf>, fallback: &str, lib: &mut Library) {
    if let Some(path) = preview {
        let img = super::cached_image(lib, &path);
        if img != 0 {
            unsafe {
                if GdipDrawImageRectI(g, std::ptr::with_exposed_provenance_mut(img), sc(x, dpi), sc(y, dpi), sc(side, dpi), sc(side, dpi)) == 0 {
                    return;
                }
            }
        }
    }
    icon(g, dpi, x, y, side, fallback);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    g: *mut GpGraphics,
    hdc: HDC,
    dpi: u32,
    lib: &mut Library,
    view_w: i32,
    view_h: i32,
    rows: &[Server],
    ui: &mut UiCtx,
    selected_server: Option<&str>,
) {
    let theme = *ui.theme;
    let fonts = *ui.fonts;
    let s = |n| sc(n, dpi);
    // Responsive geometry derived from the live window size.
    let vh_list = list_view_height(view_h);
    let lb = list_bottom(view_h);
    let sbx = scrollbar_x(view_w);
    let row_right = (sbx - 4).max(220);
    let row_w = (row_right - 18).max(120);
    let mods = lib.tab == 2;

    // ---- Mod detail view ----------------------------------------------------
    if let Some(m) = lib.detail.and_then(|index| lib.mods.get(index)).cloned().filter(|_| mods) {
        ui.button(ControlId::Back, ButtonStyle::Secondary, Rect::new(22, 158, 90, 32), "‹ Back", true);
        ui.button(
            ControlId::Workshop(m.id),
            ButtonStyle::Primary,
            Rect::new(row_right - 209, 158, 209, 32),
            "Open in Steam Workshop ↗",
            true,
        );
        { let (prev, name) = (m.preview.clone(), m.name.clone()); thumbnail(g, dpi, 26, 210, 104, prev, &name, lib); }
        ui.text_wrap(fonts.bold, theme.ink, Rect::new(148, 206, row_right - 148, 42), &m.name);
        let (status_text, status_tone) = mod_status_badge(&m);
        ui.badge_auto(148, 252, 20, status_text, status_tone);
        ui.text_line(fonts.small, theme.muted, Rect::new(148, 278, row_right - 148, 22), &m.categories, false);
        ui.text_line(fonts.small, theme.muted, Rect::new(148, 302, row_right - 148, 24), &format!("Workshop ID  {}", m.id), false);
        let facts = [
            ("Download", size(m.download_bytes)),
            ("On disk", size(m.bytes)),
            ("Published", mon_year(m.published)),
            ("Updated", mon_year(m.updated)),
            ("Subscribers", count_label(m.subscribers)),
            ("Favorites", count_label(m.favorites)),
        ];
        let card = Rect::new(22, 340, row_w - 8, 108);
        ui.card(card);
        let fact_step = ((card.w - 20) / 2).max(140);
        for (i, (label, value)) in facts.iter().enumerate() {
            let x = card.x + 10 + (i % 2) as i32 * fact_step;
            let y = card.y + 8 + (i / 2) as i32 * 33;
            ui.text_line(fonts.small, theme.muted, Rect::new(x, y, 108, 32), label, false);
            ui.text_line(fonts.bold, theme.ink, Rect::new(x + 112, y, fact_step - 118, 32), value, false);
        }
        ui.text_wrap(fonts.body, theme.muted, Rect::new(26, card.bottom() + 12, row_w - 16, 120), &m.summary);
        return;
    }

    // ---- Segmented filter bar ----------------------------------------------
    let indices = if mods {
        lib.filtered_mods()
    } else {
        filtered_servers(lib, rows)
    };
    let count = indices.len();
    let total_rows = count + usize::from(mods && lib.loading_more);
    let fl = filter_layout(view_w, mods);
    // Search box (flexible width) + prompt/query text.
    ui.card(fl.search);
    ui.button(ControlId::Search, ButtonStyle::HitOnly, fl.search, "", true);
    let prompt = if mods && lib.local_only {
        "Search my mods"
    } else if mods {
        "Search Workshop"
    } else {
        "Server or map"
    };
    let input = if lib.typing {
        format!("{}│", lib.search)
    } else if lib.search.is_empty() {
        prompt.to_string()
    } else {
        lib.search.clone()
    };
    ui.text_line(
        fonts.body,
        if lib.typing || !lib.search.is_empty() { theme.ink } else { theme.muted },
        fl.search.inset_xy(12, 0),
        &input,
        false,
    );
    if mods {
        ui.button(ControlId::Submit, ButtonStyle::Secondary, fl.mid_btn, "Search", !lib.loading);
        let mode_label = if lib.local_only { "My mods" } else { "Workshop" };
        ui.button(ControlId::Filter, ButtonStyle::Secondary, fl.right_btn, mode_label, !lib.loading);
        let pill_labels = ["All", "Installed", "Updates"];
        for (i, label) in pill_labels.iter().enumerate() {
            ui.button(
                ControlId::ModFilter(i as u8),
                ButtonStyle::Pill { active: lib.mod_filter as usize == i },
                fl.pills[i],
                label,
                true,
            );
        }
        let sort_label = ["Popular", "Name ↑", "Updated ↓"][lib.mod_sort as usize];
        ui.button(ControlId::ModSort, ButtonStyle::Secondary, fl.sort, sort_label, true);
    } else {
        let sort_label = ["Recent", "Ping ↑", "Players ↓"][lib.server_sort as usize];
        ui.button(ControlId::Sort, ButtonStyle::Secondary, fl.sort, sort_label, true);
        ui.button(ControlId::Refresh, ButtonStyle::Secondary, fl.right_btn, "Refresh", lib.pending == 0);
        let pill_labels = ["All", "Tiny", "OpenARK"];
        for (i, label) in pill_labels.iter().enumerate() {
            ui.button(
                ControlId::ServerFilter(i as u8),
                ButtonStyle::Pill { active: lib.server_filter as usize == i },
                fl.pills[i],
                label,
                true,
            );
        }
    }
    // Count text, right-aligned in its rect.
    let count_text = if mods {
        if lib.loading {
            "Loading Workshop…".to_string()
        } else if lib.loading_more {
            "Loading more…".to_string()
        } else if let Some(total) = lib.mod_total.filter(|_| !lib.local_only) {
            format!("{} of {} mods", count_label(lib.mods.len() as u64), count_label(total))
        } else {
            format!("{} mods", count_label(count as u64))
        }
    } else if lib.pending > 0 {
        "Checking servers…".to_string()
    } else {
        format!("{} servers", count_label(count as u64))
    };
    ui.text_line(fonts.small, theme.muted, fl.count, &count_text, true);

    if count == 0 {
        let msg = if mods && lib.loading {
            "Loading Workshop…"
        } else if !mods && lib.pending > 0 && lib.info.is_empty() {
            "Checking servers…"
        } else if mods && lib.mod_filter == 2 {
            "No mods with updates available"
        } else if mods && lib.mod_filter == 1 {
            "No installed mods here"
        } else if mods && lib.local_only && lib.search.trim().is_empty() {
            "No mods downloaded yet. Switch to Workshop to browse."
        } else if mods && lib.local_only {
            "No matching local mods"
        } else if mods {
            "No matching mods"
        } else if lib.server_filter == 1 && lib.pending == 0 {
            "No servers here offer Tiny Install"
        } else if lib.server_filter == 2 && lib.pending == 0 {
            "No OpenARK servers here"
        } else {
            "No matching servers"
        };
        ui.text_line(fonts.body, theme.muted, Rect::new(20, 260, row_right - 20, 34), msg, false);
    }

    // Virtualized: only the rows intersecting the viewport, plus one above
    // and below, are painted (and get hit rects), whatever the list length.
    unsafe {
        use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, ExtSelectClipRgn, RGN_COPY};
        use windows_sys::Win32::Graphics::GdiPlus::GdipSetClipRect;
        let clip = CreateRectRgn(s(16), s(LIST_TOP), s(view_w), s(lb));
        ExtSelectClipRgn(hdc, clip, RGN_COPY);
        GdipSetClipRect(
            g,
            s(16) as f32,
            s(LIST_TOP) as f32,
            (s(view_w) - s(16)) as f32,
            s(vh_list) as f32,
            0,
        );
    }
    let (first, last) = visible_range_vh(lib.scroll_px, total_rows, vh_list);
    for row in first..last {
        let y = row_y(lib, row);
        if mods && row >= count && lib.loading_more {
            ui.text_line(fonts.small, theme.muted, Rect::new(83, y, 300, ROW_H), "Loading more…", false);
            continue;
        }
        if mods {
            let Some(&mod_index) = indices.get(row) else { break };
            let Some(m) = lib.mods.get(mod_index).cloned() else { break };
            let card = Rect::new(18, y + 1, row_w, ROW_H - 2);
            let lay = mod_card_layout(card);
            let hovered = ui.hovered == Some(ControlId::Details(mod_index)) || ui.hovered == Some(ControlId::Workshop(m.id));
            if hovered {
                ui.card_accent(card, 0xff4e_a3ad);
            } else {
                ui.card(card);
            }
            // Row hit excludes the Steam button so it stays clickable.
            ui.button(
                ControlId::Details(mod_index),
                ButtonStyle::HitOnly,
                Rect::new(card.x, card.y, (lay.steam.x - 6 - card.x).max(40), card.h),
                "",
                true,
            );
            { let (prev, name) = (m.preview.clone(), m.name.clone()); thumbnail(g, dpi, lay.thumb.x, lay.thumb.y, lay.thumb.w, prev, &name, lib); }
            let (status_text, status_tone) = mod_status_badge(&m);
            let badge_w = ui.measure(fonts.small, status_text) + 24;
            let title_w = (lay.middle.w - badge_w - 8).max(60);
            ui.text_line(fonts.bold, theme.ink, Rect::new(lay.middle.x, lay.middle.y, title_w, 22), &m.name, false);
            let bx = lay.middle.x + title_w + 8;
            if bx + badge_w <= lay.middle.right() {
                ui.badge_auto(bx, lay.middle.y + 2, 18, status_text, status_tone);
            }
            let mut meta = format!("{} · Updated {}", honest_size(&m), mon_year(if m.updated > 0 { m.updated } else { m.published }));
            if m.subscribers > 0 {
                meta.push_str(&format!(" · {} subs", count_label(m.subscribers)));
            }
            if let Some(cat) = m.categories.split(" · ").next().filter(|c| !c.is_empty()) {
                meta.push_str(&format!(" · {cat}"));
            }
            ui.text_line(fonts.small, theme.muted, Rect::new(lay.middle.x, lay.middle.y + 24, lay.middle.w, 18), &meta, false);
            ui.button(ControlId::Workshop(m.id), ButtonStyle::Ghost, lay.steam, "Steam ↗", true);
        } else {
            let Some(&index) = indices.get(row) else { break };
            let r = rows[index].clone();
            let key = r.key();
            let info = lib.info.get(&key);
            let map = info.map(|v| v.map.as_str()).filter(|v| !v.is_empty()).unwrap_or(&r.map).to_string();
            let selected = selected_server == Some(key.as_str());
            let hovered = ui.hovered == Some(ControlId::SelectServer(index)) || ui.hovered == Some(ControlId::Recent(index));
            let card = Rect::new(18, y + 1, row_w, ROW_H - 2);
            let lay = server_card_layout(card);
            if selected {
                ui.card_accent(card, theme.accent);
            } else if hovered {
                ui.card_accent(card, 0xff4e_a3ad);
            } else {
                ui.card(card);
            }
            // Map accent bar along the card's left edge.
            let (sky, _, _) = map_colors(&map);
            unsafe {
                fill_round_rect(g, s(lay.accent.x), s(lay.accent.y), s(lay.accent.w), s(lay.accent.h), s(2) as f32, sky);
            }
            let dot_tone = if info.is_some() {
                BadgeTone::Success
            } else if lib.queried.contains(&key) {
                BadgeTone::Danger
            } else {
                BadgeTone::Muted
            };
            ui.status_dot(lay.dot_cx, lay.dot_cy, 5, dot_tone);
            // Row hit excludes the Join button so it stays clickable.
            ui.button(
                ControlId::SelectServer(index),
                ButtonStyle::HitOnly,
                Rect::new(card.x, card.y, (lay.join.x - 6 - card.x).max(40), card.h),
                "",
                true,
            );
            // Line 1: full name + flowing badges.
            let mut badges: Vec<(String, BadgeTone)> = Vec::new();
            if r.is_cluster() {
                badges.push(("OpenARK".into(), BadgeTone::Accent));
            }
            if let Some(v) = info {
                if v.origin.is_some() {
                    badges.push(("Tiny".into(), BadgeTone::Success));
                }
                if !v.mods.is_empty() {
                    badges.push((format!("{} mods", v.mods.len()), BadgeTone::Muted));
                }
                if v.locked {
                    badges.push(("Locked".into(), BadgeTone::Warning));
                }
            }
            let badges_w: i32 = badges.iter().map(|(t, _)| ui.measure(fonts.small, t) + 24 + 6).sum();
            let name_w = (lay.middle.w - badges_w).max(50);
            ui.text_line(fonts.bold, theme.ink, Rect::new(lay.middle.x, lay.middle.y, name_w, 22), &r.name, false);
            let mut bx = lay.middle.x + name_w + 6;
            for (text, tone) in &badges {
                let bw = ui.measure(fonts.small, text) + 24;
                if bx + bw > lay.middle.right() {
                    break;
                }
                bx += ui.badge_auto(bx, lay.middle.y + 2, 18, text, *tone) + 6;
            }
            // Line 2: muted meta segments (ping gold at >= 100 ms).
            let meta_y = lay.middle.y + 24;
            let seg = |ui: &mut UiCtx, x: &mut i32, text: &str, color: u32| {
                let w = ui.measure(fonts.small, text);
                ui.text_line(fonts.small, color, Rect::new(*x, meta_y, w + 4, 18), text, false);
                *x += w + 4;
            };
            let mut mx = lay.middle.x;
            let map_text = if map.is_empty() { "—".to_string() } else { map.clone() };
            seg(ui, &mut mx, &format!("{map_text} · "), theme.muted);
            match info {
                Some(v) => {
                    seg(ui, &mut mx, &format!("{}/{} players · ", v.players, v.max), theme.muted);
                    let ping_color = if v.ping >= 100 { theme.warning } else { theme.muted };
                    seg(ui, &mut mx, &format!("{} ms", v.ping), ping_color);
                }
                None => {
                    seg(ui, &mut mx, "· —", theme.muted);
                }
            }
            if r.last_played > 0 {
                seg(ui, &mut mx, &format!(" · Played {}", crate::server_info::age(r.last_played)), theme.muted);
            }
            let style = if selected || r.is_cluster() {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Secondary
            };
            ui.button(ControlId::Recent(index), style, lay.join, "Join", true);
        }
    }
    unsafe {
        use windows_sys::Win32::Graphics::Gdi::SelectClipRgn;
        use windows_sys::Win32::Graphics::GdiPlus::GdipResetClip;
        let _ = SelectClipRgn(hdc, std::ptr::null_mut());
        let _ = GdipResetClip(g);
    }
    if let Some((thumb_top, thumb_h)) = scrollbar_thumb(lib.scroll_px, total_rows, vh_list) {
        unsafe {
            fill_rect(g, s(sbx), s(LIST_TOP), s(SCROLLBAR_W), s(vh_list), 0xff0d222b);
            let fill = if ui.hovered == Some(ControlId::Scrollbar) || lib.scroll_drag.is_some() {
                0xff4e_a3ad
            } else {
                0xff2b4d59
            };
            fill_round_rect(g, s(sbx + 1), s(thumb_top), s(SCROLLBAR_W - 2), s(thumb_h), s(3) as f32, fill);
        }
        ui.button(ControlId::Scrollbar, ButtonStyle::HitOnly, Rect::new(sbx, LIST_TOP, SCROLLBAR_W, vh_list), "", true);
    }
    if mods {
        ui.button(
            ControlId::Workshop(0),
            ButtonStyle::Ghost,
            Rect::new(21, lb + 9, 145, 30),
            "Steam Workshop ↗",
            true,
        );
        let label = if lib.loading {
            "Loading…".to_string()
        } else if lib.loading_more {
            "Loading more…".to_string()
        } else if let Some(total) = lib.mod_total.filter(|_| !lib.local_only) {
            format!("{} of {} mods", count_label(lib.mods.len() as u64), count_label(total))
        } else if !lib.search.trim().is_empty() {
            format!("\"{}\"", lib.search.trim())
        } else {
            String::new()
        };
        ui.text_line(fonts.small, theme.muted, Rect::new(172, lb + 9, row_right - 172, 30), &label, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_downloads_never_round_to_zero() {
        assert_eq!(size(60532), "61 KB");
        assert_eq!(size(1_000_000_000), "1.00 GB");
    }

    #[test]
    fn server_filters_keep_original_join_index() {
        let rows = launcher::cluster();
        let mut lib = Library::default();
        let info = |ping, players| crate::server_info::Info {
            map: String::new(),
            ping,
            players,
            max: 10,
            locked: false,
            origin: None,
            mods: Vec::new(),
            friends_list: None,
        };
        lib.info.insert(rows[0].key(), info(83, 8));
        lib.info.insert(rows[1].key(), info(34, 3));
        lib.server_sort = 1;
        assert_eq!(filtered_servers(&lib, &rows)[0], 1);
        lib.server_sort = 2;
        assert_eq!(filtered_servers(&lib, &rows)[0], 0);
        lib.search = "ragna".into();
        assert_eq!(filtered_servers(&lib, &rows), vec![1]);
        lib.tiny_only = true;
        assert!(filtered_servers(&lib, &rows).is_empty());
    }

    #[test]
    fn visible_range_is_viewport_only_for_huge_lists() {
        let (first, last) = visible_range_vh(62 * 5000 + 20, 10_000, VIEW_H);
        assert_eq!(first + 1, 5000);
        assert!(last - first <= 8, "range {first}..{last}");
        assert_eq!(visible_range_vh(0, 10_000, VIEW_H), (0, 6));
        assert_eq!(visible_range_vh(0, 0, VIEW_H), (0, 0));
        assert_eq!(visible_range_vh(999_999, 10_000, VIEW_H).1, 10_000);
    }

    #[test]
    fn scrollbar_thumb_shrinks_and_tracks_scroll() {
        assert_eq!(scrollbar_thumb(0, 5, VIEW_H), None);
        let (top0, h0) = scrollbar_thumb(0, 10_000, VIEW_H).unwrap();
        assert_eq!(top0, LIST_TOP);
        assert!(h0 >= 18 && h0 < VIEW_H);
        let (top_end, _) = scrollbar_thumb(VIEW_H * 100, 10_000, VIEW_H).unwrap();
        assert!(top_end > top0);
        assert!(top_end + h0 <= LIST_BOTTOM);
        let (_, h_small) = scrollbar_thumb(0, 20, VIEW_H).unwrap();
        assert!(h_small > h0);
    }

    #[test]
    fn scrollbar_thumb_uses_supplied_viewport_height() {
        assert_eq!(scrollbar_thumb(0, 5, 580), scrollbar_thumb(0, 5, VIEW_H));
        let (_, h_tall) = scrollbar_thumb(0, 100, 580).unwrap();
        let (_, h_base) = scrollbar_thumb(0, 100, VIEW_H).unwrap();
        assert!(h_tall > h_base);
        let (top_end, h) = scrollbar_thumb(999_999, 10_000, 580).unwrap();
        assert!(top_end + h <= LIST_TOP + 580);
    }

    #[test]
    fn mods_more_stops_at_total_and_on_empty_batch() {
        use super::super::super::scroll::mods_more;
        assert!(mods_more(30, Some(100), 30));
        assert!(!mods_more(100, Some(100), 30));
        assert!(!mods_more(30, Some(30), 30));
        assert!(!mods_more(30, Some(100), 0));
        assert!(mods_more(30, None, 30));
        assert!(!mods_more(12, None, 12));
    }

    #[test]
    fn utc_year_boundaries() {
        assert_eq!(year(0), None);
        assert_eq!(year(1_704_067_199), Some(2023));
        assert_eq!(year(1_704_067_200), Some(2024));
    }

    #[test]
    fn month_year_formatter() {
        assert_eq!(mon_year(0), "—");
        assert_eq!(mon_year(1_704_067_200), "Jan 2024");
        assert_eq!(mon_year(1_577_836_800), "Jan 2020"); // 2020-01-01 UTC
        assert_eq!(mon_year(1_609_459_200), "Jan 2021"); // 2021-01-01 UTC
        assert_eq!(mon_year(1_609_372_800), "Dec 2020"); // 2020-12-31 UTC
        assert_eq!(mon_year(1_582_934_400), "Feb 2020"); // 2020-02-29 (leap) UTC
        assert_eq!(mon_year(1_709_251_200), "Mar 2024"); // 2024-03-01 UTC (leap Feb passed)
    }

    #[test]
    fn honest_size_labels_say_on_disk_or_download() {
        let on_disk = crate::workshop::Mod { bytes: 142_000_000, download_bytes: 142_000_000, ..Default::default() };
        assert_eq!(honest_size(&on_disk), "142 MB on disk");
        let download_only = crate::workshop::Mod { bytes: 0, download_bytes: 12_000_000, ..Default::default() };
        assert_eq!(honest_size(&download_only), "12 MB download");
        let unknown = crate::workshop::Mod::default();
        assert_eq!(honest_size(&unknown), "—");
    }

    #[test]
    fn status_badge_tones_never_mix_categories() {
        let m = |f: &dyn Fn(&mut crate::workshop::Mod)| {
            let mut m = crate::workshop::Mod::default();
            f(&mut m);
            mod_status_badge(&m)
        };
        assert_eq!(m(&|m| m.outdated = true), ("Update available", BadgeTone::Warning));
        assert_eq!(m(&|m| { m.installed = true; m.downloaded = true; }), ("Installed", BadgeTone::Accent));
        assert_eq!(m(&|m| m.installed = true), ("Local copy", BadgeTone::Success));
        assert_eq!(m(&|m| m.downloaded = true), ("Downloaded", BadgeTone::Success));
        assert_eq!(m(&|_| {}), ("Pending", BadgeTone::Muted));
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    #[test]
    fn filter_bar_never_overlaps_at_560_or_900() {
        for vw in [560, 900] {
            for mods in [false, true] {
                let fl = filter_layout(vw, mods);
                let row_right = scrollbar_x(vw) - 4;
                let mut all: Vec<Rect> = vec![fl.search, fl.sort, fl.right_btn, fl.count];
                all.extend(fl.pills.iter().copied());
                if fl.mid_btn.w > 0 {
                    all.push(fl.mid_btn);
                }
                for r in &all {
                    assert!(r.x >= 20 && r.right() <= row_right, "rect {r:?} out of bounds vw={vw} mods={mods}");
                    assert!(r.w > 0, "empty control vw={vw} mods={mods}");
                }
                for i in 0..all.len() {
                    for j in i + 1..all.len() {
                        assert!(
                            !rects_overlap(all[i], all[j]),
                            "overlap {:?} vs {:?} vw={vw} mods={mods}",
                            all[i],
                            all[j]
                        );
                    }
                }
                assert!(fl.search.w >= 90, "search too cramped vw={vw}: {}", fl.search.w);
                // Pills row sits above the list top and below the search row.
                assert!(fl.pills[0].bottom() <= LIST_TOP, "pills collide with list");
                assert!(fl.search.bottom() <= fl.pills[0].y, "rows collide");
            }
        }
    }

    #[test]
    fn server_and_mod_cards_fit_at_560x630_and_900x760() {
        for vw in [560, 900] {
            let row_right = scrollbar_x(vw) - 4;
            let card = Rect::new(18, LIST_TOP + 1, row_right - 18, ROW_H - 2);
            let sc = server_card_layout(card);
            assert!(sc.middle.w > 103, "server name cramped again at vw={vw}: {}", sc.middle.w);
            assert!(sc.join.right() <= card.right() - 8, "join escapes card vw={vw}");
            assert!(sc.join.x > sc.middle.x + 60, "join overlaps name vw={vw}");
            assert!(!rects_overlap(sc.join, sc.middle) || sc.join.x >= sc.middle.right(), "join/middle overlap");
            assert!(sc.dot_cx > card.x && sc.dot_cx < sc.middle.x, "dot misplaced vw={vw}");
            let mc = mod_card_layout(card);
            assert_eq!((mc.thumb.w, mc.thumb.h), (48, 48));
            assert!(mc.middle.w > 103, "mod title cramped at vw={vw}: {}", mc.middle.w);
            assert!(mc.steam.right() <= card.right() - 8, "steam escapes card vw={vw}");
            assert!(mc.steam.x >= mc.middle.right(), "steam overlaps middle vw={vw}");
        }
        // Wider window => wider flexible middles.
        let narrow = server_card_layout(Rect::new(18, 0, 522, 60));
        let wide = server_card_layout(Rect::new(18, 0, 862, 60));
        assert!(wide.middle.w > narrow.middle.w);
    }
}

// Browser rows keep the original server index, even when filtered or sorted.
use super::super::scroll::{filtered_servers, visible_range_vh};
use super::*;
use windows_sys::Win32::Graphics::GdiPlus::GdipDrawImageRectI;

// Fit the first line to the actual DPI and font. DrawText ellipsizes
// only the last line, while the details view keeps the complete title.
fn title_break(hdc: HDC, font: HFONT, name: &str, width: i32) -> Option<usize> {
    use windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W;
    let encoded: Vec<u16> = name.encode_utf16().collect();
    let mut count = 0;
    let mut boundary = 0;
    unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        let mut bounds = std::mem::zeroed();
        let mut split = None;
        for (i, ch) in name.char_indices() {
            count += ch.len_utf16();
            if ch.is_whitespace() {
                boundary = i;
            }
            if GetTextExtentPoint32W(hdc, encoded.as_ptr(), count as i32, &mut bounds) == 0 || bounds.cx > width {
                split = Some(if boundary == 0 { i } else { boundary });
                break;
            }
        }
        SelectObject(hdc, old);
        split
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0 => "—".into(),
        1..=999 => format!("{bytes} B"),
        1000..=999_999 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..=9_999_999 => format!("{:.2} MB", bytes as f64 / 1e6),
        _ => crate::game::format_stream_bytes(bytes),
    }
}

fn year(ts: u64) -> Option<u32> {
    if ts == 0 {
        return None;
    }
    let mut days = ts / 86400;
    for y in 1970..=2200 {
        let n = if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) {
            366
        } else {
            365
        };
        if days < n {
            return Some(y);
        }
        days -= n;
    }
    None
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

fn icon(g: *mut GpGraphics, dpi: u32, x: i32, y: i32, name: &str) {
    let s = |n| sc(n, dpi);
    let (sky, ridge, land) = match name {
        "The Island" | "TheIsland" => (0xff60c5c4, 0xff298d82, 0xff144d50),
        "Ragnarok" => (0xffa8d1ed, 0xff547fa1, 0xff263d65),
        "Aberration" => (0xffcd94fe, 0xff8142aa, 0xff41295b),
        "Extinction" => (0xfff7ad77, 0xffb75c45, 0xff592f36),
        "Genesis" => (0xff64c9ec, 0xff397eb1, 0xff21456b),
        _ => (0xff90d69c, 0xff469080, 0xff1e5156),
    };
    unsafe {
        fill_round_rect(g, s(x), s(y), s(48), s(48), s(8) as f32, sky);
        fill_round_rect(g, s(x + 28), s(y + 7), s(11), s(11), s(6) as f32, 0xfffff3c4);
        let seed = name.bytes().fold(0i32, |a, c| a + c as i32);
        for (color, base, shift) in [(ridge, 19, seed % 13), (land, 29, seed % 19 + 13)] {
            for i in 0..48 {
                let height = base + ((i + shift) % 32 - 16).abs() * 2 / 3;
                let inset = (5 - i.min(47 - i)).max(0);
                fill_rect(
                    g,
                    s(x + i),
                    s(y + height),
                    s(x + i + 1) - s(x + i),
                    s(y + 48 - inset) - s(y + height),
                    color,
                );
            }
        }
        fill_round_rect(g, s(x + 9), s(y + 38), s(21), s(2), s(1) as f32, sky);
        fill_round_rect(g, s(x + 16), s(y + 42), s(9), s(1), s(1) as f32, sky);
    }
}

fn thumbnail(g: *mut GpGraphics, dpi: u32, y: i32, side: i32, preview: Option<std::path::PathBuf>, fallback: &str, lib: &mut Library) {
    if let Some(path) = preview {
        let img = super::cached_image(lib, &path);
        if img != 0 {
            unsafe {
                if GdipDrawImageRectI(g, std::ptr::with_exposed_provenance_mut(img), sc(26, dpi), sc(y, dpi), sc(side, dpi), sc(side, dpi)) == 0 {
                    return;
                }
            }
        }
    }
    icon(g, dpi, 31, y + 5, fallback);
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
    can_join: bool,
    bold: HFONT,
    body: HFONT,
    small: HFONT,
    hovered: Option<ControlId>,
    selected_server: Option<&str>,
    button: &mut impl FnMut(ControlId, i32, i32, i32, i32, &str, bool, bool),
) {
    let s = |n| sc(n, dpi);
    // Responsive geometry derived from the live window size.
    let vh_list = list_view_height(view_h);
    let lb = list_bottom(view_h);
    let sbx = scrollbar_x(view_w);
    let row_right = (sbx - 4).max(220);
    let row_w = (row_right - 18).max(120);
    let col = |b: i32| scale_col(b, view_w).min(row_right).max(18);
    let text = |font, color, x, y, width, height, v: &str| unsafe {
        draw_text_line(hdc, font, color, v, s(x), s(y), s(width), s(height), false)
    };
    let mods = lib.tab == 2;
    let rule = |x, y, w, h| unsafe { fill_rect(g, s(x), s(y), s(w).max(1), s(h).max(1), 0xff28434c) };
    let cell = |font, color, left, right, y, height, value: &str| unsafe {
        draw_text_line(
            hdc,
            font,
            color,
            value,
            s(left + 3),
            s(y),
            s(right - left - 6),
            s(height),
            true,
        )
    };
    let date = |ts| year(ts).map(|v| v.to_string()).unwrap_or_else(|| "—".into());
    let count_label = |n: u64| match n {
        0 => "—".into(),
        1_000_000.. => format!("{:.2}M", n as f64 / 1e6),
        1_000.. => format!("{},{:03}", n / 1000, n % 1000),
        _ => n.to_string(),
    };
    if let Some(m) = lib.detail.and_then(|index| lib.mods.get(index)).cloned().filter(|_| mods) {
        button(ControlId::Back, 22, 161, 90, 31, "‹ Back", false, true);
        button(
            ControlId::Workshop(m.id),
            row_right - 209,
            161,
            209,
            31,
            "Open in Steam Workshop ↗",
            false,
            true,
        );
        { let (prev, name) = (m.preview.clone(), m.name.clone()); thumbnail(g, dpi, 210, 104, prev, &name, lib); }
        unsafe {
            draw_text_wrapped(hdc, bold, INK, &m.name, s(148), s(211), s(row_right - 148), s(42));
        }
        text(small, CYAN, 148, 253, row_right - 148, 22, &m.categories);
        text(small, MUTED, 148, 280, row_right - 148, 24, &format!("Workshop ID  {}", m.id));
        let facts = [
            ("Download", size(m.download_bytes)),
            ("On disk", size(m.bytes)),
            ("Published", date(m.published)),
            ("Updated", date(m.updated)),
            ("Subscribers", count_label(m.subscribers)),
            ("Favorites", count_label(m.favorites)),
        ];
        let fact_step = (row_w / 2 - 4).max(140);
        for (i, (label, value)) in facts.iter().enumerate() {
            let x = 22 + (i % 2) as i32 * fact_step;
            let y = 332 + (i / 2) as i32 * 33;
            text(small, MUTED, x + 10, y, 115, 32, label);
            cell(bold, INK, x + 119, x + fact_step - 8, y, 32, value);
            rule(x, y, fact_step, 1);
        }
        rule(22 + fact_step, 332, 1, 99);
        rule(22, 431, row_w - 8, 1);
        unsafe {
            draw_text_wrapped(hdc, body, MUTED, &m.summary, s(26), s(450), s(row_w - 16), s(128));
        }
        return;
    }
    let indices = if mods {
        lib.filtered_mods()
    } else {
        filtered_servers(lib, rows)
    };
    let active = if mods { lib.local_only } else { lib.tiny_only };
    let filter = if mods {
        if active {
            "Workshop"
        } else {
            "My mods"
        }
    } else {
        "Tiny only"
    };
    button(
        ControlId::Search,
        20,
        160,
        if mods { 306 } else { 226 },
        32,
        "",
        false,
        true,
    );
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
    text(
        body,
        if lib.typing || !lib.search.is_empty() {
            INK
        } else {
            MUTED
        },
        32,
        160,
        if mods { (row_right - 246).max(80) } else { (row_right - 326).max(80) },
        32,
        &input,
    );
    if mods {
        button(ControlId::Submit, row_right - 206, 160, 76, 32, "Search", false, !lib.loading);
        button(ControlId::Filter, row_right - 122, 160, 122, 32, filter, false, !lib.loading);
    } else {
        button(
            ControlId::Sort,
            row_right - 286,
            160,
            95,
            32,
            ["Sort", "Ping ↑", "Players ↓"][lib.server_sort as usize],
            false,
            true,
        );
        button(ControlId::Filter, row_right - 183, 160, 90, 32, filter, active, true);
        button(ControlId::Refresh, row_right - 85, 160, 85, 32, "Refresh", false, lib.pending == 0);
    }
    let count_label_total = |n: u64| match n {
        0 => "—".into(),
        1_000_000.. => format!("{:.2}M", n as f64 / 1e6),
        1_000.. => format!("{},{:03}", n / 1000, n % 1000),
        _ => n.to_string(),
    };
    let count = indices.len();
    let total_rows = count + usize::from(mods && lib.loading_more);
    let headers: &[(&str, i32)] = if mods {
        &[
            ("Mod", 229),
            (if lib.local_only { "On disk" } else { "Download" }, 308),
            ("Year", 365),
            ("Subscribers", 463),
            ("", 542),
        ]
    } else {
        &[
            ("Server", 181),
            ("Map", 277),
            ("Players", 345),
            ("Ping", 408),
            ("Access", 474),
            ("", 542),
        ]
    };
    let headers_dyn: Vec<(&str, i32)> = headers
        .iter()
        .map(|&(name, right)| (name, if right >= 540 { row_right } else { col(right) }))
        .collect();
    unsafe {
        fill_round_rect(g, s(18), s(204), s(row_w), s(30), s(4) as f32, 0xff142e38);
    }
    let mut left = 18;
    for &(name, right) in headers_dyn.iter() {
        if left == 18 {
            text(small, MUTED, 28, 204, 125, 30, name);
        } else {
            cell(small, MUTED, left, right, 204, 30, name);
        }
        left = right;
    }
    if count == 0 {
        let msg = if mods && lib.loading {
            "Loading Workshop…"
        } else if !mods && lib.pending > 0 && lib.info.is_empty() {
            "Checking servers…"
        } else if mods && active && lib.search.trim().is_empty() {
            "No mods downloaded yet. Turn off My mods to browse the Workshop."
        } else if mods && active {
            "No matching local mods"
        } else if mods {
            "No matching mods"
        } else if lib.tiny_only && lib.pending == 0 {
            "No servers here offer Tiny Install"
        } else {
            "No matching servers"
        };
        cell(body, MUTED, 20, row_right, 280, 34, msg);
    }
    // Virtualized: only the rows intersecting the viewport, plus one above
    // and below, are painted (and get hit rects), whatever the list length.
    // The pixel offset can leave a partial row at each edge, so clip the
    // loop to the viewport (header bar and footer stay outside the clip).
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
        if mods && row >= count && lib.loading_more {
            // Trailing "Loading more…" row while the next Steam batch lands.
            let y = row_y(lib, row);
            text(small, MUTED, 83, y, 300, ROW_H, "Loading more…");
            rule(18, y + ROW_H - 1, row_w, 1);
            continue;
        }
        let y = row_y(lib, row);
        if mods {
            let Some(&mod_index) = indices.get(row) else { break };
            let Some(m) = lib.mods.get(mod_index).cloned() else { break };
            button(ControlId::Details(mod_index), 18, y + 1, (row_right - 89).max(120), 60, "", false, true);
            { let (prev, name) = (m.preview.clone(), m.name.clone()); thumbnail(g, dpi, y + 7, 48, prev, &name, lib); }
            let label = &m.name;
            let status = if m.downloaded || m.installed || m.outdated {
                m.status()
            } else {
                m.categories.split(" · ").next().unwrap_or("")
            };
            let first_y = y + if status.is_empty() { 11 } else { 3 };
            let split = title_break(hdc, bold, label, s(140));
            if let Some(at) = split {
                text(bold, INK, 83, first_y, 140, 19, &label[..at]);
                text(bold, INK, 83, first_y + 18, 140, 19, label[at..].trim_start());
            } else {
                text(bold, INK, 83, first_y, 140, 36, label);
            }
            text(small, MUTED, 83, y + 39, 141, 18, status);
            cell(
                small,
                INK,
                col(229),
                col(308),
                y,
                62,
                &size(if lib.local_only { m.bytes } else { m.download_bytes }),
            );
            cell(small, INK, col(308), col(365), y, 62, &date(m.published));
            cell(bold, CYAN, col(365), col(463), y, 62, &count_label(m.subscribers));
            button(ControlId::Workshop(m.id), row_right - 71, y + 15, 71, 32, "Steam ↗", false, true);
        } else {
            let Some(&index) = indices.get(row) else {
                break;
            };
            let r = &rows[index];
            let info = lib.info.get(&r.key());
            let map = info.map(|v| v.map.as_str()).filter(|v| !v.is_empty()).unwrap_or(&r.map);
            let selected = selected_server == Some(r.key().as_str());
            let row_hovered = hovered == Some(ControlId::SelectServer(index))
                || hovered == Some(ControlId::Recent(index));
            unsafe {
                if selected {
                    fill_round_rect(g, s(18), s(y + 1), s(row_right - 85), s(60), s(6) as f32, 0xff143440);
                    let bar = HitRect {
                        id: ControlId::SelectServer(index),
                        x: s(18),
                        y: s(y + 8),
                        w: s(3),
                        h: s(46),
                        enabled: true,
                    };
                    fill_rect(g, bar.x, bar.y, bar.w, bar.h, CYAN);
                } else if row_hovered {
                    fill_round_rect(g, s(18), s(y + 1), s(row_right - 85), s(60), s(6) as f32, 0xff122c36);
                }
            }
            button(ControlId::SelectServer(index), 18, y + 1, row_right - 85, 60, "", false, true);
            icon(g, dpi, 22, y + 7, map);
            text(small, INK, 76, y, 103, 62, &r.name);
            cell(body, CYAN, col(181), col(277), y, 62, if map.is_empty() { "—" } else { map });
            if let Some(v) = info {
                cell(bold, INK, col(277), col(345), y, 62, &format!("{}/{}", v.players, v.max));
                cell(
                    small,
                    if v.ping < 100 { INK } else { GOLD },
                    col(345),
                    col(408),
                    y,
                    62,
                    &format!("{} ms", v.ping),
                );
                cell(
                    small,
                    if v.locked { GOLD } else { CYAN },
                    col(408),
                    col(474),
                    y,
                    62,
                    if v.locked { "Locked" } else { "Open" },
                );
            } else {
                cell(body, MUTED, 277, 345, y, 62, "—");
                cell(body, MUTED, 345, 408, y, 62, "—");
                cell(
                    small,
                    MUTED,
                    col(408),
                    col(474),
                    y,
                    62,
                    if lib.pending > 0 { "…" } else { "Unknown" },
                );
            }
            // Join is always clickable: paint.rs styles it muted when setup is
            // missing (so the click can explain what to do) and events.rs
            // shows the setup message instead of opening the prompt.
            let _ = can_join;
            button(ControlId::Recent(index), row_right - 60, y + 15, 60, 32, "Join", selected || row_hovered, true);
        }
        rule(18, y + 61, row_w, 1);
    }
    unsafe {
        use windows_sys::Win32::Graphics::Gdi::SelectClipRgn;
        use windows_sys::Win32::Graphics::GdiPlus::GdipResetClip;
        let _ = SelectClipRgn(hdc, std::ptr::null_mut());
        let _ = GdipResetClip(g);
    }
    let visible_h = (count as i32 * ROW_H).min(vh_list);
    for &(_, right) in headers_dyn.iter().take(headers_dyn.len() - 1) {
        rule(right, 204, 1, 30 + visible_h);
    }
    if let Some((thumb_top, thumb_h)) = scrollbar_thumb(lib.scroll_px, total_rows, vh_list) {
        unsafe {
            fill_rect(
                g,
                s(sbx),
                s(LIST_TOP),
                s(SCROLLBAR_W),
                s(vh_list),
                0xff0d222b,
            );
            let (fill, _) = (
                if hovered == Some(ControlId::Scrollbar) || lib.scroll_drag.is_some() {
                    0xff4ea3ad
                } else {
                    0xff2b4d59
                },
                (),
            );
            fill_round_rect(
                g,
                s(sbx + 1),
                s(thumb_top),
                s(SCROLLBAR_W - 2),
                s(thumb_h),
                s(3) as f32,
                fill,
            );
        }
        button(
            ControlId::Scrollbar,
            sbx,
            LIST_TOP,
            SCROLLBAR_W,
            vh_list,
            "",
            false,
            true,
        );
    }
    if mods {
        button(
            ControlId::Workshop(0),
            21,
            lb + 9,
            145,
            30,
            "Steam Workshop ↗",
            false,
            true,
        );
        let label = if lib.loading {
            "Loading…".to_string()
        } else if lib.loading_more {
            "Loading more…".to_string()
        } else if let Some(total) = lib.mod_total.filter(|_| !lib.local_only) {
            format!("{} of {} mods", count_label_total(lib.mods.len() as u64), count_label_total(total))
        } else if !lib.search.trim().is_empty() {
            format!("\"{}\"", lib.search.trim())
        } else {
            String::new()
        };
        text(small, MUTED, 172, lb + 9, row_right - 172, 30, &label);
    } else {
        let known = indices.iter().filter(|&&i| lib.info.contains_key(&rows[i].key())).count();
        let label = if lib.pending > 0 && known < count {
            format!("{known} of {count} servers checked…")
        } else {
            format!("{} servers", count_label_total(count as u64))
        };
        text(small, MUTED, 22, lb + 9, 228, 30, &label);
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
        // 10,000 rows scrolled deep: only ~7 rows are ever painted.
        let (first, last) = visible_range_vh(62 * 5000 + 20, 10_000, VIEW_H);
        assert_eq!(first + 1, 5000);
        // Misaligned viewport: up to 6 partial rows + 1 above + 1 below.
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
        // Taller viewport: everything fits / thumb grows.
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
}

// paint.rs — GDI/GDI+ painting: fonts, text/shape helpers, button rendering, and full-window paint.

use super::*;
use std::os::windows::ffi::OsStrExt;

fn create_font_px(dpi: u32, logical_px: i32, semibold: bool) -> HFONT {
    let height = -sc(logical_px, dpi).max(1);
    let face = wide(if logical_px >= 40 { "Impact" } else { "Segoe UI" });
    let weight = if semibold { FW_SEMIBOLD } else { FW_NORMAL };
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face.as_ptr(),
        )
    }
}

unsafe fn draw_text_line(
    hdc: HDC,
    font: HFONT,
    color_argb: u32,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    center_x: bool,
) {
    let old = SelectObject(hdc, font as HGDIOBJ);
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, argb_to_colorref(color_argb));
    let mut r = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let mut flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    if center_x {
        flags |= 0x0000_0001; // DT_CENTER
    } else {
        flags |= DT_LEFT;
    }
    if text.is_empty() {
        SelectObject(hdc, old);
        return;
    }
    let wtext = wide(text);
    DrawTextW(hdc, wtext.as_ptr(), (wtext.len() - 1) as i32, &mut r, flags);
    SelectObject(hdc, old);
}

unsafe fn draw_text_wrapped(hdc: HDC, font: HFONT, color_argb: u32, text: &str, x: i32, y: i32, w: i32, h: i32) {
    let old = SelectObject(hdc, font as HGDIOBJ);
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, argb_to_colorref(color_argb));
    let mut r = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    if text.is_empty() {
        SelectObject(hdc, old);
        return;
    }
    let wtext = wide(text);
    DrawTextW(
        hdc,
        wtext.as_ptr(),
        (wtext.len() - 1) as i32,
        &mut r,
        DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
    );
    SelectObject(hdc, old);
}

unsafe fn fill_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, fill: u32) {
    let mut brush: *mut GpBrush = std::ptr::null_mut();
    GdipCreateSolidFill(fill, &mut brush as *mut _ as *mut _);
    GdipFillRectangle(g, brush, x as f32, y as f32, w as f32, h as f32);
    GdipDeleteBrush(brush);
}

unsafe fn make_round_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> *mut GpPath {
    let mut path: *mut GpPath = std::ptr::null_mut();
    GdipCreatePath(0, &mut path);
    let r = radius.min(w * 0.5).min(h * 0.5).max(0.5);
    let d = r * 2.0;
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    path
}

unsafe fn fill_round_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, r: f32, fill: u32) {
    let path = make_round_rect_path(x as f32, y as f32, w as f32, h as f32, r);
    let mut brush: *mut GpBrush = std::ptr::null_mut();
    GdipCreateSolidFill(fill, &mut brush as *mut _ as *mut _);
    GdipFillPath(g, brush, path);
    GdipDeleteBrush(brush);
    GdipDeletePath(path);
}

unsafe fn stroke_round_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, r: f32, stroke: u32, width: f32) {
    let inset = width * 0.5;
    let path = make_round_rect_path(
        x as f32 + inset,
        y as f32 + inset,
        w as f32 - width,
        h as f32 - width,
        r,
    );
    let mut pen: *mut GpPen = std::ptr::null_mut();
    GdipCreatePen1(stroke, width, UnitPixel, &mut pen);
    GdipDrawPath(g, pen, path);
    GdipDeletePen(pen);
    GdipDeletePath(path);
}

#[allow(clippy::too_many_arguments)]
fn draw_button(
    g: *mut GpGraphics,
    hdc: HDC,
    font: HFONT,
    rect: HitRect,
    label: &str,
    fill: u32,
    border: Option<u32>,
    text_color: u32,
    radius: f32,
    dpi: u32,
) {
    unsafe {
        if fill != 0 {
            fill_round_rect(g, rect.x, rect.y, rect.w, rect.h, radius, fill);
        }
        if let Some(b) = border {
            stroke_round_rect(
                g,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                radius,
                b,
                (dpi as f32 / 96.0).max(1.0),
            );
        }
        draw_text_line(hdc, font, text_color, label, rect.x, rect.y, rect.w, rect.h, true);
    }
}

pub(super) fn render_window_into_dib(
    hdc_target: HDC,
    width: i32,
    height: i32,
    dpi: u32,
    state: &mut AppState,
) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 {
        return None;
    }

    unsafe {
        let mem_dc = CreateCompatibleDC(hdc_target);
        if mem_dc.is_null() {
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib: HBITMAP = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            return None;
        }
        let old_bmp = SelectObject(mem_dc, dib as HGDIOBJ);

        // Reuse the composited background between frames.
        let top = sc(140, dpi).min(height);
        let header_len = (width * top * 4) as usize;
        if state.lib.header_size != (width, dpi) {
            state.lib.header.clear();
            state.lib.header_size = (width, dpi);
        }
        let cached = state.lib.header.len() == header_len;
        paint_ui(mem_dc, width, height, dpi, state, cached, bits.cast::<u8>(), header_len);
        BitBlt(hdc_target, 0, 0, width, height, mem_dc, 0, 0, SRCCOPY);

        let captured = if state.screenshot_path.is_some() && !state.screenshot_saved {
            let total_pixels = (width as usize) * (height as usize);
            let bgra = std::slice::from_raw_parts(bits as *const u8, total_pixels * 4);
            let mut rgba = vec![0u8; total_pixels * 4];
            for i in 0..total_pixels {
                let s = i * 4;
                rgba[s] = bgra[s + 2];
                rgba[s + 1] = bgra[s + 1];
                rgba[s + 2] = bgra[s];
                rgba[s + 3] = 255;
            }
            Some(rgba)
        } else {
            None
        };

        SelectObject(mem_dc, old_bmp);
        DeleteObject(dib as HGDIOBJ);
        DeleteDC(mem_dc);
        captured
    }
}

const BG: u32 = 0xff09171e;
const PANEL: u32 = 0xff102832;
const INK: u32 = 0xffedf8fa;
const MUTED: u32 = 0xffa7bfc7;
const CYAN: u32 = 0xff61ecf3;
const GOLD: u32 = 0xffffcc87;

fn paint_ui(hdc: HDC, w: i32, h: i32, dpi: u32, state: &mut AppState, cached: bool, bits: *mut u8, header_len: usize) {
    use windows_sys::Win32::Graphics::GdiPlus::{GdipDisposeImage, GdipDrawImageRectI, GdipLoadImageFromFile};
    let s = |v| sc(v, dpi);
    let large = create_font_px(dpi, 37, false);
    let section = create_font_px(dpi, 18, true);
    let bold = create_font_px(dpi, 14, true);
    let body = create_font_px(dpi, 14, false);
    let small = create_font_px(dpi, 13, false);
    state.hit_rects.clear();
    let mut g = std::ptr::null_mut();
    unsafe {
        GdipCreateFromHDC(hdc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeHighQuality);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);
        fill_rect(g, 0, 0, w, h, BG);
        if !cached {
            fill_rect(g, 0, 0, w, s(BANNER), 0xff194554);
            if let Some(file) = state.artwork.as_ref() {
                let mut img = std::ptr::null_mut();
                let path: Vec<_> = file.as_os_str().encode_wide().chain(Some(0)).collect();
                if GdipLoadImageFromFile(path.as_ptr(), &mut img) == 0 {
                    GdipDrawImageRectI(g, img, 0, 0, w, s(BANNER));
                    GdipDisposeImage(img);
                }
            }
            for x in 0..BASE_W {
                let alpha = (250 - x * 3 / 4).max(12) as u32;
                fill_rect(g, s(x), 0, s(x + 1) - s(x), s(BANNER), (alpha << 24) | 0x061821);
            }
            for y in 0..54 {
                fill_rect(
                    g,
                    0,
                    s(BANNER - 54 + y),
                    w,
                    s(BANNER - 53 + y) - s(BANNER - 54 + y),
                    (((y * 4) as u32) << 24) | 0x09171e,
                );
            }
        }
    }
    let label = |font, color, x, y, width, height, text: &str| unsafe {
        draw_text_line(hdc, font, color, text, s(x), s(y), s(width), s(height), false)
    };
    let tiny_ready = state.tiny_ready();
    let rows = state.choices();
    let busy = state.busy_message.is_some();
    let mut button = |id, x, y, width, height, text: &str, primary, enabled| {
        let enabled = enabled && !busy;
        let hot = state.hovered == Some(id);
        let rect = HitRect {
            id,
            x: s(x),
            y: s(y),
            w: s(width),
            h: s(height),
            enabled,
        };
        let (bg, fg) = match (enabled, primary, hot) {
            (false, _, _) => (0xff16262c, 0xff81949b),
            (true, true, true) => (0xffaeffff, BG),
            (true, true, false) => (CYAN, BG),
            (true, false, true) => (0xff25515e, INK),
            _ => (0xff15313b, 0xffbcebf0),
        };
        draw_button(
            g,
            hdc,
            if primary { section } else { bold },
            rect,
            text,
            bg,
            None,
            fg,
            s(6) as f32,
            dpi,
        );
        state.hit_rects.push(rect);
    };
    let st = &state.status;
    let installed = st.perf_installed && st.game_dir_valid;
    let verified = installed && st.integrity_warnings.is_empty();
    let tab = state.lib.tab;

    if !cached {
        label(large, INK, 22, 44, 112, 48, "OPEN");
        unsafe {
            let mut img = std::ptr::null_mut();
            if let Some(p) = state
                .artwork
                .as_ref()
                .and_then(|p| p.parent())
                .map(|p| p.join("logo.png"))
                .filter(|p| GdipLoadImageFromFile(wide(&p.to_string_lossy()).as_ptr(), &mut img) == 0)
            {
                let _ = p;
                GdipDrawImageRectI(g, img, s(125), s(15), s(137), s(106));
                GdipDisposeImage(img);
            } else {
                label(large, CYAN, 130, 44, 120, 48, "ARK")
            }
            fill_round_rect(g, s(337), s(26), s(205), s(91), s(10) as f32, 0xe009171e);
        }
        label(bold, 0xffff8086, 369, 31, 168, 26, "BattlEye off required");
    }
    // Cache the static art only. Draw controls after restoring it.
    unsafe {
        windows_sys::Win32::Graphics::Gdi::GdiFlush();
        let pixels = std::slice::from_raw_parts_mut(bits, header_len);
        if cached {
            pixels.copy_from_slice(&state.lib.header)
        } else {
            state.lib.header.clear();
            state.lib.header.extend_from_slice(pixels)
        }
    }
    let lib = &state.lib;
    let (action, title, ok) = if tab == 3 {
        (ControlId::Tiny, "Launch Tiny", tiny_ready)
    } else if !st.game_dir_valid {
        (ControlId::BrowseFolder, "Locate ARK", true)
    } else if !installed {
        (ControlId::PerfAction, "Install OpenARK", st.payloads.perf_ready)
    } else if !verified {
        (ControlId::Tab(4), "Check files", true)
    } else {
        (ControlId::Play, "Launch ARK", true)
    };
    button(action, 347, 59, 185, 48, title, true, ok && state.prompt.is_none());
    for (i, t) in ["Home", "Servers", "Mods", "Tiny Install", "Setup"].iter().enumerate() {
        let x = 20 + i as i32 * 105;
        button(ControlId::Tab(i as u8), x, 140, 99, 34, t, false, true);
        if tab == i as u8 {
            unsafe { fill_rect(g, s(x + 9), s(172), s(81), s(3), CYAN) }
        }
    }

    if let Some(server) = &state.prompt {
        label(
            section,
            INK,
            24,
            207,
            510,
            36,
            &format!("{}   /   {}", server.name, server.map),
        );
        label(
            body,
            MUTED,
            24,
            260,
            510,
            26,
            "Type the server password. It won't be saved.",
        );
        label(section, CYAN, 24, 296, 510, 40, &"•".repeat(state.password.len()));
        button(
            ControlId::Join,
            24,
            350,
            146,
            42,
            "Join",
            true,
            !state.password.is_empty(),
        );
        button(ControlId::Cancel, 183, 350, 124, 42, "Cancel", false, true);
    } else {
        match tab {
            0 | 1 | 2 => {
                let mods = tab == 2;
                let count = if mods { lib.mods.len() } else { rows.len() };
                let start = lib.page * 5;
                label(
                    section,
                    INK,
                    24,
                    190,
                    306,
                    30,
                    &match tab {
                        0 => "Recently played".into(),
                        1 => "Server browser".into(),
                        _ => format!("Steam Workshop   /   {count} mods"),
                    },
                );
                if tab != 0 {
                    button(ControlId::Refresh, 341, 190, 88, 30, "Refresh", false, true);
                    button(ControlId::Page(false), 436, 190, 46, 30, "‹", false, start > 0);
                    button(ControlId::Page(true), 489, 190, 46, 30, "›", false, start + 5 < count);
                }
                if mods {
                    for (i, m) in lib.mods.iter().enumerate().skip(start).take(5) {
                        let y = 231 + (i - start) as i32 * 51;
                        label(bold, INK, 24, y, 395, 22, &m.name);
                        label(
                            small,
                            MUTED,
                            24,
                            y + 20,
                            403,
                            21,
                            &format!(
                                "{}   /   {} MiB   /   {}   /   #{}",
                                m.status(),
                                m.bytes / 1048576,
                                crate::server_info::age(m.updated),
                                m.id
                            ),
                        );
                        button(ControlId::Workshop(m.id), 433, y + 4, 102, 32, "Workshop", false, true);
                    }
                    button(ControlId::Workshop(0), 24, 489, 165, 35, "Browse Workshop", false, true);
                    label(
                        small,
                        MUTED,
                        204,
                        489,
                        335,
                        35,
                        "Subscribe or unsubscribe on the Steam page.",
                    );
                } else {
                    let home = tab == 0;
                    if home {
                        button(ControlId::Tab(1), 409, 190, 126, 30, "All servers  →", false, true)
                    }
                    if home && state.recent.is_empty() {
                        label(
                            body,
                            MUTED,
                            24,
                            226,
                            510,
                            45,
                            "Join an ARK server and it will appear here.",
                        )
                    }
                    for (i, r) in
                        rows.iter()
                            .enumerate()
                            .skip(start)
                            .take(if home { state.recent.len().min(1) } else { 5 })
                    {
                        let y = 226 + (i - start) as i32 * 59;
                        let info = lib.info.get(&r.key());
                        let map = info.map(|v| v.map.as_str()).filter(|v| !v.is_empty()).unwrap_or(&r.map);
                        label(bold, INK, 24, y, 167, 24, &r.name);
                        label(
                            bold,
                            CYAN,
                            196,
                            y,
                            178,
                            24,
                            &format!("Map  /  {}", if map.is_empty() { "Unknown" } else { map }),
                        );
                        let live = info
                            .map(|v| {
                                format!(
                                    "{}/{} players    {} ms   {}",
                                    v.players,
                                    v.max,
                                    v.ping,
                                    if v.locked { "Locked" } else { "" }
                                )
                            })
                            .unwrap_or_else(|| "Live stats unavailable".into());
                        label(
                            small,
                            MUTED,
                            24,
                            y + 22,
                            411,
                            21,
                            &format!(
                                "{}    ·    {}",
                                live,
                                if r.last_played == 0 {
                                    if state.recent.contains(r) {
                                        "Last play time unavailable"
                                    } else {
                                        "No history"
                                    }
                                    .into()
                                } else {
                                    crate::server_info::age(r.last_played)
                                }
                            ),
                        );
                        if info.is_some_and(|v| v.origin.is_some()) {
                            button(ControlId::Discover(i), 376, y + 3, 62, 32, "Tiny", false, true);
                        }
                        button(
                            ControlId::Recent(i),
                            449,
                            y + 3,
                            86,
                            36,
                            if tiny_ready { "Join Tiny" } else { "Join" },
                            false,
                            verified || tiny_ready,
                        );
                    }
                    if home {
                        label(section, INK, 24, 291, 510, 30, "Game settings");
                        label(
                            small,
                            MUTED,
                            225,
                            291,
                            302,
                            30,
                            "Applies at next launch with patch v15+",
                        );
                        for (i, (name, _)) in ark_contracts::client_options::OPTIONS.iter().enumerate() {
                            let x = 24 + (i % 2) as i32 * 264;
                            let y = 333 + (i / 2) as i32 * 49;
                            let on = lib.options.0[i];
                            label(body, INK, x, y, 184, 32, name);
                            button(
                                ControlId::Option(i),
                                x + 185,
                                y,
                                55,
                                30,
                                if on { "On" } else { "Off" },
                                on,
                                true,
                            );
                        }
                    }
                }
            }
            3 => {
                label(
                    section,
                    INK,
                    24,
                    188,
                    505,
                    31,
                    "Keep startup files here. Stream the world as you play.",
                );
                label(
                    body,
                    MUTED,
                    24,
                    220,
                    514,
                    24,
                    if st.game_dir_valid {
                        "Copies the core only. Your existing Steam install stays untouched."
                    } else {
                        "Downloads DepotDownloader for Steam QR sign-in. Ownership required."
                    },
                );
                label(bold, CYAN, 24, 257, 340, 22, "TINY INSTALL FOLDER");
                let path = st
                    .stream_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Choose a separate folder".into());
                unsafe {
                    draw_text_wrapped(hdc, small, INK, &path, s(24), s(278), s(403), s(37));
                }
                button(
                    if st.stream_installed {
                        ControlId::Open
                    } else {
                        ControlId::BrowseStreamFolder
                    },
                    438,
                    271,
                    98,
                    34,
                    if st.stream_installed { "Open" } else { "Choose" },
                    false,
                    true,
                );
                label(
                    bold,
                    CYAN,
                    24,
                    318,
                    510,
                    22,
                    "STREAMING SERVER   /   USE A HOST YOU TRUST",
                );
                button(
                    ControlId::Source,
                    24,
                    347,
                    405,
                    36,
                    &format!(
                        "{}{}",
                        state
                            .stream_origin_url
                            .as_deref()
                            .unwrap_or("Type or paste an HTTPS address"),
                        if lib.editing { "|" } else { "" }
                    ),
                    false,
                    !st.stream_installed,
                );
                button(ControlId::Test, 438, 347, 98, 36, "Check", false, !lib.probing);
                label(
                    body,
                    INK,
                    24,
                    397,
                    370,
                    26,
                    &st.stream_readiness
                        .as_ref()
                        .map(|r| {
                            format!(
                                "{} installed   /   {} cache limit",
                                crate::game::format_stream_bytes(r.total_bytes),
                                format_stream_cache_mb(lib.cache)
                            )
                        })
                        .unwrap_or_else(|| "Disk cache   /   Older data is replaced as it fills.".into()),
                );
                // Same button, two jobs: before install it cycles the choice
                // for the upcoming install; once Tiny is installed it grows
                // the cache in place (never shrinks) and disables at the max.
                let cache_label = if st.stream_installed {
                    match next_larger_stream_cache_mb(lib.cache) {
                        Some(next) => format!("Grow to {}", format_stream_cache_mb(next)),
                        None => format!("{} cache", format_stream_cache_mb(lib.cache)),
                    }
                } else {
                    format!("{} cache", format_stream_cache_mb(lib.cache))
                };
                button(
                    ControlId::Cache,
                    407,
                    393,
                    129,
                    35,
                    &cache_label,
                    false,
                    !st.stream_installed || !stream_cache_is_max(lib.cache),
                );
                label(
                    small,
                    MUTED,
                    24,
                    436,
                    510,
                    28,
                    if st.stream_installed && stream_cache_is_max(lib.cache) {
                        "Largest cache. Older data is replaced when it fills."
                    } else if st.stream_installed {
                        "Close ARK, then Grow for a larger cache. Downloaded data stays."
                    } else {
                        "Maps and textures load on demand. Stay connected while playing."
                    },
                );
                button(
                    ControlId::StreamAction,
                    24,
                    478,
                    248,
                    43,
                    if st.stream_installed {
                        "Remove Tiny"
                    } else if st.game_dir_valid {
                        "Install Tiny"
                    } else {
                        "Get core from Steam"
                    },
                    !st.stream_installed,
                    st.stream_installed
                        || (st.stream_dir_valid && st.payloads.stream_ready && lib.verified.is_some() && !lib.probing),
                );
                label(
                    bold,
                    if lib.verified.is_some() { CYAN } else { GOLD },
                    289,
                    478,
                    248,
                    43,
                    if lib.verified.is_some() {
                        "Server checked"
                    } else {
                        "Check server before launch"
                    },
                );
            }
            _ => {
                label(section, INK, 24, 196, 500, 30, "Steam installation");
                label(
                    small,
                    MUTED,
                    24,
                    235,
                    401,
                    28,
                    &st.game_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                );
                button(ControlId::BrowseFolder, 433, 231, 102, 34, "Change", false, true);
                button(
                    ControlId::PerfAction,
                    24,
                    283,
                    154,
                    37,
                    if installed { "Remove patch" } else { "Install patch" },
                    false,
                    st.game_dir_valid,
                );
                button(ControlId::Upgrade, 190, 283, 155, 37, "Reapply patch", false, installed);
                if installed && st.stream_installed {
                    button(ControlId::RemoveAll, 357, 283, 154, 37, "Remove all", false, true);
                }
                label(section, INK, 24, 354, 500, 30, "GitHub releases");
                label(
                    body,
                    MUTED,
                    24,
                    390,
                    510,
                    27,
                    &format!(
                        "OpenARK {}   /   Stable versions only",
                        if crate::releases::VERSION == "v0.0.0-preview" {
                            "v15 preview"
                        } else {
                            crate::releases::VERSION
                        }
                    ),
                );
                label(
                    body,
                    INK,
                    24,
                    429,
                    376,
                    35,
                    "Automatically update OpenARK and signed patches",
                );
                button(
                    ControlId::Auto,
                    435,
                    429,
                    100,
                    35,
                    if state.prefs.auto_update { "On" } else { "Off" },
                    state.prefs.auto_update,
                    true,
                );
                label(
                    small,
                    MUTED,
                    24,
                    481,
                    512,
                    35,
                    "Older patches need Reapply patch to use GitHub updates.",
                );
            }
        }
    }
    let msg = state
        .busy_message
        .as_deref()
        .or(state.error_message.as_deref())
        .or(state.notice.as_deref())
        .unwrap_or(if state.needs_steam_restart {
            "Restart Steam once before launching."
        } else {
            ""
        });
    unsafe {
        draw_text_wrapped(
            hdc,
            small,
            if state.error_message.is_some() { GOLD } else { CYAN },
            msg,
            s(24),
            s(530),
            s(517),
            s(39),
        );
        fill_round_rect(g, s(19), s(574), s(521), s(43), s(7) as f32, PANEL);
    }
    label(bold, INK, 34, 574, 345, 43, "Host your own game server");
    label(small, CYAN, 426, 574, 110, 43, "Coming soon");
    unsafe {
        GdipDeleteGraphics(g);
        for f in [large, section, bold, body, small] {
            DeleteObject(f as HGDIOBJ);
        }
    }
}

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
    let wtext: Vec<u16> = text.encode_utf16().collect();
    DrawTextW(hdc, wtext.as_ptr(), wtext.len() as i32, &mut r, flags);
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
    let wtext: Vec<u16> = text.encode_utf16().collect();
    DrawTextW(
        hdc,
        wtext.as_ptr(),
        wtext.len() as i32,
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

        paint_ui(mem_dc, width, height, dpi, state);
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

fn paint_ui(hdc: HDC, w: i32, h: i32, dpi: u32, state: &mut AppState) {
    use windows_sys::Win32::Graphics::GdiPlus::{GdipDisposeImage, GdipDrawImageRectI, GdipLoadImageFromFile};
    let s = |v| sc(v, dpi);
    let large = create_font_px(dpi, 50, false);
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
    let label = |font, color, x, y, width, height, text: &str| unsafe {
        draw_text_line(hdc, font, color, text, s(x), s(y), s(width), s(height), false)
    };
    let mut button = |id, x, y, width, height, text: &str, primary, enabled| {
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
    let choices = if state.servers {
        launcher::cluster()
    } else {
        state.recent.iter().take(2).cloned().collect()
    };
    let verified = installed && st.integrity_warnings.is_empty();
    let (main, label_main, usable) = if !st.game_dir_valid {
        (ControlId::BrowseFolder, "Locate ARK", true)
    } else if !installed {
        (ControlId::PerfAction, "Install OpenARK", st.payloads.perf_ready)
    } else if !verified {
        (ControlId::Manage, "Check files", true)
    } else {
        (ControlId::Play, "Play ARK", true)
    };
    label(large, INK, 22, 10, 285, 60, "OPENARK");
    label(bold, CYAN, 25, 65, 278, 24, "ARK: Survival Evolved");
    button(
        main,
        24,
        105,
        190,
        46,
        label_main,
        true,
        usable && state.prompt.is_none(),
    );
    button(
        ControlId::Manage,
        224,
        105,
        98,
        46,
        if state.manage { "Back" } else { "Manage" },
        false,
        true,
    );
    let info = if let Some(note) = state
        .error_message
        .as_ref()
        .or(state.busy_message.as_ref())
        .or(state.notice.as_ref())
    {
        note.as_str()
    } else if let Some(warn) = st.integrity_warnings.first() {
        warn.as_str()
    } else if state.needs_steam_restart {
        "Restart Steam once to apply the new launch options."
    } else if !st.game_dir_valid {
        "Select the Steam folder that contains ShooterGame."
    } else if !installed {
        "Install adds the patch and turns off BattlEye for ARK."
    } else {
        "BattlEye off    ·    Single-player and compatible servers only"
    };
    unsafe {
        draw_text_wrapped(
            hdc,
            small,
            if state.error_message.is_some() || !st.integrity_warnings.is_empty() {
                GOLD
            } else {
                MUTED
            },
            info,
            s(24),
            s(174),
            s(512),
            s(37),
        );
    }
    if let Some(server) = &state.prompt {
        label(section, INK, 24, 221, 512, 34, &server.name);
        label(
            body,
            MUTED,
            24,
            264,
            512,
            24,
            "Type the server password here. It won’t be saved in history.",
        );
        unsafe {
            fill_round_rect(g, s(24), s(302), s(512), s(46), s(6) as f32, PANEL);
        }
        label(
            section,
            CYAN,
            38,
            302,
            486,
            46,
            &format!("{}│", "•".repeat(state.password.len())),
        );
        button(
            ControlId::Join,
            24,
            368,
            150,
            44,
            "Join server",
            true,
            !state.password.is_empty(),
        );
        button(ControlId::Cancel, 186, 368, 110, 44, "Cancel", false, true);
    } else if state.manage {
        label(section, INK, 24, 214, 370, 30, "Steam installation");
        button(ControlId::BrowseFolder, 430, 211, 106, 32, "Change", false, true);
        label(
            small,
            MUTED,
            24,
            246,
            512,
            26,
            &st.game_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "No game found".into()),
        );
        label(
            body,
            INK,
            24,
            280,
            350,
            36,
            if installed {
                "OpenARK installed"
            } else {
                "Performance and bug fixes"
            },
        );
        button(
            ControlId::PerfAction,
            430,
            280,
            106,
            34,
            if installed { "Remove" } else { "Install" },
            false,
            st.game_dir_valid && (installed || st.payloads.perf_ready),
        );
        label(section, INK, 24, 328, 340, 30, "Tiny Install");
        button(ControlId::BrowseStreamFolder, 430, 326, 106, 32, "Folder", false, true);
        label(
            small,
            MUTED,
            24,
            362,
            512,
            26,
            &st.stream_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        );
        let stream_ok = state.stream_origin_url.is_some() && st.stream_dir_valid && st.game_dir_valid;
        label(
            body,
            GOLD,
            24,
            396,
            390,
            36,
            if st.stream_installed {
                "Files staged. Streaming service required."
            } else if stream_ok {
                "Custom streaming source configured"
            } else {
                "Public streaming is unavailable."
            },
        );
        button(
            ControlId::StreamAction,
            430,
            396,
            106,
            34,
            if st.stream_installed { "Remove" } else { "Install" },
            false,
            st.stream_installed || stream_ok,
        );
        if installed && st.stream_installed {
            button(ControlId::RemoveAll, 24, 434, 123, 26, "Remove all", false, true);
        }
    } else {
        let heading = if state.servers {
            "Noisemakerjon servers"
        } else {
            "Recently played"
        };
        label(section, INK, 24, 210, 348, 36, heading);
        button(
            ControlId::Servers,
            417,
            210,
            119,
            34,
            if state.servers { "Recent" } else { "Servers" },
            false,
            true,
        );
        if choices.is_empty() {
            label(
                body,
                MUTED,
                24,
                264,
                506,
                32,
                "Your recent ARK servers will appear here.",
            );
        }
        for (i, server) in choices.iter().enumerate() {
            if state.servers {
                let map = server.name.trim_start_matches("Noisemakerjon - ");
                let x = 24 + ((i % 2) as i32) * 262;
                let y = 260 + ((i / 2) as i32) * 62;
                button(
                    ControlId::Recent(i),
                    x,
                    y,
                    250,
                    52,
                    &format!("{map}     →"),
                    false,
                    verified,
                );
            } else {
                let y = 254 + i as i32 * 42;
                label(body, INK, 25, y, 395, 36, &server.name);
                button(ControlId::Recent(i), 451, y + 2, 85, 32, "Join", false, verified);
            }
        }
        if !state.servers {
            unsafe {
                fill_rect(g, s(24), s(343), s(512), s(1), 0xff22404b);
            }
            for (id, active, y, text) in [
                (ControlId::Map, state.prefs.map, 351, "Map and minimap"),
                (ControlId::SkipIntro, state.prefs.skip_intro, 400, "Skip splash screen"),
            ] {
                label(body, INK, 24, y, 380, 44, text);
                let rect = HitRect {
                    id,
                    x: s(22),
                    y: s(y),
                    w: s(515),
                    h: s(44),
                    enabled: true,
                };
                state.hit_rects.push(rect);
                unsafe {
                    let bg = if state.hovered == Some(id) {
                        0xffb7f8ff
                    } else if active {
                        CYAN
                    } else {
                        0xff526974
                    };
                    fill_round_rect(g, s(484), s(y + 9), s(52), s(26), s(13) as f32, bg);
                    fill_round_rect(
                        g,
                        s(if active { 513 } else { 487 }),
                        s(y + 12),
                        s(20),
                        s(20),
                        s(10) as f32,
                        if active { BG } else { INK },
                    );
                }
            }
        }
    }
    unsafe {
        fill_round_rect(
            g,
            s(16),
            s(462),
            s(528),
            s(68),
            s(9) as f32,
            if state.hovered == Some(ControlId::Promo) {
                0xff214953
            } else {
                PANEL
            },
        );
        fill_rect(g, s(16), s(475), s(3), s(42), CYAN);
    }
    label(section, INK, 32, 468, 364, 29, "Play on Jon’s ARK cluster");
    label(
        small,
        MUTED,
        32,
        496,
        395,
        24,
        "Six maps   ·   Live updates   ·   Password required",
    );
    label(bold, CYAN, 428, 476, 105, 40, "View maps  →");
    state.hit_rects.push(HitRect {
        id: ControlId::Promo,
        x: s(16),
        y: s(462),
        w: s(528),
        h: s(68),
        enabled: true,
    });
    unsafe {
        GdipDeleteGraphics(g);
        for f in [large, section, bold, body, small] {
            DeleteObject(f as HGDIOBJ);
        }
    }
}

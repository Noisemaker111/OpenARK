// paint.rs — GDI/GDI+ painting: fonts, text/shape helpers, button rendering, and full-window paint.

use super::*;
mod browser;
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
        DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_END_ELLIPSIS,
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
        let top = sc(BANNER, dpi).min(height);
        let header_len = (width * top * 4) as usize;
        if state.lib.header_size != (width, dpi) {
            state.lib.header.clear();
            state.lib.header_size = (width, dpi);
        }
        let cached = state.lib.header.len() == header_len;
        paint_ui(mem_dc, width, height, dpi, state, cached, bits.cast::<u8>(), header_len);
        BitBlt(hdc_target, 0, 0, width, height, mem_dc, 0, 0, SRCCOPY);

        let captured = if state.screenshot_path.is_some() && !state.screenshot_saved && state.lib.jobs.is_empty() {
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
    let tiny = state.prefs.tiny_install;
    let rows = state.choices();
    let tab = state.lib.tab;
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
        if matches!(id, ControlId::Tiny | ControlId::Auto | ControlId::Option(_)) {
            let compact = id == ControlId::Auto;
            let (tw, th) = if compact { (32, 18) } else { (40, 22) };
            let left = x + width - tw;
            let top = y + (height - th) / 2;
            let track = match (primary, hot) {
                (true, true) => 0xffa0ffff,
                (true, false) => CYAN,
                (false, true) => 0xff50737c,
                _ => 0xff334d58,
            };
            unsafe {
                fill_round_rect(g, s(left), s(top), s(tw), s(th), s(th / 2) as f32, track);
                let knob = left + if primary { tw - th + 3 } else { 3 };
                fill_round_rect(
                    g,
                    s(knob),
                    s(top + 3),
                    s(th - 6),
                    s(th - 6),
                    s(th) as f32,
                    if primary { BG } else { INK },
                );
            }
            state.hit_rects.push(rect);
            return;
        }
        if let ControlId::Tab(index) = id {
            let selected = tab == index;
            unsafe {
                draw_text_line(
                    hdc,
                    bold,
                    if selected || hot { CYAN } else { MUTED },
                    text,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    true,
                );
                if selected {
                    fill_round_rect(
                        g,
                        rect.x + s(39),
                        rect.y + rect.h - s(3),
                        rect.w - s(78),
                        s(3),
                        s(2) as f32,
                        CYAN,
                    );
                }
            }
            state.hit_rects.push(rect);
            return;
        }
        if matches!(id, ControlId::Details(_)) {
            if hot {
                unsafe {
                    fill_round_rect(g, rect.x, rect.y, rect.w, rect.h, s(8) as f32, 0xff173640);
                }
            }
            state.hit_rects.push(rect);
            return;
        }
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
            if primary && height > 40 { section } else { bold },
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

    if !cached {
        label(large, INK, 22, 25, 112, 48, "OPEN");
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
                GdipDrawImageRectI(g, img, s(125), s(4), s(118), s(92));
                GdipDisposeImage(img);
            } else {
                label(large, CYAN, 130, 25, 120, 48, "ARK")
            }
        }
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
    for (i, t) in ["Home", "Servers", "Mods"].iter().enumerate() {
        button(
            ControlId::Tab(i as u8),
            16 + i as i32 * 176,
            108,
            176,
            39,
            t,
            false,
            true,
        );
    }
    unsafe {
        fill_rect(g, 0, s(147), w, s(1), 0xff1d3943);
    }

    if let Some(server) = &state.prompt {
        label(section, INK, 24, 198, 315, 36, &server.name);
        label(body, CYAN, 354, 198, 182, 36, &server.map);
        label(body, MUTED, 24, 260, 510, 26, "Server password");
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
    } else if tab == 0 {
        let action = ControlId::Play;
        let secondary = if tiny && st.stream_installed {
            Some((ControlId::StreamAction, "Uninstall Tiny", true))
        } else if !st.game_dir_valid && !tiny {
            Some((ControlId::BrowseFolder, "Locate ARK", true))
        } else if installed && !tiny {
            Some((ControlId::PerfAction, "Uninstall", true))
        } else if !tiny {
            Some((ControlId::PerfAction, "Install OpenARK", st.payloads.perf_ready))
        } else {
            None
        };
        button(
            action,
            24,
            167,
            if secondary.is_some() { 332 } else { 512 },
            51,
            if tiny && !st.stream_installed {
                "Choose server"
            } else {
                "Launch ARK"
            },
            true,
            tiny || verified,
        );
        if let Some((id, name, enable)) = secondary {
            button(id, 368, 167, 168, 51, name, false, enable);
        }
        label(section, INK, 24, 238, 370, 28, "Game settings");
        unsafe {
            fill_round_rect(g, s(24), s(277), s(512), s(48), s(9) as f32, 0xff112b35);
        }
        label(bold, INK, 38, 277, 260, 48, "Tiny Install");
        button(ControlId::Tiny, 24, 277, 498, 48, "", tiny, true);
        for (i, (name, _)) in ark_contracts::client_options::OPTIONS.iter().enumerate() {
            let x = 26 + (i % 2) as i32 * 268;
            let y = 339 + (i / 2) as i32 * 47;
            label(body, INK, x, y, 189, 38, name);
            button(ControlId::Option(i), x, y, 239, 38, "", lib.options.0[i], true);
        }
        unsafe {
            fill_rect(g, s(24), s(576), s(512), s(1), 0xff223b46);
        }
        let version = crate::releases::VERSION;
        label(
            small,
            MUTED,
            24,
            582,
            250,
            38,
            &format!(
                "OpenARK  {}",
                if version == "v0.0.0-preview" {
                    "Preview"
                } else {
                    version
                }
            ),
        );
        label(small, MUTED, 367, 582, 132, 38, "Auto-update app");
        button(ControlId::Auto, 360, 582, 175, 38, "", state.prefs.auto_update, true);
    } else {
        browser::paint(
            g,
            hdc,
            dpi,
            lib,
            &rows,
            verified || tiny,
            bold,
            body,
            small,
            &mut button,
        );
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
            s(if tab == 0 { 529 } else { 585 }),
            s(517),
            s(39),
        );
    }
    unsafe {
        GdipDeleteGraphics(g);
        for f in [large, section, bold, body, small] {
            DeleteObject(f as HGDIOBJ);
        }
    }
}

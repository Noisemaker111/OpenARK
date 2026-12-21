// paint.rs — GDI/GDI+ painting: fonts, text/shape helpers, button rendering, and full-window paint.

use super::*;
pub(super) mod banner;
mod browser;
mod walkthrough;

/// Pure Home layout (logical px): launch row, PC&Sync card, settings grid,
/// message strip, footer. Settings never reach the footer at any window size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HomeLayout {
    pub launch: Rect,
    pub card: Rect,
    pub settings_label: Rect,
    pub settings: Rect,
    pub msg: Rect,
    pub footer: Rect,
}

pub(super) fn home_layout(vw: i32, vh: i32, banner_reserve: i32) -> HomeLayout {
    let footer_y = vh - 46;
    let footer = Rect::new(16, footer_y, (vw - 32).max(120), 38);
    let banner_r = banner::banner_rect(vw, footer_y);
    let msg = if banner_reserve > 0 {
        Rect::new(banner_r.right() + 12, footer_y - 24, (vw - 24 - (banner_r.right() + 12)).max(80), 20)
    } else {
        Rect::new(24, footer_y - 24, (vw - 48).max(80), 20)
    };
    let launch = Rect::new(24, 152, (vw - 48).max(120), 44);
    let card_y = launch.bottom() + 32;
    let card = Rect::new(24, card_y, (vw - 48).max(120), 86);
    let settings_label = Rect::new(24, card.bottom() + 10, (vw - 48).max(120), 22);
    let settings_top = settings_label.bottom() + 4;
    let content_bottom = (footer_y - 8 - banner_reserve).min(if banner_reserve > 0 { footer_y } else { msg.y - 6 });
    let settings = Rect::new(
        24,
        settings_top,
        (vw - 48).max(120),
        (content_bottom - settings_top).max(0),
    );
    HomeLayout { launch, card, settings_label, settings, msg, footer }
}
pub(super) use browser::scrollbar_thumb;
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

pub(super) unsafe fn draw_text_line(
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

pub(super) unsafe fn draw_text_wrapped(hdc: HDC, font: HFONT, color_argb: u32, text: &str, x: i32, y: i32, w: i32, h: i32) {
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

pub(super) unsafe fn fill_round_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, r: f32, fill: u32) {
    let path = make_round_rect_path(x as f32, y as f32, w as f32, h as f32, r);
    let mut brush: *mut GpBrush = std::ptr::null_mut();
    GdipCreateSolidFill(fill, &mut brush as *mut _ as *mut _);
    GdipFillPath(g, brush, path);
    GdipDeleteBrush(brush);
    GdipDeletePath(path);
}

pub(super) unsafe fn stroke_round_rect(g: *mut GpGraphics, x: i32, y: i32, w: i32, h: i32, r: f32, stroke: u32, width: f32) {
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


/// Bounded LRU of decoded GDI+ images keyed by path, so WM_PAINT never
/// re-reads/decodes a file from disk on every frame. Pointers are stored
/// as usize and disposed only on eviction or window destroy.
const IMAGE_CACHE_MAX: usize = 32;

pub(super) fn cached_image(lib: &mut Library, path: &Path) -> usize {
    if let Some(ptr) = lib.image_cache.get(path) {
        return *ptr;
    }
    use windows_sys::Win32::Graphics::GdiPlus::{GdipLoadImageFromFile, GpImage};
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut img: *mut GpImage = std::ptr::null_mut();
    let ptr = unsafe {
        if GdipLoadImageFromFile(wide_path.as_ptr(), &mut img) != 0 || img.is_null() {
            return 0;
        }
        img as usize
    };
    if lib.image_cache.len() >= IMAGE_CACHE_MAX {
        if let Some(old) = lib.image_cache_order.first().cloned() {
            lib.image_cache_order.remove(0);
            if let Some(old_ptr) = lib.image_cache.remove(&old) {
                unsafe {
                    windows_sys::Win32::Graphics::GdiPlus::GdipDisposeImage(std::ptr::with_exposed_provenance_mut(old_ptr));
                }
            }
        }
    }
    lib.image_cache.insert(path.to_path_buf(), ptr);
    lib.image_cache_order.push(path.to_path_buf());
    ptr
}

pub(super) fn dispose_image_cache(lib: &mut Library) {
    use windows_sys::Win32::Graphics::GdiPlus::GdipDisposeImage;
    for (_, ptr) in lib.image_cache.drain() {
        if ptr != 0 {
            unsafe { GdipDisposeImage(std::ptr::with_exposed_provenance_mut(ptr)) };
        }
    }
    lib.image_cache_order.clear();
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
const INK: u32 = 0xffedf8fa;
const MUTED: u32 = 0xffa7bfc7;
const CYAN: u32 = 0xff61ecf3;
const GOLD: u32 = 0xffffcc87;

/// Keep only the trailing characters that fit `max_width`, so a long password
/// never clips its caret off the right edge of the input box.
fn tail_fit(hdc: HDC, font: HFONT, text: &str, max_width: i32) -> String {
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::GetTextExtentPoint32W;
    if text.is_empty() || max_width <= 0 {
        return String::new();
    }
    let encoded: Vec<u16> = text.encode_utf16().collect();
    let mut bounds = SIZE { cx: 0, cy: 0 };
    let fits = unsafe {
        let old = SelectObject(hdc, font as HGDIOBJ);
        let ok = GetTextExtentPoint32W(hdc, encoded.as_ptr(), encoded.len() as i32, &mut bounds) != 0
            && bounds.cx <= max_width;
        SelectObject(hdc, old);
        ok
    };
    if fits {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    for start in 1..chars.len() {
        let candidate: String = chars[start..].iter().collect();
        let encoded: Vec<u16> = format!("…{candidate}").encode_utf16().collect();
        let mut bounds = SIZE { cx: 0, cy: 0 };
        unsafe {
            let old = SelectObject(hdc, font as HGDIOBJ);
            let ok = GetTextExtentPoint32W(hdc, encoded.as_ptr(), encoded.len() as i32, &mut bounds) != 0
                && bounds.cx <= max_width;
            SelectObject(hdc, old);
            if ok {
                return format!("…{candidate}");
            }
        }
    }
    "…".to_string()
}

/// Home Tiny-row button label: Install opens the Steam walkthrough while nothing
/// runnable exists, then Start launches the installed Tiny folder.
#[allow(dead_code)]
fn tiny_button_label(ready: bool, installing: bool, hot: bool) -> &'static str {
    if installing && !ready {
        "Installing…"
    } else if ready && hot {
        "Uninstall"
    } else if ready {
        "Installed"
    } else {
        "Install"
    }
}

fn paint_ui(hdc: HDC, w: i32, h: i32, dpi: u32, state: &mut AppState, cached: bool, bits: *mut u8, header_len: usize) {
    use windows_sys::Win32::Graphics::GdiPlus::GdipDrawImageRectI;
    let s = |v| sc(v, dpi);
    let large = create_font_px(dpi, 37, false);
    let section = create_font_px(dpi, 18, true);
    let bold = create_font_px(dpi, 14, true);
    let body = create_font_px(dpi, 14, false);
    let small = create_font_px(dpi, 13, false);
    state.hit_rects.clear();
    // Responsive layout: everything below derives from the live logical
    // window size instead of the fixed BASE_W x BASE_H constants.
    let vw = state.view_w.max(320);
    let vh = state.view_h.max(360);
    let banner_res = banner::banner_reserve(state);
    let lb = list_bottom(vh);
    let footer_y = vh - 46;
    let mut g = std::ptr::null_mut();
    unsafe {
        GdipCreateFromHDC(hdc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeHighQuality);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);
        fill_rect(g, 0, 0, w, h, BG);
        if !cached {
            fill_rect(g, 0, 0, w, s(BANNER), 0xff194554);
            if let Some(file) = state.artwork.clone() {
                let img = cached_image(&mut state.lib, &file);
                if img != 0 {
                    GdipDrawImageRectI(g, std::ptr::with_exposed_provenance_mut(img), 0, 0, w, s(BANNER));
                }
            }
            for x in 0..vw {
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
    let tiny_busy = state.tiny_walk.as_ref().is_some_and(|w| w.installing());
    let rows = state.choices();
    let list_total = state.list_total();
    state.lib.clamp_scroll(list_total, list_view_height(vh));
    let tab = state.lib.tab;
    let busy = state.busy_message.is_some();
    // Precomputed for the button closure so it never captures all of `state`.
    let recent_can_join = tiny
        || (state.status.perf_installed
            && state.status.game_dir_valid
            && state.status.integrity_warnings.is_empty());
    let recent_selected_key = state.lib.selected_server.clone();
    let row_keys: Vec<String> = rows.iter().map(|r| r.key()).collect();
    let tiny_busy_pre = tiny_busy;
    let _ = tiny_busy_pre;
    // Precomputed before the button closure captures `state` mutably.
    let sync_pre = state.sync_state();
    let installed_v_pre = state.installed_payload_version();
    let bundled_v_pre = state.bundled_payload_version();
    let repair_reason_pre = state.sync_repair_reason();
    let mut deferred_hits: Vec<HitRect> = Vec::new();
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
        if matches!(id, ControlId::Tiny | ControlId::Option(_) | ControlId::Diagnostics) {
            let compact = false;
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
        if matches!(id, ControlId::SelectServer(_) | ControlId::Scrollbar) {
            // Row/scrollbar hit-target only; browser.rs paints them itself.
            state.hit_rects.push(rect);
            return;
        }
        if id == ControlId::PasswordInput {
            // Hit-target only; the prompt block paints the box itself.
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
        // Server Join buttons are never dull grey: when setup is missing they
        // stay clickable with a muted outline so the click explains what to do.
        if let ControlId::Recent(index) = id {
            let can_join = recent_can_join;
            let selected = recent_selected_key
                .as_deref()
                .zip(row_keys.get(index))
                .is_some_and(|(key, server_key)| key == server_key.as_str());
            let (fill, border, fg) = if !can_join {
                (0xff14252c, Some(if hot { 0xff4d7180 } else { 0xff38545e }), MUTED)
            } else if selected || hot {
                (CYAN, None, BG)
            } else {
                (0xff163b47, Some(CYAN), INK)
            };
            draw_button(
                g,
                hdc,
                bold,
                rect,
                text,
                fill,
                border,
                fg,
                s(6) as f32,
                dpi,
            );
            state.hit_rects.push(rect);
            return;
        }
        if id == ControlId::RememberPassword {
            // Checkbox: `primary` = checked. Box on the left, label beside it.
            let size = s(18);
            let top = rect.y + (rect.h - size) / 2;
            unsafe {
                if primary {
                    fill_round_rect(g, rect.x, top, size, size, s(4) as f32, if hot { 0xffa0ffff } else { CYAN });
                    draw_text_line(hdc, bold, BG, "✓", rect.x, top, size, size, true);
                } else {
                    fill_round_rect(g, rect.x, top, size, size, s(4) as f32, 0xff112b35);
                    let border = if hot { 0xff4ea3ad } else { 0xff2a4d59 };
                    stroke_round_rect(g, rect.x, top, size, size, s(4) as f32, border, (dpi as f32 / 96.0 * 1.5).max(1.5));
                }
                draw_text_line(hdc, body, INK, text, rect.x + s(28), rect.y, rect.w - s(28), rect.h, false);
            }
            state.hit_rects.push(rect);
            return;
        }
        if id == ControlId::ForgetPassword {
            // Small text link; underlined on hover.
            unsafe {
                let color = if hot { 0xffaeffff } else { CYAN };
                draw_text_line(hdc, body, color, text, rect.x, rect.y, rect.w, rect.h, true);
                if hot {
                    fill_rect(g, rect.x + s(8), rect.y + rect.h - s(5), rect.w - s(16), s(1), color);
                }
            }
            state.hit_rects.push(rect);
            return;
        }
        if id == ControlId::TogglePassword {
            let border = if state.password_visible { CYAN } else { 0xff2b4d59 };
            draw_button(
                g,
                hdc,
                bold,
                rect,
                text,
                0xff15313b,
                Some(border),
                INK,
                s(8) as f32,
                dpi,
            );
            state.hit_rects.push(rect);
            return;
        }
        // Join/Cancel in the prompt use the same highlighted treatment.
        let (bg, fg, border) = if id == ControlId::Join {
            // Primary Join is always solid cyan, never greyed out for an empty password.
            (CYAN, BG, None)
        } else {
            match (enabled, primary, hot) {
                (false, _, _) => (0xff16262c, 0xff81949b, None),
                (true, true, true) => (0xffaeffff, BG, None),
                (true, true, false) => (CYAN, BG, None),
                (true, false, true) => (0xff25515e, INK, None),
                (true, false, false) if matches!(id, ControlId::Cancel) => (0xff15313b, INK, Some(0xff2b4d59)),
                _ => (0xff15313b, 0xffbcebf0, None),
            }
        };
        draw_button(
            g,
            hdc,
            if primary && height > 40 { section } else { bold },
            rect,
            text,
            bg,
            border,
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
            let logo = state.artwork.as_ref().and_then(|p| p.parent()).map(|p| p.join("logo.png"));
            let img = logo.as_ref().map(|p| cached_image(&mut state.lib, p)).unwrap_or(0);
            if img != 0 {
                GdipDrawImageRectI(g, std::ptr::with_exposed_provenance_mut(img), s(125), s(4), s(118), s(92));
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
    let selected_server_pre = state.lib.selected_server.clone();
    let lib = &mut state.lib;
    let tab_w = ((vw - 32) / 3).max(80);
    for (i, t) in ["Home", "Servers", "Mods"].iter().enumerate() {
        button(
            ControlId::Tab(i as u8),
            16 + i as i32 * tab_w,
            108,
            tab_w,
            39,
            t,
            false,
            true,
        );
    }
    unsafe {
        fill_rect(g, 0, s(147), w, s(1), 0xff1d3943);
    }

    if let Some(walk) = &state.tiny_walk {
        // The Tiny walkthrough replaces the page (and any open join prompt) until it ends.
        let theme = UiTheme::default();
        let fonts = UiFonts { large, section, bold, body, small };
        let mut tmp_hits: Vec<HitRect> = Vec::new();
        {
            let mut ui = UiCtx::new(g, hdc, dpi, &theme, &fonts, state.hovered, state.pressed, busy, &mut tmp_hits);
            walkthrough::paint(g, hdc, dpi, walk, &mut ui, vw, vh);
        }
        deferred_hits.append(&mut tmp_hits);
    } else if let Some(server) = &state.prompt {
        // Clone the rows we need so we can borrow state freely below.
        let server = server.clone();
        let info = state.lib.info.get(&server.key()).cloned();
        let map = if !server.map.is_empty() {
            server.map.clone()
        } else {
            info.as_ref()
                .map(|v| v.map.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_default()
        };
        let subtitle = match &info {
            Some(v) => format!("{}  ·  {}/{} players  ·  {} ms", server.address, v.players, v.max, v.ping),
            None => server.address.clone(),
        };
        let hint = if info.is_none() && !server.is_cluster() {
            "Server status unknown — enter password if needed, or leave blank."
        } else {
            "Enter to join  ·  Ctrl+V to paste  ·  Leave blank if none"
        };
        label(section, INK, 24, 194, vw - 218, 34, &server.name);
        label(body, CYAN, vw - 206, 194, 182, 34, &map);
        label(small, MUTED, 24, 228, vw - 48, 22, &subtitle);
        label(body, INK, 24, 264, vw - 50, 24, "Server password");
        // Password input box: real border, fill, hover/focus states, caret, tail-fit.
        let input_rect = HitRect {
            id: ControlId::PasswordInput,
            x: s(24),
            y: s(294),
            w: s(vw - 138),
            h: s(44),
            enabled: !busy,
        };
        let hovered_input = state.hovered == Some(ControlId::PasswordInput);
        let border_color = if state.password_focused {
            CYAN
        } else if hovered_input {
            0xff4ea3ad
        } else {
            0xff2a4d59
        };
        unsafe {
            fill_round_rect(g, input_rect.x, input_rect.y, input_rect.w, input_rect.h, s(8) as f32, 0xff112b35);
            stroke_round_rect(
                g,
                input_rect.x,
                input_rect.y,
                input_rect.w,
                input_rect.h,
                s(8) as f32,
                border_color,
                (dpi as f32 / 96.0 * 1.5).max(1.5),
            );
            if state.password_selected && !state.password.is_empty() {
                let sel = HitRect {
                    id: ControlId::PasswordInput,
                    x: s(34),
                    y: s(302),
                    w: s(vw - 158),
                    h: s(28),
                    enabled: true,
                };
                fill_round_rect(g, sel.x, sel.y, sel.w, sel.h, s(4) as f32, 0xff235666);
            }
        }
        button(ControlId::PasswordInput, 24, 294, vw - 138, 44, "", false, true);
        if state.password.is_empty() {
            if state.password_focused {
                label(body, CYAN, 34, 294, 6, 44, "│");
            }
            label(
                body,
                0xff6f8f99,
                if state.password_focused { 40 } else { 36 },
                294,
                vw - 162,
                44,
                "Enter server password",
            );
        } else {
            let raw = if state.password_visible {
                state.password.clone()
            } else {
                "•".repeat(state.password.chars().count())
            };
            let shown = tail_fit(hdc, body, &raw, s(vw - 170));
            let shown = if state.password_focused {
                format!("{shown}│")
            } else {
                shown
            };
            label(body, if state.password_visible { INK } else { CYAN }, 36, 294, vw - 162, 44, &shown);
        }
        button(
            ControlId::TogglePassword,
            vw - 106,
            294,
            82,
            44,
            if state.password_visible { "Hide" } else { "Show" },
            false,
            true,
        );
        button(
            ControlId::RememberPassword,
            24,
            348,
            260,
            30,
            "Remember password",
            state.password_remember,
            true,
        );
        if state.password_saved {
            button(ControlId::ForgetPassword, vw - 90, 348, 66, 30, "Forget", false, true);
        }
        // Join is ALWAYS enabled, even with an empty password (blank = no password).
        button(ControlId::Join, 24, 390, 156, 44, "Join", true, true);
        button(ControlId::Cancel, 192, 390, 120, 44, "Cancel", false, true);
        label(small, MUTED, 24, 446, vw - 48, 24, hint);
    } else if tab == 0 {
        // ---- Home: Launch + "Your PC & Sync Status" + clipped settings grid ----
        let theme = UiTheme::default();
        let fonts = UiFonts { large, section, bold, body, small };
        let mut tmp_hits: Vec<HitRect> = Vec::new();
        let layout = home_layout(vw, vh, banner_res);
        let sync = sync_pre;
        let needs_sync = matches!(sync, SyncState::Behind | SyncState::NeedsRepair);
        let tiny = state.prefs.tiny_install;
        let launch_label = if tiny && !st.stream_installed { "Install Tiny ARK" } else { "Launch ARK" };
        {
            let mut ui = UiCtx::new(g, hdc, dpi, &theme, &fonts, state.hovered, state.pressed, busy, &mut tmp_hits);
            // 1. Primary action row (+ Sync/Repair beside Launch only when needed).
            if needs_sync {
                let (launch_r, sync_r) = layout.launch.take_right(132, 10);
                // take_right returns (rest, right slice); Launch takes the rest.
                ui.button(ControlId::Play, ButtonStyle::Primary, launch_r, launch_label, tiny || verified || st.game_dir_valid);
                let lbl = if sync == SyncState::NeedsRepair { "Repair" } else { "Sync files" };
                ui.button(ControlId::SyncGameFiles, ButtonStyle::Secondary, sync_r, lbl, true);
            } else {
                // A Steam game without the patch can launch: the launch preflight installs the patch onto it.
                ui.button(ControlId::Play, ButtonStyle::Primary, layout.launch, launch_label, tiny || verified || st.game_dir_valid);
            }
            // 2. "Your PC & Sync Status" card.
            ui.text_line(section, INK, Rect::new(24, layout.card.y - 24, vw - 48, 22), "Your PC & Sync Status", false);
            ui.card(layout.card);
            let row1 = Rect::new(layout.card.x + 14, layout.card.y + 6, layout.card.w - 28, 36);
            let mode_label = if tiny { "Tiny Install" } else { "Steam Install" };
            let mode_tone = if tiny { BadgeTone::Accent } else { BadgeTone::Muted };
            let bw = ui.badge_auto(row1.x, row1.y + 3, 28, mode_label, mode_tone);
            let folder_name = {
                let dir = if tiny { st.stream_dir.as_deref() } else { st.game_dir.as_deref() };
                dir.and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| if tiny { "ARK (Stream)".into() } else { "ARK".into() })
            };
            ui.text_line(body, MUTED, Rect::new(row1.x + bw + 10, row1.y, 180, 34), &folder_name, false);
            // Inline mode switch.
            ui.button(ControlId::Tiny, ButtonStyle::Switch { on: tiny }, Rect::new(row1.x + bw + 196, row1.y + 4, 40, 26), "", true);
            // Right-side ghost links: Folder… and Remove (confirm card).
            let right_x = layout.card.right() - 14;
            let remove_id = if tiny { ControlId::StreamAction } else { ControlId::PerfAction };
            let can_remove = if tiny { st.stream_installed } else { st.perf_installed };
            if can_remove && !tiny_busy {
                ui.button(remove_id, ButtonStyle::Ghost, Rect::new(right_x - 62, row1.y + 2, 62, 30), "Remove", true);
            }
            ui.button(ControlId::BrowseFolder, ButtonStyle::Ghost, Rect::new(right_x - 132, row1.y + 2, 66, 30), "Folder…", true);
            // Row 2: sync pill + explanation (+ compact Sync button when behind/repair).
            let row2 = Rect::new(layout.card.x + 14, layout.card.y + 44, layout.card.w - 28, 36);
            let installed_v = installed_v_pre;
            let bundled_v = bundled_v_pre;
            let fmt_v = |v: Option<u64>| v.map(|c| format!("v{c}")).unwrap_or_else(|| "not installed".into());
            let (pill, tone, expl): (String, BadgeTone, String) = match sync {
                SyncState::Synced => (
                    format!("Synced · {}", fmt_v(installed_v)),
                    BadgeTone::Success,
                    "App and game files match on your PC".into(),
                ),
                SyncState::Behind => (
                    format!("Patch behind · {} → {}", fmt_v(installed_v), fmt_v(bundled_v)),
                    BadgeTone::Warning,
                    "Click Sync or Launch to update game files".into(),
                ),
                SyncState::NeedsRepair => (
                    "Needs repair".into(),
                    BadgeTone::Danger,
                    repair_reason_pre.clone().unwrap_or_else(|| "Game files need repair".into()),
                ),
                SyncState::NotInstalled => (
                    "Not installed".into(),
                    BadgeTone::Muted,
                    "Install Tiny or choose your ARK folder to start".into(),
                ),
            };
            let pw = ui.badge_auto(row2.x, row2.y + 3, 28, &pill, tone);
            ui.text_line(small, MUTED, Rect::new(row2.x + pw + 10, row2.y, (row2.w - pw - 110).max(80), 34), &expl, false);
            if needs_sync {
                let lbl = if sync == SyncState::NeedsRepair { "Repair" } else { "Sync" };
                ui.button(
                    ControlId::SyncGameFiles,
                    ButtonStyle::Primary,
                    Rect::new(layout.card.right() - 14 - 84, row2.y + 2, 84, 30),
                    lbl,
                    true,
                );
            }
            // 3. Game settings: clipped 2-column grid strictly inside settings rect.
            ui.text_line(section, INK, layout.settings_label, "Game settings", false);
            let total = ark_contracts::client_options::OPTIONS.len() + 1; // + Send diagnostics
            let rows_needed = ((total + 1) / 2) as i32;
            let row_h = (layout.settings.h / rows_needed.max(1)).clamp(28, 36);
            let col_w = (layout.settings.w / 2).max(120);
            for i in 0..total {
                let x = layout.settings.x + (i % 2) as i32 * col_w;
                let y = layout.settings.y + (i / 2) as i32 * row_h;
                if y + row_h > layout.settings.bottom() {
                    break; // clipped: never overlaps footer/banner
                }
                let cell = Rect::new(x, y, col_w, row_h);
                let (is_diag, name, on, id) = if i < ark_contracts::client_options::OPTIONS.len() {
                    (false, ark_contracts::client_options::OPTIONS[i].0, lib.options.0[i], ControlId::Option(i))
                } else {
                    (true, "Send diagnostics", lib.diagnostics, ControlId::Diagnostics)
                };
                let _ = is_diag;
                ui.text_line(body, INK, Rect::new(cell.x + 2, cell.y, cell.w - 52, cell.h), name, false);
                ui.button(id, ButtonStyle::Switch { on }, Rect::new(cell.x + cell.w - 48, cell.y + (cell.h - 24) / 2, 44, 24), "", true);
            }
        }
        deferred_hits.append(&mut tmp_hits);
    } else {
        let selected_server = selected_server_pre.clone();
        let theme = UiTheme::default();
        let fonts = UiFonts { large, section, bold, body, small };
        let mut tmp_hits: Vec<HitRect> = Vec::new();
        {
            let mut ui = UiCtx::new(g, hdc, dpi, &theme, &fonts, state.hovered, state.pressed, busy, &mut tmp_hits);
            browser::paint(g, hdc, dpi, lib, vw, vh - banner_res, &rows, &mut ui, selected_server.as_deref());
        }
        deferred_hits.append(&mut tmp_hits);
    }
    // No auto-update: when the bottom-left Update card is already open, keep the footer
    // button quiet so two bright cyan Update buttons aren't stacked on top of each other.
    let card_shows_update = banner_res > 0 && state.pending_confirm.is_none() && (state.available_update.is_some() || state.lib.updating);
    let update_label = match state.available_update.as_ref() {
        Some(cand) if !card_shows_update => format!("Update {}", cand.tag),
        _ if state.lib.checking => "Checking…".to_string(),
        _ => "Check for updates".to_string(),
    };
    button(
        ControlId::AppUpdate,
        24,
        footer_y,
        168,
        38,
        &update_label,
        state.available_update.is_some() && !card_shows_update,
        !state.lib.updating && !state.lib.checking,
    );
    state.hit_rects.append(&mut deferred_hits);
    let has_update_btn = true;
    let can_join_footer = state.prefs.tiny_install
        || (state.status.perf_installed
            && state.status.game_dir_valid
            && state.status.integrity_warnings.is_empty());
    let footer_hint = if tab == 1 && !can_join_footer && state.prompt.is_none() {
        "Join sets up Tiny Install first. It only takes a few steps."
    } else {
        ""
    };
    let (msg, is_warning) = status_footer_line(
        state.busy_message.as_deref(),
        state.error_message.as_deref(),
        state.game_status.as_ref(),
        state.notice.as_deref(),
        footer_hint,
        state.needs_steam_restart,
    );
    let _ = has_update_btn;
    // Single status strip right above the footer on every tab (never jumps).
    // When the banner shows it sits right of the card instead of behind it.
    let home_msg = home_layout(vw, vh, banner_res).msg;
    let (msg_x, msg_y, msg_w) = (home_msg.x, home_msg.y, home_msg.w);
    unsafe {
        draw_text_wrapped(
            hdc,
            small,
            if is_warning { GOLD } else { CYAN },
            &msg,
            s(msg_x),
            s(msg_y),
            s(msg_w),
            s(20),
        );
    }
    // Version text cleanly right-aligned in the footer bar (never under toggles).
    {
        let version = crate::releases::display_version(crate::releases::VERSION);
        unsafe {
            draw_text_line(
                hdc, small, MUTED, &format!("OpenARK {version}"),
                s(vw - 190), s(footer_y), s(166), s(38), true,
            );
        }
    }
    // Bottom-left in-app update/confirm card (above footer, below nothing else).
    {
        let theme = UiTheme::default();
        let fonts = UiFonts { large, section, bold, body, small };
        let mut tmp_hits: Vec<HitRect> = Vec::new();
        {
            // busy=false: the card itself disables its button only while installing.
            let mut ui = UiCtx::new(g, hdc, dpi, &theme, &fonts, state.hovered, state.pressed, false, &mut tmp_hits);
            banner::paint(&mut ui, &theme, state, vw, vh);
        }
        state.hit_rects.extend(tmp_hits);
    }
    let _ = lb;
    unsafe {
        GdipDeleteGraphics(g);
        for f in [large, section, bold, body, small] {
            DeleteObject(f as HGDIOBJ);
        }
    }
}

/// Pure footer message + warning-color selection so GUI tests and CLI `game status`
/// verify byte-for-byte parity with `ark_contracts::join::display_line`.
pub fn status_footer_line(
    busy_message: Option<&str>,
    error_message: Option<&str>,
    game_status: Option<&crate::join_observer::ObservedStatus>,
    notice: Option<&str>,
    footer_hint: &str,
    needs_steam_restart: bool,
) -> (String, bool) {
    let watch_msg = game_status
        .filter(|s| s.snapshot.stage != ark_contracts::join::JoinStage::Idle)
        .map(|s| s.line.as_str());
    let watch_is_error = game_status.is_some_and(crate::join_observer::ObservedStatus::is_warning_or_error);
    let msg = busy_message
        .or(error_message)
        .or(watch_msg)
        .or(notice)
        .unwrap_or(if !footer_hint.is_empty() {
            footer_hint
        } else if needs_steam_restart {
            "Restart Steam once before launching."
        } else {
            ""
        });
    let is_warning = error_message.is_some() || watch_is_error || !footer_hint.is_empty();
    (msg.to_string(), is_warning)
}

#[cfg(test)]
mod tests {
    use super::tiny_button_label;
    use super::{banner, home_layout};

    #[test]
    fn home_layout_never_overlaps_footer_at_any_size() {
        for (vw, vh) in [(560, 630), (900, 760), (560, 800)] {
            for reserve in [0, banner::CARD_H + banner::CARD_GAP] {
                let l = home_layout(vw, vh, reserve);
                assert!(l.settings.bottom() <= l.footer.y - 8, "settings overlap footer at {vw}x{vh} reserve {reserve}");
                assert!(l.settings.bottom() <= l.msg.y - 6 || reserve > 0, "settings overlap msg strip");
                assert!(l.card.bottom() < l.settings_label.y);
                assert!(l.launch.bottom() <= l.card.y);
                assert_eq!(l.footer.y, vh - 46);
                assert!(l.msg.bottom() <= l.footer.y + 2);
                if reserve > 0 {
                    assert!(l.settings.bottom() <= banner::banner_rect(vw, l.footer.y).y, "settings hide behind banner");
                }
            }
        }
    }

    #[test]
    fn tiny_button_label_follows_install_state() {
        assert_eq!(tiny_button_label(false, false, false), "Install");
        assert_eq!(tiny_button_label(false, true, false), "Installing…");
        assert_eq!(tiny_button_label(true, false, false), "Installed");
        assert_eq!(tiny_button_label(true, true, false), "Installed");
        assert_eq!(tiny_button_label(true, false, true), "Uninstall");
    }
}

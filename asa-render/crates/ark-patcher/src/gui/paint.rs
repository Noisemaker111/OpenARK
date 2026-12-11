// paint.rs — GDI/GDI+ painting: fonts, text/shape helpers, button rendering, and full-window paint.

use super::*;

fn create_font_px(dpi: u32, logical_px: i32, semibold: bool) -> HFONT {
    let height = -sc(logical_px, dpi).max(1);
    let face = wide("Segoe UI");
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

unsafe fn measure_text_width(hdc: HDC, font: HFONT, text: &str) -> i32 {
    let old = SelectObject(hdc, font as HGDIOBJ);
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let wtext: Vec<u16> = text.encode_utf16().collect();
    DrawTextW(
        hdc,
        wtext.as_ptr(),
        wtext.len() as i32,
        &mut r,
        DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
    );
    SelectObject(hdc, old);
    r.right - r.left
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

unsafe fn draw_text_wrapped_vcenter(
    hdc: HDC,
    font: HFONT,
    color_argb: u32,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let old = SelectObject(hdc, font as HGDIOBJ);
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, argb_to_colorref(color_argb));
    let wtext: Vec<u16> = text.encode_utf16().collect();
    let mut calc = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: 0,
    };
    DrawTextW(
        hdc,
        wtext.as_ptr(),
        wtext.len() as i32,
        &mut calc,
        DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
    );
    let text_h = (calc.bottom - calc.top).min(h);
    let top_y = y + ((h - text_h) / 2).max(0);
    let mut r = RECT {
        left: x,
        top: top_y,
        right: x + w,
        bottom: y + h,
    };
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

unsafe fn draw_hline(g: *mut GpGraphics, x1: i32, x2: i32, y: i32, color: u32, width: f32) {
    let mut pen: *mut GpPen = std::ptr::null_mut();
    GdipCreatePen1(color, width, UnitPixel, &mut pen);
    GdipDrawLine(g, pen, x1 as f32, y as f32 + 0.5, x2 as f32, y as f32 + 0.5);
    GdipDeletePen(pen);
}

unsafe fn draw_check_badge(g: *mut GpGraphics, x: i32, y: i32, size: i32, dpi: u32) {
    let s = size as f32;
    let mut brush: *mut GpBrush = std::ptr::null_mut();
    GdipCreateSolidFill(GREEN_CHECK, &mut brush as *mut _ as *mut _);
    GdipFillEllipse(g, brush, x as f32, y as f32, s, s);
    GdipDeleteBrush(brush);

    let stroke_w = (1.75 * dpi as f32 / 96.0).max(1.5);
    let mut pen: *mut GpPen = std::ptr::null_mut();
    GdipCreatePen1(BG_WHITE, stroke_w, UnitPixel, &mut pen);
    GdipSetPenStartCap(pen, LineCapRound);
    GdipSetPenEndCap(pen, LineCapRound);
    GdipSetPenLineJoin(pen, LineJoinRound);

    let x1 = x as f32 + s * 0.27;
    let y1 = y as f32 + s * 0.52;
    let x2 = x as f32 + s * 0.44;
    let y2 = y as f32 + s * 0.69;
    let x3 = x as f32 + s * 0.74;
    let y3 = y as f32 + s * 0.34;
    GdipDrawLine(g, pen, x1, y1, x2, y2);
    GdipDrawLine(g, pen, x2, y2, x3, y3);
    GdipDeletePen(pen);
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

fn paint_ui(hdc: HDC, w: i32, h: i32, dpi: u32, state: &mut AppState) {
    let s = |v: i32| sc(v, dpi);
    let sf = |v: f32| v * (dpi as f32 / 96.0);
    let pad = s(20);
    let content_w = w - pad * 2;
    let stroke_1 = sf(1.0).max(1.0);

    state.hit_rects.clear();

    // Pixel-exact ClearType Segoe UI fonts scaled cleanly across 100% / 125% / 150% DPI
    let f_app_title = create_font_px(dpi, 18, true);
    let f_row_title = create_font_px(dpi, 14, true);
    let f_body = create_font_px(dpi, 12, false);
    let f_btn = create_font_px(dpi, 12, true);
    let f_meta = create_font_px(dpi, 12, false);
    let f_meta_bold = create_font_px(dpi, 12, true);
    let f_micro = create_font_px(dpi, 11, false);
    let f_micro_bold = create_font_px(dpi, 11, true);

    unsafe {
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        GdipCreateFromHDC(hdc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeHighQuality);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);

        // Clean Crisp White base
        fill_rect(g, 0, 0, w, h, BG_WHITE);

        // =====================================================================
        // 1. Header + One-Line Steam Sub-bar (0 .. HEADER_H)
        // =====================================================================
        let header_h = s(HEADER_H);

        // Title left
        draw_text_line(
            hdc,
            f_app_title,
            INK_PRIMARY,
            "ARK Patcher",
            pad,
            s(14),
            s(220),
            s(26),
            false,
        );

        // Compact segmented selector (ASA | ASE) right
        let seg_w = s(108);
        let seg_h = s(28);
        let seg_x = w - pad - seg_w;
        let seg_y = s(14);
        fill_round_rect(g, seg_x, seg_y, seg_w, seg_h, sf(6.0), BG_SURFACE);
        stroke_round_rect(g, seg_x, seg_y, seg_w, seg_h, sf(6.0), DIVIDER, stroke_1);

        let seg_pad = s(2);
        let half_w = (seg_w - seg_pad * 2) / 2;
        let tab_asa = HitRect {
            id: ControlId::TabAsa,
            x: seg_x + seg_pad,
            y: seg_y + seg_pad,
            w: half_w,
            h: seg_h - seg_pad * 2,
            enabled: true,
        };
        let tab_ase = HitRect {
            id: ControlId::TabAse,
            x: seg_x + seg_pad + half_w,
            y: seg_y + seg_pad,
            w: seg_w - seg_pad * 2 - half_w,
            h: seg_h - seg_pad * 2,
            enabled: true,
        };
        state.hit_rects.push(tab_asa);
        state.hit_rects.push(tab_ase);

        for (tab, g_kind, label) in [(tab_asa, Game::Asa, "ASA"), (tab_ase, Game::Ase, "ASE")] {
            let active = state.game == g_kind;
            let hovered = state.hovered == Some(tab.id);
            let fill = if active {
                INK_PRIMARY
            } else if hovered {
                BG_NEUTRAL_HOVER
            } else {
                0
            };
            if fill != 0 {
                fill_round_rect(g, tab.x, tab.y, tab.w, tab.h, sf(4.5), fill);
            }
            let txt_col = if active { BG_WHITE } else { INK_BODY };
            draw_text_line(hdc, f_btn, txt_col, label, tab.x, tab.y, tab.w, tab.h, true);
        }

        // One-line muted Steam folder link: "Steam: ARK Survival Ascended · Change"
        let sub_y = s(44);
        let sub_h = s(18);
        let (folder_label, action_label, is_valid) = state.steam_folder_label();
        let sep_text = " \u{00B7} ";
        let sep_w = measure_text_width(hdc, f_meta, sep_text);
        let act_font = if is_valid { f_meta } else { f_meta_bold };
        let act_w = measure_text_width(hdc, act_font, action_label);
        let max_folder_w = (content_w - sep_w - act_w - s(4)).max(s(80));
        let raw_folder_w = measure_text_width(hdc, f_meta, &folder_label);
        let folder_w = raw_folder_w.min(max_folder_w);

        let folder_col = if is_valid { INK_MUTED } else { INK_DANGER };
        draw_text_line(
            hdc,
            f_meta,
            folder_col,
            &folder_label,
            pad,
            sub_y,
            folder_w,
            sub_h,
            false,
        );

        let sep_x = pad + folder_w;
        draw_text_line(hdc, f_meta, INK_FAINT, sep_text, sep_x, sub_y, sep_w, sub_h, false);

        let act_x = sep_x + sep_w;
        let browse_hover = state.hovered == Some(ControlId::BrowseFolder);
        let browse_press = state.pressed == Some(ControlId::BrowseFolder);
        let act_col = if !is_valid {
            if browse_press {
                ORANGE_PRESSED
            } else if browse_hover {
                ORANGE_HOVER
            } else {
                ORANGE_PRIMARY
            }
        } else if browse_press {
            ORANGE_PRESSED
        } else if browse_hover {
            ORANGE_PRIMARY
        } else {
            INK_BODY
        };
        draw_text_line(
            hdc,
            act_font,
            act_col,
            action_label,
            act_x,
            sub_y,
            act_w + s(2),
            sub_h,
            false,
        );
        let ul_col = if browse_hover || browse_press || !is_valid {
            act_col
        } else {
            BORDER_BTN
        };
        draw_hline(g, act_x, act_x + act_w, sub_y + sub_h - s(2), ul_col, stroke_1);
        state.hit_rects.push(HitRect {
            id: ControlId::BrowseFolder,
            x: act_x - s(4),
            y: sub_y - s(3),
            w: act_w + s(8),
            h: sub_h + s(6),
            enabled: true,
        });

        draw_hline(g, 0, w, header_h, DIVIDER, stroke_1);

        // =====================================================================
        // 2. Two Clean Feature Rows (Zero Checkboxes, Zero Nested Cards)
        // =====================================================================
        let row_h = s(ROW_H);
        let btn_w = s(80);
        let btn_h = s(32);
        let check_sz = s(15);
        let gap_to_btn = s(16);

        let rows = [
            (
                ControlId::PerfAction,
                state.status.perf_installed,
                state.status.game_dir_valid,
                state.game.module_title(PatchModule::Perf),
                state.game.perf_summary(),
                false,
            ),
            (
                ControlId::StreamAction,
                state.status.stream_installed,
                state.status.stream_dir_valid,
                state.game.module_title(PatchModule::Stream),
                state.game.stream_disk_summary(),
                true,
            ),
        ];

        for (i, (ctrl_id, installed, enabled, title, desc, show_stream_folder)) in rows.into_iter().enumerate() {
            let row_y = header_h + (i as i32) * row_h + s(1);
            let band_h = row_h - s(1);

            // Subtle calm tint when installed; crisp white when stock
            if installed {
                fill_rect(g, 0, row_y, w, band_h, BG_ROW_ACTIVE);
            }

            let btn_x = w - pad - btn_w;
            let btn_y = row_y + (band_h - btn_h) / 2;
            let text_max_w = btn_x - pad - gap_to_btn;

            // Title row (green check circle inline left of title when active)
            let title_y = if show_stream_folder {
                row_y + s(11)
            } else {
                row_y + s(19)
            };
            let title_h = s(20);
            if installed {
                draw_check_badge(g, pad, title_y + (title_h - check_sz) / 2 + s(1), check_sz, dpi);
                let title_x = pad + check_sz + s(7);
                draw_text_line(
                    hdc,
                    f_row_title,
                    INK_PRIMARY,
                    title,
                    title_x,
                    title_y,
                    text_max_w - check_sz - s(7),
                    title_h,
                    false,
                );
            } else {
                draw_text_line(
                    hdc,
                    f_row_title,
                    INK_PRIMARY,
                    title,
                    pad,
                    title_y,
                    text_max_w,
                    title_h,
                    false,
                );
            }

            // Plain 1-sentence player-benefit description (clean 2-line wrap)
            let desc_y = if show_stream_folder {
                row_y + s(34)
            } else {
                row_y + s(43)
            };
            draw_text_wrapped(hdc, f_body, INK_BODY, desc, pad, desc_y, text_max_w, s(34));

            // Subtle one-line separate folder selector inside Tiny Install row
            if show_stream_folder {
                let sf_y = row_y + s(71);
                let sf_h = s(16);
                let (sf_label, sf_act, sf_valid) = state.stream_folder_label();
                let sf_sep = " \u{00B7} ";
                let sf_sep_w = measure_text_width(hdc, f_micro, sf_sep);
                let sf_act_font = if sf_valid { f_micro } else { f_micro_bold };
                let sf_act_w = measure_text_width(hdc, sf_act_font, sf_act);
                let sf_max_w = (text_max_w - sf_sep_w - sf_act_w - s(4)).max(s(60));
                let sf_w = measure_text_width(hdc, f_micro, &sf_label).min(sf_max_w);

                let sf_col = if sf_valid { INK_MUTED } else { INK_DANGER };
                draw_text_line(hdc, f_micro, sf_col, &sf_label, pad, sf_y, sf_w, sf_h, false);

                let sf_sep_x = pad + sf_w;
                draw_text_line(hdc, f_micro, INK_FAINT, sf_sep, sf_sep_x, sf_y, sf_sep_w, sf_h, false);

                let sf_act_x = sf_sep_x + sf_sep_w;
                let sf_hover = state.hovered == Some(ControlId::BrowseStreamFolder);
                let sf_press = state.pressed == Some(ControlId::BrowseStreamFolder);
                let sf_act_col = if !sf_valid {
                    if sf_press {
                        ORANGE_PRESSED
                    } else if sf_hover {
                        ORANGE_HOVER
                    } else {
                        ORANGE_PRIMARY
                    }
                } else if sf_press {
                    ORANGE_PRESSED
                } else if sf_hover {
                    ORANGE_PRIMARY
                } else {
                    INK_BODY
                };
                draw_text_line(
                    hdc,
                    sf_act_font,
                    sf_act_col,
                    sf_act,
                    sf_act_x,
                    sf_y,
                    sf_act_w + s(2),
                    sf_h,
                    false,
                );
                let sf_ul_col = if sf_hover || sf_press || !sf_valid {
                    sf_act_col
                } else {
                    BORDER_BTN
                };
                draw_hline(
                    g,
                    sf_act_x,
                    sf_act_x + sf_act_w,
                    sf_y + sf_h - s(1),
                    sf_ul_col,
                    stroke_1,
                );
                state.hit_rects.push(HitRect {
                    id: ControlId::BrowseStreamFolder,
                    x: sf_act_x - s(4),
                    y: sf_y - s(2),
                    w: sf_act_w + s(8),
                    h: sf_h + s(4),
                    enabled: true,
                });
            }

            // Single unmistakable right-aligned action button
            let btn_rect = HitRect {
                id: ctrl_id,
                x: btn_x,
                y: btn_y,
                w: btn_w,
                h: btn_h,
                enabled,
            };
            state.hit_rects.push(btn_rect);

            let is_hover = state.hovered == Some(ctrl_id);
            let is_press = state.pressed == Some(ctrl_id);

            if installed {
                let (fill, border, text_col) = if !enabled {
                    (BG_DISABLED, DIVIDER, INK_FAINT)
                } else if is_press {
                    (BG_DANGER_PRESSED, BORDER_DANGER_PRESSED, INK_DANGER_PRESSED)
                } else if is_hover {
                    (BG_DANGER_HOVER, BORDER_DANGER_HOVER, INK_DANGER)
                } else {
                    (BG_WHITE, BORDER_BTN, INK_BTN_OUTLINE)
                };
                draw_button(
                    g,
                    hdc,
                    f_btn,
                    btn_rect,
                    "Remove",
                    fill,
                    Some(border),
                    text_col,
                    sf(6.0),
                    dpi,
                );
            } else {
                let (fill, border, text_col) = if !enabled {
                    (BG_DISABLED, Some(DIVIDER), INK_FAINT)
                } else if is_press {
                    (ORANGE_PRESSED, None, BG_WHITE)
                } else if is_hover {
                    (ORANGE_HOVER, None, BG_WHITE)
                } else {
                    (ORANGE_PRIMARY, None, BG_WHITE)
                };
                draw_button(g, hdc, f_btn, btn_rect, "Install", fill, border, text_col, sf(6.0), dpi);
            }

            draw_hline(g, 0, w, header_h + ((i as i32) + 1) * row_h, DIVIDER, stroke_1);
        }

        // =====================================================================
        // 3. One-Line Footer + Subtle "Remove all" (ONLY when both installed)
        // =====================================================================
        let footer_y = header_h + row_h * 2 + s(1);
        let footer_h = (h - footer_y).max(s(FOOTER_H - 1));
        let (footer_kind, footer_msg) = state.footer_state();

        let footer_bg = match footer_kind {
            FooterKind::SteamRestart => BG_WARN,
            FooterKind::Error => BG_ERROR,
            FooterKind::Stock | FooterKind::Installed => BG_FOOTER,
        };
        fill_rect(g, 0, footer_y, w, footer_h, footer_bg);

        let both_installed = state.status.perf_installed && state.status.stream_installed;
        let show_remove_all = both_installed && state.status.game_dir_valid && state.status.stream_dir_valid;

        let mut msg_w = content_w;
        if show_remove_all {
            let ra_label = "Remove all";
            let ra_text_w = measure_text_width(hdc, f_meta_bold, ra_label);
            let ra_pad_x = s(6);
            let ra_h = s(24);
            let ra_y = footer_y + (footer_h - ra_h) / 2;
            let ra_text_x = w - pad - ra_text_w;
            let ra_rect = HitRect {
                id: ControlId::RemoveAll,
                x: ra_text_x - ra_pad_x,
                y: ra_y,
                w: ra_text_w + ra_pad_x * 2,
                h: ra_h,
                enabled: true,
            };
            state.hit_rects.push(ra_rect);

            let is_hover = state.hovered == Some(ControlId::RemoveAll);
            let is_press = state.pressed == Some(ControlId::RemoveAll);
            let (fill, txt_col) = if is_press {
                (BG_DANGER_PRESSED, INK_DANGER_PRESSED)
            } else if is_hover {
                (BG_DANGER_HOVER, INK_DANGER)
            } else {
                (0, INK_MUTED)
            };
            if fill != 0 {
                fill_round_rect(g, ra_rect.x, ra_rect.y, ra_rect.w, ra_rect.h, sf(5.0), fill);
            }
            draw_text_line(
                hdc,
                f_meta_bold,
                txt_col,
                ra_label,
                ra_text_x,
                ra_y,
                ra_text_w + s(2),
                ra_h,
                false,
            );
            msg_w = ra_rect.x - pad - s(8);
        }

        let (msg_font, msg_col) = match footer_kind {
            FooterKind::Stock => (f_meta, INK_MUTED),
            FooterKind::Installed => (f_micro, INK_BTN_OUTLINE),
            FooterKind::SteamRestart => (f_meta_bold, INK_WARN),
            FooterKind::Error => (f_meta_bold, INK_DANGER),
        };
        draw_text_wrapped_vcenter(hdc, msg_font, msg_col, &footer_msg, pad, footer_y, msg_w, footer_h);

        GdipDeleteGraphics(g);
        DeleteObject(f_app_title as HGDIOBJ);
        DeleteObject(f_row_title as HGDIOBJ);
        DeleteObject(f_body as HGDIOBJ);
        DeleteObject(f_btn as HGDIOBJ);
        DeleteObject(f_meta as HGDIOBJ);
        DeleteObject(f_meta_bold as HGDIOBJ);
        DeleteObject(f_micro as HGDIOBJ);
        DeleteObject(f_micro_bold as HGDIOBJ);
    }
}

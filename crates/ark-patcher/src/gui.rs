// gui.rs — Native Win32 + GDI/GDI+ DPI-aware single-window UI for `ark-patcher` (Crisp White #ffffff + Signal Orange #d9480f, zero GPU/WebView/Electron overhead).

#![cfg(windows)]

use crate::cli::GuiLaunchArgs;
use crate::game::{Game, PatchModule};
use crate::patcher::{GameStatus, PatcherConfig, inspect_status, install_modules, uninstall_modules};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDrawLine, GdipDrawPath, GdipFillPath, GdipSetSmoothingMode, GdiplusShutdown,
    GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, GpPen, SmoothingModeAntiAlias,
    UnitPixel,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
    SHGetPathFromIDListW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, IDC_ARROW, IDC_HAND, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOW,
    SW_SHOWNOACTIVATE, SetCursor, ShowWindow, TranslateMessage, WM_CREATE, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW,
    WS_CAPTION, WS_MINIMIZEBOX, WS_SYSMENU,
};

// Base logical dimensions (at 96 DPI)
const BASE_W: i32 = 600;
const BASE_H: i32 = 488;

// Color palette — Crisp White + Signal Orange (strictly aligned with ui-review)
const BG_WHITE: u32 = 0xFFFF_FFFF;
const BG_SURFACE: u32 = 0xFFF5_F6F8;
const BG_ROW_ACTIVE: u32 = 0xFFFF_FAF7;
const BG_WARN: u32 = 0xFFFF_F7ED;
const BORDER_SUBTLE: u32 = 0xFFE1_E4EB;
const BORDER_STRONG: u32 = 0xFFD0_D5DD;
const BORDER_ORANGE_SOFT: u32 = 0xFFF3_B9A0;
const BORDER_WARN: u32 = 0xFFFD_BA74;
const BORDER_DANGER: u32 = 0xFFE8_B4B0;

const ORANGE_PRIMARY: u32 = 0xFFD9_480F;
const ORANGE_HOVER: u32 = 0xFFC2_3E0C;
const ORANGE_PRESSED: u32 = 0xFFA6_340A;

const INK_PRIMARY: u32 = 0xFF14_161A;
const INK_HOVER: u32 = 0xFF28_2C34;
const INK_SECONDARY: u32 = 0xFF5C_6370;
const INK_MUTED: u32 = 0xFF8A_92A0;
const INK_SUCCESS: u32 = 0xFF15_803D;
const INK_DANGER: u32 = 0xFFB4_2318;
const INK_WARN: u32 = 0xFF9A_3412;
const BG_DANGER_HOVER: u32 = 0xFFFE_F2F2;
const BG_NEUTRAL_HOVER: u32 = 0xFFEC_EEF2;
const BG_DISABLED: u32 = 0xFFF2_F4F7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    TabAsa,
    TabAse,
    BrowseFolder,
    PerfAction,
    StreamAction,
    InstallBoth,
    RemoveAll,
}

#[derive(Debug, Clone, Copy)]
struct HitRect {
    id: ControlId,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    enabled: bool,
}

impl HitRect {
    fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

struct AppState {
    game: Game,
    steam_root_override: Option<PathBuf>,
    game_dir_overrides: [Option<PathBuf>; 2],
    payload_dir_override: Option<PathBuf>,
    stream_origin_url: Option<String>,
    steam_running_override: Option<bool>,
    status: GameStatus,
    message: String,
    message_is_error: bool,
    hovered: Option<ControlId>,
    pressed: Option<ControlId>,
    hit_rects: Vec<HitRect>,
    screenshot_path: Option<PathBuf>,
    screenshot_saved: bool,
}

impl AppState {
    fn new(args: GuiLaunchArgs) -> Self {
        let mut overrides = [None, None];
        if let Some(dir) = args.game_dir {
            overrides[game_idx(args.initial_game)] = Some(dir);
        }
        let mut state = Self {
            game: args.initial_game,
            steam_root_override: args.steam_root,
            game_dir_overrides: overrides,
            payload_dir_override: args.payload_dir,
            stream_origin_url: args.stream_origin_url,
            steam_running_override: args.steam_running_override,
            status: inspect_status(&PatcherConfig::default(), args.initial_game),
            message: "Launch ARK normally from Steam after patching.".to_string(),
            message_is_error: false,
            hovered: None,
            pressed: None,
            hit_rects: Vec::new(),
            screenshot_path: args.screenshot_path,
            screenshot_saved: false,
        };
        state.refresh();
        state.message = default_status_message(&state.status);
        state
    }

    fn current_config(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: self.steam_root_override.clone(),
            game_dir_override: self.game_dir_overrides[game_idx(self.game)].clone(),
            payload_dir_override: self.payload_dir_override.clone(),
            stream_origin_url: self.stream_origin_url.clone(),
            cache_mb: None,
            ram_mb: None,
            steam_running_override: self.steam_running_override,
        }
    }

    fn refresh(&mut self) {
        let cfg = self.current_config();
        self.status = inspect_status(&cfg, self.game);
    }

    fn switch_game(&mut self, game: Game) {
        if self.game != game {
            self.game = game;
            self.message_is_error = false;
            self.refresh();
            self.message = default_status_message(&self.status);
        }
    }

    fn toggle_module(&mut self, module: PatchModule) {
        let installed = match module {
            PatchModule::Perf => self.status.perf_installed,
            PatchModule::Stream => self.status.stream_installed,
        };
        let cfg = self.current_config();
        let res = if installed {
            uninstall_modules(&cfg, self.game, &[module])
        } else {
            install_modules(&cfg, self.game, &[module])
        };
        match res {
            Ok(rep) => {
                self.message_is_error = false;
                if installed {
                    self.message = format!("Removed {}.", module.title());
                } else if rep.steam_running_warning {
                    self.message = format!(
                        "Installed {}. Restart Steam before clicking Play.",
                        module.title()
                    );
                } else {
                    self.message = format!(
                        "Installed {}. Launch {} normally from Steam.",
                        module.title(),
                        self.game.short_label()
                    );
                }
                self.refresh();
            }
            Err(e) => {
                self.message_is_error = true;
                self.message = e;
                self.refresh();
            }
        }
    }

    fn install_both(&mut self) {
        let cfg = self.current_config();
        match install_modules(&cfg, self.game, &[PatchModule::Perf, PatchModule::Stream]) {
            Ok(rep) => {
                self.message_is_error = false;
                if rep.steam_running_warning {
                    self.message =
                        "Installed both patches. Restart Steam before clicking Play.".to_string();
                } else {
                    self.message = format!(
                        "Installed both patches. Launch {} normally from Steam.",
                        self.game.short_label()
                    );
                }
                self.refresh();
            }
            Err(e) => {
                self.message_is_error = true;
                self.message = e;
                self.refresh();
            }
        }
    }

    fn remove_all(&mut self) {
        let cfg = self.current_config();
        match uninstall_modules(&cfg, self.game, &[PatchModule::Perf, PatchModule::Stream]) {
            Ok(rep) => {
                self.message_is_error = false;
                if rep.steam_running_warning {
                    self.message =
                        "Removed all patches and restored launch options. Restart Steam."
                            .to_string();
                } else {
                    self.message =
                        "Removed all patches and restored stock Steam launch options.".to_string();
                }
                self.refresh();
            }
            Err(e) => {
                self.message_is_error = true;
                self.message = e;
                self.refresh();
            }
        }
    }
}

fn default_status_message(st: &GameStatus) -> String {
    if !st.game_dir_valid {
        return "Select a valid ARK install folder to enable patching.".to_string();
    }
    match (st.perf_installed, st.stream_installed) {
        (false, false) => "Stock install — no patches active.".to_string(),
        (true, false) => "Performance patch active — click Play in Steam normally.".to_string(),
        (false, true) => "World Streaming active — click Play in Steam normally.".to_string(),
        (true, true) => "Both patches active — click Play in Steam normally.".to_string(),
    }
}

fn game_idx(g: Game) -> usize {
    match g {
        Game::Asa => 0,
        Game::Ase => 1,
    }
}

thread_local! {
    static STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[inline]
fn argb_to_colorref(argb: u32) -> COLORREF {
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    r | (g << 8) | (b << 16)
}

#[inline]
fn sc(px: i32, dpi: u32) -> i32 {
    ((px as i64 * dpi as i64) + 48) as i32 / 96
}

fn create_font(dpi: u32, pt: i32, semibold: bool) -> HFONT {
    let height = -((pt * dpi as i32 + 36) / 72);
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

unsafe fn stroke_round_rect(
    g: *mut GpGraphics,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: f32,
    stroke: u32,
    width: f32,
) {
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

unsafe fn draw_checkmark(g: *mut GpGraphics, x: i32, y: i32, size: i32, color: u32, stroke_w: f32) {
    let mut pen: *mut GpPen = std::ptr::null_mut();
    GdipCreatePen1(color, stroke_w, UnitPixel, &mut pen);
    let s = size as f32;
    let x1 = x as f32 + s * 0.24;
    let y1 = y as f32 + s * 0.52;
    let x2 = x as f32 + s * 0.43;
    let y2 = y as f32 + s * 0.71;
    let x3 = x as f32 + s * 0.77;
    let y3 = y as f32 + s * 0.31;
    GdipDrawLine(g, pen, x1, y1, x2, y2);
    GdipDrawLine(g, pen, x2, y2, x3, y3);
    GdipDeletePen(pen);
}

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
        fill_round_rect(g, rect.x, rect.y, rect.w, rect.h, radius, fill);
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

fn render_window_into_dib(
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
        let dib: HBITMAP =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            DeleteDC(mem_dc);
            return None;
        }
        let old_bmp = SelectObject(mem_dc, dib as HGDIOBJ);

        // Paint everything cleanly onto mem_dc
        paint_ui(mem_dc, width, height, dpi, state);

        // Blit to live window DC
        BitBlt(hdc_target, 0, 0, width, height, mem_dc, 0, 0, SRCCOPY);

        // Optionally copy RGBA pixels for PNG screenshot verification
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
    let pad = s(24);
    let content_w = w - pad * 2;
    let stroke_1 = sf(1.0).max(1.0);

    state.hit_rects.clear();

    let f_title = create_font(dpi, 16, true);
    let f_sub = create_font(dpi, 9, false);
    let f_h2 = create_font(dpi, 11, true);
    let f_body = create_font(dpi, 9, false);
    let f_btn = create_font(dpi, 9, true);
    let f_small = create_font(dpi, 8, false);

    unsafe {
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        GdipCreateFromHDC(hdc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);

        // Full white canvas
        fill_round_rect(g, -2, -2, w + 4, h + 4, 0.0, BG_WHITE);

        // --- Header ---
        draw_text_line(hdc, f_title, INK_PRIMARY, "ARK Patcher", pad, s(14), s(260), s(26), false);
        draw_text_line(
            hdc,
            f_sub,
            INK_SECONDARY,
            "Patch Steam installs and launch ARK normally",
            pad,
            s(40),
            s(360),
            s(18),
            false,
        );

        // Segmented game selector (ASA | ASE)
        let seg_w = s(148);
        let seg_h = s(34);
        let seg_x = w - pad - seg_w;
        let seg_y = s(18);
        fill_round_rect(g, seg_x, seg_y, seg_w, seg_h, sf(7.0), BG_SURFACE);
        stroke_round_rect(g, seg_x, seg_y, seg_w, seg_h, sf(7.0), BORDER_SUBTLE, stroke_1);

        let seg_pad = s(3);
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
                0x0000_0000
            };
            if fill != 0 {
                fill_round_rect(g, tab.x, tab.y, tab.w, tab.h, sf(5.0), fill);
            }
            let txt_col = if active { BG_WHITE } else { INK_SECONDARY };
            draw_text_line(hdc, f_btn, txt_col, label, tab.x, tab.y, tab.w, tab.h, true);
        }

        draw_hline(g, 0, w, s(70), BORDER_SUBTLE, stroke_1);

        // --- Game Install Folder & Launch Options ---
        let mut y = s(84);
        let browse_w = s(88);
        let browse_h = s(32);
        let browse_rect = HitRect {
            id: ControlId::BrowseFolder,
            x: w - pad - browse_w,
            y: y + s(4),
            w: browse_w,
            h: browse_h,
            enabled: true,
        };
        state.hit_rects.push(browse_rect);

        draw_text_line(
            hdc,
            f_h2,
            INK_PRIMARY,
            state.game.display_name(),
            pad,
            y,
            content_w - browse_w - s(12),
            s(20),
            false,
        );

        let path_text = match &state.status.game_dir {
            Some(p) if state.status.game_dir_valid => p.display().to_string(),
            Some(p) => format!("Invalid folder: {}", p.display()),
            None => "Game folder not detected — click Browse to locate it".to_string(),
        };
        let path_color = if state.status.game_dir_valid {
            INK_SECONDARY
        } else {
            INK_DANGER
        };
        draw_text_line(
            hdc,
            f_small,
            path_color,
            &path_text,
            pad,
            y + s(21),
            content_w - browse_w - s(12),
            s(18),
            false,
        );

        let browse_fill = if state.hovered == Some(ControlId::BrowseFolder) {
            BG_NEUTRAL_HOVER
        } else {
            BG_WHITE
        };
        draw_button(
            g,
            hdc,
            f_btn,
            browse_rect,
            "Browse...",
            browse_fill,
            Some(BORDER_STRONG),
            INK_PRIMARY,
            sf(6.0),
            dpi,
        );

        y += s(46);

        // Launch Options Strip (shows exact live Steam localconfig.vdf LaunchOptions)
        let launch_h = s(30);
        fill_round_rect(g, pad, y, content_w, launch_h, sf(6.0), BG_SURFACE);
        stroke_round_rect(g, pad, y, content_w, launch_h, sf(6.0), BORDER_SUBTLE, stroke_1);
        let launch_summary = if let Some(first_user) = state.status.steam_users.first() {
            if first_user.launch_options.trim().is_empty() {
                "Steam launch options: stock (none)".to_string()
            } else {
                format!("Steam launch options: {}", first_user.launch_options)
            }
        } else {
            "Steam launch options: Steam user config not found".to_string()
        };
        draw_text_line(
            hdc,
            f_small,
            INK_SECONDARY,
            &launch_summary,
            pad + s(10),
            y,
            content_w - s(20),
            launch_h,
            false,
        );

        y += launch_h + s(12);

        // Conditional Steam Running Warning Banner (shown ONLY when steam.exe is detected running)
        if state.status.steam_running {
            let warn_h = s(32);
            fill_round_rect(g, pad, y, content_w, warn_h, sf(6.0), BG_WARN);
            stroke_round_rect(g, pad, y, content_w, warn_h, sf(6.0), BORDER_WARN, stroke_1);
            draw_text_line(
                hdc,
                f_small,
                INK_WARN,
                "Steam is running — restart Steam after patching so launch options apply.",
                pad + s(10),
                y,
                content_w - s(20),
                warn_h,
                false,
            );
            y += warn_h + s(12);
        }

        // --- Two Independent Patch Modules ---
        let row_h = s(104);
        let btn_w = s(96);
        let btn_h = s(34);
        let modules_ui = [
            (
                PatchModule::Perf,
                ControlId::PerfAction,
                state.status.perf_installed,
                state.game.perf_summary(),
                format!(
                    "Files: {}, {}",
                    state.game.loader_dll_name(),
                    state.game.perf_payload_dll_name()
                ),
            ),
            (
                PatchModule::Stream,
                ControlId::StreamAction,
                state.status.stream_installed,
                state.game.stream_disk_summary(),
                match state.game.stream_sidecar_exe_name() {
                    Some(sidecar) => {
                        format!("Files: {}, {}, ark-stream.json", state.game.loader_dll_name(), sidecar)
                    }
                    None => format!("Files: {}, ark-stream.json", state.game.loader_dll_name()),
                },
            ),
        ];

        for (module, ctrl_id, installed, desc, files_line) in modules_ui {
            let row_fill = if installed { BG_ROW_ACTIVE } else { BG_WHITE };
            let row_border = if installed {
                BORDER_ORANGE_SOFT
            } else {
                BORDER_SUBTLE
            };
            fill_round_rect(g, pad, y, content_w, row_h, sf(8.0), row_fill);
            stroke_round_rect(g, pad, y, content_w, row_h, sf(8.0), row_border, stroke_1);

            // Clean status check indicator on the left (also directly clickable to toggle)
            let chk_sz = s(20);
            let chk_x = pad + s(16);
            let chk_y = y + s(18);
            state.hit_rects.push(HitRect {
                id: ctrl_id,
                x: chk_x - s(4),
                y: chk_y - s(4),
                w: chk_sz + s(8),
                h: chk_sz + s(8),
                enabled: state.status.game_dir_valid,
            });
            if installed {
                fill_round_rect(g, chk_x, chk_y, chk_sz, chk_sz, sf(5.0), ORANGE_PRIMARY);
                draw_checkmark(g, chk_x, chk_y, chk_sz, BG_WHITE, sf(2.0));
            } else {
                fill_round_rect(g, chk_x, chk_y, chk_sz, chk_sz, sf(5.0), BG_WHITE);
                stroke_round_rect(
                    g,
                    chk_x,
                    chk_y,
                    chk_sz,
                    chk_sz,
                    sf(5.0),
                    BORDER_STRONG,
                    sf(1.5),
                );
            }

            let text_x = chk_x + chk_sz + s(12);
            let text_w = content_w - (text_x - pad) - btn_w - s(24);

            draw_text_line(
                hdc,
                f_h2,
                INK_PRIMARY,
                module.title(),
                text_x,
                y + s(15),
                text_w,
                s(22),
                false,
            );
            draw_text_line(
                hdc,
                f_body,
                INK_SECONDARY,
                desc,
                text_x,
                y + s(40),
                text_w,
                s(20),
                false,
            );
            draw_text_line(
                hdc,
                f_small,
                INK_MUTED,
                &files_line,
                text_x,
                y + s(64),
                text_w,
                s(18),
                false,
            );

            // Right side: concise plain state text + direct Install/Remove button
            let act_x = pad + content_w - btn_w - s(16);
            let status_txt = if installed { "Installed" } else { "Not installed" };
            let status_col = if installed { INK_SUCCESS } else { INK_MUTED };
            draw_text_line(
                hdc,
                f_small,
                status_col,
                status_txt,
                act_x,
                y + s(16),
                btn_w,
                s(18),
                true,
            );

            let enabled = state.status.game_dir_valid;
            let btn_rect = HitRect {
                id: ctrl_id,
                x: act_x,
                y: y + s(42),
                w: btn_w,
                h: btn_h,
                enabled,
            };
            state.hit_rects.push(btn_rect);

            let is_hover = state.hovered == Some(ctrl_id);
            let is_press = state.pressed == Some(ctrl_id);
            if installed {
                let fill = if !enabled {
                    BG_DISABLED
                } else if is_press || is_hover {
                    BG_DANGER_HOVER
                } else {
                    BG_WHITE
                };
                draw_button(
                    g,
                    hdc,
                    f_btn,
                    btn_rect,
                    "Remove",
                    fill,
                    Some(if enabled { BORDER_DANGER } else { BORDER_SUBTLE }),
                    if enabled { INK_DANGER } else { INK_MUTED },
                    sf(6.0),
                    dpi,
                );
            } else {
                let fill = if !enabled {
                    BG_DISABLED
                } else if is_press {
                    ORANGE_PRESSED
                } else if is_hover {
                    ORANGE_HOVER
                } else {
                    ORANGE_PRIMARY
                };
                draw_button(
                    g,
                    hdc,
                    f_btn,
                    btn_rect,
                    "Install",
                    fill,
                    if enabled { None } else { Some(BORDER_SUBTLE) },
                    if enabled { BG_WHITE } else { INK_MUTED },
                    sf(6.0),
                    dpi,
                );
            }

            y += row_h + s(12);
        }

        // --- Footer Bar ---
        let footer_y = h - s(64);
        draw_hline(g, 0, w, footer_y, BORDER_SUBTLE, stroke_1);

        let remove_all_w = s(106);
        let install_both_w = s(108);
        let f_btn_h = s(34);
        let f_btn_y = footer_y + s(15);

        let both_installed = state.status.perf_installed && state.status.stream_installed;
        let any_installed = state.status.perf_installed || state.status.stream_installed;

        let remove_all_rect = HitRect {
            id: ControlId::RemoveAll,
            x: w - pad - remove_all_w,
            y: f_btn_y,
            w: remove_all_w,
            h: f_btn_h,
            enabled: state.status.game_dir_valid && any_installed,
        };
        let install_both_rect = HitRect {
            id: ControlId::InstallBoth,
            x: remove_all_rect.x - s(8) - install_both_w,
            y: f_btn_y,
            w: install_both_w,
            h: f_btn_h,
            enabled: state.status.game_dir_valid && !both_installed,
        };
        state.hit_rects.push(install_both_rect);
        state.hit_rects.push(remove_all_rect);

        let ib_fill = if !install_both_rect.enabled {
            BG_DISABLED
        } else if state.hovered == Some(ControlId::InstallBoth) {
            INK_HOVER
        } else {
            INK_PRIMARY
        };
        draw_button(
            g,
            hdc,
            f_btn,
            install_both_rect,
            "Install Both",
            ib_fill,
            if install_both_rect.enabled {
                None
            } else {
                Some(BORDER_SUBTLE)
            },
            if install_both_rect.enabled {
                BG_WHITE
            } else {
                INK_MUTED
            },
            sf(6.0),
            dpi,
        );

        let ra_fill = if !remove_all_rect.enabled {
            BG_DISABLED
        } else if state.hovered == Some(ControlId::RemoveAll) {
            BG_DANGER_HOVER
        } else {
            BG_WHITE
        };
        draw_button(
            g,
            hdc,
            f_btn,
            remove_all_rect,
            "Remove All",
            ra_fill,
            Some(if remove_all_rect.enabled {
                BORDER_DANGER
            } else {
                BORDER_SUBTLE
            }),
            if remove_all_rect.enabled {
                INK_DANGER
            } else {
                INK_MUTED
            },
            sf(6.0),
            dpi,
        );

        let msg_max_w = install_both_rect.x - pad - s(12);
        let msg_color = if state.message_is_error {
            INK_DANGER
        } else {
            INK_SECONDARY
        };
        draw_text_line(
            hdc,
            f_small,
            msg_color,
            &state.message,
            pad,
            footer_y + s(16),
            msg_max_w,
            s(32),
            false,
        );

        GdipDeleteGraphics(g);
        DeleteObject(f_title as HGDIOBJ);
        DeleteObject(f_sub as HGDIOBJ);
        DeleteObject(f_h2 as HGDIOBJ);
        DeleteObject(f_body as HGDIOBJ);
        DeleteObject(f_btn as HGDIOBJ);
        DeleteObject(f_small as HGDIOBJ);
    }
}

fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc
        .write_header()
        .map_err(|e| format!("png header {}: {e}", path.display()))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| format!("png write {}: {e}", path.display()))?;
    Ok(())
}

fn pick_folder_dialog(hwnd: HWND, title: &str) -> Option<PathBuf> {
    unsafe {
        let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let title_w = wide(title);
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.hwndOwner = hwnd;
        bi.lpszTitle = title_w.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let pidl = SHBrowseForFolderW(&mut bi);
        let result = if !pidl.is_null() {
            let mut buf = [0u16; 1024];
            let ok = SHGetPathFromIDListW(pidl, buf.as_mut_ptr());
            CoTaskMemFree(pidl as *const c_void);
            if ok != 0 {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
            } else {
                None
            }
        } else {
            None
        };
        CoUninitialize();
        result
    }
}

fn hit_test(state: &AppState, x: i32, y: i32) -> Option<ControlId> {
    state
        .hit_rects
        .iter()
        .find(|r| r.enabled && r.contains(x, y))
        .map(|r| r.id)
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    let x = (lp & 0xFFFF) as i16 as i32;
    let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            // Harmonize Windows 11 native title bar with Crisp White #ffffff
            let light_mode: i32 = 0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                20, // DWMWA_USE_IMMERSIVE_DARK_MODE
                &light_mode as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let white_cap: u32 = 0x00FF_FFFF;
            let _ = DwmSetWindowAttribute(
                hwnd,
                35, // DWMWA_CAPTION_COLOR
                &white_cap as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            0
        }
        WM_ERASEBKGND => 1,
        WM_SETCURSOR => {
            let over_btn = STATE.with(|cell| cell.borrow().as_ref().and_then(|s| s.hovered).is_some());
            if (lparam & 0xFFFF) == 1 {
                let cur = LoadCursorW(
                    std::ptr::null_mut(),
                    if over_btn { IDC_HAND } else { IDC_ARROW },
                );
                SetCursor(cur);
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_xy(lparam);
            let changed = STATE.with(|cell| {
                let mut b = cell.borrow_mut();
                let Some(st) = b.as_mut() else { return false };
                let hit = hit_test(st, x, y);
                if st.hovered != hit {
                    st.hovered = hit;
                    true
                } else {
                    false
                }
            });
            if changed {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_xy(lparam);
            STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.pressed = hit_test(st, x, y);
                }
            });
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            let clicked = STATE.with(|cell| {
                let mut b = cell.borrow_mut();
                let Some(st) = b.as_mut() else { return None };
                let up_hit = hit_test(st, x, y);
                let down = st.pressed.take();
                if down.is_some() && down == up_hit {
                    down
                } else {
                    None
                }
            });
            if let Some(id) = clicked {
                match id {
                    ControlId::TabAsa => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            s.switch_game(Game::Asa);
                        }
                    }),
                    ControlId::TabAse => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            s.switch_game(Game::Ase);
                        }
                    }),
                    ControlId::BrowseFolder => {
                        let title = STATE.with(|c| {
                            c.borrow()
                                .as_ref()
                                .map(|s| format!("Select {} install folder", s.game.display_name()))
                                .unwrap_or_else(|| "Select ARK install folder".into())
                        });
                        if let Some(chosen) = pick_folder_dialog(hwnd, &title) {
                            STATE.with(|c| {
                                if let Some(s) = c.borrow_mut().as_mut() {
                                    s.game_dir_overrides[game_idx(s.game)] = Some(chosen);
                                    s.refresh();
                                    if s.status.game_dir_valid {
                                        s.message_is_error = false;
                                        s.message = "Game folder updated.".to_string();
                                    } else if let Some(err) = s.status.game_dir_error.clone() {
                                        s.message_is_error = true;
                                        s.message = err;
                                    }
                                }
                            });
                        }
                    }
                    ControlId::PerfAction => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            s.toggle_module(PatchModule::Perf);
                        }
                    }),
                    ControlId::StreamAction => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            s.toggle_module(PatchModule::Stream);
                        }
                    }),
                    ControlId::InstallBoth => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            s.install_both();
                        }
                    }),
                    ControlId::RemoveAll => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            s.remove_all();
                        }
                    }),
                }
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            let dpi = {
                let d = GetDpiForWindow(hwnd);
                if d == 0 { 96 } else { d }
            };

            let mut finish_screenshot = false;
            STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if let Some(rgba) = render_window_into_dib(hdc, w, h, dpi, st) {
                        if let Some(path) = st.screenshot_path.clone() {
                            let _ = save_rgba_png(&path, w as u32, h as u32, &rgba);
                            st.screenshot_saved = true;
                            finish_screenshot = true;
                        }
                    }
                }
            });

            EndPaint(hwnd, &ps);
            if finish_screenshot {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Launch the native Win32 GUI window.
pub fn run_gui(args: GuiLaunchArgs) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let mut gdiplus_token: usize = 0;
        let startup = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        if GdiplusStartup(&mut gdiplus_token, &startup, std::ptr::null_mut()) != 0 {
            return Err("Failed to initialize GDI+".into());
        }

        let is_screenshot = args.screenshot_path.is_some();
        let initial_steam_warn = args
            .steam_running_override
            .unwrap_or_else(crate::steam::is_steam_running);
        let logical_h = if initial_steam_warn {
            BASE_H + 44
        } else {
            BASE_H
        };

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(AppState::new(args));
        });

        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = wide("ArkPatcherMainWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0x0003, // CS_HREDRAW | CS_VREDRAW
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        if RegisterClassExW(&wc) == 0 {
            GdiplusShutdown(gdiplus_token);
            return Err("RegisterClassExW failed".into());
        }

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: BASE_W,
            bottom: logical_h,
        };
        AdjustWindowRectExForDpi(&mut rect, style, 0, 0, 96);

        let title = wide("ARK Patcher");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            GdiplusShutdown(gdiplus_token);
            return Err("CreateWindowExW failed".into());
        }

        // Resize cleanly to actual monitor DPI once HWND exists
        let actual_dpi = {
            let d = GetDpiForWindow(hwnd);
            if d == 0 { 96 } else { d }
        };
        if actual_dpi != 96 {
            let mut dpi_rect = RECT {
                left: 0,
                top: 0,
                right: sc(BASE_W, actual_dpi),
                bottom: sc(logical_h, actual_dpi),
            };
            AdjustWindowRectExForDpi(&mut dpi_rect, style, 0, 0, actual_dpi);
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                dpi_rect.right - dpi_rect.left,
                dpi_rect.bottom - dpi_rect.top,
                0x0002 | 0x0004, // SWP_NOMOVE | SWP_NOZORDER
            );
        }

        ShowWindow(hwnd, if is_screenshot { SW_SHOWNOACTIVATE } else { SW_SHOW });
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        GdiplusShutdown(gdiplus_token);
        let _ = POINT { x: 0, y: 0 };
        Ok(())
    }
}

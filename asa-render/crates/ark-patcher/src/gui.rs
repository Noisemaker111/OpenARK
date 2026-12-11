// gui.rs — Compact T7-Patch-scale native Win32 + GDI/GDI+ DPI-aware UI for `ark-patcher` (Crisp White #ffffff + Signal Orange #d9480f, zero WebView/Electron/GPU overhead).

#![cfg(windows)]

use crate::bootstrap::format_compact_size;
use crate::cli::GuiLaunchArgs;
use crate::game::{Game, PatchModule};
use crate::patcher::{GameStatus, PatcherConfig, inspect_status, install_modules, uninstall_modules};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DT_CALCRECT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ,
    InvalidateRect, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    UpdateWindow,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDrawLine, GdipDrawPath, GdipFillEllipse, GdipFillPath, GdipFillRectangle,
    GdipSetPenEndCap, GdipSetPenLineJoin, GdipSetPenStartCap, GdipSetPixelOffsetMode,
    GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBrush,
    GpGraphics, GpPath, GpPen, LineCapRound, LineJoinRound, PixelOffsetModeHighQuality,
    SmoothingModeHighQuality, UnitPixel,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
    SHGetPathFromIDListW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, IDC_ARROW, IDC_HAND, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOW,
    SW_SHOWNOACTIVATE, SetCursor, SetWindowPos, ShowWindow, TranslateMessage, WM_CREATE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_SETCURSOR, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_SYSMENU,
};

const WM_MOUSELEAVE: u32 = 0x02A3;

// Compact pocket-sized logical dimensions (at 96 DPI)
pub const BASE_W: i32 = 432;
pub const BASE_H: i32 = 312;

// Vertical section heights (logical px at 96 DPI)
const HEADER_H: i32 = 72;
const ROW_H: i32 = 96;
const FOOTER_H: i32 = BASE_H - HEADER_H - ROW_H * 2; // 48 px

// Color palette — Crisp White + Signal Orange (aligned with ui-review)
const BG_WHITE: u32 = 0xFFFF_FFFF;
const BG_SURFACE: u32 = 0xFFF2_F4F7;
const BG_FOOTER: u32 = 0xFFF9_FAFB;
const BG_ROW_ACTIVE: u32 = 0xFFF4_FBF6;
const BG_WARN: u32 = 0xFFFF_FBEB;
const BG_ERROR: u32 = 0xFFFE_F2F2;
const BG_DISABLED: u32 = 0xFFF2_F4F7;

const DIVIDER: u32 = 0xFFE4_E7EC;
const BORDER_BTN: u32 = 0xFFD0_D5DD;
const BORDER_DANGER_HOVER: u32 = 0xFFF0_B4B0;
const BORDER_DANGER_PRESSED: u32 = 0xFFE6_9690;

const ORANGE_PRIMARY: u32 = 0xFFD9_480F;
const ORANGE_HOVER: u32 = 0xFFC2_3E0C;
const ORANGE_PRESSED: u32 = 0xFFA6_340A;

const GREEN_CHECK: u32 = 0xFF16_A34A;

const INK_PRIMARY: u32 = 0xFF10_1828;
const INK_BODY: u32 = 0xFF47_5467;
const INK_BTN_OUTLINE: u32 = 0xFF34_4054;
const INK_MUTED: u32 = 0xFF66_7085;
const INK_FAINT: u32 = 0xFF98_A2B3;
const INK_WARN: u32 = 0xFFB4_5309;
const INK_DANGER: u32 = 0xFFB4_2318;
const INK_DANGER_PRESSED: u32 = 0xFF91_2018;

const BG_NEUTRAL_HOVER: u32 = 0xFFE4_E7EC;
const BG_DANGER_HOVER: u32 = 0xFFFE_F2F2;
const BG_DANGER_PRESSED: u32 = 0xFFFE_E4E2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    TabAsa,
    TabAse,
    BrowseFolder,
    BrowseStreamFolder,
    PerfAction,
    StreamAction,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FooterKind {
    Stock,
    Installed,
    SteamRestart,
    Error,
}

struct AppState {
    game: Game,
    steam_root_override: Option<PathBuf>,
    game_dir_overrides: [Option<PathBuf>; 2],
    stream_dir_overrides: [Option<PathBuf>; 2],
    payload_dir_override: Option<PathBuf>,
    stream_origin_url: Option<String>,
    steam_running_override: Option<bool>,
    real_shader_cutover: bool,
    status: GameStatus,
    needs_steam_restart: [bool; 2],
    busy_message: Option<String>,
    error_message: Option<String>,
    hovered: Option<ControlId>,
    pressed: Option<ControlId>,
    tracking_mouse_leave: bool,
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
        let mut stream_overrides = [None, None];
        if let Some(dir) = args.stream_dir {
            stream_overrides[game_idx(args.initial_game)] = Some(dir);
        }
        let mut state = Self {
            game: args.initial_game,
            steam_root_override: args.steam_root,
            game_dir_overrides: overrides,
            stream_dir_overrides: stream_overrides,
            payload_dir_override: args.payload_dir,
            stream_origin_url: args.stream_origin_url,
            steam_running_override: args.steam_running_override,
            real_shader_cutover: args.real_shader_cutover || args.cutover,
            status: inspect_status(&PatcherConfig::default(), args.initial_game),
            needs_steam_restart: [false, false],
            busy_message: None,
            error_message: None,
            hovered: None,
            pressed: None,
            tracking_mouse_leave: false,
            hit_rects: Vec::new(),
            screenshot_path: args.screenshot_path,
            screenshot_saved: false,
        };
        state.refresh();
        state
    }

    fn current_config(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: self.steam_root_override.clone(),
            game_dir_override: self.game_dir_overrides[game_idx(self.game)].clone(),
            stream_dir_override: self.stream_dir_overrides[game_idx(self.game)].clone(),
            payload_dir_override: self.payload_dir_override.clone(),
            stream_origin_url: self.stream_origin_url.clone(),
            cache_mb: None,
            ram_mb: None,
            steam_running_override: self.steam_running_override,
            real_shader_cutover: self.real_shader_cutover,
            cutover: self.real_shader_cutover,
        }
    }

    fn refresh(&mut self) {
        let cfg = self.current_config();
        self.status = inspect_status(&cfg, self.game);
    }

    fn switch_game(&mut self, game: Game) {
        if self.game != game {
            self.game = game;
            self.error_message = None;
            self.refresh();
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
        let idx = game_idx(self.game);
        match res {
            Ok(rep) => {
                self.error_message = None;
                self.needs_steam_restart[idx] = rep.steam_running_warning;
                self.refresh();
            }
            Err(e) => {
                self.error_message = Some(humanize_error(&e));
                self.refresh();
            }
        }
    }

    fn remove_all(&mut self) {
        let cfg = self.current_config();
        let idx = game_idx(self.game);
        match uninstall_modules(&cfg, self.game, &[PatchModule::Perf, PatchModule::Stream]) {
            Ok(rep) => {
                self.error_message = None;
                self.needs_steam_restart[idx] = rep.steam_running_warning;
                self.refresh();
            }
            Err(e) => {
                self.error_message = Some(humanize_error(&e));
                self.refresh();
            }
        }
    }

    fn footer_state(&self) -> (FooterKind, String) {
        if let Some(busy) = &self.busy_message {
            return (FooterKind::Stock, busy.clone());
        }
        if let Some(err) = &self.error_message {
            return (FooterKind::Error, err.clone());
        }
        if !self.status.game_dir_valid && !self.status.stream_dir_valid {
            return (
                FooterKind::Error,
                "Locate your ARK folder above to install patches.".to_string(),
            );
        }
        let idx = game_idx(self.game);
        if self.needs_steam_restart[idx] {
            return (
                FooterKind::SteamRestart,
                "Restart Steam once, then launch ARK normally.".to_string(),
            );
        }
        if self.status.stream_installed {
            if let Some(r) = &self.status.stream_readiness {
                if r.runnable_ready {
                    return (
                        FooterKind::Installed,
                        format!(
                            "Ready ({}) — full Steam copy untouched.",
                            format_compact_size(r.total_bytes)
                        ),
                    );
                }
                return (
                    FooterKind::Stock,
                    "Runtime staged — locate Steam copy to hydrate game files. Steam untouched."
                        .to_string(),
                );
            }
            (
                FooterKind::Installed,
                "Stream install ready — full Steam copy untouched.".to_string(),
            )
        } else if self.status.perf_installed {
            (
                FooterKind::Installed,
                "Launch ARK normally from Steam.".to_string(),
            )
        } else if !self.status.game_dir_valid && self.status.stream_dir_valid {
            (
                FooterKind::Stock,
                "Tiny Install is ready — or locate Steam folder for Performance fixes.".to_string(),
            )
        } else {
            (
                FooterKind::Stock,
                "Pick a patch to install — safe to remove anytime.".to_string(),
            )
        }
    }

    fn steam_folder_label(&self) -> (String, &'static str, bool) {
        if self.status.game_dir_valid {
            let folder_name = self
                .status
                .game_dir
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.game.default_install_folder_name().to_string());
            (format!("Steam: {folder_name}"), "Change", true)
        } else {
            ("Steam folder not found".to_string(), "Locate", false)
        }
    }

    fn stream_folder_label(&self) -> (String, &'static str, bool) {
        if self.status.stream_dir_valid {
            let folder_name = self
                .status
                .stream_dir
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.game.default_stream_folder_name().to_string());
            if self.status.stream_installed {
                if let Some(r) = &self.status.stream_readiness {
                    if r.runnable_ready {
                        return (
                            format!("Ready ({}) \u{00B7} {folder_name}", format_compact_size(r.total_bytes)),
                            "Change",
                            true,
                        );
                    }
                    return (format!("Staged \u{00B7} {folder_name}"), "Change", true);
                }
            }
            (format!("Folder: {folder_name}"), "Change", true)
        } else {
            ("Pick a separate stream folder".to_string(), "Choose", false)
        }
    }
}

fn humanize_error(raw: &str) -> String {
    if raw.contains("separate folder") || raw.contains("already contains a full") || raw.contains("already contains full ARK") {
        "Pick a separate folder — Tiny Install never modifies your Steam copy.".to_string()
    } else if raw.contains("already belongs to") {
        "That folder already holds the other ARK game's stream install.".to_string()
    } else if raw.contains("Missing required") || raw.contains("payload") {
        "Patch files missing — re-extract the full ARK Patcher folder.".to_string()
    } else if raw.contains("checksum mismatch") {
        "Patch file check failed — re-download ARK Patcher.".to_string()
    } else if raw.contains("does not exist") || raw.contains("Could not find") {
        "Selected folder doesn't contain this ARK game.".to_string()
    } else {
        raw.lines().next().unwrap_or("Something went wrong.").to_string()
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

unsafe fn draw_text_wrapped(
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
        draw_text_line(hdc, f_meta, folder_col, &folder_label, pad, sub_y, folder_w, sub_h, false);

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

        for (i, (ctrl_id, installed, enabled, title, desc, show_stream_folder)) in
            rows.into_iter().enumerate()
        {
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
            draw_text_wrapped(
                hdc,
                f_body,
                INK_BODY,
                desc,
                pad,
                desc_y,
                text_max_w,
                s(34),
            );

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
                draw_hline(g, sf_act_x, sf_act_x + sf_act_w, sf_y + sf_h - s(1), sf_ul_col, stroke_1);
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
                draw_button(
                    g,
                    hdc,
                    f_btn,
                    btn_rect,
                    "Install",
                    fill,
                    border,
                    text_col,
                    sf(6.0),
                    dpi,
                );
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
        let show_remove_all =
            both_installed && state.status.game_dir_valid && state.status.stream_dir_valid;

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
        draw_text_wrapped_vcenter(
            hdc,
            msg_font,
            msg_col,
            &footer_msg,
            pad,
            footer_y,
            msg_w,
            footer_h,
        );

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
            let dark_text: u32 = 0x0028_1810; // COLORREF BGR for #101828
            let _ = DwmSetWindowAttribute(
                hwnd,
                36, // DWMWA_TEXT_COLOR
                &dark_text as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            0
        }
        WM_ERASEBKGND => 1,
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            let suggested = lparam as *const RECT;
            if !suggested.is_null() && new_dpi > 0 {
                let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
                let mut r = RECT {
                    left: 0,
                    top: 0,
                    right: sc(BASE_W, new_dpi),
                    bottom: sc(BASE_H, new_dpi),
                };
                AdjustWindowRectExForDpi(&mut r, style, 0, 0, new_dpi);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    (*suggested).left,
                    (*suggested).top,
                    r.right - r.left,
                    r.bottom - r.top,
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                );
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_SETCURSOR => {
            let over_btn =
                STATE.with(|cell| cell.borrow().as_ref().and_then(|s| s.hovered).is_some());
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
            let mut need_track = false;
            let changed = STATE.with(|cell| {
                let mut b = cell.borrow_mut();
                let Some(st) = b.as_mut() else { return false };
                if !st.tracking_mouse_leave {
                    st.tracking_mouse_leave = true;
                    need_track = true;
                }
                let hit = hit_test(st, x, y);
                if st.hovered != hit {
                    st.hovered = hit;
                    true
                } else {
                    false
                }
            });
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut tme);
            }
            if changed {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            let changed = STATE.with(|cell| {
                let mut b = cell.borrow_mut();
                let Some(st) = b.as_mut() else { return false };
                st.tracking_mouse_leave = false;
                let had = st.hovered.take().is_some() || st.pressed.take().is_some();
                had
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
                                        s.error_message = None;
                                    } else if let Some(err) = s.status.game_dir_error.clone() {
                                        s.error_message = Some(humanize_error(&err));
                                    }
                                }
                            });
                        }
                    }
                    ControlId::BrowseStreamFolder => {
                        let title = STATE.with(|c| {
                            c.borrow()
                                .as_ref()
                                .map(|s| {
                                    format!(
                                        "Pick separate folder for {} (Stream)",
                                        s.game.display_name()
                                    )
                                })
                                .unwrap_or_else(|| "Pick separate folder for ARK (Stream)".into())
                        });
                        if let Some(chosen) = pick_folder_dialog(hwnd, &title) {
                            STATE.with(|c| {
                                if let Some(s) = c.borrow_mut().as_mut() {
                                    s.stream_dir_overrides[game_idx(s.game)] = Some(chosen);
                                    s.refresh();
                                    if s.status.stream_dir_valid {
                                        s.error_message = None;
                                    } else if let Some(err) = s.status.stream_dir_error.clone() {
                                        s.error_message = Some(humanize_error(&err));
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
                    ControlId::StreamAction => {
                        let installing = STATE.with(|c| {
                            if let Some(s) = c.borrow_mut().as_mut() {
                                if !s.status.stream_installed {
                                    s.busy_message = Some(
                                        "Copying core files — full Steam copy untouched..."
                                            .to_string(),
                                    );
                                    return true;
                                }
                            }
                            false
                        });
                        if installing {
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                            UpdateWindow(hwnd);
                        }
                        STATE.with(|c| {
                            if let Some(s) = c.borrow_mut().as_mut() {
                                s.toggle_module(PatchModule::Stream);
                                s.busy_message = None;
                            }
                        });
                    }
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

/// Launch the compact native Win32 GUI window.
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
            bottom: BASE_H,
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
                bottom: sc(BASE_H, actual_dpi),
            };
            AdjustWindowRectExForDpi(&mut dpi_rect, style, 0, 0, actual_dpi);
            SetWindowPos(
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_dimensions_and_copy_have_zero_dev_jargon() {
        assert!((420..=440).contains(&BASE_W), "width {BASE_W} outside compact 420-440px range");
        assert!((310..=350).contains(&BASE_H), "height {BASE_H} outside compact 310-350px range");
        assert_eq!(HEADER_H + ROW_H * 2 + FOOTER_H, BASE_H);

        let forbidden = [
            "VERSION.dll",
            "d3d11.dll",
            "asa_client_prof.dll",
            "ark_payload.dll",
            "ark-stream.json",
            "-NoBattlEye",
            "-NOSPLASH",
            "-arkstream",
            "-d3d12",
            "Install Both",
        ];

        for g in Game::ALL {
            for m in PatchModule::ALL {
                let title = g.module_title(m);
                let desc = match m {
                    PatchModule::Perf => g.perf_summary(),
                    PatchModule::Stream => g.stream_disk_summary(),
                };
                for bad in forbidden {
                    assert!(!title.contains(bad), "title leaked jargon '{bad}': {title}");
                    assert!(!desc.contains(bad), "desc leaked jargon '{bad}': {desc}");
                }
            }
        }
        let stream_footer =
            "Stream install ready in separate folder — safe to uninstall full copy after joining.";
        for bad in forbidden {
            assert!(!stream_footer.contains(bad), "footer leaked jargon '{bad}'");
        }
    }

    #[test]
    fn dpi_scaling_preserves_compact_proportions() {
        for dpi in [96u32, 120, 144] {
            let w = sc(BASE_W, dpi);
            let h = sc(BASE_H, dpi);
            let header = sc(HEADER_H, dpi);
            let row = sc(ROW_H, dpi);
            let footer = h - header - row * 2;
            assert!(w > 0 && h > 0);
            assert!(footer >= sc(44, dpi), "footer cramped at {dpi} DPI: {footer}");
        }
    }
}

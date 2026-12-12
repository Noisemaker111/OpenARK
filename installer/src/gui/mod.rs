// gui.rs — Compact T7-Patch-scale native Win32 + GDI/GDI+ DPI-aware UI for `ark-patcher` (Crisp White #ffffff + Signal Orange #d9480f, zero WebView/Electron/GPU overhead).

#![cfg(windows)]

use crate::bootstrap::format_compact_size;
use crate::cli::GuiLaunchArgs;
use crate::game::{Game, PatchModule};
use crate::patcher::{inspect_status, install_modules, uninstall_modules, GameStatus, PatcherConfig};
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    InvalidateRect, SelectObject, SetBkMode, SetTextColor, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, DIB_RGB_COLORS, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill,
    GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawLine, GdipDrawPath, GdipFillEllipse,
    GdipFillPath, GdipFillRectangle, GdipSetPenEndCap, GdipSetPenLineJoin, GdipSetPenStartCap, GdipSetPixelOffsetMode,
    GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, GpPen,
    LineCapRound, LineJoinRound, PixelOffsetModeHighQuality, SmoothingModeHighQuality, UnitPixel,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, LoadCursorW,
    PostQuitMessage, RegisterClassExW, SetCursor, SetWindowPos, ShowWindow, TranslateMessage, CW_USEDEFAULT, IDC_ARROW,
    IDC_HAND, MSG, SW_SHOW, SW_SHOWNOACTIVATE, WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_SYSMENU,
};

mod events;
mod paint;

pub use events::run_gui;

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
                    "Runtime staged — locate Steam copy to hydrate game files. Steam untouched.".to_string(),
                );
            }
            (
                FooterKind::Installed,
                "Stream install ready — full Steam copy untouched.".to_string(),
            )
        } else if self.status.perf_installed {
            (FooterKind::Installed, "Launch ARK normally from Steam.".to_string())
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
    if raw.contains("separate folder")
        || raw.contains("already contains a full")
        || raw.contains("already contains full ARK")
    {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_dimensions_and_copy_have_zero_dev_jargon() {
        assert!(
            (420..=440).contains(&BASE_W),
            "width {BASE_W} outside compact 420-440px range"
        );
        assert!(
            (310..=350).contains(&BASE_H),
            "height {BASE_H} outside compact 310-350px range"
        );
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
        let stream_footer = "Stream install ready in separate folder — safe to uninstall full copy after joining.";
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

// Native OpenARK launcher. The server picker replaces only the recent rows.

#![cfg(windows)]

use crate::cli::GuiLaunchArgs;
use crate::game::{
    format_stream_cache_mb, next_larger_stream_cache_mb, next_stream_cache_mb,
    stream_cache_is_max, Game, PatchModule, DEFAULT_STREAM_CACHE_MB,
};
use crate::launcher::{self, Preferences, Server};
use crate::patcher::{
    grow_stream_cache_in_place, inspect_status, install_modules, uninstall_modules, GameStatus,
    PatcherConfig,
};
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
    CLEARTYPE_QUALITY, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill,
    GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawPath, GdipFillPath, GdipFillRectangle,
    GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBrush,
    GpGraphics, GpPath, GpPen, PixelOffsetModeHighQuality, SmoothingModeHighQuality, UnitPixel,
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

mod library;
use library::Library;
mod depot;
mod events;
mod paint;

pub use events::run_gui;

const WM_MOUSELEAVE: u32 = 0x02A3;

pub const BASE_W: i32 = 560;
pub const BASE_H: i32 = 630;
const BANNER: i32 = 144;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    Tab(u8),
    Discover(usize),
    Option(usize),
    Auto,
    Refresh,
    Page(bool),
    Workshop(u64),
    Cache,
    Source,
    Test,
    Tiny,
    Open,
    Upgrade,
    Play,

    Recent(usize),
    Join,
    Cancel,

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

struct AppState {
    prefs: Preferences,
    recent: Vec<Server>,
    lib: Library,
    prompt: Option<Server>,
    password: String,
    notice: Option<String>,
    artwork: Option<PathBuf>,
    game: Game,
    steam_root_override: Option<PathBuf>,
    game_dir_override: Option<PathBuf>,
    stream_dir_override: Option<PathBuf>,
    payload_dir_override: Option<PathBuf>,
    stream_origin_url: Option<String>,
    steam_running_override: Option<bool>,
    status: GameStatus,
    needs_steam_restart: bool,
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
        let mut state = Self {
            prefs: Default::default(),
            recent: Vec::new(),
            lib: Library::default(),
            prompt: None,
            password: String::new(),
            notice: None,
            artwork: None,
            game: args.initial_game,
            steam_root_override: args.steam_root,
            game_dir_override: args.game_dir,
            stream_dir_override: args.stream_dir.or_else(play::saved_tiny_folder),
            payload_dir_override: args.payload_dir,
            stream_origin_url: args.stream_origin_url,
            steam_running_override: args.steam_running_override,
            status: inspect_status(&PatcherConfig::default(), args.initial_game),
            needs_steam_restart: false,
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
        state.prefs = state.read_preferences();
        state.lib.options = ark_contracts::client_options::Options::load();
        state.restore_stream();
        if state.screenshot_path.is_none() {
            state.live_stats();
        }
        if state.prefs.auto_update && state.screenshot_path.is_none() {
            state.update_check();
        }
        state
    }

    fn current_config(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: self.steam_root_override.clone(),
            game_dir_override: self.game_dir_override.clone(),
            stream_dir_override: self.stream_dir_override.clone(),
            payload_dir_override: self.payload_dir_override.clone(),
            stream_origin_url: self.stream_origin_url.clone(),
            cache_mb: Some(self.lib.cache),
            ram_mb: None,
            steam_running_override: self.steam_running_override,
        }
    }

    fn refresh(&mut self) {
        self.lib.header.clear();
        let cfg = self.current_config();
        self.status = inspect_status(&cfg, self.game);
        self.recent = launcher::recent(self.status.game_dir.as_deref(), self.status.steam_root.as_deref());
        self.lib.receipt = self
            .status
            .stream_dir
            .as_deref()
            .and_then(|p| crate::manifest::StreamInstallReceipt::load(self.game, p).ok().flatten());
        self.artwork = self.status.steam_root.as_deref().and_then(artwork_path);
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
                self.error_message = None;
                self.needs_steam_restart = rep.steam_running_warning;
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
        match uninstall_modules(&cfg, self.game, &[PatchModule::Perf, PatchModule::Stream]) {
            Ok(rep) => {
                self.error_message = None;
                self.needs_steam_restart = rep.steam_running_warning;
                self.refresh();
            }
            Err(e) => {
                self.error_message = Some(humanize_error(&e));
                self.refresh();
            }
        }
    }
}

mod play;
use play::artwork_path;

fn humanize_error(raw: &str) -> String {
    if raw.contains("separate folder")
        || raw.contains("already contains a full")
        || raw.contains("already contains full ARK")
    {
        "Pick a separate folder — Tiny Install never modifies your Steam copy.".to_string()
    } else if raw.contains("already belongs to") {
        "That folder already holds a different ARK stream install.".to_string()
    } else if raw.contains("Missing required") || raw.contains("payload") {
        "Patch files missing — re-extract the full OpenARK folder.".to_string()
    } else if raw.contains("checksum mismatch") {
        "Patch file check failed — re-download OpenARK.".to_string()
    } else if raw.contains("does not exist") || raw.contains("Could not find") {
        "Selected folder doesn't contain this ARK game.".to_string()
    } else {
        raw.lines().next().unwrap_or("Something went wrong.").to_string()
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
        assert!(BASE_W <= 600 && BASE_H <= 640);
        let forbidden = [
            "d3d11.dll",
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
        let stream_footer = "Public streaming is unavailable.";
        for bad in forbidden {
            assert!(!stream_footer.contains(bad), "footer leaked jargon '{bad}'");
        }
    }

    #[test]
    fn dpi_scaling_preserves_compact_proportions() {
        for dpi in [96u32, 120, 144] {
            let w = sc(BASE_W, dpi);
            let h = sc(BASE_H, dpi);
            assert!(w > 0 && h > sc(BANNER + 360, dpi));
        }
    }
}

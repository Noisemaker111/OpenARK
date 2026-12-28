// Native OpenARK launcher. The server picker replaces only the recent rows.

#![cfg(windows)]

use crate::cli::GuiLaunchArgs;
use crate::game::{Game, PatchModule};
use crate::launcher::{self, Preferences, Server};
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
    IDC_HAND, IDC_IBEAM, MSG, SW_SHOW, SW_SHOWNOACTIVATE, WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW, WS_CAPTION, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
};

mod library;
use library::Library;
mod events;
mod paint;
pub(crate) mod ui;
pub use ui::{BadgeTone, ButtonStyle, Rect, UiCtx, UiFonts, UiTheme};

/// Data-driven main tabs (Stage 137 adds panels without touching paint).
#[derive(Clone, Copy, Debug)]
pub struct TabSpec {
    pub id: u8,
    pub label: &'static str,
}
pub const TABS: &[TabSpec] = &[
    TabSpec { id: 0, label: "Home" },
    TabSpec { id: 1, label: "Servers" },
    TabSpec { id: 2, label: "Mods" },
];

/// Destructive action awaiting the in-app bottom-left Confirm card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfirmAction {
    UninstallPerf,
    UninstallTiny,
}

impl ConfirmAction {
    pub(super) fn title(self) -> &'static str {
        match self {
            ConfirmAction::UninstallTiny => "Remove Tiny Install?",
            ConfirmAction::UninstallPerf => "Remove OpenARK patch?",
        }
    }
}

/// PC game-file sync classification for the Home "Your PC & Sync Status" card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncState {
    Synced,
    Behind,
    NeedsRepair,
    NotInstalled,
}

pub(super) fn classify_sync(installed_any: bool, installed: Option<u64>, bundled: Option<u64>, needs_repair: bool) -> SyncState {
    if needs_repair {
        SyncState::NeedsRepair
    } else if !installed_any || installed.is_none() {
        SyncState::NotInstalled
    } else if let (Some(i), Some(b)) = (installed, bundled) {
        if i < b {
            SyncState::Behind
        } else {
            SyncState::Synced
        }
    } else {
        SyncState::Synced
    }
}
pub(crate) mod passwords;
mod scroll;
mod tiny_walkthrough;

pub use events::run_gui;
pub use paint::status_footer_line;

const WM_MOUSELEAVE: u32 = 0x02A3;

pub const BASE_W: i32 = 560;
pub const BASE_H: i32 = 630;
const BANNER: i32 = 108;

/// One long scrolling list (no paging): rows are ROW_H logical px tall and
/// the viewport between the header bar and the footer is VIEW_H px tall.
/// `scroll_px` on Library is a pixel offset into that list; painting is
/// virtualized to the visible rows (plus one above/below).
pub(super) const ROW_H: i32 = 62;
pub(super) const LIST_TOP: i32 = 234;
pub(super) const LIST_BOTTOM: i32 = 544;
pub(super) const VIEW_H: i32 = LIST_BOTTOM - LIST_TOP;
pub(super) const SCROLLBAR_X: i32 = 546;
pub(super) const SCROLLBAR_W: i32 = 8;
/// Resizable window style used at creation and on DPI change.
pub(super) const WINDOW_STYLE: u32 =
    WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_THICKFRAME | WS_MAXIMIZEBOX;
/// Logical px below the list where the footer starts (630 - 544 = 86).
pub(super) const FOOTER_RESERVE: i32 = 86;
/// Logical list bottom for a window `view_h` tall.
pub(super) fn list_bottom(view_h: i32) -> i32 {
    (view_h - FOOTER_RESERVE).max(LIST_TOP + ROW_H)
}
/// Logical list viewport height for a window `view_h` tall.
pub(super) fn list_view_height(view_h: i32) -> i32 {
    (list_bottom(view_h) - LIST_TOP).max(ROW_H)
}
/// Scrollbar track x (logical) for a window `view_w` wide.
pub(super) fn scrollbar_x(view_w: i32) -> i32 {
    (view_w - 14).max(SCROLLBAR_X - 200)
}
/// WM_CLOSE is ALWAYS honoured (Alt+F4 / X / Taskbar Close), even while
/// busy or installing: cancel flags are tripped instead of trapping the user.
pub(super) fn should_honor_close(_busy: bool, _installing: bool) -> bool {
    true
}
/// Posted by job threads as soon as they finish, so results paint at once
/// instead of waiting for the next 250 ms WM_TIMER poll (kept as a backstop).
pub(super) const WM_JOB_DONE: u32 = 0x0400 + 42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Stage 137 ids (ServerFilter/ModFilter/ModSort) unused in 136.
pub enum ControlId {
    Tab(u8),
    Option(usize),
    Refresh,
    Scrollbar,
    Workshop(u64),
    Details(usize),
    Back,
    Tiny,
    TinyAction,
    Search,
    Submit,
    Filter,
    Sort,
    Play,

    Recent(usize),
    SelectServer(usize),
    Join,
    Cancel,
    PasswordInput,
    TogglePassword,
    RememberPassword,
    ForgetPassword,

    BrowseFolder,
    PerfAction,
    StreamAction,
    AppUpdate,
    UpdateInstall,
    UpdateDismiss,
    ConfirmOk,
    ConfirmCancel,
    SyncGameFiles,
    ServerFilter(u8),
    ModFilter(u8),
    ModSort,
    /// Home: "Send diagnostics" switch (`crate::diagnostics`, default off).
    Diagnostics,

    /// Tiny walkthrough: the current step's main button, "Keep both", Cancel/Close.
    TinyWalkGo,
    TinyWalkAlt,
    TinyWalkCancel,
}

#[derive(Debug, Clone, Copy)]
pub struct HitRect {
    pub id: ControlId,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub enabled: bool,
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
    password_focused: bool,
    password_visible: bool,
    password_selected: bool,
    /// Prompt: save the password once a join with it starts (on by default).
    password_remember: bool,
    /// Prompt: the prompted server already has a saved password (shows Forget).
    password_saved: bool,
    /// Sealed password store (`passwords::store_path`); `None` disables remembering.
    password_store: Option<PathBuf>,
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
    available_update: Option<crate::releases::ReleaseCandidate>,
    prompted_update_tag: Option<String>,
    /// Tag the player dismissed on the bottom-left update card ("Later"/×).
    /// A newer tag reopens the card automatically.
    pub(super) dismissed_update_tag: Option<String>,
    /// Destructive action awaiting the in-app Confirm card (replaces OS message dialog).
    pub(super) pending_confirm: Option<ConfirmAction>,
    /// Tag just installed; the relaunched copy is told via `OPENARK_UPDATED_TO`.
    pending_relaunch: Option<String>,
    /// A tag whose install did not change the running version; never auto-installed again this session.
    blocked_update_tag: Option<String>,
    relaunch_exe: Option<PathBuf>,
    last_update_check: std::time::Instant,
    /// Tiny Install walkthrough in progress (replaces the page while open).
    tiny_walk: Option<tiny_walkthrough::Walkthrough>,
    /// Live launch/join observer (`openark-join-state.json` + legacy fallback).
    join_observer: Option<crate::join_observer::JoinObserver>,
    /// Exit code of the launched game, filled by its waiter thread.
    game_exit: Option<std::sync::Arc<std::sync::Mutex<Option<i64>>>>,
    /// Latest observer snapshot, shown in the message line while it is active.
    game_status: Option<crate::join_observer::ObservedStatus>,
    /// Carried from `SetupTiny` into `LaunchGame` so both stages share one `join_id`.
    pending_join_handoff: Option<play::PendingJoinHandoff>,
    /// Current logical (96-DPI) client size; updated on WM_SIZE.
    view_w: i32,
    view_h: i32,
    /// Set on WM_CLOSE: the window is going away no matter what is running.
    closing: bool,
    /// Tripped on WM_CLOSE so cooperative background work can stop.
    update_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl AppState {
    fn new(args: GuiLaunchArgs) -> Self {
        let mut state = Self {
            prefs: Default::default(),
            recent: Vec::new(),
            lib: Library::default(),
            prompt: None,
            password: String::new(),
            password_focused: false,
            password_visible: false,
            password_selected: false,
            password_remember: true,
            password_saved: false,
            password_store: passwords::store_path(),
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
            available_update: None,
            prompted_update_tag: None,
            dismissed_update_tag: None,
            pending_confirm: None,
            pending_relaunch: None,
            blocked_update_tag: None,
            relaunch_exe: std::env::current_exe().ok(),
            last_update_check: std::time::Instant::now(),
            tiny_walk: None,
            join_observer: None,
            game_exit: None,
            game_status: None,
            pending_join_handoff: None,
            view_w: BASE_W,
            view_h: BASE_H,
            closing: false,
            update_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        state.refresh();
        state.prefs = state.read_preferences();
        if let Some(tag) = std::env::var("OPENARK_UPDATED_TO").ok().filter(|t| !t.is_empty()) {
            std::env::remove_var("OPENARK_UPDATED_TO");
            if crate::releases::update_took_effect(&tag, crate::releases::VERSION) {
                state.notice = Some(format!("Updated to {tag}."));
            } else {
                state.error_message = Some(format!(
                    "Update to {tag} did not change this copy (still {}). Automatic updates to {tag} are paused.",
                    crate::releases::display_version(crate::releases::VERSION)
                ));
                state.blocked_update_tag = Some(tag);
            }
        }
        state.lib.options = ark_contracts::client_options::Options::load();
        state.lib.diagnostics = crate::diagnostics::enabled();
        if state.screenshot_path.is_some() && args.screenshot_tab != 0 {
            // Never call select_tab/load_browser here: those spawn A2S/Steam
            // network jobs before WM_CREATE sets lib.hwnd, and the screenshot
            // capture in paint waits for jobs to drain -> servers/mods hung
            // forever while home exited in 1s. Seed deterministic state instead.
            state.lib.tab = if args.screenshot_tab == 4 { 1 } else { args.screenshot_tab.min(2) };
            if state.lib.tab == 1 {
                // Realistic online cluster rows: Tiny origin, 8 advertised
                // mods, one locked — the rich ServerCard at a glance.
                let origin = ark_contracts::stream_origin::StreamOriginAdvertisement::new(
                    "https://play.ark.noisemakerjon.com",
                    0x0123_4567_89ab_cdef,
                    &["texwire", "zstd"],
                    true,
                );
                let mods: Vec<steam_content::modcache::AdvertisedMod> = (0..8u64)
                    .map(|i| steam_content::modcache::AdvertisedMod::new(1404697612 + i * 7919, "ABCD1234"))
                    .collect();
                for server in launcher::cluster() {
                    state.lib.queried.insert(server.key());
                    state.lib.info.insert(
                        server.key(),
                        crate::server_info::Info {
                            map: server.map.clone(),
                            players: 0,
                            max: 10,
                            ping: 24,
                            locked: true,
                            origin: origin.clone(),
                            mods: mods.clone(),
                            friends_list: None,
                        },
                    );
                }
                state.lib.selected_server = Some(launcher::cluster()[0].key());
                state.lib.pending = 0;
            }
            if args.screenshot_tab == 2 || args.screenshot_tab == 3 {
                if state.lib.mods.is_empty() {
                    let mut seeded = vec![
                        crate::workshop::Mod {
                            id: 731_604_497,
                            name: "Structures Plus".into(),
                            bytes: 142_000_000,
                            download_bytes: 142_000_000,
                            installed: true,
                            downloaded: true,
                            updated: 1_709_251_200,
                            published: 1_577_836_800,
                            subscribers: 1_240_000,
                            favorites: 45_000,
                            categories: "Building · Structures".into(),
                            summary: "Fences, foundations and ceilings that snap and stack the way they should.".into(),
                            ..Default::default()
                        },
                        crate::workshop::Mod {
                            id: 1_761_673_897,
                            name: "Dino Storage v2".into(),
                            bytes: 68_000_000,
                            download_bytes: 68_000_000,
                            installed: true,
                            downloaded: true,
                            outdated: true,
                            updated: 1_609_459_200,
                            published: 1_536_355_200,
                            subscribers: 892_000,
                            favorites: 31_000,
                            categories: "Storage · QoL".into(),
                            summary: "Store, search and retrieve your dinos from a single terminal.".into(),
                            ..Default::default()
                        },
                        crate::workshop::Mod {
                            id: 1_320_930_664,
                            name: "Awesome SpyGlass".into(),
                            bytes: 0,
                            download_bytes: 12_000_000,
                            downloaded: true,
                            updated: 1_704_067_200,
                            published: 1_503_494_400,
                            subscribers: 2_100_000,
                            favorites: 88_000,
                            categories: "UI · QoL".into(),
                            summary: "See a creature's stats, harvest yields and aggression at a glance.".into(),
                            ..Default::default()
                        },
                    ];
                    let extra: [(&str, u64, u64, u64, bool, bool); 9] = [
                        ("Classic Flyers", 33_000_000, 33_000_000, 980_000, true, true),
                        ("Stackable Items", 8_500_000, 8_500_000, 1_540_000, true, true),
                        ("Pugnacia Dinos", 210_000_000, 210_000_000, 640_000, false, false),
                        ("Super SpyGlass", 21_000_000, 21_000_000, 720_000, true, false),
                        ("Utilities Plus", 45_000_000, 45_000_000, 310_000, false, false),
                        ("No Tame Level Cap", 1_200_000, 1_200_000, 260_000, true, true),
                        ("Arkoteque", 96_000_000, 96_000_000, 180_000, false, false),
                        ("Editableini", 3_400_000, 3_400_000, 95_000, true, false),
                        ("Mega Structures", 305_000_000, 305_000_000, 54_000, false, false),
                    ];
                    for (i, (name, bytes, download, subs, installed, downloaded)) in extra.iter().enumerate() {
                        seeded.push(crate::workshop::Mod {
                            id: 2_000_000_000 + i as u64 * 104_729,
                            name: (*name).into(),
                            bytes: if *downloaded { *bytes } else { 0 },
                            download_bytes: *download,
                            installed: *installed,
                            downloaded: *downloaded,
                            updated: 1_704_067_200 - i as u64 * 2_592_000,
                            published: 1_503_494_400 + i as u64 * 5_184_000,
                            subscribers: *subs,
                            categories: "QoL".into(),
                            ..Default::default()
                        });
                    }
                    state.lib.mods = seeded;
                    state.lib.mod_total = Some(12);
                }
            }
            if args.screenshot_tab == 3 {
                state.lib.detail = Some(0);
            }
            if args.screenshot_tab == 4 {
                if let Some(server) = launcher::cluster().into_iter().next() {
                    state.open_prompt(server);
                }
            }
            // Proof screenshots can start scrolled down the long list.
            if let Ok(px) = std::env::var("OPENARK_GUI_SCROLL_PX").ok().unwrap_or_default().parse::<i32>() {
                state.lib.scroll_px = px;
            }
        }
        // Proof hooks: OPENARK_GUI_SIZE=WxH and OPENARK_GUI_UPDATE=available|payload|installing.
        if state.screenshot_path.is_some() {
            if let Some(sz) = std::env::var("OPENARK_GUI_SIZE").ok().filter(|s| !s.is_empty()) {
                if let Some((w, h)) = sz.split_once('x') {
                    if let (Ok(w), Ok(h)) = (w.parse::<i32>(), h.parse::<i32>()) {
                        if w >= 320 && h >= 360 {
                            state.view_w = w;
                            state.view_h = h;
                        }
                    }
                }
            }
            match std::env::var("OPENARK_GUI_UPDATE").ok().as_deref() {
                Some("available") | Some("payload") | Some("installing") => {
                    let payload_only = std::env::var("OPENARK_GUI_UPDATE").as_deref() == Ok("payload");
                    let asset = |name: &str| crate::payload_release::PayloadAsset {
                        name: name.into(),
                        url: String::new(),
                        size: 0,
                        sha256: String::new(),
                    };
                    let cand = crate::releases::ReleaseCandidate {
                        tag: "v0.1.19".into(),
                        url: String::new(),
                        size: 42 * 1024 * 1024,
                        sha256: String::new(),
                        payload: payload_only.then(|| crate::payload_release::PayloadRelease {
                            code: 1019,
                            min_app: "v0.1.18".into(),
                            dll: asset("ark_payload.dll"),
                            manifest: asset("payload.manifest.json"),
                            symbols: asset("ark_payload.pdb"),
                        }),
                    };
                    state.lib.updating = std::env::var("OPENARK_GUI_UPDATE").as_deref() == Ok("installing");
                    state.available_update = Some(cand);
                }
                _ => {}
            }
        }
        // Proof screenshots of one Tiny walkthrough step (pair with --steam-root <fake>).
        if state.screenshot_path.is_some() {
            if let Some(step) = std::env::var("OPENARK_GUI_TINY_STEP").ok().filter(|s| !s.is_empty()) {
                state.screenshot_tiny_step(&step);
            }
            // Proof screenshots of one live game-status state (starting|mods|in-game|closed).
            if let Some(which) = std::env::var("OPENARK_GUI_GAME_STATUS").ok().filter(|s| !s.is_empty()) {
                state.screenshot_game_status(&which);
            }
        }
        // Startup payload sync + update check run in a background job from
        // WM_CREATE (events.rs) so the window paints immediately.
        state
    }

    pub(super) fn tiny_ready(&self) -> bool {
        self.status.stream_readiness.as_ref().is_some_and(|r| r.runnable_ready)
    }

    /// Unified blocked-update check (session + persisted previous-session refusal).
    pub(super) fn update_blocked(&self, tag: &str) -> bool {
        self.blocked_update_tag.as_deref() == Some(tag) || crate::releases::is_blocked_update_tag(tag)
    }

    /// Installed game payload version (v1018-style code) for the active folder.
    pub(super) fn installed_payload_version(&self) -> Option<u64> {
        let tiny_first = self.prefs.tiny_install;
        let tiny = crate::api::paths::tiny_win64(&self.status)
            .and_then(|w| crate::api::paths::active_payload_version(&w));
        let full = crate::api::paths::full_win64(&self.status)
            .and_then(|w| crate::api::paths::active_payload_version(&w));
        if tiny_first {
            tiny.or(full)
        } else {
            full.or(tiny)
        }
    }

    pub(super) fn bundled_payload_version(&self) -> Option<u64> {
        crate::payloads::bundled_payload_version(self.payload_dir_override.as_deref())
    }

    pub(super) fn sync_state(&self) -> SyncState {
        let needs_repair = !self.status.integrity_warnings.is_empty();
        let installed_any = self.status.stream_installed || self.status.perf_installed;
        classify_sync(installed_any, self.installed_payload_version(), self.bundled_payload_version(), needs_repair)
    }

    pub(super) fn sync_repair_reason(&self) -> Option<String> {
        self.status.integrity_warnings.first().cloned()
    }

    fn current_config(&self) -> PatcherConfig {
        PatcherConfig {
            steam_root_override: self.steam_root_override.clone(),
            game_dir_override: self.game_dir_override.clone(),
            stream_dir_override: self.stream_dir_override.clone(),
            payload_dir_override: self.payload_dir_override.clone(),
            stream_origin_url: self.stream_origin_url.clone(),
            ram_mb: None,
            steam_running_override: self.steam_running_override,
        }
    }

    fn refresh(&mut self) {
        self.lib.header.clear();
        let cfg = self.current_config();
        self.status = inspect_status(&cfg, self.game);
        self.recent = launcher::recent(self.status.game_dir.as_deref(), self.status.steam_root.as_deref());
        self.artwork = self.status.steam_root.as_deref().and_then(artwork_path);
    }

    /// Open the password prompt for `server` with a focused, hidden, unselected field,
    /// pre-filled (masked) with its saved password when there is one.
    pub(super) fn open_prompt(&mut self, server: Server) {
        passwords::wipe(&mut self.password);
        if let Some(saved) = self.saved_password(&server) {
            self.password = saved;
        }
        self.password_saved = !self.password.is_empty();
        self.password_remember = true;
        self.prompt = Some(server);
        self.password_focused = true;
        self.password_visible = false;
        self.password_selected = false;
    }

    /// Close the prompt and drop every trace of the typed password.
    pub(super) fn close_prompt(&mut self) {
        self.prompt = None;
        passwords::wipe(&mut self.password);
        self.password_saved = false;
        self.password_visible = false;
        self.password_focused = false;
        self.password_selected = false;
    }

    /// True when joining `server` needs its password prompt instead of launching directly.
    /// When live A2S info has not arrived yet, prompt safely (blank password is still allowed).
    pub(super) fn needs_password(&self, server: &Server) -> bool {
        self.lib.info.get(&server.key()).map_or(true, |v| v.locked)
    }

    /// Handle one keypress in the password field (WM_CHAR codes 1/8/13/22/27/127 and text).
    /// Paste text and the current password are clamped to 80 characters.
    pub(super) fn password_key(&mut self, code: u32, paste: Option<&str>) -> bool {
        // `true` = the caller should launch the prompted server (Enter).
        self.password_focused = true;
        match code {
            1 => {
                // Ctrl+A
                self.password_selected = !self.password.is_empty();
            }
            8 => {
                // Backspace
                if self.password_selected {
                    self.password.clear();
                    self.password_selected = false;
                } else {
                    self.password.pop();
                }
            }
            127 => {
                // Ctrl+Backspace
                self.password.clear();
                self.password_selected = false;
            }
            22 => {
                // Ctrl+V
                if let Some(clip) = paste {
                    if self.password_selected {
                        self.password.clear();
                        self.password_selected = false;
                    }
                    for ch in clip.chars() {
                        if self.password.chars().count() >= 80 {
                            break;
                        }
                        self.password.push(ch);
                    }
                }
            }
            13 => return true, // Enter joins, empty or not
            27 => self.close_prompt(), // Esc
            _ => {
                if let Some(ch) = char::from_u32(code).filter(|c| !c.is_control()) {
                    if self.password_selected {
                        self.password.clear();
                        self.password_selected = false;
                    }
                    if self.password.chars().count() < 80 {
                        self.password.push(ch);
                    }
                }
            }
        }
        false
    }

    /// Server-row Join (and double-click): select, then launch / open the password
    /// prompt depending on live server info. Without a working install, `start` walks
    /// the player through Tiny Install and then joins.
    pub(super) fn join_server(&mut self, server: Server) {
        self.lib.selected_server = Some(server.key());
        if self.needs_password(&server) {
            let saved = self.saved_password(&server).is_some();
            self.open_prompt(server);
            if saved {
                // Saved password: join in one click. On failure the pre-filled prompt stays open.
                self.join_prompt();
            }
        } else {
            self.start(Some(server));
        }
    }

    /// Join-button handler: keeps prompt/password on failure, clears them on success.
    pub(super) fn join_prompt(&mut self) {
        let Some(server) = self.prompt.clone() else { return };
        self.start(Some(server));
    }

    pub(super) fn toggle_module(&mut self, module: PatchModule) {
        if self.busy_message.is_some() {
            return;
        }
        let installed = match module {
            PatchModule::Perf => self.status.perf_installed,
            PatchModule::Stream => self.status.stream_installed,
        };
        self.busy_message = Some(if installed { "Removing…".into() } else { "Installing…".into() });
        self.error_message = None;
        let cfg = self.current_config();
        let game = self.game;
        self.push_job(library::JobKind::ModuleToggle, move || {
            let res = if installed {
                uninstall_modules(&cfg, game, &[module])
            } else {
                install_modules(&cfg, game, &[module])
            };
            library::Event::ModuleToggled(res.map(|rep| rep.steam_running_warning).map_err(|e| e))
        });
    }
}

/// Startup payload sync on a background thread: live-drop when ARK runs,
/// otherwise bring Tiny/Perf payloads up to the bundled one, then refresh.
/// Returns (status, recent, artwork, notice, error).
pub(super) fn startup_sync_background(
    cfg: PatcherConfig,
    game: Game,
    status: GameStatus,
    payload_dir_override: Option<PathBuf>,
) -> (GameStatus, Vec<Server>, Option<PathBuf>, Option<String>, Option<String>) {
    let mut notice: Option<String> = None;
    let mut error: Option<String> = None;
    let fresh = |cfg: &PatcherConfig| {
        let st = inspect_status(cfg, game);
        let recent = launcher::recent(st.game_dir.as_deref(), st.steam_root.as_deref());
        let artwork = st.steam_root.as_deref().and_then(play::artwork_path);
        (st, recent, artwork)
    };
    if crate::steam::process_running("ShooterGame.exe") {
        if let Ok((src, code, sha)) = crate::payload_release::bundled_for_live(payload_dir_override.as_deref()) {
            let targets = crate::payload_release::install_targets(&status);
            let sent = crate::payload_release::live_drop(&src, code, &sha, &targets);
            if sent.iter().any(|d| d.sent) {
                let label = ark_contracts::release::version_label(code);
                notice = Some(format!("Game fixes {label} sent to the running ARK; they apply within seconds."));
            }
        }
        let (st, recent, artwork) = fresh(&cfg);
        return (st, recent, artwork, notice, error);
    }
    // Tiny payload sync (same-version dev bytes must still be replaced).
    if status.stream_installed {
        let manifest_sha = |path: &Path| {
            let raw = std::fs::read(path).ok()?;
            let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            v["sha256"].as_str().map(|s| s.trim().to_ascii_lowercase())
        };
        let roots = crate::payloads::payload_search_roots(payload_dir_override.as_deref());
        let bundled = crate::payloads::find_signed_ase_payload_bundle(&roots)
            .ok()
            .flatten()
            .map(|b| (b.version, manifest_sha(&b.manifest_source)));
        let installed = crate::api::paths::tiny_win64(&status).and_then(|w| {
            let v = crate::api::paths::active_payload_version(&w)?;
            let sha = manifest_sha(&w.join("ark-payload").join(format!("payload-v{v}.manifest.json")));
            let owned = status.stream_dir.as_deref().and_then(|d| {
                let r = crate::manifest::StreamInstallReceipt::load(game, d).ok().flatten()?;
                crate::payloads::receipt_payload_version(r.files.keys())
            });
            Some(match owned {
                Some(o) if o < v => (o, None),
                _ => (v, sha),
            })
        });
        if let (Some(bundled), Some(installed)) = (bundled, installed) {
            if tiny_payload_behind(&bundled, &installed) {
                let mut tcfg = cfg.clone();
                tcfg.stream_dir_override = status.stream_dir.clone();
                tcfg.stream_origin_url = crate::api::paths::tiny_origin(&status);
                if let Err(e) = install_modules(&tcfg, game, &[PatchModule::Stream]) {
                    error = Some(humanize_error(&e));
                }
            }
        }
    }
    // Perf payload sync.
    if status.perf_installed
        && status.game_dir_valid
        && status.payloads.perf_ready
        && !crate::steam::process_running("ShooterGame.exe")
    {
        let bundled = crate::payloads::bundled_payload_version(payload_dir_override.as_deref());
        let installed = status.game_dir.as_ref().and_then(|d| {
            let active =
                crate::payloads::validate_installed_loader_state(&game.win64_dir(d).join("ark-payload")).ok()?;
            let owned = crate::manifest::PatcherReceipt::load(game, d)
                .ok()
                .flatten()
                .and_then(|r| crate::payloads::receipt_payload_version(r.files.keys()));
            Some(owned.map_or(active, |o| o.min(active)))
        });
        if let (Some(bundled), Some(installed)) = (bundled, installed) {
            if bundled > installed {
                let _ = install_modules(&cfg, game, &[PatchModule::Perf]);
            }
        }
    }
    let (st, recent, artwork) = fresh(&cfg);
    (st, recent, artwork, notice, error)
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

/// `(version, manifest sha256)` of the bundled vs installed Tiny payload: behind when the
/// bundle is newer, or the same version with different signed bytes (a dev build).
fn tiny_payload_behind(bundled: &(u64, Option<String>), installed: &(u64, Option<String>)) -> bool {
    bundled.0 > installed.0 || (bundled.0 == installed.0 && bundled.1.is_some() && bundled.1 != installed.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app closes like this: WM_CLOSE → DestroyWindow → WM_DESTROY, the message loop ends,
    /// `main` returns, and Windows' ExitProcess kills every other thread before it runs this
    /// thread's thread-local destructors. A join watch's DirWatcher threads must be stopped before
    /// that: dropped later, they join a killed thread, std panics ("threads should not terminate
    /// unexpectedly") with the loader lock held, and the crash dialog stays on the player's
    /// desktop (app-crash.json, 2026-12-21 08:41Z). The panic only shows at process exit, so the
    /// close runs in a child copy of this test binary.
    #[cfg(windows)]
    #[test]
    fn closing_the_window_during_a_join_watch_exits_cleanly() {
        const CHILD: &str = "OPENARK_TEST_CLOSE_DURING_JOIN_WATCH";
        if std::env::var_os(CHILD).is_some() {
            let mut state = test_state();
            let win64 = state.game.win64_dir(state.stream_dir_override.as_ref().unwrap());
            std::fs::create_dir_all(&win64).unwrap();
            state.lib.hwnd = 1; // a live window: the observer starts its wake-up threads
            state.ensure_join_observer(win64, "tiny", Some("The Island".into()), None);
            assert!(state.join_observer.as_ref().is_some_and(|o| o.watching() > 0), "join watch must run threads");
            STATE.with(|c| *c.borrow_mut() = Some(state));
            unsafe { events::wnd_proc(std::ptr::null_mut(), WM_DESTROY, 0, 0) };
            {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{CHILD}: window destroyed, exiting");
                let _ = out.flush();
            }
            std::process::exit(0);
        }
        // Never the player's real %LOCALAPPDATA%\OpenARK\app.log.
        let scratch = std::env::temp_dir().join(format!("openark-close-test-{}", std::process::id()));
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gui::tests::closing_the_window_during_a_join_watch_exits_cleanly", "--nocapture"])
            .env(CHILD, "1")
            .env("LOCALAPPDATA", &scratch)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(&scratch);
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("openark-gui-test-{pid}-1-absent")));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(&format!("{CHILD}: window destroyed, exiting")),
            "the child never reached the close (test filter no longer matches?):\n{stderr}"
        );
        assert!(
            out.status.success() && !stderr.contains("panicked"),
            "closing the window exited with {:?}:\n{stderr}",
            out.status
        );
    }

    #[test]
    fn tiny_sync_moves_dev_build_n_to_release_n() {
        let s = |x: &str| Some(x.to_string());
        assert!(tiny_payload_behind(&(1012, s("rel")), &(1011, s("old"))));
        assert!(tiny_payload_behind(&(1012, s("rel")), &(1012, s("dev"))), "dev N -> release N");
        assert!(tiny_payload_behind(&(1012, s("rel")), &(1012, None)), "unreadable installed manifest");
        assert!(!tiny_payload_behind(&(1012, s("rel")), &(1012, s("rel"))));
        assert!(!tiny_payload_behind(&(1012, None), &(1012, s("dev"))), "unreadable bundle never forces a reinstall");
        assert!(!tiny_payload_behind(&(1011, s("rel")), &(1012, s("dev"))), "dev N+1 is never downgraded");
    }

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

    /// Never the real Steam/ARK install: every path points into a folder that
    /// does not exist, so Join/Install in a test can only fail, never launch
    /// ShooterGame.exe or touch the player's game.
    fn test_state() -> AppState {
        static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let fake = std::env::temp_dir().join(format!(
            "openark-gui-test-{}-{seq}-absent",
            std::process::id()
        ));
        let mut state = AppState {
            prefs: Default::default(),
            recent: Vec::new(),
            lib: Library::default(),
            prompt: None,
            password: String::new(),
            password_focused: false,
            password_visible: false,
            password_selected: false,
            password_remember: true,
            password_saved: false,
            // Never the player's real store: a per-test scratch file under a missing folder.
            password_store: Some(fake.join(format!("pw-{:?}", std::thread::current().id())).join("server-passwords.dpapi")),
            notice: None,
            artwork: None,
            game: Game::Ase,
            steam_root_override: Some(fake.join("Steam")),
            game_dir_override: Some(fake.join("ARK")),
            stream_dir_override: Some(fake.join("ARK (Stream)")),
            payload_dir_override: Some(fake.join("payload")),
            stream_origin_url: None,
            steam_running_override: Some(false),
            status: inspect_status(
                &PatcherConfig {
                    steam_root_override: Some(fake.join("Steam")),
                    game_dir_override: Some(fake.join("ARK")),
                    stream_dir_override: Some(fake.join("ARK (Stream)")),
                    steam_running_override: Some(false),
                    ..Default::default()
                },
                Game::Ase,
            ),
            needs_steam_restart: false,
            busy_message: None,
            error_message: None,
            hovered: None,
            pressed: None,
            tracking_mouse_leave: false,
            hit_rects: Vec::new(),
            screenshot_path: None,
            screenshot_saved: false,
            available_update: None,
            prompted_update_tag: None,
            dismissed_update_tag: None,
            pending_confirm: None,
            pending_relaunch: None,
            blocked_update_tag: None,
            relaunch_exe: None,
            last_update_check: std::time::Instant::now(),
            tiny_walk: None,
            join_observer: None,
            game_exit: None,
            game_status: None,
            pending_join_handoff: None,
            view_w: BASE_W,
            view_h: BASE_H,
            closing: false,
            update_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        state.refresh();
        assert!(!state.status.game_dir_valid && !state.status.perf_installed, "test state must not see a real install");
        state
    }

    #[test]
    fn password_open_focuses_and_hides() {
        let mut state = test_state();
        state.open_prompt(launcher::cluster()[0].clone());
        assert!(state.password_focused);
        assert!(!state.password_visible);
        assert!(!state.password_selected);
        assert!(state.prompt.is_some());
    }

    #[test]
    fn password_key_handles_editing_selection_and_paste() {
        let mut state = test_state();
        state.open_prompt(launcher::cluster()[0].clone());
        assert!(!state.password_key(97, None));
        state.password.push_str("bc");
        assert_eq!(state.password, "abc");
        // Ctrl+A selects, then typing replaces the whole selection.
        assert!(!state.password_key(1, None));
        assert!(state.password_selected);
        assert!(!state.password_key(120, None));
        assert_eq!(state.password, "x");
        // Backspace with a selection clears everything.
        assert!(!state.password_key(1, None));
        assert!(!state.password_key(8, None));
        assert!(state.password.is_empty());
        assert!(!state.password_selected);
        // Paste appends (clamped to 80 chars) and replaces a selection.
        assert!(!state.password_key(22, Some("paste-me")));
        assert_eq!(state.password, "paste-me");
        assert!(!state.password_key(1, None));
        assert!(!state.password_key(22, Some("new")));
        assert_eq!(state.password, "new");
        // Ctrl+Backspace clears.
        assert!(!state.password_key(127, None));
        assert!(state.password.is_empty());
        // Enter signals a launch even with an empty password.
        assert!(state.password_key(13, None));
        // Esc closes and clears every field.
        state.password.push_str("secret");
        state.password_visible = true;
        state.password_selected = true;
        assert!(!state.password_key(27, None));
        assert!(state.prompt.is_none());
        assert!(state.password.is_empty());
        assert!(!state.password_visible);
        assert!(!state.password_focused);
        assert!(!state.password_selected);
    }

    #[test]
    fn tiny_home_button_without_valid_folder_spawns_nothing() {
        let mut state = test_state();
        // Point the Tiny folder at the (absent) game folder so validation fails closed.
        state.stream_dir_override = state.game_dir_override.clone();
        state.tiny_home_action();
        assert!(state.lib.jobs.is_empty());
        assert!(state.busy_message.is_none());
        assert_eq!(
            state.error_message.as_deref(),
            Some("Can't create a separate Tiny folder. Check your Steam library.")
        );
    }

    #[test]
    fn long_list_scroll_clamps_and_search_resets_to_top() {
        let mut state = test_state();
        state.lib.tab = 2;
        state.lib.local_only = true;
        state.lib.mods = (0..100u64)
            .map(|id| crate::workshop::Mod {
                id,
                name: format!("Mod alpha {id}"),
                ..Default::default()
            })
            .collect();
        state.lib.mods.push(crate::workshop::Mod {
            id: 9999,
            name: "Beta only".into(),
            ..Default::default()
        });
        assert!(state.scroll_to(999_999));
        assert_eq!(state.lib.scroll_px, state.lib.max_scroll(state.list_total(), list_view_height(state.view_h)));
        assert!(state.scroll_by(-ROW_H));
        let before = state.lib.scroll_px;
        // Instant My-mods filter as you type, scroll back to the top.
        state.lib.search = "beta".into();
        state.note_search_typed();
        assert_eq!(state.lib.scroll_px, 0);
        assert!(before > 0);
        assert_eq!(state.lib.filtered_mods(), vec![100]);
        // Local search never starts a Steam request.
        assert!(state.lib.search_due.is_none());
        assert!(!state.check_search_debounce());
    }

    #[test]
    fn workshop_search_debounce_waits_for_in_flight_request() {
        let mut state = test_state();
        state.lib.tab = 2;
        state.lib.local_only = false;
        state.lib.scroll_px = 500;
        state.note_search_typed();
        assert_eq!(state.lib.scroll_px, 0);
        assert!(state.lib.search_due.is_some());
        // Not due yet: nothing fires.
        assert!(!state.check_search_debounce());
        // Due, but a request is in flight: queue behind it, no overlap.
        state.lib.search_due = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        state.lib.loading = true;
        assert!(!state.check_search_debounce());
        assert!(state.lib.workshop_pending);
        assert!(state.lib.jobs.is_empty());
    }

    #[test]
    fn load_more_guards_never_spawn_out_of_turn() {
        let mut state = test_state();
        state.lib.tab = 2;
        state.lib.mods = (0..30u64)
            .map(|id| crate::workshop::Mod { id, ..Default::default() })
            .collect();
        state.lib.mod_steam_page = 1;
        state.lib.more = true;
        // Local-only mode loads everything at once: never fetches Steam.
        state.lib.local_only = true;
        assert!(!state.maybe_load_more());
        state.lib.local_only = false;
        // Already fetching: no second request.
        state.lib.loading_more = true;
        assert!(!state.maybe_load_more());
        // Steam said there is no more: stop at total_count.
        state.lib.loading_more = false;
        state.lib.more = false;
        assert!(!state.maybe_load_more());
        assert!(state.lib.jobs.is_empty());
    }

    /// Frame paint time for the virtualized long list at 10,000 rows.
    /// Run: cargo test --lib long_list_paint_time_with_10k_rows -- --ignored --nocapture
    #[test]
    #[ignore = "10k-row paint timing needs GDI+; run with -- --ignored --nocapture"]
    fn long_list_paint_time_with_10k_rows() {
        unsafe {
            let mut token: usize = 0;
            let startup = GdiplusStartupInput {
                GdiplusVersion: 1,
                DebugEventCallback: 0,
                SuppressBackgroundThread: 0,
                SuppressExternalCodecs: 0,
            };
            assert_eq!(GdiplusStartup(&mut token, &startup, std::ptr::null_mut()), 0);
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!hdc.is_null());
            let mut state = test_state();
            state.lib.tab = 2;
            state.lib.mods = (0..10_000u64)
                .map(|id| crate::workshop::Mod {
                    id,
                    name: format!("Workshop mod number {id} for painting"),
                    subscribers: id,
                    ..Default::default()
                })
                .collect();
            state.lib.scroll_px = ROW_H * 5000 + 17;
            // First frame builds the cached header; then time steady frames.
            assert!(paint::render_window_into_dib(hdc, BASE_W, BASE_H, 96, &mut state).is_none());
            let frames = 30;
            let t0 = std::time::Instant::now();
            for _ in 0..frames {
                assert!(paint::render_window_into_dib(hdc, BASE_W, BASE_H, 96, &mut state).is_none());
            }
            let per_frame_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            println!("10k-row long-list paint: {per_frame_ms:.2} ms/frame over {frames} frames");
            assert!(per_frame_ms < 16.0, "paint must stay under a 60 Hz frame: {per_frame_ms:.2} ms");
            DeleteDC(hdc);
            GdiplusShutdown(token);
        }
    }

    #[test]
    fn failed_launch_preserves_prompt_and_password() {
        let mut state = test_state();
        let server = launcher::cluster()[0].clone();
        state.open_prompt(server.clone());
        state.password = "secret".into();
        // Not installed and Tiny off: Join opens the Tiny walkthrough (or explains why it
        // can't) without dropping the prompt, and never launches.
        state.join_prompt();
        assert_eq!(state.prompt.as_ref(), Some(&server));
        assert_eq!(state.password, "secret");
        match &state.tiny_walk {
            Some(walk) => {
                assert_eq!(walk.join.as_ref(), Some(&server));
                assert_eq!(walk.step, tiny_walkthrough::Step::Unlock, "fake Steam has no key");
                assert!(state.lib.jobs.is_empty());
            }
            None => assert!(state.error_message.is_some()),
        }
        // Cancel leaves Steam alone and the prompt as it was.
        state.cancel_tiny_walkthrough();
        assert!(state.tiny_walk.is_none());
        assert_eq!(state.prompt.as_ref(), Some(&server));
    }

    #[test]
    fn failed_join_saves_no_password() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        state.open_prompt(server.clone());
        assert!(state.password_remember, "Remember is on by default");
        assert!(!state.password_saved);
        state.password = "typed-test".into();
        state.join_prompt();
        assert!(!store.exists(), "a join that never started must not save the password");
        assert_eq!(passwords::get(&store, &server.key()), None);
        // Something other than a started join (e.g. "Opening Steam") saves nothing either.
        state.launched(Some(&server), "Opening Steam. Once signed in, press Launch or Join again.".into());
        assert!(!store.exists());
    }

    #[test]
    fn started_join_remembers_prefills_and_forgets() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        state.open_prompt(server.clone());
        state.password = "typed-test".into();
        state.launched(Some(&server), play::JOINING.into());
        assert!(state.prompt.is_none() && state.password.is_empty());
        assert_eq!(passwords::get(&store, &server.key()).as_deref(), Some("typed-test"));
        // Reopening pre-fills it masked, with Forget available.
        state.open_prompt(server.clone());
        assert_eq!(state.password, "typed-test");
        assert!(state.password_saved && !state.password_visible);
        state.forget_password();
        assert!(state.password.is_empty() && !state.password_saved);
        assert_eq!(passwords::get(&store, &server.key()), None);
        // Remember off: a started join keeps nothing (and drops a stale one).
        assert!(passwords::set(&store, &server.key(), "stale-test"));
        state.open_prompt(server.clone());
        state.password_remember = false;
        state.launched(Some(&server), play::JOINING.into());
        assert_eq!(passwords::get(&store, &server.key()), None);
        let _ = std::fs::remove_dir_all(store.parent().unwrap());
    }

    #[test]
    fn a_steam_game_without_the_patch_joins_on_the_steam_game_not_tiny() {
        let mut state = test_state();
        state.status.game_dir_valid = true;
        state.status.perf_installed = false;
        state.status.stream_installed = false;
        state.status.integrity_warnings = vec!["Patch files changed".into()];
        assert!(play::joins_on_full_game(&state.status), "the preflight patches the Steam game; Tiny is a multi-GB download");
        state.status.game_dir_valid = false;
        assert!(!play::joins_on_full_game(&state.status), "no ARK folder: Tiny is the only way in");
    }

    #[test]
    fn saved_password_joins_without_waiting_on_the_prompt() {
        let mut state = test_state();
        let store = state.password_store.clone().unwrap();
        let server = launcher::cluster()[0].clone();
        assert!(passwords::set(&store, &server.key(), "saved-test"));
        state.join_server(server.clone());
        // The join was attempted straight away (fake install: walkthrough or an error),
        // with the saved password ready in the pre-filled prompt for a retry.
        assert!(state.tiny_walk.is_some() || state.error_message.is_some());
        assert_eq!(state.password, "saved-test");
        let _ = std::fs::remove_dir_all(store.parent().unwrap());
    }

    #[test]
    fn path_a_keep_both_skips_the_uninstall() {
        let mut state = test_state();
        state.screenshot_tiny_step("a2");
        assert!(state.tiny_walk.as_ref().is_some_and(|w| w.from_full));
        state.tiny_walk_keep_both();
        assert_eq!(
            state.tiny_walk.as_ref().map(|w| w.step.clone()),
            Some(tiny_walkthrough::Step::Ready { note: None })
        );
        assert!(state.lib.jobs.is_empty());
    }

    #[test]
    fn setup_tiny_and_launch_game_publish_into_app_observer_and_footer() {
        use ark_contracts::join::{display_line, JoinOwner, JoinStage, StageSubstate};

        let mut state = test_state();
        let fake_steam = state.steam_root_override.clone().unwrap();
        let fake_tiny = state.stream_dir_override.clone().unwrap();
        let win64 = state.game.win64_dir(&fake_tiny);
        std::fs::create_dir_all(fake_steam.join("steamapps")).unwrap();
        std::fs::create_dir_all(&win64).unwrap();
        let server = launcher::cluster()[0].clone();

        // 1. SetupTiny walkthrough for a server join -> publishes SetupTiny into JoinObserver & footer
        //    (construct Walkthrough directly so the test passes even while Jon's ARK is open on this PC).
        let mut walk = tiny_walkthrough::Walkthrough::new(
            steam_content::SteamRoot::at(fake_steam),
            fake_tiny.clone(),
            Some(server.clone()),
        );
        walk.step = tiny_walkthrough::Step::Unlock;
        state.tiny_walk = Some(walk);
        state.publish_tiny_walk_snapshot(true);

        let status = state.game_status.as_ref().expect("SetupTiny published");
        assert!(status.typed);
        assert_eq!(status.snapshot.owner, JoinOwner::App);
        assert_eq!(status.snapshot.stage, JoinStage::SetupTiny);
        assert_eq!(status.snapshot.substate, StageSubstate::TinyUnlockSteam);
        let setup_join_id = status.snapshot.join_id.clone();
        assert!(!setup_join_id.is_empty());
        let (footer, is_warn) = paint::status_footer_line(
            state.busy_message.as_deref(),
            state.error_message.as_deref(),
            state.game_status.as_ref(),
            state.notice.as_deref(),
            "",
            false,
        );
        assert_eq!(footer, display_line(&status.snapshot));
        assert!(!is_warn);
        let on_disk = crate::join_observer::read_snapshot_file(&crate::join_observer::state_file_path(&win64))
            .expect("SetupTiny persisted to win64/openark-join-state.json");
        assert_eq!(on_disk.join_id, setup_join_id);

        // 2. Simulate SetupTiny handoff -> LaunchGame via `launched_with` on the same observer.
        state.pending_join_handoff = Some(play::PendingJoinHandoff {
            join_id: setup_join_id.clone(),
            started_unix_ms: status.snapshot.started_unix_ms,
            seq: status.snapshot.seq,
            completed: vec![ark_contracts::join::StageTiming {
                stage: JoinStage::SetupTiny,
                duration_ms: 5_000,
                bytes_served: 0,
                bytes_network: 0,
                assets_opened: 0,
            }],
        });
        state.tiny_walk = None;
        state.launched_with(
            Some(&server),
            play::Launched {
                note: play::JOINING.into(),
                pid: 4242,
                win64: win64.clone(),
                exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
                join_id: Some(setup_join_id.clone()),
                started_unix_ms: Some(status.snapshot.started_unix_ms),
                via_pipe: false,
            },
        );
        let on_disk_launch = crate::join_observer::read_snapshot_file(&crate::join_observer::state_file_path(&win64))
            .expect("LaunchGame persisted to win64/openark-join-state.json");
        assert_eq!(on_disk_launch.join_id, setup_join_id, "SetupTiny -> LaunchGame must keep one join_id");
        assert_eq!(on_disk_launch.owner, JoinOwner::App);
        assert_eq!(on_disk_launch.stage, JoinStage::LaunchGame);
        assert_eq!(on_disk_launch.pid, Some(4242));
        assert_eq!(on_disk_launch.completed_stages.len(), 1);
        assert_eq!(on_disk_launch.completed_stages[0].stage, JoinStage::SetupTiny);
        let _ = std::fs::remove_dir_all(fake_tiny.parent().unwrap());
    }

    #[test]
    fn join_while_ark_running_dispatches_agent_join_with_join_id_instead_of_refusing() {
        use ark_contracts::agent::{AgentRequest, AgentResponse};

        let mut state = test_state();
        let dir = tempfile::tempdir().unwrap();
        let win64 = state.game.win64_dir(dir.path());
        std::fs::create_dir_all(&win64).unwrap();
        let server = launcher::cluster()[1].clone();

        let mut seen_pid = None;
        let mut seen_req = None;
        let launched = play::join_running_ark_with(
            9876,
            win64.clone(),
            &server,
            "pw-123",
            "j-pipe-77".into(),
            1_700_000_000_000,
            |pid, req| {
                seen_pid = Some(pid);
                seen_req = Some(req.clone());
                Ok(AgentResponse::ok())
            },
        )
        .expect("pipe join must succeed instead of refusing");

        assert_eq!(seen_pid, Some(9876));
        assert_eq!(
            seen_req,
            Some(AgentRequest::Join {
                address: server.address.clone(),
                password: Some("pw-123".into()),
                timeout_ms: Some(0),
                query_port: Some(server.query),
                join_id: Some("j-pipe-77".into()),
            })
        );
        assert!(launched.via_pipe);
        assert_eq!(launched.pid, 9876);
        assert_eq!(launched.join_id.as_deref(), Some("j-pipe-77"));

        // Older payload returning "join timed out" (pending) is also accepted as queued.
        let launched_old = play::join_running_ark_with(
            9876,
            win64.clone(),
            &server,
            "",
            "j-pipe-78".into(),
            1_700_000_001_000,
            |_pid, req| {
                assert_eq!(
                    req,
                    &AgentRequest::Join {
                        address: server.address.clone(),
                        password: None,
                        timeout_ms: Some(0),
                        query_port: Some(server.query),
                        join_id: Some("j-pipe-78".into()),
                    }
                );
                Err("join timed out (still connecting)".into())
            },
        )
        .expect("pending reply from older payload must count as queued");
        assert!(launched_old.via_pipe);

        // Feeding the pipe launch into `launched_with` arms JoinObserver without overwriting
        // the running payload's `openark-join-state.json` with `LaunchGame`.
        let payload_snap = ark_contracts::join::JoinSnapshot {
            schema: ark_contracts::join::JOIN_STATE_SCHEMA,
            join_id: "j-pipe-77".into(),
            seq: 2,
            owner: ark_contracts::join::JoinOwner::Payload,
            source: ark_contracts::join::JoinSource::AgentPipe,
            pid: Some(9876),
            stage: ark_contracts::join::JoinStage::QueryServer,
            target_label: "Ragnarok".into(),
            ..Default::default()
        };
        crate::join_observer::write_snapshot_file(&crate::join_observer::state_file_path(&win64), &payload_snap).unwrap();
        state.launched_with(Some(&server), launched);
        let on_disk = crate::join_observer::read_snapshot_file(&crate::join_observer::state_file_path(&win64)).unwrap();
        assert_eq!(on_disk.owner, ark_contracts::join::JoinOwner::Payload);
        assert_eq!(on_disk.join_id, "j-pipe-77");
        assert_eq!(on_disk.stage, ark_contracts::join::JoinStage::QueryServer);
        assert!(state.busy_message.is_none(), "zero 'Joining with Tiny...' dead screen");
    }

    #[test]
    fn responsive_layout_math_at_arbitrary_sizes() {
        // Default size reproduces the original fixed layout exactly.
        assert_eq!(list_bottom(BASE_H), LIST_BOTTOM);
        assert_eq!(list_view_height(BASE_H), VIEW_H);
        assert_eq!(scrollbar_x(BASE_W), SCROLLBAR_X);
        // Taller/wider window: list and scrollbar grow with it.
        assert_eq!(list_bottom(900), 814);
        assert_eq!(list_view_height(900), 580);
        assert_eq!(scrollbar_x(800), 786);
        // Tiny window clamps to a usable minimum, never negative.
        assert!(list_view_height(200) >= ROW_H);
        assert!(scrollbar_x(120) > 0);
        // max_scroll uses the supplied viewport height.
        let lib = Library::default();
        assert_eq!(lib.max_scroll(10, 310), 620 - 310);
        assert_eq!(lib.max_scroll(10, 580), 40);
        assert_eq!(lib.max_scroll(2, 580), 0);
    }

    #[test]
    fn job_kind_cleanup_clears_owned_flags() {
        let mut state = test_state();
        state.lib.checking = true;
        state.cleanup_panicked(library::JobKind::UpdateCheck);
        assert!(!state.lib.checking);
        state.lib.loading = true;
        state.lib.loading_more = true;
        state.cleanup_panicked(library::JobKind::ModSearch);
        assert!(!state.lib.loading && !state.lib.loading_more);
        state.lib.updating = true;
        state.cleanup_panicked(library::JobKind::UpdateInstall);
        assert!(!state.lib.updating);
        state.lib.refreshing = true;
        state.cleanup_panicked(library::JobKind::StartupSync);
        assert!(!state.lib.refreshing);
    }

    fn poll_until_jobs_end(state: &mut AppState) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !state.lib.jobs.is_empty() {
            assert!(std::time::Instant::now() < deadline, "a job never ended");
            state.poll();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Dec 26: a launch that worked left "Launching…" up, over the game's own status, until the app was closed.
    #[test]
    fn a_started_game_ends_launching_and_closing_it_shows_closed() {
        use ark_contracts::join::JoinStage;
        for (server, note) in [(None, play::LAUNCHING), (Some(launcher::cluster()[1].clone()), play::JOINING)] {
            let mut state = test_state();
            let dir = tempfile::tempdir().unwrap();
            let win64 = state.game.win64_dir(dir.path());
            std::fs::create_dir_all(&win64).unwrap();
            state.busy_message = Some("Launching…".into());
            let ev_server = server.clone();
            state.push_job(library::JobKind::Launch, move || {
                let launched = play::Launched {
                    note: note.into(),
                    pid: 4242,
                    win64,
                    exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
                    join_id: Some("j-1".into()),
                    started_unix_ms: Some(crate::join_observer::now_unix_ms()),
                    via_pipe: false,
                };
                library::Event::LaunchedJob(Ok(launched), ev_server)
            });
            poll_until_jobs_end(&mut state);
            assert_eq!(state.busy_message, None, "{note}");

            // The game exits (0) or crashes: the status line says so.
            for code in [0, 3] {
                let obs = state.join_observer.as_mut().expect("the launch is followed");
                let snap = obs.poll(
                    crate::game_watch::Poll { running: false, exit_code: Some(code) },
                    std::time::Instant::now(),
                );
                assert!(
                    matches!(snap.snapshot.stage, JoinStage::Closed | JoinStage::Failed | JoinStage::Crashed),
                    "exit {code}: {:?}", snap.snapshot.stage
                );
                state.game_status = Some(snap);
                let (line, _) = paint::status_footer_line(
                    state.busy_message.as_deref(), None, state.game_status.as_ref(), None, "", false,
                );
                assert!(!line.contains("Launching"), "exit {code}: {line}");
            }
        }
    }

    #[test]
    fn every_busy_job_ends_its_message_whatever_it_returns() {
        use library::{Event, JobKind};
        let opening_steam = || play::Launched {
            note: "Opening Steam.".into(),
            pid: 0,
            win64: PathBuf::new(),
            exit: std::sync::Arc::new(std::sync::Mutex::new(None)),
            join_id: None,
            started_unix_ms: None,
            via_pipe: false,
        };
        let ends: Vec<(JobKind, Box<dyn FnOnce() -> Event + Send>)> = vec![
            (JobKind::Launch, Box::new(move || Event::LaunchedJob(Ok(opening_steam()), None))),
            (JobKind::Launch, Box::new(|| Event::LaunchedJob(Err("no".into()), None))),
            (JobKind::DiagnosticsToggle, Box::new(|| Event::DiagnosticsToggled(Err("no".into())))),
            (JobKind::UpdateInstall, Box::new(|| Event::AppUpdated(Err("no".into()), None))),
        ];
        let panics = [
            JobKind::Launch, JobKind::ModuleToggle, JobKind::DiagnosticsToggle,
            JobKind::UpdateInstall, JobKind::TinyInstall, JobKind::SyncGameFiles,
        ]
        .map(|k| (k, Box::new(|| -> Event { panic!("boom") }) as Box<dyn FnOnce() -> Event + Send>));
        for (kind, end) in ends.into_iter().chain(panics) {
            assert!(kind.shows_busy(), "{kind:?}");
            let mut state = test_state();
            state.busy_message = Some("Busy…".into());
            state.push_job(kind, end);
            poll_until_jobs_end(&mut state);
            assert_eq!(state.busy_message, None, "{kind:?}");
        }
    }

    #[test]
    fn a_background_job_leaves_another_jobs_busy_message_up() {
        let mut state = test_state();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        state.busy_message = Some("Launching…".into());
        state.push_job(library::JobKind::Launch, move || {
            let _ = wait.recv();
            library::Event::LaunchedJob(Err("no".into()), None)
        });
        state.push_job(library::JobKind::UpdateCheck, || library::Event::UpdateAvailable(Ok(None), false));
        while state.lib.jobs.len() > 1 {
            state.poll();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(state.busy_message.as_deref(), Some("Launching…"));
        done.send(()).unwrap();
        poll_until_jobs_end(&mut state);
        assert_eq!(state.busy_message, None);
    }

    #[test]
    fn panicking_job_becomes_job_panicked_event() {
        let mut state = test_state();
        state.lib.hwnd = 0;
        state.push_job(library::JobKind::ModSearch, || panic!("boom"));
        // Poll until the worker lands (bounded spin; test-only).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut saw_error = false;
        while std::time::Instant::now() < deadline {
            state.poll();
            if state.error_message.as_deref().is_some_and(|e| e.contains("failed")) {
                saw_error = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(saw_error, "panic must surface as an error, never wedge");
        assert!(state.lib.jobs.is_empty());
        assert!(!state.lib.loading);
    }

    fn fake_candidate(tag: &str) -> crate::releases::ReleaseCandidate {
        crate::releases::ReleaseCandidate {
            tag: tag.into(),
            url: String::new(),
            size: 1024,
            sha256: String::new(),
            payload: None,
        }
    }

    #[test]
    fn banner_visibility_dismiss_reopen_blocked_confirm_wins() {
        let mut state = test_state();
        assert_eq!(paint::banner::banner_kind(&state), paint::banner::BannerKind::None);
        state.available_update = Some(fake_candidate("v0.1.19"));
        assert_eq!(paint::banner::banner_kind(&state), paint::banner::BannerKind::Update);
        state.dismissed_update_tag = Some("v0.1.19".into());
        assert_eq!(paint::banner::banner_kind(&state), paint::banner::BannerKind::None, "dismissed same tag hides");
        state.available_update = Some(fake_candidate("v0.1.20"));
        assert_eq!(paint::banner::banner_kind(&state), paint::banner::BannerKind::Update, "newer tag reopens");
        state.blocked_update_tag = Some("v0.1.20".into());
        assert!(state.update_blocked("v0.1.20"));
        assert_eq!(paint::banner::banner_kind(&state), paint::banner::BannerKind::None, "blocked tag hides");
        state.pending_confirm = Some(ConfirmAction::UninstallTiny);
        assert_eq!(paint::banner::banner_kind(&state), paint::banner::BannerKind::Confirm, "confirm wins");
        assert_eq!(paint::banner::banner_reserve(&state), paint::banner::CARD_H + paint::banner::CARD_GAP);
    }

    #[test]
    fn sync_classification_synced_behind_repair_not_installed() {
        assert_eq!(classify_sync(true, Some(1018), Some(1018), false), SyncState::Synced);
        assert_eq!(classify_sync(true, Some(1019), Some(1018), false), SyncState::Synced);
        assert_eq!(classify_sync(true, Some(1017), Some(1018), false), SyncState::Behind);
        assert_eq!(classify_sync(true, Some(1017), Some(1018), true), SyncState::NeedsRepair);
        assert_eq!(classify_sync(false, None, Some(1018), false), SyncState::NotInstalled);
        assert_eq!(classify_sync(true, None, Some(1018), false), SyncState::NotInstalled);
        assert_eq!(classify_sync(true, Some(1018), None, false), SyncState::Synced);
    }

    #[test]
    fn close_is_never_swallowed_while_busy() {
        // Decision extracted from the WM_CLOSE arm: always honoured.
        assert!(should_honor_close(true, true));
        assert!(should_honor_close(true, false));
        assert!(should_honor_close(false, true));
        assert!(should_honor_close(false, false));
    }

}

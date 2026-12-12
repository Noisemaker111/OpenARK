// events.rs — Window procedure, hit-testing, folder picker, screenshot export, and GUI entrypoint.

use super::paint::render_window_into_dib;
use super::*;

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

// Read the clipboard only on explicit Ctrl+V in the server address field.
unsafe fn pasted_address(hwnd: HWND) -> Option<String> {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    };
    if OpenClipboard(hwnd) == 0 {
        return None;
    }
    let h = GetClipboardData(13);
    let mut result = None;
    if !h.is_null() {
        let len = (GlobalSize(h) / 2).min(241);
        let p = GlobalLock(h).cast::<u16>();
        if !p.is_null() {
            let buf = std::slice::from_raw_parts(p, len);
            if let Some(n) = buf.iter().position(|&x| x == 0) {
                result = String::from_utf16(&buf[..n])
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.chars().any(char::is_control));
            }
            GlobalUnlock(h);
        }
    }
    CloseClipboard();
    result
}
unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        windows_sys::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            if STATE.with(|c| {
                c.try_borrow_mut()
                    .ok()
                    .is_some_and(|mut b| b.as_mut().is_some_and(AppState::poll))
            }) {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE
            if STATE.with(|c| c.borrow().as_ref().is_some_and(|s| s.busy_message.is_some())) =>
        {
            0
        }
        WM_CREATE => {
            windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(hwnd, 1, 250, None);
            // Use the native window caption instead of another navigation bar.
            let dark_mode: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                20, // DWMWA_USE_IMMERSIVE_DARK_MODE
                &dark_mode as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let caption: u32 = 0x0021_180C;
            let _ = DwmSetWindowAttribute(
                hwnd,
                35, // DWMWA_CAPTION_COLOR
                &caption as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let caption_text: u32 = 0x00FF_FFFF;
            let _ = DwmSetWindowAttribute(
                hwnd,
                36, // DWMWA_TEXT_COLOR
                &caption_text as *const u32 as *const c_void,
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
            let over_btn = STATE.with(|cell| cell.borrow().as_ref().and_then(|s| s.hovered).is_some());
            if (lparam & 0xFFFF) == 1 {
                let cur = LoadCursorW(std::ptr::null_mut(), if over_btn { IDC_HAND } else { IDC_ARROW });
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
                if matches!(
                    id,
                    ControlId::PerfAction | ControlId::StreamAction | ControlId::RemoveAll
                ) {
                    if crate::steam::process_running("ShooterGame.exe") {
                        STATE.with(|c| {
                            if let Some(s) = c.borrow_mut().as_mut() {
                                s.error_message = Some("Close ARK before changing the installation.".into());
                            }
                        });
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                        return 0;
                    }
                    let removing = STATE.with(|c| {
                        c.borrow().as_ref().is_some_and(|s| match id {
                            ControlId::PerfAction => s.status.perf_installed,
                            ControlId::StreamAction => s.status.stream_installed,
                            _ => true,
                        })
                    });
                    if removing {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_YESNO,
                        };
                        if MessageBoxW(
                            hwnd,
                            wide("Remove the selected patch and restore its backed-up files?").as_ptr(),
                            wide("OpenARK").as_ptr(),
                            MB_YESNO | MB_DEFBUTTON2,
                        ) != IDYES
                        {
                            return 0;
                        }
                    }
                }
                STATE.with(|c| {
                    if let Some(s) = c.borrow_mut().as_mut() {
                        s.notice = None;
                        s.error_message = None;
                    }
                });
                match id {
                    ControlId::Play
                    | ControlId::Tab(_)
                    | ControlId::Discover(_)
                    | ControlId::Refresh
                    | ControlId::Page(_)
                    | ControlId::Workshop(_)
                    | ControlId::Auto
                    | ControlId::Option(_)
                    | ControlId::Cache
                    | ControlId::Source
                    | ControlId::Test
                    | ControlId::Tiny
                    | ControlId::Open
                    | ControlId::Upgrade
                    | ControlId::Recent(_)
                    | ControlId::Join
                    | ControlId::Cancel => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            match id {
                                ControlId::Play | ControlId::Tiny => s.start(None),
                                ControlId::Tab(i) => s.select_tab(i),
                                ControlId::Discover(i) => {
                                    if let Some(origin) = s
                                        .choices()
                                        .get(i)
                                        .and_then(|r| s.lib.info.get(&r.key()))
                                        .and_then(|v| v.origin.clone())
                                    {
                                        s.select_tab(3);
                                        if s.status.stream_installed
                                            && s.stream_origin_url.as_ref() != Some(&origin.url)
                                        {
                                            s.error_message = Some(
                                                "Another host is installed. Remove Tiny before changing hosts.".into(),
                                            )
                                        } else {
                                            s.lib.fingerprint = Some(origin.fingerprint_hex());
                                            s.stream_origin_url = Some(origin.url);
                                            s.lib.verified = None;
                                            s.notice = Some("Review this server address, then choose Check.".into())
                                        }
                                    }
                                }
                                ControlId::Refresh => {
                                    s.refresh();
                                    s.select_tab(s.lib.tab)
                                }
                                ControlId::Page(next) => {
                                    if next {
                                        s.lib.page += 1
                                    } else {
                                        s.lib.page = s.lib.page.saturating_sub(1)
                                    }
                                }
                                ControlId::Option(i) => {
                                    if s.lib.options.toggle(i).is_err() {
                                        s.error_message = Some("Could not save settings.".into())
                                    }
                                }
                                ControlId::Auto => {
                                    s.prefs.auto_update = !s.prefs.auto_update;
                                    s.save_preferences();
                                    s.update_check()
                                }
                                ControlId::Workshop(n) => {
                                    let url = if n == 0 {
                                        "https://steamcommunity.com/app/346110/workshop/".into()
                                    } else {
                                        format!("https://steamcommunity.com/sharedfiles/filedetails/?id={n}")
                                    };
                                    windows_sys::Win32::UI::Shell::ShellExecuteW(
                                        hwnd,
                                        wide("open").as_ptr(),
                                        wide(&url).as_ptr(),
                                        std::ptr::null(),
                                        std::ptr::null(),
                                        SW_SHOW,
                                    );
                                }
                                ControlId::Cache => {
                                    if s.status.stream_installed {
                                        // Grow in place only: never cycle/shrink
                                        // an existing owner's cache, no reinstall.
                                        if crate::steam::process_running("ShooterGame.exe") {
                                            s.error_message = Some(
                                                "Close ARK before growing the cache.".into(),
                                            );
                                        } else if stream_cache_is_max(s.lib.cache) {
                                            s.error_message = Some(format!(
                                                "Cache is already at the largest size ({}).",
                                                format_stream_cache_mb(s.lib.cache)
                                            ));
                                        } else {
                                            let mut cfg = s.current_config();
                                            cfg.stream_dir_override = s.status.stream_dir.clone();
                                            match grow_stream_cache_in_place(&cfg, s.game, false) {
                                                Ok(new_mb) => {
                                                    s.lib.cache = new_mb;
                                                    s.refresh();
                                                    s.restore_stream();
                                                    s.notice = Some(format!(
                                                        "Cache grown to {}. Downloaded data kept.",
                                                        format_stream_cache_mb(new_mb)
                                                    ));
                                                }
                                                Err(e) => {
                                                    s.error_message = Some(humanize_error(&e));
                                                    s.refresh();
                                                    s.restore_stream();
                                                }
                                            }
                                        }
                                    } else {
                                        s.lib.cache = next_stream_cache_mb(s.lib.cache)
                                    }
                                }
                                ControlId::Source => {
                                    s.lib.fingerprint = None;
                                    s.lib.editing = true;
                                    s.lib.verified = None;
                                }
                                ControlId::Test => s.test_origin(),
                                ControlId::Open => {
                                    if let Some(p) = &s.status.stream_dir {
                                        let _ = std::process::Command::new("explorer.exe").arg(p).spawn();
                                    }
                                }
                                ControlId::Upgrade => {
                                    if crate::steam::process_running("ShooterGame.exe") {
                                        s.error_message = Some("Close ARK before updating.".into())
                                    } else {
                                        match install_modules(&s.current_config(), s.game, &[PatchModule::Perf]) {
                                            Ok(r) => {
                                                s.needs_steam_restart = r.steam_running_warning;
                                                s.notice = Some("Patch refreshed.".into());
                                                s.refresh()
                                            }
                                            Err(e) => s.error_message = Some(humanize_error(&e)),
                                        }
                                    }
                                }
                                ControlId::Recent(i) => {
                                    if let Some(server) = s.choices().get(i).cloned() {
                                        if s.lib
                                            .info
                                            .get(&server.key())
                                            .map_or_else(|| server.is_cluster(), |v| v.locked)
                                        {
                                            s.prompt = Some(server);
                                            s.password.clear();
                                        } else {
                                            s.start(Some(server));
                                        }
                                    }
                                }
                                ControlId::Join => {
                                    if !s.password.is_empty() {
                                        let server = s.prompt.take();
                                        s.start(server);
                                    }
                                }
                                ControlId::Cancel => {
                                    s.prompt = None;
                                    s.password.clear();
                                }
                                _ => unreachable!(),
                            }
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
                                    s.game_dir_override = Some(chosen);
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
                                .map(|s| format!("Pick separate folder for {} (Stream)", s.game.display_name()))
                                .unwrap_or_else(|| "Pick separate folder for ARK (Stream)".into())
                        });
                        if let Some(chosen) = pick_folder_dialog(hwnd, &title) {
                            STATE.with(|c| {
                                if let Some(s) = c.borrow_mut().as_mut() {
                                    s.stream_dir_override = Some(chosen);
                                    s.refresh();
                                    s.restore_stream();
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
                    ControlId::StreamAction => STATE.with(|c| {
                        if let Some(s) = c.borrow_mut().as_mut() {
                            if s.status.stream_installed {
                                s.toggle_module(PatchModule::Stream);
                                s.lib.verified = None;
                            } else {
                                s.install_tiny()
                            }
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
        windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR => {
            STATE.with(|c| {
                let mut c = c.borrow_mut();
                if let Some(st) = c.as_mut().filter(|s| s.lib.editing) {
                    let url = st.stream_origin_url.get_or_insert_default();
                    match wparam {
                        8 => {
                            url.pop();
                        }
                        22 => {
                            if let Some(s) = pasted_address(hwnd) {
                                *url = s
                            }
                        }
                        13 => st.test_origin(),
                        27 => st.lib.editing = false,
                        33..=126 if url.len() < 240 => url.push(wparam as u8 as char),
                        _ => {}
                    }
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                } else if let Some(st) = c.as_mut().filter(|s| s.prompt.is_some()) {
                    match wparam {
                        8 => {
                            st.password.pop();
                        }
                        13 if !st.password.is_empty() => {
                            let s = st.prompt.take();
                            st.start(s);
                        }
                        27 => {
                            st.prompt = None;
                            st.password.clear();
                        }
                        32..=126 if st.password.len() < 80 => st.password.push(wparam as u8 as char),
                        _ => {}
                    }
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            });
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
                if d == 0 {
                    96
                } else {
                    d
                }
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

        let title = wide("OpenARK");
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
            if d == 0 {
                96
            } else {
                d
            }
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

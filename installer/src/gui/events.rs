// events.rs — Window procedure, hit-testing, folder picker, screenshot export, and GUI entrypoint.

use super::library::{Event, JobKind};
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

fn read_clipboard_text(_hwnd: HWND) -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(_hwnd) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(handle);
        let _ = CloseClipboard();
        let cleaned: String = text.chars().filter(|c| *c != '\r' && *c != '\n' && !c.is_control()).collect();
        Some(cleaned)
    }
}

const WM_KEYDOWN: u32 = 0x0100;
const WM_SIZE: u32 = 0x0005;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_CLOSE: u32 = 0x0010;
const WM_MOUSEWHEEL: u32 = 0x020A;
const VK_UP: usize = 0x26;
const VK_DOWN: usize = 0x28;
const VK_PRIOR: usize = 0x21; // PageUp
const VK_NEXT: usize = 0x22; // PageDown
const VK_HOME: usize = 0x24;
const VK_END: usize = 0x23;
const VK_LEFT: usize = 0x25;
const VK_RIGHT: usize = 0x27;
const VK_RETURN: usize = 0x0D;
const VK_TAB: usize = 0x09;
const VK_OEM_2: usize = 0xBF; // '/' focuses search

/// Physical window px -> logical (96-DPI) px for y, for scrollbar drags.
fn logical_y(hwnd: HWND, y: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        y
    } else {
        (y as i64 * 96 / dpi as i64) as i32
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

fn observe_ui_state(st: &AppState) {
    thread_local! {
        static LAST_ERR: RefCell<Option<String>> = const { RefCell::new(None) };
        static LAST_BUSY: RefCell<Option<String>> = const { RefCell::new(None) };
    }
    LAST_ERR.with(|last| {
        let Ok(mut last) = last.try_borrow_mut() else { return; };
        if *last != st.error_message {
            if let Some(err) = st.error_message.as_deref() {
                crate::app_crash::note_error("ui", err);
            }
            *last = st.error_message.clone();
        }
    });
    LAST_BUSY.with(|last| {
        let Ok(mut last) = last.try_borrow_mut() else { return; };
        if *last != st.busy_message {
            if let Some(busy) = st.busy_message.as_deref() {
                crate::app_crash::note(format!("busy {busy}"));
            }
            *last = st.busy_message.clone();
        }
    });
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic in any handler must never kill the message loop (or trap the
    // window open); WM_PAINT additionally guarantees EndPaint below.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wnd_proc_inner(hwnd, msg, wparam, lparam))) {
        Ok(r) => r,
        Err(_) => {
            crate::app_crash::note("wnd_proc panic caught");
            if msg == WM_CLOSE {
                DestroyWindow(hwnd);
            }
            0
        }
    }
}

unsafe extern "system" fn wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_JOB_DONE => {
            crate::app_crash::ui_heartbeat();
            // A job thread finished: poll now instead of waiting for the
            // 250 ms timer backstop. Handler shared with the timer below.
            let changed = STATE.with(|c| {
                c.try_borrow_mut().ok().is_some_and(|mut b| {
                    b.as_mut().is_some_and(|s| {
                        let ch = s.poll() || s.tick_game_watch() || s.check_search_debounce();
                        observe_ui_state(s);
                        ch
                    })
                })
            });
            if changed {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            crate::app_crash::ui_heartbeat();
            // Timer backstop (250 ms) for anything that missed its wake,
            // plus the Workshop search debounce deadline.
            let changed = STATE.with(|c| {
                c.try_borrow_mut().ok().is_some_and(|mut b| {
                    b.as_mut().is_some_and(|s| {
                        let ch = s.poll() | s.tick_game_watch() | s.tick_tiny_walkthrough() || s.check_search_debounce() || s.maybe_load_more() || s.maybe_periodic_update_check();
                        observe_ui_state(s);
                        ch
                    })
                })
            });
            if changed {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            let pending_prompt = STATE.with(|c| {
                c.try_borrow_mut()
                    .ok()
                    .and_then(|mut b| b.as_mut().and_then(|s| s.pending_update_prompt.take()))
            });
            if let Some(cand) = pending_prompt {
                // Never prompt for a tag a previous session refused (persisted in
                // update-state.json) or this session already blocked (Stage 134).
                let blocked = crate::releases::is_blocked_update_tag(&cand.tag)
                    || STATE.with(|c| {
                        c.try_borrow().ok().is_some_and(|b| {
                            b.as_ref().is_some_and(|s| s.blocked_update_tag.as_deref() == Some(cand.tag.as_str()))
                        })
                    });
                if blocked {
                    STATE.with(|c| {
                        if let Ok(mut b) = c.try_borrow_mut() {
                            if let Some(st) = b.as_mut() {
                                if st.available_update.as_ref().is_some_and(|u| u.tag == cand.tag) {
                                    st.available_update = None;
                                }
                            }
                        }
                    });
                } else {
                use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONINFORMATION, MB_YESNO};
                let text = if cand.payload.is_some() {
                    format!(
                        "Game fixes {} are available (no new OpenARK, no game restart).\n\nInstall them now?",
                        cand.tag
                    )
                } else {
                    format!(
                        "OpenARK {} is available (you have {}).\n\nDownload and install the update now?",
                        cand.tag,
                        crate::releases::VERSION
                    )
                };
                if MessageBoxW(
                    hwnd,
                    wide(&text).as_ptr(),
                    wide("OpenARK Update").as_ptr(),
                    MB_YESNO | MB_ICONINFORMATION,
                ) == IDYES
                {
                    STATE.with(|c| {
                        if let Ok(mut b) = c.try_borrow_mut() {
                            if let Some(st) = b.as_mut() {
                                // Stale check (>120 s old): refresh instead of
                                // installing a possibly-superseded candidate (Stage 134).
                                if st.last_update_check.elapsed() > std::time::Duration::from_secs(120) {
                                    st.check_updates(true);
                                } else {
                                    st.start_app_update(cand);
                                }
                            }
                        }
                    });
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                }
            }
            let relaunch_exe = STATE.with(|c| {
                c.try_borrow_mut().ok().and_then(|mut b| {
                    b.as_mut().and_then(|s| {
                        let tag = s.pending_relaunch.take()?;
                        let exe = s.relaunch_exe.clone().or_else(|| std::env::current_exe().ok())?;
                        Some((exe, tag))
                    })
                })
            });
            if let Some((exe, updated_to)) = relaunch_exe {
                let mut filtered = Vec::new();
                let mut args = std::env::args_os().skip(1);
                while let Some(arg) = args.next() {
                    if arg == "--screenshot" || arg == "--screenshot-tab" {
                        let _ = args.next();
                    } else {
                        filtered.push(arg);
                    }
                }
                match std::process::Command::new(exe)
                    .args(filtered)
                    .env("OPENARK_UPDATED_TO", updated_to.clone())
                    .spawn()
                {
                    Ok(_) => { DestroyWindow(hwnd); }
                    Err(e) => {
                        // Never silently close on a failed relaunch: keep the
                        // window open and tell the player.
                        STATE.with(|c| {
                            if let Ok(mut b) = c.try_borrow_mut() {
                                if let Some(st) = b.as_mut() {
                                    st.pending_relaunch = Some(updated_to.clone());
                                    st.error_message = Some(format!(
                                        "Update installed, but OpenARK could not restart ({e}). Please reopen OpenARK."
                                    ));
                                }
                            }
                        });
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
            0
        }
        WM_CLOSE => {
            // ALWAYS honoured (Alt+F4, X, Taskbar Close): trip every cancel
            // flag and destroy the window instead of trapping the user
            // behind a busy/installing state.
            let (busy, installing) = STATE.with(|c| {
                c.try_borrow().ok().and_then(|b| {
                    b.as_ref().map(|s| {
                        (
                            s.busy_message.is_some(),
                            s.tiny_walk.as_ref().is_some_and(|w| w.installing()),
                        )
                    })
                }).unwrap_or((false, false))
            });
            if should_honor_close(busy, installing) {
                STATE.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut() {
                        if let Some(s) = b.as_mut() {
                            s.closing = true;
                            s.update_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            if let Some(w) = s.tiny_walk.as_mut() {
                                w.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                    }
                });
                DestroyWindow(hwnd);
            }
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_ACTIVATEAPP if wparam != 0 => {
            STATE.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut() {
                    if let Some(s) = b.as_mut() {
                        s.recheck_updates_on_focus();
                    }
                }
            });
            0
        }
        WM_CREATE => {
            let is_shot = STATE.with(|c| {
                if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                    s.lib.hwnd = hwnd as usize;
                    s.screenshot_path.is_some()
                } else {
                    true
                }
            });
            if !is_shot {
                crate::app_crash::start_ui_watchdog();
            }
            windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(hwnd, 1, 250, None);
            if !is_shot {
                STATE.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut() {
                        if let Some(st) = b.as_mut() {
                            st.start_startup_sync_job();
                            st.check_updates(false);
                        }
                    }
                });
            }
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
        WM_SIZE => {
            let (w_phys, h_phys) = lparam_xy(lparam);
            let dpi = GetDpiForWindow(hwnd);
            let dpi = if dpi == 0 { 96 } else { dpi };
            if w_phys > 0 && h_phys > 0 {
                STATE.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut() {
                        if let Some(st) = b.as_mut() {
                            st.view_w = (w_phys as i64 * 96 / dpi as i64) as i32;
                            st.view_h = (h_phys as i64 * 96 / dpi as i64) as i32;
                        }
                    }
                });
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = std::ptr::with_exposed_provenance_mut::<windows_sys::Win32::UI::WindowsAndMessaging::MINMAXINFO>(lparam as usize);
            if !mmi.is_null() {
                let dpi = GetDpiForWindow(hwnd);
                let dpi = if dpi == 0 { 96 } else { dpi };
                unsafe {
                    (*mmi).ptMinTrackSize.x = sc(BASE_W, dpi);
                    (*mmi).ptMinTrackSize.y = sc(BASE_H, dpi);
                }
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as u32;
            let suggested = lparam as *const RECT;
            if !suggested.is_null() && new_dpi > 0 {
                let style = WINDOW_STYLE;
                let (vw, vh) = STATE.with(|c| {
                    c.try_borrow().ok().and_then(|b| b.as_ref().map(|st| (st.view_w, st.view_h))).unwrap_or((BASE_W, BASE_H))
                });
                let mut r = RECT {
                    left: 0,
                    top: 0,
                    right: sc(vw.max(BASE_W), new_dpi),
                    bottom: sc(vh.max(BASE_H), new_dpi),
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
            let hovered = STATE.with(|cell| cell.try_borrow().ok().and_then(|b| b.as_ref().and_then(|s| s.hovered)));
            if (lparam & 0xFFFF) == 1 {
                let cursor = match hovered {
                    Some(ControlId::PasswordInput) | Some(ControlId::Search) => IDC_IBEAM,
                    Some(_) => IDC_HAND,
                    None => IDC_ARROW,
                };
                SetCursor(LoadCursorW(std::ptr::null_mut(), cursor));
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_xy(lparam);
            // Scrollbar drag continues even off the thumb.
            let dragging = STATE.with(|cell| {
                let Ok(mut b) = cell.try_borrow_mut() else { return false };
                let Some(st) = b.as_mut() else { return false };
                let Some((_, grab)) = st.lib.scroll_drag else { return false };
                let total = st.list_total();
                let Some((thumb_top, thumb_h)) = super::paint::scrollbar_thumb(st.lib.scroll_px, total, st.list_view_h())
                else {
                    st.lib.scroll_drag = None;
                    return false;
                };
                let _ = thumb_top;
                let top_logical = logical_y(hwnd, y - grab);
                let range = (st.list_view_h() - thumb_h).max(1);
                let frac = ((top_logical - LIST_TOP) as i64 * 1000 / range as i64).clamp(0, 1000);
                let max_scroll = st.lib.max_scroll(total, st.list_view_h()) as i64;
                let target = (frac * max_scroll / 1000) as i32;
                st.scroll_to(target)
            });
            if dragging {
                InvalidateRect(hwnd, std::ptr::null(), 0);
                return 0;
            }
            let mut need_track = false;
            let changed = STATE.with(|cell| {
                let Ok(mut b) = cell.try_borrow_mut() else { return false };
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
                let Ok(mut b) = cell.try_borrow_mut() else { return false };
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
                if let Some(st) = cell.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                    if hit_test(st, x, y) == Some(ControlId::Scrollbar) {
                        let total = st.list_total();
                        if let Some((thumb_top, thumb_h)) = super::paint::scrollbar_thumb(st.lib.scroll_px, total, st.list_view_h()) {
                            let dpi = GetDpiForWindow(hwnd).max(1) as i32;
                            let top_phys = thumb_top * dpi / 96;
                            // Clicking the track centers the thumb there;
                            // grabbing the thumb keeps the grab offset.
                            let grab = if y < top_phys || y > top_phys + thumb_h * dpi / 96 {
                                thumb_h * dpi / 96 / 2
                            } else {
                                y - top_phys
                            };
                            st.lib.scroll_drag = Some((y, grab));
                            st.pressed = None;
                            return;
                        }
                    }
                    st.pressed = hit_test(st, x, y);
                }
            });
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        0x0203 => {
            // WM_LBUTTONDBLCLK: double-clicking a server row joins that server.
            let (x, y) = lparam_xy(lparam);
            STATE.with(|cell| {
                if let Some(st) = cell.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                    if st.busy_message.is_none() {
                        if let Some(ControlId::SelectServer(i)) = hit_test(st, x, y) {
                            if let Some(server) = st.choices().get(i).cloned() {
                                st.join_server(server);
                            }
                        }
                    }
                }
            });
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            let clicked = STATE.with(|cell| {
                let Ok(mut b) = cell.try_borrow_mut() else { return None };
                let Some(st) = b.as_mut() else { return None };
                if st.lib.scroll_drag.take().is_some() {
                    return None;
                }
                st.lib.typing = false;
                // Password prompt focus: box/Toggle/Join keep focus, anything
                // else while the prompt is open drops it.
                if st.prompt.is_some() {
                    let up = hit_test(st, x, y);
                    st.password_focused = matches!(
                        up,
                        Some(
                            ControlId::PasswordInput
                                | ControlId::TogglePassword
                                | ControlId::RememberPassword
                                | ControlId::ForgetPassword
                                | ControlId::Join
                        )
                    );
                    if up == Some(ControlId::PasswordInput) {
                        st.password_focused = true;
                    }
                }
                if st.busy_message.is_some() {
                    return None;
                }
                let up_hit = hit_test(st, x, y);
                let down = st.pressed.take();
                if down.is_some() && down == up_hit {
                    down
                } else {
                    None
                }
            });
            // A ready Tiny row reads "Installed" ("Uninstall" on hover): clicking it uninstalls Tiny.
            let clicked = clicked.map(|id| {
                let tiny_ready = STATE.with(|c| c.try_borrow().ok().is_some_and(|b| b.as_ref().is_some_and(|s| s.tiny_ready())));
                if id == ControlId::TinyAction && tiny_ready {
                    ControlId::StreamAction
                } else {
                    id
                }
            });
            if let Some(id) = clicked {
                crate::app_crash::note(format!("click {id:?}{}", STATE.with(|c| c.try_borrow().ok().and_then(|b| b.as_ref().and_then(|s| s.tiny_walk.as_ref().map(|w| format!(" on {:?}", w.step)))).unwrap_or_default())));
                if matches!(id, ControlId::PerfAction | ControlId::StreamAction) {
                    if crate::steam::process_running("ShooterGame.exe") {
                        STATE.with(|c| {
                            if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                                s.error_message = Some("Close ARK before changing the installation.".into());
                            }
                        });
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                        return 0;
                    }
                    let removing = STATE.with(|c| {
                        c.try_borrow().ok().is_some_and(|b| b.as_ref().is_some_and(|s| match id {
                            ControlId::PerfAction => s.status.perf_installed,
                            ControlId::StreamAction => s.status.stream_installed,
                            _ => true,
                        }))
                    });
                    if removing {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            MessageBoxW, IDYES, MB_DEFBUTTON2, MB_YESNO,
                        };
                        let question = if id == ControlId::StreamAction {
                            "Uninstall Tiny? This removes the Tiny copy of ARK from this PC. Your ARK key stays in Steam, so you can install it again any time."
                        } else {
                            "Uninstall OpenARK from this installation and restore the original files?"
                        };
                        if MessageBoxW(
                            hwnd,
                            wide(question).as_ptr(),
                            wide("OpenARK").as_ptr(),
                            MB_YESNO | MB_DEFBUTTON2,
                        ) != IDYES
                        {
                            return 0;
                        }
                    }
                }
                STATE.with(|c| {
                    if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                        s.notice = None;
                        s.error_message = None;
                    }
                });
                match id {
                    ControlId::Play
                    | ControlId::Tab(_)
                    | ControlId::Refresh
                    | ControlId::Scrollbar
                    | ControlId::Details(_)
                    | ControlId::Back
                    | ControlId::Workshop(_)
                    | ControlId::Option(_)
                    | ControlId::Diagnostics
                    | ControlId::Tiny
                    | ControlId::TinyAction
                    | ControlId::Search
                    | ControlId::Submit
                    | ControlId::Filter
                    | ControlId::Sort
                    | ControlId::Recent(_)
                    | ControlId::SelectServer(_)
                    | ControlId::PasswordInput
                    | ControlId::TogglePassword
                    | ControlId::RememberPassword
                    | ControlId::ForgetPassword
                    | ControlId::Join
                    | ControlId::AppUpdate
                    | ControlId::TinyWalkGo
                    | ControlId::TinyWalkAlt
                    | ControlId::TinyWalkCancel
                    | ControlId::Cancel => STATE.with(|c| {
                        if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                            match id {
                                ControlId::Play => s.start(None),
                                ControlId::Tab(i) => s.select_tab(i),
                                ControlId::Tiny => {
                                    s.prefs.tiny_install = !s.prefs.tiny_install;
                                    s.save_preferences();
                                }
                                ControlId::TinyAction => s.tiny_home_action(),
                                ControlId::Refresh => {
                                    s.lib.scroll_px = 0;
                                    s.refresh_status_job(true)
                                }
                                ControlId::Scrollbar => {}
                                ControlId::Option(i) => {
                                    if s.lib.options.toggle(i).is_err() {
                                        s.error_message = Some("Could not save settings.".into())
                                    }
                                }
                                ControlId::Diagnostics => {
                                    let cfg = s.current_config();
                                    let game = s.game;
                                    s.busy_message = Some("Switching diagnostics…".into());
                                    s.push_job(JobKind::DiagnosticsToggle, move || {
                                        Event::DiagnosticsToggled(crate::diagnostics::toggle(&cfg, game))
                                    });
                                }
                                ControlId::AppUpdate => {
                                    if let Some(cand) = s.available_update.clone() {
                                        // Honor the persisted blocked tag (Stage 134): a
                                        // mislabeled exe refused in a prior session must
                                        // not re-prompt/reinstall forever.
                                        let blocked = s.blocked_update_tag.as_deref() == Some(cand.tag.as_str())
                                            || crate::releases::is_blocked_update_tag(&cand.tag);
                                        if blocked {
                                            s.available_update = None;
                                            s.notice = Some(format!(
                                                "Update {} was refused earlier (it did not match its release), so it is blocked. OpenARK will not offer it again automatically.",
                                                cand.tag
                                            ));
                                        } else if s.last_update_check.elapsed() > std::time::Duration::from_secs(120) {
                                            // Stale cached check (>120 s): refresh first
                                            // instead of blindly installing an old candidate.
                                            s.check_updates(true);
                                        } else {
                                            s.start_app_update(cand);
                                        }
                                    } else {
                                        s.check_updates(true);
                                    }
                                }
                                ControlId::Details(i) => {
                                    s.lib.detail = Some(i);
                                    s.queue_mod_extras();
                                }
                                ControlId::Back => s.lib.detail = None,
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
                                ControlId::Search => s.lib.typing = true,
                                ControlId::Submit => {
                                    s.lib.scroll_px = 0;
                                    s.lib.typing = false;
                                    s.lib.search_due = None;
                                    if s.lib.tab == 2 {
                                        s.load_browser();
                                    }
                                }
                                ControlId::Filter => {
                                    s.lib.scroll_px = 0;
                                    if s.lib.tab == 2 {
                                        s.lib.local_only = !s.lib.local_only;
                                        s.lib.search_due = None;
                                        s.lib.workshop_pending = false;
                                        s.load_browser();
                                    } else {
                                        s.lib.tiny_only = !s.lib.tiny_only;
                                    }
                                }
                                ControlId::Sort => {
                                    s.lib.server_sort = (s.lib.server_sort + 1) % 3;
                                    s.lib.scroll_px = 0;
                                }
                                ControlId::Recent(i) => {
                                    if let Some(server) = s.choices().get(i).cloned() {
                                        s.join_server(server);
                                    }
                                }
                                ControlId::SelectServer(i) => {
                                    if let Some(server) = s.choices().get(i).cloned() {
                                        s.lib.selected_server = Some(server.key());
                                    }
                                }
                                ControlId::PasswordInput => {
                                    s.password_focused = true;
                                    s.password_selected = false;
                                }
                                ControlId::TogglePassword => {
                                    s.password_visible = !s.password_visible;
                                    s.password_focused = true;
                                }
                                ControlId::RememberPassword => s.password_remember = !s.password_remember,
                                ControlId::ForgetPassword => s.forget_password(),
                                ControlId::Join => {
                                    // Works even when the password is empty (blank = none).
                                    s.join_prompt();
                                }
                                ControlId::Cancel => {
                                    s.close_prompt();
                                }
                                ControlId::TinyWalkGo => s.tiny_walk_action(),
                                ControlId::TinyWalkAlt => s.tiny_walk_keep_both(),
                                ControlId::TinyWalkCancel => s.cancel_tiny_walkthrough(),
                                _ => unreachable!(),
                            }
                        }
                    }),
                    ControlId::BrowseFolder => {
                        let title = STATE.with(|c| {
                            c.try_borrow().ok().and_then(|b| b.as_ref().map(|s| format!("Select {} install folder", s.game.display_name())))
                                .unwrap_or_else(|| "Select ARK install folder".into())
                        });
                        crate::app_crash::pause_ui_watchdog(true);
                        let picked = pick_folder_dialog(hwnd, &title);
                        crate::app_crash::pause_ui_watchdog(false);
                        if let Some(chosen) = picked {
                            STATE.with(|c| {
                                if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                                    s.game_dir_override = Some(chosen);
                                    s.error_message = None;
                                    s.refresh_status_job(false);
                                }
                            });
                        }
                    }
                    ControlId::PerfAction => STATE.with(|c| {
                        if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()) {
                            s.toggle_module(PatchModule::Perf);
                        }
                    }),
                    ControlId::StreamAction => STATE.with(|c| {
                        if let Some(s) = c.try_borrow_mut().ok().as_mut().and_then(|b| b.as_mut()).filter(|s| s.status.stream_installed) {
                            s.toggle_module(PatchModule::Stream);
                        }
                    }),
                }
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_MOUSEWHEEL => {
            // Smooth pixel scrolling: ~54 logical px per notch (a high-res
            // tick below one notch still moves a little).
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
            let step = if delta == 0 {
                0
            } else if delta.unsigned_abs() >= 120 {
                (delta / 120) * 54
            } else {
                delta.signum() * 12
            };
            if step != 0 {
                let moved = STATE.with(|c| {
                    c.try_borrow_mut()
                        .ok()
                        .as_mut()
                        .and_then(|b| b.as_mut())
                        .is_some_and(|s| s.prompt.is_none() && s.lib.tab != 0 && s.scroll_by(-step))
                });
                if moved {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_KEYDOWN => {
            // List keys while no password prompt is open. Arrows move one
            // row, PageUp/PageDown one viewport, Home/End the extremes;
            // Enter opens the first visible mod; Tab/'/' focus search.
            let handled = STATE.with(|c| {
                let Ok(mut b) = c.try_borrow_mut() else { return false };
                let Some(st) = b.as_mut() else { return false };
                if st.prompt.is_some() || st.lib.tab == 0 {
                    return false;
                }
                match wparam {
                    VK_UP => st.scroll_by(-ROW_H),
                    VK_DOWN => st.scroll_by(ROW_H),
                    VK_PRIOR => st.scroll_by(-st.page_step()),
                    VK_NEXT => st.scroll_by(st.page_step()),
                    VK_HOME => st.scroll_to(0),
                    VK_END => st.scroll_to(i32::MAX),
                    VK_LEFT => st.scroll_by(-ROW_H * 5),
                    VK_RIGHT => st.scroll_by(ROW_H * 5),
                    VK_TAB | VK_OEM_2 if !st.lib.typing => {
                        st.lib.typing = true;
                        true
                    }
                    VK_RETURN if st.lib.tab == 2 && !st.lib.typing => {
                        if st.lib.detail.is_some() {
                            st.lib.detail = None;
                            true
                        } else if let Some(first) = st.lib.filtered_mods().first().copied() {
                            if st.lib.loading {
                                false
                            } else {
                                st.lib.detail = Some(first);
                                st.queue_mod_extras();
                                true
                            }
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            });
            if handled {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR => {
            // Read the clipboard before borrowing state (Ctrl+V = code 22).
            let paste = if wparam == 22 {
                read_clipboard_text(hwnd)
            } else {
                None
            };
            STATE.with(|c| {
                let Ok(mut c) = c.try_borrow_mut() else { return; };
                if let Some(st) = c
                    .as_mut()
                    .filter(|s| s.lib.typing && s.prompt.is_none() && s.busy_message.is_none())
                {
                    match wparam {
                        8 => {
                            st.lib.search.pop();
                            st.note_search_typed();
                        }
                        13 => {
                            // Enter runs the Workshop Steam search at once.
                            st.lib.typing = false;
                            st.lib.search_due = None;
                            st.lib.scroll_px = 0;
                            if st.lib.tab == 2 && !st.lib.local_only {
                                st.load_browser();
                            }
                        }
                        27 => {
                            st.lib.search.clear();
                            st.lib.typing = false;
                            st.lib.search_due = None;
                            st.lib.scroll_px = 0;
                            if st.lib.tab == 2 && !st.lib.local_only {
                                st.load_browser();
                            }
                        }
                        22 => {
                            if let Some(clip) = paste.as_deref() {
                                for ch in clip.chars() {
                                    if st.lib.search.chars().count() >= 100 {
                                        break;
                                    }
                                    st.lib.search.push(ch);
                                }
                                st.note_search_typed();
                            }
                        }
                        n if n >= 32 && st.lib.search.chars().count() < 100 => {
                            if let Some(ch) = char::from_u32(n as u32).filter(|ch| !ch.is_control()) {
                                st.lib.search.push(ch);
                                st.note_search_typed();
                            }
                        }
                        _ => {}
                    }
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                } else if let Some(st) = c.as_mut().filter(|s| s.prompt.is_some()) {
                    let launch = st.password_key(wparam as u32, paste.as_deref());
                    if launch {
                        st.join_prompt();
                    }
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                } else if let Some(st) = c.as_mut().filter(|s| s.lib.tab == 2 && !s.lib.typing) {
                    if wparam == 27 {
                        st.lib.detail = None;
                    } else if wparam == 13 {
                        if st.lib.detail.is_some() {
                            st.lib.detail = None;
                        } else if let Some(first) = st.lib.filtered_mods().first().copied() {
                            if !st.lib.loading {
                                st.lib.detail = Some(first);
                                st.queue_mod_extras();
                            }
                        }
                    }
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            });
            0
        }
        WM_PAINT => {
            crate::app_crash::ui_heartbeat();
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
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            STATE.with(|cell| {
                if let Ok(mut b) = cell.try_borrow_mut() {
                    if let Some(st) = b.as_mut() {
                    if dpi >= 96 { st.view_w = (w as i64 * 96 / dpi as i64) as i32; st.view_h = (h as i64 * 96 / dpi as i64) as i32; }
                    observe_ui_state(st);
                    if let Some(rgba) = render_window_into_dib(hdc, w, h, dpi, st) {
                        if let Some(path) = st.screenshot_path.clone() {
                            let _ = save_rgba_png(&path, w as u32, h as u32, &rgba);
                            st.screenshot_saved = true;
                            finish_screenshot = true;
                        }
                    }
                    }
                }
            });
            }));

            EndPaint(hwnd, &ps);
            if finish_screenshot {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            STATE.with(|c| {
                if let Ok(mut b) = c.try_borrow_mut() {
                    if let Some(st) = b.as_mut() {
                        st.lib.hwnd = 0;
                        super::paint::dispose_image_cache(&mut st.lib);
                    }
                }
            });
            crate::app_crash::stop_ui_watchdog();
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
            let state = AppState::new(args);
            if !is_screenshot {
                crate::diagnostics::spawn_background(state.current_config(), state.game); // idle until Home switch is on
            }
            if let Ok(mut b) = cell.try_borrow_mut() { *b = Some(state); }
        });

        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = wide("ArkPatcherMainWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0x000B, // CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS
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

        let style = WINDOW_STYLE;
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

//! `game screenshot`: capture the game window from OpenARK itself.
//!
//! The payload's HighResShot path never landed a file in the live run (Stage 24.6 #4), so
//! OpenARK grabs the pid's main window directly: `PrintWindow(PW_RENDERFULLCONTENT)` into a
//! compatible DC first, and if that yields a blank frame (DXGI flip-model windows such as
//! ShooterGame's often render black through PrintWindow) a `BitBlt` of the window's screen
//! rect as fallback. The result is encoded as PNG and verified on disk before reporting.
//! A game on another desktop of this window station (the accept rig starts ARK on a hidden
//! desktop) is found with `EnumDesktopWindows`; PrintWindow renders it there too (Stage 75).
//!
//! OpenARK's own overlays (the Tiny loading panel and strip, the mod panel) are separate
//! layered windows of the same process, so a grab of the game window alone never showed them
//! (Dec 14 2026: Jon's screenshot had the panel, the agents' had none). Each visible layered
//! window of the pid over the game is grabbed with its alpha and composited on top.

use std::path::Path;

/// Capture `pid`'s main window to `dest` (PNG). Returns the one-line result text.
pub(super) fn capture(pid: u32, dest: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        win::capture(pid, dest)
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, dest);
        Err("Game screenshots need Windows.".into())
    }
}

/// BGRA (DIB order, top-down) -> RGBA8 for the PNG encoder.
fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    rgba
}

/// Source-over of a premultiplied BGRA layer (a layered window's pixels) onto an RGBA frame
/// `fw` wide, the layer's top-left at `(ox, oy)` frame pixels; what falls outside is dropped.
fn composite_layer(frame: &mut [u8], fw: usize, layer: &[u8], lw: usize, ox: i64, oy: i64) {
    let fh = frame.len() / 4 / fw.max(1);
    for (y, row) in layer.chunks_exact(lw * 4).enumerate() {
        let fy = oy + y as i64;
        if fy < 0 || fy >= fh as i64 {
            continue;
        }
        for (x, s) in row.chunks_exact(4).enumerate() {
            let (fx, a) = (ox + x as i64, s[3] as u32);
            if a == 0 || fx < 0 || fx >= fw as i64 {
                continue;
            }
            let d = &mut frame[(fy as usize * fw + fx as usize) * 4..][..3];
            for (i, si) in [(0, 2), (1, 1), (2, 0)] {
                d[i] = (s[si] as u32 + d[i] as u32 * (255 - a) / 255).min(255) as u8;
            }
        }
    }
}

/// True when every pixel is black — the PrintWindow failure mode for DXGI windows.
fn is_blank_rgba(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
}

/// The frame to save: the first non-blank of PrintWindow/BitBlt, else nothing. A blank
/// frame is never saved as a successful screenshot (the first grab right after a world
/// load comes back black while the game is still presenting its first real frame).
fn pick_capture(printed: Option<Vec<u8>>, fallback: Option<Vec<u8>>) -> Option<Vec<u8>> {
    match (printed, fallback) {
        (Some(rgba), _) if !is_blank_rgba(&rgba) => Some(rgba),
        (_, Some(rgba)) if !is_blank_rgba(&rgba) => Some(rgba),
        _ => None,
    }
}

/// Encode RGBA8 pixels as a PNG (same writer shape as the GUI screenshot export).
fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| format!("PNG header failed: {e}"))?;
    writer.write_image_data(rgba).map_err(|e| format!("PNG write failed: {e}"))?;
    drop(writer);
    Ok(out)
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HGDIOBJ, SRCCOPY,
    };

    // Not bound in windows-sys 0.59's enabled modules; declare it directly (user32).
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: HWND, hdc: HDC, flags: u32) -> i32;
    }
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, EnumDesktopWindows, EnumDesktopsW, GetProcessWindowStation, OpenDesktopW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, WS_EX_LAYERED,
    };
    /// `DESKTOP_READOBJECTS | DESKTOP_ENUMERATE`.
    const DESKTOP_READ_ENUM: u32 = 0x0001 | 0x0040;

    const PW_RENDERFULLCONTENT: u32 = 2;

    struct WindowSearch {
        pid: u32,
        best: Option<(HWND, u64)>,
    }

    // EnumWindows runs the callback synchronously on this thread, so the search
    // state can live in a thread-local instead of a pointer round-trip.
    thread_local! {
        static WINDOW_SEARCH: std::cell::RefCell<Option<WindowSearch>> = const { std::cell::RefCell::new(None) };
    }

    unsafe extern "system" fn each_window(hwnd: HWND, _lp: LPARAM) -> i32 {
        WINDOW_SEARCH.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(search) = guard.as_mut() else { return 1 };
            let mut owner = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
            if owner != search.pid || unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                return 1;
            }
            let (w, h) = ((rect.right - rect.left).max(0) as u64, (rect.bottom - rect.top).max(0) as u64);
            if w < 200 || h < 150 {
                return 1;
            }
            let area = w * h;
            if search.best.is_none_or(|(_, a)| area > a) {
                search.best = Some((hwnd, area));
            }
            1
        })
    }

    thread_local! {
        /// `(pid, layered windows of it, top of the z-order first)` while collecting overlays.
        static OVERLAYS: std::cell::RefCell<(u32, Vec<HWND>)> = const { std::cell::RefCell::new((0, Vec::new())) };
    }

    unsafe extern "system" fn each_overlay(hwnd: HWND, _lp: LPARAM) -> i32 {
        OVERLAYS.with(|cell| {
            let mut o = cell.borrow_mut();
            let mut owner = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
            let layered = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_LAYERED != 0;
            if owner == o.0 && layered && unsafe { IsWindowVisible(hwnd) } != 0 {
                o.1.push(hwnd);
            }
            1
        })
    }

    /// The pid's visible layered windows (OpenARK's overlays) on the game's desktop (`desk`
    /// open, else this one).
    fn overlay_windows(pid: u32, desk: Option<&OpenDesktop>) -> Vec<HWND> {
        OVERLAYS.with(|cell| *cell.borrow_mut() = (pid, Vec::new()));
        match desk {
            Some(d) => unsafe { EnumDesktopWindows(d.0, Some(each_overlay), 0) },
            None => unsafe { EnumWindows(Some(each_overlay), 0) },
        };
        OVERLAYS.with(|cell| std::mem::take(&mut cell.borrow_mut().1))
    }

    /// Composites the pid's overlays over `rgba` (the frame of `frame_rect`), bottom-most first.
    fn add_overlays(pid: u32, game: HWND, desk: Option<&OpenDesktop>, frame_rect: RECT, rgba: &mut [u8]) -> usize {
        let fw = (frame_rect.right - frame_rect.left) as usize;
        let mut n = 0;
        for hwnd in overlay_windows(pid, desk).into_iter().rev().filter(|&h| h != game) {
            let Ok((w, h, r)) = window_dims(hwnd) else { continue };
            if w <= 0 || h <= 0 || r.right <= frame_rect.left || r.left >= frame_rect.right || r.bottom <= frame_rect.top || r.top >= frame_rect.bottom {
                continue;
            }
            if let Some(bgra) = unsafe { grab_bgra(hwnd, w, h, r, true) } {
                super::composite_layer(rgba, fw, &bgra, w as usize, (r.left - frame_rect.left) as i64, (r.top - frame_rect.top) as i64);
                n += 1;
            }
        }
        n
    }

    thread_local! {
        static DESKTOP_NAMES: std::cell::RefCell<Vec<Vec<u16>>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "system" fn each_desktop(name: *const u16, _lp: LPARAM) -> i32 {
        let len = (0..256).take_while(|&i| unsafe { *name.add(i) } != 0).count();
        let mut w: Vec<u16> = unsafe { std::slice::from_raw_parts(name, len) }.to_vec();
        w.push(0);
        DESKTOP_NAMES.with(|d| d.borrow_mut().push(w));
        1
    }

    /// A desktop handle kept open while its window is read: once the handle closes, this
    /// process can no longer use that desktop's HWND (`GetWindowRect` fails with "invalid
    /// window handle", seen on rig-2, 2026-12-14).
    struct OpenDesktop(windows_sys::Win32::System::StationsAndDesktops::HDESK);

    impl Drop for OpenDesktop {
        fn drop(&mut self) {
            unsafe { CloseDesktop(self.0) };
        }
    }

    /// The pid's largest visible top-level window (the game surface, not a helper window): on
    /// this desktop, else on any other desktop of the window station (that desktop stays open
    /// as long as the returned guard lives).
    fn main_window(pid: u32) -> Option<(HWND, Option<OpenDesktop>)> {
        WINDOW_SEARCH.with(|cell| *cell.borrow_mut() = Some(WindowSearch { pid, best: None }));
        unsafe { EnumWindows(Some(each_window), 0) };
        if let Some(hwnd) = WINDOW_SEARCH.with(|cell| cell.borrow_mut().take()).and_then(|s| s.best.map(|(hwnd, _)| hwnd)) {
            return Some((hwnd, None));
        }
        DESKTOP_NAMES.with(|d| d.borrow_mut().clear());
        unsafe { EnumDesktopsW(GetProcessWindowStation(), Some(each_desktop), 0) };
        for name in DESKTOP_NAMES.with(|d| std::mem::take(&mut *d.borrow_mut())) {
            let desk = unsafe { OpenDesktopW(name.as_ptr(), 0, 0, DESKTOP_READ_ENUM) };
            if desk.is_null() {
                continue;
            }
            let desk = OpenDesktop(desk);
            WINDOW_SEARCH.with(|cell| *cell.borrow_mut() = Some(WindowSearch { pid, best: None }));
            unsafe { EnumDesktopWindows(desk.0, Some(each_window), 0) };
            if let Some(hwnd) = WINDOW_SEARCH.with(|cell| cell.borrow_mut().take()).and_then(|s| s.best.map(|(hwnd, _)| hwnd)) {
                return Some((hwnd, Some(desk)));
            }
        }
        None
    }

    fn window_dims(hwnd: HWND) -> Result<(i32, i32, RECT), String> {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return Err(format!(
                "Could not read the game window size (error {}).",
                std::io::Error::last_os_error()
            ));
        }
        Ok((rect.right - rect.left, rect.bottom - rect.top, rect))
    }

    /// One capture attempt as opaque RGBA (see [`grab_bgra`]).
    unsafe fn grab(hwnd: HWND, width: i32, height: i32, screen_rect: RECT, print_window: bool) -> Option<Vec<u8>> {
        unsafe { grab_bgra(hwnd, width, height, screen_rect, print_window) }.map(|bgra| bgra_to_rgba(&bgra))
    }

    /// One capture attempt into a fresh top-down DIB, raw BGRA with the window's alpha:
    /// `print_window` renders the window off-screen; otherwise BitBlt copies the window's
    /// current screen pixels.
    unsafe fn grab_bgra(hwnd: HWND, width: i32, height: i32, screen_rect: RECT, print_window: bool) -> Option<Vec<u8>> {
        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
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
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if dib.is_null() || bits.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return None;
            }
            let old = SelectObject(mem_dc, dib as HGDIOBJ);
            let ok = if print_window {
                PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0
            } else {
                BitBlt(mem_dc, 0, 0, width, height, screen_dc, screen_rect.left, screen_rect.top, SRCCOPY) != 0
            };
            let rgba = if ok && !bits.is_null() {
                Some(std::slice::from_raw_parts(bits.cast::<u8>(), (width as usize) * (height as usize) * 4).to_vec())
            } else {
                None
            };
            SelectObject(mem_dc, old);
            DeleteObject(dib as HGDIOBJ);
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            rgba
        }
    }

    pub(super) fn capture(pid: u32, dest: &Path) -> Result<String, String> {
        let (hwnd, desktop) = main_window(pid).ok_or_else(|| {
            format!("Found no visible game window for pid {pid}. Is ARK running and not minimized?")
        })?;
        let (width, height, rect) = window_dims(hwnd)?;
        if width <= 0 || height <= 0 {
            return Err(format!("The game window for pid {pid} has no size to capture."));
        }
        let (w, h) = (width as u32, height as u32);

        let printed = unsafe { grab(hwnd, width, height, rect, true) };
        // PrintWindow failed or came back black: copy the on-screen pixels, but only for a
        // window on this desktop. A hidden desktop (the accept rig) is never on screen, so a
        // screen copy there is whatever the player has open (Dec 14 2026: it caught Jon's
        // desktop and Task Manager under the rig's strip).
        let fallback = if desktop.is_none() { unsafe { grab(hwnd, width, height, rect, false) } } else { None };
        let mut rgba = pick_capture(printed, fallback).ok_or_else(|| {
            "Capturing the game window produced a blank image (the world may still be loading its first presented frame; retry in a few seconds)."
                .to_string()
        })?;
        let overlays = add_overlays(pid, hwnd, desktop.as_ref(), rect, &mut rgba);

        let png = encode_png(w, h, &rgba)?;
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
            }
        }
        std::fs::write(dest, &png).map_err(|e| format!("Failed writing {}: {e}", dest.display()))?;
        let meta = std::fs::metadata(dest).map_err(|e| format!("Failed verifying {}: {e}", dest.display()))?;
        if meta.len() <= 8 {
            return Err(format!("Screenshot {} is empty.", dest.display()));
        }
        Ok(format!("{} ({w}x{h}, {} bytes, {overlays} OpenARK overlay(s))", dest.display(), meta.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::{bgra_to_rgba, composite_layer, encode_png, is_blank_rgba, pick_capture};

    #[test]
    fn overlay_layers_composite_premultiplied_and_clip_to_the_frame() {
        // 3x1 grey frame; a 2x1 layer (opaque red BGRA, half-alpha white premultiplied) at x=2.
        let mut frame = vec![100, 100, 100, 255].repeat(3);
        let layer = [0, 0, 255, 255, 128, 128, 128, 128];
        composite_layer(&mut frame, 3, &layer, 2, 2, 0);
        assert_eq!(&frame[..8], &[100, 100, 100, 255, 100, 100, 100, 255], "left of the layer untouched");
        assert_eq!(&frame[8..], &[255, 0, 0, 255], "opaque red lands at x=2, the rest is clipped");
        let mut f2 = vec![100, 100, 100, 255];
        composite_layer(&mut f2, 1, &layer, 2, -1, 0);
        assert_eq!(f2, vec![177, 177, 177, 255], "128 + 100 * 127/255");
        let mut f3 = vec![100, 100, 100, 255];
        composite_layer(&mut f3, 1, &[9, 9, 9, 0], 1, 0, 0);
        assert_eq!(f3, vec![100, 100, 100, 255], "fully transparent pixels change nothing");
    }

    #[test]
    fn bgra_swaps_to_rgba_with_opaque_alpha() {
        assert_eq!(bgra_to_rgba(&[10, 20, 30, 0, 40, 50, 60, 128]), vec![30, 20, 10, 255, 60, 50, 40, 255]);
        assert!(bgra_to_rgba(&[]).is_empty());
    }

    #[test]
    fn blank_detection_ignores_alpha() {
        assert!(is_blank_rgba(&[0, 0, 0, 0, 0, 0, 0, 255]));
        assert!(!is_blank_rgba(&[0, 0, 0, 255, 1, 0, 0, 255]));
        assert!(is_blank_rgba(&[]));
    }

    #[test]
    fn blank_frames_are_never_picked_as_a_capture() {
        let blank = vec![0, 0, 0, 255];
        let frame = vec![10, 20, 30, 255];
        // Both blank (first grab after load): nothing to save, caller retries.
        assert_eq!(pick_capture(Some(blank.clone()), Some(blank.clone())), None);
        assert_eq!(pick_capture(None, None), None);
        assert_eq!(pick_capture(Some(blank.clone()), None), None);
        // A real frame from either path wins over a blank from the other.
        assert_eq!(pick_capture(Some(blank), Some(frame.clone())), Some(frame.clone()));
        assert_eq!(pick_capture(Some(frame.clone()), None), Some(frame));
    }

    #[test]
    fn png_encoding_has_signature_and_ihdr_dims() {
        let rgba = vec![255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255];
        let png = encode_png(2, 2, &rgba).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        assert!(png.len() > 40);
    }
}

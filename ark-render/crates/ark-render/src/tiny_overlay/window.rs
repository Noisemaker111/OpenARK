//! The Tiny panel's own Win32 thread: a layered, click-through, never-activating popup
//! centred over the game window (same pattern as `join_overlay`, its own code so that
//! module stays untouched). Painted into a premultiplied BGRA DIB; text via GDI on a scratch
//! DIB whose coverage becomes alpha. 20 Hz while visible, 5 Hz while hidden.

use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use super::{STAGE_LABELS, View, bar_captions, fmt_duration};
use crate::ue::wide;

const BASE_W: i32 = 640;
const BASE_H: i32 = 240;

// OpenARK palette (installer `gui/paint.rs`): 0xRRGGBB.
const BG: u32 = 0x09171e;
const BORDER: u32 = 0x2b4d59;
const TRACK: u32 = 0x173640;
const INK: u32 = 0xedf8fa;
const MUTED: u32 = 0xa7bfc7;
const DIM: u32 = 0x6f8f99;
const CYAN: u32 = 0x61ecf3;
const CYAN_DONE: u32 = 0x3a9ea6;
const LINE: u32 = 0x223b46;

static STARTED: AtomicBool = AtomicBool::new(false);
static STOP_EVENT: AtomicUsize = AtomicUsize::new(0);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

pub(super) fn ensure_thread() {
    if crate::host::is_deactivated() || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if ev.is_null() {
        STARTED.store(false, Ordering::Release);
        return;
    }
    STOP_EVENT.store(ev.expose_provenance(), Ordering::Release);
    let ev_val = ev.expose_provenance();
    match std::thread::Builder::new().name("ark-tiny-overlay".into()).spawn(move || thread_main(std::ptr::with_exposed_provenance_mut(ev_val))) {
        Ok(h) => {
            if let Ok(mut g) = THREAD.lock() {
                *g = Some(h);
            }
            crate::log("tiny_overlay: loading panel thread started");
        }
        Err(_) => {
            unsafe { CloseHandle(ev) };
            STOP_EVENT.store(0, Ordering::Release);
            STARTED.store(false, Ordering::Release);
        }
    }
}

pub(super) fn stop_thread() {
    let ev: *mut c_void = std::ptr::with_exposed_provenance_mut(STOP_EVENT.load(Ordering::Acquire));
    if !ev.is_null() {
        unsafe { SetEvent(ev) };
    }
    if let Some(h) = THREAD.lock().ok().and_then(|mut g| g.take()) {
        let _ = h.join();
    }
    let ev: *mut c_void = std::ptr::with_exposed_provenance_mut(STOP_EVENT.swap(0, Ordering::AcqRel));
    if !ev.is_null() {
        unsafe { CloseHandle(ev) };
    }
    STARTED.store(false, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Win32 FFI (kept local, mirrors join_overlay)
// ---------------------------------------------------------------------------

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: *mut c_void,
    h_icon: *mut c_void,
    h_cursor: *mut c_void,
    hbr_background: *mut c_void,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: *mut c_void,
}
#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}
#[repr(C)]
struct Size {
    cx: i32,
    cy: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
}
#[repr(C)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}
#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}
#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(sec: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn SetEvent(h: *mut c_void) -> i32;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn UnregisterClassW(class_name: *const u16, hinst: *mut c_void) -> i32;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        hinst: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn DestroyWindow(hwnd: *mut c_void) -> i32;
    fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
    fn SetWindowPos(hwnd: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn MsgWaitForMultipleObjects(count: u32, handles: *const *mut c_void, wait_all: i32, ms: u32, wake_mask: u32) -> u32;
    fn UpdateLayeredWindow(
        hwnd: *mut c_void,
        hdc_dst: *mut c_void,
        ppt_dst: *const Point,
        psize: *const Size,
        hdc_src: *mut c_void,
        ppt_src: *const Point,
        cr_key: u32,
        pblend: *const BlendFunction,
        dw_flags: u32,
    ) -> i32;
    fn DrawTextW(hdc: *mut c_void, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    fn GetClassNameW(hwnd: *mut c_void, buf: *mut u16, max: i32) -> i32;
    fn IsWindow(hwnd: *mut c_void) -> i32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(hdc: *mut c_void, pbmi: *const BitmapInfo, usage: u32, bits: *mut *mut c_void, section: *mut c_void, offset: u32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
    fn DeleteObject(obj: *mut c_void) -> i32;
    fn CreateFontW(
        height: i32,
        width: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn GdiFlush() -> i32;
}

unsafe extern "system" fn wnd_proc(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize {
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const MA_NOACTIVATE: isize = 3;
    if msg == WM_MOUSEACTIVATE {
        return MA_NOACTIVATE;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

// ---------------------------------------------------------------------------
// Game window tracking
// ---------------------------------------------------------------------------

fn class_name(hwnd: *mut c_void) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Screen rect of the game window, or `None` when another app is in front or the game is
/// minimised. A busy game thread (blocking map load) gets a DWM "Ghost" stand-in window:
/// that counts as the game.
fn game_rect(cached: &mut usize, own: *mut c_void) -> Option<Rect> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() || fg == own {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    let hwnd = if pid == std::process::id() {
        *cached = fg as usize;
        fg
    } else if class_name(fg) == "Ghost" && *cached != 0 {
        fg
    } else {
        return None;
    };
    if unsafe { IsWindow(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd, &mut r) } == 0 || r.right - r.left < 200 || r.bottom - r.top < 150 {
        return None;
    }
    Some(r)
}

// ---------------------------------------------------------------------------
// Surfaces and painting
// ---------------------------------------------------------------------------

struct Dib {
    dc: *mut c_void,
    bmp: *mut c_void,
    old: *mut c_void,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if dc.is_null() {
            return None;
        }
        let bmi = BitmapInfo {
            header: BitmapInfoHeader {
            bi_size: 40,
            bi_width: w,
            bi_height: -h,
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
            },
            colors: [0],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = unsafe { CreateDIBSection(dc, &bmi, 0, &mut bits, std::ptr::null_mut(), 0) };
        if bmp.is_null() || bits.is_null() {
            unsafe {
                if !bmp.is_null() {
                    DeleteObject(bmp);
                }
                DeleteDC(dc);
            }
            return None;
        }
        let old = unsafe { SelectObject(dc, bmp) };
        Some(Self { dc, bmp, old, bits: bits.cast(), w, h })
    }

    fn px(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

fn rgb(c: u32) -> (u32, u32, u32) {
    ((c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF)
}

/// Source-over of colour `c` at coverage `a` (0..=255) onto a premultiplied BGRA pixel.
#[inline]
fn over(dst: u32, c: u32, a: u32) -> u32 {
    if a == 0 {
        return dst;
    }
    let (r, g, b) = rgb(c);
    let inv = 255 - a;
    let ch = |s: u32, d: u32| (s * a + d * inv + 127) / 255;
    let (da, dr, dg, db) = (dst >> 24, (dst >> 16) & 0xFF, (dst >> 8) & 0xFF, dst & 0xFF);
    (ch(255, da) << 24) | (ch(r, dr) << 16) | (ch(g, dg) << 8) | ch(b, db)
}

/// Anti-aliased rounded rectangle.
fn round_rect(d: &mut Dib, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32, a: u32) {
    let (bw, bh) = (d.w, d.h);
    let buf = d.px();
    let r = r.min(w / 2.0).min(h / 2.0);
    for py in (y.floor() as i32).max(0)..((y + h).ceil() as i32).min(bh) {
        for px in (x.floor() as i32).max(0)..((x + w).ceil() as i32).min(bw) {
            let cov = (0.5 - rounded_box_sdf(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, r)).clamp(0.0, 1.0);
            let ca = (cov * a as f32) as u32;
            let i = (py * bw + px) as usize;
            buf[i] = over(buf[i], c, ca);
        }
    }
}

/// Signed distance from `(px, py)` to a rounded box (negative inside).
fn rounded_box_sdf(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let (hx, hy) = (w / 2.0, h / 2.0);
    let qx = (px - (x + hx)).abs() - (hx - r);
    let qy = (py - (y + hy)).abs() - (hy - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

fn circle(d: &mut Dib, cx: f32, cy: f32, rad: f32, c: u32, a: u32) {
    round_rect(d, cx - rad, cy - rad, rad * 2.0, rad * 2.0, rad, c, a);
}

struct Fonts {
    title: *mut c_void,
    body: *mut c_void,
    body_bold: *mut c_void,
    small: *mut c_void,
    caps: *mut c_void,
}

impl Fonts {
    fn new(s: f32) -> Self {
        let face = wide("Segoe UI");
        let f = |px: f32, weight: i32| unsafe { CreateFontW(-(px * s).round() as i32, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 4, 0, face.as_ptr()) };
        Self { title: f(26.0, 600), body: f(15.0, 400), body_bold: f(14.0, 600), small: f(13.0, 400), caps: f(12.0, 700) }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.title, self.body, self.body_bold, self.small, self.caps] {
            if !f.is_null() {
                unsafe { DeleteObject(f) };
            }
        }
    }
}

const DT_CENTER: u32 = 0x0001;
const DT_RIGHT: u32 = 0x0002;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_NOPREFIX: u32 = 0x0800;
const DT_PATH_ELLIPSIS: u32 = 0x4000;
const DT_END_ELLIPSIS: u32 = 0x8000;
const LEFT: u32 = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
const RIGHT: u32 = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_RIGHT;
const CENTER: u32 = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CENTER | DT_END_ELLIPSIS;

struct Painter {
    scale: f32,
    surface: Dib,
    scratch: Dib,
    fonts: Fonts,
}

impl Painter {
    fn new(scale: f32) -> Option<Self> {
        let (w, h) = ((BASE_W as f32 * scale) as i32, (BASE_H as f32 * scale) as i32);
        Some(Self { scale, surface: Dib::new(w, h)?, scratch: Dib::new(w, h)?, fonts: Fonts::new(scale) })
    }

    fn s(&self, v: f32) -> f32 {
        v * self.scale
    }

    fn rect(&self, l: f32, t: f32, r: f32, b: f32) -> Rect {
        Rect { left: self.s(l) as i32, top: self.s(t) as i32, right: self.s(r) as i32, bottom: self.s(b) as i32 }
    }

    /// GDI text into the scratch DIB (white on black), coverage composited in colour `c`.
    fn text(&mut self, font: *mut c_void, s: &str, rect: Rect, flags: u32, c: u32) {
        if s.is_empty() || font.is_null() {
            return;
        }
        let (w, h) = (self.surface.w, self.surface.h);
        let (x0, x1, y0, y1) = (rect.left.clamp(0, w), rect.right.clamp(0, w), rect.top.clamp(0, h), rect.bottom.clamp(0, h));
        {
            let sc = self.scratch.px();
            for y in y0..y1 {
                sc[(y * w + x0) as usize..(y * w + x1) as usize].fill(0);
            }
        }
        let ws = wide(s);
        let mut r = rect;
        unsafe {
            let old = SelectObject(self.scratch.dc, font);
            SetBkMode(self.scratch.dc, 1);
            SetTextColor(self.scratch.dc, 0x00FF_FFFF);
            DrawTextW(self.scratch.dc, ws.as_ptr(), ws.len().saturating_sub(1) as i32, &mut r, flags);
            SelectObject(self.scratch.dc, old);
            GdiFlush();
        }
        let src: Vec<u32> = self.scratch.px().to_vec();
        let dst = self.surface.px();
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * w + x) as usize;
                let p = src[i];
                let a = ((p >> 16) & 0xFF).max((p >> 8) & 0xFF).max(p & 0xFF);
                dst[i] = over(dst[i], c, a);
            }
        }
    }

    fn paint(&mut self, v: &View, anim_ms: u64) {
        let (w, h) = (BASE_W as f32, BASE_H as f32);
        let sc = self.scale;
        self.surface.px().fill(0);
        // Panel: border ring, then surface; a cyan hairline across the top.
        round_rect(&mut self.surface, 0.0, 0.0, w * sc, h * sc, 16.0 * sc, BORDER, 250);
        round_rect(&mut self.surface, sc, sc, (w - 2.0) * sc, (h - 2.0) * sc, 15.0 * sc, BG, 246);
        round_rect(&mut self.surface, 28.0 * sc, sc, (w - 56.0) * sc, 2.0 * sc, sc, CYAN, 170);

        let f = (self.fonts.caps, self.fonts.small, self.fonts.body, self.fonts.body_bold, self.fonts.title);
        self.text(f.0, "TINY STREAMING  ·  FROM STEAM", self.rect(28.0, 16.0, 420.0, 38.0), LEFT, CYAN);
        self.text(f.1, &fmt_duration(v.elapsed_s), self.rect(480.0, 16.0, w - 28.0, 38.0), RIGHT, MUTED);

        // Stage row: four dots joined by lines, labels underneath.
        let col = (w - 56.0) / 4.0;
        let dot_y = 60.0;
        for i in 0..4 {
            let cx = 28.0 + col * i as f32 + col / 2.0;
            if i < 3 {
                let done = i < v.stage_index;
                let c = if done { CYAN_DONE } else { LINE };
                round_rect(&mut self.surface, (cx + 10.0) * sc, (dot_y - 1.0) * sc, (col - 20.0) * sc, 2.0 * sc, sc, c, 255);
            }
            let (dot, label_c, font) = match i.cmp(&v.stage_index) {
                std::cmp::Ordering::Less => (CYAN_DONE, MUTED, f.1),
                std::cmp::Ordering::Equal => (CYAN, INK, f.3),
                std::cmp::Ordering::Greater => (LINE, DIM, f.1),
            };
            if i == v.stage_index && !v.finished {
                let pulse = 0.5 + 0.5 * ((anim_ms % 1600) as f32 / 1600.0 * std::f32::consts::TAU).sin();
                circle(&mut self.surface, cx * sc, dot_y * sc, 10.0 * sc, CYAN, (40.0 + 50.0 * pulse) as u32);
            }
            circle(&mut self.surface, cx * sc, dot_y * sc, 6.0 * sc, dot, 255);
            if i > v.stage_index {
                circle(&mut self.surface, cx * sc, dot_y * sc, 4.0 * sc, BG, 255);
            }
            let label = match (i, &v.map_name) {
                (2, Some(m)) => format!("Loading {m}"),
                _ => STAGE_LABELS[i].to_string(),
            };
            let r = self.rect(cx - col / 2.0 + 2.0, dot_y + 12.0, cx + col / 2.0 - 2.0, dot_y + 32.0);
            self.text(font, &label, r, CENTER, label_c);
        }

        // Title and the big bar.
        self.text(f.4, &v.title, self.rect(28.0, 104.0, w - 28.0, 140.0), LEFT, INK);
        let (bx, by, bw, bh) = (28.0, 148.0, w - 56.0, 14.0);
        round_rect(&mut self.surface, bx * sc, by * sc, bw * sc, bh * sc, 7.0 * sc, TRACK, 255);
        match v.progress.frac {
            Some(fr) => {
                let fw = (bw * fr.clamp(0.0, 1.0)).max(bh);
                round_rect(&mut self.surface, bx * sc, by * sc, fw * sc, bh * sc, 7.0 * sc, CYAN, 255);
                if !v.finished {
                    // A soft highlight sweeping across the filled part.
                    let t = (anim_ms % 1800) as f32 / 1800.0;
                    let hx = bx + (fw + 60.0) * t - 60.0;
                    let x0 = hx.max(bx);
                    let x1 = (hx + 60.0).min(bx + fw);
                    if x1 > x0 {
                        round_rect(&mut self.surface, x0 * sc, by * sc, (x1 - x0) * sc, bh * sc, 7.0 * sc, 0xffffff, 60);
                    }
                }
            }
            None => {
                // Indeterminate: a segment gliding back and forth.
                let seg = bw * 0.24;
                let t = (anim_ms % 2400) as f32 / 2400.0;
                let e = 0.5 - 0.5 * (t * std::f32::consts::TAU).cos();
                let x = bx + (bw - seg) * e;
                round_rect(&mut self.surface, x * sc, by * sc, seg * sc, bh * sc, 7.0 * sc, CYAN, 255);
            }
        }
        let (left, right) = bar_captions(&v.progress, v.finished);
        self.text(f.2, &left, self.rect(28.0, 168.0, 380.0, 190.0), LEFT, INK);
        self.text(f.2, &right, self.rect(340.0, 168.0, w - 28.0, 190.0), RIGHT, MUTED);

        // What's being fetched, and where it came from.
        round_rect(&mut self.surface, 28.0 * sc, 200.0 * sc, (w - 56.0) * sc, sc, 0.0, LINE, 255);
        let now = match &v.now_path {
            Some(p) => format!("Now  {p}"),
            None if v.finished => "Ready".to_string(),
            None => "Waiting for the game…".to_string(),
        };
        self.text(f.1, &now, self.rect(28.0, 208.0, 420.0, 228.0), LEFT | DT_PATH_ELLIPSIS, MUTED);
        if let Some(share) = v.progress.steam_share {
            let pct = (share * 100.0).round() as u32;
            let s = format!("Steam {pct}%  ·  cache {}%", 100 - pct.min(100));
            self.text(f.1, &s, self.rect(420.0, 208.0, w - 28.0, 228.0), RIGHT, DIM);
        }
    }
}

fn scale_for(win_h: i32) -> f32 {
    ((win_h as f32 / 1080.0) * 10.0).round().clamp(8.0, 16.0) / 10.0
}

fn thread_main(stop: *mut c_void) {
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const HWND_TOPMOST: *mut c_void = std::ptr::without_provenance_mut(usize::MAX);
    const ULW_ALPHA: u32 = 2;
    const QS_ALLINPUT: u32 = 0x04FF;
    const PM_REMOVE: u32 = 1;

    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class_w = wide(&format!("ArkTinyOverlayV1_{}", crate::host::payload_version()));
    let title_w = wide("ARK Tiny loading");
    let wc = WndClassExW {
        cb_size: std::mem::size_of::<WndClassExW>() as u32,
        style: 0,
        lpfn_wnd_proc: wnd_proc,
        cb_cls_extra: 0,
        cb_wnd_extra: 0,
        h_instance: hinst,
        h_icon: std::ptr::null_mut(),
        h_cursor: std::ptr::null_mut(),
        hbr_background: std::ptr::null_mut(),
        lpsz_menu_name: std::ptr::null(),
        lpsz_class_name: class_w.as_ptr(),
        h_icon_sm: std::ptr::null_mut(),
    };
    if unsafe { RegisterClassExW(&wc) } == 0 {
        crate::log("tiny_overlay: RegisterClassExW failed");
        return;
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP,
            0,
            0,
            BASE_W,
            BASE_H,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        unsafe { UnregisterClassW(class_w.as_ptr(), hinst) };
        return;
    }

    let mut painter: Option<Painter> = None;
    let mut visible = false;
    let mut game: usize = 0;
    let t0 = std::time::Instant::now();
    loop {
        let wait = unsafe { MsgWaitForMultipleObjects(1, &stop, 0, if visible { 50 } else { 200 }, QS_ALLINPUT) };
        if wait == 0 || crate::host::is_deactivated() {
            break;
        }
        let mut msg: Msg = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let view = super::poll(crate::diag::elapsed_ms());
        let rect = game_rect(&mut game, hwnd);
        let (Some(v), Some(r)) = (view, rect) else {
            if visible {
                unsafe { ShowWindow(hwnd, SW_HIDE) };
                visible = false;
            }
            continue;
        };
        let (gw, gh) = (r.right - r.left, r.bottom - r.top);
        let mut scale = scale_for(gh);
        while BASE_W as f32 * scale > gw as f32 - 16.0 && scale > 0.5 {
            scale -= 0.1;
        }
        if painter.as_ref().is_none_or(|p| (p.scale - scale).abs() > 0.01) {
            painter = Painter::new(scale);
        }
        let Some(p) = painter.as_mut() else { continue };
        p.paint(&v, t0.elapsed().as_millis() as u64);
        let (pw, ph) = (p.surface.w, p.surface.h);
        let x = r.left + (gw - pw) / 2;
        let y = r.top + ((gh - ph) as f32 * 0.55) as i32;
        let blend = BlendFunction { blend_op: 0, blend_flags: 0, source_constant_alpha: (v.alpha * 255.0) as u8, alpha_format: 1 };
        unsafe {
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &Point { x, y }, &Size { cx: pw, cy: ph }, p.surface.dc, &Point { x: 0, y: 0 }, 0, &blend, ULW_ALPHA);
            SetWindowPos(hwnd, HWND_TOPMOST, x, y, pw, ph, SWP_NOACTIVATE | SWP_NOSIZE);
            if !visible {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                visible = true;
            }
        }
    }
    drop(painter);
    unsafe {
        DestroyWindow(hwnd);
        UnregisterClassW(class_w.as_ptr(), hinst);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn panel_scales_with_window_height() {
        assert_eq!(super::scale_for(1080), 1.0);
        assert_eq!(super::scale_for(2160), 1.6);
        assert_eq!(super::scale_for(600), 0.8);
        assert_eq!(super::scale_for(1440), 1.3);
    }

    #[test]
    fn rounded_box_sdf_inside_edge_and_corner() {
        let d = |px, py| super::rounded_box_sdf(px, py, 0.0, 0.0, 100.0, 20.0, 0.0);
        assert!(d(50.0, 10.0) < -9.0);
        assert!((d(0.5, 10.0) + 0.5).abs() < 1e-4, "half a pixel inside a square edge");
        let c = |px, py| super::rounded_box_sdf(px, py, 0.0, 0.0, 100.0, 20.0, 10.0);
        assert!(c(0.5, 0.5) > 0.0, "rounded corner pixel is outside");
        assert!(c(50.0, 0.5) < 0.0);
    }

    #[test]
    fn over_is_premultiplied_source_over() {
        assert_eq!(super::over(0, 0xffffff, 255), 0xffff_ffff);
        assert_eq!(super::over(0xff00_0000, 0xffffff, 0), 0xff00_0000);
        let half = super::over(0, 0xffffff, 128);
        assert_eq!(half >> 24, 128);
        assert_eq!((half >> 16) & 0xff, 128);
    }
}

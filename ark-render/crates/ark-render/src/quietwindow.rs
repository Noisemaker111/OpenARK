//! `-arkhidden`: the game's window never shows or takes focus, so test runs can go while
//! the owner plays something else. Patches the exe's user32 imports (show, activate, focus);
//! Slate still thinks its window is visible, so the game keeps rendering and ticking.
//!
//! `ARK_1080P_SCREEN=1`: the game is told its screen is 1920x1080. With the real monitor asleep Windows
//! reports a 1024x768 stand-in, and a test run would quietly draw at that size instead of the one it was set to.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use game_toolkit::call::{fn_addr, transmute_addr};

type MetricsFn = unsafe extern "system" fn(i32) -> i32;
type ParametersFn = unsafe extern "system" fn(u32, u32, *mut c_void, u32) -> i32;
type MonitorFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;

const SW_HIDE: i32 = 0;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_SHOWWINDOW: u32 = 0x0040;
const SWP_HIDEWINDOW: u32 = 0x0080;

static ORIG_SHOW: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_POS: AtomicUsize = AtomicUsize::new(0);
static ORIG_METRICS: AtomicUsize = AtomicUsize::new(0);
static ORIG_PARAMETERS: AtomicUsize = AtomicUsize::new(0);
static ORIG_MONITOR: AtomicUsize = AtomicUsize::new(0);

const SCREEN: [i32; 4] = [0, 0, 1920, 1080];
const SPI_GETWORKAREA: u32 = 0x30;

/// `GetSystemMetrics` answers that describe the screen: primary size, then the whole desktop's corner and size.
fn screen_metric(index: i32) -> Option<i32> {
    match index {
        0 | 78 => Some(SCREEN[2]),
        1 | 79 => Some(SCREEN[3]),
        76 | 77 => Some(0),
        _ => None,
    }
}

unsafe extern "system" fn system_metrics(index: i32) -> i32 {
    let f: MetricsFn = unsafe { transmute_addr(ORIG_METRICS.load(Ordering::Relaxed)) };
    screen_metric(index).unwrap_or_else(|| unsafe { f(index) })
}

unsafe extern "system" fn system_parameters(action: u32, param: u32, out: *mut c_void, ini: u32) -> i32 {
    let f: ParametersFn = unsafe { transmute_addr(ORIG_PARAMETERS.load(Ordering::Relaxed)) };
    let ok = unsafe { f(action, param, out, ini) };
    if ok != 0 && action == SPI_GETWORKAREA && !out.is_null() {
        unsafe { out.cast::<[i32; 4]>().write_unaligned(SCREEN) };
    }
    ok
}

/// `MONITORINFO`: size, monitor rectangle, work rectangle, flags.
unsafe extern "system" fn monitor_info(monitor: *mut c_void, out: *mut c_void) -> i32 {
    let f: MonitorFn = unsafe { transmute_addr(ORIG_MONITOR.load(Ordering::Relaxed)) };
    let ok = unsafe { f(monitor, out) };
    if ok != 0 {
        unsafe { out.cast::<u8>().add(4).cast::<[[i32; 4]; 2]>().write_unaligned([SCREEN; 2]) };
    }
    ok
}

unsafe extern "system" fn show_window(h: *mut c_void, _cmd: i32) -> i32 {
    let f: unsafe extern "system" fn(*mut c_void, i32) -> i32 = unsafe { std::mem::transmute(ORIG_SHOW.load(Ordering::Relaxed)) };
    unsafe { f(h, SW_HIDE) }
}

unsafe extern "system" fn set_window_pos(h: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32 {
    let mut flags = flags | SWP_NOACTIVATE;
    if flags & SWP_SHOWWINDOW != 0 {
        flags = (flags & !SWP_SHOWWINDOW) | SWP_HIDEWINDOW;
    }
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void, i32, i32, i32, i32, u32) -> i32 =
        unsafe { std::mem::transmute(ORIG_SET_POS.load(Ordering::Relaxed)) };
    unsafe { f(h, after, x, y, cx, cy, flags) }
}

unsafe extern "system" fn deny_bool(_h: *mut c_void) -> i32 {
    1
}

unsafe extern "system" fn deny_hwnd(_h: *mut c_void) -> *mut c_void {
    std::ptr::null_mut()
}

pub fn requested() -> bool {
    crate::has_switch("-arkhidden")
}

/// The hidden test game: no real screen, so no window is ever in front.
pub fn pretend_screen() -> bool {
    std::env::var("ARK_1080P_SCREEN").is_ok_and(|v| v == "1")
}

pub fn install_screen() {
    if pretend_screen() {
        let done = patch(&[
            (b"GetSystemMetrics", fn_addr(system_metrics as MetricsFn), Some(&ORIG_METRICS)),
            (b"SystemParametersInfoW", fn_addr(system_parameters as ParametersFn), Some(&ORIG_PARAMETERS)),
            (b"GetMonitorInfoW", fn_addr(monitor_info as MonitorFn), Some(&ORIG_MONITOR)),
        ]);
        crate::log(&format!("quietwindow: {done}/3 user32 imports patched; the game sees a 1920x1080 screen"));
    }
}

pub fn install() {
    let done = patch(&[
        (b"ShowWindow", show_window as *const () as usize, Some(&ORIG_SHOW)),
        (b"SetWindowPos", set_window_pos as *const () as usize, Some(&ORIG_SET_POS)),
        (b"SetForegroundWindow", deny_bool as *const () as usize, None),
        (b"BringWindowToTop", deny_bool as *const () as usize, None),
        (b"SetActiveWindow", deny_hwnd as *const () as usize, None),
        (b"SetFocus", deny_hwnd as *const () as usize, None),
    ]);
    crate::log(&format!("quietwindow: {done}/6 user32 imports patched; the window stays hidden"));
}

type Hook<'a> = (&'a [u8], usize, Option<&'a AtomicUsize>);

/// Points the exe's user32 imports at ours, keeping the originals; says how many it found.
fn patch(hooks: &[Hook]) -> usize {
    let mut done = 0;
    for &(name, replacement, orig) in hooks {
        if let Some(slot) = unsafe { import_slot(crate::exe_base(), b"user32.dll", name) } {
            if let Some(o) = orig {
                o.store(unsafe { *slot }, Ordering::Relaxed);
            }
            if unsafe { crate::ue::patch_bytes(slot.cast(), &replacement.to_ne_bytes()) } {
                done += 1;
            }
        }
    }
    done
}

/// The IAT slot for `dll!name` in the PE image at `base` (case-insensitive DLL name).
unsafe fn import_slot(base: usize, dll: &[u8], name: &[u8]) -> Option<*mut usize> {
    let rd32 = |off: usize| unsafe { (base as *const u8).add(off).cast::<u32>().read_unaligned() } as usize;
    let pe = rd32(0x3c);
    // Optional header starts at pe+24; PE32+ import directory entry is at +120.
    let imports = rd32(pe + 24 + 120);
    if imports == 0 {
        return None;
    }
    let mut desc = base + imports;
    loop {
        let (orig_thunk, name_rva, first_thunk) = unsafe {
            let d = desc as *const u32;
            (*d as usize, *d.add(3) as usize, *d.add(4) as usize)
        };
        if name_rva == 0 {
            return None;
        }
        let dll_name = unsafe { std::ffi::CStr::from_ptr((base + name_rva) as *const i8) }.to_bytes();
        if dll_name.eq_ignore_ascii_case(dll) {
            let lookup = if orig_thunk != 0 { orig_thunk } else { first_thunk };
            for i in 0.. {
                let entry = unsafe { *((base + lookup) as *const u64).add(i) };
                if entry == 0 {
                    break;
                }
                if entry & (1 << 63) != 0 {
                    continue;
                }
                let hint_name = base + (entry as usize & 0x7fff_ffff) + 2;
                let fname = unsafe { std::ffi::CStr::from_ptr(hint_name as *const i8) }.to_bytes();
                if fname == name {
                    return Some(((base + first_thunk) as *mut usize).wrapping_add(i));
                }
            }
        }
        desc += 20;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "system" fn asleep(_monitor: *mut c_void, out: *mut c_void) -> i32 {
        unsafe { out.cast::<[i32; 10]>().write([40, 0, 0, 1024, 768, 0, 0, 1024, 728, 1]) };
        1
    }

    #[test]
    fn a_sleeping_monitor_still_reads_as_1080p() {
        ORIG_MONITOR.store(fn_addr(asleep as MonitorFn), Ordering::Relaxed);
        let mut info = [0i32; 10];
        assert_eq!(unsafe { monitor_info(std::ptr::null_mut(), info.as_mut_ptr().cast()) }, 1);
        assert_eq!(info, [40, 0, 0, 1920, 1080, 0, 0, 1920, 1080, 1]);
        assert_eq!([0, 1, 76, 77, 78, 79].map(screen_metric), [1920, 1080, 0, 0, 1920, 1080].map(Some));
        assert_eq!(screen_metric(4), None);
    }
}

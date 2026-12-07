//! `-arkhidden`: the game's window never shows or takes focus, so test runs can go while
//! the owner plays something else. Patches the exe's user32 imports (show, activate, focus);
//! Slate still thinks its window is visible, so the game keeps rendering and ticking.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

const SW_HIDE: i32 = 0;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_SHOWWINDOW: u32 = 0x0040;
const SWP_HIDEWINDOW: u32 = 0x0080;

static ORIG_SHOW: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_POS: AtomicUsize = AtomicUsize::new(0);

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

pub fn install() {
    let hooks: [(&[u8], usize, Option<&AtomicUsize>); 6] = [
        (b"ShowWindow", show_window as *const () as usize, Some(&ORIG_SHOW)),
        (b"SetWindowPos", set_window_pos as *const () as usize, Some(&ORIG_SET_POS)),
        (b"SetForegroundWindow", deny_bool as *const () as usize, None),
        (b"BringWindowToTop", deny_bool as *const () as usize, None),
        (b"SetActiveWindow", deny_hwnd as *const () as usize, None),
        (b"SetFocus", deny_hwnd as *const () as usize, None),
    ];
    let mut done = 0;
    for (name, replacement, orig) in hooks {
        if let Some(slot) = unsafe { import_slot(crate::exe_base(), b"user32.dll", name) } {
            if let Some(o) = orig {
                o.store(unsafe { *slot }, Ordering::Relaxed);
            }
            if unsafe { crate::ue::patch_bytes(slot.cast(), &replacement.to_ne_bytes()) } {
                done += 1;
            }
        }
    }
    crate::log(&format!("quietwindow: {done}/6 user32 imports patched; the window stays hidden"));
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

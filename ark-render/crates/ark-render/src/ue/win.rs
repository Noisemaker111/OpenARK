//! Win32 helpers shared across client modules: focus check, key polling, PE image bounds, CLI switches, and renderer selection.

use core::ffi::c_void;

pub use ark_loader_abi::shared::{
    ARKPAYLOAD_I_KEY, ARKPAYLOAD_S_KEY, DEFAULT_CLUSTER_HOST, DEFAULT_CLUSTER_OCTETS,
    json_escape, pe_image_size,
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    fn GetRawInputData(h: *mut c_void, cmd: u32, data: *mut c_void, size: *mut u32, header_size: u32) -> u32;
}

/// `RAWINPUT` for a mouse (x64): the 24-byte `RAWINPUTHEADER`, then `RAWMOUSE`.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // filled by Windows; only the type, flags and movement are read
struct RawMouseInput {
    kind: u32,
    size: u32,
    device: usize,
    wparam: usize,
    flags: u16,
    _pad: u16,
    buttons: u32,
    raw_buttons: u32,
    last_x: i32,
    last_y: i32,
    extra: u32,
}

/// Movement of the raw mouse `WM_INPUT` whose lparam is `lparam`; None for keyboard and HID input.
/// Absolute-mode devices (remote desktop, pen tablets) report (0, 0).
pub fn raw_mouse_delta(lparam: isize) -> Option<(i32, i32)> {
    const RID_INPUT: u32 = 0x1000_0003;
    const HEADER: u32 = 24;
    const MOUSE_MOVE_ABSOLUTE: u16 = 1;
    if lparam == 0 {
        return None;
    }
    let mut buf = RawMouseInput::default();
    let mut size = std::mem::size_of::<RawMouseInput>() as u32;
    let handle = std::ptr::with_exposed_provenance_mut::<c_void>(lparam as usize);
    let got = unsafe { GetRawInputData(handle, RID_INPUT, std::ptr::addr_of_mut!(buf).cast(), &mut size, HEADER) };
    if got == u32::MAX || got < HEADER || buf.kind != 0 {
        return None;
    }
    Some(if buf.flags & MOUSE_MOVE_ABSOLUTE != 0 { (0, 0) } else { (buf.last_x, buf.last_y) })
}

/// True when the current ARK process owns the active Windows foreground window.
pub fn ark_has_focus() -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid == std::process::id()
}

/// True while the virtual key `vk` is currently pressed.
pub fn is_key_down(vk: i32) -> bool {
    (unsafe { GetAsyncKeyState(vk) }) as u16 & 0x8000 != 0
}

pub fn switch_value(prefix: &str) -> Option<String> {
    ark_loader_abi::shared::switch_value_in(&crate::command_line(), prefix)
}

/// Active client renderer label shared by hooks, diagnostics, and session reports.
pub fn renderer_name() -> &'static str {
    if crate::headless::requested() {
        "null"
    } else if crate::vulkan::requested() {
        "vulkan"
    } else {
        "d3d11"
    }
}

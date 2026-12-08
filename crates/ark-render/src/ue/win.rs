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

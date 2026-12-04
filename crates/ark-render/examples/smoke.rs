//! Loads the built d3d11.dll outside the game and asks it for a real hardware device.
//! Proves the forwarding to the system D3D11 works; inside a process with no
//! ShooterGame.pdb next to it the DLL logs that and stays out of the way.
use std::ffi::c_void;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type CreateDevice = unsafe extern "system" fn(
    *mut c_void, i32, *mut c_void, u32, *const i32, u32, u32, *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;

fn main() {
    let dll = std::env::args().nth(1).expect("path to d3d11.dll");
    let w: Vec<u16> = dll.encode_utf16().chain([0]).collect();
    let h = unsafe { LoadLibraryW(w.as_ptr()) };
    assert!(!h.is_null(), "load {dll}");
    let f: CreateDevice = unsafe { std::mem::transmute(GetProcAddress(h, c"D3D11CreateDevice".as_ptr() as _).unwrap()) };
    let (mut dev, mut ctx, mut level) = (std::ptr::null_mut(), std::ptr::null_mut(), 0);
    let hr = unsafe { f(std::ptr::null_mut(), 1, std::ptr::null_mut(), 0, std::ptr::null(), 0, 7, &mut dev, &mut level, &mut ctx) };
    println!("hr={hr:#x} device={} feature_level={level:#x}", !dev.is_null());
    assert_eq!(hr, 0);
}

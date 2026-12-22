//! Makes it impossible for this process to open a network port: Windows' `bind` and `listen` are replaced, in this
//! process only, by stubs that count the call and fail. Used by the test programs that load the recorder.
use crate::recording::Error;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, VirtualProtect};
use windows::core::{PCSTR, s, w};

static TRIED: AtomicU32 = AtomicU32::new(0);

type SocketCall = unsafe extern "system" fn(usize, usize, i32) -> i32;

unsafe extern "system" fn refuse(_: usize, _: usize, _: i32) -> i32 {
    TRIED.fetch_add(1, SeqCst);
    -1
}

/// Installs the stubs and proves they are what a caller reaches.
pub fn lock() -> Result<(), Error> {
    unsafe {
        let winsock = LoadLibraryW(w!("ws2_32.dll"))?;
        let find = |name: PCSTR| GetProcAddress(winsock, name).ok_or("Winsock has no such call");
        for name in [s!("bind"), s!("listen")] {
            let f = find(name)? as *mut u8;
            // mov rax, <refuse>; jmp rax
            let mut code = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xe0];
            code[2..10].copy_from_slice(&(refuse as *const () as u64).to_le_bytes());
            let mut old = PAGE_PROTECTION_FLAGS(0);
            VirtualProtect(f as _, code.len(), PAGE_EXECUTE_READWRITE, &mut old)?;
            std::ptr::copy_nonoverlapping(code.as_ptr(), f, code.len());
            VirtualProtect(f as _, code.len(), old, &mut old)?;
            let before = TRIED.load(SeqCst);
            // Not a socket, so even an unreplaced call could not open anything here.
            let r = std::mem::transmute::<*mut u8, SocketCall>(f)(usize::MAX, 0, 0);
            if r != -1 || TRIED.load(SeqCst) != before + 1 {
                return Err("the port lock did not take; not loading the recorder".into());
            }
        }
    }
    TRIED.store(0, SeqCst);
    Ok(())
}

/// How often anything in this process tried to open a port since [`lock`].
pub fn tries() -> u32 {
    TRIED.load(SeqCst)
}

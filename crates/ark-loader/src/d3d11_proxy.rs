//! Full 51-export proxy for the system d3d11.dll loaded via GetSystemDirectoryW, with ABI-transparent x64 jump thunks.
//!
//! `D3D11CreateDevice` and `D3D11CreateDeviceAndSwapChain` notify the active payload's
//! `on_device` callback before delegating. The other 49 exports forward straight to the
//! real system DLL through naked jump thunks that preserve every Win64 argument register
//! and stack slot without calling `LoadLibraryW` inside `DllMain`.
use std::ffi::{CString, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

/// Resolves `<SystemDirectory>\d3d11.dll` lazily outside `DllMain`.
pub(crate) fn system_d3d11() -> HMODULE {
    static H: OnceLock<usize> = OnceLock::new();
    *H.get_or_init(|| {
        let path = system_d3d11_path_wide();
        unsafe { LoadLibraryW(path.as_ptr()) as usize }
    }) as HMODULE
}

fn system_d3d11_path_wide() -> Vec<u16> {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let mut path: Vec<u16> = if n == 0 {
        "C:\\Windows\\System32".encode_utf16().collect()
    } else if n < buf.len() {
        buf[..n].to_vec()
    } else {
        let mut big = vec![0u16; n];
        let n2 = unsafe { GetSystemDirectoryW(big.as_mut_ptr(), big.len() as u32) } as usize;
        if n2 > 0 && n2 < big.len() {
            big.truncate(n2);
            big
        } else {
            "C:\\Windows\\System32".encode_utf16().collect()
        }
    };
    while path.last() == Some(&(b'\\' as u16)) {
        path.pop();
    }
    path.extend("\\d3d11.dll\0".encode_utf16());
    path
}

/// Looks up a named export from the real system `d3d11.dll`.
pub(crate) fn real<T: Copy>(name: &str) -> T {
    let c = CString::new(name).unwrap();
    let p = unsafe { GetProcAddress(system_d3d11(), c.as_ptr() as *const u8) }.expect(name);
    unsafe { std::mem::transmute_copy(&p) }
}

extern "system" fn resolve_export(idx: u32) -> usize {
    let i = idx as usize;
    let Some(&name) = FORWARDED_NAMES.get(i) else {
        return 0;
    };
    let cached = SLOTS[i].load(Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let h = system_d3d11();
    if h.is_null() {
        return 0;
    }
    let c = CString::new(name).unwrap();
    let addr = unsafe { GetProcAddress(h, c.as_ptr() as *const u8) }.map_or(0, |f| f as usize);
    if addr != 0 {
        SLOTS[i].store(addr, Ordering::Release);
    }
    addr
}

#[unsafe(naked)]
unsafe extern "C" fn resolve_and_jump() {
    core::arch::naked_asm!(
        "sub rsp, 0x88",
        "movaps xmmword ptr [rsp + 0x20], xmm0",
        "movaps xmmword ptr [rsp + 0x30], xmm1",
        "movaps xmmword ptr [rsp + 0x40], xmm2",
        "movaps xmmword ptr [rsp + 0x50], xmm3",
        "mov qword ptr [rsp + 0x60], rcx",
        "mov qword ptr [rsp + 0x68], rdx",
        "mov qword ptr [rsp + 0x70], r8",
        "mov qword ptr [rsp + 0x78], r9",
        "mov ecx, eax",
        "call {resolve}",
        "movaps xmm0, xmmword ptr [rsp + 0x20]",
        "movaps xmm1, xmmword ptr [rsp + 0x30]",
        "movaps xmm2, xmmword ptr [rsp + 0x40]",
        "movaps xmm3, xmmword ptr [rsp + 0x50]",
        "mov rcx, qword ptr [rsp + 0x60]",
        "mov rdx, qword ptr [rsp + 0x68]",
        "mov r8,  qword ptr [rsp + 0x70]",
        "mov r9,  qword ptr [rsp + 0x78]",
        "add rsp, 0x88",
        "test rax, rax",
        "jz 2f",
        "jmp rax",
        "2:",
        "mov eax, 0x80004001",
        "ret",
        resolve = sym resolve_export,
    );
}

macro_rules! define_forwarders {
    ($($idx:expr => $name:ident),* $(,)?) => {
        pub(crate) const FORWARDED_NAMES: &[&str] = &[$(stringify!($name)),*];
        static SLOTS: [AtomicUsize; FORWARDED_NAMES.len()] =
            [const { AtomicUsize::new(0) }; FORWARDED_NAMES.len()];
        $(
            #[allow(non_snake_case)]
            #[unsafe(no_mangle)]
            #[unsafe(naked)]
            pub unsafe extern "system" fn $name() {
                core::arch::naked_asm!(
                    "lea rax, [rip + {slots}]",
                    "mov rax, qword ptr [rax + {off}]",
                    "test rax, rax",
                    "jz 2f",
                    "jmp rax",
                    "2:",
                    "mov eax, {idx}",
                    "jmp {slow}",
                    slots = sym SLOTS,
                    off = const ($idx * core::mem::size_of::<usize>()),
                    idx = const ($idx as u32),
                    slow = sym resolve_and_jump,
                );
            }
        )*
    };
}

define_forwarders! {
    0  => D3D11CreateDeviceForD3D12,
    1  => D3DKMTCloseAdapter,
    2  => D3DKMTDestroyAllocation,
    3  => D3DKMTDestroyContext,
    4  => D3DKMTDestroyDevice,
    5  => D3DKMTDestroySynchronizationObject,
    6  => D3DKMTPresent,
    7  => D3DKMTQueryAdapterInfo,
    8  => D3DKMTSetDisplayPrivateDriverFormat,
    9  => D3DKMTSignalSynchronizationObject,
    10 => D3DKMTUnlock,
    11 => D3DKMTWaitForSynchronizationObject,
    12 => EnableFeatureLevelUpgrade,
    13 => OpenAdapter10,
    14 => OpenAdapter10_2,
    15 => CreateDirect3D11DeviceFromDXGIDevice,
    16 => CreateDirect3D11SurfaceFromDXGISurface,
    17 => D3D11CoreCreateDevice,
    18 => D3D11CoreCreateLayeredDevice,
    19 => D3D11CoreGetLayeredDeviceSize,
    20 => D3D11CoreRegisterLayers,
    21 => D3D11On12CreateDevice,
    22 => D3DKMTCreateAllocation,
    23 => D3DKMTCreateContext,
    24 => D3DKMTCreateDevice,
    25 => D3DKMTCreateSynchronizationObject,
    26 => D3DKMTEscape,
    27 => D3DKMTGetContextSchedulingPriority,
    28 => D3DKMTGetDeviceState,
    29 => D3DKMTGetDisplayModeList,
    30 => D3DKMTGetMultisampleMethodList,
    31 => D3DKMTGetRuntimeData,
    32 => D3DKMTGetSharedPrimaryHandle,
    33 => D3DKMTLock,
    34 => D3DKMTOpenAdapterFromHdc,
    35 => D3DKMTOpenResource,
    36 => D3DKMTQueryAllocationResidency,
    37 => D3DKMTQueryResourceInfo,
    38 => D3DKMTRender,
    39 => D3DKMTSetAllocationPriority,
    40 => D3DKMTSetContextSchedulingPriority,
    41 => D3DKMTSetDisplayMode,
    42 => D3DKMTSetGammaRamp,
    43 => D3DKMTSetVidPnSourceOwner,
    44 => D3DKMTWaitForVerticalBlankEvent,
    45 => D3DPerformance_BeginEvent,
    46 => D3DPerformance_EndEvent,
    47 => D3DPerformance_GetStatus,
    48 => D3DPerformance_SetMarker,
}

type CreateDevice = unsafe extern "system" fn(
    *mut c_void, i32, HMODULE, u32, *const i32, u32, u32, *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;
type CreateDeviceAndSwapChain = unsafe extern "system" fn(
    *mut c_void, i32, HMODULE, u32, *const i32, u32, u32, *const c_void, *mut *mut c_void,
    *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDevice(
    adapter: *mut c_void, driver: i32, sw: HMODULE, flags: u32, levels: *const i32, n: u32, sdk: u32,
    dev: *mut *mut c_void, got: *mut i32, ctx: *mut *mut c_void,
) -> i32 {
    crate::host_abi::notify_on_device();
    unsafe { real::<CreateDevice>("D3D11CreateDevice")(adapter, driver, sw, flags, levels, n, sdk, dev, got, ctx) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDeviceAndSwapChain(
    adapter: *mut c_void, driver: i32, sw: HMODULE, flags: u32, levels: *const i32, n: u32, sdk: u32,
    desc: *const c_void, chain: *mut *mut c_void, dev: *mut *mut c_void, got: *mut i32, ctx: *mut *mut c_void,
) -> i32 {
    crate::host_abi::notify_on_device();
    unsafe {
        real::<CreateDeviceAndSwapChain>("D3D11CreateDeviceAndSwapChain")(
            adapter, driver, sw, flags, levels, n, sdk, desc, chain, dev, got, ctx,
        )
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    fn running_under_wine() -> bool {
        let ntdll = ark_loader_abi::shared::wide("ntdll.dll");
        let h = unsafe { GetModuleHandleW(ntdll.as_ptr()) };
        !h.is_null() && unsafe { GetProcAddress(h, b"wine_get_version\0".as_ptr()) }.is_some()
    }

    #[test]
    fn covers_every_export_of_system_d3d11() {
        let mut ours: Vec<String> = FORWARDED_NAMES.iter().map(|s| (*s).to_string()).collect();
        ours.push("D3D11CreateDevice".to_string());
        ours.push("D3D11CreateDeviceAndSwapChain".to_string());
        ours.sort();
        ours.dedup();
        assert_eq!(ours.len(), FORWARDED_NAMES.len() + 2);

        if running_under_wine() {
            // Wine's builtin System32\d3d11.dll exports Wine-internal stubs rather than Windows' table.
            return;
        }

        let wide = system_d3d11_path_wide();
        let path = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        let bytes = std::fs::read(&path).expect("read system d3d11.dll");
        let pe = object::read::pe::PeFile64::parse(&*bytes).expect("parse PE64");
        let mut sys_names: Vec<String> = pe
            .export_table()
            .expect("export table")
            .expect("has export table")
            .exports()
            .expect("exports")
            .into_iter()
            .filter_map(|e| e.name.map(|n| String::from_utf8_lossy(n).into_owned()))
            .collect();
        sys_names.sort();

        for name in &sys_names {
            assert!(ours.binary_search(name).is_ok(), "missing system d3d11 export: {name}");
        }
    }

    #[test]
    fn forwarder_thunk_resolves_and_matches_system_d3d11() {
        if running_under_wine() {
            // Wine's D3D11CoreGetLayeredDeviceSize is an unimplemented stub that aborts when invoked;
            // verify the forwarder slot resolver populates and caches SLOTS[19] cleanly under Wine.
            let p = resolve_export(19);
            assert_ne!(p, 0);
            assert_eq!(SLOTS[19].load(Ordering::Acquire), p);
            return;
        }

        type GetLayeredSize = unsafe extern "system" fn(*const core::ffi::c_void, u32) -> usize;
        let direct: GetLayeredSize = real("D3D11CoreGetLayeredDeviceSize");
        let via_thunk: GetLayeredSize =
            unsafe { core::mem::transmute(D3D11CoreGetLayeredDeviceSize as *const ()) };
        let expected = unsafe { direct(core::ptr::null(), 0) };
        assert_eq!(unsafe { via_thunk(core::ptr::null(), 0) }, expected);
        assert_eq!(unsafe { via_thunk(core::ptr::null(), 0) }, expected);
        assert_ne!(SLOTS[19].load(Ordering::Acquire), 0);
    }
}

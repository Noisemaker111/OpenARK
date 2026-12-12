// version_proxy.rs — Complete 17-export VERSION.dll proxy forwarding 100% of C:\Windows\System32\version.dll
// via zero-overhead naked tail-jump stubs so NVIDIA `_nvngx.dll` Tensor DLSS always initializes cleanly.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::win32::{GetProcAddress, GetSystemDirectoryW, HMODULE, LoadLibraryW};

static REAL_VERSION_DLL: AtomicUsize = AtomicUsize::new(0);

pub const REQUIRED_VERSION_DLL_EXPORTS: [&str; 17] = [
    "GetFileVersionInfoA",
    "GetFileVersionInfoByHandle",
    "GetFileVersionInfoExA",
    "GetFileVersionInfoExW",
    "GetFileVersionInfoSizeA",
    "GetFileVersionInfoSizeExA",
    "GetFileVersionInfoSizeExW",
    "GetFileVersionInfoSizeW",
    "GetFileVersionInfoW",
    "VerFindFileA",
    "VerFindFileW",
    "VerInstallFileA",
    "VerInstallFileW",
    "VerLanguageNameA",
    "VerLanguageNameW",
    "VerQueryValueA",
    "VerQueryValueW",
];

const EXPORT_NAMES: [&[u8]; 17] = [
    b"GetFileVersionInfoA\0",
    b"GetFileVersionInfoByHandle\0",
    b"GetFileVersionInfoExA\0",
    b"GetFileVersionInfoExW\0",
    b"GetFileVersionInfoSizeA\0",
    b"GetFileVersionInfoSizeExA\0",
    b"GetFileVersionInfoSizeExW\0",
    b"GetFileVersionInfoSizeW\0",
    b"GetFileVersionInfoW\0",
    b"VerFindFileA\0",
    b"VerFindFileW\0",
    b"VerInstallFileA\0",
    b"VerInstallFileW\0",
    b"VerLanguageNameA\0",
    b"VerLanguageNameW\0",
    b"VerQueryValueA\0",
    b"VerQueryValueW\0",
];

static SLOT_0: AtomicUsize = AtomicUsize::new(0);
static SLOT_1: AtomicUsize = AtomicUsize::new(0);
static SLOT_2: AtomicUsize = AtomicUsize::new(0);
static SLOT_3: AtomicUsize = AtomicUsize::new(0);
static SLOT_4: AtomicUsize = AtomicUsize::new(0);
static SLOT_5: AtomicUsize = AtomicUsize::new(0);
static SLOT_6: AtomicUsize = AtomicUsize::new(0);
static SLOT_7: AtomicUsize = AtomicUsize::new(0);
static SLOT_8: AtomicUsize = AtomicUsize::new(0);
static SLOT_9: AtomicUsize = AtomicUsize::new(0);
static SLOT_10: AtomicUsize = AtomicUsize::new(0);
static SLOT_11: AtomicUsize = AtomicUsize::new(0);
static SLOT_12: AtomicUsize = AtomicUsize::new(0);
static SLOT_13: AtomicUsize = AtomicUsize::new(0);
static SLOT_14: AtomicUsize = AtomicUsize::new(0);
static SLOT_15: AtomicUsize = AtomicUsize::new(0);
static SLOT_16: AtomicUsize = AtomicUsize::new(0);

static ALL_SLOTS: [&AtomicUsize; 17] = [
    &SLOT_0, &SLOT_1, &SLOT_2, &SLOT_3, &SLOT_4, &SLOT_5, &SLOT_6, &SLOT_7, &SLOT_8, &SLOT_9, &SLOT_10, &SLOT_11,
    &SLOT_12, &SLOT_13, &SLOT_14, &SLOT_15, &SLOT_16,
];

extern "system" fn fallback_zero() -> usize {
    0
}

fn load_system_version_dll() -> HMODULE {
    let cached = REAL_VERSION_DLL.load(Ordering::Acquire);
    if cached != 0 {
        return cached as HMODULE;
    }
    let mut buf = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), (buf.len() - 16) as u32) } as usize;
    if n == 0 || n + 13 >= buf.len() {
        return std::ptr::null_mut();
    }
    let suffix: [u16; 13] = [
        b'\\' as u16,
        b'v' as u16,
        b'e' as u16,
        b'r' as u16,
        b's' as u16,
        b'i' as u16,
        b'o' as u16,
        b'n' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    buf[n..n + suffix.len()].copy_from_slice(&suffix);
    let hmod = unsafe { LoadLibraryW(buf.as_ptr()) };
    if !hmod.is_null() {
        REAL_VERSION_DLL.store(hmod as usize, Ordering::Release);
    }
    hmod
}

extern "system" fn resolve_export(idx: u32) -> usize {
    let i = idx as usize;
    if i >= EXPORT_NAMES.len() {
        return fallback_zero as *const () as usize;
    }
    let cur = ALL_SLOTS[i].load(Ordering::Acquire);
    if cur != 0 {
        return cur;
    }
    let hmod = load_system_version_dll();
    if hmod.is_null() {
        return fallback_zero as *const () as usize;
    }
    let addr = unsafe { GetProcAddress(hmod, EXPORT_NAMES[i].as_ptr()) } as usize;
    if addr != 0 {
        ALL_SLOTS[i].store(addr, Ordering::Release);
        addr
    } else {
        fallback_zero as *const () as usize
    }
}

/// Pre-resolve all 17 System32\version.dll exports outside DllMain (called from loader bootstrap).
pub fn warm_version_exports() {
    for i in 0..EXPORT_NAMES.len() as u32 {
        let _ = resolve_export(i);
    }
}

macro_rules! version_forward {
    ($idx:literal, $name:ident, $slot:ident) => {
        #[unsafe(no_mangle)]
        #[unsafe(naked)]
        pub unsafe extern "system" fn $name() {
            core::arch::naked_asm!(
                "mov rax, qword ptr [rip + {slot}]",
                "test rax, rax",
                "jnz 2f",
                "sub rsp, 0x48",
                "mov qword ptr [rsp + 0x20], rcx",
                "mov qword ptr [rsp + 0x28], rdx",
                "mov qword ptr [rsp + 0x30], r8",
                "mov qword ptr [rsp + 0x38], r9",
                "mov ecx, {idx}",
                "call {resolve}",
                "mov rcx, qword ptr [rsp + 0x20]",
                "mov rdx, qword ptr [rsp + 0x28]",
                "mov r8,  qword ptr [rsp + 0x30]",
                "mov r9,  qword ptr [rsp + 0x38]",
                "add rsp, 0x48",
                "2:",
                "jmp rax",
                slot = sym $slot,
                idx = const $idx,
                resolve = sym resolve_export,
            );
        }
    };
}

version_forward!(0, GetFileVersionInfoA, SLOT_0);
version_forward!(1, GetFileVersionInfoByHandle, SLOT_1);
version_forward!(2, GetFileVersionInfoExA, SLOT_2);
version_forward!(3, GetFileVersionInfoExW, SLOT_3);
version_forward!(4, GetFileVersionInfoSizeA, SLOT_4);
version_forward!(5, GetFileVersionInfoSizeExA, SLOT_5);
version_forward!(6, GetFileVersionInfoSizeExW, SLOT_6);
version_forward!(7, GetFileVersionInfoSizeW, SLOT_7);
version_forward!(8, GetFileVersionInfoW, SLOT_8);
version_forward!(9, VerFindFileA, SLOT_9);
version_forward!(10, VerFindFileW, SLOT_10);
version_forward!(11, VerInstallFileA, SLOT_11);
version_forward!(12, VerInstallFileW, SLOT_12);
version_forward!(13, VerLanguageNameA, SLOT_13);
version_forward!(14, VerLanguageNameW, SLOT_14);
version_forward!(15, VerQueryValueA, SLOT_15);
version_forward!(16, VerQueryValueW, SLOT_16);

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn read_pe_exports(path: &Path) -> Vec<String> {
        let pe = std::fs::read(path).expect("read PE");
        let pe_off = u32::from_le_bytes(pe[0x3C..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(pe[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(pe[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_off = pe_off + 24 + opt_size;
        let mut secs = Vec::with_capacity(num_sec);
        for i in 0..num_sec {
            let o = sec_off + i * 40;
            secs.push((
                u32::from_le_bytes(pe[o + 12..o + 16].try_into().unwrap()),
                u32::from_le_bytes(pe[o + 16..o + 20].try_into().unwrap()),
                u32::from_le_bytes(pe[o + 20..o + 24].try_into().unwrap()),
            ));
        }
        let r2o = |rva: u32| -> usize {
            for &(va, rsize, roff) in &secs {
                if rva >= va && rva < va + rsize {
                    return (roff + (rva - va)) as usize;
                }
            }
            panic!("unmapped RVA 0x{rva:x}");
        };
        let exp_rva = u32::from_le_bytes(pe[pe_off + 24 + 112..pe_off + 24 + 116].try_into().unwrap());
        let eo = r2o(exp_rva);
        let num_names = u32::from_le_bytes(pe[eo + 24..eo + 28].try_into().unwrap()) as usize;
        let names_rva = u32::from_le_bytes(pe[eo + 32..eo + 36].try_into().unwrap());
        let names_off = r2o(names_rva);
        let mut out = Vec::with_capacity(num_names);
        for i in 0..num_names {
            let nrva = u32::from_le_bytes(pe[names_off + i * 4..names_off + i * 4 + 4].try_into().unwrap());
            let mut p = r2o(nrva);
            let start = p;
            while pe[p] != 0 {
                p += 1;
            }
            out.push(String::from_utf8_lossy(&pe[start..p]).into_owned());
        }
        out
    }

    #[test]
    fn covers_100_percent_of_system32_version_dll_exports_and_forwards_live() {
        let sys_ver = Path::new(r"C:\Windows\System32\version.dll");
        if sys_ver.exists() {
            let sys_exports = read_pe_exports(sys_ver);
            for exp in &sys_exports {
                assert!(
                    REQUIRED_VERSION_DLL_EXPORTS.contains(&exp.as_str()),
                    "missing System32\\version.dll export '{exp}' (breaks _nvngx.dll!)"
                );
            }
        }

        let mut path: Vec<u16> = r"C:\Windows\System32\kernel32.dll".encode_utf16().collect();
        path.push(0);
        let mut handle: u32 = 0;

        let get_size: unsafe extern "system" fn(*const u16, *mut u32) -> u32 =
            unsafe { std::mem::transmute(GetFileVersionInfoSizeW as *const ()) };
        let get_info: unsafe extern "system" fn(*const u16, u32, u32, *mut u8) -> i32 =
            unsafe { std::mem::transmute(GetFileVersionInfoW as *const ()) };
        let ver_query: unsafe extern "system" fn(*const u8, *const u16, *mut *const u8, *mut u32) -> i32 =
            unsafe { std::mem::transmute(VerQueryValueW as *const ()) };

        let sz = unsafe { get_size(path.as_ptr(), &mut handle) };
        assert!(sz > 0);
        let mut buf = vec![0u8; sz as usize];
        assert_ne!(unsafe { get_info(path.as_ptr(), handle, sz, buf.as_mut_ptr()) }, 0);
        let root: [u16; 2] = [b'\\' as u16, 0];
        let mut ptr: *const u8 = std::ptr::null();
        let mut len: u32 = 0;
        assert_ne!(unsafe { ver_query(buf.as_ptr(), root.as_ptr(), &mut ptr, &mut len) }, 0);
        assert!(len >= 52 && !ptr.is_null());
        assert_eq!(unsafe { *(ptr as *const u32) }, 0xFEEF_04BD);
    }
}

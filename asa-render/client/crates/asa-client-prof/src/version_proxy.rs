// version_proxy.rs — Complete 17-export VERSION.dll proxy forwarding 100% of System32\version.dll exports.
// Exporting `GetFileVersionInfoExW` & `GetFileVersionInfoSizeExW` (and all other System32\version.dll symbols)
// is mandatory: NVIDIA `_nvngx.dll` imports `GetFileVersionInfoExW` + `GetFileVersionInfoSizeExW` from `VERSION.dll`,
// so omitting them makes `LoadLibraryW("_nvngx.dll")` fail with `ERROR_PROC_NOT_FOUND` -> `NVSDK_NGX_Result_FAIL_PlatformError (0xBAD00002)`.

pub const REQUIRED_VERSION_DLL_EXPORTS: &[&str] = &[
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

#[cfg(windows)]
mod win_proxy {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    }

    struct RealVersion {
        get_file_version_info_a: usize,
        get_file_version_info_by_handle: usize,
        get_file_version_info_ex_a: usize,
        get_file_version_info_ex_w: usize,
        get_file_version_info_size_a: usize,
        get_file_version_info_size_ex_a: usize,
        get_file_version_info_size_ex_w: usize,
        get_file_version_info_size_w: usize,
        get_file_version_info_w: usize,
        ver_find_file_a: usize,
        ver_find_file_w: usize,
        ver_install_file_a: usize,
        ver_install_file_w: usize,
        ver_language_name_a: usize,
        ver_language_name_w: usize,
        ver_query_value_a: usize,
        ver_query_value_w: usize,
    }

    static REAL: OnceLock<RealVersion> = OnceLock::new();

    fn real() -> &'static RealVersion {
        crate::hooks::ensure_hooks_installed();
        crate::virtual_ucas::ensure_installed();
        crate::runtime::ensure_started();
        REAL.get_or_init(|| unsafe {
            let path: Vec<u16> = "C:\\Windows\\System32\\version.dll\0"
                .encode_utf16()
                .collect();
            let h = LoadLibraryW(path.as_ptr());
            let resolve = |name: &[u8]| GetProcAddress(h, name.as_ptr()) as usize;
            RealVersion {
                get_file_version_info_a: resolve(b"GetFileVersionInfoA\0"),
                get_file_version_info_by_handle: resolve(b"GetFileVersionInfoByHandle\0"),
                get_file_version_info_ex_a: resolve(b"GetFileVersionInfoExA\0"),
                get_file_version_info_ex_w: resolve(b"GetFileVersionInfoExW\0"),
                get_file_version_info_size_a: resolve(b"GetFileVersionInfoSizeA\0"),
                get_file_version_info_size_ex_a: resolve(b"GetFileVersionInfoSizeExA\0"),
                get_file_version_info_size_ex_w: resolve(b"GetFileVersionInfoSizeExW\0"),
                get_file_version_info_size_w: resolve(b"GetFileVersionInfoSizeW\0"),
                get_file_version_info_w: resolve(b"GetFileVersionInfoW\0"),
                ver_find_file_a: resolve(b"VerFindFileA\0"),
                ver_find_file_w: resolve(b"VerFindFileW\0"),
                ver_install_file_a: resolve(b"VerInstallFileA\0"),
                ver_install_file_w: resolve(b"VerInstallFileW\0"),
                ver_language_name_a: resolve(b"VerLanguageNameA\0"),
                ver_language_name_w: resolve(b"VerLanguageNameW\0"),
                ver_query_value_a: resolve(b"VerQueryValueA\0"),
                ver_query_value_w: resolve(b"VerQueryValueW\0"),
            }
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoA(
        a: *const u8,
        b: u32,
        c: u32,
        d: *mut c_void,
    ) -> i32 {
        let f: unsafe extern "system" fn(*const u8, u32, u32, *mut c_void) -> i32 =
            unsafe { std::mem::transmute(real().get_file_version_info_a) };
        unsafe { f(a, b, c, d) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoByHandle(
        a: u32,
        b: *mut c_void,
        c: *mut *mut c_void,
        d: *mut u32,
    ) -> i32 {
        let f: unsafe extern "system" fn(u32, *mut c_void, *mut *mut c_void, *mut u32) -> i32 =
            unsafe { std::mem::transmute(real().get_file_version_info_by_handle) };
        unsafe { f(a, b, c, d) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoExA(
        flags: u32,
        filename: *const u8,
        handle: u32,
        len: u32,
        data: *mut c_void,
    ) -> i32 {
        let f: unsafe extern "system" fn(u32, *const u8, u32, u32, *mut c_void) -> i32 =
            unsafe { std::mem::transmute(real().get_file_version_info_ex_a) };
        unsafe { f(flags, filename, handle, len, data) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoExW(
        flags: u32,
        filename: *const u16,
        handle: u32,
        len: u32,
        data: *mut c_void,
    ) -> i32 {
        let f: unsafe extern "system" fn(u32, *const u16, u32, u32, *mut c_void) -> i32 =
            unsafe { std::mem::transmute(real().get_file_version_info_ex_w) };
        unsafe { f(flags, filename, handle, len, data) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoSizeA(a: *const u8, b: *mut u32) -> u32 {
        let f: unsafe extern "system" fn(*const u8, *mut u32) -> u32 =
            unsafe { std::mem::transmute(real().get_file_version_info_size_a) };
        unsafe { f(a, b) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoSizeExA(
        flags: u32,
        filename: *const u8,
        handle: *mut u32,
    ) -> u32 {
        let f: unsafe extern "system" fn(u32, *const u8, *mut u32) -> u32 =
            unsafe { std::mem::transmute(real().get_file_version_info_size_ex_a) };
        unsafe { f(flags, filename, handle) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoSizeExW(
        flags: u32,
        filename: *const u16,
        handle: *mut u32,
    ) -> u32 {
        let f: unsafe extern "system" fn(u32, *const u16, *mut u32) -> u32 =
            unsafe { std::mem::transmute(real().get_file_version_info_size_ex_w) };
        unsafe { f(flags, filename, handle) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoSizeW(a: *const u16, b: *mut u32) -> u32 {
        let f: unsafe extern "system" fn(*const u16, *mut u32) -> u32 =
            unsafe { std::mem::transmute(real().get_file_version_info_size_w) };
        unsafe { f(a, b) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoW(
        a: *const u16,
        b: u32,
        c: u32,
        d: *mut c_void,
    ) -> i32 {
        let f: unsafe extern "system" fn(*const u16, u32, u32, *mut c_void) -> i32 =
            unsafe { std::mem::transmute(real().get_file_version_info_w) };
        unsafe { f(a, b, c, d) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerFindFileA(
        a: u32,
        b: *const u8,
        c: *const u8,
        d: *const u8,
        e: *mut u8,
        f_len: *mut u32,
        g: *mut u8,
        h_len: *mut u32,
    ) -> u32 {
        let f: unsafe extern "system" fn(
            u32,
            *const u8,
            *const u8,
            *const u8,
            *mut u8,
            *mut u32,
            *mut u8,
            *mut u32,
        ) -> u32 = unsafe { std::mem::transmute(real().ver_find_file_a) };
        unsafe { f(a, b, c, d, e, f_len, g, h_len) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerFindFileW(
        a: u32,
        b: *const u16,
        c: *const u16,
        d: *const u16,
        e: *mut u16,
        f_len: *mut u32,
        g: *mut u16,
        h_len: *mut u32,
    ) -> u32 {
        let f: unsafe extern "system" fn(
            u32,
            *const u16,
            *const u16,
            *const u16,
            *mut u16,
            *mut u32,
            *mut u16,
            *mut u32,
        ) -> u32 = unsafe { std::mem::transmute(real().ver_find_file_w) };
        unsafe { f(a, b, c, d, e, f_len, g, h_len) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerInstallFileA(
        a: u32,
        b: *const u8,
        c: *const u8,
        d: *const u8,
        e: *const u8,
        f_arg: *const u8,
        g: *mut u8,
        h_len: *mut u32,
    ) -> u32 {
        let f: unsafe extern "system" fn(
            u32,
            *const u8,
            *const u8,
            *const u8,
            *const u8,
            *const u8,
            *mut u8,
            *mut u32,
        ) -> u32 = unsafe { std::mem::transmute(real().ver_install_file_a) };
        unsafe { f(a, b, c, d, e, f_arg, g, h_len) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerInstallFileW(
        a: u32,
        b: *const u16,
        c: *const u16,
        d: *const u16,
        e: *const u16,
        f_arg: *const u16,
        g: *mut u16,
        h_len: *mut u32,
    ) -> u32 {
        let f: unsafe extern "system" fn(
            u32,
            *const u16,
            *const u16,
            *const u16,
            *const u16,
            *const u16,
            *mut u16,
            *mut u32,
        ) -> u32 = unsafe { std::mem::transmute(real().ver_install_file_w) };
        unsafe { f(a, b, c, d, e, f_arg, g, h_len) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerLanguageNameA(lang: u32, out: *mut u8, size: u32) -> u32 {
        let f: unsafe extern "system" fn(u32, *mut u8, u32) -> u32 =
            unsafe { std::mem::transmute(real().ver_language_name_a) };
        unsafe { f(lang, out, size) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerLanguageNameW(lang: u32, out: *mut u16, size: u32) -> u32 {
        let f: unsafe extern "system" fn(u32, *mut u16, u32) -> u32 =
            unsafe { std::mem::transmute(real().ver_language_name_w) };
        unsafe { f(lang, out, size) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerQueryValueA(
        a: *const c_void,
        b: *const u8,
        c: *mut *mut c_void,
        d: *mut u32,
    ) -> i32 {
        let f: unsafe extern "system" fn(*const c_void, *const u8, *mut *mut c_void, *mut u32) -> i32 =
            unsafe { std::mem::transmute(real().ver_query_value_a) };
        unsafe { f(a, b, c, d) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn VerQueryValueW(
        a: *const c_void,
        b: *const u16,
        c: *mut *mut c_void,
        d: *mut u32,
    ) -> i32 {
        let f: unsafe extern "system" fn(
            *const c_void,
            *const u16,
            *mut *mut c_void,
            *mut u32,
        ) -> i32 = unsafe { std::mem::transmute(real().ver_query_value_w) };
        unsafe { f(a, b, c, d) }
    }
}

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
    fn covers_100_percent_of_system32_version_dll_exports() {
        let sys_ver = Path::new(r"C:\Windows\System32\version.dll");
        if !sys_ver.exists() {
            return;
        }
        let sys_exports = read_pe_exports(sys_ver);
        for exp in &sys_exports {
            assert!(
                REQUIRED_VERSION_DLL_EXPORTS.contains(&exp.as_str()),
                "System32\\version.dll export '{exp}' missing from REQUIRED_VERSION_DLL_EXPORTS (breaks _nvngx.dll!)"
            );
        }
    }
}

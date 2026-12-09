// version_proxy.rs — Clean 6-export VERSION.dll proxy forwarding to System32\version.dll for ASA client injection.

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
        get_file_version_info_w: usize,
        get_file_version_info_size_a: usize,
        get_file_version_info_size_w: usize,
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
                get_file_version_info_w: resolve(b"GetFileVersionInfoW\0"),
                get_file_version_info_size_a: resolve(b"GetFileVersionInfoSizeA\0"),
                get_file_version_info_size_w: resolve(b"GetFileVersionInfoSizeW\0"),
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
    pub unsafe extern "system" fn GetFileVersionInfoSizeA(a: *const u8, b: *mut u32) -> u32 {
        let f: unsafe extern "system" fn(*const u8, *mut u32) -> u32 =
            unsafe { std::mem::transmute(real().get_file_version_info_size_a) };
        unsafe { f(a, b) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn GetFileVersionInfoSizeW(a: *const u16, b: *mut u32) -> u32 {
        let f: unsafe extern "system" fn(*const u16, *mut u32) -> u32 =
            unsafe { std::mem::transmute(real().get_file_version_info_size_w) };
        unsafe { f(a, b) }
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

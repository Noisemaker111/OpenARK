// platform.rs — Cross-platform OS dynamic library loading (`LoadLibraryW` on Windows, `dlopen` on Unix) and backend abstraction.

use std::fmt;
use std::path::Path;

use crate::abi::{
    FnPayloadApiVersion, FnPayloadAttach, FnPayloadDetach, HostContext, ARK_HOTRELOAD_ABI_VERSION,
    ARK_HOTRELOAD_OK, SYM_PAYLOAD_API_VERSION, SYM_PAYLOAD_ATTACH, SYM_PAYLOAD_DETACH,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    LoadFailed { path: String, reason: String },
    MissingSymbol { symbol: String },
    AbiVersionMismatch { expected: u32, actual: u32 },
    AttachFailed { code: i32 },
    DetachFailed { code: i32 },
    UnloadFailed { reason: String },
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::LoadFailed { path, reason } => {
                write!(f, "failed to load payload '{path}': {reason}")
            }
            BackendError::MissingSymbol { symbol } => {
                write!(f, "payload missing required C ABI export '{symbol}'")
            }
            BackendError::AbiVersionMismatch { expected, actual } => {
                write!(
                    f,
                    "payload ABI version mismatch: host expects v{expected}, payload exported v{actual}"
                )
            }
            BackendError::AttachFailed { code } => {
                write!(f, "ark_payload_attach failed with non-zero code {code}")
            }
            BackendError::DetachFailed { code } => {
                write!(f, "ark_payload_detach failed with non-zero code {code}")
            }
            BackendError::UnloadFailed { reason } => {
                write!(f, "failed to unload payload library: {reason}")
            }
        }
    }
}

impl std::error::Error for BackendError {}

/// Abstraction over OS dynamic library loading so `HotReloadManager` uses real
/// `LoadLibraryW`/`dlopen` in production and supports deterministic fault-injection in tests.
pub trait PayloadBackend: Send + Sync {
    type Handle: Send;

    /// Loads the shadow-copied dynamic library and verifies its exported `ark_payload_api_version`.
    fn load(&self, shadow_path: &Path) -> Result<Self::Handle, BackendError>;

    /// Invokes `ark_payload_attach(&ctx)`. Returns `Err(AttachFailed)` if return code != 0.
    fn attach(&self, handle: &mut Self::Handle, ctx: &HostContext) -> Result<(), BackendError>;

    /// Invokes `ark_payload_detach(&ctx)`.
    fn detach(&self, handle: &mut Self::Handle, ctx: &HostContext) -> Result<(), BackendError>;

    /// Unloads (`FreeLibrary` / `dlclose`) the dynamic library.
    fn unload(&self, handle: Self::Handle) -> Result<(), BackendError>;
}

/// Production OS dynamic library backend (`LoadLibraryW` on Windows, `dlopen` on Unix).
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeBackend;

pub struct NativeHandle {
    raw: *mut std::ffi::c_void,
    attach_fn: FnPayloadAttach,
    detach_fn: FnPayloadDetach,
}

// Safety: `HotReloadManager` serializes all lifecycle operations on `NativeHandle`.
unsafe impl Send for NativeHandle {}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    pub unsafe fn open(path: &Path) -> Result<*mut c_void, String> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let h = LoadLibraryW(wide.as_ptr());
        if h.is_null() {
            return Err(format!("Win32 LoadLibraryW error {}", GetLastError()));
        }
        Ok(h)
    }

    pub unsafe fn sym(handle: *mut c_void, name_nul: &[u8]) -> Option<*mut c_void> {
        let p = GetProcAddress(handle, name_nul.as_ptr());
        if p.is_null() {
            None
        } else {
            Some(p)
        }
    }

    pub unsafe fn close(handle: *mut c_void) -> Result<(), String> {
        if FreeLibrary(handle) == 0 {
            return Err(format!("Win32 FreeLibrary error {}", GetLastError()));
        }
        Ok(())
    }
}

#[cfg(unix)]
mod os {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const RTLD_NOW: c_int = 0x2;
    const RTLD_LOCAL: c_int = 0x0;

    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *const c_char;
    }

    unsafe fn last_dlerror() -> String {
        let p = dlerror();
        if p.is_null() {
            "unknown dlerror".to_string()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }

    pub unsafe fn open(path: &Path) -> Result<*mut c_void, String> {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "path contains interior NUL byte".to_string())?;
        let h = dlopen(c.as_ptr(), RTLD_NOW | RTLD_LOCAL);
        if h.is_null() {
            return Err(last_dlerror());
        }
        Ok(h)
    }

    pub unsafe fn sym(handle: *mut c_void, name_nul: &[u8]) -> Option<*mut c_void> {
        let p = dlsym(handle, name_nul.as_ptr() as *const c_char);
        if p.is_null() {
            None
        } else {
            Some(p)
        }
    }

    pub unsafe fn close(handle: *mut c_void) -> Result<(), String> {
        if dlclose(handle) != 0 {
            return Err(last_dlerror());
        }
        Ok(())
    }
}

impl PayloadBackend for NativeBackend {
    type Handle = NativeHandle;

    fn load(&self, shadow_path: &Path) -> Result<Self::Handle, BackendError> {
        let raw = unsafe { os::open(shadow_path) }.map_err(|reason| BackendError::LoadFailed {
            path: shadow_path.display().to_string(),
            reason,
        })?;

        let resolve_err = |sym: &[u8]| {
            let _ = unsafe { os::close(raw) };
            let name = std::str::from_utf8(&sym[..sym.len().saturating_sub(1)])
                .unwrap_or("<non-utf8>")
                .to_string();
            BackendError::MissingSymbol { symbol: name }
        };

        let ver_ptr = unsafe { os::sym(raw, SYM_PAYLOAD_API_VERSION) }
            .ok_or_else(|| resolve_err(SYM_PAYLOAD_API_VERSION))?;
        let attach_ptr = unsafe { os::sym(raw, SYM_PAYLOAD_ATTACH) }
            .ok_or_else(|| resolve_err(SYM_PAYLOAD_ATTACH))?;
        let detach_ptr = unsafe { os::sym(raw, SYM_PAYLOAD_DETACH) }
            .ok_or_else(|| resolve_err(SYM_PAYLOAD_DETACH))?;

        let api_version_fn: FnPayloadApiVersion = unsafe { std::mem::transmute(ver_ptr) };
        let actual_ver = unsafe { api_version_fn() };
        if actual_ver != ARK_HOTRELOAD_ABI_VERSION {
            let _ = unsafe { os::close(raw) };
            return Err(BackendError::AbiVersionMismatch {
                expected: ARK_HOTRELOAD_ABI_VERSION,
                actual: actual_ver,
            });
        }

        let attach_fn: FnPayloadAttach = unsafe { std::mem::transmute(attach_ptr) };
        let detach_fn: FnPayloadDetach = unsafe { std::mem::transmute(detach_ptr) };

        Ok(NativeHandle {
            raw,
            attach_fn,
            detach_fn,
        })
    }

    fn attach(&self, handle: &mut Self::Handle, ctx: &HostContext) -> Result<(), BackendError> {
        let rc = unsafe { (handle.attach_fn)(ctx as *const HostContext) };
        if rc != ARK_HOTRELOAD_OK {
            return Err(BackendError::AttachFailed { code: rc });
        }
        Ok(())
    }

    fn detach(&self, handle: &mut Self::Handle, ctx: &HostContext) -> Result<(), BackendError> {
        let rc = unsafe { (handle.detach_fn)(ctx as *const HostContext) };
        if rc != ARK_HOTRELOAD_OK {
            return Err(BackendError::DetachFailed { code: rc });
        }
        Ok(())
    }

    fn unload(&self, handle: Self::Handle) -> Result<(), BackendError> {
        unsafe { os::close(handle.raw) }.map_err(|reason| BackendError::UnloadFailed { reason })
    }
}

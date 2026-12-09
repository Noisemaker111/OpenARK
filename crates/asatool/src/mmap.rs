// mmap.rs — Zero-dependency read-only file memory mapping (Win32 MapViewOfFile) and fast 4 KB PE header metadata reader.
#![allow(non_snake_case, non_camel_case_types)]

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use crate::pe::{r_u16, r_u32, r_u64};

/// Quick PE64 identity extracted from the first 4 KB of the executable (< 0.1 ms, no 234 MB read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeQuickMeta {
    pub timestamp: u32,
    pub size_of_image: u32,
    pub entry_point_rva: u32,
    pub image_base: u64,
    pub file_size: u64,
}

pub fn read_pe_quick_meta(path: &Path) -> Result<PeQuickMeta, String> {
    let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let file_size = f
        .metadata()
        .map_err(|e| format!("stat {}: {e}", path.display()))?
        .len();
    let mut buf = [0u8; 4096];
    let n = f
        .read(&mut buf)
        .map_err(|e| format!("read header {}: {e}", path.display()))?;
    let data = &buf[..n];
    if data.len() < 0x100 || &data[0..2] != b"MZ" {
        return Err(format!("not a PE file: {}", path.display()));
    }
    let pe_off = r_u32(data, 0x3C).ok_or("bad e_lfanew")? as usize;
    if pe_off + 24 + 112 > data.len() {
        // Fallback: read larger header if e_lfanew is unusually deep
        let need = pe_off + 512;
        let mut big = vec![0u8; need.min(file_size as usize)];
        let mut f2 = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        f2.read_exact(&mut big)
            .map_err(|e| format!("read ext header {}: {e}", path.display()))?;
        return parse_quick_meta_slice(&big, file_size);
    }
    parse_quick_meta_slice(data, file_size)
}

fn parse_quick_meta_slice(data: &[u8], file_size: u64) -> Result<PeQuickMeta, String> {
    let pe_off = r_u32(data, 0x3C).ok_or("bad e_lfanew")? as usize;
    if data.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return Err("missing PE signature".into());
    }
    let coff = pe_off + 4;
    let machine = r_u16(data, coff).ok_or("bad machine")?;
    if machine != 0x8664 {
        return Err(format!("not x86-64 PE (machine=0x{machine:04x})"));
    }
    let timestamp = r_u32(data, coff + 4).ok_or("bad timestamp")?;
    let opt = coff + 20;
    let magic = r_u16(data, opt).ok_or("bad opt magic")?;
    if magic != 0x20B {
        return Err(format!("not PE32+ (magic=0x{magic:04x})"));
    }
    let entry_point_rva = r_u32(data, opt + 16).ok_or("bad entry_point")?;
    let image_base = r_u64(data, opt + 24).ok_or("bad image_base")?;
    let size_of_image = r_u32(data, opt + 56).ok_or("bad size_of_image")?;
    Ok(PeQuickMeta {
        timestamp,
        size_of_image,
        entry_point_rva,
        image_base,
        file_size,
    })
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr;

    type HANDLE = *mut c_void;
    type DWORD = u32;
    type BOOL = i32;
    type SIZE_T = usize;

    const PAGE_READONLY: DWORD = 0x02;
    const FILE_MAP_READ: DWORD = 0x0004;

    extern "system" {
        fn CreateFileMappingW(
            hFile: HANDLE,
            lpFileMappingAttributes: *const c_void,
            flProtect: DWORD,
            dwMaximumSizeHigh: DWORD,
            dwMaximumSizeLow: DWORD,
            lpName: *const u16,
        ) -> HANDLE;
        fn MapViewOfFile(
            hFileMappingObject: HANDLE,
            dwDesiredAccess: DWORD,
            dwFileOffsetHigh: DWORD,
            dwFileOffsetLow: DWORD,
            dwNumberOfBytesToMap: SIZE_T,
        ) -> *const u8;
        fn UnmapViewOfFile(lpBaseAddress: *const c_void) -> BOOL;
        fn CloseHandle(hObject: HANDLE) -> BOOL;
    }

    pub struct MmapFile {
        _file: File,
        mapping: HANDLE,
        ptr: *const u8,
        len: usize,
    }

    // Safety: Read-only OS file mapping is immutable and safe to share across threads.
    unsafe impl Send for MmapFile {}
    unsafe impl Sync for MmapFile {}

    impl MmapFile {
        pub fn open(path: &Path) -> Result<Self, String> {
            let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
            let len = file
                .metadata()
                .map_err(|e| format!("stat {}: {e}", path.display()))?
                .len() as usize;
            if len == 0 {
                return Ok(Self {
                    _file: file,
                    mapping: ptr::null_mut(),
                    ptr: ptr::NonNull::<u8>::dangling().as_ptr(),
                    len: 0,
                });
            }
            unsafe {
                let mapping = CreateFileMappingW(
                    file.as_raw_handle() as HANDLE,
                    ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    ptr::null(),
                );
                if mapping.is_null() {
                    return Err(format!(
                        "CreateFileMappingW failed for {}: {}",
                        path.display(),
                        std::io::Error::last_os_error()
                    ));
                }
                let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
                if view.is_null() {
                    CloseHandle(mapping);
                    return Err(format!(
                        "MapViewOfFile failed for {}: {}",
                        path.display(),
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(Self {
                    _file: file,
                    mapping,
                    ptr: view,
                    len,
                })
            }
        }

        #[inline]
        pub fn as_slice(&self) -> &[u8] {
            if self.len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
            }
        }
    }

    impl Drop for MmapFile {
        fn drop(&mut self) {
            unsafe {
                if self.len > 0 && !self.ptr.is_null() {
                    UnmapViewOfFile(self.ptr as *const c_void);
                }
                if !self.mapping.is_null() {
                    CloseHandle(self.mapping);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::fs;
    use std::path::Path;

    pub struct MmapFile {
        data: Vec<u8>,
    }

    impl MmapFile {
        pub fn open(path: &Path) -> Result<Self, String> {
            let data = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
            Ok(Self { data })
        }

        #[inline]
        pub fn as_slice(&self) -> &[u8] {
            &self.data
        }
    }
}

pub use imp::MmapFile;

/// Owned byte buffer backing an in-memory or mmap'd index (also useful for unit tests).
pub enum BackingBytes {
    Mmap(MmapFile),
    #[cfg(test)]
    Owned(Vec<u8>),
}

impl BackingBytes {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            BackingBytes::Mmap(m) => m.as_slice(),
            #[cfg(test)]
            BackingBytes::Owned(v) => v.as_slice(),
        }
    }
}

/// Ensure parent directories exist and atomically write bytes to `out_path` via temp file + rename.
pub fn write_atomic_file<F>(out_path: &Path, write_fn: F) -> Result<u64, String>
where
    F: FnOnce(&mut std::io::BufWriter<File>) -> Result<(), String>,
{
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    let tmp_path = out_path.with_extension(format!("asaindex.tmp.{}", std::process::id()));
    let file = File::create(&tmp_path)
        .map_err(|e| format!("create {}: {e}", tmp_path.display()))?;
    let mut writer = std::io::BufWriter::with_capacity(1024 * 1024, file);
    if let Err(e) = write_fn(&mut writer) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    use std::io::Write;
    writer
        .flush()
        .map_err(|e| format!("flush {}: {e}", tmp_path.display()))?;
    drop(writer);
    let size = fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0);
    // On Windows fs::rename fails if target exists; remove target first if present.
    if out_path.exists() {
        let _ = fs::remove_file(out_path);
    }
    fs::rename(&tmp_path, out_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("rename {} -> {}: {e}", tmp_path.display(), out_path.display())
    })?;
    Ok(size)
}

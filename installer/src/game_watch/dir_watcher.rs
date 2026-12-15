//! ReadDirectoryChangesW wake-up threads for the diag folder and `Saved/Logs` (Windows).

use std::path::Path;

/// ReadDirectoryChangesW watcher: wakes the owner when a file in `dir` whose name
/// passes `wanted` changes (diag log, breadcrumb, UE4 crash files), so the GUI and
/// `game join` see the new status at once instead of on their timer backstop.
#[cfg(windows)]
pub(crate) struct DirWatcher {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl DirWatcher {
    pub(crate) fn start<F: Fn() + Send + 'static>(dir: &Path, wanted: fn(&str) -> bool, on_change: F) -> Self {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
        use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
            FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
            FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_stop = stop.clone();
        let dir_buf = dir.to_path_buf();
        let thread = std::thread::spawn(move || {
            let wide: Vec<u16> = dir_buf.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let handle: HANDLE = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null_mut(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return;
            }
            let ev: HANDLE = unsafe { CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null()) };
            if ev.is_null() {
                unsafe { CloseHandle(handle) };
                return;
            }
            let mut buf = vec![0u8; 4096];
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = ev;
            loop {
                if thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                unsafe { ResetEvent(ev) };
                let flags = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        handle,
                        buf.as_mut_ptr().cast(),
                        buf.len() as u32,
                        0,
                        flags,
                        std::ptr::null_mut(),
                        &mut overlapped,
                        None,
                    )
                };
                if ok == 0 {
                    break;
                }
                // Wait in short slices so `stop` stays responsive without CancelIoEx races.
                let mut signalled = false;
                while !thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                    if unsafe { WaitForSingleObject(ev, 100) } == WAIT_OBJECT_0 {
                        signalled = true;
                        break;
                    }
                }
                if thread_stop.load(std::sync::atomic::Ordering::Relaxed) {
                    unsafe { CancelIoEx(handle, &mut overlapped) };
                    break;
                }
                if !signalled {
                    break;
                }
                let mut n: u32 = 0;
                let got = unsafe { GetOverlappedResult(handle, &mut overlapped, &mut n, 0) };
                if got == 0 || n == 0 {
                    continue;
                }
                // Parse FILE_NOTIFY_INFORMATION records for our file names.
                let mut off = 0usize;
                let mut ours = false;
                while off + 12 <= n as usize {
                    let next = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
                    let namelen = u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()) as usize;
                    let name_off = off + 12;
                    if name_off + namelen > buf.len() {
                        break;
                    }
                    let name = String::from_utf16_lossy(
                        &buf[name_off..name_off + namelen]
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                            .collect::<Vec<u16>>(),
                    );
                    if wanted(&name) {
                        ours = true;
                    }
                    if next == 0 {
                        break;
                    }
                    off += next;
                }
                if ours {
                    on_change();
                }
            }
            unsafe {
                CloseHandle(ev);
                CloseHandle(handle);
            }
        });
        DirWatcher { stop, thread: Some(thread) }
    }
}

#[cfg(windows)]
impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

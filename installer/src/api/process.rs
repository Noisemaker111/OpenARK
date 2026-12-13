//! Start the game fully detached from whoever ran OpenARK, and close it again.
//!
//! An agent's shell runs each call inside a Job object that kills every process in it when the
//! call ends; a child that only sets DETACHED_PROCESS still dies with it. So `spawn_detached`:
//! 1. CreateProcess with DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
//!    and bInheritHandles = FALSE (an inherited stdout pipe keeps the caller's call open);
//! 2. when the job forbids breakaway (ERROR_ACCESS_DENIED), CreateProcess again with
//!    explorer.exe as the parent (PROC_THREAD_ATTRIBUTE_PARENT_PROCESS): the child takes
//!    explorer's job, not ours, and keeps its arguments (unlike `explorer.exe <exe>`).

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetachVia {
    BreakawayFromJob,
    ExplorerParent,
}

#[derive(Debug, Clone, Copy)]
pub struct Spawned {
    pub pid: u32,
    pub via: DetachVia,
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList,
        OpenProcess, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_BREAKAWAY_FROM_JOB,
        CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROCESS_CREATE_PROCESS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTUPINFOEXW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

    const ERROR_ACCESS_DENIED: i32 = 5;
    const STILL_ACTIVE: u32 = 259;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Windows command-line quoting (CommandLineToArgvW rules).
    pub(crate) fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            return arg.to_string();
        }
        let mut out = String::from('"');
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(slashes * 2 + 1));
                    out.push('"');
                    slashes = 0;
                    continue;
                }
                _ => {}
            }
            if c != '\\' {
                out.push_str(&"\\".repeat(slashes));
                slashes = 0;
                out.push(c);
            }
        }
        out.push_str(&"\\".repeat(slashes * 2));
        out.push('"');
        out
    }

    /// CreateProcessW with no inherited handles (an inherited stdout pipe would keep the caller's
    /// shell call open until the game exits), optionally under another `parent` process.
    unsafe fn create(exe: &Path, args: &[String], cwd: &Path, flags: u32, parent: Option<HANDLE>) -> Result<u32, i32> {
        let mut line = quote(&exe.to_string_lossy());
        for a in args {
            line.push(' ');
            line.push_str(&quote(a));
        }
        let mut line = wide(std::ffi::OsStr::new(&line));
        let (exe_w, cwd_w) = (wide(exe.as_os_str()), wide(cwd.as_os_str()));
        let mut si: STARTUPINFOEXW = std::mem::zeroed();
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        let mut buf = Vec::new();
        let mut flags = flags;
        if let Some(parent) = &parent {
            let mut size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            buf = vec![0u8; size.max(64)];
            let list = buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1));
            }
            let ok = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                std::ptr::from_ref(parent).cast(),
                std::mem::size_of::<HANDLE>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if ok == 0 {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
                DeleteProcThreadAttributeList(list);
                return Err(err);
            }
            si.lpAttributeList = list;
            flags |= EXTENDED_STARTUPINFO_PRESENT;
        }
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let created = CreateProcessW(
            exe_w.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            std::ptr::null(),
            cwd_w.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        );
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        if !si.lpAttributeList.is_null() {
            DeleteProcThreadAttributeList(si.lpAttributeList);
        }
        drop(buf);
        if created == 0 {
            return Err(err);
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok(pi.dwProcessId)
    }

    pub fn spawn_detached(exe: &Path, args: &[String], cwd: &Path) -> Result<Spawned, String> {
        let fail = |code: i32| format!("Could not start {}: {}", exe.display(), std::io::Error::from_raw_os_error(code));
        let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        match unsafe { create(exe, args, cwd, flags | CREATE_BREAKAWAY_FROM_JOB, None) } {
            Ok(pid) => Ok(Spawned { pid, via: DetachVia::BreakawayFromJob }),
            Err(ERROR_ACCESS_DENIED) => {
                let explorer = pids_named("explorer.exe").into_iter().next().ok_or(
                    "Cannot start the game detached: the caller's job forbids breakaway and explorer.exe is not running.",
                )?;
                unsafe {
                    let parent = OpenProcess(PROCESS_CREATE_PROCESS, 0, explorer);
                    if parent.is_null() {
                        return Err("Cannot start the game detached: explorer.exe refused access.".into());
                    }
                    let r = create(exe, args, cwd, flags, Some(parent));
                    CloseHandle(parent);
                    r.map(|pid| Spawned { pid, via: DetachVia::ExplorerParent }).map_err(fail)
                }
            }
            Err(code) => Err(fail(code)),
        }
    }

    pub fn pids_named(exe: &str) -> Vec<u32> {
        let mut out = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case(exe) {
                    out.push(e.th32ProcessID);
                }
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }

    pub fn is_alive(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code);
            CloseHandle(h);
            ok != 0 && code == STILL_ACTIVE
        }
    }

    /// Wait up to `ms` for `pid` to exit. True when it is gone.
    pub fn wait_exit(pid: u32, ms: u32) -> bool {
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                return true;
            }
            let r = WaitForSingleObject(h, ms);
            CloseHandle(h);
            r == WAIT_OBJECT_0
        }
    }

    unsafe extern "system" fn close_windows_of(hwnd: HWND, pid: LPARAM) -> i32 {
        let mut owner = 0u32;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner as LPARAM == pid {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
        1
    }

    /// Ask `pid` to close (WM_CLOSE to its top-level windows).
    pub fn request_close(pid: u32) {
        unsafe {
            EnumWindows(Some(close_windows_of), pid as LPARAM);
        }
    }

    pub fn terminate(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if h.is_null() {
                return false;
            }
            let ok = TerminateProcess(h, 1) != 0;
            CloseHandle(h);
            ok
        }
    }
}

#[cfg(windows)]
pub use win::{is_alive, pids_named, request_close, spawn_detached, terminate, wait_exit};

#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn spawn_detached(_: &Path, _: &[String], _: &Path) -> Result<Spawned, String> {
        Err("Launching ARK requires Windows.".into())
    }
    pub fn pids_named(_: &str) -> Vec<u32> {
        Vec::new()
    }
    pub fn is_alive(_: u32) -> bool {
        false
    }
    pub fn wait_exit(_: u32, _: u32) -> bool {
        true
    }
    pub fn request_close(_: u32) {}
    pub fn terminate(_: u32) -> bool {
        false
    }
}
#[cfg(not(windows))]
pub use other::*;

#[cfg(all(test, windows))]
mod tests;

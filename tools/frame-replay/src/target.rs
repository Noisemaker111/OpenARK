//! Another process, opened only when it is an agent's own copy. The one exception is [`Target::player`].
use crate::quiet;
use crate::recording::Error;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::System::ProcessStatus::{EnumProcessModulesEx, GetModuleFileNameExW, GetModuleInformation, LIST_MODULES_64BIT, MODULEINFO};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_ALL_ACCESS, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

pub struct Target(pub HANDLE);

pub struct Module {
    pub path: String,
    pub base: u64,
    pub size: u64,
}

impl Target {
    pub fn open(pid: u32) -> Result<Self, Error> {
        unsafe {
            // Asks only for the name first: a program that is not ours is never opened for more than that.
            let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
            let (mut buf, mut n) = (vec![0u16; 1024], 1024u32);
            QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n)?;
            let exe = String::from_utf16_lossy(&buf[..n as usize]);
            if !quiet::may_record(&exe) {
                return Err(format!("refusing to touch {exe}: it is not an agent's own copy").into());
            }
            CloseHandle(p)?;
            Ok(Self(OpenProcess(PROCESS_ALL_ACCESS, false, pid)?))
        }
    }

    /// The player's own running game, for `cpu-record player` only, and only after they (or HQ for them) said yes to that
    /// one run. The handle can read; it can't write, allocate, start threads or end the game.
    pub fn player(pid: u32) -> Result<Self, Error> {
        Ok(Self(unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)? }))
    }

    pub fn modules(&self) -> Result<Vec<Module>, Error> {
        let (mut mods, mut need) = (vec![HMODULE::default(); 1024], 0);
        unsafe { EnumProcessModulesEx(self.0, mods.as_mut_ptr(), 8192, &mut need, LIST_MODULES_64BIT)? };
        mods.truncate(need as usize / 8);
        mods.into_iter()
            .map(|m| unsafe {
                let mut b = vec![0u16; 1024];
                let n = GetModuleFileNameExW(Some(self.0), Some(m), &mut b) as usize;
                let mut info = MODULEINFO::default();
                GetModuleInformation(self.0, m, &mut info, size_of::<MODULEINFO>() as u32)?;
                Ok(Module { path: String::from_utf16_lossy(&b[..n]), base: m.0 as u64, size: info.SizeOfImage as u64 })
            })
            .collect()
    }
}

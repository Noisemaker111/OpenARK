//! Records frames of a running program from outside it, with no network port and nothing on screen.
//!
//! `recorder attach <pid> <quiet renderdoc.dll> <capture path without extension>`  load the recorder; do this before
//!                                                       the program creates its graphics device
//! `recorder trigger <pid> <quiet renderdoc.dll> [frames]`  record the next frame (or that many in a row)
//! `recorder count <pid> <quiet renderdoc.dll>`          how many recordings that program has finished
use frame_replay::recording::Error;
use frame_replay::{no_ports, quiet};
use std::ffi::c_void;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx};
use windows::Win32::System::ProcessStatus::{EnumProcessModulesEx, GetModuleFileNameExW, LIST_MODULES_64BIT};
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, PWSTR, s, w};

const SET_PATH_TEMPLATE: usize = 11;
const COUNT: usize = 13;
const TRIGGER: usize = 15;
const TRIGGER_MANY: usize = 22;

struct Target(HANDLE);

impl Target {
    fn open(pid: u32) -> Result<Self, Error> {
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

    /// Runs `f(arg)` inside the target and returns its low 32 bits.
    fn call(&self, f: usize, arg: usize) -> Result<u32, Error> {
        unsafe {
            let start = std::mem::transmute::<usize, unsafe extern "system" fn(*mut c_void) -> u32>(f);
            let t = CreateRemoteThread(self.0, None, 0, Some(start), Some(arg as _), 0, None)?;
            if WaitForSingleObject(t, 30_000).0 != 0 {
                return Err("the call inside the target did not return in 30 s".into());
            }
            let mut code = 0;
            GetExitCodeThread(t, &mut code)?;
            CloseHandle(t)?;
            Ok(code)
        }
    }

    fn place(&self, bytes: &[u8]) -> Result<usize, Error> {
        unsafe {
            let at = VirtualAllocEx(self.0, None, bytes.len(), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            if at.is_null() {
                return Err("no memory in the target".into());
            }
            WriteProcessMemory(self.0, at, bytes.as_ptr() as _, bytes.len(), None)?;
            Ok(at as usize)
        }
    }

    fn module(&self, path: &str) -> Result<Option<usize>, Error> {
        let (mut mods, mut need) = (vec![HMODULE::default(); 1024], 0);
        unsafe { EnumProcessModulesEx(self.0, mods.as_mut_ptr(), 8192, &mut need, LIST_MODULES_64BIT)? };
        let want = path.to_lowercase().replace('/', "\\");
        Ok(mods.iter().take(need as usize / 8).find_map(|m| {
            let mut b = vec![0u16; 1024];
            let n = unsafe { GetModuleFileNameExW(Some(self.0), Some(*m), &mut b) } as usize;
            (String::from_utf16_lossy(&b[..n]).to_lowercase() == want).then_some(m.0 as usize)
        }))
    }
}

/// Offsets of the recorder's functions inside its DLL, read by loading the same file here behind the port lock.
fn offsets(dll: &str) -> Result<impl Fn(usize) -> usize, Error> {
    no_ports::lock()?;
    unsafe {
        let m = LoadLibraryW(&HSTRING::from(dll))?;
        let get = GetProcAddress(m, s!("RENDERDOC_GetAPI")).ok_or("not RenderDoc")?;
        let get: extern "C" fn(i32, *mut *const usize) -> i32 = std::mem::transmute(get);
        let mut api = std::ptr::null();
        if get(10102, &mut api) != 1 {
            return Err("this RenderDoc has no 1.1.2 interface".into());
        }
        let base = m.0 as usize;
        Ok(move |slot: usize| *api.add(slot) - base)
    }
}

fn main() -> Result<(), Error> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [verb, pid, dll, rest @ ..] = &a[..] else { return Err("usage: recorder attach|trigger|count <pid> <quiet renderdoc.dll> [...]".into()) };
    let dll = Path::new(dll).canonicalize()?.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    quiet::check(&std::fs::read(&dll)?)?;
    let t = Target::open(pid.parse()?)?;
    if verb == "attach" && t.module(&dll)?.is_none() {
        let wide: Vec<u8> = dll.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        // kernel32 sits at the same address in every process of one boot.
        let load = unsafe { GetProcAddress(GetModuleHandleW(w!("kernel32.dll"))?, s!("LoadLibraryW")) }.ok_or("no LoadLibraryW")?;
        t.call(load as usize, t.place(&wide)?)?;
    }
    let base = t.module(&dll)?.ok_or("the recorder is not loaded in that program")?;
    let f = offsets(&dll)?;
    match verb.as_str() {
        "attach" => {
            let to = rest.first().ok_or("attach needs a capture path")?;
            t.call(base + f(SET_PATH_TEMPLATE), t.place(&[to.as_bytes(), &[0]].concat())?)?;
            println!("recorder loaded in {pid}; recordings go to {to}_*.rdc");
        }
        "trigger" => match rest.first().map(|n| n.parse::<usize>()).transpose()?.unwrap_or(1) {
            1 => drop(t.call(base + f(TRIGGER), 0)?),
            n => drop(t.call(base + f(TRIGGER_MANY), n)?),
        },
        "count" => println!("{}", t.call(base + f(COUNT), 0)?),
        v => return Err(format!("unknown verb {v}").into()),
    }
    Ok(())
}

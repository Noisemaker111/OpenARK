//! Records frames of a running program from outside it, with no network port and nothing on screen.
//!
//! `recorder attach <pid> <quiet renderdoc.dll> <capture path without extension>`  load the recorder; do this before
//!                                                       the program creates its graphics device
//! `recorder trigger <pid> <quiet renderdoc.dll> [frames]`  record the next frame (or that many in a row)
//! `recorder count <pid> <quiet renderdoc.dll>`          how many recordings that program has finished
use frame_replay::recording::Error;
use frame_replay::target::Target;
use frame_replay::{no_ports, quiet};
use std::ffi::c_void;
use std::path::Path;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx};
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, s, w};

const SET_PATH_TEMPLATE: usize = 11;
const COUNT: usize = 13;
const TRIGGER: usize = 15;
const TRIGGER_MANY: usize = 22;

struct Host(Target);

impl Host {
    /// Runs `f(arg)` inside the target and returns its low 32 bits.
    fn call(&self, f: usize, arg: usize) -> Result<u32, Error> {
        unsafe {
            let start = std::mem::transmute::<usize, unsafe extern "system" fn(*mut c_void) -> u32>(f);
            let t = CreateRemoteThread(self.0.0, None, 0, Some(start), Some(arg as _), 0, None)?;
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
            let at = VirtualAllocEx(self.0.0, None, bytes.len(), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            if at.is_null() {
                return Err("no memory in the target".into());
            }
            WriteProcessMemory(self.0.0, at, bytes.as_ptr() as _, bytes.len(), None)?;
            Ok(at as usize)
        }
    }

    fn module(&self, path: &str) -> Result<Option<usize>, Error> {
        let want = path.to_lowercase().replace('/', "\\");
        Ok(self.0.modules()?.into_iter().find_map(|m| (m.path.to_lowercase() == want).then_some(m.base as usize)))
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
    let t = Host(Target::open(pid.parse()?)?);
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

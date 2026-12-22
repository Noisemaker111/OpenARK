//! `stand-down <pid> [heavy-only]`: ends that program (an agent's own copy only) the moment the player wants the
//! machine. `heavy-only` leaves out the check for another ARK, to try the other check while one runs.
//!
//! Checks four times a second for another ARK, and once a second for any other program that keeps the graphics card busy,
//! or the processor while its window is in front (agents' own builds load the processor all day and are not the player). If it can't check any more it ends the program too. Prints why and exits 3 when it ended the program; exits 0 when the program ended by itself.
use frame_replay::recording::Error;
use frame_replay::target::Target;
use std::collections::HashMap;
use windows::Win32::Foundation::{CloseHandle, FILETIME, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Performance::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{PWSTR, w};

/// Share of the graphics card's 3D engine another program must hold, for `HOLD` checks in a row.
const GPU_PCT: f64 = 30.0;
/// Processor cores another program must hold for as long.
const CORES: f64 = 4.0;
const HOLD: u32 = 2;

fn programs() -> Result<Vec<(u32, String)>, Error> {
    let mut out = vec![];
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        CloseHandle(snap)?;
    }
    Ok(out)
}

/// Percent of the 3D engine by process, since the previous call.
struct Gpu(PDH_HQUERY, PDH_HCOUNTER);

impl Gpu {
    fn new() -> Result<Self, Error> {
        let (mut q, mut c) = (PDH_HQUERY::default(), PDH_HCOUNTER::default());
        unsafe {
            if PdhOpenQueryW(None, 0, &mut q) != 0 || PdhAddEnglishCounterW(q, w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"), 0, &mut c) != 0 {
                return Err("Windows gives no graphics card use by program".into());
            }
            PdhCollectQueryData(q);
        }
        Ok(Self(q, c))
    }

    fn read(&self) -> HashMap<u32, f64> {
        let mut by = HashMap::new();
        unsafe {
            PdhCollectQueryData(self.0);
            let (mut bytes, mut n) = (0, 0);
            PdhGetFormattedCounterArrayW(self.1, PDH_FMT_DOUBLE, &mut bytes, &mut n, None);
            let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
            let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(self.1, PDH_FMT_DOUBLE, &mut bytes, &mut n, Some(items)) == 0 {
                for i in std::slice::from_raw_parts(items, n as usize) {
                    let name = i.szName.to_string().unwrap_or_default();
                    let pid = name.strip_prefix("pid_").and_then(|s| s.split('_').next()).and_then(|s| s.parse::<u32>().ok());
                    if let Some(pid) = pid {
                        *by.entry(pid).or_default() += i.FmtValue.Anonymous.doubleValue;
                    }
                }
            }
        }
        by
    }
}

fn cpu_seconds(pid: u32) -> Option<f64> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let [mut a, mut b, mut kernel, mut user] = [FILETIME::default(); 4];
        let ok = GetProcessTimes(p, &mut a, &mut b, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(p);
        let s = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e7;
        ok.then(|| s(kernel) + s(user))
    }
}

fn exe_path(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut buf, mut n) = ([0u16; 1024], 1024);
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        ok.then(|| String::from_utf16_lossy(&buf[..n as usize]).to_lowercase())
    }
}

/// The program whose window the player is using.
fn in_front() -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid
}

fn main() -> Result<(), Error> {
    let mine: u32 = std::env::args().nth(1).ok_or("usage: stand-down <pid>")?.parse()?;
    let target = Target::open(mine)?;
    let end = |why: String| -> ! {
        unsafe {
            let _ = TerminateProcess(target.0, 1);
            WaitForSingleObject(target.0, 10_000);
        }
        println!("stood down: {why}");
        std::process::exit(3);
    };
    match watch(mine, &target, std::env::args().nth(2).is_none()) {
        Ok(None) => Ok(()),
        Ok(Some(why)) => end(why),
        Err(e) => end(format!("the watchdog could not check any more: {e}")),
    }
}

/// Why the program must end, or none when it ended by itself.
fn watch(mine: u32, target: &Target, for_ark: bool) -> Result<Option<String>, Error> {
    let gpu = Gpu::new()?;
    // Windows copies a crashed program to look at it. The copy comes from our folder, or names none and never runs.
    let own = exe_path(mine);
    let players = |pid: u32| exe_path(pid).map_or_else(|| cpu_seconds(pid).is_some_and(|s| s > 0.5), |p| Some(p) != own);
    let (mut cpu, mut held) = (HashMap::<u32, f64>::new(), HashMap::<u32, u32>::new());
    // Windows' own work, much of it caused by the game being watched.
    let quiet = |name: &str| matches!(name.to_lowercase().as_str(), "" | "system" | "dwm.exe" | "[system process]" | "memory compression" | "msmpeng.exe");
    for tick in 1u32.. {
        if unsafe { WaitForSingleObject(target.0, 250) } == WAIT_OBJECT_0 {
            return Ok(None);
        }
        let programs = programs()?;
        if let Some((pid, _)) = programs.iter().find(|(pid, n)| for_ark && *pid != mine && n.eq_ignore_ascii_case("ShooterGame.exe") && players(*pid)) {
            return Ok(Some(format!("another ARK started (pid {pid})")));
        }
        if tick % 4 != 0 {
            continue;
        }
        let (on_gpu, front) = (gpu.read(), in_front());
        for (pid, name) in programs.iter().filter(|(pid, n)| *pid != mine && *pid != std::process::id() && !quiet(n)) {
            let now = cpu_seconds(*pid).unwrap_or(0.0);
            let cores = cpu.insert(*pid, now).map_or(0.0, |was| now - was);
            let g = on_gpu.get(pid).copied().unwrap_or(0.0);
            let n = held.entry(*pid).or_default();
            *n = if g > GPU_PCT || (cores > CORES && *pid == front) { *n + 1 } else { 0 };
            if *n >= HOLD {
                return Ok(Some(format!("{name} is using {g:.0}% of the graphics card and {cores:.1} cores")));
            }
        }
    }
    Ok(None)
}

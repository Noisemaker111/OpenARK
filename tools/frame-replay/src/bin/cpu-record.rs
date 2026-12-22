//! Records where a running program's processor time goes, from outside it.
//!
//! `cpu-record stacks <pid> <seconds> <out.txt>`   every thread's call stacks, each weighted by the processor cycles
//!                                                 the thread really used since its previous sample (a waiting thread
//!                                                 weighs nothing). Lines: `<thread> <samples> <cycles> <root;...;leaf>`,
//!                                                 frames as `<module>+<hex offset>`.
//! `cpu-record snapshot <pid> <out.dmp>`           all of its memory and thread state, to work on without the program
use frame_replay::recording::Error;
use frame_replay::target::Target;
use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQueryEx};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;
use windows::core::HSTRING;

/// Stack bytes copied per sample; frames above that are not seen.
const STACK: usize = 64 << 10;
/// Zeroed room after the copy, so an unwind of a huge frame reads zeros instead of running off the buffer.
const ROOM: usize = 1 << 20;
const FRAMES: usize = 160;
/// Being stopped and restarted costs a thread up to about this many cycles; less than that is our doing, not work.
const OWN_COST: u64 = 60_000;

struct Image {
    name: String,
    base: u64,
    size: u64,
    /// The same file mapped here, for its code and unwind tables. Never run.
    here: u64,
    functions: &'static [IMAGE_RUNTIME_FUNCTION_ENTRY],
}

impl Image {
    fn function(&self, rva: u32) -> Option<&'static IMAGE_RUNTIME_FUNCTION_ENTRY> {
        let i = self.functions.partition_point(|f| f.BeginAddress <= rva).checked_sub(1)?;
        Some(&self.functions[i]).filter(|f| rva < f.EndAddress)
    }
}

/// The unwind table of a file mapped at `here`.
unsafe fn functions(here: u64) -> &'static [IMAGE_RUNTIME_FUNCTION_ENTRY] {
    unsafe {
        let mut size = 0;
        let table = ImageDirectoryEntryToDataEx(here as _, true, IMAGE_DIRECTORY_ENTRY_EXCEPTION, &mut size, None);
        if table.is_null() {
            return &[];
        }
        std::slice::from_raw_parts(table.cast(), size as usize / size_of::<IMAGE_RUNTIME_FUNCTION_ENTRY>())
    }
}

struct Thread {
    id: u32,
    h: HANDLE,
    cycles: u64,
}

#[repr(C, align(16))]
struct Aligned(CONTEXT);

fn threads(pid: u32, have: &mut Vec<Thread>) -> Result<(), Error> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?;
        let mut e = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snap, &mut e).is_ok();
        while more {
            if e.th32OwnerProcessID == pid && !have.iter().any(|t| t.id == e.th32ThreadID) {
                if let Ok(h) = OpenThread(THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME | THREAD_QUERY_INFORMATION, false, e.th32ThreadID) {
                    let mut cycles = 0;
                    let _ = QueryThreadCycleTime(h, &mut cycles);
                    have.push(Thread { id: e.th32ThreadID, h, cycles });
                }
            }
            more = Thread32Next(snap, &mut e).is_ok();
        }
        CloseHandle(snap)?;
    }
    Ok(())
}

/// Registers and the top of the stack, taken with the thread stopped for a few microseconds.
fn stop_and_copy(process: HANDLE, t: HANDLE, ctx: &mut Aligned, stack: &mut [u8]) -> Option<usize> {
    unsafe {
        if SuspendThread(t) == u32::MAX {
            return None;
        }
        ctx.0.ContextFlags = CONTEXT_FULL_AMD64;
        let copied = (|| {
            GetThreadContext(t, &mut ctx.0).ok()?;
            let mut m = MEMORY_BASIC_INFORMATION::default();
            if VirtualQueryEx(process, Some(ctx.0.Rsp as _), &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
                return None;
            }
            let n = ((m.BaseAddress as u64 + m.RegionSize as u64 - ctx.0.Rsp) as usize).min(STACK);
            ReadProcessMemory(process, ctx.0.Rsp as _, stack.as_mut_ptr() as _, n, None).ok()?;
            Some(n)
        })();
        ResumeThread(t);
        copied
    }
}

/// Walks a copied stack with the images mapped here. Registers that point into the real stack are moved onto the copy.
fn walk(images: &[Image], ctx: &mut CONTEXT, stack: &[u8], len: usize, out: &mut Vec<(u16, u32)>) {
    out.clear();
    let (from, to, len) = (ctx.Rsp, stack.as_ptr() as u64, len as u64);
    while out.len() < FRAMES && ctx.Rip != 0 {
        let at = images.partition_point(|m| m.base <= ctx.Rip);
        let Some((i, m)) = at.checked_sub(1).map(|i| (i, &images[i])).filter(|(_, m)| ctx.Rip < m.base + m.size) else {
            out.push((u16::MAX, 0));
            return;
        };
        let rva = (ctx.Rip - m.base) as u32;
        // After the first frame Rip is a return address: the call is just before it.
        let of = m.function(rva - !out.is_empty() as u32);
        // The function's own start, so every place inside it is one frame.
        out.push((i as u16, of.map_or(rva, |f| f.BeginAddress)));
        macro_rules! onto_copy {
            ($($r:ident)*) => { $(if (from..from + len).contains(&ctx.$r) { ctx.$r = ctx.$r - from + to; })* };
        }
        onto_copy!(Rsp Rbp Rbx Rsi Rdi R12 R13 R14 R15 Rax Rcx Rdx R8 R9 R10 R11);
        if ctx.Rsp < to || ctx.Rsp + 8 > to + len {
            return;
        }
        unsafe {
            match of {
                Some(f) => {
                    let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                    RtlVirtualUnwind(UNW_FLAG_NHANDLER, m.here, m.here + rva as u64, f, ctx, &mut data, &mut frame, None);
                }
                None => {
                    ctx.Rip = *(ctx.Rsp as *const u64);
                    ctx.Rsp += 8;
                }
            }
        }
    }
}

fn stacks(pid: u32, secs: f64, out: &str) -> Result<(), Error> {
    let target = Target::open(pid)?;
    let mut images: Vec<Image> = target
        .modules()?
        .into_iter()
        .map(|m| {
            let here = unsafe { LoadLibraryExW(&HSTRING::from(&m.path), None, DONT_RESOLVE_DLL_REFERENCES) }.map_or(0, |h| h.0 as u64);
            let functions = if here == 0 { &[][..] } else { unsafe { functions(here) } };
            Image { name: m.path.rsplit(['\\', '/']).next().unwrap_or("?").into(), base: m.base, size: m.size, here, functions }
        })
        .collect();
    images.sort_by_key(|m| m.base);
    let (mut ts, mut ctx, mut stack, mut frames) = (vec![], Aligned(CONTEXT::default()), vec![0u8; STACK + ROOM], vec![]);
    threads(pid, &mut ts)?;
    let mut seen: HashMap<(u32, Vec<(u16, u32)>), (u64, u64)> = HashMap::new();
    let (start, mut next, mut listed, mut rounds) = (Instant::now(), Instant::now(), Instant::now(), 0u64);
    while start.elapsed().as_secs_f64() < secs {
        if listed.elapsed() > Duration::from_secs(1) {
            threads(pid, &mut ts)?;
            listed = Instant::now();
        }
        for t in &mut ts {
            let mut now = 0;
            if unsafe { QueryThreadCycleTime(t.h, &mut now) }.is_err() || now - t.cycles < OWN_COST {
                continue; // it has not really run since its last sample
            }
            let used = now - t.cycles;
            t.cycles = now;
            let Some(n) = stop_and_copy(target.0, t.h, &mut ctx, &mut stack) else { continue };
            walk(&images, &mut ctx.0, &stack, n, &mut frames);
            let e = seen.entry((t.id, frames.clone())).or_default();
            e.0 += 1;
            e.1 += used;
        }
        rounds += 1;
        next = (next + Duration::from_millis(1)).max(Instant::now());
        while Instant::now() < next {
            std::hint::spin_loop();
        }
    }
    let took = start.elapsed().as_secs_f64();
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    writeln!(f, "# {took:.2} s, {rounds} rounds, {} threads", ts.len())?;
    for ((id, frames), (n, cycles)) in &seen {
        let names: Vec<String> =
            frames.iter().rev().map(|(i, rva)| images.get(*i as usize).map_or("?".into(), |m| format!("{}+{rva:x}", m.name))).collect();
        writeln!(f, "{id} {n} {cycles} {}", names.join(";"))?;
    }
    println!("{rounds} rounds in {took:.1} s, {} different stacks", seen.len());
    Ok(())
}

fn snapshot(pid: u32, out: &str) -> Result<(), Error> {
    use std::os::windows::io::AsRawHandle;
    let target = Target::open(pid)?;
    let f = std::fs::File::create(out)?;
    let kind = MiniDumpWithFullMemory | MiniDumpWithFullMemoryInfo | MiniDumpWithThreadInfo | MiniDumpWithHandleData;
    let t = Instant::now();
    unsafe { MiniDumpWriteDump(target.0, pid, HANDLE(f.as_raw_handle()), kind, None, None, None)? };
    println!("{} MB in {:.1} s", f.metadata()?.len() >> 20, t.elapsed().as_secs_f64());
    Ok(())
}

fn main() -> Result<(), Error> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["stacks", pid, secs, out] => stacks(pid.parse()?, secs.parse()?, out),
        ["snapshot", pid, out] => snapshot(pid.parse()?, out),
        _ => Err("usage: cpu-record stacks <pid> <seconds> <out.txt> | snapshot <pid> <out.dmp>".into()),
    }
}

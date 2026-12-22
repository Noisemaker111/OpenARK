//! Records where a running program's processor time goes, from outside it.
//!
//! `cpu-record stacks <pid> <seconds> <out.txt>`   every thread's call stacks, each weighted by the processor cycles
//!                                                 the thread really used since its previous sample (a waiting thread
//!                                                 weighs nothing). Lines: `<thread> <samples> <cycles> <root;...;leaf> <us>`,
//!                                                 frames as `<module>+<hex offset>`; the last number is how long it
//!                                                 was there by the clock, working or not.
//! `cpu-record player <pid> <out.txt> <rva>`       the same for at most 10 s on the player's own running game, only after a
//!                                                 yes to that one run. `rva` is the game's frame counter: its frames are
//!                                                 watched untouched first, and sampling ends at the first one that is
//!                                                 slower than those, or when a thread was held over a millisecond.
//! `cpu-record snapshot <pid> <out.dmp>`           all of its memory and thread state, to work on without the program
use frame_replay::pace::Pace;
use frame_replay::recording::Error;
use frame_replay::target::Target;
use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;
use windows::core::HSTRING;

/// Stack bytes copied per sample; frames above that are not seen. One multi-hit sweep or overlap in ARK uses 66 KB.
const STACK: usize = 256 << 10;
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

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationThread(thread: HANDLE, class: i32, out: *mut u64, size: u32, got: *mut u32) -> i32;
}

/// Reads memory of the other program. Nothing in it is stopped, locked or changed.
fn read<T: Copy + Default>(process: HANDLE, at: u64) -> Option<T> {
    let mut v = T::default();
    unsafe { ReadProcessMemory(process, at as _, (&raw mut v).cast(), size_of::<T>(), None) }.ok().map(|_| v)
}

/// Where a thread's stack begins (its highest address), looked up while it runs.
fn stack_base(process: HANDLE, thread: HANDLE) -> u64 {
    // THREAD_BASIC_INFORMATION: status, TEB, client id, affinity, priorities. The TEB keeps the stack's base at +8.
    let mut info = [0u64; 6];
    if unsafe { NtQueryInformationThread(thread, 0, info.as_mut_ptr(), 48, std::ptr::null_mut()) } < 0 {
        return 0;
    }
    read(process, info[1] + 8).unwrap_or(0)
}

struct Thread {
    id: u32,
    h: HANDLE,
    base: u64,
    cycles: u64,
}

#[repr(C, align(16))]
struct Aligned(CONTEXT);

fn threads(process: HANDLE, pid: u32, have: &mut Vec<Thread>) -> Result<(), Error> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?;
        let mut e = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snap, &mut e).is_ok();
        while more {
            if e.th32OwnerProcessID == pid && !have.iter().any(|t| t.id == e.th32ThreadID) {
                if let Ok(h) = OpenThread(THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME | THREAD_QUERY_INFORMATION, false, e.th32ThreadID) {
                    let mut cycles = 0;
                    let _ = QueryThreadCycleTime(h, &mut cycles);
                    have.push(Thread { id: e.th32ThreadID, h, base: stack_base(process, h), cycles });
                }
            }
            more = Thread32Next(snap, &mut e).is_ok();
        }
        CloseHandle(snap)?;
    }
    Ok(())
}

/// Registers and the top of the stack, taken with the thread stopped for a few microseconds. Until it runs again this
/// only asks for its registers and copies bytes into buffers that already exist.
fn stop_and_copy(process: HANDLE, thread: &Thread, ctx: &mut Aligned, stack: &mut [u8]) -> Option<usize> {
    let t = thread.h;
    unsafe {
        if SuspendThread(t) == u32::MAX {
            return None;
        }
        ctx.0.ContextFlags = CONTEXT_FULL_AMD64;
        let copied = (|| {
            GetThreadContext(t, &mut ctx.0).ok()?;
            let n = (thread.base.checked_sub(ctx.0.Rsp)? as usize).min(STACK);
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

/// `counter`: where the game keeps its frame number, for a run that must end when the game feels it.
fn stacks(target: Target, pid: u32, secs: f64, out: &str, counter: Option<u64>) -> Result<(), Error> {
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
    threads(target.0, pid, &mut ts)?;
    let (mut pace, clock, mut ended) = (Pace::default(), Instant::now(), None);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let counter = counter
        .map(|rva| images.iter().find(|m| m.name.eq_ignore_ascii_case("ShooterGame.exe")).map(|m| m.base + rva).ok_or("no ShooterGame.exe in it"))
        .transpose()?;
    let frame = |at: u64| read::<u64>(target.0, at).ok_or("the game's frame number can't be read");
    if let Some(at) = counter {
        // Nothing may come between stopping a thread and letting it go again.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL)? };
        while !pace.ready() {
            pace.see(frame(at)?, ms(clock), false)?;
            std::thread::sleep(Duration::from_millis(1)); // watch-run: ok (another program's memory; it announces nothing)
        }
        for t in &mut ts {
            let _ = unsafe { QueryThreadCycleTime(t.h, &mut t.cycles) };
        }
    }
    let mut seen: HashMap<(u32, Vec<(u16, u32)>), (u64, u64, u64)> = HashMap::new();
    // Where each thread was last seen: until it runs again, that is where it waits.
    let mut at: HashMap<u32, Vec<(u16, u32)>> = HashMap::new();
    let mut round = Instant::now();
    let (start, mut next, mut listed, mut rounds) = (Instant::now(), Instant::now(), Instant::now(), 0u64);
    let mut longest = 0f64;
    'sampling: while start.elapsed().as_secs_f64() < secs {
        if let Some(at) = counter
            && let Err(why) = pace.see(frame(at)?, ms(clock), true)
        {
            ended = Some(why);
            break;
        }
        if listed.elapsed() > Duration::from_secs(1) {
            threads(target.0, pid, &mut ts)?;
            listed = Instant::now();
        }
        let since = std::mem::replace(&mut round, Instant::now()).elapsed().as_micros() as u64;
        for t in &mut ts {
            let mut now = 0;
            if unsafe { QueryThreadCycleTime(t.h, &mut now) }.is_err() || now - t.cycles < OWN_COST {
                // It has not really run since its last sample.
                if let Some(e) = at.get(&t.id).and_then(|here| seen.get_mut(&(t.id, here.clone()))) {
                    e.2 += since;
                }
                continue;
            }
            let used = now - t.cycles;
            t.cycles = now;
            let held = Instant::now();
            let n = stop_and_copy(target.0, t, &mut ctx, &mut stack);
            let held = ms(held);
            longest = longest.max(held);
            if counter.is_some()
                && let Err(why) = Pace::held(held)
            {
                ended = Some(why);
                break 'sampling;
            }
            let Some(n) = n else { continue };
            walk(&images, &mut ctx.0, &stack, n, &mut frames);
            let e = seen.entry((t.id, frames.clone())).or_default();
            e.0 += 1;
            e.1 += used;
            e.2 += since;
            at.insert(t.id, frames.clone());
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
    for ((id, frames), (n, cycles, clock)) in &seen {
        let names: Vec<String> =
            frames.iter().rev().map(|(i, rva)| images.get(*i as usize).map_or("?".into(), |m| format!("{}+{rva:x}", m.name))).collect();
        writeln!(f, "{id} {n} {cycles} {} {clock}", names.join(";"))?;
    }
    println!("{rounds} rounds in {took:.1} s, {} different stacks, no thread held over {longest:.2} ms", seen.len());
    if counter.is_some() {
        println!("{}", pace.report());
        println!("{}", ended.map_or("ran to the end".into(), |why| format!("ended early: {why}")));
    }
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
        ["stacks", pid, secs, out] => stacks(Target::open(pid.parse()?)?, pid.parse()?, secs.parse()?, out, None),
        ["player", pid, out, counter] => stacks(Target::player(pid.parse()?)?, pid.parse()?, 10.0, out, Some(u64::from_str_radix(counter, 16)?)),
        ["snapshot", pid, out] => snapshot(pid.parse()?, out),
        _ => Err("usage: cpu-record stacks <pid> <seconds> <out.txt> | player <pid> <out.txt> <frame counter rva> | snapshot <pid> <out.dmp>".into()),
    }
}

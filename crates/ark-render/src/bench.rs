//! `-arkbench`: plays `ark-bench.txt` (next to the exe) on the game thread, the same
//! way every time, and appends each measured stretch to `ark-bench-results.txt`.
//!
//! The game thread is reached by replacing `UGameEngine::Tick` in the engine's vtable;
//! each tick runs due script steps, then the game's own Tick. Console commands go
//! through the local player controller's `ConsoleCommand`, exactly as if typed, so a
//! script can use every cheat the game has (teleport, time of day, spawning a base).
use crate::bench_script::{self, Step};
use crate::game::{field, slot};
use crate::sampler::{Counts, Sampler};
use core::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

type Tick = unsafe extern "system" fn(*mut c_void, f32, bool);
type GetPlayerController = unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void;
type ConsoleCommand = unsafe extern "system" fn(*mut c_void, *mut FString, *const FString, bool) -> *mut FString;
type SetControlRotation = unsafe extern "system" fn(*mut c_void, *const [f32; 3]);
type Free = unsafe extern "system" fn(*mut c_void);
type RequestExit = unsafe extern "system" fn(bool);

/// `FString`: a `TArray<TCHAR>` whose count includes the terminating zero.
#[repr(C)]
pub struct FString {
    data: *mut u16,
    num: i32,
    max: i32,
}

struct Engine {
    tick: Tick,
    world: usize,
    get_pc: GetPlayerController,
    free: Free,
    exit: RequestExit,
}

struct Run {
    steps: Vec<Step>,
    next: usize,
    since: Instant,
    measuring: Option<(crate::hooks::Snapshot, Vec<Counts>)>,
    waiting_logged: bool,
    /// Samples the game thread (and the render thread when it has one), started on the
    /// first tick so it knows which thread is the game thread.
    sampler: Option<(Sampler, Vec<&'static str>)>,
}

static ENGINE: OnceLock<Engine> = OnceLock::new();
static RUN: Mutex<Option<Run>> = Mutex::new(None);

pub fn requested() -> bool {
    crate::has_switch("-arkbench")
}

pub fn install() {
    if !crate::in_shootergame() {
        crate::log("bench: not inside ShooterGame.exe");
        return;
    }
    let path = crate::exe_dir().join("ark-bench.txt");
    let steps = match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| bench_script::parse(&t)) {
        Ok(s) => s,
        Err(e) => {
            crate::log(&format!("bench: {}: {e}", path.display()));
            return;
        }
    };
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);
    let (Some(tick), Some(world), Some(get_pc), Some(free), Some(exit)) = (
        at("?Tick@UGameEngine@@UEAAXM_N@Z"),
        at("?GWorld@@3VUWorldProxy@@A"),
        at("?GetPlayerController@UGameplayStatics@@SAPEAVAPlayerController@@PEAVUObject@@H@Z"),
        at("?Free@FMemory@@SAXPEAX@Z"),
        at("?RequestExit@FWindowsPlatformMisc@@SAX_N@Z"),
    ) else {
        crate::log("bench: symbols missing");
        return;
    };
    // GEngine is a UShooterEngine or a plain UGameEngine; both inherit this Tick.
    let mut patched = 0;
    for vt in ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"].into_iter().filter_map(|n| at(n)) {
        let entry = (vt + slot::UEngine_Tick * 8) as *mut usize;
        if unsafe { *entry } != tick {
            continue;
        }
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        let mut old = 0;
        if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
            unsafe { *entry = engine_tick as Tick as usize };
            patched += 1;
        }
    }
    if patched == 0 {
        crate::log(&format!("bench: no engine vtable holds UGameEngine::Tick at slot {}", slot::UEngine_Tick));
        return;
    }
    unsafe {
        ENGINE
            .set(Engine {
                tick: std::mem::transmute::<usize, Tick>(tick),
                world,
                get_pc: std::mem::transmute::<usize, GetPlayerController>(get_pc),
                free: std::mem::transmute::<usize, Free>(free),
                exit: std::mem::transmute::<usize, RequestExit>(exit),
            })
            .ok();
    }
    crate::log(&format!("bench: {} steps from {}, engine tick hooked", steps.len(), path.display()));
    *RUN.lock().unwrap() = Some(Run { steps, next: 0, since: Instant::now(), measuring: None, waiting_logged: false, sampler: None });
}

fn start_sampler() -> Option<(Sampler, Vec<&'static str>)> {
    let s = crate::symbols()?;
    let base = crate::exe_base();
    let size = unsafe {
        let pe = base + *((base + 0x3c) as *const u32) as usize;
        *((pe + 24 + 56) as *const u32) as u64
    };
    let mut ids = vec![unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }];
    let mut names = vec!["game thread"];
    if let Some(r) = s.rva("?GRenderThreadId@@3IA") {
        let id = unsafe { *((base + r as usize) as *const u32) };
        if id != 0 && id != ids[0] {
            ids.push(id);
            names.push("render thread");
        }
    }
    let sampler = Sampler::start(&ids, base as u64, base as u64 + size, 1)?;
    crate::log(&format!("bench: sampling {}", names.join(" and ")));
    Some((sampler, names))
}

/// Function name for an RVA in the exe, from the PDB's public symbols.
fn function_name(rva: u32) -> String {
    static BY_RVA: OnceLock<Vec<(u32, &'static str)>> = OnceLock::new();
    let table = BY_RVA.get_or_init(|| {
        let mut v: Vec<(u32, &'static str)> = crate::symbols().map(|s| s.iter().collect::<Vec<_>>()).unwrap_or_default().into_iter().map(|(n, r)| (r, n)).collect();
        v.sort_unstable();
        v
    });
    let i = table.partition_point(|(r, _)| *r <= rva);
    let Some((start, name)) = i.checked_sub(1).map(|i| table[i]) else { return format!("{rva:#x}") };
    let pretty = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_else(|_| name.to_string());
    if start == rva { pretty } else { format!("{pretty}+{:#x}", rva - start) }
}

fn hot_functions(names: &[&str], counts: &[Counts]) -> String {
    let mut out = String::new();
    for (name, c) in names.iter().zip(counts) {
        let share = |n: u64| n as f64 * 100.0 / c.samples.max(1) as f64;
        for (kind, map) in [("time inside, including what it calls", &c.inclusive), ("time in the function itself (or in OS/driver calls it makes)", &c.exclusive)] {
            let mut rows: Vec<(u32, u64)> = map.iter().map(|(k, v)| (*k, *v)).collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1));
            out += &format!("\n{name}, {} samples, {kind}:\n", c.samples);
            for (rva, n) in rows.into_iter().take(30) {
                out += &format!("{:5.1}%  {}\n", share(n), function_name(rva));
            }
        }
    }
    out
}

unsafe extern "system" fn engine_tick(this: *mut c_void, dt: f32, idle: bool) {
    let e = ENGINE.get().expect("hooked only after ENGINE is set");
    if let Ok(mut run) = RUN.try_lock() {
        if let Some(r) = run.as_mut() {
            step(e, r);
        }
    }
    unsafe { (e.tick)(this, dt, idle) }
}

fn controller(e: &Engine) -> Option<*mut c_void> {
    let world = unsafe { *(e.world as *const *mut c_void) };
    if world.is_null() {
        return None;
    }
    let pc = unsafe { (e.get_pc)(world, 0) };
    (!pc.is_null()).then_some(pc)
}

fn pawn(pc: *mut c_void) -> bool {
    !unsafe { *((pc as *const u8).add(field::AController_Pawn) as *const *const c_void) }.is_null()
}

fn virtual_fn(object: *mut c_void, slot: usize) -> usize {
    unsafe { *(*(object as *const *const usize)).add(slot) }
}

fn console(e: &Engine, pc: *mut c_void, cmd: &str) -> String {
    let mut wide: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
    let arg = FString { data: wide.as_mut_ptr(), num: wide.len() as i32, max: wide.len() as i32 };
    let mut ret = FString { data: std::ptr::null_mut(), num: 0, max: 0 };
    let f: ConsoleCommand = unsafe { std::mem::transmute(virtual_fn(pc, slot::APlayerController_ConsoleCommand)) };
    unsafe { f(pc, &mut ret, &arg, true) };
    if ret.data.is_null() {
        return String::new();
    }
    let n = (ret.num - 1).max(0) as usize;
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ret.data, n) });
    unsafe { (e.free)(ret.data as *mut c_void) };
    out
}

fn results(text: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(crate::exe_dir().join("ark-bench-results.txt")) {
        let _ = f.write_all(text.as_bytes());
    }
}

/// Runs every step that is due this tick; stops at the first that has to wait.
fn step(e: &Engine, r: &mut Run) {
    if r.sampler.is_none() {
        r.sampler = start_sampler();
    }
    let sampled = |r: &Run| r.sampler.as_ref().map(|(s, _)| s.counts()).unwrap_or_default();
    while let Some(s) = r.steps.get(r.next).cloned() {
        let elapsed = r.since.elapsed().as_secs_f64();
        let pc = controller(e);
        let done = match &s {
            Step::WaitController => pc.is_some(),
            Step::WaitPawn => pc.is_some_and(pawn),
            Step::Wait(secs) => elapsed >= *secs,
            Step::Cmd(c) => match pc {
                Some(pc) => {
                    let out = console(e, pc, c);
                    crate::log(&format!("bench: `{c}` -> {}", if out.is_empty() { "(no output)" } else { &out }));
                    true
                }
                None => false,
            },
            Step::Look { pitch, yaw } => match pc {
                Some(pc) => {
                    let f: SetControlRotation = unsafe { std::mem::transmute(virtual_fn(pc, slot::AController_SetControlRotation)) };
                    unsafe { f(pc, &[*pitch, *yaw, 0.0]) };
                    true
                }
                None => false,
            },
            Step::Where => match pc {
                Some(pc) => {
                    let read = |p: *const u8, off: usize| unsafe { *(p.add(off) as *const usize) } as *const u8;
                    let view = unsafe { *((pc as *const u8).add(field::AController_ControlRotation) as *const [f32; 3]) };
                    let pawn = read(pc as *const u8, field::AController_Pawn);
                    let root = if pawn.is_null() { std::ptr::null() } else { read(pawn, field::AActor_RootComponent) };
                    let at = if root.is_null() { None } else { Some(unsafe { *(root.add(field::USceneComponent_RelativeLocation) as *const [f32; 3]) }) };
                    match at {
                        Some([x, y, z]) => crate::log(&format!(
                            "bench: where: cmd cheat SetPlayerPos {x:.0} {y:.0} {z:.0} / look {:.1} {:.1}",
                            view[0], view[1]
                        )),
                        None => crate::log("bench: where: no pawn yet"),
                    }
                    true
                }
                None => false,
            },
            Step::Measure { name, seconds } => match &r.measuring {
                None => {
                    r.measuring = Some((crate::hooks::snapshot(), sampled(r)));
                    false
                }
                Some((start, samples)) if elapsed >= *seconds => {
                    let mut text = crate::hooks::report(name, start, &crate::hooks::snapshot());
                    if let Some((_, names)) = &r.sampler {
                        let now = sampled(r);
                        let diff: Vec<Counts> = now.iter().zip(samples.iter().chain(std::iter::repeat(&Counts::default()))).map(|(n, s)| n.since(s)).collect();
                        text += &hot_functions(names, &diff);
                        text += "\n";
                    }
                    results(&text);
                    r.measuring = None;
                    true
                }
                Some(_) => false,
            },
            Step::Quit => {
                crate::log("bench: done, closing the game");
                unsafe { (e.exit)(false) };
                r.next = r.steps.len();
                return;
            }
        };
        if !done {
            if !r.waiting_logged {
                crate::log(&format!("bench: waiting on step {}: {s:?}", r.next + 1));
                r.waiting_logged = true;
            }
            return;
        }
        r.next += 1;
        r.since = Instant::now();
        r.waiting_logged = false;
    }
}

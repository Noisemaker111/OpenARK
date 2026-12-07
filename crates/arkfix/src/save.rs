//! Autosaves without the freeze: the world is serialised by a forked copy of the server.
//!
//! `AShooterGameMode::SaveWorld` spends ~1.16 s of a map's game thread in
//! `UWorld::SaveToFile` turning every object into bytes (docs/findings.md); the file write
//! after it already runs on a task thread. Here `SaveToFile` forks instead: the child is a
//! copy-on-write snapshot of the whole process taken between two statements of the game
//! thread, so it holds exactly the world the stock save would have serialised. The child
//! runs the original `SaveToFile`, writes the bytes to the temp file and renames it over
//! the save (what `FWriteFileTask::DoTask` does), and exits; the parent returns an empty
//! write task and keeps ticking.
//!
//! Soundness, given that only the forking thread exists in the child:
//! - Nothing the child does can reach players or the parent: every socket is pointed at
//!   /dev/null before it runs, it never ticks, it leaves with `_exit` (no destructors,
//!   no engine shutdown), and its log file handles go to /dev/null too.
//! - A lock another thread held at the fork can never be released in the child, so a
//!   child blocked in `futex` is dead; the parent sees that (or any failed exit), kills it
//!   and runs the stock save on the game thread. jemalloc and glibc are fork-safe.
//! - Saves land in order: every `SaveWorld` first waits for a save still being written.
//! - Saves something waits on stay as they were: admin/RCON `SaveWorld` (the panel's
//!   save-before-change and handover expect the file when the command returns),
//!   `SaveWorld(true)`, and the save on the way out (shutdown signal or exit requested).
//!
//! Each background save writes `<map>/background-save.json`; `arkfix_mask` bit 20 turns
//! it off for A/B runs.
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

/// `AShooterGameMode::SaveWorld(bool)`.
const SAVE_WORLD: usize = 0xe64830;
/// `UShooterCheatManager::SaveWorld()`: the admin command, RCON included.
const CHEAT_SAVE_WORLD: usize = 0xd91710;
/// `UWorld::SaveToFile(const FString& File, const FString& TempFile, const TArray<..>&)`
/// returning `TSharedPtr<FWriteFileTaskInfo>` (sret in rdi).
const SAVE_TO_FILE: usize = 0x298ff80;
/// `TGraphTask<FWriteFileTask>::FConstructor::ConstructAndDispatchWhenReady(TSharedRef<
/// FWriteFileTaskInfo>, FString& File, FString& TempFile, bool bCopy)`, called once at the
/// end of `SaveToFile`.
const DISPATCH_WRITE: usize = 0x29a8bd0;
/// Set by the server's signal handler; `AShooterGameMode::Tick` saves, then requests exit.
const EXIT_SAVE_PENDING: usize = 0x5938b27;
/// `GIsRequestingExit`.
const REQUESTING_EXIT: usize = 0x5938b26;
/// `AShooterGameMode::SaveWorld` in the Linux vtable (what `Tick` calls).
const SAVE_WORLD_VSLOT: usize = 0xd80;

static SAVE_WORLD_ORIG: AtomicUsize = AtomicUsize::new(0);
static CHEAT_SAVE_WORLD_ORIG: AtomicUsize = AtomicUsize::new(0);
static SAVE_TO_FILE_ORIG: AtomicUsize = AtomicUsize::new(0);
static DISPATCH_WRITE_ORIG: AtomicUsize = AtomicUsize::new(0);

/// >0 while a save that someone waits on runs (admin command, fallback).
static SYNC: AtomicU32 = AtomicU32::new(0);
/// `SaveWorld`'s own argument for the call in progress (true: the caller waits for the file).
static WAIT_ARG: AtomicBool = AtomicBool::new(false);
static IN_CHILD: AtomicBool = AtomicBool::new(false);
/// The child's result of writing the file (see `Exit`).
static CHILD_WRITE: AtomicI32 = AtomicI32::new(Exit::NoWrite as i32);

#[repr(i32)]
#[derive(Clone, Copy)]
enum Exit {
    Ok = 0,
    NoWrite = 3,
    Open = 4,
    Write = 5,
    Sync = 6,
    Rename = 7,
    Path = 8,
    Orphan = 9,
}

fn exit_reason(code: i32) -> &'static str {
    match code {
        0 => "ok",
        3 => "SaveToFile returned without writing",
        4 => "could not create the temp file",
        5 => "write to the temp file failed",
        6 => "fsync of the temp file failed",
        7 => "rename over the save failed",
        8 => "save path not understood",
        9 => "server gone before the child started",
        _ => "unknown exit code",
    }
}

struct Child {
    pid: i32,
    started: Instant,
    fork_ms: f64,
    game_mode: usize,
    file: String,
}

static CHILD: Mutex<Option<Child>> = Mutex::new(None);
/// The game mode whose save must be redone on the game thread (the child failed).
static REDO: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct FString {
    data: *const u32,
    num: i32,
    max: i32,
}

#[repr(C)]
struct ByteArray {
    data: *const u8,
    num: i32,
    max: i32,
}

/// `FWriteFileTaskInfo`: the save's bytes in five arrays written back to back, then the
/// completion event.
#[repr(C)]
struct WriteFileTaskInfo {
    parts: [ByteArray; 5],
    completion: usize,
}

unsafe fn fstring(s: *const FString) -> String {
    let s = unsafe { &*s };
    if s.data.is_null() || s.num <= 1 {
        return String::new();
    }
    let chars = unsafe { std::slice::from_raw_parts(s.data, (s.num - 1) as usize) };
    chars.iter().map(|&c| char::from_u32(c).unwrap_or('?')).collect::<String>().replace('\\', "/")
}

pub fn install() -> u32 {
    let hooks: [(&str, usize, &[u8], usize, &AtomicUsize); 4] = [
        ("AShooterGameMode::SaveWorld waits for a background save still being written", SAVE_WORLD, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56], save_world as *const () as usize, &SAVE_WORLD_ORIG),
        ("UShooterCheatManager::SaveWorld (admin/RCON) saves on the game thread as before", CHEAT_SAVE_WORLD, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53], cheat_save_world as *const () as usize, &CHEAT_SAVE_WORLD_ORIG),
        ("UWorld::SaveToFile serialises autosaves in a forked copy of the server", SAVE_TO_FILE, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56], save_to_file as *const () as usize, &SAVE_TO_FILE_ORIG),
        ("FWriteFileTask dispatch writes the save directly in the forked copy", DISPATCH_WRITE, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56], dispatch_write as *const () as usize, &DISPATCH_WRITE_ORIG),
    ];
    let mut originals = Vec::new();
    for (name, addr, prologue, replacement, orig) in hooks {
        // SAFETY: each address is the named function in this server build; `attach_hook`
        // refuses a different build by its first bytes and routes through the host registry.
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, orig) } {
            Ok(()) => {
                originals.push(name);
            }
            Err(e) => {
                eprintln!("arkfix: skipped \"{name}\": {e}");
                // Without every piece the fork path is unsound; the stock save stays.
                SAVE_TO_FILE_ENABLED.store(false, Ordering::Relaxed);
            }
        }
    }
    let count = originals.len() as u32;
    for name in originals {
        eprintln!("arkfix: {name}");
    }
    count
}

/// Finishes any in-flight forked save child before this `libarkfix.so` generation is swapped out.
pub fn deactivate() {
    finish_child(true);
}

static SAVE_TO_FILE_ENABLED: AtomicBool = AtomicBool::new(true);

fn forkable() -> bool {
    SAVE_TO_FILE_ENABLED.load(Ordering::Relaxed)
        && crate::active(crate::BIT_FORK_SAVE)
        && SYNC.load(Ordering::Relaxed) == 0
        && !WAIT_ARG.load(Ordering::Relaxed)
        && !IN_CHILD.load(Ordering::Relaxed)
        // SAFETY: two bool globals of the server.
        && unsafe { *(EXIT_SAVE_PENDING as *const u8) == 0 && *(REQUESTING_EXIT as *const u8) == 0 }
}

extern "C" fn save_world(gm: usize, wait: u8) {
    // A new save must not start while the last one's rename is still to come.
    finish_child(true);
    GAME_MODE.store(gm, Ordering::Relaxed);
    let prev = WAIT_ARG.swap(wait != 0, Ordering::Relaxed);
    let orig: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SAVE_WORLD_ORIG.load(Ordering::Relaxed)) };
    orig(gm, wait);
    WAIT_ARG.store(prev, Ordering::Relaxed);
}

extern "C" fn cheat_save_world(cm: usize) {
    SYNC.fetch_add(1, Ordering::Relaxed);
    let orig: extern "C" fn(usize) = unsafe { std::mem::transmute(CHEAT_SAVE_WORLD_ORIG.load(Ordering::Relaxed)) };
    orig(cm);
    SYNC.fetch_sub(1, Ordering::Relaxed);
}

type SaveToFile = extern "C" fn(*mut [usize; 2], usize, *const FString, *const FString, usize) -> *mut [usize; 2];

extern "C" fn save_to_file(ret: *mut [usize; 2], world: usize, file: *const FString, temp: *const FString, classes: usize) -> *mut [usize; 2] {
    let orig: SaveToFile = unsafe { std::mem::transmute(SAVE_TO_FILE_ORIG.load(Ordering::Relaxed)) };
    if !forkable() {
        return orig(ret, world, file, temp, classes);
    }
    let game_mode = GAME_MODE.load(Ordering::Relaxed);
    let t0 = Instant::now();
    // SAFETY: fork in a multi-threaded process; the child only runs `child_main`.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        eprintln!("arkfix: background save: fork failed ({}), saving on the game thread", std::io::Error::last_os_error());
        return orig(ret, world, file, temp, classes);
    }
    if pid == 0 {
        child_main(orig, world, file, temp, classes);
    }
    let fork_ms = t0.elapsed().as_secs_f64() * 1e3;
    let name = unsafe { fstring(file) };
    *CHILD.lock().unwrap() = Some(Child { pid, started: t0, fork_ms, game_mode, file: name });
    // An empty TSharedPtr<FWriteFileTaskInfo>: SaveWorld skips it when it waits for writes.
    unsafe { *ret = [0, 0] };
    ret
}

fn child_main(orig: SaveToFile, world: usize, file: *const FString, temp: *const FString, classes: usize) -> ! {
    IN_CHILD.store(true, Ordering::Relaxed);
    unsafe {
        let parent = libc::getppid();
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        if parent == 1 {
            libc::_exit(Exit::Orphan as i32);
        }
        // The server's crash handler would write a crash report for the parent; a failed
        // child just dies, and the parent saves the stock way.
        for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL, libc::SIGFPE, libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGPIPE] {
            libc::signal(sig, libc::SIG_DFL);
        }
        silence_fds();
        let mut out = [0usize; 2];
        orig(&mut out, world, file, temp, classes);
        libc::_exit(CHILD_WRITE.load(Ordering::Relaxed));
    }
}

/// Points every socket and log file the child inherited at /dev/null, so nothing it does
/// reaches players, RCON clients, Steam or the server's log. stdin/out/err stay.
unsafe fn silence_fds() {
    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        return;
    }
    let Ok(dir) = std::fs::read_dir("/proc/self/fd") else { return };
    let fds: Vec<i32> = dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()).collect();
    for fd in fds {
        if fd <= 2 || fd == null {
            continue;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            continue;
        }
        let is_socket = st.st_mode & libc::S_IFMT == libc::S_IFSOCK;
        let is_log = std::fs::read_link(format!("/proc/self/fd/{fd}")).is_ok_and(|p| p.extension().is_some_and(|e| e == "log"));
        if is_socket || is_log {
            unsafe { libc::dup2(null, fd) };
        }
    }
}

type DispatchWrite = extern "C" fn(*mut usize, usize, *const [usize; 2], *const FString, *const FString, *const u8) -> *mut usize;

/// In the child, writes the save the way `FWriteFileTask::DoTask` would (temp file, then
/// rename over the save) and dispatches nothing; elsewhere, the original dispatch.
extern "C" fn dispatch_write(ret: *mut usize, ctor: usize, info: *const [usize; 2], file: *const FString, temp: *const FString, copy: *const u8) -> *mut usize {
    if !IN_CHILD.load(Ordering::Relaxed) {
        let orig: DispatchWrite = unsafe { std::mem::transmute(DISPATCH_WRITE_ORIG.load(Ordering::Relaxed)) };
        return orig(ret, ctor, info, file, temp, copy);
    }
    let code = unsafe { write_save(&*((*info)[0] as *const WriteFileTaskInfo), &fstring(file), &fstring(temp)) };
    CHILD_WRITE.store(code as i32, Ordering::Relaxed);
    unsafe { *ret = 0 };
    ret
}

unsafe fn write_save(info: &WriteFileTaskInfo, file: &str, temp: &str) -> Exit {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if file.is_empty() || temp.is_empty() || file == temp {
        return Exit::Path;
    }
    let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(temp) else {
        return Exit::Open;
    };
    for part in &info.parts {
        if part.data.is_null() || part.num <= 0 {
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(part.data, part.num as usize) };
        if f.write_all(bytes).is_err() {
            return Exit::Write;
        }
    }
    if f.sync_all().is_err() {
        return Exit::Sync;
    }
    drop(f);
    if std::fs::rename(temp, file).is_err() {
        return Exit::Rename;
    }
    Exit::Ok
}

/// The game mode of the save in progress, for redoing it if the child fails.
static GAME_MODE: AtomicUsize = AtomicUsize::new(0);

/// Called from `AShooterGameMode::Tick` on the game thread.
pub fn tick(_gm: usize) {
    finish_child(false);
    let redo = REDO.swap(0, Ordering::Relaxed);
    if redo != 0 {
        SYNC.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the game mode's own SaveWorld through its vtable, as Tick calls it.
        unsafe {
            let vt = *(redo as *const usize);
            let f: extern "C" fn(usize, u8) = std::mem::transmute(*((vt + SAVE_WORLD_VSLOT) as *const usize));
            f(redo, 0);
        }
        SYNC.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Collects a finished child (or, with `block`, waits for it). A child that exited badly
/// or is stuck on a lock no thread will release is replaced by a stock save next tick.
fn finish_child(block: bool) {
    let mut g = CHILD.lock().unwrap();
    let Some(c) = g.as_ref() else { return };
    let pidfd = if block { unsafe { libc::syscall(libc::SYS_pidfd_open, c.pid, 0) as i32 } } else { -1 };
    let outcome = loop {
        let mut status = 0;
        let r = unsafe { libc::waitpid(c.pid, &mut status, libc::WNOHANG) };
        if r == c.pid {
            break if libc::WIFEXITED(status) {
                Ok(libc::WEXITSTATUS(status))
            } else {
                Err(format!("killed by signal {}", libc::WTERMSIG(status)))
            };
        }
        if r < 0 {
            break Err(format!("waitpid failed: {}", std::io::Error::last_os_error()));
        }
        if deadlocked(c.pid) {
            unsafe {
                libc::kill(c.pid, libc::SIGKILL);
                libc::waitpid(c.pid, &mut status, 0);
            }
            break Err("blocked on a lock held by another thread at the fork".into());
        }
        if !block {
            return;
        }
        // Wake on the child's exit; look again for a deadlock every 100 ms meanwhile.
        let mut p = libc::pollfd { fd: pidfd, events: libc::POLLIN, revents: 0 };
        if pidfd < 0 || unsafe { libc::poll(&mut p, 1, 100) } < 0 {
            let mut status = 0;
            unsafe { libc::waitpid(c.pid, &mut status, 0) };
            break if libc::WIFEXITED(status) { Ok(libc::WEXITSTATUS(status)) } else { Err("killed".into()) };
        }
    };
    if pidfd >= 0 {
        unsafe { libc::close(pidfd) };
    }
    let c = g.take().unwrap();
    drop(g);
    let total_ms = c.started.elapsed().as_secs_f64() * 1e3;
    let (ok, why) = match outcome {
        Ok(0) => (true, "ok".to_string()),
        Ok(code) => (false, exit_reason(code).to_string()),
        Err(e) => (false, e),
    };
    let bytes = std::fs::metadata(&c.file).map(|m| m.len()).unwrap_or(0);
    if ok {
        eprintln!("arkfix: background save of {} done: game thread {:.1} ms (fork), written {:.0} ms later, {} bytes", c.file, c.fork_ms, total_ms, bytes);
    } else {
        eprintln!("arkfix: background save of {} failed ({why}); saving on the game thread instead", c.file);
        if c.game_mode != 0 {
            REDO.store(c.game_mode, Ordering::Relaxed);
        }
    }
    write_receipt(&c, ok, &why, total_ms, bytes);
}

/// A process with one thread waiting in `futex` waits for something only another thread
/// could do; the child has no other threads.
fn deadlocked(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    let state = stat.rsplit_once(") ").and_then(|(_, rest)| rest.chars().next());
    if state != Some('S') {
        return false;
    }
    std::fs::read_to_string(format!("/proc/{pid}/syscall")).is_ok_and(|s| s.split_whitespace().next() == Some("202"))
}

fn write_receipt(c: &Child, ok: bool, why: &str, total_ms: f64, bytes: u64) {
    let Some(dir) = crate::live_settings_path().and_then(|p| p.parent().map(|d| d.to_path_buf())) else { return };
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let file = c.file.replace('\\', "\\\\").replace('"', "\\\"");
    let why = why.replace('"', "'");
    let json = format!(
        "{{\"at\":{at},\"ok\":{ok},\"result\":\"{why}\",\"file\":\"{file}\",\"bytes\":{bytes},\"game_thread_ms\":{:.2},\"written_after_ms\":{total_ms:.0}}}\n",
        c.fork_ms
    );
    let _ = std::fs::write(dir.join("background-save.json"), json);
}

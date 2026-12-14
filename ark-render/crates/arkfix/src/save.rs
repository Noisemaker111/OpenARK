//! Fork-based background autosaves that serialise the world off the game thread with deadlock fallback.
use crate::hook::Prologue;
use crate::hotswap::attach_hook;
use ark_contracts::kv::{atomic_write_logged, now_unix_s};
use ark_contracts::paths::{BACKGROUND_SAVE_JSON, resolve_state_dir};
use ark_contracts::receipts::BackgroundSaveReceipt;
use ark_server_abi::offsets::{EXIT_SAVE_PENDING, REQUESTING_EXIT};
use ark_server_abi::ue::{FString, make_fstring};
use ark_server_abi::watch::DirWatch;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const HANDOVER_SAVE_REQ: &str = "handover-save.req";
pub const HANDOVER_SAVE_DONE: &str = "handover-save.done";
/// The handover's save goes here (state dir), not over the map's save: it leaves out what the
/// standby has from warm.ark, so the map's save stays the last whole-world autosave.
pub const HANDOVER_SAVE_ARK: &str = "handover-save.ark";

const SAVE_WORLD: usize = 0xe64830;
const CHEAT_SAVE_WORLD: usize = 0xd91710;
const SAVE_TO_FILE: usize = 0x298ff80;
const DISPATCH_WRITE: usize = 0x29a8bd0;
const SAVE_WORLD_VSLOT: usize = 0xd80;

static SAVE_WORLD_ORIG: AtomicUsize = AtomicUsize::new(0);
static CHEAT_SAVE_WORLD_ORIG: AtomicUsize = AtomicUsize::new(0);
static SAVE_TO_FILE_ORIG: AtomicUsize = AtomicUsize::new(0);
static DISPATCH_WRITE_ORIG: AtomicUsize = AtomicUsize::new(0);

static SYNC: AtomicU32 = AtomicU32::new(0);
static WAIT_ARG: AtomicBool = AtomicBool::new(false);
static IN_CHILD: AtomicBool = AtomicBool::new(false);
static CHILD_WRITE: AtomicI32 = AtomicI32::new(Exit::NoWrite as i32);
static SAVE_TO_FILE_ENABLED: AtomicBool = AtomicBool::new(true);
static GAME_MODE: AtomicUsize = AtomicUsize::new(0);
/// The forked child's phases in microseconds since it started: serialised, written, synced, renamed.
static CHILD_PHASE_US: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn child_mark(phase: usize, t0: Instant) {
    CHILD_PHASE_US[phase].store(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// The child's own line: where its time went (serialise vs write vs fsync).
fn child_phases_line(us: [u64; 4]) -> String {
    let ms = |a: u64, b: u64| b.saturating_sub(a) as f64 / 1e3;
    format!(
        "arkfix: background save child: serialise {:.0} ms, write {:.0} ms, fsync {:.0} ms, rename {:.1} ms",
        us[0] as f64 / 1e3,
        ms(us[0], us[1]),
        ms(us[1], us[2]),
        ms(us[2], us[3]),
    )
}

static CHILD_T0: Mutex<Option<Instant>> = Mutex::new(None);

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
    handover_req: Option<String>,
}

static CHILD: Mutex<Option<Child>> = Mutex::new(None);
static REDO: AtomicUsize = AtomicUsize::new(0);
static PENDING_HANDOVER_REQ: Mutex<Option<String>> = Mutex::new(None);
/// Set while the handover's save runs: `SaveToFile` writes here instead of the map's save.
static HANDOVER_SAVE_TO: Mutex<Option<PathBuf>> = Mutex::new(None);

struct HandoverSaveWatcher {
    dir: PathBuf,
    watch: DirWatch,
    last_poll: Instant,
}

thread_local! {
    static HANDOVER_SAVE_WATCH: RefCell<Option<HandoverSaveWatcher>> = const { RefCell::new(None) };
}

#[repr(C)]
struct ByteArray {
    data: *const u8,
    num: i32,
    max: i32,
}

/// `FWriteFileTaskInfo`: five byte buffers written sequentially, followed by the completion event.
#[repr(C)]
struct WriteFileTaskInfo {
    parts: [ByteArray; 5],
    completion: usize,
}

unsafe fn fstring_slash(s: *const FString) -> String {
    let s = unsafe { &*s };
    if s.data.is_null() || s.num <= 1 {
        return String::new();
    }
    let chars = unsafe { std::slice::from_raw_parts(s.data, (s.num - 1) as usize) };
    chars.iter().map(|&c| char::from_u32(c).unwrap_or('?')).collect::<String>().replace('\\', "/")
}

pub fn install() -> u32 {
    let hooks: [(&str, usize, &[u8], usize, &AtomicUsize); 4] = [
        (
            "AShooterGameMode::SaveWorld waits for a background save still being written",
            SAVE_WORLD,
            &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56],
            save_world as *const () as usize,
            &SAVE_WORLD_ORIG,
        ),
        (
            "UShooterCheatManager::SaveWorld (admin/RCON) saves on the game thread as before",
            CHEAT_SAVE_WORLD,
            &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53],
            cheat_save_world as *const () as usize,
            &CHEAT_SAVE_WORLD_ORIG,
        ),
        (
            "UWorld::SaveToFile serialises autosaves in a forked copy of the server",
            SAVE_TO_FILE,
            &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56],
            save_to_file as *const () as usize,
            &SAVE_TO_FILE_ORIG,
        ),
        (
            "FWriteFileTask dispatch writes the save directly in the forked copy",
            DISPATCH_WRITE,
            &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56],
            dispatch_write as *const () as usize,
            &DISPATCH_WRITE_ORIG,
        ),
    ];
    let mut installed = 0u32;
    for (name, addr, prologue, replacement, orig) in hooks {
        match unsafe { attach_hook(addr, &Prologue(prologue), replacement, orig) } {
            Ok(()) => {
                installed += 1;
                eprintln!("arkfix: {name}");
            }
            Err(e) => {
                eprintln!("arkfix: skipped \"{name}\": {e}");
                SAVE_TO_FILE_ENABLED.store(false, Ordering::Relaxed);
            }
        }
    }
    installed
}

pub fn deactivate() {
    finish_child(true);
}

fn forkable() -> bool {
    SAVE_TO_FILE_ENABLED.load(Ordering::Relaxed)
        && crate::active(crate::BIT_FORK_SAVE)
        && SYNC.load(Ordering::Relaxed) == 0
        && !WAIT_ARG.load(Ordering::Relaxed)
        && !IN_CHILD.load(Ordering::Relaxed)
        && unsafe { *(EXIT_SAVE_PENDING as *const u8) == 0 && *(REQUESTING_EXIT as *const u8) == 0 }
}

extern "C" fn save_world(gm: usize, wait: u8) {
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

extern "C" fn save_to_file(
    ret: *mut [usize; 2],
    world: usize,
    file: *const FString,
    temp: *const FString,
    classes: usize,
) -> *mut [usize; 2] {
    let orig: SaveToFile = unsafe { std::mem::transmute(SAVE_TO_FILE_ORIG.load(Ordering::Relaxed)) };
    if let Some(to) = HANDOVER_SAVE_TO.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        let t0 = Instant::now();
        let (_f, f) = make_fstring(&to.to_string_lossy());
        let (_t, t) = make_fstring(&format!("{}.tmp", to.to_string_lossy()));
        let r = orig(ret, world, &f, &t, classes);
        eprintln!("arkfix: handover save: SaveToFile {} in {:.1} ms (map save left as is)", to.display(), t0.elapsed().as_secs_f64() * 1e3);
        return r;
    }
    if !forkable() {
        return orig(ret, world, file, temp, classes);
    }
    let game_mode = GAME_MODE.load(Ordering::Relaxed);
    let t0 = Instant::now();
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        eprintln!("arkfix: background save: fork failed ({}), saving on the game thread", std::io::Error::last_os_error());
        return orig(ret, world, file, temp, classes);
    }
    if pid == 0 {
        child_main(orig, world, file, temp, classes);
    }
    let fork_ms = t0.elapsed().as_secs_f64() * 1e3;
    let name = unsafe { fstring_slash(file) };
    let handover_req = PENDING_HANDOVER_REQ.lock().unwrap_or_else(|e| e.into_inner()).take();
    *CHILD.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Child { pid, started: t0, fork_ms, game_mode, file: name, handover_req });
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
        for sig in [
            libc::SIGSEGV,
            libc::SIGBUS,
            libc::SIGABRT,
            libc::SIGILL,
            libc::SIGFPE,
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGHUP,
            libc::SIGPIPE,
        ] {
            libc::signal(sig, libc::SIG_DFL);
        }
        silence_fds();
        // Only this (single-threaded) child ever touches CHILD_T0, so no thread held it at the fork.
        *CHILD_T0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        let mut out = [0usize; 2];
        orig(&mut out, world, file, temp, classes);
        eprintln!("{}", child_phases_line(std::array::from_fn(|i| CHILD_PHASE_US[i].load(Ordering::Relaxed))));
        libc::_exit(CHILD_WRITE.load(Ordering::Relaxed));
    }
}

fn parse_ascii_fd(bytes: &[u8]) -> Option<i32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0i32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as i32)?;
    }
    Some(val)
}

/// Async-signal-safe, allocation-free post-fork fd silencer: redirects inherited sockets and
/// `.log` files to `/dev/null` using raw `getdents64` + `readlinkat` without touching the allocator.
unsafe fn silence_fds() {
    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        return;
    }
    let dir_fd = unsafe { libc::open(c"/proc/self/fd".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if dir_fd < 0 {
        return;
    }
    let mut buf = [0u8; 4096];
    let mut link_buf = [0u8; 256];
    loop {
        let n = unsafe { libc::syscall(libc::SYS_getdents64, dir_fd, buf.as_mut_ptr(), buf.len()) };
        if n <= 0 {
            break;
        }
        let mut pos = 0usize;
        let limit = n as usize;
        while pos + 19 <= limit {
            let reclen = u16::from_ne_bytes([buf[pos + 16], buf[pos + 17]]) as usize;
            if reclen < 19 || pos + reclen > limit {
                break;
            }
            let name_slice = &buf[pos + 19..pos + reclen];
            let nul = name_slice.iter().position(|&b| b == 0).unwrap_or(name_slice.len());
            if let Some(fd) = parse_ascii_fd(&name_slice[..nul])
                && fd > 2
                && fd != null
                && fd != dir_fd
            {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd, &mut st) } == 0 {
                    let is_socket = (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK;
                    let is_log = if !is_socket {
                        let ln = unsafe {
                            libc::readlinkat(
                                dir_fd,
                                name_slice.as_ptr() as *const libc::c_char,
                                link_buf.as_mut_ptr() as *mut libc::c_char,
                                link_buf.len(),
                            )
                        };
                        ln > 4 && link_buf[..ln as usize].ends_with(b".log")
                    } else {
                        false
                    };
                    if is_socket || is_log {
                        unsafe { libc::dup2(null, fd) };
                    }
                }
            }
            pos += reclen;
        }
    }
    unsafe { libc::close(dir_fd) };
}

type DispatchWrite = extern "C" fn(*mut usize, usize, *const [usize; 2], *const FString, *const FString, *const u8) -> *mut usize;

extern "C" fn dispatch_write(
    ret: *mut usize,
    ctor: usize,
    info: *const [usize; 2],
    file: *const FString,
    temp: *const FString,
    copy: *const u8,
) -> *mut usize {
    if !IN_CHILD.load(Ordering::Relaxed) {
        let orig: DispatchWrite = unsafe { std::mem::transmute(DISPATCH_WRITE_ORIG.load(Ordering::Relaxed)) };
        return orig(ret, ctor, info, file, temp, copy);
    }
    let code = unsafe { write_save(&*((*info)[0] as *const WriteFileTaskInfo), &fstring_slash(file), &fstring_slash(temp)) };
    CHILD_WRITE.store(code as i32, Ordering::Relaxed);
    unsafe { *ret = 0 };
    ret
}

unsafe fn write_save(info: &WriteFileTaskInfo, file: &str, temp: &str) -> Exit {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let t0 = CHILD_T0.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_else(Instant::now);
    child_mark(0, t0);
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
    child_mark(1, t0);
    if f.sync_all().is_err() {
        return Exit::Sync;
    }
    child_mark(2, t0);
    drop(f);
    if std::fs::rename(temp, file).is_err() {
        return Exit::Rename;
    }
    child_mark(3, t0);
    Exit::Ok
}

pub fn tick(gm: usize) {
    if gm != 0 {
        GAME_MODE.store(gm, Ordering::Relaxed);
        crate::world_census::note_game_mode(gm);
    }
    finish_child(false);
    let redo = REDO.swap(0, Ordering::Relaxed);
    if redo != 0 {
        let t0 = Instant::now();
        SYNC.fetch_add(1, Ordering::Relaxed);
        unsafe {
            let vt = *(redo as *const usize);
            let f: extern "C" fn(usize, u8) = std::mem::transmute(*((vt + SAVE_WORLD_VSLOT) as *const usize));
            f(redo, 0);
        }
        SYNC.fetch_sub(1, Ordering::Relaxed);
        if let Some(req_id) = PENDING_HANDOVER_REQ.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            write_handover_save_done(&req_id, true, "sync_fallback", ms, ms, 0, "ok");
        }
    }
    poll_handover_save_req(gm);
}

fn poll_handover_save_req(gm: usize) {
    if gm == 0 {
        return;
    }
    let req_id = HANDOVER_SAVE_WATCH.with(|cell| {
        let mut slot = cell.borrow_mut();
        let now = Instant::now();
        let w = match slot.as_mut() {
            Some(w) => w,
            None => {
                let dir = resolve_state_dir()?;
                let watch = DirWatch::new(&dir);
                *slot = Some(HandoverSaveWatcher { dir, watch, last_poll: now });
                slot.as_mut().unwrap()
            }
        };
        if now.duration_since(w.last_poll) < Duration::from_millis(25) {
            return None;
        }
        w.last_poll = now;
        let ch = w.watch.drain();
        if !ch.has(HANDOVER_SAVE_REQ) {
            return None;
        }
        let req_path = w.dir.join(HANDOVER_SAVE_REQ);
        let raw = std::fs::read_to_string(&req_path).ok()?;
        let _ = std::fs::remove_file(&req_path);
        let mut lines = raw.lines().map(str::trim);
        let id = lines.next().unwrap_or_default().to_string();
        let fork = lines.next() == Some("fork");
        (!id.is_empty()).then_some((id, fork))
    });
    let Some((req_id, fork)) = req_id else { return };

    finish_child(true);
    *PENDING_HANDOVER_REQ.lock().unwrap_or_else(|e| e.into_inner()) = Some(req_id);
    let save_world_now = |gm: usize| unsafe {
        let vt = *(gm as *const usize);
        let f: extern "C" fn(usize, u8) = std::mem::transmute(*((vt + SAVE_WORLD_VSLOT) as *const usize));
        f(gm, 0);
    };
    if fork {
        // `<id>\nfork`: the whole world, forked like an autosave (players keep playing), for the
        // standby's warm.ark at the start of a warm-up. The child's end writes the done receipt.
        save_world_now(gm);
        // Not forked (a child still running, exit pending): it saved here; answer now.
        if let Some(id) = PENDING_HANDOVER_REQ.lock().unwrap_or_else(|e| e.into_inner()).take() {
            write_handover_save_done(&id, true, "sync_fallback", 0.0, 0.0, 0, "ok");
        }
        return;
    }
    let t0 = Instant::now();
    // A handover's save runs on the game thread, not in a forked child: the players have been told
    // to reconnect and their input is off, so nobody waits on this process's frames, and the swap
    // waits on the save. TheIsland testmap, 39 MB: forked child serialises in 1.2-2.6 s
    // (copy-on-write after the fork), the game thread in 0.9-1.3 s. Autosaves stay forked.
    let to = resolve_state_dir().map(|d| d.join(HANDOVER_SAVE_ARK));
    if let Some(p) = &to {
        let _ = std::fs::remove_file(p);
    }
    *HANDOVER_SAVE_TO.lock().unwrap_or_else(|e| e.into_inner()) = to.clone();
    let carried = crate::handover_carry::before_save();
    SYNC.fetch_add(1, Ordering::Relaxed);
    save_world_now(gm);
    SYNC.fetch_sub(1, Ordering::Relaxed);
    *HANDOVER_SAVE_TO.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let whole = carried.whole;
    crate::handover_carry::after_save(carried);
    if let Some(remaining_id) = PENDING_HANDOVER_REQ.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        // The panel splits this file (`file=`); without it, the map's save as before.
        // UE writes the file on a task thread after SaveWorld returns; the panel waits for it.
        let written = to;
        let bytes = written.as_ref().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
        let mut body = format_handover_save_done(&remaining_id, true, "sync", ms, ms, bytes, "ok");
        if let Some(p) = written {
            body.push_str(&format!("file={}\n", p.display()));
            // It left out exactly warm.ark's actors: the panel loads the file as it is.
            if whole {
                body.push_str("delta=whole\n");
            }
        }
        if let Some(dir) = resolve_state_dir() {
            atomic_write_logged("arkfix", &dir.join(HANDOVER_SAVE_DONE), &body);
        }
    }
}

pub(crate) fn format_handover_save_done(
    id: &str,
    ok: bool,
    mode: &str,
    fork_ms: f64,
    total_ms: f64,
    bytes: u64,
    reason: &str,
) -> String {
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    format!(
        "id={}\nok={ok}\nmode={}\nfork_ms={fork_ms:.1}\ntotal_ms={total_ms:.1}\nbytes={bytes}\nreason={}\n",
        clean(id),
        clean(mode),
        clean(reason),
    )
}

fn write_handover_save_done(id: &str, ok: bool, mode: &str, fork_ms: f64, total_ms: f64, bytes: u64, reason: &str) {
    let Some(dir) = resolve_state_dir() else { return };
    let body = format_handover_save_done(id, ok, mode, fork_ms, total_ms, bytes, reason);
    atomic_write_logged("arkfix", &dir.join(HANDOVER_SAVE_DONE), &body);
}

fn finish_child(block: bool) {
    let mut g = CHILD.lock().unwrap_or_else(|e| e.into_inner());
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
        eprintln!(
            "arkfix: background save of {} done: game thread {:.1} ms (fork), written {:.0} ms later, {} bytes",
            c.file, c.fork_ms, total_ms, bytes
        );
    } else {
        eprintln!("arkfix: background save of {} failed ({why}); saving on the game thread instead", c.file);
        if c.game_mode != 0 {
            REDO.store(c.game_mode, Ordering::Relaxed);
        }
    }
    write_receipt(&c, ok, &why, total_ms, bytes);
    if let Some(req_id) = c.handover_req {
        if ok {
            write_handover_save_done(&req_id, true, "fork", c.fork_ms, total_ms, bytes, "ok");
        } else if c.game_mode != 0 {
            *PENDING_HANDOVER_REQ.lock().unwrap_or_else(|e| e.into_inner()) = Some(req_id);
        } else {
            write_handover_save_done(&req_id, false, "fork", c.fork_ms, total_ms, bytes, &why);
        }
    }
}

/// Pure parser for `/proc/<pid>/stat` and `/proc/<pid>/syscall`: a single-threaded forked
/// child sleeping (`S`) in `SYS_futex` (202 on x86_64) can never wake.
pub fn is_deadlocked_proc(stat: &str, syscall: &str) -> bool {
    let state = stat.rsplit_once(") ").and_then(|(_, rest)| rest.chars().next());
    state == Some('S') && syscall.split_whitespace().next() == Some("202")
}

fn deadlocked(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    let Ok(syscall) = std::fs::read_to_string(format!("/proc/{pid}/syscall")) else { return false };
    is_deadlocked_proc(&stat, &syscall)
}

fn write_receipt(c: &Child, ok: bool, why: &str, total_ms: f64, bytes: u64) {
    let Some(dir) = resolve_state_dir() else { return };
    let body = BackgroundSaveReceipt {
        at: now_unix_s(),
        ok,
        result: why,
        file: &c.file,
        bytes,
        game_thread_ms: c.fork_ms,
        written_after_ms: total_ms,
    }
    .to_json();
    atomic_write_logged("arkfix", &dir.join(BACKGROUND_SAVE_JSON), &body);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlock_detector_identifies_futex_sleep_and_ignores_running_or_io() {
        assert!(is_deadlocked_proc("1234 (ShooterGameServ) S 100 100", "202 0x7f 0x80"));
        // Process name containing `)` must still parse the trailing state via rsplit_once.
        assert!(is_deadlocked_proc("1234 (a (b) c) S 100 100", "202 0x0"));
        assert!(!is_deadlocked_proc("1234 (ShooterGameServ) R 100 100", "202 0x7f"));
        assert!(!is_deadlocked_proc("1234 (ShooterGameServ) S 100 100", "1 0x5 0x7f"));
        assert!(!is_deadlocked_proc("1234 (ShooterGameServ) D 100 100", "running"));
    }

    #[test]
    fn ascii_fd_parser_rejects_dots_and_non_digits() {
        assert_eq!(parse_ascii_fd(b"12"), Some(12));
        assert_eq!(parse_ascii_fd(b"."), None);
        assert_eq!(parse_ascii_fd(b".."), None);
        assert_eq!(parse_ascii_fd(b""), None);
    }

    #[test]
    fn the_child_line_splits_its_time_by_phase() {
        let line = child_phases_line([1_200_000, 1_260_000, 1_500_000, 1_500_400]);
        assert_eq!(line, "arkfix: background save child: serialise 1200 ms, write 60 ms, fsync 240 ms, rename 0.4 ms");
    }

    #[test]
    fn formats_handover_save_done_receipt_cleanly() {
        let s = format_handover_save_done("hs-100-99", true, "fork", 14.3, 1180.5, 34_500_000, "ok");
        assert!(s.contains("id=hs-100-99\n"));
        assert!(s.contains("ok=true\n"));
        assert!(s.contains("mode=fork\n"));
        assert!(s.contains("fork_ms=14.3\n"));
        assert!(s.contains("total_ms=1180.5\n"));
        assert!(s.contains("bytes=34500000\n"));
        assert!(s.contains("reason=ok\n"));
    }
}

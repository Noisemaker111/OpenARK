//! Dynamic hot-reloading chain loader for a sibling `liblivemods.so` inside `modharness`.
//!
//! A testmap running `libmodharness.so` as `ARKFIX_LIVEMODS` still needs real server features
//! (`dino_collision`, `live_settings`, `weapons`, `hitreg`) from `liblivemods.so`. This loader
//! copies the target `.so` to a temporary file before `dlopen` (avoiding `RTLD` caching), guards
//! against chaining back into `modharness` itself via `openark_modharness_marker`, and forwards
//! `livemods_tick_v2` / `livemods_command_v2` / `livemods_deactivate_v1` / `livemods_tap_v1`.
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

type TickFn = unsafe extern "C" fn(*const c_char, usize);
type CmdFn = unsafe extern "C" fn(usize, *const u8) -> bool;
type DeactivateFn = unsafe extern "C" fn();
type TapFn = unsafe extern "C" fn(u32, *const crate::abi::Regs);

/// The chained library's `livemods_tap_v1`, read without the harness state: arkfix taps also fire
/// inside the harness's own tick (a sim `destroy` reaches `UWorld::DestroyActor`), where that state
/// is borrowed. 0 while nothing is chained.
static CHAIN_TAP: AtomicUsize = AtomicUsize::new(0);

/// Forwards one arkfix tap (damage, death, removal witness) to the chained `liblivemods.so`.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // hook glue: arkfix passes the engine's registers straight through
pub fn tap(kind: u32, regs: *const crate::abi::Regs) {
    let f = CHAIN_TAP.load(Ordering::Acquire);
    if f != 0 {
        let f: TapFn = unsafe { std::mem::transmute(f) };
        unsafe { f(kind, regs) };
    }
}

#[derive(Clone, Copy)]
struct ChainFns {
    tick: TickFn,
    command: CmdFn,
    deactivate: Option<DeactivateFn>,
    tap: usize,
}

pub struct LivemodsChain {
    state_dir: PathBuf,
    source_path: Option<PathBuf>,
    loaded_mtime: (u64, u32),
    last_check: Option<Instant>,
    fns: Option<ChainFns>,
    last_error: Option<String>,
    disabled: bool,
}

fn file_mtime(path: &Path) -> Option<(u64, u32)> {
    let md = std::fs::metadata(path).ok()?;
    let dur = md.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

fn resolve_candidate(state_dir: &Path) -> (bool, Option<PathBuf>) {
    if let Ok(raw) = std::env::var("ARKFIX_CHAIN_LIVEMODS") {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed == "0" || trimmed.eq_ignore_ascii_case("off") {
            return (true, None);
        }
        if !trimmed.is_empty() {
            return (false, Some(PathBuf::from(trimmed)));
        }
    }
    if state_dir.join("sim-no-livemods").exists() {
        return (true, None);
    }
    if let Some(parent) = state_dir.parent() {
        let real = parent.join("liblivemods.real.so");
        if real.is_file() {
            return (false, Some(real));
        }
    }
    let global = PathBuf::from("/srv/ark/bin/liblivemods.so");
    if global.is_file() {
        return (false, Some(global));
    }
    (false, None)
}

impl LivemodsChain {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            source_path: None,
            loaded_mtime: (0, 0),
            last_check: None,
            fns: None,
            last_error: None,
            disabled: false,
        }
    }

    pub fn loaded_path(&self) -> Option<&Path> {
        self.fns.is_some().then_some(self.source_path.as_deref()).flatten()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    fn maybe_reload(&mut self) {
        let now = Instant::now();
        if self.last_check.is_some_and(|t| now.duration_since(t) < Duration::from_secs(1)) {
            return;
        }
        self.last_check = Some(now);
        let (disabled, cand) = resolve_candidate(&self.state_dir);
        self.disabled = disabled;
        if disabled {
            self.deactivate();
            return;
        }
        let Some(path) = cand else {
            return;
        };
        let Some(mtime) = file_mtime(&path) else {
            return;
        };
        if self.source_path.as_ref() == Some(&path) && self.loaded_mtime == mtime && self.fns.is_some() {
            return;
        }
        let copy = std::env::temp_dir().join(format!(
            "modharness-chain-{}-{}-{}.so",
            std::process::id(),
            mtime.0,
            mtime.1
        ));
        let loaded: Result<ChainFns, String> = (|| {
            std::fs::copy(&path, &copy).map_err(|e| format!("copy {}: {e}", path.display()))?;
            let cpath = CString::new(copy.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
            let h = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            let _ = std::fs::remove_file(&copy);
            if h.is_null() {
                let err = unsafe {
                    let p = libc::dlerror();
                    if p.is_null() { "dlopen failed".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                };
                return Err(err);
            }
            if !unsafe { libc::dlsym(h, c"openark_modharness_marker".as_ptr()) }.is_null() {
                unsafe { libc::dlclose(h) };
                return Err(format!("refusing to chain {} (it is libmodharness.so itself)", path.display()));
            }
            let tick = unsafe { libc::dlsym(h, c"livemods_tick_v2".as_ptr()) };
            let cmd = unsafe { libc::dlsym(h, c"livemods_command_v2".as_ptr()) };
            let deact = unsafe { libc::dlsym(h, c"livemods_deactivate_v1".as_ptr()) };
            let tap = unsafe { libc::dlsym(h, c"livemods_tap_v1".as_ptr()) } as usize;
            if tick.is_null() || cmd.is_null() {
                unsafe { libc::dlclose(h) };
                return Err(format!("{} missing livemods_tick_v2 or livemods_command_v2", path.display()));
            }
            Ok(ChainFns {
                tick: unsafe { std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn(*const i8, usize)>(tick) },
                command: unsafe { std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn(usize, *const u8) -> bool>(cmd) },
                deactivate: (!deact.is_null()).then(|| unsafe { std::mem::transmute(deact) }),
                tap,
            })
        })();
        self.loaded_mtime = mtime;
        match loaded {
            Ok(fns) => {
                if let Some(prev) = self.fns.and_then(|f| f.deactivate) {
                    unsafe { prev() };
                }
                CHAIN_TAP.store(fns.tap, Ordering::Release);
                self.fns = Some(fns);
                self.source_path = Some(path.clone());
                self.last_error = None;
                eprintln!("modharness: chained livemods from {}", path.display());
            }
            Err(e) => {
                self.last_error = Some(e.clone());
                eprintln!("modharness: livemods chain skipped: {e}");
            }
        }
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)] // hook glue: forwards the engine's pointer to the chained library
    pub fn tick(&mut self, dir: *const c_char, game_mode: usize) {
        self.maybe_reload();
        if let Some(fns) = self.fns {
            unsafe { (fns.tick)(dir, game_mode) };
        }
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)] // hook glue: forwards the engine's pointer to the chained library
    pub fn command(&self, pc: usize, text: *const u8) -> bool {
        self.fns.is_some_and(|fns| unsafe { (fns.command)(pc, text) })
    }

    pub fn deactivate(&mut self) {
        CHAIN_TAP.store(0, Ordering::Release);
        if let Some(prev) = self.fns.take().and_then(|f| f.deactivate) {
            unsafe { prev() };
        }
    }
}

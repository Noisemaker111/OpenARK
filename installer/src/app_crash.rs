//! The app never closes without a trace. A panic or a native fault in OpenARK.exe writes
//! `%LOCALAPPDATA%\OpenARK\app-crash.json` (what failed, where, the last screens and clicks),
//! tells the player in a message box, and the next start sends it as a diagnostics `crash`
//! event when the switch is on. Every click and walkthrough step also goes to `app.log`
//! next to it, so a report can say what the player did.
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TRAIL_MAX: usize = 40;
const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// UI thread blocked longer than this is reported as an `app_freeze`.
pub const FREEZE_THRESHOLD_MS: u64 = 2_000;
const WATCHDOG_POLL: Duration = Duration::from_millis(500);

static TRAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static WATCHDOG_EPOCH: OnceLock<Instant> = OnceLock::new();
static WATCHDOG_SPAWNED: AtomicBool = AtomicBool::new(false);
static UI_ACTIVE: AtomicBool = AtomicBool::new(false);
static UI_PAUSED: AtomicBool = AtomicBool::new(false);
static UI_BEAT_MS: AtomicU64 = AtomicU64::new(0);
/// Dedicated background writer for `app.log`: `note()` only enqueues on this
/// channel (unbounded send never waits on disk), so WndProc and the freeze
/// watchdog never block on file I/O.
static LOG_TX: OnceLock<mpsc::Sender<String>> = OnceLock::new();
/// Thread that owns the window (set from `start_ui_watchdog`, called on the
/// UI thread). Only that thread may pop a blocking crash dialog.
static UI_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

fn append_log_line(line: &str) {
    if let Some(p) = log_path() {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let truncate = std::fs::metadata(&p).is_ok_and(|m| m.len() > LOG_MAX_BYTES);
        let f = std::fs::OpenOptions::new().create(true).append(!truncate).write(true).truncate(truncate).open(&p);
        if let Ok(mut f) = f {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }
}

fn log_tx() -> &'static mpsc::Sender<String> {
    LOG_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        let _ = std::thread::Builder::new().name("openark-app-log".into()).spawn(move || {
            while let Ok(line) = rx.recv() {
                append_log_line(&line);
            }
        });
        tx
    })
}

pub(crate) fn on_ui_thread() -> bool {
    match UI_THREAD.get() {
        Some(id) => std::thread::current().id() == *id,
        // Watchdog not started yet (early startup): treat as UI thread.
        None => true,
    }
}

/// Pure predicate for the panic-hook dialog guard (unit-tested).
pub(crate) fn may_show_crash_dialog(is_ui: bool) -> bool {
    is_ui
}

fn dir() -> Option<PathBuf> {
    crate::app_data_dir()
}

pub fn crash_path() -> Option<PathBuf> {
    dir().map(|d| d.join("app-crash.json"))
}

pub fn log_path() -> Option<PathBuf> {
    dir().map(|d| d.join("app.log"))
}

/// Current byte length of `app.log` (opt-in starts here so pre-consent history is never sent).
pub fn log_len() -> u64 {
    log_path().and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// One line of what the player did (`click TinyAction on Unlock`). Kept in memory for a crash
/// report and handed to the background log writer (restarted past 2 MB there).
/// Never touches disk on the caller thread, so it cannot freeze WndProc.
pub fn note(line: impl Into<String>) {
    let line = format!("{} {}", unix_now(), line.into());
    if let Ok(mut t) = TRAIL.try_lock() {
        if t.len() == TRAIL_MAX {
            t.pop_front();
        }
        t.push_back(line.clone());
    }
    // Unbounded channel: send only enqueues in memory, never waits on disk.
    let _ = log_tx().send(line);
}

/// Record an app error shown to the player or returned by a task, and wake diagnostics to send at once.
pub fn note_error(source: &str, msg: &str) {
    let clean = msg.replace(['\r', '\n'], " ");
    let clean = clean.trim();
    if clean.is_empty() {
        return;
    }
    note(format!("ERROR [{source}] {clean}"));
    crate::diagnostics::wake_background();
}

/// Record a UI-thread freeze (> 2 s) detected by the watchdog thread, and wake diagnostics at once.
pub fn note_freeze(blocked_ms: u64, ongoing: bool) {
    let ctx = TRAIL
        .try_lock()
        .ok()
        .and_then(|t| {
            t.iter()
                .rev()
                .filter_map(|l| l.split_once(' ').map(|(_, body)| body))
                .find(|body| !body.starts_with("FREEZE "))
                .map(|s| s.chars().take(120).collect::<String>())
        })
        .unwrap_or_default();
    let flag = u8::from(ongoing);
    if ctx.is_empty() {
        note(format!("FREEZE blocked_ms={blocked_ms} ongoing={flag}"));
    } else {
        note(format!("FREEZE blocked_ms={blocked_ms} ongoing={flag} last={ctx}"));
    }
    crate::diagnostics::wake_background();
}

/// Pure UI freeze state machine (unit-tested without sleeps).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FreezeWatchdog {
    last_beat_ms: u64,
    in_freeze: bool,
    peak_ms: u64,
    next_report_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeEvent {
    Ongoing { blocked_ms: u64 },
    Recovered { blocked_ms: u64 },
}

impl FreezeWatchdog {
    pub fn poll(&mut self, now_ms: u64, beat_ms: u64, paused: bool) -> Option<FreezeEvent> {
        if paused {
            self.last_beat_ms = now_ms;
            self.in_freeze = false;
            self.peak_ms = 0;
            self.next_report_ms = 0;
            return None;
        }
        if beat_ms > self.last_beat_ms {
            let was_frozen = self.in_freeze;
            let peak = self.peak_ms.max(beat_ms.saturating_sub(self.last_beat_ms));
            self.last_beat_ms = beat_ms;
            self.in_freeze = false;
            self.peak_ms = 0;
            self.next_report_ms = 0;
            return (was_frozen && peak >= FREEZE_THRESHOLD_MS).then_some(FreezeEvent::Recovered { blocked_ms: peak });
        }
        let blocked_ms = now_ms.saturating_sub(self.last_beat_ms);
        if blocked_ms < FREEZE_THRESHOLD_MS {
            return None;
        }
        self.peak_ms = self.peak_ms.max(blocked_ms);
        if !self.in_freeze {
            self.in_freeze = true;
            self.next_report_ms = 10_000;
            return Some(FreezeEvent::Ongoing { blocked_ms });
        }
        if blocked_ms >= self.next_report_ms {
            self.next_report_ms = match self.next_report_ms {
                0..=10_000 => 30_000,
                10_001..=30_000 => 60_000,
                n => n.saturating_add(60_000),
            };
            return Some(FreezeEvent::Ongoing { blocked_ms });
        }
        None
    }
}

fn watchdog_now_ms() -> u64 {
    WATCHDOG_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Called from the GUI message loop (`WM_TIMER`, `WM_PAINT`, `WM_JOB_DONE`) to mark the UI thread alive.
pub fn ui_heartbeat() {
    UI_BEAT_MS.store(watchdog_now_ms(), Relaxed);
}

/// Pause/resume freeze checks around blocking OS modal dialogs (e.g. folder picker).
pub fn pause_ui_watchdog(paused: bool) {
    UI_PAUSED.store(paused, Relaxed);
    if !paused {
        ui_heartbeat();
    }
}

/// Spawn the UI freeze watchdog thread once (GUI mode only, not `--screenshot`).
pub fn start_ui_watchdog() {
    let _ = UI_THREAD.set(std::thread::current().id());
    ui_heartbeat();
    UI_ACTIVE.store(true, Relaxed);
    if WATCHDOG_SPAWNED.swap(true, Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("openark-ui-watchdog".into()).spawn(|| {
        let mut wd = FreezeWatchdog {
            last_beat_ms: watchdog_now_ms(),
            ..Default::default()
        };
        while UI_ACTIVE.load(Relaxed) {
            std::thread::sleep(WATCHDOG_POLL);
            if !UI_ACTIVE.load(Relaxed) {
                break;
            }
            let now_ms = watchdog_now_ms();
            let beat_ms = UI_BEAT_MS.load(Relaxed);
            let paused = UI_PAUSED.load(Relaxed);
            match wd.poll(now_ms, beat_ms, paused) {
                Some(FreezeEvent::Ongoing { blocked_ms }) => note_freeze(blocked_ms, true),
                Some(FreezeEvent::Recovered { blocked_ms }) => note_freeze(blocked_ms, false),
                None => {}
            }
        }
    });
}

pub fn stop_ui_watchdog() {
    UI_ACTIVE.store(false, Relaxed);
}

fn trail() -> Vec<String> {
    TRAIL.try_lock().map(|t| t.iter().cloned().collect()).unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AppCrash {
    pub at: u64,
    pub version: String,
    /// `panic` or the native exception code (`0xC0000005`).
    pub kind: String,
    pub message: String,
    pub frames: Vec<String>,
    pub trail: Vec<String>,
}

fn save(c: &AppCrash) {
    note(format!("CRASH {} {}", c.kind, c.message));
    if let Some(p) = crash_path() {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        if let Ok(s) = serde_json::to_string_pretty(c) {
            let _ = std::fs::write(p, s);
        }
    }
}

/// The crash the last run left, removed from disk once taken.
pub fn take_pending() -> Option<AppCrash> {
    let p = crash_path()?;
    let c = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok();
    let _ = std::fs::remove_file(&p);
    c
}

fn frames_from(bt: &str) -> Vec<String> {
    bt.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("at ") && !l.contains("std::") && !l.contains("core::"))
        .map(|l| l.split_once(": ").map(|(_, f)| f).unwrap_or(l).to_string())
        .take(24)
        .collect()
}

/// A message box the player can't miss, for an error that ends the app.
#[cfg(windows)]
pub fn show_error(body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, MB_TOPMOST};
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    unsafe { MessageBoxW(std::ptr::null_mut(), w(body).as_ptr(), w("OpenARK").as_ptr(), MB_OK | MB_ICONERROR | MB_TOPMOST) };
}

#[cfg(not(windows))]
pub fn show_error(_: &str) {}

fn tell_player(msg: &str) {
    // A blocking MessageBoxW from a worker/panic thread can deadlock the UI
    // thread behind it. Off the UI thread we only keep the crash file.
    if !may_show_crash_dialog(on_ui_thread()) {
        return;
    }
    let body = format!(
        "OpenARK hit a bug and has to close.\n\n{msg}\n\nOpen OpenARK again to carry on. {}",
        if crate::diagnostics::enabled() {
            "This report is sent automatically (Send diagnostics is on)."
        } else {
            "Turn on Send diagnostics on Home to send this report."
        }
    );
    show_error(&body);
}

/// Install the panic hook and the native fault filter. Call first thing in GUI mode.
pub fn install() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let mut frames = vec![at.clone()];
        frames.extend(frames_from(&bt));
        save(&AppCrash {
            at: unix_now(),
            version: crate::releases::VERSION.to_string(),
            kind: "panic".into(),
            message: format!("{msg} ({at})"),
            frames,
            trail: trail(),
        });
        tell_player(&format!("{msg}\n{at}"));
        prev(info);
    }));
    #[cfg(windows)]
    native::install();
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        let (code, addr) = if info.is_null() || (*info).ExceptionRecord.is_null() {
            (0u32, 0usize)
        } else {
            let r = &*(*info).ExceptionRecord;
            (r.ExceptionCode as u32, r.ExceptionAddress as usize)
        };
        let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize;
        let where_ = if addr >= base && addr - base < 0x1000_0000 {
            format!("OpenARK.exe+0x{:x}", addr - base)
        } else {
            format!("0x{addr:x}")
        };
        let c = AppCrash {
            at: unix_now(),
            version: crate::releases::VERSION.to_string(),
            kind: format!("0x{code:08X}"),
            message: format!("native fault 0x{code:08X} at {where_}"),
            frames: vec![where_],
            trail: trail(),
        };
        save(&c);
        // tell_player itself refuses to pop a dialog off the UI thread.
        tell_player(&c.message);
        0 // EXCEPTION_CONTINUE_SEARCH: Windows Error Reporting still records it
    }

    pub fn install() {
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test` on Jon's PC wrote 800 `probe N` lines and fixture joins (pid 4242) into his
    /// real `%LOCALAPPDATA%\OpenARK\app.log`, which Send diagnostics reports from. No per-user
    /// file may resolve into the player's real folder in a test build.
    #[test]
    fn tests_never_touch_the_players_app_data() {
        let Some(real) = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("OpenARK")) else {
            return;
        };
        let paths = [
            ("app.log", log_path()),
            ("app-crash.json", crash_path()),
            ("update-state.json", crate::releases::update_state_path()),
            ("openark-join-state.json", crate::join_observer::app_state_file_path()),
            ("launcher.json etc.", crate::app_data_dir()),
        ];
        for (name, path) in paths {
            let path = path.unwrap_or_else(|| panic!("{name}: no path"));
            assert!(!path.starts_with(&real), "{name} resolves into the player's real folder: {}", path.display());
        }
    }

    #[test]
    fn frames_keep_our_code_and_drop_std() {
        let bt = "   0: std::backtrace::Backtrace::force_capture\n   1: ark_patcher::gui::tiny_walkthrough::advance\n             at src\\gui\\tiny_walkthrough.rs:12\n   2: core::ops::function::FnOnce::call_once\n";
        assert_eq!(frames_from(bt), vec!["ark_patcher::gui::tiny_walkthrough::advance".to_string()]);
    }

    #[test]
    fn note_never_blocks_and_dialog_only_on_ui_thread() {
        // Enqueue must return at once (writer thread owns all disk I/O).
        let t0 = Instant::now();
        for i in 0..200 {
            note(format!("probe {i}"));
        }
        assert!(t0.elapsed() < Duration::from_secs(2), "note() blocked for {:?}", t0.elapsed());
        assert!(LOG_TX.get().is_some(), "background writer channel must be live");
        assert!(may_show_crash_dialog(true));
        assert!(!may_show_crash_dialog(false));
    }

    #[test]
    fn freeze_watchdog_reports_over_2s_repeats_and_recovers() {
        let mut wd = FreezeWatchdog::default();
        assert_eq!(wd.poll(500, 500, false), None);
        assert_eq!(wd.poll(2_400, 500, false), None); // 1.9 s < 2 s
        assert_eq!(wd.poll(2_500, 500, false), Some(FreezeEvent::Ongoing { blocked_ms: 2_000 }));
        assert_eq!(wd.poll(5_000, 500, false), None); // throttled until 10 s
        assert_eq!(wd.poll(10_500, 500, false), Some(FreezeEvent::Ongoing { blocked_ms: 10_000 }));
        assert_eq!(wd.poll(12_000, 12_000, false), Some(FreezeEvent::Recovered { blocked_ms: 11_500 }));
        // Paused resets without reporting.
        assert_eq!(wd.poll(20_000, 12_000, true), None);
        assert_eq!(wd.poll(21_000, 12_000, false), None);
    }
}

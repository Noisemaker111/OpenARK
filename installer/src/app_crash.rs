//! The app never closes without a trace. A panic or a native fault in OpenARK.exe writes
//! `%LOCALAPPDATA%\OpenARK\app-crash.json` (what failed, where, the last screens and clicks),
//! tells the player in a message box, and the next start sends it as a diagnostics `crash`
//! event when the switch is on. Every click and walkthrough step also goes to `app.log`
//! next to it, so a report can say what the player did.
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const TRAIL_MAX: usize = 40;
const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

static TRAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

fn dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenARK"))
}

pub fn crash_path() -> Option<PathBuf> {
    dir().map(|d| d.join("app-crash.json"))
}

pub fn log_path() -> Option<PathBuf> {
    dir().map(|d| d.join("app.log"))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// One line of what the player did (`click TinyAction on Unlock`). Kept in memory for a crash
/// report and appended to `app.log` (restarted past 2 MB).
pub fn note(line: impl Into<String>) {
    let line = format!("{} {}", unix_now(), line.into());
    if let Ok(mut t) = TRAIL.lock() {
        if t.len() == TRAIL_MAX {
            t.pop_front();
        }
        t.push_back(line.clone());
    }
    if let Some(p) = log_path() {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let truncate = std::fs::metadata(&p).is_ok_and(|m| m.len() > LOG_MAX_BYTES);
        let f = std::fs::OpenOptions::new().create(true).append(!truncate).write(true).truncate(truncate).open(&p);
        if let Ok(mut f) = f {
            let _ = writeln!(f, "{line}");
        }
    }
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

    #[test]
    fn frames_keep_our_code_and_drop_std() {
        let bt = "   0: std::backtrace::Backtrace::force_capture\n   1: ark_patcher::gui::tiny_walkthrough::advance\n             at src\\gui\\tiny_walkthrough.rs:12\n   2: core::ops::function::FnOnce::call_once\n";
        assert_eq!(frames_from(bt), vec!["ark_patcher::gui::tiny_walkthrough::advance".to_string()]);
    }
}

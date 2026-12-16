// openark_com.rs — tiny SUBSYSTEM:CONSOLE companion (`OpenARK.com`) that forwards
// CLI/MCP calls to sibling `OpenARK.exe` with inherited stdio pipes and exact exit code.

use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

fn resolve_gui_exe(me: &std::path::Path) -> PathBuf {
    let sibling = me.with_extension("exe");
    if sibling.exists() {
        return sibling;
    }
    let dev_fallback = me.with_file_name("ark-patcher.exe");
    if dev_fallback.exists() {
        return dev_fallback;
    }
    sibling
}

fn main() -> ExitCode {
    let Ok(me) = std::env::current_exe() else {
        return ExitCode::from(1);
    };
    let gui = resolve_gui_exe(&me);
    let status = Command::new(&gui)
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
    match status {
        Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("{}: failed to launch {}: {e}", me.display(), gui.display());
            ExitCode::from(1)
        }
    }
}

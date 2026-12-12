// main.rs — Dual GUI/CLI entrypoint for `ark-patcher.exe` (no console window flash when double-clicked; attaches parent console for interactive CLI use).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use ark_patcher::cli::{parse_args, run_cli, LaunchMode, USAGE};
use std::process::ExitCode;

#[cfg(windows)]
fn attach_parent_console_if_needed() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE};
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(feature = "standalone")]
mod standalone;

fn main() -> ExitCode {
    #[cfg(feature = "standalone")]
    let bundle = match standalone::extract() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("Could not unpack OpenARK in the temporary folder: {err}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(feature = "standalone")]
    std::env::set_var("ARK_PATCHER_PAYLOAD_DIR", bundle.path());
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&raw_args) {
        Ok(LaunchMode::Help) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(LaunchMode::Version) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            println!("ark-patcher {}", ark_patcher::releases::VERSION);
            ExitCode::SUCCESS
        }
        Ok(LaunchMode::Cli(cmd)) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            match run_cli(&cmd) {
                Ok(out) => {
                    println!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Ok(LaunchMode::Gui(gui_args)) => {
            #[cfg(windows)]
            {
                if let Err(e) = ark_patcher::gui::run_gui(gui_args) {
                    attach_parent_console_if_needed();
                    eprintln!("GUI error: {e}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            #[cfg(not(windows))]
            {
                let _ = gui_args;
                eprintln!("GUI mode requires Windows; use --cli status|install|uninstall.");
                ExitCode::from(2)
            }
        }
        Err(e) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            eprintln!("Error: {e}");
            ExitCode::from(2)
        }
    }
}

// main.rs — GUI / CLI / MCP entrypoint for OpenARK.exe (no console window flash when double-clicked; attaches the parent console for CLI use).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use ark_patcher::cli::{parse_args, run_cli, usage, LaunchMode};
use std::process::ExitCode;

mod fleet_emit;

#[cfg(windows)]
fn std_handle_is_attached(std_id: windows_sys::Win32::System::Console::STD_HANDLE) -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows_sys::Win32::System::Console::GetStdHandle;
    unsafe {
        let h = GetStdHandle(std_id);
        !h.is_null() && h != INVALID_HANDLE_VALUE && GetFileType(h) != FILE_TYPE_UNKNOWN
    }
}

#[cfg(windows)]
fn attach_parent_console_if_needed() {
    use windows_sys::Win32::System::Console::{
        AttachConsole, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    if std_handle_is_attached(STD_OUTPUT_HANDLE) || std_handle_is_attached(STD_ERROR_HANDLE) {
        return;
    }
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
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
    fleet_emit::emit("app.start", "launch");
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&raw_args) {
        Ok(LaunchMode::Help) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        Ok(LaunchMode::CommandHelp(entry)) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            print!("{}", ark_patcher::api::command_help(entry));
            ExitCode::SUCCESS
        }
        Ok(LaunchMode::Mcp(globals)) => {
            fleet_emit::emit("mcp.start", "");
            #[cfg(windows)]
            attach_parent_console_if_needed();
            let ctx = globals.ctx(false);
            match ark_patcher::api::mcp::serve(&ctx, std::io::stdin().lock(), std::io::stdout().lock()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("MCP server error: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Ok(LaunchMode::Version) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            println!("ark-patcher {}", ark_patcher::releases::VERSION);
            ExitCode::SUCCESS
        }
        Ok(LaunchMode::Cli(call)) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            match run_cli(&call) {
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
                ark_patcher::app_crash::install();
                ark_patcher::app_crash::note(format!("start {}", ark_patcher::releases::VERSION));
                if let Err(e) = ark_patcher::gui::run_gui(gui_args) {
                    ark_patcher::app_crash::note(format!("GUI error: {e}"));
                    ark_patcher::app_crash::show_error(&format!("OpenARK could not open its window: {e}"));
                    attach_parent_console_if_needed();
                    eprintln!("GUI error: {e}");
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            #[cfg(not(windows))]
            {
                let _ = gui_args;
                eprintln!("The app window requires Windows; run `OpenARK.exe --help` for commands.");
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

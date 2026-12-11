// main.rs — Dual GUI/CLI entrypoint for `OpenARK.exe` (no console window flash when double-clicked;
// attaches parent console for interactive CLI use; checks for self-updates and refreshes installed payloads on launch).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use ark_patcher::cli::{LaunchMode, USAGE, parse_args, run_cli};
use ark_patcher::patcher::PATCHER_VERSION;
use ark_patcher::updater::cleanup_stale_old_exe;
use std::process::ExitCode;

#[cfg(windows)]
use ark_patcher::patcher::{PatcherConfig, refresh_installed_payloads};
#[cfg(windows)]
use ark_patcher::updater::{UpdateStatus, check_and_apply_self_update};

#[cfg(windows)]
fn attach_parent_console_if_needed() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() -> ExitCode {
    if let Ok(exe) = std::env::current_exe() {
        cleanup_stale_old_exe(&exe);
    }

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
            println!("OpenARK {PATCHER_VERSION}");
            ExitCode::SUCCESS
        }
        Ok(LaunchMode::Cli(cmd)) => {
            #[cfg(windows)]
            attach_parent_console_if_needed();
            match run_cli(&cmd) {
                Ok(out) => {
                    if !out.is_empty() {
                        println!("{out}");
                    }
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
                let should_check_update = gui_args.screenshot_path.is_none()
                    && !gui_args.no_update
                    && gui_args.post_update_from.is_none();
                if should_check_update {
                    if let Ok(exe) = std::env::current_exe() {
                        let mut relaunch_args = raw_args.clone();
                        relaunch_args.push("--post-update-from".to_string());
                        relaunch_args.push(PATCHER_VERSION.to_string());
                        if let Ok(rep) = check_and_apply_self_update(
                            &exe,
                            PATCHER_VERSION,
                            &relaunch_args,
                            true,
                            false,
                        ) {
                            if rep.status == UpdateStatus::Updated && rep.relaunched {
                                return ExitCode::SUCCESS;
                            }
                        }
                    }
                }

                if gui_args.screenshot_path.is_none() {
                    let refresh_cfg = PatcherConfig {
                        steam_root_override: gui_args.steam_root.clone(),
                        game_dir_override: gui_args.game_dir.clone(),
                        stream_dir_override: gui_args.stream_dir.clone(),
                        payload_dir_override: gui_args.payload_dir.clone(),
                        stream_origin_url: gui_args.stream_origin_url.clone(),
                        cache_mb: None,
                        ram_mb: None,
                        steam_running_override: gui_args.steam_running_override,
                        ase_signing_pubkey_override: None,
                    };
                    let _ = refresh_installed_payloads(&refresh_cfg);
                }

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
                eprintln!("GUI mode requires Windows; use --cli status|install|uninstall|update.");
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

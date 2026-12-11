// cli.rs — Scriptable CLI mode (`--cli`, `status`, `install`, `uninstall`, `update`) sharing 100% of `patcher.rs`.

use crate::bootstrap::format_compact_size;
use crate::game::{Game, PatchModule};
use crate::patcher::{
    PATCHER_VERSION, PatcherConfig, inspect_status, install_modules, refresh_installed_payloads,
    uninstall_modules,
};
use crate::updater::{UpdateStatus, check_and_apply_self_update};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    Gui(GuiLaunchArgs),
    Cli(CliCommand),
    Help,
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiLaunchArgs {
    pub initial_game: Game,
    pub steam_root: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub stream_dir: Option<PathBuf>,
    pub payload_dir: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
    pub screenshot_path: Option<PathBuf>,
    pub steam_running_override: Option<bool>,
    pub no_update: bool,
    pub post_update_from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Status,
    Install(Vec<PatchModule>),
    Uninstall(Vec<PatchModule>),
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCommand {
    pub action: CliAction,
    pub game: Game,
    pub json: bool,
    pub steam_root: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub stream_dir: Option<PathBuf>,
    pub payload_dir: Option<PathBuf>,
    pub stream_origin_url: Option<String>,
    pub steam_running_override: Option<bool>,
    pub post_update_from: Option<String>,
}

pub const USAGE: &str = "\
OpenARK — Self-contained companion app for ARK: Survival Ascended (ASA) & ARK: Survival Evolved (ASE)

GUI MODE (default when launched with no subcommand):
  OpenARK.exe [--game asa|ase] [--steam-root <dir>] [--game-dir <dir>] [--stream-dir <dir>] [--no-update] [--screenshot <png>]

CLI MODE:
  OpenARK.exe [--cli] status    --game asa|ase [--steam-root <dir>] [--game-dir <dir>] [--stream-dir <dir>] [--json]
  OpenARK.exe [--cli] install   --game asa|ase (--perf | --stream | --all) [--stream-dir <dir>] [--stream-url <url>] [--steam-root <dir>] [--game-dir <dir>] [--json]
  OpenARK.exe [--cli] uninstall --game asa|ase (--perf | --stream | --all) [--stream-dir <dir>] [--steam-root <dir>] [--game-dir <dir>] [--json]
  OpenARK.exe [--cli] update    [--steam-root <dir>] [--game-dir <dir>] [--stream-dir <dir>] [--json]
";

pub fn parse_args(args: &[String]) -> Result<LaunchMode, String> {
    let mut is_cli = false;
    let mut subcmd: Option<String> = None;
    let mut game = Game::Asa;
    let mut perf = false;
    let mut stream = false;
    let mut all = false;
    let mut json = false;
    let mut no_update = false;
    let mut post_update_from: Option<String> = None;
    let mut steam_root: Option<PathBuf> = None;
    let mut game_dir: Option<PathBuf> = None;
    let mut stream_dir: Option<PathBuf> = None;
    let mut payload_dir: Option<PathBuf> = None;
    let mut stream_origin_url: Option<String> = None;
    let mut screenshot_path: Option<PathBuf> = None;
    let mut steam_running_override: Option<bool> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("Missing value for {flag}"))
        };

        match a {
            "-h" | "--help" | "help" => return Ok(LaunchMode::Help),
            "-V" | "--version" => return Ok(LaunchMode::Version),
            "--cli" => is_cli = true,
            "status" | "install" | "uninstall" | "update" => {
                is_cli = true;
                if subcmd.is_some() {
                    return Err(format!("Unexpected extra command '{a}'"));
                }
                subcmd = Some(a.to_string());
            }
            "--game" => {
                let v = next_val(&mut i, "--game")?;
                game = Game::parse(&v)
                    .ok_or_else(|| format!("Invalid --game '{v}' (expected asa or ase)"))?;
            }
            "--perf" => perf = true,
            "--stream" => stream = true,
            "--all" => all = true,
            "--json" => json = true,
            "--no-update" => no_update = true,
            "--post-update-from" => post_update_from = Some(next_val(&mut i, "--post-update-from")?),
            "--steam-root" => steam_root = Some(PathBuf::from(next_val(&mut i, "--steam-root")?)),
            "--game-dir" => game_dir = Some(PathBuf::from(next_val(&mut i, "--game-dir")?)),
            "--stream-dir" => stream_dir = Some(PathBuf::from(next_val(&mut i, "--stream-dir")?)),
            "--payload-dir" => {
                payload_dir = Some(PathBuf::from(next_val(&mut i, "--payload-dir")?))
            }
            "--stream-url" => stream_origin_url = Some(next_val(&mut i, "--stream-url")?),
            "--screenshot" => {
                screenshot_path = Some(PathBuf::from(next_val(&mut i, "--screenshot")?))
            }
            "--simulate-steam-running" => steam_running_override = Some(true),
            "--simulate-steam-stopped" => steam_running_override = Some(false),
            other => return Err(format!("Unknown argument: {other}\n\n{USAGE}")),
        }
        i += 1;
    }

    if !is_cli {
        return Ok(LaunchMode::Gui(GuiLaunchArgs {
            initial_game: game,
            steam_root,
            game_dir,
            stream_dir,
            payload_dir,
            stream_origin_url,
            screenshot_path,
            steam_running_override,
            no_update,
            post_update_from,
        }));
    }

    let cmd_name = subcmd.unwrap_or_else(|| "status".to_string());
    let mut modules = Vec::new();
    if all || perf {
        modules.push(PatchModule::Perf);
    }
    if all || stream {
        modules.push(PatchModule::Stream);
    }

    let action = match cmd_name.as_str() {
        "status" => CliAction::Status,
        "install" => {
            if modules.is_empty() {
                return Err("install requires --perf, --stream, or --all".into());
            }
            CliAction::Install(modules)
        }
        "uninstall" => {
            if modules.is_empty() {
                return Err("uninstall requires --perf, --stream, or --all".into());
            }
            CliAction::Uninstall(modules)
        }
        "update" => CliAction::Update,
        other => return Err(format!("Unknown subcommand '{other}'")),
    };

    Ok(LaunchMode::Cli(CliCommand {
        action,
        game,
        json,
        steam_root,
        game_dir,
        stream_dir,
        payload_dir,
        stream_origin_url,
        steam_running_override,
        post_update_from,
    }))
}

fn build_post_update_cli_args(cmd: &CliCommand) -> Vec<String> {
    let mut args = vec![
        "update".to_string(),
        "--post-update-from".to_string(),
        PATCHER_VERSION.to_string(),
    ];
    if let Some(p) = &cmd.steam_root {
        args.push("--steam-root".to_string());
        args.push(p.display().to_string());
    }
    if let Some(p) = &cmd.game_dir {
        args.push("--game-dir".to_string());
        args.push(p.display().to_string());
    }
    if let Some(p) = &cmd.stream_dir {
        args.push("--stream-dir".to_string());
        args.push(p.display().to_string());
    }
    if let Some(p) = &cmd.payload_dir {
        args.push("--payload-dir".to_string());
        args.push(p.display().to_string());
    }
    if let Some(running) = cmd.steam_running_override {
        args.push(if running {
            "--simulate-steam-running".to_string()
        } else {
            "--simulate-steam-stopped".to_string()
        });
    }
    if cmd.json {
        args.push("--json".to_string());
    }
    args
}

pub fn run_cli(cmd: &CliCommand) -> Result<String, String> {
    let cfg = PatcherConfig {
        steam_root_override: cmd.steam_root.clone(),
        game_dir_override: cmd.game_dir.clone(),
        stream_dir_override: cmd.stream_dir.clone(),
        payload_dir_override: cmd.payload_dir.clone(),
        stream_origin_url: cmd.stream_origin_url.clone(),
        cache_mb: None,
        ram_mb: None,
        steam_running_override: cmd.steam_running_override,
        ase_signing_pubkey_override: None,
    };

    match &cmd.action {
        CliAction::Update => {
            if let Some(prev) = &cmd.post_update_from {
                let refreshed = refresh_installed_payloads(&cfg);
                if cmd.json {
                    let doc = serde_json::json!({
                        "status": "updated",
                        "previous_version": prev,
                        "current_version": PATCHER_VERSION,
                        "relaunched": true,
                        "refreshed": refreshed,
                    });
                    return serde_json::to_string_pretty(&doc).map_err(|e| e.to_string());
                }
                let mut out = format!("Updated OpenARK {prev} -> {PATCHER_VERSION}");
                for item in &refreshed {
                    if let Some(err) = &item.error {
                        out.push_str(&format!(
                            "\n  Refresh warning ({} {}): {err}",
                            item.game.short_label(),
                            item.module.id()
                        ));
                    } else {
                        out.push_str(&format!(
                            "\n  Refreshed {} {} ({} -> {}, {} file(s))",
                            item.game.short_label(),
                            item.module.id(),
                            item.previous_version,
                            item.new_version,
                            item.files_written.len()
                        ));
                    }
                }
                return Ok(out);
            }

            let current_exe = std::env::current_exe()
                .map_err(|e| format!("Failed locating current executable: {e}"))?;
            let relaunch_args = build_post_update_cli_args(cmd);
            let rep = check_and_apply_self_update(
                &current_exe,
                PATCHER_VERSION,
                &relaunch_args,
                true,
                true,
            )?;

            if rep.status == UpdateStatus::Updated {
                // Relaunched child already printed its own report to stdout.
                return Ok(String::new());
            }

            let refreshed = refresh_installed_payloads(&cfg);
            if cmd.json {
                let doc = serde_json::json!({
                    "status": "up-to-date",
                    "current_version": PATCHER_VERSION,
                    "latest_version": rep.latest_version,
                    "relaunched": false,
                    "refreshed": refreshed,
                });
                serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
            } else {
                Ok(format!(
                    "OpenARK {PATCHER_VERSION} is up to date (latest: {}).",
                    rep.latest_version
                ))
            }
        }
        CliAction::Status => {
            let st = inspect_status(&cfg, cmd.game);
            if cmd.json {
                serde_json::to_string_pretty(&st).map_err(|e| e.to_string())
            } else {
                let mut lines = vec![
                    format!("{} (AppID {})", st.display_name, st.steam_app_id),
                    format!(
                        "  Game dir:    {}",
                        st.game_dir
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "not found".into())
                    ),
                    format!(
                        "  Stream dir:  {}",
                        st.stream_dir
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "not configured".into())
                    ),
                    format!(
                        "  Performance: {}",
                        if st.perf_installed { "installed" } else { "not installed" }
                    ),
                    format!(
                        "  Streaming:   {}",
                        match &st.stream_readiness {
                            Some(r) if r.runnable_ready => format!(
                                "ready ({}, {} core files — full Steam copy untouched)",
                                format_compact_size(r.total_bytes),
                                r.hydrated_core_files
                            ),
                            Some(r) => format!(
                                "staged ({}, missing: {})",
                                format_compact_size(r.total_bytes),
                                r.missing_items.join(", ")
                            ),
                            None if st.stream_installed => "installed (separate folder)".to_string(),
                            None => "not installed".to_string(),
                        }
                    ),
                    format!(
                        "  Steam:       {}",
                        if st.steam_running { "running (restart after patching)" } else { "closed" }
                    ),
                ];
                if st.steam_users.is_empty() {
                    lines.push("  Launch opts: no Steam localconfig.vdf found".into());
                } else {
                    for u in &st.steam_users {
                        let opts = if u.launch_options.is_empty() {
                            "(none)"
                        } else {
                            u.launch_options.as_str()
                        };
                        lines.push(format!("  Launch opts [{}]: {}", u.account_id, opts));
                    }
                }
                if !st.managed_files.is_empty() {
                    lines.push(format!("  Managed:     {}", st.managed_files.join(", ")));
                }
                if let Some(launcher) = &st.stream_launcher_path {
                    lines.push(format!("  Launcher:    {}", launcher.display()));
                }
                if !st.stream_managed_files.is_empty() {
                    lines.push(format!("  Stream files: {}", st.stream_managed_files.join(", ")));
                }
                for w in &st.integrity_warnings {
                    lines.push(format!("  Warning:     {w}"));
                }
                Ok(lines.join("\n"))
            }
        }
        CliAction::Install(modules) => {
            let report = install_modules(&cfg, cmd.game, modules)?;
            if cmd.json {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            } else {
                let mods = report
                    .modules_changed
                    .iter()
                    .map(|m| m.title())
                    .collect::<Vec<_>>()
                    .join(" + ");
                let mut out = format!("Installed {} for {}", mods, cmd.game.display_name());
                if !report.files_written.is_empty() {
                    out.push_str(&format!("\n  Files written: {}", report.files_written.join(", ")));
                }
                if report.stream_installed {
                    if let Some(sdir) = &report.stream_dir {
                        out.push_str(&format!("\n  Stream dir:    {}", sdir.display()));
                    }
                    if let Some(r) = &report.stream_readiness {
                        if r.runnable_ready {
                            out.push_str(&format!(
                                "\n  Stream ready:  {} ({} core files hydrated, full Steam copy untouched)",
                                format_compact_size(r.total_bytes),
                                r.hydrated_core_files
                            ));
                        } else {
                            out.push_str(&format!(
                                "\n  Stream status: staged ({}, missing: {})",
                                format_compact_size(r.total_bytes),
                                r.missing_items.join(", ")
                            ));
                        }
                    }
                    if let Some(launcher) = &report.stream_launcher_path {
                        out.push_str(&format!("\n  Launcher:      {}", launcher.display()));
                    }
                }
                if !report.vdfs_updated.is_empty() {
                    out.push_str(&format!(
                        "\n  Steam VDF updated: {}",
                        report.vdfs_updated.len()
                    ));
                }
                for u in &report.current_launch_options {
                    out.push_str(&format!(
                        "\n  Launch opts [{}]: {}",
                        u.account_id,
                        if u.launch_options.is_empty() {
                            "(none)"
                        } else {
                            u.launch_options.as_str()
                        }
                    ));
                }
                if report.steam_running_warning {
                    out.push_str("\n  Note: Steam is running — restart Steam so updated launch options apply.");
                }
                Ok(out)
            }
        }
        CliAction::Uninstall(modules) => {
            let report = uninstall_modules(&cfg, cmd.game, modules)?;
            if cmd.json {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            } else {
                let mut out = if report.modules_changed.is_empty() {
                    format!("Nothing to uninstall for {}", cmd.game.display_name())
                } else {
                    let mods = report
                        .modules_changed
                        .iter()
                        .map(|m| m.title())
                        .collect::<Vec<_>>()
                        .join(" + ");
                    format!("Removed {} from {}", mods, cmd.game.display_name())
                };
                if !report.files_removed.is_empty() {
                    out.push_str(&format!("\n  Files removed: {}", report.files_removed.join(", ")));
                }
                if !report.files_restored.is_empty() {
                    out.push_str(&format!(
                        "\n  Files restored: {}",
                        report.files_restored.join(", ")
                    ));
                }
                for u in &report.current_launch_options {
                    out.push_str(&format!(
                        "\n  Launch opts [{}]: {}",
                        u.account_id,
                        if u.launch_options.is_empty() {
                            "(none)"
                        } else {
                            u.launch_options.as_str()
                        }
                    ));
                }
                if report.steam_running_warning {
                    out.push_str("\n  Note: Steam is running — restart Steam so restored launch options apply.");
                }
                Ok(out)
            }
        }
    }
}

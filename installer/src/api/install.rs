//! `verify`, `repair`, `install`, `uninstall`: the receipts-based file checks behind the GUI's
//! "Patch files changed" refusal, and the transactional installer (`patcher::install_modules`).

use super::{paths, Arg, Command, Ctx};
use crate::game::PatchModule;
use crate::patcher::{inspect_status, install_modules, uninstall_modules, IntegrityIssue, IntegrityScope, PatchActionReport};
use serde::{Deserialize, Serialize};

/// What "Patch files changed" means, for `verify` output.
pub const CHECKS: &str = "Join/Launch refuse while any file OpenARK installed differs from its install receipt: \
every file listed in <ARK>/ShooterGame/Binaries/Win64/.ark-patcher-state.json (full install) and \
<Tiny>/.ark-patcher-stream.json (Tiny) must exist with the recorded SHA-256 (size only for Tiny core game files); \
ark-payload/state.json must point at a payload-v<N>.dll whose signed manifest matches. A hand-copied dev payload \
or d3d11.dll fails this check.";

#[derive(Serialize)]
pub struct VerifyIssue {
    #[serde(flatten)]
    pub issue: IntegrityIssue,
    pub repair: String,
}

#[derive(Serialize)]
pub struct VerifyOut {
    pub ok: bool,
    pub checks: &'static str,
    pub issues: Vec<VerifyIssue>,
    pub bundled_payload: Option<u64>,
    pub full_payload: Option<u64>,
    pub tiny_payload: Option<u64>,
    /// Installed payload differs from the one this OpenARK.exe ships.
    pub payload_mismatch: bool,
    pub repair_command: Option<String>,
}

fn repair_flag(scope: IntegrityScope) -> &'static str {
    match scope {
        IntegrityScope::Perf => "--full",
        IntegrityScope::Tiny => "--tiny",
    }
}

pub fn verify(ctx: &Ctx) -> VerifyOut {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let bundled = crate::payloads::bundled_payload_version(ctx.cfg.payload_dir_override.as_deref());
    let full = paths::full_win64(&st).filter(|_| st.perf_installed).and_then(|w| paths::active_payload_version(&w));
    let tiny = paths::tiny_win64(&st).and_then(|w| paths::active_payload_version(&w));
    let mismatch = bundled.is_some() && [full, tiny].iter().flatten().any(|v| Some(*v) != bundled);
    let issues: Vec<VerifyIssue> = st
        .integrity_issues
        .into_iter()
        .map(|issue| VerifyIssue {
            repair: format!("OpenARK.exe repair {}", repair_flag(issue.scope)),
            issue,
        })
        .collect();
    let repair_command = (!issues.is_empty() || mismatch).then(|| "OpenARK.exe repair".to_string());
    VerifyOut {
        // A payload-version mismatch is a failed verify even when every receipt hash matches:
        // stale-but-receipt-valid must report not-ok so callers repair instead of launching.
        ok: issues.is_empty() && !mismatch,
        checks: CHECKS,
        issues,
        bundled_payload: bundled,
        full_payload: full,
        tiny_payload: tiny,
        payload_mismatch: mismatch,
        repair_command,
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct NoArgs {}

pub struct Verify;
impl Command for Verify {
    type Args = NoArgs;
    type Output = VerifyOut;
    const NAME: &'static str = "verify";
    const SUMMARY: &'static str = "What \"Patch files changed\" checks, which files differ, and how to repair them";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<VerifyOut, String> {
        Ok(verify(ctx))
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ScopeArgs {
    pub full: bool,
    pub tiny: bool,
}

#[derive(Serialize)]
pub struct RepairOut {
    pub repaired: Vec<IntegrityScope>,
    pub files_written: Vec<String>,
    pub after: VerifyOut,
}

pub struct Repair;
impl Command for Repair {
    type Args = ScopeArgs;
    type Output = RepairOut;
    const NAME: &'static str = "repair";
    const SUMMARY: &'static str = "Reinstall the newest signed payload (shipped with this OpenARK.exe or downloaded as game fixes) into the full and/or Tiny install";
    const ARGS: &'static [Arg] = &[
        Arg::flag("full", "Only the full Steam install"),
        Arg::flag("tiny", "Only the Tiny install"),
    ];
    fn run(ctx: &Ctx, a: ScopeArgs) -> Result<RepairOut, String> {
        if !super::launch::own_game_pids(ctx).is_empty() {
            return Err("Close ARK first (`OpenARK.exe stop`).".into());
        }
        let st = inspect_status(&ctx.cfg, ctx.game);
        let both = !a.full && !a.tiny;
        let mut repaired = Vec::new();
        let mut files_written = Vec::new();
        if (a.full || both) && st.perf_installed {
            files_written.extend(install_modules(&ctx.cfg, ctx.game, &[PatchModule::Perf])?.files_written);
            repaired.push(IntegrityScope::Perf);
        }
        if (a.tiny || both) && st.stream_installed {
            let mut cfg = ctx.cfg.clone();
            cfg.stream_dir_override = st.stream_dir.clone();
            cfg.stream_origin_url = paths::tiny_origin(&st);
            files_written.extend(install_modules(&cfg, ctx.game, &[PatchModule::Stream])?.files_written);
            repaired.push(IntegrityScope::Tiny);
        }
        if repaired.is_empty() {
            return Err("Nothing to repair: OpenARK is not installed there (see `OpenARK.exe status`).".into());
        }
        Ok(RepairOut { repaired, files_written, after: verify(ctx) })
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ModuleArgs {
    pub perf: bool,
    pub stream: bool,
    pub all: bool,
}

impl ModuleArgs {
    fn modules(&self) -> Result<Vec<PatchModule>, String> {
        let mut m = Vec::new();
        if self.all || self.perf {
            m.push(PatchModule::Perf);
        }
        if self.all || self.stream {
            m.push(PatchModule::Stream);
        }
        if m.is_empty() {
            return Err("Pick --perf, --stream, or --all.".into());
        }
        Ok(m)
    }
}

const MODULE_ARGS: &[Arg] = &[
    Arg::flag("perf", "Performance patch in the full Steam install"),
    Arg::flag("stream", "Tiny install (separate folder; origin from --stream-url)"),
    Arg::flag("all", "Both"),
];

pub struct Install;
impl Command for Install {
    type Args = ModuleArgs;
    type Output = PatchActionReport;
    const NAME: &'static str = "install";
    const SUMMARY: &'static str = "Install patch modules (transactional; Steam files are backed up)";
    const ARGS: &'static [Arg] = MODULE_ARGS;
    fn run(ctx: &Ctx, a: ModuleArgs) -> Result<PatchActionReport, String> {
        install_modules(&ctx.cfg, ctx.game, &a.modules()?)
    }
}

pub struct Uninstall;
impl Command for Uninstall {
    type Args = ModuleArgs;
    type Output = PatchActionReport;
    const NAME: &'static str = "uninstall";
    const SUMMARY: &'static str = "Remove patch modules and restore the original files";
    const ARGS: &'static [Arg] = MODULE_ARGS;
    fn run(ctx: &Ctx, a: ModuleArgs) -> Result<PatchActionReport, String> {
        uninstall_modules(&ctx.cfg, ctx.game, &a.modules()?)
    }
}

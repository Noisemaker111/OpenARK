//! Layer 4 (`docs/EXACT_PARITY_ARCHITECTURE.md`): Lithium-style hierarchical optimization DAG for the
//! ASE client payload, with env/sidecar overrides (`ARK_ALL_OPTS=0`, `ARK_OPT_DISABLE`, `ARK_OPT_ENABLE`,
//! `ARK_OPT_BISECT_LO`/`HI`/`MASK`) and an `O(log N)` culprit bisector. Same shape as ASA's
//! `asa-client-prof/src/opt_registry.rs`; `tools/parity-oracle.ts` parses `OPT_REGISTRY` from this file.
//!
//! How a state takes effect in ASE: `lib.rs` evaluates the registry on every payload activation and
//! skips the `install()` of each disabled module-level opt. So:
//! - `HotToggle` opts follow the sidecar `ark_opt_override.env` (next to the exe, or
//!   `ARK_OPT_OVERRIDE_FILE`). The payload watches it: [`LIVE_APPLY`] opts change within a second,
//!   the rest on the next signed payload hot-swap (~1–5 s, no relaunch).
//! - `BootOnly` opts read the process environment only, so a hot-swap never flips them mid-session.
//! - Leaf opts inside one module (`cpufix.gc_incremental_purge`, `loadfix.stream_file`) follow their parent's install gate AND check [`is_enabled`] directly
//!   inside their own module so `O(log N)` bisection isolates the exact domain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// File name of the live hot-reload sidecar `tools/grind.ts --ab` writes next to `ShooterGame.exe`.
pub const OVERRIDE_FILE_NAME: &str = "ark_opt_override.env";

/// Explicit 3-tier optimization classification (docs/EXACT_PARITY_ARCHITECTURE.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptTier {
    /// Equivalence-preserving: same pixels, same simulation (identical work done faster: O(1) rewrites, caching).
    /// Never skips, parks or throttles game behavior (AGENTS.md, Jon Dec 13).
    Tier0,
    /// Measurable bounded envelope (incremental GC purge timing, chunk-merged static meshes).
    Tier1,
    /// Explicit visible/behavioral change (settings fixes, client hit/collision agreement, build rules).
    Tier2OptIn,
}

impl OptTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0 => "Tier0",
            Self::Tier1 => "Tier1",
            Self::Tier2OptIn => "Tier2OptIn",
        }
    }
}

/// Whether an opt can change on a payload hot-swap or only at process start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReloadScope {
    HotToggle,
    BootOnly,
}

impl ReloadScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HotToggle => "HotToggle",
            Self::BootOnly => "BootOnly",
        }
    }
}

/// What an opt is for. A `Perf` opt claims the same game, faster, so it is on by default only with
/// a passing parity record (`tools/parity/gate.ts`); a `Feature` opt changes what the player gets on
/// purpose (a wheel, chat, hit agreement), which no stock-vs-change A/B can prove equal, so the parity
/// gate does not gate it (Dec 14: the ammo wheel shipped off because the gate counted it as perf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptKind {
    Perf,
    Feature,
}

impl OptKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Perf => "perf",
            Self::Feature => "feature",
        }
    }
}

/// Static + live atomic descriptor for one client optimization.
pub struct OptDescriptor {
    pub id: &'static str,
    pub kind: OptKind,
    pub tier: OptTier,
    pub reload_scope: ReloadScope,
    pub subsystems: &'static [&'static str],
    pub deps: &'static [&'static str],
    pub default_enabled: bool,
    pub enabled: AtomicBool,
}

impl OptDescriptor {
    pub const fn new(
        id: &'static str,
        tier: OptTier,
        reload_scope: ReloadScope,
        subsystems: &'static [&'static str],
        deps: &'static [&'static str],
        default_enabled: bool,
    ) -> Self {
        Self { id, kind: OptKind::Perf, tier, reload_scope, subsystems, deps, default_enabled, enabled: AtomicBool::new(default_enabled) }
    }

    /// A `Feature` opt (`OptKind`): same arguments as `new`.
    pub const fn feature(
        id: &'static str,
        tier: OptTier,
        reload_scope: ReloadScope,
        subsystems: &'static [&'static str],
        deps: &'static [&'static str],
        default_enabled: bool,
    ) -> Self {
        let mut d = Self::new(id, tier, reload_scope, subsystems, deps, default_enabled);
        d.kind = OptKind::Feature;
        d
    }
}

/// Canonical optimization IDs (gated in `lib.rs`; leaves read by their own module).
pub mod ids {
    pub const HOOKS_ROOT: &str = "hooks.root";
    pub const VISFIX: &str = "visfix";
    pub const VIS_ORACLE: &str = "vis_oracle";
    pub const CPUFIX: &str = "cpufix";
    pub const CPUFIX_GC_INCREMENTAL_PURGE: &str = "cpufix.gc_incremental_purge";
    pub const BROWSERFIX: &str = "browserfix";
    pub const GRAPHICS: &str = "graphics";
    pub const HITREG: &str = "hitreg";
    pub const DINO_COLLISION: &str = "dino_collision";
    pub const BUILDFIX: &str = "buildfix";
    pub const LOADFIX: &str = "loadfix";
    pub const LOADFIX_STREAM_FILE: &str = "loadfix.stream_file";
    pub const BOOT_MALLOCFIX: &str = "boot.mallocfix";
    pub const BOOT_TICKFIX: &str = "boot.tickfix";
    pub const BOOT_CHUNKMERGE: &str = "boot.chunkmerge";
    pub const CHAT: &str = "chat";
    pub const WHEEL: &str = "wheel";
    pub const KEEP_WORLD: &str = "keep_world";
    pub const CPUFIX_STREAM_FETCH_AHEAD: &str = "cpufix.stream_fetch_ahead";
    pub const CPUFIX_GC_WALK: &str = "cpufix.gc_walk";
    pub const CPUFIX_SEARCH_LISTS: &str = "cpufix.search_lists";
    pub const CPUFIX_HUD_VIEW: &str = "cpufix.hud_view";
    pub const CPUFIX_GAME_FIRST: &str = "cpufix.game_first";
    pub const CULLFIX_HIDDEN_DRAWS: &str = "cullfix.hidden_draws";
    pub const VISFIX_NEAR_BOX: &str = "visfix.near_box";
    pub const SHADERFIX_TERRAIN_SHADOW: &str = "shaderfix.terrain_shadow";
}

/// Process-wide hierarchical registry of every ASE client optimization. Index order is the
/// `ARK_OPT_BISECT_MASK` bit order, so append new entries at the end (max 64).
pub static OPT_REGISTRY: [OptDescriptor; 26] = [
    OptDescriptor::new(ids::HOOKS_ROOT, OptTier::Tier0, ReloadScope::HotToggle, &["hooks"], &[], true),
    OptDescriptor::new(ids::VISFIX, OptTier::Tier0, ReloadScope::HotToggle, &["graphics", "visibility"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::new(ids::VIS_ORACLE, OptTier::Tier0, ReloadScope::HotToggle, &["visibility", "streaming"], &[ids::HOOKS_ROOT, ids::VISFIX], true),
    // DEAD-END: vis_oracle.{animations,position,computations,graphics,data} skipped behavior of unseen actors (Jon 12/13); +26.5% RTX 3070 FPS (9df5a1e) but far dinos looked frozen until near.
    OptDescriptor::new(ids::CPUFIX, OptTier::Tier0, ReloadScope::HotToggle, &["computations", "game_thread"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::new(ids::CPUFIX_GC_INCREMENTAL_PURGE, OptTier::Tier1, ReloadScope::HotToggle, &["memory", "gc"], &[ids::CPUFIX], true),
    OptDescriptor::new(ids::BROWSERFIX, OptTier::Tier0, ReloadScope::HotToggle, &["ui", "browser"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::feature(ids::GRAPHICS, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["graphics", "settings"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::feature(ids::HITREG, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["net", "combat"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::feature(ids::DINO_COLLISION, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["physics", "net"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::feature(ids::BUILDFIX, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["gameplay", "lighting"], &[ids::HOOKS_ROOT], true),
    OptDescriptor::new(ids::LOADFIX, OptTier::Tier0, ReloadScope::BootOnly, &["data", "load"], &[], true),
    OptDescriptor::new(ids::LOADFIX_STREAM_FILE, OptTier::Tier0, ReloadScope::BootOnly, &["data", "streaming"], &[ids::LOADFIX], true),
    // These three were counted as on until Dec 22 2026 while `-arkriskyfixes` kept them from ever starting. The Dec 7 2026
    // safety audit found crashes and changed ticks in each; the README's "Client rewrites" table has the bugs left to fix.
    OptDescriptor::new(ids::BOOT_MALLOCFIX, OptTier::Tier0, ReloadScope::BootOnly, &["memory", "boot"], &[], false),
    OptDescriptor::new(ids::BOOT_TICKFIX, OptTier::Tier0, ReloadScope::BootOnly, &["computations", "boot"], &[], false),
    OptDescriptor::new(ids::BOOT_CHUNKMERGE, OptTier::Tier1, ReloadScope::BootOnly, &["graphics", "boot"], &[], false),
    OptDescriptor::feature(ids::CHAT, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["ui", "chat"], &[ids::HOOKS_ROOT], false),
    OptDescriptor::feature(ids::WHEEL, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["ui", "input"], &[ids::HOOKS_ROOT], true),
    // A handover reconnect without LoadMap (loadfix/keep_world.rs): off until proven on testmaps.
    OptDescriptor::feature(ids::KEEP_WORLD, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["net", "load"], &[ids::HOOKS_ROOT], false),
    // Off until timed in the real client (`ARK_OPT_ENABLE=cpufix.stream_fetch_ahead`); the loop alone is about 3x faster offline.
    OptDescriptor::new(ids::CPUFIX_STREAM_FETCH_AHEAD, OptTier::Tier0, ReloadScope::HotToggle, &["computations", "streaming"], &[ids::CPUFIX], false),
    OptDescriptor::new(ids::CPUFIX_GC_WALK, OptTier::Tier0, ReloadScope::HotToggle, &["memory", "gc"], &[ids::CPUFIX], false),
    // Off until the on/off frames are compared (`ARK_OPT_ENABLE=visfix.near_box`).
    OptDescriptor::new(ids::VISFIX_NEAR_BOX, OptTier::Tier0, ReloadScope::HotToggle, &["graphics", "visibility"], &[ids::VISFIX], false),
    // The same bits as stock in every recorded scene, one of them in fast flight; the proof is in `tools/parity/ledger.json`.
    OptDescriptor::new(ids::SHADERFIX_TERRAIN_SHADOW, OptTier::Tier0, ReloadScope::HotToggle, &["graphics", "shaders"], &[ids::HOOKS_ROOT], true),
    // Off until its check has run in the real client (`ARK_SEARCH_CHECK=1`: the same hits, and both times).
    OptDescriptor::new(ids::CPUFIX_SEARCH_LISTS, OptTier::Tier0, ReloadScope::HotToggle, &["computations", "physics"], &[ids::CPUFIX], false),
    OptDescriptor::new(ids::CPUFIX_HUD_VIEW, OptTier::Tier0, ReloadScope::HotToggle, &["computations", "ui"], &[ids::CPUFIX], true),
    // Off until timed with the processor full (`perf-loop record --ab cpufix.game_first --crowd`).
    OptDescriptor::new(ids::CPUFIX_GAME_FIRST, OptTier::Tier0, ReloadScope::HotToggle, &["scheduling"], &[ids::CPUFIX], false),
    // Off until its check has run in the real client (`ARK_CULL_CHECK=1`: no pixel of a dropped draw showed, and both times).
    OptDescriptor::new(ids::CULLFIX_HIDDEN_DRAWS, OptTier::Tier0, ReloadScope::HotToggle, &["graphics", "visibility"], &[ids::HOOKS_ROOT], false),
];

/// Parsed override spec (`ARK_ALL_OPTS`, `ARK_OPT_DISABLE`, `ARK_OPT_ENABLE`, `ARK_OPT_BISECT_*`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptOverrideConfig {
    /// `ARK_ALL_OPTS=0` -> stock oracle baseline (every opt off).
    pub all_opts: Option<bool>,
    /// Comma-separated IDs or `prefix*` patterns to disable (`vis_oracle.*`, `hitreg`).
    pub disable_patterns: Vec<String>,
    /// Comma-separated IDs or `prefix*` patterns to force on.
    pub enable_patterns: Vec<String>,
    /// Half-open `[lo, hi)` slice over `OPT_REGISTRY` indices (`hooks.root` stays on).
    pub bisect_range: Option<(usize, usize)>,
    /// Bitmask over `OPT_REGISTRY` indices (`bit i == 1` -> enabled); authoritative when set.
    pub bisect_mask: Option<u64>,
}

impl OptOverrideConfig {
    pub fn from_env_fn<F: Fn(&str) -> Option<String>>(get: F) -> Self {
        let parse_bool = |key: &str| -> Option<bool> {
            match get(key)?.trim() {
                "0" | "false" | "FALSE" | "off" | "OFF" => Some(false),
                "1" | "true" | "TRUE" | "on" | "ON" => Some(true),
                _ => None,
            }
        };
        let split_csv = |key: &str| -> Vec<String> {
            get(key)
                .map(|s| s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect())
                .unwrap_or_default()
        };
        let bisect_lo = get("ARK_OPT_BISECT_LO").and_then(|s| s.trim().parse::<usize>().ok());
        let bisect_hi = get("ARK_OPT_BISECT_HI").and_then(|s| s.trim().parse::<usize>().ok());
        let bisect_range = match (bisect_lo, bisect_hi) {
            (Some(lo), Some(hi)) => Some((lo, hi)),
            (Some(lo), None) => Some((lo, OPT_REGISTRY.len())),
            (None, Some(hi)) => Some((0, hi)),
            (None, None) => None,
        };
        let bisect_mask = get("ARK_OPT_BISECT_MASK").and_then(|raw| {
            let s = raw.trim();
            match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                Some(hex) => u64::from_str_radix(hex, 16).ok(),
                None => s.parse::<u64>().ok(),
            }
        });
        Self {
            all_opts: parse_bool("ARK_ALL_OPTS"),
            disable_patterns: split_csv("ARK_OPT_DISABLE"),
            enable_patterns: split_csv("ARK_OPT_ENABLE"),
            bisect_range,
            bisect_mask,
        }
    }

    /// Parse `KEY=VALUE` lines (`#` comments, optional quotes) from the sidecar file.
    pub fn parse_override_file_text(text: &str) -> std::collections::HashMap<String, String> {
        let mut map = std::collections::HashMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                if !key.is_empty() {
                    map.insert(key.to_string(), v.trim().trim_matches('"').trim_matches('\'').to_string());
                }
            }
        }
        map
    }

    /// Process env overlaid by the sidecar file (sidecar wins), for `HotToggle` opts.
    pub fn from_env_with_override_file(override_path: Option<&Path>) -> Self {
        let overrides = override_path
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|txt| Self::parse_override_file_text(&txt))
            .unwrap_or_default();
        Self::from_env_fn(|k| overrides.get(k).cloned().or_else(|| std::env::var(k).ok()))
    }

    /// Process env only, for `BootOnly` opts (fixed for the process lifetime).
    pub fn from_process_env() -> Self {
        Self::from_env_fn(|k| std::env::var(k).ok())
    }
}

/// Sidecar path: `ARK_OPT_OVERRIDE_FILE` if set, else `<exe_dir>/ark_opt_override.env`.
pub fn override_file_path(exe_dir: &Path) -> PathBuf {
    override_file_path_with(exe_dir, |k| std::env::var(k).ok())
}

pub fn override_file_path_with<F: Fn(&str) -> Option<String>>(exe_dir: &Path, get: F) -> PathBuf {
    match get("ARK_OPT_OVERRIDE_FILE").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => exe_dir.join(OVERRIDE_FILE_NAME),
    }
}

fn pattern_matches(id: &str, pat: &str) -> bool {
    match pat.strip_suffix('*') {
        Some(prefix) => id.starts_with(prefix),
        None => id.eq_ignore_ascii_case(pat),
    }
}

fn raw_state(idx: usize, d: &OptDescriptor, cfg: &OptOverrideConfig) -> bool {
    let mut on = match cfg.all_opts {
        Some(false) => false,
        _ => d.default_enabled,
    };
    if let Some((lo, hi)) = cfg.bisect_range {
        on = if d.id == ids::HOOKS_ROOT { true } else { on && idx >= lo && idx < hi };
    }
    if let Some(mask) = cfg.bisect_mask {
        on = idx < 64 && (mask & (1u64 << idx)) != 0;
    }
    if cfg.enable_patterns.iter().any(|p| pattern_matches(d.id, p)) {
        on = true;
    }
    if cfg.disable_patterns.iter().any(|p| pattern_matches(d.id, p)) {
        on = false;
    }
    on
}

/// Fixed-point DAG closure: an opt whose dependency is off (or unknown) turns off too.
fn propagate_deps(descriptors: &[OptDescriptor], raw: &mut [bool]) {
    let mut changed = true;
    while changed {
        changed = false;
        for (idx, d) in descriptors.iter().enumerate() {
            if raw[idx]
                && d.deps.iter().any(|dep| !descriptors.iter().position(|o| o.id == *dep).is_some_and(|di| raw[di]))
            {
                raw[idx] = false;
                changed = true;
            }
        }
    }
}

/// Effective state of every descriptor under one config (DAG-closed).
pub fn evaluate_opt_states(descriptors: &[OptDescriptor], cfg: &OptOverrideConfig) -> Vec<bool> {
    evaluate_opt_states_scoped(descriptors, cfg, cfg)
}

/// Effective states where `HotToggle` opts read `hot_cfg` (env + sidecar) and `BootOnly` opts read
/// `boot_cfg` (process env only), then the DAG closes over both.
pub fn evaluate_opt_states_scoped(
    descriptors: &[OptDescriptor],
    hot_cfg: &OptOverrideConfig,
    boot_cfg: &OptOverrideConfig,
) -> Vec<bool> {
    let mut raw: Vec<bool> = descriptors
        .iter()
        .enumerate()
        .map(|(idx, d)| match d.reload_scope {
            ReloadScope::HotToggle => raw_state(idx, d, hot_cfg),
            ReloadScope::BootOnly => raw_state(idx, d, boot_cfg),
        })
        .collect();
    propagate_deps(descriptors, &mut raw);
    raw
}

/// Store evaluated states into the process-global `OPT_REGISTRY`.
pub fn apply_states(states: &[bool]) {
    for (d, &on) in OPT_REGISTRY.iter().zip(states) {
        d.enabled.store(on, Ordering::Release);
    }
}

/// States from the process env + sidecar at `override_path` + the player's disabled hooks.
pub fn evaluate(override_path: Option<&Path>, streaming: bool) -> Vec<bool> {
    let mut hot = OptOverrideConfig::from_env_with_override_file(override_path);
    let mut boot = OptOverrideConfig::from_process_env();
    if crate::has_switch("-arkriskyfixes") {
        boot.enable_patterns.push("boot.*".into());
    }
    let user = ark_contracts::client_options::Options::load();
    hot.disable_patterns.extend(user.disabled_hooks().filter(|id| !streaming || id != ids::LOADFIX));
    boot.disable_patterns.extend(user.disabled_hooks().filter(|id| !streaming || id != ids::LOADFIX));
    evaluate_opt_states_scoped(&OPT_REGISTRY, &hot, &boot)
}

/// Evaluate into `OPT_REGISTRY`; called on every payload activation. Returns the number of opts
/// left enabled.
pub fn init(override_path: Option<&Path>, streaming: bool) -> usize {
    let states = evaluate(override_path, streaming);
    apply_states(&states);
    states.iter().filter(|&&on| on).count()
}

/// `HotToggle` opts whose code reads its flag on every use, so a sidecar edit applies within a
/// second without a swap (`lib.rs` watches the file). Every other opt gates its `install()` and
/// changes on the next payload swap or launch. Add an id here only when its module both checks
/// [`is_enabled`] at run time and can install late (chat hooks on its first HUD frame; keep_world
/// rides the LoadMap hook every build installs).
pub const LIVE_APPLY: [&str; 10] =
    [ids::CHAT, ids::VIS_ORACLE, ids::WHEEL, ids::KEEP_WORLD, ids::VISFIX_NEAR_BOX, ids::SHADERFIX_TERRAIN_SHADOW, ids::CPUFIX_SEARCH_LISTS, ids::CPUFIX_HUD_VIEW, ids::CPUFIX_GAME_FIRST, ids::CULLFIX_HIDDEN_DRAWS];

/// What one sidecar re-read changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LiveChange {
    /// Flipped now.
    pub applied: Vec<(&'static str, bool)>,
    /// Differs, but waits for the next swap or launch (install-time opts).
    pub deferred: Vec<(&'static str, bool)>,
}

impl LiveChange {
    pub fn summary_line(&self) -> String {
        let list = |v: &[(&str, bool)]| {
            v.iter().map(|(id, on)| format!("{id}={}", if *on { "on" } else { "off" })).collect::<Vec<_>>().join(",")
        };
        match (self.applied.is_empty(), self.deferred.is_empty()) {
            (true, true) => format!("opt_registry: {OVERRIDE_FILE_NAME} changed; nothing to apply"),
            (false, true) => format!("opt_registry: live [{}]", list(&self.applied)),
            (true, false) => format!("opt_registry: next swap [{}]", list(&self.deferred)),
            (false, false) => {
                format!("opt_registry: live [{}], next swap [{}]", list(&self.applied), list(&self.deferred))
            }
        }
    }
}

/// Applies freshly evaluated `states` to `descriptors`: [`LIVE_APPLY`] opts flip now, other
/// `HotToggle` differences are reported as deferred and left alone (their hooks follow the
/// state they were installed with). `BootOnly` opts never change here.
pub fn apply_live(descriptors: &[OptDescriptor], states: &[bool]) -> LiveChange {
    let mut out = LiveChange::default();
    for (d, &on) in descriptors.iter().zip(states) {
        if d.reload_scope != ReloadScope::HotToggle || d.enabled.load(Ordering::Acquire) == on {
            continue;
        }
        if LIVE_APPLY.contains(&d.id) {
            d.enabled.store(on, Ordering::Release);
            out.applied.push((d.id, on));
        } else {
            out.deferred.push((d.id, on));
        }
    }
    out
}

/// Cheap change marker for the sidecar (size + mtime; `None` when absent).
pub fn override_signature(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// One log line naming every disabled opt (empty list when all defaults hold).
pub fn summary_line() -> String {
    let off: Vec<&str> = OPT_REGISTRY.iter().filter(|d| !d.enabled.load(Ordering::Acquire)).map(|d| d.id).collect();
    let on = OPT_REGISTRY.len() - off.len();
    if off.is_empty() {
        format!("opt_registry: {on}/{} enabled", OPT_REGISTRY.len())
    } else {
        format!("opt_registry: {on}/{} enabled, off=[{}]", OPT_REGISTRY.len(), off.join(","))
    }
}

/// Live-toggle one `HotToggle` opt (false for unknown or `BootOnly` IDs).
pub fn set_enabled_live(id: &str, enabled: bool) -> bool {
    match OPT_REGISTRY.iter().find(|d| d.id == id) {
        Some(d) if d.reload_scope == ReloadScope::HotToggle => {
            d.enabled.store(enabled, Ordering::Release);
            true
        }
        _ => false,
    }
}

/// Whether `id` is on, checking its own flag and every transitive dependency.
pub fn is_enabled(id: &str) -> bool {
    is_enabled_in(&OPT_REGISTRY, id, 0)
}

fn is_enabled_in(descriptors: &[OptDescriptor], id: &str, depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    let Some(d) = descriptors.iter().find(|d| d.id == id) else {
        return false;
    };
    d.enabled.load(Ordering::Acquire) && d.deps.iter().all(|dep| is_enabled_in(descriptors, dep, depth + 1))
}

/// Every opt touching `subsystem`, for impact-scoped PR probes.
pub fn opts_for_subsystem(subsystem: &str) -> Vec<&'static str> {
    OPT_REGISTRY
        .iter()
        .filter(|d| d.subsystems.iter().any(|s| s.eq_ignore_ascii_case(subsystem)))
        .map(|d| d.id)
        .collect()
}

/// `O(log N)` binary search for the single culprit among `candidates`, given
/// `has_regression(enabled_subset)`. Returns the culprit and the evaluations used
/// (at most `ceil(log2 N) + 1`).
pub fn bisect_culprit<'a, F>(candidates: &'a [&'a str], mut has_regression: F) -> Option<(&'a str, usize)>
where
    F: FnMut(&[&'a str]) -> bool,
{
    if candidates.is_empty() {
        return None;
    }
    let mut evals = 1usize;
    if !has_regression(candidates) {
        return None;
    }
    let (mut lo, mut hi) = (0usize, candidates.len());
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        evals += 1;
        if has_regression(&candidates[lo..mid]) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some((candidates[lo], evals))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn cfg(pairs: &[(&str, &str)]) -> OptOverrideConfig {
        let owned: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        OptOverrideConfig::from_env_fn(|k| owned.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone()))
    }

    fn idx(id: &str) -> usize {
        OPT_REGISTRY.iter().position(|d| d.id == id).unwrap()
    }

    #[test]
    fn registry_ids_unique_deps_acyclic_ordered_and_all_tiers_present() {
        let mut seen = HashSet::new();
        assert!(OPT_REGISTRY.len() <= 64, "bisect mask covers 64 entries");
        for (i, d) in OPT_REGISTRY.iter().enumerate() {
            assert!(seen.insert(d.id), "duplicate opt id {}", d.id);
            assert!(!d.subsystems.is_empty(), "{} has no subsystems", d.id);
            for dep in d.deps {
                // Deps point strictly backwards, which also proves the DAG is acyclic.
                let di = OPT_REGISTRY.iter().position(|o| o.id == *dep).unwrap_or_else(|| panic!("{} -> missing {dep}", d.id));
                assert!(di < i, "{} depends on later entry {dep}", d.id);
                if d.reload_scope == ReloadScope::BootOnly {
                    assert_eq!(OPT_REGISTRY[di].reload_scope, ReloadScope::BootOnly, "BootOnly {} on HotToggle dep", d.id);
                }
            }
        }
        for t in [OptTier::Tier0, OptTier::Tier1, OptTier::Tier2OptIn] {
            assert!(OPT_REGISTRY.iter().any(|d| d.tier == t), "{} missing", t.as_str());
        }
        assert!(OPT_REGISTRY.iter().any(|d| d.reload_scope == ReloadScope::BootOnly));
        assert_eq!(OPT_REGISTRY[idx(ids::DINO_COLLISION)].tier, OptTier::Tier2OptIn);
        // Every default matches today's behaviour except the named off-by-default opts
        // (new features not yet proven live; chat: Enter opened no input on Dec 13).
        for d in OPT_REGISTRY.iter() {
            assert_eq!(d.default_enabled, !OFF_BY_DEFAULT.contains(&d.id), "{} default", d.id);
        }
    }

    #[test]
    fn perf_opts_claim_same_game_and_features_are_opt_in_tier() {
        // A Tier0/Tier1 opt claims identical (or bounded) behavior: that is a perf claim the parity
        // gate must see. A feature changes the game on purpose, which only Tier2OptIn may do.
        for d in OPT_REGISTRY.iter() {
            if d.kind == OptKind::Feature {
                assert_eq!(d.tier, OptTier::Tier2OptIn, "feature {} must be Tier2OptIn", d.id);
            }
            if d.tier != OptTier::Tier2OptIn {
                assert_eq!(d.kind, OptKind::Perf, "{} is {} so it is a perf opt", d.id, d.tier.as_str());
            }
        }
        assert_eq!(OPT_REGISTRY[idx(ids::WHEEL)].kind, OptKind::Feature);
        assert_eq!(OPT_REGISTRY[idx(ids::CPUFIX)].kind, OptKind::Perf);
    }

    /// Opts that ship off until proven in the real game; everything else defaults on.
    const OFF_BY_DEFAULT: [&str; 11] =
        [ids::BOOT_MALLOCFIX, ids::BOOT_TICKFIX, ids::BOOT_CHUNKMERGE, ids::CHAT, ids::KEEP_WORLD, ids::CPUFIX_STREAM_FETCH_AHEAD, ids::CPUFIX_GC_WALK, ids::VISFIX_NEAR_BOX, ids::CPUFIX_SEARCH_LISTS, ids::CPUFIX_GAME_FIRST, ids::CULLFIX_HIDDEN_DRAWS];

    #[test]
    fn defaults_keep_everything_on_and_all_opts_zero_is_stock() {
        let states = evaluate_opt_states(&OPT_REGISTRY, &OptOverrideConfig::default());
        for (d, on) in OPT_REGISTRY.iter().zip(&states) {
            assert_eq!(*on, !OFF_BY_DEFAULT.contains(&d.id), "{}", d.id);
        }
        let stock = evaluate_opt_states(&OPT_REGISTRY, &cfg(&[("ARK_ALL_OPTS", "0")]));
        assert!(stock.iter().all(|&on| !on), "ARK_ALL_OPTS=0 must disable every opt");
    }

    #[test]
    fn disabling_a_parent_closes_over_the_whole_subtree() {
        let s = evaluate_opt_states(&OPT_REGISTRY, &cfg(&[("ARK_OPT_DISABLE", "visfix")]));
        for id in [ids::VISFIX, ids::VIS_ORACLE] {
            assert!(!s[idx(id)], "{id} must be off when visfix is off");
        }
        assert!(s[idx(ids::CPUFIX)] && s[idx(ids::HITREG)]);

        let s = evaluate_opt_states(&OPT_REGISTRY, &cfg(&[("ARK_OPT_DISABLE", "cpufix.*,loadfix")]));
        assert!(s[idx(ids::CPUFIX)], "prefix pattern cpufix.* leaves the parent on");
        assert!(!s[idx(ids::CPUFIX_GC_INCREMENTAL_PURGE)]);
        assert!(!s[idx(ids::LOADFIX_STREAM_FILE)], "stream_file follows loadfix");

        let s = evaluate_opt_states(&OPT_REGISTRY, &cfg(&[("ARK_OPT_DISABLE", "hooks.root")]));
        assert!(!s[idx(ids::GRAPHICS)] && !s[idx(ids::CPUFIX_GC_INCREMENTAL_PURGE)]);
        assert!(s[idx(ids::LOADFIX)] && s[idx(ids::LOADFIX_STREAM_FILE)], "boot opts do not hang off hooks.root");
    }

    #[test]
    fn hot_sidecar_never_flips_boot_only_opts() {
        let hot = cfg(&[("ARK_ALL_OPTS", "0")]);
        let boot = OptOverrideConfig::default();
        let s = evaluate_opt_states_scoped(&OPT_REGISTRY, &hot, &boot);
        for d in &OPT_REGISTRY {
            let on = s[idx(d.id)];
            match d.reload_scope {
                ReloadScope::HotToggle => assert!(!on, "{} must follow the sidecar", d.id),
                ReloadScope::BootOnly => assert_eq!(on, d.default_enabled, "{} must keep its boot state", d.id),
            }
        }
    }

    #[test]
    fn bisect_mask_slices_and_log_n_culprit_isolation() {
        let s = evaluate_opt_states(&OPT_REGISTRY, &cfg(&[("ARK_OPT_BISECT_MASK", "0x5")]));
        assert!(s[0] && !s[1] && !s[2], "bit 2 (vis_oracle) closes to off without bit 1 (visfix)");
        let s = evaluate_opt_states(&OPT_REGISTRY, &cfg(&[("ARK_OPT_BISECT_MASK", "7")]));
        assert!(s[0] && s[1] && s[2] && !s[3]);

        let s = evaluate_opt_states(
            &OPT_REGISTRY,
            &cfg(&[("ARK_OPT_BISECT_LO", "10"), ("ARK_OPT_BISECT_HI", "11")]),
        );
        assert!(s[0], "hooks.root stays on during a slice");
        assert!(s[10] && !s[9] && !s[11]);

        let candidates: Vec<&str> = OPT_REGISTRY
            .iter()
            .filter(|d| d.reload_scope == ReloadScope::HotToggle && d.id != ids::HOOKS_ROOT)
            .map(|d| d.id)
            .collect();
        let budget = (candidates.len() as f64).log2().ceil() as usize + 1;
        for target in &candidates {
            let (found, evals) = bisect_culprit(&candidates, |sub| sub.contains(target)).unwrap();
            assert_eq!(found, *target);
            assert!(evals <= budget, "{target}: {evals} evals > {budget}");
        }
        assert_eq!(bisect_culprit(&candidates, |_| false), None, "no regression -> no culprit");
    }

    #[test]
    fn sidecar_file_overrides_env_and_path_resolution() {
        let dir = std::env::temp_dir();
        let tmp = dir.join(format!("ark-opt-override-test-{}.env", std::process::id()));
        std::fs::write(&tmp, "# stock arm\nARK_ALL_OPTS=0\n").unwrap();
        let a = OptOverrideConfig::from_env_with_override_file(Some(&tmp));
        assert_eq!(a.all_opts, Some(false));
        std::fs::write(&tmp, "ARK_ALL_OPTS=1\nARK_OPT_DISABLE=\"hitreg, dino_collision\"\n").unwrap();
        let b = OptOverrideConfig::from_env_with_override_file(Some(&tmp));
        let _ = std::fs::remove_file(&tmp);
        let s = evaluate_opt_states(&OPT_REGISTRY, &b);
        assert!(!s[idx(ids::HITREG)] && !s[idx(ids::DINO_COLLISION)] && s[idx(ids::GRAPHICS)]);

        assert_eq!(override_file_path_with(&dir, |_| None), dir.join(OVERRIDE_FILE_NAME));
        assert_eq!(
            override_file_path_with(&dir, |k| (k == "ARK_OPT_OVERRIDE_FILE").then(|| " C:/x/o.env ".into())),
            PathBuf::from("C:/x/o.env")
        );
    }

    #[test]
    fn sidecar_edit_flips_live_opts_now_and_defers_install_time_ones() {
        let local: [OptDescriptor; 4] = [
            OptDescriptor::new(ids::HOOKS_ROOT, OptTier::Tier0, ReloadScope::HotToggle, &["x"], &[], true),
            OptDescriptor::new(ids::VISFIX, OptTier::Tier0, ReloadScope::HotToggle, &["x"], &[ids::HOOKS_ROOT], true),
            OptDescriptor::new(ids::LOADFIX, OptTier::Tier0, ReloadScope::BootOnly, &["x"], &[], true),
            OptDescriptor::new(ids::CHAT, OptTier::Tier2OptIn, ReloadScope::HotToggle, &["x"], &[ids::HOOKS_ROOT], false),
        ];
        // ARK_OPT_ENABLE=chat + ARK_OPT_DISABLE=visfix, and a BootOnly difference that must not move.
        let c = apply_live(&local, &[true, false, false, true]);
        assert_eq!(c.applied, vec![(ids::CHAT, true)]);
        assert_eq!(c.deferred, vec![(ids::VISFIX, false)]);
        assert!(local[3].enabled.load(Ordering::Acquire), "chat on without a swap");
        assert!(local[1].enabled.load(Ordering::Acquire), "visfix keeps its installed state");
        assert!(local[2].enabled.load(Ordering::Acquire), "BootOnly untouched");
        assert_eq!(c.summary_line(), "opt_registry: live [chat=on], next swap [visfix=off]");
        // File deleted -> defaults: chat goes back off live; nothing else differs any more.
        let c = apply_live(&local, &[true, true, true, false]);
        assert_eq!(c, LiveChange { applied: vec![(ids::CHAT, false)], deferred: vec![] });
        assert_eq!(apply_live(&local, &[true, true, true, false]), LiveChange::default());
        for id in LIVE_APPLY {
            let d = OPT_REGISTRY.iter().find(|d| d.id == id).unwrap();
            assert_eq!(d.reload_scope, ReloadScope::HotToggle, "{id} live but BootOnly");
        }
    }

    #[test]
    fn override_signature_tracks_edits_and_deletion() {
        let tmp = std::env::temp_dir().join(format!("ark-opt-sig-{}.env", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(override_signature(&tmp), None);
        std::fs::write(&tmp, "ARK_OPT_ENABLE=chat\n").unwrap();
        let a = override_signature(&tmp);
        std::fs::write(&tmp, "ARK_OPT_ENABLE=chat,visfix\n").unwrap();
        let b = override_signature(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert!(a.is_some() && b.is_some() && a != b, "size change shows even within one mtime tick");
        assert_eq!(override_signature(&tmp), None);
    }

    #[test]
    fn is_enabled_checks_transitive_deps_and_boot_only_refuses_live_toggle() {
        let local: [OptDescriptor; 3] = [
            OptDescriptor::new("a", OptTier::Tier0, ReloadScope::HotToggle, &["x"], &[], true),
            OptDescriptor::new("b", OptTier::Tier0, ReloadScope::HotToggle, &["x"], &["a"], true),
            OptDescriptor::new("c", OptTier::Tier1, ReloadScope::HotToggle, &["x"], &["b"], true),
        ];
        assert!(is_enabled_in(&local, "c", 0));
        local[0].enabled.store(false, Ordering::Release);
        assert!(!is_enabled_in(&local, "c", 0), "grandparent off -> leaf off");
        assert!(!is_enabled_in(&local, "missing", 0));
        assert!(!set_enabled_live(ids::LOADFIX, false), "BootOnly refuses live toggle");
        assert!(!set_enabled_live("no.such.opt", false));
        assert!(opts_for_subsystem("streaming").contains(&ids::VIS_ORACLE));
    }
}

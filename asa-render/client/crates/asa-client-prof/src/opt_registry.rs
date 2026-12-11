// opt_registry.rs — Layer 4: CaffeineMC Lithium-style hierarchical optimization DAG registry
// with live hot-toggle support, env/config disable lists (`ASA_OPT_DISABLE=...`, `ASA_ALL_OPTS=0`),
// and `O(log N)` automatic bisection masks (`ASA_OPT_BISECT_LO` / `ASA_OPT_BISECT_HI` / `ASA_OPT_BISECT_MASK`).

use std::sync::atomic::{AtomicBool, Ordering};

/// Explicit 3-tier optimization classification (docs/EXACT_PARITY_ARCHITECTURE.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptTier {
    /// Mathematically equivalence-preserving (async compute, HZB/occlusion, I/O cache). Default-on.
    Tier0,
    /// Measurable bounded envelope (0.08° VSM sun hysteresis, streaming pool stabilization, off-screen anim budget).
    Tier1,
    /// Explicit visible/behavioral opt-in feature (DLSS Quality 66.7%, FSR 3.1 Frame Gen, local MP compat).
    Tier2OptIn,
}

impl OptTier {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier0 => "Tier0",
            Self::Tier1 => "Tier1",
            Self::Tier2OptIn => "Tier2OptIn",
        }
    }
}

/// Whether an optimization can be toggled live on hot-reload / same-binary A/B or requires cold boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReloadScope {
    HotToggle,
    BootOnly,
}

impl ReloadScope {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HotToggle => "HotToggle",
            Self::BootOnly => "BootOnly",
        }
    }
}

/// Static + live atomic descriptor for a single client optimization hook or CVar group.
pub struct OptDescriptor {
    pub id: &'static str,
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
        Self {
            id,
            tier,
            reload_scope,
            subsystems,
            deps,
            default_enabled,
            enabled: AtomicBool::new(default_enabled),
        }
    }
}

/// Canonical optimization IDs referenced by `hooks.rs`, `gpu_opts.rs`, `mem_fixes.rs`, and `virtual_ucas.rs`.
pub mod ids {
    pub const RENDERER_3D: &str = ark_ue_bridge::SubsystemId::Renderer3D.opt_id();
    pub const HOOKS_ROOT: &str = "hooks.root";
    pub const CVAR_TIER0_IO_CACHE: &str = "cvar.tier0.io_cache";
    pub const CVAR_TIER0_HZB: &str = "cvar.tier0.hzb";
    pub const CVAR_TIER0_CLOUDS_ASYNC: &str = "cvar.tier0.clouds_async";
    pub const CVAR_TIER0_LUMEN_ASYNC: &str = "cvar.tier0.lumen_async";
    pub const CVAR_TIER0_LUMEN_SURFACE_CULL: &str = "cvar.tier0.lumen_surface_cull";
    pub const CVAR_TIER0_VSM_HZB_AND_CACHE: &str = "cvar.tier0.vsm_hzb_and_cache";
    pub const CVAR_TIER1_STREAMING_POOL: &str = "cvar.tier1.streaming_pool";
    pub const CVAR_TIER1_BLOOM_ASYNC: &str = "cvar.tier1.bloom_async";
    pub const CVAR_TIER1_LUMEN_FEEDBACK: &str = "cvar.tier1.lumen_feedback";
    pub const CVAR_TIER1_ANIM_BUDGET: &str = "cvar.tier1.anim_budget";
    pub const HOOK_VSM_SUN_SNAP: &str = "hook.vsm_sun_snap";
    pub const HOOK_DLSS_QUALITY_LOCK: &str = "hook.dlss_quality_lock";
    pub const HOOK_FSR_FRAME_GEN: &str = "hook.fsr_frame_gen";
    pub const BOOT_MEM_FIXES: &str = "boot.mem_fixes";
    pub const BOOT_D3D12_TIER0: &str = "boot.d3d12_tier0";
    pub const BOOT_VIRTUAL_UCAS: &str = "boot.virtual_ucas";
    pub const HOOK_LOCAL_MP_COMPAT: &str = "hook.local_mp_compat";
    pub const HOOK_VRAM_BUDGET_HYSTERESIS: &str = "hook.vram_budget_hysteresis";
}

/// Process-wide hierarchical optimization registry covering every client hook and CVar group.
pub static OPT_REGISTRY: [OptDescriptor; 20] = [
    OptDescriptor::new(
        ids::HOOKS_ROOT,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["hooks"],
        &[],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER0_IO_CACHE,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["data", "iostore"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER0_HZB,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["graphics", "visibility"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER0_CLOUDS_ASYNC,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["graphics", "clouds"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER0_LUMEN_ASYNC,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["graphics", "lumen"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER0_LUMEN_SURFACE_CULL,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["computations", "lumen"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER0_VSM_HZB_AND_CACHE,
        OptTier::Tier0,
        ReloadScope::HotToggle,
        &["computations", "graphics", "vsm"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER1_STREAMING_POOL,
        OptTier::Tier1,
        ReloadScope::HotToggle,
        &["data", "vram"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER1_BLOOM_ASYNC,
        OptTier::Tier1,
        ReloadScope::HotToggle,
        &["graphics", "postprocess"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER1_LUMEN_FEEDBACK,
        OptTier::Tier1,
        ReloadScope::HotToggle,
        &["computations", "lumen"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::CVAR_TIER1_ANIM_BUDGET,
        OptTier::Tier1,
        ReloadScope::HotToggle,
        &["animations"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::HOOK_VSM_SUN_SNAP,
        OptTier::Tier1,
        ReloadScope::HotToggle,
        &["graphics", "vsm"],
        &[ids::HOOKS_ROOT, ids::CVAR_TIER0_VSM_HZB_AND_CACHE],
        true,
    ),
    OptDescriptor::new(
        ids::HOOK_DLSS_QUALITY_LOCK,
        OptTier::Tier2OptIn,
        ReloadScope::HotToggle,
        &["graphics", "upscaler"],
        &[ids::HOOKS_ROOT],
        true,
    ),
    OptDescriptor::new(
        ids::HOOK_FSR_FRAME_GEN,
        OptTier::Tier2OptIn,
        ReloadScope::HotToggle,
        &["graphics", "upscaler"],
        &[ids::HOOKS_ROOT],
        false,
    ),
    OptDescriptor::new(
        ids::BOOT_MEM_FIXES,
        OptTier::Tier0,
        ReloadScope::BootOnly,
        &["memory", "boot"],
        &[],
        true,
    ),
    OptDescriptor::new(
        ids::BOOT_D3D12_TIER0,
        OptTier::Tier0,
        ReloadScope::BootOnly,
        &["graphics", "d3d12", "vram"],
        &[],
        true,
    ),
    OptDescriptor::new(
        ids::BOOT_VIRTUAL_UCAS,
        OptTier::Tier0,
        ReloadScope::BootOnly,
        &["data", "iostore"],
        &[],
        true,
    ),
    OptDescriptor::new(
        ids::HOOK_LOCAL_MP_COMPAT,
        OptTier::Tier2OptIn,
        ReloadScope::BootOnly,
        &["net"],
        &[],
        false,
    ),
    OptDescriptor::new(
        ids::HOOK_VRAM_BUDGET_HYSTERESIS,
        OptTier::Tier1,
        ReloadScope::HotToggle,
        &["data", "vram"],
        &[ids::HOOKS_ROOT, ids::CVAR_TIER1_STREAMING_POOL],
        true,
    ),
    OptDescriptor::new(
        ids::RENDERER_3D,
        OptTier::Tier2OptIn,
        ReloadScope::HotToggle,
        &["renderer"],
        &[],
        false,
    ),
];

/// Parsed env/config override specification (`ASA_ALL_OPTS`, `ASA_OPT_DISABLE`, `ASA_OPT_ENABLE`,
/// `ASA_OPT_BISECT_LO` / `ASA_OPT_BISECT_HI`, `ASA_OPT_BISECT_MASK`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptOverrideConfig {
    /// `ASA_ALL_OPTS=0` -> stock oracle baseline (all hot-toggle and opt-in optimizations disabled).
    pub all_opts: Option<bool>,
    /// Comma-separated IDs or prefix patterns (`cvar.tier1.*`, `hook.vsm_sun_snap`) to disable.
    pub disable_patterns: Vec<String>,
    /// Comma-separated IDs or prefix patterns to explicitly enable.
    pub enable_patterns: Vec<String>,
    /// Optional half-open `[lo, hi)` bisection slice over `OPT_REGISTRY` indices.
    pub bisect_range: Option<(usize, usize)>,
    /// Optional 64-bit bitmask over `OPT_REGISTRY` indices (`bit i == 1` -> enabled).
    pub bisect_mask: Option<u64>,
}

impl OptOverrideConfig {
    pub fn from_env_fn<F: Fn(&str) -> Option<String>>(get: F) -> Self {
        let parse_opt_bool = |key: &str| -> Option<bool> {
            match get(key)?.trim() {
                "0" | "false" | "FALSE" | "off" | "OFF" => Some(false),
                "1" | "true" | "TRUE" | "on" | "ON" => Some(true),
                _ => None,
            }
        };
        let split_csv = |key: &str| -> Vec<String> {
            get(key)
                .map(|s| {
                    s.split(',')
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };

        let all_opts = parse_opt_bool("ASA_ALL_OPTS");
        let disable_patterns = split_csv("ASA_OPT_DISABLE");
        let enable_patterns = split_csv("ASA_OPT_ENABLE");

        let bisect_lo = get("ASA_OPT_BISECT_LO").and_then(|s| s.trim().parse::<usize>().ok());
        let bisect_hi = get("ASA_OPT_BISECT_HI").and_then(|s| s.trim().parse::<usize>().ok());
        let bisect_range = match (bisect_lo, bisect_hi) {
            (Some(lo), Some(hi)) => Some((lo, hi)),
            (Some(lo), None) => Some((lo, OPT_REGISTRY.len())),
            (None, Some(hi)) => Some((0, hi)),
            (None, None) => None,
        };

        let bisect_mask = get("ASA_OPT_BISECT_MASK").and_then(|raw| {
            let s = raw.trim();
            if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()
            } else {
                s.parse::<u64>().ok()
            }
        });

        Self {
            all_opts,
            disable_patterns,
            enable_patterns,
            bisect_range,
            bisect_mask,
        }
    }

    /// Parse simple `KEY=VALUE` lines from a sidecar hot-reload override file (`asa_opt_override.env`).
    pub fn parse_override_file_text(text: &str) -> std::collections::HashMap<String, String> {
        let mut map = std::collections::HashMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'');
                if !key.is_empty() {
                    map.insert(key.to_string(), val.to_string());
                }
            }
        }
        map
    }

    /// Resolve optional live hot-reload override file: `ASA_OPT_OVERRIDE_FILE` -> `<exe_dir>/asa_opt_override.env`.
    pub fn default_override_file_path() -> Option<std::path::PathBuf> {
        if let Ok(p) = std::env::var("ASA_OPT_OVERRIDE_FILE") {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                return Some(std::path::PathBuf::from(trimmed));
            }
        }
        let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        let candidate = exe_dir.join("asa_opt_override.env");
        if candidate.exists() { Some(candidate) } else { None }
    }

    /// Build config from process env overlaid with an optional sidecar override file (`asa_opt_override.env`),
    /// enabling same-binary live hot-reload A/B toggles (`ASA_ALL_OPTS=0` <-> `1`) without cold rebooting.
    pub fn from_env_with_override_file(override_path: Option<&std::path::Path>) -> Self {
        let overrides = override_path
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|txt| Self::parse_override_file_text(&txt))
            .unwrap_or_default();
        Self::from_env_fn(|k| overrides.get(k).cloned().or_else(|| std::env::var(k).ok()))
    }

    pub fn from_env() -> Self {
        let path = Self::default_override_file_path();
        Self::from_env_with_override_file(path.as_deref())
    }
}

/// Read one runtime knob from the live hot-reload sidecar (`asa_opt_override.env`) first, then the
/// process environment. Lets `tools/grind.ts --ab` switch diagnostic phases (e.g. `ASA_GPU_PASS_PROBE`)
/// inside one live session, since a hot-reload cannot change the process environment.
pub fn override_var(key: &str) -> Option<String> {
    override_var_from(OptOverrideConfig::default_override_file_path().as_deref(), key)
}

/// Pure form of [`override_var`] for tests: sidecar file at `override_path` wins over the process env.
pub fn override_var_from(override_path: Option<&std::path::Path>, key: &str) -> Option<String> {
    override_path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|txt| OptOverrideConfig::parse_override_file_text(&txt).remove(key))
        .or_else(|| std::env::var(key).ok())
}

#[inline]
fn pattern_matches(id: &str, pat: &str) -> bool {
    if let Some(prefix) = pat.strip_suffix('*') {
        id.starts_with(prefix)
    } else {
        id.eq_ignore_ascii_case(pat)
    }
}

/// Pure evaluator computing effective enabled state for every entry in `descriptors` given `cfg`,
/// enforcing Lithium-style DAG dependency closure (if any dependency is disabled, dependents disable).
pub fn evaluate_opt_states(descriptors: &[OptDescriptor], cfg: &OptOverrideConfig) -> Vec<bool> {
    let mut raw = Vec::with_capacity(descriptors.len());
    for (idx, d) in descriptors.iter().enumerate() {
        let mut on = match cfg.all_opts {
            Some(false) => false,
            Some(true) => d.default_enabled,
            None => d.default_enabled,
        };

        if let Some((lo, hi)) = cfg.bisect_range {
            // Root dependency stays enabled during bisection so child leaves can be isolated cleanly.
            if d.id == ids::HOOKS_ROOT {
                on = true;
            } else {
                on = on && idx >= lo && idx < hi;
            }
        }
        if let Some(mask) = cfg.bisect_mask {
            if idx < 64 {
                on = (mask & (1u64 << idx)) != 0;
            } else {
                on = false;
            }
        }
        if cfg.enable_patterns.iter().any(|p| pattern_matches(d.id, p)) {
            on = true;
        }
        if cfg.disable_patterns.iter().any(|p| pattern_matches(d.id, p)) {
            on = false;
        }
        raw.push(on);
    }

    // Fixed-point DAG dependency propagation (prevents orphaned dependents when a parent is off).
    let mut changed = true;
    while changed {
        changed = false;
        for (idx, d) in descriptors.iter().enumerate() {
            if !raw[idx] {
                continue;
            }
            for &dep_id in d.deps {
                let dep_on = descriptors
                    .iter()
                    .position(|other| other.id == dep_id)
                    .map(|di| raw[di])
                    .unwrap_or(false);
                if !dep_on {
                    raw[idx] = false;
                    changed = true;
                    break;
                }
            }
        }
    }
    raw
}

/// Apply `OptOverrideConfig` to the process-global `OPT_REGISTRY`.
pub fn apply_config(cfg: &OptOverrideConfig) {
    let states = evaluate_opt_states(&OPT_REGISTRY, cfg);
    for (d, on) in OPT_REGISTRY.iter().zip(states) {
        d.enabled.store(on, Ordering::Release);
    }
}

/// Initialize the process-global `OPT_REGISTRY` from current environment variables.
pub fn init_from_env() {
    apply_config(&OptOverrideConfig::from_env());
}

/// Live-toggle a single optimization by ID (returns false if ID is unknown or BootOnly).
pub fn set_enabled_live(id: &str, enabled: bool) -> bool {
    let Some(d) = OPT_REGISTRY.iter().find(|d| d.id == id) else {
        return false;
    };
    if d.reload_scope == ReloadScope::BootOnly {
        return false;
    }
    d.enabled.store(enabled, Ordering::Release);
    true
}

/// Query effective runtime enabled status of an optimization (checks its own `AtomicBool` AND
/// all transitive dependencies in `OPT_REGISTRY`).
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
    if !d.enabled.load(Ordering::Acquire) {
        return false;
    }
    for &dep in d.deps {
        if !is_enabled_in(descriptors, dep, depth + 1) {
            return false;
        }
    }
    true
}

/// Return all registered optimization IDs affecting a given subsystem (for targeted PR probe routing).
pub fn opts_for_subsystem(subsystem: &str) -> Vec<&'static str> {
    OPT_REGISTRY
        .iter()
        .filter(|d| d.subsystems.iter().any(|s| s.eq_ignore_ascii_case(subsystem)))
        .map(|d| d.id)
        .collect()
}

/// Pure `O(log N)` binary-search bisector over a slice of candidate optimization IDs.
/// Given a predicate `has_regression(enabled_subset) -> bool`, isolates the single minimal
/// offending optimization in at most `ceil(log2 N) + 1` evaluations.
pub fn bisect_culprit<'a, F>(candidates: &'a [&'a str], mut has_regression: F) -> Option<(&'a str, usize)>
where
    F: FnMut(&[&'a str]) -> bool,
{
    if candidates.is_empty() {
        return None;
    }
    let mut evals = 0usize;
    let mut lo = 0usize;
    let mut hi = candidates.len();

    evals += 1;
    if !has_regression(&candidates[lo..hi]) {
        return None;
    }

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

    #[test]
    fn registry_has_unique_ids_valid_acyclic_deps_and_covers_all_tiers() {
        let mut ids_seen = HashSet::new();
        for d in &OPT_REGISTRY {
            assert!(ids_seen.insert(d.id), "duplicate opt id: {}", d.id);
            assert!(!d.subsystems.is_empty(), "opt {} has no subsystems", d.id);
            for &dep in d.deps {
                assert!(
                    OPT_REGISTRY.iter().any(|o| o.id == dep),
                    "opt {} references missing dep {}",
                    d.id,
                    dep
                );
                assert_ne!(dep, d.id, "opt {} cannot depend on itself", d.id);
            }
        }
        assert!(OPT_REGISTRY.iter().any(|d| d.tier == OptTier::Tier0));
        assert!(OPT_REGISTRY.iter().any(|d| d.tier == OptTier::Tier1));
        assert!(OPT_REGISTRY.iter().any(|d| d.tier == OptTier::Tier2OptIn));
        assert!(OPT_REGISTRY.iter().any(|d| d.reload_scope == ReloadScope::HotToggle));
        assert!(OPT_REGISTRY.iter().any(|d| d.reload_scope == ReloadScope::BootOnly));
    }

    #[test]
    fn all_opts_zero_and_disable_patterns_propagate_through_dag() {
        // ASA_ALL_OPTS=0 disables everything (stock oracle baseline)
        let stock_cfg = OptOverrideConfig::from_env_fn(|k| match k {
            "ASA_ALL_OPTS" => Some("0".into()),
            _ => None,
        });
        let stock_states = evaluate_opt_states(&OPT_REGISTRY, &stock_cfg);
        assert!(
            stock_states.iter().all(|&on| !on),
            "ASA_ALL_OPTS=0 must disable every optimization"
        );

        // Disabling `cvar.tier0.vsm_hzb_and_cache` automatically disables dependent `hook.vsm_sun_snap`!
        let dep_cfg = OptOverrideConfig::from_env_fn(|k| match k {
            "ASA_OPT_DISABLE" => Some("cvar.tier0.vsm_hzb_and_cache,cvar.tier1.*".into()),
            _ => None,
        });
        let dep_states = evaluate_opt_states(&OPT_REGISTRY, &dep_cfg);
        let state_of = |id: &str| {
            let idx = OPT_REGISTRY.iter().position(|d| d.id == id).unwrap();
            dep_states[idx]
        };
        assert!(!state_of(ids::CVAR_TIER0_VSM_HZB_AND_CACHE));
        assert!(
            !state_of(ids::HOOK_VSM_SUN_SNAP),
            "dependent hook.vsm_sun_snap must auto-disable when parent dep is disabled"
        );
        assert!(!state_of(ids::CVAR_TIER1_STREAMING_POOL));
        assert!(
            !state_of(ids::HOOK_VRAM_BUDGET_HYSTERESIS),
            "dependent hook.vram_budget_hysteresis must auto-disable when cvar.tier1.streaming_pool is disabled"
        );
        assert!(!state_of(ids::CVAR_TIER1_ANIM_BUDGET));
        assert!(state_of(ids::CVAR_TIER0_HZB));
    }

    #[test]
    fn bisect_mask_and_o_log_n_culprit_isolation() {
        let candidates: Vec<&str> = OPT_REGISTRY
            .iter()
            .filter(|d| d.reload_scope == ReloadScope::HotToggle && d.id != ids::HOOKS_ROOT)
            .map(|d| d.id)
            .collect();
        assert!(candidates.len() >= 10);

        let culprit_target = ids::HOOK_VSM_SUN_SNAP;
        let (found, evals) = bisect_culprit(&candidates, |subset| subset.contains(&culprit_target))
            .expect("bisect must isolate culprit");
        assert_eq!(found, culprit_target);
        // ceil(log2(13)) + 1 = 5 evaluations max
        let max_budget = (candidates.len() as f64).log2().ceil() as usize + 1;
        assert!(
            evals <= max_budget,
            "bisect took {evals} evals, expected <= {max_budget}"
        );

        // Verify bitmask env var works cleanly
        let mask_cfg = OptOverrideConfig::from_env_fn(|k| match k {
            "ASA_OPT_BISECT_MASK" => Some("0x5".into()), // bits 0 and 2 only
            _ => None,
        });
        let states = evaluate_opt_states(&OPT_REGISTRY, &mask_cfg);
        assert!(states[0]);
        assert!(!states[1]);
        assert!(states[2]);
        assert!(!states[3]);
    }

    #[test]
    fn sidecar_override_file_toggles_stock_oracle_and_bisect_slice() {
        let tmp = std::env::temp_dir().join(format!("asa-opt-override-test-{}.env", std::process::id()));
        std::fs::write(&tmp, "# Stock oracle baseline\nASA_ALL_OPTS=0\n").unwrap();
        let cfg_a = OptOverrideConfig::from_env_with_override_file(Some(&tmp));
        let states_a = evaluate_opt_states(&OPT_REGISTRY, &cfg_a);
        assert!(states_a.iter().all(|&on| !on));

        std::fs::write(
            &tmp,
            "ASA_ALL_OPTS=1\nASA_OPT_BISECT_LO=11\nASA_OPT_BISECT_HI=12\nASA_OPT_ENABLE=cvar.tier0.vsm_hzb_and_cache\n",
        )
        .unwrap();
        let cfg_b = OptOverrideConfig::from_env_with_override_file(Some(&tmp));
        let states_b = evaluate_opt_states(&OPT_REGISTRY, &cfg_b);
        let _ = std::fs::remove_file(&tmp);
        assert!(states_b[0], "hooks.root stays active during bisection");
        assert!(states_b[6], "explicit prerequisite dep stays active");
        assert!(states_b[11], "target opt #11 is active");
        assert!(!states_b[1], "outside slice stays off");
    }

    #[test]
    fn override_var_prefers_sidecar_file_over_process_env() {
        let tmp = std::env::temp_dir().join(format!("asa-opt-override-var-{}.env", std::process::id()));
        std::fs::write(&tmp, "ASA_GPU_PASS_PROBE=1\nASA_GPU_PASS_PROBE_START_SEC=2\n").unwrap();
        assert_eq!(
            override_var_from(Some(&tmp), "ASA_GPU_PASS_PROBE").as_deref(),
            Some("1")
        );
        assert_eq!(
            override_var_from(Some(&tmp), "ASA_GPU_PASS_PROBE_START_SEC").as_deref(),
            Some("2")
        );
        std::fs::write(&tmp, "ASA_ALL_OPTS=1\n").unwrap();
        let missing = override_var_from(Some(&tmp), "ASA_TEST_KEY_THAT_IS_NEVER_SET_9F3A");
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(missing, None, "absent from sidecar and env -> None");
    }
}

//! `ark-stream.json` auto-discovery, fail-closed validation, and independent `perf_hooks_enabled` / `streaming_enabled` mode gating for Steam Play launches.
//!
//! Reads `<exe_dir>/ark-stream.json` (written by `ark-patcher` next to `ShooterGame.exe`) once per
//! payload activation so Product 1 (`client-perf`) and Product 2 (`live-stream`) stay 100%
//! independent:
//! - Absent `ark-stream.json` + no `-arkstream`/`ARK_STREAM_URL` -> `PerfOnly` (zero streaming overhead).
//! - `ark-stream.json` with `origin_url, perf_hooks_enabled: false` -> `StreamOnly`
//!   (streaming VFS active, all perf/bug-fix/overlay hooks OFF).
//! - `ark-stream.json` with `origin_url, perf_hooks_enabled: true` -> `Both`
//!   (normal Steam Play click activates both with zero CLI scripts or env vars).
//! - Malformed/unreadable `ark-stream.json` -> 100% fail-closed `Stock` (`perf=off, stream=off`).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ark_loader_abi::shared::{has_switch_in, switch_value_in};
use serde::Deserialize;

/// Sibling config file written by `ark-patcher` next to `ShooterGame.exe`.
pub const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
/// Only schema version accepted by this payload (fail-closed on unknown versions).
pub const STREAM_CONFIG_SCHEMA_VERSION: u32 = 1;
/// Default L1 RAM cache cap in MiB when neither CLI, env, nor `ark-stream.json` specifies one.
pub const DEFAULT_STREAM_RAM_MB: usize = 256;
/// Default relative L2 cache folder name under `<exe_dir>`.
pub const DEFAULT_STREAM_CACHE_DIR_NAME: &str = "ark-stream-cache";

static PERF_HOOKS_ACTIVE: AtomicBool = AtomicBool::new(true);
static STREAM_HOOKS_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Effective product combination active for the current payload activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadMode {
    /// Neither performance/bug-fix hooks nor world streaming active (explicit off or malformed JSON fail-closed).
    Stock,
    /// Product 1 (`client-perf`) only: all perf/bug-fix hooks ON, zero streaming overhead.
    PerfOnly,
    /// Product 2 (`live-stream`) only: streaming VFS ON, all perf/bug-fix/overlay hooks OFF.
    StreamOnly,
    /// Product 1 + Product 2 active together.
    Both,
}

impl PayloadMode {
    pub const fn from_flags(perf_hooks_enabled: bool, streaming_enabled: bool) -> Self {
        match (perf_hooks_enabled, streaming_enabled) {
            (false, false) => Self::Stock,
            (true, false) => Self::PerfOnly,
            (false, true) => Self::StreamOnly,
            (true, true) => Self::Both,
        }
    }

    pub const fn perf_hooks_enabled(self) -> bool {
        matches!(self, Self::PerfOnly | Self::Both)
    }

    pub const fn streaming_enabled(self) -> bool {
        matches!(self, Self::StreamOnly | Self::Both)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::PerfOnly => "perf_only",
            Self::StreamOnly => "stream_only",
            Self::Both => "both",
        }
    }
}

/// Raw JSON schema written by `ark-patcher`.
/// Accepts legacy enable fields for compatibility.
#[derive(Debug, Deserialize)]
struct RawStreamConfig {
    schema_version: Option<u32>,
    product: Option<String>,
    game: Option<String>,
    managed_by: Option<String>,
    version: Option<String>,
    virtual_container: Option<String>,
    stream_enabled: Option<bool>,
    streaming_enabled: Option<bool>,
    perf_hooks_enabled: Option<bool>,
    origin_url: Option<String>,
    ram_mb: Option<usize>,
    disk_mb: Option<usize>,
    /// Legacy alias for `disk_mb` written by older launchers.
    cache_mb: Option<usize>,
    cache_dir: Option<String>,
}

/// Validated `ark-stream.json` contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFileConfig {
    pub schema_version: Option<u32>,
    pub product: Option<String>,
    pub game: Option<String>,
    pub managed_by: Option<String>,
    pub version: Option<String>,
    pub virtual_container: Option<String>,
    pub streaming_enabled: bool,
    pub perf_hooks_enabled: bool,
    pub origin_url: Option<String>,
    pub ram_mb: Option<usize>,
    /// L2 disk cap in MiB (`disk_mb`, else legacy `cache_mb`); absent = keep all downloads.
    pub disk_mb: Option<usize>,
    pub cache_dir: Option<PathBuf>,
}

/// Result of attempting to load sibling `ark-stream.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLoadOutcome {
    /// File does not exist (`NotFound`): zero JSON parsing, zero streaming overhead.
    Absent,
    /// File existed and passed strict schema validation.
    Loaded(StreamFileConfig),
    /// File existed (or failed I/O other than `NotFound`) and failed parsing/validation -> fail-closed.
    Malformed(String),
}

/// Where the resolved runtime configuration came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSource {
    Defaults,
    StreamJson,
    MalformedStreamJson,
}

/// Concrete resolved streaming connection & cache parameters when streaming is enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedStreamSettings {
    pub origin_url: String,
    pub cache_dir: PathBuf,
    pub max_ram_mb: usize,
    /// L2 disk cap in MiB. `None` preserves the current keep-every-download behaviour
    /// (unbounded append-only ring); `Some(n)` bounds the ring at n MiB with FIFO
    /// eviction of the oldest entries (`Some(0)` = RAM-only, no disk persistence).
    pub max_disk_mb: Option<usize>,
}

/// Fully resolved mode + streaming parameters for this activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRuntimeConfig {
    pub mode: PayloadMode,
    pub perf_hooks_enabled: bool,
    pub streaming_enabled: bool,
    pub stream: Option<ResolvedStreamSettings>,
    pub config_source: ConfigSource,
    pub config_error: Option<String>,
}

impl ResolvedRuntimeConfig {
    pub fn summary_line(&self) -> String {
        let src = match self.config_source {
            ConfigSource::Defaults => "defaults",
            ConfigSource::StreamJson => "ark-stream.json",
            ConfigSource::MalformedStreamJson => "malformed-ark-stream.json(fail-closed)",
        };
        match &self.stream {
            Some(s) => format!(
                "mode: {} (src={src}, perf_hooks={}, stream=on, origin={}, l1={} MiB, storage={}, cache={})",
                self.mode.as_str(),
                self.perf_hooks_enabled,
                s.origin_url,
                s.max_ram_mb,
                match s.max_disk_mb {
                    None => "keep all".to_string(),
                    Some(0) => "no L2 disk cache".to_string(),
                    Some(mb) => format!("l2<={mb} MiB"),
                },
                s.cache_dir.display(),
            ),
            None => format!(
                "mode: {} (src={src}, perf_hooks={}, stream=off)",
                self.mode.as_str(),
                self.perf_hooks_enabled,
            ),
        }
    }
}

/// Pure, unit-testable hook activation plan derived from `ResolvedRuntimeConfig` and process flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationPlan {
    pub mode: PayloadMode,
    pub install_rhi_device_hook: bool,
    pub install_boot_perf_hooks: bool,
    pub install_perf_hooks: bool,
    pub install_loadfix_perf_hooks: bool,
    pub install_file_index_prewarm: bool,
    pub install_stream_vfs: bool,
    pub install_diag: bool,
    pub install_bench_tick: bool,
    pub install_bench_steam_join_hooks: bool,
    pub require_nonzero_hooks_on_self_check: bool,
}

impl ActivationPlan {
    pub fn compute(
        cfg: &ResolvedRuntimeConfig,
        in_shootergame: bool,
        has_exe: bool,
        bench_requested: bool,
        opt_loadfix: bool,
        opt_stream_file: bool,
    ) -> Self {
        let perf = cfg.perf_hooks_enabled;
        let stream = cfg.streaming_enabled && cfg.stream.is_some();

        let install_rhi_device_hook = perf && in_shootergame;
        let install_boot_perf_hooks = perf;
        let install_perf_hooks = perf && in_shootergame;
        // loadfix's CPU fixes (CreateExport AddUnique -> Emplace, FinishObjects, EndsWith, stristr)
        // never read files and are what keeps big mods from loading quadratically: Tiny without them
        // sat minutes in LoadGameMods -> CreateExport -> TArray::AddUniqueImpl (live 2026-12-13).
        // Only the file-index prewarm reads real files, and the stream VFS replaces it.
        let install_loadfix_perf_hooks = perf && has_exe && opt_loadfix;
        let install_file_index_prewarm = install_loadfix_perf_hooks && !stream;
        let install_stream_vfs = stream && has_exe && opt_loadfix && opt_stream_file;
        let install_diag = perf || stream || bench_requested;
        let install_bench_tick = bench_requested || (in_shootergame && (perf || stream));
        let install_bench_steam_join_hooks = perf && in_shootergame;
        let require_nonzero_hooks_on_self_check =
            in_shootergame && (perf || stream || bench_requested);

        Self {
            mode: cfg.mode,
            install_rhi_device_hook,
            install_boot_perf_hooks,
            install_perf_hooks,
            install_loadfix_perf_hooks,
            install_file_index_prewarm,
            install_stream_vfs,
            install_diag,
            install_bench_tick,
            install_bench_steam_join_hooks,
            require_nonzero_hooks_on_self_check,
        }
    }
}

/// Records the active mode flags for the current payload generation.
pub fn set_active(cfg: &ResolvedRuntimeConfig) {
    PERF_HOOKS_ACTIVE.store(cfg.perf_hooks_enabled, Ordering::Release);
    STREAM_HOOKS_ACTIVE.store(cfg.streaming_enabled, Ordering::Release);
}

/// True when Product 1 (`client-perf`) hooks/ticks are enabled for the active payload generation.
#[inline]
pub fn perf_hooks_active() -> bool {
    PERF_HOOKS_ACTIVE.load(Ordering::Acquire)
}

/// True when Product 2 (`live-stream`) was enabled in the resolved runtime config.
#[inline]
#[allow(dead_code)]
pub fn streaming_configured() -> bool {
    STREAM_HOOKS_ACTIVE.load(Ordering::Acquire)
}

/// Resolves the `ark-stream.json` path (`ARK_STREAM_CONFIG` override, else `<exe_dir>/ark-stream.json`).
pub fn config_path_with<F: Fn(&str) -> Option<String>>(exe_dir: &Path, env: F) -> PathBuf {
    if let Some(raw) = env("ARK_STREAM_CONFIG") {
        let t = raw.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    exe_dir.join(STREAM_CONFIG_FILENAME)
}

fn parse_bool_str(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

fn is_off_token(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "off" | "0" | "false" | "none"
    )
}

/// Strictly parses and validates `ark-stream.json` text. Any syntax error, type mismatch,
/// unsupported `schema_version`, non-ASE `game`, conflicting enable flags, empty object, or
/// invalid URL/path returns `Err(...)` so callers fail closed.
pub fn parse_stream_config_json(raw: &str) -> Result<StreamFileConfig, String> {
    let parsed: RawStreamConfig = serde_json::from_str(raw)
        .map_err(|e| format!("invalid ark-stream.json syntax/types: {e}"))?;

    if let Some(ver) = parsed.schema_version {
        if ver != STREAM_CONFIG_SCHEMA_VERSION {
            return Err(format!(
                "unsupported ark-stream.json schema_version {ver} (expected {STREAM_CONFIG_SCHEMA_VERSION})"
            ));
        }
    }

    if let Some(ref game) = parsed.game {
        if !game.trim().eq_ignore_ascii_case("ase") {
            return Err(format!(
                "ark-stream.json targets game {:?}, expected \"ase\"",
                game
            ));
        }
    }

    if parsed.stream_enabled.is_none()
        && parsed.streaming_enabled.is_none()
        && parsed.perf_hooks_enabled.is_none()
        && parsed.origin_url.is_none()
    {
        return Err(
            "ark-stream.json has no recognized stream/perf fields (expected stream_enabled/streaming_enabled, perf_hooks_enabled, or origin_url)".into(),
        );
    }

    // Old launchers emitted two aliases. Reject conflicting documents but
    // the presence of a valid origin determines whether this is Tiny.
    if let (Some(a), Some(b)) = (parsed.stream_enabled, parsed.streaming_enabled) {
        if a != b {
            return Err("conflicting stream_enabled and streaming_enabled in ark-stream.json".into());
        }
    }
    let streaming_enabled = parsed.origin_url.is_some();

    let origin_url = match parsed.origin_url {
        Some(u) => {
            let trimmed = u.trim();
            if trimmed.is_empty() {
                return Err("ark-stream.json origin_url must not be empty".into());
            }
            if trimmed.chars().any(char::is_whitespace) {
                return Err(format!(
                    "ark-stream.json origin_url contains whitespace: {trimmed:?}"
                ));
            }
            // Steam-CDN origin (Stage 23.3): only the exact `steam://depot/<depot>/<gid>` form.
            if trimmed.starts_with("steam://") {
                let o = ark_contracts::stream_origin::SteamDepotOrigin::parse(trimmed).ok_or_else(|| {
                    format!("ark-stream.json origin_url {trimmed:?} is not steam://depot/<depot>/<gid>")
                })?;
                Some(o.url())
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    };

    let cache_dir = match parsed.cache_dir {
        Some(d) => {
            let trimmed = d.trim();
            if trimmed.is_empty() {
                return Err("ark-stream.json cache_dir must not be empty".into());
            }
            Some(PathBuf::from(trimmed))
        }
        None => None,
    };

    Ok(StreamFileConfig {
        schema_version: parsed.schema_version,
        product: parsed.product,
        game: parsed.game,
        managed_by: parsed.managed_by,
        version: parsed.version,
        virtual_container: parsed.virtual_container,
        streaming_enabled,
        perf_hooks_enabled: parsed.perf_hooks_enabled.unwrap_or(true),
        origin_url,
        ram_mb: parsed.ram_mb,
        disk_mb: parsed.disk_mb.or(parsed.cache_mb),
        cache_dir,
    })
}

/// Reads and validates `ark-stream.json` from `path`.
/// Returns `ConfigLoadOutcome::Absent` immediately on `ErrorKind::NotFound` (zero JSON work).
pub fn load_stream_config_file(path: &Path) -> ConfigLoadOutcome {
    match std::fs::read_to_string(path) {
        Ok(raw) => match parse_stream_config_json(&raw) {
            Ok(cfg) => ConfigLoadOutcome::Loaded(cfg),
            Err(e) => ConfigLoadOutcome::Malformed(e),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => ConfigLoadOutcome::Absent,
        Err(e) => ConfigLoadOutcome::Malformed(format!("failed reading {}: {e}", path.display())),
    }
}

fn parse_usize_opt(opt: Option<&str>) -> Option<usize> {
    opt.and_then(|s| s.trim().parse::<usize>().ok())
}

/// Resolves the final mode and streaming parameters with strict precedence:
///   CLI switches > Environment variables > `ark-stream.json` > Defaults.
///
/// Malformed `ark-stream.json` ALWAYS fails closed to `PayloadMode::Stock` (`perf=false, stream=false`).
pub fn resolve_runtime_config<F: Fn(&str) -> Option<String>>(
    outcome: &ConfigLoadOutcome,
    cmd_line: &str,
    exe_dir: &Path,
    env: F,
) -> ResolvedRuntimeConfig {
    let file_cfg = match outcome {
        ConfigLoadOutcome::Malformed(err) => {
            return ResolvedRuntimeConfig {
                mode: PayloadMode::Stock,
                perf_hooks_enabled: false,
                streaming_enabled: false,
                stream: None,
                config_source: ConfigSource::MalformedStreamJson,
                config_error: Some(err.clone()),
            };
        }
        ConfigLoadOutcome::Loaded(cfg) => Some(cfg),
        ConfigLoadOutcome::Absent => None,
    };

    let config_source = if file_cfg.is_some() {
        ConfigSource::StreamJson
    } else {
        ConfigSource::Defaults
    };

    // 1. Performance / bug-fix hooks gate: CLI > Env > ark-stream.json > default (true).
    let perf_hooks_enabled = if has_switch_in(cmd_line, "-noarkperf") {
        false
    } else if has_switch_in(cmd_line, "-arkperf") {
        true
    } else if let Some(b) = env("ARK_PERF_HOOKS").as_deref().and_then(parse_bool_str) {
        b
    } else {
        file_cfg.map_or(true, |f| f.perf_hooks_enabled)
    };

    // 2. Streaming origin URL & enablement: CLI > Env > ark-stream.json > off.
    let origin_url = resolve_effective_stream_url(file_cfg, cmd_line, &env);

    // 3. Cache directory & L1/L2 memory budgets (only resolved when streaming is enabled).
    let stream = origin_url.map(|url| {
        let cache_dir = switch_value_in(cmd_line, "-arkstreamcache=")
            .or_else(|| env("ARK_STREAM_CACHE_DIR"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| file_cfg.and_then(|f| f.cache_dir.clone()))
            .unwrap_or_else(|| exe_dir.join(DEFAULT_STREAM_CACHE_DIR_NAME));

        let cli_ram = switch_value_in(cmd_line, "-arkstreamrammb=");
        let env_ram = env("ARK_STREAM_RAM_MB");
        let max_ram_mb = parse_usize_opt(cli_ram.as_deref())
            .or_else(|| parse_usize_opt(env_ram.as_deref()))
            .or_else(|| file_cfg.and_then(|f| f.ram_mb))
            .unwrap_or(DEFAULT_STREAM_RAM_MB);

        // L2 disk cap: CLI > env > ark-stream.json (`disk_mb`/`cache_mb`) > keep all.
        let cli_disk = switch_value_in(cmd_line, "-arkstreamcachemb=");
        let env_disk = env("ARK_STREAM_L2_MB");
        let max_disk_mb = parse_usize_opt(cli_disk.as_deref())
            .or_else(|| parse_usize_opt(env_disk.as_deref()))
            .or_else(|| file_cfg.and_then(|f| f.disk_mb));

        ResolvedStreamSettings {
            origin_url: url,
            cache_dir,
            max_ram_mb,
            max_disk_mb,
        }
    });

    let streaming_enabled = stream.is_some();
    let mode = PayloadMode::from_flags(perf_hooks_enabled, streaming_enabled);

    ResolvedRuntimeConfig {
        mode,
        perf_hooks_enabled,
        streaming_enabled,
        stream,
        config_source,
        config_error: None,
    }
}

fn resolve_effective_stream_url<F: Fn(&str) -> Option<String>>(
    file_cfg: Option<&StreamFileConfig>,
    cmd_line: &str,
    env: &F,
) -> Option<String> {
    // A Tiny install requires its origin. Legacy off switches cannot
    // disable it, and a normal Steam install without an origin stays local.
    for value in [switch_value_in(cmd_line, "-arkstream="), env("ARK_STREAM_URL")].into_iter().flatten() {
        if !value.trim().is_empty() && !is_off_token(&value) {
            return Some(value.trim().to_owned());
        }
    }
    let f = file_cfg?;
    let url = f.origin_url.as_deref()?;
    (!is_off_token(url)).then(|| url.to_string())
}

/// Live entry point called once per payload activation from `lib.rs`.
pub fn resolve_live(exe_dir: &Path, cmd_line: &str) -> ResolvedRuntimeConfig {
    let path = config_path_with(exe_dir, |k| std::env::var(k).ok());
    let outcome = load_stream_config_file(&path);
    resolve_runtime_config(&outcome, cmd_line, exe_dir, |k| std::env::var(k).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(kk, _)| *kk == k)
                .map(|(_, v)| (*v).to_string())
        }
    }

    /// Exact JSON format emitted by `ark-patcher`.
    fn patcher_ase_stream_json(origin_url: &str, perf_installed: bool) -> String {
        format!(
            r#"{{
  "schema_version": 1,
  "product": "live-stream",
  "game": "ase",
  "managed_by": "ark-patcher",
  "version": "0.1.0",
  "perf_hooks_enabled": {perf_installed},
  "origin_url": "{origin_url}",
  "ram_mb": 512,
  "virtual_container": "vfs-stream"
}}"#
        )
    }

    #[test]
    fn mode_1_perf_only_when_stream_json_absent_has_zero_streaming_overhead() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");
        let cfg = resolve_runtime_config(
            &ConfigLoadOutcome::Absent,
            "ShooterGame.exe -NoBattlEye",
            exe_dir,
            no_env,
        );
        assert_eq!(cfg.mode, PayloadMode::PerfOnly);
        assert!(cfg.perf_hooks_enabled);
        assert!(!cfg.streaming_enabled);
        assert!(cfg.stream.is_none());
        assert_eq!(cfg.config_source, ConfigSource::Defaults);
        assert!(cfg.config_error.is_none());

        let plan = ActivationPlan::compute(&cfg, true, true, false, true, true);
        assert_eq!(plan.mode, PayloadMode::PerfOnly);
        assert!(plan.install_perf_hooks);
        assert!(plan.install_boot_perf_hooks);
        assert!(plan.install_loadfix_perf_hooks);
        assert!(plan.install_file_index_prewarm);
        assert!(plan.install_bench_tick);
        assert!(plan.install_bench_steam_join_hooks);
        assert!(!plan.install_stream_vfs, "PerfOnly must incur zero streaming setup");
        assert!(plan.require_nonzero_hooks_on_self_check);
    }

    #[test]
    fn mode_2_stream_only_from_patcher_json_gates_all_perf_hooks_off() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");
        let raw = patcher_ase_stream_json("http://127.0.0.1:8088", false);
        let parsed = parse_stream_config_json(&raw).expect("patcher JSON must parse 1:1");
        assert_eq!(parsed.schema_version, Some(1));
        assert_eq!(parsed.game.as_deref(), Some("ase"));
        assert!(parsed.streaming_enabled);
        assert!(!parsed.perf_hooks_enabled);
        assert_eq!(parsed.origin_url.as_deref(), Some("http://127.0.0.1:8088"));
        assert_eq!(parsed.ram_mb, Some(512));

        // Works on normal Steam Play click with ZERO CLI flags or env vars, AND with `-NoBattlEye -arkstream`!
        for cmd in [
            "ShooterGame.exe",
            "ShooterGame.exe -NoBattlEye",
            "ShooterGame.exe -NoBattlEye -arkstream",
            "ShooterGame.exe -NoBattlEye -arkstream=http://127.0.0.1:8088",
        ] {
            let cfg = resolve_runtime_config(
                &ConfigLoadOutcome::Loaded(parsed.clone()),
                cmd,
                exe_dir,
                no_env,
            );
            assert_eq!(cfg.mode, PayloadMode::StreamOnly, "cmd={cmd}");
            assert!(!cfg.perf_hooks_enabled, "perf hooks must stay OFF in StreamOnly");
            assert!(cfg.streaming_enabled);
            let s = cfg.stream.as_ref().expect("stream settings present");
            assert_eq!(s.origin_url, "http://127.0.0.1:8088");
            assert_eq!(s.max_ram_mb, 512);
            assert_eq!(s.cache_dir, exe_dir.join("ark-stream-cache"));

            let plan = ActivationPlan::compute(&cfg, true, true, false, true, true);
            assert_eq!(plan.mode, PayloadMode::StreamOnly);
            assert!(!plan.install_rhi_device_hook);
            assert!(!plan.install_boot_perf_hooks);
            assert!(!plan.install_perf_hooks);
            assert!(!plan.install_loadfix_perf_hooks);
            assert!(!plan.install_file_index_prewarm);
            assert!(!plan.install_bench_steam_join_hooks);
            assert!(plan.install_stream_vfs, "StreamOnly must mount streaming VFS");
            assert!(plan.install_bench_tick, "StreamOnly keeps UGameEngine::Tick for spatial prefetch");
            assert!(plan.require_nonzero_hooks_on_self_check);
        }
    }

    #[test]
    fn mode_3_both_installed_activates_stream_and_perf_on_normal_steam_play_click() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");
        let raw = patcher_ase_stream_json("https://cdn.ark.example.com", true);
        let parsed = parse_stream_config_json(&raw).unwrap();
        let cfg = resolve_runtime_config(
            &ConfigLoadOutcome::Loaded(parsed),
            "ShooterGame.exe -NoBattlEye",
            exe_dir,
            no_env,
        );
        assert_eq!(cfg.mode, PayloadMode::Both);
        assert!(cfg.perf_hooks_enabled);
        assert!(cfg.streaming_enabled);
        let s = cfg.stream.as_ref().unwrap();
        assert_eq!(s.origin_url, "https://cdn.ark.example.com");
        assert_eq!(s.max_ram_mb, 512);

        let plan = ActivationPlan::compute(&cfg, true, true, false, true, true);
        assert_eq!(plan.mode, PayloadMode::Both);
        assert!(plan.install_perf_hooks);
        assert!(plan.install_loadfix_perf_hooks);
        assert!(!plan.install_file_index_prewarm);
        assert!(plan.install_stream_vfs);
        assert!(plan.install_bench_tick);
        assert!(plan.install_bench_steam_join_hooks);
        assert!(plan.require_nonzero_hooks_on_self_check);

        // Legacy CLI/env streaming without ark-stream.json also resolves to Both.
        let cli_both = resolve_runtime_config(
            &ConfigLoadOutcome::Absent,
            "ShooterGame.exe -arkstream=127.0.0.1:17780",
            exe_dir,
            no_env,
        );
        assert_eq!(cli_both.mode, PayloadMode::Both);
        assert_eq!(cli_both.stream.as_ref().unwrap().origin_url, "127.0.0.1:17780");
        assert_eq!(cli_both.stream.as_ref().unwrap().max_ram_mb, DEFAULT_STREAM_RAM_MB);
    }

    #[test]
    fn mode_4_stock_when_both_disabled_explicitly_or_via_flags_passes_self_check() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");

        // Explicit both-off in ark-stream.json (also tests `streaming_enabled` alias).
        let raw = r#"{"schema_version": 1, "game": "ase", "streaming_enabled": false, "perf_hooks_enabled": false}"#;
        let parsed = parse_stream_config_json(raw).unwrap();
        let cfg = resolve_runtime_config(
            &ConfigLoadOutcome::Loaded(parsed),
            "ShooterGame.exe",
            exe_dir,
            no_env,
        );
        assert_eq!(cfg.mode, PayloadMode::Stock);
        assert!(!cfg.perf_hooks_enabled);
        assert!(!cfg.streaming_enabled);
        assert!(cfg.stream.is_none());

        let plan = ActivationPlan::compute(&cfg, true, true, false, true, true);
        assert_eq!(plan.mode, PayloadMode::Stock);
        assert!(!plan.install_perf_hooks);
        assert!(!plan.install_loadfix_perf_hooks);
        assert!(!plan.install_stream_vfs);
        assert!(!plan.install_diag);
        assert!(!plan.install_bench_tick);
        assert!(
            !plan.require_nonzero_hooks_on_self_check,
            "Stock mode expects 0 hooks and must not fail self-check/trigger rollback"
        );

        // Absent ark-stream.json + `-noarkperf` -> Stock.
        let cli_stock = resolve_runtime_config(
            &ConfigLoadOutcome::Absent,
            "ShooterGame.exe -noarkperf",
            exe_dir,
            no_env,
        );
        assert_eq!(cli_stock.mode, PayloadMode::Stock);
    }

    #[test]
    fn malformed_json_is_100_percent_fail_closed_to_stock_mode() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");
        let bad_payloads = [
            "",
            "{not json",
            "{\"stream_enabled\": true",
            "[]",
            "null",
            "42",
            "{}",
            r#"{"unrelated": true}"#,
            r#"{"stream_enabled": "yes", "origin_url": "http://127.0.0.1:8088"}"#,
            r#"{"stream_enabled": true, "perf_hooks_enabled": 1}"#,
            r#"{"schema_version": 2, "stream_enabled": true, "origin_url": "http://127.0.0.1:8088"}"#,
            r#"{"schema_version": 0, "stream_enabled": true, "origin_url": "http://127.0.0.1:8088"}"#,
            r#"{"schema_version": 1, "game": "asa", "stream_enabled": true, "origin_url": "http://127.0.0.1:8088"}"#,
            r#"{"stream_enabled": true, "streaming_enabled": false, "origin_url": "http://127.0.0.1:8088"}"#,
            r#"{"stream_enabled": true, "origin_url": "   "}"#,
            r#"{"stream_enabled": true, "origin_url": "http://bad host/x"}"#,
            r#"{"stream_enabled": true, "origin_url": "http://127.0.0.1:8088", "cache_dir": "  "}"#,
        ];

        for raw in bad_payloads {
            let err = parse_stream_config_json(raw)
                .expect_err(&format!("must fail closed on malformed payload: {raw:?}"));
            // Even if CLI & env try to enable features, malformed ark-stream.json fails closed!
            let cfg = resolve_runtime_config(
                &ConfigLoadOutcome::Malformed(err),
                "ShooterGame.exe -arkperf -arkstream=http://override:8088",
                exe_dir,
                env_from(&[("ARK_PERF_HOOKS", "1"), ("ARK_STREAM_URL", "http://env:8088")]),
            );
            assert_eq!(cfg.mode, PayloadMode::Stock, "payload={raw:?}");
            assert!(!cfg.perf_hooks_enabled, "payload={raw:?}");
            assert!(!cfg.streaming_enabled, "payload={raw:?}");
            assert!(cfg.stream.is_none(), "payload={raw:?}");
            assert_eq!(cfg.config_source, ConfigSource::MalformedStreamJson);
            assert!(cfg.config_error.is_some());
        }
    }

    #[test]
    fn cli_and_env_override_precedence_over_stream_json_and_defaults() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");
        let raw = r#"{
            "schema_version": 1,
            "game": "ase",
            "stream_enabled": true,
            "perf_hooks_enabled": false,
            "origin_url": "http://file-origin:8088",
            "cache_dir": "C:\\FileCache",
            "cache_mb": 2048,
            "ram_mb": 512
        }"#;
        let file = ConfigLoadOutcome::Loaded(parse_stream_config_json(raw).unwrap());

        // 1. File values win over defaults when CLI & env are unset.
        let from_file = resolve_runtime_config(&file, "ShooterGame.exe", exe_dir, no_env);
        assert_eq!(from_file.mode, PayloadMode::StreamOnly);
        let sf = from_file.stream.as_ref().unwrap();
        assert_eq!(sf.origin_url, "http://file-origin:8088");
        assert_eq!(sf.cache_dir, PathBuf::from(r"C:\FileCache"));
        assert_eq!(sf.max_ram_mb, 512);
        assert_eq!(sf.max_disk_mb, Some(2048), "legacy cache_mb in ark-stream.json is the disk cap");

        // 2. Env vars override ark-stream.json.
        let env = env_from(&[
            ("ARK_PERF_HOOKS", "true"),
            ("ARK_STREAM_URL", "https://env-origin.r2.dev"),
            ("ARK_STREAM_CACHE_DIR", r"D:\EnvCache"),
            ("ARK_STREAM_L2_MB", "4096"),
            ("ARK_STREAM_RAM_MB", "1024"),
        ]);
        let from_env = resolve_runtime_config(&file, "ShooterGame.exe", exe_dir, env);
        assert_eq!(from_env.mode, PayloadMode::Both);
        assert!(from_env.perf_hooks_enabled);
        let se = from_env.stream.as_ref().unwrap();
        assert_eq!(se.origin_url, "https://env-origin.r2.dev");
        assert_eq!(se.cache_dir, PathBuf::from(r"D:\EnvCache"));
        assert_eq!(se.max_ram_mb, 1024);
        assert_eq!(se.max_disk_mb, Some(4096), "ARK_STREAM_L2_MB beats ark-stream.json");

        // 3. Legacy off flags cannot disable a Tiny install.
        let env_off = resolve_runtime_config(
            &file,
            "ShooterGame.exe",
            exe_dir,
            env_from(&[("ARK_STREAM_URL", "off"), ("ARK_PERF_HOOKS", "1")]),
        );
        assert_eq!(env_off.mode, PayloadMode::Both);
        assert!(env_off.stream.is_some());

        let env_flag_off = resolve_runtime_config(
            &file,
            "ShooterGame.exe",
            exe_dir,
            env_from(&[("ARK_STREAM_ENABLED", "0")]),
        );
        assert_eq!(env_flag_off.mode, PayloadMode::StreamOnly);

        // 4. CLI switches beat BOTH Env and ark-stream.json.
        let from_cli = resolve_runtime_config(
            &file,
            r#"ShooterGame.exe -noarkperf -arkstream=http://cli-origin:9000 -arkstreamcache="E:\CliCache" -arkstreamcachemb=8192 -arkstreamrammb=768"#,
            exe_dir,
            env_from(&[
                ("ARK_PERF_HOOKS", "1"),
                ("ARK_STREAM_URL", "https://env-origin.r2.dev"),
                ("ARK_STREAM_CACHE_DIR", r"D:\EnvCache"),
                ("ARK_STREAM_L2_MB", "4096"),
                ("ARK_STREAM_RAM_MB", "1024"),
            ]),
        );
        assert_eq!(from_cli.mode, PayloadMode::StreamOnly);
        assert!(!from_cli.perf_hooks_enabled);
        let sc = from_cli.stream.as_ref().unwrap();
        assert_eq!(sc.origin_url, "http://cli-origin:9000");
        assert_eq!(sc.cache_dir, PathBuf::from(r"E:\CliCache"));
        assert_eq!(sc.max_ram_mb, 768);
        assert_eq!(sc.max_disk_mb, Some(8192), "-arkstreamcachemb beats env and ark-stream.json");

        // 5. Tiny ignores the old disable switch; `-arkperf` beats `ARK_PERF_HOOKS=0`.
        let cli_flip = resolve_runtime_config(
            &file,
            "ShooterGame.exe -arkperf -noarkstream",
            exe_dir,
            env_from(&[("ARK_PERF_HOOKS", "0"), ("ARK_STREAM_URL", "http://env:8088")]),
        );
        assert_eq!(cli_flip.mode, PayloadMode::Both);
        assert!(cli_flip.perf_hooks_enabled);
        assert!(cli_flip.stream.is_some());

        // 6. Tiny uses its file origin even if `stream_enabled: false` in JSON.
        let file_disabled = ConfigLoadOutcome::Loaded(
            parse_stream_config_json(
                r#"{"stream_enabled": false, "perf_hooks_enabled": false, "origin_url": "http://file:8088"}"#,
            )
            .unwrap(),
        );
        let bare_cli = resolve_runtime_config(
            &file_disabled,
            "ShooterGame.exe",
            exe_dir,
            no_env,
        );
        assert_eq!(bare_cli.mode, PayloadMode::StreamOnly);
        assert_eq!(bare_cli.stream.as_ref().unwrap().origin_url, "http://file:8088");
    }

    #[test]
    fn disk_cap_defaults_to_keep_all_and_honors_disk_mb_then_legacy_cache_mb() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");

        // No cap anywhere -> keep every download (current production behaviour).
        let raw = patcher_ase_stream_json("http://127.0.0.1:8088", false);
        let cfg = resolve_runtime_config(
            &ConfigLoadOutcome::Loaded(parse_stream_config_json(&raw).unwrap()),
            "ShooterGame.exe",
            exe_dir,
            no_env,
        );
        let s = cfg.stream.as_ref().unwrap();
        assert_eq!(s.max_disk_mb, None);
        assert!(cfg.summary_line().contains("storage=keep all"), "summary: {}", cfg.summary_line());

        // `disk_mb` wins over legacy `cache_mb` when both are present.
        let raw = r#"{"schema_version": 1, "game": "ase", "origin_url": "http://127.0.0.1:8088", "disk_mb": 8192, "cache_mb": 2048}"#;
        let parsed = parse_stream_config_json(raw).unwrap();
        assert_eq!(parsed.disk_mb, Some(8192));
        let cfg = resolve_runtime_config(&ConfigLoadOutcome::Loaded(parsed), "ShooterGame.exe", exe_dir, no_env);
        assert_eq!(cfg.stream.as_ref().unwrap().max_disk_mb, Some(8192));
        assert!(cfg.summary_line().contains("storage=l2<=8192 MiB"), "summary: {}", cfg.summary_line());

        // `Some(0)` is an explicit RAM-only choice, distinct from unset.
        let raw = r#"{"schema_version": 1, "game": "ase", "origin_url": "http://127.0.0.1:8088", "disk_mb": 0}"#;
        let cfg = resolve_runtime_config(
            &ConfigLoadOutcome::Loaded(parse_stream_config_json(raw).unwrap()),
            "ShooterGame.exe",
            exe_dir,
            no_env,
        );
        assert_eq!(cfg.stream.as_ref().unwrap().max_disk_mb, Some(0));
        assert!(cfg.summary_line().contains("storage=no L2 disk cache"), "summary: {}", cfg.summary_line());
    }

    #[test]
    fn disk_loader_handles_absent_valid_and_corrupt_files_and_config_env_path() {
        let base = std::env::temp_dir().join(format!("ark-stream-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let cfg_path = config_path_with(&base, no_env);
        assert_eq!(cfg_path, base.join(STREAM_CONFIG_FILENAME));
        assert_eq!(
            config_path_with(&base, env_from(&[("ARK_STREAM_CONFIG", r" C:\custom\stream.json ")])),
            PathBuf::from(r"C:\custom\stream.json")
        );

        // 1. Absent file -> ConfigLoadOutcome::Absent (zero JSON parsing).
        assert_eq!(load_stream_config_file(&cfg_path), ConfigLoadOutcome::Absent);

        // 2. Valid ark-patcher JSON on disk -> Loaded -> StreamOnly.
        std::fs::write(&cfg_path, patcher_ase_stream_json("http://127.0.0.1:8088", false)).unwrap();
        let loaded = load_stream_config_file(&cfg_path);
        assert!(matches!(loaded, ConfigLoadOutcome::Loaded(_)));
        let resolved = resolve_runtime_config(&loaded, "ShooterGame.exe", &base, no_env);
        assert_eq!(resolved.mode, PayloadMode::StreamOnly);
        assert_eq!(resolved.stream.as_ref().unwrap().cache_dir, base.join("ark-stream-cache"));

        // 3. Corrupt JSON on disk -> Malformed -> Stock (fail-closed).
        std::fs::write(&cfg_path, "{ truncated").unwrap();
        let bad = load_stream_config_file(&cfg_path);
        assert!(matches!(bad, ConfigLoadOutcome::Malformed(_)));
        let resolved_bad = resolve_runtime_config(&bad, "ShooterGame.exe", &base, no_env);
        assert_eq!(resolved_bad.mode, PayloadMode::Stock);

        // 4. Unreadable path (directory where file expected) -> Malformed -> Stock (fail-closed).
        let dir_path = base.join("dir-not-file");
        std::fs::create_dir_all(&dir_path).unwrap();
        assert!(matches!(load_stream_config_file(&dir_path), ConfigLoadOutcome::Malformed(_)));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_origin_url_stays_safe_until_supplied_and_summary_formats_cleanly() {
        let exe_dir = Path::new(r"C:\Steam\ARK\ShooterGame\Binaries\Win64");
        let parsed = parse_stream_config_json(
            r#"{"schema_version": 1, "game": "ase", "stream_enabled": true, "perf_hooks_enabled": false}"#,
        )
        .unwrap();
        let outcome = ConfigLoadOutcome::Loaded(parsed);

        // No origin_url in JSON, env, or CLI -> streaming stays off (safe, never connects to empty URL).
        let no_url = resolve_runtime_config(&outcome, "ShooterGame.exe", exe_dir, no_env);
        assert_eq!(no_url.mode, PayloadMode::Stock);
        assert!(!no_url.streaming_enabled);
        assert!(no_url.summary_line().contains("mode: stock"));

        // Supplying ARK_STREAM_URL turns streaming on while preserving perf_hooks_enabled=false.
        let with_env = resolve_runtime_config(
            &outcome,
            "ShooterGame.exe",
            exe_dir,
            env_from(&[("ARK_STREAM_URL", "http://127.0.0.1:8088")]),
        );
        assert_eq!(with_env.mode, PayloadMode::StreamOnly);
        assert!(with_env.summary_line().contains("mode: stream_only"));
        assert!(with_env.summary_line().contains("origin=http://127.0.0.1:8088"));

        // Malformed summary explicitly notes fail-closed state.
        let malformed = resolve_runtime_config(
            &ConfigLoadOutcome::Malformed("bad json".into()),
            "ShooterGame.exe",
            exe_dir,
            no_env,
        );
        assert!(malformed.summary_line().contains("fail-closed"));
    }

    #[test]
    fn steam_depot_origin_is_accepted_strictly() {
        let ok = parse_stream_config_json(
            r#"{"schema_version": 1, "game": "ase", "origin_url": "steam://depot/346111/6154025194991279746/"}"#,
        )
        .unwrap();
        assert_eq!(ok.origin_url.as_deref(), Some("steam://depot/346111/6154025194991279746"));
        assert!(ok.streaming_enabled);
        let exe_dir = Path::new(r"C:\Tiny\ShooterGame\Binaries\Win64");
        let cfg = resolve_runtime_config(&ConfigLoadOutcome::Loaded(ok), "ShooterGame.exe", exe_dir, no_env);
        assert_eq!(cfg.stream.unwrap().origin_url, "steam://depot/346111/6154025194991279746");
        for bad in ["steam://depot/346111", "steam://depot/346111/abc", "steam://app/346110/1"] {
            let raw = format!(r#"{{"origin_url": "{bad}"}}"#);
            assert!(parse_stream_config_json(&raw).is_err(), "{bad}");
        }
    }
}

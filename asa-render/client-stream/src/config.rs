// config.rs — Zero-CLI sibling `ark-stream.json` auto-loader, validation, and `CLI > env > ark-stream.json > defaults` precedence resolver.

use crate::origin::OriginEndpoint;
use crate::utoc::{load_paks_dir, IoStoreContainer};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

pub const STREAM_CONFIG_FILENAME: &str = "ark-stream.json";
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:18791";
pub const DEFAULT_CACHE_MB: u64 = 3072;
pub const DEFAULT_RAM_MB: u64 = 512;
pub const DEFAULT_CACHE_DIR_NAME: &str = "ark-stream-cache";

/// Canonical `ark-stream.json` schema written by `ark-patcher` next to `ArkAscended.exe`
/// (with optional daemon overrides such as `listen_addr`, `cache_dir`, `paks_dir`, `utoc_path`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArkStreamConfigFile {
    #[serde(default)]
    pub schema_version: Option<u32>,
    #[serde(default)]
    pub product: Option<String>,
    #[serde(default)]
    pub game: Option<String>,
    #[serde(default)]
    pub managed_by: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub stream_enabled: Option<bool>,
    #[serde(default)]
    pub perf_hooks_enabled: Option<bool>,
    #[serde(default)]
    pub origin_url: Option<String>,
    #[serde(default)]
    pub cache_dir: Option<String>,
    #[serde(default)]
    pub cache_mb: Option<u64>,
    #[serde(default)]
    pub ram_mb: Option<u64>,
    #[serde(default)]
    pub listen_addr: Option<String>,
    #[serde(default)]
    pub virtual_container: Option<String>,
    /// Multi-container list (e.g. `["pakchunk0-Windows.ucas", "pakchunk0optional-Windows.ucas", "pakchunk98-Windows.ucas", "pakchunk99-Windows.ucas"]`).
    #[serde(default)]
    pub virtual_containers: Option<Vec<String>>,
    #[serde(default)]
    pub paks_dir: Option<String>,
    #[serde(default)]
    pub utoc_path: Option<String>,
    #[serde(default)]
    pub utoc_paths: Option<Vec<String>>,
    #[serde(default)]
    pub sidecar_dir: Option<String>,
    #[serde(default)]
    pub force_origin: Option<bool>,
    #[serde(default)]
    pub readahead: Option<bool>,
}

/// CLI overrides parsed for daemon/proxy invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliOverrides {
    /// `Some(None)` means `--from-config` with default sibling `<exe_dir>/ark-stream.json`.
    /// `Some(Some(p))` means `--from-config <path>`.
    pub from_config: Option<Option<PathBuf>>,
    pub origin_url: Option<String>,
    pub listen_addr: Option<String>,
    pub cache_dir: Option<PathBuf>,
    pub cache_mb: Option<u64>,
    pub ram_mb: Option<u64>,
    pub utoc_path: Option<PathBuf>,
    pub utoc_paths: Vec<PathBuf>,
    pub paks_dir: Option<PathBuf>,
    pub sidecar_dir: Option<PathBuf>,
    pub virtual_containers: Vec<String>,
    pub force_origin: Option<bool>,
    pub readahead: Option<bool>,
    pub watch_pid: Option<u32>,
}

/// Fully validated, precedence-resolved daemon runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDaemonConfig {
    pub config_source: Option<PathBuf>,
    pub origin_url: String,
    pub listen_addr: SocketAddr,
    pub cache_dir: PathBuf,
    pub cache_mb: u64,
    pub ram_mb: u64,
    pub utoc_path: Option<PathBuf>,
    pub utoc_paths: Vec<PathBuf>,
    pub paks_dir: Option<PathBuf>,
    pub sidecar_dir: Option<PathBuf>,
    pub virtual_container: Option<String>,
    pub virtual_containers: Vec<String>,
    pub force_origin: bool,
    pub readahead: bool,
    pub watch_pid: Option<u32>,
}

/// Normalize a container identifier (`pakchunk0-Windows.ucas`, `PAKCHUNK0-WINDOWS.utoc`, `pakchunk0-Windows`)
/// to its canonical lowercase stem (`pakchunk0-windows`) for case-insensitive multi-container matching.
pub fn normalize_container_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix(".ucas") {
        stem.to_string()
    } else if let Some(stem) = lower.strip_suffix(".utoc") {
        stem.to_string()
    } else {
        lower
    }
}

fn parse_container_list_csv(raw: &str) -> Vec<String> {
    raw.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Normalize an HTTP origin URL (`http://127.0.0.1:8088/` -> `http://127.0.0.1:8088`) so
/// `/health` single-instance matching ignores trailing slashes, missing `http://`, and host casing.
pub fn normalize_origin_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let (scheme, rest) = if let Some(r) = lower.strip_prefix("http://") {
        let orig_rest = &trimmed[7..];
        let _ = r;
        ("http://", orig_rest)
    } else if lower.starts_with("https://") {
        ("https://", &trimmed[8..])
    } else {
        ("http://", trimmed)
    };
    if let Some((host, path)) = rest.split_once('/') {
        let clean_path = path.trim_end_matches('/');
        if clean_path.is_empty() {
            format!("{scheme}{}", host.to_ascii_lowercase())
        } else {
            format!("{scheme}{}/{clean_path}", host.to_ascii_lowercase())
        }
    } else {
        format!("{scheme}{}", rest.to_ascii_lowercase())
    }
}

/// Parse a `listen_addr` (`127.0.0.1:18791`, `http://127.0.0.1:18791`, `localhost:18791`, `[::1]:18791`).
pub fn parse_listen_addr(raw: &str) -> io::Result<SocketAddr> {
    let trimmed = raw.trim().trim_end_matches('/');
    let host_port = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    if host_port.is_empty() || host_port.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid listen_addr '{raw}': expected host:port (e.g. {DEFAULT_LISTEN_ADDR})"),
        ));
    }
    if let Ok(addr) = host_port.parse::<SocketAddr>() {
        return Ok(addr);
    }
    let mut resolved = host_port.to_socket_addrs().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid listen_addr '{raw}': {e}"),
        )
    })?;
    // Prefer IPv4 loopback when resolving e.g. `localhost:18791`.
    let addrs: Vec<SocketAddr> = resolved.by_ref().collect();
    if let Some(&v4) = addrs.iter().find(|a| a.is_ipv4()) {
        return Ok(v4);
    }
    addrs.into_iter().next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("listen_addr '{raw}' resolved to no socket addresses"),
        )
    })
}

fn parse_bool_env(name: &str, raw: &str) -> io::Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid boolean for {name}: '{other}' (expected true/false or 1/0)"),
        )),
    }
}

fn parse_u64_field(label: &str, raw: &str) -> io::Result<u64> {
    raw.trim().parse::<u64>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid integer for {label}: '{raw}'"),
        )
    })
}

fn parse_watch_pid(label: &str, raw: &str) -> io::Result<u32> {
    let pid = raw.trim().parse::<u32>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid PID for {label}: '{raw}' (expected positive integer)"),
        )
    })?;
    if pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} must be a positive PID (> 0)"),
        ));
    }
    Ok(pid)
}

/// Parse daemon/proxy CLI arguments (without argv[0] or subcommand name).
/// Supports both `--flag value` and `--flag=value`.
pub fn parse_daemon_args(args: &[String]) -> io::Result<CliOverrides> {
    let mut out = CliOverrides::default();
    let mut i = 0usize;
    while i < args.len() {
        let token = args[i].as_str();
        let (flag, eq_val) = match token.split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (token, None),
        };

        let take_val = |flag: &str, eq_val: Option<&str>, i: &mut usize| -> io::Result<String> {
            if let Some(v) = eq_val {
                return Ok(v.to_string());
            }
            let next = args.get(*i + 1).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{flag} requires a value"),
                )
            })?;
            *i += 1;
            Ok(next.clone())
        };

        match flag {
            "--from-config" => {
                if let Some(v) = eq_val {
                    if v.trim().is_empty() {
                        out.from_config = Some(None);
                    } else {
                        out.from_config = Some(Some(PathBuf::from(v)));
                    }
                } else if let Some(next) = args.get(i + 1) {
                    if !next.starts_with('-') {
                        i += 1;
                        out.from_config = Some(Some(PathBuf::from(next)));
                    } else {
                        out.from_config = Some(None);
                    }
                } else {
                    out.from_config = Some(None);
                }
            }
            "--origin" => {
                out.origin_url = Some(take_val(flag, eq_val, &mut i)?);
            }
            "--listen" | "--bind" => {
                out.listen_addr = Some(take_val(flag, eq_val, &mut i)?);
            }
            "--cache-dir" => {
                out.cache_dir = Some(PathBuf::from(take_val(flag, eq_val, &mut i)?));
            }
            "--cache-mb" => {
                let v = take_val(flag, eq_val, &mut i)?;
                out.cache_mb = Some(parse_u64_field("--cache-mb", &v)?);
            }
            "--ram-mb" => {
                let v = take_val(flag, eq_val, &mut i)?;
                out.ram_mb = Some(parse_u64_field("--ram-mb", &v)?);
            }
            "--utoc" => {
                let p = PathBuf::from(take_val(flag, eq_val, &mut i)?);
                if out.utoc_path.is_none() {
                    out.utoc_path = Some(p.clone());
                }
                out.utoc_paths.push(p);
            }
            "--paks-dir" => {
                out.paks_dir = Some(PathBuf::from(take_val(flag, eq_val, &mut i)?));
            }
            "--sidecar-dir" => {
                out.sidecar_dir = Some(PathBuf::from(take_val(flag, eq_val, &mut i)?));
            }
            "--virtual-container" | "--virtual-containers" => {
                let raw = take_val(flag, eq_val, &mut i)?;
                out.virtual_containers.extend(parse_container_list_csv(&raw));
            }
            "--force-origin" => {
                out.force_origin = Some(true);
            }
            "--no-force-origin" => {
                out.force_origin = Some(false);
            }
            "--no-readahead" => {
                out.readahead = Some(false);
            }
            "--readahead" => {
                out.readahead = Some(true);
            }
            "--watch-pid" => {
                let v = take_val(flag, eq_val, &mut i)?;
                out.watch_pid = Some(parse_watch_pid("--watch-pid", &v)?);
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown option '{other}'"),
                ));
            }
        }
        i += 1;
    }
    Ok(out)
}

/// Load and fail-closed validate an `ark-stream.json` file from disk.
pub fn load_config_file(path: &Path) -> io::Result<ArkStreamConfigFile> {
    let raw = fs::read_to_string(path).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("failed reading {}: {e}", path.display()),
        )
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed {}: file is empty", path.display()),
        ));
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed {}: {e}", path.display()),
        )
    })?;
    if !val.is_object() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed {}: root JSON value must be an object", path.display()),
        ));
    }
    let cfg: ArkStreamConfigFile = serde_json::from_value(val).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed {}: {e}", path.display()),
        )
    })?;
    if let Some(v) = cfg.schema_version {
        if v != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported {} schema_version={v} (expected 1)",
                    path.display()
                ),
            ));
        }
    }
    if cfg.stream_enabled == Some(false) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} has stream_enabled=false; refusing to start streaming daemon",
                path.display()
            ),
        ));
    }
    Ok(cfg)
}

fn non_empty_env<F>(env_fn: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    env_fn(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_path_relative_to(base: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

/// Resolve effective daemon configuration with strict precedence:
/// `CLI > env > ark-stream.json > defaults`.
///
/// Auto-loads sibling `<exe_dir>/ark-stream.json` whenever `--from-config` is passed,
/// `ASA_STREAM_CONFIG` is set, or explicit CLI `--origin` and `--listen`/`--bind` are not both given.
pub fn resolve_daemon_config<F>(
    cli: &CliOverrides,
    exe_dir: &Path,
    env_fn: F,
) -> io::Result<ResolvedDaemonConfig>
where
    F: Fn(&str) -> Option<String>,
{
    let env_config_path = non_empty_env(&env_fn, "ASA_STREAM_CONFIG").map(PathBuf::from);
    let sibling_path = exe_dir.join(STREAM_CONFIG_FILENAME);

    let (config_source, file_cfg): (Option<PathBuf>, Option<ArkStreamConfigFile>) =
        if let Some(ref explicit_opt) = cli.from_config {
            let p = explicit_opt.clone().unwrap_or_else(|| sibling_path.clone());
            let cfg = load_config_file(&p)?;
            (Some(p), Some(cfg))
        } else if let Some(p) = env_config_path {
            let cfg = load_config_file(&p)?;
            (Some(p), Some(cfg))
        } else if cli.origin_url.is_none() || cli.listen_addr.is_none() {
            if sibling_path.exists() {
                let cfg = load_config_file(&sibling_path)?;
                (Some(sibling_path.clone()), Some(cfg))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

    let base_dir = config_source
        .as_deref()
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(exe_dir);

    let env_origin = non_empty_env(&env_fn, "ASA_STREAM_ORIGIN");
    let env_listen = non_empty_env(&env_fn, "ASA_STREAM_LISTEN")
        .or_else(|| non_empty_env(&env_fn, "ASA_STREAM_BIND"));
    let env_cache_dir = non_empty_env(&env_fn, "ASA_STREAM_CACHE_DIR")
        .or_else(|| non_empty_env(&env_fn, "ASA_VIRTUAL_UCAS_CACHE_DIR"));
    let env_cache_mb = match non_empty_env(&env_fn, "ASA_STREAM_CACHE_MB") {
        Some(v) => Some(parse_u64_field("ASA_STREAM_CACHE_MB", &v)?),
        None => None,
    };
    let env_ram_mb = match non_empty_env(&env_fn, "ASA_STREAM_RAM_MB") {
        Some(v) => Some(parse_u64_field("ASA_STREAM_RAM_MB", &v)?),
        None => None,
    };
    let env_utoc = non_empty_env(&env_fn, "ASA_STREAM_UTOC");
    let env_paks_dir = non_empty_env(&env_fn, "ASA_STREAM_PAKS_DIR");
    let env_sidecar_dir = non_empty_env(&env_fn, "ASA_STREAM_SIDECAR_DIR");
    let env_virtual_containers = non_empty_env(&env_fn, "ASA_STREAM_VIRTUAL_CONTAINERS")
        .map(|raw| parse_container_list_csv(&raw));
    let env_force_origin = match non_empty_env(&env_fn, "ASA_STREAM_FORCE_ORIGIN") {
        Some(v) => Some(parse_bool_env("ASA_STREAM_FORCE_ORIGIN", &v)?),
        None => None,
    };
    let env_readahead = match non_empty_env(&env_fn, "ASA_STREAM_READAHEAD") {
        Some(v) => Some(parse_bool_env("ASA_STREAM_READAHEAD", &v)?),
        None => None,
    };
    let env_watch_pid = match non_empty_env(&env_fn, "ASA_STREAM_WATCH_PID") {
        Some(v) => Some(parse_watch_pid("ASA_STREAM_WATCH_PID", &v)?),
        None => None,
    };

    let raw_origin = cli
        .origin_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(env_origin)
        .or_else(|| {
            file_cfg
                .as_ref()
                .and_then(|c| c.origin_url.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .ok_or_else(|| {
            if let Some(ref src) = config_source {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{} is missing required non-empty 'origin_url' (and neither --origin nor ASA_STREAM_ORIGIN was set)",
                        src.display()
                    ),
                )
            } else {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "sibling {} not found at {} and no --origin / ASA_STREAM_ORIGIN provided",
                        STREAM_CONFIG_FILENAME,
                        sibling_path.display()
                    ),
                )
            }
        })?;

    // Fail closed if origin_url is syntactically invalid or uses an unsupported scheme.
    OriginEndpoint::parse(&raw_origin).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid origin_url '{raw_origin}': {e}"),
        )
    })?;
    let origin_url = normalize_origin_url(&raw_origin);

    let raw_listen = cli
        .listen_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(env_listen)
        .or_else(|| {
            file_cfg
                .as_ref()
                .and_then(|c| c.listen_addr.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string());
    let listen_addr = parse_listen_addr(&raw_listen)?;

    let cache_dir = cli
        .cache_dir
        .clone()
        .or_else(|| env_cache_dir.map(PathBuf::from))
        .or_else(|| {
            file_cfg
                .as_ref()
                .and_then(|c| c.cache_dir.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| resolve_path_relative_to(base_dir, raw))
        })
        .unwrap_or_else(|| base_dir.join(DEFAULT_CACHE_DIR_NAME));

    let cache_mb = cli
        .cache_mb
        .or(env_cache_mb)
        .or_else(|| file_cfg.as_ref().and_then(|c| c.cache_mb))
        .unwrap_or(DEFAULT_CACHE_MB);
    if cache_mb == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache_mb must be greater than 0",
        ));
    }

    let ram_mb = cli
        .ram_mb
        .or(env_ram_mb)
        .or_else(|| file_cfg.as_ref().and_then(|c| c.ram_mb))
        .unwrap_or(DEFAULT_RAM_MB);
    if ram_mb == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ram_mb must be greater than 0",
        ));
    }

    let mut utoc_paths: Vec<PathBuf> = if !cli.utoc_paths.is_empty() {
        cli.utoc_paths.clone()
    } else if let Some(ref u) = cli.utoc_path {
        vec![u.clone()]
    } else if let Some(ref u) = env_utoc {
        u.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    } else if let Some(list) = file_cfg.as_ref().and_then(|c| c.utoc_paths.as_ref()) {
        list.iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|raw| resolve_path_relative_to(base_dir, raw))
            .collect()
    } else {
        Vec::new()
    };
    let utoc_path = cli
        .utoc_path
        .clone()
        .or_else(|| env_utoc.map(PathBuf::from))
        .or_else(|| {
            file_cfg
                .as_ref()
                .and_then(|c| c.utoc_path.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| resolve_path_relative_to(base_dir, raw))
        })
        .or_else(|| utoc_paths.first().cloned());
    if utoc_paths.is_empty() {
        if let Some(ref single) = utoc_path {
            utoc_paths.push(single.clone());
        }
    }

    let paks_dir = cli
        .paks_dir
        .clone()
        .or_else(|| env_paks_dir.map(PathBuf::from))
        .or_else(|| {
            file_cfg
                .as_ref()
                .and_then(|c| c.paks_dir.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| resolve_path_relative_to(base_dir, raw))
        });

    let sidecar_dir = cli
        .sidecar_dir
        .clone()
        .or_else(|| env_sidecar_dir.map(PathBuf::from))
        .or_else(|| {
            file_cfg
                .as_ref()
                .and_then(|c| c.sidecar_dir.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| resolve_path_relative_to(base_dir, raw))
        });

    let virtual_container = file_cfg
        .as_ref()
        .and_then(|c| c.virtual_container.clone());

    let virtual_containers: Vec<String> = if !cli.virtual_containers.is_empty() {
        cli.virtual_containers.clone()
    } else if let Some(list) = env_virtual_containers {
        list
    } else if let Some(list) = file_cfg.as_ref().and_then(|c| c.virtual_containers.as_ref()) {
        list.iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    } else if let Some(ref single) = virtual_container {
        let t = single.trim();
        if t.is_empty() {
            Vec::new()
        } else {
            vec![t.to_string()]
        }
    } else {
        Vec::new()
    };

    let force_origin = cli
        .force_origin
        .or(env_force_origin)
        .or_else(|| file_cfg.as_ref().and_then(|c| c.force_origin))
        .unwrap_or(false);

    let readahead = cli
        .readahead
        .or(env_readahead)
        .or_else(|| file_cfg.as_ref().and_then(|c| c.readahead))
        .unwrap_or(true);

    let watch_pid = cli.watch_pid.or(env_watch_pid);

    Ok(ResolvedDaemonConfig {
        config_source,
        origin_url,
        listen_addr,
        cache_dir,
        cache_mb,
        ram_mb,
        utoc_path,
        utoc_paths,
        paks_dir,
        sidecar_dir,
        virtual_container,
        virtual_containers,
        force_origin,
        readahead,
        watch_pid,
    })
}

/// Resolve IoStore containers for the daemon:
/// 1. Explicit `utoc_paths` / `utoc_path` -> open each `.utoc` (fail closed if missing/invalid).
/// 2. Explicit `paks_dir` -> load all `.utoc` files in that directory (fail closed if unreadable).
/// 3. Auto-discover sibling `ShooterGame/Content/Paks` relative to `<exe_dir>` (e.g. `Win64/../../Content/Paks`);
///    if no Paks directory exists (such as isolated loopback test dirs), starts cleanly with 0 containers.
pub fn discover_containers(cfg: &ResolvedDaemonConfig, exe_dir: &Path) -> io::Result<Vec<IoStoreContainer>> {
    if !cfg.utoc_paths.is_empty() {
        let mut out = Vec::with_capacity(cfg.utoc_paths.len());
        for utoc in &cfg.utoc_paths {
            out.push(IoStoreContainer::open(utoc)?);
        }
        return Ok(out);
    }
    if let Some(ref utoc) = cfg.utoc_path {
        return Ok(vec![IoStoreContainer::open(utoc)?]);
    }
    if let Some(ref paks_dir) = cfg.paks_dir {
        return load_paks_dir(paks_dir);
    }

    let base_dir = cfg
        .config_source
        .as_deref()
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(exe_dir);

    let mut candidates = Vec::new();
    // Standard Steam layout: ShooterGame/Binaries/Win64 -> ShooterGame/Content/Paks
    if let Some(shooter_game) = base_dir.parent().and_then(|p| p.parent()) {
        candidates.push(shooter_game.join("Content").join("Paks"));
    }
    candidates.push(base_dir.join("Content").join("Paks"));
    candidates.push(base_dir.join("Paks"));

    for dir in candidates {
        if dir.is_dir() {
            return load_paks_dir(&dir);
        }
    }

    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "asa_stream_cfg_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn auto_loads_ark_patcher_sibling_schema_with_default_listen_addr() {
        let dir = make_temp_dir("patcher_schema");
        let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
        // Exact schema written by crates/ark-patcher/src/patcher.rs::generate_stream_config_json
        let patcher_json = serde_json::json!({
            "schema_version": 1,
            "product": "live-stream",
            "game": "asa",
            "managed_by": "ark-patcher",
            "version": "0.1.0",
            "stream_enabled": true,
            "perf_hooks_enabled": false,
            "origin_url": "http://127.0.0.1:8088",
            "cache_mb": 3072,
            "ram_mb": 512,
            "virtual_container": "pakchunk99-Windows.ucas"
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&patcher_json).unwrap()).unwrap();

        let cli = parse_daemon_args(&[]).unwrap();
        let resolved = resolve_daemon_config(&cli, &dir, no_env).unwrap();

        assert_eq!(resolved.config_source.as_deref(), Some(cfg_path.as_path()));
        assert_eq!(resolved.origin_url, "http://127.0.0.1:8088");
        assert_eq!(resolved.listen_addr, "127.0.0.1:18791".parse::<SocketAddr>().unwrap());
        assert_eq!(resolved.cache_dir, dir.join(DEFAULT_CACHE_DIR_NAME));
        assert_eq!(resolved.cache_mb, 3072);
        assert_eq!(resolved.ram_mb, 512);
        assert_eq!(resolved.virtual_container.as_deref(), Some("pakchunk99-Windows.ucas"));
        assert!(resolved.readahead);
        assert!(!resolved.force_origin);
        assert_eq!(resolved.watch_pid, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn precedence_cli_beats_env_beats_file_beats_defaults() {
        let dir = make_temp_dir("precedence");
        let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
        fs::write(
            &cfg_path,
            serde_json::json!({
                "schema_version": 1,
                "stream_enabled": true,
                "origin_url": "http://127.0.0.1:8001",
                "listen_addr": "127.0.0.1:19001",
                "cache_dir": "file-cache",
                "cache_mb": 1024,
                "ram_mb": 256
            })
            .to_string(),
        )
        .unwrap();

        let mut env_map = HashMap::new();
        env_map.insert("ASA_STREAM_ORIGIN".to_string(), "http://127.0.0.1:8002/".to_string());
        env_map.insert("ASA_STREAM_LISTEN".to_string(), "127.0.0.1:19002".to_string());
        env_map.insert("ASA_STREAM_CACHE_MB".to_string(), "2048".to_string());
        env_map.insert("ASA_STREAM_RAM_MB".to_string(), "384".to_string());

        // 1. Env overrides ark-stream.json; unspecified cache_dir still comes from ark-stream.json (resolved relative to config dir).
        let cli_empty = parse_daemon_args(&[]).unwrap();
        let r_env = resolve_daemon_config(&cli_empty, &dir, |k| env_map.get(k).cloned()).unwrap();
        assert_eq!(r_env.origin_url, "http://127.0.0.1:8002");
        assert_eq!(r_env.listen_addr, "127.0.0.1:19002".parse::<SocketAddr>().unwrap());
        assert_eq!(r_env.cache_mb, 2048);
        assert_eq!(r_env.ram_mb, 384);
        assert_eq!(r_env.cache_dir, dir.join("file-cache"));

        // 2. CLI overrides env and ark-stream.json cleanly (even when --from-config is explicit).
        let args: Vec<String> = vec![
            "--from-config",
            "--origin",
            "http://127.0.0.1:8003/",
            "--listen=127.0.0.1:19003",
            "--cache-mb",
            "4096",
            "--ram-mb=768",
            "--watch-pid",
            "4242",
            "--no-readahead",
            "--force-origin",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cli = parse_daemon_args(&args).unwrap();
        let r_cli = resolve_daemon_config(&cli, &dir, |k| env_map.get(k).cloned()).unwrap();
        assert_eq!(r_cli.origin_url, "http://127.0.0.1:8003");
        assert_eq!(r_cli.listen_addr, "127.0.0.1:19003".parse::<SocketAddr>().unwrap());
        assert_eq!(r_cli.cache_mb, 4096);
        assert_eq!(r_cli.ram_mb, 768);
        assert_eq!(r_cli.cache_dir, dir.join("file-cache"));
        assert_eq!(r_cli.watch_pid, Some(4242));
        assert!(!r_cli.readahead);
        assert!(r_cli.force_origin);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fail_closed_on_stream_enabled_false_and_malformed_json() {
        let dir = make_temp_dir("fail_closed");
        let cfg_path = dir.join(STREAM_CONFIG_FILENAME);

        // 1. stream_enabled: false
        fs::write(
            &cfg_path,
            r#"{"schema_version":1,"stream_enabled":false,"origin_url":"http://127.0.0.1:8088"}"#,
        )
        .unwrap();
        let cli = parse_daemon_args(&[]).unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("stream_enabled=false"), "{err}");

        // 2. Malformed JSON syntax
        fs::write(&cfg_path, "{not valid json").unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("malformed"), "{err}");

        // 3. Wrong field type (cache_mb as string)
        fs::write(
            &cfg_path,
            r#"{"stream_enabled":true,"origin_url":"http://127.0.0.1:8088","cache_mb":"huge"}"#,
        )
        .unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("malformed"), "{err}");

        // 4. Non-object JSON root
        fs::write(&cfg_path, "[1, 2, 3]").unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("object"), "{err}");

        // 5. Unsupported schema_version
        fs::write(
            &cfg_path,
            r#"{"schema_version":99,"stream_enabled":true,"origin_url":"http://127.0.0.1:8088"}"#,
        )
        .unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("schema_version=99"), "{err}");

        // 6. Missing origin_url
        fs::write(&cfg_path, r#"{"schema_version":1,"stream_enabled":true}"#).unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("origin_url"), "{err}");

        // 7. Zero cache_mb
        fs::write(
            &cfg_path,
            r#"{"stream_enabled":true,"origin_url":"http://127.0.0.1:8088","cache_mb":0}"#,
        )
        .unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("cache_mb"), "{err}");

        // 8. Invalid listen_addr
        fs::write(
            &cfg_path,
            r#"{"stream_enabled":true,"origin_url":"http://127.0.0.1:8088","listen_addr":"not-a-host-port"}"#,
        )
        .unwrap();
        let err = resolve_daemon_config(&cli, &dir, no_env).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("listen_addr"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_origin_and_listen_bypass_sibling_config_unless_from_config_given() {
        let dir = make_temp_dir("explicit_bypass");
        let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
        // Malformed sibling config should NOT break explicit legacy CLI flags when --from-config is absent.
        fs::write(&cfg_path, "{broken").unwrap();

        let args: Vec<String> = vec!["--origin", "http://127.0.0.1:8089", "--bind", "127.0.0.1:8088"]
            .into_iter()
            .map(String::from)
            .collect();
        let cli = parse_daemon_args(&args).unwrap();
        let resolved = resolve_daemon_config(&cli, &dir, no_env).unwrap();
        assert_eq!(resolved.config_source, None);
        assert_eq!(resolved.origin_url, "http://127.0.0.1:8089");
        assert_eq!(resolved.listen_addr, "127.0.0.1:8088".parse::<SocketAddr>().unwrap());

        // Passing --from-config forces loading & failing closed on the malformed sibling file.
        let args_fc: Vec<String> = vec![
            "--from-config",
            "--origin",
            "http://127.0.0.1:8089",
            "--listen",
            "127.0.0.1:8088",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cli_fc = parse_daemon_args(&args_fc).unwrap();
        assert!(resolve_daemon_config(&cli_fc, &dir, no_env).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_origin_url_canonicalizes_scheme_case_and_trailing_slash() {
        assert_eq!(normalize_origin_url("http://127.0.0.1:8088/"), "http://127.0.0.1:8088");
        assert_eq!(normalize_origin_url("HTTP://LocalHost:8088///"), "http://localhost:8088");
        assert_eq!(normalize_origin_url("127.0.0.1:8088"), "http://127.0.0.1:8088");
    }

    #[test]
    fn multi_container_config_supports_virtual_containers_sidecar_dir_and_repeatable_utoc() {
        let dir = make_temp_dir("multi_container");
        let cfg_path = dir.join(STREAM_CONFIG_FILENAME);
        fs::write(
            &cfg_path,
            serde_json::json!({
                "schema_version": 1,
                "stream_enabled": true,
                "origin_url": "http://127.0.0.1:8089",
                "sidecar_dir": "sidecars",
                "virtual_containers": [
                    "pakchunk0-Windows.ucas",
                    "pakchunk0optional-Windows.ucas",
                    "pakchunk98-Windows.ucas",
                    "pakchunk99-Windows.ucas"
                ]
            })
            .to_string(),
        )
        .unwrap();

        let cli = parse_daemon_args(&[]).unwrap();
        let resolved = resolve_daemon_config(&cli, &dir, no_env).unwrap();
        assert_eq!(resolved.virtual_containers.len(), 4);
        assert_eq!(resolved.sidecar_dir, Some(dir.join("sidecars")));
        assert_eq!(normalize_container_name(r"C:\Paks\PAKCHUNK0-Windows.UCAS"), "pakchunk0-windows");
        assert_eq!(normalize_container_name("pakchunk99-Windows.utoc"), "pakchunk99-windows");

        // CLI overrides virtual_containers and supports repeatable --utoc
        let args: Vec<String> = vec![
            "--from-config",
            "--utoc",
            "a.utoc",
            "--utoc",
            "b.utoc",
            "--virtual-container",
            "pakchunk0-Windows,pakchunk99-Windows",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cli2 = parse_daemon_args(&args).unwrap();
        let resolved2 = resolve_daemon_config(&cli2, &dir, no_env).unwrap();
        assert_eq!(resolved2.utoc_paths.len(), 2);
        assert_eq!(resolved2.virtual_containers, vec!["pakchunk0-Windows", "pakchunk99-Windows"]);

        let _ = fs::remove_dir_all(&dir);
    }
}

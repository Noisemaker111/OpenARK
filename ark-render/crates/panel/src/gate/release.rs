//! Durable VPS-side atomic release state machine (`ark release prepare|start|execute|status|watch|rollback`).
//!
//! Guarantees that `ark-panel`, all 6 maps (`libarkfix.so` + `liblivemods.so`), and connected clients
//! (`ark_payload.dll` + `.dll.gz` + Ed25519-signed manifest) ship from ONE pinned `release_sha`,
//! stage with zero live mutations, execute inside a detached `systemd-run --user` unit that survives
//! SSH disconnects, and roll back atomically in 2-5 seconds (including pre-signed `v(N+1)` forward
//! client rollback that works even when the owner's PC is offline).
use super::promote::cmd_promote;
use super::rollback::{rollback_map, rollback_web};
use super::stage::cmd_stage;
use super::store::{
    atomic_copy, atomic_hardlink_or_copy, default_actor, load_known_good_manifest,
    record_live_change, snapshot_known_good, unit_active_sync,
};
use crate::config::Config;
use crate::util::{now_unix, read_json_file, stamp};
use ark_contracts::kv::{atomic_write, now_unix_ms};
use ark_contracts::paths::{
    RELEASE_EVENTS_JSONL, RELEASE_STATE_JSON, release_dir, release_events_file, release_live_file,
    release_manifest_file, release_rollback_file, release_state_file, release_timings_file,
};
use ark_contracts::release::{
    DEFAULT_SIGNING_PUBKEY_HEX, LiveReleasePointer, MapRollbackRef, PAYLOAD_LOADER_ABI,
    PAYLOAD_MIN_LOADER, ReleaseManifest, ReleasePhase, ReleaseRollback, ReleaseState,
    ReleaseTimingEvent, SigningChallenge, valid_release_sha,
};
use ark_contracts::sha256::{sha256_bytes, sha256_file as hash_file, short_hash};
use ark_contracts::watch::DirWatch;
use ed25519_dalek::{Signature, VerifyingKey};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const RELEASE_USAGE: &str = "usage:
  ark release prepare --sha <sha> [--artifacts-dir <dir>] [--build] [--client-dll <path>] [--client-manifest <path>] [--rollback-manifest <path>] [--note <text>] [--json]
  ark release start --sha <sha> [--sig <hex>] [--rollback-sig <hex>] [--map <Map>] [--client-mode <swarm|warm|none>] [--skip-build] [--foreground]
  ark release execute --sha <sha> [--map <Map>] [--client-mode <swarm|warm|none>] [--skip-build]
  ark release status [--sha <sha>] [--json]
  ark release watch [--sha <sha>] [--timeout <secs>]
  ark release rollback [--to <sha>] [--from <sha>]";

/// Decodes an exact-length hex string into a fixed byte array.
pub fn decode_hex_array<const N: usize>(s: &str) -> Result<[u8; N], String> {
    let trimmed = s.trim();
    if trimmed.len() != N * 2 {
        return Err(format!("expected {} hex chars, got {}", N * 2, trimmed.len()));
    }
    let mut out = [0u8; N];
    let bytes = trimmed.as_bytes();
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex byte 0x{b:02x}")),
        }
    };
    for i in 0..N {
        out[i] = (val(bytes[i * 2])? << 4) | val(bytes[i * 2 + 1])?;
    }
    Ok(out)
}

/// Resolves the 32-byte Ed25519 verifying key from `ARK_SIGNING_PUBKEY`, `/srv/ark/client/loader.json`,
/// or the baked `DEFAULT_SIGNING_PUBKEY_HEX`.
pub fn resolve_signing_pubkey(c: &Config) -> Result<[u8; 32], String> {
    if let Ok(env_hex) = std::env::var("ARK_SIGNING_PUBKEY")
        && !env_hex.trim().is_empty()
    {
        return decode_hex_array::<32>(&env_hex);
    }
    if let Some(meta) = read_json_file(&c.client_loader_meta())
        && let Some(hex) = meta["pubkey"].as_str()
        && !hex.trim().is_empty()
    {
        return decode_hex_array::<32>(hex);
    }
    decode_hex_array::<32>(DEFAULT_SIGNING_PUBKEY_HEX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedClientManifest {
    pub version: u64,
    pub sha256: String,
    pub size: u64,
    pub abi: u32,
    pub min_loader: u32,
    pub built_at: u64,
    pub note: String,
    pub sig: String,
}

/// Strictly verifies a signed client payload manifest JSON against `pubkey`, optional DLL SHA-256/size,
/// and anti-downgrade floor `min_version` (byte-for-byte compatible with `ark-loader/src/verify.rs`).
pub fn verify_signed_manifest_json(
    raw_json: &str,
    pubkey: &[u8; 32],
    expected_sha256: Option<&str>,
    expected_size: Option<u64>,
    min_version: u64,
) -> Result<VerifiedClientManifest, String> {
    let v: Value = serde_json::from_str(raw_json).map_err(|e| format!("invalid client manifest JSON: {e}"))?;
    let version = v["version"].as_u64().ok_or("client manifest missing 'version'")?;
    let sha256 = v["sha256"]
        .as_str()
        .ok_or("client manifest missing 'sha256'")?
        .trim()
        .to_ascii_lowercase();
    let size = v["size"].as_u64().ok_or("client manifest missing 'size'")?;
    let abi = v["abi"].as_u64().ok_or("client manifest missing 'abi'")? as u32;
    let min_loader = v["min_loader"].as_u64().unwrap_or(1) as u32;
    let built_at = v["built_at"].as_u64().unwrap_or(0);
    let note = v["note"].as_str().unwrap_or("").to_string();
    let sig = v["sig"].as_str().ok_or("client manifest missing 'sig'")?.trim().to_ascii_lowercase();

    if version < min_version || version == 0 {
        return Err(format!("client manifest version v{version} < minimum v{min_version}"));
    }
    if abi != PAYLOAD_LOADER_ABI {
        return Err(format!("client manifest ABI {abi} != expected {PAYLOAD_LOADER_ABI}"));
    }
    if min_loader > PAYLOAD_MIN_LOADER {
        return Err(format!("client manifest requires loader v{min_loader} > v{PAYLOAD_MIN_LOADER}"));
    }
    if size == 0 {
        return Err("client manifest size must be > 0".into());
    }
    if let Some(exp_sha) = expected_sha256
        && sha256 != exp_sha.to_ascii_lowercase()
    {
        return Err(format!("client manifest sha256 ({sha256}) != DLL sha256 ({exp_sha})"));
    }
    if let Some(exp_size) = expected_size
        && size != exp_size
    {
        return Err(format!("client manifest size ({size}) != DLL size ({exp_size})"));
    }

    let ch = SigningChallenge::new(version, &sha256, size, abi, min_loader, built_at, &note)?;
    let sig_bytes = decode_hex_array::<64>(&sig).map_err(|e| format!("bad manifest signature hex: {e}"))?;
    let vk = VerifyingKey::from_bytes(pubkey).map_err(|e| format!("bad verifying pubkey: {e}"))?;
    let signature = Signature::from_bytes(&sig_bytes);
    vk.verify_strict(ch.canonical.as_bytes(), &signature)
        .map_err(|_| "Ed25519 signature verification FAILED for client payload manifest".to_string())?;

    Ok(VerifiedClientManifest {
        version,
        sha256,
        size,
        abi,
        min_loader,
        built_at,
        note,
        sig,
    })
}

pub fn compress_gzip9(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = GzEncoder::new(Vec::with_capacity(bytes.len() / 2), Compression::best());
    enc.write_all(bytes).map_err(|e| format!("gzip9 write: {e}"))?;
    enc.finish().map_err(|e| format!("gzip9 finish: {e}"))
}

fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let body = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    atomic_write(path, &format!("{body}\n"))
}

fn read_typed_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

pub fn load_live_release(releases_dir: &Path) -> Option<LiveReleasePointer> {
    read_typed_json(&release_live_file(releases_dir)).ok()
}

pub fn load_release_state(releases_dir: &Path, sha: &str) -> Result<ReleaseState, String> {
    read_typed_json(&release_state_file(releases_dir, sha))
}

pub fn load_release_manifest(releases_dir: &Path, sha: &str) -> Result<ReleaseManifest, String> {
    read_typed_json(&release_manifest_file(releases_dir, sha))
}

fn save_release_state(releases_dir: &Path, st: &ReleaseState) -> Result<(), String> {
    write_json_atomic(&release_state_file(releases_dir, &st.release_sha), st)
}

fn append_release_event(releases_dir: &Path, sha: &str, phase: ReleasePhase, msg: &str) {
    let p = release_events_file(releases_dir, sha);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let line = json!({
        "ts_ms": now_unix_ms(),
        "phase": phase.as_str(),
        "msg": msg,
    });
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{line}");
    }
}

fn append_release_timing(releases_dir: &Path, sha: &str, ev: &ReleaseTimingEvent) {
    let p = release_timings_file(releases_dir, sha);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(line) = serde_json::to_string(ev)
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Content-hash sync of `src_dir` into `dst_dir`: copies ONLY files whose bytes differ (preserving
/// mtimes of unchanged files so Cargo skips recompiling unchanged crates!) and prunes removed files.
/// Returns `(copied, unchanged, removed)`.
pub fn content_hash_sync_tree(src_dir: &Path, dst_dir: &Path) -> Result<(usize, usize, usize), String> {
    std::fs::create_dir_all(dst_dir).map_err(|e| format!("mkdir {}: {e}", dst_dir.display()))?;
    let mut src_files: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    collect_files_rel(src_dir, src_dir, &mut src_files)?;

    let mut copied = 0usize;
    let mut unchanged = 0usize;
    for (rel, full_src) in &src_files {
        let full_dst = dst_dir.join(rel);
        let same = full_dst.is_file()
            && std::fs::metadata(full_src).ok().map(|m| m.len())
                == std::fs::metadata(&full_dst).ok().map(|m| m.len())
            && hash_file(full_src).ok() == hash_file(&full_dst).ok();
        if same {
            unchanged += 1;
            continue;
        }
        if let Some(p) = full_dst.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
        }
        std::fs::copy(full_src, &full_dst)
            .map_err(|e| format!("copy {} -> {}: {e}", full_src.display(), full_dst.display()))?;
        copied += 1;
    }

    let keep: HashSet<PathBuf> = src_files.keys().cloned().collect();
    let mut dst_files: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    collect_files_rel(dst_dir, dst_dir, &mut dst_files)?;
    let mut removed = 0usize;
    for (rel, full_dst) in &dst_files {
        if !keep.contains(rel) {
            let _ = std::fs::remove_file(full_dst);
            removed += 1;
        }
    }
    Ok((copied, unchanged, removed))
}

fn collect_files_rel(root: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, PathBuf>) -> Result<(), String> {
    for entry in std::fs::read_dir(cur).map_err(|e| format!("readdir {}: {e}", cur.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name == ".git" || name == "target" {
            continue;
        }
        let path = entry.path();
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            collect_files_rel(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path.strip_prefix(root).map_err(|e| e.to_string())?.to_path_buf();
            out.insert(rel, path);
        }
    }
    Ok(())
}

/// Resolves which release SHA to inspect when `--sha` is omitted (prefers `live.json`, else newest `state.json`).
fn resolve_latest_release_sha(releases_dir: &Path) -> Result<String, String> {
    if let Some(live) = load_live_release(releases_dir) {
        return Ok(live.release_sha);
    }
    let rd = std::fs::read_dir(releases_dir)
        .map_err(|_| format!("no releases found in {}", releases_dir.display()))?;
    let mut best: Option<(u64, String)> = None;
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        if let Ok(st) = read_typed_json::<ReleaseState>(&p.join(RELEASE_STATE_JSON))
            && best.as_ref().is_none_or(|(ts, _)| st.updated_at_ms > *ts)
        {
            best = Some((st.updated_at_ms, st.release_sha));
        }
    }
    best.map(|(_, s)| s)
        .ok_or_else(|| format!("no releases found in {}", releases_dir.display()))
}

fn read_live_client_payload_meta(client_dir: &Path) -> (u64, Option<String>, Option<PathBuf>) {
    let latest = client_dir.join(ark_contracts::paths::GLOBAL_PAYLOAD_NAME);
    let Some(v) = read_json_file(&latest) else {
        return (0, None, None);
    };
    let ver = v["version"].as_u64().unwrap_or(0);
    let sha = v["sha256"].as_str().map(|s| s.to_ascii_lowercase());
    let dll = (ver > 0)
        .then(|| client_dir.join("payloads").join(format!("v{ver}.dll")))
        .filter(|p| p.is_file());
    (ver, sha, dll)
}

#[derive(Debug, Default)]
pub struct PrepareOptions {
    pub sha: String,
    pub full_sha: String,
    pub subject: String,
    pub artifacts_dir: Option<PathBuf>,
    pub client_dll: Option<PathBuf>,
    pub client_manifest: Option<PathBuf>,
    pub rollback_manifest: Option<PathBuf>,
    pub note: String,
    pub do_build: bool,
}

/// Core testable `prepare` implementation: creates `<releases_dir>/<sha>/`, verifies all staged
/// artifact SHA-256s + client Ed25519 signature(s) + optional pre-signed forward-rollback manifest,
/// compresses `.dll.gz` at level 9 if needed, and writes `manifest.json` + `state.json` (`Prepared`).
pub fn prepare_release_in(
    releases_dir: &Path,
    client_dir: &Path,
    pubkey: &[u8; 32],
    opts: &PrepareOptions,
) -> Result<(ReleaseManifest, ReleaseState), String> {
    if !valid_release_sha(&opts.sha) {
        return Err(format!("invalid release sha '{}'", opts.sha));
    }
    let rel_dir = release_dir(releases_dir, &opts.sha);
    std::fs::create_dir_all(&rel_dir).map_err(|e| format!("mkdir {}: {e}", rel_dir.display()))?;

    let prev_live = load_live_release(releases_dir).map(|p| p.release_sha);
    let now_s = now_unix();
    let now_ms = now_unix_ms();

    let mut manifest = ReleaseManifest {
        release_sha: opts.sha.clone(),
        full_sha: if opts.full_sha.is_empty() { opts.sha.clone() } else { opts.full_sha.clone() },
        prev_sha: prev_live.clone(),
        subject: opts.subject.clone(),
        created_at: now_s,
        notes: opts.note.clone(),
        ..Default::default()
    };

    let stage_opt = |src: &Path, dst_name: &str| -> Result<Option<String>, String> {
        if !src.is_file() {
            return Ok(None);
        }
        let dst = rel_dir.join(dst_name);
        if src != dst {
            atomic_copy(src, &dst)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if matches!(dst_name, "ark" | "arkswarm" | "libarkfix.so" | "liblivemods.so" | "liboffpc.so") {
                let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755));
            }
        }
        Ok(Some(hash_file(&dst)?))
    };

    if let Some(ref adir) = opts.artifacts_dir {
        if !adir.is_dir() {
            return Err(format!("artifacts dir {} does not exist", adir.display()));
        }
        manifest.panel_sha256 = stage_opt(&adir.join("ark"), "ark")?;
        manifest.arkfix_sha256 = stage_opt(&adir.join("libarkfix.so"), "libarkfix.so")?;
        manifest.livemods_sha256 = stage_opt(&adir.join("liblivemods.so"), "liblivemods.so")?;
        manifest.offpc_sha256 = stage_opt(&adir.join("liboffpc.so"), "liboffpc.so")?;
        manifest.arkswarm_sha256 = stage_opt(&adir.join("arkswarm"), "arkswarm")?;
    }

    // Stage client payload DLL + level-9 gzip + signed manifest (or signing challenge + forward rollback challenge).
    let client_dll_src = opts.client_dll.clone().or_else(|| {
        opts.artifacts_dir
            .as_ref()
            .map(|d| d.join("ark_payload.dll"))
            .filter(|p| p.is_file())
    });

    if let Some(dll_src) = client_dll_src {
        if !dll_src.is_file() {
            return Err(format!("client DLL {} does not exist", dll_src.display()));
        }
        let dst_dll = rel_dir.join("ark_payload.dll");
        if dll_src != dst_dll {
            atomic_copy(&dll_src, &dst_dll)?;
        }
        let dll_bytes = std::fs::read(&dst_dll).map_err(|e| format!("read {}: {e}", dst_dll.display()))?;
        let dll_sha = sha256_bytes(&dll_bytes);
        let dll_size = dll_bytes.len() as u64;

        let dst_gz = rel_dir.join("ark_payload.dll.gz");
        let src_gz = opts
            .artifacts_dir
            .as_ref()
            .map(|d| d.join("ark_payload.dll.gz"))
            .filter(|p| p.is_file());
        let gz_size = if let Some(gz_p) = src_gz {
            if gz_p != dst_gz {
                atomic_copy(&gz_p, &dst_gz)?;
            }
            std::fs::metadata(&dst_gz).map(|m| m.len()).unwrap_or(0)
        } else {
            let gz = compress_gzip9(&dll_bytes)?;
            let len = gz.len() as u64;
            let tmp = dst_gz.with_extension(format!("gz.tmp.{}", std::process::id()));
            std::fs::write(&tmp, &gz).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &dst_gz).map_err(|e| format!("rename {}: {e}", dst_gz.display()))?;
            len
        };

        let (live_ver, _live_sha, live_prev_dll) = read_live_client_payload_meta(client_dir);
        let next_ver = live_ver + 1;

        manifest.client_sha256 = Some(dll_sha.clone());
        manifest.client_size = Some(dll_size);
        manifest.client_gzip_size = Some(gz_size);

        let manifest_src = opts.client_manifest.clone().or_else(|| {
            opts.artifacts_dir
                .as_ref()
                .map(|d| d.join("payload-manifest.json"))
                .filter(|p| p.is_file())
        });

        let active_ver = if let Some(m_path) = manifest_src {
            let raw = std::fs::read_to_string(&m_path).map_err(|e| format!("read {}: {e}", m_path.display()))?;
            let verified = verify_signed_manifest_json(
                &raw,
                pubkey,
                Some(&dll_sha),
                Some(dll_size),
                next_ver,
            )?;
            atomic_write(&rel_dir.join(format!("payload-v{}.json", verified.version)), &raw)?;
            manifest.client_version = Some(verified.version);
            manifest.client_manifest_json = Some(raw);
            verified.version
        } else {
            let note = if opts.note.is_empty() {
                format!("release {} (v{next_ver})", opts.sha)
            } else {
                opts.note.clone()
            };
            let ch = SigningChallenge::new(
                next_ver,
                &dll_sha,
                dll_size,
                PAYLOAD_LOADER_ABI,
                PAYLOAD_MIN_LOADER,
                now_s,
                note,
            )?;
            manifest.client_version = Some(next_ver);
            manifest.signing_challenge = Some(ch);
            next_ver
        };

        // Stage pre-signed forward rollback `v(N+1)` carrying previous known-good `v(N-1).dll` bytes.
        let rb_ver = active_ver + 1;
        if let Some(prev_dll) = live_prev_dll {
            let prev_bytes = std::fs::read(&prev_dll).map_err(|e| format!("read {}: {e}", prev_dll.display()))?;
            let prev_sha = sha256_bytes(&prev_bytes);
            let prev_size = prev_bytes.len() as u64;
            let rb_dll_dst = rel_dir.join(format!("rollback-v{rb_ver}.dll"));
            atomic_hardlink_or_copy(&prev_dll, &rb_dll_dst)?;

            let prev_gz = PathBuf::from(format!("{}.gz", prev_dll.display()));
            let rb_gz_dst = rel_dir.join(format!("rollback-v{rb_ver}.dll.gz"));
            if prev_gz.is_file() {
                atomic_hardlink_or_copy(&prev_gz, &rb_gz_dst)?;
            } else {
                let gz = compress_gzip9(&prev_bytes)?;
                std::fs::write(&rb_gz_dst, &gz).map_err(|e| format!("write {}: {e}", rb_gz_dst.display()))?;
            }

            let rb_manifest_src = opts.rollback_manifest.clone().or_else(|| {
                opts.artifacts_dir
                    .as_ref()
                    .map(|d| d.join("rollback-payload.json"))
                    .filter(|p| p.is_file())
            });
            if let Some(rb_path) = rb_manifest_src {
                let raw = std::fs::read_to_string(&rb_path).map_err(|e| format!("read {}: {e}", rb_path.display()))?;
                let verified = verify_signed_manifest_json(
                    &raw,
                    pubkey,
                    Some(&prev_sha),
                    Some(prev_size),
                    rb_ver,
                )?;
                atomic_write(&rel_dir.join("rollback-payload.json"), &raw)?;
                manifest.rollback_client_version = Some(verified.version);
                manifest.rollback_client_manifest_json = Some(raw);
            } else {
                let rb_ch = SigningChallenge::new(
                    rb_ver,
                    &prev_sha,
                    prev_size,
                    PAYLOAD_LOADER_ABI,
                    PAYLOAD_MIN_LOADER,
                    now_s,
                    format!("rollback to v{live_ver} (from release {})", opts.sha),
                )?;
                manifest.rollback_client_version = Some(rb_ver);
                manifest.rollback_signing_challenge = Some(rb_ch);
            }
        } else if let Some(ref rb_path) = opts.rollback_manifest {
            let raw = std::fs::read_to_string(rb_path).map_err(|e| format!("read {}: {e}", rb_path.display()))?;
            let verified = verify_signed_manifest_json(&raw, pubkey, None, None, rb_ver)?;
            atomic_write(&rel_dir.join("rollback-payload.json"), &raw)?;
            manifest.rollback_client_version = Some(verified.version);
            manifest.rollback_client_manifest_json = Some(raw);
        }
    }

    let state = ReleaseState::new_prepared(&opts.sha, now_ms, manifest.artifact_hashes(), prev_live);
    write_json_atomic(&release_manifest_file(releases_dir, &opts.sha), &manifest)?;
    save_release_state(releases_dir, &state)?;
    append_release_event(releases_dir, &opts.sha, ReleasePhase::Prepared, "release prepared");
    Ok((manifest, state))
}

/// Applies PC Ed25519 signature(s) to a prepared release's signing challenge(s), strictly verifying
/// each signature against `pubkey` before writing `payload-v<N>.json` and `rollback-payload.json`.
pub fn apply_release_signatures(
    releases_dir: &Path,
    sha: &str,
    pubkey: &[u8; 32],
    sig_hex: Option<&str>,
    rollback_sig_hex: Option<&str>,
) -> Result<ReleaseManifest, String> {
    let mut manifest = load_release_manifest(releases_dir, sha)?;
    let rel_dir = release_dir(releases_dir, sha);

    if let Some(sig) = sig_hex {
        let ch = manifest
            .signing_challenge
            .as_ref()
            .ok_or("release has no pending signing_challenge for --sig")?;
        let signed_json = ch.to_signed_manifest_json(sig);
        verify_signed_manifest_json(
            &signed_json,
            pubkey,
            manifest.client_sha256.as_deref(),
            manifest.client_size,
            ch.version,
        )?;
        atomic_write(&rel_dir.join(format!("payload-v{}.json", ch.version)), &signed_json)?;
        manifest.client_manifest_json = Some(signed_json);
    }

    if let Some(rb_sig) = rollback_sig_hex {
        let rb_ch = manifest
            .rollback_signing_challenge
            .as_ref()
            .ok_or("release has no pending rollback_signing_challenge for --rollback-sig")?;
        let signed_json = rb_ch.to_signed_manifest_json(rb_sig);
        verify_signed_manifest_json(&signed_json, pubkey, Some(&rb_ch.sha256), Some(rb_ch.size), rb_ch.version)?;
        atomic_write(&rel_dir.join("rollback-payload.json"), &signed_json)?;
        manifest.rollback_client_manifest_json = Some(signed_json);
    }

    write_json_atomic(&release_manifest_file(releases_dir, sha), &manifest)?;
    Ok(manifest)
}

const PANEL_WEB_INPUTS: &[&str] = &[
    "crates/panel/web/src",
    "crates/panel/web/public",
    "crates/panel/web/index.html",
    "crates/panel/web/vite.config.ts",
    "crates/panel/web/tsconfig.json",
    "crates/panel/web/package.json",
    "crates/panel/web/bun.lock",
];

const PANEL_DIST_OUTPUTS: &[&str] = &[
    "crates/panel/static/dist/index.html",
    "crates/panel/static/dist/assets/app.js",
    "crates/panel/static/dist/assets/app.css",
];

const PANEL_REBUILD_CMD: &str = "openark vps web build";

fn panel_dist_err(detail: String, include_hint: bool) -> String {
    if include_hint {
        format!(
            "panel static/dist is stale ({detail}). Run `{PANEL_REBUILD_CMD}` and commit crates/panel/static/dist/."
        )
    } else {
        format!("panel static/dist is stale ({detail}).")
    }
}

fn run_git_dir(repo_git: &Path, args: &[&str]) -> Result<(Option<i32>, String, String), String> {
    let out = Command::new("git")
        .args(["-c", "core.fsmonitor=false", "--no-optional-locks", "--git-dir"])
        .arg(repo_git)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git failed to start: {e}"))?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn git_commit_summary(repo_git: &Path, commit: &str) -> String {
    if let Ok((Some(0), stdout, _)) = run_git_dir(repo_git, &["log", "-1", "--format=%h %s", commit]) {
        let s = stdout.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    commit[..commit.len().min(9)].to_string()
}

/// Fail-closed git-ancestry freshness check for `crates/panel/static/dist/` inside a bare (or `.git`)
/// repo at commit `sha`, matching `ark-render/tools/lib/panel-dist.ts`. Avoids raw mtime false
/// positives on fresh checkouts because only the commit tree and commit graph are inspected.
pub fn check_panel_dist_freshness_in_git(repo_git: &Path, sha: &str) -> Result<(), String> {
    let sha = sha.trim();
    if sha.is_empty() || sha.starts_with('-') {
        return Err(panel_dist_err(format!("invalid release sha '{sha}'"), false));
    }

    let rev = format!("{sha}^{{commit}}");
    let (code, rev_out, rev_err) = run_git_dir(repo_git, &["rev-parse", "--verify", &rev])?;
    if code != Some(0) {
        let detail = rev_err.trim();
        return Err(panel_dist_err(
            format!(
                "git rev-parse failed for '{sha}': {}",
                if detail.is_empty() { format!("exit {code:?}") } else { detail.to_string() }
            ),
            false,
        ));
    }
    let commit = rev_out.trim();

    let mut ls_args = vec!["ls-tree", "-l", "-z", commit, "--"];
    ls_args.extend_from_slice(PANEL_DIST_OUTPUTS);
    let (code, ls_out, ls_err) = run_git_dir(repo_git, &ls_args)?;
    if code != Some(0) {
        let detail = ls_err.trim();
        return Err(panel_dist_err(
            format!(
                "git ls-tree failed: {}",
                if detail.is_empty() { format!("exit {code:?}") } else { detail.to_string() }
            ),
            false,
        ));
    }

    let mut entries: BTreeMap<String, (String, String, Option<u64>)> = BTreeMap::new();
    for rec in ls_out.split('\0') {
        if rec.is_empty() {
            continue;
        }
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        let mut cols = meta.split_whitespace();
        let mode = cols.next().unwrap_or("");
        let kind = cols.next().unwrap_or("");
        let _oid = cols.next().unwrap_or("");
        let size = cols.next().and_then(|s| s.parse::<u64>().ok());
        entries.insert(path.to_string(), (mode.to_string(), kind.to_string(), size));
    }

    let mut missing = Vec::new();
    for rel in PANEL_DIST_OUTPUTS {
        match entries.get(*rel) {
            None => missing.push(format!("{rel} (missing)")),
            Some((mode, kind, _)) if kind != "blob" || (mode != "100644" && mode != "100755") => {
                missing.push(format!("{rel} (missing)"));
            }
            Some((_, _, None | Some(0))) => missing.push(format!("{rel} (empty)")),
            Some((_, _, Some(_))) => {}
        }
    }
    if !missing.is_empty() {
        return Err(panel_dist_err(
            format!("missing/empty embedded bundle file(s): {}", missing.join(", ")),
            true,
        ));
    }

    let mut web_args = vec!["log", "-1", "--format=%H", commit, "--"];
    web_args.extend_from_slice(PANEL_WEB_INPUTS);
    let (code, web_out, web_err) = run_git_dir(repo_git, &web_args)?;
    if code != Some(0) {
        let detail = web_err.trim();
        return Err(panel_dist_err(
            format!(
                "git log (web inputs) failed: {}",
                if detail.is_empty() { format!("exit {code:?}") } else { detail.to_string() }
            ),
            false,
        ));
    }

    let mut dist_args = vec!["log", "-1", "--format=%H", commit, "--"];
    dist_args.extend_from_slice(PANEL_DIST_OUTPUTS);
    let (code, dist_out, dist_err) = run_git_dir(repo_git, &dist_args)?;
    if code != Some(0) {
        let detail = dist_err.trim();
        return Err(panel_dist_err(
            format!(
                "git log (static/dist) failed: {}",
                if detail.is_empty() { format!("exit {code:?}") } else { detail.to_string() }
            ),
            false,
        ));
    }

    let web_commit = web_out.trim();
    let dist_commit = dist_out.trim();
    if web_commit.is_empty() {
        return Ok(());
    }
    if dist_commit.is_empty() {
        return Err(panel_dist_err(
            format!(
                "web sources committed at {}, but static/dist/ is not in git",
                git_commit_summary(repo_git, web_commit)
            ),
            true,
        ));
    }
    if web_commit == dist_commit {
        return Ok(());
    }

    let (code, _, anc_err) = run_git_dir(repo_git, &["merge-base", "--is-ancestor", web_commit, dist_commit])?;
    match code {
        Some(0) => Ok(()),
        Some(1) => Err(panel_dist_err(
            format!(
                "web sources changed in {}, while static/dist/ was last updated in {}",
                git_commit_summary(repo_git, web_commit),
                git_commit_summary(repo_git, dist_commit)
            ),
            true,
        )),
        _ => {
            let detail = anc_err.trim();
            Err(panel_dist_err(
                format!(
                    "git merge-base failed: {}",
                    if detail.is_empty() { format!("exit {code:?}") } else { detail.to_string() }
                ),
                false,
            ))
        }
    }
}

/// Builds server + panel (+ arkswarm if present) in a persistent content-hash synced workspace
/// `/srv/ark/release-build` using unified `RUSTFLAGS` + `rust-lld` (if installed) in ONE parallel
/// Cargo invocation, writing outputs ONLY into `/srv/ark/releases/<sha>/` (0 live mutations!).
fn build_release_artifacts_on_vps(c: &Config, sha: &str) -> Result<PathBuf, String> {
    let repo_git = c.ark_dir.join("repo.git");
    if !repo_git.is_dir() {
        return Err(format!("bare git repo not found at {}", repo_git.display()));
    }
    check_panel_dist_freshness_in_git(&repo_git, sha)?;
    let build_dir = c.ark_dir.join("release-build");
    let target_dir = c.ark_dir.join("release-target");
    let staging_export = c.ark_dir.join(format!(".release-export-{sha}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging_export);
    std::fs::create_dir_all(&staging_export).map_err(|e| format!("mkdir export: {e}"))?;

    let archive_cmd = format!(
        "git --git-dir='{}' archive '{}' | tar -x -C '{}'",
        repo_git.display(),
        sha,
        staging_export.display()
    );
    let st = Command::new("bash")
        .args(["-euo", "pipefail", "-c", &archive_cmd])
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("git archive failed: {e}"))?;
    if !st.success() {
        let _ = std::fs::remove_dir_all(&staging_export);
        return Err(format!("git archive failed for sha '{sha}'"));
    }

    let sync_res = content_hash_sync_tree(&staging_export, &build_dir);
    let _ = std::fs::remove_dir_all(&staging_export);
    let (copied, unchanged, removed) = sync_res?;
    println!("[release] synced release-build: {copied} changed, {unchanged} unchanged (mtimes kept), {removed} removed");

    std::fs::create_dir_all(&target_dir).map_err(|e| format!("mkdir {}: {e}", target_dir.display()))?;

    let has_lld = Command::new("which")
        .arg("lld")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let rustflags = if has_lld {
        "-C force-frame-pointers=yes -C link-arg=-fuse-ld=lld"
    } else {
        "-C force-frame-pointers=yes"
    };

    let mut cargo_args = vec![
        "build",
        "--release",
        "-p",
        "ark-panel",
        "-p",
        "arkfix",
        "-p",
        "livemods",
        "-p",
        "offpc",
    ];
    if build_dir.join("crates/arkswarm/Cargo.toml").is_file() {
        cargo_args.extend(["-p", "arkswarm"]);
    }

    let cargo_bin = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".cargo/bin/cargo"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("cargo"));

    let st = Command::new(&cargo_bin)
        .current_dir(&build_dir)
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("RUSTFLAGS", rustflags)
        .env("SCCACHE_BASEDIRS", &c.ark_dir)
        .args(&cargo_args)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("cargo build failed to start: {e}"))?;
    if !st.success() {
        return Err(format!("cargo build failed with {st}"));
    }

    Ok(target_dir.join("release"))
}

fn http_get_ok(listen: &str, path: &str, timeout: Duration) -> bool {
    let Ok(mut addrs) = listen.to_socket_addrs() else { return false };
    let Some(addr) = addrs.next() else { return false };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, timeout) else { return false };
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 64];
    let Ok(n) = s.read(&mut head) else { return false };
    let line = std::str::from_utf8(&head[..n]).unwrap_or("").lines().next().unwrap_or("");
    line.split_whitespace().nth(1).is_some_and(|code| code.starts_with('2'))
}

fn wait_panel_healthy(listen: &str, timeout: Duration) -> bool {
    let url = format!("http://{listen}/api/auth/info");
    let stall = timeout.as_secs().max(1).to_string();
    if let Ok(st) = Command::new("watch-run")
        .args(["wait", "--http", &url, "--stall", &stall, "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        return st.success();
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if http_get_ok(listen, "/api/auth/info", Duration::from_secs(2)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

/// Captures pre-cutover rollback snapshot (`rollback.json`) covering panel binary, map known-good
/// hashes, and pre-signed forward-rollback client payload.
pub fn capture_rollback_snapshot(
    releases_dir: &Path,
    bin_dir: &Path,
    client_dir: &Path,
    gate_dir: &Path,
    maps: &[String],
    manifest: &ReleaseManifest,
) -> Result<ReleaseRollback, String> {
    let rel_dir = release_dir(releases_dir, &manifest.release_sha);
    let prev_live = load_live_release(releases_dir).map(|p| p.release_sha);

    let live_ark = bin_dir.join("ark");
    let (panel_prev_path, panel_prev_sha256) = if live_ark.is_file() {
        let prev_copy = rel_dir.join("ark.prev");
        atomic_copy(&live_ark, &prev_copy)?;
        let _ = atomic_copy(&live_ark, &releases_dir.join("ark.prev"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&prev_copy, std::fs::Permissions::from_mode(0o755));
            let _ = std::fs::set_permissions(releases_dir.join("ark.prev"), std::fs::Permissions::from_mode(0o755));
        }
        let h = hash_file(&prev_copy).ok();
        (Some(prev_copy.display().to_string()), h)
    } else {
        (None, None)
    };

    let mut map_known_good = BTreeMap::new();
    for map in maps {
        if let Some(kg) = load_known_good_manifest(gate_dir, map) {
            map_known_good.insert(
                map.clone(),
                MapRollbackRef {
                    livemods_hash: kg.livemods_hash,
                    arkfix_hash: kg.arkfix_hash,
                },
            );
        }
    }

    let (prev_client_ver, prev_client_sha, _) = read_live_client_payload_meta(client_dir);
    let rb_dll_path = manifest
        .rollback_client_version
        .map(|v| rel_dir.join(format!("rollback-v{v}.dll")))
        .filter(|p| p.is_file())
        .map(|p| p.display().to_string());
    let rb_gz_path = manifest
        .rollback_client_version
        .map(|v| rel_dir.join(format!("rollback-v{v}.dll.gz")))
        .filter(|p| p.is_file())
        .map(|p| p.display().to_string());

    let rb = ReleaseRollback {
        release_sha: manifest.release_sha.clone(),
        previous_live_sha: prev_live,
        captured_at: now_unix(),
        panel_prev_path,
        panel_prev_sha256,
        map_known_good,
        previous_client_version: (prev_client_ver > 0).then_some(prev_client_ver),
        previous_client_sha256: prev_client_sha,
        rollback_client_version: manifest.rollback_client_version,
        rollback_client_manifest_json: manifest.rollback_client_manifest_json.clone(),
        rollback_client_dll_path: rb_dll_path,
        rollback_client_dll_gz_path: rb_gz_path,
    };
    write_json_atomic(&release_rollback_file(releases_dir, &manifest.release_sha), &rb)?;
    Ok(rb)
}

/// Atomically publishes a staged client payload (`v<N>.dll`, `v<N>.dll.gz`, `v<N>.json`, and
/// `payload-latest.json`), verifying the Ed25519 signature immediately prior to rename.
pub fn publish_client_payload_atomic(
    client_dir: &Path,
    dll_src: &Path,
    gz_src: Option<&Path>,
    manifest_json: &str,
    pubkey: &[u8; 32],
) -> Result<u64, String> {
    let dll_bytes = std::fs::read(dll_src).map_err(|e| format!("read {}: {e}", dll_src.display()))?;
    let dll_sha = sha256_bytes(&dll_bytes);
    let verified = verify_signed_manifest_json(
        manifest_json,
        pubkey,
        Some(&dll_sha),
        Some(dll_bytes.len() as u64),
        1,
    )?;

    let payloads_dir = client_dir.join("payloads");
    std::fs::create_dir_all(&payloads_dir).map_err(|e| format!("mkdir {}: {e}", payloads_dir.display()))?;

    let dst_dll = payloads_dir.join(format!("v{}.dll", verified.version));
    let dst_gz = payloads_dir.join(format!("v{}.dll.gz", verified.version));
    let dst_json = payloads_dir.join(format!("v{}.json", verified.version));
    let latest = client_dir.join(ark_contracts::paths::GLOBAL_PAYLOAD_NAME);

    atomic_copy(dll_src, &dst_dll)?;
    if let Some(gz_p) = gz_src
        && gz_p.is_file()
    {
        atomic_copy(gz_p, &dst_gz)?;
    } else {
        let gz = compress_gzip9(&dll_bytes)?;
        let tmp = dst_gz.with_extension(format!("gz.tmp.{}", std::process::id()));
        std::fs::write(&tmp, &gz).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &dst_gz).map_err(|e| format!("rename {}: {e}", dst_gz.display()))?;
    }
    atomic_write(&dst_json, manifest_json)?;
    // Atomic `mv` of payload-latest.json triggers <100 ms inotify broadcast across all 6 maps.
    atomic_write(&latest, manifest_json)?;
    Ok(verified.version)
}

/// Pure file-side atomic cutover for panel binary + client payload + `releases/live.json`.
/// Caller provides `restart_and_verify_panel` closure so unit tests can prove both happy-path
/// cutover and failure rollback (where `payload-latest.json` is NEVER touched if panel fails!).
pub fn cutover_panel_and_client(
    releases_dir: &Path,
    bin_dir: &Path,
    client_dir: &Path,
    manifest: &ReleaseManifest,
    rollback: &ReleaseRollback,
    pubkey: &[u8; 32],
    restart_and_verify_panel: impl FnOnce() -> Result<(), String>,
    rollback_panel_hook: impl FnOnce(),
) -> Result<(), String> {
    let rel_dir = release_dir(releases_dir, &manifest.release_sha);

    // 1. Swap panel binary (+ helper binaries) and verify health BEFORE publishing client manifest!
    if manifest.panel_sha256.is_some() {
        let staged_ark = rel_dir.join("ark");
        if !staged_ark.is_file() {
            return Err(format!("staged panel binary missing at {}", staged_ark.display()));
        }
        let dst_ark = bin_dir.join("ark");
        atomic_copy(&staged_ark, &dst_ark)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dst_ark, std::fs::Permissions::from_mode(0o755));
        }
        if rel_dir.join("liboffpc.so").is_file() {
            let _ = atomic_copy(&rel_dir.join("liboffpc.so"), &bin_dir.join("liboffpc.so"));
        }
        if rel_dir.join("arkswarm").is_file() {
            let dst_swarm = bin_dir.join("arkswarm");
            let _ = atomic_copy(&rel_dir.join("arkswarm"), &dst_swarm);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dst_swarm, std::fs::Permissions::from_mode(0o755));
            }
        }
        if let Err(e) = restart_and_verify_panel() {
            // Immediately restore previous panel binary; payload-latest.json was NEVER touched!
            if let Some(ref prev_p) = rollback.panel_prev_path {
                let _ = atomic_copy(Path::new(prev_p), &dst_ark);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dst_ark, std::fs::Permissions::from_mode(0o755));
                }
            }
            rollback_panel_hook();
            return Err(format!("panel cutover failed health check ({e}); restored previous panel binary"));
        }
    }

    // 2. Publish client payload atomically (<5 ms).
    if let Some(ref client_json) = manifest.client_manifest_json {
        let dll_src = rel_dir.join("ark_payload.dll");
        let gz_src = rel_dir.join("ark_payload.dll.gz");
        publish_client_payload_atomic(
            client_dir,
            &dll_src,
            gz_src.is_file().then_some(gz_src.as_path()),
            client_json,
            pubkey,
        )?;
    }

    // 3. Atomically update `/srv/ark/releases/live.json` (+ legacy `current.json` for web UI).
    let live_ptr = LiveReleasePointer {
        release_sha: manifest.release_sha.clone(),
        full_sha: manifest.full_sha.clone(),
        previous_live_sha: rollback.previous_live_sha.clone(),
        activated_at: now_unix(),
        panel_sha256: manifest.panel_sha256.clone(),
        arkfix_sha256: manifest.arkfix_sha256.clone(),
        livemods_sha256: manifest.livemods_sha256.clone(),
        client_version: manifest.client_version,
        client_sha256: manifest.client_sha256.clone(),
    };
    write_json_atomic(&release_live_file(releases_dir), &live_ptr)?;
    let legacy_cur = json!({
        "sha": manifest.release_sha,
        "full_sha": manifest.full_sha,
        "subject": manifest.subject,
        "deployed_at": stamp(),
        "sha256": manifest.panel_sha256.as_deref().unwrap_or(""),
    });
    let _ = write_json_atomic(&releases_dir.join("current.json"), &legacy_cur);
    Ok(())
}

/// Pure file-side atomic rollback for panel binary + forward-rollback client payload + `live.json`.
pub fn rollback_panel_and_client(
    releases_dir: &Path,
    bin_dir: &Path,
    client_dir: &Path,
    from_sha: &str,
    to_sha: Option<&str>,
    pubkey: &[u8; 32],
    restart_and_verify_panel: impl FnOnce() -> Result<(), String>,
) -> Result<Option<u64>, String> {
    let rb: ReleaseRollback = read_typed_json(&release_rollback_file(releases_dir, from_sha))
        .unwrap_or_else(|_| ReleaseRollback {
            release_sha: from_sha.to_string(),
            previous_live_sha: to_sha.map(String::from),
            ..Default::default()
        });

    let target_sha = to_sha
        .map(String::from)
        .or_else(|| rb.previous_live_sha.clone());

    // 1. Restore panel binary from target release or rollback snapshot.
    let panel_src = target_sha
        .as_deref()
        .map(|s| release_dir(releases_dir, s).join("ark"))
        .filter(|p| p.is_file())
        .or_else(|| rb.panel_prev_path.as_ref().map(PathBuf::from).filter(|p| p.is_file()))
        .or_else(|| {
            let p = releases_dir.join("ark.prev");
            p.is_file().then_some(p)
        });
    if let Some(src) = panel_src {
        let dst = bin_dir.join("ark");
        atomic_copy(&src, &dst)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755));
        }
        restart_and_verify_panel()?;
    }

    // 2. Publish pre-signed forward-rollback client payload `v(N+1)` carrying `v(N-1)` bytes!
    let mut rolled_client_ver = None;
    if let (Some(rb_json), Some(rb_dll)) = (&rb.rollback_client_manifest_json, &rb.rollback_client_dll_path) {
        let dll_p = Path::new(rb_dll);
        if dll_p.is_file() {
            let gz_p = rb.rollback_client_dll_gz_path.as_deref().map(Path::new);
            let ver = publish_client_payload_atomic(client_dir, dll_p, gz_p, rb_json, pubkey)?;
            rolled_client_ver = Some(ver);
        }
    }

    // 3. Update `releases/live.json` to target release (or remove if rolling back initial release).
    if let Some(ref tgt) = target_sha {
        let prev_manifest = load_release_manifest(releases_dir, tgt).ok();
        let ptr = LiveReleasePointer {
            release_sha: tgt.clone(),
            full_sha: prev_manifest
                .as_ref()
                .map(|m| m.full_sha.clone())
                .unwrap_or_else(|| tgt.clone()),
            previous_live_sha: prev_manifest.as_ref().and_then(|m| m.prev_sha.clone()),
            activated_at: now_unix(),
            panel_sha256: prev_manifest.as_ref().and_then(|m| m.panel_sha256.clone()).or(rb.panel_prev_sha256.clone()),
            arkfix_sha256: prev_manifest.as_ref().and_then(|m| m.arkfix_sha256.clone()),
            livemods_sha256: prev_manifest.as_ref().and_then(|m| m.livemods_sha256.clone()),
            client_version: rolled_client_ver.or(rb.previous_client_version),
            client_sha256: rb.previous_client_sha256.clone(),
        };
        write_json_atomic(&release_live_file(releases_dir), &ptr)?;
    }

    // 4. Transition rolled-back release's state.json -> RolledBack.
    if let Ok(mut st) = load_release_state(releases_dir, from_sha) {
        let _ = st.transition_to(ReleasePhase::RolledBack, now_unix_ms());
        let _ = save_release_state(releases_dir, &st);
        append_release_event(releases_dir, from_sha, ReleasePhase::RolledBack, "atomic rollback complete");
    }

    Ok(rolled_client_ver)
}

fn rollback_maps_parallel(c: &Config, maps: &[String], by: &str) {
    std::thread::scope(|s| {
        let handles: Vec<_> = maps
            .iter()
            .map(|m| s.spawn(move || rollback_map(c, m, by)))
            .collect();
        for h in handles {
            let _ = h.join();
        }
    });
}

fn execute_release(
    c: &Config,
    sha: &str,
    stage_map: &str,
    client_mode: &str,
    skip_build: bool,
) -> Result<(), String> {
    let releases_dir = c.releases_dir();
    let pubkey = resolve_signing_pubkey(c)?;
    let by = default_actor();
    let mut manifest = load_release_manifest(&releases_dir, sha)?;
    let mut state = load_release_state(&releases_dir, sha)?;
    let rel_dir = release_dir(&releases_dir, sha);

    let fail_and_err = |state: &mut ReleaseState, msg: String| -> Result<(), String> {
        state.fail(msg.clone(), now_unix_ms());
        let _ = save_release_state(&releases_dir, state);
        append_release_event(&releases_dir, sha, ReleasePhase::Failed, &msg);
        Err(msg)
    };

    // Phase 1: Build if requested / missing artifacts (0 live mutations).
    let needs_build = !skip_build
        && manifest.panel_sha256.is_none()
        && manifest.arkfix_sha256.is_none()
        && manifest.livemods_sha256.is_none();
    if needs_build {
        let t0 = Instant::now();
        state.transition_to(ReleasePhase::Building, now_unix_ms())?;
        save_release_state(&releases_dir, &state)?;
        append_release_event(&releases_dir, sha, ReleasePhase::Building, "building release artifacts");
        match build_release_artifacts_on_vps(c, sha) {
            Ok(out_dir) => {
                for (bin_name, slot) in [
                    ("ark", &mut manifest.panel_sha256),
                    ("libarkfix.so", &mut manifest.arkfix_sha256),
                    ("liblivemods.so", &mut manifest.livemods_sha256),
                    ("liboffpc.so", &mut manifest.offpc_sha256),
                    ("arkswarm", &mut manifest.arkswarm_sha256),
                ] {
                    let src = out_dir.join(bin_name);
                    if src.is_file() {
                        let dst = rel_dir.join(bin_name);
                        atomic_copy(&src, &dst)?;
                        *slot = Some(hash_file(&dst)?);
                    }
                }
                state.artifact_hashes = manifest.artifact_hashes();
                write_json_atomic(&release_manifest_file(&releases_dir, sha), &manifest)?;
                save_release_state(&releases_dir, &state)?;
                append_release_timing(
                    &releases_dir,
                    sha,
                    &ReleaseTimingEvent {
                        run: sha.into(),
                        stage: "building".into(),
                        ms: t0.elapsed().as_millis() as u64,
                        items: state.artifact_hashes.len() as u64,
                        detail: "parallel release build".into(),
                        ..Default::default()
                    },
                );
            }
            Err(e) => return fail_and_err(&mut state, format!("build failed: {e}")),
        }
    }

    // Verify client manifest signature up front (before touching any live map).
    if manifest.client_sha256.is_some() {
        let Some(ref raw_json) = manifest.client_manifest_json else {
            return fail_and_err(&mut state, "client DLL staged but missing Ed25519 signed manifest (pass --sig to `ark release start`)".into());
        };
        if let Err(e) = verify_signed_manifest_json(
            raw_json,
            &pubkey,
            manifest.client_sha256.as_deref(),
            manifest.client_size,
            1,
        ) {
            return fail_and_err(&mut state, format!("client signature check failed: {e}"));
        }
    }

    // Phase 2: Stage & Gate on resident stage-theisland (0 live mutations!).
    if manifest.has_server_libs() {
        let t0 = Instant::now();
        state.transition_to(ReleasePhase::Staging, now_unix_ms())?;
        save_release_state(&releases_dir, &state)?;
        append_release_event(&releases_dir, sha, ReleasePhase::Staging, "staging server libraries");

        let lm_path = rel_dir.join("liblivemods.so");
        let af_path = rel_dir.join("libarkfix.so");
        let lm_s = lm_path.display().to_string();
        let af_s = af_path.display().to_string();
        let stage_res = if lm_path.is_file() && af_path.is_file() {
            cmd_stage(
                c,
                &[
                    "all",
                    "--livemods",
                    &lm_s,
                    "--arkfix",
                    &af_s,
                    "--map",
                    stage_map,
                    "--client-mode",
                    client_mode,
                    "--by",
                    &by,
                ],
            )
        } else if lm_path.is_file() {
            cmd_stage(
                c,
                &["livemods", &lm_s, "--map", stage_map, "--client-mode", client_mode, "--by", &by],
            )
        } else {
            cmd_stage(
                c,
                &["arkfix", &af_s, "--map", stage_map, "--client-mode", client_mode, "--by", &by],
            )
        };
        if let Err(e) = stage_res {
            return fail_and_err(&mut state, format!("staging failed (0 live mutations): {e}"));
        }
        append_release_timing(
            &releases_dir,
            sha,
            &ReleaseTimingEvent {
                run: sha.into(),
                stage: "staging".into(),
                ms: t0.elapsed().as_millis() as u64,
                items: 2,
                detail: format!("map={stage_map} client_mode={client_mode}"),
                ..Default::default()
            },
        );
    }

    // Capture pre-cutover rollback snapshot for all running maps + panel + client.
    let running_maps: Vec<String> = c
        .cluster_maps()
        .into_iter()
        .map(|m| m.map)
        .filter(|m| unit_active_sync(&c.unit(m)))
        .collect();
    for map in &running_maps {
        let _ = snapshot_known_good(&c.gate_dir(), &c.map_dir(map), map, &c.mods, false);
    }
    let rollback_snap = capture_rollback_snapshot(
        &releases_dir,
        &c.ark_dir.join("bin"),
        &c.ark_dir.join("client"),
        &c.gate_dir(),
        &running_maps,
        &manifest,
    )?;

    // Phase 3a & 3b: Canary + remaining cluster maps via one unified promote pass
    // (cmd_promote automatically picks an empty running map as canary even when players are on
    // TheIsland, saves populated maps, and hot-swaps all remaining maps in parallel).
    let mut touched_maps: Vec<String> = Vec::new();
    if manifest.has_server_libs() && !running_maps.is_empty() {
        let lm_path = rel_dir.join("liblivemods.so");
        let af_path = rel_dir.join("libarkfix.so");
        let lm_s = lm_path.display().to_string();
        let af_s = af_path.display().to_string();

        let promote_all_running = |maps_csv: &str| -> Result<(), String> {
            if lm_path.is_file() && af_path.is_file() {
                cmd_promote(
                    c,
                    &["all", "--livemods", &lm_s, "--arkfix", &af_s, "--maps", maps_csv, "--by", &by],
                )
            } else if lm_path.is_file() {
                cmd_promote(c, &["livemods", &lm_s, "--maps", maps_csv, "--by", &by])
            } else {
                cmd_promote(c, &["arkfix", &af_s, "--maps", maps_csv, "--by", &by])
            }
        };

        let t_cluster = Instant::now();
        state.transition_to(ReleasePhase::PromotingCanary, now_unix_ms())?;
        save_release_state(&releases_dir, &state)?;
        let csv = running_maps.join(",");
        append_release_event(
            &releases_dir,
            sha,
            ReleasePhase::PromotingCanary,
            &format!("promoting cluster ({} map(s), auto-selecting empty canary)", running_maps.len()),
        );
        if let Err(e) = promote_all_running(&csv) {
            let _ = state.transition_to(ReleasePhase::RolledBack, now_unix_ms());
            state.error = Some(format!("cluster promote failed (panel & clients untouched): {e}"));
            let _ = save_release_state(&releases_dir, &state);
            append_release_event(&releases_dir, sha, ReleasePhase::RolledBack, "cluster promote halted");
            return Err(state.error.clone().unwrap());
        }
        state.transition_to(ReleasePhase::PromotingCluster, now_unix_ms())?;
        save_release_state(&releases_dir, &state)?;
        touched_maps.extend(running_maps.iter().cloned());
        append_release_timing(
            &releases_dir,
            sha,
            &ReleaseTimingEvent {
                run: sha.into(),
                stage: "promoting_cluster".into(),
                ms: t_cluster.elapsed().as_millis() as u64,
                items: running_maps.len() as u64,
                detail: csv,
                ..Default::default()
            },
        );
    }

    // Phase 3c: Atomic cutover of panel binary + client payload + live.json.
    let t_cut = Instant::now();
    state.transition_to(ReleasePhase::CuttingOver, now_unix_ms())?;
    save_release_state(&releases_dir, &state)?;
    append_release_event(&releases_dir, sha, ReleasePhase::CuttingOver, "cutting over panel & client payload");

    let listen = c.listen.clone();
    let cut_res = cutover_panel_and_client(
        &releases_dir,
        &c.ark_dir.join("bin"),
        &c.ark_dir.join("client"),
        &manifest,
        &rollback_snap,
        &pubkey,
        || {
            let st = Command::new("systemctl")
                .args(["restart", "ark-panel"])
                .stdin(Stdio::null())
                .status()
                .map_err(|e| format!("systemctl restart ark-panel: {e}"))?;
            if !st.success() {
                return Err(format!("systemctl restart ark-panel exited {st}"));
            }
            if !wait_panel_healthy(&listen, Duration::from_secs(10)) {
                return Err("ark-panel failed /api/auth/info health check".into());
            }
            Ok(())
        },
        || {
            let _ = Command::new("systemctl")
                .args(["restart", "ark-panel"])
                .stdin(Stdio::null())
                .status();
        },
    );
    if let Err(e) = cut_res {
        if !touched_maps.is_empty() {
            rollback_maps_parallel(c, &touched_maps, &by);
        }
        let _ = state.transition_to(ReleasePhase::RolledBack, now_unix_ms());
        state.error = Some(e.clone());
        let _ = save_release_state(&releases_dir, &state);
        append_release_event(&releases_dir, sha, ReleasePhase::RolledBack, &e);
        return Err(e);
    }

    // Update shared bin/*.so baseline for future fresh map boots.
    if rel_dir.join("libarkfix.so").is_file() {
        let _ = atomic_copy(&rel_dir.join("libarkfix.so"), &c.ark_dir.join("bin/libarkfix.so"));
    }
    if rel_dir.join("liblivemods.so").is_file() {
        let _ = atomic_copy(&rel_dir.join("liblivemods.so"), &c.ark_dir.join("bin/liblivemods.so"));
    }

    append_release_timing(
        &releases_dir,
        sha,
        &ReleaseTimingEvent {
            run: sha.into(),
            stage: "cutting_over".into(),
            ms: t_cut.elapsed().as_millis() as u64,
            items: 1,
            detail: "panel + client manifest + live.json".into(),
            ..Default::default()
        },
    );

    state.transition_to(ReleasePhase::Live, now_unix_ms())?;
    save_release_state(&releases_dir, &state)?;
    append_release_event(
        &releases_dir,
        sha,
        ReleasePhase::Live,
        &format!("release {sha} LIVE in {} ms", state.total_elapsed_ms()),
    );
    record_live_change(
        c,
        &by,
        "cluster",
        "atomic_release",
        &format!("release {sha}: {}", manifest.subject),
        manifest.panel_sha256.as_deref().unwrap_or(sha),
        "live",
        &format!("total={}ms maps={}", state.total_elapsed_ms(), touched_maps.len()),
    );
    println!(
        "[release] {sha} is LIVE in {} ms (phases: {:?})",
        state.total_elapsed_ms(),
        state.phase_elapsed_ms
    );
    Ok(())
}

fn watch_release(releases_dir: &Path, sha: &str, timeout: Duration) -> Result<(), String> {
    let dir = release_dir(releases_dir, sha);
    if !dir.is_dir() {
        return Err(format!("no release directory for '{sha}' at {}", dir.display()));
    }
    let start = Instant::now();
    let deadline = start + timeout;
    let watch = DirWatch::open(&dir);
    let mut last_phase: Option<ReleasePhase> = None;

    loop {
        if let Ok(st) = load_release_state(releases_dir, sha) {
            if last_phase != Some(st.phase) {
                println!(
                    "[release {sha}] phase={} elapsed={}ms{}",
                    st.phase.as_str(),
                    st.total_elapsed_ms(),
                    st.error
                        .as_deref()
                        .map(|e| format!(" error={e}"))
                        .unwrap_or_default()
                );
                last_phase = Some(st.phase);
            }
            match st.phase {
                ReleasePhase::Live => {
                    println!("[release {sha}] COMPLETE (live in {} ms)", st.total_elapsed_ms());
                    return Ok(());
                }
                ReleasePhase::Failed => {
                    return Err(format!(
                        "release {sha} FAILED: {}",
                        st.error.as_deref().unwrap_or("unknown error")
                    ));
                }
                ReleasePhase::RolledBack => {
                    return Err(format!(
                        "release {sha} ROLLED BACK: {}",
                        st.error.as_deref().unwrap_or("rolled back")
                    ));
                }
                _ => {}
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(format!("timed out after {} s watching release '{sha}'", timeout.as_secs()));
        }
        if let Some(ref w) = watch {
            let names = w.poll_names(rem.min(Duration::from_secs(2)));
            let _ = names.iter().any(|n| n == RELEASE_STATE_JSON || n == RELEASE_EVENTS_JSONL);
        } else {
            return Err("inotify unavailable for `ark release watch`".into());
        }
    }
}

pub fn cmd_release(c: &Config, args: &[&str]) -> Result<(), String> {
    let releases_dir = c.releases_dir();
    match args {
        ["prepare", rest @ ..] => {
            let mut opts = PrepareOptions::default();
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--sha" if i + 1 < rest.len() => {
                        opts.sha = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--full-sha" if i + 1 < rest.len() => {
                        opts.full_sha = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--subject" if i + 1 < rest.len() => {
                        opts.subject = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--artifacts-dir" if i + 1 < rest.len() => {
                        opts.artifacts_dir = Some(PathBuf::from(rest[i + 1]));
                        i += 2;
                    }
                    "--client-dll" if i + 1 < rest.len() => {
                        opts.client_dll = Some(PathBuf::from(rest[i + 1]));
                        i += 2;
                    }
                    "--client-manifest" if i + 1 < rest.len() => {
                        opts.client_manifest = Some(PathBuf::from(rest[i + 1]));
                        i += 2;
                    }
                    "--rollback-manifest" if i + 1 < rest.len() => {
                        opts.rollback_manifest = Some(PathBuf::from(rest[i + 1]));
                        i += 2;
                    }
                    "--note" if i + 1 < rest.len() => {
                        opts.note = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--build" => {
                        opts.do_build = true;
                        i += 1;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark release prepare'")),
                }
            }
            if opts.sha.is_empty() {
                return Err("missing --sha <sha> for 'ark release prepare'".into());
            }
            if opts.do_build && opts.artifacts_dir.is_none() {
                let out = build_release_artifacts_on_vps(c, &opts.sha)?;
                opts.artifacts_dir = Some(out);
            }
            let pubkey = resolve_signing_pubkey(c)?;
            let (manifest, state) =
                prepare_release_in(&releases_dir, &c.ark_dir.join("client"), &pubkey, &opts)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "manifest": manifest,
                        "state": state,
                    }))
                    .unwrap()
                );
            } else {
                println!(
                    "[release] prepared {} ({} artifact(s)) at {}",
                    manifest.release_sha,
                    state.artifact_hashes.len(),
                    release_dir(&releases_dir, &manifest.release_sha).display()
                );
                if let Some(ref ch) = manifest.signing_challenge {
                    println!(
                        "  signing challenge ready for client v{} (sha256 {})",
                        ch.version,
                        short_hash(&ch.sha256)
                    );
                }
                if let Some(ref rb) = manifest.rollback_signing_challenge {
                    println!(
                        "  forward-rollback challenge ready for client v{} (sha256 {})",
                        rb.version,
                        short_hash(&rb.sha256)
                    );
                }
            }
            Ok(())
        }
        ["start", rest @ ..] => {
            let mut sha = String::new();
            let mut sig: Option<String> = None;
            let mut rollback_sig: Option<String> = None;
            let mut stage_map = "TheIsland".to_string();
            let mut client_mode = "swarm".to_string();
            let mut skip_build = false;
            let mut foreground = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--sha" if i + 1 < rest.len() => {
                        sha = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--sig" if i + 1 < rest.len() => {
                        sig = Some(rest[i + 1].to_string());
                        i += 2;
                    }
                    "--rollback-sig" if i + 1 < rest.len() => {
                        rollback_sig = Some(rest[i + 1].to_string());
                        i += 2;
                    }
                    "--map" if i + 1 < rest.len() => {
                        stage_map = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--client-mode" if i + 1 < rest.len() => {
                        client_mode = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--skip-build" => {
                        skip_build = true;
                        i += 1;
                    }
                    "--foreground" => {
                        foreground = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark release start'")),
                }
            }
            if !valid_release_sha(&sha) {
                return Err(format!("invalid or missing --sha '{sha}'"));
            }
            let pubkey = resolve_signing_pubkey(c)?;
            if sig.is_some() || rollback_sig.is_some() {
                apply_release_signatures(
                    &releases_dir,
                    &sha,
                    &pubkey,
                    sig.as_deref(),
                    rollback_sig.as_deref(),
                )?;
            }
            let short = &sha[..sha.len().min(12)];
            let unit = format!("ark-release-{short}.service");
            let mut st = load_release_state(&releases_dir, &sha)?;
            st.active_unit = Some(unit.clone());
            st.updated_at_ms = now_unix_ms();
            save_release_state(&releases_dir, &st)?;

            if foreground {
                return execute_release(c, &sha, &stage_map, &client_mode, skip_build);
            }

            let exe = std::env::current_exe().unwrap_or_else(|_| c.ark_dir.join("bin/ark"));
            let mut cmd = crate::testmap::user_systemd_cmd("systemd-run");
            cmd.args([
                "--collect",
                &format!("--unit={unit}"),
                &format!("--description=ARK atomic release {sha}"),
            ])
            .arg(&exe)
            .args([
                "release",
                "execute",
                "--sha",
                &sha,
                "--map",
                &stage_map,
                "--client-mode",
                &client_mode,
            ]);
            if skip_build {
                cmd.arg("--skip-build");
            }
            let out = cmd
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("failed to launch durable systemd unit {unit}: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "systemd-run failed for {unit}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            println!("[release] started durable unit {unit} for {sha} (survives SSH disconnect)");
            println!("  follow live: ark release watch --sha {sha}");
            Ok(())
        }
        ["execute", rest @ ..] => {
            let mut sha = String::new();
            let mut stage_map = "TheIsland".to_string();
            let mut client_mode = "swarm".to_string();
            let mut skip_build = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--sha" if i + 1 < rest.len() => {
                        sha = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--map" if i + 1 < rest.len() => {
                        stage_map = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--client-mode" if i + 1 < rest.len() => {
                        client_mode = rest[i + 1].to_string();
                        i += 2;
                    }
                    "--skip-build" => {
                        skip_build = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark release execute'")),
                }
            }
            if !valid_release_sha(&sha) {
                return Err(format!("invalid or missing --sha '{sha}'"));
            }
            execute_release(c, &sha, &stage_map, &client_mode, skip_build)
        }
        ["status", rest @ ..] => {
            let mut sha: Option<String> = None;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--sha" if i + 1 < rest.len() => {
                        sha = Some(rest[i + 1].to_string());
                        i += 2;
                    }
                    "--json" => {
                        as_json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark release status'")),
                }
            }
            let sha = match sha {
                Some(s) => s,
                None => resolve_latest_release_sha(&releases_dir)?,
            };
            let st = load_release_state(&releases_dir, &sha)?;
            let live = load_live_release(&releases_dir);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "state": st, "live": live })).unwrap()
                );
            } else {
                println!(
                    "release {}: phase={} total={}ms unit={} prev={}",
                    st.release_sha,
                    st.phase.as_str(),
                    st.total_elapsed_ms(),
                    st.active_unit.as_deref().unwrap_or("-"),
                    st.previous_live_sha.as_deref().unwrap_or("-")
                );
                if let Some(ref e) = st.error {
                    println!("  error: {e}");
                }
                for (phase, ms) in &st.phase_elapsed_ms {
                    println!("  phase {:<18} {:>6} ms", phase, ms);
                }
                for (comp, h) in &st.artifact_hashes {
                    println!("  artifact {:<15} {}", comp, short_hash(h));
                }
            }
            Ok(())
        }
        ["watch", rest @ ..] => {
            let mut sha: Option<String> = None;
            let mut timeout_s: u64 = 180;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--sha" if i + 1 < rest.len() => {
                        sha = Some(rest[i + 1].to_string());
                        i += 2;
                    }
                    "--timeout" if i + 1 < rest.len() => {
                        timeout_s = rest[i + 1].parse().map_err(|_| "invalid --timeout seconds")?;
                        i += 2;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark release watch'")),
                }
            }
            let sha = match sha {
                Some(s) => s,
                None => resolve_latest_release_sha(&releases_dir)?,
            };
            watch_release(&releases_dir, &sha, Duration::from_secs(timeout_s))
        }
        ["rollback", rest @ ..] => {
            let mut to_sha: Option<String> = None;
            let mut from_sha: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--to" if i + 1 < rest.len() => {
                        to_sha = Some(rest[i + 1].to_string());
                        i += 2;
                    }
                    "--from" if i + 1 < rest.len() => {
                        from_sha = Some(rest[i + 1].to_string());
                        i += 2;
                    }
                    other => return Err(format!("unknown option '{other}' for 'ark release rollback'")),
                }
            }
            let t0 = Instant::now();
            let by = default_actor();
            let from = match from_sha {
                Some(s) => s,
                None => resolve_latest_release_sha(&releases_dir)?,
            };
            let running_maps: Vec<String> = c
                .cluster_maps()
                .into_iter()
                .map(|m| m.map)
                .filter(|m| unit_active_sync(&c.unit(m)))
                .collect();
            if !running_maps.is_empty() {
                rollback_maps_parallel(c, &running_maps, &by);
            }
            let pubkey = resolve_signing_pubkey(c)?;
            let listen = c.listen.clone();
            let client_ver = rollback_panel_and_client(
                &releases_dir,
                &c.ark_dir.join("bin"),
                &c.ark_dir.join("client"),
                &from,
                to_sha.as_deref(),
                &pubkey,
                || {
                    let st = Command::new("systemctl")
                        .args(["restart", "ark-panel"])
                        .stdin(Stdio::null())
                        .status()
                        .map_err(|e| e.to_string())?;
                    if !st.success() {
                        return rollback_web(c, &by);
                    }
                    if !wait_panel_healthy(&listen, Duration::from_secs(10)) {
                        return Err("ark-panel unhealthy after rollback".into());
                    }
                    Ok(())
                },
            )?;
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            record_live_change(
                c,
                &by,
                "cluster",
                "atomic_rollback",
                &format!("rollback release {from} -> {}", to_sha.as_deref().unwrap_or("previous")),
                &from,
                "rolled_back",
                &format!("maps={} client_v={:?} elapsed={}ms", running_maps.len(), client_ver, elapsed_ms),
            );
            println!(
                "[release] atomic rollback complete in {elapsed_ms} ms (maps={}, client_forward_v={:?})",
                running_maps.len(),
                client_ver
            );
            Ok(())
        }
        _ => Err(RELEASE_USAGE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ark-release-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sign_challenge(sk: &SigningKey, ch: &SigningChallenge) -> String {
        let sig = sk.sign(ch.canonical.as_bytes());
        ark_contracts::sha256::hex_lower(&sig.to_bytes())
    }

    #[test]
    fn prepare_verifies_hashes_generates_gzip9_and_enforces_ed25519_signatures() {
        let root = tmp_root("prepare");
        let releases = root.join("releases");
        let client = root.join("client");
        let adir = root.join("artifacts");
        std::fs::create_dir_all(client.join("payloads")).unwrap();
        std::fs::create_dir_all(&adir).unwrap();

        let sk = SigningKey::from_bytes(&[42u8; 32]);
        let pk = sk.verifying_key().to_bytes();

        // Seed existing live client payload v8 so forward-rollback v10 challenge is generated automatically.
        let v8_bytes = b"MZ-known-good-payload-v8-bytes".repeat(64);
        let v8_sha = sha256_bytes(&v8_bytes);
        std::fs::write(client.join("payloads/v8.dll"), &v8_bytes).unwrap();
        let v8_ch = SigningChallenge::new(8, &v8_sha, v8_bytes.len() as u64, 1, 1, 100, "v8").unwrap();
        let v8_json = v8_ch.to_signed_manifest_json(&sign_challenge(&sk, &v8_ch));
        std::fs::write(client.join("payload-latest.json"), &v8_json).unwrap();

        // New release artifacts.
        std::fs::write(adir.join("ark"), b"ELF-panel-v9").unwrap();
        std::fs::write(adir.join("libarkfix.so"), b"ELF-arkfix-v9").unwrap();
        std::fs::write(adir.join("liblivemods.so"), b"ELF-livemods-v9").unwrap();
        let v9_bytes = b"MZ-new-payload-v9-bytes-compressible-payload".repeat(100);
        std::fs::write(adir.join("ark_payload.dll"), &v9_bytes).unwrap();

        // 1. Challenge-sign prepare (unsigned -> emits v9 + rollback v10 challenges).
        let (manifest, state) = prepare_release_in(
            &releases,
            &client,
            &pk,
            &PrepareOptions {
                sha: "239058a".into(),
                full_sha: "980f8d90000000000000".into(),
                subject: "atomic v9".into(),
                artifacts_dir: Some(adir.clone()),
                note: "v9 ship".into(),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(state.phase, ReleasePhase::Prepared);
        assert_eq!(manifest.client_version, Some(9));
        assert_eq!(manifest.rollback_client_version, Some(10));
        assert!(release_dir(&releases, "239058a").join("ark_payload.dll.gz").is_file());
        assert!(manifest.client_gzip_size.unwrap() < manifest.client_size.unwrap());
        let ch_v9 = manifest.signing_challenge.as_ref().unwrap();
        let ch_rb = manifest.rollback_signing_challenge.as_ref().unwrap();
        assert_eq!(ch_v9.version, 9);
        assert_eq!(ch_rb.version, 10);
        assert_eq!(ch_rb.sha256, v8_sha);

        // 2. Reject forged signature from a different key.
        let bad_sk = SigningKey::from_bytes(&[99u8; 32]);
        let bad_sig = sign_challenge(&bad_sk, ch_v9);
        assert!(
            apply_release_signatures(&releases, "239058a", &pk, Some(&bad_sig), None)
                .unwrap_err()
                .contains("FAILED")
        );

        // 3. Accept valid PC signatures for both v9 and forward-rollback v10.
        let sig_v9 = sign_challenge(&sk, ch_v9);
        let sig_rb = sign_challenge(&sk, ch_rb);
        let updated = apply_release_signatures(&releases, "239058a", &pk, Some(&sig_v9), Some(&sig_rb)).unwrap();
        assert!(updated.client_manifest_json.is_some());
        assert!(updated.rollback_client_manifest_json.is_some());
        assert!(release_dir(&releases, "239058a").join("payload-v9.json").is_file());
        assert!(release_dir(&releases, "239058a").join("rollback-payload.json").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_panel_cutover_restores_prev_binary_and_leaves_live_client_untouched() {
        let root = tmp_root("failcut");
        let releases = root.join("releases");
        let bin = root.join("bin");
        let client = root.join("client");
        let gate = root.join("gate");
        let adir = root.join("artifacts");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(client.join("payloads")).unwrap();
        std::fs::create_dir_all(&adir).unwrap();

        let sk = SigningKey::from_bytes(&[11u8; 32]);
        let pk = sk.verifying_key().to_bytes();

        // Existing live state: panel v8 + client v8.
        std::fs::write(bin.join("ark"), b"PANEL-V8-GOOD").unwrap();
        let v8_bytes = b"PAYLOAD-V8-GOOD".repeat(32);
        let v8_sha = sha256_bytes(&v8_bytes);
        std::fs::write(client.join("payloads/v8.dll"), &v8_bytes).unwrap();
        let v8_ch = SigningChallenge::new(8, &v8_sha, v8_bytes.len() as u64, 1, 1, 100, "v8").unwrap();
        let v8_json = v8_ch.to_signed_manifest_json(&sign_challenge(&sk, &v8_ch));
        std::fs::write(client.join("payload-latest.json"), &v8_json).unwrap();

        // Prepare release v9.
        std::fs::write(adir.join("ark"), b"PANEL-V9-BROKEN").unwrap();
        let v9_bytes = b"PAYLOAD-V9-NEW".repeat(32);
        std::fs::write(adir.join("ark_payload.dll"), &v9_bytes).unwrap();
        let (m0, _) = prepare_release_in(
            &releases,
            &client,
            &pk,
            &PrepareOptions {
                sha: "bad9999".into(),
                artifacts_dir: Some(adir),
                ..Default::default()
            },
        )
        .unwrap();
        let sig9 = sign_challenge(&sk, m0.signing_challenge.as_ref().unwrap());
        let sig10 = sign_challenge(&sk, m0.rollback_signing_challenge.as_ref().unwrap());
        let manifest = apply_release_signatures(&releases, "bad9999", &pk, Some(&sig9), Some(&sig10)).unwrap();
        let rb = capture_rollback_snapshot(&releases, &bin, &client, &gate, &[], &manifest).unwrap();

        let mut rolled_hook_called = false;
        let err = cutover_panel_and_client(
            &releases,
            &bin,
            &client,
            &manifest,
            &rb,
            &pk,
            || Err("HTTP 500 on /api/auth/info".into()),
            || rolled_hook_called = true,
        )
        .unwrap_err();
        assert!(err.contains("restored previous panel"), "{err}");
        assert!(rolled_hook_called);
        // Live panel restored to V8, live client STILL on V8, and live.json NOT written!
        assert_eq!(std::fs::read(bin.join("ark")).unwrap(), b"PANEL-V8-GOOD");
        assert_eq!(std::fs::read_to_string(client.join("payload-latest.json")).unwrap(), v8_json);
        assert!(load_live_release(&releases).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn atomic_cutover_and_forward_rollback_v_n_plus_1_work_offline() {
        let root = tmp_root("cutrb");
        let releases = root.join("releases");
        let bin = root.join("bin");
        let client = root.join("client");
        let gate = root.join("gate");
        let adir = root.join("artifacts");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(client.join("payloads")).unwrap();
        std::fs::create_dir_all(&adir).unwrap();

        let sk = SigningKey::from_bytes(&[77u8; 32]);
        let pk = sk.verifying_key().to_bytes();

        // Previous live pointer: release aaaa1111 with panel v8 + client v8.
        std::fs::write(bin.join("ark"), b"PANEL-V8").unwrap();
        let v8_bytes = b"PAYLOAD-V8-KNOWN-GOOD".repeat(32);
        let v8_sha = sha256_bytes(&v8_bytes);
        std::fs::write(client.join("payloads/v8.dll"), &v8_bytes).unwrap();
        let v8_ch = SigningChallenge::new(8, &v8_sha, v8_bytes.len() as u64, 1, 1, 100, "v8").unwrap();
        let v8_json = v8_ch.to_signed_manifest_json(&sign_challenge(&sk, &v8_ch));
        std::fs::write(client.join("payload-latest.json"), &v8_json).unwrap();
        write_json_atomic(
            &release_live_file(&releases),
            &LiveReleasePointer {
                release_sha: "aaaa1111".into(),
                full_sha: "aaaa1111".into(),
                previous_live_sha: None,
                activated_at: 100,
                client_version: Some(8),
                client_sha256: Some(v8_sha.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        // Prepare + sign + cut over release bbbb2222 (v9 + pre-signed forward-rollback v10 carrying v8 bytes).
        std::fs::write(adir.join("ark"), b"PANEL-V9").unwrap();
        let v9_bytes = b"PAYLOAD-V9-NEW".repeat(32);
        let v9_sha = sha256_bytes(&v9_bytes);
        std::fs::write(adir.join("ark_payload.dll"), &v9_bytes).unwrap();
        let (m0, mut st) = prepare_release_in(
            &releases,
            &client,
            &pk,
            &PrepareOptions {
                sha: "bbbb2222".into(),
                artifacts_dir: Some(adir),
                ..Default::default()
            },
        )
        .unwrap();
        let sig9 = sign_challenge(&sk, m0.signing_challenge.as_ref().unwrap());
        let sig10 = sign_challenge(&sk, m0.rollback_signing_challenge.as_ref().unwrap());
        let manifest = apply_release_signatures(&releases, "bbbb2222", &pk, Some(&sig9), Some(&sig10)).unwrap();
        let rb = capture_rollback_snapshot(&releases, &bin, &client, &gate, &[], &manifest).unwrap();

        cutover_panel_and_client(&releases, &bin, &client, &manifest, &rb, &pk, || Ok(()), || {}).unwrap();
        st.transition_to(ReleasePhase::CuttingOver, now_unix_ms()).unwrap();
        st.transition_to(ReleasePhase::Live, now_unix_ms() + 10).unwrap();
        save_release_state(&releases, &st).unwrap();

        assert_eq!(std::fs::read(bin.join("ark")).unwrap(), b"PANEL-V9");
        let live_now = load_live_release(&releases).unwrap();
        assert_eq!(live_now.release_sha, "bbbb2222");
        assert_eq!(live_now.previous_live_sha.as_deref(), Some("aaaa1111"));
        let latest_v9: Value = read_json_file(&client.join("payload-latest.json")).unwrap();
        assert_eq!(latest_v9["version"], 9);
        assert_eq!(latest_v9["sha256"], v9_sha);
        assert!(client.join("payloads/v9.dll.gz").is_file());

        // Atomic rollback WITHOUT Jon's PC signing key: restores PANEL-V8 and publishes v10 (containing v8 bytes)!
        let rolled_v = rollback_panel_and_client(&releases, &bin, &client, "bbbb2222", None, &pk, || Ok(())).unwrap();
        assert_eq!(rolled_v, Some(10));
        assert_eq!(std::fs::read(bin.join("ark")).unwrap(), b"PANEL-V8");
        let latest_rb: Value = read_json_file(&client.join("payload-latest.json")).unwrap();
        assert_eq!(latest_rb["version"], 10, "monotonic forward-rollback version v10 > v9");
        assert_eq!(latest_rb["sha256"], v8_sha, "v10 must carry known-good v8 bytes");
        assert_eq!(std::fs::read(client.join("payloads/v10.dll")).unwrap(), v8_bytes);
        assert!(client.join("payloads/v10.dll.gz").is_file());
        assert_eq!(load_live_release(&releases).unwrap().release_sha, "aaaa1111");
        assert_eq!(load_release_state(&releases, "bbbb2222").unwrap().phase, ReleasePhase::RolledBack);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn content_hash_sync_preserves_mtimes_of_unchanged_files_and_prunes_deleted() {
        let root = tmp_root("sync");
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::write(src.join("a/keep.rs"), b"unchanged").unwrap();
        std::fs::write(src.join("a/edit.rs"), b"v1").unwrap();
        std::fs::write(src.join("a/drop.rs"), b"old").unwrap();

        let (c1, u1, r1) = content_hash_sync_tree(&src, &dst).unwrap();
        assert_eq!((c1, u1, r1), (3, 0, 0));
        let keep_mtime = std::fs::metadata(dst.join("a/keep.rs")).unwrap().modified().unwrap();

        std::fs::write(src.join("a/edit.rs"), b"v2").unwrap();
        std::fs::remove_file(src.join("a/drop.rs")).unwrap();
        let (c2, u2, r2) = content_hash_sync_tree(&src, &dst).unwrap();
        assert_eq!((c2, u2, r2), (1, 1, 1));
        assert_eq!(std::fs::metadata(dst.join("a/keep.rs")).unwrap().modified().unwrap(), keep_mtime);
        assert_eq!(std::fs::read(dst.join("a/edit.rs")).unwrap(), b"v2");
        assert!(!dst.join("a/drop.rs").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    fn git_ok(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .expect("git command failed to start");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn write_rel(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
    }

    fn seed_panel_repo(work: &Path) {
        write_rel(work, "crates/panel/web/src/App.tsx", "export const App = () => null;\n");
        write_rel(work, "crates/panel/web/index.html", "<html></html>\n");
        write_rel(work, "crates/panel/web/vite.config.ts", "export default {};\n");
        write_rel(work, "crates/panel/web/tsconfig.json", "{}\n");
        write_rel(work, "crates/panel/web/package.json", "{}\n");
        write_rel(work, "crates/panel/web/bun.lock", "");
        write_rel(work, "crates/panel/static/dist/index.html", "<html></html>\n");
        write_rel(work, "crates/panel/static/dist/assets/app.js", "console.log(1);\n");
        write_rel(work, "crates/panel/static/dist/assets/app.css", "body{}\n");
    }

    fn init_work_and_bare(root: &Path) -> (PathBuf, PathBuf) {
        let work = root.join("work");
        let bare = root.join("repo.git");
        std::fs::create_dir_all(&work).unwrap();
        git_ok(&work, &["init", "-q", "-b", "main"]);
        git_ok(&work, &["config", "user.name", "Test"]);
        git_ok(&work, &["config", "user.email", "test@example.com"]);
        git_ok(root, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        (work, bare)
    }

    fn commit_and_push(work: &Path, bare: &Path, msg: &str) -> String {
        git_ok(work, &["add", "-A"]);
        git_ok(work, &["commit", "-q", "-m", msg]);
        let sha = git_ok(work, &["rev-parse", "HEAD"]);
        let branch = git_ok(work, &["branch", "--show-current"]);
        git_ok(
            work,
            &["push", "-q", bare.to_str().unwrap(), &format!("HEAD:refs/heads/{branch}")],
        );
        sha
    }

    #[test]
    fn panel_dist_freshness_in_git_accepts_fresh_and_rejects_missing_or_empty() {
        let root = tmp_root("dist-missing");
        let (work, bare) = init_work_and_bare(&root);
        seed_panel_repo(&work);
        let fresh_sha = commit_and_push(&work, &bare, "initial panel + dist");
        assert!(check_panel_dist_freshness_in_git(&bare, &fresh_sha).is_ok());

        // Missing embedded asset fails closed with clean rebuild hint.
        std::fs::remove_file(work.join("crates/panel/static/dist/assets/app.js")).unwrap();
        let missing_sha = commit_and_push(&work, &bare, "drop app.js");
        let err = check_panel_dist_freshness_in_git(&bare, &missing_sha).unwrap_err();
        assert!(err.contains("crates/panel/static/dist/assets/app.js (missing)"), "{err}");
        assert!(err.contains(PANEL_REBUILD_CMD), "{err}");

        // Empty embedded asset fails closed cleanly.
        write_rel(&work, "crates/panel/static/dist/assets/app.js", "");
        let empty_sha = commit_and_push(&work, &bare, "empty app.js");
        let err = check_panel_dist_freshness_in_git(&bare, &empty_sha).unwrap_err();
        assert!(err.contains("crates/panel/static/dist/assets/app.js (empty)"), "{err}");
        assert!(err.contains(PANEL_REBUILD_CMD), "{err}");

        // Unknown sha fails closed cleanly.
        let err = check_panel_dist_freshness_in_git(&bare, "deadbeef0000").unwrap_err();
        assert!(err.contains("git rev-parse failed"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn panel_dist_freshness_in_git_enforces_ancestry_for_stale_rebuild_and_diverged_merge() {
        let root = tmp_root("dist-ancestry");
        let (work, bare) = init_work_and_bare(&root);
        seed_panel_repo(&work);
        let base_sha = commit_and_push(&work, &bare, "base panel + dist");
        assert!(check_panel_dist_freshness_in_git(&bare, &base_sha).is_ok());

        // Web edit without rebuild fails closed.
        write_rel(&work, "crates/panel/web/src/App.tsx", "export const App = () => 42;\n");
        let stale_sha = commit_and_push(&work, &bare, "web edit without rebuild");
        let err = check_panel_dist_freshness_in_git(&bare, &stale_sha).unwrap_err();
        assert!(err.contains("web edit without rebuild"), "{err}");
        assert!(err.contains("base panel + dist"), "{err}");
        assert!(err.contains(PANEL_REBUILD_CMD), "{err}");

        // Follow-up rebuild commit passes.
        write_rel(&work, "crates/panel/static/dist/assets/app.js", "console.log(42);\n");
        let rebuilt_sha = commit_and_push(&work, &bare, "rebuild dist");
        assert!(check_panel_dist_freshness_in_git(&bare, &rebuilt_sha).is_ok());

        // Diverged merge where web and dist changed on separate branches without rebuild fails closed.
        git_ok(&work, &["checkout", "-q", "-b", "web-only"]);
        write_rel(&work, "crates/panel/web/src/App.tsx", "export const App = () => 7;\n");
        commit_and_push(&work, &bare, "web change");

        git_ok(&work, &["checkout", "-q", "main"]);
        write_rel(&work, "crates/panel/static/dist/assets/app.css", "body{color:red}\n");
        commit_and_push(&work, &bare, "dist only");

        git_ok(&work, &["merge", "--no-ff", "--no-edit", "web-only"]);
        let merged_sha = git_ok(&work, &["rev-parse", "HEAD"]);
        git_ok(&work, &["push", "-q", bare.to_str().unwrap(), "HEAD:refs/heads/main"]);
        let err = check_panel_dist_freshness_in_git(&bare, &merged_sha).unwrap_err();
        assert!(err.contains("web change"), "{err}");
        assert!(err.contains("dist only"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn release_prepare_build_fails_closed_before_export_when_panel_dist_is_stale() {
        let root = tmp_root("prepare-stale");
        let (work, bare) = init_work_and_bare(&root);
        seed_panel_repo(&work);
        commit_and_push(&work, &bare, "initial panel + dist");

        write_rel(&work, "crates/panel/web/src/App.tsx", "export const App = () => 99;\n");
        let stale_sha = commit_and_push(&work, &bare, "unbuilt ui change");
        let short_sha = &stale_sha[..12];

        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = root.clone();

        let err = cmd_release(&cfg, &["prepare", "--sha", short_sha, "--build"]).unwrap_err();
        assert!(err.contains("panel static/dist is stale"), "{err}");
        assert!(err.contains("unbuilt ui change"), "{err}");
        assert!(!root.join("release-build").exists(), "should fail before creating release-build");
        assert!(!root.join("release-target").exists(), "should fail before creating release-target");

        let _ = std::fs::remove_dir_all(&root);
    }
}

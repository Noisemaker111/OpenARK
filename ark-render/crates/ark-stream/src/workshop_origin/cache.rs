//! Compact on-disk cache of decrypted Windows-only Workshop manifests (Stage 114.1).
//!
//! Stored under `<tiny>/OpenARK/mod-stream/<mod_id>_<gid>.wmod.zst` (~15–150 KiB per mod,
//! ~150 KiB total for all 8 live mods). Holds ZERO key bytes: only the mod ID, manifest GID,
//! verified mod GUID, and the `WindowsNoEditor` virtual file + SteamPipe chunk table.
//!
//! On Join 2 (after restart), Tiny remounts installed mods straight from this cache with
//! 0 network calls: materialized files read from local NVMe, and any file never opened on
//! Join 1 stays seamlessly streamable on demand.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use steam_content::{Chunk, ManifestFile};

use crate::chunker::{DEFAULT_ZSTD_LEVEL, zstd_compress_bytes, zstd_decompress_bytes};

/// Subdirectory under the Tiny root for cached Workshop manifests.
pub const WORKSHOP_CACHE_SUBDIR: &str = "OpenARK/mod-stream";
const CACHE_MAGIC: &[u8; 8] = b"ARKWMOD1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedWorkshopMod {
    pub mod_id: u64,
    pub gid: u64,
    pub guid: String,
    pub entries: Vec<CachedWorkshopFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedWorkshopFile {
    /// Original-casing path relative to the mod root (e.g. `PrimalGameData_BP_SPlus.uasset`),
    /// with `.z` already stripped when `is_z == true`.
    pub rel_subpath: String,
    pub is_z: bool,
    /// Size of the underlying SteamPipe manifest file (compressed `.z` size when `is_z`).
    pub manifest_size: u64,
    pub chunks: Vec<CachedChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedChunk {
    pub id: [u8; 20],
    pub checksum: u32,
    pub offset: u64,
    pub compressed_len: u32,
    pub uncompressed_len: u32,
}

impl From<&Chunk> for CachedChunk {
    fn from(c: &Chunk) -> Self {
        Self {
            id: c.id,
            checksum: c.checksum,
            offset: c.offset,
            compressed_len: c.compressed_len,
            uncompressed_len: c.uncompressed_len,
        }
    }
}

impl CachedChunk {
    pub fn to_chunk(&self) -> Chunk {
        Chunk {
            id: self.id,
            checksum: self.checksum,
            offset: self.offset,
            compressed_len: self.compressed_len,
            uncompressed_len: self.uncompressed_len,
        }
    }
}

/// Selects the Windows-only (or Linux fallback if Windows is absent) editor subtree from a
/// SteamPipe Workshop manifest, strips `.z`, skips `.uncompressed_size` and directories.
pub fn extract_windows_entries(mod_id: u64, gid: u64, guid: String, files: &[ManifestFile]) -> Option<CachedWorkshopMod> {
    let prefix = ["windowsnoeditor/", "linuxnoeditor/"]
        .into_iter()
        .find(|p| {
            files.iter().any(|f| {
                !f.is_dir() && f.name.to_ascii_lowercase() == format!("{p}mod.info")
            })
        })?;
    let mut entries = Vec::new();
    for f in files {
        if f.is_dir() {
            continue;
        }
        let lower = f.name.to_ascii_lowercase();
        if !lower.starts_with(prefix) {
            continue;
        }
        let sub = &f.name[prefix.len()..];
        let sub_lower = &lower[prefix.len()..];
        if sub.is_empty() || sub_lower.ends_with(".uncompressed_size") {
            continue;
        }
        let (rel_subpath, is_z) = if sub_lower.ends_with(".z") {
            (sub[..sub.len() - 2].to_string(), true)
        } else {
            (sub.to_string(), false)
        };
        entries.push(CachedWorkshopFile {
            rel_subpath,
            is_z,
            manifest_size: f.size,
            chunks: f.chunks.iter().map(CachedChunk::from).collect(),
        });
    }
    Some(CachedWorkshopMod {
        mod_id,
        gid,
        guid: guid.trim().to_ascii_uppercase(),
        entries,
    })
}

pub fn cache_dir(tiny_root: &Path) -> PathBuf {
    tiny_root.join(WORKSHOP_CACHE_SUBDIR)
}

pub fn cache_file_path(dir: &Path, mod_id: u64, gid: u64) -> PathBuf {
    dir.join(format!("{mod_id}_{gid}.wmod.zst"))
}

/// Persists `cached` atomically to `dir/<mod_id>_<gid>.wmod.zst` and removes older GID caches
/// for the same `mod_id` so only one manifest cache exists per mod.
pub fn save_cached_mod(dir: &Path, cached: &CachedWorkshopMod) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let json = serde_json::to_vec(cached)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let zst = zstd_compress_bytes(&json, DEFAULT_ZSTD_LEVEL)?;
    let mut payload = Vec::with_capacity(CACHE_MAGIC.len() + zst.len());
    payload.extend_from_slice(CACHE_MAGIC);
    payload.extend_from_slice(&zst);

    let dest = cache_file_path(dir, cached.mod_id, cached.gid);
    let tmp = dir.join(format!(".{}_{}.wmod.tmp", cached.mod_id, cached.gid));
    fs::write(&tmp, &payload)?;
    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    fs::rename(&tmp, &dest)?;

    // Prune stale GIDs for this same mod_id.
    let prefix = format!("{}_", cached.mod_id);
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p == dest {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && name.ends_with(".wmod.zst") {
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(dest)
}

/// Loads one cached Workshop manifest from `path`.
pub fn load_cached_mod(path: &Path) -> io::Result<CachedWorkshopMod> {
    let bytes = fs::read(path)?;
    if bytes.len() < CACHE_MAGIC.len() || &bytes[..CACHE_MAGIC.len()] != CACHE_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad wmod cache magic"));
    }
    let json = zstd_decompress_bytes(&bytes[CACHE_MAGIC.len()..])?;
    serde_json::from_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Finds the newest valid cached manifest for `mod_id` in `dir`, optionally requiring its GUID to match.
pub fn find_cached_mod(dir: &Path, mod_id: u64, want_guid: Option<&str>) -> Option<CachedWorkshopMod> {
    let prefix = format!("{mod_id}_");
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(".wmod.zst") {
            let mtime = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            candidates.push((mtime, e.path()));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in candidates {
        let Ok(m) = load_cached_mod(&path) else { continue };
        if m.mod_id != mod_id {
            continue;
        }
        if let Some(want) = want_guid.filter(|g| !g.is_empty()) {
            if !m.guid.eq_ignore_ascii_case(want) {
                continue;
            }
        }
        return Some(m);
    }
    None
}

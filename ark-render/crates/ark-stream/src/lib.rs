//! Live Zstd content-addressed asset streaming prototype for ARK: Survival Evolved (ASE).
//!
//! Pairs a deduplicated Zstd chunk server (`server`, `chunker`) with a bounded sparse local
//! LRU cache (`cache`) and a drop-in UE4 `FWindowsPlatformFile` / `IFileHandle` virtual file
//! adapter (`vfs`) matching the verified 7-slot MSVC x64 `FMemFileHandle` contract in
//! `crates/ark-render/src/loadfix/mem_file.rs`.

pub mod bench_http;
pub mod cache;
pub mod chunker;
pub mod http_origin;
pub mod http_serve;
pub mod maps;
pub mod origin;
pub mod pack;
pub mod prefetch;
pub mod protocol;
pub mod read_bench;
pub mod readset;
pub mod server;
#[cfg(windows)]
pub mod steam_origin;
#[cfg(windows)]
pub mod workshop_origin;
pub mod texwire_codec;
#[cfg(windows)]
pub mod tiny_disk;
pub mod texwire_meta;
pub mod vfs;

use serde::{Deserialize, Serialize};

/// Structured `$speed` per-stage telemetry record emitted as JSONL.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageMetric {
    pub run: String,
    pub stage: String,
    pub ms: f64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub items: u64,
}

impl StageMetric {
    pub fn to_jsonl(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Normalizes an ASE Windows/UE4 path into lowercase `/`-separated canonical relative form.
/// Mirrors `crates/ark-render/src/loadfix/file_index.rs` semantics while using `/` as catalog key.
/// Supports relative `../../../...`, drive-rooted `C:\...`, and Win32 extended-length `\\?\C:\...`
/// paths while rejecting network UNC paths (`\\server\share`, `\\?\UNC\...`).
pub fn normalize_virtual_path(raw: &str, base_dir: Option<&str>) -> Option<String> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip Win32 extended-length local drive prefix `\\?\C:\...` (produced by UE4 for deep DLC/Mod paths > 240 chars).
    if let Some(after_ext) = trimmed.strip_prefix(r"\\?\") {
        let ab = after_ext.as_bytes();
        if ab.len() >= 2 && ab[0].is_ascii_alphabetic() && ab[1] == b':' {
            trimmed = after_ext;
        } else {
            return None;
        }
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return None;
    }
    let mut parts: Vec<String> = Vec::with_capacity(12);
    let b = trimmed.as_bytes();
    let is_abs = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let lower_trim = trimmed.to_ascii_lowercase();
    let is_canonical = lower_trim.starts_with("shootergame/")
        || lower_trim.starts_with(r"shootergame\")
        || lower_trim.starts_with("engine/")
        || lower_trim.starts_with(r"engine\");
    let rest = if is_abs {
        &trimmed[2..]
    } else if is_canonical {
        trimmed
    } else if let Some(base) = base_dir {
        let base_trim = base.trim();
        let base_rest = if base_trim.len() >= 2 && base_trim.as_bytes()[1] == b':' {
            &base_trim[2..]
        } else {
            base_trim
        };
        for seg in base_rest.split(['/', '\\']) {
            if !seg.is_empty() && seg != "." {
                parts.push(seg.to_ascii_lowercase());
            }
        }
        trimmed
    } else {
        trimmed
    };

    for seg in rest.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg.to_ascii_lowercase());
        }
    }

    // Strip any prefix before `shootergame/` or `engine/` so absolute Windows paths and
    // relative `../../../ShooterGame/...` paths resolve to the exact same virtual catalog key.
    if let Some(idx) = parts
        .iter()
        .position(|p| p == "shootergame" || p == "engine")
    {
        return Some(parts[idx..].join("/"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Format a 32-byte SHA-256 digest as lowercase hex.
pub fn hex_hash(h: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for byte in h {
        use std::fmt::Write;
        let _ = write!(&mut s, "{byte:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::normalize_virtual_path;

    #[test]
    fn normalizes_relative_and_absolute_ue4_paths_identically() {
        let base = r"C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\Binaries\Win64";
        let rel = "../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/LandscapeSublevel.umap";
        let abs = r"C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\SeekFreeContent\Maps\TheIslandSubMaps\LandscapeSublevel.umap";
        let want = "shootergame/seekfreecontent/maps/theislandsubmaps/landscapesublevel.umap";
        assert_eq!(normalize_virtual_path(rel, Some(base)).as_deref(), Some(want));
        assert_eq!(normalize_virtual_path(abs, Some(base)).as_deref(), Some(want));
        assert_eq!(normalize_virtual_path(want, Some(base)).as_deref(), Some(want));
        let ext = r"\\?\C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\SeekFreeContent\Maps\TheIslandSubMaps\LandscapeSublevel.umap";
        assert_eq!(normalize_virtual_path(ext, Some(base)).as_deref(), Some(want));
        assert_eq!(normalize_virtual_path(r"\\server\share\x.uasset", Some(base)), None);
        assert_eq!(normalize_virtual_path(r"\\?\UNC\server\share\x.uasset", Some(base)), None);
    }
}

//! Content-addressed on-disk SPIR-V shader cache (`sha256 -> .spv` + `.meta.json`).
//!
//! Cache keys hash `(input_dxil_sha256, options_fingerprint)` so changing binding layouts
//! or translator versions never serves stale SPIR-V. Writes are atomic via temp-file + rename.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use thiserror::Error;

use crate::dxil_container::sha256_hex;
use crate::translator::{translate_dxil, TranslateError, TranslateOptions, TranslatedShader};
use crate::validate::SPIRV_MAGIC;

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("cache I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("translation error: {0}")]
    Translate(#[from] TranslateError),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
}

pub struct SpirvDiskCache {
    root: PathBuf,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl SpirvDiskCache {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, CacheError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(|source| CacheError::Io {
            path: root.clone(),
            source,
        })?;
        Ok(Self {
            root,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }

    /// Compute the deterministic 64-char hex cache key for `(dxil_bytes, options)`.
    pub fn cache_key(dxil_bytes: &[u8], options: &TranslateOptions) -> String {
        let blob_hash = sha256_hex(dxil_bytes);
        let opt_hash = options.fingerprint();
        sha256_hex(format!("{blob_hash}:{opt_hash}").as_bytes())
    }

    pub fn entry_paths(&self, key: &str) -> (PathBuf, PathBuf) {
        (
            self.root.join(format!("{key}.spv")),
            self.root.join(format!("{key}.meta.json")),
        )
    }

    /// Translate `dxil_bytes`, returning cached `(TranslatedShader, cache_hit)` if present and valid.
    pub fn get_or_translate(
        &self,
        dxil_bytes: &[u8],
        options: &TranslateOptions,
    ) -> Result<(TranslatedShader, bool), CacheError> {
        let key = Self::cache_key(dxil_bytes, options);
        let (spv_path, meta_path) = self.entry_paths(&key);

        if let Some(cached) = self.try_load(&spv_path, &meta_path) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok((cached, true));
        }

        self.misses.fetch_add(1, Ordering::Relaxed);
        let translated = translate_dxil(dxil_bytes, options)?;
        self.store(&spv_path, &meta_path, &translated)?;
        Ok((translated, false))
    }

    fn try_load(&self, spv_path: &Path, meta_path: &Path) -> Option<TranslatedShader> {
        let spv_bytes = fs::read(spv_path).ok()?;
        if spv_bytes.len() < 20 || spv_bytes.len() % 4 != 0 {
            return None;
        }
        let magic = u32::from_le_bytes(spv_bytes[0..4].try_into().ok()?);
        if magic != SPIRV_MAGIC {
            return None;
        }
        let meta_json = fs::read_to_string(meta_path).ok()?;
        let mut shader: TranslatedShader = serde_json::from_str(&meta_json).ok()?;
        shader.spirv = spv_bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        Some(shader)
    }

    fn store(
        &self,
        spv_path: &Path,
        meta_path: &Path,
        shader: &TranslatedShader,
    ) -> Result<(), CacheError> {
        let pid = std::process::id();
        let tmp_spv = spv_path.with_extension(format!("spv.tmp.{pid}"));
        let tmp_meta = meta_path.with_extension(format!("json.tmp.{pid}"));

        let spv_bytes = shader.spirv_bytes();
        fs::write(&tmp_spv, &spv_bytes).map_err(|source| CacheError::Io {
            path: tmp_spv.clone(),
            source,
        })?;
        fs::rename(&tmp_spv, spv_path).map_err(|source| CacheError::Io {
            path: spv_path.to_path_buf(),
            source,
        })?;

        let meta_bytes = serde_json::to_vec_pretty(shader).expect("serialize TranslatedShader");
        fs::write(&tmp_meta, &meta_bytes).map_err(|source| CacheError::Io {
            path: tmp_meta.clone(),
            source,
        })?;
        fs::rename(&tmp_meta, meta_path).map_err(|source| CacheError::Io {
            path: meta_path.to_path_buf(),
            source,
        })?;
        Ok(())
    }
}

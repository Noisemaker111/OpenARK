// manifest.rs — Deterministic mod directory scanner, SHA-256 content manifest, Ed25519 signing/verification, and path-traversal guard.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ark_hotreload::{hex_decode, hex_encode, sha256_file, sha256_hex};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

/// v2: per-mod SHA-256 and an Ed25519 signature over the whole canonical manifest JSON (generation and
/// timestamps included, so an old signed manifest cannot be replayed as new). v1 (unsigned) still syncs.
pub const MANIFEST_SCHEMA_VERSION: u32 = 2;
pub const MANIFEST_SIG_DOMAIN: &[u8] = b"ark-modsync-manifest-v2:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Io(String),
    UnsafePath(String),
    InvalidModId(String),
    MissingSignature,
    InvalidSignature(String),
    SignatureRejected,
    InvalidPublicKey(String),
    DigestMismatch { expected: String, actual: String },
    ModDigestMismatch { mod_id: String, expected: String, actual: String },
    UnsupportedSignedSchema(u32),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::Io(e) => write!(f, "manifest I/O error: {e}"),
            ManifestError::UnsafePath(p) => write!(f, "unsafe mod relative path rejected: '{p}'"),
            ManifestError::InvalidModId(id) => write!(f, "invalid mod id rejected: '{id}'"),
            ManifestError::MissingSignature => {
                write!(f, "manifest signature required by policy but missing")
            }
            ManifestError::InvalidSignature(e) => write!(f, "invalid manifest signature: {e}"),
            ManifestError::SignatureRejected => write!(f, "manifest Ed25519 signature rejected"),
            ManifestError::InvalidPublicKey(e) => write!(f, "invalid Ed25519 public key: {e}"),
            ManifestError::DigestMismatch { expected, actual } => {
                write!(f, "manifest digest mismatch: expected {expected}, got {actual}")
            }
            ManifestError::ModDigestMismatch {
                mod_id,
                expected,
                actual,
            } => write!(
                f,
                "mod '{mod_id}' sha256 mismatch: manifest says {actual}, files hash to {expected}"
            ),
            ManifestError::UnsupportedSignedSchema(v) => write!(
                f,
                "signed sync requires manifest schema {MANIFEST_SCHEMA_VERSION}, server sent {v} (upgrade the server)"
            ),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Single file inside a mod bundle (`.pak`, `.utoc`, `.ucas`, `.dll`, `.so`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModFileEntry {
    /// Forward-slash relative path inside the mod folder.
    pub path: String,
    pub size: u64,
    /// Lowercase 64-char hex SHA-256 of the file contents.
    pub sha256: String,
    /// True for hot-reloadable native payloads (`.dll`, `.so`, `.dylib`).
    pub hot_reloadable: bool,
}

/// Logical mod bundle published by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModEntry {
    pub id: String,
    /// Deterministic content fingerprint (first 12 chars of `sha256`).
    pub version: String,
    /// SHA-256 over the mod's sorted `path:sha256` lines (empty only in schema-v1 manifests).
    #[serde(default)]
    pub sha256: String,
    pub total_bytes: u64,
    pub files: Vec<ModFileEntry>,
}

/// Signed/versioned manifest served at `GET /v1/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModManifest {
    pub schema_version: u32,
    pub game: String,
    pub generation: u64,
    pub updated_unix_ms: u64,
    pub manifest_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub mods: Vec<ModEntry>,
}

/// Validates a mod ID (no separators, no `..`, non-empty, ASCII safe).
pub fn validate_mod_id(id: &str) -> Result<(), ManifestError> {
    if id.is_empty() || id == "." || id == ".." || id.starts_with('.') {
        return Err(ManifestError::InvalidModId(id.to_string()));
    }
    if id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        Ok(())
    } else {
        Err(ManifestError::InvalidModId(id.to_string()))
    }
}

/// Validates a relative path from a remote manifest so it can NEVER escape `<out>/active/<modId>`.
pub fn validate_safe_rel_path(rel: &str) -> Result<PathBuf, ManifestError> {
    if rel.is_empty() || rel.contains('\0') || rel.starts_with('/') || rel.starts_with('\\') {
        return Err(ManifestError::UnsafePath(rel.to_string()));
    }
    let normalized = rel.replace('\\', "/");
    let mut out = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.contains(':') {
                    return Err(ManifestError::UnsafePath(rel.to_string()));
                }
                out.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ManifestError::UnsafePath(rel.to_string()));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(ManifestError::UnsafePath(rel.to_string()));
    }
    Ok(out)
}

/// Returns true when a file extension indicates a hot-reloadable native payload.
pub fn is_hot_reloadable_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    lower.ends_with(".dll") || lower.ends_with(".so") || lower.ends_with(".dylib")
}

/// Computes canonical SHA-256 over the game tag and sorted mods/files (independent of `generation` / `updated_unix_ms`).
pub fn compute_manifest_digest(game: &str, mods: &[ModEntry]) -> String {
    let mut canonical = String::new();
    canonical.push_str("v1\n");
    canonical.push_str(game);
    canonical.push('\n');
    for m in mods {
        canonical.push_str("mod:");
        canonical.push_str(&m.id);
        canonical.push('\n');
        for f in &m.files {
            canonical.push_str("  file:");
            canonical.push_str(&f.path);
            canonical.push('|');
            canonical.push_str(&f.size.to_string());
            canonical.push('|');
            canonical.push_str(&f.sha256);
            canonical.push('\n');
        }
    }
    sha256_hex(canonical.as_bytes())
}

/// Canonical bytes a manifest signature covers: the manifest's own JSON with `signature` removed.
/// Struct fields serialize in declaration order and mods/files are sorted by the scanner, so a client
/// re-serializing the parsed manifest reproduces exactly what the server signed.
pub fn canonical_manifest_bytes(manifest: &ModManifest) -> Vec<u8> {
    let mut unsigned = manifest.clone();
    unsigned.signature = None;
    let mut msg = MANIFEST_SIG_DOMAIN.to_vec();
    msg.extend_from_slice(&serde_json::to_vec(&unsigned).unwrap_or_default());
    msg
}

/// Signs the canonical manifest JSON (every field, generation included) with an Ed25519 key seed.
pub fn sign_manifest(manifest: &mut ModManifest, secret_key: &[u8; 32]) {
    manifest.schema_version = MANIFEST_SCHEMA_VERSION;
    let sk = SigningKey::from_bytes(secret_key);
    let sig = sk.sign(&canonical_manifest_bytes(manifest));
    manifest.signature = Some(hex_encode(&sig.to_bytes()));
}

/// Verifies paths, every per-mod SHA-256, the manifest digest, AND (if `public_key` is provided) the
/// Ed25519 signature over the canonical manifest JSON. Fails closed on any mismatch.
pub fn verify_manifest(
    manifest: &ModManifest,
    public_key: Option<&[u8; 32]>,
) -> Result<(), ManifestError> {
    for m in &manifest.mods {
        validate_mod_id(&m.id)?;
        for f in &m.files {
            validate_safe_rel_path(&f.path)?;
        }
        if !m.sha256.is_empty() || public_key.is_some() {
            let actual = compute_mod_sha256(&m.files);
            if m.sha256 != actual {
                return Err(ManifestError::ModDigestMismatch {
                    mod_id: m.id.clone(),
                    expected: actual,
                    actual: m.sha256.clone(),
                });
            }
        }
    }

    let expected = compute_manifest_digest(&manifest.game, &manifest.mods);
    if manifest.manifest_sha256 != expected {
        return Err(ManifestError::DigestMismatch {
            expected,
            actual: manifest.manifest_sha256.clone(),
        });
    }

    if let Some(pk_bytes) = public_key {
        if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(ManifestError::UnsupportedSignedSchema(manifest.schema_version));
        }
        let sig_hex = manifest
            .signature
            .as_deref()
            .ok_or(ManifestError::MissingSignature)?;
        let decoded =
            hex_decode(sig_hex).map_err(|e| ManifestError::InvalidSignature(e.to_string()))?;
        if decoded.len() != 64 {
            return Err(ManifestError::InvalidSignature(format!(
                "expected 64 bytes, got {}",
                decoded.len()
            )));
        }
        let mut arr = [0u8; 64];
        arr.copy_from_slice(&decoded);
        let vk = VerifyingKey::from_bytes(pk_bytes)
            .map_err(|e| ManifestError::InvalidPublicKey(e.to_string()))?;
        let sig = Signature::from_bytes(&arr);
        vk.verify(&canonical_manifest_bytes(manifest), &sig)
            .map_err(|_| ManifestError::SignatureRejected)?;
    }

    Ok(())
}

/// Fast metadata fingerprint for directory watching without hashing untouched files every poll.
pub fn dir_metadata_fingerprint(mods_dir: &Path) -> Result<String, ManifestError> {
    if !mods_dir.exists() {
        return Ok(String::new());
    }
    let mut rows = Vec::new();
    collect_fingerprint(mods_dir, mods_dir, &mut rows)?;
    rows.sort();
    Ok(sha256_hex(rows.join("\n").as_bytes()))
}

fn collect_fingerprint(
    root: &Path,
    dir: &Path,
    rows: &mut Vec<String>,
) -> Result<(), ManifestError> {
    let entries = fs::read_dir(dir).map_err(|e| ManifestError::Io(e.to_string()))?;
    for entry in entries {
        let entry = entry.map_err(|e| ManifestError::Io(e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") || name.ends_with(".part") {
            continue;
        }
        let path = entry.path();
        let meta = entry
            .metadata()
            .map_err(|e| ManifestError::Io(e.to_string()))?;
        if meta.is_dir() {
            collect_fingerprint(root, &path, rows)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            rows.push(format!("{rel}|{}|{mtime_ns}", meta.len()));
        }
    }
    Ok(())
}

/// Scans `mods_dir` into a deterministic [`ModManifest`] and a `sha256 -> disk_path` blob index.
pub fn scan_mods_dir(
    mods_dir: &Path,
    game: &str,
    generation: u64,
    signing_key: Option<&[u8; 32]>,
) -> Result<(ModManifest, HashMap<String, PathBuf>), ManifestError> {
    fs::create_dir_all(mods_dir).map_err(|e| ManifestError::Io(e.to_string()))?;

    let mut mods: Vec<ModEntry> = Vec::new();
    let mut blobs: HashMap<String, PathBuf> = HashMap::new();

    let mut top_entries: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(mods_dir).map_err(|e| ManifestError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ManifestError::Io(e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") || name.ends_with(".part") {
            continue;
        }
        top_entries.push(entry.path());
    }
    top_entries.sort();

    for path in top_entries {
        if path.is_dir() {
            let mod_id = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| ManifestError::InvalidModId(path.display().to_string()))?
                .to_string();
            validate_mod_id(&mod_id)?;

            let mut files = Vec::new();
            collect_mod_files(&path, &path, &mut files, &mut blobs)?;
            files.sort_by(|a, b| a.path.cmp(&b.path));
            if files.is_empty() {
                continue;
            }
            mods.push(mod_entry(mod_id, files));
        } else if path.is_file() {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| ManifestError::UnsafePath(path.display().to_string()))?
                .to_string();
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&file_name)
                .to_string();
            validate_mod_id(&stem)?;
            let meta = fs::metadata(&path).map_err(|e| ManifestError::Io(e.to_string()))?;
            let sha = sha256_file(&path).map_err(|e| ManifestError::Io(e.to_string()))?;
            blobs.insert(sha.clone(), path.clone());
            let entry = ModFileEntry {
                hot_reloadable: is_hot_reloadable_path(&file_name),
                path: file_name,
                size: meta.len(),
                sha256: sha,
            };
            mods.push(mod_entry(stem, vec![entry]));
        }
    }

    mods.sort_by(|a, b| a.id.cmp(&b.id));
    let manifest_sha256 = compute_manifest_digest(game, &mods);
    let updated_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let mut manifest = ModManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        game: game.to_string(),
        generation,
        updated_unix_ms,
        manifest_sha256,
        signature: None,
        mods,
    };
    if let Some(sk) = signing_key {
        sign_manifest(&mut manifest, sk);
    }
    Ok((manifest, blobs))
}

fn collect_mod_files(
    mod_root: &Path,
    dir: &Path,
    out: &mut Vec<ModFileEntry>,
    blobs: &mut HashMap<String, PathBuf>,
) -> Result<(), ManifestError> {
    for entry in fs::read_dir(dir).map_err(|e| ManifestError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| ManifestError::Io(e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".tmp") || name.ends_with(".part") {
            continue;
        }
        let path = entry.path();
        let meta = entry
            .metadata()
            .map_err(|e| ManifestError::Io(e.to_string()))?;
        if meta.is_dir() {
            collect_mod_files(mod_root, &path, out, blobs)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(mod_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            validate_safe_rel_path(&rel)?;
            let sha = sha256_file(&path).map_err(|e| ManifestError::Io(e.to_string()))?;
            blobs.insert(sha.clone(), path);
            out.push(ModFileEntry {
                hot_reloadable: is_hot_reloadable_path(&rel),
                path: rel,
                size: meta.len(),
                sha256: sha,
            });
        }
    }
    Ok(())
}

/// Per-mod SHA-256 over its files' `path:sha256` lines (in manifest order, which the scanner sorts).
pub fn compute_mod_sha256(files: &[ModFileEntry]) -> String {
    let mut buf = String::new();
    for f in files {
        buf.push_str(&f.path);
        buf.push(':');
        buf.push_str(&f.sha256);
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

/// Builds a [`ModEntry`] with its per-mod SHA-256 and short version from sorted files.
pub fn mod_entry(id: String, files: Vec<ModFileEntry>) -> ModEntry {
    let sha256 = compute_mod_sha256(&files);
    ModEntry {
        id,
        version: sha256[..12].to_string(),
        sha256,
        total_bytes: files.iter().map(|f| f.size).sum(),
        files,
    }
}

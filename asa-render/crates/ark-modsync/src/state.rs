// state.rs — Client sync ledger (`<out>/.ark-modsync/`): last-known-good generation, manifest snapshots for rollback, quarantined bad pushes, and the last rollback record.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::manifest::ModManifest;

pub const STATE_DIR: &str = ".ark-modsync";
pub const STATE_FILE: &str = "state.json";
const SNAPSHOT_DIR: &str = "generations";
const MAX_HISTORY: usize = 16;
const MAX_QUARANTINE: usize = 32;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One applied, verified manifest generation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationRef {
    pub generation: u64,
    pub manifest_sha256: String,
    pub mods: usize,
    pub files: usize,
    pub bytes: u64,
    pub signed: bool,
    pub applied_unix_ms: u64,
}

impl GenerationRef {
    pub fn of(m: &ModManifest, signed: bool) -> Self {
        Self {
            generation: m.generation,
            manifest_sha256: m.manifest_sha256.clone(),
            mods: m.mods.len(),
            files: m.mods.iter().map(|x| x.files.len()).sum(),
            bytes: m.mods.iter().map(|x| x.total_bytes).sum(),
            signed,
            applied_unix_ms: now_ms(),
        }
    }
}

/// A pushed manifest that failed post-sync verification; never re-applied until its content changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineEntry {
    pub generation: u64,
    pub manifest_sha256: String,
    pub reason: String,
    pub unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackRecord {
    pub failed_generation: u64,
    pub failed_manifest_sha256: String,
    pub restored_generation: u64,
    pub restored_manifest_sha256: String,
    pub reason: String,
    pub unix_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncState {
    pub game: String,
    pub last_good: Option<GenerationRef>,
    /// Oldest first; the last entry equals `last_good`.
    pub history: Vec<GenerationRef>,
    pub quarantined: Vec<QuarantineEntry>,
    pub last_rollback: Option<RollbackRecord>,
    /// Hex Ed25519 public key that verified `last_good` (None = unsigned sync).
    pub signer_public_key: Option<String>,
    pub last_error: Option<String>,
    pub last_sync_unix_ms: u64,
}

pub fn state_dir(out_dir: &Path) -> PathBuf {
    out_dir.join(STATE_DIR)
}

fn snapshot_path(out_dir: &Path, generation: u64, sha: &str) -> PathBuf {
    state_dir(out_dir)
        .join(SNAPSHOT_DIR)
        .join(format!("{generation}-{}.json", &sha[..sha.len().min(12)]))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

impl SyncState {
    /// Missing or unreadable state is an empty ledger (first sync).
    pub fn load(out_dir: &Path) -> Self {
        fs::read(state_dir(out_dir).join(STATE_FILE))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, out_dir: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        write_atomic(&state_dir(out_dir).join(STATE_FILE), &json)
    }

    pub fn is_quarantined(&self, manifest_sha256: &str) -> bool {
        self.quarantined
            .iter()
            .any(|q| q.manifest_sha256 == manifest_sha256)
    }

    pub fn quarantine(&mut self, m: &ModManifest, reason: &str) {
        if !self.is_quarantined(&m.manifest_sha256) {
            self.quarantined.push(QuarantineEntry {
                generation: m.generation,
                manifest_sha256: m.manifest_sha256.clone(),
                reason: reason.to_string(),
                unix_ms: now_ms(),
            });
            if self.quarantined.len() > MAX_QUARANTINE {
                self.quarantined.remove(0);
            }
        }
    }

    /// Record a verified generation as last-known-good and prune snapshots no longer in history.
    pub fn record_good(&mut self, out_dir: &Path, gref: GenerationRef) {
        self.history.retain(|h| h.manifest_sha256 != gref.manifest_sha256);
        self.history.push(gref.clone());
        while self.history.len() > MAX_HISTORY {
            self.history.remove(0);
        }
        self.last_good = Some(gref);
        let keep: Vec<PathBuf> = self
            .history
            .iter()
            .map(|h| snapshot_path(out_dir, h.generation, &h.manifest_sha256))
            .collect();
        if let Ok(rd) = fs::read_dir(state_dir(out_dir).join(SNAPSHOT_DIR)) {
            for e in rd.flatten() {
                if !keep.contains(&e.path()) {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
    }
}

pub fn save_snapshot(out_dir: &Path, m: &ModManifest) -> io::Result<()> {
    let json =
        serde_json::to_vec(m).map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    write_atomic(&snapshot_path(out_dir, m.generation, &m.manifest_sha256), &json)
}

pub fn load_snapshot(out_dir: &Path, g: &GenerationRef) -> Option<ModManifest> {
    let raw = fs::read(snapshot_path(out_dir, g.generation, &g.manifest_sha256)).ok()?;
    let m: ModManifest = serde_json::from_slice(&raw).ok()?;
    (m.manifest_sha256 == g.manifest_sha256).then_some(m)
}

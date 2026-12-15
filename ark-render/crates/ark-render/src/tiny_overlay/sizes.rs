//! `<ark-stream cache>/stage-sizes.json`: how many bytes and assets each join/load stage used
//! last time, keyed `boot`, `gamedata:<mod_hash>`, `map:<key>` (e.g. `map:theisland`), and
//! `moddl:<server>`. The next run uses it as the bar's exact expected total (cold runs before
//! a record use `ark_contracts::join::cold_baseline` marked as an estimate).

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "stage-sizes.json";
/// A recorded byte size below this is ignored as a byte total (warm unpacked runs read
/// almost nothing through the stream VFS and automatically switch to asset-based progress).
pub const MIN_EXPECTED_BYTES: u64 = 1 << 20;
/// Minimum recorded assets for an item-based total.
pub const MIN_EXPECTED_ASSETS: u64 = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSize {
    /// Bytes the game read through the stream VFS (or downloaded) during the stage.
    #[serde(default)]
    pub bytes: u64,
    /// Assets opened (`loadfix` `assets_opened` delta) during the stage.
    #[serde(default)]
    pub assets: u64,
    /// Wall time of the stage the last time it ran.
    #[serde(default)]
    pub ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSizes {
    pub version: u32,
    pub stages: BTreeMap<String, StageSize>,
}

const VERSION: u32 = 1;

impl StageSizes {
    /// Missing, unreadable or other-version files start empty.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<StageSizes>(&b).ok())
            .filter(|s| s.version == VERSION)
            .unwrap_or(Self { version: VERSION, stages: BTreeMap::new() })
    }

    /// Writes via a temp file + rename so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = self.clone();
        out.version = VERSION;
        let json = serde_json::to_vec_pretty(&out).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    pub fn get(&self, key: &str) -> Option<StageSize> {
        self.stages.get(key).copied()
    }

    /// The bar's expected byte total for a step, if big enough to mean anything.
    pub fn expected(&self, key: &str) -> Option<u64> {
        self.get(key).map(|s| s.bytes).filter(|&b| b >= MIN_EXPECTED_BYTES)
    }

    /// The bar's expected asset total for a step (used on warm unpacked & Full runs).
    pub fn expected_assets(&self, key: &str) -> Option<u64> {
        self.get(key).map(|s| s.assets).filter(|&a| a >= MIN_EXPECTED_ASSETS)
    }

    /// Latest run wins: the game's read set for a stage is stable, a patch can change it,
    /// and unpacking files to disk shrinks stream bytes while keeping asset counts accurate.
    pub fn record_with_assets(&mut self, key: &str, bytes: u64, assets: u64, ms: u64) {
        self.version = VERSION;
        self.stages.insert(key.to_string(), StageSize { bytes, assets, ms });
    }
}

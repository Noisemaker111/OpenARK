//! `<ark-stream cache>/stage-sizes.json`: how many bytes each Tiny stage read last time,
//! keyed `boot`, `map:<key>` (e.g. `map:theisland`) and, for server joins (`strip.rs`),
//! `mods:<server>` and `world:<key>`. The next run uses it as the bar's total.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "stage-sizes.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSize {
    /// Bytes the game read through the stream VFS during the stage.
    pub bytes: u64,
    /// Wall time of the stage the last time it ran.
    pub ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSizes {
    pub version: u32,
    pub stages: BTreeMap<String, StageSize>,
}

const VERSION: u32 = 1;

impl StageSizes {
    /// Missing, unreadable or other-version files start empty (bars go indeterminate).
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

    /// Latest run wins: the game's read set for a stage is stable, and a patch can change it.
    pub fn record(&mut self, key: &str, bytes: u64, ms: u64) {
        self.version = VERSION;
        self.stages.insert(key.to_string(), StageSize { bytes, ms });
    }
}

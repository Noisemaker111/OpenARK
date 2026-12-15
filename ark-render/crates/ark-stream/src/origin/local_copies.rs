//! Catalog and cache lookups for the Tiny disk audit (`tiny_disk.rs`) and the mirror
//! (`mirror.rs`): which file a path is, what the cache holds, and real allocated sizes.
//!
//! DEAD-END (Stage 95, Dec 14 2026): unpacking only fully read files from the packed cache and
//! punching their blocks out of `ark-stream-l2.bin` (sparse holes) kept partial reads parked
//! in the packed cache. It did clear Jon's duplicate on a copy (64.11 -> 42.15 GiB, 21.69 GiB
//! duplicate -> 0, 8.0 s first launch), but Jon's rule is that what the game loads is the game,
//! never a parked cache: every read block now goes straight into its file (`mirror.rs`).

use super::*;

impl OriginClient {
    /// Catalog id of a path the client serves.
    pub fn file_id(&self, raw_path: &str) -> Option<u32> {
        self.resolve_meta(raw_path).map(|m| m.file_id)
    }

    /// Lowercase `/`-separated path relative to the ARK root (`shootergame/content/...`).
    pub fn lower_path(&self, fid: u32) -> Option<&str> {
        self.files.get(fid as usize).map(|m| m.lower_path.as_str())
    }

    /// Catalog size of `fid`.
    pub fn file_size_of(&self, fid: u32) -> Option<u64> {
        self.files.get(fid as usize).map(|m| m.size)
    }

    /// Every file with blocks in the packed ring: (file id, blocks, compressed bytes).
    pub fn cached_files(&self) -> Vec<(u32, u64, u64)> {
        let Ok(cache) = self.cache.lock() else { return Vec::new() };
        let mut per: HashMap<u32, (u64, u64)> = HashMap::new();
        for (&k, e) in &cache.disk {
            let s = per.entry(split_block_key(k).0).or_default();
            s.0 += 1;
            s.1 += e.wire_len as u64;
        }
        let mut v: Vec<(u32, u64, u64)> = per.into_iter().map(|(f, (b, w))| (f, b, w)).collect();
        v.sort_unstable();
        v
    }
}

impl BlockLruCache {
    /// In RAM, in the packed ring, or (mirror mode) in a file already looked at this session.
    pub fn contains_any(&self, key: u64) -> bool {
        self.ram.contains_key(&key) || self.disk.contains_key(&key) || self.mirror.as_ref().is_some_and(|m| m.has_loaded(key))
    }

    /// Bytes the packed ring takes on disk (allocated; a sparse file counts only its data).
    pub fn measure_disk_bytes_on_fs(&self) -> u64 {
        let Some(ref dir) = self.disk_dir else { return 0 };
        allocated_bytes(&dir.join(L2_RING_FILE_NAME))
    }
}

/// Bytes actually allocated on disk for `path` (a sparse file counts only its data).
pub fn allocated_bytes(path: &Path) -> u64 {
    let logical = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
        }
        let w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut high = 0u32;
        let low = unsafe { GetCompressedFileSizeW(w.as_ptr(), &mut high) };
        if low != u32::MAX || high != 0 {
            return ((high as u64) << 32 | low as u64).min(logical);
        }
    }
    logical
}

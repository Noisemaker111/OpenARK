//! FWindowsPlatformFile read-only asset directory index, fast-miss hooks (`OpenRead`/`FileSize`/`GetTimeStamp`),
//! 12-thread parallel bulk pre-reader into a bounded 768 MiB LRU RAM cache (`FMemFileHandle`),
//! and mutation invalidation.
//!
//! Indexes read-only game asset folders (`\shootergame\content\`, `\shootergame\seekfreecontent\`,
//! `\engine\content\`, `\engine\seekfreecontent\`, `\shootergame\plugins\`, `\engine\plugins\`)
//! via one `FindFirstFileW` per directory so missing-file probes in `FileExists`, `DirectoryExists`,
//! `FileSize`, `GetTimeStamp`, and `OpenRead` resolve in ~40 ns without calling `CreateFileW`.
//! Existing `.uasset`/`.umap`/`.uexp`/`.sm4` files are bulk-read asynchronously across up to 12
//! below-normal-priority workers into a bounded 768 MiB LRU cache and served to UE4 via zero-syscall
//! `FMemFileHandle` (`IFileHandle`), automatically evicted to 0 bytes once gameplay begins.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread::JoinHandle;

use super::mem_file::{self, FMemFileHandle, MAX_CACHED_FILE_BYTES, SYNC_BULK_READ_MAX_BYTES};
use crate::ue::wide_ptr_to_string;

type PathBoolFn = unsafe extern "system" fn(*mut c_void, *const u16) -> bool;
type MoveFileFn = unsafe extern "system" fn(*mut c_void, *const u16, *const u16) -> bool;
type OpenReadFn = unsafe extern "system" fn(*mut c_void, *const u16) -> *mut c_void;
type OpenWriteFn = unsafe extern "system" fn(*mut c_void, *const u16, bool, bool) -> *mut c_void;
type FileSizeFn = unsafe extern "system" fn(*mut c_void, *const u16) -> i64;
/// MSVC x64 `virtual FDateTime FWindowsPlatformFile::GetTimeStamp(const TCHAR*)`:
/// 8-byte `FDateTime` is returned via hidden `sret` pointer in `RDX` (`out`), returning `out` in `RAX`.
type GetTimeStampFn = unsafe extern "system" fn(*mut c_void, *mut i64, *const u16) -> *mut i64;
/// `virtual bool FWindowsPlatformFile::IterateDirectory(const TCHAR* Directory, FDirectoryVisitor& Visitor)`.
type IterateDirectoryFn = unsafe extern "system" fn(*mut c_void, *const u16, *mut c_void) -> bool;
/// Verified in `ShooterGame.exe` (`022a3cd6: call qword ptr [r9]`): `IPlatformFile::FDirectoryVisitor::Visit`
/// sits at vtable slot 0 (no virtual dtor slot in UE4.5!).
type DirectoryVisitorVisitFn = unsafe extern "system" fn(*mut c_void, *const u16, bool) -> bool;

static ORIG_FILE_EXISTS: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_DIR_EXISTS: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_FILE_SIZE: OnceLock<FileSizeFn> = OnceLock::new();
static ORIG_IS_READ_ONLY: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_GET_TIMESTAMP: OnceLock<GetTimeStampFn> = OnceLock::new();
static ORIG_GET_ACCESS_TIMESTAMP: OnceLock<GetTimeStampFn> = OnceLock::new();
static ORIG_OPEN_READ: OnceLock<OpenReadFn> = OnceLock::new();
static ORIG_ITERATE_DIRECTORY: OnceLock<IterateDirectoryFn> = OnceLock::new();
static ORIG_DELETE_FILE: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_MOVE_FILE: OnceLock<MoveFileFn> = OnceLock::new();
static ORIG_OPEN_WRITE: OnceLock<OpenWriteFn> = OnceLock::new();
static ORIG_CREATE_DIR: OnceLock<PathBoolFn> = OnceLock::new();
static ORIG_DELETE_DIR: OnceLock<PathBoolFn> = OnceLock::new();

/// `FPackageName::FindPackageFileWithoutExtension(const FString&, FString&)` (private static):
/// probes `name + ext` for each entry of the two-element `PackageExtensions` array
/// (`.uasset`, `.umap` — array at RVA 0x4B433C0, sentinel `UniqueIndex` at +0x10) via
/// FileExists and steals the first hit into the out-parameter. Rig sampler data puts this at
/// 8.4% of game-thread load samples (14.4% during mod loads); answering from the directory
/// index eliminates the per-call filesystem probes. Only an unambiguous single index hit is
/// answered here — zero hits, both-extensions hits, or any allocation failure falls through
/// to the stock function, so behaviour cannot diverge from stock.
pub(super) const SYM_FIND_PACKAGE_FILE: &str =
    "?FindPackageFileWithoutExtension@FPackageName@@CA_NAEBVFString@@AEAV2@@Z";
// Prologue verified via pdbscan disasm (16B): mov [rsp+10h],rdx; mov [rsp+8],rcx; push rbp,rbx,rsi,rdi,r12
pub(super) const PROLOGUE_FIND_PACKAGE_FILE: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54,
];
type FindPackageFn = unsafe extern "system" fn(*const crate::ue::FString, *mut crate::ue::FString) -> bool;
static FIND_PACKAGE_ORIG: game_toolkit::call::OrigSlot<FindPackageFn> = game_toolkit::call::OrigSlot::new();
static FIND_PACKAGE_HITS: AtomicU64 = AtomicU64::new(0);
static FIND_PACKAGE_FALLBACKS: AtomicU64 = AtomicU64::new(0);
/// Stock `PackageExtensions` contents, probed in this order.
const PACKAGE_EXTENSIONS: [&str; 2] = [".uasset", ".umap"];

/// Returns the single candidate (original casing preserved, exactly as stock builds it:
/// `name + ext`) whose normalized path the lookup proves present, or None when the answer
/// would be ambiguous or unknown and the caller must fall through to stock.
pub(crate) fn find_package_candidate(
    raw: &str,
    base_dir: &str,
    lookup: &dyn Fn(&str) -> Option<bool>,
) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let mut hit: Option<String> = None;
    for ext in PACKAGE_EXTENSIONS {
        let candidate = format!("{raw}{ext}");
        let Some(norm) = normalize_path(&candidate, base_dir) else { continue };
        if lookup(&norm) == Some(true) {
            if hit.is_some() {
                return None; // both extensions exist: stock's winner depends on its array order — never guess
            }
            hit = Some(candidate);
        }
    }
    hit
}

unsafe extern "system" fn find_package_file_hook(
    input: *const crate::ue::FString,
    out: *mut crate::ue::FString,
) -> bool {
    let fallback = |input: *const crate::ue::FString, out: *mut crate::ue::FString| -> bool {
        FIND_PACKAGE_FALLBACKS.fetch_add(1, Relaxed);
        match FIND_PACKAGE_ORIG.load() {
            Some(orig) => unsafe { orig(input, out) },
            None => false,
        }
    };
    let Some(base) = BASE_DIR_LOWER.get() else { return fallback(input, out) };
    if input.is_null() || out.is_null() {
        return fallback(input, out);
    }
    let raw = crate::ue::read_fstring(input);
    match find_package_candidate(&raw, base, &|norm| lookup_indexed(norm, false)) {
        Some(candidate) => {
            let owned = crate::ue::OwnedFString::new(&candidate);
            if unsafe { (*out).replace_with_owned(owned) } {
                FIND_PACKAGE_HITS.fetch_add(1, Relaxed);
                true
            } else {
                fallback(input, out)
            }
        }
        None => fallback(input, out),
    }
}

static BASE_DIR_LOWER: OnceLock<String> = OnceLock::new();
/// True when Product 1 (`client-perf`) local pre-warming and `FMemFileHandle` RAM caching are active.
/// False in `StreamOnly` mode so `FWindowsPlatformFile` acts purely as the streaming VFS mount.
static PERF_CACHE_ENABLED: AtomicBool = AtomicBool::new(true);
static OPEN_AHEAD: AtomicBool = AtomicBool::new(false);
static BENCH_CONTROL: AtomicBool = AtomicBool::new(false);

// An open-only hint cannot supply stale data. Windows gets a chance to
// resolve the file in parallel, then we close it. UE always opens the live
// path itself, with its original flags and sharing checks. No reads or writes.
fn open_hint(path: &str) -> bool {
    std::fs::File::open(path).is_ok()
}

fn held_out(norm: &str) -> bool {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if !BENCH_CONTROL.load(Relaxed) { return false; }
    let mut hash = DefaultHasher::new();
    norm.hash(&mut hash);
    hash.finish() & 7 == 0
}

fn hint_allowed(path: &str, base: &str) -> bool {
    let Some(root) = base.strip_suffix(r"\shootergame\binaries\win64") else { return false };
    let Some(rel) = path.strip_prefix(root) else { return false };
    (rel.starts_with(r"\shootergame\content\") || rel.starts_with(r"\engine\content\"))
        && !rel.contains(r"\mods\") && !rel.contains(':')
        && !rel.split('\\').any(|p| p == "..")
        && is_prewarmable_ext(rel)
}

pub(crate) fn end_open_hints() {
    if !OPEN_AHEAD.load(Relaxed) { return; }
    if let Some(pool) = PREWARM_POOL.get()
        && let Ok(mut q) = pool.shared.0.lock()
    {
        q.queue.clear();
        q.seen.clear();
    }
}


static OPEN_READ_FAST_MISSES: AtomicU64 = AtomicU64::new(0);
static FILE_SIZE_FAST_MISSES: AtomicU64 = AtomicU64::new(0);
static TIMESTAMP_FAST_MISSES: AtomicU64 = AtomicU64::new(0);
static PREWARM_ENQUEUED: AtomicU64 = AtomicU64::new(0);
static PREWARM_COMPLETED: AtomicU64 = AtomicU64::new(0);
static ASSETS_OPENED: AtomicU64 = AtomicU64::new(0);
static UNIQUE_ASSETS_OPENED: AtomicU64 = AtomicU64::new(0);

static SEEN_OPENED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn record_asset_opened(norm: String) {
    ASSETS_OPENED.fetch_add(1, Relaxed);
    let set = SEEN_OPENED.get_or_init(|| Mutex::new(HashSet::with_capacity(8192)));
    if let Ok(mut g) = set.lock() {
        if g.len() < DEFAULT_PREWARM_SEEN_CAP && g.insert(norm) {
            UNIQUE_ASSETS_OPENED.fetch_add(1, Relaxed);
        }
    }
}

/// Snapshot of read-only file-index, bulk pre-reader, and load fast-path counters for telemetry and UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileIndexStats {
    pub open_read_fast_misses: u64,
    pub file_size_fast_misses: u64,
    pub timestamp_fast_misses: u64,
    pub prewarm_enqueued: u64,
    pub prewarm_completed: u64,
    pub assets_opened: u64,
    pub unique_assets_opened: u64,
    pub mem_cache_hits: u64,
    pub mem_cache_misses: u64,
    pub mem_cache_sync_reads: u64,
    pub mem_cache_bytes: u64,
    pub total_bytes_read: u64,
    pub finish_incremental_sweeps: u64,
    pub finish_full_sweeps: u64,
    pub same_mod_skips: u64,
    pub find_package_index_hits: u64,
    pub find_package_fallbacks: u64,
}

pub fn stats() -> FileIndexStats {
    let mem = mem_file::metrics();
    let (finish_inc, finish_full) = super::fast_paths::finish_sweep_counts();
    FileIndexStats {
        open_read_fast_misses: OPEN_READ_FAST_MISSES.load(Relaxed),
        file_size_fast_misses: FILE_SIZE_FAST_MISSES.load(Relaxed),
        timestamp_fast_misses: TIMESTAMP_FAST_MISSES.load(Relaxed),
        prewarm_enqueued: PREWARM_ENQUEUED.load(Relaxed),
        prewarm_completed: PREWARM_COMPLETED.load(Relaxed),
        assets_opened: ASSETS_OPENED.load(Relaxed),
        unique_assets_opened: UNIQUE_ASSETS_OPENED.load(Relaxed),
        mem_cache_hits: mem.hits,
        mem_cache_misses: mem.misses,
        mem_cache_sync_reads: mem.sync_reads,
        mem_cache_bytes: mem.cached_bytes,
        total_bytes_read: mem.total_bytes_read,
        finish_incremental_sweeps: finish_inc,
        finish_full_sweeps: finish_full,
        same_mod_skips: super::mod_cache::skip_count(),
        find_package_index_hits: FIND_PACKAGE_HITS.load(Relaxed),
        find_package_fallbacks: FIND_PACKAGE_FALLBACKS.load(Relaxed),
    }
}

enum DirEntry {
    Missing,
    Present { files: HashSet<String>, dirs: HashSet<String> },
}

static DIR_INDEX: OnceLock<RwLock<HashMap<String, DirEntry>>> = OnceLock::new();

fn dir_index() -> &'static RwLock<HashMap<String, DirEntry>> {
    DIR_INDEX.get_or_init(|| RwLock::new(HashMap::with_capacity(2048)))
}

/// Records one newly written local file in the cached directory entry for its parent, so the
/// next exists/open lookup answers from the index (and the game reads the real file) instead of
/// rescanning the directory. A parent with no cached entry is left alone: the next lookup scans
/// it once and caches the full listing, materialized file included. A cached `Missing` parent
/// (the directory was created by the materializer) becomes a one-file `Present`.
pub(crate) fn note_local_file(norm: &str) {
    let Some((parent, leaf)) = split_parent_leaf(norm) else { return };
    let lock = dir_index();
    if let Ok(mut map) = lock.write() {
        if let Some(entry) = map.get_mut(parent) {
            match entry {
                DirEntry::Present { files, .. } => {
                    files.insert(leaf.to_ascii_lowercase());
                }
                DirEntry::Missing => {
                    let mut files = std::collections::HashSet::new();
                    files.insert(leaf.to_ascii_lowercase());
                    *entry = DirEntry::Present { files, dirs: std::collections::HashSet::new() };
                }
            }
        }
    }
}

/// Drops all cached directory entries, in-memory asset buffers, and loaded-mod cache
/// (called on writes, deletes, mkdirs, and mod installs).
pub fn invalidate_file_index() {
    if let Some(lock) = DIR_INDEX.get() {
        if let Ok(mut g) = lock.write() {
            g.clear();
        }
    }
    if let Some(lock) = SEEN_OPENED.get() {
        if let Ok(mut g) = lock.lock() {
            g.clear();
        }
    }
    let _ = mem_file::evict_all();
    super::mod_cache::invalidate();
}

/// Normalizes a Windows/UE4 path (relative to `base_dir` if not drive-rooted) into
/// lowercase `\`-separated form with `.` and `..` collapsed. Supports Win32 extended-length
/// local drive paths (`\\?\C:\...`) produced for deep DLC/Mod paths while returning `None`
/// for network UNC paths (`\\server\share`, `\\?\UNC\...`) so they pass straight through.
pub(crate) fn normalize_path(raw: &str, base_dir: &str) -> Option<String> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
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
    let bytes = trimmed.as_bytes();
    let is_abs = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    // One allocation for the whole key. Path lookup is shared by every
    // OpenRead, FileExists, FileSize, timestamp and extension probe.
    let (root, rest) = if is_abs {
        (&trimmed[..2], &trimmed[2..])
    } else {
        if base_dir.as_bytes().get(1) != Some(&b':') {
            return None;
        }
        (base_dir, trimmed)
    };
    let mut out = String::with_capacity(root.len() + 1 + rest.len());
    out.push_str(&root[..2]);
    for seg in root[2..].split(['/', '\\']) {
        if !seg.is_empty() && seg != "." {
            out.push('\\');
            out.push_str(seg);
        }
    }
    for seg in rest.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => out.truncate(out.rfind('\\').unwrap_or(2)),
            _ => {
                out.push('\\');
                out.push_str(seg);
            }
        }
    }
    out.make_ascii_lowercase();
    Some(out)
}

/// Only index read-only game asset trees (`\shootergame\content\`, `\shootergame\seekfreecontent\`,
/// `\engine\content\`, `\engine\seekfreecontent\`, `\shootergame\plugins\`, `\engine\plugins\`) —
/// never `\saved\`, `\config\`, or `\binaries\`.
pub(crate) fn is_indexable_asset_path(norm_lower: &str) -> bool {
    norm_lower.contains(r"\shootergame\content\")
        || norm_lower.ends_with(r"\shootergame\content")
        || norm_lower.contains(r"\shootergame\seekfreecontent\")
        || norm_lower.ends_with(r"\shootergame\seekfreecontent")
        || norm_lower.contains(r"\engine\content\")
        || norm_lower.ends_with(r"\engine\content")
        || norm_lower.contains(r"\engine\seekfreecontent\")
        || norm_lower.ends_with(r"\engine\seekfreecontent")
        || norm_lower.contains(r"\shootergame\plugins\")
        || norm_lower.ends_with(r"\shootergame\plugins")
        || norm_lower.contains(r"\engine\plugins\")
        || norm_lower.ends_with(r"\engine\plugins")
}

#[inline]
fn is_prewarmable_ext(name_lower: &str) -> bool {
    name_lower.ends_with(".uasset")
        || name_lower.ends_with(".umap")
        || name_lower.ends_with(".uexp")
        || name_lower.ends_with(".sm4")
}

/// True for cold read-only asset files served from the parallel pre-reader & `FMemFileHandle` cache.
pub(crate) fn is_prewarmable_asset(norm_lower: &str) -> bool {
    is_indexable_asset_path(norm_lower) && is_prewarmable_ext(norm_lower)
}

/// Returns `(parent_dir, leaf_name)` for a normalized path.
pub(crate) fn split_parent_leaf(norm: &str) -> Option<(&str, &str)> {
    let idx = norm.rfind('\\')?;
    if idx < 2 || idx + 1 >= norm.len() {
        return None;
    }
    Some((&norm[..idx], &norm[idx + 1..]))
}

/// Pure fast-miss decision for `OpenRead`, `FileSize`, and `GetTimeStamp`: returns `true` only
/// when `raw_path` resolves inside a read-only asset folder and the directory index proves the
/// file does not exist (`Some(false)`).
#[cfg(test)]
pub(crate) fn should_fast_miss_open_read(
    raw_path: &str,
    base_dir: &str,
    lookup: impl FnOnce(&str) -> Option<bool>,
) -> bool {
    let Some(norm) = normalize_path(raw_path, base_dir) else {
        return false;
    };
    if !is_indexable_asset_path(&norm) {
        return false;
    }
    lookup(&norm) == Some(false)
}

// ---------------------------------------------------------------------------
// Bounded, deduplicating cold-asset pre-warmer queue + 6–8 worker thread pool
// ---------------------------------------------------------------------------

const DEFAULT_PREWARM_QUEUE_CAP: usize = 16_384;
const DEFAULT_PREWARM_SEEN_CAP: usize = 131_072;

pub(crate) struct PrewarmQueue {
    queue: VecDeque<String>,
    seen: HashSet<String>,
    max_queue: usize,
    max_seen: usize,
    shutdown: bool,
}

impl PrewarmQueue {
    pub(crate) fn new(max_queue: usize, max_seen: usize) -> Self {
        Self {
            queue: VecDeque::with_capacity(max_queue.min(4096)),
            seen: HashSet::with_capacity(max_seen.min(8192)),
            max_queue,
            max_seen,
            shutdown: false,
        }
    }

    pub(crate) fn push(&mut self, norm_lower: String) -> bool {
        if self.shutdown
            || !is_prewarmable_asset(&norm_lower)
            || self.queue.len() >= self.max_queue
            || self.seen.len() >= self.max_seen
        {
            return false;
        }
        if !self.seen.insert(norm_lower.clone()) {
            return false;
        }
        self.queue.push_back(norm_lower);
        true
    }

    pub(crate) fn push_front(&mut self, norm_lower: String) -> bool {
        if self.shutdown
            || !is_prewarmable_asset(&norm_lower)
            || self.queue.len() >= self.max_queue
            || self.seen.len() >= self.max_seen
        {
            return false;
        }
        if !self.seen.insert(norm_lower.clone()) {
            return false;
        }
        self.queue.push_front(norm_lower);
        true
    }

    pub(crate) fn pop(&mut self) -> Option<String> {
        self.queue.pop_front()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }

    pub(crate) fn mark_shutdown(&mut self) {
        self.shutdown = true;
        self.queue.clear();
    }
}

struct PrewarmPool {
    shared: Arc<(Mutex<PrewarmQueue>, Condvar)>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    started: AtomicBool,
    deactivated: AtomicBool,
    menu_triggered: AtomicBool,
}

static PREWARM_POOL: OnceLock<PrewarmPool> = OnceLock::new();

fn pool() -> &'static PrewarmPool {
    PREWARM_POOL.get_or_init(|| PrewarmPool {
        shared: Arc::new((
            Mutex::new(PrewarmQueue::new(DEFAULT_PREWARM_QUEUE_CAP, DEFAULT_PREWARM_SEEN_CAP)),
            Condvar::new(),
        )),
        workers: Mutex::new(Vec::new()),
        started: AtomicBool::new(false),
        deactivated: AtomicBool::new(false),
        menu_triggered: AtomicBool::new(false),
    })
}

fn ensure_pool_started() {
    if crate::has_switch("-noarkprewarm") || !crate::in_shootergame() {
        return;
    }
    let p = pool();
    if p.deactivated.load(Relaxed) || crate::host::is_deactivated() {
        return;
    }
    // Never spawn threads before the game thread has started ticking (avoids DllMain loader lock).
    // A direct map load enters Browse after loader activation but before its first tick.
    if crate::focusfix::game_thread_id() == 0 && !(OPEN_AHEAD.load(Relaxed) && super::open_cost::in_load()) {
        return;
    }
    if p.started.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let hints = OPEN_AHEAD.load(Relaxed);
    let n_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8)
        .clamp(8, 12);
    let n_workers = if hints { 4 } else { n_workers };
    let mut handles = Vec::with_capacity(n_workers);
    for idx in 0..n_workers {
        let shared = Arc::clone(&p.shared);
        let name = format!("ark-prewarm-{idx}");
        if let Ok(h) = std::thread::Builder::new().name(name).spawn(move || {
            prewarm_worker(shared);
        }) {
            handles.push(h);
        }
    }
    let count = handles.len();
    if let Ok(mut w) = p.workers.lock() {
        w.extend(handles);
    }
    if hints {
        crate::log(&format!("loadfix: {count} local package open workers (no reads)"));
        return;
    }
    crate::log(&format!(
        "loadfix: parallel bulk pre-reader pool started ({count} workers, {} MiB LRU cache)",
        mem_file::DEFAULT_MEM_CACHE_MAX_BYTES / (1024 * 1024)
    ));
}

fn enqueue_prewarm(paths: impl IntoIterator<Item = String>) {
    if crate::has_switch("-noarkprewarm") || !crate::in_shootergame() {
        return;
    }
    let p = pool();
    if p.deactivated.load(Relaxed) || crate::host::is_deactivated() {
        return;
    }
    ensure_pool_started();
    let (lock, cvar) = &*p.shared;
    let mut added = 0u64;
    if let Ok(mut q) = lock.lock() {
        for path in paths {
            if q.push(path) {
                added += 1;
            }
        }
    }
    if added > 0 {
        PREWARM_ENQUEUED.fetch_add(added, Relaxed);
        if added == 1 {
            cvar.notify_one();
        } else {
            cvar.notify_all();
        }
    }
}

fn prewarm_worker(shared: Arc<(Mutex<PrewarmQueue>, Condvar)>) {
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let (lock, cvar) = &*shared;
    loop {
        let next = {
            let Ok(mut q) = lock.lock() else { return };
            while q.queue.is_empty() && !q.shutdown && !crate::host::is_deactivated() {
                let Ok(guard) = cvar.wait(q) else { return };
                q = guard;
            }
            if q.shutdown || crate::host::is_deactivated() {
                return;
            }
            q.pop()
        };
        if let Some(path) = next {
            if OPEN_AHEAD.load(Relaxed) {
                if super::open_cost::in_load() && open_hint(&path) {
                    PREWARM_COMPLETED.fetch_add(1, Relaxed);
                }
            } else if prewarm_read_file(&path) {
                PREWARM_COMPLETED.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Reads a read-only asset file in up to 1 MiB sequential `ReadFile` chunks into a `Vec<u8>`.
/// Returns `None` if the file cannot be opened, is empty, exceeds `max_bytes`, or hot-swap
/// deactivation interrupts a background pre-read.
fn read_file_into_vec(norm_path: &str, max_bytes: usize, check_deactivated: bool) -> Option<Vec<u8>> {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
    const CHUNK_BYTES: usize = 1024 * 1024;

    let wide: Vec<u16> = norm_path.encode_utf16().chain(std::iter::once(0)).collect();
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN,
            std::ptr::null_mut(),
        )
    };
    if h.is_null() || h == INVALID_HANDLE {
        return None;
    }

    let mut file_size: i64 = 0;
    let size_ok = unsafe { GetFileSizeEx(h, &mut file_size) } != 0;
    if !size_ok || file_size <= 0 || (file_size as usize) > max_bytes {
        unsafe { CloseHandle(h) };
        return None;
    }
    let total = file_size as usize;
    let mut buf = vec![0u8; total];
    let mut offset = 0usize;
    while offset < total {
        if check_deactivated && crate::host::is_deactivated() {
            unsafe { CloseHandle(h) };
            return None;
        }
        let to_read = (total - offset).min(CHUNK_BYTES) as u32;
        let mut got: u32 = 0;
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr().add(offset),
                to_read,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || got == 0 {
            unsafe { CloseHandle(h) };
            return None;
        }
        offset += got as usize;
    }
    unsafe { CloseHandle(h) };
    Some(buf)
}

fn prewarm_touch_file(norm_path: &str) -> bool {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;

    let wide: Vec<u16> = norm_path.encode_utf16().chain(std::iter::once(0)).collect();
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if h.is_null() || h == INVALID_HANDLE {
        return false;
    }
    unsafe { CloseHandle(h) };
    true
}

fn prewarm_read_file(norm_path: &str) -> bool {
    if mem_file::contains_cached(norm_path) {
        return true;
    }
    if mem_file::is_enabled() && !crate::has_switch("-noarkmemfile") {
        if let Some(buf) = read_file_into_vec(norm_path, MAX_CACHED_FILE_BYTES, true) {
            let len = buf.len();
            mem_file::record_prewarm_read(len);
            let _ = mem_file::put_cached(norm_path.to_string(), Arc::new(buf));
            return true;
        }
    }
    prewarm_touch_file(norm_path)
}

/// Immediately prioritizes active Workshop mod folders (`Content/Mods/<id>`) and `CoreBlueprints`
/// at the front of the 12-thread bulk pre-reader queue when `LoadGameMods` starts (and triggers
/// background virtual mod prefetch when `-arkstream` thin-client mode is active).
pub fn trigger_mod_prewarm(mod_ids: &[u64]) {
    if mod_ids.is_empty() || !crate::in_shootergame() {
        return;
    }
    if super::stream_file::is_active() {
        super::stream_file::prefetch_mod_ids(mod_ids);
    }
    if !PERF_CACHE_ENABLED.load(Relaxed) || crate::has_switch("-noarkprewarm") {
        return;
    }
    let p = pool();
    if p.deactivated.load(Relaxed) || crate::host::is_deactivated() {
        return;
    }
    let Some(sg_dir) = crate::exe_dir().parent().and_then(Path::parent).map(Path::to_path_buf) else {
        return;
    };
    let mut roots: Vec<PathBuf> = mod_ids
        .iter()
        .map(|id| sg_dir.join("Content").join("Mods").join(id.to_string()))
        .filter(|d| d.is_dir())
        .collect();
    let core_bp = sg_dir.join("Content").join("PrimalEarth").join("CoreBlueprints");
    if core_bp.is_dir() {
        roots.push(core_bp);
    }
    if roots.is_empty() {
        return;
    }
    ensure_pool_started();
    let shared = Arc::clone(&p.shared);
    if let Ok(h) = std::thread::Builder::new()
        .name("ark-prewarm-mods".into())
        .spawn(move || {
            const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            walk_and_enqueue_roots(&roots, &shared, true);
        })
    {
        if let Ok(mut w) = p.workers.lock() {
            w.push(h);
        }
    }
}

/// Kicks off an early low-priority background pre-warm of `ShooterGame/Content/Mods` and
/// `ShooterGame/Content/PrimalEarth/CoreBlueprints` once the client reaches MainMenu,
/// warming cold `.uasset`/`.umap`/`.sm4` files before the user clicks Join.
pub fn trigger_menu_prewarm() {
    if !PERF_CACHE_ENABLED.load(Relaxed) || crate::has_switch("-noarkprewarm") || !crate::in_shootergame() {
        return;
    }
    let p = pool();
    if p.deactivated.load(Relaxed) || crate::host::is_deactivated() {
        return;
    }
    if p.menu_triggered.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let Some(sg_dir) = crate::exe_dir().parent().and_then(Path::parent).map(Path::to_path_buf) else {
        return;
    };
    let roots: Vec<PathBuf> = [
        sg_dir.join("Content").join("Mods"),
        sg_dir.join("Content").join("PrimalEarth").join("CoreBlueprints"),
    ]
    .into_iter()
    .filter(|d| d.is_dir())
    .collect();
    if roots.is_empty() {
        return;
    }
    ensure_pool_started();
    let shared = Arc::clone(&p.shared);
    if let Ok(h) = std::thread::Builder::new()
        .name("ark-prewarm-walk".into())
        .spawn(move || {
            const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            walk_and_enqueue_roots(&roots, &shared, false);
        })
    {
        if let Ok(mut w) = p.workers.lock() {
            w.push(h);
        }
    }
}

fn walk_and_enqueue_roots(
    roots: &[PathBuf],
    shared: &Arc<(Mutex<PrewarmQueue>, Condvar)>,
    prioritize_front: bool,
) {
    let mut stack: Vec<PathBuf> = roots.to_vec();
    let mut batch: Vec<String> = Vec::with_capacity(128);
    let mut total_enqueued = 0u64;
    let is_stopped = || {
        crate::host::is_deactivated()
            || shared.0.lock().map(|q| q.shutdown).unwrap_or(true)
    };
    while let Some(dir) = stack.pop() {
        if is_stopped() {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            if is_stopped() {
                return;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                let s = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
                if is_prewarmable_asset(&s) {
                    batch.push(s);
                    if batch.len() >= 128 {
                        total_enqueued += flush_batch(&mut batch, shared, prioritize_front);
                    }
                }
            }
        }
    }
    if !batch.is_empty() && !is_stopped() {
        total_enqueued += flush_batch(&mut batch, shared, prioritize_front);
    }
    if total_enqueued > 0 {
        crate::log(&format!(
            "loadfix: {} pre-reader queued {total_enqueued} asset files",
            if prioritize_front { "LoadGameMods" } else { "MainMenu" }
        ));
    }
}

fn flush_batch(
    batch: &mut Vec<String>,
    shared: &Arc<(Mutex<PrewarmQueue>, Condvar)>,
    prioritize_front: bool,
) -> u64 {
    let (lock, cvar) = &**shared;
    let mut added = 0u64;
    if let Ok(mut q) = lock.lock() {
        for p in batch.drain(..) {
            let ok = if prioritize_front { q.push_front(p) } else { q.push(p) };
            if ok {
                added += 1;
            }
        }
    } else {
        batch.clear();
    }
    if added > 0 {
        PREWARM_ENQUEUED.fetch_add(added, Relaxed);
        cvar.notify_all();
    }
    added
}

/// Signals and joins all background bulk pre-reader threads and evicts the loading RAM cache
/// for hot-swap safety (live `FMemFileHandle`s retain their own `Arc<Vec<u8>>`).
pub fn on_deactivate() {
    if let Some(p) = PREWARM_POOL.get() {
        p.deactivated.store(true, std::sync::atomic::Ordering::Release);
        let (lock, cvar) = &*p.shared;
        if let Ok(mut q) = lock.lock() {
            q.mark_shutdown();
        }
        cvar.notify_all();
        let handles: Vec<JoinHandle<()>> = p
            .workers
            .lock()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_default();
        for h in handles {
            let _ = h.join();
        }
    }
    let _ = mem_file::evict_all();
}

#[repr(C)]
struct Win32FindDataW {
    file_attributes: u32,
    creation_time: [u32; 2],
    last_access_time: [u32; 2],
    last_write_time: [u32; 2],
    file_size_high: u32,
    file_size_low: u32,
    reserved0: u32,
    reserved1: u32,
    file_name: [u16; 260],
    alternate_file_name: [u16; 14],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FindFirstFileW(file_name: *const u16, find_file_data: *mut Win32FindDataW) -> *mut c_void;
    fn FindNextFileW(find_file: *mut c_void, find_file_data: *mut Win32FindDataW) -> i32;
    fn FindClose(find_file: *mut c_void) -> i32;
    fn CreateFileW(
        file_name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *const c_void,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: *mut c_void,
    ) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetFileSizeEx(handle: *mut c_void, file_size: *mut i64) -> i32;
    fn ReadFile(
        handle: *mut c_void,
        buffer: *mut u8,
        number_of_bytes_to_read: u32,
        number_of_bytes_read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
}

fn scan_dir(dir: &str) -> DirEntry {
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
    let mut pattern: Vec<u16> = dir.encode_utf16().collect();
    pattern.push(b'\\' as u16);
    pattern.push(b'*' as u16);
    pattern.push(0);
    let mut data: Win32FindDataW = unsafe { std::mem::zeroed() };
    let h = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
    if h == INVALID_HANDLE || h.is_null() {
        return DirEntry::Missing;
    }
    let mut files = HashSet::new();
    let mut dirs = HashSet::new();
    loop {
        let len = data.file_name.iter().position(|&c| c == 0).unwrap_or(data.file_name.len());
        let name = String::from_utf16_lossy(&data.file_name[..len]).to_ascii_lowercase();
        if name != "." && name != ".." {
            if (data.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                dirs.insert(name);
            } else {
                files.insert(name);
            }
        }
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    DirEntry::Present { files, dirs }
}

fn lookup_indexed(norm: &str, want_dir: bool) -> Option<bool> {
    let (parent, leaf) = split_parent_leaf(norm)?;
    let map_lock = dir_index();
    {
        let map = map_lock.read().ok()?;
        if let Some(entry) = map.get(parent) {
            return Some(match entry {
                DirEntry::Missing => false,
                DirEntry::Present { files, dirs } => {
                    if want_dir { dirs.contains(leaf) } else { files.contains(leaf) }
                }
            });
        }
        let mut cur = parent;
        while let Some((anc, _)) = split_parent_leaf(cur) {
            if !is_indexable_asset_path(cur) {
                break;
            }
            if let Some(DirEntry::Missing) = map.get(anc) {
                return Some(false);
            }
            cur = anc;
        }
    }
    // Check `...\seekfreecontent` roots once so missing SeekFree lookups short-circuit in ~40 ns.
    for root_suffix in [r"\shootergame\seekfreecontent", r"\engine\seekfreecontent"] {
        if let Some(sf_pos) = parent.find(root_suffix) {
            let sf_root = &parent[..sf_pos + root_suffix.len()];
            let need_root = map_lock.read().ok().is_some_and(|m| !m.contains_key(sf_root));
            if need_root {
                let root_entry = scan_dir(sf_root);
                let is_missing = matches!(root_entry, DirEntry::Missing);
                if let Ok(mut map) = map_lock.write() {
                    map.entry(sf_root.to_string()).or_insert(root_entry);
                }
                if is_missing {
                    return Some(false);
                }
            }
        }
    }
    let entry = scan_dir(parent);
    let mut to_prewarm: Vec<String> = Vec::new();
    let ans = match &entry {
        DirEntry::Missing => false,
        DirEntry::Present { files, dirs } => {
            let bulk = PERF_CACHE_ENABLED.load(Relaxed);
            let hints = OPEN_AHEAD.load(Relaxed) && super::open_cost::slow_local_load();
            if (bulk || hints) && is_indexable_asset_path(parent) {
                for f in files {
                    if is_prewarmable_ext(f) {
                        let path = format!("{parent}\\{f}");
                        if bulk || (f != leaf && !held_out(&path) && BASE_DIR_LOWER.get().is_some_and(|base| hint_allowed(&path,base))) {
                            to_prewarm.push(path);
                        }
                    }
                }
            }
            if want_dir { dirs.contains(leaf) } else { files.contains(leaf) }
        }
    };
    if let Ok(mut map) = map_lock.write() {
        map.insert(parent.to_string(), entry);
    }
    if !to_prewarm.is_empty() {
        enqueue_prewarm(to_prewarm);
    }
    Some(ans)
}

unsafe extern "system" fn file_exists_hook(this: *mut c_void, path: *const u16) -> bool {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                if let Some(ans) = lookup_indexed(&norm, false) {
                    if ans {
                        if PERF_CACHE_ENABLED.load(Relaxed) && is_prewarmable_asset(&norm) {
                            enqueue_prewarm(std::iter::once(norm));
                        }
                        return true;
                    }
                    if super::stream_file::is_active() && super::stream_file::file_exists(&norm) {
                        return true;
                    }
                    return false;
                }
            }
        }
    }
    unsafe { ORIG_FILE_EXISTS.get().unwrap()(this, path) }
}

unsafe extern "system" fn dir_exists_hook(this: *mut c_void, path: *const u16) -> bool {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                if let Some(ans) = lookup_indexed(&norm, true) {
                    if ans {
                        return true;
                    }
                    if super::stream_file::is_active() && super::stream_file::dir_exists(&norm) {
                        return true;
                    }
                    return false;
                }
            }
        }
    }
    unsafe { ORIG_DIR_EXISTS.get().unwrap()(this, path) }
}

unsafe extern "system" fn file_size_hook(this: *mut c_void, path: *const u16) -> i64 {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                if PERF_CACHE_ENABLED.load(Relaxed) {
                    if let Some(len) = mem_file::cached_len(&norm) {
                        return len;
                    }
                }
                if lookup_indexed(&norm, false) == Some(false) {
                    if super::stream_file::is_active() {
                        if let Some(sz) = super::stream_file::file_size(&norm) {
                            return sz;
                        }
                    }
                    FILE_SIZE_FAST_MISSES.fetch_add(1, Relaxed);
                    return -1;
                }
            }
        }
    }
    unsafe { ORIG_FILE_SIZE.get().unwrap()(this, path) }
}

unsafe extern "system" fn is_read_only_hook(this: *mut c_void, path: *const u16) -> bool {
    if super::stream_file::is_active() {
        if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
            if let Some(norm) = normalize_path(&raw, base) {
                if is_indexable_asset_path(&norm)
                    && lookup_indexed(&norm, false) == Some(false)
                    && super::stream_file::file_exists(&norm)
                {
                    return true;
                }
            }
        }
    }
    unsafe { ORIG_IS_READ_ONLY.get().unwrap()(this, path) }
}

unsafe extern "system" fn get_timestamp_hook(
    this: *mut c_void,
    out: *mut i64,
    path: *const u16,
) -> *mut i64 {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) && lookup_indexed(&norm, false) == Some(false) {
                if super::stream_file::is_active() {
                    if let Some(ticks) = super::stream_file::get_timestamp(&norm) {
                        if !out.is_null() {
                            unsafe { *out = ticks };
                        }
                        return out;
                    }
                }
                TIMESTAMP_FAST_MISSES.fetch_add(1, Relaxed);
                if !out.is_null() {
                    unsafe { *out = 0 };
                }
                return out;
            }
        }
    }
    unsafe { ORIG_GET_TIMESTAMP.get().unwrap()(this, out, path) }
}

unsafe extern "system" fn get_access_timestamp_hook(
    this: *mut c_void,
    out: *mut i64,
    path: *const u16,
) -> *mut i64 {
    if super::stream_file::is_active() {
        if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
            if let Some(norm) = normalize_path(&raw, base) {
                if is_indexable_asset_path(&norm) && lookup_indexed(&norm, false) == Some(false) {
                    if let Some(ticks) = super::stream_file::get_timestamp(&norm) {
                        if !out.is_null() {
                            unsafe { *out = ticks };
                        }
                        return out;
                    }
                }
            }
        }
    }
    unsafe { ORIG_GET_ACCESS_TIMESTAMP.get().unwrap()(this, out, path) }
}

unsafe extern "system" fn open_read_hook(this: *mut c_void, path: *const u16) -> *mut c_void {
    let perf_cache = PERF_CACHE_ENABLED.load(Relaxed);
    if perf_cache {
        crate::focusfix::pump_dwm_heartbeat_if_stalled();
    }
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                if lookup_indexed(&norm, false) == Some(false) {
                    if super::stream_file::is_active() {
                        let handle = super::stream_file::open_read(&norm);
                        if !handle.is_null() {
                            record_asset_opened(norm);
                            return handle;
                        }
                    }
                    OPEN_READ_FAST_MISSES.fetch_add(1, Relaxed);
                    return std::ptr::null_mut();
                }
                if perf_cache && is_prewarmable_asset(&norm)
                    && crate::in_shootergame()
                    && !crate::has_switch("-noarkmemfile")
                {
                    if let Some(data) = mem_file::get_cached(&norm) {
                        record_asset_opened(norm);
                        return FMemFileHandle::into_raw(data);
                    }
                    if mem_file::is_enabled() {
                        if let Some(buf) = read_file_into_vec(&norm, SYNC_BULK_READ_MAX_BYTES, false) {
                            let len = buf.len();
                            let data = Arc::new(buf);
                            mem_file::record_sync_bulk_read(len);
                            record_asset_opened(norm.clone());
                            let _ = mem_file::put_cached(norm, Arc::clone(&data));
                            return FMemFileHandle::into_raw(data);
                        }
                    }
                }
                let control = held_out(&norm);
                record_asset_opened(norm);
                return windows_open(this, path, true, control);
            }
        }
    }
    windows_open(this, path, false, false)
}

// Time the original call itself. Sampling only engine frames cannot distinguish
// waiting for Windows from spending CPU in the hook or streaming fallback.
fn windows_open(this: *mut c_void, path: *const u16, indexed: bool, control: bool) -> *mut c_void {
    let orig = ORIG_OPEN_READ.get().unwrap();
    let start = std::time::Instant::now();
    let handle = unsafe { orig(this, path) };
    super::open_cost::record(indexed, control, handle.is_null(), start.elapsed());
    handle
}

/// Scans a local directory preserving original Windows filename casing (returns `None` if absent).
fn scan_dir_orig_case(dir: &str) -> Option<Vec<(String, bool)>> {
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
    let mut pattern: Vec<u16> = dir.encode_utf16().collect();
    pattern.push(b'\\' as u16);
    pattern.push(b'*' as u16);
    pattern.push(0);
    let mut data: Win32FindDataW = unsafe { std::mem::zeroed() };
    let h = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
    if h == INVALID_HANDLE || h.is_null() {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let len = data
            .file_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.file_name.len());
        let name = String::from_utf16_lossy(&data.file_name[..len]);
        if name != "." && name != ".." {
            let is_dir = (data.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
            out.push((name, is_dir));
        }
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    Some(out)
}

/// Invokes `IPlatformFile::FDirectoryVisitor::Visit(const TCHAR*, bool)` via verified vtable slot 0.
#[inline]
unsafe fn call_directory_visitor(visitor: *mut c_void, full_path: &str, is_dir: bool) -> bool {
    if visitor.is_null() {
        return false;
    }
    let vtable = unsafe { *(visitor as *const *const DirectoryVisitorVisitFn) };
    if vtable.is_null() {
        return false;
    }
    let visit_fn = unsafe { *vtable };
    let wide: Vec<u16> = full_path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { visit_fn(visitor, wide.as_ptr(), is_dir) }
}

/// Merges local and virtual directory entries without duplicates, preserving caller's prefix
/// (`prefix/LeafName`) matching `FWindowsPlatformFile::IterateDirectory` (`022a36a0`).
pub(crate) fn merge_and_visit_dir<F>(
    raw_dir: &str,
    local_entries: Option<&[(String, bool)]>,
    virtual_entries: Option<&[ark_stream::origin::DirChild]>,
    mut visit: F,
) -> bool
where
    F: FnMut(&str, bool) -> bool,
{
    if local_entries.is_none() && virtual_entries.is_none() {
        return false;
    }
    let prefix = raw_dir.trim_end_matches(['/', '\\']);
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(locals) = local_entries {
        for (name, is_dir) in locals {
            if seen.insert(name.to_ascii_lowercase()) {
                let full = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                if !visit(&full, *is_dir) {
                    return false;
                }
            }
        }
    }
    if let Some(virts) = virtual_entries {
        for child in virts {
            if seen.insert(child.lower_name.clone()) {
                let full = if prefix.is_empty() {
                    child.name.clone()
                } else {
                    format!("{prefix}/{}", child.name)
                };
                if !visit(&full, child.is_dir) {
                    return false;
                }
            }
        }
    }
    true
}

unsafe extern "system" fn iterate_directory_hook(
    this: *mut c_void,
    dir: *const u16,
    visitor: *mut c_void,
) -> bool {
    if super::stream_file::is_active() {
        if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(dir, 1024)) {
            if let Some(norm) = normalize_path(&raw, base) {
                if let Some(virts) = super::stream_file::list_dir(&norm) {
                    let locals = scan_dir_orig_case(&norm);
                    return merge_and_visit_dir(
                        &raw,
                        locals.as_deref(),
                        Some(virts.as_slice()),
                        |full, is_dir| unsafe { call_directory_visitor(visitor, full, is_dir) },
                    );
                }
            }
        }
    }
    unsafe { ORIG_ITERATE_DIRECTORY.get().unwrap()(this, dir, visitor) }
}

fn maybe_invalidate_path(path: *const u16) {
    if let (Some(base), Some(raw)) = (BASE_DIR_LOWER.get(), wide_ptr_to_string(path, 1024)) {
        if let Some(norm) = normalize_path(&raw, base) {
            if is_indexable_asset_path(&norm) {
                invalidate_file_index();
            }
        }
    }
}

unsafe extern "system" fn delete_file_hook(this: *mut c_void, path: *const u16) -> bool {
    maybe_invalidate_path(path);
    unsafe { ORIG_DELETE_FILE.get().unwrap()(this, path) }
}

unsafe extern "system" fn move_file_hook(this: *mut c_void, to: *const u16, from: *const u16) -> bool {
    maybe_invalidate_path(to);
    maybe_invalidate_path(from);
    unsafe { ORIG_MOVE_FILE.get().unwrap()(this, to, from) }
}

unsafe extern "system" fn open_write_hook(this: *mut c_void, path: *const u16, append: bool, allow_read: bool) -> *mut c_void {
    maybe_invalidate_path(path);
    unsafe { ORIG_OPEN_WRITE.get().unwrap()(this, path, append, allow_read) }
}

unsafe extern "system" fn create_dir_hook(this: *mut c_void, path: *const u16) -> bool {
    maybe_invalidate_path(path);
    unsafe { ORIG_CREATE_DIR.get().unwrap()(this, path) }
}

unsafe extern "system" fn delete_dir_hook(this: *mut c_void, path: *const u16) -> bool {
    maybe_invalidate_path(path);
    unsafe { ORIG_DELETE_DIR.get().unwrap()(this, path) }
}

pub(super) fn install(perf_cache_enabled: bool, perf: bool) {
    let hints = perf && !perf_cache_enabled && super::stream_file::is_active()
        && crate::in_shootergame() && !crate::has_switch("-noarkprewarm");
    OPEN_AHEAD.store(hints, Relaxed);
    BENCH_CONTROL.store(hints && std::env::var_os("ARK_BENCH_OPEN_CONTROL").is_some_and(|v| v == "1"), Relaxed);
    PERF_CACHE_ENABLED.store(perf_cache_enabled, std::sync::atomic::Ordering::Release);
    let Some(vt) = crate::ue::sym("??_7FWindowsPlatformFile@@6B@") else {
        crate::log("loadfix: no FWindowsPlatformFile vtable for file index");
        return;
    };
    let exe_dir = crate::exe_dir().to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let _ = BASE_DIR_LOWER.set(exe_dir);
    let _ = dir_index();

    let mut patched = 0usize;
    let mut patch = |sym_name: &str, hook: usize, keep: &dyn Fn(usize)| {
        let Some(f) = crate::ue::sym(sym_name) else { return };
        keep(f);
        if unsafe { crate::host::hook_vtable_cached(vt, 64, f, hook) }.is_ok() {
            patched += 1;
        }
    };

    unsafe {
        patch("?FileExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", file_exists_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_FILE_EXISTS.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?DirectoryExists@FWindowsPlatformFile@@UEAA_NPEB_W@Z", dir_exists_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DIR_EXISTS.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?FileSize@FWindowsPlatformFile@@UEAA_JPEB_W@Z", file_size_hook as FileSizeFn as usize, &|f| {
            let _ = ORIG_FILE_SIZE.set(std::mem::transmute::<usize, FileSizeFn>(f));
        });
        patch("?IsReadOnly@FWindowsPlatformFile@@UEAA_NPEB_W@Z", is_read_only_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_IS_READ_ONLY.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?GetTimeStamp@FWindowsPlatformFile@@UEAA?AUFDateTime@@PEB_W@Z", get_timestamp_hook as GetTimeStampFn as usize, &|f| {
            let _ = ORIG_GET_TIMESTAMP.set(std::mem::transmute::<usize, GetTimeStampFn>(f));
        });
        patch("?GetAccessTimeStamp@FWindowsPlatformFile@@UEAA?AUFDateTime@@PEB_W@Z", get_access_timestamp_hook as GetTimeStampFn as usize, &|f| {
            let _ = ORIG_GET_ACCESS_TIMESTAMP.set(std::mem::transmute::<usize, GetTimeStampFn>(f));
        });
        patch("?OpenRead@FWindowsPlatformFile@@UEAAPEAVIFileHandle@@PEB_W@Z", open_read_hook as OpenReadFn as usize, &|f| {
            let _ = ORIG_OPEN_READ.set(std::mem::transmute::<usize, OpenReadFn>(f));
        });
        patch("?IterateDirectory@FWindowsPlatformFile@@UEAA_NPEB_WAEAVFDirectoryVisitor@IPlatformFile@@@Z", iterate_directory_hook as IterateDirectoryFn as usize, &|f| {
            let _ = ORIG_ITERATE_DIRECTORY.set(std::mem::transmute::<usize, IterateDirectoryFn>(f));
        });
        patch("?DeleteFile@FWindowsPlatformFile@@UEAA_NPEB_W@Z", delete_file_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DELETE_FILE.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?MoveFile@FWindowsPlatformFile@@UEAA_NPEB_W0@Z", move_file_hook as MoveFileFn as usize, &|f| {
            let _ = ORIG_MOVE_FILE.set(std::mem::transmute::<usize, MoveFileFn>(f));
        });
        patch("?OpenWrite@FWindowsPlatformFile@@UEAAPEAVIFileHandle@@PEB_W_N1@Z", open_write_hook as OpenWriteFn as usize, &|f| {
            let _ = ORIG_OPEN_WRITE.set(std::mem::transmute::<usize, OpenWriteFn>(f));
        });
        patch("?CreateDirectory@FWindowsPlatformFile@@UEAA_NPEB_W@Z", create_dir_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_CREATE_DIR.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
        patch("?DeleteDirectory@FWindowsPlatformFile@@UEAA_NPEB_W@Z", delete_dir_hook as PathBoolFn as usize, &|f| {
            let _ = ORIG_DELETE_DIR.set(std::mem::transmute::<usize, PathBoolFn>(f));
        });
    }
    // Bench hatch: ARK_BENCH_NO_FIND_PKG=1 leaves the detour out entirely (stock-baseline legs).
    if std::env::var_os("ARK_BENCH_NO_FIND_PKG").is_some_and(|v| v == "1") {
        crate::log("loadfix: FindPackageFileWithoutExtension detour skipped (ARK_BENCH_NO_FIND_PKG=1)");
        crate::log(&format!(
            "loadfix: FWindowsPlatformFile {} installed ({patched} vtable slots)",
            if perf_cache_enabled { "directory index" } else { "stream-only VFS" }
        ));
        return;
    }
    match crate::ue::sym(SYM_FIND_PACKAGE_FILE) {
        Some(addr) => {
            match unsafe {
                crate::host::hook_detour(
                    addr,
                    PROLOGUE_FIND_PACKAGE_FILE,
                    game_toolkit::call::fn_addr(find_package_file_hook as FindPackageFn),
                    FIND_PACKAGE_ORIG.slot(),
                )
            } {
                Ok(_) => crate::log("loadfix: FindPackageFileWithoutExtension index detour installed"),
                Err(e) => crate::log(&format!("loadfix: FindPackageFileWithoutExtension detour skipped ({e})")),
            }
        }
        None => crate::log("loadfix: FindPackageFileWithoutExtension symbol not found (stock path kept)"),
    }
    crate::log(&format!(
        "loadfix: FWindowsPlatformFile {} installed ({patched} vtable slots)",
        if perf_cache_enabled { "directory index" } else { "stream-only VFS" }
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_exclude_mutable_and_outside_paths() {
        let base = r"c:\tiny\shootergame\binaries\win64";
        assert!(hint_allowed(r"c:\tiny\shootergame\content\assets\a.uasset",base));
        for p in [r"d:\tiny\shootergame\content\a.uasset",r"c:\tiny\shootergame\content\mods\a.uasset",
                  r"c:\tiny\shootergame\content\..\a.uasset",r"c:\tiny\shootergame\saved\a.umap",
                  r"c:\tiny\engine\content\a.ini",r"c:\tiny\engine\content\a:stream.uasset"] {
            assert!(!hint_allowed(p,base));
        }
    }

    #[test]
    fn normalized_keys_preserve_root_parent_and_non_ascii_rules() {
        let base = r"C:\Game\\ShooterGame\.\Binaries\Win64\";
        for (path, expected) in [
            ("../../../ENGINE/A.uasset", r"c:\game\engine\a.uasset"),
            ("..//.././../..//../..", "c:"),
            (r"\\?\D:\MiXeD\Üß\..\Ö.umap", r"d:\mixed\Ö.umap"),
            (r"  E:Foo//bar\..  ", r"e:\foo"),
            ("./a/.", r"c:\game\shootergame\binaries\win64\a"),
        ] {
            assert_eq!(normalize_path(path, base).as_deref(), Some(expected));
        }
    }

    #[test]
    fn normalize_path_and_indexable_filter() {
        let base = r"z:\srv\ark\winclient\slots\1\game\shootergame\binaries\win64";
        let rel = "../../../ShooterGame/SeekFreeContent/Maps/TheIsland.umap";
        let norm = normalize_path(rel, base).unwrap();
        assert_eq!(norm, r"z:\srv\ark\winclient\slots\1\game\shootergame\seekfreecontent\maps\theisland.umap");
        assert!(is_indexable_asset_path(&norm));

        let engine_sf = normalize_path("../../../Engine/SeekFreeContent/Shaders/Base.sm4", base).unwrap();
        assert!(is_indexable_asset_path(&engine_sf));
        assert!(is_prewarmable_asset(&engine_sf));

        let sg_plugin = normalize_path("../../../ShooterGame/Plugins/ModA/Content/Mesh.uasset", base).unwrap();
        assert!(is_indexable_asset_path(&sg_plugin));
        assert!(is_prewarmable_asset(&sg_plugin));

        let eng_plugin = normalize_path("../../../Engine/Plugins/TrueSky/Content/Cloud.uasset", base).unwrap();
        assert!(is_indexable_asset_path(&eng_plugin));
        assert!(is_prewarmable_asset(&eng_plugin));

        let saved = normalize_path("../../../ShooterGame/Saved/Logs/ShooterGame.log", base).unwrap();
        assert!(!is_indexable_asset_path(&saved));
        assert!(!is_prewarmable_asset(&saved));

        let (p, l) = split_parent_leaf(&norm).unwrap();
        assert_eq!(p, r"z:\srv\ark\winclient\slots\1\game\shootergame\seekfreecontent\maps");
        assert_eq!(l, "theisland.umap");
    }

    #[test]
    fn open_read_fast_miss_skips_only_definitely_missing_indexed_assets() {
        let base = r"c:\steam\ark\shootergame\binaries\win64";

        // Missing asset in SeekFreeContent, Content, or Plugins -> fast-miss (skip CreateFileW).
        assert!(should_fast_miss_open_read("../../../ShooterGame/SeekFreeContent/Mods/123/Missing.uasset", base, |_| Some(false)));
        assert!(should_fast_miss_open_read("../../../ShooterGame/Content/PrimalEarth/Missing.uasset", base, |_| Some(false)));
        assert!(should_fast_miss_open_read("../../../Engine/SeekFreeContent/Missing.uasset", base, |_| Some(false)));
        assert!(should_fast_miss_open_read("../../../ShooterGame/Plugins/Foo/Missing.uasset", base, |_| Some(false)));
        assert!(should_fast_miss_open_read("../../../Engine/Plugins/Bar/Missing.uasset", base, |_| Some(false)));

        // Present or uncertain asset -> never fast-miss, fall through to CreateFileW.
        assert!(!should_fast_miss_open_read("../../../ShooterGame/Content/PrimalEarth/Exists.uasset", base, |_| Some(true)));
        assert!(!should_fast_miss_open_read("../../../ShooterGame/Content/PrimalEarth/Unknown.uasset", base, |_| None));

        // Non-asset paths (Saved, Config, UNC) must never query the index or fast-miss.
        let mut called = false;
        assert!(!should_fast_miss_open_read("../../../ShooterGame/Saved/Config/GameUserSettings.ini", base, |_| {
            called = true;
            Some(false)
        }));
        assert!(!should_fast_miss_open_read(r"\\fileserver\share\ShooterGame\Content\x.uasset", base, |_| {
            called = true;
            Some(false)
        }));
        assert!(!called);
    }

    #[test]
    fn prewarm_queue_filters_dedups_bounds_and_shuts_down() {
        let mut q = PrewarmQueue::new(2, 3);
        let a = r"c:\ark\shootergame\content\mods\123\a.uasset".to_string();
        let b = r"c:\ark\shootergame\content\mods\123\b.umap".to_string();
        let c = r"c:\ark\engine\plugins\p\c.sm4".to_string();
        let txt = r"c:\ark\shootergame\content\mods\123\readme.txt".to_string();
        let saved = r"c:\ark\shootergame\saved\save.uasset".to_string();

        // Rejects non-asset extensions and non-asset folders.
        assert!(!q.push(txt));
        assert!(!q.push(saved));
        assert_eq!(q.len(), 0);

        // Enqueues valid assets and deduplicates repeats.
        assert!(q.push(a.clone()));
        assert!(!q.push(a.clone()));
        assert!(q.push(b.clone()));
        assert_eq!(q.len(), 2);

        // Bounded queue rejects third item while full.
        assert!(!q.push(c.clone()));
        assert_eq!(q.pop().as_deref(), Some(a.as_str()));

        // Once space frees up, c is accepted; a is still deduplicated by `seen`.
        assert!(!q.push(a));
        assert!(q.push(c.clone()));
        assert_eq!(q.pop().as_deref(), Some(b.as_str()));
        assert_eq!(q.pop().as_deref(), Some(c.as_str()));

        // `seen` cap (3) reached -> rejects new distinct items.
        assert!(!q.push(r"c:\ark\shootergame\content\d.uasset".into()));

        // Shutdown clears queue and rejects further pushes.
        q.mark_shutdown();
        assert_eq!(q.len(), 0);
        assert!(!q.push(r"c:\ark\shootergame\content\e.uasset".into()));
    }

    #[test]
    fn prewarm_queue_supports_uexp_and_push_front_priority() {
        let mut q = PrewarmQueue::new(4, 8);
        let bg = r"c:\ark\shootergame\content\primalearth\bg.uasset".to_string();
        let mod_uexp = r"c:\ark\shootergame\content\mods\1404697612\data.uexp".to_string();
        assert!(is_prewarmable_asset(&mod_uexp));
        assert!(q.push(bg.clone()));
        assert!(q.push_front(mod_uexp.clone()));
        assert_eq!(q.pop().as_deref(), Some(mod_uexp.as_str()));
        assert_eq!(q.pop().as_deref(), Some(bg.as_str()));
    }

    #[test]
    fn iterate_directory_merges_local_and_virtual_via_slot0_visitor_without_dups() {
        #[repr(C)]
        struct MockVisitorVtable {
            visit: DirectoryVisitorVisitFn,
        }
        #[repr(C)]
        struct MockVisitor {
            vtable: *const MockVisitorVtable,
            seen: Vec<(String, bool)>,
            stop_after: usize,
        }
        unsafe extern "system" fn mock_visit(
            this: *mut c_void,
            path: *const u16,
            is_dir: bool,
        ) -> bool {
            let v = unsafe { &mut *(this as *mut MockVisitor) };
            let s = wide_ptr_to_string(path, 512).unwrap_or_default();
            v.seen.push((s, is_dir));
            v.seen.len() < v.stop_after
        }
        static VT: MockVisitorVtable = MockVisitorVtable { visit: mock_visit };

        let locals = vec![
            ("Cookinfo.bin".to_string(), false),
            ("Splash".to_string(), true),
        ];
        let virts = vec![
            ark_stream::origin::DirChild {
                name: "cookinfo.bin".into(),
                lower_name: "cookinfo.bin".into(),
                is_dir: false,
            },
            ark_stream::origin::DirChild {
                name: "PrimalEarth".into(),
                lower_name: "primalearth".into(),
                is_dir: true,
            },
            ark_stream::origin::DirChild {
                name: "Maps".into(),
                lower_name: "maps".into(),
                is_dir: true,
            },
        ];

        let mut visitor = MockVisitor {
            vtable: &VT,
            seen: Vec::new(),
            stop_after: 100,
        };
        let vptr = (&mut visitor as *mut MockVisitor).cast::<c_void>();
        let ok = merge_and_visit_dir(
            "../../../ShooterGame/Content/",
            Some(&locals),
            Some(&virts),
            |full, is_dir| unsafe { call_directory_visitor(vptr, full, is_dir) },
        );
        assert!(ok);
        assert_eq!(
            visitor.seen,
            vec![
                ("../../../ShooterGame/Content/Cookinfo.bin".into(), false),
                ("../../../ShooterGame/Content/Splash".into(), true),
                ("../../../ShooterGame/Content/PrimalEarth".into(), true),
                ("../../../ShooterGame/Content/Maps".into(), true),
            ]
        );

        // Early stop when Visit returns false must abort iteration and return false.
        let mut stopper = MockVisitor {
            vtable: &VT,
            seen: Vec::new(),
            stop_after: 2,
        };
        let sptr = (&mut stopper as *mut MockVisitor).cast::<c_void>();
        let ok2 = merge_and_visit_dir(
            "../../../ShooterGame/Content",
            Some(&locals),
            Some(&virts),
            |full, is_dir| unsafe { call_directory_visitor(sptr, full, is_dir) },
        );
        assert!(!ok2);
        assert_eq!(stopper.seen.len(), 2);
    }

    #[test]
    fn all_13_maps_and_mods_normalize_index_and_enumerate_virtually() {
        let base = r"c:\steam\ark\shootergame\binaries\win64";

        // Extended-length Win32 local paths (`\\?\C:\...`) normalize cleanly while UNC paths stay bypassed.
        let ext = r"\\?\C:\Steam\ARK\ShooterGame\Content\Mods\FjordurOfficial\Asgard_Landscape_sharedassets\Tile.uasset";
        let norm_ext = normalize_path(ext, base).unwrap();
        assert_eq!(
            norm_ext,
            r"c:\steam\ark\shootergame\content\mods\fjordurofficial\asgard_landscape_sharedassets\tile.uasset"
        );
        assert!(is_indexable_asset_path(&norm_ext));
        assert!(normalize_path(r"\\?\UNC\fileserver\share\x.uasset", base).is_none());
        assert!(normalize_path(r"\\fileserver\share\x.uasset", base).is_none());

        // Every one of the 13 official map discovery & asset paths + Workshop .mod descriptor paths
        // resolves inside `is_indexable_asset_path` so local fast-miss + virtual `-arkstream` fallback triggers.
        let all_13_and_mod_paths = [
            "../../../ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap",
            "../../../ShooterGame/Content/Mods/TheCenter/TheCenter.umap",
            "../../../ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap",
            "../../../ShooterGame/Content/ScorchedEarth/Dinos/Wyvern/Wyvern_Character_BP.uasset",
            "../../../ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap",
            "../../../ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap",
            "../../../ShooterGame/Content/Aberration/Dinos/RockDrake/RockDrake_Character_BP.uasset",
            "../../../ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap",
            "../../../ShooterGame/Content/Mods/Valguero/Valguero_P.umap",
            "../../../ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap",
            "../../../ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap",
            "../../../ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap",
            "../../../ShooterGame/Content/Mods/LostIsland/LostIsland.umap",
            "../../../ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap",
            "../../../ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap",
            "../../../ShooterGame/Content/Mods/1404697612.mod",
            "../../../ShooterGame/Content/Mods/1404697612/mod.info",
            "../../../ShooterGame/Content/Mods/1404697612/PrimalGameData_BP.uasset",
        ];

        for rel in all_13_and_mod_paths {
            let norm = normalize_path(rel, base).unwrap();
            assert!(is_indexable_asset_path(&norm), "not indexable: {rel} -> {norm}");
            assert!(
                should_fast_miss_open_read(rel, base, |_| Some(false)),
                "missing local path must hit fast-miss / stream fallback: {rel}"
            );
            // Case-insensitive parity: uppercase path normalizes identically
            let upper = normalize_path(&rel.to_ascii_uppercase(), base).unwrap();
            assert_eq!(upper, norm, "case-insensitive norm mismatch for {rel}");
        }

        // Virtual-only directory enumeration (0 local entries!) for Content/Mods discovers all 6 DLC map dirs + .mod descriptors
        let virts = vec![
            ark_stream::origin::DirChild { name: "1404697612.mod".into(), lower_name: "1404697612.mod".into(), is_dir: false },
            ark_stream::origin::DirChild { name: "1404697612".into(), lower_name: "1404697612".into(), is_dir: true },
            ark_stream::origin::DirChild { name: "CrystalIsles".into(), lower_name: "crystalisles".into(), is_dir: true },
            ark_stream::origin::DirChild { name: "FjordurOfficial".into(), lower_name: "fjordurofficial".into(), is_dir: true },
            ark_stream::origin::DirChild { name: "LostIsland".into(), lower_name: "lostisland".into(), is_dir: true },
            ark_stream::origin::DirChild { name: "Ragnarok".into(), lower_name: "ragnarok".into(), is_dir: true },
            ark_stream::origin::DirChild { name: "TheCenter".into(), lower_name: "thecenter".into(), is_dir: true },
            ark_stream::origin::DirChild { name: "Valguero".into(), lower_name: "valguero".into(), is_dir: true },
        ];
        let mut collected: Vec<(String, bool)> = Vec::new();
        let ok = merge_and_visit_dir(
            "../../../ShooterGame/Content/Mods/",
            None,
            Some(&virts),
            |full, is_dir| {
                collected.push((full.to_string(), is_dir));
                true
            },
        );
        assert!(ok);
        assert_eq!(collected.len(), 8);
        assert!(collected.iter().any(|(p, d)| p == "../../../ShooterGame/Content/Mods/1404697612.mod" && !*d));
        assert!(collected.iter().any(|(p, d)| p == "../../../ShooterGame/Content/Mods/FjordurOfficial" && *d));
        assert!(collected.iter().any(|(p, d)| p == "../../../ShooterGame/Content/Mods/Ragnarok" && *d));
    }

    #[test]
    fn find_package_candidate_answers_only_unambiguous_index_hits() {
        let base = r"c:\game\shootergame\binaries\win64";
        let raw = r"..\..\..\ShooterGame\Content\PrimalEarth\CoreBlueprints\Foo";
        fn with<'a>(present: &'a [&'a str]) -> impl Fn(&str) -> Option<bool> + 'a {
            move |norm: &str| Some(present.iter().any(|p| norm.ends_with(p)))
        }
        // Exactly one extension present: answered, original casing/ext preserved.
        assert_eq!(
            find_package_candidate(raw, base, &with(&[r"foo.uasset"])).as_deref(),
            Some(r"..\..\..\ShooterGame\Content\PrimalEarth\CoreBlueprints\Foo.uasset")
        );
        assert_eq!(
            find_package_candidate(raw, base, &with(&[r"foo.umap"])).as_deref(),
            Some(r"..\..\..\ShooterGame\Content\PrimalEarth\CoreBlueprints\Foo.umap")
        );
        // Both present, none present, unknown lookup, and empty input: caller falls through to stock.
        assert_eq!(find_package_candidate(raw, base, &with(&[r"foo.uasset", r"foo.umap"])), None);
        assert_eq!(find_package_candidate(raw, base, &with(&[])), None);
        assert_eq!(find_package_candidate(raw, base, &|_| None), None);
        assert_eq!(find_package_candidate("", base, &with(&[r".uasset"])), None);
    }
}

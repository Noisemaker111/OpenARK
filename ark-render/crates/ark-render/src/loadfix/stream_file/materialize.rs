//! Background unpacker for streamed files (Jon, Dec 13 2026): a file the game has read in
//! full through the stream is written unpacked to its real mirror path in the Tiny folder.
//! From then on the directory index answers `exists` from disk and UE4 reads a real local
//! file at native NVMe speed, with no per-read VFS work and no decompression.
//!
//! One copy, no extra downloads (Stage 95, Dec 14 2026; `ark_stream::origin::local_copies`):
//! - A file is queued only when the game closes its last handle on it and every block is
//!   already in the download cache (`OriginClient::on_file_complete`). Assembly reads the
//!   cache through a no-fetch handle (`open_read_cached`), so the unpacker downloads nothing.
//!   A file the game read in part stays in the cache, holding only the blocks it read.
//!   Before this, a file counted as loaded on open and the unpacker fetched every unread
//!   byte: Jon's first TheIsland session opened 39 GB, the game read 12.3 GiB, and the
//!   unpacker downloaded the rest (cache 12.5 -> 23.1 GiB, ~1.3 GB before spawn).
//! - Once the file is in place its cached blocks are released (`release_local_file`), and
//!   each launch drops blocks of files already unpacked (`dedupe_local_copies`, in
//!   `stream_file.rs`). Before this, Jon's Tiny folder held both: 38.4 GiB unpacked plus a
//!   23.1 GiB cache of the same files.
//! - Its reads are background reads (`open_read_background`), never the game's: before
//!   Dec 14 2026 the Tiny panel counted Jon's first unpack (34,313 files, 39,349 MiB) as the
//!   game loading.
//!
//! Writes go to `<path>.arkmat-tmp` and rename into place, so a crash or hot-swap never
//! leaves a torn asset. Two below-normal-priority workers; `-noarkmaterialize` disables it.
//! Writes stop while the Tiny drive has less than `MIN_FREE_BYTES` free (the file keeps
//! streaming from the cache).
//!
//! Until Dec 14 2026 the gate compared asset paths with the exe dir (`...\Binaries\Win64`)
//! instead of the Tiny root, so nothing ever materialized.

use std::collections::HashSet;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use ark_stream::origin::OriginClient;

const WORKERS: usize = 2;
const CHUNK_BYTES: usize = 1024 * 1024;
const TMP_SUFFIX: &str = ".arkmat-tmp";
/// Never fill the drive: below this much free space a file stays streamed instead.
const MIN_FREE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
}

struct Queue {
    pending: VecDeque<String>,
    seen: HashSet<String>,
    shutdown: bool,
}

struct Pool {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    started: AtomicBool,
}

static POOL: OnceLock<Pool> = OnceLock::new();
static FILES_DONE: AtomicU64 = AtomicU64::new(0);
static BYTES_DONE: AtomicU64 = AtomicU64::new(0);
static FILES_FAILED: AtomicU64 = AtomicU64::new(0);
static FILES_LOGGED: AtomicU64 = AtomicU64::new(0);
static LOW_DISK_LOGGED: AtomicBool = AtomicBool::new(false);
static ROOT_LOWER: OnceLock<String> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| Pool {
        shared: Arc::new((
            Mutex::new(Queue { pending: VecDeque::new(), seen: HashSet::new(), shutdown: false }),
            Condvar::new(),
        )),
        started: AtomicBool::new(false),
    })
}

/// The Tiny folder (`<root>\ShooterGame\Binaries\Win64` -> `<root>`), normalized like the
/// paths the VFS hooks see (lowercase, `\`-separated). Empty when the exe dir is too shallow,
/// which matches nothing.
pub(super) fn tiny_root_lower(exe_dir: &Path) -> String {
    ark_stream::steam_origin::tiny_root_from_exe_dir(exe_dir)
        .map(|r| r.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase())
        .unwrap_or_default()
}

fn root_lower() -> &'static str {
    ROOT_LOWER.get_or_init(|| tiny_root_lower(&crate::exe_dir()))
}

/// Pure gate: only read-only asset trees inside our own Tiny folder materialize.
/// `norm` is the payload-normalized (lowercase, `\`-separated, absolute) path; `root_lower`
/// is [`tiny_root_lower`].
pub(super) fn should_materialize(norm: &str, root_lower: &str) -> bool {
    if norm.ends_with(TMP_SUFFIX) || root_lower.is_empty() {
        return false;
    }
    let under_root = norm.len() > root_lower.len()
        && norm.starts_with(root_lower)
        && norm.as_bytes().get(root_lower.len()) == Some(&b'\\');
    under_root && super::super::file_index::is_indexable_asset_path(norm)
}

fn free_bytes(dir: &str) -> Option<u64> {
    let w: Vec<u16> = dir.encode_utf16().chain(std::iter::once(0)).collect();
    let mut avail = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
    ok.then_some(avail)
}

/// The payload-normalized absolute path of catalog file `fid` (lowercase, `\`-separated).
pub(super) fn mirror_norm(client: &OriginClient, fid: u32, root_lower: &str) -> Option<String> {
    let rel = client.lower_path(fid)?;
    (!root_lower.is_empty()).then(|| format!("{root_lower}\\{}", rel.replace('/', "\\")))
}

/// `OriginClient::on_file_complete` hook: the game closed its last handle on a fully cached
/// file. Runs on the closing (often game) thread, so only a lock and a push.
pub(super) fn on_file_complete(fid: u32) {
    if let Some(norm) = super::client().and_then(|c| mirror_norm(c, fid, root_lower())) {
        enqueue(&norm);
    }
}

/// Queues one fully read streamed file for unpacking. Cheap on the calling thread: a
/// seen-set insert and no file system call (the worker checks the disk); the first call
/// starts the workers.
pub(super) fn enqueue(norm_path: &str) {
    if crate::has_switch("-noarkmaterialize") || !crate::in_shootergame() {
        return;
    }
    if !should_materialize(norm_path, root_lower()) {
        return;
    }
    let p = pool();
    if let Ok(mut q) = p.shared.0.lock() {
        if q.shutdown || !q.seen.insert(norm_path.to_string()) {
            return;
        }
        q.pending.push_back(norm_path.to_string());
    } else {
        return;
    }
    ensure_started();
    p.shared.1.notify_one();
}

fn ensure_started() {
    let p = pool();
    if p.started.swap(true, Relaxed) {
        return;
    }
    // Never spawn threads before the game thread has started ticking (avoids DllMain lock).
    if crate::focusfix::game_thread_id() == 0 {
        p.started.store(false, Relaxed);
        return;
    }
    let mut spawned = 0usize;
    for idx in 0..WORKERS {
        let shared = Arc::clone(&p.shared);
        let name = format!("ark-materialize-{idx}");
        if std::thread::Builder::new().name(name).spawn(move || worker(shared)).is_ok() {
            spawned += 1;
        }
    }
    if spawned == 0 {
        p.started.store(false, Relaxed);
    }
}

fn worker(shared: Arc<(Mutex<Queue>, Condvar)>) {
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let (lock, cvar) = &*shared;
    loop {
        let next = {
            let Ok(mut q) = lock.lock() else { return };
            while q.pending.is_empty() && !q.shutdown && !crate::host::is_deactivated() {
                let Ok(guard) = cvar.wait(q) else { return };
                q = guard;
            }
            if q.shutdown || crate::host::is_deactivated() {
                return;
            }
            q.pending.pop_front()
        };
        let Some(norm) = next else { continue };
        let Some(client) = super::client() else { continue };
        if free_bytes(root_lower()).is_some_and(|b| b < MIN_FREE_BYTES) {
            if !LOW_DISK_LOGGED.swap(true, Relaxed) {
                crate::log(&format!(
                    "ark-stream: under {} GiB free on the Tiny drive; loaded files stay packed (streamed) instead of unpacked",
                    MIN_FREE_BYTES >> 30
                ));
            }
            continue;
        }
        match materialize_one(client, &norm) {
            Unpack::Written => {
                FILES_DONE.fetch_add(1, Relaxed);
                release(client, &norm);
            }
            Unpack::AlreadyThere => release(client, &norm),
            Unpack::NotCached => {
                // Never fully read: a later full read queues it again.
                if let Ok(mut q) = lock.lock() {
                    q.seen.remove(&norm);
                }
            }
            Unpack::Failed => {
                FILES_FAILED.fetch_add(1, Relaxed);
            }
        }
        if lock.lock().is_ok_and(|q| q.pending.is_empty()) {
            log_progress();
        }
    }
}

/// One line when the queue drains with at least 500 new files written since the last line
/// (the queue drains many times during a load); `stop` logs the session total.
fn log_progress() {
    let files = FILES_DONE.load(Relaxed);
    let last = FILES_LOGGED.load(Relaxed);
    if files < last + 500 || FILES_LOGGED.compare_exchange(last, files, Relaxed, Relaxed).is_err() {
        return;
    }
    crate::log(&format!(
        "ark-stream: {files} loaded file(s) now unpacked on disk ({:.1} MiB, {} failed); later loads read them as local files",
        BYTES_DONE.load(Relaxed) as f64 / 1048576.0,
        FILES_FAILED.load(Relaxed),
    ));
}

/// The unpacked copy is in place: its cached blocks go. A hot-swapped generation leaves that
/// to the next launch (the previous generation may still read this cache with its own index).
fn release(client: &Arc<OriginClient>, norm: &str) {
    if crate::host::is_hotswap() {
        return;
    }
    if let Some(fid) = client.file_id(norm) {
        client.release_local_file(fid);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unpack {
    Written,
    AlreadyThere,
    /// A block is not in the cache; nothing was downloaded and nothing written.
    NotCached,
    Failed,
}

/// Assembles one streamed file unpacked at its mirror path from cached blocks only (never
/// downloads). Writes `<path>.arkmat-tmp` then renames; any failure removes the temp file and
/// leaves the streamed path fully usable.
pub(super) fn materialize_one(client: &Arc<OriginClient>, norm: &str) -> Unpack {
    let dest = Path::new(norm);
    if dest.exists() {
        return Unpack::AlreadyThere;
    }
    let Some(fid) = client.file_id(norm) else { return Unpack::Failed };
    if !client.is_fully_cached(fid) {
        return Unpack::NotCached;
    }
    // A background, cache-only open: no download, and the Tiny panel never sees this read.
    let Some(mut fh) = client.open_read_cached(norm) else { return Unpack::Failed };
    let size = fh.size();
    if size <= 0 {
        return Unpack::Failed;
    }
    let Some(parent) = dest.parent() else { return Unpack::Failed };
    if std::fs::create_dir_all(parent).is_err() {
        return Unpack::Failed;
    }
    let tmp = format!("{norm}{TMP_SUFFIX}");
    let tmp_path = Path::new(&tmp);
    let _ = std::fs::remove_file(tmp_path);
    let mut out = match std::fs::File::create(tmp_path) {
        Ok(f) => f,
        Err(_) => return Unpack::Failed,
    };
    use std::io::Write;
    let total = size as u64;
    let mut written: u64 = 0;
    let mut buf = vec![0u8; CHUNK_BYTES];
    let ok = loop {
        if crate::host::is_deactivated() {
            break false;
        }
        let remain = total - written;
        if remain == 0 {
            break true;
        }
        let want = (remain as usize).min(buf.len());
        if !fh.read(&mut buf[..want]) || out.write_all(&buf[..want]).is_err() {
            break false;
        }
        written += want as u64;
    };
    drop(out);
    // Close the stream handle before the caller releases the cached blocks.
    drop(fh);
    if !ok || written != total {
        let _ = std::fs::remove_file(tmp_path);
        return Unpack::NotCached;
    }
    if dest.exists() {
        let _ = std::fs::remove_file(tmp_path);
        return Unpack::AlreadyThere;
    }
    if std::fs::rename(tmp_path, dest).is_err() {
        let _ = std::fs::remove_file(tmp_path);
        return if dest.exists() { Unpack::AlreadyThere } else { Unpack::Failed };
    }
    BYTES_DONE.fetch_add(total, Relaxed);
    super::super::file_index::note_local_file(norm);
    Unpack::Written
}

/// Stops the workers (payload deactivation) and logs the session totals.
pub(super) fn stop() {
    let p = pool();
    if let Ok(mut q) = p.shared.0.lock() {
        q.shutdown = true;
        q.pending.clear();
    }
    p.shared.1.notify_all();
    let files = FILES_DONE.load(Relaxed);
    if files > 0 {
        crate::log(&format!(
            "ark-stream: materialized {files} loaded file(s) unpacked ({:.1} MiB, {} failed) — later joins read them as real local files",
            BYTES_DONE.load(Relaxed) as f64 / 1048576.0,
            FILES_FAILED.load(Relaxed),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use ark_stream::origin::{OriginClientConfig, OriginIndex, OriginServerHandle};
    use ark_stream::server::NetProfile;

    #[test]
    fn real_tiny_exe_dir_materializes_its_content() {
        // The shape the payload runs with: exe_dir is ...\Binaries\Win64, content sits beside it.
        let exe_dir = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\ARK (Stream)\ShooterGame\Binaries\Win64");
        let root = tiny_root_lower(exe_dir);
        assert_eq!(root, r"c:\program files (x86)\steam\steamapps\common\ark (stream)");
        let rex = r"c:\program files (x86)\steam\steamapps\common\ark (stream)\shootergame\content\primalearth\dinos\rex\rex_character_bp.uasset";
        assert!(should_materialize(rex, &root));
        let engine = r"c:\program files (x86)\steam\steamapps\common\ark (stream)\engine\content\engineresources\black.uasset";
        assert!(should_materialize(engine, &root));
        let win64 = r"c:\program files (x86)\steam\steamapps\common\ark (stream)\shootergame\binaries\win64\x.uasset";
        assert!(!should_materialize(win64, &root));
        assert!(!should_materialize(r"c:\program files (x86)\steam\steamapps\common\ark\shootergame\content\a.uasset", &root));
        assert!(!should_materialize(rex, &tiny_root_lower(Path::new(r"C:\Win64"))), "too-shallow exe dir matches nothing");
    }

    #[test]
    fn should_materialize_only_indexable_asset_trees_under_base() {
        let good = r"c:\ark (stream)\shootergame\content\primalearth\dinos\rex.uasset";
        let base2 = r"c:\ark (stream)";
        assert!(should_materialize(good, base2));
        assert!(!should_materialize(r"c:\ark (stream)\shootergame\saved\config\x.ini", base2));
        assert!(!should_materialize(r"c:\other\shootergame\content\a.uasset", base2));
        assert!(!should_materialize(r"c:\ark (stream)\shootergame\content\a.uasset.arkmat-tmp", base2));
        assert!(!should_materialize(base2, base2));
    }

    #[test]
    fn materialize_one_writes_exact_bytes_and_never_overwrites() {
        let base = std::env::temp_dir().join(format!("ark-materialize-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src_root = base.join("SRC");
        let mirror_root = base.join("MIRROR");
        let content = src_root.join("ShooterGame/Content/PrimalEarth/Dinos");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::create_dir_all(&mirror_root).unwrap();
        let payload: Vec<u8> = (0usize..(300 * 1024 + 17)).map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8).collect();
        std::fs::write(content.join("Rex.uasset"), &payload).unwrap();

        let idx = Arc::new(OriginIndex::scan(&src_root, true).unwrap());
        let mut srv = OriginServerHandle::start(idx, "127.0.0.1:0", NetProfile::LAN, 4 * 1024 * 1024).unwrap();
        let cli = OriginClient::connect(OriginClientConfig {
            server_addr: srv.addr.to_string(),
            base_dir: Some(format!(r"{}\ShooterGame\Binaries\Win64", mirror_root.display())),
            disk_cache_dir: Some(base.join("cache")),
            max_ram_bytes: 4 * 1024 * 1024,
            max_disk_bytes: 64 * 1024 * 1024,
            enable_bg_prefetch: false,
            ..Default::default()
        })
        .unwrap();

        let norm = mirror_root
            .join("ShooterGame/Content/PrimalEarth/Dinos/Rex.uasset")
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase();
        let net = cli.net_misses_count();
        assert_eq!(materialize_one(&cli, &norm), Unpack::NotCached, "an unread file is never unpacked");
        assert_eq!(cli.net_misses_count(), net, "and the unpacker downloads nothing");
        assert!(!Path::new(&norm).exists());

        // The game reads it in full; now it unpacks from the cache alone.
        let mut game = cli.open_read(&norm).unwrap();
        let mut whole = vec![0u8; payload.len()];
        assert!(game.read(&mut whole));
        drop(game);
        let net = cli.net_misses_count();
        assert_eq!(materialize_one(&cli, &norm), Unpack::Written);
        assert_eq!(cli.net_misses_count(), net, "assembly comes from cached blocks");
        let got = std::fs::read(Path::new(&norm)).unwrap();
        assert_eq!(got, payload, "materialized bytes must match the streamed file exactly");
        let fid = cli.file_id(&norm).unwrap();
        assert!(cli.release_local_file(fid) > 0, "the cached copy goes once the unpacked one is in place");
        assert!(!cli.is_fully_cached(fid));

        std::fs::write(Path::new(&norm), b"sentinel").unwrap();
        assert_eq!(materialize_one(&cli, &norm), Unpack::AlreadyThere, "existing dest counts as materialized");
        assert_eq!(std::fs::read(Path::new(&norm)).unwrap(), b"sentinel", "existing file must never be overwritten");
        assert_eq!(mirror_norm(&cli, fid, &tiny_root_lower(Path::new(&format!(r"{}\ShooterGame\Binaries\Win64", mirror_root.display())))).as_deref(), Some(norm.as_str()));

        cli.shutdown();
        srv.stop();
        let _ = std::fs::remove_dir_all(&base);
    }
}

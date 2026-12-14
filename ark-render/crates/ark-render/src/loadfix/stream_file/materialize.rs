//! Background materializer for streamed files (Jon, Dec 13 2026): every file the game
//! actually opens through the stream is written unpacked to its real mirror path in the
//! Tiny folder, in its final form. From then on the directory index answers `exists` from
//! disk and UE4 reads a real local file at native NVMe speed — no per-read VFS work, no
//! decompression, no lock. Packed blocks stay only for files never loaded (the L2 ring
//! cache keeps them), so total disk is the packed cache plus the loaded set unpacked
//! (~9 GiB + ~12 GiB on Jon's install). Writes go to `<path>.arkmat-tmp` in the same
//! directory and rename into place, so a crash or hot-swap never leaves a torn asset.
//! Two below-normal-priority workers assemble files from the same client the game reads
//! through; `-noarkmaterialize` disables the feature.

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

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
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
static BASE_LOWER: OnceLock<String> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| Pool {
        shared: Arc::new((
            Mutex::new(Queue { pending: VecDeque::new(), seen: HashSet::new(), shutdown: false }),
            Condvar::new(),
        )),
        started: AtomicBool::new(false),
    })
}

fn base_lower() -> &'static str {
    BASE_LOWER.get_or_init(|| crate::exe_dir().to_string_lossy().replace('/', "\\").to_ascii_lowercase())
}

/// Pure gate: only read-only asset trees under our own install folder materialize.
/// `norm` is the payload-normalized (lowercase, `\`-separated, absolute) path.
pub(super) fn should_materialize(norm: &str, base_lower: &str) -> bool {
    if norm.ends_with(TMP_SUFFIX) {
        return false;
    }
    let under_base = norm.len() > base_lower.len()
        && norm.starts_with(base_lower)
        && norm.as_bytes().get(base_lower.len()) == Some(&b'\\');
    under_base && super::super::file_index::is_indexable_asset_path(norm)
}

/// Queues one opened streamed file for unpacked materialization. Cheap on the calling
/// (game) thread: a seen-set insert and one `exists` stat; first call starts the workers.
pub(super) fn enqueue(norm_path: &str) {
    if crate::has_switch("-noarkmaterialize") || !crate::in_shootergame() {
        return;
    }
    if !should_materialize(norm_path, base_lower()) {
        return;
    }
    if Path::new(norm_path).exists() {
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
        if materialize_one(client, &norm) {
            FILES_DONE.fetch_add(1, Relaxed);
        } else {
            FILES_FAILED.fetch_add(1, Relaxed);
        }
    }
}

/// Assembles one streamed file unpacked at its mirror path. Returns true when the unpacked
/// file is in place (or already was). Writes `<path>.arkmat-tmp` then renames; any failure
/// removes the temp file and leaves the streamed path fully usable.
pub(super) fn materialize_one(client: &Arc<OriginClient>, norm: &str) -> bool {
    let dest = Path::new(norm);
    if dest.exists() {
        return true;
    }
    let Some(mut fh) = client.open_read(norm) else { return false };
    let size = fh.size();
    if size <= 0 {
        return false;
    }
    let Some(parent) = dest.parent() else { return false };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let tmp = format!("{norm}{TMP_SUFFIX}");
    let tmp_path = Path::new(&tmp);
    let _ = std::fs::remove_file(tmp_path);
    let mut out = match std::fs::File::create(tmp_path) {
        Ok(f) => f,
        Err(_) => return false,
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
    if !ok || written != total {
        let _ = std::fs::remove_file(tmp_path);
        return false;
    }
    if dest.exists() {
        let _ = std::fs::remove_file(tmp_path);
        return true;
    }
    if std::fs::rename(tmp_path, dest).is_err() {
        let _ = std::fs::remove_file(tmp_path);
        return dest.exists();
    }
    BYTES_DONE.fetch_add(total, Relaxed);
    super::super::file_index::note_local_file(norm);
    true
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
        assert!(materialize_one(&cli, &norm), "first materialize must succeed");
        let got = std::fs::read(Path::new(&norm)).unwrap();
        assert_eq!(got, payload, "materialized bytes must match the streamed file exactly");

        std::fs::write(Path::new(&norm), b"sentinel").unwrap();
        assert!(materialize_one(&cli, &norm), "existing dest counts as materialized");
        assert_eq!(std::fs::read(Path::new(&norm)).unwrap(), b"sentinel", "existing file must never be overwritten");

        cli.shutdown();
        srv.stop();
        let _ = std::fs::remove_dir_all(&base);
    }
}

//! Gets a livemods hot reload ready off the game thread: faults the objects back in that the new
//! library's first pass reads, and loads the library, while the old one keeps ticking.
//!
//! The new library's first pass scans every object (wild_levels' and live_settings' CDO scans,
//! build_rules' class scan, live_settings' actor and item passes). ram/cold has paged those out
//! to zswap long before, so the game thread faulted them back one by one: TheIsland testmap,
//! Dec 14 2026, first pass 3.9-6.4 s with ~250,000 major faults (wild_levels 2.8-4.8 s), plus
//! ~250 ms of gate hashing and `dlopen`, a freeze every player felt on a code ship. Now worker
//! threads fault the same pages in (`MADV_POPULATE_READ`), and the worker copies the library,
//! runs the gate on that copy and opens it, and the swap happens once all of it is done. Same first pass, same pages; ram/cold's livemods-reload re-reclaim pages
//! out what stays cold afterwards.
use super::cold_sets::{self, PrefaultStats};
use std::ffi::{CStr, CString, c_void};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Worker threads faulting pages in (zswap decompresses on the faulting thread).
const THREADS: usize = 4;
/// A reload never waits longer than this for its prefault.
const LIMIT: Duration = Duration::from_secs(20);
/// Below this much swap there is nothing worth waiting for.
const MIN_SWAP_BYTES: u64 = 64 << 20;

/// The gate's verdict on the copy the worker opened (`Ok(sha256)`), and its `dlopen` handle.
pub struct Ready {
    pub verdict: Result<String, String>,
    pub lib: Option<Preloaded>,
}

/// A `dlopen` handle of a copy of the new library, opened on the worker.
pub struct Preloaded(*mut c_void);
// SAFETY: a dlopen handle may be used and closed from any thread.
unsafe impl Send for Preloaded {}

impl Preloaded {
    /// The handle, now owned by the caller.
    pub fn into_handle(self) -> *mut c_void {
        let h = self.0;
        std::mem::forget(self);
        h
    }
}

impl Drop for Preloaded {
    fn drop(&mut self) {
        // Unused (the gate refused it, or a newer library replaced it).
        unsafe { libc::dlclose(self.0) };
    }
}

#[derive(Default)]
struct Outcome {
    line: String,
    ready: Option<Ready>,
}

struct Job {
    key: (u64, u32),
    started: Instant,
    done: Arc<AtomicBool>,
    out: Arc<Mutex<Outcome>>,
}

static JOB: Mutex<Option<Job>> = Mutex::new(None);

/// Whether the reload of the library at `lib` (mtime `key`) may swap now: `None` keeps the old
/// library ticking (ask again next poll); `Some(ready)` swaps, with the gate already run and the
/// library already opened when `ready` is set. Starts the work on first ask; swaps once it is
/// done, or after [`LIMIT`].
pub fn gate(key: (u64, u32), lib: &Path, state_dir: Option<PathBuf>) -> Option<Option<Ready>> {
    let mut g = JOB.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some(j) if j.key == key => {
            let done = j.done.load(Ordering::Acquire);
            if !done && j.started.elapsed() < LIMIT {
                return None;
            }
            let j = g.take().unwrap();
            let mut out = std::mem::take(&mut *j.out.lock().unwrap_or_else(|e| e.into_inner()));
            eprintln!(
                "arkfix: livemods reload: {} (swap {:.0} ms after the new library appeared)",
                if done { std::mem::take(&mut out.line) } else { format!("prefault still running after {} s; swapping anyway", LIMIT.as_secs()) },
                j.started.elapsed().as_secs_f64() * 1000.0
            );
            Some(out.ready.take())
        }
        _ => {
            let swap = self_swap_bytes().unwrap_or(0);
            let done = Arc::new(AtomicBool::new(false));
            let out = Arc::new(Mutex::new(Outcome::default()));
            let (d, o, lib) = (done.clone(), out.clone(), lib.to_path_buf());
            let spawned = std::thread::Builder::new().name("arkfix-reload-prefault".into()).spawn(move || {
                let line = if swap < MIN_SWAP_BYTES { format!("{:.0} MB in swap, nothing to prefault", swap as f64 / 1_048_576.0) } else { run(swap) };
                let (ready, open_line) = preload(&lib, key, state_dir.as_deref());
                *o.lock().unwrap_or_else(|e| e.into_inner()) = Outcome { line: format!("{line}; {open_line}"), ready };
                d.store(true, Ordering::Release);
            });
            if spawned.is_err() {
                return Some(None);
            }
            *g = Some(Job { key, started: Instant::now(), done, out });
            None
        }
    }
}

/// Copies `lib` (the server may replace it again), runs the gate on the copy and opens it, as
/// the game thread would.
fn preload(lib: &Path, key: (u64, u32), state_dir: Option<&Path>) -> (Option<Ready>, String) {
    let t0 = Instant::now();
    let copy: PathBuf = std::env::temp_dir().join(format!("arkfix-livemods-{}-{}-{}-pre.so", std::process::id(), key.0, key.1));
    if let Err(e) = std::fs::copy(lib, &copy) {
        return (None, format!("library not preloaded (copy: {e})"));
    }
    let verdict = ark_contracts::gate::verify_livemods_load(&copy, state_dir);
    if verdict.is_err() {
        let _ = std::fs::remove_file(&copy);
        return (Some(Ready { verdict, lib: None }), "gate refused the library".into());
    }
    let h = CString::new(copy.as_os_str().as_encoded_bytes())
        .map(|p| unsafe { libc::dlopen(p.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) })
        .unwrap_or(std::ptr::null_mut());
    let _ = std::fs::remove_file(&copy);
    if h.is_null() {
        let err = unsafe {
            let p = libc::dlerror();
            if p.is_null() { "dlopen failed".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        };
        return (Some(Ready { verdict, lib: None }), format!("library not preloaded ({err})"));
    }
    (Some(Ready { verdict, lib: Some(Preloaded(h)) }), format!("library gated and opened in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0))
}

/// True while a prefault has finished and its reload has not swapped yet (poll again now).
pub fn finished() -> bool {
    JOB.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|j| j.done.load(Ordering::Acquire))
}

fn run(swap_before: u64) -> String {
    let t0 = Instant::now();
    // SAFETY: arkfix only runs inside the server exe; this reads the object array only.
    let objs = unsafe { ark_server_abi::object_pages::all_objects() };
    // Each thread walks a slice of the objects (reading a class faults its object's header back
    // in, through process_vm_readv) and faults in the pages that slice spans.
    let parts = split(&objs, THREADS);
    let done: Vec<(usize, f64, PrefaultStats)> = std::thread::scope(|s| {
        let hs: Vec<_> = parts
            .iter()
            .map(|p| {
                s.spawn(move || {
                    let t = Instant::now();
                    let pages = ark_server_abi::object_pages::object_pages(p);
                    let walk_ms = t.elapsed().as_secs_f64() * 1000.0;
                    (pages.len(), walk_ms, cold_sets::prefault_pages(&pages, &|| false))
                })
            })
            .collect();
        hs.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let stats: Vec<&PrefaultStats> = done.iter().map(|d| &d.2).collect();
    let walk_ms = done.iter().map(|d| d.1).fold(0.0, f64::max);
    let swap_after = self_swap_bytes().unwrap_or(0);
    let mb = |b: u64| b as f64 / 1_048_576.0;
    format!(
        "prefaulted {} pages of {} objects ({:.0} MB, {} calls, {} skipped) in {:.0} ms (slowest walk {:.0} ms, {THREADS} threads): swap {:.0}->{:.0} MB",
        done.iter().map(|d| d.0).sum::<usize>(),
        objs.len(),
        mb(stats.iter().map(|s| s.requested_bytes).sum()),
        stats.iter().map(|s| s.calls).sum::<u64>(),
        stats.iter().map(|s| s.errors).sum::<u64>(),
        t0.elapsed().as_secs_f64() * 1000.0,
        walk_ms,
        mb(swap_before),
        mb(swap_after),
    )
}

/// `items` in `n` contiguous slices of nearly equal length (each keeps its order).
pub fn split(items: &[usize], n: usize) -> Vec<&[usize]> {
    let per = items.len().div_ceil(n.max(1)).max(1);
    items.chunks(per).collect()
}

/// `VmSwap` of this process from `/proc/self/status`.
fn self_swap_bytes() -> Option<u64> {
    parse_vm_swap(&std::fs::read_to_string("/proc/self/status").ok()?)
}

pub fn parse_vm_swap(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmSwap:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_into_sorted_slices_covering_every_page() {
        let pages: Vec<usize> = (0..10).map(|i| i * 4096).collect();
        let parts = split(&pages, 4);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts.concat(), pages);
        assert!(split(&[], 4).is_empty());
        assert_eq!(split(&pages[..1], 4), vec![&pages[..1]]);
    }

    #[test]
    fn reads_vm_swap_in_bytes() {
        assert_eq!(parse_vm_swap("VmRSS:\t 1680224 kB\nVmSwap:\t 2035940 kB\n"), Some(2035940 * 1024));
        assert_eq!(parse_vm_swap("VmRSS: 1 kB\n"), None);
    }
}

//! `ram/cold` learned page sets carried across `libarkfix.so` hot-swaps (process-scoped memfd) and
//! eagerly faulted back in (`MADV_POPULATE_READ`) when a map goes from empty to busy.
//!
//! Wave 10 left two GC freezes after every empty -> busy transition (1.9 s, then 1.5 s): the first
//! engine GC with clients faulted the busy set the empty map had released, and a hot-swap started
//! all sets empty so they had to be learned again. The sets now survive a hot-swap, and the busy set
//! is faulted back in before the first busy GC runs.
//!
//! Hand-off: the outgoing generation writes the sets into a `memfd` named [`MEMFD_NAME`] after its
//! worker is joined; the incoming one finds it under `/proc/self/fd`, reads it and closes it. A memfd
//! lives only as long as the process, so page addresses can never be reused by a restarted server,
//! nothing is written to disk, and it works with any gen 1 already running on a live map.
use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{FromRawFd, IntoRawFd};
use std::os::unix::fs::FileExt;

pub const PAGE_SIZE: usize = 4096;
pub const MEMFD_NAME: &str = "arkfix-cold-sets-v1";
const MAGIC: u64 = 0x5445_5344_4c4f_4341; // "ACOLDSET" little-endian
const VERSION: u32 = 1;
const HEADER_BYTES: usize = 8 + 4 + 4 + 8 * 3;
const MADV_POPULATE_READ: libc::c_int = 22;
/// One `madvise` call covers at most this much, so each `mmap_read_lock` hold stays short.
pub const PREFAULT_CHUNK_BYTES: usize = 1024 * 1024;

/// The three learned sets (ascending page VAs) from `ram/cold`'s worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColdSets {
    /// Steady-state read-hot working set snapshotted after the boot pass.
    pub hot_ws: Vec<usize>,
    /// The engine GC set: kept resident only while clients are connected.
    pub busy: Vec<usize>,
    /// Idle-hot pages: kept resident always.
    pub idle: Vec<usize>,
}

impl ColdSets {
    pub fn is_empty(&self) -> bool {
        self.hot_ws.is_empty() && self.busy.is_empty() && self.idle.is_empty()
    }

    pub fn mb(pages: &[usize]) -> f64 {
        (pages.len() * PAGE_SIZE) as f64 / 1_048_576.0
    }
}

fn valid_pages(pages: &[usize]) -> bool {
    pages.iter().all(|p| p % PAGE_SIZE == 0) && pages.windows(2).all(|w| w[0] < w[1])
}

/// Header (magic, version, pid, three counts) followed by the three page lists as u64 LE.
pub fn encode_sets(sets: &ColdSets, pid: u32) -> Vec<u8> {
    let n = sets.hot_ws.len() + sets.busy.len() + sets.idle.len();
    let mut out = Vec::with_capacity(HEADER_BYTES + n * 8);
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&pid.to_le_bytes());
    for v in [&sets.hot_ws, &sets.busy, &sets.idle] {
        out.extend_from_slice(&(v.len() as u64).to_le_bytes());
    }
    for v in [&sets.hot_ws, &sets.busy, &sets.idle] {
        for &p in v.iter() {
            out.extend_from_slice(&(p as u64).to_le_bytes());
        }
    }
    out
}

/// Inverse of [`encode_sets`]; `None` for another process, another layout, truncation or unsorted data.
pub fn decode_sets(buf: &[u8], pid: u32) -> Option<ColdSets> {
    let u64_at = |off: usize| -> Option<u64> { Some(u64::from_le_bytes(buf.get(off..off + 8)?.try_into().ok()?)) };
    let u32_at = |off: usize| -> Option<u32> { Some(u32::from_le_bytes(buf.get(off..off + 4)?.try_into().ok()?)) };
    if u64_at(0)? != MAGIC || u32_at(8)? != VERSION || u32_at(12)? != pid {
        return None;
    }
    let counts = [u64_at(16)? as usize, u64_at(24)? as usize, u64_at(32)? as usize];
    let total = counts.iter().try_fold(0usize, |a, &c| a.checked_add(c))?;
    if buf.len() != HEADER_BYTES.checked_add(total.checked_mul(8)?)? {
        return None;
    }
    let mut off = HEADER_BYTES;
    let lists = counts.map(|c| {
        let v: Vec<usize> = (0..c).map(|i| u64_at(off + i * 8).unwrap_or(0) as usize).collect();
        off += c * 8;
        v
    });
    if !lists.iter().all(|v| valid_pages(v)) {
        return None;
    }
    let [hot_ws, busy, idle] = lists;
    Some(ColdSets { hot_ws, busy, idle })
}

/// Fds in this process whose `/proc/self/fd` link names our memfd.
fn handoff_fds() -> Vec<libc::c_int> {
    let want = format!("/memfd:{MEMFD_NAME}");
    let Ok(dir) = std::fs::read_dir("/proc/self/fd") else { return Vec::new() };
    dir.filter_map(|e| {
        let e = e.ok()?;
        let fd: libc::c_int = e.file_name().to_str()?.parse().ok()?;
        let link = std::fs::read_link(e.path()).ok()?;
        link.to_str()?.starts_with(&want).then_some(fd)
    })
    .collect()
}

/// Reads and closes every hand-off memfd; returns the first valid set. Leaves no fd behind.
pub fn take_persisted() -> Option<ColdSets> {
    let pid = std::process::id();
    let mut found = None;
    for fd in handoff_fds() {
        // SAFETY: the fd was listed under /proc/self/fd with our memfd name; File takes and closes it.
        let f = unsafe { File::from_raw_fd(fd) };
        if found.is_none()
            && let Ok(meta) = f.metadata()
        {
            let mut buf = vec![0u8; meta.len() as usize];
            if f.read_exact_at(&mut buf, 0).is_ok() {
                found = decode_sets(&buf, pid);
            }
        }
    }
    found
}

/// Replaces any earlier hand-off with `sets`. Returns the bytes written (0 when there is nothing to keep).
pub fn persist(sets: &ColdSets) -> std::io::Result<usize> {
    let _ = take_persisted();
    if sets.is_empty() {
        return Ok(0);
    }
    let name = std::ffi::CString::new(MEMFD_NAME).expect("no NUL");
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fresh fd from memfd_create.
    let f = unsafe { File::from_raw_fd(fd) };
    let buf = encode_sets(sets, std::process::id());
    f.write_all_at(&buf, 0)?;
    // Keep the fd open past this generation: the next one closes it in `take_persisted`.
    let _ = f.into_raw_fd();
    Ok(buf.len())
}

/// Contiguous `[start, len)` runs of ascending pages, each at most `max_bytes` long.
pub fn coalesce_pages(sorted: &[usize], max_bytes: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &p in sorted {
        match out.last_mut() {
            Some((start, len)) if *start + *len == p && *len + PAGE_SIZE <= max_bytes => *len += PAGE_SIZE,
            _ => out.push((p, PAGE_SIZE)),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrefaultStats {
    pub requested_bytes: u64,
    pub calls: u64,
    /// Runs the kernel refused (unmapped since learning, guard pages): skipped, never retried.
    pub errors: u64,
    pub used_willneed_fallback: bool,
}

/// Faults `sorted` pages back in from swap/zswap on the calling (background) thread.
/// `MADV_POPULATE_READ` (Linux 5.14+) is synchronous and never maps pages the process lacks;
/// older kernels get `MADV_WILLNEED`, which starts the same swap-in asynchronously.
pub fn prefault_pages(sorted: &[usize], stop: &dyn Fn() -> bool) -> PrefaultStats {
    let mut st = PrefaultStats::default();
    let mut advice = MADV_POPULATE_READ;
    for (start, len) in coalesce_pages(sorted, PREFAULT_CHUNK_BYTES) {
        if stop() {
            break;
        }
        st.requested_bytes += len as u64;
        st.calls += 1;
        let mut rc = unsafe { libc::madvise(start as *mut c_void, len, advice) };
        if rc != 0 && advice == MADV_POPULATE_READ && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
            advice = libc::MADV_WILLNEED;
            st.used_willneed_fallback = true;
            rc = unsafe { libc::madvise(start as *mut c_void, len, advice) };
        }
        if rc != 0 {
            st.errors += 1;
        }
        std::thread::yield_now();
    }
    st
}

/// Tests run as threads of one process and share the memfd name: hold this around any hand-off.
#[cfg(test)]
pub(crate) static HANDOFF_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ColdSets {
        ColdSets {
            hot_ws: vec![0x1000, 0x2000, 0x7000],
            busy: (0..1000).map(|i| 0x7f00_0000_0000 + i * PAGE_SIZE).collect(),
            idle: vec![0x5555_0000_0000],
        }
    }

    #[test]
    fn encode_decode_round_trips_and_rejects_foreign_or_corrupt_data() {
        let s = sample();
        let buf = encode_sets(&s, 4242);
        assert_eq!(decode_sets(&buf, 4242), Some(s.clone()));
        // Another process (fork inheritance), truncation, trailing bytes, unsorted or unaligned pages.
        assert_eq!(decode_sets(&buf, 4243), None);
        assert_eq!(decode_sets(&buf[..buf.len() - 1], 4242), None);
        let mut longer = buf.clone();
        longer.push(0);
        assert_eq!(decode_sets(&longer, 4242), None);
        let unsorted = ColdSets { hot_ws: vec![0x2000, 0x1000], ..ColdSets::default() };
        assert_eq!(decode_sets(&encode_sets(&unsorted, 1), 1), None);
        let unaligned = ColdSets { idle: vec![0x1001], ..ColdSets::default() };
        assert_eq!(decode_sets(&encode_sets(&unaligned, 1), 1), None);
        let huge_count = {
            let mut b = encode_sets(&ColdSets::default(), 1);
            b[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
            b
        };
        assert_eq!(decode_sets(&huge_count, 1), None);
        assert_eq!(decode_sets(&[], 1), None);
    }

    #[test]
    fn memfd_hand_off_survives_a_generation_and_leaks_no_fd() {
        let _g = HANDOFF_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_persisted();
        let s = sample();
        // Outgoing generation persists; the fd stays open until the next generation takes it.
        assert!(persist(&s).unwrap() > 0);
        let fds = handoff_fds();
        assert_eq!(fds.len(), 1);
        // CLOEXEC: never inherited by anything the server execs.
        assert_ne!(unsafe { libc::fcntl(fds[0], libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
        // A second persist (e.g. rollback re-activating the old gen, which persists again) replaces it.
        assert!(persist(&s).unwrap() > 0);
        assert_eq!(handoff_fds().len(), 1);
        // Incoming generation restores exactly what was learned and closes the memfd.
        assert_eq!(take_persisted(), Some(s));
        assert_eq!(handoff_fds().len(), 0);
        assert_eq!(take_persisted(), None);
        // Nothing learned yet: nothing is kept.
        assert_eq!(persist(&ColdSets::default()).unwrap(), 0);
        assert_eq!(handoff_fds().len(), 0);
    }

    #[test]
    fn coalesce_splits_at_gaps_and_chunk_limit() {
        let p = |i: usize| 0x10_0000 + i * PAGE_SIZE;
        let pages: Vec<usize> = (0..300).map(p).chain([p(400), p(401)]).collect();
        let runs = coalesce_pages(&pages, PREFAULT_CHUNK_BYTES);
        assert_eq!(runs, vec![(p(0), 256 * PAGE_SIZE), (p(256), 44 * PAGE_SIZE), (p(400), 2 * PAGE_SIZE)]);
        assert!(coalesce_pages(&[], PREFAULT_CHUNK_BYTES).is_empty());
    }

    #[test]
    fn prefault_brings_paged_out_pages_back_before_they_are_touched() {
        const MADV_PAGEOUT: libc::c_int = 21;
        let len = 2 * 1024 * 1024;
        let ptr = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        let base = ptr as usize;
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0xa5, len) };
        let pages: Vec<usize> = (0..len / PAGE_SIZE).map(|i| base + i * PAGE_SIZE).collect();
        let resident = || {
            let pm = File::open("/proc/self/pagemap").unwrap();
            let mut b = vec![0u8; pages.len() * 8];
            pm.read_exact_at(&mut b, (base / PAGE_SIZE * 8) as u64).unwrap();
            b.chunks(8).filter(|c| u64::from_le_bytes((*c).try_into().unwrap()) & (1 << 63) != 0).count()
        };
        assert_eq!(resident(), pages.len());
        let rc = unsafe { libc::madvise(ptr, len, MADV_PAGEOUT) };
        assert_eq!(rc, 0);
        let after_pageout = resident();
        let has_active_swap = std::fs::read_to_string("/proc/swaps")
            .ok()
            .is_some_and(|s| s.lines().skip(1).any(|l| !l.trim().is_empty()));
        if !has_active_swap {
            eprintln!("skipping MADV_PAGEOUT assertion: /proc/swaps has no active swap (OpenARK#32)");
        } else if after_pageout == pages.len() {
            // Some container kernels report swap in /proc/meminfo or /proc/swaps without backing
            // anonymous MADV_PAGEOUT eviction (e.g. boat:door-runner, OpenARK#32).
            eprintln!("skipping MADV_PAGEOUT assertion: kernel kept {after_pageout}/{} pages resident (OpenARK#32)", pages.len());
        } else {
            assert!(after_pageout < pages.len() / 2, "MADV_PAGEOUT left {after_pageout}/{} resident", pages.len());
        }
        let st = prefault_pages(&pages, &|| false);
        assert_eq!(st.requested_bytes, len as u64);
        assert_eq!(st.calls, 2);
        assert_eq!(st.errors, 0);
        if !st.used_willneed_fallback {
            // Synchronous: every page is present again without the "game thread" touching one.
            assert_eq!(resident(), pages.len(), "paged out {} -> prefault", pages.len() - after_pageout);
        }
        // Contents intact.
        assert!(unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }.iter().all(|&b| b == 0xa5));
        // A run that was unmapped since learning is skipped, not fatal.
        unsafe { libc::munmap(ptr, len) };
        let st2 = prefault_pages(&pages[..4], &|| false);
        assert_eq!((st2.calls, st2.errors), (1, 1));
        // Stop request (hot-swap shutdown) ends the pass before any call.
        assert_eq!(prefault_pages(&pages, &|| true).calls, 0);
    }
}

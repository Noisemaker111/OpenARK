//! Dropping `ArkCas` pages without losing writes. The CAS window is a `MAP_PRIVATE` file mapping: a
//! page the game wrote (an in-place edit of offloaded data, e.g. foliage instance data) is a private
//! anonymous copy, and `MADV_DONTNEED` on it silently puts the file's original bytes back. Only pages
//! still backed by the file are dropped; written ones stay exactly as the game left them.
use std::fs::File;
use std::os::unix::fs::FileExt;

const PAGE: usize = 4096;
/// `/proc/self/pagemap` entry bits (Documentation/admin-guide/mm/pagemap.rst).
const PM_PRESENT: u64 = 1 << 63;
const PM_SWAPPED: u64 = 1 << 62;
const PM_FILE: u64 = 1 << 61;
const BATCH_PAGES: usize = 32_768;

/// A page this process wrote: resident as private anonymous memory, or swapped out (a clean file
/// page is never swapped, it is dropped and re-read).
pub fn is_written(entry: u64) -> bool {
    (entry & PM_SWAPPED) != 0 || (entry & (PM_PRESENT | PM_FILE)) == PM_PRESENT
}

/// Runs `[start, end)` of page indices in `entries` that hold no written page, and the written count.
pub fn droppable_runs(entries: &[u64]) -> (Vec<(usize, usize)>, usize) {
    let mut runs = Vec::new();
    let mut written = 0;
    let mut start = 0;
    for (i, &e) in entries.iter().enumerate() {
        if is_written(e) {
            written += 1;
            if start < i {
                runs.push((start, i));
            }
            start = i + 1;
        }
    }
    if start < entries.len() {
        runs.push((start, entries.len()));
    }
    (runs, written)
}

/// `MADV_DONTNEED` over `[base, base + len)` except written pages. Returns the written pages kept,
/// or `None` when pagemap cannot be read (then nothing further is dropped).
pub fn drop_clean_pages(base: usize, len: usize) -> Option<usize> {
    let pm = File::open("/proc/self/pagemap").ok()?;
    let mut buf = vec![0u8; BATCH_PAGES * 8];
    let mut entries = vec![0u64; BATCH_PAGES];
    let mut written = 0;
    let (mut addr, end) = (base, base + len);
    while addr + PAGE <= end {
        let n = ((end - addr) / PAGE).min(BATCH_PAGES);
        pm.read_exact_at(&mut buf[..n * 8], (addr / PAGE * 8) as u64).ok()?;
        for (e, b) in entries[..n].iter_mut().zip(buf.chunks_exact(8)) {
            *e = u64::from_le_bytes(b.try_into().unwrap_or_default());
        }
        let (runs, w) = droppable_runs(&entries[..n]);
        written += w;
        for (s, e) in runs {
            // SAFETY: the range lies inside the CAS mapping this process owns; dropping a clean
            // file-backed page only makes the next read fault it back in from the file.
            unsafe { libc::madvise(std::ptr::without_provenance_mut(addr + s * PAGE), (e - s) * PAGE, libc::MADV_DONTNEED) };
        }
        addr += n * PAGE;
    }
    Some(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAN_FILE: u64 = PM_PRESENT | PM_FILE;
    const WRITTEN: u64 = PM_PRESENT;
    const SWAPPED: u64 = PM_SWAPPED;
    const ABSENT: u64 = 0;

    #[test]
    fn only_private_pages_count_as_written() {
        assert!(!is_written(CLEAN_FILE));
        assert!(!is_written(ABSENT));
        assert!(is_written(WRITTEN));
        assert!(is_written(SWAPPED));
    }

    #[test]
    fn runs_skip_every_written_page() {
        let (runs, written) = droppable_runs(&[CLEAN_FILE, CLEAN_FILE, WRITTEN, ABSENT, SWAPPED, WRITTEN, CLEAN_FILE]);
        assert_eq!(runs, vec![(0, 2), (3, 4), (6, 7)]);
        assert_eq!(written, 3);
        assert_eq!(droppable_runs(&[CLEAN_FILE; 4]), (vec![(0, 4)], 0));
        assert_eq!(droppable_runs(&[WRITTEN; 2]), (vec![], 2));
        assert_eq!(droppable_runs(&[]), (vec![], 0));
    }

    #[test]
    fn a_written_private_page_survives_the_drop() {
        // A private file mapping like the CAS window: write one page, drop, read it back.
        let path = std::env::temp_dir().join(format!("cas-pages-{}.bin", std::process::id()));
        std::fs::write(&path, vec![7u8; 4 * PAGE]).unwrap();
        let f = File::open(&path).unwrap();
        use std::os::fd::AsRawFd;
        // SAFETY: a fresh private mapping of a 4-page file, unmapped below.
        let base = unsafe { libc::mmap(std::ptr::null_mut(), 4 * PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
        assert_ne!(base, libc::MAP_FAILED);
        let bytes = unsafe { std::slice::from_raw_parts_mut(base.cast::<u8>(), 4 * PAGE) };
        assert_eq!(bytes[0], 7);
        bytes[PAGE] = 42;
        assert_eq!(drop_clean_pages(base.addr(), 4 * PAGE), Some(1));
        assert_eq!(bytes[PAGE], 42, "the written page keeps the game's bytes");
        assert_eq!(bytes[0], 7, "clean pages read back from the file");
        // What a plain MADV_DONTNEED over the window did before: the write is gone.
        unsafe { libc::madvise(base, 4 * PAGE, libc::MADV_DONTNEED) };
        assert_eq!(bytes[PAGE], 7, "MADV_DONTNEED on a private file mapping reverts written pages");
        unsafe { libc::munmap(base, 4 * PAGE) };
        let _ = std::fs::remove_file(path);
    }
}

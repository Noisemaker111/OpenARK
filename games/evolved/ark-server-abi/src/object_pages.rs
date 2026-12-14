//! The memory pages every object in `GUObjectArray` spans, found from another thread.
//!
//! A first pass that scans every object (livemods' CDO scans, live_settings' actor and item
//! passes) reads these pages, and on a long-running server ram/cold has paged most of them out to
//! zswap. A worker can fault them back in before such a pass (arkfix `ram/reload_prefault.rs`),
//! but it must not dereference objects the game thread may free meanwhile: the array's chunks are
//! never freed and are read directly, and everything read through an object (its class, the
//! class's size) goes through `process_vm_readv` on this process, which returns short instead of
//! faulting on memory that has been unmapped.
use crate::offsets::{GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_CLASS, STRUCT_PROPERTIES_SIZE};
use crate::prefetch::object_item;
use crate::ue::is_canonical_ptr;
use std::collections::HashMap;

/// Bytes per page on the server.
pub const PAGE: usize = 4096;
/// Smallest extent taken for an object whose class cannot be read (vtable, flags, index, class,
/// name, outer).
const OBJECT_HEADER_BYTES: usize = 0x30;
/// Largest extent taken for one object (CDOs of big blueprint classes run to tens of KB).
const MAX_OBJECT_BYTES: usize = 256 << 10;
/// `process_vm_readv` takes at most this many iovecs per call (`IOV_MAX`).
const BATCH: usize = 1024;

/// Every live object pointer in `GUObjectArray` (`chunks`, `num`), in array order.
///
/// # Safety
/// `chunks`/`num` must be the engine's object array (its chunks are never freed).
pub unsafe fn objects_with(chunks: usize, num: i32) -> Vec<usize> {
    let mut out = Vec::with_capacity(num.max(0) as usize);
    for i in 0..num.max(0) {
        let item = unsafe { object_item(chunks, num, i) };
        if item == 0 {
            continue;
        }
        let obj = unsafe { std::ptr::read_volatile(item as *const usize) };
        if is_canonical_ptr(obj) {
            out.push(obj);
        }
    }
    out
}

/// Reads `N` bytes at each address of `addrs` from this process without faulting: an address
/// that cannot be read gives `None`.
pub fn read_soft<const N: usize>(addrs: &[usize]) -> Vec<Option<[u8; N]>> {
    let mut out = vec![None; addrs.len()];
    let mut buf = vec![[0u8; N]; addrs.len()];
    let pid = unsafe { libc::getpid() };
    let mut start = 0;
    while start < addrs.len() {
        let end = (start + BATCH).min(addrs.len());
        let local: Vec<libc::iovec> = buf[start..end]
            .iter_mut()
            .map(|b| libc::iovec { iov_base: b.as_mut_ptr().cast(), iov_len: N })
            .collect();
        let remote: Vec<libc::iovec> = addrs[start..end]
            .iter()
            .map(|&a| libc::iovec { iov_base: a as *mut libc::c_void, iov_len: N })
            .collect();
        let n = unsafe { libc::process_vm_readv(pid, local.as_ptr(), local.len() as _, remote.as_ptr(), remote.len() as _, 0) };
        // A short read stops at the first address it could not read: the ones before it are
        // whole, and the read goes on after the one it stopped at.
        let whole = if n < 0 { 0 } else { (n as usize / N).min(end - start) };
        for i in 0..whole {
            out[start + i] = Some(buf[start + i]);
        }
        start += if whole == end - start { whole } else { whole + 1 };
    }
    out
}

/// The pages `[obj, obj + size)` covers, `size` clamped to a header and [`MAX_OBJECT_BYTES`].
pub fn extent_pages(obj: usize, size: Option<i32>, out: &mut Vec<usize>) {
    let len = size.map_or(OBJECT_HEADER_BYTES, |s| (s.max(0) as usize).clamp(OBJECT_HEADER_BYTES, MAX_OBJECT_BYTES));
    let mut p = obj & !(PAGE - 1);
    let last = (obj + len - 1) & !(PAGE - 1);
    while p <= last {
        out.push(p);
        p += PAGE;
    }
}

/// The distinct pages, ascending, that the objects in `objs` span (each object's class gives its
/// size; one whose class cannot be read counts its header only).
pub fn object_pages(objs: &[usize]) -> Vec<usize> {
    let class_addrs: Vec<usize> = objs.iter().map(|o| o + OBJ_CLASS).collect();
    let classes: Vec<Option<usize>> = read_soft::<8>(&class_addrs)
        .into_iter()
        .map(|b| b.map(usize::from_ne_bytes).filter(|&c| is_canonical_ptr(c)))
        .collect();
    let mut distinct: Vec<usize> = classes.iter().flatten().copied().collect();
    distinct.sort_unstable();
    distinct.dedup();
    let size_addrs: Vec<usize> = distinct.iter().map(|c| c + STRUCT_PROPERTIES_SIZE).collect();
    let sizes: HashMap<usize, i32> = distinct
        .iter()
        .zip(read_soft::<4>(&size_addrs))
        .filter_map(|(&c, b)| Some((c, i32::from_ne_bytes(b?))))
        .collect();
    let mut pages = Vec::with_capacity(objs.len());
    for (&obj, class) in objs.iter().zip(&classes) {
        extent_pages(obj, class.and_then(|c| sizes.get(&c).copied()), &mut pages);
    }
    pages.sort_unstable();
    pages.dedup();
    pages
}

/// Every live object in the server's own `GUObjectArray` (feed slices to [`object_pages`]).
///
/// # Safety
/// Only in the server exe (the globals are its addresses).
pub unsafe fn all_objects() -> Vec<usize> {
    let chunks = unsafe { std::ptr::read_volatile(GUOBJECT_CHUNKS as *const usize) };
    let num = unsafe { std::ptr::read_volatile(GUOBJECT_NUM as *const i32) };
    unsafe { objects_with(chunks, num) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_reads_skip_what_cannot_be_read_and_keep_the_rest() {
        let vals: Vec<u64> = (0..2500).map(|i| i * 3).collect();
        let mut addrs: Vec<usize> = vals.iter().map(|v| v as *const u64 as usize).collect();
        addrs[5] = 0x10; // never mapped
        addrs[1500] = 0x7fff_ffff_0000;
        let got = read_soft::<8>(&addrs);
        assert_eq!(got[5], None);
        assert_eq!(got[1500], None);
        assert_eq!(got[4].map(u64::from_ne_bytes), Some(12));
        assert_eq!(got[6].map(u64::from_ne_bytes), Some(18));
        assert_eq!(got[2499].map(u64::from_ne_bytes), Some(2499 * 3));
        assert_eq!(got.iter().filter(|g| g.is_some()).count(), 2498);
    }

    #[test]
    fn an_object_spans_the_pages_its_class_size_covers() {
        let mut out = Vec::new();
        extent_pages(0x7000_0ff0, Some(0x20), &mut out); // a header crosses the page
        assert_eq!(out, vec![0x7000_0000, 0x7000_1000]);
        out.clear();
        extent_pages(0x7000_0100, Some(3 * 4096), &mut out);
        assert_eq!(out, vec![0x7000_0000, 0x7000_1000, 0x7000_2000, 0x7000_3000]);
        out.clear();
        extent_pages(0x7000_0100, None, &mut out);
        assert_eq!(out, vec![0x7000_0000]);
        out.clear();
        extent_pages(0x7000_0000, Some(i32::MAX), &mut out);
        assert_eq!(out.len(), MAX_OBJECT_BYTES / PAGE);
    }

    #[test]
    fn object_pages_follow_each_class_size() {
        // A fake class (only PropertiesSize matters) and two objects pointing at it.
        let mut class = vec![0u8; 0x80];
        class[STRUCT_PROPERTIES_SIZE..STRUCT_PROPERTIES_SIZE + 4].copy_from_slice(&(2 * PAGE as i32).to_ne_bytes());
        let class_addr = class.as_ptr() as usize;
        let mut objs: Vec<Vec<u64>> = (0..2).map(|_| vec![0u64; 2 * PAGE / 8]).collect();
        for o in &mut objs {
            o[OBJ_CLASS / 8] = class_addr as u64;
        }
        let addrs: Vec<usize> = objs.iter().map(|o| o.as_ptr() as usize).collect();
        let mut want = Vec::new();
        for &a in &addrs {
            extent_pages(a, Some(2 * PAGE as i32), &mut want);
        }
        want.sort_unstable();
        want.dedup();
        assert_eq!(object_pages(&addrs), want);
        // An object whose class pointer is junk counts its header only.
        let mut junk = vec![0u64; 8];
        junk[OBJ_CLASS / 8] = 0x10;
        let a = junk.as_ptr() as usize;
        let mut header = Vec::new();
        extent_pages(a, None, &mut header);
        assert_eq!(object_pages(&[a]), header);
    }
}

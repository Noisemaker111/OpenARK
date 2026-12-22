//! Fetch-ahead for the game's own pointer-chasing loops.
//!
//! A loop over thousands of rows, each pointing at an object elsewhere in memory, spends most
//! of its time waiting for memory one object at a time. Asking for the next objects while the
//! current ones are still arriving makes those waits overlap. A prefetch only moves data into
//! the processor's cache: nothing is written and no result can change, so the game's loop that
//! runs right after does exactly the work it always did, on data that is already close.

/// Which memory the loop that follows is going to read, per row.
pub struct Reads<'a> {
    /// Bytes per row; every row begins with a pointer to its object (null rows are skipped).
    pub stride: usize,
    /// Offsets read inside the object (one per 64-byte line is enough).
    pub object: &'a [usize],
    /// `(offset of a pointer inside the object, offset read behind it)`; null pointers are skipped.
    pub behind: &'a [(usize, usize)],
}

/// How many rows ahead the object is asked for, and as many again for the row itself.
const AHEAD: usize = 8;
const LINE: usize = 64;

#[inline(always)]
fn fetch(addr: usize) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a prefetch never faults and never writes, whatever the address.
    unsafe {
        core::arch::x86_64::_mm_prefetch(addr as *const i8, core::arch::x86_64::_MM_HINT_T0);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = addr;
}

/// Brings everything `reads` names for rows `from..to` into the cache. Returns the rows that had an object.
///
/// # Safety
/// Rows `from..to` at `rows` are readable, and each row's object pointer is null or points at an
/// object whose `behind` fields are readable: the same memory the following loop reads itself.
pub unsafe fn fetch_rows(rows: usize, from: usize, to: usize, reads: &Reads) -> usize {
    if rows == 0 || from >= to {
        return 0;
    }
    let object_of = |i: usize| unsafe { ((rows + i * reads.stride) as *const usize).read() };
    let mut seen = 0;
    // Three steps per row, each `AHEAD` rows after the one before, so its data has arrived.
    for t in from..to + 2 * AHEAD {
        if t < to {
            let row = rows + t * reads.stride;
            let mut at = 0;
            while at < reads.stride {
                fetch(row + at);
                at += LINE;
            }
        }
        if t >= from + AHEAD && t - AHEAD < to {
            let object = object_of(t - AHEAD);
            if object != 0 {
                seen += 1;
                for off in reads.object {
                    fetch(object + off);
                }
            }
        }
        if t >= from + 2 * AHEAD {
            let object = object_of(t - 2 * AHEAD);
            if object != 0 {
                for &(field, off) in reads.behind {
                    let target = unsafe { ((object + field) as *const usize).read() };
                    if target != 0 {
                        fetch(target + off);
                    }
                }
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    const READS: Reads = Reads { stride: 24, object: &[0, 64], behind: &[(8, 72)] };

    /// Rows of `[object, a, b]`, objects of `[.., pointer at +8, ..]`.
    fn world(n: usize) -> (Vec<[usize; 3]>, Vec<Box<[usize; 16]>>) {
        let objects: Vec<_> = (0..n).map(|i| Box::new([i; 16])).collect();
        let mut rows = vec![[0usize; 3]; n];
        let mut objects = objects;
        for i in 0..n {
            // Every third row is empty; every fourth object has nothing behind it.
            let behind = if i % 4 == 0 { 0 } else { &*objects[(i * 7) % n] as *const _ as usize };
            objects[i][1] = behind;
            rows[i] = [if i % 3 == 0 { 0 } else { &*objects[i] as *const _ as usize }, i, i];
        }
        (rows, objects)
    }

    #[test]
    fn visits_each_row_once_and_changes_nothing() {
        for n in [1usize, 7, 8, 9, 15, 16, 17, 100] {
            let (rows, objects) = world(n);
            let before = (rows.clone(), objects.clone());
            for (from, to) in [(0, n), (n / 2, n), (0, n / 2), (n, n)] {
                let want = (from..to).filter(|i| i % 3 != 0).count();
                assert_eq!(unsafe { fetch_rows(rows.as_ptr() as usize, from, to, &READS) }, want, "{from}..{to} of {n}");
            }
            assert!(before == (rows, objects));
        }
    }

    #[test]
    fn no_rows_reads_nothing() {
        assert_eq!(unsafe { fetch_rows(0, 0, 10, &READS) }, 0);
        assert_eq!(unsafe { fetch_rows(8, 5, 5, &READS) }, 0);
    }
}

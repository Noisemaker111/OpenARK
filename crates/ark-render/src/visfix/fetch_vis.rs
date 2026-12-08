//! Zero-word-skipping FetchVisibilityForPrimitives_Range bit-run coalescer.
use super::frustum::tbitarray_data_mut;
use super::*;

fn collect_active_bit_runs(
    words: &[u32],
    range_start: usize,
    range_end: usize,
    max_zero_word_gap: usize,
    out: &mut Vec<(i32, i32)>,
) {
    out.clear();
    if range_start >= range_end {
        return;
    }
    let w_first = range_start >> 5;
    let w_last = (range_end - 1) >> 5;
    if w_last >= words.len() {
        return;
    }

    let mut run_start: Option<usize> = None;
    let mut run_end: usize = 0;
    let mut zero_gap: usize = 0;

    for w in w_first..=w_last {
        let mut word = words[w];
        if w == w_first {
            let lo = range_start & 31;
            if lo != 0 {
                word &= !0u32 << lo;
            }
        }
        if w == w_last {
            let hi = range_end & 31;
            if hi != 0 {
                word &= (1u32 << hi) - 1;
            }
        }

        if word != 0 {
            let first_bit = (w << 5) + word.trailing_zeros() as usize;
            let last_bit_excl = (w << 5) + 32 - word.leading_zeros() as usize;
            if run_start.is_none() {
                run_start = Some(first_bit);
            }
            run_end = last_bit_excl;
            zero_gap = 0;
        } else if let Some(rs) = run_start {
            zero_gap += 1;
            if zero_gap > max_zero_word_gap {
                out.push((rs as i32, (run_end - rs) as i32));
                run_start = None;
                zero_gap = 0;
            }
        }
    }

    if let Some(rs) = run_start {
        out.push((rs as i32, (run_end - rs) as i32));
    }
}

pub(super) unsafe extern "C" fn hook_fetch_vis_serial(params: *mut u8) {
    let orig: FetchVisSerialFn =
        unsafe { std::mem::transmute(ORIG_FETCH_VIS_SERIAL.load(Ordering::Relaxed)) };
    if params.is_null() {
        unsafe { orig(params) };
        return;
    }

    let view = unsafe { *(params.add(FETCH_PARAMS_VIEW_OFF) as *const *mut u8) };
    let orig_start = unsafe { *(params.add(FETCH_PARAMS_START_OFF) as *const i32) };
    let orig_num = unsafe { *(params.add(FETCH_PARAMS_NUM_OFF) as *const i32) };
    if view.is_null() || orig_start < 0 || orig_num <= 0 {
        unsafe { orig(params) };
        return;
    }

    let (vis_words, vis_bits) = unsafe { tbitarray_data_mut(view.add(VIEW_VIS_MAP_OFF)) };
    if vis_words.is_null() || vis_bits == 0 {
        unsafe { orig(params) };
        return;
    }

    let range_start = orig_start as usize;
    let range_end = (range_start + orig_num as usize).min(vis_bits);
    if range_start >= range_end {
        unsafe { *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *mut i32) = 0 };
        return;
    }

    let num_words = (vis_bits + 31) >> 5;
    let words = unsafe { std::slice::from_raw_parts(vis_words, num_words) };

    FETCH_CALLS.fetch_add(1, Ordering::Relaxed);
    FETCH_PRIMS_TOTAL.fetch_add((range_end - range_start) as u64, Ordering::Relaxed);

    thread_local! {
        static RUNS: std::cell::RefCell<Vec<(i32, i32)>> =
            std::cell::RefCell::new(Vec::with_capacity(64));
    }

    let mut total_occluded = 0i32;
    let mut scanned = 0u64;
    let mut run_count = 0u64;

    RUNS.with(|cell| {
        let mut runs = cell.borrow_mut();
        // Bridge <= 1 empty word (32 primitives) to keep call count low while skipping
        // >90% of empty frustum-culled ranges.
        collect_active_bit_runs(words, range_start, range_end, 1, &mut runs);
        run_count = runs.len() as u64;
        for &(start, count) in runs.iter() {
            scanned += count as u64;
            unsafe {
                *(params.add(FETCH_PARAMS_START_OFF) as *mut i32) = start;
                *(params.add(FETCH_PARAMS_NUM_OFF) as *mut i32) = count;
                *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *mut i32) = 0;
                orig(params);
                total_occluded += *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *const i32);
            }
        }
    });

    unsafe {
        *(params.add(FETCH_PARAMS_START_OFF) as *mut i32) = orig_start;
        *(params.add(FETCH_PARAMS_NUM_OFF) as *mut i32) = orig_num;
        *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *mut i32) = total_occluded;
    }

    FETCH_PRIMS_SCANNED.fetch_add(scanned, Ordering::Relaxed);
    FETCH_RUNS.fetch_add(run_count, Ordering::Relaxed);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_bit_runs_cover_exact_set_bits_and_skip_zero_words() {
        let mut words = vec![0u32; 32]; // 1,024 primitives
        let set_bits = [0usize, 5, 31, 65, 66, 500, 501, 550, 1020, 1023];
        for &b in &set_bits {
            words[b >> 5] |= 1u32 << (b & 31);
        }

        let mut runs = Vec::new();
        collect_active_bit_runs(&words, 0, 1024, 1, &mut runs);
        // Word 0, 1(gap=1), 2 -> coalesced into one run [0..67);
        // Word 15, 16(gap=1), 17 -> coalesced into [500..551);
        // Word 31 -> [1020..1024).
        assert_eq!(runs, vec![(0, 67), (500, 51), (1020, 4)]);

        // Every set bit must be covered exactly once, and total scanned << 1024.
        let total_scanned: i32 = runs.iter().map(|&(_, c)| c).sum();
        assert_eq!(total_scanned, 122);
        for &b in &set_bits {
            let covered = runs.iter().filter(|&&(s, c)| (b as i32) >= s && (b as i32) < s + c).count();
            assert_eq!(covered, 1, "bit {b} not covered once");
        }

        // Sub-range clipping respects unaligned start/end.
        collect_active_bit_runs(&words, 6, 501, 0, &mut runs);
        assert_eq!(runs, vec![(31, 1), (65, 2), (500, 1)]);

        // All-zero slice returns empty.
        let empty = vec![0u32; 16];
        collect_active_bit_runs(&empty, 0, 512, 1, &mut runs);
        assert!(runs.is_empty());
    }

}

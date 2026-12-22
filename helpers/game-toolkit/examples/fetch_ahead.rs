//! What `warm::fetch_rows` is worth on the shape of ARK's texture-streaming loop, without ARK:
//! rows of 0xA8 bytes, each pointing at a 0x160-byte texture with two more objects behind it, all
//! scattered over a heap much larger than the cache. `cargo run --release --example fetch_ahead [textures]`.
use game_toolkit::warm::{Reads, fetch_rows};
use std::time::Instant;

const READS: Reads = Reads { stride: 0xa8, object: &[0x40, 0x80, 0xc0, 0x140], behind: &[(0x58, 0x48), (0xf8, 0x18)] };

/// The reads `FStreamingTexture::UpdateCachedInfo` makes, and its writes into the row. It also reads the clock once per
/// texture (`ShouldMipLevelsBeForcedResident`), which makes the processor finish every read before it: rows can't overlap.
#[inline(never)]
fn game_loop(rows: usize, from: usize, to: usize) -> u64 {
    let rd = |a: usize| unsafe { (a as *const u64).read_volatile() };
    let mut sum = 0u64;
    for i in from..to {
        let row = rows + i * 0xa8;
        let t = rd(row) as usize;
        for off in [0x40, 0x98, 0xb0, 0xe0, 0x150] {
            sum = sum.wrapping_add(rd(t + off));
        }
        sum = sum.wrapping_add(rd(rd(t + 0x58) as usize + 0x48)).wrapping_add(rd(rd(t + 0xf8) as usize + 0x18));
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::x86_64::__rdtscp(&mut 0);
        }
        for off in [0x08, 0x10, 0x60, 0x78, 0xa0] {
            unsafe { ((row + off) as *mut u64).write_volatile(sum) };
        }
    }
    sum
}

fn main() {
    let n: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(8000);
    // One shuffled 4 KiB slot per object: 24,000 of them is ~100 MB, far past any cache.
    let slots = n * 3;
    let mut heap = vec![1u64; slots * 512 + 512];
    let base = heap.as_mut_ptr() as usize;
    let mut order: Vec<usize> = (0..slots).collect();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..slots).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        order.swap(i, (seed % (i as u64 + 1)) as usize);
    }
    // Objects start at different offsets in their page, like a real heap.
    let at = |k: usize| base + order[k] * 4096 + (k * 7 % 48) * 64;
    let mut rows = vec![0u8; n * 0xa8 + 8];
    let rows = (rows.as_mut_ptr() as usize + 7) & !7;
    for i in 0..n {
        unsafe {
            ((rows + i * 0xa8) as *mut u64).write(at(i * 3) as u64);
            ((at(i * 3) + 0x58) as *mut u64).write(at(i * 3 + 1) as u64);
            ((at(i * 3) + 0xf8) as *mut u64).write(at(i * 3 + 2) as u64);
        }
    }
    // Between two frames the rest of the game has pushed all of this out of the cache.
    let mut other = vec![1u64; 96 << 17];
    let mut times = [Vec::new(), Vec::new()];
    let mut sums = [0u64; 2];
    for round in 0..60 {
        let (from, to) = (n * (round / 2 % 5) / 5, n * (round / 2 % 5 + 1) / 5);
        other.iter_mut().step_by(8).for_each(|v| *v = v.wrapping_add(1));
        let t = Instant::now();
        if round % 2 == 1 {
            unsafe { fetch_rows(rows, from, to, &READS) };
        }
        sums[round % 2] = sums[round % 2].wrapping_add(game_loop(rows, from, to));
        times[round % 2].push(t.elapsed().as_secs_f64() * 1e6);
    }
    assert_eq!(sums[0], sums[1], "the loop must compute the same thing either way");
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let (plain, ahead) = (median(&mut times[0]), median(&mut times[1]));
    println!("{n} textures, a fifth per frame: {plain:.0} us as the game does it, {ahead:.0} us with fetch-ahead ({:.1}x), same result", plain / ahead);
}

//! What `objects::mark` and `objects::sweep` are worth, without ARK: a table of objects scattered over a heap far larger
//! than the cache, walked the engine's way and this way. `cargo run --release --example object_walk [objects] [threads]`.
use game_toolkit::objects;
use std::time::Instant;

fn rd<T: Copy>(a: usize) -> T {
    unsafe { (a as *const T).read_volatile() }
}
fn wr<T: Copy>(a: usize, v: T) {
    unsafe { (a as *mut T).write_volatile(v) }
}

/// The engine's step to the next entry (`022fce10..022fcf0c`): size, chunk and entry checked and read again every time.
#[inline(always)]
fn entry(array: usize, i: i32) -> usize {
    let (sign, chunk) = (i >> 31 & 0xffff, (i + (i >> 31 & 0xffff)) >> 16);
    if i >= rd::<i32>(array + 0x24) || i < 0 || chunk >= rd::<i32>(array + 0x2c) || i >= rd::<i32>(array + 0x20) {
        panic!("not in the table");
    }
    let items: usize = rd(rd::<usize>(array + 0x10) + chunk as usize * 8);
    assert!(items != 0);
    items + (((i + sign) & 0xffff) - sign) as usize * 16
}
/// The engine's two loops as they read memory (`022fa560`, `022fcda0`).
#[inline(never)]
fn engine_mark(array: usize, roots: usize) {
    let (mut i, mut count) = (0, 0i32);
    while i < rd::<i32>(array + 0x24) {
        let o: usize = rd(entry(array, i));
        assert!(rd::<u32>(o + 8) >> 8 & 1 == 0 && rd::<u32>(o + 8) & 0x80_0800 == 0);
        count += 1;
        wr(roots + 16, count);
        let flags: u32 = rd(o + 8);
        if flags >> 22 & 1 == 0 {
            if flags >> 7 & 1 == 0 {
                wr(o + 8, flags | 0x100);
            } else {
                let k: i32 = rd(roots + 8);
                wr(rd::<usize>(roots) + k as usize * 8, o);
                wr(roots + 8, k + 1);
            }
        }
        if rd::<u8>(rd::<usize>(o + 0x10) + 0xa8) >> 5 & 1 != 0 {
            std::hint::black_box(o);
        }
        i += 1;
    }
}
#[inline(never)]
fn engine_sweep(array: usize) -> usize {
    let (mut i, mut left) = (0, 0);
    while i < rd::<i32>(array + 0x24) {
        let o: usize = rd(entry(array, i));
        let flags: u32 = rd(o + 8);
        if flags >> 8 & 1 != 0 && rd::<usize>(o + 0x10) != 0 && rd::<i32>(o + 12) == i {
            wr(o + 8, flags | 0x8000);
            left += 1;
        }
        i += 1;
    }
    left
}

fn main() {
    let n: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(500_000);
    let threads: usize = std::env::args().nth(2).and_then(|a| a.parse().ok()).unwrap_or(8);
    // One object per 4 KiB page or so, in shuffled order: ARK's objects sit among gigabytes of everything else it holds.
    let mut heap = vec![0u64; n * 520 + 520];
    let base = heap.as_mut_ptr() as usize;
    let mut order: Vec<usize> = (0..n).collect();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..n).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        order.swap(i, (seed % (i as u64 + 1)) as usize);
    }
    let class = vec![0u64; 24];
    let mut items = vec![[0usize; 2]; n.next_multiple_of(1 << 16)];
    for i in 0..n {
        let o = base + order[i] * 4160;
        items[i][0] = o;
        wr(o + 12, i as i32);
        wr(o + 16, class.as_ptr() as usize);
    }
    let chunks: Vec<usize> = items.chunks(1 << 16).map(|c| c.as_ptr() as usize).collect();
    let mut array = [0u64; 12];
    array[2] = chunks.as_ptr() as u64;
    array[4] = items.len() as u64 | (n as u64) << 32;
    array[5] = (chunks.len() as u64) << 32;
    let room = vec![0usize; n + 2];
    let reset = || {
        for i in 0..n {
            wr(items[i][0] + 8, if i % 8 == 0 { 0x80u32 } else { 0 });
        }
        [room.as_ptr() as u64, (n as u64 + 2) << 32, 0]
    };
    // Between the two passes the engine finds what is still in use: nearly everything.
    let find = || {
        for i in (0..n).filter(|i| i % 200 != 1) {
            wr(items[i][0] + 8, 0u32);
        }
    };
    // Between two collections the rest of the game has pushed all of this out of the cache.
    let mut other = vec![1u64; 96 << 17];
    let mut spill = || other.iter_mut().for_each(|x| *x = x.wrapping_mul(3));
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let mut times: [Vec<f64>; 4] = Default::default();
    for _ in 0..9 {
        let list = reset();
        spill();
        let t = Instant::now();
        engine_mark(array.as_ptr() as usize, list.as_ptr() as usize);
        times[0].push(ms(t));
        find();
        spill();
        let t = Instant::now();
        let left = engine_sweep(array.as_ptr() as usize);
        times[2].push(ms(t));

        let mut list = reset();
        spill();
        let t = Instant::now();
        let (seen, stop) = unsafe { objects::mark(array.as_ptr() as usize, 0, list.as_mut_ptr() as usize, 0, false, threads, |_| ()) };
        times[1].push(ms(t));
        assert!(seen as usize == n && stop.is_none());
        find();
        spill();
        let mut gone = 0;
        let t = Instant::now();
        let stop = unsafe { objects::sweep(array.as_ptr() as usize, 0, threads, |_| gone += 1) };
        times[3].push(ms(t));
        assert!(stop.is_none() && gone == left);
    }
    let mid = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let [a, b, c, d] = times.each_mut().map(mid);
    println!("{n} objects, {threads} threads: first pass {a:.1} -> {b:.1} ms ({:.1}x), last pass {c:.1} -> {d:.1} ms ({:.1}x)", a / b, c / d);
}

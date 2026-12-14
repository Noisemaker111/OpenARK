//! PhysX's broadphase reads its handle bitmaps 64 bytes at a time instead of 4 (`BIT_PHYSX_BITMAPS`,
//! Stage 107). `SimpleAABBManager::updateAABBsAndBP` scans three bitmaps sized for every bounds
//! handle in the scene on every step: `findLast` from the top, then a walk over words `0..=last`,
//! one 4-byte word per loop turn, nearly all of them zero (`ark_server_abi::physx_bitmaps` has the
//! sites and the numbers). Each stub here replaces one loop and leaves the registers the loop
//! leaves; a block of 16 words is skipped when all of it is zero, and the last 16 are read one by
//! one as stock does. Same words read, same answer, same handles in the same order.
//!
//! With the bit off at runtime, a stub runs stock's loop as compiled. Its jump targets are slots,
//! set at install from `ark_server_abi`; the tests point them at landing pads and run the real
//! stubs on random bitmaps against `find_last_words` / `next_set_word`.
use crate::{BIT_PHYSX_BITMAPS, GT_FRAME_MASK};
use ark_server_abi::physx_bitmaps::{
    FIND_LAST_ADDED, FIND_LAST_CHANGED, FIND_LAST_REMOVED, WALK_ADDED, WALK_CHANGED, WALK_REMOVED, WALK_END_RSP,
};
use game_toolkit::call::fn_addr;
use std::sync::atomic::{AtomicUsize, Ordering};

type Stub = unsafe extern "C" fn();

/// Bit index of `BIT_PHYSX_BITMAPS` for `bt` in the stubs.
const BIT_INDEX: u32 = BIT_PHYSX_BITMAPS.trailing_zeros();

// Jump targets of each stub: `[resume]` for a findLast, `[process, zero, exit]` for a walk.
static FL_ADDED: AtomicUsize = AtomicUsize::new(0);
static FL_CHANGED: AtomicUsize = AtomicUsize::new(0);
static FL_REMOVED: AtomicUsize = AtomicUsize::new(0);
static WK_ADDED: [AtomicUsize; 3] = [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)];
static WK_CHANGED: [AtomicUsize; 3] = [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)];
static WK_REMOVED: [AtomicUsize; 3] = [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)];

/// `findLast` whose answer goes to `ecx` (added, removed maps). Stock leaves `ecx = eax = last + 1`,
/// or `ecx = 1, eax = 0` when no word is set; `rdx` = the words when the count is not zero.
macro_rules! find_last_ecx {
    ($name:literal, $site:expr, $slot:path) => {
        std::arch::global_asm!(
            concat!(".global ", $name),
            concat!(".hidden ", $name),
            concat!($name, ":"),
            "bt qword ptr [rip + {mask}], {bit}",
            "jnc 9f",
            "mov ecx, dword ptr [rbx + {count}]",
            "and ecx, 0x7fffffff",
            "jz 8f",
            "mov rdx, qword ptr [rsp + {words}]",
            "2:",
            "cmp ecx, 16",
            "jb 3f",
            "mov rax, qword ptr [rdx + rcx*4 - 64]",
            "or rax, qword ptr [rdx + rcx*4 - 56]",
            "or rax, qword ptr [rdx + rcx*4 - 48]",
            "or rax, qword ptr [rdx + rcx*4 - 40]",
            "or rax, qword ptr [rdx + rcx*4 - 32]",
            "or rax, qword ptr [rdx + rcx*4 - 24]",
            "or rax, qword ptr [rdx + rcx*4 - 16]",
            "or rax, qword ptr [rdx + rcx*4 - 8]",
            "jnz 3f",
            "sub ecx, 16",
            "jmp 2b",
            "3:",
            "test ecx, ecx",
            "jz 8f",
            "dec ecx",
            "cmp dword ptr [rdx + rcx*4], 0",
            "je 3b",
            "and ecx, 0x7ffffff",
            "inc ecx",
            "mov eax, ecx",
            "jmp qword ptr [rip + {resume}]",
            "8:",
            "xor eax, eax",
            "mov ecx, 1",
            "jmp qword ptr [rip + {resume}]",
            // Stock, as compiled.
            "9:",
            "mov eax, 0x7fffffff",
            "and eax, dword ptr [rbx + {count}]",
            "4:",
            "mov ecx, 1",
            "test eax, eax",
            "je 5f",
            "dec eax",
            "mov ecx, eax",
            "mov rdx, qword ptr [rsp + {words}]",
            "cmp dword ptr [rdx + rcx*4], 0",
            "je 4b",
            "and eax, 0x7ffffff",
            "inc eax",
            "mov ecx, eax",
            "5:",
            "jmp qword ptr [rip + {resume}]",
            mask = sym GT_FRAME_MASK,
            bit = const BIT_INDEX,
            count = const $site.count,
            words = const $site.words,
            resume = sym $slot,
        );
    };
}

find_last_ecx!("arkfix_px_find_last_added", FIND_LAST_ADDED, FL_ADDED);
find_last_ecx!("arkfix_px_find_last_removed", FIND_LAST_REMOVED, FL_REMOVED);

// `findLast` of the changed map: stock leaves `r15d = eax = last + 1, ecx = last`, or `r15d = 1,
// eax = 0, ecx = 0` when no word is set; with a zero count `ecx` and `rdx` keep their values.
std::arch::global_asm!(
    ".global arkfix_px_find_last_changed",
    ".hidden arkfix_px_find_last_changed",
    "arkfix_px_find_last_changed:",
    "bt qword ptr [rip + {mask}], {bit}",
    "jnc 9f",
    "mov eax, dword ptr [rbx + {count}]",
    "and eax, 0x7fffffff",
    "jz 8f",
    "mov rdx, qword ptr [rsp + {words}]",
    "2:",
    "cmp eax, 16",
    "jb 3f",
    "mov rcx, qword ptr [rdx + rax*4 - 64]",
    "or rcx, qword ptr [rdx + rax*4 - 56]",
    "or rcx, qword ptr [rdx + rax*4 - 48]",
    "or rcx, qword ptr [rdx + rax*4 - 40]",
    "or rcx, qword ptr [rdx + rax*4 - 32]",
    "or rcx, qword ptr [rdx + rax*4 - 24]",
    "or rcx, qword ptr [rdx + rax*4 - 16]",
    "or rcx, qword ptr [rdx + rax*4 - 8]",
    "jnz 3f",
    "sub eax, 16",
    "jmp 2b",
    "3:",
    "test eax, eax",
    "jz 6f",
    "dec eax",
    "mov ecx, eax",
    "cmp dword ptr [rdx + rcx*4], 0",
    "je 3b",
    "and eax, 0x7ffffff",
    "inc eax",
    "mov r15d, eax",
    "jmp qword ptr [rip + {resume}]",
    // No word set: stock's last look was word 0.
    "6:",
    "xor ecx, ecx",
    "8:",
    "mov r15d, 1",
    "jmp qword ptr [rip + {resume}]",
    "9:",
    "mov eax, 0x7fffffff",
    "and eax, dword ptr [rbx + {count}]",
    "mov r15d, 1",
    "4:",
    "test eax, eax",
    "je 5f",
    "dec eax",
    "mov ecx, eax",
    "mov rdx, qword ptr [rsp + {words}]",
    "cmp dword ptr [rdx + rcx*4], 0",
    "je 4b",
    "and eax, 0x7ffffff",
    "inc eax",
    "mov r15d, eax",
    "5:",
    "jmp qword ptr [rip + {resume}]",
    mask = sym GT_FRAME_MASK,
    bit = const BIT_INDEX,
    count = const FIND_LAST_CHANGED.count,
    words = const FIND_LAST_CHANGED.words,
    resume = sym FL_CHANGED,
);

/// A walk's per-word head. Entered with `r14` < end (stock's loop never comes back at the end). A
/// set word goes to `process` with `rax` = words, `r12d` = the word, as stock; zero words are
/// skipped 16 at a time while 16 remain before the end. At the end stock leaves `r14 = end`,
/// `r12d = 0` (and `eax = end` where the end is read from the stack).
macro_rules! walk {
    ($name:literal, $site:expr, $slots:path, $end:literal, $end_exit:literal $(, $op:ident = const $val:expr)*) => {
        std::arch::global_asm!(
            concat!(".global ", $name),
            concat!(".hidden ", $name),
            concat!($name, ":"),
            "bt qword ptr [rip + {mask}], {bit}",
            "jnc 9f",
            "mov rax, qword ptr [rsp + {words}]",
            "mov r12d, dword ptr [rax + r14*4]",
            "test r12d, r12d",
            "jnz 6f",
            "inc r14",
            "2:",
            "lea r12d, [r14 + 16]",
            concat!("cmp r12d, ", $end),
            "ja 3f",
            "mov r12, qword ptr [rax + r14*4]",
            "or r12, qword ptr [rax + r14*4 + 8]",
            "or r12, qword ptr [rax + r14*4 + 16]",
            "or r12, qword ptr [rax + r14*4 + 24]",
            "or r12, qword ptr [rax + r14*4 + 32]",
            "or r12, qword ptr [rax + r14*4 + 40]",
            "or r12, qword ptr [rax + r14*4 + 48]",
            "or r12, qword ptr [rax + r14*4 + 56]",
            "jnz 3f",
            "add r14, 16",
            "jmp 2b",
            "3:",
            concat!("cmp r14d, ", $end),
            "je 5f",
            "mov r12d, dword ptr [rax + r14*4]",
            "test r12d, r12d",
            "jnz 6f",
            "inc r14",
            "jmp 3b",
            "5:",
            "xor r12d, r12d",
            $end_exit,
            "jmp qword ptr [rip + {slots} + 16]",
            "6:",
            "jmp qword ptr [rip + {slots}]",
            // Stock's head, as compiled; its zero path (`inc r14`, compare, loop) is stock's own code.
            "9:",
            "mov rax, qword ptr [rsp + {words}]",
            "mov r12d, dword ptr [rax + r14*4]",
            "test r12d, r12d",
            "jnz 6b",
            "jmp qword ptr [rip + {slots} + 8]",
            mask = sym GT_FRAME_MASK,
            bit = const BIT_INDEX,
            words = const $site.words,
            slots = sym $slots,
            $($op = const $val,)*
        );
    };
}

walk!("arkfix_px_walk_added", WALK_ADDED, WK_ADDED, "dword ptr [rsp + {end_rsp}]", "mov eax, dword ptr [rsp + {end_rsp}]", end_rsp = const WALK_END_RSP);
walk!("arkfix_px_walk_removed", WALK_REMOVED, WK_REMOVED, "dword ptr [rsp + {end_rsp}]", "mov eax, dword ptr [rsp + {end_rsp}]", end_rsp = const WALK_END_RSP);
walk!("arkfix_px_walk_changed", WALK_CHANGED, WK_CHANGED, "r15d", "nop");

unsafe extern "C" {
    fn arkfix_px_find_last_added();
    fn arkfix_px_find_last_changed();
    fn arkfix_px_find_last_removed();
    fn arkfix_px_walk_added();
    fn arkfix_px_walk_changed();
    fn arkfix_px_walk_removed();
}

fn set_targets() {
    FL_ADDED.store(FIND_LAST_ADDED.resume, Ordering::Release);
    FL_CHANGED.store(FIND_LAST_CHANGED.resume, Ordering::Release);
    FL_REMOVED.store(FIND_LAST_REMOVED.resume, Ordering::Release);
    for (slots, w) in [(&WK_ADDED, WALK_ADDED), (&WK_CHANGED, WALK_CHANGED), (&WK_REMOVED, WALK_REMOVED)] {
        slots[0].store(w.process, Ordering::Release);
        slots[1].store(w.zero, Ordering::Release);
        slots[2].store(w.exit, Ordering::Release);
    }
}

/// Installs the six stubs when the bit is on (a server booted without it runs PhysX untouched);
/// each checks the bytes it replaces. Returns how many went in.
pub(crate) fn install() -> u32 {
    if !crate::active(BIT_PHYSX_BITMAPS) {
        return 0;
    }
    set_targets();
    let sites: [(&str, usize, &[u8], usize); 6] = [
        (FIND_LAST_ADDED.name, FIND_LAST_ADDED.site, FIND_LAST_ADDED.bytes, fn_addr(arkfix_px_find_last_added as Stub)),
        (FIND_LAST_CHANGED.name, FIND_LAST_CHANGED.site, FIND_LAST_CHANGED.bytes, fn_addr(arkfix_px_find_last_changed as Stub)),
        (FIND_LAST_REMOVED.name, FIND_LAST_REMOVED.site, FIND_LAST_REMOVED.bytes, fn_addr(arkfix_px_find_last_removed as Stub)),
        (WALK_ADDED.name, WALK_ADDED.site, WALK_ADDED.bytes, fn_addr(arkfix_px_walk_added as Stub)),
        (WALK_CHANGED.name, WALK_CHANGED.site, WALK_CHANGED.bytes, fn_addr(arkfix_px_walk_changed as Stub)),
        (WALK_REMOVED.name, WALK_REMOVED.site, WALK_REMOVED.bytes, fn_addr(arkfix_px_walk_removed as Stub)),
    ];
    let mut n = 0;
    for (name, site, bytes, stub) in sites {
        match unsafe { crate::hotswap::attach_hook_replace(site, bytes, stub) } {
            Ok(()) => n += 1,
            Err(e) => eprintln!("arkfix: PhysX bitmap scan: {name} not replaced: {e}"),
        }
    }
    eprintln!("arkfix: PhysX AABB manager bitmaps read 64 bytes a step instead of 4 ({n}/6 loops)");
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_abi::physx_bitmaps::{find_last_words, next_set_word};

    /// Registers a stub leaves, and which of its targets it jumped to (0 resume/process, 1 zero, 2 exit).
    #[repr(C)]
    #[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
    struct Out {
        rax: u64,
        rcx: u64,
        rdx: u64,
        r12: u64,
        r14: u64,
        r15: u64,
        landed: u64,
    }

    /// The frame a stub sees: `rbx` points at the bitmap's fields, `[rsp+0x38]`/`[rsp+0x48]` hold the
    /// words, `[rsp+0x40]` the walk's end.
    #[repr(C)]
    struct In {
        stub: usize,
        rbx: usize,
        words: usize,
        end: u64,
        rcx: u64,
        rdx: u64,
        r14: u64,
        r15: u64,
    }

    // `px_test_enter(in: *const In, out: *mut Out)`: builds the frame, jumps into the stub; landing
    // pads 0..2 record the registers and return.
    std::arch::global_asm!(
        ".global px_test_enter",
        ".hidden px_test_enter",
        "px_test_enter:",
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "sub rsp, 0x88",
        "mov [rsp + 0x78], rsi",
        "mov rax, [rdi + 16]",
        "mov [rsp + 0x38], rax",
        "mov [rsp + 0x48], rax",
        "mov rax, [rdi + 24]",
        "mov [rsp + 0x40], rax",
        "mov rbx, [rdi + 8]",
        "mov rcx, [rdi + 32]",
        "mov rdx, [rdi + 40]",
        "mov r14, [rdi + 48]",
        "mov r15, [rdi + 56]",
        "mov rax, 0x5555555555555555",
        "mov r12, 0x6666666666666666",
        "jmp qword ptr [rdi]",
        ".global px_test_land0",
        ".hidden px_test_land0",
        "px_test_land0:",
        "mov r13, 0",
        "jmp 2f",
        ".global px_test_land1",
        ".hidden px_test_land1",
        "px_test_land1:",
        "mov r13, 1",
        "jmp 2f",
        ".global px_test_land2",
        ".hidden px_test_land2",
        "px_test_land2:",
        "mov r13, 2",
        "2:",
        "mov rsi, [rsp + 0x78]",
        "mov [rsi], rax",
        "mov [rsi + 8], rcx",
        "mov [rsi + 16], rdx",
        "mov [rsi + 24], r12",
        "mov [rsi + 32], r14",
        "mov [rsi + 40], r15",
        "mov [rsi + 48], r13",
        "add rsp, 0x88",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );

    unsafe extern "C" {
        fn px_test_enter(input: *const In, out: *mut Out);
        fn px_test_land0();
        fn px_test_land1();
        fn px_test_land2();
    }

    fn land() {
        let pads = [fn_addr(px_test_land0 as Stub), fn_addr(px_test_land1 as Stub), fn_addr(px_test_land2 as Stub)];
        for f in [&FL_ADDED, &FL_CHANGED, &FL_REMOVED] {
            f.store(pads[0], Ordering::Relaxed);
        }
        for w in [&WK_ADDED, &WK_CHANGED, &WK_REMOVED] {
            for (slot, pad) in w.iter().zip(pads) {
                slot.store(pad, Ordering::Relaxed);
            }
        }
    }

    fn run(stub: Stub, fields: &[u64; 0x20], words: &[u32], end: u64, regs: (u64, u64, u64, u64)) -> Out {
        let input = In { stub: fn_addr(stub), rbx: fields.as_ptr() as usize, words: words.as_ptr() as usize, end, rcx: regs.0, rdx: regs.1, r14: regs.2, r15: regs.3 };
        let mut out = Out::default();
        unsafe { px_test_enter(&input, &mut out) };
        out
    }

    fn with_bit<T>(on: bool, f: impl FnOnce() -> T) -> T {
        let before = GT_FRAME_MASK.swap(if on { u64::MAX } else { 0 }, Ordering::Relaxed);
        let r = f();
        GT_FRAME_MASK.store(before, Ordering::Relaxed);
        r
    }

    /// A bitmap of `n` words with `set` random set words (xorshift, so a failure replays).
    fn bitmap(seed: &mut u64, n: usize, set: usize) -> Vec<u32> {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let mut w = vec![0u32; n.max(1)];
        for _ in 0..set {
            if n > 0 {
                let i = (next() % n as u64) as usize;
                w[i] |= 1 << (next() % 32);
            }
        }
        w
    }

    fn shapes() -> Vec<Vec<u32>> {
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let mut v = vec![vec![0u32; 1], vec![7u32], vec![0u32; 16], vec![0u32; 17]];
        for n in [1usize, 2, 15, 16, 17, 31, 32, 33, 63, 64, 65, 100, 1000, 15_301] {
            for set in [0, 1, 2, 5, 40] {
                v.push(bitmap(&mut seed, n, set));
            }
            let mut top = vec![0u32; n];
            top[n - 1] = 1 << 31;
            v.push(top);
            let mut bottom = vec![0u32; n];
            bottom[0] = 1;
            v.push(bottom);
        }
        v
    }

    #[test]
    fn find_last_stubs_leave_stocks_registers() {
        land();
        for words in shapes() {
            for count in [words.len() as u32, words.len() as u32 | 0x8000_0000, 0] {
                let n = (count & 0x7fff_ffff) as usize;
                let want = find_last_words(&words, count);
                for (stub, site) in [(arkfix_px_find_last_added as Stub, FIND_LAST_ADDED), (arkfix_px_find_last_removed, FIND_LAST_REMOVED), (arkfix_px_find_last_changed, FIND_LAST_CHANGED)] {
                    let mut fields = [0u64; 0x20];
                    fields[site.count / 8] = count as u64;
                    let regs = (0xc0c0_c0c0_c0c0, 0xd0d0_d0d0_d0d0, 0, 0xf0f0_f0f0_f0f0);
                    let stock = with_bit(false, || run(stub, &fields, &words, 0, regs));
                    let fast = with_bit(true, || run(stub, &fields, &words, 0, regs));
                    assert_eq!(fast, stock, "{} n={n} count={count:#x} words={words:?}", site.name);
                    match site.out {
                        ark_server_abi::physx_bitmaps::FindLastOut::Ecx => assert_eq!(stock.rcx as u32, want, "{} n={n}", site.name),
                        ark_server_abi::physx_bitmaps::FindLastOut::R15 => assert_eq!(stock.r15 as u32, want, "{} n={n}", site.name),
                    }
                }
            }
        }
    }

    /// Runs a whole walk as stock's code around the head would: a set word is processed (its bits
    /// consumed, so `r12d = 0`), then `inc r14`, compare with the end, back to the head.
    fn walk_words(stub: Stub, words: &[u32], end: u32, on: bool) -> (Vec<u32>, Out) {
        let fields = [0u64; 0x20];
        let (mut seen, mut r14) = (Vec::new(), 0u64);
        loop {
            let out = with_bit(on, || run(stub, &fields, words, end as u64, (0, 0, r14, end as u64)));
            match out.landed {
                0 => {
                    assert_eq!(out.r12 as u32, words[out.r14 as usize]);
                    assert_eq!(out.rax as usize, words.as_ptr() as usize);
                    seen.push(out.r14 as u32);
                }
                1 => assert_eq!(out.r12, 0),
                _ => return (seen, out),
            }
            r14 = out.r14 + 1;
            if r14 as u32 == end {
                return (seen, Out { r14, ..out });
            }
        }
    }

    #[test]
    fn walk_stubs_visit_the_same_words_and_end_like_stock() {
        land();
        for words in shapes() {
            let end = find_last_words(&words, words.len() as u32).min(words.len() as u32);
            let want: Vec<u32> = (0..end).filter(|&i| words[i as usize] != 0).collect();
            assert_eq!(next_set_word(&words, 0, end), want.first().copied().unwrap_or(end));
            for (stub, name) in [(arkfix_px_walk_added as Stub, "added"), (arkfix_px_walk_removed, "removed"), (arkfix_px_walk_changed, "changed")] {
                let (stock, _) = walk_words(stub, &words, end, false);
                let (fast, last) = walk_words(stub, &words, end, true);
                assert_eq!(stock, want, "{name} stock n={} end={end}", words.len());
                assert_eq!(fast, want, "{name} fast n={} end={end}", words.len());
                if last.landed == 2 {
                    assert_eq!((last.r14, last.r12 as u32), (end as u64, 0), "{name} exit");
                    if name != "changed" {
                        assert_eq!(last.rax as u32, end, "{name} exit eax");
                    }
                }
            }
        }
    }
}

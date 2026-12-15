//! Zero-allocation `FNameEntry` substring check replacing `APrimalBuff::Tick`'s per-tick
//! `GetName().Find(L"Buff_Mission_Modular_FinalBattle")` `FString` allocation/free
//! (`BIT_BUFF_NAME_FAST`, Stage 107.1).
//!
//! `ark_server_abi::buff_name` holds the verified Linux patch site (`0x9b66e5..0x9b6740`, 91 bytes),
//! stock fallback callees, and exact `FNameEntry` substring scan. Because `FNameEntry` entries in
//! UE4's append-only `TNameEntryArray` are immutable for the lifetime of the server, a 1024-slot
//! direct-mapped L1 cache turns steady-state buff ticks into a single atomic load + compare.
//!
//! When `BIT_BUFF_NAME_FAST` is cleared in `GT_FRAME_MASK` at runtime, the stub runs stock's exact
//! `GetFName -> FName::ToString -> FString::Find -> FMemory::Free` sequence.

use crate::hotswap::attach_hook_replace;
use crate::{BIT_BUFF_NAME_FAST, GT_FRAME_MASK, active};
use ark_server_abi::buff_name::{
    FINAL_BATTLE_NEEDLE_UPPER, FINAL_BATTLE_NEEDLE_UTF32, FNAME_TO_STRING, FSTRING_FIND, PRIMAL_BUFF_TICK_CHECK_BYTES,
    PRIMAL_BUFF_TICK_CHECK_SITE, PRIMAL_BUFF_TICK_FOUND, PRIMAL_BUFF_TICK_NOT_FOUND, STOCK_FMEMORY_FREE,
    UOBJECT_GET_FNAME, fname_entry_contains_ascii_ci, gnames_table, uobj_name_index,
};
use game_toolkit::call::fn_addr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

type Stub = unsafe extern "C" fn();
type CheckFn = unsafe extern "C" fn(usize) -> u8;

const BIT_INDEX: u32 = BIT_BUFF_NAME_FAST.trailing_zeros();

/// Direct-mapped cache of `ComparisonIndex -> bool` (8 KiB, L1-resident).
/// Slot encoding: `EMPTY = u64::MAX`, otherwise `((index as u32 as u64) << 1) | (matched as u64)`.
const CACHE_SLOTS: usize = 1024;
const CACHE_MASK: usize = CACHE_SLOTS - 1;
const CACHE_EMPTY: u64 = u64::MAX;

static NAME_CACHE: [AtomicU64; CACHE_SLOTS] = [const { AtomicU64::new(CACHE_EMPTY) }; CACHE_SLOTS];

/// Indirect check function slot called by the asm stub (`arkfix_buff_has_final_battle_name` in prod;
/// mock-table wrapper in unit tests).
static CHECK_FN_SLOT: AtomicUsize = AtomicUsize::new(0);
/// Resume targets for the asm stub: `[found (0x9b6740), not_found (0x9b6822)]`.
static BUFF_TARGETS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// Stock fallback callees + needle pointer for runtime bit-off execution:
/// `[GetFName, FName::ToString, FString::Find, FMemory::Free, NeedleUtf32]`.
static STOCK_FNS: [AtomicUsize; 5] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];

#[inline]
pub(crate) fn clear_cache() {
    for slot in &NAME_CACHE {
        slot.store(CACHE_EMPTY, Ordering::Relaxed);
    }
}

/// Evaluates whether `name_index` in `names_table` contains `"Buff_Mission_Modular_FinalBattle"`
/// case-insensitively, using the L1 direct-mapped cache.
///
/// # Safety
/// `names_table` must be 0 or point to a valid `TNameEntryArray`.
#[inline]
pub(crate) unsafe fn has_final_battle_name_cached(names_table: usize, name_index: i32) -> bool {
    if name_index < 0 || names_table == 0 {
        return false;
    }
    let idx_u64 = (name_index as u32) as u64;
    let slot = &NAME_CACHE[(name_index as usize) & CACHE_MASK];
    let cached = slot.load(Ordering::Relaxed);
    if cached != CACHE_EMPTY && (cached >> 1) == idx_u64 {
        return (cached & 1) != 0;
    }
    let matched = unsafe { fname_entry_contains_ascii_ci(names_table, name_index, FINAL_BATTLE_NEEDLE_UPPER) };
    slot.store((idx_u64 << 1) | u64::from(matched), Ordering::Relaxed);
    matched
}

/// Fast-path helper invoked from `arkfix_buff_name_check` with `rdi = APrimalBuff*`.
unsafe extern "C" fn arkfix_buff_has_final_battle_name(buff: usize) -> u8 {
    let name_index = unsafe { uobj_name_index(buff) };
    let table = gnames_table();
    u8::from(unsafe { has_final_battle_name_cached(table, name_index) })
}

// Replaces `APrimalBuff::Tick` `0x9b66e5..0x9b6740`.
// Entry: `r12 = APrimalBuff* this`, `rsp % 16 == 0` (prologue pushed 6 regs + `sub rsp, 0x3718`).
// All caller-saved registers are dead across the original 4-call block; callee-saved registers
// (`rbp, r12, r13, r14, r15`) are preserved across both paths (`rbx` is also preserved on the fast
// path and mirrors stock's `mov ebx, eax` on the fallback path).
std::arch::global_asm!(
    ".global arkfix_buff_name_check",
    ".hidden arkfix_buff_name_check",
    "arkfix_buff_name_check:",
    "bt qword ptr [rip + {mask}], {bit}",
    "jnc 9f",
    "mov rdi, r12",
    "call qword ptr [rip + {check_slot}]",
    "test al, al",
    "jnz 1f",
    "jmp qword ptr [rip + {targets} + 8]",
    "1:",
    "jmp qword ptr [rip + {targets}]",
    // Stock sequence as compiled at 0x9b66e5..0x9b6740 (used when bit is toggled off at runtime).
    "9:",
    "mov rdi, r12",
    "call qword ptr [rip + {stock_fns}]",
    "mov qword ptr [rbp - 0x3640], rax",
    "lea rbx, [rbp - 0x36c0]",
    "lea rsi, [rbp - 0x3640]",
    "mov rdi, rbx",
    "call qword ptr [rip + {stock_fns} + 8]",
    "mov rsi, qword ptr [rip + {stock_fns} + 32]",
    "mov edx, 1",
    "xor ecx, ecx",
    "mov r8d, 0xffffffff",
    "mov rdi, rbx",
    "call qword ptr [rip + {stock_fns} + 16]",
    "mov ebx, eax",
    "mov rdi, qword ptr [rbp - 0x36c0]",
    "test rdi, rdi",
    "je 2f",
    "call qword ptr [rip + {stock_fns} + 24]",
    "2:",
    "cmp ebx, 0xffffffff",
    "je 3f",
    "jmp qword ptr [rip + {targets}]",
    "3:",
    "jmp qword ptr [rip + {targets} + 8]",
    mask = sym GT_FRAME_MASK,
    bit = const BIT_INDEX,
    check_slot = sym CHECK_FN_SLOT,
    targets = sym BUFF_TARGETS,
    stock_fns = sym STOCK_FNS,
);

unsafe extern "C" {
    fn arkfix_buff_name_check();
}

fn set_targets() {
    CHECK_FN_SLOT.store(fn_addr(arkfix_buff_has_final_battle_name as CheckFn), Ordering::Release);
    BUFF_TARGETS[0].store(PRIMAL_BUFF_TICK_FOUND, Ordering::Release);
    BUFF_TARGETS[1].store(PRIMAL_BUFF_TICK_NOT_FOUND, Ordering::Release);
    STOCK_FNS[0].store(UOBJECT_GET_FNAME, Ordering::Release);
    STOCK_FNS[1].store(FNAME_TO_STRING, Ordering::Release);
    STOCK_FNS[2].store(FSTRING_FIND, Ordering::Release);
    STOCK_FNS[3].store(STOCK_FMEMORY_FREE, Ordering::Release);
    STOCK_FNS[4].store(FINAL_BATTLE_NEEDLE_UTF32, Ordering::Release);
}

/// Installs the `APrimalBuff::Tick` name-check stub when `BIT_BUFF_NAME_FAST` is enabled at
/// activation. Verifies all 91 replaced bytes before patching.
pub(crate) fn install() -> u32 {
    if !active(BIT_BUFF_NAME_FAST) {
        return 0;
    }
    clear_cache();
    set_targets();
    match unsafe {
        attach_hook_replace(
            PRIMAL_BUFF_TICK_CHECK_SITE,
            PRIMAL_BUFF_TICK_CHECK_BYTES,
            fn_addr(arkfix_buff_name_check as Stub),
        )
    } {
        Ok(()) => {
            eprintln!("arkfix: APrimalBuff::Tick uses zero-alloc FNameEntry FinalBattle check (1/1 site)");
            1
        }
        Err(e) => {
            eprintln!("arkfix: buff_name site not replaced: {e}");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_abi::buff_name::NAME_ENTRY_TEXT_OFF;
    use ark_server_abi::offsets::OBJ_NAME;
    use ark_server_abi::ue::write;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static TEST_NAMES_TABLE: AtomicUsize = AtomicUsize::new(0);
    static MOCK_ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
    static MOCK_FREE_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[repr(C)]
    #[derive(Default, Debug, PartialEq, Eq)]
    struct StubOut {
        landed: u64, // 0 = found, 1 = not_found
        r12: u64,
        r13: u64,
        r14: u64,
        r15: u64,
    }

    // Mirrors `APrimalBuff::Tick`'s stack frame so `[rbp - 0x3640]` and `[rbp - 0x36c0]` are valid
    // and `rsp % 16 == 0` on entry to `arkfix_buff_name_check`.
    std::arch::global_asm!(
        ".global buff_test_enter",
        ".hidden buff_test_enter",
        "buff_test_enter:",
        "push rbp",
        "mov rbp, rsp",
        "push r15",
        "push r14",
        "push r13",
        "push r12",
        "push rbx",
        "sub rsp, 0x3718",
        "mov [rbp - 0x3700], rsi", // save out ptr
        "mov r12, rdi",            // buff ptr
        "mov r13, 0x1313131313131313",
        "mov r14, 0x1414141414141414",
        "mov r15, 0x1515151515151515",
        "jmp arkfix_buff_name_check",
        ".global buff_test_found",
        ".hidden buff_test_found",
        "buff_test_found:",
        "xor eax, eax",
        "jmp 2f",
        ".global buff_test_not_found",
        ".hidden buff_test_not_found",
        "buff_test_not_found:",
        "mov eax, 1",
        "2:",
        "mov rsi, [rbp - 0x3700]",
        "mov [rsi], rax",
        "mov [rsi + 8], r12",
        "mov [rsi + 16], r13",
        "mov [rsi + 24], r14",
        "mov [rsi + 32], r15",
        "add rsp, 0x3718",
        "pop rbx",
        "pop r12",
        "pop r13",
        "pop r14",
        "pop r15",
        "pop rbp",
        "ret",
    );

    unsafe extern "C" {
        fn buff_test_enter(buff: usize, out: &mut StubOut);
        fn buff_test_found();
        fn buff_test_not_found();
    }

    unsafe extern "C" fn test_check_fn(buff: usize) -> u8 {
        let idx = unsafe { uobj_name_index(buff) };
        let tbl = TEST_NAMES_TABLE.load(Ordering::Relaxed);
        u8::from(unsafe { has_final_battle_name_cached(tbl, idx) })
    }

    unsafe extern "C" fn mock_get_fname(buff: usize) -> u64 {
        let idx = unsafe { uobj_name_index(buff) };
        (idx as u32) as u64
    }

    unsafe extern "C" fn mock_fname_to_string(out_fstr: usize, fname_ptr: usize) -> usize {
        MOCK_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        let idx = unsafe { ark_server_abi::ue::read::<i32>(fname_ptr) };
        // Store a non-null sentinel pointer equal to `idx as usize + 0x10000` so mock_find & mock_free see it.
        unsafe { write::<usize>(out_fstr, (idx as usize).wrapping_add(0x10000)) };
        out_fstr
    }

    unsafe extern "C" fn mock_fstring_find(fstr: usize, needle: usize, search_case: i32, dir: i32, start: i32) -> i32 {
        assert_eq!(needle, 0x3fab_2b4);
        assert_eq!(search_case, 1);
        assert_eq!(dir, 0);
        assert_eq!(start, -1);
        let packed = unsafe { ark_server_abi::ue::read::<usize>(fstr) };
        let idx = packed.wrapping_sub(0x10000) as i32;
        let tbl = TEST_NAMES_TABLE.load(Ordering::Relaxed);
        if unsafe { fname_entry_contains_ascii_ci(tbl, idx, FINAL_BATTLE_NEEDLE_UPPER) } {
            0
        } else {
            -1
        }
    }

    unsafe extern "C" fn mock_free(ptr: usize) {
        assert_ne!(ptr, 0);
        MOCK_FREE_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    fn make_entry(index: i32, text: &str, wide: bool) -> Vec<u64> {
        let payload_bytes = if wide { (text.chars().count() + 1) * 4 } else { text.len() + 1 };
        let buf = vec![0u64; (NAME_ENTRY_TEXT_OFF + payload_bytes).div_ceil(8)];
        let base = buf.as_ptr() as usize;
        unsafe {
            write::<i32>(base, (index << 1) | i32::from(wide));
            if wide {
                for (i, c) in text.chars().enumerate() {
                    write::<u32>(base + NAME_ENTRY_TEXT_OFF + i * 4, c as u32);
                }
                write::<u32>(base + NAME_ENTRY_TEXT_OFF + text.chars().count() * 4, 0);
            } else {
                for (i, &b) in text.as_bytes().iter().enumerate() {
                    write::<u8>(base + NAME_ENTRY_TEXT_OFF + i, b);
                }
                write::<u8>(base + NAME_ENTRY_TEXT_OFF + text.len(), 0);
            }
        }
        buf
    }

    fn with_bit<T>(on: bool, f: impl FnOnce() -> T) -> T {
        let prev = GT_FRAME_MASK.swap(if on { u64::MAX } else { 0 }, Ordering::Relaxed);
        let r = f();
        GT_FRAME_MASK.store(prev, Ordering::Relaxed);
        r
    }

    #[test]
    fn asm_stub_matches_stock_branch_preserves_regs_and_eliminates_allocs() {
        let _g = TEST_LOCK.lock().unwrap();
        clear_cache();
        MOCK_ALLOC_COUNT.store(0, Ordering::Relaxed);
        MOCK_FREE_COUNT.store(0, Ordering::Relaxed);

        let samples = [
            ("Buff_SwampFever_C", false, false),
            ("Buff_Mission_Modular_FinalBattle_C", false, true),
            ("gen2_buff_mission_modular_finalbattle_boss", true, true),
            ("Buff_Mission_Modular_FinalBattl", false, false),
            ("PREFIX_BUFF_MISSION_MODULAR_FINALBATTLE_SUFFIX", true, true),
            ("None", false, false),
        ];

        let mut chunk = vec![0usize; 1 << 14];
        let mut backing = Vec::new();
        for (i, &(name, wide, _)) in samples.iter().enumerate() {
            // Also test cache collision at `i + CACHE_SLOTS`.
            let idx = if i % 2 == 0 { i as i32 } else { (i + CACHE_SLOTS) as i32 };
            let entry = make_entry(idx, name, wide);
            chunk[idx as usize] = entry.as_ptr() as usize;
            backing.push(entry);
        }
        let mut table = vec![0usize; 256];
        table[0] = chunk.as_ptr() as usize;
        TEST_NAMES_TABLE.store(table.as_ptr() as usize, Ordering::Release);

        CHECK_FN_SLOT.store(fn_addr(test_check_fn as CheckFn), Ordering::Release);
        BUFF_TARGETS[0].store(fn_addr(buff_test_found as Stub), Ordering::Release);
        BUFF_TARGETS[1].store(fn_addr(buff_test_not_found as Stub), Ordering::Release);
        STOCK_FNS[0].store(fn_addr(mock_get_fname as unsafe extern "C" fn(usize) -> u64), Ordering::Release);
        STOCK_FNS[1].store(fn_addr(mock_fname_to_string as unsafe extern "C" fn(usize, usize) -> usize), Ordering::Release);
        STOCK_FNS[2].store(
            fn_addr(mock_fstring_find as unsafe extern "C" fn(usize, usize, i32, i32, i32) -> i32),
            Ordering::Release,
        );
        STOCK_FNS[3].store(fn_addr(mock_free as unsafe extern "C" fn(usize)), Ordering::Release);
        STOCK_FNS[4].store(FINAL_BATTLE_NEEDLE_UTF32, Ordering::Release);

        let buff = vec![0u64; 8];
        let buff_addr = buff.as_ptr() as usize;

        for pass in 0..3 {
            for (i, &(name, _, want_found)) in samples.iter().enumerate() {
                let idx = if i % 2 == 0 { i as i32 } else { (i + CACHE_SLOTS) as i32 };
                unsafe { write::<i32>(buff_addr + OBJ_NAME, idx) };
                unsafe { write::<i32>(buff_addr + OBJ_NAME + 4, pass) };

                let mut fast_out = StubOut::default();
                let allocs_before = MOCK_ALLOC_COUNT.load(Ordering::Relaxed);
                with_bit(true, || unsafe { buff_test_enter(buff_addr, &mut fast_out) });
                assert_eq!(MOCK_ALLOC_COUNT.load(Ordering::Relaxed), allocs_before, "fast path allocated!");

                let mut stock_out = StubOut::default();
                with_bit(false, || unsafe { buff_test_enter(buff_addr, &mut stock_out) });

                let want_landed = if want_found { 0 } else { 1 };
                assert_eq!(fast_out.landed, want_landed, "fast mismatch for {name}");
                assert_eq!(stock_out.landed, want_landed, "stock mismatch for {name}");
                assert_eq!(fast_out, stock_out, "callee-saved regs diverged for {name}");
                assert_eq!(fast_out.r12, buff_addr as u64);
                assert_eq!(fast_out.r13, 0x1313_1313_1313_1313);
                assert_eq!(fast_out.r14, 0x1414_1414_1414_1414);
                assert_eq!(fast_out.r15, 0x1515_1515_1515_1515);
            }
        }
        assert_eq!(MOCK_ALLOC_COUNT.load(Ordering::Relaxed), samples.len() * 3);
        assert_eq!(MOCK_FREE_COUNT.load(Ordering::Relaxed), samples.len() * 3);
        drop(backing);
    }
}

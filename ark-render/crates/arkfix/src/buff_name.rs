//! Zero-allocation `FNameEntry` substring checks replacing `GetName().Find(L"Buff_Mission_Modular_FinalBattle")`
//! in `APrimalBuff::Tick` and `AShooterCharacter::Tick` (`BIT_BUFF_NAME_FAST`, Stage 107.1).
//!
//! Each replaced site (`ark_server_abi::buff_name`) runs a tiny stub that checks `GT_FRAME_MASK`:
//! when the bit is on, it inspects `this->Name`'s `FNameEntry` directly with zero allocations and
//! writes the exact find index (`-1` if absent) into the register stock expects (`ebx` in
//! `APrimalBuff::Tick`, `r12d` in `AShooterCharacter::Tick`); when the bit is off at runtime, it
//! delegates to stock's `GetFName -> FName::ToString -> FString::Find -> FMemory::Free`.
use crate::{BIT_BUFF_NAME_FAST, GT_FRAME_MASK, active};
use ark_server_abi::buff_name::{
    BUFF_TICK_FIND, CHAR_TICK_FIND, find_mission_final_battle_fast, find_mission_final_battle_stock,
};
use game_toolkit::call::fn_addr;
use std::sync::atomic::{AtomicUsize, Ordering};

type Stub = unsafe extern "C" fn();
type FinderFn = unsafe extern "C" fn(usize) -> i32;

const BIT_INDEX: u32 = BIT_BUFF_NAME_FAST.trailing_zeros();

static RESUME_BUFF_TICK: AtomicUsize = AtomicUsize::new(0);
static RESUME_CHAR_TICK: AtomicUsize = AtomicUsize::new(0);
static FAST_FINDER: AtomicUsize = AtomicUsize::new(0);
static STOCK_FINDER: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn fast_finder_entry(obj: usize) -> i32 {
    unsafe { find_mission_final_battle_fast(obj) }
}

unsafe extern "C" fn stock_finder_entry(obj: usize) -> i32 {
    unsafe { find_mission_final_battle_stock(obj) }
}

// Replaces `APrimalBuff::Tick` `0x9b66e5..0x9b6737`: `r12` = `APrimalBuff*`, result in `ebx`,
// resumes at `0x9b6737` (`cmp ebx, 0xffffffff; je 0x9b6822`). `rsp` is 16-byte aligned on entry.
std::arch::global_asm!(
    ".global arkfix_buff_tick_name_check",
    ".hidden arkfix_buff_tick_name_check",
    "arkfix_buff_tick_name_check:",
    "bt qword ptr [rip + {mask}], {bit}",
    "mov rdi, r12",
    "jnc 9f",
    "call qword ptr [rip + {fast}]",
    "mov ebx, eax",
    "jmp qword ptr [rip + {resume}]",
    "9:",
    "call qword ptr [rip + {stock}]",
    "mov ebx, eax",
    "jmp qword ptr [rip + {resume}]",
    mask = sym GT_FRAME_MASK,
    bit = const BIT_INDEX,
    fast = sym FAST_FINDER,
    stock = sym STOCK_FINDER,
    resume = sym RESUME_BUFF_TICK,
);

// Replaces `AShooterCharacter::Tick` `0xd5ab00..0xd5ab45`: `rdi` = `APrimalBuff*`, result in
// `r12d`, resumes at `0xd5ab45` (`cmp r12d, 0xffffffff; jne 0xd5ab61`). `rsp` is 16-byte aligned.
std::arch::global_asm!(
    ".global arkfix_char_tick_name_check",
    ".hidden arkfix_char_tick_name_check",
    "arkfix_char_tick_name_check:",
    "bt qword ptr [rip + {mask}], {bit}",
    "jnc 9f",
    "call qword ptr [rip + {fast}]",
    "mov r12d, eax",
    "jmp qword ptr [rip + {resume}]",
    "9:",
    "call qword ptr [rip + {stock}]",
    "mov r12d, eax",
    "jmp qword ptr [rip + {resume}]",
    mask = sym GT_FRAME_MASK,
    bit = const BIT_INDEX,
    fast = sym FAST_FINDER,
    stock = sym STOCK_FINDER,
    resume = sym RESUME_CHAR_TICK,
);

unsafe extern "C" {
    fn arkfix_buff_tick_name_check();
    fn arkfix_char_tick_name_check();
}

/// Installs both zero-allocation buff-name stubs when `BIT_BUFF_NAME_FAST` is enabled at
/// activation; a server booted without the bit runs stock untouched.
pub(crate) fn install() -> u32 {
    if !active(BIT_BUFF_NAME_FAST) {
        return 0;
    }
    FAST_FINDER.store(fn_addr(fast_finder_entry as FinderFn), Ordering::Release);
    STOCK_FINDER.store(fn_addr(stock_finder_entry as FinderFn), Ordering::Release);
    RESUME_BUFF_TICK.store(BUFF_TICK_FIND.resume, Ordering::Release);
    RESUME_CHAR_TICK.store(CHAR_TICK_FIND.resume, Ordering::Release);

    let sites = [
        (BUFF_TICK_FIND.name, BUFF_TICK_FIND.site, BUFF_TICK_FIND.bytes, fn_addr(arkfix_buff_tick_name_check as Stub)),
        (CHAR_TICK_FIND.name, CHAR_TICK_FIND.site, CHAR_TICK_FIND.bytes, fn_addr(arkfix_char_tick_name_check as Stub)),
    ];
    let mut n = 0u32;
    for (name, site, bytes, stub) in sites {
        match unsafe { crate::hotswap::attach_hook_replace(site, bytes, stub) } {
            Ok(()) => n += 1,
            Err(e) => eprintln!("arkfix: buff name check: {name} not replaced: {e}"),
        }
    }
    eprintln!("arkfix: buff mission-name check uses zero-alloc FNameEntry scan ({n}/2 sites)");
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[repr(C)]
    #[derive(Default, Debug, PartialEq, Eq)]
    struct Out {
        rbx: u64,
        r12: u64,
        r13: u64,
        r14: u64,
        r15: u64,
    }

    #[repr(C)]
    struct In {
        stub: usize,
        rdi: u64,
        rbx: u64,
        r12: u64,
        r13: u64,
        r14: u64,
        r15: u64,
    }

    // Builds an exact 16-byte-aligned frame (`6 pushes = 48` + `sub rsp, 0x18` + return addr 8 = 72?
    // Wait: on entry to `bn_test_enter`, rsp % 16 == 8; 6 pushes -> rsp % 16 == 8; `sub rsp, 0x18` -> rsp % 16 == 0!)
    // and jumps into the stub; `bn_test_land` records callee-saved regs and returns.
    std::arch::global_asm!(
        ".global bn_test_enter",
        ".hidden bn_test_enter",
        "bn_test_enter:",
        "push rbp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "sub rsp, 0x18",
        "mov [rsp + 0x08], rsi",
        "mov rax, [rdi]",
        "mov rbx, [rdi + 16]",
        "mov r12, [rdi + 24]",
        "mov r13, [rdi + 32]",
        "mov r14, [rdi + 40]",
        "mov r15, [rdi + 48]",
        "mov rdi, [rdi + 8]",
        "jmp rax",
        ".global bn_test_land",
        ".hidden bn_test_land",
        "bn_test_land:",
        "mov rsi, [rsp + 0x08]",
        "mov [rsi], rbx",
        "mov [rsi + 8], r12",
        "mov [rsi + 16], r13",
        "mov [rsi + 24], r14",
        "mov [rsi + 32], r15",
        "add rsp, 0x18",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );

    unsafe extern "C" {
        fn bn_test_enter(input: *const In, out: *mut Out);
        fn bn_test_land();
    }

    unsafe extern "C" fn mock_fast(obj: usize) -> i32 {
        if obj == 0xdead_beef { 3 } else { -1 }
    }

    unsafe extern "C" fn mock_stock(obj: usize) -> i32 {
        if obj == 0xdead_beef { 300 } else { -2 }
    }

    #[test]
    fn stubs_set_expected_registers_preserve_callee_saved_and_respect_mask() {
        let _g = TEST_LOCK.lock().unwrap();
        let prev_mask = GT_FRAME_MASK.load(Ordering::Relaxed);
        FAST_FINDER.store(fn_addr(mock_fast as FinderFn), Ordering::Release);
        STOCK_FINDER.store(fn_addr(mock_stock as FinderFn), Ordering::Release);
        let land = fn_addr(bn_test_land as Stub);
        RESUME_BUFF_TICK.store(land, Ordering::Release);
        RESUME_CHAR_TICK.store(land, Ordering::Release);

        // 1. APrimalBuff::Tick stub: reads `r12`, writes `ebx` (zero-extended 32-bit), preserves `r12..r15`.
        for (bit_on, obj, want_ebx) in [
            (true, 0xdead_beefu64, 3u64),
            (true, 0x1234_5678u64, 0xffff_ffffu64),
            (false, 0xdead_beefu64, 300u64),
            (false, 0x1234_5678u64, (-2i32 as u32) as u64),
        ] {
            GT_FRAME_MASK.store(if bit_on { BIT_BUFF_NAME_FAST } else { 0 }, Ordering::Relaxed);
            let input = In {
                stub: fn_addr(arkfix_buff_tick_name_check as Stub),
                rdi: 0x1111,
                rbx: 0x2222_2222_2222_2222,
                r12: obj,
                r13: 0x3333_3333_3333_3333,
                r14: 0x4444_4444_4444_4444,
                r15: 0x5555_5555_5555_5555,
            };
            let mut out = Out::default();
            unsafe { bn_test_enter(&input, &mut out) };
            assert_eq!(
                out,
                Out {
                    rbx: want_ebx,
                    r12: obj,
                    r13: 0x3333_3333_3333_3333,
                    r14: 0x4444_4444_4444_4444,
                    r15: 0x5555_5555_5555_5555,
                }
            );
        }

        // 2. AShooterCharacter::Tick stub: reads `rdi`, writes `r12d`, preserves `rbx, r13..r15`.
        for (bit_on, obj, want_r12d) in [
            (true, 0xdead_beefu64, 3u64),
            (true, 0x1234_5678u64, 0xffff_ffffu64),
            (false, 0xdead_beefu64, 300u64),
            (false, 0x1234_5678u64, (-2i32 as u32) as u64),
        ] {
            GT_FRAME_MASK.store(if bit_on { BIT_BUFF_NAME_FAST } else { 0 }, Ordering::Relaxed);
            let input = In {
                stub: fn_addr(arkfix_char_tick_name_check as Stub),
                rdi: obj,
                rbx: 0x2222_2222_2222_2222,
                r12: 0x9999_9999_9999_9999,
                r13: 0x3333_3333_3333_3333,
                r14: 0x4444_4444_4444_4444,
                r15: 0x5555_5555_5555_5555,
            };
            let mut out = Out::default();
            unsafe { bn_test_enter(&input, &mut out) };
            assert_eq!(
                out,
                Out {
                    rbx: 0x2222_2222_2222_2222,
                    r12: want_r12d,
                    r13: 0x3333_3333_3333_3333,
                    r14: 0x4444_4444_4444_4444,
                    r15: 0x5555_5555_5555_5555,
                }
            );
        }

        GT_FRAME_MASK.store(prev_mask, Ordering::Relaxed);
    }
}

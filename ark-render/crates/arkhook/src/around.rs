//! Running our code around a server function without knowing its signature: an around stub
//! saves every argument register into a [`Frame`] and hands it to a Rust function, which can call
//! the original (or any function with the same arguments) through [`call_with`] as often as it
//! likes, then decides what the caller gets back. The differential harness (`arkfix` difftest)
//! uses it to run the stock function and a Rust port on the same inputs.
//!
//! Only the System V registers a C function returns in come back (`rax`, `rdx`, `xmm0`, `xmm1`);
//! a function with more than 8 stack-passed words is not supported.

use game_toolkit::call::fn_addr;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The registers an around stub saved, and the caller's stack arguments right after them.
/// Field offsets are fixed: the stub and [`call_with`] address them directly.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Frame {
    /// xmm0..xmm7 (low 16 bytes each): float and vector arguments; xmm0/xmm1 also the result.
    pub xmm: [[u64; 2]; 8],
    /// The result in rax / rdx after [`call_with`] (or what the caller gets from the stub).
    pub ret_rax: u64,
    pub ret_rdx: u64,
    _pad: u64,
    pub r9: u64,
    pub r8: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    /// The caller's return address.
    pub ret: u64,
    /// The first stack-passed arguments (the 7th integer argument onwards, etc.).
    pub stack: [u64; STACK_WORDS],
}

/// Stack-passed words [`call_with`] copies.
pub const STACK_WORDS: usize = 8;

const XMM: usize = 0x00;
const RET_RAX: usize = 0x80;
const RET_RDX: usize = 0x88;
const R9: usize = 0x98;
const R8: usize = 0xa0;
const RCX: usize = 0xa8;
const RDX: usize = 0xb0;
const RSI: usize = 0xb8;
const RDI: usize = 0xc0;
const STACK: usize = 0xd0;
/// What the stub reserves below the six pushed registers (keeps the call 16-byte aligned).
const RESERVE: u8 = 0x98;

const _: () = {
    assert!(std::mem::offset_of!(Frame, xmm) == XMM);
    assert!(std::mem::offset_of!(Frame, ret_rax) == RET_RAX);
    assert!(std::mem::offset_of!(Frame, ret_rdx) == RET_RDX);
    assert!(std::mem::offset_of!(Frame, r9) == R9);
    assert!(std::mem::offset_of!(Frame, r8) == R8);
    assert!(std::mem::offset_of!(Frame, rcx) == RCX);
    assert!(std::mem::offset_of!(Frame, rdx) == RDX);
    assert!(std::mem::offset_of!(Frame, rsi) == RSI);
    assert!(std::mem::offset_of!(Frame, rdi) == RDI);
    assert!(std::mem::offset_of!(Frame, stack) == STACK);
    // Six pushed registers + the reserve end right below the return address.
    assert!(RESERVE as usize + 6 * 8 == STACK - 8);
};

impl Frame {
    /// xmm0's low 4 bytes as a float (a `float` result or first float argument).
    pub fn f32_ret(&self) -> f32 {
        f32::from_bits(self.xmm[0][0] as u32)
    }
}

/// Machine code for an around stub that calls `around(frame)` and returns `frame.ret_rax`,
/// `ret_rdx`, `xmm0` and `xmm1` to the caller. `around` is read from the returned slot on
/// every call, so storing a new function there (Release) swaps it.
pub fn around_code(around: usize) -> (Vec<u8>, usize) {
    let mut code: Vec<u8> = vec![0x57, 0x56, 0x52, 0x51, 0x41, 0x50, 0x41, 0x51]; // push rdi rsi rdx rcx r8 r9
    code.extend([0x48, 0x81, 0xec, RESERVE, 0, 0, 0]); // sub rsp, RESERVE
    for n in 0..8u8 {
        code.extend([0xf3, 0x0f, 0x7f, 0x44 | (n << 3), 0x24, n * 16]); // movdqu [rsp+16n], xmmN
    }
    code.extend([0x48, 0x89, 0xe7]); // mov rdi, rsp
    let call_at = code.len();
    code.extend([0xff, 0x15, 0, 0, 0, 0]); // call [rip+around]
    code.extend([0xf3, 0x0f, 0x6f, 0x44, 0x24, 0x00]); // movdqu xmm0, [rsp]
    code.extend([0xf3, 0x0f, 0x6f, 0x4c, 0x24, 0x10]); // movdqu xmm1, [rsp+16]
    code.extend([0x48, 0x8b, 0x84, 0x24]); // mov rax, [rsp+RET_RAX]
    code.extend((RET_RAX as u32).to_le_bytes());
    code.extend([0x48, 0x8b, 0x94, 0x24]); // mov rdx, [rsp+RET_RDX]
    code.extend((RET_RDX as u32).to_le_bytes());
    code.extend([0x48, 0x81, 0xc4, RESERVE + 6 * 8, 0, 0, 0]); // add rsp, RESERVE + the six pushes
    code.push(0xc3); // ret
    while code.len() % 8 != 0 {
        code.push(0xcc);
    }
    let slot = code.len();
    code.extend(around.to_le_bytes());
    code[call_at + 2..call_at + 6].copy_from_slice(&((slot - (call_at + 6)) as i32).to_le_bytes());
    (code, slot)
}

/// The Rust side of an around stub. Hook a function to the stub's entry (e.g. `hook_bytes_into`,
/// which also hands back the original to call).
pub type AroundFn = extern "C" fn(*mut Frame);

/// An around stub for `around` in executable memory; returns `(entry, around slot)`.
pub fn around_stub(around: AroundFn) -> Result<(usize, &'static AtomicUsize), String> {
    let (code, slot) = around_code(fn_addr(around));
    let raw = crate::near_alloc(code.len() + 8)?;
    let stub = (raw + 7) & !7;
    // SAFETY: freshly allocated executable memory, not yet reachable from any code; the slot
    // is 8-byte aligned inside it and lives as long as the process.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), std::ptr::with_exposed_provenance_mut::<u8>(stub), code.len());
        let slot = &*std::ptr::with_exposed_provenance::<AtomicUsize>(stub + slot);
        slot.store(fn_addr(around), Ordering::Release);
        Ok((stub, slot))
    }
}

/// Calls `f` with every argument register and the first [`STACK_WORDS`] stack words from
/// `frame`, and stores what it returned in `frame.ret_rax`, `ret_rdx`, `xmm[0]` and `xmm[1]`.
///
/// # Safety
/// `f` must take arguments that fit `frame` (as captured by an around stub for a function with
/// the same signature) and must not unwind.
#[unsafe(naked)]
pub unsafe extern "C" fn call_with(frame: *mut Frame, f: usize) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push r12",
        "mov rbx, rdi",
        "mov r12, rsi",
        "sub rsp, 0x40",
        "mov rax, [rbx + 0xd0]",
        "mov [rsp], rax",
        "mov rax, [rbx + 0xd8]",
        "mov [rsp + 0x08], rax",
        "mov rax, [rbx + 0xe0]",
        "mov [rsp + 0x10], rax",
        "mov rax, [rbx + 0xe8]",
        "mov [rsp + 0x18], rax",
        "mov rax, [rbx + 0xf0]",
        "mov [rsp + 0x20], rax",
        "mov rax, [rbx + 0xf8]",
        "mov [rsp + 0x28], rax",
        "mov rax, [rbx + 0x100]",
        "mov [rsp + 0x30], rax",
        "mov rax, [rbx + 0x108]",
        "mov [rsp + 0x38], rax",
        "movdqu xmm0, [rbx]",
        "movdqu xmm1, [rbx + 0x10]",
        "movdqu xmm2, [rbx + 0x20]",
        "movdqu xmm3, [rbx + 0x30]",
        "movdqu xmm4, [rbx + 0x40]",
        "movdqu xmm5, [rbx + 0x50]",
        "movdqu xmm6, [rbx + 0x60]",
        "movdqu xmm7, [rbx + 0x70]",
        "mov rdi, [rbx + 0xc0]",
        "mov rsi, [rbx + 0xb8]",
        "mov rdx, [rbx + 0xb0]",
        "mov rcx, [rbx + 0xa8]",
        "mov r8, [rbx + 0xa0]",
        "mov r9, [rbx + 0x98]",
        "mov eax, 8",
        "call r12",
        "mov [rbx + 0x80], rax",
        "mov [rbx + 0x88], rdx",
        "movdqu [rbx], xmm0",
        "movdqu [rbx + 0x10], xmm1",
        "lea rsp, [rbp - 0x10]",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_toolkit::call::transmute_addr;

    type Many = extern "C" fn(i64, i64, i64, i64, i64, i64, f64, f64, f64, f64, f64, f64, f64, f64, i64, i64) -> f64;
    type Pair = extern "C" fn(u64, u64) -> u128;

    #[allow(clippy::too_many_arguments)]
    extern "C" fn many(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, x0: f64, x1: f64, x2: f64, x3: f64, x4: f64, x5: f64, x6: f64, x7: f64, s0: i64, s1: i64) -> f64 {
        (a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * s0 + 8 * s1) as f64 + x0 + 10.0 * x1 + 100.0 * x2 + 1e3 * x3 + 1e4 * x4 + 1e5 * x5 + 1e6 * x6 + 1e7 * x7
    }

    extern "C" fn pair(a: u64, b: u64) -> u128 {
        (u128::from(a) << 64) | u128::from(b)
    }

    #[test]
    fn call_with_passes_every_argument_and_returns_rax_rdx_xmm0() {
        let mut f = Frame::default();
        (f.rdi, f.rsi, f.rdx, f.rcx, f.r8, f.r9) = (1, 2, 3, 4, 5, 6);
        for n in 0..8 {
            f.xmm[n][0] = (n as f64 + 1.0).to_bits();
        }
        f.stack[0] = 7;
        f.stack[1] = 8;
        unsafe { call_with(&mut f, fn_addr(many as Many)) };
        let want = many(1, 2, 3, 4, 5, 6, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 7, 8);
        assert_eq!(f64::from_bits(f.xmm[0][0]), want);

        let mut g = Frame { rdi: 0x1111, rsi: 0x2222, ..Frame::default() };
        unsafe { call_with(&mut g, fn_addr(pair as Pair)) };
        assert_eq!((g.ret_rdx, g.ret_rax), (0x1111, 0x2222), "u128: low half in rax, high in rdx");
    }

    static ORIG: AtomicUsize = AtomicUsize::new(0);
    static SEEN_RDI: AtomicUsize = AtomicUsize::new(0);

    /// Runs the original twice on the same frame, keeps the first result and adds 100.
    extern "C" fn twice_plus_100(frame: *mut Frame) {
        let f = unsafe { &mut *frame };
        SEEN_RDI.store(f.rdi as usize, Ordering::Relaxed);
        let mut again = *f;
        unsafe { call_with(f, ORIG.load(Ordering::Acquire)) };
        unsafe { call_with(&mut again, ORIG.load(Ordering::Acquire)) };
        assert_eq!(again.ret_rax as u32, f.ret_rax as u32);
        f.ret_rax = u64::from((f.ret_rax as u32).wrapping_add(100));
    }

    /// Returns the original's float result doubled.
    extern "C" fn doubled(frame: *mut Frame) {
        let f = unsafe { &mut *frame };
        unsafe { call_with(f, ORIG.load(Ordering::Acquire)) };
        f.xmm[0][0] = u64::from((f.f32_ret() * 2.0).to_bits());
    }

    #[test]
    fn around_stub_sees_the_arguments_and_returns_what_around_decides() {
        let _g = crate::tests::TEST_LOCK.lock().unwrap();
        // push rbp; mov rbp, rsp; nop | lea eax, [rdi+1] | pop rbp | ret
        const INC: [u8; 10] = [0x55, 0x48, 0x89, 0xe5, 0x90, 0x8d, 0x47, 0x01, 0x5d, 0xc3];
        let inc = crate::tests::make_near_fn(&INC);
        let call: extern "C" fn(i32) -> i32 = unsafe { transmute_addr(inc) };
        let (stub, _) = around_stub(twice_plus_100).unwrap();
        unsafe { crate::hook_bytes_into(inc, &INC[..5], stub, &ORIG) }.unwrap();
        assert_eq!(call(5), 106);
        assert_eq!(SEEN_RDI.load(Ordering::Relaxed), 5);

        // push rbp; mov rbp, rsp | addss xmm0, xmm1 | pop rbp | ret
        const ADD: [u8; 10] = [0x55, 0x48, 0x89, 0xe5, 0xf3, 0x0f, 0x58, 0xc1, 0x5d, 0xc3];
        let add = crate::tests::make_near_fn(&ADD);
        let addf: extern "C" fn(f32, f32) -> f32 = unsafe { transmute_addr(add) };
        assert_eq!(addf(1.5, 2.0), 3.5);
        let (stub, _) = around_stub(doubled).unwrap();
        unsafe { crate::hook_bytes_into(add, &ADD[..8], stub, &ORIG) }.unwrap();
        assert_eq!(addf(1.5, 2.0), 7.0);
        crate::detach_all();
        assert_eq!(call(5), 6);
        assert_eq!(addf(1.5, 2.0), 3.5);
    }
}

// code_patch.rs — single typed home for Win32 code/memory patching in asa-client-prof.
//
// Replaces the per-file VirtualProtect/VirtualAlloc extern blocks, trampoline/thunk
// byte builders, alloc_exec_near copies, and vtable/IAT slot patchers that previously
// lived in hooks.rs, gpu_prof.rs, gpu_opts.rs, mem_audit.rs, mem_fixes.rs, and cutover.rs.
// Thunk builders are pure byte functions; their output is pinned byte-identical to the
// pre-dedupe implementations by the golden-vector tests at the bottom of this file
// (vectors captured from the original builders before they were deleted).

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_RELEASE: u32 = 0x8000;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(lp_address: *const c_void, dw_size: usize, fl_allocation_type: u32, fl_protect: u32)
    -> *mut c_void;
    fn VirtualFree(lp_address: *mut c_void, dw_size: usize, dw_free_type: u32) -> i32;
    fn VirtualProtect(
        lp_address: *const c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
    fn FlushInstructionCache(h_process: *mut c_void, lp_base_address: *const c_void, dw_size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
}

/// Typed `VirtualAlloc` wrapper (null on failure / non-Windows).
pub unsafe fn virtual_alloc(addr: *const c_void, size: usize, ty: u32, prot: u32) -> *mut c_void {
    #[cfg(windows)]
    {
        unsafe { VirtualAlloc(addr, size, ty, prot) }
    }
    #[cfg(not(windows))]
    {
        let _ = (addr, size, ty, prot);
        std::ptr::null_mut()
    }
}

/// Typed `VirtualFree` wrapper (true on success, false on failure / non-Windows).
pub unsafe fn virtual_free(addr: *mut c_void, size: usize, ty: u32) -> bool {
    #[cfg(windows)]
    {
        unsafe { VirtualFree(addr, size, ty) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = (addr, size, ty);
        false
    }
}

/// Flush the CPU instruction cache for `[addr, addr + size)` after writing code bytes.
pub unsafe fn flush_instruction_cache(addr: *const c_void, size: usize) {
    #[cfg(windows)]
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), addr, size);
    }
    #[cfg(not(windows))]
    {
        let _ = (addr, size);
    }
}

/// RAII page-protection guard: restores the original protection on drop.
pub struct ProtectionGuard {
    addr: *const c_void,
    size: usize,
    old_protect: u32,
}

impl ProtectionGuard {
    /// Change protection of `[addr, addr + size)` to `new_protect`; `None` if `VirtualProtect` fails.
    pub unsafe fn apply(addr: *const c_void, size: usize, new_protect: u32) -> Option<Self> {
        #[cfg(windows)]
        {
            let mut old_protect = 0u32;
            if unsafe { VirtualProtect(addr, size, new_protect, &mut old_protect) } == 0 {
                return None;
            }
            Some(Self {
                addr,
                size,
                old_protect,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (addr, size, new_protect);
            None
        }
    }

    #[inline]
    pub fn old_protect(&self) -> u32 {
        self.old_protect
    }

    /// Restore the original protection now (drop would do the same).
    pub fn restore(self) {
        drop(self);
    }
}

impl Drop for ProtectionGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let mut ignored = 0u32;
            unsafe {
                VirtualProtect(self.addr, self.size, self.old_protect, &mut ignored);
            }
        }
    }
}

/// Change page protection to `new_protect`; the returned guard restores it on drop.
pub unsafe fn protect_range(addr: *const c_void, size: usize, new_protect: u32) -> Option<ProtectionGuard> {
    unsafe { ProtectionGuard::apply(addr, size, new_protect) }
}

/// Copy `src` to `dst` (same non-overlapping copy every patch site used).
pub unsafe fn write_bytes(dst: *mut u8, src: &[u8]) {
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len());
    }
}

/// Borrow `len` bytes at `addr` (same raw-slice read every patch site used).
pub unsafe fn read_bytes<'a>(addr: usize, len: usize) -> &'a [u8] {
    unsafe { std::slice::from_raw_parts(addr as *const u8, len) }
}

/// Write `bytes` to `target` under `new_protect`, invoking `on_success` after the
/// protection change succeeds and before the copy (preserves the record-after-VirtualProtect
/// ordering of the original patch sites). Restores protection and flushes the instruction
/// cache. Returns false without touching memory if the protection change fails.
pub unsafe fn patch_protected_bytes<F: FnOnce()>(
    target: *mut u8,
    bytes: &[u8],
    new_protect: u32,
    on_success: F,
) -> bool {
    let Some(guard) = (unsafe { protect_range(target.cast(), bytes.len(), new_protect) }) else {
        return false;
    };
    on_success();
    unsafe {
        write_bytes(target, bytes);
    }
    drop(guard);
    unsafe {
        flush_instruction_cache(target.cast(), bytes.len());
    }
    true
}

/// Write `bytes` to `target` as executable code: `PAGE_EXECUTE_READWRITE` + copy + restore + flush.
pub unsafe fn patch_code_bytes(target: *mut u8, bytes: &[u8]) -> bool {
    unsafe { patch_protected_bytes(target, bytes, PAGE_EXECUTE_READWRITE, || {}) }
}

/// Allocate executable memory anywhere (`size` rounded up to one 4 KiB page minimum).
/// Safe fn (like the original per-file copies): allocation has no caller-provided preconditions.
pub fn alloc_exec_any(size: usize) -> Option<*mut u8> {
    let p = unsafe {
        virtual_alloc(
            std::ptr::null(),
            size.max(4096),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    };
    if p.is_null() { None } else { Some(p.cast()) }
}

/// Allocate executable memory within +/-~1.25 GB of `anchor` (for RIP-relative reach),
/// probing 1 MiB steps outward in both directions exactly like the original copies.
pub fn alloc_exec_near(anchor: usize, size: usize) -> Option<*mut u8> {
    let in_range = |p: usize| (p as isize).wrapping_sub(anchor as isize).unsigned_abs() < 0x5000_0000;
    let base_aligned = anchor & !0xFFFFusize;
    for step in 1usize..1280 {
        let delta = step * 0x0010_0000;
        for cand in [base_aligned.wrapping_add(delta), base_aligned.wrapping_sub(delta)] {
            if cand < 0x1000_0000 || !in_range(cand) {
                continue;
            }
            let p = unsafe {
                virtual_alloc(
                    cand as *const c_void,
                    size.max(4096),
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            };
            if !p.is_null() && in_range(p as usize) {
                return Some(p.cast());
            }
        }
    }
    None
}

/// Patch one pointer-sized slot under `PAGE_READWRITE`, returning the previous value.
/// Used for IAT slots (mem_audit) and COM vtable slots (cutover, via `patch_vtable_slot`).
pub unsafe fn patch_ptr_slot(slot_addr: *mut usize, new_value: usize) -> Option<usize> {
    let Some(guard) = (unsafe { protect_range(slot_addr.cast(), std::mem::size_of::<usize>(), PAGE_READWRITE) }) else {
        return None;
    };
    let prev = unsafe { &*slot_addr.cast::<AtomicUsize>() }.swap(new_value, Ordering::AcqRel);
    drop(guard);
    Some(prev)
}

/// Patch `vtable[slot] = new_fn` under `PAGE_READWRITE`, returning the previous fn ptr.
pub unsafe fn patch_vtable_slot(vtable: *mut usize, slot: usize, new_fn: usize) -> Option<usize> {
    if vtable.is_null() || new_fn == 0 {
        return None;
    }
    let entry = unsafe { vtable.add(slot) };
    unsafe { patch_ptr_slot(entry, new_fn) }
}

/// Write the 14-byte absolute jump `FF 25 00 00 00 00 <target:u64>` into `buf[..14]`.
pub fn write_abs_jump14(buf: &mut [u8], target: usize) {
    debug_assert!(buf.len() >= 14);
    buf[0] = 0xFF;
    buf[1] = 0x25;
    buf[2..6].copy_from_slice(&0u32.to_le_bytes());
    buf[6..14].copy_from_slice(&(target as u64).to_le_bytes());
}

/// Pure 14-byte absolute jump patch (`FF 25 00 00 00 00 <target>` padded with `0x90` to `patch_len`).
pub fn build_abs_jmp14_patch(target: usize, patch_len: usize) -> Result<Vec<u8>, &'static str> {
    if patch_len < 14 {
        return Err("patch_len shorter than 14 bytes");
    }
    let mut buf = vec![0x90u8; patch_len];
    write_abs_jump14(&mut buf, target);
    Ok(buf)
}

/// Pure x64 trampoline byte builder (zero Win32 dependency).
/// Produces `prologue_bytes` (with optional single RIP-rel disp32 relocated) + 14-byte `FF 25 00 00 00 00 <resume_addr>`.
pub fn build_trampoline_bytes(
    orig_addr: usize,
    tramp_addr: usize,
    prologue: &[u8],
    rip_rel: Option<(usize, usize)>,
) -> Result<Vec<u8>, &'static str> {
    if prologue.len() < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    let mut out = Vec::with_capacity(prologue.len() + 14);
    out.extend_from_slice(prologue);
    if let Some((disp_off, insn_end)) = rip_rel {
        if disp_off + 4 > insn_end || insn_end > prologue.len() {
            return Err("invalid RIP-relative bounds");
        }
        let old_disp = i32::from_le_bytes(prologue[disp_off..disp_off + 4].try_into().unwrap());
        let abs_target = (orig_addr + insn_end).wrapping_add_signed(old_disp as isize);
        let new_rip = tramp_addr + insn_end;
        let delta = (abs_target as isize).wrapping_sub(new_rip as isize);
        let new_disp = i32::try_from(delta).map_err(|_| "RIP-relative target out of +/-2GB range")?;
        out[disp_off..disp_off + 4].copy_from_slice(&new_disp.to_le_bytes());
    }
    let resume_addr = (orig_addr + prologue.len()) as u64;
    out.extend_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]);
    out.extend_from_slice(&resume_addr.to_le_bytes());
    Ok(out)
}

/// Build an ABI-transparent x64 atomic counter trampoline (zero register/XMM/stack/EFLAGS clobber):
/// `pushfq; lock inc qword ptr [rip + disp32]; popfq; <prologue>; jmp resume_addr`.
/// The `u64` counter lives at `tramp_addr + counter_off` inside the same executable page.
pub fn build_counter_trampoline_bytes(
    orig_addr: usize,
    tramp_addr: usize,
    counter_off: usize,
    prologue: &[u8],
    rip_rel: Option<(usize, usize)>,
) -> Result<Vec<u8>, &'static str> {
    if prologue.len() < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    const PREFIX_LEN: usize = 10; // 1 (pushfq) + 8 (lock inc [rip+disp32]) + 1 (popfq)
    if counter_off < PREFIX_LEN + prologue.len() + 14 || (counter_off & 7) != 0 {
        return Err("counter_off must be 8-byte aligned and past stub end");
    }
    let disp = i32::try_from((counter_off as isize) - 9).map_err(|_| "disp overflow")?;
    let mut out = Vec::with_capacity(PREFIX_LEN + prologue.len() + 14);
    out.push(0x9C); // pushfq
    out.extend_from_slice(&[0xF0, 0x48, 0xFF, 0x05]); // lock inc qword ptr [rip + disp32]
    out.extend_from_slice(&disp.to_le_bytes());
    out.push(0x9D); // popfq
    let inner = build_trampoline_bytes(orig_addr, tramp_addr + PREFIX_LEN, prologue, rip_rel)?;
    out.extend_from_slice(&inner);
    Ok(out)
}

/// Pure x64 builder for the shared ABI-transparent stage exit thunk (moved verbatim from
/// gpu_prof.rs; takes the stage-tracker state address + passes-num offset as plain values).
/// Touches ONLY `r8, r9, r10, r11` — preserves `rax, rdx, xmm0..xmm15, rsp` and all callee-saved registers!
pub fn build_stage_exit_thunk(state_addr: usize, passes_num_off: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(128);
    // mov r11, imm64(state_addr)
    b.extend_from_slice(&[0x49, 0xBB]);
    b.extend_from_slice(&(state_addr as u64).to_le_bytes());
    // mov r8d, [r11 + 0x10] (stack_depth)
    b.extend_from_slice(&[0x45, 0x8B, 0x43, 0x10]);
    // dec r8d
    b.extend_from_slice(&[0x41, 0xFF, 0xC8]);
    // mov [r11 + 0x10], r8d
    b.extend_from_slice(&[0x45, 0x89, 0x43, 0x10]);
    // mov r9, [r11 + r8*8 + 0x20] (orig_ret)
    b.extend_from_slice(&[0x4F, 0x8B, 0x4C, 0xC3, 0x20]);
    // mov r10d, [r11 + r8*4 + 0xA0] (prev_stage)
    b.extend_from_slice(&[0x47, 0x8B, 0x94, 0x83, 0xA0, 0x00, 0x00, 0x00]);
    // mov [r11 + 0x0C], r10d (cur_stage = prev_stage)
    b.extend_from_slice(&[0x45, 0x89, 0x53, 0x0C]);
    // mov r8, [r11 + 0x00] (active_builder)
    b.extend_from_slice(&[0x4D, 0x8B, 0x03]);
    // test r8, r8
    b.extend_from_slice(&[0x4D, 0x85, 0xC0]);
    // jz .ret_now
    b.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    let jz1_patch = b.len() - 4;
    // mov r8d, [r8 + passes_num_off]
    b.extend_from_slice(&[0x45, 0x8B, 0x80]);
    b.extend_from_slice(&passes_num_off.to_le_bytes());
    // and r8d, 0x00FFFFFF
    b.extend_from_slice(&[0x41, 0x81, 0xE0, 0xFF, 0xFF, 0xFF, 0x00]);
    // shl r10d, 24
    b.extend_from_slice(&[0x41, 0xC1, 0xE2, 0x18]);
    // or r8d, r10d
    b.extend_from_slice(&[0x45, 0x09, 0xD0]);
    // mov r10d, [r11 + 0x08] (event_count)
    b.extend_from_slice(&[0x45, 0x8B, 0x53, 0x08]);
    // cmp r10d, 1024
    b.extend_from_slice(&[0x41, 0x81, 0xFA, 0x00, 0x04, 0x00, 0x00]);
    // jae .ret_now
    b.extend_from_slice(&[0x0F, 0x83, 0, 0, 0, 0]);
    let jae_patch = b.len() - 4;
    // mov [r11 + r10*4 + 0xE0], r8d
    b.extend_from_slice(&[0x47, 0x89, 0x84, 0x93, 0xE0, 0x00, 0x00, 0x00]);
    // inc r10d
    b.extend_from_slice(&[0x41, 0xFF, 0xC2]);
    // mov [r11 + 0x08], r10d
    b.extend_from_slice(&[0x45, 0x89, 0x53, 0x08]);
    // .ret_now:
    let ret_now = b.len();
    let d1 = (ret_now as isize - (jz1_patch + 4) as isize) as i32;
    b[jz1_patch..jz1_patch + 4].copy_from_slice(&d1.to_le_bytes());
    let d2 = (ret_now as isize - (jae_patch + 4) as isize) as i32;
    b[jae_patch..jae_patch + 4].copy_from_slice(&d2.to_le_bytes());
    // jmp r9
    b.extend_from_slice(&[0x41, 0xFF, 0xE1]);
    b
}

/// Pure x64 builder for an ABI-transparent stage entry thunk (moved verbatim from gpu_prof.rs;
/// `stage_u32` is the `GpuStage` discriminant as a plain value).
/// Touches ONLY `rax, r10, r11` — leaves `rcx, rdx, r8, r9, xmm0..xmm3, rsp` and ALL stack arguments untouched!
pub fn build_stage_entry_thunk(
    state_addr: usize,
    orig_slot_addr: usize,
    stage_u32: u32,
    passes_num_off: u32,
) -> Vec<u8> {
    let stage_hi = stage_u32 << 24;
    let mut b = Vec::with_capacity(192);
    let mut skip_patches = Vec::with_capacity(4);

    // mov r11, imm64(state_addr)
    b.extend_from_slice(&[0x49, 0xBB]);
    b.extend_from_slice(&(state_addr as u64).to_le_bytes());
    // mov r10, [r11 + 0x00] (active_builder)
    b.extend_from_slice(&[0x4D, 0x8B, 0x13]);
    // test r10, r10; jz .skip
    b.extend_from_slice(&[0x4D, 0x85, 0xD2, 0x0F, 0x84, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov eax, gs:[0x48] (current Win32 TID)
    b.extend_from_slice(&[0x65, 0x8B, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]);
    // cmp eax, [r11 + 0x14] (active_tid); jne .skip
    b.extend_from_slice(&[0x41, 0x3B, 0x43, 0x14, 0x0F, 0x85, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov eax, [r11 + 0x10] (stack_depth); cmp eax, 16; jae .skip
    b.extend_from_slice(&[0x41, 0x8B, 0x43, 0x10, 0x83, 0xF8, 0x10, 0x0F, 0x83, 0, 0, 0, 0]);
    skip_patches.push(b.len() - 4);
    // mov r10, [rsp]; mov [r11 + rax*8 + 0x20], r10
    b.extend_from_slice(&[0x4C, 0x8B, 0x14, 0x24, 0x4D, 0x89, 0x54, 0xC3, 0x20]);
    // mov r10d, [r11 + 0x0C]; mov [r11 + rax*4 + 0xA0], r10d
    b.extend_from_slice(&[0x45, 0x8B, 0x53, 0x0C, 0x45, 0x89, 0x94, 0x83, 0xA0, 0x00, 0x00, 0x00]);
    // inc eax; mov [r11 + 0x10], eax
    b.extend_from_slice(&[0xFF, 0xC0, 0x41, 0x89, 0x43, 0x10]);
    // mov r10, [r11 + 0x18] (exit_thunk_addr); mov [rsp], r10
    b.extend_from_slice(&[0x4D, 0x8B, 0x53, 0x18, 0x4C, 0x89, 0x14, 0x24]);
    // mov dword ptr [r11 + 0x0C], stage_u32
    b.extend_from_slice(&[0x41, 0xC7, 0x43, 0x0C]);
    b.extend_from_slice(&stage_u32.to_le_bytes());
    // mov eax, [r11 + 0x08] (event_count); cmp eax, 1024; jae .skip
    b.extend_from_slice(&[
        0x41, 0x8B, 0x43, 0x08, 0x3D, 0x00, 0x04, 0x00, 0x00, 0x0F, 0x83, 0, 0, 0, 0,
    ]);
    skip_patches.push(b.len() - 4);
    // mov r10, [r11 + 0x00] (active_builder)
    b.extend_from_slice(&[0x4D, 0x8B, 0x13]);
    // mov r10d, [r10 + passes_num_off]
    b.extend_from_slice(&[0x45, 0x8B, 0x92]);
    b.extend_from_slice(&passes_num_off.to_le_bytes());
    // and r10d, 0x00FFFFFF
    b.extend_from_slice(&[0x41, 0x81, 0xE2, 0xFF, 0xFF, 0xFF, 0x00]);
    // or r10d, stage_hi
    b.extend_from_slice(&[0x41, 0x81, 0xCA]);
    b.extend_from_slice(&stage_hi.to_le_bytes());
    // mov [r11 + rax*4 + 0xE0], r10d
    b.extend_from_slice(&[0x45, 0x89, 0x94, 0x83, 0xE0, 0x00, 0x00, 0x00]);
    // inc eax; mov [r11 + 0x08], eax
    b.extend_from_slice(&[0xFF, 0xC0, 0x41, 0x89, 0x43, 0x08]);

    // .skip:
    let skip_off = b.len();
    for p in skip_patches {
        let d = (skip_off as isize - (p + 4) as isize) as i32;
        b[p..p + 4].copy_from_slice(&d.to_le_bytes());
    }
    // mov r11, imm64(orig_slot_addr)
    b.extend_from_slice(&[0x49, 0xBB]);
    b.extend_from_slice(&(orig_slot_addr as u64).to_le_bytes());
    // jmp qword ptr [r11]
    b.extend_from_slice(&[0x41, 0xFF, 0x23]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    // Golden vectors captured from the ORIGINAL hooks.rs / gpu_prof.rs builders
    // (2026-12-11, before dedupe) for the exact inputs asserted below. Any drift
    // in emitted machine code fails these tests.
    const PROLOGUE_SET_RES_SCALE: &[u8] = &[
        0x40, 0x53, 0x48, 0x83, 0xEC, 0x40, 0xF3, 0x0F, 0x5D, 0x0D, 0x26, 0x3D, 0xBB, 0x06,
    ];
    const PROLOGUE_DLSS_ADD_PASSES: &[u8] = &[
        0x48, 0x8B, 0xC4, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
    ];

    #[test]
    fn thunk_builders_byte_identical_to_pre_dedupe_golden() {
        assert_eq!(
            build_trampoline_bytes(0x1_4649_4E80, 0x1_3F00_0000, PROLOGUE_SET_RES_SCALE, None).unwrap(),
            unhex("40534883ec40f30f5d0d263dbb06ff25000000008e4e494601000000")
        );
        assert_eq!(
            build_trampoline_bytes(0x1_4649_4E80, 0x1_3F00_0000, PROLOGUE_SET_RES_SCALE, Some((10, 14))).unwrap(),
            unhex("40534883ec40f30f5d0da68b040eff25000000008e4e494601000000")
        );
        assert_eq!(
            build_counter_trampoline_bytes(0x1_44C0_CE90, 0x1_3F00_0000, 128, PROLOGUE_DLSS_ADD_PASSES, None).unwrap(),
            unhex("9cf048ff05770000009d488bc4555356574154415541564157ff25000000009fcec04401000000")
        );
        assert_eq!(
            build_abs_jmp14_patch(0x7FFE_1234_5678, 16).unwrap(),
            unhex("ff250000000078563412fe7f00009090")
        );
        assert_eq!(
            build_stage_exit_thunk(0x0000_7FF7_1234_5678, 0x2A0),
            unhex(
                "49bb78563412f77f0000458b431041ffc8458943104f8b4cc320478b9483a00000004589530c4d8b034d85c00f8435000000458b80a00200004181e0ffffff0041c1e2184509d0458b53084181fa000400000f830f00000047898493e000000041ffc24589530841ffe1"
            )
        );
        assert_eq!(
            build_stage_entry_thunk(0x0000_7FF7_1234_5678, 0x0000_7FF7_1234_56A0, 3, 0x2A0),
            unhex(
                "49bb78563412f77f00004d8b134d85d20f847f000000658b042548000000413b43140f856d000000418b431083f8100f83600000004c8b14244d8954c320458b530c45899483a0000000ffc0418943104d8b53184c89142441c7430c03000000418b43083d000400000f83260000004d8b13458b92a00200004181e2ffffff004181ca0000000345899483e0000000ffc04189430849bba0563412f77f000041ff23"
            )
        );
    }

    #[test]
    fn thunk_builder_error_cases_unchanged() {
        assert!(build_trampoline_bytes(0x1000, 0x2000, &[0x90; 13], None).is_err());
        assert!(
            build_trampoline_bytes(0x1_4649_4E80, 0x7FFF_0000_0000, PROLOGUE_SET_RES_SCALE, Some((10, 14))).is_err()
        );
        assert!(build_abs_jmp14_patch(0x1000, 13).is_err());
        assert!(build_counter_trampoline_bytes(0x1000, 0x2000, 32, PROLOGUE_DLSS_ADD_PASSES, None).is_err());
        assert!(build_counter_trampoline_bytes(0x1000, 0x2000, 131, PROLOGUE_DLSS_ADD_PASSES, None).is_err());
        let mut buf = [0u8; 16];
        write_abs_jump14(&mut buf, 0x7FFE_1234_5678);
        assert_eq!(&buf[..14], &build_abs_jmp14_patch(0x7FFE_1234_5678, 14).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn patch_helpers_roundtrip_on_exec_page() {
        let page = alloc_exec_any(4096).expect("exec page");
        unsafe {
            assert!(patch_code_bytes(page, &[0xC3]));
            assert_eq!(read_bytes(page as usize, 1), &[0xC3]);
            assert!(patch_code_bytes(page, &[0x90, 0xC3]));
            assert_eq!(read_bytes(page as usize, 2), &[0x90, 0xC3]);
            let called = std::sync::atomic::AtomicBool::new(false);
            assert!(patch_protected_bytes(page, &[0xCC], PAGE_EXECUTE_READWRITE, || {
                called.store(true, Ordering::Relaxed);
            }));
            assert!(called.load(Ordering::Relaxed));
        }
        let mut slot = 0xDEADusize;
        let prev = unsafe { patch_ptr_slot(&mut slot, 0xBEEF) };
        assert_eq!(prev, Some(0xDEAD));
        assert_eq!(slot, 0xBEEF);
        let mut vtable = [0x1111usize, 0x2222];
        let prev = unsafe { patch_vtable_slot(vtable.as_mut_ptr(), 1, 0x3333) };
        assert_eq!(prev, Some(0x2222));
        assert_eq!(vtable, [0x1111, 0x3333]);
        assert!(unsafe { virtual_free(page.cast(), 0, MEM_RELEASE) });
    }
}

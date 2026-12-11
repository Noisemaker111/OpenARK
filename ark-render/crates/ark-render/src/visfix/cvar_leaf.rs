//! Engine-wide TEB gs:[0x48] IsInGameThread and CVar shadow-index leaf codegen stubs.

pub(super) fn build_is_in_game_thread_stub(
    fn_addr: usize,
    init_addr: usize,
    gt_id_addr: usize,
    slate_id_addr: usize,
) -> Option<[u8; 38]> {
    let d1 = i32::try_from(init_addr as isize - (fn_addr + 7) as isize).ok()?;
    let d2 = i32::try_from(gt_id_addr as isize - (fn_addr + 23) as isize).ok()?;
    let d3 = i32::try_from(slate_id_addr as isize - (fn_addr + 31) as isize).ok()?;
    let mut b = [0u8; 38];
    b[0..2].copy_from_slice(&[0x80, 0x3d]);
    b[2..6].copy_from_slice(&d1.to_le_bytes());
    b[6] = 0x00;
    b[7..9].copy_from_slice(&[0x74, 26]); // je +26 -> 35
    b[9..17].copy_from_slice(&[0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    b[17..19].copy_from_slice(&[0x3b, 0x05]);
    b[19..23].copy_from_slice(&d2.to_le_bytes());
    b[23..25].copy_from_slice(&[0x74, 10]); // je +10 -> 35
    b[25..27].copy_from_slice(&[0x3b, 0x05]);
    b[27..31].copy_from_slice(&d3.to_le_bytes());
    b[31..35].copy_from_slice(&[0x0f, 0x94, 0xc0, 0xc3]); // sete al; ret
    b[35..38].copy_from_slice(&[0xb0, 0x01, 0xc3]); // mov al, 1; ret
    Some(b)
}

/// Builds a leaf Win64 x86-64 `TConsoleVariableData<float>::GetShadowIndex` stub (41 bytes, 0 calls).
pub(super) fn build_get_shadow_index_stub(
    fn_addr: usize,
    init_addr: usize,
    gt_id_addr: usize,
    slate_id_addr: usize,
) -> Option<[u8; 41]> {
    let d1 = i32::try_from(init_addr as isize - (fn_addr + 7) as isize).ok()?;
    let d2 = i32::try_from(gt_id_addr as isize - (fn_addr + 23) as isize).ok()?;
    let d3 = i32::try_from(slate_id_addr as isize - (fn_addr + 31) as isize).ok()?;
    let mut b = [0u8; 41];
    b[0..2].copy_from_slice(&[0x80, 0x3d]);
    b[2..6].copy_from_slice(&d1.to_le_bytes());
    b[6] = 0x00;
    b[7..9].copy_from_slice(&[0x74, 29]); // je +29 -> 38
    b[9..17].copy_from_slice(&[0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    b[17..19].copy_from_slice(&[0x3b, 0x05]);
    b[19..23].copy_from_slice(&d2.to_le_bytes());
    b[23..25].copy_from_slice(&[0x74, 13]); // je +13 -> 38
    b[25..27].copy_from_slice(&[0x3b, 0x05]);
    b[27..31].copy_from_slice(&d3.to_le_bytes());
    b[31..38].copy_from_slice(&[0x0f, 0x95, 0xc0, 0x0f, 0xb6, 0xc0, 0xc3]); // setne al; movzx eax,al; ret
    b[38..41].copy_from_slice(&[0x31, 0xc0, 0xc3]); // xor eax, eax; ret
    Some(b)
}

/// Builds a leaf Win64 x86-64 `TConsoleVariableData<int>::GetValueOnAnyThread` stub (40 bytes, 0 calls).
pub(super) fn build_cvar_int_any_stub(
    fn_addr: usize,
    init_addr: usize,
    gt_id_addr: usize,
    slate_id_addr: usize,
) -> Option<[u8; 40]> {
    let d1 = i32::try_from(init_addr as isize - (fn_addr + 7) as isize).ok()?;
    let d2 = i32::try_from(gt_id_addr as isize - (fn_addr + 23) as isize).ok()?;
    let d3 = i32::try_from(slate_id_addr as isize - (fn_addr + 31) as isize).ok()?;
    let mut b = [0u8; 40];
    b[0..2].copy_from_slice(&[0x80, 0x3d]);
    b[2..6].copy_from_slice(&d1.to_le_bytes());
    b[6] = 0x00;
    b[7..9].copy_from_slice(&[0x74, 28]); // je +28 -> 37 (.gt)
    b[9..17].copy_from_slice(&[0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    b[17..19].copy_from_slice(&[0x3b, 0x05]);
    b[19..23].copy_from_slice(&d2.to_le_bytes());
    b[23..25].copy_from_slice(&[0x74, 12]); // je +12 -> 37 (.gt)
    b[25..27].copy_from_slice(&[0x3b, 0x05]);
    b[27..31].copy_from_slice(&d3.to_le_bytes());
    b[31..33].copy_from_slice(&[0x74, 4]); // je +4 -> 37 (.gt)
    b[33..37].copy_from_slice(&[0x8b, 0x41, 0x04, 0xc3]); // mov eax, [rcx+4]; ret
    b[37..40].copy_from_slice(&[0x8b, 0x01, 0xc3]); // mov eax, [rcx]; ret
    Some(b)
}


#[cfg(test)]
mod tests {
    use super::*;
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[test]
    fn teb_leaf_stubs_execute_and_match_win32_thread_id() {
        let mem = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!mem.is_null());
        let init_ptr = unsafe { mem.add(512) };
        let gt_ptr = unsafe { mem.add(516) as *mut u32 };
        let slate_ptr = unsafe { mem.add(520) as *mut u32 };
        let cvar_ptr = unsafe { mem.add(528) as *mut [i32; 2] };

        let fn_is_gt = mem as usize;
        let fn_shadow = unsafe { mem.add(64) as usize };
        let fn_any = unsafe { mem.add(128) as usize };

        let s1 = build_is_in_game_thread_stub(fn_is_gt, init_ptr as usize, gt_ptr as usize, slate_ptr as usize).unwrap();
        let s2 = build_get_shadow_index_stub(fn_shadow, init_ptr as usize, gt_ptr as usize, slate_ptr as usize).unwrap();
        let s3 = build_cvar_int_any_stub(fn_any, init_ptr as usize, gt_ptr as usize, slate_ptr as usize).unwrap();

        unsafe {
            std::ptr::copy_nonoverlapping(s1.as_ptr(), fn_is_gt as *mut u8, s1.len());
            std::ptr::copy_nonoverlapping(s2.as_ptr(), fn_shadow as *mut u8, s2.len());
            std::ptr::copy_nonoverlapping(s3.as_ptr(), fn_any as *mut u8, s3.len());
            *cvar_ptr = [111, 222];
            FlushInstructionCache(GetCurrentProcess(), mem.cast(), 512);
        }

        let is_gt: unsafe extern "C" fn() -> u8 = unsafe { std::mem::transmute(fn_is_gt) };
        let shadow_idx: unsafe extern "C" fn() -> u32 = unsafe { std::mem::transmute(fn_shadow) };
        let any_val: unsafe extern "C" fn(*const [i32; 2]) -> i32 = unsafe { std::mem::transmute(fn_any) };
        let cur_tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };

        // Case 1: uninitialized (init == 0) -> treated as game thread (true, 0, 111).
        unsafe {
            *init_ptr = 0;
            *gt_ptr = 0xDEAD;
            *slate_ptr = 0xBEEF;
            assert_eq!(is_gt(), 1);
            assert_eq!(shadow_idx(), 0);
            assert_eq!(any_val(cvar_ptr), 111);

            // Case 2: initialized, neither gt nor slate matches -> render/worker thread (false, 1, 222).
            *init_ptr = 1;
            assert_eq!(is_gt(), 0);
            assert_eq!(shadow_idx(), 1);
            assert_eq!(any_val(cvar_ptr), 222);

            // Case 3: matches GGameThreadId -> game thread (true, 0, 111).
            *gt_ptr = cur_tid;
            assert_eq!(is_gt(), 1);
            assert_eq!(shadow_idx(), 0);
            assert_eq!(any_val(cvar_ptr), 111);

            // Case 4: matches GSlateLoadingThreadId -> game thread (true, 0, 111).
            *gt_ptr = 0xDEAD;
            *slate_ptr = cur_tid;
            assert_eq!(is_gt(), 1);
            assert_eq!(shadow_idx(), 0);
            assert_eq!(any_val(cvar_ptr), 111);
        }
    }

}

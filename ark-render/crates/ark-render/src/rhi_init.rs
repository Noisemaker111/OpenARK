//! Where `RHIInit` decides between the null renderer and the real one. Shared by the
//! DLL (`-arkheadless` patches the branch) and `benchcheck` (checks it offline).

/// In `RHIInit`: `cmp byte ptr [GIsConsoleServer],0` / `je +n` / `call InitNullRHI`.
/// Returns the address of the `je` when the code is exactly that.
pub fn find_null_branch(code: &[u8], code_rva: u32, console_server: u32, init_null: u32) -> Option<u32> {
    (0..code.len().saturating_sub(16)).find_map(|i| {
        let w = &code[i..i + 16];
        let rel = |at: usize| i32::from_le_bytes(w[at..at + 4].try_into().unwrap());
        let cmp_next = code_rva + i as u32 + 7;
        let call_next = code_rva + i as u32 + 14;
        (w[0] == 0x80
            && w[1] == 0x3d
            && w[6] == 0
            && w[7] == 0x74
            && w[9] == 0xe8
            && cmp_next.wrapping_add_signed(rel(2)) == console_server
            && call_next.wrapping_add_signed(rel(10)) == init_null)
            .then_some(code_rva + i as u32 + 7)
    })
}

/// In `InitNullRHI`: `mov byte ptr [GUsingNullRHI],1`. Returns the address of the
/// immediate byte. Keeping the flag 0 makes the engine treat the null renderer like a
/// real one: worlds get a real scene (not `FNULLSceneInterface`) and
/// `UGameEngine::GetMaxTickRate` doesn't cap the client at 8 Hz.
pub fn find_null_flag_store(code: &[u8], code_rva: u32, using_null: u32) -> Option<u32> {
    (0..code.len().saturating_sub(7)).find_map(|i| {
        let w = &code[i..i + 7];
        let next = code_rva + i as u32 + 7;
        (w[0] == 0xc6 && w[1] == 0x05 && w[6] == 1 && next.wrapping_add_signed(i32::from_le_bytes(w[2..6].try_into().unwrap())) == using_null)
            .then_some(code_rva + i as u32 + 6)
    })
}

/// The `jne short` that skips a `check()` whose failure call passes `line` (`mov
/// r8d,line` then `call FDebug::AssertFailed`): returns the offset of its opcode byte,
/// so it can become `jmp short` and the check always passes.
pub fn find_check_skip(code: &[u8], line: u32, assert_failed_rva: u32, code_rva: u32) -> Option<usize> {
    let mov = [0x41, 0xb8, line as u8, (line >> 8) as u8, (line >> 16) as u8, (line >> 24) as u8];
    let at = code.windows(6).position(|w| w == mov)?;
    let call = at + 6;
    let rel = i32::from_le_bytes(code.get(call + 1..call + 5)?.try_into().ok()?);
    if code[call] != 0xe8 || (code_rva + call as u32 + 5).wrapping_add_signed(rel) != assert_failed_rva {
        return None;
    }
    (at.saturating_sub(0x20)..at).rev().find(|&j| code[j] == 0x75 && j + 2 + code[j + 1] as usize > call + 4)
}

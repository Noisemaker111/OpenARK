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

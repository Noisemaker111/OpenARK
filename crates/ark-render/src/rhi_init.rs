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

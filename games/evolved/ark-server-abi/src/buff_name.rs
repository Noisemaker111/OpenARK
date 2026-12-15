//! Verified Linux ShooterGameServer (v361.7) `APrimalBuff::Tick` `"Buff_Mission_Modular_FinalBattle"`
//! name-check site and zero-allocation `FNameEntry` substring matcher (Stage 107.1, `BIT_BUFF_NAME_FAST`).
//!
//! On every tick of every `APrimalBuff` alive past 20 s on a server, stock `APrimalBuff::Tick`
//! (`0x9b48e0`) executes `0x9b66e5..0x9b6740`:
//!   `GetName().Find(TEXT("Buff_Mission_Modular_FinalBattle"), ESearchCase::IgnoreCase, ESearchDir::FromStart, -1)`
//! which allocates an `FString` (`FName::ToString`, `0x1c0b900`), uppercases both strings inside
//! `FString::Find` (`0x1afa1e0`), and frees the `FString` (`FMemory::Free`, `0x1af8e30`) on every
//! single buff tick (1.04 s / 88 s = 1.2% of a core on empty Gen2).
//!
//! Because `FName::AppendString` (`0x1c8aff0`) only appends `_{Number - 1}` (digits only) when
//! `Number != 0`, and the needle `"Buff_Mission_Modular_FinalBattle"` is pure ASCII letters + `_`
//! ending in `'e'` with zero digits, `FName::ToString().Find(needle, IgnoreCase) != INDEX_NONE` is
//! mathematically identical to checking whether the immutable `FNameEntry` string at `entry + 0x10`
//! contains `needle` ASCII case-insensitively — with zero allocation.

use crate::offsets::{FMEMORY_FREE, NAMES_PTR, OBJ_NAME};
use crate::ue::is_canonical_ptr;

// ---------------------------------------------------------------------------
// Verified Linux patch site & stock fallback targets (ShooterGameServer v361.7)
// ---------------------------------------------------------------------------

/// Start of the `GetName().Find(L"Buff_Mission_Modular_FinalBattle") != -1` sequence inside
/// `APrimalBuff::Tick` (`0x9b48e0`). Entry: `r12 = APrimalBuff* this`, `rsp % 16 == 0`.
pub const PRIMAL_BUFF_TICK_CHECK_SITE: usize = 0x9b66e5;

/// Exact 91 bytes at `0x9b66e5..0x9b6740` (verified from Linux `ShooterGameServer` ELF; zero
/// external branches jump into `0x9b66e6..0x9b673f`).
pub const PRIMAL_BUFF_TICK_CHECK_BYTES: &[u8] = &[
    0x4c, 0x89, 0xe7, 0xe8, 0x43, 0x18, 0x39, 0x01, 0x48, 0x89, 0x85, 0xc0, 0xc9, 0xff, 0xff, 0x48,
    0x8d, 0x9d, 0x40, 0xc9, 0xff, 0xff, 0x48, 0x8d, 0xb5, 0xc0, 0xc9, 0xff, 0xff, 0x48, 0x89, 0xdf,
    0xe8, 0xf6, 0x51, 0x25, 0x01, 0xbe, 0xb4, 0xb2, 0xfa, 0x03, 0xba, 0x01, 0x00, 0x00, 0x00, 0x31,
    0xc9, 0x41, 0xb8, 0xff, 0xff, 0xff, 0xff, 0x48, 0x89, 0xdf, 0xe8, 0xbc, 0x3a, 0x14, 0x01, 0x89,
    0xc3, 0x48, 0x8b, 0xbd, 0x40, 0xc9, 0xff, 0xff, 0x48, 0x85, 0xff, 0x74, 0x05, 0xe8, 0xf9, 0x26,
    0x14, 0x01, 0x83, 0xfb, 0xff, 0x0f, 0x84, 0xe2, 0x00, 0x00, 0x00,
];

/// Resume target when `"Buff_Mission_Modular_FinalBattle"` is found (fall-through after `0x9b673a`).
pub const PRIMAL_BUFF_TICK_FOUND: usize = 0x9b6740;

/// Resume target when not found (`je 0x9b6822` at `0x9b673a`).
pub const PRIMAL_BUFF_TICK_NOT_FOUND: usize = 0x9b6822;

/// Stock callees used by the runtime bit-off fallback path in the assembly stub.
pub const UOBJECT_GET_FNAME: usize = 0x1d47f30;
pub const FNAME_TO_STRING: usize = 0x1c0b900;
pub const FSTRING_FIND: usize = 0x1afa1e0;
pub const STOCK_FMEMORY_FREE: usize = FMEMORY_FREE;
/// Linux UTF-32LE `L"Buff_Mission_Modular_FinalBattle\0"` string literal in `.rodata`.
pub const FINAL_BATTLE_NEEDLE_UTF32: usize = 0x3fab2b4;

/// Uppercase ASCII needle (`"BUFF_MISSION_MODULAR_FINALBATTLE"`, 32 bytes).
pub const FINAL_BATTLE_NEEDLE_UPPER: &[u8] = b"BUFF_MISSION_MODULAR_FINALBATTLE";

/// UE4 `NAME_SIZE`: hard upper bound on `FNameEntry` character count.
const NAME_SIZE_MAX: usize = 1024;
/// `TNameEntryArray` layout: 256 chunks of 16,384 `FNameEntry*` pointers; string payload at `+0x10`.
const NAME_CHUNKS_MAX: usize = 256;
const NAME_CHUNK_SHIFT: usize = 14;
const NAME_CHUNK_MASK: usize = 0x3fff;
pub const NAME_ENTRY_TEXT_OFF: usize = 0x10;

/// Reads `this->Name.ComparisonIndex` from a `UObject*` (returns `-1` for invalid pointers).
///
/// # Safety
/// `obj` must be 0 or point to a readable `UObject`.
#[inline(always)]
pub unsafe fn uobj_name_index(obj: usize) -> i32 {
    if !is_canonical_ptr(obj) {
        return -1;
    }
    unsafe { *((obj + OBJ_NAME) as *const i32) }
}

/// Reads the live Linux `GNames` `TNameEntryArray*` pointer (`0` if uninitialized).
#[cfg(target_os = "linux")]
#[inline(always)]
pub fn gnames_table() -> usize {
    unsafe { *(NAMES_PTR as *const usize) }
}

#[cfg(not(target_os = "linux"))]
#[inline(always)]
pub fn gnames_table() -> usize {
    let _ = NAMES_PTR;
    0
}

#[inline(always)]
fn ascii_upper_u8(b: u8) -> u8 {
    if b.is_ascii_lowercase() { b - 32 } else { b }
}

#[inline(always)]
fn ascii_upper_u32(c: u32) -> u32 {
    if (b'a' as u32..=b'z' as u32).contains(&c) { c - 32 } else { c }
}

/// Zero-allocation case-insensitive ASCII substring search on an ANSI byte slice against an
/// already-uppercased ASCII `needle_upper`.
#[inline]
pub fn contains_ascii_ci_u8(haystack: &[u8], needle_upper: &[u8]) -> bool {
    let nlen = needle_upper.len();
    if nlen == 0 {
        return true;
    }
    if haystack.len() < nlen {
        return false;
    }
    let first_u = needle_upper[0];
    let first_l = first_u.to_ascii_lowercase();
    let limit = haystack.len() - nlen;
    let mut i = 0;
    while i <= limit {
        let b = haystack[i];
        if b == first_u || b == first_l {
            let mut j = 1;
            while j < nlen && ascii_upper_u8(haystack[i + j]) == needle_upper[j] {
                j += 1;
            }
            if j == nlen {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Zero-allocation case-insensitive ASCII substring search on a UTF-32LE `FNameEntry` wide slice
/// against an already-uppercased ASCII `needle_upper`.
#[inline]
pub fn contains_ascii_ci_u32(haystack: &[u32], needle_upper: &[u8]) -> bool {
    let nlen = needle_upper.len();
    if nlen == 0 {
        return true;
    }
    if haystack.len() < nlen {
        return false;
    }
    let first_u = u32::from(needle_upper[0]);
    let first_l = u32::from(needle_upper[0].to_ascii_lowercase());
    let limit = haystack.len() - nlen;
    let mut i = 0;
    while i <= limit {
        let c = haystack[i];
        if c == first_u || c == first_l {
            let mut j = 1;
            while j < nlen && ascii_upper_u32(haystack[i + j]) == u32::from(needle_upper[j]) {
                j += 1;
            }
            if j == nlen {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Zero-allocation check whether the `FNameEntry` at `name_index` in `names_table` (`TNameEntryArray*`)
/// contains `needle_upper` (already uppercase ASCII) case-insensitively.
///
/// # Safety
/// `names_table` must be 0 or point to a valid UE4 `TNameEntryArray` (256 chunk pointers of 16,384
/// `FNameEntry*` slots).
#[inline]
pub unsafe fn fname_entry_contains_ascii_ci(names_table: usize, name_index: i32, needle_upper: &[u8]) -> bool {
    if name_index < 0 || !is_canonical_ptr(names_table) {
        return false;
    }
    let idx = name_index as usize;
    let ci = idx >> NAME_CHUNK_SHIFT;
    if ci >= NAME_CHUNKS_MAX {
        return false;
    }
    let chunk = unsafe { *((names_table + ci * 8) as *const usize) };
    if !is_canonical_ptr(chunk) {
        return false;
    }
    let entry = unsafe { *((chunk + (idx & NAME_CHUNK_MASK) * 8) as *const usize) };
    if !is_canonical_ptr(entry) {
        return false;
    }
    let is_wide = (unsafe { *(entry as *const i32) } & 1) != 0;
    let text_addr = entry + NAME_ENTRY_TEXT_OFF;
    if is_wide {
        let ptr = text_addr as *const u32;
        let mut len = 0usize;
        while len < NAME_SIZE_MAX && unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        contains_ascii_ci_u32(slice, needle_upper)
    } else {
        let ptr = text_addr as *const u8;
        let mut len = 0usize;
        while len < NAME_SIZE_MAX && unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        contains_ascii_ci_u8(slice, needle_upper)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stock_reference(base_name: &str, number: i32) -> bool {
        let full = if number > 0 { format!("{base_name}_{}", number - 1) } else { base_name.to_string() };
        full.to_ascii_uppercase().contains("BUFF_MISSION_MODULAR_FINALBATTLE")
    }

    /// Builds a mock `FNameEntry` (`Index` at +0, NUL-terminated ANSI or UTF-32 text at +0x10).
    fn make_entry(index: i32, text: &str, wide: bool) -> Vec<u64> {
        let payload_bytes = if wide { (text.chars().count() + 1) * 4 } else { text.len() + 1 };
        let mut buf = vec![0u64; (NAME_ENTRY_TEXT_OFF + payload_bytes).div_ceil(8)];
        let base = buf.as_mut_ptr() as *mut u8;
        unsafe {
            *(base as *mut i32) = (index << 1) | i32::from(wide);
            if wide {
                let p = base.add(NAME_ENTRY_TEXT_OFF) as *mut u32;
                for (i, c) in text.chars().enumerate() {
                    *p.add(i) = c as u32;
                }
                *p.add(text.chars().count()) = 0;
            } else {
                let p = base.add(NAME_ENTRY_TEXT_OFF);
                std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
                *p.add(text.len()) = 0;
            }
        }
        buf
    }

    #[test]
    fn buff_tick_site_bytes_and_targets_match_linux_disassembly() {
        assert_eq!(PRIMAL_BUFF_TICK_CHECK_SITE + PRIMAL_BUFF_TICK_CHECK_BYTES.len(), PRIMAL_BUFF_TICK_FOUND);
        // `mov rdi, r12; call 0x1d47f30`
        assert_eq!(&PRIMAL_BUFF_TICK_CHECK_BYTES[..8], &[0x4c, 0x89, 0xe7, 0xe8, 0x43, 0x18, 0x39, 0x01]);
        // `mov esi, 0x3fab2b4` at +0x25
        assert_eq!(&PRIMAL_BUFF_TICK_CHECK_BYTES[0x25..0x2a], &[0xbe, 0xb4, 0xb2, 0xfa, 0x03]);
        // `cmp ebx, -1; je +0xe2` (0x9b6740 + 0xe2 = 0x9b6822)
        assert_eq!(&PRIMAL_BUFF_TICK_CHECK_BYTES[PRIMAL_BUFF_TICK_CHECK_BYTES.len() - 9..], &[0x83, 0xfb, 0xff, 0x0f, 0x84, 0xe2, 0x00, 0x00, 0x00]);
        assert_eq!(PRIMAL_BUFF_TICK_FOUND + 0xe2, PRIMAL_BUFF_TICK_NOT_FOUND);
    }

    #[test]
    fn fname_entry_matches_stock_tostring_find_for_ansi_and_wide() {
        let cases = [
            "",
            "None",
            "Buff_Base_C",
            "Buff_Mission_Modular_FinalBattle",
            "buff_mission_modular_finalbattle",
            "BUFF_MISSION_MODULAR_FINALBATTLE",
            "Buff_Mission_Modular_FinalBattle_C",
            "Gen2_Buff_Mission_Modular_FinalBattle_Boss_C",
            "Buff_Mission_Buff_Mission_Modular_FinalBattle",
            "BBB_bUfF_mIsSiOn_mOdUlAr_fInAlBaTtLe_xyz",
            "Buff_Mission_Modular_FinalBattl",
            "uff_Mission_Modular_FinalBattle",
            "Buff_Mission_Modular_FinalBattleX",
            "Buff_Mission_Modular_Final_Battle",
            "Buff_Mission_Modular_FinalBattl_0",
            "Buff_SwampFever_C",
        ];

        let mut chunk = vec![0usize; 1 << NAME_CHUNK_SHIFT];
        let mut backing: Vec<Vec<u64>> = Vec::new();
        for (i, &s) in cases.iter().enumerate() {
            let ansi = make_entry((i * 2) as i32, s, false);
            let wide = make_entry((i * 2 + 1) as i32, s, true);
            chunk[i * 2] = ansi.as_ptr() as usize;
            chunk[i * 2 + 1] = wide.as_ptr() as usize;
            backing.push(ansi);
            backing.push(wide);
        }
        // Also test a wide entry containing non-ASCII characters around the match.
        let non_ascii_hit = make_entry(100, "é€_Buff_Mission_Modular_FinalBattle_Ω", true);
        let non_ascii_miss = make_entry(101, "é€_Buff_Mission_Modular_FinalBattl_Ω", true);
        chunk[100] = non_ascii_hit.as_ptr() as usize;
        chunk[101] = non_ascii_miss.as_ptr() as usize;

        let mut table = vec![0usize; NAME_CHUNKS_MAX];
        table[0] = chunk.as_ptr() as usize;
        let table_addr = table.as_ptr() as usize;

        for (i, &s) in cases.iter().enumerate() {
            for num in [0i32, 1, 2, 42, 9999] {
                let want = stock_reference(s, num);
                assert_eq!(
                    unsafe { fname_entry_contains_ascii_ci(table_addr, (i * 2) as i32, FINAL_BATTLE_NEEDLE_UPPER) },
                    want,
                    "ANSI mismatch for {s:?} num={num}"
                );
                assert_eq!(
                    unsafe { fname_entry_contains_ascii_ci(table_addr, (i * 2 + 1) as i32, FINAL_BATTLE_NEEDLE_UPPER) },
                    want,
                    "Wide mismatch for {s:?} num={num}"
                );
            }
        }
        assert!(unsafe { fname_entry_contains_ascii_ci(table_addr, 100, FINAL_BATTLE_NEEDLE_UPPER) });
        assert!(!unsafe { fname_entry_contains_ascii_ci(table_addr, 101, FINAL_BATTLE_NEEDLE_UPPER) });
        assert!(!unsafe { fname_entry_contains_ascii_ci(table_addr, -1, FINAL_BATTLE_NEEDLE_UPPER) });
        assert!(!unsafe { fname_entry_contains_ascii_ci(table_addr, 200, FINAL_BATTLE_NEEDLE_UPPER) });
        assert!(!unsafe { fname_entry_contains_ascii_ci(0, 0, FINAL_BATTLE_NEEDLE_UPPER) });
        drop(backing);
    }
}

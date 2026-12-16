//! Zero-allocation `FNameEntry` substring checks for `APrimalBuff::Tick` and
//! `AShooterCharacter::Tick` (`BIT_BUFF_NAME_FAST`, Stage 107.1).
//!
//! On Gen2 (`openark vps profile`, 88 s empty window), `APrimalBuff::Tick` (0x9b48e0) spends
//! 1.04 s = 1.2% of a core inside `GetName().Find(L"Buff_Mission_Modular_FinalBattle")`
//! (`0x9b66e5..0x9b6737`): `FName::ToString` (0x1c0b900, 0.53 s) allocates an `FString` every
//! tick, then `FString::Find` (0x1afa1e0, 0.51 s, mislabeled `IsShortPackageName` in the stripped
//! Linux map) searches it case-insensitively (`ESearchCase::IgnoreCase`), then `FMemory::Free`
//! frees it. `AShooterCharacter::Tick` (`0xd5ab00..0xd5ab45`) runs the exact same sequence in a
//! loop over each character's buffs.
//!
//! Because `"Buff_Mission_Modular_FinalBattle"` is pure ASCII and ends with `'e'` (never a digit
//! or `'_'`), it can never span into an `FName`'s `_<Number - 1>` suffix. Checking `this->Name`'s
//! `FNameEntry` directly (ANSI `u8` or Wide UTF-32 `u32`) is zero-allocation and returns the exact
//! same character index (or `-1`) as `GetName().Find(..., ESearchCase::IgnoreCase, FromStart, -1)`.

#[cfg(target_os = "linux")]
use crate::offsets::{FMEMORY_FREE, NAMES_PTR, OBJ_NAME};
use crate::ue::is_canonical_ptr;

/// Needle checked at both buff sites (`0x3fab2b4` in Linux `.rodata`, UTF-32LE).
pub const MISSION_FINAL_BATTLE_ASCII: &[u8] = b"Buff_Mission_Modular_FinalBattle";

/// Stock Linux server addresses used only for the runtime bit-off fallback.
pub const GET_FNAME_ADDR: usize = 0x1d47f30;
pub const FNAME_TO_STRING_ADDR: usize = 0x1c0b900;
pub const FSTRING_FIND_ADDR: usize = 0x1afa1e0;
pub const MISSION_FINAL_BATTLE_WIDE_ADDR: usize = 0x3fab2b4;

/// One inline `GetName().Find(L"Buff_Mission_Modular_FinalBattle")` site replaced by a stub.
#[derive(Clone, Copy, Debug)]
pub struct BuffNameSite {
    pub name: &'static str,
    pub site: usize,
    pub bytes: &'static [u8],
    pub resume: usize,
}

/// `APrimalBuff::Tick` (`0x9b66e5..0x9b6737`, 82 bytes).
/// Entry: `r12` = `APrimalBuff*`, `rsp` 16-byte aligned.
/// Exit at `resume` (`0x9b6737: cmp ebx, 0xffffffff; je 0x9b6822`): `ebx` = find index (`-1` if absent).
pub const BUFF_TICK_FIND: BuffNameSite = BuffNameSite {
    name: "APrimalBuff::Tick Buff_Mission_Modular_FinalBattle",
    site: 0x9b66e5,
    bytes: &[
        0x4c, 0x89, 0xe7, 0xe8, 0x43, 0x18, 0x39, 0x01, 0x48, 0x89, 0x85, 0xc0, 0xc9, 0xff, 0xff, 0x48, 0x8d, 0x9d,
        0x40, 0xc9, 0xff, 0xff, 0x48, 0x8d, 0xb5, 0xc0, 0xc9, 0xff, 0xff, 0x48, 0x89, 0xdf, 0xe8, 0xf6, 0x51, 0x25,
        0x01, 0xbe, 0xb4, 0xb2, 0xfa, 0x03, 0xba, 0x01, 0x00, 0x00, 0x00, 0x31, 0xc9, 0x41, 0xb8, 0xff, 0xff, 0xff,
        0xff, 0x48, 0x89, 0xdf, 0xe8, 0xbc, 0x3a, 0x14, 0x01, 0x89, 0xc3, 0x48, 0x8b, 0xbd, 0x40, 0xc9, 0xff, 0xff,
        0x48, 0x85, 0xff, 0x74, 0x05, 0xe8, 0xf9, 0x26, 0x14, 0x01,
    ],
    resume: 0x9b6737,
};

/// `AShooterCharacter::Tick` (`0xd5ab00..0xd5ab45`, 69 bytes).
/// Entry: `rdi` = `APrimalBuff*` (already non-null), `rsp` 16-byte aligned.
/// Exit at `resume` (`0xd5ab45: cmp r12d, 0xffffffff; jne 0xd5ab61`): `r12d` = find index (`-1` if absent).
pub const CHAR_TICK_FIND: BuffNameSite = BuffNameSite {
    name: "AShooterCharacter::Tick Buff_Mission_Modular_FinalBattle",
    site: 0xd5ab00,
    bytes: &[
        0xe8, 0x2b, 0xd4, 0xfe, 0x00, 0x48, 0x89, 0x85, 0xd0, 0xfd, 0xff, 0xff, 0x4c, 0x89, 0xff, 0x4c, 0x89, 0xf6,
        0xe8, 0xe9, 0x0d, 0xeb, 0x00, 0xbe, 0xb4, 0xb2, 0xfa, 0x03, 0xba, 0x01, 0x00, 0x00, 0x00, 0x31, 0xc9, 0x41,
        0xb8, 0xff, 0xff, 0xff, 0xff, 0x4c, 0x89, 0xff, 0xe8, 0xaf, 0xf6, 0xd9, 0x00, 0x41, 0x89, 0xc4, 0x48, 0x8b,
        0xbd, 0x30, 0xf6, 0xff, 0xff, 0x48, 0x85, 0xff, 0x74, 0x05, 0xe8, 0xeb, 0xe2, 0xd9, 0x00,
    ],
    resume: 0xd5ab45,
};

#[inline(always)]
fn ascii_lower(b: u8) -> u8 {
    b | 0x20
}

#[inline(always)]
fn ascii_ci_eq_u8(a: u8, b: u8) -> bool {
    a == b || (a.is_ascii_alphabetic() && ascii_lower(a) == ascii_lower(b))
}

#[inline(always)]
fn ascii_ci_eq_u32(a: u32, b: u8) -> bool {
    a < 128 && ascii_ci_eq_u8(a as u8, b)
}

/// Case-insensitive substring search for an ASCII `needle` in a NUL-terminated ANSI (`u8`) C
/// string, matching `FString::Find(..., ESearchCase::IgnoreCase, ESearchDir::FromStart, -1)`.
///
/// # Safety
/// `haystack` must point to a NUL-terminated byte string.
#[inline]
pub unsafe fn find_ascii_ci_u8(haystack: *const u8, needle: &[u8]) -> i32 {
    if needle.is_empty() {
        return 0;
    }
    let first = needle[0];
    let nlen = needle.len();
    let mut i = 0usize;
    loop {
        let c = unsafe { *haystack.add(i) };
        if c == 0 {
            return -1;
        }
        if ascii_ci_eq_u8(c, first) {
            let mut j = 1usize;
            while j < nlen {
                let hc = unsafe { *haystack.add(i + j) };
                if hc == 0 {
                    return -1;
                }
                if !ascii_ci_eq_u8(hc, needle[j]) {
                    break;
                }
                j += 1;
            }
            if j == nlen {
                return i as i32;
            }
        }
        i += 1;
    }
}

/// Case-insensitive substring search for an ASCII `needle` in a NUL-terminated UTF-32 (`u32`) wide
/// string, matching `FString::Find(..., ESearchCase::IgnoreCase, ESearchDir::FromStart, -1)`.
///
/// # Safety
/// `haystack` must point to a NUL-terminated `u32` string.
#[inline]
pub unsafe fn find_ascii_ci_u32(haystack: *const u32, needle: &[u8]) -> i32 {
    if needle.is_empty() {
        return 0;
    }
    let first = needle[0];
    let nlen = needle.len();
    let mut i = 0usize;
    loop {
        let c = unsafe { *haystack.add(i) };
        if c == 0 {
            return -1;
        }
        if ascii_ci_eq_u32(c, first) {
            let mut j = 1usize;
            while j < nlen {
                let hc = unsafe { *haystack.add(i + j) };
                if hc == 0 {
                    return -1;
                }
                if !ascii_ci_eq_u32(hc, needle[j]) {
                    break;
                }
                j += 1;
            }
            if j == nlen {
                return i as i32;
            }
        }
        i += 1;
    }
}

/// Resolves an `FName` comparison index against an arbitrary `TNameEntryArray` chunk table and
/// searches its `FNameEntry` text for `needle` (case-insensitive ASCII).
///
/// # Safety
/// `table` must be null or point to a `TNameEntryArray` chunk pointer array (256 chunks of 16,384
/// `FNameEntry*` each, text at `+0x10`, wide flag at bit 0 of `+0x00`).
#[inline]
pub unsafe fn find_in_name_table(table: *const *const usize, index: i32, needle: &[u8]) -> i32 {
    if index < 0 || table.is_null() {
        return -1;
    }
    let ci = (index as usize) >> 14;
    if ci >= 256 {
        return -1;
    }
    let chunk = unsafe { *table.add(ci) };
    if chunk.is_null() {
        return -1;
    }
    let entry = unsafe { *chunk.add((index as usize) & 0x3fff) };
    if !is_canonical_ptr(entry) {
        return -1;
    }
    let wide = (unsafe { *(entry as *const i32) } & 1) != 0;
    if wide {
        unsafe { find_ascii_ci_u32((entry + 0x10) as *const u32, needle) }
    } else {
        unsafe { find_ascii_ci_u8((entry + 0x10) as *const u8, needle) }
    }
}

/// Zero-allocation replacement for `obj->GetName().Find(L"Buff_Mission_Modular_FinalBattle", IgnoreCase)`.
///
/// # Safety
/// `obj` must point to a live `UObject` in the Linux `ShooterGameServer` process.
#[cfg(target_os = "linux")]
#[inline]
pub unsafe fn find_mission_final_battle_fast(obj: usize) -> i32 {
    if !is_canonical_ptr(obj) {
        return -1;
    }
    let index = unsafe { *((obj + OBJ_NAME) as *const i32) };
    let table = unsafe { *(NAMES_PTR as *const *const *const usize) };
    unsafe { find_in_name_table(table, index, MISSION_FINAL_BATTLE_ASCII) }
}

/// Exact stock path (`GetFName` -> `FName::ToString` -> `FString::Find` -> `FMemory::Free`), used
/// only when `BIT_BUFF_NAME_FAST` is toggled off at runtime after the hook is attached.
///
/// # Safety
/// `obj` must point to a live `UObject` in the Linux `ShooterGameServer` process.
#[cfg(target_os = "linux")]
pub unsafe fn find_mission_final_battle_stock(obj: usize) -> i32 {
    #[repr(C)]
    struct RawFString {
        data: usize,
        num: i32,
        max: i32,
    }
    let get_fname: extern "C" fn(usize) -> u64 = unsafe { std::mem::transmute(GET_FNAME_ADDR) };
    let to_string: extern "C" fn(*mut RawFString, *const u64) = unsafe { std::mem::transmute(FNAME_TO_STRING_ADDR) };
    let find: extern "C" fn(*const RawFString, usize, i32, i32, i32) -> i32 = unsafe { std::mem::transmute(FSTRING_FIND_ADDR) };
    let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
    let fname = get_fname(obj);
    let mut fs = RawFString { data: 0, num: 0, max: 0 };
    to_string(&mut fs, &fname);
    let pos = find(&fs, MISSION_FINAL_BATTLE_WIDE_ADDR, 1, 0, -1);
    if fs.data != 0 {
        free(fs.data);
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_find(base: &str, fname_number: i32) -> i32 {
        let full = if fname_number > 0 {
            format!("{base}_{}", fname_number - 1)
        } else {
            base.to_string()
        };
        let lower_full: Vec<char> = full.chars().map(|c| if c.is_ascii() { c.to_ascii_lowercase() } else { c }).collect();
        let lower_needle: Vec<char> = std::str::from_utf8(MISSION_FINAL_BATTLE_ASCII)
            .unwrap()
            .to_ascii_lowercase()
            .chars()
            .collect();
        if lower_needle.len() > lower_full.len() {
            return -1;
        }
        for i in 0..=lower_full.len() - lower_needle.len() {
            if lower_full[i..i + lower_needle.len()] == lower_needle[..] {
                return i as i32;
            }
        }
        -1
    }

    #[test]
    fn sites_end_at_resume_and_match_expected_opcodes() {
        assert_eq!(BUFF_TICK_FIND.site + BUFF_TICK_FIND.bytes.len(), BUFF_TICK_FIND.resume);
        assert_eq!(CHAR_TICK_FIND.site + CHAR_TICK_FIND.bytes.len(), CHAR_TICK_FIND.resume);
        // `mov rdi, r12; call 0x1d47f30`
        assert_eq!(&BUFF_TICK_FIND.bytes[..4], &[0x4c, 0x89, 0xe7, 0xe8]);
        // `call 0x1d47f30`
        assert_eq!(CHAR_TICK_FIND.bytes[0], 0xe8);
        // Both load `0x3fab2b4` into `esi` (`be b4 b2 fa 03`).
        let lit = [0xbe, 0xb4, 0xb2, 0xfa, 0x03];
        assert!(BUFF_TICK_FIND.bytes.windows(5).any(|w| w == lit));
        assert!(CHAR_TICK_FIND.bytes.windows(5).any(|w| w == lit));
    }

    #[test]
    fn ansi_and_wide_find_match_stock_across_all_shapes_and_fname_numbers() {
        let cases = [
            "",
            "None",
            "Buff_TekSuit_Gen2_C",
            "Buff_SwampFever_C",
            "Buff_Mission_Modular_FinalBattl",
            "Buff_Mission_Modular_FinalBattle",
            "BUFF_MISSION_MODULAR_FINALBATTLE",
            "buff_mission_modular_finalbattle_C",
            "BP_Buff_Mission_Modular_FinalBattle_C",
            "BBBuff_Mission_Modular_FinalBattle_Extra",
            "Buff_Mission_Modular_FinalBattxBuff_Mission_Modular_FinalBattle",
            "Buff_Mission_Modular_FinalBattle_0_Buff_Mission_Modular_FinalBattle",
            "B_Buff_Mission_Modular_FinalBatt_Buff_Mission_Modular_FinalBattle",
            "PrimalBuff_Mission_Modular_FinalBattle",
            "Buff_Mission_Modular_FinalBattl_",
            "Buff_Mission_Modular_FinalBattl_0",
            "VeryLongUnrelatedBuffNameWithLotsOfBCharactersBBBBBBBBBBBBBBBBBBB",
        ];
        for s in cases {
            let mut ansi: Vec<u8> = s.as_bytes().to_vec();
            ansi.push(0);
            let mut wide: Vec<u32> = s.chars().map(|c| c as u32).chain([0]).collect();
            let got_ansi = unsafe { find_ascii_ci_u8(ansi.as_ptr(), MISSION_FINAL_BATTLE_ASCII) };
            let got_wide = unsafe { find_ascii_ci_u32(wide.as_ptr(), MISSION_FINAL_BATTLE_ASCII) };
            for num in [0, 1, 2, 42, 999_999] {
                let want = reference_find(s, num);
                assert_eq!(got_ansi, want, "ansi mismatch for {s:?} num={num}");
                assert_eq!(got_wide, want, "wide mismatch for {s:?} num={num}");
            }
            // Non-ASCII prefix in wide string shifts char index identically to UTF-32 FString.
            let mut wide_unicode: Vec<u32> = vec![0x00e9, 0x2603];
            wide_unicode.append(&mut wide);
            let got_u = unsafe { find_ascii_ci_u32(wide_unicode.as_ptr(), MISSION_FINAL_BATTLE_ASCII) };
            let want_u = reference_find(&format!("\u{00e9}\u{2603}{s}"), 0);
            assert_eq!(got_u, want_u, "unicode wide mismatch for {s:?}");
        }
    }

    #[test]
    fn name_table_lookup_decodes_ansi_and_wide_entries() {
        // Synthetic FNameEntry (ANSI at index 5, Wide at index 6).
        let mut entry_ansi = vec![0u64; 16];
        let p_ansi = entry_ansi.as_mut_ptr() as *mut u8;
        unsafe {
            *(p_ansi as *mut i32) = 5 << 1; // wide bit 0 = 0
            let s = b"BP_Buff_Mission_Modular_FinalBattle_C\0";
            std::ptr::copy_nonoverlapping(s.as_ptr(), p_ansi.add(0x10), s.len());
        }

        let mut entry_wide = vec![0u64; 32];
        let p_wide = entry_wide.as_mut_ptr() as *mut u8;
        unsafe {
            *(p_wide as *mut i32) = (6 << 1) | 1; // wide bit 0 = 1
            let w: Vec<u32> = "xx_buff_mission_modular_finalbattle_c\0".chars().map(|c| c as u32).collect();
            std::ptr::copy_nonoverlapping(w.as_ptr(), p_wide.add(0x10) as *mut u32, w.len());
        }

        let mut chunk0 = vec![0usize; 16_384];
        chunk0[5] = entry_ansi.as_ptr() as usize;
        chunk0[6] = entry_wide.as_ptr() as usize;
        let mut table = vec![std::ptr::null::<usize>(); 256];
        table[0] = chunk0.as_ptr();

        unsafe {
            assert_eq!(find_in_name_table(table.as_ptr(), 5, MISSION_FINAL_BATTLE_ASCII), 3);
            assert_eq!(find_in_name_table(table.as_ptr(), 6, MISSION_FINAL_BATTLE_ASCII), 3);
            assert_eq!(find_in_name_table(table.as_ptr(), 7, MISSION_FINAL_BATTLE_ASCII), -1);
            assert_eq!(find_in_name_table(table.as_ptr(), -1, MISSION_FINAL_BATTLE_ASCII), -1);
            assert_eq!(find_in_name_table(table.as_ptr(), 256 * 16_384, MISSION_FINAL_BATTLE_ASCII), -1);
        }
    }
}

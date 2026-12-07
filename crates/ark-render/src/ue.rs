//! Shared UE4 FFI types, vtable/code patching primitives, and secret redaction.

use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Demangled public symbol name for an RVA in the current exe's PDB.
pub fn function_name(rva: u32) -> String {
    static BY_RVA: OnceLock<Vec<(u32, &'static str)>> = OnceLock::new();
    let table = BY_RVA.get_or_init(|| {
        let mut v: Vec<(u32, &'static str)> = crate::symbols()
            .map(|s| s.iter().map(|(n, r)| (r, n)).collect())
            .unwrap_or_default();
        v.sort_unstable();
        v
    });
    let i = table.partition_point(|(r, _)| *r <= rva);
    let Some((start, name)) = i.checked_sub(1).map(|i| table[i]) else {
        return format!("{rva:#x}");
    };
    let pretty = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::NAME_ONLY)
        .unwrap_or_else(|_| name.to_string());
    if start == rva {
        pretty
    } else {
        format!("{pretty}+{:#x}", rva - start)
    }
}

#[repr(C)]
pub struct FString {
    pub data: *mut u16,
    pub num: i32,
    pub max: i32,
}

pub fn read_fstring(s: *const FString) -> String {
    if s.is_null() {
        return String::new();
    }
    let (data, num) = unsafe { ((*s).data, (*s).num) };
    if data.is_null() || num <= 1 {
        return String::new();
    }
    let n = (num - 1).min(1024) as usize;
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(data, n) })
}

pub unsafe fn patch_bytes(dst: *mut u8, bytes: &[u8]) -> bool {
    let mut old = 0u32;
    if unsafe { VirtualProtect(dst.cast(), bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let mut _ign = 0u32;
        VirtualProtect(dst.cast(), bytes.len(), old, &mut _ign);
        FlushInstructionCache(GetCurrentProcess(), dst.cast(), bytes.len());
    }
    true
}

/// Replaces every vtable entry equal to `original` in `UShooterEngine` / `UGameEngine`
/// with `replacement`, finding slots by address so client and server builds both work.
pub fn patch_engine_vtables(at: &dyn Fn(&str) -> Option<usize>, original: usize, replacement: usize) -> usize {
    let mut patched = 0;
    for vt in ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"]
        .into_iter()
        .filter_map(at)
    {
        let Some(i) = (0..512).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == original) else {
            continue;
        };
        let entry = (vt + i * 8) as *mut usize;
        let mut old = 0u32;
        if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
            unsafe { *entry = replacement };
            patched += 1;
        }
    }
    patched
}

/// Masks passwords in command lines, ARK URLs, and admin commands before logging
/// (ASCII case-insensitive so mixed-case switches like `-ArkPw=` or `?password=` cannot leak).
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for marker in [
        "-arkpw=",
        "serveradminpassword=",
        "serverpassword=",
        "password=",
        "enablecheats ",
    ] {
        let mut start = 0;
        while start < out.len() {
            let hay_lower = out[start..].to_ascii_lowercase();
            let Some(i) = hay_lower.find(marker) else {
                break;
            };
            let at = start + i + marker.len();
            let end = out[at..]
                .find(|c: char| matches!(c, '?' | '"' | ' ' | ')' | '\'' | '\r' | '\n'))
                .map_or(out.len(), |j| at + j);
            out.replace_range(at..end, "***");
            start = at + 3;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secrets_hides_cli_url_and_cheat_passwords() {
        assert_eq!(
            redact_secrets(r#"Join("127.0.0.1:7777?Password=abc1")"#),
            r#"Join("127.0.0.1:7777?Password=***")"#
        );
        assert_eq!(redact_secrets("EnableCheats xyz"), "EnableCheats ***");
        assert_eq!(
            redact_secrets("a?ServerPassword=p?ServerAdminPassword=q?RCON=1"),
            "a?ServerPassword=***?ServerAdminPassword=***?RCON=1"
        );
        assert_eq!(
            redact_secrets("ShooterGame.exe -NoBattlEye -arkpw=2y8sarc9 -nosplash"),
            "ShooterGame.exe -NoBattlEye -arkpw=*** -nosplash"
        );
        assert_eq!(
            redact_secrets("-ArkPw=Secret123 ?pAsSwOrD=topsecret enablecheats adminpw"),
            "-ArkPw=*** ?pAsSwOrD=*** enablecheats ***"
        );
        assert_eq!(redact_secrets("cheat God"), "cheat God");
    }
}

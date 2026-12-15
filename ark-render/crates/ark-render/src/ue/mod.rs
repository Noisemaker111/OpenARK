//! Shared UE4 FFI types, PDB symbol resolver, checked RPC stubs (`rpc`), frame counter, actor/pawn location readers, code patching, and secret redaction.

pub mod fstring;
pub mod rpc;
pub mod win;

pub use fstring::{FString, OwnedFString, TArray, read_fstring, wide, wide_ptr_to_string};
pub use win::{ark_has_focus, is_key_down, pe_image_size, raw_mouse_delta, renderer_name, switch_value};

use core::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Acquire};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::game::field::{AActor_RootComponent, AController_Pawn, USceneComponent_ComponentToWorld};

/// Resolves a public symbol name to its live virtual address in the current exe.
pub fn sym(name: &str) -> Option<usize> {
    crate::symbols()?.addr_of(crate::exe_base(), name)
}

/// Name of the exe function containing `rva`: `Name` / `Name+0x..` when the loaded symbol
/// table has a symbol exactly at that function's start (from the exe's `.pdata`), else the
/// bare `0x..` RVA, which `openark pdb client sym` / `openark load-profile` name from the full
/// PDB. Never the nearest symbol below: Tiny ships a ~450-symbol table, and nearest-below
/// named `FAsyncPackage::Tick` "FName::InitInternal_FindOrAddNameEntry+0x2e210" (Dec 2026).
pub fn function_name(rva: u32) -> String {
    static BY_RVA: OnceLock<Vec<(u32, &'static str)>> = OnceLock::new();
    let table = BY_RVA.get_or_init(|| {
        let mut v: Vec<(u32, &'static str)> = crate::symbols()
            .map(|s| s.iter().map(|(n, r)| (r, n)).collect())
            .unwrap_or_default();
        v.sort_unstable();
        v
    });
    name_in(table, function_start(rva), rva)
}

/// Start RVA of the exe function containing `rva` (its `.pdata` entry), or `rva` itself
/// when it has none (leaf code or outside the image).
fn function_start(rva: u32) -> u32 {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
    let base = crate::exe_base();
    let mut image = 0u64;
    let f = unsafe { RtlLookupFunctionEntry((base + rva as usize) as u64, &mut image, std::ptr::null_mut()) };
    if f.is_null() || image != base as u64 {
        return rva;
    }
    unsafe { (*f).BeginAddress }
}

/// Pure naming rule behind [`function_name`]: `table` sorted by RVA; `start` is the
/// containing function's first byte.
fn name_in(table: &[(u32, &str)], start: u32, rva: u32) -> String {
    let Ok(i) = table.binary_search_by_key(&start, |&(r, _)| r) else {
        return format!("{rva:#x}");
    };
    let name = table[i].1;
    let pretty = msvc_demangler::demangle(name, msvc_demangler::DemangleFlags::NAME_ONLY).unwrap_or_else(|_| name.to_string());
    if start == rva { pretty } else { format!("{pretty}+{:#x}", rva - start) }
}

static GFRAME_COUNTER_ADDR: OnceLock<usize> = OnceLock::new();

/// Engine global `GFrameCounter` (u64 in UE4, low 32 bits returned; 0 if unresolved).
#[inline]
pub fn gframe_counter() -> u32 {
    let addr = *GFRAME_COUNTER_ADDR.get_or_init(|| sym("?GFrameCounter@@3_KA").unwrap_or(0));
    if addr == 0 {
        return 0;
    }
    unsafe { *(addr as *const u64) as u32 }
}

/// Reads a `Copy` field at byte offset `off` inside a UE4 UObject/struct pointer.
#[inline]
pub unsafe fn read<T: Copy>(base: *const c_void, off: usize) -> T {
    unsafe { *((base as *const u8).add(off) as *const T) }
}

/// The controller's possessed pawn: the survivor on foot, but the DINO while riding
/// (riding possesses the dino). Read only `APawn`/`APrimalCharacter` fields from it;
/// for `AShooterCharacter_*` fields use [`player_character`] (`pawn-fields.test.ts` checks).
#[inline]
pub fn pawn_of(pc: *mut c_void) -> *mut c_void {
    if pc.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { read(pc, AController_Pawn) }
}

/// Block 1 client adapter (`survivor-access`, `ark_modkit::survivor`): the
/// only resolution of a player controller to its survivor in the payload.
/// `GetPlayerCharacter` returns the pawn when it is an `AShooterCharacter`,
/// else the last controlled survivor (the rider while riding) — never the
/// possessed dino. Riding a Bronto possessed the dino and
/// `pawn_of(pc) + AShooterCharacter_CurrentWeapon` read two dino ints as the
/// pointer 0x100000001 (crash, Dec 13 2026); read survivor fields through
/// the [`Survivor`] handle this mints, never through [`pawn_of`].
pub struct ClientSurvivorAccess;

/// Whether `pc` is an `AShooterPlayerController` (and not the smaller 2152-byte placeholder
/// `APlayerController` `ULocalPlayer::SpawnPlayActor` spawns during `LoadMap` / `keep_world`
/// reconnects before the server replicates its own controller). Calling `AShooterPlayerController`
/// methods such as `GetPlayerCharacter` (`+0xB14`) on the placeholder reads past its allocation.
pub fn is_shooter_player_controller(pc: *mut c_void) -> bool {
    use game_toolkit::{call::GameFn, ptr::GamePtr};
    type StaticClassFn = unsafe extern "system" fn() -> *const c_void;
    type IsAFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
    static FNS: OnceLock<Option<(GameFn<StaticClassFn>, GameFn<IsAFn>)>> = OnceLock::new();
    let fns = FNS.get_or_init(|| {
        let sc = sym("?StaticClass@AShooterPlayerController@@SAPEAVUClass@@XZ").and_then(GameFn::from_addr)?;
        let isa = sym("?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z").and_then(GameFn::from_addr)?;
        Some((sc, isa))
    });
    let (Some((sc, isa)), Some(pc)) = (fns, GamePtr::<c_void>::from_ptr(pc)) else { return false };
    let cls = unsafe { sc.as_fn()() };
    GamePtr::<c_void>::from_ptr(cls).is_some_and(|cls| unsafe { isa.as_fn()(pc.as_ptr(), cls.as_ptr()) })
}

impl ark_modkit::SurvivorAccess for ClientSurvivorAccess {
    type PlayerController = *mut c_void;
    type Ptr = *mut c_void;

    fn resolve_survivor_ptr(pc: *mut c_void) -> Option<*mut c_void> {
        if !is_shooter_player_controller(pc) {
            return None;
        }
        use game_toolkit::{call::GameFn, ptr::GamePtr};
        type GetPlayerCharacter = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
        static F: OnceLock<Option<GameFn<GetPlayerCharacter>>> = OnceLock::new();
        let f = F.get_or_init(|| {
            sym("?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ").and_then(GameFn::from_addr)
        });
        let (Some(f), Some(pc)) = (f, GamePtr::<c_void>::from_ptr(pc)) else { return None };
        let c = unsafe { f.as_fn()(pc.as_mut_ptr()) };
        GamePtr::<c_void>::from_ptr(c).and_then(|p| {
            let ptr = p.as_mut_ptr();
            (!ptr.is_null()).then_some(ptr)
        })
    }
}

/// The local survivor behind a player controller, as a handle for
/// `AShooterCharacter_*` field reads; `None` in menus/spectate or when the
/// symbol is missing. The only way to obtain a [`Survivor`] in the payload.
pub fn player_character(pc: *mut c_void) -> Option<ark_modkit::Survivor<*mut c_void>> {
    <ClientSurvivorAccess as ark_modkit::SurvivorAccess>::survivor(pc)
}

/// Re-exported so payload code names the handle without depending on the
/// modkit path directly.
pub use ark_modkit::Survivor;

/// Reads an `AActor`'s world translation (`RootComponent->ComponentToWorld.Translation`).
#[inline]
pub fn actor_location(actor: *const c_void) -> Option<[f32; 3]> {
    if (actor as usize) < 0x10000 {
        return None;
    }
    let root: *const c_void = unsafe { read(actor, AActor_RootComponent) };
    if (root as usize) < 0x10000 {
        return None;
    }
    Some(unsafe { read::<[f32; 3]>(root, USceneComponent_ComponentToWorld + 16) })
}

/// Reads the local player's world location from their `APlayerController`'s possessed pawn.
#[inline]
pub fn player_location(pc: *mut c_void) -> Option<[f32; 3]> {
    actor_location(pawn_of(pc))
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

/// Disables TrueSky's D3D11 overlay/frame callbacks (used by both headless and Vulkan modes).
pub fn disable_truesky(tag: &str) {
    for name in [
        "?RenderFrame@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z",
        "?RenderOverlays@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z",
    ] {
        match sym(name) {
            Some(f) if unsafe { patch_bytes(f as *mut u8, &[0xc3]) } => {}
            _ => crate::log(&format!("{tag}: could not skip {name}")),
        }
    }
}

/// Replaces every vtable entry equal to `original` in `UShooterEngine` / `UGameEngine`
/// with `replacement`, routed through the loader's hook registry so hot-swaps swap the
/// indirect stub target atomically.
pub fn patch_engine_vtables(
    at: &dyn Fn(&str) -> Option<usize>,
    original: usize,
    replacement: usize,
    orig_slot: &AtomicUsize,
) -> usize {
    let mut patched = 0;
    for vt in ["??_7UShooterEngine@@6BUObject@@@", "??_7UGameEngine@@6BUObject@@@"]
        .into_iter()
        .filter_map(at)
    {
        if unsafe { crate::host::hook_vtable(vt, 512, original, replacement, orig_slot) }.is_ok() {
            patched += 1;
        }
    }
    let _ = orig_slot.load(Acquire);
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
            redact_secrets("ShooterGame.exe -NoBattlEye -arkpw=joinpw12 -nosplash"),
            "ShooterGame.exe -NoBattlEye -arkpw=*** -nosplash"
        );
        assert_eq!(
            redact_secrets("-ArkPw=Secret123 ?pAsSwOrD=topsecret enablecheats adminpw"),
            "-ArkPw=*** ?pAsSwOrD=*** enablecheats ***"
        );
        assert_eq!(redact_secrets("cheat God"), "cheat God");
    }

    #[test]
    fn function_names_only_from_a_symbol_at_the_containing_function_start() {
        // Tiny's small table: FinishObjects is known, FAsyncPackage::Tick (0x22e2e30) is not.
        // Sorted by RVA, like the runtime table.
        let table = [(0x022a_3320u32, "?OpenRead@FWindowsPlatformFile@@UEAAPEAVIFileHandle@@PEB_W@Z"), (0x022e_4d80, "?FinishObjects@FAsyncPackage@@AEAA?AW4Type@EAsyncPackageState@@XZ")];
        assert_eq!(name_in(&table, 0x022e_4d80, 0x022e_4d80), "FAsyncPackage::FinishObjects");
        assert_eq!(name_in(&table, 0x022a_3320, 0x022a_3345), "FWindowsPlatformFile::OpenRead+0x25");
        // Was "FinishObjects+0xd00"-style garbage from the nearest symbol below; now the raw RVA.
        assert_eq!(name_in(&table, 0x022e_5a80, 0x022e_5a80), "0x22e5a80");
        assert_eq!(name_in(&table, 0x0230_c6a0, 0x0230_c6a7), "0x230c6a7");
        assert_eq!(name_in(&[], 0x1000, 0x1000), "0x1000");
    }
}

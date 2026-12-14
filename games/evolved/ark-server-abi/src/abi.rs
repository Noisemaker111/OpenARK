//! Cross-DSO C-ABI contract between libarkfix.so, liblivemods.so, and libmodharness.so (Regs, TapKind, ArkfixHostV1).
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};

pub const HOST_ABI_V1: u32 = 1;

/// Saved entry argument registers passed from `arkhook`'s tap stub through `libarkfix.so`
/// into `liblivemods.so::livemods_tap_v1`. Layout MUST stay byte-identical to `arkhook::Regs`.
#[repr(C)]
pub struct Regs {
    pub xmm: [[f32; 4]; 8],
    pub _pad: u64,
    pub r9: usize,
    pub r8: usize,
    pub rcx: usize,
    pub rdx: usize,
    pub rsi: usize,
    pub rdi: usize,
    pub ret: usize,
    pub stack: [usize; 4],
}

pub const TAP_DAMAGE: u32 = 1;
pub const TAP_DIE: u32 = 2;
pub const TAP_TAME: u32 = 3;
pub const TAP_ENGRAM: u32 = 4;
pub const TAP_LEVEL_UP: u32 = 5;
pub const TAP_CRAFTED: u32 = 6;
pub const TAP_PLACE: u32 = 7;
pub const TAP_HARVEST: u32 = 8;
/// `UWorld::DestroyActor` entry: rdi = world, rsi = actor, dl = bNetForce, cl = bShouldModifyLevel.
pub const TAP_DESTROY: u32 = 9;
/// `APrimalCharacter::FellOutOfWorld` entry: rdi = character, rsi = `UDamageType` CDO.
pub const TAP_FELL_OUT: u32 = 10;
/// `AActor::SetLifeSpan` entry: rdi = actor, xmm0 = seconds until it destroys itself.
pub const TAP_LIFESPAN: u32 = 11;
/// `UShooterCharacterMovement::ResolvePenetrationImpl` entry: rdi = movement component, rsi =
/// `&Adjustment`, rdx = `&Hit`. Its `BadFloorPenetrationCount` past 10 destroys a wild dino.
pub const TAP_PENETRATION: u32 = 12;

/// Process-wide host table owned by gen-1 `libarkfix.so` and passed to every hot-swapped
/// generation's `arkfix_activate_v1`. Field layout is ABI-frozen for live gen-1 compatibility.
#[repr(C)]
pub struct ArkfixHostV1 {
    pub abi_version: u32,
    pub _pad: u32,
    pub enabled: *const AtomicBool,
    pub mask: *const AtomicU64,
    pub real_syscall: usize,
    pub livemods_command: *const AtomicUsize,
    pub livemods_tap: *const AtomicUsize,
    pub live_world_settings: *const AtomicUsize,
    pub hook_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, replacement: usize, orig_slot: *const AtomicUsize) -> i32,
    pub hook_rel32_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, rel_off: usize, replacement: usize, orig_slot: *const AtomicUsize) -> i32,
    pub hook_replace_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, replacement: usize) -> i32,
    pub hook_tap_fn: unsafe extern "C" fn(addr: usize, p: *const u8, plen: usize, kind: u32, tap: extern "C" fn(*const Regs, u32)) -> i32,
    pub tick_livemods_fn: unsafe extern "C" fn(gm: usize),
}

unsafe impl Sync for ArkfixHostV1 {}
unsafe impl Send for ArkfixHostV1 {}

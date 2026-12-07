//! Taps on the server functions behind what players do (damage, deaths, tames, engrams,
//! level-ups, crafting, building, harvesting). Each passes its arguments to the livemods
//! library's `livemods_tap_v1`, which keeps the analytics (crates/livemods/src/analytics.rs);
//! with no livemods loaded a tap does nothing. Addresses come from `pdbscan server linux
//! <fn>`; each prologue below is the function's whole frame setup, so another server build
//! is refused instead of patched.

use crate::hook::{Prologue, Regs};
use crate::hotswap::{attach_hook, attach_hook_tap};
use std::sync::atomic::{AtomicUsize, Ordering};

#[inline]
fn livemods_tap_fn() -> usize {
    unsafe { (*crate::hotswap::host().livemods_tap).load(Ordering::Acquire) }
}

// Kinds shared with crates/livemods/src/analytics.rs.
pub const TAP_DAMAGE: u32 = 1;
pub const TAP_DIE: u32 = 2;
pub const TAP_TAME: u32 = 3;
pub const TAP_ENGRAM: u32 = 4;
pub const TAP_LEVEL_UP: u32 = 5;
pub const TAP_CRAFTED: u32 = 6;
pub const TAP_PLACE: u32 = 7;
pub const TAP_HARVEST: u32 = 8;

extern "C" fn tap(regs: *const Regs, kind: u32) {
    let f = livemods_tap_fn();
    if f != 0 {
        let f: unsafe extern "C" fn(u32, *const Regs) = unsafe { std::mem::transmute(f) };
        unsafe { f(kind, regs) };
    }
}

static TAKE_DAMAGE_ORIG: AtomicUsize = AtomicUsize::new(0);

/// `APrimalCharacter::TakeDamage(float, const FDamageEvent&, AController*, AActor*)`:
/// tapped after the call so the analytics see the damage actually applied (xmm0).
extern "C" fn take_damage(this: usize, damage: f32, event: usize, instigator: usize, causer: usize) -> f32 {
    let orig: extern "C" fn(usize, f32, usize, usize, usize) -> f32 = unsafe { std::mem::transmute(TAKE_DAMAGE_ORIG.load(Ordering::Relaxed)) };
    let applied = orig(this, damage, event, instigator, causer);
    if livemods_tap_fn() != 0 {
        let mut r: Regs = unsafe { std::mem::zeroed() };
        r.rdi = this;
        r.rsi = event;
        r.rdx = instigator;
        r.rcx = causer;
        r.xmm[0][0] = applied;
        tap(&r, TAP_DAMAGE);
    }
    applied
}

struct Tap {
    name: &'static str,
    addr: usize,
    prologue: Prologue,
    kind: u32,
}

/// The full frame setup through `sub rsp, <frame size>`: the frame size makes each
/// prologue specific to its function.
macro_rules! frame {
    ($($sub:expr),*) => { Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, $($sub),*]) };
}

fn taps() -> [Tap; 7] {
    [
        Tap { name: "APrimalCharacter::Die", addr: 0xa07860, prologue: frame!(0x48, 0x81, 0xec, 0xc8, 0x01, 0, 0), kind: TAP_DIE },
        Tap { name: "APrimalDinoCharacter::TameDino", addr: 0xac62a0, prologue: frame!(0x48, 0x81, 0xec, 0x68, 0x02, 0, 0), kind: TAP_TAME },
        Tap { name: "AShooterPlayerState::ServerUnlockEngram", addr: 0xfc9740, prologue: frame!(0x48, 0x83, 0xec, 0x18), kind: TAP_ENGRAM },
        Tap {
            name: "AShooterPlayerController::ServerRequestLevelUp_Implementation",
            addr: 0xf6cc30,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x41, 0x89, 0xd6]),
            kind: TAP_LEVEL_UP,
        },
        Tap { name: "UPrimalItem::FinishCraftingBlueprint", addr: 0xba7df0, prologue: frame!(0x48, 0x81, 0xec, 0x38, 0x04, 0, 0), kind: TAP_CRAFTED },
        Tap {
            name: "AShooterPlayerController::ServerRequestPlaceStructure_Implementation",
            addr: 0xf55860,
            prologue: frame!(0x48, 0x81, 0xec, 0x98, 0, 0, 0),
            kind: TAP_PLACE,
        },
        Tap { name: "UPrimalHarvestingComponent::GiveHarvestResource", addr: 0xb3c4d0, prologue: frame!(0x48, 0x81, 0xec, 0xd8, 0x02, 0, 0), kind: TAP_HARVEST },
    ]
}

/// Installs every tap through the host's hook table; returns count installed.
pub fn install() -> u32 {
    let mut count = 0u32;
    match unsafe { attach_hook(0xa03cd0, &frame!(0x48, 0x81, 0xec, 0x48, 0x05, 0, 0), take_damage as *const () as usize, &TAKE_DAMAGE_ORIG) } {
        Ok(()) => {
            count += 1;
            eprintln!("arkfix: tap APrimalCharacter::TakeDamage");
        }
        Err(e) => eprintln!("arkfix: skipped tap APrimalCharacter::TakeDamage: {e}"),
    }
    for t in taps() {
        match unsafe { attach_hook_tap(t.addr, &t.prologue, t.kind, tap) } {
            Ok(()) => {
                count += 1;
                eprintln!("arkfix: tap {}", t.name);
            }
            Err(e) => eprintln!("arkfix: skipped tap {}: {e}", t.name),
        }
    }
    count
}

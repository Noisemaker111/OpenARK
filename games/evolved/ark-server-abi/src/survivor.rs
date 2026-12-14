//! Block 1 server adapter (`survivor-access`): resolves a player controller's
//! survivor character without ever returning the possessed dino/mount (riding
//! possesses the dino, so `Pawn` alone is wrong — see `ark_modkit::survivor`).
//!
//! Linux-only, like the reflect/world rails it resolves through. The raw
//! `(survivor, ridden_dino)` resolution lives here (moved verbatim from
//! livemods `players::resolve_survivor`, which now delegates to it) so both
//! the [`Survivor`] handle and the tuple form share one implementation.

use crate::reflect;
use crate::ue::{WeakPtr, is_valid_uobj, weak_get};
use ark_modkit::{Survivor, SurvivorAccess};

/// Verified Linux offset of `AShooterPlayerController::LastControlledPlayerCharacter`
/// (`TWeakObjectPtr<AShooterCharacter>`, `ServerRequestFastTravelToPoint` at `0xf6d949`).
const LINUX_PC_LAST_CONTROLLED_CHAR_OFF: usize = 0x0a54;

/// Resolves `(survivor_shooter_character, ridden_dino)` for a player controller without ever
/// returning a dino/mount as the survivor pointer.
pub fn resolve_survivor(pc: usize) -> (usize, usize) {
    if !unsafe { is_valid_uobj(pc) } {
        return (0, 0);
    }
    let pawn = reflect::get::<usize>(pc, "Pawn").unwrap_or(0);
    if unsafe { is_valid_uobj(pawn) } {
        if reflect::is_a(pawn, "ShooterCharacter") {
            let dino = reflect::get::<WeakPtr>(pawn, "RidingDino")
                .map_or(0, |w| weak_get(&w));
            let dino = if unsafe { is_valid_uobj(dino) } && reflect::is_a(dino, "PrimalDinoCharacter") {
                dino
            } else {
                0
            };
            return (pawn, dino);
        }
        if reflect::is_a(pawn, "PrimalDinoCharacter") {
            let rider = reflect::get::<WeakPtr>(pawn, "Rider")
                .map_or(0, |w| weak_get(&w));
            if unsafe { is_valid_uobj(rider) } && reflect::is_a(rider, "ShooterCharacter") && rider != pawn {
                return (rider, pawn);
            }
            let last = last_controlled_character(pc);
            if last != 0 && last != pawn {
                return (last, pawn);
            }
            return (0, pawn);
        }
    }
    let last = last_controlled_character(pc);
    if last != 0 {
        let dino = reflect::get::<WeakPtr>(last, "RidingDino")
            .map_or(0, |w| weak_get(&w));
        let dino = if unsafe { is_valid_uobj(dino) } && reflect::is_a(dino, "PrimalDinoCharacter") {
            dino
        } else {
            0
        };
        return (last, dino);
    }
    (0, 0)
}

/// Resolves `AShooterPlayerController::LastControlledPlayerCharacter` (reflected or Linux `+0x0a54`).
pub fn last_controlled_character(pc: usize) -> usize {
    if !unsafe { is_valid_uobj(pc) } {
        return 0;
    }
    let wp = reflect::get::<WeakPtr>(pc, "LastControlledPlayerCharacter").unwrap_or_else(|| unsafe {
        *((pc + LINUX_PC_LAST_CONTROLLED_CHAR_OFF) as *const WeakPtr)
    });
    let ch = weak_get(&wp);
    if unsafe { is_valid_uobj(ch) } && reflect::is_a(ch, "ShooterCharacter") {
        ch
    } else {
        0
    }
}

/// The server adapter for Block 1. Feature code obtains handles through
/// [`survivor`]/[`resolve`] (or livemods' `Player::survivor`), never by
/// calling the raw resolver and passing a pawn off as the survivor.
pub struct ServerSurvivorAccess;

impl SurvivorAccess for ServerSurvivorAccess {
    type PlayerController = usize;
    type Ptr = usize;

    fn resolve_survivor_ptr(pc: usize) -> Option<usize> {
        let (survivor, _) = resolve_survivor(pc);
        (survivor != 0).then_some(survivor)
    }
}

/// The survivor behind player controller `pc`, as a handle: the survivor on
/// foot, the rider while riding, else `None`. Never the dino.
pub fn survivor(pc: usize) -> Option<Survivor<usize>> {
    ServerSurvivorAccess::survivor(pc)
}

/// [`survivor`] plus the ridden dino (`0` when on foot), from one resolution
/// each: the tuple resolution runs once, then the handle is minted through
/// the trait (a second cached-reflect walk only when a survivor exists).
pub fn resolve(pc: usize) -> (Option<Survivor<usize>>, usize) {
    let (raw, dino) = resolve_survivor(pc);
    let handle = (raw != 0).then(|| ServerSurvivorAccess::survivor(pc)).flatten();
    (handle, dino)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_controller_resolves_to_nothing() {
        assert_eq!(resolve_survivor(0), (0, 0));
        assert_eq!(survivor(0), None);
        assert_eq!(resolve(0), (None, 0));
        assert_eq!(last_controlled_character(0), 0);
    }
}

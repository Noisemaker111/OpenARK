//! Block 1 — safe survivor access (`survivor-access`).
//!
//! The failure this block prevents: `AController::Pawn` is the DINO while the
//! player rides (riding possesses the dino), so an `AShooterCharacter_*`
//! field read through the pawn reads dino memory as a survivor pointer.
//! Mounting a Bronto crashed the client this way on Dec 13 2026 (`pawn +
//! AShooterCharacter_CurrentWeapon` held two dino ints, `0x100000001`).
//!
//! The safe shape is made the only shape: survivor-only fields are read
//! through a [`Survivor`] handle, and a handle can only be obtained from the
//! host's survivor resolver —
//!
//! - client: `crate::ue::player_character(pc)` (payload adapter in
//!   `ark-render/crates/ark-render/src/ue/mod.rs`),
//! - server: `Player::survivor(gm)` / `ark_server_abi::survivor::survivor(pc)`
//!   (adapter in `games/evolved/ark-server-abi/src/survivor.rs`).
//!
//! `pawn_of` stays for `APawn`/`APrimalCharacter`-only fields (the pawn is a
//! perfectly good dino when you meant the dino). The pawn-fields scan
//! (`ark-render/tools/pawn-fields.ts`) stays as the blocker that proves no
//! caller regresses to reading survivor fields through a pawn.
//!
//! Cost card: 0 hooks, 0 allocations, 0 wire bytes; one virtual call per
//! client resolution, reflect lookups (cached) per server resolution.

use crate::block::{BlockDescriptor, BlockKind, CostCard, OptTier, ProofRef, SaveImpact, Side, WireBudget};

/// Registry descriptor for this block (see [`crate::block`]).
pub const BLOCK: BlockDescriptor = BlockDescriptor {
    id: "survivor-access",
    kind: BlockKind::Library,
    side: Side::Both,
    tier: OptTier::Tier0,
    // Not a toggleable feature: this is the access rail itself, always on.
    default_enabled: true,
    deps: &[],
    hooks: &[],
    symbols: &["?GetPlayerCharacter@AShooterPlayerController@@QEBAPEAVAShooterCharacter@@XZ"],
    fields: &["Pawn", "Rider", "RidingDino", "LastControlledPlayerCharacter"],
    wire: WireBudget { verbs: &[], bytes_per_player_min_ceiling: 0 },
    save_impact: SaveImpact::ReadsLive,
    cost: CostCard {
        binary_bytes_delta: 0,
        cpu_us_per_tick_pass: 0.0,
        allocs_per_tick_pass: 0,
        hooks: 0,
        wire_bytes_per_player_min: 0,
        proven: Some(ProofRef {
            run: "ark-render/tools/pawn-fields.test.ts (Dec 13 Bronto shape)",
            date: "2026-12-13",
            git_sha: "de1d977",
        }),
    },
};

/// A resolved survivor (`AShooterCharacter`), proven not to be the possessed
/// dino. `P` is the host's pointer representation (`*mut c_void` on the
/// client, `usize` on the Linux server).
///
/// There is deliberately no public constructor: the only way to obtain a
/// handle is [`SurvivorAccess::survivor`] on a host adapter, so a raw pawn
/// pointer can never be passed off as a survivor by feature code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Survivor<P> {
    ptr: P,
}

impl<P> Survivor<P> {
    /// The survivor pointer, for the host's own field reads behind its rails
    /// (client `field::*` offsets, server `reflect`).
    pub fn ptr(self) -> P {
        self.ptr
    }

    // Crate-private on purpose: only this crate's `SurvivorAccess::survivor`
    // default may mint a handle, from an adapter's resolution.
    pub(crate) fn from_resolved(ptr: P) -> Self {
        Self { ptr }
    }
}

/// How a host resolves the survivor behind a player controller. Implemented
/// exactly twice: the client adapter (`ue` in the payload) and the server
/// adapter (`ark-server-abi`). Each implementation is trusted game-truth
/// code; feature code only ever calls [`SurvivorAccess::survivor`].
pub trait SurvivorAccess {
    /// The host's player-controller representation.
    type PlayerController;
    /// The host's survivor pointer representation.
    type Ptr;

    /// Adapter resolution: the survivor behind `pc`, or `None` when there is
    /// none (menu, dead, spectating, symbols missing). Must never return the
    /// possessed pawn when it is a dino/mount — return the rider survivor or
    /// `None`.
    fn resolve_survivor_ptr(pc: Self::PlayerController) -> Option<Self::Ptr>;

    /// The survivor handle for `pc`. This default is the only constructor
    /// path for [`Survivor`].
    fn survivor(pc: Self::PlayerController) -> Option<Survivor<Self::Ptr>>
    where
        Self: Sized,
    {
        Self::resolve_survivor_ptr(pc).map(Survivor::from_resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake host: on foot the pawn IS the survivor; while riding the pawn is
    /// the dino and the resolver must hand back the rider, never the dino.
    struct Fake;
    const SURVIVOR: usize = 0x1000;
    const DINO: usize = 0x2000;
    impl SurvivorAccess for Fake {
        type PlayerController = usize;
        type Ptr = usize;
        fn resolve_survivor_ptr(pc: usize) -> Option<usize> {
            match pc {
                1 => Some(SURVIVOR), // on foot
                2 => Some(SURVIVOR), // riding: rider behind the dino pawn
                _ => None,           // no controller / no survivor
            }
        }
    }

    #[test]
    fn handle_comes_from_resolution_and_never_from_the_dino_pawn() {
        assert_eq!(Fake::survivor(1).map(Survivor::ptr), Some(SURVIVOR));
        let riding = Fake::survivor(2).expect("rider resolves while riding");
        assert_eq!(riding.ptr(), SURVIVOR);
        assert_ne!(riding.ptr(), DINO);
        assert_eq!(Fake::survivor(0), None);
        assert_eq!(Fake::survivor(usize::MAX), None);
    }

    #[test]
    fn descriptor_is_the_zero_cost_access_rail() {
        assert_eq!(BLOCK.id, "survivor-access");
        assert_eq!(BLOCK.side, Side::Both);
        assert_eq!(BLOCK.kind, BlockKind::Library);
        assert_eq!(BLOCK.tier, OptTier::Tier0);
        assert!(BLOCK.default_enabled);
        assert!(BLOCK.hooks.is_empty());
        assert_eq!(BLOCK.wire.bytes_per_player_min_ceiling, 0);
        assert_eq!(BLOCK.save_impact, SaveImpact::ReadsLive);
        assert_eq!(BLOCK.cost.allocs_per_tick_pass, 0);
        assert_eq!(BLOCK.cost.hooks, 0);
        assert!(BLOCK.cost.proven.is_some());
    }
}

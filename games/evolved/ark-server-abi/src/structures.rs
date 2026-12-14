//! Placed-structure facts that cost workers hours to learn by trial (Dec 14 2026, structure stacking).
//!
//! - `APrimalStructure::TryMultiUse(pc, UseIndex)` (Win64 `0x94f903` jump table): [`MultiUse`].
//!   202 looks like demolish in the jump table but repairs: a wrapper watching 202 never saw a
//!   demolish (D128).
//! - Pickup (203) works only shortly after placement (`CanPickupStructureFromRecentPlacement`):
//!   a scenario that placed the structure minutes earlier sees pickup refused (D129).
//! - `StructureID` is regenerated on every load (measured 615583443 -> 84947258): never key saved
//!   state by it; key by something ARK saves with the structure (its `BoxName`/`BedName`, location)
//!   (D133). Same process, same ids: a hot reload keeps them.
//! - Dino wheel entries are not fixed numbers: read each entry's `UseIndex` from
//!   `AActor::GetMultiUseEntries` at runtime (ark-render `wheel/game.rs` does) instead of
//!   hard-coding indices decoded from a jump table (C-58).

/// `UseIndex` values `APrimalStructure::TryMultiUse` acts on.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiUse {
    /// Demolish (writes the tribe log "demolished" line).
    Demolish = 201,
    /// Repair (not demolish, whatever the jump table suggests).
    Repair = 202,
    /// Pick up (`APrimalStructure::PickupStructure`), only shortly after placement.
    Pickup = 203,
}

impl MultiUse {
    pub fn from_index(i: i32) -> Option<Self> {
        match i {
            201 => Some(Self::Demolish),
            202 => Some(Self::Repair),
            203 => Some(Self::Pickup),
            _ => None,
        }
    }
}

/// `StructureID` survives a hot reload but not a save + load (see the module doc).
pub const STRUCTURE_ID_STABLE_ACROSS_LOAD: bool = false;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demolish_is_201_and_202_repairs() {
        assert_eq!(MultiUse::Demolish as i32, 201);
        assert_eq!(MultiUse::from_index(202), Some(MultiUse::Repair));
        assert_eq!(MultiUse::from_index(203), Some(MultiUse::Pickup));
        assert_eq!(MultiUse::from_index(200), None);
        const { assert!(!STRUCTURE_ID_STABLE_ACROSS_LOAD) };
    }
}

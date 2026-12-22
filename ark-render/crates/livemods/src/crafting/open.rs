//! Which container each player has open, for crafts in their own inventory that also use it.
//!
//! The client asks for a container's items when its inventory screen opens one
//! (`AShooterPlayerController::ServerRequestActorItems`) and says when it closes it
//! (`ServerActorCloseRemoteInventory`). The table keeps the last container each player opened
//! until they close it. A craft only pulls from it while ARK itself would still let that player
//! open it (`RemoteInventoryAllowViewing`: tribe, ownership, locks, range), so nothing moves from
//! an inventory the player could not take from by hand.

/// Open containers per player controller. Small (one entry per online player with a box open).
#[derive(Debug, Default)]
pub struct OpenTable {
    open: Vec<(usize, usize)>,
}

impl OpenTable {
    pub const fn new() -> Self {
        Self { open: Vec::new() }
    }

    /// `pc` asked for `inv`'s items. Its own inventory (`mine`) and equipped-only requests (the
    /// client showing a saddle or armour, not an inventory screen) don't count as opening one.
    pub fn opened(&mut self, pc: usize, inv: usize, mine: usize, inventory_items: bool) {
        if pc == 0 || inv == 0 || inv == mine || !inventory_items {
            return;
        }
        match self.open.iter_mut().find(|e| e.0 == pc) {
            Some(e) => e.1 = inv,
            None => self.open.push((pc, inv)),
        }
    }

    /// `pc` closed `inv` (or every container when `inv` is 0).
    pub fn closed(&mut self, pc: usize, inv: usize) {
        self.open.retain(|e| !(e.0 == pc && (inv == 0 || e.1 == inv)));
    }

    /// Drops entries whose player or container is gone.
    pub fn prune(&mut self, alive: impl Fn(usize) -> bool) {
        self.open.retain(|e| alive(e.0) && alive(e.1));
    }

    pub fn get(&self, pc: usize) -> Option<usize> {
        self.open.iter().find(|e| e.0 == pc).map(|e| e.1)
    }

    pub fn len(&self) -> usize {
        self.open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }
}

/// The container a craft in the player's own inventory may also use: the one they have open,
/// when it is not their own inventory, still exists and ARK still lets them open it.
pub fn source_for_own_craft(open: Option<usize>, mine: usize, exists: impl Fn(usize) -> bool, ark_allows: impl Fn(usize) -> bool) -> Option<usize> {
    open.filter(|&inv| inv != 0 && inv != mine && exists(inv) && ark_allows(inv))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PC: usize = 0x10;
    const PC2: usize = 0x20;
    const MINE: usize = 0x100;
    const BOX: usize = 0x200;
    const VAULT: usize = 0x300;

    #[test]
    fn opening_a_container_remembers_it_until_closed() {
        let mut t = OpenTable::new();
        t.opened(PC, BOX, MINE, true);
        assert_eq!(t.get(PC), Some(BOX));
        t.opened(PC, VAULT, MINE, true);
        assert_eq!(t.get(PC), Some(VAULT), "the last opened container wins");
        t.closed(PC, BOX);
        assert_eq!(t.get(PC), Some(VAULT), "closing another container leaves this one");
        t.closed(PC, VAULT);
        assert_eq!(t.get(PC), None);
        assert!(t.is_empty());
    }

    #[test]
    fn own_inventory_and_equipped_only_requests_are_not_containers() {
        let mut t = OpenTable::new();
        t.opened(PC, MINE, MINE, true);
        t.opened(PC, BOX, MINE, false);
        t.opened(0, BOX, MINE, true);
        assert_eq!(t.get(PC), None);
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn players_are_tracked_separately_and_pruned() {
        let mut t = OpenTable::new();
        t.opened(PC, BOX, MINE, true);
        t.opened(PC2, VAULT, 0x400, true);
        t.closed(PC2, 0);
        assert_eq!((t.get(PC), t.get(PC2)), (Some(BOX), None));
        t.opened(PC2, VAULT, 0x400, true);
        t.prune(|o| o != BOX);
        assert_eq!((t.get(PC), t.get(PC2)), (None, Some(VAULT)), "a destroyed box is dropped");
    }

    #[test]
    fn access_rule_needs_an_open_existing_container_ark_allows() {
        let yes = |_| true;
        let no = |_| false;
        assert_eq!(source_for_own_craft(Some(BOX), MINE, yes, yes), Some(BOX));
        assert_eq!(source_for_own_craft(None, MINE, yes, yes), None, "nothing open");
        assert_eq!(source_for_own_craft(Some(MINE), MINE, yes, yes), None, "own inventory");
        assert_eq!(source_for_own_craft(Some(BOX), MINE, no, yes), None, "box destroyed");
        assert_eq!(source_for_own_craft(Some(BOX), MINE, yes, no), None, "other tribe, locked or out of range");
    }

    #[test]
    fn closing_or_leaving_reach_mid_batch_stops_pulling() {
        let mut t = OpenTable::new();
        t.opened(PC, BOX, MINE, true);
        let yes = |_| true;
        let no = |_| false;
        assert_eq!(source_for_own_craft(t.get(PC), MINE, yes, yes), Some(BOX));
        // Still tracked open, but player moved out of reach: RemoteInventoryAllowViewing denies.
        assert_eq!(source_for_own_craft(t.get(PC), MINE, yes, no), None);
        // Explicitly closed: dropped from table even if back in reach.
        t.closed(PC, BOX);
        assert_eq!(source_for_own_craft(t.get(PC), MINE, yes, yes), None);
    }
}

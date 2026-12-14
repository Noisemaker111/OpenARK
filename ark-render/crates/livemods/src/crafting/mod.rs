//! Crafting uses resources from both sides of an open inventory (Jon, Dec 13 + 14):
//! - a crafting station (smithy, fabricator, forge, any S+ station: 731604991 stations are
//!   Blueprint subclasses of the same native `UPrimalInventoryComponent` crafting) counts its own
//!   resources first, then the inventory of the player who asked for the craft;
//! - a craft in the player's own inventory counts their resources first, then the container they
//!   have open (box, vault, fridge, station, dino: anything with an inventory ARK lets them open).
//!
//! The server half wraps `AShooterPlayerController::ServerCraftItem` (every craft request the
//! client sends, "craft X" sends one per item). Before ARK's own checks run it works out what the
//! crafting inventory is missing for one more craft (its stock minus what its queue already
//! reserves) and moves exactly that from the other side with ARK's own transfers
//! (`ServerTransferToRemoteInventory` into a station, `ServerTransferFromRemoteInventory` out of
//! an open container), the same as dragging the resource over by hand. ARK then checks engrams,
//! levels and resources and consumes them unchanged, for queued crafts too. A craft ARK still
//! refuses gets back exactly what arrived for it, so a refused craft never leaves anything behind.
//! Which container a player has open, and the access rule, live in `open`.
//!
//! The client half (`ark-render/src/crafting`) shows the same combined counts on our servers.

pub mod open;

/// Which way resources move for a craft: from the player into the station they craft in, or out
/// of the container they have open into their own inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    PlayerToStation,
    ContainerToPlayer,
}

impl Direction {
    /// The direction for a craft in `crafting_in`, given the player's inventory and open container.
    pub fn for_craft(crafting_in: usize, mine: usize, open: Option<usize>) -> Option<Self> {
        if crafting_in == 0 || mine == 0 {
            None
        } else if crafting_in != mine {
            Some(Self::PlayerToStation)
        } else {
            open.filter(|&o| o != 0 && o != mine).map(|_| Self::ContainerToPlayer)
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayerToStation => "the crafter's resources",
            Self::ContainerToPlayer => "the open container's resources",
        }
    }
}

/// How much of one resource to give back after a refused craft: what actually arrived in the
/// crafting inventory (its count after the transfers minus before), never more than was planned.
/// ARK may move less than asked (a locked slot, a full or weight-capped inventory), and giving
/// back the planned amount would move the crafter's own resources out.
pub fn arrived(before: i32, after: i32, planned: i32) -> i32 {
    after.saturating_sub(before).clamp(0, planned.max(0))
}

/// One crafting resource the station is short of: the class the recipe names, whether it must be
/// exactly that class, and how many more the station needs for this craft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Short {
    pub class: usize,
    pub exact: bool,
    pub count: i32,
}

/// One resource stack in the crafter's inventory. `chain` is its class first, then each superclass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stack {
    pub id: u64,
    pub chain: Vec<usize>,
    pub qty: i32,
}

/// One planned transfer: `qty` from the crafter's stack `id` into the station.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub id: u64,
    pub class: usize,
    pub qty: i32,
}

/// What the station lacks for one more craft: `need` per craft, on top of what queued crafts
/// already reserve, against the station's own stock. The station's resources always go first.
pub fn shortfall(need: i32, station_have: i32, reserved: i32) -> i32 {
    if need <= 0 {
        return 0;
    }
    need.saturating_add(reserved.max(0)).saturating_sub(station_have.max(0)).max(0).min(need)
}

/// A stack counts for a recipe resource when it is that class, or (unless the recipe asks for the
/// exact class) a subclass of it, as ARK's `GetItemTemplateQuantity` counts.
pub fn stack_matches(chain: &[usize], class: usize, exact: bool) -> bool {
    if exact { chain.first() == Some(&class) } else { chain.contains(&class) }
}

/// The transfers that cover every shortfall from the crafter's stacks, in inventory order, or
/// `None` when the crafter can't cover all of them (then nothing moves and ARK refuses as usual).
pub fn plan(shorts: &[Short], stacks: &[Stack]) -> Option<Vec<Move>> {
    let mut left: Vec<i32> = stacks.iter().map(|s| s.qty.max(0)).collect();
    let mut moves: Vec<Move> = Vec::new();
    for s in shorts.iter().filter(|s| s.count > 0) {
        let mut want = s.count;
        for (i, st) in stacks.iter().enumerate() {
            if want == 0 {
                break;
            }
            if left[i] == 0 || !stack_matches(&st.chain, s.class, s.exact) {
                continue;
            }
            let take = want.min(left[i]);
            left[i] -= take;
            want -= take;
            match moves.iter_mut().find(|m| m.id == st.id) {
                Some(m) => m.qty += take,
                None => moves.push(Move { id: st.id, class: s.class, qty: take }),
            }
        }
        if want > 0 {
            return None;
        }
    }
    Some(moves)
}

/// Whether ARK took the craft: it queued (queue or the item's craft count changed) or started it
/// (station stock of a moved resource went down).
pub fn accepted(queue_before: i32, queue_after: i32, crafts_before: i32, crafts_after: i32, consumed: bool) -> bool {
    queue_after != queue_before || crafts_after != crafts_before || consumed
}

#[cfg(target_os = "linux")]
mod live;
#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(test)]
mod tests {
    use super::*;

    const FIBER: usize = 0x1000_0010;
    const STONE: usize = 0x1000_0020;
    const RESOURCE: usize = 0x1000_0001;
    const PRIMITIVE: usize = 0x1000_0030;

    fn stack(id: u64, class: usize, qty: i32) -> Stack {
        Stack { id, chain: vec![class, RESOURCE], qty }
    }

    #[test]
    fn station_stock_goes_first() {
        assert_eq!(shortfall(10, 25, 0), 0);
        assert_eq!(shortfall(10, 4, 0), 6);
        assert_eq!(shortfall(10, 0, 0), 10);
    }

    #[test]
    fn queued_crafts_keep_their_share_of_the_station() {
        // 20 fiber in the station, 2 crafts of 10 already queued: the next craft needs all 10 from the player.
        assert_eq!(shortfall(10, 20, 20), 10);
        assert_eq!(shortfall(10, 25, 20), 5);
        // Never more than one craft's worth, whatever the queue.
        assert_eq!(shortfall(10, 0, 500), 10);
        assert_eq!(shortfall(0, 0, 10), 0);
    }

    #[test]
    fn plan_takes_exactly_the_shortfall_from_matching_stacks_in_order() {
        let shorts = [Short { class: FIBER, exact: false, count: 12 }];
        let stacks = [stack(1, STONE, 50), stack(2, FIBER, 5), stack(3, FIBER, 300)];
        let moves = plan(&shorts, &stacks).unwrap();
        assert_eq!(moves, vec![Move { id: 2, class: FIBER, qty: 5 }, Move { id: 3, class: FIBER, qty: 7 }]);
    }

    #[test]
    fn plan_moves_nothing_when_the_player_cannot_cover_every_resource() {
        let shorts = [Short { class: FIBER, exact: false, count: 5 }, Short { class: STONE, exact: false, count: 100 }];
        let stacks = [stack(1, FIBER, 50), stack(2, STONE, 99)];
        assert_eq!(plan(&shorts, &stacks), None);
    }

    #[test]
    fn plan_never_takes_one_stack_twice() {
        // Two recipe lines that both accept fiber: the second can't reuse what the first took.
        let shorts = [Short { class: FIBER, exact: false, count: 8 }, Short { class: FIBER, exact: false, count: 8 }];
        assert_eq!(plan(&shorts, &[stack(1, FIBER, 10)]), None);
        let moves = plan(&shorts, &[stack(1, FIBER, 10), stack(2, FIBER, 10)]).unwrap();
        assert_eq!(moves, vec![Move { id: 1, class: FIBER, qty: 10 }, Move { id: 2, class: FIBER, qty: 6 }]);
    }

    #[test]
    fn exact_resources_skip_subclasses() {
        let sub = Stack { id: 9, chain: vec![PRIMITIVE, FIBER, RESOURCE], qty: 50 };
        assert!(stack_matches(&sub.chain, FIBER, false));
        assert!(!stack_matches(&sub.chain, FIBER, true));
        assert_eq!(plan(&[Short { class: FIBER, exact: true, count: 1 }], &[sub.clone()]), None);
        assert_eq!(plan(&[Short { class: FIBER, exact: false, count: 1 }], &[sub]).unwrap()[0].qty, 1);
    }

    #[test]
    fn nothing_short_moves_nothing() {
        assert_eq!(plan(&[Short { class: FIBER, exact: false, count: 0 }], &[stack(1, FIBER, 5)]), Some(vec![]));
    }

    #[test]
    fn refused_craft_is_detected() {
        assert!(!accepted(0, 0, 0, 0, false));
        assert!(accepted(0, 1, 0, 0, false));
        assert!(accepted(2, 2, 0, 1, false));
        assert!(accepted(0, 0, 0, 0, true));
    }

    #[test]
    fn each_craft_picks_its_direction() {
        let (mine, smithy, boxed) = (0x100, 0x200, 0x300);
        assert_eq!(Direction::for_craft(smithy, mine, None), Some(Direction::PlayerToStation));
        assert_eq!(Direction::for_craft(smithy, mine, Some(boxed)), Some(Direction::PlayerToStation), "a station craft never pulls from a box");
        assert_eq!(Direction::for_craft(mine, mine, Some(boxed)), Some(Direction::ContainerToPlayer));
        assert_eq!(Direction::for_craft(mine, mine, None), None, "own craft with nothing open stays own-only");
        assert_eq!(Direction::for_craft(mine, mine, Some(mine)), None);
        assert_eq!(Direction::for_craft(smithy, 0, Some(boxed)), None, "no survivor (dead, spectating)");
    }

    #[test]
    fn own_inventory_craft_takes_the_recipe_from_the_open_box() {
        // A two-line recipe (1 stone, 10 fiber). The player holds 0; the open box holds 100 stone + 50 fiber.
        let shorts = [Short { class: STONE, exact: false, count: shortfall(1, 0, 0) }, Short { class: FIBER, exact: false, count: shortfall(10, 0, 0) }];
        let box_stacks = [stack(7, STONE, 100), stack(8, FIBER, 50)];
        let moves = plan(&shorts, &box_stacks).unwrap();
        assert_eq!(moves, vec![Move { id: 7, class: STONE, qty: 1 }, Move { id: 8, class: FIBER, qty: 10 }]);
        // Player already holds 4 fiber: only 6 come from the box.
        assert_eq!(shortfall(10, 4, 0), 6);
        // A box without enough moves nothing at all.
        assert_eq!(plan(&shorts, &[stack(7, STONE, 100), stack(8, FIBER, 9)]), None);
    }

    #[test]
    fn refused_craft_returns_only_what_arrived() {
        assert_eq!(arrived(0, 10, 10), 10);
        assert_eq!(arrived(4, 10, 10), 6, "ARK moved 6 of the 10 asked (inventory full)");
        assert_eq!(arrived(4, 4, 10), 0, "nothing moved: give nothing back, never the crafter's own");
        assert_eq!(arrived(0, 50, 10), 10, "never more than planned");
        assert_eq!(arrived(10, 3, 10), 0);
    }
}

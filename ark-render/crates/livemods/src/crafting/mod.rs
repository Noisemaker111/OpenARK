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
//! reserves, and at least what ARK's own check for every queued craft of that item lacks; see
//! `short_for_next`) and moves exactly that from the other side with ARK's own transfers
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
    pub exact: bool,
    pub qty: i32,
}

/// One entry of the crafting inventory's queue (`ItemCraftQueueEntries`), read for one resource
/// class: the entry's `Quantity`, its item's `UPrimalItem::CraftQueue`, and how much of the class
/// one craft of that item takes (its recipe lines of that class summed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Queued {
    pub id: u64,
    pub quantity: i32,
    pub repair: bool,
    pub item_crafts: i32,
    pub per_craft: i32,
}

/// The craft being asked for, read for one resource class: the item's `CraftQueue`, the crafting
/// inventory's `bConsumeCraftingRepairingRequirementsOnStart` and the item's `bAutoCraftBlueprint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Next {
    pub per_craft: i32,
    pub crafts_queued: i32,
    pub consume_on_start: bool,
    pub auto_craft: bool,
}

/// What crafts already queued still take of one resource class, as
/// `UPrimalInventoryComponent::GetCraftQueueResourceCost(class, nullptr)` counts it (the call the
/// client's craft counts make): the head entry's item has one craft in progress, already paid, and
/// its entry `Quantity` stays 1 while it heads the queue (`AddToCraftQueue` bumps only the item's
/// `CraftQueue` then), so it reserves `CraftQueue - 1`; every later entry reserves its `Quantity`.
/// Repairs are left out (stock prices them by durability).
pub fn queue_cost(queue: &[Queued]) -> i32 {
    queue
        .iter()
        .enumerate()
        .filter(|(_, q)| !q.repair)
        .map(|(i, q)| q.per_craft.saturating_mul(if i == 0 { q.item_crafts - 1 } else { q.quantity }).max(0))
        .fold(0i32, i32::saturating_add)
}

/// How many crafts of `next` ARK's own check for one more pays for:
/// `UPrimalInventoryComponent::ServerCraftItem` calls
/// `UPrimalItem::MeetBlueprintCraftingRequirements(inv, 0, pc, false, false)`, which with no amount
/// override asks for `CraftQueue + 1` crafts, or `max(CraftQueue, 1)` when the inventory consumes
/// on start (the one in progress is paid) and the item is not an auto-craft blueprint.
pub fn crafts_checked(next: &Next) -> i32 {
    if next.consume_on_start && !next.auto_craft { next.crafts_queued.max(1) } else { next.crafts_queued.saturating_add(1) }
}

/// How much more of one resource class the crafting inventory (holding `have`) needs so ARK takes
/// one more craft of `next`: enough for that craft on top of what `queue` still takes (at most one
/// craft's worth), and never less than ARK's own check for it lacks.
pub fn short_for_next(next: &Next, have: i32, queue: &[Queued]) -> i32 {
    if next.per_craft <= 0 {
        return 0;
    }
    let have = have.max(0);
    let with_queue = queue_cost(queue).saturating_add(next.per_craft).saturating_sub(have).min(next.per_craft);
    let ark_check = next.per_craft.saturating_mul(crafts_checked(next)).saturating_sub(have);
    with_queue.max(ark_check).max(0)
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
                Some(m) => {
                    m.qty += take;
                    m.exact |= s.exact;
                }
                None => moves.push(Move { id: st.id, class: s.class, exact: s.exact, qty: take }),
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

    fn first(per_craft: i32) -> Next {
        Next { per_craft, crafts_queued: 0, consume_on_start: true, auto_craft: false }
    }

    /// `n` crafts of another item queued behind one in progress, `per_craft` each.
    fn queued_behind(n: i32, per_craft: i32) -> Vec<Queued> {
        vec![Queued { id: 2, quantity: 1, repair: false, item_crafts: n + 1, per_craft }]
    }

    fn shortfall(need: i32, have: i32, queue: &[Queued]) -> i32 {
        short_for_next(&first(need), have, queue)
    }

    #[test]
    fn station_stock_goes_first() {
        assert_eq!(shortfall(10, 25, &[]), 0);
        assert_eq!(shortfall(10, 4, &[]), 6);
        assert_eq!(shortfall(10, 0, &[]), 10);
    }

    #[test]
    fn queued_crafts_keep_their_share_of_the_station() {
        // 20 fiber in the station, 2 crafts of 10 waiting: the next craft needs all 10 from the player.
        assert_eq!(shortfall(10, 20, &queued_behind(2, 10)), 10);
        assert_eq!(shortfall(10, 25, &queued_behind(2, 10)), 5);
        // Never more than one craft's worth, whatever the queue.
        assert_eq!(shortfall(10, 0, &queued_behind(50, 10)), 10);
        assert_eq!(shortfall(0, 0, &queued_behind(1, 10)), 0);
        // The craft in progress is paid; repairs are not counted.
        assert_eq!(queue_cost(&queued_behind(0, 10)), 0);
        assert_eq!(queue_cost(&[Queued { id: 3, quantity: 4, repair: true, item_crafts: 4, per_craft: 10 }]), 0);
    }

    #[test]
    fn ark_checks_every_queued_craft_of_the_item() {
        let next = |q, consume_on_start, auto_craft| Next { per_craft: 1, crafts_queued: q, consume_on_start, auto_craft };
        assert_eq!(crafts_checked(&next(0, false, false)), 1);
        assert_eq!(crafts_checked(&next(2, false, false)), 3);
        assert_eq!(crafts_checked(&next(0, true, false)), 1);
        assert_eq!(crafts_checked(&next(2, true, false)), 2, "the craft in progress is paid");
        assert_eq!(crafts_checked(&next(2, true, true)), 3);
    }

    #[test]
    fn plan_takes_exactly_the_shortfall_from_matching_stacks_in_order() {
        let shorts = [Short { class: FIBER, exact: false, count: 12 }];
        let stacks = [stack(1, STONE, 50), stack(2, FIBER, 5), stack(3, FIBER, 300)];
        let moves = plan(&shorts, &stacks).unwrap();
        assert_eq!(moves, vec![Move { id: 2, class: FIBER, exact: false, qty: 5 }, Move { id: 3, class: FIBER, exact: false, qty: 7 }]);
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
        assert_eq!(moves, vec![Move { id: 1, class: FIBER, exact: false, qty: 10 }, Move { id: 2, class: FIBER, exact: false, qty: 6 }]);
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
        let shorts = [Short { class: STONE, exact: false, count: shortfall(1, 0, &[]) }, Short { class: FIBER, exact: false, count: shortfall(10, 0, &[]) }];
        let box_stacks = [stack(7, STONE, 100), stack(8, FIBER, 50)];
        let moves = plan(&shorts, &box_stacks).unwrap();
        assert_eq!(moves, vec![Move { id: 7, class: STONE, exact: false, qty: 1 }, Move { id: 8, class: FIBER, exact: false, qty: 10 }]);
        // Player already holds 4 fiber: only 6 come from the box.
        assert_eq!(shortfall(10, 4, &[]), 6);
        // A box without enough moves nothing at all.
        assert_eq!(plan(&shorts, &[stack(7, STONE, 100), stack(8, FIBER, 9)]), None);
    }

    /// ARK's server side of one crafting inventory for one recipe line, as the stock code runs it:
    /// `UPrimalInventoryComponent::ServerCraftItem` checks
    /// `MeetBlueprintCraftingRequirements(inv, 0, pc, false, false)` (stock: have >= per_craft x
    /// (CraftQueue + 1), or x max(CraftQueue, 1) when the inventory consumes on start), then
    /// `AddToCraftQueue` bumps only the item's `CraftQueue` while it heads the queue (the head
    /// entry's `Quantity` stays 1) and `Quantity` on any later entry; a new entry starts crafting
    /// at once (`TickCraftQueue`), consuming one craft's resources when the inventory consumes on start.
    struct Ark {
        have: i32,
        consume_on_start: bool,
        queue: Vec<(u64, i32)>,
        crafts: Vec<(u64, i32)>,
        per_craft: Vec<(u64, i32)>,
    }

    impl Ark {
        fn crafts(&self, id: u64) -> i32 {
            self.crafts.iter().find(|c| c.0 == id).map_or(0, |c| c.1)
        }
        fn per_craft(&self, id: u64) -> i32 {
            self.per_craft.iter().find(|c| c.0 == id).map_or(0, |c| c.1)
        }
        fn next(&self, id: u64) -> Next {
            Next { per_craft: self.per_craft(id), crafts_queued: self.crafts(id), consume_on_start: self.consume_on_start, auto_craft: false }
        }
        fn queued(&self) -> Vec<Queued> {
            self.queue
                .iter()
                .map(|&(id, quantity)| Queued { id, quantity, repair: false, item_crafts: self.crafts(id), per_craft: self.per_craft(id) })
                .collect()
        }
        /// One `ServerCraftItem` for `id`: whether ARK took it.
        fn craft(&mut self, id: u64) -> bool {
            let q = self.crafts(id);
            let crafts = if self.consume_on_start { q.max(1) } else { q + 1 };
            if self.have < self.per_craft(id) * crafts {
                return false;
            }
            match self.queue.iter().position(|e| e.0 == id) {
                Some(0) => {}
                Some(i) => self.queue[i].1 += 1,
                None => {
                    let starts = self.queue.is_empty();
                    self.queue.push((id, 1));
                    if starts && self.consume_on_start {
                        self.have -= self.per_craft(id);
                    }
                }
            }
            match self.crafts.iter_mut().find(|c| c.0 == id) {
                Some(c) => c.1 += 1,
                None => self.crafts.push((id, 1)),
            }
            true
        }
    }

    /// Jon, Dec 20: "craft X" with the resources in an open box only made two. Every craft request
    /// moves what ARK's check for it lacks, so five in a row all queue.
    #[test]
    fn five_crafts_in_a_row_all_queue() {
        const ARROW: u64 = 7;
        for consume_on_start in [false, true] {
            let mut ark = Ark { have: 0, consume_on_start, queue: vec![], crafts: vec![], per_craft: vec![(ARROW, 1)] };
            let mut moved = 0;
            for n in 1..=5 {
                let short = short_for_next(&ark.next(ARROW), ark.have, &ark.queued());
                ark.have += short;
                moved += short;
                assert!(ark.craft(ARROW), "craft {n} refused (consume_on_start {consume_on_start}, moved {short})");
            }
            assert_eq!(ark.crafts(ARROW), 5);
            assert!(moved <= 5, "never more than the five crafts' worth (moved {moved})");
        }
    }

    /// Crafts of another item already queued keep their share; the head entry's reservation is its
    /// item's `CraftQueue` less the craft in progress (`GetCraftQueueResourceCost`).
    #[test]
    fn other_queued_items_keep_their_share() {
        const CEILING: u64 = 1;
        const WALL: u64 = 2;
        let mut ark = Ark { have: 0, consume_on_start: true, queue: vec![], crafts: vec![], per_craft: vec![(CEILING, 60), (WALL, 35)] };
        for _ in 0..3 {
            let short = short_for_next(&ark.next(CEILING), ark.have, &ark.queued());
            ark.have += short;
            assert!(ark.craft(CEILING));
        }
        // Ceiling 1 is crafting (consumed); ceilings 2 and 3 still need their 120 stone.
        assert_eq!(ark.have, 120);
        for n in 1..=3 {
            let short = short_for_next(&ark.next(WALL), ark.have, &ark.queued());
            ark.have += short;
            assert!(ark.craft(WALL), "wall {n}");
            assert_eq!(ark.have, 120 + 35 * n, "wall {n} brings its own stone, the ceilings keep theirs");
        }
    }

    #[test]
    fn refused_craft_returns_only_what_arrived() {
        assert_eq!(arrived(0, 10, 10), 10);
        assert_eq!(arrived(4, 10, 10), 6, "ARK moved 6 of the 10 asked (inventory full)");
        assert_eq!(arrived(4, 4, 10), 0, "nothing moved: give nothing back, never the crafter's own");
        assert_eq!(arrived(0, 50, 10), 10, "never more than planned");
        assert_eq!(arrived(10, 3, 10), 0);
    }

    #[test]
    fn box_without_enough_moves_nothing_and_batch_stops_cleanly() {
        const ARROW: u64 = 7;
        // Two-resource recipe where player holds part of one resource, box is short on that one: nothing moves.
        let shorts = [Short { class: STONE, exact: false, count: shortfall(1, 0, &[]) }, Short { class: FIBER, exact: false, count: shortfall(10, 6, &[]) }];
        assert_eq!(plan(&shorts, &[stack(1, STONE, 100), stack(2, FIBER, 3)]), None);

        // Box holds enough for 2 crafts out of 5 requested: crafts 1-2 queue, 3-5 move nothing and leave counts exact.
        let mut ark = Ark { have: 0, consume_on_start: true, queue: vec![], crafts: vec![], per_craft: vec![(ARROW, 10)] };
        let mut box_stock = 25;
        let mut moved = 0;
        let mut queued = 0;
        for _ in 0..5 {
            let need = short_for_next(&ark.next(ARROW), ark.have, &ark.queued());
            let shorts = [Short { class: FIBER, exact: false, count: need }];
            if let Some(moves) = plan(&shorts, &[stack(1, FIBER, box_stock)]) {
                let take: i32 = moves.iter().map(|m| m.qty).sum();
                box_stock -= take;
                ark.have += take;
                moved += take;
                assert!(ark.craft(ARROW));
                queued += 1;
            }
        }
        assert_eq!(queued, 2);
        assert_eq!(ark.crafts(ARROW), 2);
        assert_eq!(moved, 20);
        assert_eq!(box_stock, 5, "leftover stays untouched in the box");
    }
}

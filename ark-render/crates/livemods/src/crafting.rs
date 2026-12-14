//! Crafting stations also use the crafter's own resources (Jon, Dec 13): a smithy, fabricator,
//! forge or any S+ station (731604991 stations are Blueprint subclasses of the same native
//! `UPrimalInventoryComponent` crafting) counts the station's resources first, then the
//! inventory of the player who asked for the craft.
//!
//! The server half wraps `AShooterPlayerController::ServerCraftItem` (every station craft request
//! the client sends, "craft X" sends one per item). Before ARK's own checks run it works out what
//! the station is missing for one more craft (station stock minus what its queue already reserves)
//! and moves exactly that from the crafter with ARK's own `ServerTransferToRemoteInventory`, the
//! same thing as dragging the resource over by hand. ARK then checks engrams, levels and resources
//! and consumes them unchanged, for queued crafts too. A craft ARK still refuses gets the moved
//! resources moved straight back, so a refused craft never leaves anything behind.
//!
//! The client half (`ark-render/src/crafting`) shows the same combined counts on our servers.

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
pub use live::tick;

#[cfg(target_os = "linux")]
mod live {
    use super::{Move, Short, Stack, accepted, plan, shortfall, stack_matches};
    use crate::players;
    use crate::rpc::{self, RetryInstall, Wrapped};
    use ark_server_abi::inventory as inv;
    use ark_server_abi::reflect;
    use ark_server_abi::world::{find_function, find_shooter_class};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    static ORIG_CRAFT: AtomicUsize = AtomicUsize::new(0);
    /// `ServerCraftItem`'s `UFunction*` and its `(inventoryComp, itemID)` parameter offsets.
    static LAYOUT: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
    static INSTALL: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());
    static ASSISTED: AtomicU64 = AtomicU64::new(0);
    static MOVED_ITEMS: AtomicU64 = AtomicU64::new(0);
    static ROLLED_BACK: AtomicU64 = AtomicU64::new(0);

    pub fn tick() {
        INSTALL.lock().unwrap_or_else(|e| e.into_inner()).try_step(install);
    }

    fn install() -> bool {
        if !inv::natives_ok() {
            eprintln!("livemods: crafting: inventory functions differ from this server build; off");
            return true;
        }
        let cls = find_shooter_class("ShooterPlayerController");
        if cls == 0 {
            return false;
        }
        let f = find_function(cls, "ServerCraftItem");
        let params = inv::ufunction_params(f);
        let at = |name: &str| params.iter().find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1);
        let (Some(station), Some(item)) = (at("inventoryComp"), at("itemID")) else {
            eprintln!("livemods: crafting: ServerCraftItem params {params:?} unexpected; off");
            return true;
        };
        *LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = Some((f, station, item));
        match rpc::wrap("ShooterPlayerController", "ServerCraftItem", "CRAFTING_ServerCraftItem", w_craft, &ORIG_CRAFT) {
            Wrapped::Ok => eprintln!("livemods: crafting: stations also use the crafter's inventory (params {params:?})"),
            Wrapped::NoClass => return false,
            Wrapped::Failed(why) => eprintln!("livemods: crafting: {why}; off"),
        }
        true
    }

    extern "C" fn w_craft(this: usize, stack: usize, result: usize) {
        let layout = *LAYOUT.lock().unwrap_or_else(|e| e.into_inner());
        let pending = layout
            .and_then(|(f, station, item)| inv::rpc_locals(stack, f).map(|l| (inv::param::<usize>(l, station), inv::param::<u64>(l, item))))
            .and_then(|(station, id)| prepare(this, station, id));
        rpc::call_orig(&ORIG_CRAFT, this, stack, result);
        if let Some(p) = pending {
            finish(this, p);
        }
    }

    struct Pending {
        station: usize,
        item: usize,
        moved: Vec<Move>,
        queue: i32,
        crafts: i32,
        stock: Vec<(usize, i32)>,
    }

    fn crafter_inventory(pc: usize) -> usize {
        let survivor = ark_server_abi::survivor::survivor(pc).map_or(0, ark_modkit::Survivor::ptr);
        reflect::get::<usize>(survivor, "MyInventoryComponent").filter(|&i| inv::valid(i)).unwrap_or(0)
    }

    /// What crafts already queued in the station will take of `class` (ARK's `GetCraftQueueResourceCost`).
    fn reserved(station: usize, class: usize) -> i32 {
        let mut sum = 0i32;
        for (id, qty, repair) in inv::craft_queue(station) {
            let it = inv::find_item(station, id);
            if repair || it == 0 || qty <= 0 {
                continue;
            }
            for (i, (c, _)) in inv::recipe(it).into_iter().enumerate() {
                if c == class {
                    sum = sum.saturating_add(inv::crafting_requirement(it, i).saturating_mul(qty));
                }
            }
        }
        sum
    }

    fn prepare(pc: usize, station: usize, id: u64) -> Option<Pending> {
        if !inv::valid(pc) || !inv::valid(station) || id == 0 {
            return None;
        }
        let mine = crafter_inventory(pc);
        if mine == 0 || mine == station {
            return None;
        }
        let item = inv::find_item(station, id);
        if item == 0 {
            return None;
        }
        let shorts: Vec<Short> = inv::recipe(item)
            .into_iter()
            .enumerate()
            .filter(|(_, (c, _))| *c != 0)
            .map(|(i, (class, exact))| {
                let need = inv::crafting_requirement(item, i);
                let have = if need > 0 { inv::crafting_stock(station, class, exact) } else { 0 };
                let count = if need > 0 { shortfall(need, have, reserved(station, class)) } else { 0 };
                Short { class, exact, count }
            })
            .filter(|s| s.count > 0)
            .collect();
        if shorts.is_empty() {
            return None;
        }
        let stacks: Vec<Stack> = inv::items(mine)
            .into_iter()
            .filter(|&it| inv::is_resource(it))
            .map(|it| Stack { id: inv::item_id(it), chain: inv::class_chain(it), qty: inv::quantity(it) })
            .filter(|s| s.id != 0 && s.qty > 0)
            .collect();
        let moves = plan(&shorts, &stacks)?;
        let queue = inv::craft_queue(station).len() as i32;
        let crafts = inv::crafts_queued(item);
        for m in &moves {
            inv::transfer_to_remote(pc, station, m.id, m.qty);
        }
        let stock: Vec<(usize, i32)> = moves.iter().map(|m| (m.class, inv::crafting_stock(station, m.class, false))).collect();
        let moved: u64 = moves.iter().map(|m| m.qty.max(0) as u64).sum();
        let n = ASSISTED.fetch_add(1, Ordering::Relaxed) + 1;
        let total = MOVED_ITEMS.fetch_add(moved, Ordering::Relaxed) + moved;
        eprintln!(
            "livemods: crafting: {} at {} for {}: moved {} (assisted {n}, moved {total} items)",
            players::name(players::Player { state: reflect::get::<usize>(pc, "PlayerState").unwrap_or(0), pc }),
            reflect::class_name(reflect::get::<usize>(station, "Owner").unwrap_or(0)),
            reflect::class_name(item),
            moves.iter().map(|m| format!("{}x{}", reflect::obj_name(m.class), m.qty)).collect::<Vec<_>>().join(" ")
        );
        Some(Pending { station, item, moved: moves, queue, crafts, stock })
    }

    fn finish(pc: usize, p: Pending) {
        if !inv::valid(p.station) {
            return;
        }
        let consumed = p.stock.iter().any(|&(c, before)| inv::crafting_stock(p.station, c, false) < before);
        let crafts = if inv::valid(p.item) { inv::crafts_queued(p.item) } else { p.crafts };
        if accepted(p.queue, inv::craft_queue(p.station).len() as i32, p.crafts, crafts, consumed) {
            return;
        }
        // ARK refused the craft: give back what was moved for it.
        for m in &p.moved {
            let mut left = m.qty;
            for it in inv::items(p.station) {
                if left <= 0 {
                    break;
                }
                if !inv::is_resource(it) || !stack_matches(&inv::class_chain(it), m.class, false) {
                    continue;
                }
                let take = left.min(inv::quantity(it));
                if take > 0 && inv::transfer_from_remote(pc, p.station, inv::item_id(it), take) {
                    left -= take;
                }
            }
        }
        let n = ROLLED_BACK.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!("livemods: crafting: craft of {} refused; moved resources returned ({n} so far)", reflect::class_name(p.item));
    }
}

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
}

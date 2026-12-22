//! The game-thread half of crafting from both sides: wraps ARK's craft, open and close RPCs.
use super::open::{OpenTable, source_for_own_craft};
use super::{Direction, Move, Next, Queued, Short, Stack, accepted, arrived, plan, short_for_next, stack_matches};
use crate::players;
use crate::rpc::{self, RetryInstall, Wrapped};
use ark_server_abi::inventory as inv;
use ark_server_abi::reflect;
use ark_server_abi::world::{find_function, find_shooter_class};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static ORIG_CRAFT: AtomicUsize = AtomicUsize::new(0);
static ORIG_OPEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_CLOSE: AtomicUsize = AtomicUsize::new(0);
/// `(UFunction*, first param offset, second param offset)` of each wrapped RPC.
static CRAFT: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
static OPEN: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
static CLOSE: Mutex<Option<(usize, usize, usize)>> = Mutex::new(None);
static OPEN_TABLE: Mutex<OpenTable> = Mutex::new(OpenTable::new());
static INSTALL: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());
static TRACK: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());
static ASSISTED: AtomicU64 = AtomicU64::new(0);
static MOVED_ITEMS: AtomicU64 = AtomicU64::new(0);
static ROLLED_BACK: AtomicU64 = AtomicU64::new(0);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn tick() {
    lock(&INSTALL).try_step(install);
    lock(&TRACK).try_step(install_tracking);
}

/// `(UFunction*, offset of param 0, offset of param 1)` for `func`, the params found by name.
fn layout(cls: usize, func: &str, names: [&str; 2]) -> Option<(usize, usize, usize)> {
    let f = find_function(cls, func);
    let params = inv::ufunction_params(f);
    let at = |name: &str| params.iter().find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1);
    eprintln!("livemods: crafting: {func} params {params:?}");
    (f != 0).then_some((f, at(names[0])?, at(names[1])?))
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
    let Some(craft) = layout(cls, "ServerCraftItem", ["inventoryComp", "itemID"]) else {
        eprintln!("livemods: crafting: ServerCraftItem params unexpected; off");
        return true;
    };
    *lock(&CRAFT) = Some(craft);
    match rpc::wrap("ShooterPlayerController", "ServerCraftItem", "CRAFTING_ServerCraftItem", w_craft, &ORIG_CRAFT) {
        Wrapped::Ok => eprintln!("livemods: crafting: stations also use the crafter's inventory"),
        Wrapped::NoClass => return false,
        Wrapped::Failed(why) => eprintln!("livemods: crafting: {why}; off"),
    }
    true
}

/// Watches containers opening and closing so own-inventory crafts can use the open one. Retried
/// (another feature may wrap the same RPC first); until it installs, own crafts stay own-only.
fn install_tracking() -> bool {
    if !inv::natives_ok() {
        return true;
    }
    let cls = find_shooter_class("ShooterPlayerController");
    if cls == 0 {
        return false;
    }
    let (Some(open), Some(close)) = (
        layout(cls, "ServerRequestActorItems", ["forInventory", "bInventoryItems"]),
        layout(cls, "ServerActorCloseRemoteInventory", ["inventoryComp", "inventoryComp"]),
    ) else {
        eprintln!("livemods: crafting: open/close RPCs unexpected; own-inventory crafts stay own-only");
        return true;
    };
    *lock(&CLOSE) = Some(close);
    // Close first: an open container must never be tracked without seeing it close.
    // Carry skin_wardrobe's pre-shared-key registry name so upgrading from an older livemods build
    // wraps ServerRequestActorItems on pass 1 instead of stalling behind RetryInstall.
    for (func, key, legacy, w, orig) in [
        ("ServerActorCloseRemoteInventory", "CRAFTING_ServerActorCloseRemoteInventory", &[][..], w_close as rpc::Thunk, &ORIG_CLOSE),
        (
            "ServerRequestActorItems",
            "CRAFTING_ServerRequestActorItems",
            &["WARDROBE_ServerRequestActorItems"][..],
            w_open as rpc::Thunk,
            &ORIG_OPEN,
        ),
    ] {
        match rpc::wrap_with_legacy("ShooterPlayerController", func, key, legacy, w, orig) {
            Wrapped::Ok => {}
            Wrapped::NoClass => return false,
            Wrapped::Failed(why) => {
                eprintln!("livemods: crafting: open containers not tracked yet ({why})");
                return false;
            }
        }
    }
    *lock(&OPEN) = Some(open);
    eprintln!("livemods: crafting: own-inventory crafts also use the open container");
    true
}

fn crafter_inventory(pc: usize) -> usize {
    let survivor = ark_server_abi::survivor::survivor(pc).map_or(0, ark_modkit::Survivor::ptr);
    reflect::get::<usize>(survivor, "MyInventoryComponent").filter(|&i| inv::valid(i)).unwrap_or(0)
}

extern "C" fn w_open(this: usize, stack: usize, result: usize) {
    let args = lock(&OPEN).and_then(|(f, a, b)| inv::rpc_locals(stack, f).map(|l| (inv::param::<usize>(l, a), inv::param::<u8>(l, b) != 0)));
    rpc::call_orig(&ORIG_OPEN, this, stack, result);
    if let Some((target, items)) = args {
        let mine = crafter_inventory(this);
        let mut t = lock(&OPEN_TABLE);
        t.prune(inv::valid);
        t.opened(this, target, mine, items);
    }
}

extern "C" fn w_close(this: usize, stack: usize, result: usize) {
    let target = lock(&CLOSE).and_then(|(f, a, _)| inv::rpc_locals(stack, f).map(|l| inv::param::<usize>(l, a)));
    rpc::call_orig(&ORIG_CLOSE, this, stack, result);
    lock(&OPEN_TABLE).closed(this, target.unwrap_or(0));
}

/// The container `pc` has open that their own-inventory craft may use (see `open`).
pub fn open_source(pc: usize, mine: usize) -> Option<usize> {
    let open = lock(&OPEN).and(lock(&OPEN_TABLE).get(pc));
    source_for_own_craft(open, mine, inv::valid, |c| inv::allow_viewing(c, pc))
}

extern "C" fn w_craft(this: usize, stack: usize, result: usize) {
    let craft = *lock(&CRAFT);
    let pending = craft
        .and_then(|(f, station, item)| inv::rpc_locals(stack, f).map(|l| (inv::param::<usize>(l, station), inv::param::<u64>(l, item))))
        .and_then(|(target, id)| prepare(this, target, id));
    rpc::call_orig(&ORIG_CRAFT, this, stack, result);
    if let Some(p) = pending {
        finish(this, p);
    }
}

struct Pending {
    dir: Direction,
    /// The inventory crafting (`target`) and the one resources come from (`source`).
    target: usize,
    source: usize,
    item: usize,
    /// What arrived in `target` per moved resource class: `(class, exact, qty)`.
    arrived: Vec<(usize, bool, i32)>,
    queue: i32,
    crafts: i32,
    stock: Vec<(usize, bool, i32)>,
}

/// `target`'s craft queue read for `class` (entries whose item is gone are skipped, as
/// `GetCraftQueueResourceCost` skips them).
fn queue_for(target: usize, class: usize) -> Vec<Queued> {
    inv::craft_queue(target)
        .into_iter()
        .filter_map(|(id, quantity, repair)| {
            let it = inv::find_item(target, id);
            (it != 0).then(|| Queued {
                id,
                quantity,
                repair,
                item_crafts: inv::crafts_queued(it),
                per_craft: inv::recipe(it)
                    .into_iter()
                    .enumerate()
                    .filter(|(_, (c, _))| *c == class)
                    .map(|(i, _)| inv::crafting_requirement(it, i))
                    .fold(0i32, i32::saturating_add),
            })
        })
        .collect()
}

/// ARK's own transfer of `qty` of stack `id` for this craft direction (`back`: the reverse, for a refused craft).
fn transfer(pc: usize, dir: Direction, container: usize, id: u64, qty: i32, back: bool) -> bool {
    match (dir, back) {
        (Direction::PlayerToStation, false) | (Direction::ContainerToPlayer, true) => inv::transfer_to_remote(pc, container, id, qty),
        (Direction::PlayerToStation, true) | (Direction::ContainerToPlayer, false) => inv::transfer_from_remote(pc, container, id, qty),
    }
}

fn prepare(pc: usize, target: usize, id: u64) -> Option<Pending> {
    if !inv::valid(pc) || !inv::valid(target) || id == 0 {
        return None;
    }
    let mine = crafter_inventory(pc);
    let open = if target == mine && mine != 0 { open_source(pc, mine) } else { None };
    let dir = Direction::for_craft(target, mine, open)?;
    // `container` is the inventory that isn't the player's, the one ARK's transfers name.
    let (source, container) = match dir {
        Direction::PlayerToStation => (mine, target),
        Direction::ContainerToPlayer => (open?, open?),
    };
    let item = inv::find_item(target, id);
    if item == 0 {
        return None;
    }
    let consume_on_start = reflect::get_bool(target, "bConsumeCraftingRepairingRequirementsOnStart").unwrap_or(false);
    let auto_craft = reflect::get_bool(item, "bAutoCraftBlueprint").unwrap_or(false);
    let crafts_queued = inv::crafts_queued(item);
    let shorts: Vec<Short> = inv::recipe(item)
        .into_iter()
        .enumerate()
        .filter(|(_, (c, _))| *c != 0)
        .map(|(i, (class, exact))| {
            let per_craft = inv::crafting_requirement(item, i);
            let count = if per_craft > 0 {
                let next = Next { per_craft, crafts_queued, consume_on_start, auto_craft };
                short_for_next(&next, inv::crafting_stock(target, class, exact), &queue_for(target, class))
            } else {
                0
            };
            Short { class, exact, count }
        })
        .filter(|s| s.count > 0)
        .collect();
    if shorts.is_empty() {
        return None;
    }
    let stacks: Vec<Stack> = inv::items(source)
        .into_iter()
        .filter(|&it| inv::is_resource(it))
        .map(|it| Stack { id: inv::item_id(it), chain: inv::class_chain(it), qty: inv::quantity(it) })
        .filter(|s| s.id != 0 && s.qty > 0)
        .collect();
    let moves: Vec<Move> = plan(&shorts, &stacks)?;
    let queue = inv::craft_queue(target).len() as i32;
    let crafts = inv::crafts_queued(item);
    let mut classes: Vec<usize> = moves.iter().map(|m| m.class).collect();
    classes.sort_unstable();
    classes.dedup();
    let class_flags: Vec<(usize, bool)> = classes.into_iter().map(|c| (c, moves.iter().any(|m| m.class == c && m.exact))).collect();
    let before: Vec<(usize, bool, i32)> = class_flags.iter().map(|&(c, exact)| (c, exact, inv::crafting_stock(target, c, exact))).collect();
    for m in &moves {
        transfer(pc, dir, container, m.id, m.qty, false);
    }
    let stock: Vec<(usize, bool, i32)> = class_flags.iter().map(|&(c, exact)| (c, exact, inv::crafting_stock(target, c, exact))).collect();
    let arrived: Vec<(usize, bool, i32)> = before
        .iter()
        .zip(&stock)
        .map(|(&(c, exact, b), &(_, _, a))| (c, exact, arrived(b, a, moves.iter().filter(|m| m.class == c).map(|m| m.qty).sum())))
        .collect();
    let moved: u64 = arrived.iter().map(|a| a.2.max(0) as u64).sum();
    let n = ASSISTED.fetch_add(1, Ordering::Relaxed) + 1;
    let total = MOVED_ITEMS.fetch_add(moved, Ordering::Relaxed) + moved;
    eprintln!(
        "livemods: crafting: {} crafts {} in {} with {} from {}: moved {} (assisted {n}, moved {total} items)",
        players::name(players::Player { state: reflect::get::<usize>(pc, "PlayerState").unwrap_or(0), pc }),
        reflect::class_name(item),
        reflect::class_name(inv::owner(target)),
        dir.label(),
        reflect::class_name(inv::owner(source)),
        moves.iter().map(|m| format!("{}x{}", reflect::obj_name(m.class), m.qty)).collect::<Vec<_>>().join(" ")
    );
    Some(Pending { dir, target, source, item, arrived, queue, crafts, stock })
}

fn finish(pc: usize, p: Pending) {
    if !inv::valid(p.target) || !inv::valid(p.source) {
        return;
    }
    let consumed = p.stock.iter().any(|&(c, exact, before)| inv::crafting_stock(p.target, c, exact) < before);
    let crafts = if inv::valid(p.item) { inv::crafts_queued(p.item) } else { p.crafts };
    if accepted(p.queue, inv::craft_queue(p.target).len() as i32, p.crafts, crafts, consumed) {
        return;
    }
    // ARK refused the craft: give back exactly what arrived for it, counting only what actually left.
    let container = match p.dir {
        Direction::PlayerToStation => p.target,
        Direction::ContainerToPlayer => p.source,
    };
    let mut unreturned = 0i32;
    for &(class, exact, qty) in &p.arrived {
        let mut left = qty;
        for it in inv::items(p.target) {
            if left <= 0 {
                break;
            }
            if !inv::is_resource(it) || !stack_matches(&inv::class_chain(it), class, exact) {
                continue;
            }
            let id = inv::item_id(it);
            let before_qty = inv::quantity(it);
            let take = left.min(before_qty);
            if take > 0 && transfer(pc, p.dir, container, id, take, true) {
                let after_qty = match inv::find_item(p.target, id) {
                    0 => 0,
                    cur => inv::quantity(cur),
                };
                left -= (before_qty - after_qty).max(0);
            }
        }
        unreturned = unreturned.saturating_add(left.max(0));
    }
    let n = ROLLED_BACK.fetch_add(1, Ordering::Relaxed) + 1;
    if unreturned == 0 {
        eprintln!("livemods: crafting: craft of {} refused; moved resources returned ({n} so far)", reflect::class_name(p.item));
    } else {
        eprintln!(
            "livemods: crafting: craft of {} refused; {unreturned} moved item(s) stayed in target ({n} so far)",
            reflect::class_name(p.item)
        );
    }
}

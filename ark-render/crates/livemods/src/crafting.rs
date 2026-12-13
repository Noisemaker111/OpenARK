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
    use super::{Move, Short, Stack, accepted, plan, shortfall};
    use crate::players;
    use crate::rpc::{self, RetryInstall, Wrapped};
    use ark_server_abi::offsets::{
        FRAME_LOCALS, FRAME_NODE, OBJ_CLASS, PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY,
        PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY_PROLOGUE, PROP_LINK_NEXT, PROP_OFFSET, SERVER_TRANSFER_FROM_REMOTE_INV_IMPL,
        SERVER_TRANSFER_FROM_REMOTE_INV_IMPL_PROLOGUE, SERVER_TRANSFER_TO_REMOTE_INV_IMPL,
        SERVER_TRANSFER_TO_REMOTE_INV_IMPL_PROLOGUE, SLOT_PROCESS_EVENT, STRUCT_PROPERTY_LINK, STRUCT_SUPER, prologue_ok,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::is_valid_uobj;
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
        let mut inst = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
        inst.try_step(install);
    }

    fn install() -> bool {
        let natives = unsafe {
            prologue_ok(PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY, PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY_PROLOGUE)
                && prologue_ok(SERVER_TRANSFER_TO_REMOTE_INV_IMPL, SERVER_TRANSFER_TO_REMOTE_INV_IMPL_PROLOGUE)
                && prologue_ok(SERVER_TRANSFER_FROM_REMOTE_INV_IMPL, SERVER_TRANSFER_FROM_REMOTE_INV_IMPL_PROLOGUE)
        };
        if !natives {
            eprintln!("livemods: crafting: inventory functions differ from this server build; off");
            return true;
        }
        let cls = find_shooter_class("ShooterPlayerController");
        if cls == 0 {
            return false;
        }
        let f = find_function(cls, "ServerCraftItem");
        let params = params(f);
        let inv = params.iter().find(|p| p.0.eq_ignore_ascii_case("inventoryComp")).map(|p| p.1);
        let item = params.iter().find(|p| p.0.eq_ignore_ascii_case("itemID")).map(|p| p.1);
        let (Some(inv), Some(item)) = (inv, item) else {
            eprintln!("livemods: crafting: ServerCraftItem params {params:?} unexpected; off");
            return true;
        };
        *LAYOUT.lock().unwrap_or_else(|e| e.into_inner()) = Some((f, inv, item));
        match rpc::wrap("ShooterPlayerController", "ServerCraftItem", "CRAFTING_ServerCraftItem", w_craft, &ORIG_CRAFT) {
            Wrapped::Ok => eprintln!("livemods: crafting: stations also use the crafter's inventory (params {params:?})"),
            Wrapped::NoClass => return false,
            Wrapped::Failed(why) => eprintln!("livemods: crafting: {why}; off"),
        }
        true
    }

    /// `(name, offset)` of each parameter of a `UFunction`.
    fn params(func: usize) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        if func < 0x10000 {
            return out;
        }
        let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
        while p >= 0x10000 && out.len() < 32 {
            let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
            out.push((reflect::obj_name(p), off.max(0) as usize));
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        out
    }

    extern "C" fn w_craft(this: usize, stack: usize, result: usize) {
        let layout = *LAYOUT.lock().unwrap_or_else(|e| e.into_inner());
        let args = match layout {
            Some((f, inv_off, item_off)) if stack != 0 && unsafe { *((stack + FRAME_NODE) as *const usize) } == f => {
                let locals = unsafe { *((stack + FRAME_LOCALS) as *const usize) };
                (locals != 0).then(|| unsafe { (*((locals + inv_off) as *const usize), *((locals + item_off) as *const u64)) })
            }
            _ => None,
        };
        let pending = args.and_then(|(station, id)| prepare(this, station, id));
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

    fn valid(o: usize) -> bool {
        unsafe { is_valid_uobj(o) }
    }

    fn crafter_inventory(pc: usize) -> usize {
        let (survivor, _) = players::resolve_survivor(pc);
        reflect::get::<usize>(survivor, "MyInventoryComponent").filter(|&i| valid(i)).unwrap_or(0)
    }

    /// The pointers in an inventory's `InventoryItems`.
    fn items(inv: usize) -> Vec<usize> {
        let Some(off) = reflect::offset(inv, "InventoryItems") else { return Vec::new() };
        let data = unsafe { *((inv + off) as *const *const usize) };
        let num = unsafe { *((inv + off + 8) as *const i32) };
        if data.is_null() || !(0..=4096).contains(&num) {
            return Vec::new();
        }
        (0..num as usize).map(|i| unsafe { *data.add(i) }).filter(|&it| valid(it)).collect()
    }

    fn item_id(item: usize) -> u64 {
        reflect::get::<u64>(item, "ItemID").unwrap_or(0)
    }

    fn find_item(inv: usize, id: u64) -> usize {
        items(inv).into_iter().find(|&it| item_id(it) == id).unwrap_or(0)
    }

    fn chain(obj: usize) -> Vec<usize> {
        reflect::class_chain(unsafe { *((obj + OBJ_CLASS) as *const usize) })
    }

    /// A resource stack that may be moved: not a blueprint, engram or equipped item.
    fn is_resource(item: usize) -> bool {
        !reflect::get_bool(item, "bIsBlueprint").unwrap_or(true)
            && !reflect::get_bool(item, "bIsEngram").unwrap_or(true)
            && !reflect::get_bool(item, "bEquippedItem").unwrap_or(true)
    }

    /// `(resource class, exact)` per recipe line, in `BaseCraftingResourceRequirements` order.
    fn recipe(item: usize) -> Vec<(usize, bool)> {
        let Some((off, size, ustruct)) = reflect::struct_array_info(item, "BaseCraftingResourceRequirements") else {
            return Vec::new();
        };
        let cls_off = reflect::struct_field_offset(ustruct, "ResourceItemType").unwrap_or(8);
        let exact = reflect::struct_bool_spec(ustruct, "bCraftingRequireExactResourceType");
        let data = unsafe { *((item + off) as *const usize) };
        let num = unsafe { *((item + off + 8) as *const i32) };
        if data == 0 || !(0..=64).contains(&num) {
            return Vec::new();
        }
        (0..num as usize)
            .map(|i| {
                let e = data + i * size;
                let cls = unsafe { *((e + cls_off) as *const usize) };
                let ex = exact.is_some_and(|(o, m)| unsafe { *((e + o) as *const u8) } & m != 0);
                (cls, ex)
            })
            .collect()
    }

    /// `UPrimalItem::GetCraftingResourceRequirement(index)`: how many of recipe line `index` one craft takes.
    fn requirement(item: usize, index: usize) -> i32 {
        let mut cls = unsafe { *((item + OBJ_CLASS) as *const usize) };
        let mut f = 0;
        for _ in 0..32 {
            if cls < 0x10000 {
                break;
            }
            f = find_function(cls, "GetCraftingResourceRequirement");
            if f != 0 {
                break;
            }
            cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
        }
        let ps = params(f);
        let (Some(arg), Some(ret)) = (
            ps.iter().find(|p| p.0 != "ReturnValue").map(|p| p.1),
            ps.iter().find(|p| p.0 == "ReturnValue").map(|p| p.1),
        ) else {
            return 0;
        };
        let mut buf = [0u8; 32];
        if arg + 4 > buf.len() || ret + 4 > buf.len() {
            return 0;
        }
        buf[arg..arg + 4].copy_from_slice(&(index as i32).to_le_bytes());
        unsafe {
            let vt = *(item as *const *const usize);
            let process: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
            process(item, f, buf.as_mut_ptr() as usize);
        }
        i32::from_le_bytes(buf[ret..ret + 4].try_into().unwrap_or([0; 4]))
    }

    /// The count `MeetBlueprintCraftingRequirements` sees for one resource class.
    fn stock(inv: usize, class: usize, exact: bool) -> i32 {
        type F = extern "C" fn(usize, usize, usize, u32, u32, u32, u32) -> i32;
        let f: F = unsafe { std::mem::transmute(PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY) };
        f(inv, class, 0, 1, 1, u32::from(exact), 0)
    }

    fn queue_entries(station: usize) -> Vec<(u64, i32, bool)> {
        let Some((off, size, ustruct)) = reflect::struct_array_info(station, "ItemCraftQueueEntries") else {
            return Vec::new();
        };
        let id_off = reflect::struct_field_offset(ustruct, "ItemID").unwrap_or(0);
        let qty_off = reflect::struct_field_offset(ustruct, "Quantity").unwrap_or(8);
        let repair = reflect::struct_bool_spec(ustruct, "bIsRepair");
        let data = unsafe { *((station + off) as *const usize) };
        let num = unsafe { *((station + off + 8) as *const i32) };
        if data == 0 || !(0..=1024).contains(&num) {
            return Vec::new();
        }
        (0..num as usize)
            .map(|i| {
                let e = data + i * size;
                let is_repair = repair.is_some_and(|(o, m)| unsafe { *((e + o) as *const u8) } & m != 0);
                unsafe { (*((e + id_off) as *const u64), *((e + qty_off) as *const i32), is_repair) }
            })
            .collect()
    }

    /// What crafts already queued in the station will take of `class` (ARK's `GetCraftQueueResourceCost`).
    fn reserved(station: usize, class: usize) -> i32 {
        let mut sum = 0i32;
        for (id, qty, repair) in queue_entries(station) {
            let it = find_item(station, id);
            if repair || it == 0 || qty <= 0 {
                continue;
            }
            for (i, (c, _)) in recipe(it).into_iter().enumerate() {
                if c == class {
                    sum = sum.saturating_add(requirement(it, i).saturating_mul(qty));
                }
            }
        }
        sum
    }

    fn crafts(item: usize) -> i32 {
        reflect::get::<u16>(item, "CraftQueue").map_or(0, i32::from)
    }

    fn transfer_to(pc: usize, station: usize, id: u64, qty: i32) {
        type F = extern "C" fn(usize, usize, u64, u32, i32);
        let f: F = unsafe { std::mem::transmute(SERVER_TRANSFER_TO_REMOTE_INV_IMPL) };
        f(pc, station, id, 0, qty);
    }

    fn transfer_from(pc: usize, station: usize, id: u64, qty: i32) {
        type F = extern "C" fn(usize, usize, u64, i32, i32, u32);
        let f: F = unsafe { std::mem::transmute(SERVER_TRANSFER_FROM_REMOTE_INV_IMPL) };
        f(pc, station, id, qty, -1, 0);
    }

    fn prepare(pc: usize, station: usize, id: u64) -> Option<Pending> {
        if !valid(pc) || !valid(station) || id == 0 {
            return None;
        }
        let mine = crafter_inventory(pc);
        if mine == 0 || mine == station {
            return None;
        }
        let item = find_item(station, id);
        if item == 0 {
            return None;
        }
        let shorts: Vec<Short> = recipe(item)
            .into_iter()
            .enumerate()
            .filter(|(_, (c, _))| *c >= 0x10000)
            .map(|(i, (class, exact))| {
                let need = requirement(item, i);
                let count = if need > 0 { shortfall(need, stock(station, class, exact), reserved(station, class)) } else { 0 };
                Short { class, exact, count }
            })
            .filter(|s| s.count > 0)
            .collect();
        if shorts.is_empty() {
            return None;
        }
        let stacks: Vec<Stack> = items(mine)
            .into_iter()
            .filter(|&it| is_resource(it))
            .map(|it| Stack { id: item_id(it), chain: chain(it), qty: reflect::get::<i32>(it, "ItemQuantity").unwrap_or(0) })
            .filter(|s| s.id != 0 && s.qty > 0)
            .collect();
        let moves = plan(&shorts, &stacks)?;
        let queue = queue_entries(station).len() as i32;
        let crafts_before = crafts(item);
        for m in &moves {
            transfer_to(pc, station, m.id, m.qty);
        }
        let stock_after: Vec<(usize, i32)> = moves.iter().map(|m| (m.class, stock(station, m.class, false))).collect();
        let moved: u64 = moves.iter().map(|m| m.qty.max(0) as u64).sum();
        let n = ASSISTED.fetch_add(1, Ordering::Relaxed) + 1;
        let total = MOVED_ITEMS.fetch_add(moved, Ordering::Relaxed) + moved;
        eprintln!(
            "livemods: crafting: {} -> {} for {}: moved {} (assisted {n}, moved {total} items)",
            players::name(players::Player { state: reflect::get::<usize>(pc, "PlayerState").unwrap_or(0), pc }),
            reflect::class_name(reflect::get::<usize>(station, "Owner").unwrap_or(0)),
            reflect::class_name(item),
            moves.iter().map(|m| format!("{}x{}", reflect::obj_name(m.class), m.qty)).collect::<Vec<_>>().join(" ")
        );
        Some(Pending { station, item, moved: moves, queue, crafts: crafts_before, stock: stock_after })
    }

    fn finish(pc: usize, p: Pending) {
        if !valid(p.station) {
            return;
        }
        let consumed = p.stock.iter().any(|&(c, before)| stock(p.station, c, false) < before);
        let crafts_after = if valid(p.item) { crafts(p.item) } else { p.crafts };
        if accepted(p.queue, queue_entries(p.station).len() as i32, p.crafts, crafts_after, consumed) {
            return;
        }
        // ARK refused the craft: give back what was moved for it.
        for m in &p.moved {
            let mut left = m.qty;
            for it in items(p.station) {
                if left <= 0 {
                    break;
                }
                if !is_resource(it) || !super::stack_matches(&chain(it), m.class, false) {
                    continue;
                }
                let take = left.min(reflect::get::<i32>(it, "ItemQuantity").unwrap_or(0));
                if take > 0 {
                    transfer_from(pc, p.station, item_id(it), take);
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

//! Automatic old-item -> stacking-mod converter (`UPrimalGameData::Remap_Items`).
//!
//! When a stacking mod (e.g. Ultra Stacks `761535755`) is live-mounted or active on boot,
//! items acquired before the mod was loaded still hold their vanilla `UPrimalItem` class and
//! cannot stack with newly harvested remapped items. This module safely converts eligible
//! vanilla stacks into their `Remap_Items` `ToClass` across players, tamed dinos, and
//! storage containers while preserving quantity and proportional spoil timers with a strict
//! zero-item-loss guarantee (old stack is removed ONLY after `AddNewItem` succeeds).

use std::collections::HashMap;

/// `EPrimalItemType::Type` enum discriminants (verified against `ShooterGameServer.pdb`).
pub const ITEM_TYPE_MISC_CONSUMABLE: u8 = 0;
pub const ITEM_TYPE_EQUIPMENT: u8 = 1;
pub const ITEM_TYPE_WEAPON: u8 = 2;
pub const ITEM_TYPE_AMMO: u8 = 3;
pub const ITEM_TYPE_STRUCTURE: u8 = 4;
pub const ITEM_TYPE_RESOURCE: u8 = 5;
pub const ITEM_TYPE_SKIN: u8 = 6;
pub const ITEM_TYPE_WEAPON_ATTACHMENT: u8 = 7;
pub const ITEM_TYPE_ARTIFACT: u8 = 8;

/// Snapshot of an item's safety metadata evaluated before any conversion happens.
#[derive(Debug, Clone)]
pub struct ItemRemapCandidate {
    pub class_name: String,
    pub in_equipped_array: bool,
    pub b_equipped_item: bool,
    pub b_is_blueprint: bool,
    pub b_is_engram: bool,
    pub b_is_mission_item: bool,
    pub b_is_custom_recipe: bool,
    pub b_allow_removal: bool,
    pub b_is_item_skin: bool,
    pub b_use_item_durability: bool,
    pub item_type: u8,
    pub item_quality_index: u8,
    pub item_durability: f32,
    pub has_custom_stats: bool,
    pub custom_item_datas_len: usize,
    pub egg_ancestors_len: usize,
    pub item_quantity: i32,
    pub from_class: usize,
    pub to_class: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    NoRemap,
    InvalidQuantity,
    Equipped,
    Blueprint,
    Engram,
    MissionItem,
    CustomRecipe,
    NotRemovable,
    CosmeticSkin,
    ProtectedCategory,
    HasCustomItemData,
    ProtectedAsset,
    HasQuality,
    HasCustomStats,
    HasDurability,
}

/// Pure, offline-tested safety classifier deciding whether an existing inventory item may be
/// converted from `FromClass` to `ToClass`.
///
/// Hard-refuses:
/// - Equipped items (`in_equipped_array` or `bEquippedItem`)
/// - Blueprints (`bIsBlueprint`), Engrams (`bIsEngram`), Mission items, Custom Recipes
/// - Non-removable items (`!bAllowRemovalFromInventory`, e.g. Specimen Implant)
/// - Cosmetic skins, Artifacts, Weapon Attachments
/// - Cryopods, Soul Traps, Fertilized Eggs, and any item with non-empty `CustomItemDatas` or `EggDinoAncestors`
/// - Any item with craft quality (`ItemQualityIndex > 0`), custom stats (`ItemStatValues` non-zero),
///   or active durability (`bUseItemDurability` or `ItemDurability > 0.0` outside pure non-durability consumables/resources)
pub fn classify_item_for_remap(c: &ItemRemapCandidate) -> Result<(), SkipReason> {
    if c.from_class == 0 || c.to_class == 0 || c.from_class == c.to_class {
        return Err(SkipReason::NoRemap);
    }
    if c.item_quantity <= 0 {
        return Err(SkipReason::InvalidQuantity);
    }
    if c.in_equipped_array || c.b_equipped_item {
        return Err(SkipReason::Equipped);
    }
    if c.b_is_blueprint {
        return Err(SkipReason::Blueprint);
    }
    if c.b_is_engram {
        return Err(SkipReason::Engram);
    }
    if c.b_is_mission_item {
        return Err(SkipReason::MissionItem);
    }
    if c.b_is_custom_recipe {
        return Err(SkipReason::CustomRecipe);
    }
    if !c.b_allow_removal {
        return Err(SkipReason::NotRemovable);
    }
    if c.b_is_item_skin || c.item_type == ITEM_TYPE_SKIN {
        return Err(SkipReason::CosmeticSkin);
    }
    if matches!(c.item_type, ITEM_TYPE_ARTIFACT | ITEM_TYPE_WEAPON_ATTACHMENT) {
        return Err(SkipReason::ProtectedCategory);
    }
    if c.custom_item_datas_len > 0 || c.egg_ancestors_len > 0 {
        return Err(SkipReason::HasCustomItemData);
    }
    let cname_l = c.class_name.to_ascii_lowercase();
    if cname_l.contains("cryopod")
        || cname_l.contains("soultrap")
        || cname_l.contains("emptycryopod")
        || cname_l.contains("startingnote")
        || cname_l.contains("fertilized")
        || cname_l.contains("dermis")
    {
        return Err(SkipReason::ProtectedAsset);
    }
    if c.item_quality_index > 0 {
        return Err(SkipReason::HasQuality);
    }
    if c.has_custom_stats {
        return Err(SkipReason::HasCustomStats);
    }
    let is_pure_stackable = matches!(c.item_type, ITEM_TYPE_MISC_CONSUMABLE | ITEM_TYPE_RESOURCE)
        && !c.b_use_item_durability;
    if c.b_use_item_durability || (c.item_durability > 0.0 && !is_pure_stackable) {
        return Err(SkipReason::HasDurability);
    }
    Ok(())
}

/// Computes the remaining spoil fraction `(0.01..=1.0]` for an item whose spoil timer is active.
/// Returns `None` for non-spoiling items (`next_spoil <= world_time` or `last_spoil <= 0.01`).
pub fn compute_spoil_fraction(world_time: f64, next_spoil: f64, last_spoil: f64) -> Option<f32> {
    if !world_time.is_finite()
        || !next_spoil.is_finite()
        || !last_spoil.is_finite()
        || next_spoil <= world_time
        || last_spoil <= 0.01
    {
        return None;
    }
    let frac = ((next_spoil - world_time) / last_spoil).clamp(0.01, 1.0);
    Some(frac as f32)
}

/// Chooses the spoil fraction to apply after conversion:
/// - Merging into an existing stack of `ToClass` keeps the fresher remaining ratio (`max`).
/// - Creating a brand-new stack preserves the old stack's exact remaining ratio.
pub fn merge_spoil_fraction(existing_frac: Option<f32>, incoming_frac: Option<f32>) -> Option<f32> {
    match (existing_frac, incoming_frac) {
        (Some(a), Some(b)) => Some(a.max(b).clamp(0.01, 1.0)),
        (Some(a), None) => Some(a.clamp(0.01, 1.0)),
        (None, Some(b)) => Some(b.clamp(0.01, 1.0)),
        (None, None) => None,
    }
}

/// Resolves chained remaps (`A -> B -> C` => `A -> C`) with cycle protection.
pub fn flatten_remaps(pairs: &[(usize, usize)]) -> HashMap<usize, usize> {
    let mut direct: HashMap<usize, usize> = HashMap::with_capacity(pairs.len());
    for &(from, to) in pairs {
        if from != 0 && to != 0 && from != to {
            // Later entries override earlier ones (last-loaded mod wins).
            direct.insert(from, to);
        }
    }
    let mut resolved = HashMap::with_capacity(direct.len());
    for (&from, &first_to) in &direct {
        let mut cur = first_to;
        for _ in 0..8 {
            match direct.get(&cur) {
                Some(&next) if next != from && next != cur => cur = next,
                _ => break,
            }
        }
        if cur != from {
            resolved.insert(from, cur);
        }
    }
    resolved
}

/// Splits `quantity` into valid chunks `<= max_stack` (or `[quantity]` if `max_stack <= 0`).
pub fn plan_stack_chunks(quantity: i32, max_stack: i32) -> Vec<i32> {
    if quantity <= 0 {
        return Vec::new();
    }
    if max_stack <= 0 || quantity <= max_stack {
        return vec![quantity];
    }
    let mut out = Vec::new();
    let mut rem = quantity;
    while rem > 0 {
        if out.len() == 64 {
            // More new stacks than one old one is worth: it stays as it is, whole.
            return Vec::new();
        }
        let chunk = rem.min(max_stack);
        out.push(chunk);
        rem -= chunk;
    }
    out
}

/// Executes a strictly zero-item-loss conversion:
/// 1. Calls `add_chunk(chunk_qty)` for every chunk FIRST.
/// 2. Only if EVERY chunk succeeds (returns `Some(new_item)`) does it call `remove_old()`.
/// 3. If any chunk fails, `remove_old` is NEVER called so the player cannot lose items.
/// 4. Nothing is added unless every chunk has a slot of its own (`free_slots`): one that did not fit after others did
///    would leave those beside the untouched old stack, a copy.
pub fn execute_zero_loss_conversion<FAdd, FRemove>(
    quantity: i32,
    max_stack: i32,
    free_slots: usize,
    mut add_chunk: FAdd,
    remove_old: FRemove,
) -> Result<Vec<usize>, &'static str>
where
    FAdd: FnMut(i32) -> Option<usize>,
    FRemove: FnOnce() -> bool,
{
    let chunks = plan_stack_chunks(quantity, max_stack);
    if chunks.is_empty() {
        return Err("invalid quantity");
    }
    if chunks.len() > free_slots {
        return Err("no room for every new stack; kept original stack intact");
    }
    let mut created = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let Some(new_item) = add_chunk(chunk) else {
            return Err("AddNewItem failed; kept original stack intact");
        };
        created.push(new_item);
    }
    if !remove_old() {
        return Err("RemoveItem returned false after AddNewItem");
    }
    Ok(created)
}

/// Parses the admin/RCON command `"arkmods convert_stacks"`.
pub fn parse_convert_stacks_command(text: &str) -> bool {
    let Some(rest) = text.trim().strip_prefix("arkmods ") else {
        return false;
    };
    rest.split_whitespace().next() == Some("convert_stacks")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemapStats {
    pub inventories_scanned: usize,
    pub inventories_converted: usize,
    pub stacks_converted: usize,
    pub items_converted: u64,
    pub skipped: usize,
    pub failed: usize,
}

impl RemapStats {
    pub fn summary(&self, trigger: &str) -> String {
        format!(
            "item_remap ({trigger}): converted {} stacks across {} inventories (items={}, scanned={}, skipped={}, failed={})",
            self.stacks_converted,
            self.inventories_converted,
            self.items_converted,
            self.inventories_scanned,
            self.skipped,
            self.failed,
        )
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use ark_server_abi::offsets::{
        ACTOR_TEAM, CLASS_CDO, LINUX_INV_ITEMS, OBJ_CLASS, PRIMAL_ITEM_FLAGS_50, PRIMAL_ITEM_FLAGS_54,
        PRIMAL_ITEM_FLAGS_58, PRIMAL_ITEM_ID, PRIMAL_ITEM_TYPE, RECALC_SPOILING_TIME,
        RECALC_SPOILING_TIME_PROLOGUE, WILD_TEAM_MAX, WORLD_TIME_SECONDS, prologue_ok,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{is_canonical_ptr, is_valid_uobj, read_tarray};
    use ark_server_abi::world::{
        active_item_remaps, add_new_item, call_by_name, collect_valid_actors, game_world, remove_item,
    };
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    const PERIODIC_INTERVAL: Duration = Duration::from_secs(60);
    const SINGLE_INV_DEBOUNCE: Duration = Duration::from_secs(2);

    const KIND_SKIP: u8 = 0;
    const KIND_PLAYER: u8 = 1;
    const KIND_DINO: u8 = 2;
    const KIND_CONTAINER: u8 = 3;

    struct State {
        boot_done: bool,
        last_periodic: Option<Instant>,
        recent_inv: HashMap<usize, Instant>,
        /// Cached `UClass* -> (kind, MyInventoryComponent byte offset)` so scanning 45k-90k actors
        /// does 1 hash lookup instead of 3 string-comparing `reflect::is_a` SuperStruct walks per actor.
        class_cache: HashMap<usize, (u8, Option<usize>)>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State {
            boot_done: false,
            last_periodic: None,
            recent_inv: HashMap::new(),
            class_cache: HashMap::new(),
        });
    }

    fn recalc_spoiling_time(item: usize, world_time: f64, remaining_frac: f32, owner_inv: usize) -> bool {
        static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let ok = *OK.get_or_init(|| unsafe { prologue_ok(RECALC_SPOILING_TIME, RECALC_SPOILING_TIME_PROLOGUE) });
        if !ok || !unsafe { is_valid_uobj(item) } {
            return false;
        }
        let f: extern "C" fn(usize, f64, f32, usize) = unsafe { std::mem::transmute(RECALC_SPOILING_TIME) };
        f(item, world_time, remaining_frac, owner_inv);
        true
    }

    fn read_item_id(item: usize) -> [u32; 2] {
        let off = reflect::offset(item, "ItemID").unwrap_or(PRIMAL_ITEM_ID);
        unsafe { std::ptr::read_unaligned((item + off) as *const [u32; 2]) }
    }

    fn item_has_custom_stats(item: usize) -> bool {
        let Some(off) = reflect::offset(item, "ItemStatValues") else {
            return false;
        };
        let vals: [u16; 8] = unsafe { std::ptr::read_unaligned((item + off) as *const [u16; 8]) };
        vals.iter().any(|&v| v != 0)
    }

    fn tarray_len_of(obj: usize, field: &'static str) -> usize {
        let Some(off) = reflect::offset(obj, field) else {
            return 0;
        };
        let (_, num) = unsafe { read_tarray(obj + off) };
        num
    }

    fn build_candidate(item: usize, from_class: usize, to_class: usize) -> ItemRemapCandidate {
        let flags50 = unsafe { *((item + PRIMAL_ITEM_FLAGS_50) as *const u32) };
        let flags54 = unsafe { *((item + PRIMAL_ITEM_FLAGS_54) as *const u32) };
        let flags58 = unsafe { *((item + PRIMAL_ITEM_FLAGS_58) as *const u32) };

        let b_equipped_item = reflect::get_bool(item, "bEquippedItem").unwrap_or((flags50 & (1 << 6)) != 0);
        let b_use_item_durability = reflect::get_bool(item, "bUseItemDurability").unwrap_or((flags50 & (1 << 21)) != 0);
        let b_is_mission_item = reflect::get_bool(item, "bIsMisssionItem").unwrap_or((flags50 & (1 << 24)) != 0);
        let b_is_blueprint = reflect::get_bool(item, "bIsBlueprint").unwrap_or((flags50 & (1 << 26)) != 0);
        let b_is_engram = reflect::get_bool(item, "bIsEngram").unwrap_or((flags50 & (1 << 29)) != 0);
        let b_is_custom_recipe = reflect::get_bool(item, "bIsCustomRecipe").unwrap_or(false);
        let b_allow_removal = reflect::get_bool(item, "bAllowRemovalFromInventory").unwrap_or((flags54 & (1 << 18)) != 0);
        let b_is_item_skin = reflect::get_bool(item, "bIsItemSkin").unwrap_or((flags58 & (1 << 8)) != 0);

        let item_type = reflect::get::<u8>(item, "MyItemType")
            .unwrap_or_else(|| unsafe { *((item + PRIMAL_ITEM_TYPE) as *const u8) });
        let item_quality_index = reflect::get::<u8>(item, "ItemQualityIndex").unwrap_or(0);
        let item_durability = reflect::get::<f32>(item, "ItemDurability").unwrap_or(0.0);
        let item_quantity = reflect::get::<i32>(item, "ItemQuantity").unwrap_or(0);
        let custom_item_datas_len = tarray_len_of(item, "CustomItemDatas");
        let egg_ancestors_len =
            tarray_len_of(item, "EggDinoAncestors") + tarray_len_of(item, "EggDinoAncestorsMale");

        ItemRemapCandidate {
            class_name: reflect::class_name(item),
            in_equipped_array: false,
            b_equipped_item,
            b_is_blueprint,
            b_is_engram,
            b_is_mission_item,
            b_is_custom_recipe,
            b_allow_removal,
            b_is_item_skin,
            b_use_item_durability,
            item_type,
            item_quality_index,
            item_durability,
            has_custom_stats: item_has_custom_stats(item),
            custom_item_datas_len,
            egg_ancestors_len,
            item_quantity,
            from_class,
            to_class,
        }
    }

    fn target_max_stack(to_class: usize) -> i32 {
        if !is_canonical_ptr(to_class) {
            return 0;
        }
        let cdo = unsafe { *((to_class + CLASS_CDO) as *const usize) };
        if !is_canonical_ptr(cdo) {
            return 0;
        }
        reflect::get::<i32>(cdo, "MaxItemQuantity").unwrap_or(0)
    }

    fn convert_inventory(inv: usize, world_time: f64, remaps: &HashMap<usize, usize>, stats: &mut RemapStats) {
        if !unsafe { is_valid_uobj(inv) } || remaps.is_empty() {
            return;
        }
        stats.inventories_scanned += 1;
        let arr_off = reflect::offset(inv, "InventoryItems").unwrap_or(LINUX_INV_ITEMS);
        let (data, num) = unsafe { read_tarray(inv + arr_off) };
        if data.is_null() || num == 0 || num > 10_000 {
            return;
        }
        let ptrs = data as *const usize;
        // Snapshot pointers BEFORE mutating InventoryItems via AddNewItem / RemoveItem.
        let items: Vec<usize> = (0..num)
            .map(|i| unsafe { *ptrs.add(i) })
            .filter(|&it| unsafe { is_valid_uobj(it) })
            .collect();

        // Snapshot pre-existing ToClass stacks' spoil ratios so merging keeps the fresher timer.
        let mut pre_existing_spoil: HashMap<usize, Option<f32>> = HashMap::new();
        for &it in &items {
            let next_s = reflect::get::<f64>(it, "NextSpoilingTime").unwrap_or(0.0);
            let last_s = reflect::get::<f64>(it, "LastSpoilingTime").unwrap_or(0.0);
            pre_existing_spoil.insert(it, compute_spoil_fraction(world_time, next_s, last_s));
        }

        let mut converted_here = 0usize;
        for old_item in items {
            if !unsafe { is_valid_uobj(old_item) } {
                continue;
            }
            let from_cls = reflect::obj_class(old_item);
            let Some(&to_cls) = remaps.get(&from_cls) else {
                continue;
            };
            let cand = build_candidate(old_item, from_cls, to_cls);
            if classify_item_for_remap(&cand).is_err() {
                stats.skipped += 1;
                continue;
            }
            let old_id = read_item_id(old_item);
            if old_id == [0, 0] {
                stats.skipped += 1;
                continue;
            }
            let old_qty = cand.item_quantity;
            let old_next_spoil = reflect::get::<f64>(old_item, "NextSpoilingTime").unwrap_or(0.0);
            let old_last_spoil = reflect::get::<f64>(old_item, "LastSpoilingTime").unwrap_or(0.0);
            let incoming_spoil = compute_spoil_fraction(world_time, old_next_spoil, old_last_spoil);
            let max_stack = target_max_stack(to_cls);

            let (_, held) = unsafe { read_tarray(inv + arr_off) };
            let most = reflect::get::<i32>(inv, "AbsoluteMaxInventoryItems").map_or(usize::MAX, |n| n.max(0) as usize);

            let res = execute_zero_loss_conversion(
                old_qty,
                max_stack,
                most.saturating_sub(held),
                |chunk_qty| {
                    let added = add_new_item(to_cls, inv, chunk_qty, true, true);
                    (added != 0 && unsafe { is_valid_uobj(added) }).then_some(added)
                },
                || remove_item(inv, old_id, true, false),
            );

            match res {
                Ok(created_items) => {
                    for new_item in created_items {
                        let existing_spoil = pre_existing_spoil.get(&new_item).copied().flatten();
                        if let Some(target_frac) = merge_spoil_fraction(existing_spoil, incoming_spoil) {
                            let _ = recalc_spoiling_time(new_item, world_time, target_frac, inv);
                            pre_existing_spoil.insert(new_item, Some(target_frac));
                        }
                        let _ = call_by_name(new_item, "UpdatedItem 0");
                    }
                    converted_here += 1;
                    stats.stacks_converted += 1;
                    stats.items_converted += old_qty as u64;
                }
                Err(_) => {
                    stats.failed += 1;
                }
            }
        }
        if converted_here > 0 {
            stats.inventories_converted += 1;
        }
    }

    /// Converts eligible stacks in a single inventory (e.g., on `ServerRequestActorItems` open).
    pub fn convert_single_inventory(inv: usize) {
        if !unsafe { is_valid_uobj(inv) } {
            return;
        }
        let now = Instant::now();
        let should_run = STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.recent_inv.len() > 512 {
                st.recent_inv.retain(|_, t| now.duration_since(*t) < SINGLE_INV_DEBOUNCE);
            }
            if st.recent_inv.get(&inv).is_some_and(|t| now.duration_since(*t) < SINGLE_INV_DEBOUNCE) {
                return false;
            }
            st.recent_inv.insert(inv, now);
            true
        });
        if !should_run {
            return;
        }
        let remaps = flatten_remaps(&active_item_remaps());
        if remaps.is_empty() {
            return;
        }
        let world = game_world();
        if !is_canonical_ptr(world) {
            return;
        }
        let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
        let mut stats = RemapStats::default();
        convert_inventory(inv, world_time, &remaps, &mut stats);
        if stats.stacks_converted > 0 {
            eprintln!("livemods: {}", stats.summary("inventory_open"));
        }
    }

    /// Walks all connected players, tamed dinos, and storage containers in the active world and
    /// converts every eligible pre-mod stack to its `UPrimalGameData::Remap_Items` `ToClass`.
    pub fn convert_world_items(trigger: &str) -> RemapStats {
        let mut stats = RemapStats::default();
        let remaps = flatten_remaps(&active_item_remaps());
        if remaps.is_empty() {
            if trigger == "command" || trigger == "post_mount" {
                eprintln!("livemods: item_remap ({trigger}): no active Remap_Items entries");
            }
            return stats;
        }
        let world = game_world();
        if !is_canonical_ptr(world) {
            return stats;
        }
        let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
        let actors = collect_valid_actors(world);
        for actor in actors {
            let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
            if !is_canonical_ptr(cls) {
                continue;
            }
            let (kind, inv_off) = STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                if let Some(&entry) = st.class_cache.get(&cls) {
                    return entry;
                }
                let kind = if reflect::is_a(actor, "ShooterCharacter") {
                    KIND_PLAYER
                } else if reflect::is_a(actor, "PrimalDinoCharacter") {
                    KIND_DINO
                } else if reflect::is_a(actor, "PrimalStructureItemContainer") {
                    KIND_CONTAINER
                } else {
                    KIND_SKIP
                };
                let inv_off = if kind != KIND_SKIP {
                    reflect::offset(actor, "MyInventoryComponent")
                } else {
                    None
                };
                st.class_cache.insert(cls, (kind, inv_off));
                (kind, inv_off)
            });
            if kind == KIND_SKIP {
                continue;
            }
            if kind == KIND_DINO {
                let team = unsafe { *((actor + ACTOR_TEAM) as *const i32) };
                if team < WILD_TEAM_MAX {
                    continue;
                }
            }
            if let Some(off) = inv_off {
                let inv = unsafe { *((actor + off) as *const usize) };
                if inv != 0 {
                    convert_inventory(inv, world_time, &remaps, &mut stats);
                }
            }
        }
        if stats.stacks_converted > 0 || trigger == "command" || trigger == "post_mount" {
            eprintln!("livemods: {}", stats.summary(trigger));
        }
        stats
    }

    /// Periodic + once-per-boot tick hook (called from `livemods` 100 ms pass).
    pub fn tick(now: Instant) {
        let action = STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if !st.boot_done {
                if is_canonical_ptr(game_world()) {
                    st.boot_done = true;
                    st.last_periodic = Some(now);
                    return Some("boot");
                }
                return None;
            }
            if st.last_periodic.is_none_or(|t| now.duration_since(t) >= PERIODIC_INTERVAL) {
                st.last_periodic = Some(now);
                return Some("periodic");
            }
            None
        });
        if let Some(trigger) = action {
            let _ = convert_world_items(trigger);
        }
    }
}

#[cfg(target_os = "linux")]
pub use live::{convert_single_inventory, convert_world_items, tick};

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn base_stackable(name: &str, item_type: u8) -> ItemRemapCandidate {
        ItemRemapCandidate {
            class_name: name.into(),
            in_equipped_array: false,
            b_equipped_item: false,
            b_is_blueprint: false,
            b_is_engram: false,
            b_is_mission_item: false,
            b_is_custom_recipe: false,
            b_allow_removal: true,
            b_is_item_skin: false,
            b_use_item_durability: false,
            item_type,
            item_quality_index: 0,
            item_durability: 0.0,
            has_custom_stats: false,
            custom_item_datas_len: 0,
            egg_ancestors_len: 0,
            item_quantity: 5,
            from_class: 0x1000,
            to_class: 0x2000,
        }
    }

    #[test]
    fn converts_stackable_consumables_and_resources() {
        let raw_prime = base_stackable("PrimalItemConsumable_RawPrimeMeat_C", ITEM_TYPE_MISC_CONSUMABLE);
        assert_eq!(classify_item_for_remap(&raw_prime), Ok(()));

        let metal = base_stackable("PrimalItemResource_Metal_C", ITEM_TYPE_RESOURCE);
        assert_eq!(classify_item_for_remap(&metal), Ok(()));

        // Pure stackable consumable without durability enabled still converts even if nominal durability field > 0.
        let mut berries = base_stackable("PrimalItemConsumable_Berry_Narcoberry_C", ITEM_TYPE_MISC_CONSUMABLE);
        berries.item_durability = 100.0;
        assert_eq!(classify_item_for_remap(&berries), Ok(()));
    }

    #[test]
    fn refuses_blueprints_engrams_implants_cryopods_equipped_and_quality_items() {
        let mut bp = base_stackable("PrimalItemArmor_FlakShirt_C", ITEM_TYPE_EQUIPMENT);
        bp.b_is_blueprint = true;
        assert_eq!(classify_item_for_remap(&bp), Err(SkipReason::Blueprint));

        let mut engram = base_stackable("PrimalItemConsumable_Narcotic_C", ITEM_TYPE_MISC_CONSUMABLE);
        engram.b_is_engram = true;
        assert_eq!(classify_item_for_remap(&engram), Err(SkipReason::Engram));

        let mut implant = base_stackable("PrimalItem_StartingNote_C", ITEM_TYPE_MISC_CONSUMABLE);
        implant.b_allow_removal = false;
        assert_eq!(classify_item_for_remap(&implant), Err(SkipReason::NotRemovable));

        let mut cryo = base_stackable("PrimalItem_WeaponEmptyCryopod_C", ITEM_TYPE_WEAPON);
        cryo.custom_item_datas_len = 1;
        assert_eq!(classify_item_for_remap(&cryo), Err(SkipReason::HasCustomItemData));

        let cryo_empty = base_stackable("PrimalItem_WeaponEmptyCryopod_C", ITEM_TYPE_WEAPON);
        assert_eq!(classify_item_for_remap(&cryo_empty), Err(SkipReason::ProtectedAsset));

        let mut soul_trap = base_stackable("PrimalItem_SoulTrap_DS_C", ITEM_TYPE_WEAPON);
        soul_trap.custom_item_datas_len = 2;
        assert_eq!(classify_item_for_remap(&soul_trap), Err(SkipReason::HasCustomItemData));

        let mut fert_egg = base_stackable("PrimalItemConsumable_Egg_Rex_Fertilized_C", ITEM_TYPE_MISC_CONSUMABLE);
        fert_egg.egg_ancestors_len = 2;
        assert_eq!(classify_item_for_remap(&fert_egg), Err(SkipReason::HasCustomItemData));

        let mut equipped = base_stackable("PrimalItemArmor_FlakBoots_C", ITEM_TYPE_EQUIPMENT);
        equipped.b_equipped_item = true;
        assert_eq!(classify_item_for_remap(&equipped), Err(SkipReason::Equipped));

        let mut in_eq_arr = base_stackable("PrimalItemArmor_FlakBoots_C", ITEM_TYPE_EQUIPMENT);
        in_eq_arr.in_equipped_array = true;
        assert_eq!(classify_item_for_remap(&in_eq_arr), Err(SkipReason::Equipped));

        let mut ascendant = base_stackable("PrimalItem_WeaponMetalPick_C", ITEM_TYPE_WEAPON);
        ascendant.item_quality_index = 5;
        assert_eq!(classify_item_for_remap(&ascendant), Err(SkipReason::HasQuality));

        let mut durable_canteen = base_stackable("PrimalItemConsumable_CanteenRefillable_C", ITEM_TYPE_MISC_CONSUMABLE);
        durable_canteen.b_use_item_durability = true;
        durable_canteen.item_durability = 300.0;
        assert_eq!(classify_item_for_remap(&durable_canteen), Err(SkipReason::HasDurability));

        let mut custom_stats = base_stackable("PrimalItemArmor_RexSaddle_C", ITEM_TYPE_EQUIPMENT);
        custom_stats.has_custom_stats = true;
        assert_eq!(classify_item_for_remap(&custom_stats), Err(SkipReason::HasCustomStats));

        let skin = base_stackable("PrimalItemSkin_DinoGlasses_C", ITEM_TYPE_SKIN);
        assert_eq!(classify_item_for_remap(&skin), Err(SkipReason::CosmeticSkin));

        let artifact = base_stackable("PrimalItemArtifact_01_C", ITEM_TYPE_ARTIFACT);
        assert_eq!(classify_item_for_remap(&artifact), Err(SkipReason::ProtectedCategory));
    }

    #[test]
    fn preserves_proportional_spoil_timer_and_keeps_fresher_on_merge() {
        // 120s left out of 480s = 25% remaining spoil time
        let f = compute_spoil_fraction(1000.0, 1120.0, 480.0).unwrap();
        assert!((f - 0.25).abs() < 1e-5);

        // Non-spoiling item returns None
        assert_eq!(compute_spoil_fraction(1000.0, 0.0, 0.0), None);
        assert_eq!(compute_spoil_fraction(1000.0, 999.0, 480.0), None);

        // Merging a 25% old prime meat into an existing 80% Ultra Stacks prime meat keeps fresher 80%
        assert_eq!(merge_spoil_fraction(Some(0.80), Some(0.25)), Some(0.80));
        // Merging a 90% old prime meat into a 40% existing stack upgrades to 90%
        assert_eq!(merge_spoil_fraction(Some(0.40), Some(0.90)), Some(0.90));
        // Brand-new stack keeps exact incoming 25%
        assert_eq!(merge_spoil_fraction(None, Some(0.25)), Some(0.25));
    }

    #[test]
    fn zero_loss_conversion_never_removes_old_item_if_add_fails() {
        let removed = Cell::new(false);
        let err = execute_zero_loss_conversion(
            10,
            100,
            1,
            |_qty| None,
            || {
                removed.set(true);
                true
            },
        );
        assert!(err.is_err());
        assert!(!removed.get(), "old item must NEVER be removed when AddNewItem fails");

        // Order check: AddNewItem MUST run before RemoveItem.
        let events = std::cell::RefCell::new(Vec::<&'static str>::new());
        let res = execute_zero_loss_conversion(
            5,
            100,
            1,
            |qty| {
                assert_eq!(qty, 5);
                events.borrow_mut().push("add");
                Some(0xBEEF)
            },
            || {
                events.borrow_mut().push("remove");
                true
            },
        );
        assert_eq!(res, Ok(vec![0xBEEF]));
        assert_eq!(*events.borrow(), vec!["add", "remove"]);
    }

    #[test]
    fn a_stack_that_cannot_go_over_whole_stays_whole() {
        let touched = Cell::new(false);
        for (quantity, free_slots) in [(250, 2), (6_500, 1_000)] {
            let res = execute_zero_loss_conversion(
                quantity,
                100,
                free_slots,
                |_| {
                    touched.set(true);
                    Some(0xBEEF)
                },
                || {
                    touched.set(true);
                    true
                },
            );
            assert!(res.is_err() && !touched.get(), "{quantity} with {free_slots} free slots");
        }
    }

    #[test]
    fn flattens_chained_remaps_and_parses_command() {
        let m = flatten_remaps(&[(0x1, 0x2), (0x2, 0x3), (0xA, 0xB), (0xB, 0xA)]);
        assert_eq!(m.get(&0x1), Some(&0x3));
        assert_eq!(m.get(&0x2), Some(&0x3));
        assert!(parse_convert_stacks_command("arkmods convert_stacks"));
        assert!(parse_convert_stacks_command("  arkmods convert_stacks  "));
        assert!(!parse_convert_stacks_command("arkmods strip_skins"));
    }
}

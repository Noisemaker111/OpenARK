//! Stock crafting and structure-placement actions (`craft:...`, `place:...`).
//!
//! Crafting calls the stock client RPC `AShooterPlayerController::ServerCraftItem`
//! (`?ServerCraftItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z`
//! in ShooterGame.pdb) after the target is proven to be an engram/blueprint owned by the
//! survivor's own inventory and `UPrimalInventoryComponent::IsCraftingAllowed` accepts it.
//! Placement never fabricates a transform or an item: `place:equip` equips the resolved
//! placeable inventory item through the stock hotbar path (`UPrimalItem::LocalUse`, the same
//! call `wheel::game::equip_item` uses), and `place:confirm` presses the controller's fire
//! input — the player's own click — only while the held `AShooterWeapon_Placer` is active,
//! its `AssociatedPrimalItem` matches the requested item, and `bStructureCanBePlaced` is
//! true. The placer's own `StartFire` then dispatches `PlaceStructure`, which resolves the
//! ghost transform and issues `ServerRequestPlaceStructure` itself. `place:status` is
//! read-only.
use super::transfer::ItemSnapshot;
use super::transfer::ItemSelector;
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CraftSpec {
    pub selector: ItemSelector,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaceOp {
    Equip,
    Confirm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PlaceSpec {
    Status,
    Action { op: PlaceOp, selector: ItemSelector },
}

/// One survivor-inventory item plus placement facts read from the item itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlaceableSnapshot {
    pub item: ItemSnapshot,
    pub is_placeable: bool,
    pub item_ptr: usize,
}

/// What the held weapon says about an in-progress placement, read from the survivor's
/// `CurrentWeapon`. `Some` only when a weapon object is actually held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlacerState {
    pub weapon_class: String,
    pub has_structure_to_place: bool,
    pub can_be_placed: bool,
    pub associated_item: Option<ItemSnapshot>,
}

fn parse_selector(verb: &str, rest: &str) -> Result<ItemSelector, String> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Err(format!("{verb} requires id=<id1>:<id2> or item=<name_or_class>"));
    }
    let mut selector: Option<ItemSelector> = None;
    for part in rest.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("{verb}: empty parameter in {rest:?}"));
        }
        let Some((k, v)) = part.split_once('=') else {
            return Err(format!("{verb}: expected key=value, got {part:?}"));
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            return Err(format!("{verb}: missing value for {key:?}"));
        }
        match key.as_str() {
            "id" => {
                if selector.is_some() {
                    return Err(format!("{verb}: specify only one of id= or item="));
                }
                let Some((a, b)) = val.split_once(':') else {
                    return Err(format!("{verb}: id must be <id1>:<id2>, got {val:?}"));
                };
                let id1 = a.trim().parse::<u32>().map_err(|_| format!("{verb}: invalid item_id1 in {val:?}"))?;
                let id2 = b.trim().parse::<u32>().map_err(|_| format!("{verb}: invalid item_id2 in {val:?}"))?;
                if id1 == 0 && id2 == 0 {
                    return Err(format!("{verb}: item id 0:0 is invalid"));
                }
                selector = Some(ItemSelector::Id(id1, id2));
            }
            "item" => {
                if selector.is_some() {
                    return Err(format!("{verb}: specify only one of id= or item="));
                }
                selector = Some(ItemSelector::Name(val.to_string()));
            }
            _ => return Err(format!("{verb}: unknown parameter {key:?} (allowed: id, item)")),
        }
    }
    selector.ok_or_else(|| format!("{verb}: missing item selector (provide id=<id1>:<id2> or item=<name>)"))
}

pub(super) fn parse_craft_spec(rest: &str) -> Result<CraftSpec, String> {
    Ok(CraftSpec { selector: parse_selector("craft", rest)? })
}

pub(super) fn parse_place_spec(rest: &str) -> Result<PlaceSpec, String> {
    let rest = rest.trim();
    if rest.eq_ignore_ascii_case("status") {
        return Ok(PlaceSpec::Status);
    }
    for (prefix, op) in [("equip:", PlaceOp::Equip), ("confirm:", PlaceOp::Confirm)] {
        if let Some(inner) = strip_prefix_ascii_ci(rest, prefix) {
            let verb = match op {
                PlaceOp::Equip => "place:equip",
                PlaceOp::Confirm => "place:confirm",
            };
            return Ok(PlaceSpec::Action { op, selector: parse_selector(verb, inner)? });
        }
    }
    Err(format!("unknown place subcommand {rest:?}; expected place:status, place:equip:<selector>, or place:confirm:<selector>"))
}

fn item_matches(item: &ItemSnapshot, selector: &ItemSelector) -> bool {
    match selector {
        ItemSelector::Id(id1, id2) => item.item_id1 == *id1 && item.item_id2 == *id2,
        ItemSelector::Name(q) => {
            let eq = |s: &str| !s.is_empty() && s.eq_ignore_ascii_case(q);
            eq(&item.display_name)
                || eq(&item.class_name)
                || eq(item.class_name.trim_end_matches("_C"))
                || eq(&item.object_name)
        }
    }
}

fn selector_label(selector: &ItemSelector) -> String {
    match selector {
        ItemSelector::Id(id1, id2) => format!("item id {id1}:{id2}"),
        ItemSelector::Name(q) => format!("item {q:?}"),
    }
}

/// Pure craft resolver: the target must belong to the survivor's own inventory and be an
/// engram entry or a blueprint item — the two things `ServerCraftItem` accepts. An
/// ordinary inventory item (wood, a crafted pick) is refused here, never dispatched.
pub(super) fn resolve_craft(
    spec: &CraftSpec,
    own_inv_addr: usize,
    items: &[PlaceableSnapshot],
) -> Result<PlaceableSnapshot, String> {
    if own_inv_addr == 0 {
        return Err("survivor inventory component not ready yet; try again in the world".into());
    }
    let matched: Vec<&PlaceableSnapshot> = items.iter().filter(|it| item_matches(&it.item, &spec.selector)).collect();
    if matched.is_empty() {
        return Err(format!("{} not found in survivor inventory", selector_label(&spec.selector)));
    }
    let owned: Vec<&PlaceableSnapshot> = matched.iter().copied().filter(|it| it.item.owner_inv == own_inv_addr).collect();
    if owned.is_empty() {
        return Err(format!(
            "{} does not belong to the survivor's inventory",
            selector_label(&spec.selector)
        ));
    }
    let craftable: Vec<&PlaceableSnapshot> =
        owned.iter().copied().filter(|it| it.item.is_engram || it.item.is_blueprint).collect();
    if craftable.is_empty() {
        let first = owned[0];
        return Err(format!(
            "{} ({}) is neither an engram nor a blueprint; craft targets an engram entry or blueprint item in the inventory",
            selector_label(&spec.selector),
            first.item.display_name
        ));
    }
    if craftable.len() > 1 {
        let list = craftable.iter().map(|it| format!("{} ({})", it.item.id_str(), it.item.class_name)).collect::<Vec<_>>().join("; ");
        return Err(format!(
            "ambiguous craft target {}: matched {} engram/blueprint entries ({list}); specify id=<id1>:<id2>",
            selector_label(&spec.selector),
            craftable.len()
        ));
    }
    let chosen = craftable[0].clone();
    if chosen.item.item_id1 == 0 && chosen.item.item_id2 == 0 {
        return Err("chosen item has invalid FItemNetID 0:0".into());
    }
    Ok(chosen)
}

/// Pure equip resolver: the target must be a real (non-engram, non-blueprint) placeable
/// structure item in the survivor's own inventory that is not already equipped. Engram
/// entries sharing the name are knowledge, not items to hold, and are ignored.
pub(super) fn resolve_place_equip(
    selector: &ItemSelector,
    own_inv_addr: usize,
    items: &[PlaceableSnapshot],
) -> Result<PlaceableSnapshot, String> {
    if own_inv_addr == 0 {
        return Err("survivor inventory component not ready yet; try again in the world".into());
    }
    let matched: Vec<&PlaceableSnapshot> = items.iter().filter(|it| item_matches(&it.item, selector)).collect();
    if matched.is_empty() {
        return Err(format!("{} not found in survivor inventory", selector_label(selector)));
    }
    let owned: Vec<&PlaceableSnapshot> = matched.iter().copied().filter(|it| it.item.owner_inv == own_inv_addr).collect();
    if owned.is_empty() {
        return Err(format!("{} does not belong to the survivor's inventory", selector_label(selector)));
    }
    let held: Vec<&PlaceableSnapshot> =
        owned.iter().copied().filter(|it| !it.item.is_engram && !it.item.is_blueprint).collect();
    if held.is_empty() {
        return Err(format!(
            "{} is an engram/blueprint entry, not a placeable structure item; craft the item first, then place:equip it",
            selector_label(selector)
        ));
    }
    if held.len() > 1 {
        let list = held.iter().map(|it| format!("{} ({})", it.item.id_str(), it.item.class_name)).collect::<Vec<_>>().join("; ");
        return Err(format!(
            "ambiguous place target {}: matched {} items ({list}); specify id=<id1>:<id2>",
            selector_label(selector),
            held.len()
        ));
    }
    let chosen = held[0].clone();
    if chosen.item.item_id1 == 0 && chosen.item.item_id2 == 0 {
        return Err("chosen item has invalid FItemNetID 0:0".into());
    }
    if !chosen.is_placeable {
        return Err(format!(
            "{} ({}) is not a placeable structure item (no StructureToBuild)",
            selector_label(selector),
            chosen.item.display_name
        ));
    }
    if chosen.item.is_equipped {
        return Err(format!("{} ({}) is already equipped", selector_label(selector), chosen.item.display_name));
    }
    if chosen.item.quantity <= 0 {
        return Err(format!("{} ({}) has non-positive quantity", selector_label(selector), chosen.item.display_name));
    }
    Ok(chosen)
}

/// Pure confirm resolver: placement is only dispatched while the held placer weapon's
/// associated item is exactly the requested item and the game itself reports the ghost
/// placeable (`bStructureCanBePlaced`).
pub(super) fn resolve_place_confirm(
    selector: &ItemSelector,
    placer: Option<&PlacerState>,
) -> Result<ItemSnapshot, String> {
    let Some(placer) = placer else {
        return Err("no weapon/placer currently held; run place:equip:<selector> first, then place:confirm:<selector>".into());
    };
    if !placer.has_structure_to_place {
        let shown = if placer.weapon_class.is_empty() { "<unknown>" } else { &placer.weapon_class };
        return Err(format!(
            "held weapon {shown} is not an active structure placer (no StructureToPlace); equip a placeable structure item first"
        ));
    }
    let Some(associated) = &placer.associated_item else {
        return Err("active placer has no associated item, so it does not match the requested item".into());
    };
    if !item_matches(associated, selector) {
        return Err(format!(
            "held placer item {} (id {}) does not match {}; refusing to place a different item than requested",
            associated.display_name,
            associated.id_str(),
            selector_label(selector)
        ));
    }
    if !placer.can_be_placed {
        return Err(format!(
            "refusing to place {} (id {}): bStructureCanBePlaced=false on the held placer (blocked or unsupported placement spot)",
            associated.display_name,
            associated.id_str()
        ));
    }
    Ok(associated.clone())
}

// -----------------------------------------------------------------------------------------
// Live game-thread inspection & stock dispatch.

fn snapshot_item(f: &Fns, owner_inv: usize, item: *mut c_void) -> PlaceableSnapshot {
    let raw_id: u64 = read_or(item.cast_const(), UPrimalItem_ItemID);
    let quantity: i32 = read_or(item.cast_const(), UPrimalItem_ItemQuantity);
    let is_engram = (read_or::<u32>(item.cast_const(), UPrimalItem_bIsEngram) & UPrimalItem_bIsEngram_MASK) != 0;
    let is_equipped = (read_or::<u32>(item.cast_const(), UPrimalItem_bEquippedItem) & UPrimalItem_bEquippedItem_MASK) != 0;
    let is_blueprint = (read_or::<u32>(item.cast_const(), UPrimalItem_bIsBlueprint) & UPrimalItem_bIsBlueprint_MASK) != 0;
    let structure_to_build: *const c_void = read_or(item.cast_const(), UPrimalItem_StructureToBuild);
    let class_ptr: *const c_void = read_or(item.cast_const(), UObjectBase_Class);
    let class_name = if valid(class_ptr) { fname_text(f, class_ptr) } else { String::new() };
    let object_name = fname_text(f, item.cast_const());
    let display_name = {
        let mut name = String::new();
        if let Some(p) = field_ptr::<FString>(item.cast_const(), UPrimalItem_CustomItemName) {
            name = read_fstring(p);
        }
        if name.is_empty() {
            if let Some(p) = field_ptr::<FString>(item.cast_const(), UPrimalItem_DescriptiveNameBase) {
                name = read_fstring(p);
            }
        }
        if name.is_empty() && valid(class_ptr) {
            name = item_display_name(f, class_ptr);
        }
        if name.is_empty() {
            name = object_name.clone();
        }
        name
    };
    PlaceableSnapshot {
        item: ItemSnapshot {
            owner_inv,
            item_id1: raw_id as u32,
            item_id2: (raw_id >> 32) as u32,
            quantity,
            display_name,
            class_name,
            object_name,
            is_engram,
            is_equipped,
            is_blueprint,
        },
        is_placeable: valid(structure_to_build),
        item_ptr: item.addr(),
    }
}

fn read_placeable_items(f: &Fns, inv: *mut c_void) -> Result<Vec<PlaceableSnapshot>, String> {
    if !valid(inv.cast_const()) {
        return Err("inventory component pointer is invalid".into());
    }
    let arr = arr_at(inv.cast_const(), UPrimalInventoryComponent_InventoryItems);
    let Some(count) = sane_count(arr.num) else {
        return Err(format!("inventory item count {} is out of plausible range", arr.num));
    };
    if count > 0 && arr.data.is_null() {
        return Err("inventory item array data pointer is null".into());
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let item = unsafe { *arr.data.add(i) };
        if valid(item.cast_const()) {
            out.push(snapshot_item(f, inv.addr(), item));
        }
    }
    Ok(out)
}

/// The survivor's own inventory component, or the honest error for why it is unavailable.
fn own_inventory(pc: *mut c_void) -> Result<*mut c_void, AgentResponse> {
    let Some(survivor) = crate::ue::player_character(pc) else {
        return Err(no_pawn());
    };
    let inv: *mut c_void = read_or(survivor.ptr().cast_const(), AShooterCharacter_MyInventoryComponent);
    if !valid(inv.cast_const()) {
        return Err(AgentResponse::err("survivor inventory component not ready yet; try again in the world"));
    }
    Ok(inv)
}

fn read_placeable_items_for(f: &Fns, pc: *mut c_void) -> Result<(usize, *mut c_void, Vec<PlaceableSnapshot>), AgentResponse> {
    let inv = own_inventory(pc)?;
    let items = read_placeable_items(f, inv).map_err(|e| AgentResponse::err(format!("own inventory unreadable: {e}")))?;
    Ok((inv.addr(), inv, items))
}

/// The controller's structure ghost, while one is being placed. The server still judges the spot.
fn controller_placer(pc: *mut c_void, items: &[PlaceableSnapshot]) -> Option<PlacerState> {
    let placer: *mut c_void = read_or(pc.cast_const(), AShooterPlayerController_StructurePlacer);
    if !valid(placer.cast_const()) {
        return None;
    }
    let ghost: *mut c_void = read_or(placer.cast_const(), APrimalStructurePlacer_CurrentPlacingStructure);
    if !valid(ghost.cast_const()) {
        return None;
    }
    let using: u64 = read_or(placer.cast_const(), APrimalStructurePlacer_PlaceUsingItemID);
    let associated_item = items.iter().find(|it| !it.item.is_engram && it.item.packed_id() == using).map(|it| it.item.clone());
    Some(PlacerState { weapon_class: crate::agent::ui::class_name(ghost.addr()), has_structure_to_place: true, can_be_placed: true, associated_item })
}

/// The held weapon as a placer state, read from the survivor (never the possessed pawn:
/// while riding, the pawn is the mount). `None` when no weapon is held.
fn current_placer(f: &Fns, pc: *mut c_void, items: &[PlaceableSnapshot]) -> Option<PlacerState> {
    // Stock structure items place through the controller's StructurePlacer with empty hands;
    // the held weapon below is only the other kind of placer.
    if let Some(state) = controller_placer(pc, items) {
        return Some(state);
    }
    let survivor = crate::ue::player_character(pc)?;
    let weapon: *mut c_void = read_or(survivor.ptr().cast_const(), AShooterCharacter_CurrentWeapon);
    if !valid(weapon.cast_const()) {
        return None;
    }
    let weapon_class = crate::agent::ui::class_name(weapon.addr());
    // Check actual inheritance before reading subclass-specific fields. A mod
    // can use any display or class name, including a misleading substring.
    let mut class: *const c_void = read_or(weapon.cast_const(), UObjectBase_Class);
    let mut placer = false;
    for _ in 0..64 {
        if !valid(class) {
            break;
        }
        if fname_text(f, class) == "ShooterWeapon_Placer" {
            placer = true;
            break;
        }
        class = read_or(class, UStruct_SuperStruct);
    }
    if !placer {
        return Some(PlacerState { weapon_class, has_structure_to_place: false, can_be_placed: false, associated_item: None });
    }
    let structure: *const c_void = read_or(weapon.cast_const(), AShooterWeapon_Placer_StructureToPlace);
    let associated_ptr: *mut c_void = read_or(weapon.cast_const(), AShooterWeapon_AssociatedPrimalItem);
    // The held weapon pointer alone does not establish inventory ownership.
    let mut matches = items.iter().filter(|it| {
        it.item_ptr == associated_ptr.addr() && it.is_placeable && !it.item.is_engram && !it.item.is_blueprint
    });
    let associated_item = matches.next().filter(|_| matches.next().is_none()).map(|it| it.item.clone());
    Some(PlacerState {
        has_structure_to_place: valid(structure),
        can_be_placed: bool8(weapon.cast_const(), AShooterWeapon_Placer_bStructureCanBePlaced),
        associated_item,
        weapon_class,
    })
}

pub(super) fn execute_craft(f: &Fns, pc: *mut c_void, _p: *mut c_void, spec: &CraftSpec) -> AgentResponse {
    let (mut own_inv_addr, mut inv, mut items) = match read_placeable_items_for(f, pc) {
        Ok(v) => v,
        Err(r) => return r,
    };
    // A recipe only the open station or obelisk has is made there, as clicking it does.
    if !items.iter().any(|it| item_matches(&it.item, &spec.selector))
        && let Some((station, _)) = super::transfer::remote_container_meta(f, pc)
        && let Ok(there) = read_placeable_items(f, station)
        && there.iter().any(|it| item_matches(&it.item, &spec.selector))
    {
        (own_inv_addr, inv, items) = (station.addr(), station, there);
    }
    let resolved = match resolve_craft(spec, own_inv_addr, &items) {
        Ok(r) => r,
        Err(e) => return AgentResponse::err(e),
    };
    let Some(call) = f.server_craft_item else {
        return AgentResponse::err("ServerCraftItem not in this build's symbols");
    };
    let Some(allowed) = f.is_crafting_allowed else {
        return AgentResponse::err("IsCraftingAllowed not in this build's symbols; refusing to craft without the stock requirement check");
    };
    // The two stock calls act on the exact inventory/item pair the resolver approved.
    let Some(item_ptr) = GamePtr::<c_void>::new(resolved.item_ptr).map(|g| g.as_mut_ptr()) else {
        return AgentResponse::err("resolved craft target is no longer readable; refusing to dispatch");
    };
    if !unsafe { allowed(inv, item_ptr) } {
        let name = if resolved.item.display_name.is_empty() {
            &resolved.item.class_name
        } else {
            &resolved.item.display_name
        };
        return AgentResponse::err(format!(
            "IsCraftingAllowed returned false for {name} (id {}): recipe requirements or crafting station not satisfied",
            resolved.item.id_str()
        ));
    }
    // The server drops a craft it refuses without a word, so ask stock's own check first.
    let Some(meets) = f.meet_crafting else {
        return AgentResponse::err("MeetBlueprintCraftingRequirements not in this build's symbols; refusing to craft blind");
    };
    if !unsafe { meets(item_ptr, inv, 0, pc, false, false) } {
        let name = &resolved.item.display_name;
        let class: *const c_void = read_or(item_ptr.cast_const(), UObjectBase_Class);
        let why = if resolved.item.is_engram && !learned_blueprints(pc).contains(&class.addr()) {
            format!("the engram is not learned: `learn:{name}` first")
        } else {
            "not enough resources or character level".to_string()
        };
        return AgentResponse::err(format!("cannot craft {name}: {why}"));
    }
    let raw_id = resolved.item.packed_id();
    // Stock client RPC signature: (pc, UPrimalInventoryComponent*, FItemNetID).
    unsafe { call(pc, inv, raw_id) };
    let name = if resolved.item.display_name.is_empty() {
        &resolved.item.class_name
    } else {
        &resolved.item.display_name
    };
    let mut r = AgentResponse::ok();
    r.text = Some(format!(
        "craft requested via ServerCraftItem: item={name} (class={}) id={}; IsCraftingAllowed=true; server confirmation is asynchronous (verify via inventory or transfer:list)",
        resolved.item.class_name,
        resolved.item.id_str()
    ));
    r
}

fn place_status(f: &Fns, pc: *mut c_void) -> AgentResponse {
    let (_, _inv, items) = match read_placeable_items_for(f, pc) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let placer = current_placer(f, pc, &items);
    let placeable: Vec<&PlaceableSnapshot> =
        items.iter().filter(|it| it.is_placeable && !it.item.is_engram && !it.item.is_blueprint).collect();
    let mut lines = Vec::new();
    match &placer {
        Some(p) => {
            let associated = p
                .associated_item
                .as_ref()
                .map(|a| format!(" item id={} class={}", a.id_str(), a.class_name))
                .unwrap_or_default();
            lines.push(format!(
                "weapon: {} placer_active={} structure_to_place={} can_be_placed={}{}",
                p.weapon_class,
                p.has_structure_to_place && p.associated_item.is_some(),
                p.has_structure_to_place,
                p.can_be_placed,
                associated
            ));
        }
        None => lines.push("weapon: none".into()),
    }
    lines.push(format!("placeable items: {} ({} inventory entries total)", placeable.len(), items.len()));
    for it in placeable {
        lines.push(format!(
            "  id={} qty={} equipped={} name={} class={}",
            it.item.id_str(),
            it.item.quantity,
            it.item.is_equipped,
            it.item.display_name,
            it.item.class_name
        ));
    }
    let mut r = AgentResponse::ok();
    r.text = Some(lines.join("\n"));
    r
}

pub(super) fn execute_place(f: &Fns, pc: *mut c_void, _p: *mut c_void, spec: &PlaceSpec) -> AgentResponse {
    match spec {
        PlaceSpec::Status => place_status(f, pc),
        PlaceSpec::Action { op: PlaceOp::Equip, selector } => {
            let (own_inv_addr, inv, items) = match read_placeable_items_for(f, pc) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let resolved = match resolve_place_equip(selector, own_inv_addr, &items) {
                Ok(r) => r,
                Err(e) => return AgentResponse::err(e),
            };
            // Stock only starts the placement ghost from the item's hotbar key: LocalUse on
            // the item asks the server to use it and never shows the ghost on a remote server.
            let Some(slot) = super::drive::hotbar_slot(inv, resolved.item.packed_id()) else {
                return AgentResponse::err(format!(
                    "{} is not on the hotbar; `hotbar-assign:id={},slot=<0-9>` first, then place:equip",
                    resolved.item.display_name,
                    resolved.item.id_str()
                ));
            };
            let (Some(press), Some(release)) = (f.hotbar[slot], f.hotbar_release[slot]) else {
                return AgentResponse::err("hotbar handlers not in this build's symbols");
            };
            unsafe { press(pc) };
            unsafe { release(pc) };
            let name = if resolved.item.display_name.is_empty() {
                &resolved.item.class_name
            } else {
                &resolved.item.display_name
            };
            let mut r = AgentResponse::ok();
            r.text = Some(format!(
                "place equip requested via hotbar key (slot {slot}): item={name} (class={}) id={}; when the placer ghost is held, confirm with place:confirm:id={} (check place:status first)",
                resolved.item.class_name,
                resolved.item.id_str(),
                resolved.item.id_str()
            ));
            r
        }
        PlaceSpec::Action { op: PlaceOp::Confirm, selector } => {
            let (_, _, items) = match read_placeable_items_for(f, pc) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let placer = current_placer(f, pc, &items);
            let confirmed = match resolve_place_confirm(selector, placer.as_ref()) {
                Ok(r) => r,
                Err(e) => return AgentResponse::err(e),
            };
            let Some(start) = f.start_fire else {
                return AgentResponse::err("OnStartFire not in this build's symbols; cannot press the placer's fire input");
            };
            // The player's own placement click: controller OnStartFire confirms the ghost (or fires the
            // held placer weapon), and the game sends its own place request with that transform.
            unsafe { start(pc) };
            *lock(&FIRE_LEFT_MS) = FIRE_HOLD_MS;
            let name = if confirmed.display_name.is_empty() { &confirmed.class_name } else { &confirmed.display_name };
            let mut r = AgentResponse::ok();
            r.text = Some(format!(
                "place confirm requested via OnStartFire (the player's placing click): item={name} (class={}) id={}; bStructureCanBePlaced=true; verify the placement via place:status or inventory",
                confirmed.class_name,
                confirmed.id_str()
            ));
            r
        }
    }
}

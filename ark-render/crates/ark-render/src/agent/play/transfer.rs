//! Client-side container transfer actions (`transfer:list`, `deposit:...`, `withdraw:...`).
//!
//! Calls the stock client RPCs (`AShooterPlayerController::ServerTransferToRemoteInventory` and
//! `AShooterPlayerController::ServerTransferFromRemoteInventory`) on the game thread after
//! verifying the open remote container (`AShooterHUD::CurrentOpenedInventory -> ViewingInventoryComp`),
//! source inventory ownership, unambiguous item identity, and valid quantity.
//! Never mutates inventories locally and never fabricates server confirmation.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TransferDir {
    Deposit,
    Withdraw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ItemSelector {
    Id(u32, u32),
    Name(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TransferSpec {
    pub dir: TransferDir,
    pub selector: ItemSelector,
    pub target: String,
    pub qty: Option<i32>,
    /// The stock call's `bAlsoEquip`, what dragging onto an equipment slot sends.
    pub equip: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContainerMeta {
    pub inv_addr: usize,
    pub actor_name: String,
    pub actor_class: String,
    pub comp_name: String,
    pub comp_class: String,
}

impl ContainerMeta {
    pub(super) fn label(&self) -> String {
        let primary = if !self.actor_class.is_empty() {
            self.actor_class.as_str()
        } else if !self.comp_class.is_empty() {
            self.comp_class.as_str()
        } else {
            "<unknown>"
        };
        if !self.actor_name.is_empty() {
            format!("{primary} ({})", self.actor_name)
        } else if !self.comp_name.is_empty() {
            format!("{primary} ({})", self.comp_name)
        } else {
            primary.to_string()
        }
    }

    pub(super) fn matches_target(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return false;
        }
        let eq = |s: &str| !s.is_empty() && s.eq_ignore_ascii_case(q);
        eq(&self.actor_name)
            || eq(&self.actor_class)
            || eq(self.actor_class.trim_end_matches("_C"))
            || eq(&self.comp_name)
            || eq(&self.comp_class)
            || eq(self.comp_class.trim_end_matches("_C"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ItemSnapshot {
    pub owner_inv: usize,
    pub item_id1: u32,
    pub item_id2: u32,
    pub quantity: i32,
    pub display_name: String,
    pub class_name: String,
    pub object_name: String,
    pub is_engram: bool,
    pub is_equipped: bool,
    pub is_blueprint: bool,
}

impl ItemSnapshot {
    pub(super) fn packed_id(&self) -> u64 {
        u64::from(self.item_id1) | (u64::from(self.item_id2) << 32)
    }

    pub(super) fn id_str(&self) -> String {
        format!("{}:{}", self.item_id1, self.item_id2)
    }

    fn summary(&self) -> String {
        let name = if !self.display_name.is_empty() { &self.display_name } else { &self.class_name };
        format!("id={} qty={} name={} class={}", self.id_str(), self.quantity, name, self.class_name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResolvedTransfer {
    pub dir: TransferDir,
    pub item: ItemSnapshot,
    pub quantity: i32,
    pub remote_inv_addr: usize,
    pub remote_label: String,
}

/// Parses `deposit:<kv-pairs>` or `withdraw:<kv-pairs>` after the prefix.
///
/// Format: comma-separated `key=value` pairs with:
/// - `id=<id1>:<id2>` OR `item=<name_or_class>` (exactly one required)
/// - `target=<container>` (required; matches open remote actor/class/component name)
/// - `qty=<n>` (optional; positive integer, defaults to full stack)
/// - `equip=1` (deposit only: equip it in the remote inventory, as a saddle on a tame)
pub(super) fn parse_transfer_spec(dir: TransferDir, rest: &str) -> Result<TransferSpec, String> {
    let verb = match dir {
        TransferDir::Deposit => "deposit",
        TransferDir::Withdraw => "withdraw",
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return Err(format!(
            "{verb} requires id=<id1>:<id2> or item=<name>, and target=<container> (optional qty=<n>)"
        ));
    }

    let mut selector: Option<ItemSelector> = None;
    let mut target: Option<String> = None;
    let mut qty: Option<i32> = None;
    let mut equip = false;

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
            "target" => {
                if target.is_some() {
                    return Err(format!("{verb}: duplicate target="));
                }
                target = Some(val.to_string());
            }
            "qty" => {
                if qty.is_some() {
                    return Err(format!("{verb}: duplicate qty="));
                }
                let n = val.parse::<i32>().map_err(|_| format!("{verb}: invalid qty {val:?}"))?;
                if n < 1 {
                    return Err(format!("{verb}: qty must be >= 1, got {n}"));
                }
                qty = Some(n);
            }
            "equip" if dir == TransferDir::Deposit && val == "1" => equip = true,
            _ => return Err(format!("{verb}: unknown parameter {key:?} (allowed: id, item, target, qty, equip=1 on deposit)")),
        }
    }

    let Some(selector) = selector else {
        return Err(format!("{verb}: missing item selector (provide id=<id1>:<id2> or item=<name>)"));
    };
    let Some(target) = target else {
        return Err(format!("{verb}: missing target=<container>"));
    };

    Ok(TransferSpec { dir, selector, target, qty, equip })
}

fn transferable_reason(item: &ItemSnapshot) -> Result<(), &'static str> {
    if item.is_engram {
        return Err("engram cannot be transferred");
    }
    if item.is_equipped {
        return Err("equipped item cannot be transferred directly");
    }
    if item.item_id1 == 0 && item.item_id2 == 0 {
        return Err("item has invalid FItemNetID 0:0");
    }
    if item.quantity <= 0 {
        return Err("item has non-positive quantity");
    }
    Ok(())
}

pub(super) fn item_matches(item: &ItemSnapshot, selector: &ItemSelector) -> bool {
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

/// Pure transfer resolver: enforces open remote container, target match, source-inventory
/// ownership, unambiguous item identity, transferability, and quantity bounds.
pub(super) fn resolve_transfer(
    spec: &TransferSpec,
    own_inv_addr: usize,
    own_items: &[ItemSnapshot],
    remote: Option<&ContainerMeta>,
    remote_items: &[ItemSnapshot],
) -> Result<ResolvedTransfer, String> {
    if own_inv_addr == 0 {
        return Err("survivor inventory component not ready yet; try again in the world".into());
    }
    let Some(remote) = remote else {
        return Err("no remote container inventory is currently open; open one with access-inventory first".into());
    };
    if remote.inv_addr == 0 || remote.inv_addr == own_inv_addr {
        return Err("open remote inventory is invalid or aliases the survivor's own inventory".into());
    }
    if !remote.matches_target(&spec.target) {
        return Err(format!(
            "target mismatch: open remote inventory is {}, does not match target {:?}",
            remote.label(),
            spec.target
        ));
    }

    let (source_addr, source_label, source_items, other_label, other_items) = match spec.dir {
        TransferDir::Deposit => (own_inv_addr, "own inventory", own_items, "remote inventory", remote_items),
        TransferDir::Withdraw => (remote.inv_addr, "remote inventory", remote_items, "own inventory", own_items),
    };

    let source_all: Vec<&ItemSnapshot> = source_items.iter().filter(|it| item_matches(it, &spec.selector)).collect();
    let other_all: Vec<&ItemSnapshot> = other_items.iter().filter(|it| item_matches(it, &spec.selector)).collect();

    let chosen = match &spec.selector {
        ItemSelector::Id(id1, id2) => {
            if !source_all.is_empty() && !other_all.is_empty() {
                return Err(format!(
                    "ambiguous item id {id1}:{id2}: present in both {source_label} and {other_label}"
                ));
            }
            if source_all.is_empty() {
                if !other_all.is_empty() {
                    return Err(format!(
                        "wrong owner: item id {id1}:{id2} belongs to {other_label}, not {source_label}"
                    ));
                }
                return Err(format!("item id {id1}:{id2} not found in {source_label}"));
            }
            if source_all.len() > 1 {
                return Err(format!(
                    "ambiguous item id {id1}:{id2}: matched {} entries in {source_label}",
                    source_all.len()
                ));
            }
            let it = source_all[0];
            if it.owner_inv != source_addr {
                return Err(format!(
                    "wrong owner: item id {id1}:{id2} owner inventory mismatch for {source_label}"
                ));
            }
            if let Err(why) = transferable_reason(it) {
                return Err(format!("item id {id1}:{id2} ({}) is not transferable: {why}", it.display_name));
            }
            it
        }
        ItemSelector::Name(q) => {
            let source_ok: Vec<&ItemSnapshot> = source_all.iter().copied().filter(|it| transferable_reason(it).is_ok()).collect();
            let other_ok: Vec<&ItemSnapshot> = other_all.iter().copied().filter(|it| transferable_reason(it).is_ok()).collect();

            if source_ok.len() > 1 {
                let list = source_ok.iter().map(|it| it.summary()).collect::<Vec<_>>().join("; ");
                return Err(format!(
                    "ambiguous item {q:?} in {source_label}: matched {} stacks ({list}); specify id=<id1>:<id2>",
                    source_ok.len()
                ));
            }
            if source_ok.is_empty() {
                if let Some(first) = source_all.first() {
                    let why = transferable_reason(first).unwrap_err();
                    return Err(format!("item {q:?} in {source_label} is not transferable: {why}"));
                }
                if !other_ok.is_empty() {
                    return Err(format!(
                        "wrong owner: item {q:?} belongs to {other_label}, not {source_label}"
                    ));
                }
                return Err(format!("item {q:?} not found in {source_label}"));
            }
            let it = source_ok[0];
            if it.owner_inv != source_addr {
                return Err(format!("wrong owner: item {q:?} owner inventory mismatch for {source_label}"));
            }
            it
        }
    };

    let quantity = spec.qty.unwrap_or(chosen.quantity);
    if quantity < 1 || quantity > chosen.quantity {
        return Err(format!(
            "invalid quantity {quantity} for {} (id {}); available stack size is {}",
            chosen.display_name,
            chosen.id_str(),
            chosen.quantity
        ));
    }

    Ok(ResolvedTransfer {
        dir: spec.dir,
        item: chosen.clone(),
        quantity,
        remote_inv_addr: remote.inv_addr,
        remote_label: remote.label(),
    })
}

pub(super) fn format_transfer_list(
    own_items: &[ItemSnapshot],
    remote: Option<&ContainerMeta>,
    remote_items: &[ItemSnapshot],
) -> String {
    let mut lines = Vec::new();
    let own_ok: Vec<&ItemSnapshot> = own_items.iter().filter(|it| transferable_reason(it).is_ok()).collect();
    lines.push(format!("own: {} transferable ({} total)", own_ok.len(), own_items.len()));
    for it in own_ok {
        lines.push(format!("  own {}", it.summary()));
    }
    match remote {
        Some(meta) => {
            let rem_ok: Vec<&ItemSnapshot> = remote_items.iter().filter(|it| transferable_reason(it).is_ok()).collect();
            lines.push(format!(
                "remote: {} actor={} comp={} ({} transferable, {} total)",
                meta.actor_class,
                meta.actor_name,
                meta.comp_name,
                rem_ok.len(),
                remote_items.len()
            ));
            for it in rem_ok {
                lines.push(format!("  remote {}", it.summary()));
            }
        }
        None => lines.push("remote: none".into()),
    }
    lines.join("\n")
}

pub(super) fn format_dispatch_text(resolved: &ResolvedTransfer) -> String {
    let (verb, rpc) = match resolved.dir {
        TransferDir::Deposit => ("deposit", "ServerTransferToRemoteInventory"),
        TransferDir::Withdraw => ("withdraw", "ServerTransferFromRemoteInventory"),
    };
    let name = if !resolved.item.display_name.is_empty() {
        &resolved.item.display_name
    } else {
        &resolved.item.class_name
    };
    format!(
        "{verb} requested via {rpc}: item={name} (class={}) id={} qty={}/{} target={}; server confirmation is asynchronous (verify via transfer:list or game state)",
        resolved.item.class_name,
        resolved.item.id_str(),
        resolved.quantity,
        resolved.item.quantity,
        resolved.remote_label
    )
}

// -----------------------------------------------------------------------------------------
// Live game-thread inspection & stock client RPC dispatch.

pub(super) fn remote_container_meta(f: &Fns, pc: *mut c_void) -> Option<(*mut c_void, ContainerMeta)> {
    let hud = shooter_hud(f, pc);
    if !valid(hud.cast_const()) {
        return None;
    }
    let ui_inv: *const c_void = read_or(hud.cast_const(), AShooterHUD_CurrentOpenedInventory);
    if !valid(ui_inv) || read_or::<u8>(ui_inv, UUI_Inventory_bHasRemoteInventory) == 0 {
        return None;
    }
    let comp = weak_obj(f, ui_inv, UUI_Inventory_ViewingInventoryComp);
    if !valid(comp.cast_const()) {
        return None;
    }
    let outer: *const c_void = read_or(comp.cast_const(), UObjectBase_Outer);
    let actor_name = if valid(outer) { fname_text(f, outer) } else { String::new() };
    let actor_class = if valid(outer) { crate::agent::ui::class_name(outer.addr()) } else { String::new() };
    let comp_name = fname_text(f, comp.cast_const());
    let comp_class = crate::agent::ui::class_name(comp.addr());
    Some((comp, ContainerMeta { inv_addr: comp.addr(), actor_name, actor_class, comp_name, comp_class }))
}

fn read_item_name(f: &Fns, item: *const c_void, class_ptr: *const c_void, object_name: &str) -> String {
    if let Some(p) = field_ptr::<FString>(item, UPrimalItem_CustomItemName) {
        let custom = read_fstring(p);
        if !custom.is_empty() {
            return custom;
        }
    }
    if let Some(p) = field_ptr::<FString>(item, UPrimalItem_DescriptiveNameBase) {
        let desc = read_fstring(p);
        if !desc.is_empty() {
            return desc;
        }
    }
    if valid(class_ptr) {
        let from_class = item_display_name(f, class_ptr);
        if !from_class.is_empty() {
            return from_class;
        }
    }
    object_name.to_string()
}

pub(super) fn read_inventory_items(f: &Fns, inv: *mut c_void) -> Result<Vec<ItemSnapshot>, String> {
    read_inventory_items_where(f, inv, |_, _| true)
}

/// `keep(item class, is engram)` runs before any name is read, so skipped entries cost nothing.
pub(super) fn read_inventory_items_where(f: &Fns, inv: *mut c_void, keep: impl Fn(usize, bool) -> bool) -> Result<Vec<ItemSnapshot>, String> {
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
        if !valid(item.cast_const()) {
            continue;
        }
        let raw_id: u64 = read_or(item.cast_const(), UPrimalItem_ItemID);
        let quantity: i32 = read_or(item.cast_const(), UPrimalItem_ItemQuantity);
        let is_engram = (read_or::<u32>(item.cast_const(), UPrimalItem_bIsEngram) & UPrimalItem_bIsEngram_MASK) != 0;
        let is_equipped = (read_or::<u32>(item.cast_const(), UPrimalItem_bEquippedItem) & UPrimalItem_bEquippedItem_MASK) != 0;
        let is_blueprint = (read_or::<u32>(item.cast_const(), UPrimalItem_bIsBlueprint) & UPrimalItem_bIsBlueprint_MASK) != 0;
        let class_ptr: *const c_void = read_or(item.cast_const(), UObjectBase_Class);
        if !keep(class_ptr.addr(), is_engram) {
            continue;
        }
        let class_name = if valid(class_ptr) { fname_text(f, class_ptr) } else { String::new() };
        let object_name = fname_text(f, item.cast_const());
        let display_name = read_item_name(f, item.cast_const(), class_ptr, &object_name);
        out.push(ItemSnapshot {
            owner_inv: inv.addr(),
            item_id1: raw_id as u32,
            item_id2: (raw_id >> 32) as u32,
            quantity,
            display_name,
            class_name,
            object_name,
            is_engram,
            is_equipped,
            is_blueprint,
        });
    }
    Ok(out)
}

pub(super) fn list_transferable(f: &Fns, pc: *mut c_void) -> AgentResponse {
    let Some(survivor) = crate::ue::player_character(pc) else {
        return no_pawn();
    };
    let own_inv: *mut c_void = read_or(survivor.ptr().cast_const(), AShooterCharacter_MyInventoryComponent);
    if !valid(own_inv.cast_const()) {
        return AgentResponse::err("survivor inventory component not ready yet; try again in the world");
    }
    let own_items = match read_inventory_items(f, own_inv) {
        Ok(v) => v,
        Err(e) => return AgentResponse::err(format!("own inventory unreadable: {e}")),
    };
    let remote = remote_container_meta(f, pc);
    let remote_items = match &remote {
        Some((ptr, _)) => match read_inventory_items(f, *ptr) {
            Ok(v) => v,
            Err(e) => return AgentResponse::err(format!("remote inventory unreadable: {e}")),
        },
        None => Vec::new(),
    };
    let mut r = AgentResponse::ok();
    r.text = Some(format_transfer_list(&own_items, remote.as_ref().map(|(_, m)| m), &remote_items));
    r
}

/// Only hold an identifier across frames. Never retain game pointers or
/// retransmit a request while replication catches up with the local UI.
pub(crate) struct StackWait(TransferSpec);

impl StackWait {
    pub(crate) fn parse(args: &str) -> Result<Self, String> {
        // Validate the named inventory as the source of a possible next
        // operation. Resolving a source is read-only.
        let (dir, rest) = if let Some(rest) = args.strip_prefix("remote:") {
            (TransferDir::Withdraw, rest)
        } else if let Some(rest) = args.strip_prefix("own:") {
            (TransferDir::Deposit, rest)
        } else {
            return Err("expected stack:own: or stack:remote:".into());
        };
        let spec = parse_transfer_spec(dir, rest)?;
        if !matches!(spec.selector, ItemSelector::Id(..)) || spec.qty.is_none() {
            return Err("a stack wait requires the exact item ID and quantity".into());
        }
        Ok(Self(spec))
    }

    pub(super) fn matches(&self, own_addr: usize, own: &[ItemSnapshot], remote: &ContainerMeta, other: &[ItemSnapshot]) -> bool {
        remote.actor_name.eq_ignore_ascii_case(&self.0.target) &&
            resolve_transfer(&self.0, own_addr, own, Some(remote), other)
                .is_ok_and(|r| r.item.quantity == r.quantity)
    }

    pub(crate) fn observe(&self, pc: *mut c_void) -> Option<AgentResponse> {
        if !valid(pc.cast_const()) { return Some(no_pc()); }
        let Some(f) = fns() else { return Some(AgentResponse::err("missing game symbols")); };
        let Some(survivor) = crate::ue::player_character(pc) else { return Some(no_pawn()); };
        let inv: *mut c_void = read_or(survivor.ptr().cast_const(), AShooterCharacter_MyInventoryComponent);
        let Some((other, remote)) = remote_container_meta(f, pc) else {
            return Some(AgentResponse::err("container closed while waiting for the stack"));
        };
        if !valid(inv.cast_const()) || !remote.actor_name.eq_ignore_ascii_case(&self.0.target) {
            return Some(AgentResponse::err("inventory changed while waiting for the stack"));
        }
        match (read_inventory_items(f, inv), read_inventory_items(f, other)) {
            (Ok(a), Ok(b)) => self.matches(inv.addr(), &a, &remote, &b).then(AgentResponse::ok),
            (Err(e), _) | (_, Err(e)) => Some(AgentResponse::err(e)),
        }
    }
}

pub(super) fn execute_transfer(f: &Fns, pc: *mut c_void, spec: &TransferSpec) -> AgentResponse {
    let Some(survivor) = crate::ue::player_character(pc) else {
        return no_pawn();
    };
    let own_inv: *mut c_void = read_or(survivor.ptr().cast_const(), AShooterCharacter_MyInventoryComponent);
    if !valid(own_inv.cast_const()) {
        return AgentResponse::err("survivor inventory component not ready yet; try again in the world");
    }
    let own_items = match read_inventory_items(f, own_inv) {
        Ok(v) => v,
        Err(e) => return AgentResponse::err(format!("own inventory unreadable: {e}")),
    };
    let remote = remote_container_meta(f, pc);
    let remote_items = match &remote {
        Some((ptr, _)) => match read_inventory_items(f, *ptr) {
            Ok(v) => v,
            Err(e) => return AgentResponse::err(format!("remote inventory unreadable: {e}")),
        },
        None => Vec::new(),
    };
    let resolved = match resolve_transfer(spec, own_inv.addr(), &own_items, remote.as_ref().map(|(_, m)| m), &remote_items) {
        Ok(r) => r,
        Err(e) => return AgentResponse::err(e),
    };
    let Some((remote_inv_ptr, _)) = remote else {
        return AgentResponse::err("remote container closed before dispatch");
    };
    debug_assert_eq!(remote_inv_ptr.addr(), resolved.remote_inv_addr);
    let raw_id = resolved.item.packed_id();
    match resolved.dir {
        TransferDir::Deposit => {
            let Some(call) = f.transfer_to_remote else {
                return AgentResponse::err("ServerTransferToRemoteInventory not in this build's symbols");
            };
            // Stock UUI_Inventory::TransferItem signature: (pc, ViewingInventoryComp, ItemID, bAlsoEquip, requestedQuantity).
            unsafe { call(pc, remote_inv_ptr, raw_id, spec.equip, resolved.quantity) };
        }
        TransferDir::Withdraw => {
            let Some(call) = f.transfer_from_remote else {
                return AgentResponse::err("ServerTransferFromRemoteInventory not in this build's symbols");
            };
            // Stock UUI_Inventory::TransferItem signature: (pc, ViewingInventoryComp, ItemID, requestedQuantity, toSlotIndex=-1, bEquipItem=false).
            unsafe { call(pc, remote_inv_ptr, raw_id, resolved.quantity, -1, false) };
        }
    }
    let mut r = AgentResponse::ok();
    r.text = Some(format_dispatch_text(&resolved));
    r
}

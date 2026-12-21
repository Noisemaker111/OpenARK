//! `UPrimalInventoryComponent` / `UPrimalItem` reads and calls on the Linux server: item lists,
//! recipes, craft queues, crafting counts and ARK's own remote-inventory transfers. Game thread only.
use crate::offsets::{
    FRAME_LOCALS, FRAME_NODE, OBJ_CLASS, OBJ_OUTER, PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY, PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY_PROLOGUE,
    PROP_LINK_NEXT, PROP_OFFSET, SERVER_TRANSFER_FROM_REMOTE_INV_IMPL, SERVER_TRANSFER_FROM_REMOTE_INV_IMPL_PROLOGUE,
    SERVER_TRANSFER_TO_REMOTE_INV_IMPL, SERVER_TRANSFER_TO_REMOTE_INV_IMPL_PROLOGUE, SLOT_PROCESS_EVENT, STRUCT_PROPERTY_LINK,
    STRUCT_SUPER, prologue_ok,
};
use crate::reflect;
use crate::ue::{is_canonical_ptr, is_valid_uobj};
use crate::world::find_function;
use std::sync::OnceLock;

/// True when the native inventory functions this module calls match this server build.
pub fn natives_ok() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| unsafe {
        prologue_ok(PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY, PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY_PROLOGUE)
            && prologue_ok(SERVER_TRANSFER_TO_REMOTE_INV_IMPL, SERVER_TRANSFER_TO_REMOTE_INV_IMPL_PROLOGUE)
            && prologue_ok(SERVER_TRANSFER_FROM_REMOTE_INV_IMPL, SERVER_TRANSFER_FROM_REMOTE_INV_IMPL_PROLOGUE)
    })
}

pub fn valid(obj: usize) -> bool {
    unsafe { is_valid_uobj(obj) }
}

/// The actor an inventory component belongs to (its outer object), 0 when unknown.
pub fn owner(inv: usize) -> usize {
    if !valid(inv) {
        return 0;
    }
    let outer = unsafe { *((inv + OBJ_OUTER) as *const usize) };
    if valid(outer) { outer } else { 0 }
}

/// `(name, offset)` of each parameter of a `UFunction`, in property-link order.
pub fn ufunction_params(func: usize) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if !is_canonical_ptr(func) {
        return out;
    }
    let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
    while is_canonical_ptr(p) && out.len() < 32 {
        let off = unsafe { *((p + PROP_OFFSET) as *const i32) };
        out.push((reflect::obj_name(p), off.max(0) as usize));
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    out
}

/// The parameter block of an exec thunk's `FFrame` when that frame runs `func`.
pub fn rpc_locals(stack: usize, func: usize) -> Option<usize> {
    if !is_canonical_ptr(stack) || func == 0 || unsafe { *((stack + FRAME_NODE) as *const usize) } != func {
        return None;
    }
    Some(unsafe { *((stack + FRAME_LOCALS) as *const usize) }).filter(|&l| is_canonical_ptr(l))
}

/// Reads a `T` parameter at `off` in a parameter block from [`rpc_locals`].
pub fn param<T: Copy>(locals: usize, off: usize) -> T {
    unsafe { *((locals + off) as *const T) }
}

/// The live items in an inventory's `InventoryItems`.
pub fn items(inv: usize) -> Vec<usize> {
    let Some(off) = reflect::offset(inv, "InventoryItems") else { return Vec::new() };
    let data = unsafe { *((inv + off) as *const *const usize) };
    let num = unsafe { *((inv + off + 8) as *const i32) };
    if data.is_null() || !(0..=4096).contains(&num) {
        return Vec::new();
    }
    (0..num as usize).map(|i| unsafe { *data.add(i) }).filter(|&it| valid(it)).collect()
}

/// `FItemNetID` as one `u64` (`ItemID1` low, `ItemID2` high), the way it is passed by value.
pub fn item_id(item: usize) -> u64 {
    reflect::get::<u64>(item, "ItemID").unwrap_or(0)
}

pub fn find_item(inv: usize, id: u64) -> usize {
    items(inv).into_iter().find(|&it| item_id(it) == id).unwrap_or(0)
}

pub fn quantity(item: usize) -> i32 {
    reflect::get::<i32>(item, "ItemQuantity").unwrap_or(0)
}

/// The object's class first, then each superclass.
pub fn class_chain(obj: usize) -> Vec<usize> {
    if !valid(obj) {
        return Vec::new();
    }
    reflect::class_chain(unsafe { *((obj + OBJ_CLASS) as *const usize) })
}

/// A stack that can be moved as a crafting resource: not a blueprint, engram or equipped item.
pub fn is_resource(item: usize) -> bool {
    !reflect::get_bool(item, "bIsBlueprint").unwrap_or(true)
        && !reflect::get_bool(item, "bIsEngram").unwrap_or(true)
        && !reflect::get_bool(item, "bEquippedItem").unwrap_or(true)
}

/// `(resource class, exact class only)` per recipe line, in `BaseCraftingResourceRequirements` order.
pub fn recipe(item: usize) -> Vec<(usize, bool)> {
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
            (if is_canonical_ptr(cls) { cls } else { 0 }, ex)
        })
        .collect()
}

/// The `UFunction` named `name` on `obj`'s class or the nearest superclass that declares it.
fn find_function_in_chain(obj: usize, name: &str) -> usize {
    let mut cls = reflect::obj_class(obj);
    for _ in 0..32 {
        if !is_canonical_ptr(cls) {
            return 0;
        }
        let f = find_function(cls, name);
        if f != 0 {
            return f;
        }
        cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
    }
    0
}

/// Calls the one-argument reflected function `name` on `obj` through `ProcessEvent` (ARK's own
/// code, Blueprint overrides included) and reads its `ReturnValue`; `None` when it isn't there.
fn call_one<A: Copy, R: Copy>(obj: usize, name: &str, arg: A) -> Option<R> {
    let f = find_function_in_chain(obj, name);
    let ps = ufunction_params(f);
    let a = ps.iter().find(|p| p.0 != "ReturnValue")?.1;
    let r = ps.iter().find(|p| p.0 == "ReturnValue")?.1;
    let mut buf = [0u64; 8];
    let bytes = size_of_val(&buf);
    if a + size_of::<A>() > bytes || r + size_of::<R>() > bytes {
        return None;
    }
    let base = buf.as_mut_ptr() as usize;
    unsafe {
        *((base + a) as *mut A) = arg;
        let vt = *(obj as *const *const usize);
        let process: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
        process(obj, f, base);
        Some(*((base + r) as *const R))
    }
}

/// `UPrimalItem::GetCraftingResourceRequirement(index)` (a BlueprintCallable `UFunction`, called
/// through `ProcessEvent`): how many of recipe line `index` one craft takes.
pub fn crafting_requirement(item: usize, index: usize) -> i32 {
    call_one::<i32, i32>(item, "GetCraftingResourceRequirement", index as i32).unwrap_or(0)
}

/// ARK's own `UPrimalInventoryComponent::RemoteInventoryAllowViewing(PC)`: whether this player may
/// open `inv` right now (tribe, ownership, range, locks: the check ARK runs when they open it).
pub fn allow_viewing(inv: usize, pc: usize) -> bool {
    valid(inv) && valid(pc) && call_one::<usize, u8>(inv, "RemoteInventoryAllowViewing", pc).is_some_and(|b| b != 0)
}

/// The count `UPrimalItem::MeetBlueprintCraftingRequirements` sees for one resource class:
/// `GetItemTemplateQuantity(class, null, bIgnoreBlueprints, bCheckValidForCrafting, exact, false)`.
pub fn crafting_stock(inv: usize, class: usize, exact: bool) -> i32 {
    if !natives_ok() || !valid(inv) || !is_canonical_ptr(class) {
        return 0;
    }
    type F = extern "C" fn(usize, usize, usize, u32, u32, u32, u32) -> i32;
    let f: F = unsafe { std::mem::transmute(PRIMAL_INV_GET_ITEM_TEMPLATE_QUANTITY) };
    f(inv, class, 0, 1, 1, u32::from(exact), 0)
}

/// `(ItemID, Quantity, bIsRepair)` of each entry in an inventory's `ItemCraftQueueEntries`.
pub fn craft_queue(inv: usize) -> Vec<(u64, i32, bool)> {
    let Some((off, size, ustruct)) = reflect::struct_array_info(inv, "ItemCraftQueueEntries") else {
        return Vec::new();
    };
    let id_off = reflect::struct_field_offset(ustruct, "ItemID").unwrap_or(0);
    let qty_off = reflect::struct_field_offset(ustruct, "Quantity").unwrap_or(8);
    let repair = reflect::struct_bool_spec(ustruct, "bIsRepair");
    let data = unsafe { *((inv + off) as *const usize) };
    let num = unsafe { *((inv + off + 8) as *const i32) };
    if data == 0 || !(0..=1024).contains(&num) {
        return Vec::new();
    }
    (0..num as usize)
        .map(|i| {
            let e = data + i * size;
            let is_repair = repair.is_some_and(|(o, m)| unsafe { *((e + o) as *const u8) } & m != 0);
            unsafe { (std::ptr::read_unaligned((e + id_off) as *const u64), *((e + qty_off) as *const i32), is_repair) }
        })
        .collect()
}

/// How many crafts of this item are queued (`UPrimalItem::CraftQueue`), 0 when not reflected.
pub fn crafts_queued(item: usize) -> i32 {
    reflect::get::<u16>(item, "CraftQueue").map_or(0, i32::from)
}

/// ARK's own `ServerTransferToRemoteInventory`: `qty` of the player's stack `id` into `inv`.
pub fn transfer_to_remote(pc: usize, inv: usize, id: u64, qty: i32) -> bool {
    if !natives_ok() || !valid(pc) || !valid(inv) || qty <= 0 {
        return false;
    }
    type F = extern "C" fn(usize, usize, u64, u32, i32);
    let f: F = unsafe { std::mem::transmute(SERVER_TRANSFER_TO_REMOTE_INV_IMPL) };
    f(pc, inv, id, 0, qty);
    true
}

/// ARK's own `ServerTransferFromRemoteInventory`: `qty` of `inv`'s stack `id` back to the player.
pub fn transfer_from_remote(pc: usize, inv: usize, id: u64, qty: i32) -> bool {
    if !natives_ok() || !valid(pc) || !valid(inv) || qty <= 0 {
        return false;
    }
    type F = extern "C" fn(usize, usize, u64, i32, i32, u32);
    let f: F = unsafe { std::mem::transmute(SERVER_TRANSFER_FROM_REMOTE_INV_IMPL) };
    f(pc, inv, id, qty, -1, 0);
    true
}

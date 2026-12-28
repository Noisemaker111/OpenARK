//! A tame's inventory and saddle, which `FARKDinoData` does not carry (see `docs/dino-books.md`):
//! destroying a dino destroys every item on it. These are the calls stock's cryopod makes for them.
//! Game thread only.

use crate::inventory::items;
use crate::reflect;
use crate::reflect_call::call_raw;
use crate::ue::{WeakPtr, free_ue_fstring, is_canonical_ptr, is_valid_uobj, weak_get, write_ue_bytes};
use crate::world::{class_cdo, find_shooter_class, for_each_actor_while, item_id_of, remove_item};

const MAX_BYTES: usize = 4 << 20;

/// `MyInventoryComponent`, 0 for a creature without one.
pub fn inventory(dino: usize) -> usize {
    reflect::get::<usize>(dino, "MyInventoryComponent").filter(|&i| unsafe { is_valid_uobj(i) }).unwrap_or(0)
}

/// Engrams are the creature's known recipes, not things anyone owns.
fn real(item: &usize) -> bool {
    (unsafe { is_valid_uobj(*item) }) && reflect::get_bool(*item, "bIsEngram") != Some(true)
}

/// What the creature wears: saddle, costume, attachments.
pub fn worn(inv: usize) -> Vec<usize> {
    if inv == 0 {
        return Vec::new();
    }
    reflect::object_array(inv, "EquippedItems", 4096).unwrap_or_default().into_iter().filter(real).collect()
}

/// What it carries.
pub fn carried(inv: usize) -> Vec<usize> {
    if inv == 0 {
        return Vec::new();
    }
    items(inv).into_iter().filter(real).collect()
}

/// `UPrimalItem::CanDrop`.
pub fn can_drop(item: usize) -> Result<bool, String> {
    call_raw(item, "CanDrop", &[1], |_, _| Ok(()), |at, base| unsafe { *base.add(at[0]) != 0 })
}

/// `UPrimalItem::GetItemBytes`: the whole `FItemNetInfo`, so quality, stats, durability, skin,
/// colours and custom data.
pub fn bytes(item: usize) -> Result<Vec<u8>, String> {
    call_raw(item, "GetItemBytes", &[16], |_, _| Ok(()), |at, base| unsafe {
        let array = base as usize + at[0];
        let ptr = *(array as *const usize);
        let len = *((array + 8) as *const i32);
        let out = (is_canonical_ptr(ptr) && len > 0 && len as usize <= MAX_BYTES)
            .then(|| std::slice::from_raw_parts(ptr as *const u8, len as usize).to_vec());
        free_ue_fstring(array);
        out
    })?
    .ok_or_else(|| "GetItemBytes returned nothing".into())
}

/// Takes a worn or carried item out of `inv` without dropping it.
pub fn take(inv: usize, item: usize) -> bool {
    item_id_of(item).is_some_and(|id| remove_item(inv, id, true, false))
}

/// Recreates an item from [`bytes`] (`UPrimalItem::CreateFromBytes`) and puts it in `inv`, worn if
/// `equip`.
pub fn give(inv: usize, data: &[u8], equip: bool) -> Result<(), String> {
    let cdo = class_cdo(find_shooter_class("PrimalItem"));
    let item = call_raw(
        cdo,
        "CreateFromBytes",
        &[16, 8],
        |at, base| unsafe { write_ue_bytes(base as usize + at[0], data) },
        |at, base| unsafe {
            free_ue_fstring(base as usize + at[0]);
            std::ptr::read_unaligned(base.add(at[1]).cast::<usize>())
        },
    )?;
    if !unsafe { is_valid_uobj(item) } {
        return Err("its item cannot be made here (is the mod loaded?)".into());
    }
    // anItem, bEquipItem, bAddToSlot, bDontStack, bShowHUDNotification, bDontRecalcSpoilingTime,
    // bForceIncompleteStacking, OwnerPlayer, bClampStats, InsertAfterItem, bInsertAtItemInstead, return.
    let added = call_raw(
        inv,
        "AddItemObjectEx",
        &[8, 1, 1, 1, 1, 1, 1, 8, 1, 8, 1, 8],
        |at, base| unsafe {
            std::ptr::write_unaligned(base.add(at[0]).cast::<usize>(), item);
            *base.add(at[1]) = u8::from(equip);
            *base.add(at[3]) = 1;
            Ok(())
        },
        |at, base| unsafe { std::ptr::read_unaligned(base.add(at[11]).cast::<usize>()) },
    )?;
    if !unsafe { is_valid_uobj(added) } || (equip && !worn(inv).contains(&added)) {
        return Err(if equip { "it would not go back on".into() } else { "it would not go back in".into() });
    }
    Ok(())
}

/// `UPrimalInventoryComponent::BPDropInventoryDeposit`: moves what can be dropped into a bag at the
/// owner's feet that is destroyed at world time `destroy_at`. It takes worn items too, so take those
/// off first. It reports nothing: look at what is left to know whether the bag was made.
pub fn drop_bag(inv: usize, destroy_at: f64) -> Result<(), String> {
    // DestroyAtTime, OverrideMaxItemsDropped, bOverrideDepositLocation, DepositLocationOverride.
    call_raw(
        inv,
        "BPDropInventoryDeposit",
        &[8, 4, 1, 12],
        |at, base| unsafe {
            std::ptr::write_unaligned(base.add(at[0]).cast::<f64>(), destroy_at);
            std::ptr::write_unaligned(base.add(at[1]).cast::<i32>(), -1);
            Ok(())
        },
        |_, _| (),
    )
}

/// Whether anything is built on this creature's platform saddle: every such structure names it in
/// `SaddleDino`.
pub fn has_platform_structures(world: usize, dino: usize) -> bool {
    if reflect::get_bool(dino, "bSupportsSaddleStructures") != Some(true) {
        return false;
    }
    let mut found = false;
    for_each_actor_while(world, |actor| {
        found = reflect::is_a(actor, "PrimalStructure")
            && reflect::get::<WeakPtr>(actor, "SaddleDino").is_some_and(|w| weak_get(&w) == dino);
        !found
    });
    found
}

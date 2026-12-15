//! `UPrimalInventoryComponent` and `UPrimalItem` native C++ thunks backed by
//! `ark-gameplay::inventory::Inventory` and `ark-gameplay::inventory::PrimalItem`.

use crate::host::ArkNativeHost;
use ark_bpvm::{ObjectId, Value, Vec3, VmError, VmHost};
use ark_gameplay::inventory::{EquipmentSlot, ItemStat, PrimalItem};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        // PrimalInventoryComponent
        "getitemtemplatequantity"
            | "bpincrementitemtemplatequantity"
            | "removeitem"
            | "getequippeditemoftype"
            | "finditem"
            | "finditemoftemplate"
            | "bpgetitemoftemplate"
            | "bpfinditemwithid"
            | "additem"
            | "additemobject"
            | "bpadditem"
            | "bpadditemwithinfo"
            | "inventoryrefresh"
            | "bpremoveitemoftemplate"
            | "gettotalweight"
            | "getmaxinventoryweight"
            | "getinventoryitemcount"
            | "hasitemoftemplate"
            | "getallitems"
            | "getequippeditems"
            | "dropitem"
            | "equipitem"
            | "isinventoryfull"
            // PrimalItem
            | "getcustomitemdata"
            | "setcustomitemdata"
            | "getinitializeitemownerinventory"
            | "getownerinventory"
            | "getitemquantity"
            | "setitemquantity"
            | "incrementitemquantity"
            | "getitemstatmodifier"
            | "getdurabilitypercentage"
            | "getspoilingtime"
            | "getclassweight"
            | "isblueprint"
            | "isengram"
            | "canstackwithitem"
            | "bpgetdescriptivename"
            | "removeitemfrominventory"
            | "addnewitem"
            | "updateditem"
            | "getownerplayer"
            | "getweaponclipammo"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

fn equipment_slot_from_u8(v: u8) -> Option<EquipmentSlot> {
    match v {
        0 => Some(EquipmentSlot::Hat),
        1 => Some(EquipmentSlot::Shirt),
        2 => Some(EquipmentSlot::Pants),
        3 => Some(EquipmentSlot::Boots),
        4 => Some(EquipmentSlot::Gloves),
        5 => Some(EquipmentSlot::DinoSaddle),
        6 => Some(EquipmentSlot::Shield),
        _ => None,
    }
}

fn item_stat_from_u8(v: u8) -> Option<ItemStat> {
    match v {
        0 => Some(ItemStat::GenericQuality),
        1 => Some(ItemStat::Armor),
        2 => Some(ItemStat::MaxDurability),
        3 => Some(ItemStat::WeaponDamagePercent),
        4 => Some(ItemStat::WeaponClipAmmo),
        5 => Some(ItemStat::HypothermalInsulation),
        6 => Some(ItemStat::Weight),
        7 => Some(ItemStat::HyperthermalInsulation),
        _ => None,
    }
}

fn class_arg_name(val: &Value) -> String {
    match val {
        Value::Class(Some(c)) => c.clone(),
        other => other.as_str_value(),
    }
}

pub fn call(
    host: &mut ArkNativeHost,
    target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let v: Option<Value> = match lower_name {
        // --- UPrimalInventoryComponent ---
        "getitemtemplatequantity" => {
            // GetItemTemplateQuantity(ItemClass, bIgnoreBlueprints, bCheckExactClass, ...) -> int
            let cls = class_arg_name(&a(args, 0));
            let resolved = host.mods.resolve_item_class(&cls);
            let qty = target
                .and_then(|id| host.inventories.get(&id))
                .map_or(0, |inv| {
                    let q1 = inv.count_item(&cls);
                    if q1 > 0 || resolved == cls { q1 } else { inv.count_item(&resolved) }
                });
            Some(Value::Int(qty as i32))
        }
        "bpincrementitemtemplatequantity" => {
            // BPIncrementItemTemplateQuantity(ItemTemplate, Amount, bReplicateToClient, bIsBlueprint, ...) -> int
            let cls = class_arg_name(&a(args, 0));
            let delta = a(args, 1).as_i32();
            let is_bp = args.get(3).is_some_and(Value::as_bool);
            let mut result_qty = 0i32;
            if let Some(inv_id) = target {
                let global_spoil = host.rules.global_spoiling_time_multiplier;
                let inv = host.ensure_inventory(inv_id);
                if delta > 0 {
                    let mut item = PrimalItem::resource(0, cls.clone(), delta as u32, 100, 0.1);
                    item.is_blueprint = is_bp;
                    let leftover = inv.add_item(item, global_spoil);
                    result_qty = (delta as u32).saturating_sub(leftover) as i32;
                } else if delta < 0 {
                    let mut to_remove = delta.unsigned_abs();
                    let mut removed = 0u32;
                    for item in &mut inv.items {
                        if item.class_name.eq_ignore_ascii_case(&cls) && to_remove > 0 {
                            let take = item.quantity.min(to_remove);
                            item.quantity -= take;
                            to_remove -= take;
                            removed += take;
                        }
                    }
                    inv.items.retain(|i| i.quantity > 0);
                    result_qty = -(removed as i32);
                }
            }
            Some(Value::Int(result_qty))
        }
        "removeitem" => {
            // RemoveItem(ItemID, bDoNotDrop, bDoNotCallRemoved, bShowHUDNotification, bDoNotDestroy) -> bool
            let mut removed = false;
            if let Some(inv_id) = target {
                let target_item_arg = a(args, 0);
                let item_id_u64 = match &target_item_arg {
                    Value::Struct { .. } => {
                        let id1 = target_item_arg.get_struct_field("ItemID1").as_i32() as u32;
                        let id2 = target_item_arg.get_struct_field("ItemID2").as_i32() as u32;
                        (u64::from(id1) << 32) | u64::from(id2)
                    }
                    Value::Object(Some(oid)) => oid.0,
                    other => other.as_i64() as u64,
                };
                if let Some(inv) = host.inventories.get_mut(&inv_id) {
                    let before = inv.items.len();
                    inv.items.retain(|i| i.id != item_id_u64);
                    if inv.items.len() != before {
                        removed = true;
                    } else {
                        let before_eq = inv.equipped.len();
                        inv.equipped.retain(|i| i.id != item_id_u64);
                        removed = inv.equipped.len() != before_eq;
                    }
                }
            }
            Some(Value::Bool(removed))
        }
        "bpremoveitemoftemplate" => {
            let cls = class_arg_name(&a(args, 0));
            let mut need = a(args, 1).as_i32().max(0) as u32;
            let mut removed = 0u32;
            if let Some(inv_id) = target
                && let Some(inv) = host.inventories.get_mut(&inv_id)
            {
                for it in &mut inv.items {
                    if it.class_name.eq_ignore_ascii_case(&cls) && need > 0 {
                        let take = it.quantity.min(need);
                        it.quantity -= take;
                        need -= take;
                        removed += take;
                    }
                }
                inv.items.retain(|i| i.quantity > 0);
            }
            Some(Value::Int(removed as i32))
        }
        "getequippeditemoftype" => {
            // GetEquippedItemOfType(EquipmentType) -> PrimalItem*
            let slot = equipment_slot_from_u8(a(args, 0).as_u8());
            let found = target.and_then(|inv_id| {
                let item_cls = host.inventories.get(&inv_id).and_then(|inv| {
                    inv.equipped
                        .iter()
                        .find(|it| slot.is_some() && it.equip_slot == slot)
                        .map(|it| (it.id, it.class_name.clone()))
                })?;
                Some(host.ensure_item_object(inv_id, item_cls.0, &item_cls.1))
            });
            Some(Value::Object(found))
        }
        "finditem" | "finditemoftemplate" | "bpgetitemoftemplate" => {
            let cls = class_arg_name(&a(args, 0));
            let found = target.and_then(|inv_id| {
                let item_cls = host.inventories.get(&inv_id).and_then(|inv| {
                    inv.items
                        .iter()
                        .find(|it| it.class_name.eq_ignore_ascii_case(&cls))
                        .map(|it| (it.id, it.class_name.clone()))
                })?;
                Some(host.ensure_item_object(inv_id, item_cls.0, &item_cls.1))
            });
            Some(Value::Object(found))
        }
        "bpfinditemwithid" => {
            let wanted = a(args, 0);
            let id_u64 = match &wanted {
                Value::Struct { .. } => {
                    let id1 = wanted.get_struct_field("ItemID1").as_i32() as u32;
                    let id2 = wanted.get_struct_field("ItemID2").as_i32() as u32;
                    (u64::from(id1) << 32) | u64::from(id2)
                }
                other => other.as_i64() as u64,
            };
            let found = target.and_then(|inv_id| {
                let cls = host.inventories.get(&inv_id).and_then(|inv| {
                    inv.items.iter().chain(inv.equipped.iter()).find(|it| it.id == id_u64).map(|it| it.class_name.clone())
                })?;
                Some(host.ensure_item_object(inv_id, id_u64, &cls))
            });
            Some(Value::Object(found))
        }
        "additemobject" => Some(Value::Bool(target.is_some())),
        "inventoryrefresh" | "updateditem" => None,
        "addnewitem" => {
            let cls = class_arg_name(&a(args, 0));
            let inv_id = a(args, 1).as_object().or(target);
            let obj = inv_id.map(|iid| {
                let global_spoil = host.rules.global_spoiling_time_multiplier;
                let inv = host.ensure_inventory(iid);
                let item_id = inv.alloc_id();
                inv.add_item(PrimalItem::resource(item_id, cls.clone(), 1, 100, 0.1), global_spoil);
                host.ensure_item_object(iid, item_id, &cls)
            });
            Some(Value::Object(obj))
        }
        "getownerplayer" => {
            let owner = target
                .and_then(|id| host.get_owner(id))
                .and_then(|inv| host.get_owner(inv).or(Some(inv)));
            Some(Value::Object(owner))
        }
        "getweaponclipammo" => {
            let ammo = target
                .and_then(|id| host.get_property(id, "ItemQuantity").ok())
                .map_or(0, |v| v.as_i32());
            Some(Value::Int(ammo))
        }
        "additem" | "bpadditem" | "bpadditemwithinfo" => {
            let cls = class_arg_name(&a(args, 0));
            let qty = args.get(1).map_or(1, Value::as_i32).max(1) as u32;
            let obj = if let Some(inv_id) = target {
                let global_spoil = host.rules.global_spoiling_time_multiplier;
                let inv = host.ensure_inventory(inv_id);
                let item_id = inv.alloc_id();
                let item = PrimalItem::resource(item_id, cls.clone(), qty, 100, 0.1);
                inv.add_item(item, global_spoil);
                Some(host.ensure_item_object(inv_id, item_id, &cls))
            } else {
                None
            };
            Some(Value::Object(obj))
        }
        "gettotalweight" => {
            let w = target.and_then(|id| host.inventories.get(&id)).map_or(0.0, |i| i.total_weight());
            Some(Value::Float(w))
        }
        "getmaxinventoryweight" => {
            let w = target.and_then(|id| host.inventories.get(&id)).map_or(0.0, |i| i.max_weight);
            Some(Value::Float(w))
        }
        "getinventoryitemcount" => {
            let c = target.and_then(|id| host.inventories.get(&id)).map_or(0, |i| i.items.len() as i32);
            Some(Value::Int(c))
        }
        "hasitemoftemplate" => {
            let cls = class_arg_name(&a(args, 0));
            let has = target.and_then(|id| host.inventories.get(&id)).is_some_and(|i| i.count_item(&cls) > 0);
            Some(Value::Bool(has))
        }
        "getallitems" => {
            let items: Vec<Value> = if let Some(inv_id) = target {
                let list: Vec<(u64, String)> = host
                    .inventories
                    .get(&inv_id)
                    .map(|inv| inv.items.iter().map(|it| (it.id, it.class_name.clone())).collect())
                    .unwrap_or_default();
                list.into_iter()
                    .map(|(iid, cls)| Value::Object(Some(host.ensure_item_object(inv_id, iid, &cls))))
                    .collect()
            } else {
                Vec::new()
            };
            Some(Value::Array(items))
        }
        "getequippeditems" => {
            let items: Vec<Value> = if let Some(inv_id) = target {
                let list: Vec<(u64, String)> = host
                    .inventories
                    .get(&inv_id)
                    .map(|inv| inv.equipped.iter().map(|it| (it.id, it.class_name.clone())).collect())
                    .unwrap_or_default();
                list.into_iter()
                    .map(|(iid, cls)| Value::Object(Some(host.ensure_item_object(inv_id, iid, &cls))))
                    .collect()
            } else {
                Vec::new()
            };
            Some(Value::Array(items))
        }
        "dropitem" => Some(Value::Bool(true)),
        "equipitem" => {
            let item_id = a(args, 0).as_object().map_or(0, |o| o.0);
            let ok = target
                .and_then(|inv_id| host.inventories.get_mut(&inv_id))
                .is_some_and(|inv| inv.equip_item(item_id));
            Some(Value::Bool(ok))
        }
        "isinventoryfull" => {
            let full = target
                .and_then(|inv_id| host.inventories.get(&inv_id))
                .is_some_and(|inv| inv.items.len() >= inv.max_slots);
            Some(Value::Bool(full))
        }

        // --- UPrimalItem ---
        "getcustomitemdata" => {
            // GetCustomItemData(CustomDataName, OutData) -> bool
            let data_name = a(args, 0).as_str_value().to_ascii_lowercase();
            let found = target
                .and_then(|id| host.custom_item_data.get(&id))
                .and_then(|m| m.get(&data_name))
                .cloned();
            if let Some(val) = found {
                if args.len() > 1 {
                    args[1] = val;
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "setcustomitemdata" => {
            // SetCustomItemData(InData) -> bool (struct with CustomDataName)
            let data = a(args, 0);
            let key = data.get_struct_field("CustomDataName").as_str_value().to_ascii_lowercase();
            if let Some(id) = target {
                host.custom_item_data
                    .entry(id)
                    .or_default()
                    .insert(if key.is_empty() { "default".into() } else { key }, data);
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "getinitializeitemownerinventory" | "getownerinventory" => {
            let inv = target.and_then(|id| host.get_owner(id));
            Some(Value::Object(inv))
        }
        "getitemquantity" => {
            let qty = target
                .and_then(|id| host.get_property(id, "ItemQuantity").ok())
                .map_or(1, |v| if matches!(v, Value::None) { 1 } else { v.as_i32() });
            Some(Value::Int(qty))
        }
        "setitemquantity" => {
            let qty = a(args, 0).as_i32().max(0);
            if let Some(id) = target {
                let _ = host.set_property(id, "ItemQuantity", Value::Int(qty));
            }
            None
        }
        "incrementitemquantity" => {
            let delta = a(args, 0).as_i32();
            let next = if let Some(id) = target {
                let cur = host
                    .get_property(id, "ItemQuantity")
                    .ok()
                    .map_or(1, |v| if matches!(v, Value::None) { 1 } else { v.as_i32() });
                let val = (cur + delta).max(0);
                let _ = host.set_property(id, "ItemQuantity", Value::Int(val));
                val
            } else {
                0
            };
            Some(Value::Int(next))
        }
        "getitemstatmodifier" => {
            let stat = item_stat_from_u8(a(args, 0).as_u8());
            let val = match (target, stat) {
                (Some(id), Some(st)) => host.lookup_item(id).map_or(0.0, |it| it.stat_modifier(st)),
                _ => 0.0,
            };
            Some(Value::Float(val))
        }
        "getdurabilitypercentage" => {
            let pct = target.and_then(|id| host.lookup_item(id)).map_or(1.0, |it| {
                if it.max_durability > 0.0 {
                    (it.durability / it.max_durability).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            });
            Some(Value::Float(pct))
        }
        "getspoilingtime" => {
            let secs = target.and_then(|id| host.lookup_item(id)).map_or(0.0, |it| it.remaining_spoil_time);
            Some(Value::Float(secs))
        }
        "getclassweight" => {
            let w = target.and_then(|id| host.lookup_item(id)).map_or(0.0, |it| it.base_weight);
            Some(Value::Float(w))
        }
        "isblueprint" => {
            let bp = target.and_then(|id| host.lookup_item(id)).is_some_and(|it| it.is_blueprint);
            Some(Value::Bool(bp))
        }
        "isengram" => {
            let en = target.and_then(|id| host.lookup_item(id)).is_some_and(|it| it.is_engram);
            Some(Value::Bool(en))
        }
        "canstackwithitem" => {
            let other = a(args, 0).as_object();
            let ok = match (target.and_then(|id| host.lookup_item(id)), other.and_then(|id| host.lookup_item(id))) {
                (Some(a_it), Some(b_it)) => a_it.can_stack_with(&b_it),
                _ => false,
            };
            Some(Value::Bool(ok))
        }
        "bpgetdescriptivename" => {
            let name = target
                .and_then(|id| host.get_class_name(id))
                .unwrap_or_else(|| "PrimalItem".into());
            Some(Value::Str(name))
        }
        "removeitemfrominventory" => {
            if let Some(id) = target {
                host.destroy_actor(id);
            }
            Some(Value::Bool(target.is_some()))
        }
        _ => {
            let _ = Vec3::ZERO;
            return Ok(None);
        }
    };
    Ok(Some(v))
}

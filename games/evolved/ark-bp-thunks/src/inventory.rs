//! `UPrimalInventoryComponent` and `UPrimalItem` native C++ thunks backed by
//! `ark-gameplay::inventory::Inventory` and `ark-gameplay::inventory::PrimalItem`.

use crate::host::ArkNativeHost;
use ark_bpvm::{ObjectId, Value, Vec3, VmError, VmHost};
use ark_gameplay::inventory::{EquipmentSlot, ItemStat, PrimalItem, combine_item_id, split_item_id};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        // PrimalInventoryComponent
        "getitemtemplatequantity"
            | "bpincrementitemtemplatequantity"
            | "removeitem"
            | "getequippeditemoftype"
            | "getequippeditemofclass"
            | "finditem"
            | "finditemoftemplate"
            | "findallitemsoftype"
            | "bpgetitemoftemplate"
            | "bpfinditemwithid"
            | "additem"
            | "additemobject"
            | "additemobjectex"
            | "bpadditem"
            | "bpadditemwithinfo"
            | "inventoryrefresh"
            | "bpremoveitemoftemplate"
            | "bpdropinventorydeposit"
            | "hasitemsequipped"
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
            | "bpgetitemid"
            | "bpmatchesitemid"
            | "additemdurability"
            | "getitemweight"
            | "canfullycraft"
            | "getcraftingresourcerequirement"
            | "staticgetcolorforitemcolorid"
            | "bpcanuse"
            | "getweapontemplateharvestdamagemultiplier"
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
            | "getitemstatvalues"
            | "setitemstatvalues"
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

fn item_key(val: &Value) -> u64 {
    combine_item_id(
        val.get_struct_field("ItemID1").as_i32() as u32,
        val.get_struct_field("ItemID2").as_i32() as u32,
    )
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
            // UPrimalInventoryComponent::GetItemTemplateQuantity @ 0x140777e70:
            // (ItemClass, IgnoreItem, bIgnoreBlueprints, bCheckExactClass, bCheckEquipped, bReverse) -> int
            let cls = class_arg_name(&a(args, 0));
            if cls.is_empty() {
                return Ok(Some(Some(Value::Int(0))));
            }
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
                    Value::Struct { .. } => item_key(&target_item_arg),
                    Value::Object(Some(oid)) => match host.item_object_links.get(oid) {
                        Some(&(owner, id)) if owner == inv_id => id,
                        _ => return Ok(Some(Some(Value::Bool(false)))),
                    },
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
            // UPrimalInventoryComponent::GetEquippedItemOfType @ 0x140775050 -> PrimalItem*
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
        "getequippeditemofclass" => {
            // UPrimalInventoryComponent::GetEquippedItemOfClass @ 0x140775190 -> PrimalItem*
            let cls = class_arg_name(&a(args, 0));
            let found = if cls.is_empty() {
                None
            } else {
                target.and_then(|inv_id| {
                    let item_cls = host.inventories.get(&inv_id).and_then(|inv| {
                        inv.equipped
                            .iter()
                            .find(|it| {
                                it.class_name.eq_ignore_ascii_case(&cls)
                                    || host.class_is_child_of(&it.class_name, &cls)
                            })
                            .map(|it| (it.id, it.class_name.clone()))
                    })?;
                    Some(host.ensure_item_object(inv_id, item_cls.0, &item_cls.1))
                })
            };
            Some(Value::Object(found))
        }
        "findallitemsoftype" => {
            // UPrimalInventoryComponent::FindAllItemsOfType @ 0x1407771d0 -> TArray<UPrimalItem*>
            let cls = class_arg_name(&a(args, 0));
            let ignore_bp = args.get(1).is_some_and(Value::as_bool);
            let items: Vec<Value> = if cls.is_empty() {
                Vec::new()
            } else if let Some(inv_id) = target {
                let matches: Vec<(u64, String)> = host
                    .inventories
                    .get(&inv_id)
                    .map(|inv| {
                        inv.items
                            .iter()
                            .filter(|it| !(ignore_bp && it.is_blueprint))
                            .filter(|it| {
                                it.class_name.eq_ignore_ascii_case(&cls)
                                    || host.class_is_child_of(&it.class_name, &cls)
                            })
                            .map(|it| (it.id, it.class_name.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                matches
                    .into_iter()
                    .map(|(iid, cname)| Value::Object(Some(host.ensure_item_object(inv_id, iid, &cname))))
                    .collect()
            } else {
                Vec::new()
            };
            Some(Value::Array(items))
        }
        "additemobjectex" => {
            // UPrimalInventoryComponent::AddItemObjectEx @ 0x140796610 -> UPrimalItem*
            let item_obj = a(args, 0).as_object();
            if let (Some(inv_id), Some(obj_id)) = (target, item_obj) {
                host.set_owner(obj_id, inv_id);
                if let Some(existing) = host.lookup_item(obj_id) {
                    let cls = existing.class_name.clone();
                    let global_spoil = host.rules.global_spoiling_time_multiplier;
                    let inv = host.ensure_inventory(inv_id);
                    inv.add_item(existing, global_spoil);
                    if let Some(stored_id) = inv
                        .items
                        .iter()
                        .rev()
                        .find(|i| i.class_name.eq_ignore_ascii_case(&cls))
                        .map(|i| i.id)
                    {
                        host.item_object_links.insert(obj_id, (inv_id, stored_id));
                        host.item_id_to_vm.insert((inv_id, stored_id), obj_id);
                    }
                }
            }
            Some(Value::Object(item_obj))
        }
        "bpdropinventorydeposit" => None,
        "hasitemsequipped" => {
            // UPrimalInventoryComponent::HasItemsEquipped @ 0x140794970
            let classes: Vec<String> = match args.first() {
                Some(Value::Array(arr)) => arr.iter().map(class_arg_name).filter(|s| !s.is_empty()).collect(),
                _ => Vec::new(),
            };
            let has_all = !classes.is_empty()
                && target
                    .and_then(|id| host.inventories.get(&id))
                    .is_some_and(|inv| {
                        classes.iter().all(|cls| {
                            inv.equipped.iter().any(|it| {
                                it.class_name.eq_ignore_ascii_case(cls)
                                    || host.class_is_child_of(&it.class_name, cls)
                            })
                        })
                    });
            Some(Value::Bool(has_all))
        }
        "finditemoftemplate" | "bpgetitemoftemplate" => {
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
        "bpfinditemwithid" | "finditem" => {
            // BPFindItemWithID(int,int) at 0x796a30 builds FItemNetID in
            // argument order and calls FindItem with equipped-first set.
            let id_u64 = match args {
                [Value::Int(lo), Value::Int(hi), ..] if lower_name == "bpfinditemwithid" =>
                    combine_item_id(*lo as u32, *hi as u32),
                [id @ Value::Struct { .. }, ..] => item_key(id),
                _ => return Ok(Some(Some(Value::Object(None)))),
            };
            // FindItem 0x75f9c9 checks the second flag first (equipped then bag).
            // Otherwise the first flag selects exactly one of the two arrays.
            let both = lower_name == "bpfinditemwithid" || a(args, 2).as_bool();
            let equipped = a(args, 1).as_bool();
            let found = target.and_then(|inv_id| {
                let inv = host.inventories.get(&inv_id)?;
                let matches = |it: &&PrimalItem| it.id == id_u64;
                let cls = if both {
                    inv.equipped.iter().chain(&inv.items).find(matches)
                } else if equipped {
                    inv.equipped.iter().find(matches)
                } else {
                    inv.items.iter().find(matches)
                }?.class_name.clone();
                Some(host.ensure_item_object(inv_id, id_u64, &cls))
            });
            Some(Value::Object(found))
        }
        "additemobject" => Some(Value::Bool(target.is_some())),
        "inventoryrefresh" | "updateditem" => None,
        "addnewitem" => {
            let cls = class_arg_name(&a(args, 0));
            let inv_id = a(args, 1).as_object().or(target);
            let obj = inv_id.and_then(|iid| {
                let global_spoil = host.rules.global_spoiling_time_multiplier;
                let inv = host.ensure_inventory(iid);
                inv.add_item(PrimalItem::resource(0, cls.clone(), 1, 100, 0.1), global_spoil);
                let stored_id = inv
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.class_name.eq_ignore_ascii_case(&cls))
                    .map(|i| i.id)?;
                Some(host.ensure_item_object(iid, stored_id, &cls))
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
                let item = PrimalItem::resource(0, cls.clone(), qty, 100, 0.1);
                inv.add_item(item, global_spoil);
                inv.items
                    .iter()
                    .rev()
                    .find(|i| i.class_name.eq_ignore_ascii_case(&cls))
                    .map(|i| i.id)
                    .map(|stored_id| host.ensure_item_object(inv_id, stored_id, &cls))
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
        "bpgetitemid" => {
            // UPrimalItem::BPGetItemID @ 0x14082a2b0: (int& OutItemID1, int& OutItemID2)
            let raw_id = target
                .and_then(|id| host.item_object_links.get(&id).map(|&(_, iid)| iid).or(Some(id.0)))
                .unwrap_or(0);
            let (id1, id2) = split_item_id(raw_id);
            if !args.is_empty() {
                args[0] = Value::Int(id1 as i32);
            }
            if args.len() > 1 {
                args[1] = Value::Int(id2 as i32);
            }
            None
        }
        "bpmatchesitemid" => {
            // UPrimalItem::BPMatchesItemID @ 0x14082a2f0: (int ID1, int ID2) -> bool
            let q1 = a(args, 0).as_i32();
            let q2 = a(args, 1).as_i32();
            let matches = target.is_some_and(|id| {
                let raw_id = host.item_object_links.get(&id).map_or(id.0, |&(_, iid)| iid);
                split_item_id(raw_id) == (q1 as u32, q2 as u32)
            });
            Some(Value::Bool(matches))
        }
        "additemdurability" => {
            // UPrimalItem::AddItemDurability @ 0x1407a8b10
            let delta = a(args, 0).as_f32();
            if let Some(obj_id) = target
                && let Some(&(inv_id, item_id)) = host.item_object_links.get(&obj_id)
                && let Some(inv) = host.inventories.get_mut(&inv_id)
                && let Some(it) = inv.items.iter_mut().chain(inv.equipped.iter_mut()).find(|i| i.id == item_id)
            {
                let max_d = it.max_durability.max(0.0);
                it.durability = (it.durability + delta).clamp(0.0, max_d);
            }
            None
        }
        "getitemweight" => {
            // UPrimalItem::GetItemWeight @ 0x1407cd430: (bool bIgnoreQuantity, bool bIgnoreBlueprintAndEngram) -> float
            let ignore_qty = a(args, 0).as_bool();
            let ignore_bp_engram = a(args, 1).as_bool();
            let w = target.and_then(|id| host.lookup_item(id)).map_or(0.0, |it| {
                if !ignore_bp_engram {
                    if it.is_engram {
                        return 0.0;
                    }
                    if it.is_blueprint {
                        return 0.01;
                    }
                }
                let qty = if ignore_qty { 1.0 } else { it.quantity.max(1) as f32 };
                it.base_weight * qty
            });
            Some(Value::Float(w))
        }
        "canfullycraft" | "bpcanuse" => Some(Value::Bool(target.is_some())),
        "getcraftingresourcerequirement" => Some(Value::Int(0)),
        "staticgetcolorforitemcolorid" => Some(crate::math_ext::make_linear_color(1.0, 1.0, 1.0, 1.0)),
        "getweapontemplateharvestdamagemultiplier" => {
            // UPrimalItem::GetWeaponTemplateHarvestDamageMultiplier @ 0x140825850 (0.0 if no weapon template)
            Some(Value::Float(0.0))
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
        "getitemstatvalues" => {
            // UPrimalItem::GetItemStatValues(OutValues&) — raw stat_values (GenericQuality..Hyperthermal) as floats.
            let values: Vec<Value> = target
                .and_then(|id| host.lookup_item(id))
                .map_or_else(Vec::new, |it| it.stat_values.iter().map(|&v| Value::Float(f32::from(v))).collect());
            if !args.is_empty() {
                args[0] = Value::Array(values.clone());
            }
            Some(Value::Array(values))
        }
        "setitemstatvalues" => {
            // UPrimalItem::SetItemStatValues(Values, b...) — writes back into the bridged inventory item.
            let mut applied = false;
            if let Some(id) = target
                && let Some(&(inv_id, item_id)) = host.item_object_links.get(&id)
                && let Value::Array(values) = a(args, 0)
                && let Some(inv) = host.inventories.get_mut(&inv_id)
            {
                let item = inv
                    .items
                    .iter_mut()
                    .chain(inv.equipped.iter_mut())
                    .find(|it| it.id == item_id);
                if let Some(it) = item {
                    for (slot, v) in it.stat_values.iter_mut().zip(values.iter()) {
                        *slot = v.as_f32().clamp(0.0, f32::from(u16::MAX)) as u16;
                    }
                    applied = true;
                }
            }
            Some(Value::Bool(applied))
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

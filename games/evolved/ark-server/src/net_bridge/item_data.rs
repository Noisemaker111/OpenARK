//! Preserve mod settings on both items and learned recipes. The saved
//! ItemNetID follows an item between inventories, unlike a slot or owner.
//! Dynamic object references are resolved at send time, after actor spawn.
use super::{Guid, NetName, NetworkGuid, NetworkRuntime, combine_item_id};
use ark_server_net::item_data::{CustomItemData, CustomItemFields};
use ark_world::{ObjectId, SavedObjRef, World, item_data::saved_item_data};
use std::collections::HashMap;

mod cooked;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct ItemFields {
    records: HashMap<u64, Vec<Record>>,
    pub(super) defaults: HashMap<String, CustomItemFields>,
    pub(super) removal: HashMap<u64, bool>,
}

struct Record {
    data: CustomItemData,
    objects: Vec<Reference>,
    classes: Vec<Reference>,
}

enum Reference {
    Static(NetworkGuid),
    Actor(ObjectId),
}

fn name((name, number): (String, i32)) -> NetName {
    NetName::Dynamic { name, number }
}

impl NetworkRuntime {
    fn item_reference(&mut self, world: &World, source: SavedObjRef) -> Result<Reference, String> {
        match source {
            SavedObjRef::Index(-1) => Ok(Reference::Static(NetworkGuid::INVALID)),
            SavedObjRef::Index(index) => world
                .objects()
                .resolve_save_index(index)
                .map(Reference::Actor)
                .ok_or_else(|| format!("missing saved object {index}")),
            SavedObjRef::Path(raw) => {
                // FName stores e.g. "Class /Script/ShooterGame.PrimalStructureItemContainer".
                // Preserve the package, even if another mod has the same class leaf.
                let path = raw.split_once(' ').map_or(raw.as_str(), |(_, path)| path);
                if !path.starts_with('/') || !path.contains('.') {
                    return Err("unresolved custom data path".into());
                }
                let path = self.rewrite_numeric_mod_path(path);
                Ok(Reference::Static(
                    self.udp.net.guid_cache.register_static_path(&path, Guid::ZERO),
                ))
            }
        }
    }

    pub(crate) fn restore_item_fields(&mut self, world: &World) {
        let store = world.objects();
        let mut fields = HashMap::new();
        let mut removal = HashMap::new();
        for id in store.iter_ids() {
            if !store.is_active(id) {
                continue;
            }
            let has_records = store.properties_of(id).is_some_and(|props| {
                props
                    .iter()
                    .any(|p| world.names().eq_base_ignore_ascii_case(p.name, "CustomItemDatas"))
            });
            let allowed = store.get_bool(id, world.names(), "bAllowRemovalFromInventory");
            if !has_records && allowed.is_none() {
                continue;
            }
            let Some((lo, hi)) = store.get_item_net_id(id, world.names()) else {
                continue;
            };
            if let Some(allowed) = allowed {
                removal.insert(combine_item_id(lo, hi), allowed);
            }
            if !has_records {
                continue;
            }
            let records = saved_item_data(world, id).and_then(|saved| {
                saved
                    .into_iter()
                    .map(|d| {
                        Ok(Record {
                            objects: d
                                .objects
                                .into_iter()
                                .map(|o| self.item_reference(world, o))
                                .collect::<Result<_, _>>()?,
                            classes: d
                                .classes
                                .into_iter()
                                .map(|o| self.item_reference(world, o))
                                .collect::<Result<_, _>>()?,
                            data: CustomItemData {
                                name: d.name.map(name),
                                strings: d.strings,
                                floats: d.floats,
                                names: d.names.into_iter().map(name).collect(),
                                doubles: d.doubles,
                                ..Default::default()
                            },
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()
            });
            // An invalid override must not silently expose the class defaults.
            let records = records.unwrap_or_else(|error| {
                eprintln!("cannot restore custom item {id:?}: {error}");
                Vec::new()
            });
            let key = combine_item_id(lo, hi);
            if fields.insert(key, records).is_some() {
                // Never attribute one item's settings to another on a duplicate ID.
                fields.insert(key, Vec::new());
                eprintln!("ambiguous saved custom item {id:?}");
            }
        }
        self.saved_item_fields = ItemFields {
            records: fields,
            removal,
            defaults: HashMap::new(),
        };
    }

    pub(super) fn custom_item_fields(&mut self, id: u64, class: &str) -> CustomItemFields {
        // UE delta saves omit the entire array when it equals the CDO. A
        // present array replaces it wholesale, even when its count is zero.
        let Some(saved) = self.saved_item_fields.records.get(&id) else {
            return self.cooked_item_fields(class);
        };
        let resolve = |r: &Reference| match r {
            Reference::Static(guid) => *guid,
            Reference::Actor(actor) => self.world_to_net_guid.get(actor).copied().unwrap_or_else(|| {
                eprintln!("unmapped custom item actor {actor:?}");
                NetworkGuid::INVALID
            }),
        };
        let records = saved
            .iter()
            .map(|r| CustomItemData {
                objects: r.objects.iter().map(resolve).collect(),
                classes: r.classes.iter().map(resolve).collect(),
                ..r.data.clone()
            })
            .collect();
        CustomItemFields {
            records,
            ..Default::default()
        }
    }
}

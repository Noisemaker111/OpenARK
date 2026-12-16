//! `.ark` v9 world save loader and exporter (`SaveLoader`).
//!
//! Loads a real `ark_save::Save` into a compact [`World`] (preserving every object's GUID, class,
//! name chain, transform, tagged properties, class-specific extra bytes, and parent/component links)
//! and exports back to `.ark` v9 byte-for-byte identical when no state mutated — and with exact
//! diffs when actors move, properties change, objects spawn/destroy, or the world clock ticks.

use crate::clock::WorldClock;
use crate::names::NameTable;
use crate::store::{ObjectDesc, ObjectFlags, ObjectStore};
use crate::world::World;
use ark_save::{Embedded, Object, ObjectMapEntry, Save, Tag, VERSION};
use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;
use ue_archive::ArkStr;

/// Non-object sections of a `.ark` v9 file preserved across load -> save round-trips.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveEnvelope {
    pub version: i16,
    pub header_zero: i32,
    pub save_count: i32,
    pub data_files: Vec<ArkStr>,
    pub embedded: Vec<Embedded>,
    pub object_map: Vec<ObjectMapEntry>,
    pub hibernation: Vec<u8>,
}

impl Default for SaveEnvelope {
    fn default() -> Self {
        Self {
            version: VERSION,
            header_zero: 0,
            save_count: 0,
            data_files: Vec::new(),
            embedded: Vec::new(),
            object_map: Vec::new(),
            hibernation: Vec::new(),
        }
    }
}

impl SaveEnvelope {
    pub fn heap_bytes(&self) -> usize {
        let ark_str_bytes = |s: &ArkStr| match s {
            ArkStr::Empty => 0,
            ArkStr::Narrow(b) => b.capacity(),
            ArkStr::Wide(u) => u.capacity() * 2,
        };
        let df: usize = self.data_files.capacity() * size_of::<ArkStr>()
            + self.data_files.iter().map(ark_str_bytes).sum::<usize>();
        let emb: usize = self.embedded.capacity() * size_of::<Embedded>()
            + self.embedded.iter().map(|e| {
                ark_str_bytes(&e.path)
                    + e.parts.capacity() * size_of::<Vec<Vec<u8>>>()
                    + e.parts.iter().map(|p| {
                        p.capacity() * size_of::<Vec<u8>>() + p.iter().map(Vec::capacity).sum::<usize>()
                    }).sum::<usize>()
            }).sum::<usize>();
        let om: usize = self.object_map.capacity() * size_of::<ObjectMapEntry>()
            + self.object_map.iter().map(|m| {
                m.names.capacity() * size_of::<ArkStr>() + m.names.iter().map(ark_str_bytes).sum::<usize>()
            }).sum::<usize>();
        df + emb + om + self.hibernation.capacity()
    }
}

/// Summary returned after loading a `.ark` v9 save into a [`World`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadStats {
    pub objects_loaded: usize,
    pub names_loaded: usize,
    pub hierarchy_links: usize,
    pub spatial_actors: usize,
}

/// Stateless loader/exporter bridging `ark-save` and [`World`].
pub struct SaveLoader;

impl SaveLoader {
    /// Reads raw `.ark` v9 bytes from disk and loads them into a [`World`].
    pub fn load_file(path: &Path) -> Result<(World, LoadStats), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::load_bytes(&bytes)
    }

    /// Parses raw `.ark` v9 bytes and loads them into a [`World`].
    pub fn load_bytes(bytes: &[u8]) -> Result<(World, LoadStats), String> {
        let save = ark_save::read(bytes)?;
        Ok(Self::load_save(save))
    }

    /// Consumes a parsed `ark_save::Save` into a compact, indexed [`World`].
    pub fn load_save(save: Save) -> (World, LoadStats) {
        let names = NameTable::from_save_names(save.names);
        let clock = WorldClock::from_save_game_time(save.game_time);
        let envelope = SaveEnvelope {
            version: save.version,
            header_zero: save.header_zero,
            save_count: save.save_count,
            data_files: save.data_files,
            embedded: save.embedded,
            object_map: save.object_map,
            hibernation: save.hibernation,
        };

        let obj_count = save.objects.len();
        let mut approx_props = 0usize;
        let mut approx_prop_bytes = 0usize;
        let mut approx_extra_bytes = 0usize;
        for o in &save.objects {
            approx_props += o.properties.len();
            for p in &o.properties {
                approx_prop_bytes += p.value.len();
            }
            approx_extra_bytes += o.extra.len();
        }

        let mut store = ObjectStore::new();
        store.reserve_for_save(obj_count, approx_props, approx_prop_bytes, approx_extra_bytes);

        for (i, o) in save.objects.into_iter().enumerate() {
            let desc = ObjectDesc {
                guid: o.guid,
                class: o.class,
                is_item: o.is_item,
                names: o.names,
                from_data_file: o.from_data_file,
                data_file_index: o.data_file_index,
                location: o.location,
                scale: [1.0, 1.0, 1.0],
                trailing: o.trailing,
                properties: o.properties,
                extra: o.extra,
                save_index: Some(u32::try_from(i).expect("save object index fits in u32")),
            };
            store.insert(&names, desc);
        }

        let hierarchy_links = store.link_hierarchy_from_names(&names);
        let stats = LoadStats {
            objects_loaded: store.len(),
            names_loaded: names.len(),
            hierarchy_links,
            spatial_actors: store.spatial_grid().len(),
        };
        let world = World::from_parts(names, store, clock, envelope);
        (world, stats)
    }

    /// Exports the live state of `world` to an `ark_save::Save`, remapping any
    /// `ObjectProperty` / `ArrayProperty<ObjectProperty>` save indices whenever
    /// despawned objects shifted later indices (while staying byte-identical when
    /// no object shifted).
    pub fn export_save(world: &World) -> Save {
        let env = world.envelope();
        let order = world.objects().export_order();
        let mut objects = Vec::with_capacity(order.len());
        let mut old_to_new: HashMap<i32, i32> = HashMap::with_capacity(order.len());
        let mut any_shifted = false;
        let mut max_saved_idx: Option<u32> = None;
        let mut saved_count: usize = 0;

        for (new_idx, id) in order.into_iter().enumerate() {
            let Some(slot) = world.objects().slot(id) else { continue };
            let new_i32 = i32::try_from(new_idx).expect("exported object index fits in i32");
            if slot.save_index != u32::MAX {
                let old_i32 = i32::try_from(slot.save_index).expect("save_index fits in i32");
                if old_i32 != new_i32 {
                    any_shifted = true;
                }
                old_to_new.insert(old_i32, new_i32);
                max_saved_idx = Some(max_saved_idx.map_or(slot.save_index, |m| m.max(slot.save_index)));
                saved_count += 1;
            } else if let Ok(slot_i32) = i32::try_from(id.index) {
                if slot_i32 != new_i32 {
                    any_shifted = true;
                }
                old_to_new.entry(slot_i32).or_insert(new_i32);
            }
            let names_chain = world.objects().names_of(id).unwrap_or(&[]).to_vec();
            let properties = world.objects().materialize_properties(id).unwrap_or_default();
            let extra = world.objects().extra_of(id).unwrap_or(&[]).to_vec();
            let location = slot.flags.contains(ObjectFlags::HAS_LOCATION).then_some(slot.ark_loc);
            objects.push(Object {
                guid: slot.guid,
                class: slot.class,
                is_item: slot.is_item,
                names: names_chain,
                from_data_file: slot.from_data_file,
                data_file_index: slot.data_file_index,
                location,
                properties_offset: 0,
                trailing: slot.trailing,
                properties,
                extra,
            });
        }
        if let Some(max_si) = max_saved_idx
            && (max_si as usize + 1) != saved_count
        {
            any_shifted = true;
        }
        let mut save = Save {
            version: env.version,
            header_zero: env.header_zero,
            game_time: world.clock().export_game_time_f32(),
            save_count: env.save_count,
            data_files: env.data_files.clone(),
            embedded: env.embedded.clone(),
            object_map: env.object_map.clone(),
            objects,
            hibernation: env.hibernation.clone(),
            names: world.names().entries().to_vec(),
        };
        if any_shifted {
            Self::remap_object_refs(&mut save, &old_to_new);
        }
        save
    }

    /// Rewrites `ObjectProperty` and `ArrayProperty<ObjectProperty>` index references
    /// inside `save.objects` according to `old_to_new`, replacing deleted indices with `-1`.
    pub fn remap_object_refs(save: &mut Save, old_to_new: &HashMap<i32, i32>) {
        let mut obj_ty_ids: Vec<i32> = Vec::new();
        let mut arr_ty_ids: Vec<i32> = Vec::new();
        for (i, n) in save.names.iter().enumerate() {
            let idx = (i + 1) as i32;
            if n.is_ascii("ObjectProperty") {
                obj_ty_ids.push(idx);
            } else if n.is_ascii("ArrayProperty") {
                arr_ty_ids.push(idx);
            }
        }
        if obj_ty_ids.is_empty() {
            return;
        }
        for obj in &mut save.objects {
            for p in &mut obj.properties {
                if obj_ty_ids.contains(&p.ty.index) {
                    let v = &mut p.value;
                    if v.len() == 4 {
                        let old = i32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                        if old >= 0 {
                            let mapped = old_to_new.get(&old).copied().unwrap_or(-1);
                            v[0..4].copy_from_slice(&mapped.to_le_bytes());
                        }
                    } else if v.len() == 8 {
                        let kind = i32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                        if kind == 0 {
                            let old = i32::from_le_bytes([v[4], v[5], v[6], v[7]]);
                            if old >= 0 {
                                let mapped = old_to_new.get(&old).copied().unwrap_or(-1);
                                v[4..8].copy_from_slice(&mapped.to_le_bytes());
                            }
                        }
                    }
                } else if arr_ty_ids.contains(&p.ty.index)
                    && let Tag::Array(elem_ty) = p.tag
                    && obj_ty_ids.contains(&elem_ty.index)
                {
                    let v = &mut p.value;
                    if v.len() < 4 {
                        continue;
                    }
                    let count = i32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                    if count <= 0 {
                        continue;
                    }
                    let mut pos = 4usize;
                    for _ in 0..count {
                        if pos + 4 > v.len() {
                            break;
                        }
                        let kind = i32::from_le_bytes([v[pos], v[pos + 1], v[pos + 2], v[pos + 3]]);
                        if kind == 0 {
                            if pos + 8 > v.len() {
                                break;
                            }
                            let old = i32::from_le_bytes([v[pos + 4], v[pos + 5], v[pos + 6], v[pos + 7]]);
                            if old >= 0 {
                                let mapped = old_to_new.get(&old).copied().unwrap_or(-1);
                                v[pos + 4..pos + 8].copy_from_slice(&mapped.to_le_bytes());
                            }
                            pos += 8;
                        } else if kind == 1 {
                            // Path reference: kind (4) + FName (8)
                            pos += 12;
                        } else if kind == -1 {
                            pos += 4;
                        } else {
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Exports `world` directly to `.ark` v9 bytes.
    /// Byte-for-byte identical to the source `.ark` when no state mutated.
    pub fn export_bytes(world: &World) -> Vec<u8> {
        ark_save::write(&Self::export_save(world))
    }
}

#[cfg(test)]
mod remap_tests {
    use super::*;
    use ark_save::{NameRef, Property};

    #[test]
    fn remap_object_refs_preserves_owner_inventory_when_earlier_object_despawns() {
        let names = vec![
            ArkStr::new("None"),
            ArkStr::new("Dodo_Character_BP_C"),
            ArkStr::new("PrimalInventoryBP_StorageBox_C"),
            ArkStr::new("PrimalItemResource_Stone_C"),
            ArkStr::new("OwnerInventory"),
            ArkStr::new("ObjectProperty"),
            ArkStr::new("InventoryItems"),
            ArkStr::new("ArrayProperty"),
        ];
        let n = |i: i32| NameRef { index: i, instance: 0 };
        let dodo = Object {
            guid: [1; 16], class: n(2), is_item: 0, names: vec![n(2)],
            from_data_file: 0, data_file_index: 0, location: Some([0.0; 6]),
            properties_offset: 0, trailing: 0, properties: vec![], extra: vec![0, 0, 0, 0],
        };
        let inv = Object {
            guid: [2; 16], class: n(3), is_item: 0, names: vec![n(3)],
            from_data_file: 0, data_file_index: 0, location: None,
            properties_offset: 0, trailing: 0,
            properties: vec![Property {
                name: n(7), ty: n(8), size: 12, index: 0, tag: Tag::Array(n(6)),
                value: [1i32, 0, 2].iter().flat_map(|i| i.to_le_bytes()).collect(),
            }],
            extra: vec![0, 0, 0, 0],
        };
        let item = Object {
            guid: [3; 16], class: n(4), is_item: 1, names: vec![n(4)],
            from_data_file: 0, data_file_index: 0, location: None,
            properties_offset: 0, trailing: 0,
            properties: vec![Property {
                name: n(5), ty: n(6), size: 8, index: 0, tag: Tag::None,
                value: [0i32, 1].iter().flat_map(|i| i.to_le_bytes()).collect(),
            }],
            extra: vec![0, 0, 0, 0],
        };
        let save = Save {
            version: VERSION, header_zero: 0, game_time: 10.0, save_count: 1,
            data_files: vec![], embedded: vec![], object_map: vec![],
            objects: vec![dodo, inv, item], hibernation: vec![], names,
        };
        let (mut world, _) = SaveLoader::load_save(save);
        let dodo_id = world.objects().export_order()[0];
        assert!(world.objects_mut().mark_pending_kill(dodo_id));

        let exported = SaveLoader::export_save(&world);
        assert_eq!(exported.objects.len(), 2);
        // inv moved 1 -> 0, item moved 2 -> 1
        assert_eq!(exported.objects[0].properties[0].value, [1i32, 0, 1].iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>());
        assert_eq!(exported.objects[1].properties[0].value, [0i32, 0].iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>());
    }
}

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
use ark_save::{Embedded, Object, ObjectMapEntry, Save, VERSION};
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

    /// Exports the live state of `world` to an `ark_save::Save`.
    pub fn export_save(world: &World) -> Save {
        let env = world.envelope();
        let order = world.objects().export_order();
        let mut objects = Vec::with_capacity(order.len());
        for id in order {
            let Some(slot) = world.objects().slot(id) else { continue };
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
        Save {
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
        }
    }

    /// Exports `world` directly to `.ark` v9 bytes.
    /// Byte-for-byte identical to the source `.ark` when no state mutated.
    pub fn export_bytes(world: &World) -> Vec<u8> {
        ark_save::write(&Self::export_save(world))
    }
}

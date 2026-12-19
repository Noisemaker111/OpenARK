//! Compact, data-oriented UE 4.5 object store (`ObjectStore`):
//! - Dense generational `ObjectId` arena (8 bytes per handle, weak-ref safe).
//! - Contiguous slabs for name chains, tagged-property metadata, property value bytes, and
//!   class-specific extra bytes — eliminating ~600k+ scattered heap allocations on TheIsland.
//! - Intrusive parent/child hierarchy links (zero per-object `Vec` allocation).
//! - Fast O(1)/indexed lookup by `ObjectId`, class, full name path, GUID, and 2D spatial hash grid.

use crate::names::NameTable;
use std::collections::HashMap;
use std::mem::size_of;
use ue_archive::tagged::{Property, Tag};
use ue_archive::{ArkStr, NameRef, Reader, Writer};

/// Generational handle into [`ObjectStore`]. Safe against ABA / dangling weak references.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId {
    pub index: u32,
    pub generation: u32,
}

impl ObjectId {
    pub const NONE: ObjectId = ObjectId { index: u32::MAX, generation: 0 };

    pub fn is_valid(self) -> bool {
        self.index != u32::MAX
    }
}

/// Coarse UE 4.5 / ASE entity classification for fast subsystem queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ObjectKind {
    Object = 0,
    Actor = 1,
    Dino = 2,
    Character = 3,
    Structure = 4,
    Component = 5,
    Inventory = 6,
    Item = 7,
    DinoStatus = 8,
}

impl ObjectKind {
    /// True when `class_name` represents a live `APrimalStructureItemContainer_SupplyCrate`
    /// (sky drop, cave loot crate, or artifact crate), excluding spawning volumes/managers.
    pub fn is_supply_crate_class(class_name: &str) -> bool {
        (class_name.contains("SupplyCrate") || class_name.contains("ArtifactCrate"))
            && !class_name.contains("Volume")
            && !class_name.contains("Manager")
            && !class_name.contains("Spawner")
            && !class_name.contains("Component")
            && !class_name.contains("Inventory")
    }

    /// Classifies an object from its `.ark` class name, `is_item` flag, and actor transform presence.
    pub fn classify(class_name: &str, is_item: bool, has_location: bool) -> Self {
        if is_item || class_name.contains("PrimalItem") {
            return Self::Item;
        }
        if class_name.contains("DinoCharacterStatus") || class_name.contains("CharacterStatusComponent") {
            return Self::DinoStatus;
        }
        if class_name.contains("Inventory") {
            return Self::Inventory;
        }
        if class_name.contains("Component") {
            return Self::Component;
        }
        if class_name.contains("Controller") {
            return if has_location { Self::Actor } else { Self::Object };
        }
        if class_name.contains("PlayerPawn")
            || class_name.contains("ShooterCharacter")
            || class_name.contains("Human_Character")
        {
            return Self::Character;
        }
        // All `APrimalDinoCharacter` Blueprints — including non-`_BP` subclasses such as
        // `Trilobite_Character_C`, `Leech_Character_C`, `Leech_Character_Diseased_C`,
        // `Euryp_Character_C`, `Ammonite_Character_C`, and `Direbear_Character_Polar_C`.
        if class_name.contains("Dino_Character")
            || class_name.contains("_Character_BP")
            || (class_name.contains("_Character_")
                && !class_name.contains("Buff")
                && !class_name.contains("Weap")
                && !class_name.contains("Proj")
                && !class_name.contains("Corpse"))
        {
            return Self::Dino;
        }
        if class_name.contains("Character") {
            return Self::Character;
        }
        if Self::is_supply_crate_class(class_name) {
            return Self::Structure;
        }
        if !class_name.contains("Volume")
            && !class_name.contains("Manager")
            && !class_name.contains("Spawner")
            && !class_name.contains("Buff")
            && !class_name.contains("Weap")
            && (class_name.contains("Structure")
                || class_name.contains("Wall")
                || class_name.contains("Floor")
                || class_name.contains("Foundation")
                || class_name.contains("Ceiling")
                || class_name.contains("Door")
                || class_name.contains("StorageBox")
                || class_name.contains("Turret")
                || class_name.contains("StandingTorch")
                || class_name.contains("WallTorch")
                || class_name.contains("Campfire")
                || class_name.contains("MortarAndPestle")
                || class_name.contains("SimpleBed")
                || class_name.contains("BunkBed")
                || class_name.contains("BeaverDam")
                || class_name.contains("Forge")
                || class_name.contains("PreservingBin")
                || class_name.contains("Spoiler")
                || class_name.contains("TributeTerminal")
                || class_name.contains("BeeHive")
                || class_name.contains("Pillar")
                || class_name.contains("Ramp")
                || class_name.contains("Stair")
                || class_name.contains("Fence")
                || class_name.contains("Gate")
                || class_name.contains("Window")
                || class_name.contains("Hatchframe")
                || class_name.contains("Trapdoor")
                || class_name.contains("Catwalk")
                || class_name.contains("Ladder")
                || class_name.contains("Vault")
                || class_name.contains("Refrigerator")
                || class_name.contains("Grill")
                || class_name.contains("Fabricator")
                || class_name.contains("Smithy")
                || class_name.contains("ChemBench")
                || class_name.contains("CookingPot")
                || class_name.contains("CompostBin")
                || class_name.contains("CropPlot")
                || class_name.contains("WaterPipe")
                || class_name.contains("ElectricCable")
                || class_name.contains("Generator")
                || class_name.contains("Trough")
                || class_name.contains("Silo")
                || class_name.contains("Teleporter")
                || class_name.contains("Transmitter")
                || class_name.contains("Replicator")
                || class_name.contains("CloningChamber")
                || class_name.contains("DedicatedStorage")
                || class_name.contains("Cryofridge"))
        {
            return Self::Structure;
        }
        if has_location { Self::Actor } else { Self::Object }
    }
}

/// Actor world transform: `.ark` v9 stores `[x, y, z, pitch, yaw, roll]` directly; non-unit scale
/// is stored optionally so unticked save objects keep exact `Option<[f32; 6]>` bits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub location: [f32; 3],
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
}

impl Transform {
    pub const IDENTITY: Self = Self {
        location: [0.0; 3],
        rotation: [0.0; 3],
        scale: [1.0; 3],
    };

    pub fn from_ark_location(l: [f32; 6]) -> Self {
        Self {
            location: [l[0], l[1], l[2]],
            rotation: [l[3], l[4], l[5]],
            scale: [1.0, 1.0, 1.0],
        }
    }

    pub fn to_ark_location(self) -> [f32; 6] {
        [
            self.location[0],
            self.location[1],
            self.location[2],
            self.rotation[0],
            self.rotation[1],
            self.rotation[2],
        ]
    }
}

/// Packed tagged-property metadata entry pointing into `ObjectStore`'s contiguous byte slab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedProperty {
    pub name: NameRef,
    pub ty: NameRef,
    pub index: i32,
    pub tag: Tag,
    pub val_off: u32,
    pub val_len: u32,
}

/// Decoded `ObjectProperty` reference in a `.ark` save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SavedObjRef {
    Index(i32),
    Path(String),
}

/// Lifecycle & persistence bitflags packed into one byte per object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObjectFlags(u8);

impl ObjectFlags {
    pub const ALIVE: u8 = 1 << 0;
    pub const PENDING_KILL: u8 = 1 << 1;
    pub const BEGAN_PLAY: u8 = 1 << 2;
    pub const HAS_LOCATION: u8 = 1 << 3;
    pub const FROM_SAVE: u8 = 1 << 4;
    pub const OVERFLOW_PROPS: u8 = 1 << 5;
    pub const DIRTY: u8 = 1 << 6;

    pub fn contains(self, bit: u8) -> bool {
        self.0 & bit != 0
    }

    pub fn insert(&mut self, bit: u8) {
        self.0 |= bit;
    }

    pub fn remove(&mut self, bit: u8) {
        self.0 &= !bit;
    }
}

/// One dense slot in [`ObjectStore`]. Zero per-object heap allocations in the common case.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ObjectSlot {
    pub generation: u32,
    pub flags: ObjectFlags,
    pub kind: ObjectKind,
    pub guid: [u8; 16],
    pub class: NameRef,
    pub is_item: i32,
    pub from_data_file: i32,
    pub data_file_index: i32,
    pub trailing: i32,
    /// Original 0-based index in the loaded `.ark` save (`u32::MAX` for runtime-spawned objects).
    pub save_index: u32,
    /// Location + rotation (`[x, y, z, pitch, yaw, roll]`); valid iff `HAS_LOCATION` flag is set.
    pub ark_loc: [f32; 6],
    pub scale: [f32; 3],
    /// Slice `[name_off .. name_off + name_len)` in `ObjectStore::name_chains`.
    pub name_off: u32,
    pub name_len: u16,
    /// Slice `[prop_off .. prop_off + prop_len)` in `ObjectStore::prop_entries` (unless `OVERFLOW_PROPS`).
    pub prop_off: u32,
    pub prop_len: u32,
    /// Slice `[extra_off .. extra_off + extra_len)` in `ObjectStore::extra_bytes`.
    pub extra_off: u32,
    pub extra_len: u32,
    /// Intrusive parent/child hierarchy (indices into `slots`, `u32::MAX` = none).
    pub outer: u32,
    pub first_child: u32,
    pub next_sibling: u32,
    pub prev_sibling: u32,
    /// Cached spatial grid cell `(cx, cy)` when registered in the spatial hash.
    pub grid_cell: (i32, i32),
    pub in_grid: bool,
}

const NO_SLOT: u32 = u32::MAX;

/// Default spatial hash cell size: 8,192 Unreal Units (81.92 m, UE4/ASE stasis & relevancy scale).
pub const DEFAULT_SPATIAL_CELL_SIZE: f32 = 8192.0;

/// Fast 2D XY spatial hash grid for actor range queries (`query_radius`, `query_aabb`).
#[derive(Clone, Debug)]
pub struct SpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: HashMap<(i32, i32), Vec<ObjectId>>,
    count: usize,
}

impl Default for SpatialGrid {
    fn default() -> Self {
        Self::new(DEFAULT_SPATIAL_CELL_SIZE)
    }
}

impl SpatialGrid {
    pub fn new(cell_size: f32) -> Self {
        let cell_size = if cell_size.is_finite() && cell_size > 1.0 {
            cell_size
        } else {
            DEFAULT_SPATIAL_CELL_SIZE
        };
        Self {
            cell_size,
            inv_cell_size: 1.0 / cell_size,
            cells: HashMap::new(),
            count: 0,
        }
    }

    #[inline]
    pub fn cell_of(&self, x: f32, y: f32) -> (i32, i32) {
        let cx = if x.is_finite() { (x * self.inv_cell_size).floor() as i32 } else { 0 };
        let cy = if y.is_finite() { (y * self.inv_cell_size).floor() as i32 } else { 0 };
        (cx, cy)
    }

    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    fn insert(&mut self, id: ObjectId, x: f32, y: f32) -> (i32, i32) {
        let cell = self.cell_of(x, y);
        self.cells.entry(cell).or_default().push(id);
        self.count += 1;
        cell
    }

    fn remove(&mut self, id: ObjectId, cell: (i32, i32)) {
        if let Some(bucket) = self.cells.get_mut(&cell)
            && let Some(pos) = bucket.iter().position(|&x| x == id)
        {
            bucket.swap_remove(pos);
            self.count -= 1;
            if bucket.is_empty() {
                self.cells.remove(&cell);
            }
        }
    }

    fn move_actor(&mut self, id: ObjectId, old_cell: (i32, i32), x: f32, y: f32) -> (i32, i32) {
        let new_cell = self.cell_of(x, y);
        if new_cell != old_cell {
            self.remove(id, old_cell);
            self.cells.entry(new_cell).or_default().push(id);
            self.count += 1;
        }
        new_cell
    }

    pub fn heap_bytes(&self) -> usize {
        let map_overhead = self.cells.capacity() * (size_of::<(i32, i32)>() + size_of::<Vec<ObjectId>>() + 8);
        let buckets: usize = self.cells.values().map(|v| v.capacity() * size_of::<ObjectId>()).sum();
        map_overhead + buckets
    }
}

/// Parameters for creating a new object or actor in [`ObjectStore`].
#[derive(Clone, Debug)]
pub struct ObjectDesc {
    pub guid: [u8; 16],
    pub class: NameRef,
    pub is_item: i32,
    pub names: Vec<NameRef>,
    pub from_data_file: i32,
    pub data_file_index: i32,
    pub location: Option<[f32; 6]>,
    pub scale: [f32; 3],
    pub trailing: i32,
    pub properties: Vec<Property>,
    pub extra: Vec<u8>,
    pub save_index: Option<u32>,
}

impl ObjectDesc {
    pub fn actor(class: NameRef, name: NameRef, location: [f32; 6]) -> Self {
        Self {
            guid: [0; 16],
            class,
            is_item: 0,
            names: vec![name],
            from_data_file: 0,
            data_file_index: 0,
            location: Some(location),
            scale: [1.0; 3],
            trailing: 0,
            properties: Vec::new(),
            extra: Vec::new(),
            save_index: None,
        }
    }

    pub fn object(class: NameRef, names: Vec<NameRef>) -> Self {
        Self {
            guid: [0; 16],
            class,
            is_item: 0,
            names,
            from_data_file: 0,
            data_file_index: 0,
            location: None,
            scale: [1.0; 3],
            trailing: 0,
            properties: Vec::new(),
            extra: Vec::new(),
            save_index: None,
        }
    }
}

/// Memory footprint sub-totals for [`ObjectStore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreMemory {
    pub slots_bytes: usize,
    pub name_chains_bytes: usize,
    pub props_meta_bytes: usize,
    pub props_values_bytes: usize,
    pub extra_bytes: usize,
    pub indices_bytes: usize,
    pub spatial_grid_bytes: usize,
}

impl StoreMemory {
    pub fn total(&self) -> usize {
        self.slots_bytes
            + self.name_chains_bytes
            + self.props_meta_bytes
            + self.props_values_bytes
            + self.extra_bytes
            + self.indices_bytes
            + self.spatial_grid_bytes
    }
}

/// Dense, data-oriented arena holding all world objects, components, inventories, items, and actors.
#[derive(Clone, Debug, Default)]
pub struct ObjectStore {
    slots: Vec<ObjectSlot>,
    free_list: Vec<u32>,
    alive_count: usize,
    pending_kill_queue: Vec<ObjectId>,
    /// Packed name-chain storage for all objects (`slot.name_off..+slot.name_len`).
    name_chains: Vec<NameRef>,
    /// Packed property metadata for all objects (`slot.prop_off..+slot.prop_len`).
    prop_entries: Vec<PackedProperty>,
    /// Packed property value bytes for all objects (`entry.val_off..+entry.val_len`).
    prop_bytes: Vec<u8>,
    /// Overflow property lists only for objects whose property count changed after insertion.
    overflow_props: HashMap<u32, Vec<PackedProperty>>,
    /// Packed class-specific extra bytes (`slot.extra_off..+slot.extra_len`).
    extra_bytes: Vec<u8>,
    /// Secondary index: class `NameRef.index` -> live `ObjectId`s.
    by_class: HashMap<i32, Vec<ObjectId>>,
    /// Secondary index: lowercased full name path -> live `ObjectId`s.
    by_path: HashMap<String, Vec<ObjectId>>,
    /// Secondary index: non-zero 16-byte GUID -> live `ObjectId`.
    by_guid: HashMap<[u8; 16], ObjectId>,
    /// Mapping from original `.ark` save object index -> `ObjectId` (for O(1) cross-reference resolution).
    save_index_map: Vec<ObjectId>,
    /// 2D spatial hash grid for actors with transforms.
    spatial: SpatialGrid,
    /// Counts by `ObjectKind` for O(1) stats reporting.
    kind_counts: [usize; 9],
}

impl ObjectStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-allocates contiguous slabs for loading a save of known size (zero reallocation churn).
    pub fn reserve_for_save(&mut self, object_count: usize, approx_prop_entries: usize, approx_prop_bytes: usize, approx_extra_bytes: usize) {
        self.slots.reserve(object_count);
        self.name_chains.reserve(object_count * 2);
        self.prop_entries.reserve(approx_prop_entries);
        self.prop_bytes.reserve(approx_prop_bytes);
        self.extra_bytes.reserve(approx_extra_bytes);
        self.by_path.reserve(object_count);
        self.save_index_map.reserve(object_count);
    }

    pub fn len(&self) -> usize {
        self.alive_count
    }

    pub fn is_empty(&self) -> bool {
        self.alive_count == 0
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn kind_count(&self, kind: ObjectKind) -> usize {
        self.kind_counts[kind as usize]
    }

    pub fn spatial_grid(&self) -> &SpatialGrid {
        &self.spatial
    }

    /// True if `id` refers to a currently alive object (including `pending_kill` until flushed).
    #[inline]
    pub fn is_alive(&self, id: ObjectId) -> bool {
        self.slot(id).is_some()
    }

    /// True if `id` is alive and has NOT been marked pending kill.
    #[inline]
    pub fn is_active(&self, id: ObjectId) -> bool {
        self.slot(id).is_some_and(|s| !s.flags.contains(ObjectFlags::PENDING_KILL))
    }

    #[inline]
    pub fn is_pending_kill(&self, id: ObjectId) -> bool {
        self.slot(id).is_some_and(|s| s.flags.contains(ObjectFlags::PENDING_KILL))
    }

    #[inline]
    pub(crate) fn slot(&self, id: ObjectId) -> Option<&ObjectSlot> {
        let s = self.slots.get(id.index as usize)?;
        (s.generation == id.generation && s.flags.contains(ObjectFlags::ALIVE)).then_some(s)
    }

    #[inline]
    pub(crate) fn slot_mut(&mut self, id: ObjectId) -> Option<&mut ObjectSlot> {
        let s = self.slots.get_mut(id.index as usize)?;
        (s.generation == id.generation && s.flags.contains(ObjectFlags::ALIVE)).then_some(s)
    }

    /// Inserts a new object into the dense arena and updates all secondary indices.
    pub fn insert(&mut self, names: &NameTable, desc: ObjectDesc) -> ObjectId {
        let class_text = names.resolve(desc.class);
        let kind = ObjectKind::classify(&class_text, desc.is_item != 0, desc.location.is_some());

        let name_off = u32::try_from(self.name_chains.len()).expect("name_chains fits in u32");
        let name_len = u16::try_from(desc.names.len()).expect("object name chain fits in u16");
        self.name_chains.extend_from_slice(&desc.names);

        let prop_off = u32::try_from(self.prop_entries.len()).expect("prop_entries fits in u32");
        let prop_len = u32::try_from(desc.properties.len()).expect("prop_len fits in u32");
        for p in desc.properties {
            let val_off = u32::try_from(self.prop_bytes.len()).expect("prop_bytes fits in u32");
            let val_len = u32::try_from(p.value.len()).expect("property value fits in u32");
            self.prop_bytes.extend_from_slice(&p.value);
            self.prop_entries.push(PackedProperty {
                name: p.name,
                ty: p.ty,
                index: p.index,
                tag: p.tag,
                val_off,
                val_len,
            });
        }

        let extra_off = u32::try_from(self.extra_bytes.len()).expect("extra_bytes fits in u32");
        let extra_len = u32::try_from(desc.extra.len()).expect("extra_len fits in u32");
        self.extra_bytes.extend_from_slice(&desc.extra);

        let mut flags = ObjectFlags::default();
        flags.insert(ObjectFlags::ALIVE);
        if desc.location.is_some() {
            flags.insert(ObjectFlags::HAS_LOCATION);
        }
        if desc.save_index.is_some() {
            flags.insert(ObjectFlags::FROM_SAVE);
        }

        let (index, generation) = if let Some(idx) = self.free_list.pop() {
            let next_gen = self.slots[idx as usize].generation.wrapping_add(1).max(1);
            (idx, next_gen)
        } else {
            let idx = u32::try_from(self.slots.len()).expect("object count fits in u32");
            self.slots.push(ObjectSlot {
                generation: 1,
                flags: ObjectFlags::default(),
                kind: ObjectKind::Object,
                guid: [0; 16],
                class: NameRef { index: 0, instance: 0 },
                is_item: 0,
                from_data_file: 0,
                data_file_index: 0,
                trailing: 0,
                save_index: u32::MAX,
                ark_loc: [0.0; 6],
                scale: [1.0; 3],
                name_off: 0,
                name_len: 0,
                prop_off: 0,
                prop_len: 0,
                extra_off: 0,
                extra_len: 0,
                outer: NO_SLOT,
                first_child: NO_SLOT,
                next_sibling: NO_SLOT,
                prev_sibling: NO_SLOT,
                grid_cell: (0, 0),
                in_grid: false,
            });
            (idx, 1)
        };

        let id = ObjectId { index, generation };
        let (grid_cell, in_grid) = match desc.location {
            Some(l) => (self.spatial.insert(id, l[0], l[1]), true),
            None => ((0, 0), false),
        };

        self.slots[index as usize] = ObjectSlot {
            generation,
            flags,
            kind,
            guid: desc.guid,
            class: desc.class,
            is_item: desc.is_item,
            from_data_file: desc.from_data_file,
            data_file_index: desc.data_file_index,
            trailing: desc.trailing,
            save_index: desc.save_index.unwrap_or(u32::MAX),
            ark_loc: desc.location.unwrap_or([0.0; 6]),
            scale: desc.scale,
            name_off,
            name_len,
            prop_off,
            prop_len,
            extra_off,
            extra_len,
            outer: NO_SLOT,
            first_child: NO_SLOT,
            next_sibling: NO_SLOT,
            prev_sibling: NO_SLOT,
            grid_cell,
            in_grid,
        };

        self.alive_count += 1;
        self.kind_counts[kind as usize] += 1;

        self.by_class.entry(desc.class.index).or_default().push(id);
        let path_key = self.path_key_for_names(names, &self.name_chains[name_off as usize..name_off as usize + name_len as usize]);
        if !path_key.is_empty() {
            self.by_path.entry(path_key).or_default().push(id);
        }
        if desc.guid != [0; 16] {
            self.by_guid.insert(desc.guid, id);
        }
        if let Some(si) = desc.save_index {
            let si = si as usize;
            if si == self.save_index_map.len() {
                self.save_index_map.push(id);
            } else {
                if si >= self.save_index_map.len() {
                    self.save_index_map.resize(si + 1, ObjectId::NONE);
                }
                self.save_index_map[si] = id;
            }
        }
        id
    }

    fn path_key_for_names(&self, names: &NameTable, chain: &[NameRef]) -> String {
        if chain.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for (i, &r) in chain.iter().enumerate() {
            if i > 0 {
                out.push('.');
            }
            out.push_str(&names.resolve(r).to_ascii_lowercase());
        }
        out
    }

    /// Attaches `child` to `parent` in the intrusive parent/child hierarchy (O(1)).
    pub fn set_outer(&mut self, child: ObjectId, parent: ObjectId) -> bool {
        if child == parent || !self.is_alive(child) || !self.is_alive(parent) {
            return false;
        }
        self.detach_outer(child);
        let c_idx = child.index;
        let p_idx = parent.index;
        let old_first = self.slots[p_idx as usize].first_child;
        self.slots[c_idx as usize].outer = p_idx;
        self.slots[c_idx as usize].next_sibling = old_first;
        self.slots[c_idx as usize].prev_sibling = NO_SLOT;
        if old_first != NO_SLOT {
            self.slots[old_first as usize].prev_sibling = c_idx;
        }
        self.slots[p_idx as usize].first_child = c_idx;
        true
    }

    /// Detaches `child` from its current outer parent if any (O(1)).
    pub fn detach_outer(&mut self, child: ObjectId) {
        let Some(s) = self.slot(child) else { return };
        let parent_idx = s.outer;
        if parent_idx == NO_SLOT {
            return;
        }
        let prev = s.prev_sibling;
        let next = s.next_sibling;
        let c_idx = child.index;
        if prev != NO_SLOT {
            self.slots[prev as usize].next_sibling = next;
        } else if self.slots[parent_idx as usize].first_child == c_idx {
            self.slots[parent_idx as usize].first_child = next;
        }
        if next != NO_SLOT {
            self.slots[next as usize].prev_sibling = prev;
        }
        let s = &mut self.slots[c_idx as usize];
        s.outer = NO_SLOT;
        s.prev_sibling = NO_SLOT;
        s.next_sibling = NO_SLOT;
    }

    /// Returns the outer/parent object of `id`, if linked.
    pub fn outer_of(&self, id: ObjectId) -> Option<ObjectId> {
        let s = self.slot(id)?;
        if s.outer == NO_SLOT {
            return None;
        }
        let p = &self.slots[s.outer as usize];
        p.flags.contains(ObjectFlags::ALIVE).then_some(ObjectId { index: s.outer, generation: p.generation })
    }

    /// Iterates direct children/components attached to `parent`.
    pub fn children_of(&self, parent: ObjectId) -> Vec<ObjectId> {
        let Some(s) = self.slot(parent) else { return Vec::new() };
        let mut out = Vec::new();
        let mut cur = s.first_child;
        while cur != NO_SLOT {
            let cs = &self.slots[cur as usize];
            if cs.flags.contains(ObjectFlags::ALIVE) {
                out.push(ObjectId { index: cur, generation: cs.generation });
            }
            cur = cs.next_sibling;
        }
        out
    }

    /// Resolves parent/component hierarchy links from `.ark` name chains (`names[1..]`).
    /// Returns the number of parent links established.
    pub fn link_hierarchy_from_names(&mut self, names: &NameTable) -> usize {
        let mut links = Vec::new();
        for idx in 0..self.slots.len() {
            let s = &self.slots[idx];
            if !s.flags.contains(ObjectFlags::ALIVE) || s.name_len < 2 {
                continue;
            }
            let start = s.name_off as usize;
            let end = start + s.name_len as usize;
            let parent_key = self.path_key_for_names(names, &self.name_chains[start + 1..end]);
            if let Some(candidates) = self.by_path.get(&parent_key) {
                let child_id = ObjectId { index: idx as u32, generation: s.generation };
                if let Some(&parent_id) = candidates.iter().find(|&&p| p != child_id) {
                    links.push((child_id, parent_id));
                }
            }
        }
        let mut count = 0;
        for (child, parent) in links {
            if self.set_outer(child, parent) {
                count += 1;
            }
        }
        count
    }

    /// Resolves a `.ark` 0-based save object index to its live [`ObjectId`].
    pub fn resolve_save_index(&self, save_index: i32) -> Option<ObjectId> {
        let idx = usize::try_from(save_index).ok()?;
        let &id = self.save_index_map.get(idx)?;
        self.is_alive(id).then_some(id)
    }

    pub fn class_of(&self, id: ObjectId) -> Option<NameRef> {
        self.slot(id).map(|s| s.class)
    }

    pub fn kind_of(&self, id: ObjectId) -> Option<ObjectKind> {
        self.slot(id).map(|s| s.kind)
    }

    /// Updates an object's `ObjectKind` (for example after resolving its cooked `.uasset`
    /// `SuperStruct` inheritance chain) and keeps `kind_counts` consistent.
    pub fn set_kind(&mut self, id: ObjectId, new_kind: ObjectKind) -> bool {
        let Some(old_kind) = self.slot(id).map(|s| s.kind) else {
            return false;
        };
        if old_kind != new_kind {
            self.kind_counts[old_kind as usize] = self.kind_counts[old_kind as usize].saturating_sub(1);
            self.kind_counts[new_kind as usize] += 1;
            self.slots[id.index as usize].kind = new_kind;
        }
        true
    }

    pub fn guid_of(&self, id: ObjectId) -> Option<[u8; 16]> {
        self.slot(id).map(|s| s.guid)
    }

    pub fn data_file_index_of(&self, id: ObjectId) -> Option<i32> {
        self.slot(id).map(|s| s.data_file_index)
    }

    pub fn names_of(&self, id: ObjectId) -> Option<&[NameRef]> {
        let s = self.slot(id)?;
        let start = s.name_off as usize;
        Some(&self.name_chains[start..start + s.name_len as usize])
    }

    pub fn full_name(&self, id: ObjectId, names: &NameTable) -> Option<String> {
        let chain = self.names_of(id)?;
        Some(chain.iter().map(|&r| names.resolve(r)).collect::<Vec<_>>().join("."))
    }

    pub fn extra_of(&self, id: ObjectId) -> Option<&[u8]> {
        let s = self.slot(id)?;
        let start = s.extra_off as usize;
        Some(&self.extra_bytes[start..start + s.extra_len as usize])
    }

    pub fn location_of(&self, id: ObjectId) -> Option<[f32; 6]> {
        let s = self.slot(id)?;
        s.flags.contains(ObjectFlags::HAS_LOCATION).then_some(s.ark_loc)
    }

    pub fn transform_of(&self, id: ObjectId) -> Option<Transform> {
        let s = self.slot(id)?;
        s.flags.contains(ObjectFlags::HAS_LOCATION).then_some(Transform {
            location: [s.ark_loc[0], s.ark_loc[1], s.ark_loc[2]],
            rotation: [s.ark_loc[3], s.ark_loc[4], s.ark_loc[5]],
            scale: s.scale,
        })
    }

    /// Updates an actor's `[x, y, z, pitch, yaw, roll]` location and moves it in the spatial grid.
    pub fn set_location(&mut self, id: ObjectId, loc: [f32; 6]) -> bool {
        let Some(s) = self.slot(id) else { return false };
        let was_in_grid = s.in_grid;
        let old_cell = s.grid_cell;
        let new_cell = if was_in_grid {
            self.spatial.move_actor(id, old_cell, loc[0], loc[1])
        } else {
            self.spatial.insert(id, loc[0], loc[1])
        };
        let s = &mut self.slots[id.index as usize];
        s.ark_loc = loc;
        s.flags.insert(ObjectFlags::HAS_LOCATION);
        s.flags.insert(ObjectFlags::DIRTY);
        s.grid_cell = new_cell;
        s.in_grid = true;
        true
    }

    /// Updates an actor's full transform (location, rotation, scale).
    pub fn set_transform(&mut self, id: ObjectId, t: Transform) -> bool {
        if !self.set_location(id, t.to_ark_location()) {
            return false;
        }
        self.slots[id.index as usize].scale = t.scale;
        true
    }

    /// Lookup live objects by class `NameRef`.
    pub fn find_by_class(&self, class: NameRef) -> &[ObjectId] {
        self.by_class.get(&class.index).map_or(&[], Vec::as_slice)
    }

    /// Lookup live objects by class name string (case-insensitive).
    pub fn find_by_class_name(&self, names: &NameTable, class_name: &str) -> &[ObjectId] {
        names.find(class_name).map_or(&[], |r| self.find_by_class(r))
    }

    /// Lookup live objects by full name path (case-insensitive, e.g. `Dodo_Character_BP_C_4`).
    pub fn find_by_path(&self, path: &str) -> &[ObjectId] {
        self.by_path.get(&path.to_ascii_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// Lookup a live object by non-zero 16-byte GUID.
    pub fn find_by_guid(&self, guid: [u8; 16]) -> Option<ObjectId> {
        let &id = self.by_guid.get(&guid)?;
        self.is_alive(id).then_some(id)
    }

    /// Spatial query: returns all active (non-pending-kill) actors within 3D Euclidean `radius` of `center`.
    pub fn query_radius(&self, center: [f32; 3], radius: f32) -> Vec<ObjectId> {
        if !radius.is_finite() || radius < 0.0 {
            return Vec::new();
        }
        let r2 = f64::from(radius) * f64::from(radius);
        let (min_cx, min_cy) = self.spatial.cell_of(center[0] - radius, center[1] - radius);
        let (max_cx, max_cy) = self.spatial.cell_of(center[0] + radius, center[1] + radius);
        let mut out = Vec::new();
        for cy in min_cy..=max_cy {
            for cx in min_cx..=max_cx {
                let Some(bucket) = self.spatial.cells.get(&(cx, cy)) else { continue };
                for &id in bucket {
                    if let Some(s) = self.slot(id)
                        && !s.flags.contains(ObjectFlags::PENDING_KILL)
                    {
                        let dx = f64::from(s.ark_loc[0] - center[0]);
                        let dy = f64::from(s.ark_loc[1] - center[1]);
                        let dz = f64::from(s.ark_loc[2] - center[2]);
                        if dx * dx + dy * dy + dz * dz <= r2 {
                            out.push(id);
                        }
                    }
                }
            }
        }
        out
    }

    /// Spatial query: returns all active (non-pending-kill) actors whose `(x, y, z)` lies within `[min, max]` inclusive.
    pub fn query_aabb(&self, min: [f32; 3], max: [f32; 3]) -> Vec<ObjectId> {
        let (min_cx, min_cy) = self.spatial.cell_of(min[0], min[1]);
        let (max_cx, max_cy) = self.spatial.cell_of(max[0], max[1]);
        let mut out = Vec::new();
        for cy in min_cy..=max_cy {
            for cx in min_cx..=max_cx {
                let Some(bucket) = self.spatial.cells.get(&(cx, cy)) else { continue };
                for &id in bucket {
                    if let Some(s) = self.slot(id)
                        && !s.flags.contains(ObjectFlags::PENDING_KILL)
                    {
                        let l = s.ark_loc;
                        if l[0] >= min[0] && l[0] <= max[0] && l[1] >= min[1] && l[1] <= max[1] && l[2] >= min[2] && l[2] <= max[2] {
                            out.push(id);
                        }
                    }
                }
            }
        }
        out
    }

    /// Returns the packed property metadata slice for `id`.
    pub fn properties_of(&self, id: ObjectId) -> Option<&[PackedProperty]> {
        let s = self.slot(id)?;
        if s.flags.contains(ObjectFlags::OVERFLOW_PROPS) {
            self.overflow_props.get(&id.index).map(Vec::as_slice)
        } else {
            let start = s.prop_off as usize;
            Some(&self.prop_entries[start..start + s.prop_len as usize])
        }
    }

    /// Returns the raw serialized bytes for a packed property entry.
    #[inline]
    pub fn property_bytes(&self, p: &PackedProperty) -> &[u8] {
        let start = p.val_off as usize;
        &self.prop_bytes[start..start + p.val_len as usize]
    }

    /// Materializes `id`'s properties as `ue_archive::tagged::Property` values (for `.ark` export).
    pub fn materialize_properties(&self, id: ObjectId) -> Option<Vec<Property>> {
        let slice = self.properties_of(id)?;
        let mut out = Vec::with_capacity(slice.len());
        for p in slice {
            out.push(Property {
                name: p.name,
                ty: p.ty,
                size: i32::try_from(p.val_len).expect("property size fits in i32"),
                index: p.index,
                tag: p.tag,
                value: self.property_bytes(p).to_vec(),
            });
        }
        Some(out)
    }

    /// Finds a property on `id` by name (case-insensitive) and static array index.
    pub fn find_property(&self, id: ObjectId, names: &NameTable, prop_name: &str, array_index: i32) -> Option<PackedProperty> {
        let props = self.properties_of(id)?;
        props
            .iter()
            .find(|p| p.index == array_index && names.eq_base_ignore_ascii_case(p.name, prop_name))
            .copied()
    }

    pub fn get_f32(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<f32> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let b = self.property_bytes(&p);
        (b.len() == 4).then(|| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn get_i8(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<i8> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let b = self.property_bytes(&p);
        (b.len() == 1).then(|| b[0] as i8)
    }

    pub fn get_i32(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<i32> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let b = self.property_bytes(&p);
        (b.len() == 4).then(|| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn get_u32(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<u32> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let b = self.property_bytes(&p);
        (b.len() == 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn get_bool(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<bool> {
        let p = self.find_property(id, names, prop_name, 0)?;
        match p.tag {
            Tag::Bool(v) => Some(v != 0),
            _ => None,
        }
    }

    pub fn get_str(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<String> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let mut r = Reader::new(self.property_bytes(&p));
        r.string().ok().map(|s| s.to_string_lossy())
    }

    pub fn get_obj_ref(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<SavedObjRef> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let b = self.property_bytes(&p);
        let mut r = Reader::new(b);
        match b.len() {
            4 => r.i32().ok().map(SavedObjRef::Index),
            _ => match r.i32() {
                Ok(0) => r.i32().ok().map(SavedObjRef::Index),
                Ok(1) => r.name().ok().map(|n| SavedObjRef::Path(names.resolve(n))),
                _ => None,
            },
        }
    }

    /// Ordered save references. Null entries still occupy slots. A truncated
    /// or unknown encoding cannot establish the order of the remaining slots.
    pub fn get_obj_ref_array(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<Vec<SavedObjRef>> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let Tag::Array(inner) = p.tag else { return None };
        if !names.eq_base_ignore_ascii_case(inner, "ObjectProperty") {
            return None;
        }
        let mut r = Reader::new(self.property_bytes(&p));
        let count = usize::try_from(r.i32().ok()?).ok()?;
        if count > r.remaining() / 4 {
            return None;
        }
        let mut refs = Vec::with_capacity(count);
        for _ in 0..count {
            refs.push(match r.i32().ok()? {
                -1 => SavedObjRef::Index(-1),
                0 => SavedObjRef::Index(r.i32().ok()?),
                1 => SavedObjRef::Path(names.resolve(r.name().ok()?)),
                _ => return None,
            });
        }
        (r.remaining() == 0).then_some(refs)
    }

    /// Reads an `ArrayProperty` of `UInt32Property` values (e.g. `InstancesVisibility` on
    /// saved `InstancedStaticMeshComponent` foliage subobjects).
    pub fn get_u32_array(&self, id: ObjectId, names: &NameTable, prop_name: &str) -> Option<Vec<u32>> {
        let p = self.find_property(id, names, prop_name, 0)?;
        let b = self.property_bytes(&p);
        if b.len() < 4 {
            return None;
        }
        let count = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
        if b.len() < 4 + count.saturating_mul(4) {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for chunk in b[4..4 + count * 4].chunks_exact(4) {
            out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        Some(out)
    }

    /// Reads a saved UE 4.5 `FItemNetID` struct (`ItemId` `StructProperty` containing tagged
    /// `ItemID1: UInt32Property` and `ItemID2: UInt32Property`). Returns `None` if absent or
    /// both halves are zero.
    pub fn get_item_net_id(&self, id: ObjectId, names: &NameTable) -> Option<(u32, u32)> {
        let p = self.find_property(id, names, "ItemId", 0)?;
        let b = self.property_bytes(&p);
        let mut r = Reader::new(b);
        let (props, _) = ue_archive::tagged::read(
            &mut r,
            |nr| {
                let idx = usize::try_from(nr.index.checked_sub(1)?).ok()?;
                names.entries().get(idx)
            },
            |nr| names.is_none(nr),
        )
        .ok()?;
        let mut id1 = 0u32;
        let mut id2 = 0u32;
        for sp in props {
            if sp.value.len() != 4 {
                continue;
            }
            let v = u32::from_le_bytes([sp.value[0], sp.value[1], sp.value[2], sp.value[3]]);
            if names.eq_base_ignore_ascii_case(sp.name, "ItemID1") {
                id1 = v;
            } else if names.eq_base_ignore_ascii_case(sp.name, "ItemID2") {
                id2 = v;
            }
        }
        (id1 != 0 || id2 != 0).then_some((id1, id2))
    }

    /// Sets or inserts a property on `id` (preserving exact tagged-property encoding).
    pub fn set_property(&mut self, id: ObjectId, prop: Property) -> bool {
        let Some(s) = self.slot(id).copied() else { return false };
        let val_off = u32::try_from(self.prop_bytes.len()).expect("prop_bytes fits in u32");
        let val_len = u32::try_from(prop.value.len()).expect("property value fits in u32");
        self.prop_bytes.extend_from_slice(&prop.value);
        let entry = PackedProperty {
            name: prop.name,
            ty: prop.ty,
            index: prop.index,
            tag: prop.tag,
            val_off,
            val_len,
        };
        let overflow = s.flags.contains(ObjectFlags::OVERFLOW_PROPS);
        let prop_off = s.prop_off as usize;
        let prop_len = s.prop_len as usize;
        if overflow {
            let vec = self.overflow_props.entry(id.index).or_default();
            if let Some(existing) = vec.iter_mut().find(|p| p.name == entry.name && p.index == entry.index) {
                *existing = entry;
            } else {
                vec.push(entry);
            }
        } else if let Some(existing) = self.prop_entries[prop_off..prop_off + prop_len]
            .iter_mut()
            .find(|p| p.name == entry.name && p.index == entry.index)
        {
            *existing = entry;
        } else {
            // Migrate this single object's slice to `overflow_props` so new properties can be appended.
            let mut vec = self.prop_entries[prop_off..prop_off + prop_len].to_vec();
            vec.push(entry);
            self.overflow_props.insert(id.index, vec);
            self.slots[id.index as usize].flags.insert(ObjectFlags::OVERFLOW_PROPS);
        }
        self.slots[id.index as usize].flags.insert(ObjectFlags::DIRTY);
        true
    }

    pub fn set_f32(&mut self, id: ObjectId, names: &mut NameTable, prop_name: &str, value: f32) -> bool {
        let name = names.intern(prop_name);
        let ty = names.intern("FloatProperty");
        self.set_property(id, Property { name, ty, size: 4, index: 0, tag: Tag::None, value: value.to_le_bytes().to_vec() })
    }

    pub fn set_i32(&mut self, id: ObjectId, names: &mut NameTable, prop_name: &str, value: i32) -> bool {
        let name = names.intern(prop_name);
        let ty = names.intern("IntProperty");
        self.set_property(id, Property { name, ty, size: 4, index: 0, tag: Tag::None, value: value.to_le_bytes().to_vec() })
    }

    pub fn set_u32(&mut self, id: ObjectId, names: &mut NameTable, prop_name: &str, value: u32) -> bool {
        let name = names.intern(prop_name);
        let ty = names.intern("UInt32Property");
        self.set_property(id, Property { name, ty, size: 4, index: 0, tag: Tag::None, value: value.to_le_bytes().to_vec() })
    }

    pub fn set_bool(&mut self, id: ObjectId, names: &mut NameTable, prop_name: &str, value: bool) -> bool {
        let name = names.intern(prop_name);
        let ty = names.intern("BoolProperty");
        self.set_property(id, Property { name, ty, size: 0, index: 0, tag: Tag::Bool(u8::from(value)), value: Vec::new() })
    }

    pub fn set_str(&mut self, id: ObjectId, names: &mut NameTable, prop_name: &str, value: &str) -> bool {
        let name = names.intern(prop_name);
        let ty = names.intern("StrProperty");
        let mut w = Writer::default();
        w.string(&ArkStr::new(value));
        let bytes = w.into_vec();
        let size = i32::try_from(bytes.len()).expect("string property fits in i32");
        self.set_property(id, Property { name, ty, size, index: 0, tag: Tag::None, value: bytes })
    }

    /// Marks `id` (and recursively its owned child components) as pending kill for end-of-tick flush.
    pub fn mark_pending_kill(&mut self, id: ObjectId) -> bool {
        let mut collected = Vec::new();
        self.mark_pending_kill_collect(id, &mut collected)
    }

    /// Marks `id` (and recursively its owned child components) as pending kill, appending every
    /// newly marked `ObjectId` into `out` so callers (such as `World::destroy`) can immediately
    /// unregister actor/component tick functions (`UWorld::DestroyActor @ 0x1425c9710`).
    pub(crate) fn mark_pending_kill_collect(&mut self, id: ObjectId, out: &mut Vec<ObjectId>) -> bool {
        let Some(s) = self.slot_mut(id) else { return false };
        if s.flags.contains(ObjectFlags::PENDING_KILL) {
            return false;
        }
        s.flags.insert(ObjectFlags::PENDING_KILL);
        self.pending_kill_queue.push(id);
        out.push(id);
        let children = self.children_of(id);
        for c in children {
            self.mark_pending_kill_collect(c, out);
        }
        true
    }

    /// Destroys all objects marked pending kill, removing them from all indices and incrementing
    /// slot generations so stale `ObjectId` handles fail liveness checks. Returns the destroyed IDs.
    pub fn flush_pending_kill(&mut self, names: &NameTable) -> Vec<ObjectId> {
        let queue = std::mem::take(&mut self.pending_kill_queue);
        let mut destroyed = Vec::with_capacity(queue.len());
        for id in queue {
            if !self.is_alive(id) {
                continue;
            }
            self.detach_outer(id);
            // Detach any remaining children (already queued or detached).
            let children = self.children_of(id);
            for c in children {
                self.detach_outer(c);
            }
            let s = self.slots[id.index as usize];
            if s.in_grid {
                self.spatial.remove(id, s.grid_cell);
            }
            if let Some(vec) = self.by_class.get_mut(&s.class.index)
                && let Some(pos) = vec.iter().position(|&x| x == id)
            {
                vec.swap_remove(pos);
            }
            let start = s.name_off as usize;
            let path_key = self.path_key_for_names(names, &self.name_chains[start..start + s.name_len as usize]);
            if let Some(vec) = self.by_path.get_mut(&path_key)
                && let Some(pos) = vec.iter().position(|&x| x == id)
            {
                vec.swap_remove(pos);
                if vec.is_empty() {
                    self.by_path.remove(&path_key);
                }
            }
            if s.guid != [0; 16] {
                self.by_guid.remove(&s.guid);
            }
            self.overflow_props.remove(&id.index);
            self.kind_counts[s.kind as usize] -= 1;
            self.alive_count -= 1;

            let slot = &mut self.slots[id.index as usize];
            slot.flags = ObjectFlags::default();
            slot.in_grid = false;
            self.free_list.push(id.index);
            destroyed.push(id);
        }
        destroyed
    }

    /// Iterates all currently alive `ObjectId`s in dense slot order (original save order first).
    pub fn iter_ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            s.flags.contains(ObjectFlags::ALIVE).then_some(ObjectId {
                index: i as u32,
                generation: s.generation,
            })
        })
    }

    /// Returns all active (non-pending-kill) `ObjectId`s sorted by `(save_index, slot_index)` for
    /// deterministic save export (`UWorld::SaveToFile @ 0x142755cc0` skips pending-kill actors).
    pub fn export_order(&self) -> Vec<ObjectId> {
        let mut ids: Vec<(u32, u32, ObjectId)> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                (s.flags.contains(ObjectFlags::ALIVE) && !s.flags.contains(ObjectFlags::PENDING_KILL)).then_some((
                    s.save_index,
                    i as u32,
                    ObjectId { index: i as u32, generation: s.generation },
                ))
            })
            .collect();
        ids.sort_unstable_by_key(|&(si, idx, _)| (si, idx));
        ids.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Exact heap footprint breakdown of `ObjectStore` in bytes.
    pub fn memory_usage(&self) -> StoreMemory {
        let slots_bytes = self.slots.capacity() * size_of::<ObjectSlot>() + self.free_list.capacity() * size_of::<u32>() + self.pending_kill_queue.capacity() * size_of::<ObjectId>();
        let name_chains_bytes = self.name_chains.capacity() * size_of::<NameRef>();
        let overflow_bytes: usize = self.overflow_props.capacity() * (size_of::<u32>() + size_of::<Vec<PackedProperty>>() + 8)
            + self.overflow_props.values().map(|v| v.capacity() * size_of::<PackedProperty>()).sum::<usize>();
        let props_meta_bytes = self.prop_entries.capacity() * size_of::<PackedProperty>() + overflow_bytes;
        let props_values_bytes = self.prop_bytes.capacity();
        let extra_bytes = self.extra_bytes.capacity();
        let by_class_bytes = self.by_class.capacity() * (size_of::<i32>() + size_of::<Vec<ObjectId>>() + 8)
            + self.by_class.values().map(|v| v.capacity() * size_of::<ObjectId>()).sum::<usize>();
        let by_path_bytes = self.by_path.capacity() * (size_of::<String>() + size_of::<Vec<ObjectId>>() + 8)
            + self.by_path.iter().map(|(k, v)| k.capacity() + v.capacity() * size_of::<ObjectId>()).sum::<usize>();
        let by_guid_bytes = self.by_guid.capacity() * (size_of::<[u8; 16]>() + size_of::<ObjectId>() + 8);
        let save_map_bytes = self.save_index_map.capacity() * size_of::<ObjectId>();
        StoreMemory {
            slots_bytes,
            name_chains_bytes,
            props_meta_bytes,
            props_values_bytes,
            extra_bytes,
            indices_bytes: by_class_bytes + by_path_bytes + by_guid_bytes + save_map_bytes,
            spatial_grid_bytes: self.spatial.heap_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generational_arena_spatial_and_hierarchy_work() {
        let mut names = NameTable::new();
        let mut store = ObjectStore::new();
        let dino_cls = names.intern("Dodo_Character_BP_C");
        let comp_cls = names.intern("DinoCharacterStatusComponent_BP_Dodo_C");
        let dodo_name = names.intern_with_instance("Dodo_Character_BP_C", 1);
        let status_name = names.intern_with_instance("DinoCharacterStatusComponent_BP_Dodo_C", 1);

        let dodo = store.insert(&names, ObjectDesc::actor(dino_cls, dodo_name, [100.0, 200.0, 50.0, 0.0, 90.0, 0.0]));
        let status = store.insert(&names, ObjectDesc::object(comp_cls, vec![status_name, dodo_name]));
        assert_eq!(store.link_hierarchy_from_names(&names), 1);
        assert_eq!(store.outer_of(status), Some(dodo));
        assert_eq!(store.children_of(dodo), vec![status]);

        assert_eq!(store.query_radius([100.0, 200.0, 50.0], 10.0), vec![dodo]);
        assert!(store.set_location(dodo, [50_000.0, -30_000.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(store.query_radius([100.0, 200.0, 50.0], 500.0).is_empty());
        assert_eq!(store.query_radius([50_000.0, -30_000.0, 0.0], 100.0), vec![dodo]);

        assert!(store.set_f32(dodo, &mut names, "Health", 42.5));
        assert_eq!(store.get_f32(dodo, &names, "Health"), Some(42.5));
        assert!(store.set_str(dodo, &mut names, "TamedName", "Clucky"));
        assert_eq!(store.get_str(dodo, &names, "TamedName").as_deref(), Some("Clucky"));

        // Pending kill cascades to owned children, hides them immediately from spatial/export
        // queries (UWorld::DestroyActor @ 0x1425c9710), and invalidates handles on flush.
        assert!(store.mark_pending_kill(dodo));
        assert!(store.is_alive(dodo) && store.is_pending_kill(status));
        assert!(store.query_radius([50_000.0, -30_000.0, 0.0], 500.0).is_empty());
        assert!(store.query_aabb([49_000.0, -31_000.0, -100.0], [51_000.0, -29_000.0, 100.0]).is_empty());
        assert!(store.export_order().is_empty());
        let flushed = store.flush_pending_kill(&names);
        assert_eq!(flushed.len(), 2);
        assert!(!store.is_alive(dodo) && !store.is_alive(status));
        assert!(store.is_empty());

        // Reusing the freed slot bumps generation so stale handles never alias.
        let dodo2 = store.insert(&names, ObjectDesc::actor(dino_cls, dodo_name, [0.0; 6]));
        assert_eq!(dodo2.index, status.index);
        assert_ne!(dodo2.generation, status.generation);
        assert!(!store.is_alive(status));
        assert!(store.is_alive(dodo2));
    }

    #[test]
    fn classify_covers_non_bp_dinos_crates_and_structures() {
        for cls in [
            "Trilobite_Character_C",
            "Leech_Character_C",
            "Leech_Character_Diseased_C",
            "Euryp_Character_C",
            "Ammonite_Character_C",
            "Direbear_Character_Polar_C",
            "Dodo_Character_BP_C",
            "Coel_Character_BP_C",
            "Bee_Queen_Character_BP_C",
        ] {
            assert_eq!(
                ObjectKind::classify(cls, false, true),
                ObjectKind::Dino,
                "expected Dino for {cls}"
            );
        }
        assert_eq!(ObjectKind::classify("PlayerPawnTest_Male_C", false, true), ObjectKind::Character);
        assert_eq!(ObjectKind::classify("ShooterPlayerController", false, true), ObjectKind::Actor);

        assert!(ObjectKind::is_supply_crate_class("ArtifactCrate_1_C"));
        assert!(ObjectKind::is_supply_crate_class("SupplyCrate_Level03_C"));
        assert!(!ObjectKind::is_supply_crate_class("SupplyCrateSpawningVolume"));
        assert_eq!(ObjectKind::classify("ArtifactCrate_1_C", false, true), ObjectKind::Structure);
        assert_eq!(ObjectKind::classify("SupplyCrate_Level03_C", false, true), ObjectKind::Structure);
        assert_eq!(ObjectKind::classify("SupplyCrateSpawningVolume", false, true), ObjectKind::Actor);

        for cls in [
            "Thatch_Wall_Small_C",
            "Wall_Stone_C",
            "BeaverDam_C",
            "StandingTorch_US_C",
            "MortarAndPestle_C",
            "SimpleBed_C",
            "Spoiler_C",
            "TributeTerminal_Blue_C",
            "BeeHive_C",
        ] {
            assert_eq!(
                ObjectKind::classify(cls, false, true),
                ObjectKind::Structure,
                "expected Structure for {cls}"
            );
        }

        let mut names = NameTable::new();
        let mut store = ObjectStore::new();
        let custom_cls = names.intern("ModCustomCreature_C");
        let custom_name = names.intern("ModCustomCreature_C_0");
        let id = store.insert(&names, ObjectDesc::actor(custom_cls, custom_name, [0.0; 6]));
        assert_eq!(store.kind_of(id), Some(ObjectKind::Actor));
        assert_eq!(store.kind_count(ObjectKind::Actor), 1);
        assert!(store.set_kind(id, ObjectKind::Dino));
        assert_eq!(store.kind_of(id), Some(ObjectKind::Dino));
        assert_eq!(store.kind_count(ObjectKind::Actor), 0);
        assert_eq!(store.kind_count(ObjectKind::Dino), 1);
    }

    #[test]
    fn saved_reference_array_preserves_slots_and_rejects_partial_reads() {
        let mut names = NameTable::new();
        let mut store = ObjectStore::new();
        let cls = names.intern("PrimalInventoryComponent");
        let id = store.insert(&names, ObjectDesc::object(cls, vec![cls]));
        let name = names.intern("InventoryItems");
        let ty = names.intern("ArrayProperty");
        let tag = Tag::Array(names.intern("ObjectProperty"));
        let mut decode = |words: &[i32]| {
            let value: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            assert!(store.set_property(id, Property { name, ty, size: value.len() as i32, index: 0, tag, value }));
            store.get_obj_ref_array(id, &names, "InventoryItems")
        };
        assert_eq!(decode(&[4, 0, 99, -1, 1, cls.index, 0, 0, 5]), Some(vec![
            SavedObjRef::Index(99), SavedObjRef::Index(-1),
            SavedObjRef::Path("PrimalInventoryComponent".into()), SavedObjRef::Index(5),
        ]));
        assert_eq!(decode(&[2, 0, 99, 0]), None);
        assert_eq!(decode(&[1, 33]), None);
        assert_eq!(decode(&[0, -1]), None);
        assert_eq!(decode(&[i32::MAX]), None);
    }

    #[test]
    fn get_item_net_id_and_u32_array_decode_stock_properties() {
        let mut names = NameTable::new();
        let mut store = ObjectStore::new();
        let cls = names.intern("PrimalItem_WeaponCrossbow_C");
        let name = names.intern("PrimalItem_WeaponCrossbow_C_0");
        let id = store.insert(&names, ObjectDesc::object(cls, vec![name]));

        let item_id_name = names.intern("ItemId");
        let struct_ty = names.intern("StructProperty");
        let item_net_id_ty = names.intern("ItemNetID");
        let id1_name = names.intern("ItemID1");
        let id2_name = names.intern("ItemID2");
        let u32_ty = names.intern("UInt32Property");
        let none_ref = names.none_ref_mut();

        let mut sw = ue_archive::Writer::default();
        ue_archive::tagged::write(
            &mut sw,
            &[
                Property {
                    name: id1_name,
                    ty: u32_ty,
                    size: 4,
                    index: 0,
                    tag: Tag::None,
                    value: 186_342_560u32.to_le_bytes().to_vec(),
                },
                Property {
                    name: id2_name,
                    ty: u32_ty,
                    size: 4,
                    index: 0,
                    tag: Tag::None,
                    value: 14_960_570u32.to_le_bytes().to_vec(),
                },
            ],
            none_ref,
        );
        let struct_bytes = sw.into_vec();
        store.set_property(
            id,
            Property {
                name: item_id_name,
                ty: struct_ty,
                size: struct_bytes.len() as i32,
                index: 0,
                tag: Tag::Struct(item_net_id_ty),
                value: struct_bytes,
            },
        );
        assert_eq!(store.get_item_net_id(id, &names), Some((186_342_560, 14_960_570)));

        let vis_name = names.intern("InstancesVisibility");
        let arr_ty = names.intern("ArrayProperty");
        let mut arr_bytes = Vec::new();
        arr_bytes.extend_from_slice(&2u32.to_le_bytes());
        arr_bytes.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        arr_bytes.extend_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
        store.set_property(
            id,
            Property {
                name: vis_name,
                ty: arr_ty,
                size: arr_bytes.len() as i32,
                index: 0,
                tag: Tag::Array(u32_ty),
                value: arr_bytes,
            },
        );
        assert_eq!(
            store.get_u32_array(id, &names, "InstancesVisibility"),
            Some(vec![0xFFFF_FFFF, 0x7FFF_FFFF])
        );
    }
}

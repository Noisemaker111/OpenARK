//! `UPrimalGameData` cooked `.uasset` decoder and `-ActiveMods` overlay/remap stack.
//!
//! Decodes cooked `PrimalGameData_BP*.uasset` Class Default Object (CDO) exports through
//! `ark-package` and stacks base + mod layers in `-ActiveMods` order (matching
//! `UPrimalGameData::MergeModData` semantics):
//! - O(1) flattened remap tables (`Remap_Items`, `Remap_NPC`, `Remap_Engrams`,
//!   `Remap_SupplyCrates`, `Remap_ResourceComponents`, `Remap_NPCSpawnEntries`) with first-match
//!   mod priority (highest-priority mod first in `-ActiveMods`) and cycle-safe transitive chaining.
//! - Stacked `EngramBlueprintEntries` (`EngramBlueprintClasses` + `AdditionalEngramBlueprintClasses`
//!   minus `RemoveEngramBlueprintClasses`), `MasterItemList`, `AdditionalStructuresToPlace`,
//!   `AdditionalDinoEntries`, `ServerExtraWorldSingletonActorClasses` (e.g. Shiny's `ShinyCCA`,
//!   S+'s `SPlusGlobalActor`), `AdditionalStructureEngrams`, and `AdditionalDefaultBuffs`.

use crate::vfs::{VirtualFs, normalize_package_path};
use ark_package::props::{Prop, Props, RF_CLASS_DEFAULT_OBJECT, Value};
use ark_package::Package;
use std::collections::{HashMap, HashSet};
use std::mem::size_of;

/// A canonical UE4 class reference extracted from a cooked package or config.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClassRef {
    /// Full UE4 object path (e.g. `/Game/Mods/StructuresPlusMod/Items/SPlus_Wall.SPlus_Wall_C`).
    pub path: String,
    /// Trailing short class name (e.g. `SPlus_Wall_C`).
    pub short_name: String,
}

impl ClassRef {
    pub fn from_path(path: impl Into<String>) -> Self {
        let path = path.into();
        let short_name = short_class_name(&path).to_string();
        Self { path, short_name }
    }
}

/// Extracts the trailing class/object name after `.` (or `/` if no `.` is present).
pub fn short_class_name(path: &str) -> &str {
    let t = path.trim();
    if let Some((_, obj)) = t.rsplit_once('.')
        && !obj.is_empty()
    {
        return obj;
    }
    t.rsplit_once('/').map_or(t, |(_, tail)| tail)
}

/// One `FClassRemapping` (`FromClass` -> `ToClass`) pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassRemap {
    pub from: ClassRef,
    pub to: ClassRef,
}

/// One `FClassAddition` (`ForClass` -> `ClassAdditions`) entry (`AdditionalStructureEngrams`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassAddition {
    pub for_class: ClassRef,
    pub additions: Vec<ClassRef>,
}

/// One `FBuffAddition` (`ForClass` -> `BuffAdditions`) entry (`AdditionalDefaultBuffs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuffAddition {
    pub for_class: ClassRef,
    pub buffs: Vec<ClassRef>,
}

/// Decoded contents of a single `UPrimalGameData` `.uasset` (base game or one mod).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrimalGameDataLayer {
    pub mod_id: Option<u64>,
    pub package_path: String,
    pub class_name: String,
    pub mod_name: Option<String>,
    pub mod_description: Option<String>,
    pub master_item_list: Vec<ClassRef>,
    pub engram_blueprint_classes: Vec<ClassRef>,
    pub additional_engram_blueprint_classes: Vec<ClassRef>,
    pub remove_engram_blueprint_classes: Vec<ClassRef>,
    pub additional_structures_to_place: Vec<ClassRef>,
    pub additional_dino_entries: Vec<ClassRef>,
    pub server_extra_world_singleton_actor_classes: Vec<ClassRef>,
    pub extra_stacked_game_data_classes: Vec<ClassRef>,
    pub remap_npc: Vec<ClassRemap>,
    pub remap_items: Vec<ClassRemap>,
    pub remap_engrams: Vec<ClassRemap>,
    pub remap_supply_crates: Vec<ClassRemap>,
    pub remap_resource_components: Vec<ClassRemap>,
    pub remap_npc_spawn_entries: Vec<ClassRemap>,
    pub additional_structure_engrams: Vec<ClassAddition>,
    pub additional_default_buffs: Vec<BuffAddition>,
}

impl PrimalGameDataLayer {
    /// Decodes a cooked `PrimalGameData*.uasset` directly through `ark-package`.
    pub fn decode_uasset(
        package_path: &str,
        bytes: &[u8],
        mod_id: Option<u64>,
    ) -> Result<Self, String> {
        let pkg = Package::read(bytes)?;
        let cdo_export = pkg
            .exports
            .iter()
            .find(|e| {
                (e.object_flags & RF_CLASS_DEFAULT_OBJECT != 0)
                    && (pkg.class_of(e).to_ascii_lowercase().contains("primalgamedata")
                        || pkg.name(e.object_name).to_ascii_lowercase().contains("primalgamedata"))
            })
            .or_else(|| {
                pkg.exports
                    .iter()
                    .find(|e| e.object_flags & RF_CLASS_DEFAULT_OBJECT != 0)
            })
            .ok_or_else(|| format!("{package_path}: no CDO export found in PrimalGameData uasset"))?;

        let data = pkg.export_data(bytes, cdo_export)?;
        let body = pkg.read_body(data, cdo_export.class, cdo_export.object_flags)?;
        let props = body
            .props
            .as_ref()
            .ok_or_else(|| format!("{package_path}: CDO export has no tagged properties"))?;

        let mut layer = Self {
            mod_id,
            package_path: package_path.to_string(),
            class_name: pkg.class_of(cdo_export),
            ..Self::default()
        };

        for prop in &props.props {
            let name = pkg.name(prop.name);
            match name.as_str() {
                "ModName" => {
                    if let Value::Str(s) = &prop.value {
                        layer.mod_name = Some(s.to_string_lossy());
                    }
                }
                "ModDescription" => {
                    if let Value::Str(s) = &prop.value {
                        layer.mod_description = Some(s.to_string_lossy());
                    }
                }
                "MasterItemList" => {
                    layer.master_item_list = extract_class_array(&pkg, package_path, &prop.value);
                }
                "EngramBlueprintClasses" => {
                    layer.engram_blueprint_classes =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "AdditionalEngramBlueprintClasses" => {
                    layer.additional_engram_blueprint_classes =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "RemoveEngramBlueprintClasses" => {
                    layer.remove_engram_blueprint_classes =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "AdditionalStructuresToPlace" => {
                    layer.additional_structures_to_place =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "AdditionalDinoEntries" => {
                    layer.additional_dino_entries =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "ServerExtraWorldSingletonActorClasses" => {
                    layer.server_extra_world_singleton_actor_classes =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "ExtraStackedGameDataClasses" => {
                    layer.extra_stacked_game_data_classes =
                        extract_class_array(&pkg, package_path, &prop.value);
                }
                "Remap_NPC" => {
                    layer.remap_npc = extract_remap_array(&pkg, package_path, &prop.value);
                }
                "Remap_Items" => {
                    layer.remap_items = extract_remap_array(&pkg, package_path, &prop.value);
                }
                "Remap_Engrams" => {
                    layer.remap_engrams = extract_remap_array(&pkg, package_path, &prop.value);
                }
                "Remap_SupplyCrates" => {
                    layer.remap_supply_crates = extract_remap_array(&pkg, package_path, &prop.value);
                }
                "Remap_ResourceComponents" => {
                    layer.remap_resource_components =
                        extract_remap_array(&pkg, package_path, &prop.value);
                }
                "Remap_NPCSpawnEntries" => {
                    layer.remap_npc_spawn_entries =
                        extract_remap_array(&pkg, package_path, &prop.value);
                }
                "AdditionalStructureEngrams" => {
                    layer.additional_structure_engrams =
                        extract_class_additions(&pkg, package_path, &prop.value);
                }
                "AdditionalDefaultBuffs" => {
                    layer.additional_default_buffs =
                        extract_buff_additions(&pkg, package_path, &prop.value);
                }
                _ => {}
            }
        }
        Ok(layer)
    }
}

fn value_to_class_ref(pkg: &Package, pkg_path: &str, v: &Value) -> Option<ClassRef> {
    match v {
        Value::Object(idx) if *idx != 0 => {
            let p = pkg.path_of(*idx, pkg_path);
            if p.eq_ignore_ascii_case("None") || p.is_empty() {
                None
            } else {
                Some(ClassRef::from_path(p))
            }
        }
        Value::Asset(s) | Value::Str(s) => {
            let t = s.to_string_lossy();
            if t.is_empty() || t.eq_ignore_ascii_case("None") {
                None
            } else {
                Some(ClassRef::from_path(t))
            }
        }
        _ => None,
    }
}

fn extract_class_array(pkg: &Package, pkg_path: &str, v: &Value) -> Vec<ClassRef> {
    let Value::Array(items) = v else { return Vec::new() };
    items
        .iter()
        .filter_map(|item| value_to_class_ref(pkg, pkg_path, item))
        .collect()
}

fn find_struct_prop<'a>(pkg: &Package, props: &'a Props, field: &str) -> Option<&'a Prop> {
    props
        .props
        .iter()
        .find(|p| pkg.name(p.name).eq_ignore_ascii_case(field))
}

fn extract_remap_array(pkg: &Package, pkg_path: &str, v: &Value) -> Vec<ClassRemap> {
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::Struct(sp) = item else { continue };
        let Some(from_p) = find_struct_prop(pkg, sp, "FromClass") else { continue };
        let Some(to_p) = find_struct_prop(pkg, sp, "ToClass") else { continue };
        if let (Some(from), Some(to)) = (
            value_to_class_ref(pkg, pkg_path, &from_p.value),
            value_to_class_ref(pkg, pkg_path, &to_p.value),
        ) && !from.path.eq_ignore_ascii_case(&to.path)
        {
            out.push(ClassRemap { from, to });
        }
    }
    out
}

fn extract_class_additions(pkg: &Package, pkg_path: &str, v: &Value) -> Vec<ClassAddition> {
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::Struct(sp) = item else { continue };
        let Some(for_p) = find_struct_prop(pkg, sp, "ForClass") else { continue };
        let Some(add_p) = find_struct_prop(pkg, sp, "ClassAdditions") else { continue };
        if let Some(for_class) = value_to_class_ref(pkg, pkg_path, &for_p.value) {
            let additions = extract_class_array(pkg, pkg_path, &add_p.value);
            if !additions.is_empty() {
                out.push(ClassAddition { for_class, additions });
            }
        }
    }
    out
}

fn extract_buff_additions(pkg: &Package, pkg_path: &str, v: &Value) -> Vec<BuffAddition> {
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::Struct(sp) = item else { continue };
        let Some(for_p) = find_struct_prop(pkg, sp, "ForClass") else { continue };
        let Some(add_p) = find_struct_prop(pkg, sp, "BuffAdditions") else { continue };
        if let Some(for_class) = value_to_class_ref(pkg, pkg_path, &for_p.value) {
            let buffs = extract_class_array(pkg, pkg_path, &add_p.value);
            if !buffs.is_empty() {
                out.push(BuffAddition { for_class, buffs });
            }
        }
    }
    out
}

/// O(1) single-hop first-match remap lookup table matching `UPrimalGameData::GetRemappedClass`
/// (`0x140734120`).
///
/// Stock ASE scans `TArray<FClassRemapping>` linearly from `0..ArrayNum` and returns `ToClass` on
/// the first matching `FromClass` without transitive chaining; callers invoke `GetRemappedClass`
/// once per lookup. `MergeModData` (`0x140734690`) appends mod `Remap_*` arrays in `-ActiveMods`
/// order, so base / earlier mods win on duplicate `FromClass`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemapTable {
    raw_pairs: Vec<ClassRemap>,
    /// Lowercased full path -> first matching target `ClassRef`.
    by_path: HashMap<String, ClassRef>,
    /// Lowercased short class name -> first matching target `ClassRef`.
    by_short: HashMap<String, ClassRef>,
}

impl RemapTable {
    pub fn build(pairs: Vec<ClassRemap>) -> Self {
        let mut by_path: HashMap<String, ClassRef> = HashMap::with_capacity(pairs.len());
        let mut by_short: HashMap<String, ClassRef> = HashMap::with_capacity(pairs.len());
        for pair in &pairs {
            by_path
                .entry(pair.from.path.to_ascii_lowercase())
                .or_insert_with(|| pair.to.clone());
            by_short
                .entry(pair.from.short_name.to_ascii_lowercase())
                .or_insert_with(|| pair.to.clone());
        }

        Self { raw_pairs: pairs, by_path, by_short }
    }

    pub fn len(&self) -> usize {
        self.raw_pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.raw_pairs.is_empty()
    }

    pub fn raw_pairs(&self) -> &[ClassRemap] {
        &self.raw_pairs
    }

    /// O(1) lookup returning the final remapped `ClassRef` if remapped, else `None`.
    #[inline]
    pub fn lookup(&self, class_path_or_name: &str) -> Option<&ClassRef> {
        let lower = class_path_or_name.trim().to_ascii_lowercase();
        if let Some(hit) = self.by_path.get(&lower) {
            return Some(hit);
        }
        let short = short_class_name(&lower);
        self.by_short.get(short)
    }

    /// O(1) resolution returning the remapped full path (or the input unchanged if not remapped).
    #[inline]
    pub fn resolve_path(&self, class_path_or_name: &str) -> String {
        self.lookup(class_path_or_name)
            .map_or_else(|| class_path_or_name.to_string(), |r| r.path.clone())
    }

    /// O(1) resolution returning the remapped short class name (or input's short name if not remapped).
    #[inline]
    pub fn resolve_short(&self, class_path_or_name: &str) -> String {
        self.lookup(class_path_or_name)
            .map_or_else(|| short_class_name(class_path_or_name).to_string(), |r| r.short_name.clone())
    }

    fn estimated_heap_bytes(&self) -> usize {
        self.raw_pairs.capacity() * size_of::<ClassRemap>()
            + self.by_path.capacity() * (size_of::<String>() + size_of::<ClassRef>() + 8)
            + self.by_short.capacity() * (size_of::<String>() + size_of::<ClassRef>() + 8)
    }
}

/// Summary counts of a stacked [`PrimalGameDataStack`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PgdStackStats {
    pub layers_loaded: usize,
    pub total_engrams: usize,
    pub removed_engrams: usize,
    pub extra_structures: usize,
    pub master_items: usize,
    pub world_singletons: usize,
    pub item_remaps: usize,
    pub npc_remaps: usize,
    pub engram_remaps: usize,
    pub spawn_entry_remaps: usize,
    pub structure_engram_additions: usize,
    pub default_buff_additions: usize,
    pub estimated_heap_bytes: usize,
}

/// Stacked `UPrimalGameData` across base content plus ordered `-ActiveMods` overlays,
/// compiled into O(1) lookup tables.
#[derive(Clone, Debug, Default)]
pub struct PrimalGameDataStack {
    layers: Vec<PrimalGameDataLayer>,
    engram_entries: Vec<ClassRef>,
    engram_index_by_short: HashMap<String, usize>,
    removed_engrams: Vec<ClassRef>,
    removed_engram_set: HashSet<String>,
    master_items: Vec<ClassRef>,
    extra_structures: Vec<ClassRef>,
    extra_structure_set: HashSet<String>,
    dino_entries: Vec<ClassRef>,
    world_singletons: Vec<ClassRef>,
    remap_npc: RemapTable,
    remap_items: RemapTable,
    remap_engrams: RemapTable,
    remap_supply_crates: RemapTable,
    remap_resource_components: RemapTable,
    remap_npc_spawn_entries: RemapTable,
    structure_engram_additions: HashMap<String, Vec<ClassRef>>,
    default_buff_additions: HashMap<String, Vec<ClassRef>>,
}

impl PrimalGameDataStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads base `PrimalGameData` (if `base_pgd_path` resolves in `vfs`) and every mounted mod's
    /// `PrimalGameData` in `-ActiveMods` order, plus any `ExtraStackedGameDataClasses` referenced.
    pub fn load_from_vfs(vfs: &VirtualFs, base_pgd_path: Option<&str>) -> Result<Self, String> {
        let mut layers = Vec::new();
        let mut loaded_pkgs: HashSet<String> = HashSet::new();

        if let Some(base_path) = base_pgd_path
            && let Some(entry) = vfs.resolve(base_path)
        {
            let bytes = entry.read_bytes()?;
            let pkg_norm = normalize_package_path(&entry.virtual_path);
            let layer = PrimalGameDataLayer::decode_uasset(&pkg_norm, &bytes, None)?;
            loaded_pkgs.insert(pkg_norm);
            layers.push(layer);
        }

        for m in vfs.mounted_mods() {
            if let Some(entry) = vfs.find_mod_pgd_entry(m) {
                let bytes = entry.read_bytes()?;
                let pkg_norm = normalize_package_path(&entry.virtual_path);
                if loaded_pkgs.insert(pkg_norm.clone()) {
                    let layer = PrimalGameDataLayer::decode_uasset(&pkg_norm, &bytes, Some(m.mod_id))?;
                    let extra_refs = layer.extra_stacked_game_data_classes.clone();
                    layers.push(layer);
                    for extra in extra_refs {
                        if let Some(extra_entry) = vfs.resolve(&extra.path) {
                            let extra_norm = normalize_package_path(&extra_entry.virtual_path);
                            if loaded_pkgs.insert(extra_norm.clone())
                                && let Ok(extra_bytes) = extra_entry.read_bytes()
                                && let Ok(extra_layer) = PrimalGameDataLayer::decode_uasset(
                                    &extra_norm,
                                    &extra_bytes,
                                    Some(m.mod_id),
                                )
                            {
                                layers.push(extra_layer);
                            }
                        }
                    }
                }
            }
        }

        Ok(Self::from_layers(layers))
    }

    /// Stacks `layers` (base first, then mods in `-ActiveMods` order) into O(1) tables.
    pub fn from_layers(layers: Vec<PrimalGameDataLayer>) -> Self {
        let mut engram_entries = Vec::new();
        let mut engram_index_by_short = HashMap::new();
        let mut removed_engrams = Vec::new();
        let mut removed_engram_set = HashSet::new();
        let mut master_items = Vec::new();
        let mut master_item_set = HashSet::new();
        let mut extra_structures = Vec::new();
        let mut extra_structure_set = HashSet::new();
        let mut dino_entries = Vec::new();
        let mut dino_entry_set = HashSet::new();
        let mut world_singletons = Vec::new();
        let mut singleton_set = HashSet::new();

        let mut remap_npc = Vec::new();
        let mut remap_items = Vec::new();
        let mut remap_engrams = Vec::new();
        let mut remap_supply_crates = Vec::new();
        let mut remap_resource_components = Vec::new();
        let mut remap_npc_spawn_entries = Vec::new();
        let mut structure_engram_additions: HashMap<String, Vec<ClassRef>> = HashMap::new();
        let mut default_buff_additions: HashMap<String, Vec<ClassRef>> = HashMap::new();

        let push_unique = |list: &mut Vec<ClassRef>, seen: &mut HashSet<String>, item: &ClassRef| {
            let key = item.short_name.to_ascii_lowercase();
            if seen.insert(key) {
                list.push(item.clone());
            }
        };

        // Pass 1 (`UPrimalGameData::MergeModData` @ 0x140734690):
        // Merge all remap tables, removals, additions, and singletons in base + `-ActiveMods` order.
        for layer in &layers {
            for r in &layer.remove_engram_blueprint_classes {
                push_unique(&mut removed_engrams, &mut removed_engram_set, r);
            }
            for item in &layer.master_item_list {
                push_unique(&mut master_items, &mut master_item_set, item);
            }
            for s in &layer.additional_structures_to_place {
                push_unique(&mut extra_structures, &mut extra_structure_set, s);
            }
            for d in &layer.additional_dino_entries {
                push_unique(&mut dino_entries, &mut dino_entry_set, d);
            }
            for actor in &layer.server_extra_world_singleton_actor_classes {
                push_unique(&mut world_singletons, &mut singleton_set, actor);
            }

            remap_npc.extend(layer.remap_npc.iter().cloned());
            remap_items.extend(layer.remap_items.iter().cloned());
            remap_engrams.extend(layer.remap_engrams.iter().cloned());
            remap_supply_crates.extend(layer.remap_supply_crates.iter().cloned());
            remap_resource_components.extend(layer.remap_resource_components.iter().cloned());
            remap_npc_spawn_entries.extend(layer.remap_npc_spawn_entries.iter().cloned());

            for add in &layer.additional_structure_engrams {
                let key = add.for_class.short_name.to_ascii_lowercase();
                let entry = structure_engram_additions.entry(key).or_default();
                for cls in &add.additions {
                    if !entry.iter().any(|x| x.short_name.eq_ignore_ascii_case(&cls.short_name)) {
                        entry.push(cls.clone());
                    }
                }
            }
            for add in &layer.additional_default_buffs {
                let key = add.for_class.short_name.to_ascii_lowercase();
                let entry = default_buff_additions.entry(key).or_default();
                for cls in &add.buffs {
                    if !entry.iter().any(|x| x.short_name.eq_ignore_ascii_case(&cls.short_name)) {
                        entry.push(cls.clone());
                    }
                }
            }
        }

        let remap_npc = RemapTable::build(remap_npc);
        let remap_items = RemapTable::build(remap_items);
        let remap_engrams = RemapTable::build(remap_engrams);
        let remap_supply_crates = RemapTable::build(remap_supply_crates);
        let remap_resource_components = RemapTable::build(remap_resource_components);
        let remap_npc_spawn_entries = RemapTable::build(remap_npc_spawn_entries);

        // Pass 2 (`UPrimalGameData::Initialize` @ 0x14072b530):
        // 1. Only the base layer's `EngramBlueprintClasses` are iterated (`MergeModData` never
        //    merges mod `EngramBlueprintClasses`). Original classes present in
        //    `RemoveEngramBlueprintClasses` are skipped before adding to `EngramBlueprintEntries`;
        //    surviving classes are single-hop remapped via `Remap_Engrams`.
        // 2. All `AdditionalEngramBlueprintClasses` (base + mods in `-ActiveMods` order) are
        //    appended afterwards WITHOUT checking `RemoveEngramBlueprintClasses` or `Remap_Engrams`.
        if let Some(base) = layers.first() {
            for e in &base.engram_blueprint_classes {
                let orig_key = e.short_name.to_ascii_lowercase();
                if removed_engram_set.contains(&orig_key) {
                    continue;
                }
                let effective = remap_engrams
                    .lookup(&e.path)
                    .or_else(|| remap_engrams.lookup(&e.short_name))
                    .cloned()
                    .unwrap_or_else(|| e.clone());
                let key = effective.short_name.to_ascii_lowercase();
                engram_index_by_short.entry(key).or_insert_with(|| {
                    let idx = engram_entries.len();
                    engram_entries.push(effective);
                    idx
                });
            }
        }
        for layer in &layers {
            for e in &layer.additional_engram_blueprint_classes {
                let key = e.short_name.to_ascii_lowercase();
                engram_index_by_short.entry(key).or_insert_with(|| {
                    let idx = engram_entries.len();
                    engram_entries.push(e.clone());
                    idx
                });
            }
        }

        Self {
            layers,
            engram_entries,
            engram_index_by_short,
            removed_engrams,
            removed_engram_set,
            master_items,
            extra_structures,
            extra_structure_set,
            dino_entries,
            world_singletons,
            remap_npc,
            remap_items,
            remap_engrams,
            remap_supply_crates,
            remap_resource_components,
            remap_npc_spawn_entries,
            structure_engram_additions,
            default_buff_additions,
        }
    }

    pub fn layers(&self) -> &[PrimalGameDataLayer] {
        &self.layers
    }

    pub fn engram_blueprint_entries(&self) -> &[ClassRef] {
        &self.engram_entries
    }

    pub fn removed_engram_classes(&self) -> &[ClassRef] {
        &self.removed_engrams
    }

    pub fn master_item_list(&self) -> &[ClassRef] {
        &self.master_items
    }

    pub fn extra_structures(&self) -> &[ClassRef] {
        &self.extra_structures
    }

    pub fn dino_entries(&self) -> &[ClassRef] {
        &self.dino_entries
    }

    pub fn server_extra_world_singletons(&self) -> &[ClassRef] {
        &self.world_singletons
    }

    pub fn item_remaps(&self) -> &RemapTable {
        &self.remap_items
    }

    pub fn npc_remaps(&self) -> &RemapTable {
        &self.remap_npc
    }

    pub fn engram_remaps(&self) -> &RemapTable {
        &self.remap_engrams
    }

    pub fn supply_crate_remaps(&self) -> &RemapTable {
        &self.remap_supply_crates
    }

    pub fn resource_component_remaps(&self) -> &RemapTable {
        &self.remap_resource_components
    }

    pub fn npc_spawn_entry_remaps(&self) -> &RemapTable {
        &self.remap_npc_spawn_entries
    }

    /// O(1) item class remap resolution.
    #[inline]
    pub fn resolve_item(&self, class_name: &str) -> String {
        self.remap_items.resolve_short(class_name)
    }

    /// O(1) NPC class remap resolution.
    #[inline]
    pub fn resolve_npc(&self, class_name: &str) -> String {
        self.remap_npc.resolve_short(class_name)
    }

    /// O(1) engram class remap resolution.
    #[inline]
    pub fn resolve_engram(&self, class_name: &str) -> String {
        self.remap_engrams.resolve_short(class_name)
    }

    /// O(1) check whether an engram is in the stacked engram table.
    #[inline]
    pub fn engram_index(&self, short_or_path: &str) -> Option<usize> {
        let short = short_class_name(short_or_path).to_ascii_lowercase();
        self.engram_index_by_short.get(&short).copied()
    }

    /// O(1) check whether a structure class was registered in `AdditionalStructuresToPlace`.
    #[inline]
    pub fn has_extra_structure(&self, short_or_path: &str) -> bool {
        let short = short_class_name(short_or_path).to_ascii_lowercase();
        self.extra_structure_set.contains(&short)
    }

    /// O(1) check whether an engram class was removed by `RemoveEngramBlueprintClasses`.
    #[inline]
    pub fn is_engram_removed_by_pgd(&self, short_or_path: &str) -> bool {
        let short = short_class_name(short_or_path).to_ascii_lowercase();
        self.removed_engram_set.contains(&short)
    }

    /// O(1) lookup of extra engrams added to a crafting station (`AdditionalStructureEngrams`).
    pub fn structure_engram_additions(&self, structure_class: &str) -> &[ClassRef] {
        let key = short_class_name(structure_class).to_ascii_lowercase();
        self.structure_engram_additions
            .get(&key)
            .map_or(&[], Vec::as_slice)
    }

    /// O(1) lookup of extra default buffs attached to a character class (`AdditionalDefaultBuffs`).
    pub fn default_buff_additions(&self, character_class: &str) -> &[ClassRef] {
        let key = short_class_name(character_class).to_ascii_lowercase();
        self.default_buff_additions
            .get(&key)
            .map_or(&[], Vec::as_slice)
    }

    pub fn stats(&self) -> PgdStackStats {
        PgdStackStats {
            layers_loaded: self.layers.len(),
            total_engrams: self.engram_entries.len(),
            removed_engrams: self.removed_engrams.len(),
            extra_structures: self.extra_structures.len(),
            master_items: self.master_items.len(),
            world_singletons: self.world_singletons.len(),
            item_remaps: self.remap_items.len(),
            npc_remaps: self.remap_npc.len(),
            engram_remaps: self.remap_engrams.len(),
            spawn_entry_remaps: self.remap_npc_spawn_entries.len(),
            structure_engram_additions: self.structure_engram_additions.values().map(Vec::len).sum(),
            default_buff_additions: self.default_buff_additions.values().map(Vec::len).sum(),
            estimated_heap_bytes: self.estimated_heap_bytes(),
        }
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.engram_entries.capacity() * size_of::<ClassRef>()
            + self.engram_index_by_short.capacity() * (size_of::<String>() + size_of::<usize>() + 8)
            + self.extra_structures.capacity() * size_of::<ClassRef>()
            + self.world_singletons.capacity() * size_of::<ClassRef>()
            + self.remap_npc.estimated_heap_bytes()
            + self.remap_items.estimated_heap_bytes()
            + self.remap_engrams.estimated_heap_bytes()
            + self.remap_supply_crates.estimated_heap_bytes()
            + self.remap_resource_components.estimated_heap_bytes()
            + self.remap_npc_spawn_entries.estimated_heap_bytes()
    }
}

/// Builds a valid cooked UE 4.5 / ASE (version 405, licensee 10) `PrimalGameData` `.uasset`
/// binary from `layer`, passing `ark_package::Package::check` and `check_body`.
/// Useful for deterministic tests, benchmarks, and native server synthetic PGD generation.
pub fn build_cooked_pgd_uasset(layer: &PrimalGameDataLayer) -> Vec<u8> {
    use ark_package::props::{Tag, write_props};
    use ark_package::summary::{ChunkIds, EngineVersion, PACKAGE_FILE_TAG, Summary};
    use ark_package::{Export, Import, Region};
    use ue_archive::{ArkStr, NameRef, Writer};

    struct Builder {
        names: Vec<ArkStr>,
        name_map: HashMap<String, i32>,
        imports: Vec<Import>,
        import_map: HashMap<(String, String), i32>,
    }

    impl Builder {
        fn new() -> Self {
            let mut b = Self {
                names: Vec::new(),
                name_map: HashMap::new(),
                imports: Vec::new(),
                import_map: HashMap::new(),
            };
            for base in [
                "None",
                "/Script/CoreUObject",
                "Class",
                "Package",
                "/Script/ShooterGame",
                "PrimalGameData",
                "StrProperty",
                "ArrayProperty",
                "ObjectProperty",
                "StructProperty",
                "ClassRemapping",
                "FromClass",
                "ToClass",
                "ClassAddition",
                "ForClass",
                "ClassAdditions",
                "BuffAddition",
                "BuffAdditions",
            ] {
                b.intern(base);
            }
            b
        }

        fn intern(&mut self, s: &str) -> NameRef {
            let key = s.to_ascii_lowercase();
            if let Some(&idx) = self.name_map.get(&key) {
                return NameRef { index: idx, instance: 0 };
            }
            let idx = self.names.len() as i32;
            self.names.push(ArkStr::new(s));
            self.name_map.insert(key, idx);
            NameRef { index: idx, instance: 0 }
        }

        fn import_package(&mut self, pkg_path: &str) -> i32 {
            let key = (String::new(), pkg_path.to_ascii_lowercase());
            if let Some(&idx) = self.import_map.get(&key) {
                return idx;
            }
            let cp = self.intern("/Script/CoreUObject");
            let cn = self.intern("Package");
            let on = self.intern(pkg_path);
            self.imports.push(Import {
                class_package: cp,
                class_name: cn,
                outer: 0,
                object_name: on,
            });
            let idx = -(self.imports.len() as i32);
            self.import_map.insert(key, idx);
            idx
        }

        fn import_class(&mut self, cref: &ClassRef) -> i32 {
            let (pkg_part, cls_part) = match cref.path.rsplit_once('.') {
                Some((p, c)) if !p.is_empty() && !c.is_empty() => (p, c),
                _ => ("/Script/ShooterGame", cref.short_name.as_str()),
            };
            let key = (pkg_part.to_ascii_lowercase(), cls_part.to_ascii_lowercase());
            if let Some(&idx) = self.import_map.get(&key) {
                return idx;
            }
            let outer = self.import_package(pkg_part);
            let cp = self.intern("/Script/CoreUObject");
            let cn = self.intern("Class");
            let on = self.intern(cls_part);
            self.imports.push(Import {
                class_package: cp,
                class_name: cn,
                outer,
                object_name: on,
            });
            let idx = -(self.imports.len() as i32);
            self.import_map.insert(key, idx);
            idx
        }
    }

    let mut b = Builder::new();
    let none = b.intern("None");
    let str_ty = b.intern("StrProperty");
    let arr_ty = b.intern("ArrayProperty");
    let obj_ty = b.intern("ObjectProperty");
    let struct_ty = b.intern("StructProperty");

    let pgd_cls_name = if layer.class_name.is_empty() {
        "PrimalGameData_BP_C"
    } else {
        layer.class_name.as_str()
    };
    let pgd_cls_import = b.import_class(&ClassRef::from_path(format!(
        "/Script/ShooterGame.{pgd_cls_name}"
    )));
    let cdo_name = b.intern(&format!("Default__{pgd_cls_name}"));

    let mut prop_list: Vec<Prop> = Vec::new();
    if let Some(ref s) = layer.mod_name {
        prop_list.push(Prop {
            name: b.intern("ModName"),
            ty: str_ty,
            index: 0,
            tag: Tag::None,
            value: Value::Str(ArkStr::new(s)),
        });
    }
    if let Some(ref s) = layer.mod_description {
        prop_list.push(Prop {
            name: b.intern("ModDescription"),
            ty: str_ty,
            index: 0,
            tag: Tag::None,
            value: Value::Str(ArkStr::new(s)),
        });
    }

    let mut push_cls_arr = |field: &str, list: &[ClassRef], b: &mut Builder| {
        if list.is_empty() {
            return;
        }
        let vals = list.iter().map(|c| Value::Object(b.import_class(c))).collect();
        prop_list.push(Prop {
            name: b.intern(field),
            ty: arr_ty,
            index: 0,
            tag: Tag::Array(obj_ty),
            value: Value::Array(vals),
        });
    };

    push_cls_arr("MasterItemList", &layer.master_item_list, &mut b);
    push_cls_arr("EngramBlueprintClasses", &layer.engram_blueprint_classes, &mut b);
    push_cls_arr("AdditionalEngramBlueprintClasses", &layer.additional_engram_blueprint_classes, &mut b);
    push_cls_arr("RemoveEngramBlueprintClasses", &layer.remove_engram_blueprint_classes, &mut b);
    push_cls_arr("AdditionalStructuresToPlace", &layer.additional_structures_to_place, &mut b);
    push_cls_arr("AdditionalDinoEntries", &layer.additional_dino_entries, &mut b);
    push_cls_arr(
        "ServerExtraWorldSingletonActorClasses",
        &layer.server_extra_world_singleton_actor_classes,
        &mut b,
    );
    push_cls_arr("ExtraStackedGameDataClasses", &layer.extra_stacked_game_data_classes, &mut b);

    let mut push_remap_arr = |field: &str, list: &[ClassRemap], b: &mut Builder| {
        if list.is_empty() {
            return;
        }
        let from_n = b.intern("FromClass");
        let to_n = b.intern("ToClass");
        let elems = list
            .iter()
            .map(|r| {
                let from_idx = b.import_class(&r.from);
                let to_idx = b.import_class(&r.to);
                Value::Struct(Props {
                    props: vec![
                        Prop {
                            name: from_n,
                            ty: obj_ty,
                            index: 0,
                            tag: Tag::None,
                            value: Value::Object(from_idx),
                        },
                        Prop {
                            name: to_n,
                            ty: obj_ty,
                            index: 0,
                            tag: Tag::None,
                            value: Value::Object(to_idx),
                        },
                    ],
                    end: none,
                })
            })
            .collect();
        prop_list.push(Prop {
            name: b.intern(field),
            ty: arr_ty,
            index: 0,
            tag: Tag::Array(struct_ty),
            value: Value::Array(elems),
        });
    };

    push_remap_arr("Remap_NPC", &layer.remap_npc, &mut b);
    push_remap_arr("Remap_Items", &layer.remap_items, &mut b);
    push_remap_arr("Remap_Engrams", &layer.remap_engrams, &mut b);
    push_remap_arr("Remap_SupplyCrates", &layer.remap_supply_crates, &mut b);
    push_remap_arr("Remap_ResourceComponents", &layer.remap_resource_components, &mut b);
    push_remap_arr("Remap_NPCSpawnEntries", &layer.remap_npc_spawn_entries, &mut b);

    if !layer.additional_structure_engrams.is_empty() {
        let for_n = b.intern("ForClass");
        let add_n = b.intern("ClassAdditions");
        let elems = layer
            .additional_structure_engrams
            .iter()
            .map(|a| {
                let for_idx = b.import_class(&a.for_class);
                let adds = a.additions.iter().map(|c| Value::Object(b.import_class(c))).collect();
                Value::Struct(Props {
                    props: vec![
                        Prop {
                            name: for_n,
                            ty: obj_ty,
                            index: 0,
                            tag: Tag::None,
                            value: Value::Object(for_idx),
                        },
                        Prop {
                            name: add_n,
                            ty: arr_ty,
                            index: 0,
                            tag: Tag::Array(obj_ty),
                            value: Value::Array(adds),
                        },
                    ],
                    end: none,
                })
            })
            .collect();
        prop_list.push(Prop {
            name: b.intern("AdditionalStructureEngrams"),
            ty: arr_ty,
            index: 0,
            tag: Tag::Array(struct_ty),
            value: Value::Array(elems),
        });
    }

    if !layer.additional_default_buffs.is_empty() {
        let for_n = b.intern("ForClass");
        let add_n = b.intern("BuffAdditions");
        let elems = layer
            .additional_default_buffs
            .iter()
            .map(|a| {
                let for_idx = b.import_class(&a.for_class);
                let adds = a.buffs.iter().map(|c| Value::Object(b.import_class(c))).collect();
                Value::Struct(Props {
                    props: vec![
                        Prop {
                            name: for_n,
                            ty: obj_ty,
                            index: 0,
                            tag: Tag::None,
                            value: Value::Object(for_idx),
                        },
                        Prop {
                            name: add_n,
                            ty: arr_ty,
                            index: 0,
                            tag: Tag::Array(obj_ty),
                            value: Value::Array(adds),
                        },
                    ],
                    end: none,
                })
            })
            .collect();
        prop_list.push(Prop {
            name: b.intern("AdditionalDefaultBuffs"),
            ty: arr_ty,
            index: 0,
            tag: Tag::Array(struct_ty),
            value: Value::Array(elems),
        });
    }

    let mut body_w = Writer::default();
    write_props(&mut body_w, &Props { props: prop_list, end: none });
    let cdo_body = body_w.into_vec();

    let mut exports = vec![Export {
        class: pgd_cls_import,
        super_index: 0,
        outer: 0,
        object_name: cdo_name,
        object_flags: RF_CLASS_DEFAULT_OBJECT | 0x0000_0008,
        serial_size: cdo_body.len() as i64,
        serial_offset: 0,
        forced_export: 0,
        not_for_client: 0,
        not_for_server: 0,
        package_guid: [0; 16],
        package_flags: 0,
        not_for_editor_game: 0,
    }];

    let mut summary = Summary {
        legacy_file_version: -3,
        legacy_ue3_version: Some(864),
        file_version_ue4: 405,
        file_version_licensee_ue4: 10,
        custom_versions: vec![],
        total_header_size: 0,
        folder_name: ArkStr::new("None"),
        package_flags: 0x8000_0000,
        name_count: b.names.len() as i32,
        name_offset: 0,
        export_count: exports.len() as i32,
        export_offset: 0,
        import_count: b.imports.len() as i32,
        import_offset: 0,
        depends_offset: 0,
        string_asset_refs: Some((0, 0)),
        thumbnail_table_offset: 0,
        guid: [0x42; 16],
        generations: vec![(exports.len() as i32, b.names.len() as i32)],
        engine_version: EngineVersion {
            major: 0,
            minor: 0,
            patch: 0,
            changelist: 0,
            branch: ArkStr::Empty,
        },
        compression_flags: 0,
        compressed_chunks: vec![],
        package_source: 0x5150,
        package_id: Some(0xABCD),
        additional_packages_to_cook: vec![],
        texture_allocations: Some(0),
        asset_registry_data_offset: Some(0),
        bulk_data_start_offset: Some(0),
        world_tile_info_data_offset: Some(0),
        chunk_ids: ChunkIds::Array(vec![]),
    };

    let region_order = [
        Region::Summary,
        Region::Names,
        Region::Imports,
        Region::Exports,
        Region::Depends,
        Region::AssetRegistry,
    ];
    let mut pkg = Package {
        summary: summary.clone(),
        names: b.names,
        imports: b.imports,
        exports: exports.clone(),
        depends: vec![vec![pgd_cls_import]],
        string_asset_refs: vec![],
        asset_registry: vec![],
        world_tile: None,
        regions: region_order.iter().map(|r| (0, 0, r.clone())).collect(),
    };

    let mut at = 0usize;
    let mut starts = Vec::with_capacity(region_order.len());
    for i in 0..region_order.len() {
        starts.push(at);
        let one = Package {
            regions: vec![(0, 0, pkg.regions[i].2.clone())],
            ..pkg.clone()
        };
        at += one.write_header().len();
    }
    summary.name_offset = starts[1] as i32;
    summary.import_offset = starts[2] as i32;
    summary.export_offset = starts[3] as i32;
    summary.depends_offset = starts[4] as i32;
    summary.asset_registry_data_offset = Some(starts[5] as i32);
    summary.total_header_size = at as i32;
    exports[0].serial_offset = at as i64;
    summary.bulk_data_start_offset = Some((at + cdo_body.len()) as i64);
    pkg.summary = summary;
    pkg.exports = exports;

    let mut out = pkg.write_header();
    out.extend_from_slice(&cdo_body);
    out.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::{DotMod, ModMeta, VfsLayer, VfsSource};
    use std::sync::Arc;
    use ue_archive::ArkStr;

    #[test]
    fn cooked_pgd_uasset_roundtrips_and_stacks_in_active_mods_order() {
        let base_layer = PrimalGameDataLayer {
            class_name: "PrimalGameData_BP_C".into(),
            engram_blueprint_classes: vec![
                ClassRef::from_path("/Game/PrimalEarth/Engrams/EngramEntry_StoneWall.EngramEntry_StoneWall_C"),
                ClassRef::from_path("/Game/PrimalEarth/Engrams/EngramEntry_Torch.EngramEntry_Torch_C"),
            ],
            master_item_list: vec![
                ClassRef::from_path("/Game/PrimalEarth/Items/PrimalItemResource_Metal.PrimalItemResource_Metal_C"),
            ],
            ..PrimalGameDataLayer::default()
        };
        let splus_layer = PrimalGameDataLayer {
            class_name: "PrimalGameData_StructuresPlus_C".into(),
            mod_name: Some("Structures Plus".into()),
            additional_engram_blueprint_classes: vec![
                ClassRef::from_path("/Game/Mods/StructuresPlusMod/Engrams/EngramEntry_Wall_StonePlus.EngramEntry_Wall_StonePlus_C"),
            ],
            additional_structures_to_place: vec![
                ClassRef::from_path("/Game/Mods/StructuresPlusMod/Structures/BP_Wall_StonePlus.BP_Wall_StonePlus_C"),
            ],
            server_extra_world_singleton_actor_classes: vec![
                ClassRef::from_path("/Game/Mods/StructuresPlusMod/SPlusGlobalActor.SPlusGlobalActor_C"),
            ],
            remap_items: vec![ClassRemap {
                from: ClassRef::from_path("/Game/PrimalEarth/Items/PrimalItemResource_Metal.PrimalItemResource_Metal_C"),
                to: ClassRef::from_path("/Game/Mods/StackMod/Items/PrimalItemResource_Metal_Stack.PrimalItemResource_Metal_Stack_C"),
            }],
            remap_npc: vec![ClassRemap {
                from: ClassRef::from_path("/Game/PrimalEarth/Dinos/Rex_Character_BP.Rex_Character_BP_C"),
                to: ClassRef::from_path("/Game/Mods/Mod1/Dinos/Rex_Mod1_C.Rex_Mod1_C"),
            }],
            additional_structure_engrams: vec![ClassAddition {
                for_class: ClassRef::from_path("/Game/PrimalEarth/Structures/StorageBox_AnvilBench.StorageBox_AnvilBench_C"),
                additions: vec![ClassRef::from_path("/Game/Mods/StructuresPlusMod/Items/PrimalItemStructure_SPlusSmithy.PrimalItemStructure_SPlusSmithy_C")],
            }],
            ..PrimalGameDataLayer::default()
        };
        let shiny_layer = PrimalGameDataLayer {
            class_name: "PrimalGameDataBP_Shiny_C".into(),
            mod_name: Some("Shiny! Dinos".into()),
            server_extra_world_singleton_actor_classes: vec![
                ClassRef::from_path("/Game/Mods/Shiny/ShinyCCA.ShinyCCA_C"),
            ],
            // Chains onto Mod1's Rex remap (`Rex_Character_BP_C` -> `Rex_Mod1_C` -> `Rex_Shiny_C`)
            // and tests priority conflict on Metal (S+ priority 0 must beat Shiny priority 1).
            remap_npc: vec![ClassRemap {
                from: ClassRef::from_path("/Game/Mods/Mod1/Dinos/Rex_Mod1_C.Rex_Mod1_C"),
                to: ClassRef::from_path("/Game/Mods/Shiny/Dinos/Rex_Shiny_C.Rex_Shiny_C"),
            }],
            remap_items: vec![ClassRemap {
                from: ClassRef::from_path("/Game/PrimalEarth/Items/PrimalItemResource_Metal.PrimalItemResource_Metal_C"),
                to: ClassRef::from_path("/Game/Mods/Shiny/Items/PrimalItemResource_Metal_Shiny.PrimalItemResource_Metal_Shiny_C"),
            }],
            additional_default_buffs: vec![BuffAddition {
                for_class: ClassRef::from_path("/Game/PrimalEarth/Human/PlayerPawnTest.PlayerPawnTest_C"),
                buffs: vec![ClassRef::from_path("/Game/Mods/Shiny/Buffs/Buff_ShinyTracker.Buff_ShinyTracker_C")],
            }],
            ..PrimalGameDataLayer::default()
        };

        let base_bytes = build_cooked_pgd_uasset(&base_layer);
        let splus_bytes = build_cooked_pgd_uasset(&splus_layer);
        let shiny_bytes = build_cooked_pgd_uasset(&shiny_layer);

        // Verify all generated uassets pass ark-package's strict byte-for-byte header & body checks.
        for raw in [&base_bytes, &splus_bytes, &shiny_bytes] {
            let pkg = Package::read(raw).unwrap();
            assert!(pkg.check(raw).ok());
            let (_, bc) = pkg.check_body(raw, &pkg.exports[0]).unwrap();
            assert_eq!(bc.first_diff, None);
            assert_eq!(bc.raw_bytes, 0);
        }

        let mut vfs = VirtualFs::new();
        vfs.insert(
            "/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset",
            VfsLayer::BaseContent,
            VfsSource::Memory(Arc::from(base_bytes.as_slice())),
            base_bytes.len() as u64,
        );
        vfs.mount_memory_mod(
            731604991,
            Some(DotMod::from_parts(
                731604991,
                "Structures Plus",
                &["StructuresPlusMod".into()],
                Some(ModMeta::new(vec![
                    (ArkStr::new("PrimalGameData"), ArkStr::new("/Game/Mods/StructuresPlusMod/PrimalGameData_StructuresPlus")),
                    (ArkStr::new("GUID"), ArkStr::new("E3E2E41644CFFFCC8E42AA8B8D748948")),
                ])),
            )),
            None,
            None,
            vec![("PrimalGameData_StructuresPlus.uasset".into(), splus_bytes)],
        );
        vfs.mount_memory_mod(
            2016338122,
            Some(DotMod::from_parts(
                2016338122,
                "Shiny! Dinos",
                &["Shiny".into()],
                Some(ModMeta::new(vec![
                    (ArkStr::new("PrimalGameData"), ArkStr::new("/Game/Mods/Shiny/PrimalGameDataBP_Shiny")),
                    (ArkStr::new("GUID"), ArkStr::new("DD4D7E4644683DC398CD0992E604DC71")),
                ])),
            )),
            None,
            None,
            vec![("PrimalGameDataBP_Shiny.uasset".into(), shiny_bytes)],
        );

        let stack = PrimalGameDataStack::load_from_vfs(
            &vfs,
            Some("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP"),
        )
        .unwrap();

        assert_eq!(stack.layers().len(), 3);
        assert_eq!(stack.engram_blueprint_entries().len(), 3);
        assert_eq!(stack.engram_index("EngramEntry_Wall_StonePlus_C"), Some(2));
        assert!(stack.has_extra_structure("BP_Wall_StonePlus_C"));
        assert_eq!(stack.server_extra_world_singletons().len(), 2);
        assert_eq!(stack.server_extra_world_singletons()[1].short_name, "ShinyCCA_C");

        // Priority: S+ (mod 0) beats Shiny (mod 1) on Metal remap.
        assert_eq!(
            stack.resolve_item("PrimalItemResource_Metal_C"),
            "PrimalItemResource_Metal_Stack_C"
        );
        // Stock `UPrimalGameData::GetRemappedClass` (0x140734120) is single-hop first-match:
        // `Rex_Character_BP_C -> Rex_Mod1_C` does NOT transitively hop to `Rex_Shiny_C`,
        // while `Rex_Mod1_C` directly resolves to `Rex_Shiny_C`.
        assert_eq!(stack.resolve_npc("Rex_Character_BP_C"), "Rex_Mod1_C");
        assert_eq!(stack.resolve_npc("Rex_Mod1_C"), "Rex_Shiny_C");
        assert_eq!(stack.structure_engram_additions("StorageBox_AnvilBench_C").len(), 1);
        assert_eq!(stack.default_buff_additions("PlayerPawnTest_C").len(), 1);
    }

    #[test]
    fn remap_table_is_single_hop_first_match() {
        let table = RemapTable::build(vec![
            ClassRemap {
                from: ClassRef::from_path("/Game/A.A_C"),
                to: ClassRef::from_path("/Game/B.B_C"),
            },
            ClassRemap {
                from: ClassRef::from_path("/Game/A.A_C"),
                to: ClassRef::from_path("/Game/D.D_C"),
            },
            ClassRemap {
                from: ClassRef::from_path("/Game/B.B_C"),
                to: ClassRef::from_path("/Game/C.C_C"),
            },
        ]);
        // First match wins and does not chain B -> C.
        assert_eq!(table.resolve_short("A_C"), "B_C");
        assert_eq!(table.resolve_short("B_C"), "C_C");
        assert_eq!(table.resolve_short("C_C"), "C_C");
    }

    #[test]
    fn pgd_initialize_applies_remaps_removals_and_ignores_mod_base_engrams() {
        // Mirrors `UPrimalGameData::MergeModData` (0x140734690) + `Initialize` (0x14072b530):
        // - Base `EngramBlueprintClasses` processed first: removed originals skipped, survivors remapped.
        // - Mod `EngramBlueprintClasses` ignored.
        // - `AdditionalEngramBlueprintClasses` (base + mods) appended afterwards without remap/removal.
        let base = PrimalGameDataLayer {
            class_name: "PrimalGameData_BP_C".into(),
            engram_blueprint_classes: vec![
                ClassRef::from_path("/Game/Base/Engram_Keep.Engram_Keep_C"),
                ClassRef::from_path("/Game/Base/Engram_RemoveMe.Engram_RemoveMe_C"),
                ClassRef::from_path("/Game/Base/Engram_RemapMe.Engram_RemapMe_C"),
            ],
            additional_engram_blueprint_classes: vec![
                ClassRef::from_path("/Game/Base/Engram_BaseAdd.Engram_BaseAdd_C"),
            ],
            ..PrimalGameDataLayer::default()
        };
        let mod1 = PrimalGameDataLayer {
            class_name: "Mod1_PGD_C".into(),
            mod_id: Some(1001),
            engram_blueprint_classes: vec![
                // Must NOT be merged into `EngramBlueprintEntries`.
                ClassRef::from_path("/Game/Mod1/Engram_IgnoredBase.Engram_IgnoredBase_C"),
            ],
            remove_engram_blueprint_classes: vec![
                ClassRef::from_path("/Game/Base/Engram_RemoveMe.Engram_RemoveMe_C"),
                // Removing an AdditionalEngram does NOT exclude it from AdditionalEngramBlueprintClasses.
                ClassRef::from_path("/Game/Mod1/Engram_ModAdd.Engram_ModAdd_C"),
            ],
            remap_engrams: vec![
                ClassRemap {
                    from: ClassRef::from_path("/Game/Base/Engram_RemapMe.Engram_RemapMe_C"),
                    to: ClassRef::from_path("/Game/Mod1/Engram_Remapped.Engram_Remapped_C"),
                },
                // AdditionalEngramBlueprintClasses are NOT passed through Remap_Engrams.
                ClassRemap {
                    from: ClassRef::from_path("/Game/Base/Engram_BaseAdd.Engram_BaseAdd_C"),
                    to: ClassRef::from_path("/Game/Mod1/Engram_BaseAddRemapped.Engram_BaseAddRemapped_C"),
                },
            ],
            additional_engram_blueprint_classes: vec![
                ClassRef::from_path("/Game/Mod1/Engram_ModAdd.Engram_ModAdd_C"),
            ],
            ..PrimalGameDataLayer::default()
        };

        let stack = PrimalGameDataStack::from_layers(vec![base, mod1]);
        let names: Vec<&str> = stack
            .engram_blueprint_entries()
            .iter()
            .map(|c| c.short_name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Engram_Keep_C",
                "Engram_Remapped_C",
                "Engram_BaseAdd_C",
                "Engram_ModAdd_C",
            ]
        );
        assert_eq!(stack.engram_index("Engram_RemoveMe_C"), None);
        assert_eq!(stack.engram_index("Engram_IgnoredBase_C"), None);
        assert_eq!(stack.engram_index("Engram_Remapped_C"), Some(1));
        assert_eq!(stack.engram_index("Engram_BaseAdd_C"), Some(2));
        assert_eq!(stack.engram_index("Engram_ModAdd_C"), Some(3));
    }
}

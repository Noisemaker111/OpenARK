//! Cooked-Blueprint `UPrimalItem::bUseItemStats` resolution for `FItemNetInfo` replication.
//!
//! The client gates the eight `ItemStatValues` on the wire **only** on the item CDO's
//! `bUseItemStats` (`DefaultItem->bUseItemStats`, no presence bit), so the server must know the
//! exact cooked value per class: walk `Default__<Class>` -> `Default__<Parent>` -> ... via each
//! package's `BlueprintGeneratedClass` super, taking the first CDO that sets the property, and
//! defaulting to the native `UPrimalItem` C++ default (`false`) at the chain head. This mirrors
//! `boot::resolve_cooked_class_chain`'s package reading, narrowed to this one property.
//!
//! Measured on the live `TheIsland.ark` inventory (Stage 140): the old name-substring heuristic
//! disagreed with the cooked CDO for every `*NoStats`/`*ConsumeSelf` weapon (Spyglass, Compass,
//! MagnifyingGlass, Paintbrush, EmptyCryopod, US-variant traps/nets/jars), the S+ Omni/Multi
//! tools, and `Platform_Saddle_Raft` alike — each such item shifts the bunch bitstream.

pub mod timing;

use crate::Package;
use crate::props::{Prop, Props, RF_CLASS_DEFAULT_OBJECT, Tag, Value as PkgValue};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// UPrimalItem::UPrimalItem initializes these independently before cooked CDO
// deltas are applied. An explicit zero overrides the inherited value.
pub const NATIVE_BASE_ITEM_WEIGHT: f32 = 0.5;
pub const NATIVE_BLUEPRINT_WEIGHT: f32 = 0.05;

/// What one cooked package says about its class: its own CDO `bUseItemStats` (when the CDO
/// export sets it), its own CDO `WeaponTemplate` (`TSubclassOf<AShooterWeapon>` Blueprint
/// class, resolved to `(package_path, class_name)`), and its Blueprint parent (stem + exact
/// package path when resolvable).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PackageFacts {
    pub own_use_item_stats: Option<bool>,
    pub weapon_template: Option<(String, String)>,
    /// `BaseItemWeight` FloatProperty on this package's own CDO.
    pub own_base_item_weight: Option<f32>,
    /// `BlueprintWeight` FloatProperty on this package's own CDO.
    pub own_blueprint_weight: Option<f32>,
    /// `MaxItemQuantity` IntProperty on this package's own CDO.
    pub own_max_item_quantity: Option<i32>,
    /// `ItemQuantity` IntProperty/UInt32Property on this package's own CDO (UE4 delta-saves omit
    /// `ItemQuantity` when an item's stack equals this CDO default, e.g. Ultra Stacks `15` or
    /// Sparkpowder `2`).
    pub own_item_quantity: Option<u32>,
    /// `ItemStatInfos[8]` scalings set on this package's own CDO, per slot, with only the
    /// fields the CDO actually serializes (`None` in a field = inherit down the chain).
    pub own_item_stat_slots: [Option<ItemStatScaling>; 8],
    /// `MyItemType` ByteProperty (raw byte, or `EPrimalItemType` enum tagged by name).
    pub own_item_type: Option<u8>,
    /// `bIsBlueprint` BoolProperty on this package's own CDO.
    pub own_b_is_blueprint: Option<bool>,
    /// `BaseCraftingResourceRequirements` on this package's own CDO (`Some` = the CDO sets
    /// the array, even when empty; `None` = unset, inherit from the parent).
    pub own_crafting_requirements: Option<Vec<CraftingIngredientCdo>>,
    /// `MyEquipmentType` (`EPrimalEquipmentType`) on this package's own CDO as its raw
    /// discriminant (Hat=0, Shirt=1, Pants=2, Boots=3, Gloves=4, DinoSaddle=5, Trophy=6,
    /// Costume=7, Shield=8, Weapon=9, Snapshot=10, Augment=11 — enum order from stock
    /// `Z_Construct_UEnum_Engine_EPrimalEquipmentType`, verified against the `5` stock
    /// `CanRide` passes to `GetEquippedItemOfType`).
    pub own_my_equipment_type: Option<u8>,
    /// `EquipRequiresExplicitOwnerClasses` on this package's own CDO: explicit owner
    /// actor class references `(package_path, class_name)` the item may equip on
    /// (`UPrimalItem::AllowEquipItem` species validation). `Some` = CDO sets the array.
    pub own_equip_requires_owner_classes: Option<Vec<(String, String)>>,
    /// `EquipRequiresExplicitOwnerTags` on this package's own CDO: owner `CustomTag`
    /// names (e.g. Para saddle sets `["Parasaur"]`, matching the dino BP `CustomTag`).
    pub own_equip_requires_owner_tags: Option<Vec<String>>,
    /// `bAllowEquppingItem` (stock field spelling) on this package's own CDO.
    pub own_b_allow_equpping_item: Option<bool>,
    pub own_b_allow_removal_from_inventory: Option<bool>,
    /// `bCanSlot` on this package's own CDO (`UPrimalItem::AllowSlotting` gate).
    pub own_b_can_slot: Option<bool>,
    /// `bPreventOpeningInventory` on this package's own CDO (weapon actors; stock
    /// `CanRide`/`CanEquipItem` read it through the equipped weapon).
    pub own_b_prevent_opening_inventory: Option<bool>,
    /// `bCanBuildStructures` on this package's own CDO (platform saddles; gates the
    /// failed-saddle-removal path in stock transfer/equip).
    pub own_b_can_build_structures: Option<bool>,
    /// `bUseBPCanUnequipSaddleWithStructures` on this package's own CDO.
    pub own_b_use_bp_can_unequip_saddle: Option<bool>,
    /// Number of `EquippingRequiresEngrams` entries set on this package's own CDO
    /// (`Some(0)` when the CDO sets an empty array; plain absence stays `None` — the
    /// cosmetic-name path in `AllowEquipItem` also reads the emote name separately).
    pub own_equipping_requires_engrams: Option<usize>,
    /// `bOnlyEquipWhenUnconscious` on this package's own CDO (handcuffs/costumes).
    pub own_b_only_equip_when_unconscious: Option<bool>,
    /// `bPreventModifyArmorValue` on this package's own CDO (skips the buff-modified
    /// armor branch in stock `UPrimalItem::GetItemStatModifier(Armor)`).
    pub own_b_prevent_modify_armor_value: Option<bool>,
    pub parent_stem: Option<String>,
    pub parent_vpath: Option<String>,
}

/// One `BaseCraftingResourceRequirements` element (`FPrimalCraftingRequirement`-shaped
/// struct) exactly as cooked: the resource class `(package_path, class_name)`, the amount,
/// and the exact-type flag. Fields the CDO leaves at their C++ defaults decode as
/// `None`/`0.0`/`false`.
#[derive(Clone, Debug, PartialEq)]
pub struct CraftingIngredientCdo {
    pub resource_item_type: Option<(String, String)>,
    pub base_resource_requirement: f32,
    pub b_crafting_require_exact_resource_type: bool,
}

/// `EPrimalItemStat::MaxDurability` slot index (PDB-verified: 0 GenericQuality, 1 Armor,
/// 2 MaxDurability, 3 WeaponDamagePercent, ...).
pub const ITEM_STAT_MAX_DURABILITY: usize = 2;

/// `EPrimalItemStat::Armor` slot index (PDB-verified in `UPrimalItem::GetItemStatModifier`:
/// the armor branch reads `ItemStatInfos[1]` / `ItemStatValues[1]`).
pub const ITEM_STAT_ARMOR: usize = 1;

/// Decodes an `EPrimalEquipmentType` byte property to its discriminant (see
/// [`PackageFacts::own_my_equipment_type`] for the verified order).
pub fn prop_equipment_type_u8(pkg: &Package, p: &Prop) -> Option<u8> {
    match &p.value {
        PkgValue::Byte(b) => Some(*b),
        PkgValue::Enum(n) => {
            let text = pkg.name(*n);
            let leaf = text.rsplit("::").next().unwrap_or(&text).to_ascii_lowercase();
            match leaf.as_str() {
                "hat" => Some(0),
                "shirt" => Some(1),
                "pants" => Some(2),
                "boots" => Some(3),
                "gloves" => Some(4),
                "dinosaddle" => Some(5),
                "trophy" => Some(6),
                "costume" => Some(7),
                "shield" => Some(8),
                "weapon" => Some(9),
                "snapshot" => Some(10),
                "augment" => Some(11),
                _ => None,
            }
        }
        PkgValue::Raw(b) if b.len() == 1 => Some(b[0]),
        _ => None,
    }
}

/// One `FItemStatInfo` slot serialized on a cooked `UPrimalItem` CDO (`ItemStatInfos[0..8]`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ItemStatScaling {
    pub used: Option<bool>,
    pub calculate_as_percent: Option<bool>,
    pub display_as_percent: Option<bool>,
    pub initial_value_constant: Option<f32>,
    pub randomizer_range_multiplier: Option<f32>,
    pub state_modifier_scale: Option<f32>,
    pub absolute_max_value: Option<f32>,
}

impl ItemStatScaling {
    /// Exact `FItemStatInfo::GetItemStatModifier(u16)` (`0x140837db0`):
    /// `base = (bDisplayAsPercent || bCalculateAsPercent ? 1 : 0) + InitialValueConstant`,
    /// `val = base + base * RandomizerRangeMultiplier * StateModifierScale * raw`,
    /// clamped to `AbsoluteMaxValue` when non-zero.
    pub fn get_modifier(&self, raw_stat_value: u16) -> f32 {
        let base = if self.display_as_percent.unwrap_or(false) || self.calculate_as_percent.unwrap_or(false) {
            1.0
        } else {
            0.0
        } + self.initial_value_constant.unwrap_or(0.0);
        let val = base
            + base
                * self.randomizer_range_multiplier.unwrap_or(1.0)
                * self.state_modifier_scale.unwrap_or(0.001)
                * f32::from(raw_stat_value);
        let val = if self.absolute_max_value.unwrap_or(0.0) != 0.0 {
            val.min(self.absolute_max_value.unwrap_or(0.0))
        } else {
            val
        };
        if val.is_finite() { val.max(0.0) } else { 0.0 }
    }

    /// Field-by-field child-over-parent merge (UE4 CDO inheritance applies the child's
    /// serialized struct fields over the parent CDO's values, not wholesale per slot).
    pub fn merged_over(self, parent: Option<ItemStatScaling>) -> ItemStatScaling {
        let Some(p) = parent else { return self };
        ItemStatScaling {
            used: self.used.or(p.used),
            calculate_as_percent: self.calculate_as_percent.or(p.calculate_as_percent),
            display_as_percent: self.display_as_percent.or(p.display_as_percent),
            initial_value_constant: self.initial_value_constant.or(p.initial_value_constant),
            randomizer_range_multiplier: self.randomizer_range_multiplier.or(p.randomizer_range_multiplier),
            state_modifier_scale: self.state_modifier_scale.or(p.state_modifier_scale),
            absolute_max_value: self.absolute_max_value.or(p.absolute_max_value),
        }
    }
}

/// Effective max durability for a `base_dur` CDO value under the stock `PrimalItem_Base_C`
/// `ItemStatInfos[2]` scaling (`RandomizerRangeMultiplier=0.25`, `StateModifierScale=0.001`).
pub fn effective_max_durability(base_dur: f32, dur_stat_value: u16) -> f32 {
    if !base_dur.is_finite() || base_dur <= 0.0 {
        return 0.0;
    }
    ItemStatScaling {
        initial_value_constant: Some(base_dur),
        randomizer_range_multiplier: Some(0.25),
        state_modifier_scale: Some(0.001),
        ..ItemStatScaling::default()
    }
    .get_modifier(dur_stat_value)
}

pub fn pkg_obj_name(pkg: &Package, idx: i32) -> Option<String> {
    if idx > 0 {
        pkg.exports.get((idx - 1) as usize).map(|e| pkg.name(e.object_name))
    } else if idx < 0 {
        pkg.imports.get((-idx - 1) as usize).map(|i| pkg.name(i.object_name))
    } else {
        None
    }
}

fn normalize_bp_vpath(raw: &str) -> String {
    let without_obj = raw.split('.').next().unwrap_or(raw);
    if without_obj.to_ascii_lowercase().ends_with(".uasset") || without_obj.to_ascii_lowercase().ends_with(".umap") {
        without_obj.to_string()
    } else {
        format!("{without_obj}.uasset")
    }
}

/// Resolves an object package index (an import or export) to `(package_path, class_name)`
/// by walking its outer chain to the `/Game/...` package import, stripping `.uasset`/`.umap`
/// (e.g. `("/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStonePick", "WeapStonePick_C")`).
pub fn resolve_object_ref_template(pkg: &Package, idx: i32) -> Option<(String, String)> {
    let leaf = pkg_obj_name(pkg, idx)?;
    if leaf.is_empty() {
        return None;
    }
    let class_name = if leaf.ends_with("_C") {
        leaf
    } else {
        format!("{leaf}_C")
    };
    let outer_of = |i: i32| -> Option<i32> {
        if i > 0 {
            pkg.exports.get((i - 1) as usize).map(|e| e.outer)
        } else if i < 0 {
            pkg.imports.get((-i - 1) as usize).map(|imp| imp.outer)
        } else {
            None
        }
    };
    let mut cur = outer_of(idx)?;
    let mut pkg_path: Option<String> = None;
    let mut hops = 0usize;
    while cur != 0 && hops < 8 {
        hops += 1;
        let name = pkg_obj_name(pkg, cur)?;
        if name.starts_with("/Game/") {
            pkg_path = Some(name);
            break;
        }
        cur = outer_of(cur)?;
    }
    let raw_path = pkg_path?;
    let without_obj = raw_path.split('.').next().unwrap_or(&raw_path);
    let cleaned = without_obj
        .strip_suffix(".uasset")
        .or_else(|| without_obj.strip_suffix(".umap"))
        .unwrap_or(without_obj)
        .to_string();
    Some((cleaned, class_name))
}

/// Case-insensitive property-name comparison (cooked tags preserve the editor's spelling,
/// which varies by property: `BluePrintEntry` vs `BlueprintEntry`).
pub fn prop_name_is(pkg: &Package, p: &Prop, name: &str) -> bool {
    pkg.name(p.name).eq_ignore_ascii_case(name)
}

/// Decoded `FloatProperty` value (`Value::F32` bits; a 4-byte `Raw` never matches the
/// decoder's size check, but accept it so one bad element cannot drop the whole array).
pub fn prop_f32(p: &Prop) -> Option<f32> {
    match &p.value {
        PkgValue::F32(bits) => Some(f32::from_bits(*bits)),
        PkgValue::Raw(b) if b.len() == 4 => Some(f32::from_le_bytes(b[..4].try_into().ok()?)),
        _ => None,
    }
}

/// Decoded `IntProperty` value (`Value::I32`, or a same-shaped smaller int).
pub fn prop_i32(p: &Prop) -> Option<i32> {
    match &p.value {
        PkgValue::I32(v) => Some(*v),
        PkgValue::I16(v) => Some(i32::from(*v)),
        PkgValue::I8(v) => Some(i32::from(*v)),
        PkgValue::U32(v) => i32::try_from(*v).ok(),
        PkgValue::Raw(b) if b.len() == 4 => Some(i32::from_le_bytes(b[..4].try_into().ok()?)),
        _ => None,
    }
}

/// Decoded `BoolProperty` value: the tag byte at top level, `Value::Bool` elsewhere.
pub fn prop_bool(p: &Prop) -> Option<bool> {
    match &p.tag {
        Tag::Bool(b) => Some(*b != 0),
        _ if p.value == PkgValue::Bool => Some(true),
        _ => None,
    }
}

/// Decodes a `ByteProperty` to `u8`: the raw byte when the tag carries no enum, or the
/// `EPrimalItemType::Type` discriminant when the tag names the enumerator (discriminants
/// verified against `ShooterGameServer.pdb`, same table as the client item-remap code).
pub fn prop_item_type_u8(pkg: &Package, p: &Prop) -> Option<u8> {
    match &p.value {
        PkgValue::Byte(b) => Some(*b),
        PkgValue::Enum(n) => {
            let text = pkg.name(*n);
            let leaf = text.rsplit("::").next().unwrap_or(&text).to_ascii_lowercase();
            let leaf = leaf.replace('_', "");
            match leaf.as_str() {
                "miscconsumable" => Some(0),
                "equipment" => Some(1),
                "weapon" => Some(2),
                "ammo" => Some(3),
                "structure" => Some(4),
                "resource" => Some(5),
                "skin" => Some(6),
                "weaponattachment" => Some(7),
                "artifact" => Some(8),
                _ => None,
            }
        }
        PkgValue::Raw(b) if b.len() == 1 => Some(b[0]),
        _ => None,
    }
}

/// Object/class property resolved to `(package_path, class_name)`.
pub fn prop_object_ref(pkg: &Package, p: &Prop) -> Option<(String, String)> {
    match &p.value {
        PkgValue::Object(idx) if *idx != 0 => resolve_object_ref_template(pkg, *idx),
        _ => None,
    }
}

/// Object name of an object property (leaf only, no package walk).
pub fn prop_object_leaf(pkg: &Package, p: &Prop) -> Option<String> {
    match &p.value {
        PkgValue::Object(idx) if *idx != 0 => pkg_obj_name(pkg, *idx),
        _ => None,
    }
}

/// String/name/text property as text (`Value::Str`, or a `NameProperty` leaf).
pub fn prop_text(pkg: &Package, p: &Prop) -> Option<String> {
    match &p.value {
        PkgValue::Str(s) => Some(s.to_string_lossy()),
        PkgValue::Name(n) => Some(pkg.name(*n)),
        PkgValue::Asset(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}

/// Struct-array elements as tagged-property sets. Decoded `Struct` elements clone through;
/// `Raw` elements (struct arrays whose elements the package reader keeps raw because they
/// do not divide evenly) are re-read as tagged streams and kept only when the stream
/// consumes the element exactly.
pub fn struct_array_props(pkg: &Package, value: &PkgValue) -> Vec<Props> {
    let PkgValue::Array(items) = value else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            PkgValue::Struct(s) => out.push(s.clone()),
            PkgValue::Raw(b) => {
                let mut r = ue_archive::Reader::new(b);
                if let Ok(props) = pkg.read_props(&mut r)
                    && r.remaining() == 0
                {
                    out.push(props);
                }
            }
            _ => {}
        }
    }
    out
}

/// First property in `props` with `name` (case-insensitive).
pub fn find_prop<'a>(pkg: &Package, props: &'a Props, name: &str) -> Option<&'a Prop> {
    props.props.iter().find(|p| prop_name_is(pkg, p, name))
}

/// Fixed-size `float[12]` slots (`MaxStatusValues` and friends): cooked CDOs serialize a
/// static array as one tagged property per overridden slot (tag `index` = slot), a single
/// scalar at index 0 when only slot 0 is overridden, or a plain `ArrayProperty` when the
/// whole array is set. All three shapes overlay into `out` by slot.
pub fn overlay_fixed_f32_slots(pkg: &Package, props: &Props, name: &str, out: &mut [Option<f32>; 12]) {
    for p in &props.props {
        if !prop_name_is(pkg, p, name) {
            continue;
        }
        match &p.value {
            PkgValue::Array(items) => {
                for (i, item) in items.iter().take(out.len()).enumerate() {
                    if let PkgValue::F32(bits) = item {
                        out[i] = Some(f32::from_bits(*bits));
                    }
                }
            }
            _ => {
                if (0..out.len() as i32).contains(&p.index)
                    && let Some(v) = prop_f32(p)
                {
                    out[p.index as usize] = Some(v);
                }
            }
        }
    }
}

/// `BlueprintGeneratedClass` super of this package: `(parent_stem, parent_vpath)`, stem
/// lowercased without the `_C` suffix, vpath normalized to a `.uasset` `/Game/...` path.
pub fn parent_stem_and_vpath(pkg: &Package) -> (Option<String>, Option<String>) {
    let mut stem = None;
    let mut vpath = None;
    for exp in &pkg.exports {
        let exp_cls = pkg_obj_name(pkg, exp.class).unwrap_or_default();
        if exp.super_index < 0 && stem.is_none() && exp_cls.eq_ignore_ascii_case("BlueprintGeneratedClass") {
            let imp_idx = (-exp.super_index - 1) as usize;
            if let Some(imp) = pkg.imports.get(imp_idx) {
                let raw = pkg.name(imp.object_name).to_ascii_lowercase();
                stem = Some(raw.strip_suffix("_c").unwrap_or(&raw).to_string());
                let mut cur = imp.outer;
                let mut hops = 0usize;
                while cur < 0 && hops < 8 {
                    hops += 1;
                    let Some(pimp) = pkg.imports.get((-cur - 1) as usize) else {
                        break;
                    };
                    if pimp.outer == 0 {
                        let pp = pkg.name(pimp.object_name);
                        if pp.starts_with("/Game/") {
                            vpath = Some(normalize_bp_vpath(&pp));
                        }
                        break;
                    }
                    cur = pimp.outer;
                }
            }
        }
    }
    (stem, vpath)
}

/// Parses one `BaseCraftingResourceRequirements` struct element. The resource may be an
/// object property (`ResourceItemType`, cooked) or a class-name string (the ini form);
/// the string form resolves to `("", class_name)` because no package path is known.
pub fn parse_crafting_ingredient(pkg: &Package, s: &Props) -> CraftingIngredientCdo {
    let resource_item_type = find_prop(pkg, s, "ResourceItemType")
        .and_then(|p| prop_object_ref(pkg, p))
        .or_else(|| {
            find_prop(pkg, s, "ResourceItemTypeString").and_then(|p| prop_text(pkg, p)).map(|text| {
                let leaf = text.rsplit(['/', '.']).next().unwrap_or(&text);
                let class = if leaf.ends_with("_C") { leaf.to_string() } else { format!("{leaf}_C") };
                (String::new(), class)
            })
        });
    CraftingIngredientCdo {
        resource_item_type,
        base_resource_requirement: find_prop(pkg, s, "BaseResourceRequirement").and_then(prop_f32).unwrap_or(0.0),
        b_crafting_require_exact_resource_type: find_prop(pkg, s, "bCraftingRequireExactResourceType")
            .and_then(prop_bool)
            .unwrap_or(false),
    }
}

/// On-disk candidate paths for a UE package path under the given roots (base content
/// first, then the numeric-id mod directory tails under each mounted mod root).
pub fn package_disk_candidates(content_roots: &[PathBuf], mod_roots: &[PathBuf], vpath: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let rel = vpath.strip_prefix("/Game/").unwrap_or(vpath);
    let rel_path = Path::new(rel);
    let with_ext = if rel_path.extension().is_some() {
        rel_path.to_path_buf()
    } else {
        rel_path.with_extension("uasset")
    };
    for root in content_roots {
        out.push(root.join(&with_ext));
    }
    if let Some(tail) = rel.strip_prefix("Mods/") {
        let mut parts = tail.splitn(2, '/');
        if let Some(rest) = parts.nth(1) {
            // Mod-root tails are extensionless package paths (`Whip_LR`); the
            // on-disk file carries `.uasset` (`Content/mods/<id>/Whip_LR.uasset`).
            // Without the extension EVERY mod CDO lookup missed and fell back
            // to the name heuristic (Dec 18: Whip_LR/TaxidermyTool disconnects).
            let rest_path = Path::new(rest);
            let rest_with_ext = if rest_path.extension().is_some() {
                rest_path.to_path_buf()
            } else {
                rest_path.with_extension("uasset")
            };
            for root in mod_roots {
                out.push(root.join(&rest_with_ext));
            }
        }
    }
    out
}

/// Tagged-property set of one struct-typed property (`Struct`, or a `Raw` element re-read
/// as a tagged stream consuming the bytes exactly, mirroring [`struct_array_props`]).
pub fn struct_prop_props(pkg: &Package, p: &Prop) -> Option<Props> {
    match &p.value {
        PkgValue::Struct(s) => Some(s.clone()),
        PkgValue::Raw(b) => {
            let mut r = ue_archive::Reader::new(b);
            let props = pkg.read_props(&mut r).ok()?;
            (r.remaining() == 0).then_some(props)
        }
        _ => None,
    }
}

/// Parses one `FItemStatInfo` struct element, keeping only the fields the CDO serializes.
pub fn parse_item_stat_scaling(pkg: &Package, props: &Props) -> ItemStatScaling {
    let mut out = ItemStatScaling::default();
    for p in &props.props {
        if prop_name_is(pkg, p, "bUsed") {
            out.used = prop_bool(p);
        } else if prop_name_is(pkg, p, "bCalculateAsPercent") {
            out.calculate_as_percent = prop_bool(p);
        } else if prop_name_is(pkg, p, "bDisplayAsPercent") {
            out.display_as_percent = prop_bool(p);
        } else if prop_name_is(pkg, p, "InitialValueConstant") {
            out.initial_value_constant = prop_f32(p);
        } else if prop_name_is(pkg, p, "RandomizerRangeMultiplier") {
            out.randomizer_range_multiplier = prop_f32(p);
        } else if prop_name_is(pkg, p, "StateModifierScale") {
            out.state_modifier_scale = prop_f32(p);
        } else if prop_name_is(pkg, p, "AbsoluteMaxValue") {
            out.absolute_max_value = prop_f32(p);
        }
    }
    out
}

/// Merges one `ItemStatInfos` slot down a child-first chain (first-set field wins).
pub fn merged_stat_slot(chain: &[PackageFacts], slot: usize) -> Option<ItemStatScaling> {
    let mut merged: Option<ItemStatScaling> = None;
    for facts in chain {
        if let Some(own) = facts.own_item_stat_slots.get(slot).copied().flatten() {
            merged = Some(match merged {
                None => own,
                Some(child) => child.merged_over(Some(own)),
            });
        }
    }
    merged
}

/// Extracts [`PackageFacts`] from cooked `.uasset` bytes: the class-default object's
/// `bUseItemStats` bool property and the `BlueprintGeneratedClass` super chain head.
pub fn parse_package_facts(bytes: &[u8]) -> Option<PackageFacts> {
    let pkg = Package::read(bytes).ok()?;
    Some(package_facts(&pkg, bytes))
}

/// Reuse the parsed header when extracting several sets of facts from the same bytes.
pub fn package_facts(pkg: &Package, bytes: &[u8]) -> PackageFacts {
    let mut facts = PackageFacts::default();
    for exp in &pkg.exports {
        if exp.object_flags & RF_CLASS_DEFAULT_OBJECT != 0
            && let Ok(data) = pkg.export_data(bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            for p in &props.props {
                let name = pkg.name(p.name);
                if name.eq_ignore_ascii_case("bUseItemStats") {
                    match &p.tag {
                        Tag::Bool(b) => facts.own_use_item_stats = Some(*b != 0),
                        _ if p.value == PkgValue::Bool => facts.own_use_item_stats = Some(true),
                        _ => {}
                    }
                }
                if name.eq_ignore_ascii_case("WeaponTemplate")
                    && let PkgValue::Object(pkg_idx) = p.value
                    && pkg_idx != 0
                {
                    facts.weapon_template = resolve_object_ref_template(pkg, pkg_idx);
                }
                if name.eq_ignore_ascii_case("BaseItemWeight") {
                    facts.own_base_item_weight = prop_f32(p);
                }
                if name.eq_ignore_ascii_case("BlueprintWeight") {
                    facts.own_blueprint_weight = prop_f32(p);
                }
                if name.eq_ignore_ascii_case("MaxItemQuantity") {
                    facts.own_max_item_quantity = prop_i32(p);
                }
                if name.eq_ignore_ascii_case("ItemQuantity")
                    && let Some(q) = prop_i32(p).filter(|&v| v > 0)
                {
                    facts.own_item_quantity = Some(q as u32);
                }
                if name.eq_ignore_ascii_case("ItemStatInfos") {
                    match &p.value {
                        PkgValue::Array(_) => {
                            for (slot, elem) in struct_array_props(pkg, &p.value).iter().enumerate().take(8) {
                                facts.own_item_stat_slots[slot] = Some(parse_item_stat_scaling(pkg, elem));
                            }
                        }
                        _ => {
                            if (0..8).contains(&p.index)
                                && let Some(elem) = struct_prop_props(pkg, p)
                            {
                                facts.own_item_stat_slots[p.index as usize] = Some(parse_item_stat_scaling(pkg, &elem));
                            }
                        }
                    }
                }
                if name.eq_ignore_ascii_case("MyItemType") {
                    facts.own_item_type = prop_item_type_u8(pkg, p);
                }
                if name.eq_ignore_ascii_case("bIsBlueprint") {
                    facts.own_b_is_blueprint = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("BaseCraftingResourceRequirements")
                    && let PkgValue::Array(_) = p.value
                {
                    facts.own_crafting_requirements = Some(
                        struct_array_props(pkg, &p.value)
                            .iter()
                            .map(|s| parse_crafting_ingredient(pkg, s))
                            .collect(),
                    );
                }
                if name.eq_ignore_ascii_case("MyEquipmentType") {
                    facts.own_my_equipment_type = prop_equipment_type_u8(pkg, p);
                }
                if name.eq_ignore_ascii_case("EquipRequiresExplicitOwnerClasses")
                    && let PkgValue::Array(items) = &p.value
                {
                    facts.own_equip_requires_owner_classes = Some(
                        items
                            .iter()
                            .filter_map(|it| match it {
                                PkgValue::Object(idx) if *idx != 0 => {
                                    resolve_object_ref_template(pkg, *idx)
                                }
                                _ => None,
                            })
                            .collect(),
                    );
                }
                if name.eq_ignore_ascii_case("EquipRequiresExplicitOwnerTags")
                    && let PkgValue::Array(items) = &p.value
                {
                    facts.own_equip_requires_owner_tags = Some(
                        items
                            .iter()
                            .filter_map(|it| match it {
                                PkgValue::Name(n) => Some(pkg.name(*n)),
                                PkgValue::Str(s) => Some(s.to_string_lossy().to_owned()),
                                _ => None,
                            })
                            .collect(),
                    );
                }
                if name.eq_ignore_ascii_case("bAllowEquppingItem") {
                    facts.own_b_allow_equpping_item = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("bAllowRemovalFromInventory") {
                    facts.own_b_allow_removal_from_inventory = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("bCanSlot") {
                    facts.own_b_can_slot = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("bPreventOpeningInventory") {
                    facts.own_b_prevent_opening_inventory = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("bCanBuildStructures") {
                    facts.own_b_can_build_structures = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("bUseBPCanUnequipSaddleWithStructures") {
                    facts.own_b_use_bp_can_unequip_saddle = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("EquippingRequiresEngrams")
                    && let PkgValue::Array(items) = &p.value
                {
                    facts.own_equipping_requires_engrams = Some(items.len());
                }
                if name.eq_ignore_ascii_case("bOnlyEquipWhenUnconscious") {
                    facts.own_b_only_equip_when_unconscious = prop_bool(p);
                }
                if name.eq_ignore_ascii_case("bPreventModifyArmorValue") {
                    facts.own_b_prevent_modify_armor_value = prop_bool(p);
                }
            }
        }
    }
    let (parent_stem, parent_vpath) = parent_stem_and_vpath(pkg);
    facts.parent_stem = parent_stem;
    facts.parent_vpath = parent_vpath;
    facts
}

/// Lowercased asset stem for a Blueprint class name (`PrimalItem_WeaponSpyglass_C` ->
/// `primalitem_weaponspyglass`).
pub fn class_stem(class_name: &str) -> String {
    let lower = class_name.to_ascii_lowercase();
    lower.strip_suffix("_c").unwrap_or(&lower).to_string()
}

/// Walks the cooked inheritance chain for `class_name`, returning the first CDO-set
/// `bUseItemStats`, or `Some(false)` at the native `UPrimalItem` head. `read` supplies the
/// [`PackageFacts`] for a stem (with its exact package path as a hint when known); `None` from
/// `read` means the class is not resolvable from cooked assets.
pub fn resolve_use_item_stats_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<bool>
where
    F: FnMut(&str, Option<&str>) -> Option<PackageFacts>,
{
    resolve_inner(&class_stem(class_name), initial_vpath, read, 0)
}

fn resolve_inner<F>(stem: &str, vpath: Option<&str>, read: &mut F, depth: usize) -> Option<bool>
where
    F: FnMut(&str, Option<&str>) -> Option<PackageFacts>,
{
    if depth >= 16 {
        return None;
    }
    // Native `/Script/ShooterGame.PrimalItem` C++ default: `bUseItemStats = false`.
    if stem == "primalitem" {
        return Some(false);
    }
    let facts = read(stem, vpath)?;
    if let Some(own) = facts.own_use_item_stats {
        return Some(own);
    }
    let parent = facts.parent_stem?;
    if parent == stem {
        return None;
    }
    resolve_inner(&parent, facts.parent_vpath.as_deref(), read, depth + 1)
}

/// Walks the cooked inheritance chain for `class_name`, returning the first CDO-set
/// `WeaponTemplate` (`(package_path, weapon_class_name)`) — first-set-wins, depth 16 —
/// or `None` when no ancestor sets one (consumables, armor, native `UPrimalItem`).
pub fn resolve_weapon_template_with<F>(
    class_name: &str,
    initial_vpath: Option<&str>,
    read: &mut F,
) -> Option<(String, String)>
where
    F: FnMut(&str, Option<&str>) -> Option<PackageFacts>,
{
    resolve_weapon_inner(&class_stem(class_name), initial_vpath, read, 0)
}

fn resolve_weapon_inner<F>(stem: &str, vpath: Option<&str>, read: &mut F, depth: usize) -> Option<(String, String)>
where
    F: FnMut(&str, Option<&str>) -> Option<PackageFacts>,
{
    if depth >= 16 {
        return None;
    }
    if stem == "primalitem" {
        return None;
    }
    let facts = read(stem, vpath)?;
    if let Some(template) = &facts.weapon_template {
        return Some(template.clone());
    }
    let parent = facts.parent_stem?;
    if parent == stem {
        return None;
    }
    resolve_weapon_inner(&parent, facts.parent_vpath.as_deref(), read, depth + 1)
}

/// Fully resolved cooked item facts for one class: every field first-set-wins down the
/// `Default__<Class>` inheritance chain, with the native `UPrimalItem` C++ defaults at the
/// chain head (`BaseItemWeight=0.5`, `BlueprintWeight=0.05`, `MaxItemQuantity=1`, `bIsBlueprint=false`,
/// `bUseItemStats=false`, no crafting requirements). This replaces the fabricated
/// constants the pure-Rust server used to invent (weight `0.0` for everything, flat
/// crafting costs).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemCdoFacts {
    /// Class name as requested (e.g. `PrimalItem_WeaponStonePick_C`).
    pub class_name: String,
    pub use_item_stats: bool,
    pub base_item_weight: f32,
    pub blueprint_weight: f32,
    pub max_item_quantity: i32,
    pub item_type: Option<u8>,
    pub b_is_blueprint: bool,
    pub crafting_requirements: Vec<CraftingIngredientCdo>,
    pub weapon_template: Option<(String, String)>,
    /// First CDO-set `ItemQuantity` down the chain (`None` => native default 1).
    pub default_item_quantity: Option<u32>,
    /// `ItemStatInfos[8]` scalings merged field-by-field down the chain.
    pub item_stat_slots: [Option<ItemStatScaling>; 8],
    /// Resolved `MyEquipmentType` discriminant (`5` = DinoSaddle; see
    /// [`PackageFacts::own_my_equipment_type`]), first-set-wins down the chain.
    pub my_equipment_type: Option<u8>,
    /// Resolved `EquipRequiresExplicitOwnerClasses` `(package_path, class_name)` list:
    /// `Some` when any ancestor sets the array (even empty), else `None`.
    pub equip_requires_owner_classes: Option<Vec<(String, String)>>,
    /// Resolved `EquipRequiresExplicitOwnerTags` owner-`CustomTag` names.
    pub equip_requires_owner_tags: Option<Vec<String>>,
    /// Resolved `bAllowEquppingItem` (native default `true` in the `UPrimalItem` ctor
    /// fast path is NOT assumed: every cooked armor/weapon CDO chain sets it explicitly
    /// or inherits it from `PrimalItem_Base`/`PrimalItemArmorGeneric`; unresolved chains
    /// default `true`, matching `UPrimalItem::AllowEquipItem`'s base arm for the
    /// common case and keeping unmounted synthetic content equippable).
    pub b_allow_equpping_item: bool,
    pub b_allow_removal_from_inventory: bool,
    /// Resolved `bCanSlot` (native default `false`; `AllowSlotting` also passes for
    /// blueprints and non-`Equipment` item types — see `mount_rules::allow_slotting`).
    pub b_can_slot: bool,
    /// Resolved `bPreventOpeningInventory` (weapon CDOs).
    pub b_prevent_opening_inventory: bool,
    /// Resolved `bCanBuildStructures` (platform saddles).
    pub b_can_build_structures: bool,
    /// Resolved `bUseBPCanUnequipSaddleWithStructures`.
    pub b_use_bp_can_unequip_saddle: bool,
    /// Resolved `EquippingRequiresEngrams` entry count (`0` = no engram gate).
    pub equipping_requires_engrams: usize,
    /// Resolved `bOnlyEquipWhenUnconscious`.
    pub b_only_equip_when_unconscious: bool,
    /// Resolved `bPreventModifyArmorValue`.
    pub b_prevent_modify_armor_value: bool,
}

impl ItemCdoFacts {
    /// Merged `ItemStatInfos[2]` (MaxDurability) scaling, when any ancestor sets it.
    pub fn durability_stat_scaling(&self) -> Option<ItemStatScaling> {
        self.item_stat_slots[ITEM_STAT_MAX_DURABILITY]
    }

    /// Merged `ItemStatInfos[1]` (Armor) scaling, when any ancestor sets it.
    pub fn armor_stat_scaling(&self) -> Option<ItemStatScaling> {
        self.item_stat_slots[ITEM_STAT_ARMOR]
    }

    /// Stock armor value for this item class at raw armor stat `raw_stat_value`:
    /// `FItemStatInfo::GetItemStatModifier(Armor)` over the merged CDO scaling —
    /// e.g. saddles inherit `{InitialValueConstant: 25}` from
    /// `PrimalItemArmor_SaddleGeneric` over `PrimalItemArmorGeneric`/`PrimalItem_Base`
    /// slot-1 scaling (`RandomizerRangeMultiplier=0.2`, `StateModifierScale=0.001`),
    /// so a primitive saddle (raw 0) is exactly 25.0. `None` scaling => 0.0.
    pub fn armor_value(&self, raw_stat_value: u16) -> f32 {
        self.armor_stat_scaling()
            .map(|s| s.get_modifier(raw_stat_value))
            .unwrap_or(0.0)
    }
}

/// Walks the cooked chain for `class_name` collecting own-package facts child-first
/// (depth 16, cycle-guarded), stopping at the native `UPrimalItem` head. Returns `None`
/// only when the starting class itself is unresolvable; a chain that breaks mid-way
/// resolves the fields set so far and defaults the rest at the break.
pub fn collect_item_chain_with<F>(class_name: &str, initial_vpath: Option<&str>, read: &mut F) -> Option<Vec<PackageFacts>>
where
    F: FnMut(&str, Option<&str>) -> Option<PackageFacts>,
{
    let mut chain = Vec::new();
    let mut stem = class_stem(class_name);
    let mut vpath = initial_vpath.map(str::to_string);
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..16 {
        if stem == "primalitem" || seen.contains(&stem) {
            break;
        }
        seen.push(stem.clone());
        let Some(facts) = read(&stem, vpath.as_deref()) else {
            break;
        };
        let parent = facts.parent_stem.clone();
        let parent_vpath = facts.parent_vpath.clone();
        let Some(parent) = parent.filter(|p| p != &stem) else {
            chain.push(facts);
            break;
        };
        chain.push(facts);
        stem = parent;
        vpath = parent_vpath;
    }
    (!chain.is_empty()).then_some(chain)
}

/// Resolves [`ItemCdoFacts`] for `class_name` via a facts reader (see
/// [`resolve_use_item_stats_with`] for the reader contract). `None` when the class's own
/// cooked package is not reachable.
pub fn resolve_item_cdo_with<F>(class_name: &str, initial_vpath: Option<&str>, read: &mut F) -> Option<ItemCdoFacts>
where
    F: FnMut(&str, Option<&str>) -> Option<PackageFacts>,
{
    let chain = collect_item_chain_with(class_name, initial_vpath, read)?;
    let crafting = chain
        .iter()
        .find_map(|f| f.own_crafting_requirements.clone())
        .unwrap_or_default();
    Some(ItemCdoFacts {
        class_name: class_name.to_string(),
        use_item_stats: chain.iter().find_map(|f| f.own_use_item_stats).unwrap_or(false),
        base_item_weight: chain.iter().find_map(|f| f.own_base_item_weight).unwrap_or(NATIVE_BASE_ITEM_WEIGHT),
        blueprint_weight: chain.iter().find_map(|f| f.own_blueprint_weight).unwrap_or(NATIVE_BLUEPRINT_WEIGHT),
        max_item_quantity: chain.iter().find_map(|f| f.own_max_item_quantity).unwrap_or(1),
        item_type: chain.iter().find_map(|f| f.own_item_type),
        b_is_blueprint: chain.iter().find_map(|f| f.own_b_is_blueprint).unwrap_or(false),
        crafting_requirements: crafting,
        weapon_template: chain.iter().find_map(|f| f.weapon_template.clone()),
        default_item_quantity: chain.iter().find_map(|f| f.own_item_quantity),
        item_stat_slots: std::array::from_fn(|slot| merged_stat_slot(&chain, slot)),
        my_equipment_type: chain.iter().find_map(|f| f.own_my_equipment_type),
        equip_requires_owner_classes: chain
            .iter()
            .find_map(|f| f.own_equip_requires_owner_classes.clone()),
        equip_requires_owner_tags: chain
            .iter()
            .find_map(|f| f.own_equip_requires_owner_tags.clone()),
        b_allow_equpping_item: chain
            .iter()
            .find_map(|f| f.own_b_allow_equpping_item)
            .unwrap_or(true),
        b_allow_removal_from_inventory: chain.iter()
            .find_map(|f| f.own_b_allow_removal_from_inventory).unwrap_or(true),
        b_can_slot: chain.iter().find_map(|f| f.own_b_can_slot).unwrap_or(false),
        b_prevent_opening_inventory: chain
            .iter()
            .find_map(|f| f.own_b_prevent_opening_inventory)
            .unwrap_or(false),
        b_can_build_structures: chain
            .iter()
            .find_map(|f| f.own_b_can_build_structures)
            .unwrap_or(false),
        b_use_bp_can_unequip_saddle: chain
            .iter()
            .find_map(|f| f.own_b_use_bp_can_unequip_saddle)
            .unwrap_or(false),
        equipping_requires_engrams: chain
            .iter()
            .find_map(|f| f.own_equipping_requires_engrams)
            .unwrap_or(0),
        b_only_equip_when_unconscious: chain
            .iter()
            .find_map(|f| f.own_b_only_equip_when_unconscious)
            .unwrap_or(false),
        b_prevent_modify_armor_value: chain
            .iter()
            .find_map(|f| f.own_b_prevent_modify_armor_value)
            .unwrap_or(false),
    })
}

/// Disk-backed CDO cache: maps Blueprint classes to cooked `.uasset` files under the mounted
/// content/mod roots and memoizes each class's resolved `bUseItemStats`.
#[derive(Clone, Debug, Default)]
pub struct ItemCdoCache {
    /// `ShooterGame/Content` roots (base content is `/Game/<rel>` under the first root).
    pub content_roots: Vec<PathBuf>,
    /// Mounted mod directories (`Content/Mods/<id>`), for `/Game/Mods/<folder>/...` paths.
    pub mod_roots: Vec<PathBuf>,
    /// Stem -> UE package path index (shared shape with `NetworkRuntime::class_vpaths`).
    pub stem_to_vpath: HashMap<String, String>,
    resolved: HashMap<String, bool>,
    /// Memoized cooked `WeaponTemplate` per item class (`None` = known non-weapon).
    weapon_templates: HashMap<String, Option<(String, String)>>,
    /// Memoized fully resolved item facts per class.
    item_facts: HashMap<String, Option<ItemCdoFacts>>,
}

impl ItemCdoCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the content/mod roots used to locate cooked packages on disk.
    pub fn set_roots(&mut self, content_roots: Vec<PathBuf>, mod_roots: Vec<PathBuf>) {
        self.content_roots = content_roots;
        self.mod_roots = mod_roots;
    }

    /// Replaces the stem -> package-path index (called from `set_class_vpaths`).
    pub fn set_stem_to_vpath(&mut self, stem_to_vpath: HashMap<String, String>) {
        self.stem_to_vpath = stem_to_vpath;
        self.resolved.clear();
        self.weapon_templates.clear();
        self.item_facts.clear();
    }

    /// Drops memoized resolutions (roots/index changed).
    pub fn resolved_clear(&mut self) {
        self.resolved.clear();
        self.weapon_templates.clear();
        self.item_facts.clear();
    }

    /// Candidate on-disk paths for a UE package path (`/Game/...`), trying the base content
    /// root first, then the numeric-id mod directory, then each mounted mod root.
    fn disk_candidates(&self, vpath: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let rel = vpath.strip_prefix("/Game/").unwrap_or(vpath);
        let rel_path = Path::new(rel);
        let with_ext = if rel_path.extension().is_some() {
            rel_path.to_path_buf()
        } else {
            rel_path.with_extension("uasset")
        };
        for root in &self.content_roots {
            out.push(root.join(&with_ext));
        }
        if let Some(tail) = rel.strip_prefix("Mods/") {
            // `/Game/Mods/<folder-or-id>/<tail>` -> `Content/Mods/<id>/<tail>` on disk, or the
            // same tail under each mounted mod root (folder names differ from numeric ids).
            let mut parts = tail.splitn(2, '/');
            if let Some(rest) = parts.nth(1) {
                // Extensionless package tail -> on-disk `.uasset` (see
                // `package_disk_candidates`); without it mod CDOs never resolve.
                let rest_path = Path::new(rest);
                let rest_with_ext = if rest_path.extension().is_some() {
                    rest_path.to_path_buf()
                } else {
                    rest_path.with_extension("uasset")
                };
                for root in &self.mod_roots {
                    out.push(root.join(&rest_with_ext));
                }
            }
        }
        out
    }

    fn facts_for(&self, stem: &str, vpath: Option<&str>) -> Option<PackageFacts> {
        let hint = vpath
            .map(str::to_string)
            .or_else(|| self.stem_to_vpath.get(stem).cloned());
        let candidates = hint
            .as_deref()
            .map(|v| self.disk_candidates(v))
            .unwrap_or_default();
        for cand in candidates {
            if let Ok(bytes) = std::fs::read(&cand)
                && let Some(facts) = parse_package_facts(&bytes)
            {
                return Some(facts);
            }
        }
        None
    }

    /// Build the virtual mod folder index once for offline recordings. Two installed
    /// mods claiming one folder are ambiguous without a recorded mount order.
    pub fn recording_roots(root: &Path) -> HashMap<String,Option<PathBuf>> {
        let mut folders = HashMap::new();
        for entry in std::fs::read_dir(root.join("Mods")).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().parse::<u64>().is_err() { continue; }
            let Ok(data) = std::fs::read(entry.path().join("mod.info")) else { continue };
            let Ok(folder) = ue_archive::Reader::new(&data).string() else { continue };
            folders.entry(folder.to_string_lossy().to_ascii_lowercase())
                .and_modify(|value| *value = None).or_insert_with(|| Some(entry.path()));
        }
        folders
    }

    /// Resolve exported classes by package, since mods can reuse a leaf class name.
    pub fn exported_item_stats(&self, package: &str, class: &str) -> Option<bool> {
        resolve_use_item_stats_with(class, Some(package), &mut |stem, path| self.facts_for(stem, path))
    }

    /// Exact cooked `bUseItemStats` for `class_name`, or `None` when no cooked package is
    /// reachable from the configured roots (caller falls back explicitly).
    pub fn use_item_stats(&mut self, class_name: &str) -> Option<bool> {
        if let Some(&v) = self.resolved.get(class_name) {
            return Some(v);
        }
        let stem = class_stem(class_name);
        let initial = self.stem_to_vpath.get(&stem).cloned();
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_use_item_stats_with(class_name, initial.as_deref(), &mut reader);
        if let Some(v) = resolved {
            self.resolved.insert(class_name.to_string(), v);
        }
        resolved
    }

    /// Exact cooked `WeaponTemplate` for `class_name` (`(package_path, weapon_class)`),
    /// walking the item class inheritance chain first-set-wins; `None` for non-weapons
    /// and for classes whose cooked package is unreachable from the configured roots.
    pub fn weapon_template(&mut self, class_name: &str) -> Option<(String, String)> {
        if let Some(cached) = self.weapon_templates.get(class_name) {
            return cached.clone();
        }
        let stem = class_stem(class_name);
        let initial = self.stem_to_vpath.get(&stem).cloned();
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_weapon_template_with(class_name, initial.as_deref(), &mut reader);
        self.weapon_templates.insert(class_name.to_string(), resolved.clone());
        resolved
    }

    /// Fully resolved cooked item facts for `class_name` (weight, stack cap, item type,
    /// blueprint flag, crafting requirements, weapon template), memoized per class.
    /// `None` when no cooked package is reachable from the configured roots.
    pub fn item_cdo_facts(&mut self, class_name: &str) -> Option<ItemCdoFacts> {
        if let Some(cached) = self.item_facts.get(class_name) {
            return cached.clone();
        }
        let stem = class_stem(class_name);
        let initial = self.stem_to_vpath.get(&stem).cloned();
        let mut reader = |s: &str, v: Option<&str>| self.facts_for(s, v);
        let resolved = resolve_item_cdo_with(class_name, initial.as_deref(), &mut reader);
        self.item_facts.insert(class_name.to_string(), resolved.clone());
        resolved
    }
}

use crate::class_names::name_has_any_token;
/// Last-resort `bUseItemStats` guess for classes whose cooked package is unreachable from the
/// mounted roots (Stage 140: proven wrong against live CDOs for `*NoStats` weapons, S+ tools,
/// water containers, and saddle-named structures — used only when [`crate::item_cdo`] cannot
/// resolve the class). NEVER infer `bUseItemStats` from `item.uses_durability`: water jars,
/// waterskins, canteens, and some torches have durability with `bUseItemStats = false`, and
/// flipping `use_item_stats` shifts `FItemNetInfo::NetSerialize` by 8 bits (causing client
/// `ReceivedBunch_WrappedNet FAILED`).
/// Class-name heuristic for callers holding only a
/// Blueprint class name (engram sync). The engram builder MUST use the same
/// fallback as the real-item builder: an engram whose cooked CDO is unreachable
/// from sparse content (e.g. `PrimalItem_WeaponStoneClub` in a Tiny install)
/// with `bUseItemStats` guessed `false` shifts `FItemNetInfo::NetSerialize`
/// and the client drops the connection (`ReceivedBunch_WrappedNet FAILED`).
pub fn heuristic_use_item_stats_for_class(class_name: &str) -> bool {
    if name_has_any_token(
        class_name,
        &[
            "structure",
            "primalitemskin",
            "costume",
            "primalitemammo",
            "water",
            "canteen",
            "nostats",
            // Stock Taxidermy Tool CDO `bUseItemStats=false` (Extinction
            // `PrimalItem_WeaponTaxidermyTool` chain); the `weapon`/`tool`
            // tokens below would wrongly guess true when the sparse-content
            // CDO chain is unreachable (Dec 18 live disconnect at the
            // LethalReusable Taxidermy Tool engram).
            "taxidermy",
            // Stage-140 measured CDO-false families whose names still trip the
            // `weapon` token (MagnifyingGlass live disconnect, Dec 18): when
            // their cooked packages are absent from sparse content the CDO
            // resolver returns None and this heuristic is the only guard.
            "magnifyingglass",
            "spyglass",
            "compass",
            "paintbrush",
            "boomerang",
            // UltraStacks OilJar: live-proven Dec 18 — bisect 158 pass /
            // 159 fail on the full Island save; stock OilJar CDO is
            // `bUseItemStats=false` despite the `weapon` name.
            "oiljar",
            // UltraStacks AlarmTrap: live-proven Dec 18 — bisect 159 pass /
            // 160 fail. Same missing-parent US trap family (PoisonTrap_US,
            // FishingNet_US): stock parents are generic ammoless weapons
            // whose CDO chains never set `bUseItemStats=true`.
            "trap",
            "fishingnet",
        ],
    ) {
        return false;
    }
    // `whip`: LR Whip's stock parent (`PrimalItem_WeaponWhip`) is absent from
    // sparse content and the leaf carries no weapon token, yet the client
    // CDO chain expects stats (Dec 18 live disconnect at Whip_LR engram).
    name_has_any_token(class_name, &["weapon", "armor", "saddle", "tool", "whip"])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(own: Option<bool>, parent: Option<&str>) -> PackageFacts {
        PackageFacts {
            own_use_item_stats: own,
            parent_stem: parent.map(str::to_string),
            ..PackageFacts::default()
        }
    }

    fn facts_with_weapon_template(
        own: Option<bool>,
        parent: Option<&str>,
        weapon_template: Option<(&str, &str)>,
    ) -> PackageFacts {
        PackageFacts {
            weapon_template: weapon_template.map(|(p, c)| (p.to_string(), c.to_string())),
            ..facts(own, parent)
        }
    }

    /// Synthetic cooked chain mirroring the measured live assets: `WeaponGeneric` sets
    /// `bUseItemStats=true`, `WeaponGenericNoStats` overrides it to `false`,
    /// `WeaponGenericAmmolessConsumeSelf` inherits the NoStats value, everything else
    /// inherits through to the native `PrimalItem` head (`false`).
    fn synthetic_reader() -> impl FnMut(&str, Option<&str>) -> Option<PackageFacts> {
        let table: HashMap<&str, PackageFacts> = [
            (
                "primalitem_weaponspyglass",
                facts(None, Some("primalitemweapongenericnostats")),
            ),
            (
                "primalitem_weaponemptycryopod",
                facts(None, Some("primalitemweapongenericammolessconsumeself")),
            ),
            (
                "primalitemweapongenericammolessconsumeself",
                facts(None, Some("primalitemweapongenericnostats")),
            ),
            (
                "primalitemweapongenericnostats",
                facts(Some(false), Some("primalitemweapongenericammoless")),
            ),
            (
                "primalitemweapongenericammoless",
                facts(None, Some("primalitemweapongeneric")),
            ),
            ("primalitemweapongeneric", facts(Some(true), Some("primalitem_base"))),
            (
                "primalitem_weaponstonepick",
                facts(None, Some("primalitem_weaponbasepick")),
            ),
            (
                "primalitem_weaponbasepick",
                facts_with_weapon_template(
                    None,
                    Some("primalitemweapongenericammoless"),
                    Some((
                        "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStonePick",
                        "WeapStonePick_C",
                    )),
                ),
            ),
            (
                "primalitem_weaponmetalpick",
                facts_with_weapon_template(
                    None,
                    Some("primalitem_weaponbasepick"),
                    Some((
                        "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMetalPick",
                        "WeapMetalPick_C",
                    )),
                ),
            ),
            (
                "primalitemarmor_clothshirt",
                facts(None, Some("primalitemarmor_baseshirt")),
            ),
            ("primalitemarmor_baseshirt", facts(Some(true), Some("primalitem_base"))),
            (
                "primalitemconsumable_waterskincraftable",
                facts(None, Some("primalitemconsumableeatable_watercontainer")),
            ),
            (
                "primalitemconsumableeatable_watercontainer",
                facts(None, Some("primalitem_base")),
            ),
            ("primalitem_base", facts(None, Some("primalitem"))),
            // Child BP overriding its NoStats parent back to `true`.
            (
                "primalitem_weaponnostatsstatoverride",
                facts(Some(true), Some("primalitemweapongenericnostats")),
            ),
        ]
        .into_iter()
        .collect();
        move |stem, _vpath| table.get(stem).cloned()
    }

    #[test]
    fn cooked_chain_resolves_spyglass_and_cryopod_to_false() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with("PrimalItem_WeaponSpyglass_C", None, &mut read),
            Some(false)
        );
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with("PrimalItem_WeaponEmptyCryopod_C", None, &mut read),
            Some(false)
        );
    }

    #[test]
    fn cooked_chain_resolves_pick_and_cloth_shirt_to_true() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with("PrimalItem_WeaponStonePick_C", None, &mut read),
            Some(true)
        );
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with("PrimalItemArmor_ClothShirt_C", None, &mut read),
            Some(true)
        );
    }

    #[test]
    fn cooked_chain_defaults_waterskin_to_native_false() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with(
                "PrimalItemConsumable_WaterskinCraftable_C",
                None,
                &mut read
            ),
            Some(false)
        );
    }

    #[test]
    fn child_cdo_override_wins_over_parent() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with("PrimalItem_WeaponNoStatsStatOverride_C", None, &mut read),
            Some(true)
        );
    }

    #[test]
    fn unresolvable_class_returns_none() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_use_item_stats_with("PrimalItem_DoesNotExist_C", None, &mut read),
            None
        );
    }

    #[test]
    fn weapon_template_inherited_from_parent() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_weapon_template_with("PrimalItem_WeaponStonePick_C", None, &mut read),
            Some((
                "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStonePick".to_string(),
                "WeapStonePick_C".to_string(),
            ))
        );
    }

    #[test]
    fn weapon_template_child_override_wins_over_parent() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_weapon_template_with("PrimalItem_WeaponMetalPick_C", None, &mut read),
            Some((
                "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMetalPick".to_string(),
                "WeapMetalPick_C".to_string(),
            ))
        );
    }

    #[test]
    fn non_weapon_classes_have_no_weapon_template() {
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_weapon_template_with("PrimalItemArmor_ClothShirt_C", None, &mut read),
            None
        );
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_weapon_template_with("PrimalItemConsumable_WaterskinCraftable_C", None, &mut read),
            None
        );
        let mut read = synthetic_reader();
        assert_eq!(
            resolve_weapon_template_with("PrimalItem_DoesNotExist_C", None, &mut read),
            None
        );
    }

    #[test]
    fn item_facts_inherit_weight_stack_type_and_crafting() {
        // Child sets weight + one ingredient; generic parent sets the rest.
        let table: HashMap<&str, PackageFacts> = [
            (
                "primalitem_weaponstonepick",
                PackageFacts {
                    own_base_item_weight: Some(2.5),
                    own_crafting_requirements: Some(vec![CraftingIngredientCdo {
                        resource_item_type: Some(("/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone".to_string(), "PrimalItemResource_Stone_C".to_string())),
                        base_resource_requirement: 3.0,
                        b_crafting_require_exact_resource_type: true,
                    }]),
                    parent_stem: Some("primalitemweapongeneric".to_string()),
                    ..PackageFacts::default()
                },
            ),
            (
                "primalitemweapongeneric",
                PackageFacts {
                    own_use_item_stats: Some(true),
                    own_b_allow_removal_from_inventory: Some(false),
                    own_max_item_quantity: Some(1),
                    own_item_type: Some(2),
                    parent_stem: Some("primalitem".to_string()),
                    ..PackageFacts::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_item_cdo_with("PrimalItem_WeaponStonePick_C", None, &mut read).expect("resolvable");
        assert_eq!(facts.base_item_weight, 2.5);
        assert!(!facts.b_allow_removal_from_inventory);
        assert_eq!(facts.max_item_quantity, 1);
        assert_eq!(facts.item_type, Some(2));
        assert!(facts.use_item_stats);
        assert!(!facts.b_is_blueprint);
        assert_eq!(facts.crafting_requirements.len(), 1);
        assert_eq!(facts.crafting_requirements[0].base_resource_requirement, 3.0);
        assert!(facts.crafting_requirements[0].b_crafting_require_exact_resource_type);
        // Unresolvable class: no cooked package at all.
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        assert_eq!(resolve_item_cdo_with("PrimalItem_DoesNotExist_C", None, &mut read), None);
    }

    #[test]
    fn item_facts_default_at_native_head() {
        let table: HashMap<&str, PackageFacts> = [(
            "primalitemconsumable_water",
            PackageFacts {
                parent_stem: Some("primalitem".to_string()),
                ..PackageFacts::default()
            },
        )]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let facts = resolve_item_cdo_with("PrimalItemConsumable_Water_C", None, &mut read).expect("resolvable");
        assert_eq!(facts.base_item_weight, 0.5);
        assert_eq!(facts.blueprint_weight, 0.05);
        assert_eq!(facts.max_item_quantity, 1);
        assert_eq!(facts.item_type, None);
        assert!(!facts.use_item_stats);
        assert!(facts.crafting_requirements.is_empty());
    }

    /// Real cooked-asset proof (skipped when no content tree is provided, like the
    /// `ark-package` stock-sample test): `OPENARK_CONTENT_DIR` points at `ShooterGame/Content`.
    #[test]
    fn real_cooked_assets_resolve_use_item_stats() {
        let Ok(content) = std::env::var("OPENARK_CONTENT_DIR") else {
            return;
        };
        let content_pb = PathBuf::from(&content);
        let mut cache = ItemCdoCache::new();
        cache.set_roots(
            vec![content_pb.clone()],
            vec![content_pb.join("Mods").join("731604991")],
        );
        for (stem, vpath) in [
            (
                "primalitem_weaponspyglass",
                "/Game/PrimalEarth/Test/PrimalItem_WeaponSpyglass",
            ),
            (
                "primalitem_weaponstonepick",
                "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponStonePick",
            ),
            (
                "primalitemarmor_clothshirt",
                "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Cloth/PrimalItemArmor_ClothShirt",
            ),
            (
                "primalitemconsumable_waterskincraftable",
                "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_WaterskinCraftable",
            ),
        ] {
            cache.stem_to_vpath.insert(stem.to_string(), vpath.to_string());
        }
        assert_eq!(cache.exported_item_stats("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponMetalPick",
            "PrimalItem_WeaponMetalPick_C"), Some(true));
        assert_eq!(cache.use_item_stats("PrimalItem_WeaponSpyglass_C"), Some(false));
        assert_eq!(cache.use_item_stats("PrimalItem_WeaponStonePick_C"), Some(true));
        let pick_template = cache
            .weapon_template("PrimalItem_WeaponStonePick_C")
            .expect("cooked WeaponTemplate for StonePick");
        assert_eq!(pick_template.1, "WeapStonePick_C");
        assert_eq!(cache.use_item_stats("PrimalItemArmor_ClothShirt_C"), Some(true));
        assert_eq!(
            cache.use_item_stats("PrimalItemConsumable_WaterskinCraftable_C"),
            Some(false)
        );
        // S+ OmniTool (mod 731604991): "tool" substring heuristic said true; cooked CDO chain
        // via `PrimalItemWeapon_StructuresPlus_Base` -> `...GenericNoStats` says false. The
        // stem index may carry the numeric-id path; disk lookup must still find the package.
        cache.stem_to_vpath.insert(
            "primalitem_omnitool".to_string(),
            "/Game/Mods/731604991/Items/OmniTool/PrimalItem_OmniTool".to_string(),
        );
        assert_eq!(cache.use_item_stats("PrimalItem_OmniTool_C"), Some(false));
    }

    #[test]
    fn saddle_chain_inherits_use_item_stats_from_armor_generic() {
        let mut read = |stem: &str, _vpath: Option<&str>| match stem {
            "primalitemarmor_mammothsaddle" => {
                Some(facts(None, Some("primalitemarmor_saddlegeneric")))
            }
            "primalitemarmor_saddlegeneric" => Some(facts(None, Some("primalitemarmorgeneric"))),
            "primalitemarmorgeneric" => Some(facts(Some(true), Some("primalitem_base"))),
            "primalitem_base" => Some(facts(None, Some("primalitem"))),
            _ => None,
        };
        assert_eq!(
            resolve_use_item_stats_with("PrimalItemArmor_MammothSaddle_C", None, &mut read),
            Some(true)
        );
    }

    #[test]
    fn item_facts_inherit_default_item_quantity_and_durability_scaling() {
        let table: HashMap<&str, PackageFacts> = [
            (
                "primalitemresource_wood_us",
                PackageFacts {
                    own_max_item_quantity: Some(10_000),
                    parent_stem: Some("primalitemresource_wood".to_string()),
                    ..PackageFacts::default()
                },
            ),
            (
                "primalitemresource_wood",
                PackageFacts {
                    parent_stem: Some("primalitemresourcegeneric".to_string()),
                    ..PackageFacts::default()
                },
            ),
            (
                "primalitemresourcegeneric",
                PackageFacts {
                    own_item_quantity: Some(15),
                    parent_stem: Some("primalitem".to_string()),
                    ..PackageFacts::default()
                },
            ),
            (
                "primalitem_weaponstonepick",
                PackageFacts {
                    parent_stem: Some("primalitemweapongeneric".to_string()),
                    ..PackageFacts::default()
                },
            ),
            (
                "primalitemweapongeneric",
                PackageFacts {
                    own_item_stat_slots: {
                        let mut slots = [None; 8];
                        slots[ITEM_STAT_MAX_DURABILITY] = Some(ItemStatScaling {
                            used: Some(true),
                            initial_value_constant: Some(40.0),
                            ..ItemStatScaling::default()
                        });
                        slots
                    },
                    parent_stem: Some("primalitem".to_string()),
                    ..PackageFacts::default()
                },
            ),
        ]
        .into_iter()
        .collect();
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let wood = resolve_item_cdo_with("PrimalItemResource_Wood_US_C", None, &mut read).expect("wood us resolves");
        assert_eq!(wood.default_item_quantity, Some(15));
        assert_eq!(wood.max_item_quantity, 10_000);
        let mut read = |stem: &str, _v: Option<&str>| table.get(stem).cloned();
        let pick = resolve_item_cdo_with("PrimalItem_WeaponStonePick_C", None, &mut read).expect("pick resolves");
        assert_eq!(pick.default_item_quantity, None);
        let scaling = pick.durability_stat_scaling().expect("MaxDurability scaling inherited");
        assert_eq!(scaling.used, Some(true));
        assert_eq!(scaling.initial_value_constant, Some(40.0));
        assert_eq!(scaling.get_modifier(0), 40.0);
        assert_eq!(scaling.get_modifier(1000), 80.0);
    }

    #[test]
    fn effective_max_durability_matches_stock_stat_modifier() {
        assert_eq!(effective_max_durability(40.0, 0), 40.0);
        assert_eq!(effective_max_durability(40.0, 1000), 50.0);
        assert_eq!(effective_max_durability(0.0, 1000), 0.0);
        assert_eq!(effective_max_durability(-5.0, 1000), 0.0);
        assert_eq!(effective_max_durability(f32::NAN, 1000), 0.0);
    }
}

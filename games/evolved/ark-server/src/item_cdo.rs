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

use ark_package::Package;
use ark_package::props::{RF_CLASS_DEFAULT_OBJECT, Tag, Value as PkgValue};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What one cooked package says about its class: its own CDO `bUseItemStats` (when the CDO
/// export sets it), its own CDO `WeaponTemplate` (`TSubclassOf<AShooterWeapon>` Blueprint
/// class, resolved to `(package_path, class_name)`), and its Blueprint parent (stem + exact
/// package path when resolvable).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PackageFacts {
    pub own_use_item_stats: Option<bool>,
    pub weapon_template: Option<(String, String)>,
    pub parent_stem: Option<String>,
    pub parent_vpath: Option<String>,
}

fn pkg_obj_name(pkg: &Package, idx: i32) -> Option<String> {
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
fn resolve_object_ref_template(pkg: &Package, idx: i32) -> Option<(String, String)> {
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

/// Extracts [`PackageFacts`] from cooked `.uasset` bytes: the class-default object's
/// `bUseItemStats` bool property and the `BlueprintGeneratedClass` super chain head.
pub fn parse_package_facts(bytes: &[u8]) -> Option<PackageFacts> {
    let pkg = Package::read(bytes).ok()?;
    let mut facts = PackageFacts::default();
    for exp in &pkg.exports {
        if exp.object_flags & RF_CLASS_DEFAULT_OBJECT != 0
            && let Ok(data) = pkg.export_data(bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            for p in &props.props {
                if pkg.name(p.name).eq_ignore_ascii_case("bUseItemStats") {
                    match &p.tag {
                        Tag::Bool(b) => facts.own_use_item_stats = Some(*b != 0),
                        _ if p.value == PkgValue::Bool => facts.own_use_item_stats = Some(true),
                        _ => {}
                    }
                }
                if pkg.name(p.name).eq_ignore_ascii_case("WeaponTemplate")
                    && let PkgValue::Object(pkg_idx) = p.value
                    && pkg_idx != 0
                {
                    facts.weapon_template = resolve_object_ref_template(&pkg, pkg_idx);
                }
            }
        }
        let exp_cls = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
        if exp.super_index < 0 && facts.parent_stem.is_none() && exp_cls.eq_ignore_ascii_case("BlueprintGeneratedClass")
        {
            let imp_idx = (-exp.super_index - 1) as usize;
            if let Some(imp) = pkg.imports.get(imp_idx) {
                let raw = pkg.name(imp.object_name).to_ascii_lowercase();
                let cleaned = raw.strip_suffix("_c").unwrap_or(&raw).to_string();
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
                            facts.parent_vpath = Some(normalize_bp_vpath(&pp));
                        }
                        break;
                    }
                    cur = pimp.outer;
                }
                facts.parent_stem = Some(cleaned);
            }
        }
    }
    Some(facts)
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
    }

    /// Drops memoized resolutions (roots/index changed).
    pub fn resolved_clear(&mut self) {
        self.resolved.clear();
        self.weapon_templates.clear();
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
                for root in &self.mod_roots {
                    out.push(root.join(rest));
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(own: Option<bool>, parent: Option<&str>) -> PackageFacts {
        PackageFacts {
            own_use_item_stats: own,
            weapon_template: None,
            parent_stem: parent.map(str::to_string),
            parent_vpath: None,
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
}

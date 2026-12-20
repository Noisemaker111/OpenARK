//! Fast (<3 s) offline whole-save wire & contract auditor.
//!
//! Validates every active object in a parsed `.ark` [`World`] against the static
//! wire contracts the live server relies on, so static wire bugs surface in an
//! offline test instead of a 15-minute live client walk:
//!
//! 1. Dino species status-subobject names vs `stock_dino_status_subobject_name`
//!    (read from the save's raw name chain — `find_actor_status_subobject`
//!    substitutes the stock name, so it cannot be trusted for this comparison).
//! 2. Structure/container classification (`PrimalInventoryBP_*`, inventory and
//!    status components are never structures), native RepLayout resolution for
//!    every structure class, and `MultiUse` UseIndex uniqueness.
//! 3. Supply-crate gating: only `SupplyCrate_Level*` sky beacons may use the
//!    sky-beacon-only `LastMatineeUpdatedActorLocation` handle 79 layout;
//!    cave/deep-sea/underwater/artifact crates stay local.
//! 4. Item/engram integrity: `OwnerInventory` refs resolve, `ItemRating` /
//!    quality / `ItemStatValues` are sane, broken (0.0) durability stays 0.0,
//!    and `CdoRegistry` fallback lookups are healthy.
//! 5. PDB-generated `ark_server_net::stock_layouts` handle invariants
//!    (unique, strictly increasing, in bounds) and the channel-ordering
//!    invariant (player controller before world containers/supply crates;
//!    foliage gated on sublevel visibility).
//!
//! Performance: class-name token helpers allocate per call, so every
//! classification is computed once per distinct class ([`ClassFacts`]) and
//! reused for all objects of that class.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

use ark_server_net::stock_layouts::{ALL_CORE_STOCK_CLASSES, StockClassSpec, find_stock_class};
use ark_world::World;
use ark_world::store::{ObjectId, ObjectKind, SavedObjRef};

use crate::bp_rpc_bridge::native_multi_use_entries;
use crate::cdo_compiler::{
    CdoRegistry, is_dino_like_class_name, is_inventory_class_name, is_item_like_class_name,
    is_status_component_class_name, is_structure_class_name, name_has_any_token, name_has_token,
};
use crate::net_bridge::{find_actor_status_subobject, stock_dino_status_subobject_name};

/// Sky-beacon-only replicated property on `PrimalStructureItemContainer_SupplyCrate`.
const SKY_BEACON_HANDLE: u16 = 79;
const SKY_BEACON_PROP: &str = "LastMatineeUpdatedActorLocation";
/// Cap on retained sample strings per severity; exact totals live in the counters.
const SAMPLE_CAP: usize = 24;

/// Scorecard for one [`audit_world_wire_contracts`] run.
#[derive(Clone, Debug, Default)]
pub struct WireAuditReport {
    /// Active objects scanned.
    pub objects: usize,
    /// Unique dino species classes with a resolved status subobject.
    pub species: usize,
    /// Active objects classified as structures.
    pub structures: usize,
    /// Active inventory/container component objects.
    pub containers: usize,
    /// Active supply/artifact crate actors.
    pub supply_crates: usize,
    /// `SupplyCrate_Level*` sky beacons (handle-79 layout allowed).
    pub supply_crate_sky: usize,
    /// Cave/deep-sea/underwater/artifact crates (handle 79 forbidden).
    pub supply_crate_local: usize,
    /// Active `PrimalItem*` / `EngramEntry*` objects.
    pub items: usize,
    /// Items saved with `ItemDurability == 0.0` (broken; must stay 0.0).
    pub broken_items: usize,
    /// Items whose `OwnerInventory` ref does not resolve to an active object.
    pub orphan_items: usize,
    /// PDB-generated stock layouts validated.
    pub layouts_checked: usize,
    /// Hard contract violations (capped samples; see `hard_failure_count`).
    pub hard_failures: Vec<String>,
    /// Exact hard-failure total.
    pub hard_failure_count: usize,
    /// Non-blocking discrepancies (capped samples; see `advisory_count`).
    pub advisories: Vec<String>,
    /// Exact advisory total.
    pub advisory_count: usize,
    /// Wall time of the in-memory audit itself (excludes save loading).
    pub elapsed_ms: u64,
}

impl WireAuditReport {
    fn hard(&mut self, msg: String) {
        self.hard_failure_count += 1;
        if self.hard_failures.len() < SAMPLE_CAP {
            self.hard_failures.push(msg);
        }
    }

    fn advisory(&mut self, msg: String) {
        self.advisory_count += 1;
        if self.advisories.len() < SAMPLE_CAP {
            self.advisories.push(msg);
        }
    }

    /// Compact one-screen scorecard.
    pub fn format_summary(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "WireAuditReport objects={} species={} structures={} containers={} supply_crates={} (sky={} local={}) items={} broken_items={} orphan_items={} layouts={} hard_failures={} advisories={} elapsed_ms={}\n",
            self.objects,
            self.species,
            self.structures,
            self.containers,
            self.supply_crates,
            self.supply_crate_sky,
            self.supply_crate_local,
            self.items,
            self.broken_items,
            self.orphan_items,
            self.layouts_checked,
            self.hard_failure_count,
            self.advisory_count,
            self.elapsed_ms,
        ));
        for msg in &self.hard_failures {
            s.push_str(&format!("  HARD {msg}\n"));
        }
        if self.hard_failure_count > self.hard_failures.len() {
            s.push_str(&format!(
                "  HARD ... +{} more ({} sampled)\n",
                self.hard_failure_count - self.hard_failures.len(),
                self.hard_failures.len()
            ));
        }
        for msg in &self.advisories {
            s.push_str(&format!("  ADVISORY {msg}\n"));
        }
        if self.advisory_count > self.advisories.len() {
            s.push_str(&format!(
                "  ADVISORY ... +{} more ({} sampled)\n",
                self.advisory_count - self.advisories.len(),
                self.advisories.len()
            ));
        }
        s
    }

    /// JSON rendering of the scorecard (hand-rolled; no serde in this crate).
    pub fn to_json(&self) -> String {
        let esc = |v: &str| -> String {
            let mut out = String::with_capacity(v.len() + 2);
            for c in v.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out
        };
        let arr = |items: &[String]| -> String {
            items
                .iter()
                .map(|m| format!("\"{}\"", esc(m)))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "{{\"objects\":{},\"species\":{},\"structures\":{},\"containers\":{},\"supply_crates\":{},\"supply_crate_sky\":{},\"supply_crate_local\":{},\"items\":{},\"broken_items\":{},\"orphan_items\":{},\"layouts_checked\":{},\"hard_failures\":{},\"hard_failure_count\":{},\"advisories\":[{}],\"advisory_count\":{},\"elapsed_ms\":{}}}",
            self.objects,
            self.species,
            self.structures,
            self.containers,
            self.supply_crates,
            self.supply_crate_sky,
            self.supply_crate_local,
            self.items,
            self.broken_items,
            self.orphan_items,
            self.layouts_checked,
            arr(&self.hard_failures),
            self.hard_failure_count,
            arr(&self.advisories),
            self.advisory_count,
            self.elapsed_ms,
        )
    }
}

/// Per-distinct-class classification facts, computed once per class name.
#[derive(Clone, Copy)]
struct ClassFacts {
    dino_like: bool,
    structure: bool,
    container: bool,
    status: bool,
    item_like: bool,
    supply_crate: bool,
    sky_level: bool,
    local_crate_token: bool,
    foliage_actor: bool,
}

fn class_facts(cls: &str) -> ClassFacts {
    ClassFacts {
        dino_like: is_dino_like_class_name(cls),
        structure: is_structure_class_name(cls),
        container: is_inventory_class_name(cls) || name_has_token(cls, "primalinventorybp"),
        status: is_status_component_class_name(cls),
        item_like: is_item_like_class_name(cls),
        supply_crate: ObjectKind::is_supply_crate_class(cls),
        sky_level: cls.starts_with("SupplyCrate_Level"),
        local_crate_token: name_has_any_token(
            cls,
            &["cave", "artifactcrate", "underwater", "ocean", "deepsea", "instantaneous", "dungeon"],
        ),
        foliage_actor: name_has_token(cls, "instancedfoliageactor"),
    }
}

/// Loads a `.ark` save file and audits the resulting world. `content_dir`, when
/// provided, enables the optional cooked-content checks (species CDO resolution
/// and item CDO registry health against real `.uasset` packages on disk).
pub fn audit_save_file(save_path: &Path, content_dir: Option<&Path>) -> Result<WireAuditReport, String> {
    let (world, _stats) = World::load_save_file(save_path)?;
    Ok(audit_world_wire_contracts(&world, content_dir))
}

/// Audits every active object in `world`. Never mutates `world`.
pub fn audit_world_wire_contracts(world: &World, content_dir: Option<&Path>) -> WireAuditReport {
    let started = Instant::now();
    let mut report = WireAuditReport::default();
    let store = world.objects();
    let names = world.names();

    // One pass of (id, class, facts) triples; every check keys off this snapshot.
    let mut active: Vec<(ObjectId, String, ClassFacts)> = Vec::new();
    let mut facts_by_class: HashMap<String, ClassFacts> = HashMap::new();
    let mut by_index: HashMap<u32, ObjectId> = HashMap::new();
    let mut leaf_set: HashSet<String> = HashSet::new();
    for id in store.iter_ids() {
        if !store.is_active(id) {
            continue;
        }
        let class = store
            .class_of(id)
            .map(|r| names.resolve(r))
            .unwrap_or_default();
        let facts = *facts_by_class.entry(class.clone()).or_insert_with(|| class_facts(&class));
        by_index.insert(id.index, id);
        if let Some(leaf) = store
            .names_of(id)
            .and_then(|chain| chain.first())
            .map(|&r| names.resolve(r))
            .filter(|s| !s.is_empty())
        {
            leaf_set.insert(leaf.to_ascii_lowercase());
        }
        active.push((id, class, facts));
    }
    report.objects = active.len();

    // Cooked registry (only built when a content dir is explicitly provided).
    let cooked_registry: Option<CdoRegistry> = content_dir.map(|dir| {
        let mut reg = CdoRegistry::new();
        reg.set_roots(vec![dir.to_path_buf()], Vec::new());
        reg
    });

    check_dino_status_subobjects(world, &active, cooked_registry.as_ref(), &mut report);
    check_structures_and_containers(world, &active, &mut report);
    check_supply_crates(world, &active, &mut report);
    check_items(world, &active, &leaf_set, &by_index, cooked_registry.as_ref(), &mut report);
    check_layouts_and_channel_order(world, &active, &mut report);

    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

/// Check 1 — dino species status subobject names.
fn check_dino_status_subobjects(
    world: &World,
    active: &[(ObjectId, String, ClassFacts)],
    cooked_registry: Option<&CdoRegistry>,
    report: &mut WireAuditReport,
) {
    let names = world.names();
    let mut species: HashSet<String> = HashSet::new();
    let mut cooked_checked: HashSet<String> = HashSet::new();
    // (class, leaf NameRef index+instance) -> already verdicted; most dinos of a
    // species share one interned leaf ref, so this collapses 10k finds to ~119.
    let mut verdicted: HashSet<(String, i32, i32)> = HashSet::new();
    for &(id, ref cls, facts) in active {
        if !facts.dino_like && world.objects().kind_of(id) != Some(ObjectKind::Dino) {
            continue;
        }
        let Some((status_id, _resolved_name, _status_class)) = find_actor_status_subobject(world, id) else {
            continue;
        };
        species.insert(cls.clone());
        // Raw save leaf name: names_of chain head. `find_actor_status_subobject`
        // substitutes the stock name for hardcoded species, so comparing its
        // returned name would hide exactly the Salmon-class bug this catches.
        let leaf_ref = world.objects().names_of(status_id).and_then(|chain| chain.first()).copied();
        let (leaf_idx, leaf_inst) = leaf_ref.map_or((0, 0), |r| (r.index, r.instance));
        if !verdicted.insert((cls.clone(), leaf_idx, leaf_inst)) {
            continue;
        }
        let real_leaf = leaf_ref
            .map(|r| names.resolve(r))
            .unwrap_or_default();
        if real_leaf.is_empty() {
            report.advisory(format!(
                "dino-status: {cls} idx={} status subobject has no name chain",
                id.index
            ));
            continue;
        }
        if let Some(stock) = stock_dino_status_subobject_name(cls)
            && real_leaf != stock
        {
            report.hard(format!(
                "dino-status: {cls} idx={} stock={stock} != save={real_leaf}",
                id.index
            ));
        }
        // Optional cooked check: a real cooked species CDO must resolve, and
        // the save leaf must still read as a status component for that species.
        // Layout variation across content mounts makes this advisory-grade.
        if let Some(reg) = cooked_registry
            && cooked_checked.insert(cls.clone())
        {
            if reg.resolve_species(cls).is_none() {
                report.advisory(format!(
                    "dino-status-cooked: {cls} did not resolve against cooked content (leaf={real_leaf})"
                ));
            } else if !name_has_any_token(&real_leaf, &["characterstatus", "dinocharacterstatus"]) {
                report.advisory(format!(
                    "dino-status-cooked: {cls} cooked CDO resolved but save leaf={real_leaf} lacks status token"
                ));
            }
        }
    }
    report.species = species.len();
}

/// Native stock layout short-name for a structure Blueprint class family.
fn native_layout_name_for_class(cls: &str) -> &'static str {
    if ObjectKind::is_supply_crate_class(cls) {
        "PrimalStructureItemContainer_SupplyCrate"
    } else if name_has_any_token(cls, &["door", "gate", "hatch"]) {
        "PrimalStructureDoor"
    } else if name_has_any_token(cls, &["bed", "sleepingbag"]) {
        "PrimalStructureBed"
    } else if name_has_any_token(cls, &["waterpipe", "pipe"]) {
        "PrimalStructureWaterPipe"
    } else if name_has_any_token(cls, &["chair", "bench", "seating", "stool"]) {
        "PrimalStructureSeating"
    } else if name_has_any_token(
        cls,
        &[
            "storagebox", "vault", "container", "fridge", "refrigerator", "preservingbin", "forge",
            "campfire", "fabricator", "smithy", "trough", "mortar", "grill", "chembench",
            "workbench", "cookingpot", "generator", "turret",
        ],
    ) {
        "PrimalStructureItemContainer"
    } else {
        "PrimalStructure"
    }
}

/// Validates one built layout's handles: non-empty, non-zero, unique, strictly
/// increasing in emission order, and within a sane PDB bound.
fn layout_handles_valid(spec: &StockClassSpec) -> bool {
    let layout = spec.build_rep_layout();
    if layout.properties.is_empty() {
        return false;
    }
    let mut seen: HashSet<u16> = HashSet::with_capacity(layout.properties.len());
    let mut prev: u16 = 0;
    for prop in &layout.properties {
        if prop.handle == 0 || prop.handle == prev || prop.handle < prev || prop.handle > 4096 {
            return false;
        }
        if !seen.insert(prop.handle) {
            return false;
        }
        prev = prop.handle;
    }
    true
}

/// Check 2 — structure/container classification, layout coverage, MultiUse.
fn check_structures_and_containers(
    world: &World,
    active: &[(ObjectId, String, ClassFacts)],
    report: &mut WireAuditReport,
) {
    let store = world.objects();
    let mut structure_classes: HashSet<String> = HashSet::new();
    // Misclassification is a per-class bug shape; verdict once per class (+kind).
    let mut misclass_verdicted: HashSet<(String, bool)> = HashSet::new();
    for &(id, ref cls, facts) in active {
        let kind_structure = store.kind_of(id) == Some(ObjectKind::Structure);
        let kind_inventory = store.kind_of(id) == Some(ObjectKind::Inventory);
        let is_container = facts.container || kind_inventory;
        if is_container {
            report.containers += 1;
        }
        if (is_container || facts.status)
            && (facts.structure || kind_structure)
            && !facts.supply_crate
            && misclass_verdicted.insert((cls.clone(), kind_structure))
        {
            report.hard(format!(
                "structure-classification: {cls} idx={} classified as structure (class_structure={} kind_structure={kind_structure} container={is_container} status={})",
                id.index, facts.structure, facts.status
            ));
        }
        if facts.structure {
            report.structures += 1;
            structure_classes.insert(cls.clone());
        }
    }

    for cls in &structure_classes {
        let native_name = native_layout_name_for_class(cls);
        match find_stock_class(native_name) {
            Some(spec) if layout_handles_valid(spec) => {}
            Some(_spec) => {
                report.hard(format!(
                    "structure-layout: {cls} -> {native_name} layout handles invalid (empty/dup/non-monotonic/out-of-bounds)"
                ));
            }
            None => {
                report.advisory(format!(
                    "structure-layout: {cls} -> {native_name} has no stock layout spec"
                ));
            }
        }
        // MultiUse entries for this class family must have unique, non-negative indices.
        let entries = native_multi_use_entries(cls);
        let mut seen_idx: HashSet<i32> = HashSet::new();
        for entry in &entries {
            if entry.use_index < 0 || !seen_idx.insert(entry.use_index) {
                report.hard(format!(
                    "structure-multiuse: {cls} colliding/invalid UseIndex={} ({})",
                    entry.use_index, entry.use_string
                ));
            }
        }
    }
}

/// Check 3 — supply-crate sky-beacon vs local (cave/deep-sea/underwater) gating.
fn check_supply_crates(
    world: &World,
    active: &[(ObjectId, String, ClassFacts)],
    report: &mut WireAuditReport,
) {
    // Layout ground truth: only the SupplyCrate native layout carries handle 79.
    let sky_layout_has_79 = find_stock_class("PrimalStructureItemContainer_SupplyCrate")
        .is_some_and(|spec| {
            spec.build_rep_layout()
                .properties
                .iter()
                .any(|p| p.handle == SKY_BEACON_HANDLE && p.name == SKY_BEACON_PROP)
        });
    if !sky_layout_has_79 {
        report.hard(
            "crate-gating: PrimalStructureItemContainer_SupplyCrate layout lacks handle 79 LastMatineeUpdatedActorLocation"
                .to_string(),
        );
    }
    let local_has_79 = find_stock_class("PrimalStructureItemContainer").is_some_and(|spec| {
        spec.build_rep_layout()
            .properties
            .iter()
            .any(|p| p.handle == SKY_BEACON_HANDLE && p.name == SKY_BEACON_PROP)
    });
    if local_has_79 {
        report.hard(
            "crate-gating: PrimalStructureItemContainer (local layout) unexpectedly carries sky-beacon handle 79"
                .to_string(),
        );
    }

    let mut gating_verdicted: HashSet<String> = HashSet::new();
    for &(id, ref cls, facts) in active {
        if !facts.supply_crate {
            continue;
        }
        report.supply_crates += 1;
        if facts.sky_level {
            report.supply_crate_sky += 1;
        } else {
            report.supply_crate_local += 1;
        }
        // Hard bug shape: a local-family crate classified as a sky level would be
        // routed down the map-wide sky-beacon path and emit handle 79.
        if facts.sky_level && facts.local_crate_token && gating_verdicted.insert(cls.clone()) {
            report.hard(format!(
                "crate-gating: {cls} idx={} is cave/local-family but SupplyCrate_Level* sky prefix would emit handle 79",
                id.index
            ));
        }
        // Advisory: a local crate carrying the sky-beacon property in the save.
        if !facts.sky_level
            && world
                .objects()
                .find_property(id, world.names(), SKY_BEACON_PROP, 0)
                .is_some()
        {
            report.advisory(format!(
                "crate-gating: {cls} idx={} local crate carries {SKY_BEACON_PROP} in save",
                id.index
            ));
        }
    }
}

/// Check 4 — item & engram integrity.
fn check_items(
    world: &World,
    active: &[(ObjectId, String, ClassFacts)],
    leaf_set: &HashSet<String>,
    by_index: &HashMap<u32, ObjectId>,
    cooked_registry: Option<&CdoRegistry>,
    report: &mut WireAuditReport,
) {
    let store = world.objects();
    let names = world.names();
    let mut cdo_checked: HashSet<String> = HashSet::new();
    for &(id, ref cls, facts) in active {
        if !facts.item_like {
            continue;
        }
        report.items += 1;

        // OwnerInventory parent ref must resolve (Index and Path forms).
        if let Some(r) = store.get_obj_ref(id, names, "OwnerInventory")
            && !obj_ref_resolves(world, &r, leaf_set, by_index)
        {
            report.orphan_items += 1;
            report.advisory(format!(
                "item-orphan: {cls} idx={} OwnerInventory={r:?} does not resolve",
                id.index
            ));
        }

        // Rating must be finite and non-negative when saved.
        if let Some(rating) = store.get_f32(id, names, "ItemRating")
            && (!rating.is_finite() || rating < 0.0)
        {
            report.hard(format!(
                "item-rating: {cls} idx={} ItemRating={rating}",
                id.index
            ));
        }
        // Quality index byte, when present, must be a plausible tier byte.
        if let Some(p) = store.find_property(id, names, "ItemQualityIndex", 0) {
            let bytes = store.property_bytes(&p);
            let q = match bytes.len() {
                1 => Some(u32::from(bytes[0])),
                2 => Some(u32::from(u16::from_le_bytes([bytes[0], bytes[1]]))),
                4 => Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
                _ => None,
            };
            match q {
                Some(v) if v > 255 => {
                    report.advisory(format!(
                        "item-quality: {cls} idx={} ItemQualityIndex={v} exceeds byte tier",
                        id.index
                    ));
                }
                None => {
                    report.advisory(format!(
                        "item-quality: {cls} idx={} ItemQualityIndex has {} bytes",
                        id.index,
                        bytes.len()
                    ));
                }
                _ => {}
            }
        }
        // ItemStatValues[0..8]: present slots must decode as 1/2/4-byte ints.
        for si in 0..8i32 {
            if let Some(p) = store.find_property(id, names, "ItemStatValues", si) {
                let len = store.property_bytes(&p).len();
                if len != 1 && len != 2 && len != 4 {
                    report.advisory(format!(
                        "item-stats: {cls} idx={} ItemStatValues[{si}] has {len} bytes",
                        id.index
                    ));
                }
            }
        }
        // Durability: saved values must be finite/non-negative; 0.0 is the stock
        // broken default and must remain exactly 0.0 (counted, never a failure).
        if let Some(dur) = store.get_f32(id, names, "ItemDurability") {
            if !dur.is_finite() || dur < 0.0 {
                report.hard(format!(
                    "item-durability: {cls} idx={} ItemDurability={dur}",
                    id.index
                ));
            } else if dur == 0.0 {
                report.broken_items += 1;
            }
        }
        if let Some(frac) = store.get_f32(id, names, "SavedDurability")
            && (!frac.is_finite() || frac < 0.0 || frac > 1.0)
        {
            report.advisory(format!(
                "item-durability: {cls} idx={} SavedDurability={frac} outside [0,1] fraction",
                id.index
            ));
        }

        // CdoRegistry health per distinct class (fallback always healthy; a
        // cooked miss against an explicit content dir is advisory-grade).
        if cdo_checked.insert(cls.clone()) {
            let fallback = crate::cdo_compiler::CompiledItemCdo::fallback(cls);
            if fallback.max_item_quantity < 1 {
                report.hard(format!(
                    "item-cdo: {cls} fallback CompiledItemCdo max_item_quantity={}",
                    fallback.max_item_quantity
                ));
            }
            if let Some(reg) = cooked_registry
                && reg.resolve_item(cls).is_none()
            {
                report.advisory(format!(
                    "item-cdo: {cls} did not resolve against cooked content"
                ));
            }
        }
    }
}

fn obj_ref_resolves(
    world: &World,
    r: &SavedObjRef,
    leaf_set: &HashSet<String>,
    by_index: &HashMap<u32, ObjectId>,
) -> bool {
    match r {
        SavedObjRef::Index(-1) => true,
        SavedObjRef::Index(idx) => {
            *idx >= 0
                && (world
                    .objects()
                    .resolve_save_index(*idx)
                    .is_some_and(|t| world.objects().is_active(t))
                    // In-memory worlds have no save-index map populate order;
                    // fall back to the live slot-index map built by the audit.
                    || by_index
                        .get(&(*idx as u32))
                        .is_some_and(|&t| world.objects().is_active(t)))
        }
        SavedObjRef::Path(p) => {
            let p = p.trim();
            if p.is_empty() || p == "None" {
                return true;
            }
            let last = p.rsplit('.').next().unwrap_or(p);
            leaf_set.contains(&last.to_ascii_lowercase())
        }
    }
}

/// Check 5 — stock layout handle invariants + channel-ordering invariant.
fn check_layouts_and_channel_order(
    world: &World,
    active: &[(ObjectId, String, ClassFacts)],
    report: &mut WireAuditReport,
) {
    for spec in ALL_CORE_STOCK_CLASSES {
        report.layouts_checked += 1;
        if !layout_handles_valid(spec) {
            report.hard(format!(
                "layout-handles: {} handles invalid (empty/dup/non-monotonic/out-of-bounds)",
                spec.short_name
            ));
        }
        // Raw cmd table must also be strictly increasing (ancestor prepends are
        // the builder's job; non-monotonic raw tables are the bug shape).
        let mut prev: u16 = 0;
        for cmd in spec.cmds {
            if cmd.handle == 0 || cmd.handle <= prev {
                // Derived-only tables are still strictly increasing within
                // themselves; handle 0 never belongs in a stock cmd table.
                report.hard(format!(
                    "layout-handles: {} cmd {} handle {} not strictly increasing (prev={prev})",
                    spec.short_name, cmd.name, cmd.handle
                ));
            }
            if cmd.handle > prev {
                prev = cmd.handle;
            }
        }
    }

    // Channel ordering: in save order, a player controller must precede world
    // containers and supply crates. Controllers are transient in stock saves,
    // so absence is advisory; presence in the wrong order is hard.
    let mut first_pc: Option<usize> = None;
    let mut first_container_or_crate: Option<usize> = None;
    let mut foliage_actors = 0usize;
    let mut foliage_named = 0usize;
    for (pos, &(id, ref cls, facts)) in active.iter().enumerate() {
        if cls == "ShooterPlayerController" && first_pc.is_none() {
            first_pc = Some(pos);
        }
        if (facts.container || facts.supply_crate) && first_container_or_crate.is_none() {
            first_container_or_crate = Some(pos);
        }
        if facts.foliage_actor {
            foliage_actors += 1;
            // Sublevel visibility gating needs a derivable sublevel identity:
            // the object's name chain must resolve to at least the leaf.
            if world
                .objects()
                .names_of(id)
                .and_then(|chain| chain.first())
                .is_some_and(|&r| !world.names().resolve(r).is_empty())
            {
                foliage_named += 1;
            }
        }
    }
    match (first_pc, first_container_or_crate) {
        (Some(pc), Some(cc)) if pc > cc => {
            report.hard(format!(
                "channel-order: ShooterPlayerController at save position {pc} after first container/crate at {cc}"
            ));
        }
        (None, Some(_)) => {
            report.advisory(
                "channel-order: no ShooterPlayerController in save (transient); runtime must open it before containers/crates"
                    .to_string(),
            );
        }
        _ => {}
    }
    if foliage_actors > 0 && foliage_named < foliage_actors {
        report.advisory(format!(
            "foliage-gating: {}/{} InstancedFoliageActor objects lack a resolvable sublevel name",
            foliage_actors - foliage_named,
            foliage_actors
        ));
    }
}

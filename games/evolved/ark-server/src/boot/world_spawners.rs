use super::*;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CookedClassInfo {
    takeoff: Option<crate::gameplay_world::flight::DeferredTakeoff>,
    use_bp_can_fly: Option<bool>,
    pub(super) swim_profile: Option<crate::physics_bridge::water::SwimProfile>,
    pub(super) kind_override: Option<ObjectKind>,
    stasis_range_mult: Option<f32>,
    max_walk_speed: Option<f32>,
    max_fly_speed: Option<f32>,
    max_swim_speed: Option<f32>,
    is_flyer: Option<bool>,
    is_water: Option<bool>,
    is_carnivore: Option<bool>,
    has_death_loot: Option<bool>,
    is_underground: Option<bool>,
    drag_weight: Option<f32>,
}

pub(super) fn collect_umap_level_structures(
    vfs: &VirtualFs,
    pkg: &Package,
    stem_to_vpath: &HashMap<String, String>,
    class_cache: &mut HashMap<String, CookedClassInfo>,
    counts: &mut HashMap<String, usize>,
) {
    for exp in &pkg.exports {
        if exp.class >= 0 {
            continue;
        }
        let Some(cls_name) = pkg_obj_name(pkg, exp.class) else {
            continue;
        };
        if !cls_name.ends_with("_C") || ObjectKind::is_supply_crate_class(&cls_name) {
            continue;
        }
        let lower = cls_name.to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower);
        let imp_idx = (-exp.class - 1) as usize;
        let explicit_vpath = pkg.imports.get(imp_idx).and_then(|imp| {
            let mut cur = imp.outer;
            for _ in 0..8 {
                if cur >= 0 {
                    break;
                }
                let pimp = pkg.imports.get((-cur - 1) as usize)?;
                if pimp.outer == 0 {
                    let pp = pkg.name(pimp.object_name);
                    if pp.starts_with("/Game/") {
                        return Some(normalize_bp_vpath(&pp));
                    }
                    return None;
                }
                cur = pimp.outer;
            }
            None
        });
        let info = resolve_cooked_class_chain(
            vfs,
            stem_to_vpath,
            stem,
            explicit_vpath.as_deref(),
            class_cache,
            0,
        );
        if info.kind_override == Some(ObjectKind::Structure) {
            *counts.entry(lower).or_insert(0) += 1;
        }
    }
}

/// Extracts cooked `APlayerStart` / `AShooterPlayerStart` world locations from a `.umap` package
/// by reading the `RelativeLocation` on each `PlayerStart`'s root `CapsuleComponent` / `SceneComponent`.
pub(super) fn collect_umap_player_starts(pkg: &Package, bytes: &[u8], out: &mut Vec<[f32; 3]>) {
    let mut player_start_exports: HashSet<i32> = HashSet::new();
    for (ei, exp) in pkg.exports.iter().enumerate() {
        let Some(cls_name) = pkg_obj_name(pkg, exp.class) else {
            continue;
        };
        if crate::cdo_compiler::name_has_token(&cls_name, "playerstart") {
            player_start_exports.insert((ei + 1) as i32);
        }
    }
    if player_start_exports.is_empty() {
        return;
    }
    for exp in &pkg.exports {
        if !player_start_exports.contains(&exp.outer) {
            continue;
        }
        let Ok(data) = pkg.export_data(bytes, exp) else {
            continue;
        };
        let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
            continue;
        };
        let Some(props) = body.props else {
            continue;
        };
        for p in &props.props {
            if pkg.name(p.name).eq_ignore_ascii_case("RelativeLocation")
                && let Some(loc) = decode_vec3(&p.value)
            {
                out.push(loc);
                break;
            }
        }
    }
}

pub(super) fn compute_unsaved_level_structures(
    world: &World,
    umap_counts: &HashMap<String, usize>,
) -> u32 {
    if umap_counts.is_empty() {
        return 0;
    }
    let mut saved_by_class: HashMap<String, usize> = HashMap::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    for id in world.objects().iter_ids() {
        if !world.objects().is_active(id)
            || world.objects().kind_of(id) != Some(ObjectKind::Structure)
        {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else {
            continue;
        };
        let cls = world.names().resolve(cls_ref);
        if ObjectKind::is_supply_crate_class(&cls) {
            continue;
        }
        let unique = match world.objects().full_name(id, world.names()) {
            Some(path) if !path.is_empty() => seen_paths.insert(path.to_ascii_lowercase()),
            _ => true,
        };
        if unique {
            *saved_by_class.entry(cls.to_ascii_lowercase()).or_insert(0) += 1;
        }
    }
    let mut unsaved = 0usize;
    for (cls, &umap_cnt) in umap_counts {
        let saved_cnt = saved_by_class.get(cls).copied().unwrap_or(0);
        unsaved += umap_cnt.saturating_sub(saved_cnt);
    }
    unsaved as u32
}

/// Resolves real UE4 `SuperStruct` inheritance chains (`PrimalDinoCharacter`, `PrimalStructure`,
/// `MissionDispatcher`, `PrimalStructureItemContainer_SupplyCrate`) and cooked CDO movement,
/// carnivore, and `NetworkAndStasisRangeMultiplier` values for all actor classes present in `world`.
pub(super) fn resolve_cooked_world_classes_and_stasis(
    vfs: &VirtualFs,
    world: &mut World,
    gameplay: &mut GameplayWorld,
) -> (usize, usize, HashMap<String, String>, HashMap<String, CookedClassInfo>) {
    // 1. Collect unique actor class names currently in `world`.
    gameplay.deferred_takeoffs.clear();
    let mut class_names: HashSet<String> = HashSet::new();
    for id in world.objects().iter_ids() {
        if world.objects().location_of(id).is_none() {
            continue;
        }
        if let Some(cls_ref) = world.objects().class_of(id) {
            class_names.insert(world.names().resolve(cls_ref));
        }
    }
    if class_names.is_empty() {
        return (0, 0, HashMap::new(), HashMap::new());
    }

    // 2. Build a fast lowercase asset stem -> VFS path map once from `VirtualFs`.
    let mut stem_to_vpath: HashMap<String, String> = HashMap::new();
    for entry in vfs.list_prefix("/Game/") {
        let lower = entry.virtual_path.to_ascii_lowercase();
        if !lower.ends_with(".uasset") || is_non_script_asset_path(&lower) {
            continue;
        }
        let stem = lower
            .rsplit('/')
            .next()
            .unwrap_or(&lower)
            .trim_end_matches(".uasset");
        stem_to_vpath
            .entry(stem.to_string())
            .or_insert_with(|| entry.virtual_path.clone());
    }

    // 3. Memoized recursive resolver walking cooked `.uasset` `SuperStruct` chains.
    let mut cache: HashMap<String, CookedClassInfo> = HashMap::new();

    let mut kind_by_class: HashMap<String, ObjectKind> = HashMap::new();
    let mut stasis_loaded = 0usize;
    for cls in &class_names {
        let lower = cls.to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower);
        let info = resolve_cooked_class_chain(vfs, &stem_to_vpath, stem, None, &mut cache, 0);
        if let Some(k) = info.kind_override {
            kind_by_class.insert(lower.clone(), k);
        }
        if let Some(mult) = info.stasis_range_mult
            && mult.is_finite()
            && mult > 0.0
        {
            gameplay.stasis_range_multipliers.insert(lower.clone(), mult);
            stasis_loaded += 1;
        }
        if info.kind_override == Some(ObjectKind::Dino)
            || crate::cdo_compiler::name_has_any_token(&lower, &["character_bp", "dino"])
        {
            let is_flyer = info.is_flyer.unwrap_or(false);
            let is_water = info.is_water.unwrap_or(false);
            let is_carn = info.is_carnivore.unwrap_or(false);
            let mut flags = 0u32;
            if is_flyer {
                flags |= DINO_FLAG_FLYER;
            }
            if is_water {
                flags |= DINO_FLAG_WATER;
            }
            if is_carn {
                flags |= DINO_FLAG_CARNIVORE;
            }
            // Every `APrimalDinoCharacter` inherits `MyInventoryComponent` (`UPrimalInventoryComponent.c:4956`)
            // and can drop a `DeathItemCache` structure when harvested unless its cooked CDO/component
            // sets `bPreventDropInventoryDeposit = true` (`UPrimalInventoryComponent.c:1736`).
            if info.has_death_loot.unwrap_or(true) {
                flags |= DINO_FLAG_DEATH_LOOT;
            }
            if info.is_underground.unwrap_or(false) {
                flags |= DINO_FLAG_UNDERGROUND;
            }
            if flags != 0 {
                gameplay
                    .stasis_range_multipliers
                    .insert(format!("{META_FLAGS_PREFIX}{lower}"), flags as f32);
            }
            let cooked_speed = if is_flyer {
                Some(info.max_fly_speed.unwrap_or(580.0).clamp(260.0, 820.0) * 0.96)
            } else if is_water {
                info.max_swim_speed
                    .or(info.max_walk_speed)
                    .map(|s| s.clamp(90.0, 750.0) * 0.96)
            } else {
                info.max_walk_speed
                    .map(|s| s.clamp(65.0, 680.0) * if is_carn { 1.15 } else { 0.98 })
            };
            if let Some(sp) = cooked_speed
                && sp.is_finite()
                && sp > 0.0
            {
                gameplay
                    .stasis_range_multipliers
                    .insert(format!("{META_SPEED_PREFIX}{lower}"), sp);
            }
            if let Some(dw) = info.drag_weight
                && dw.is_finite()
                && dw > 0.0
            {
                gameplay
                    .stasis_range_multipliers
                    .insert(format!("{META_DRAG_WEIGHT_PREFIX}{lower}"), dw);
            }
        }
    }

    // 4. Reclassify any actors in `world` whose cooked `SuperStruct` specifies `Dino` or `Structure`.
    let mut reclassified = 0usize;
    let ids: Vec<_> = world.objects().iter_ids().collect();
    for id in ids {
        if world.objects().location_of(id).is_none() {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(id) else {
            continue;
        };
        let lower = world.names().resolve(cls_ref).to_ascii_lowercase();
        let stem = lower.strip_suffix("_c").unwrap_or(&lower);
        if let Some(takeoff) = cache.get(stem).and_then(|info| info.takeoff) {
            gameplay.deferred_takeoffs.insert(id, takeoff);
        }
        if let Some(&target_kind) = kind_by_class.get(&lower)
            && world.objects().kind_of(id) != Some(target_kind)
            && world.objects_mut().set_kind(id, target_kind)
        {
            reclassified += 1;
        }
    }

    (reclassified, stasis_loaded, stem_to_vpath, cache)
}

pub(super) fn resolve_cooked_class_chain(
    vfs: &VirtualFs,
    stem_to_vpath: &HashMap<String, String>,
    stem: &str,
    explicit_vpath: Option<&str>,
    cache: &mut HashMap<String, CookedClassInfo>,
    depth: usize,
) -> CookedClassInfo {
    if depth >= 16 {
        return CookedClassInfo::default();
    }
    let cache_key = explicit_vpath
        .map(|p| p.to_ascii_lowercase())
        .unwrap_or_else(|| stem.to_string());
    if let Some(&cached) = cache.get(&cache_key) {
        return cached;
    }
    // A resolved AShooterCharacter parent must not fall through to the
    // generic native actor downgrade and lose the saved survivor's status.
    if stem == "shootercharacter" || stem == "primaldinocharacter" {
        let info = CookedClassInfo {
            kind_override: Some(if stem == "shootercharacter" { ObjectKind::Character } else { ObjectKind::Dino }),
            ..CookedClassInfo::default()
        };
        cache.insert(cache_key, info);
        return info;
    }
    // Match all 31 native C++ `APrimalStructure*` subclasses PLUS `AMissionDispatcher`
    // (verified from Wildcard's decompile `AMissionDispatcher.c:688,892,2433`: inherits directly
    // from `APrimalStructure`), while excluding non-actor `UPrimalStructure*`.
    if stem == "missiondispatcher"
        || (stem.starts_with("primalstructure")
            && stem != "primalstructuresettings"
            && stem != "primalstructuretooltipwidget")
    {
        let info = CookedClassInfo {
            kind_override: Some(ObjectKind::Structure),
            ..CookedClassInfo::default()
        };
        cache.insert(cache_key, info);
        return info;
    }
    // Native non-dino, non-structure engine base classes (e.g. `AActor`, `AInfo`, `AGameMode`):
    // explicitly return `ObjectKind::Object` so false-positive substring guesses from `ark-world`
    // (like Extinction's `ElementWall_Horde_C` -> `AActor`) are downgraded cleanly.
    if matches!(
        stem,
        "actor" | "info" | "gamemode" | "gamestate" | "daycyclemanager" | "hordecratemanager"
    ) {
        let info = CookedClassInfo {
            kind_override: Some(ObjectKind::Object),
            ..CookedClassInfo::default()
        };
        cache.insert(cache_key, info);
        return info;
    }

    let resolved_vpath = explicit_vpath
        .filter(|p| vfs.resolve(p).is_some())
        .map(str::to_string)
        .or_else(|| stem_to_vpath.get(stem).cloned());
    let Some(vpath) = resolved_vpath else {
        let info = CookedClassInfo::default();
        cache.insert(cache_key, info);
        return info;
    };
    let Ok(bytes) = vfs.read_bytes(&vpath) else {
        return CookedClassInfo::default();
    };
    let Ok(pkg) = Package::read(&bytes) else {
        return CookedClassInfo::default();
    };

    let mut own = CookedClassInfo::default();
    let mut parent_stem: Option<String> = None;
    let mut parent_vpath: Option<String> = None;

    for exp in &pkg.exports {
        let exp_cls = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
        let exp_name = pkg.name(exp.object_name);

        // Read cooked CDO properties (`NetworkAndStasisRangeMultiplier`, flyer/water/carnivore).
        if exp.object_flags & RF_CLASS_DEFAULT_OBJECT != 0
            && let Ok(data) = pkg.export_data(&bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            own.swim_profile = crate::physics_bridge::water::SwimProfile::read(&pkg, &bytes, &props);
            let mut suppress_wild_hunting = false;
            for p in &props.props {
                let pname = pkg.name(p.name);
                if pname.eq_ignore_ascii_case("NetworkAndStasisRangeMultiplier") {
                    if let PkgValue::F32(bits) = p.value {
                        let v = f32::from_bits(bits);
                        if v.is_finite() && v > 0.0 {
                            own.stasis_range_mult = Some(v);
                        }
                    }
                } else if pname.eq_ignore_ascii_case("bUseBP_CanFly") {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.use_bp_can_fly = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIsFlyerDino") {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_flyer = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIsWaterDino") {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_water = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIsCarnivore") {
                    // Use explicit cooked CDO `bIsCarnivore` (inherited along `SuperStruct`), NOT
                    // `DinoSettingsClass`: passive/neutral meat-eaters (`Kairuku`, `Ptero`, `Dimorph`,
                    // `Compy`, `Pelagornis`, `SpaceDolphin`, `MilkGlider`) carry `DinoSettings_Carnivore_*`
                    // for taming diet while their cooked CDO leaves `bIsCarnivore` false.
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_carnivore = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("bIgnoreTargetingCarnivores") {
                    if let ark_package::props::Tag::Bool(b) = p.tag
                        && b != 0
                    {
                        suppress_wild_hunting = true;
                    }
                } else if pname.eq_ignore_ascii_case("TargetingTeamNameOverride") {
                    // Species whose cooked targeting team is `Herbivore_Water_Large`
                    // (`Basilosaurus`) or `NonViolent` do not hunt wild dinos even when
                    // `bIsCarnivore` is true.
                    let team_str = match &p.value {
                        PkgValue::Name(nr) => Some(pkg.name(*nr)),
                        PkgValue::Str(s) => Some(s.to_string_lossy()),
                        _ => None,
                    };
                    if let Some(ts) = team_str {
                        let tl = ts.to_ascii_lowercase();
                        // `TargetingTeamNameOverride` values like `Herbivore_Water_Large`
                        // (`Basilosaurus`), `NonViolent`, or `Carnivore_Water_PlayerOrTamed`
                        // (`Angler`, `Eel`, `Salmon`) do not hunt wild dinos even when
                        // `bIsCarnivore` is true.
                        if crate::cdo_compiler::name_has_any_token(
                            &tl,
                            &["herbivore", "nonviolent", "playerortamed", "playeronly"],
                        ) {
                            suppress_wild_hunting = true;
                        }
                    }
                } else if pname.eq_ignore_ascii_case("DragWeight") {
                    if let PkgValue::F32(bits) = p.value {
                        let v = f32::from_bits(bits);
                        if v.is_finite() && v > 0.0 {
                            own.drag_weight = Some(v);
                        }
                    }
                } else if pname.eq_ignore_ascii_case("isUnderground")
                    || pname.eq_ignore_ascii_case("bIsUnderground")
                    || pname.eq_ignore_ascii_case("bIsBurrowed")
                {
                    if let ark_package::props::Tag::Bool(b) = p.tag {
                        own.is_underground = Some(b != 0);
                    }
                } else if pname.eq_ignore_ascii_case("DeathInventoryTemplates") {
                    let non_empty = match &p.value {
                        PkgValue::Array(items) => !items.is_empty(),
                        PkgValue::Object(ref_idx) => *ref_idx != 0,
                        _ => true,
                    };
                    if non_empty {
                        own.has_death_loot = Some(true);
                    }
                }
            }
            if suppress_wild_hunting {
                own.is_carnivore = Some(false);
            }
        }

        // Read cooked `DinoDropInventoryComponent_*` / `MyInventoryComponent` subobjects
        // (`UPrimalInventoryComponent.c:1736,4956`): check `bPreventDropInventoryDeposit`.
        if crate::cdo_compiler::name_has_token(&exp_cls, "inventory")
            && let Ok(data) = pkg.export_data(&bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            for p in &props.props {
                let pname = pkg.name(p.name);
                if pname.eq_ignore_ascii_case("bPreventDropInventoryDeposit")
                    && let ark_package::props::Tag::Bool(b) = p.tag
                    && b != 0
                {
                    own.has_death_loot = Some(false);
                }
            }
        }

        // Read cooked `CharacterMovementComponent` (`CharMoveComp`) speeds.
        if (exp_name.eq_ignore_ascii_case("CharMoveComp")
            || crate::cdo_compiler::name_has_token(&exp_cls, "movement"))
            && let Ok(data) = pkg.export_data(&bytes, exp)
            && let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags)
            && let Some(props) = body.props
        {
            for p in &props.props {
                let pname = pkg.name(p.name);
                if let PkgValue::F32(bits) = p.value {
                    let v = f32::from_bits(bits);
                    if v.is_finite() && v > 0.0 {
                        if pname.eq_ignore_ascii_case("MaxWalkSpeed") {
                            own.max_walk_speed = Some(v);
                        } else if pname.eq_ignore_ascii_case("MaxFlySpeed") {
                            own.max_fly_speed = Some(v);
                        } else if pname.eq_ignore_ascii_case("MaxSwimSpeed") {
                            own.max_swim_speed = Some(v);
                        }
                    }
                }
            }
        }

        // Find the `BlueprintGeneratedClass` export's `super_index` parent name + exact package path.
        if exp.super_index < 0
            && parent_stem.is_none()
            && exp_cls.eq_ignore_ascii_case("BlueprintGeneratedClass")
        {
            let imp_idx = (-exp.super_index - 1) as usize;
            if let Some(imp) = pkg.imports.get(imp_idx) {
                let raw = pkg.name(imp.object_name).to_ascii_lowercase();
                let cleaned = raw.strip_suffix("_c").unwrap_or(&raw).to_string();
                let mut cur = imp.outer;
                let mut outer_hops = 0usize;
                while cur < 0 && outer_hops < 8 {
                    outer_hops += 1;
                    let Some(pimp) = pkg.imports.get((-cur - 1) as usize) else {
                        break;
                    };
                    if pimp.outer == 0 {
                        let pp = pkg.name(pimp.object_name);
                        if pp.starts_with("/Game/") {
                            parent_vpath = Some(normalize_bp_vpath(&pp));
                        }
                        break;
                    }
                    cur = pimp.outer;
                }
                if cleaned != stem
                    || parent_vpath
                        .as_deref()
                        .is_some_and(|pv| !pv.eq_ignore_ascii_case(&vpath))
                {
                    parent_stem = Some(cleaned);
                }
            }
        }
    }

    // Insert placeholder first to break any unexpected cycles.
    cache.insert(cache_key.clone(), own);

    let parent_info = parent_stem
        .as_deref()
        .map(|ps| {
            resolve_cooked_class_chain(
                vfs,
                stem_to_vpath,
                ps,
                parent_vpath.as_deref(),
                cache,
                depth + 1,
            )
        })
        .unwrap_or_default();

    // If this Blueprint resolved cleanly to a native `/Script/*` C++ parent (`parent_vpath.is_none()`)
    // that is NOT a `PrimalDinoCharacter` or `PrimalStructure`/`MissionDispatcher` (e.g. Extinction's
    // `ElementWall_Horde_C` -> `AActor` / `ADestructibleActor`), explicitly classify it as
    // `ObjectKind::Object` so `ark-world`'s substring guess (`"Wall"` -> `Structure`) is downgraded.
    let resolved_kind = own.kind_override.or(parent_info.kind_override).or_else(|| {
        (parent_stem.is_some() && parent_vpath.is_none()).then_some(ObjectKind::Object)
    });

    let is_flyer = own.is_flyer.or(parent_info.is_flyer);
    let use_bp_can_fly = own.use_bp_can_fly.or(parent_info.use_bp_can_fly);
    // Resolve only the actual class's event graph. A child may replace
    // either BeginPlay or a virtual call anywhere along its path.
    let takeoff = if resolved_kind == Some(ObjectKind::Dino) && is_flyer == Some(true)
        && use_bp_can_fly != Some(true)
    {
        crate::gameplay_world::flight::deferred_takeoff(&pkg, &bytes)
    } else {
        None
    };
    let info = CookedClassInfo {
        takeoff,
        use_bp_can_fly,
        swim_profile: own.swim_profile,
        kind_override: resolved_kind,
        stasis_range_mult: own.stasis_range_mult.or(parent_info.stasis_range_mult),
        max_walk_speed: own.max_walk_speed.or(parent_info.max_walk_speed),
        max_fly_speed: own.max_fly_speed.or(parent_info.max_fly_speed),
        max_swim_speed: own.max_swim_speed.or(parent_info.max_swim_speed),
        is_flyer,
        is_water: own.is_water.or(parent_info.is_water),
        is_carnivore: own.is_carnivore.or(parent_info.is_carnivore),
        has_death_loot: own.has_death_loot.or(parent_info.has_death_loot),
        is_underground: own.is_underground.or(parent_info.is_underground),
        drag_weight: own.drag_weight.or(parent_info.drag_weight),
    };
    cache.insert(cache_key, info);
    info
}

pub(super) fn pkg_obj_name(pkg: &Package, idx: i32) -> Option<String> {
    if idx > 0 {
        pkg.exports
            .get((idx - 1) as usize)
            .map(|e| pkg.name(e.object_name))
    } else if idx < 0 {
        pkg.imports
            .get((-idx - 1) as usize)
            .map(|i| pkg.name(i.object_name))
    } else {
        None
    }
}

pub(super) fn decode_vec3(val: &PkgValue) -> Option<[f32; 3]> {
    match val {
        PkgValue::Binary(b) if b.len() >= 12 => Some([
            f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            f32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        ]),
        _ => None,
    }
}

/// Extracts real cooked `ASupplyCrateSpawningVolume` and `ANPCZoneManager` actors from the
/// map's `*SupplyDrops*.umap`, `*DinoSpawns*.umap`, and persistent `<Map>.umap` sublevels.
pub(super) fn extract_cooked_world_spawners(
    vfs: &VirtualFs,
    map_name: &str,
) -> (Vec<SupplyCrateVolumeSpec>, Vec<CookedNpcZoneSpec>) {
    let mut candidate_umaps: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let persistent_file = format!("{}.umap", map_name.to_ascii_lowercase());

    for prefix in map_content_prefixes(map_name) {
        let pfx_lower = prefix.to_ascii_lowercase();
        for entry in vfs.list_prefix(&prefix) {
            let lower = entry.virtual_path.to_ascii_lowercase();
            if !lower.starts_with(&pfx_lower) || !lower.ends_with(".umap") {
                continue;
            }
            let file_name = lower.rsplit('/').next().unwrap_or(&lower);
            if (file_name == persistent_file
                || crate::cdo_compiler::name_has_any_token(
                    &lower,
                    &[
                        "supplydrop",
                        "supplycrate",
                        "supply_crate",
                        "dinospawn",
                        "pgs_explorernotes",
                        "pgs_dinos",
                        "cave",
                        "cavern",
                        "dungeon",
                        "obelisk",
                        "crater_forest",
                        "underwater",
                    ],
                ))
                && seen.insert(lower)
            {
                candidate_umaps.push(entry.virtual_path.clone());
            }
        }
    }
    for root in [
        format!("/Game/Maps/{map_name}.umap"),
        format!("/Game/Maps/{map_name}/{map_name}.umap"),
        format!("/Game/Mods/{map_name}/{map_name}.umap"),
    ] {
        let lower = root.to_ascii_lowercase();
        if vfs.read_bytes(&root).is_ok() && seen.insert(lower) {
            candidate_umaps.push(root);
        }
    }

    let mut crate_volumes = Vec::new();
    let mut npc_zones = Vec::new();

    for vpath in &candidate_umaps {
        let Ok(bytes) = vfs.read_bytes(vpath) else {
            continue;
        };
        if bytes.len() > 128 * 1024 * 1024 {
            continue;
        }
        let Ok(pkg) = Package::read(&bytes) else {
            continue;
        };

        // Pass 1: Gather actor world locations from child SceneComponent `RelativeLocation`s.
        let mut actor_locs: HashMap<i32, [f32; 3]> = HashMap::new();
        let mut bee_points: Vec<[f32; 3]> = Vec::new();
        for (ei, exp) in pkg.exports.iter().enumerate() {
            let cls_name = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
            if !crate::cdo_compiler::name_has_any_token(&cls_name, &["component", "scene"]) {
                continue;
            }
            let Ok(data) = pkg.export_data(&bytes, exp) else {
                continue;
            };
            let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
                continue;
            };
            let Some(props) = body.props else {
                continue;
            };
            for p in &props.props {
                if pkg.name(p.name).eq_ignore_ascii_case("RelativeLocation")
                    && let Some(loc) = decode_vec3(&p.value)
                {
                    if exp.outer > 0 {
                        actor_locs.entry(exp.outer).or_insert(loc);
                        if let Some(outer_exp) = pkg.exports.get((exp.outer - 1) as usize) {
                            let oname = pkg.name(outer_exp.object_name).to_ascii_lowercase();
                            if crate::cdo_compiler::name_has_token(&oname, "bee") {
                                bee_points.push(loc);
                            }
                        }
                    }
                    let self_idx = (ei + 1) as i32;
                    actor_locs.entry(self_idx).or_insert(loc);
                }
            }
        }

        // Pass 2: Extract `SupplyCrateSpawningVolume` and `NPCZoneManager` exports.
        let mut bee_zone_idx = 0usize;
        for (ei, exp) in pkg.exports.iter().enumerate() {
            let exp_idx = (ei + 1) as i32;
            let cls_name = pkg_obj_name(&pkg, exp.class).unwrap_or_default();
            let obj_name = pkg.name(exp.object_name);

            if crate::cdo_compiler::name_has_token(&cls_name, "SupplyCrateSpawningVolume") {
                let Ok(data) = pkg.export_data(&bytes, exp) else {
                    continue;
                };
                let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
                    continue;
                };
                let Some(props) = body.props else {
                    continue;
                };
                let mut max_num_crates = 1u32;
                let mut delay_first_min = 30.0f32;
                let mut delay_first_max = 90.0f32;
                let mut saw_delay_min = false;
                let mut saw_delay_max = false;
                let mut interval_min = 60.0f32;
                let mut interval_max = 150.0f32;
                let mut saw_iv_min = false;
                let mut saw_iv_max = false;
                let mut spawn_points: Vec<[f32; 3]> = Vec::new();
                let mut crate_classes: Vec<String> = Vec::new();

                for p in &props.props {
                    let pname = pkg.name(p.name);
                    if pname.eq_ignore_ascii_case("MaxNumCrates") {
                        if let PkgValue::I32(v) = p.value {
                            max_num_crates = v.max(0) as u32;
                        }
                    } else if pname.eq_ignore_ascii_case("DelayBeforeFirstCrate") {
                        if let PkgValue::F32(b) = p.value {
                            delay_first_min = f32::from_bits(b);
                            saw_delay_min = true;
                        }
                    } else if pname.eq_ignore_ascii_case("MaxDelayBeforeFirstCrate") {
                        if let PkgValue::F32(b) = p.value {
                            delay_first_max = f32::from_bits(b);
                            saw_delay_max = true;
                        }
                    } else if pname.eq_ignore_ascii_case("IntervalBetweenCrateSpawns") {
                        if let PkgValue::F32(b) = p.value {
                            interval_min = f32::from_bits(b);
                            saw_iv_min = true;
                        }
                    } else if pname.eq_ignore_ascii_case("MaxIntervalBetweenCrateSpawns") {
                        if let PkgValue::F32(b) = p.value {
                            interval_max = f32::from_bits(b);
                            saw_iv_max = true;
                        }
                    } else if pname.eq_ignore_ascii_case("LinkedSpawnPointEntries") {
                        if let PkgValue::Array(items) = &p.value {
                            for item in items {
                                if let PkgValue::Struct(sp) = item {
                                    for f in &sp.props {
                                        if let PkgValue::Object(ref_idx) = f.value
                                            && let Some(&loc) = actor_locs.get(&ref_idx)
                                        {
                                            spawn_points.push(loc);
                                        }
                                    }
                                }
                            }
                        }
                    } else if pname.eq_ignore_ascii_case("LinkedSupplyCrateEntries")
                        && let PkgValue::Array(items) = &p.value
                    {
                        for item in items {
                            if let PkgValue::Struct(sp) = item {
                                for f in &sp.props {
                                    if let PkgValue::Object(ref_idx) = f.value
                                        && let Some(cn) = pkg_obj_name(&pkg, ref_idx)
                                        && crate::cdo_compiler::name_has_any_token(&cn, &["supplycrate", "artifactcrate"])
                                    {
                                        crate_classes.push(cn);
                                    }
                                }
                            }
                        }
                    }
                }
                if saw_delay_min && !saw_delay_max {
                    delay_first_max = delay_first_min;
                }
                if saw_iv_min && !saw_iv_max {
                    interval_max = interval_min;
                }
                if spawn_points.is_empty()
                    && let Some(&loc) = actor_locs.get(&exp_idx)
                {
                    spawn_points.push(loc);
                }
                let lower_name = obj_name.to_ascii_lowercase();
                let is_artifact = crate::cdo_compiler::name_has_token(&lower_name, "artifact")
                    || crate_classes
                        .iter()
                        .any(|c| crate::cdo_compiler::name_has_token(c, "artifact"));
                let instantaneous = is_artifact
                    || delay_first_max <= 2.5
                    || crate::cdo_compiler::name_has_any_token(&lower_name, &["cave", "dungeon", "underwater"])
                    || crate_classes.iter().any(|c| {
                        crate::cdo_compiler::name_has_any_token(
                            c,
                            &["cave", "dungeon", "instant", "space", "chest", "dam", "ocean"],
                        )
                    });
                crate_volumes.push(SupplyCrateVolumeSpec {
                    volume_name: obj_name,
                    crate_classes,
                    max_num_crates,
                    delay_first_min,
                    delay_first_max,
                    interval_min,
                    interval_max,
                    instantaneous,
                    is_artifact,
                    spawn_points,
                });
            } else if crate::cdo_compiler::name_has_token(&cls_name, "HordeCrateManager") {
                // Extinction `AHordeCrateManager` (`HordeCrateManager_Extinction_C` in
                // `Ext_SupplyCrates.umap`): periodically deploys Orbital Supply Drops (OSDs)
                // descending from orbit (~800 km / 27,500 cm/s over ~29 s).
                let pt = actor_locs.get(&exp_idx).copied().unwrap_or([0.0, 0.0, -30_000.0]);
                crate_volumes.push(SupplyCrateVolumeSpec {
                    volume_name: obj_name,
                    crate_classes: vec![
                        "SupplyCrate_Base_Horde_Easy_C".into(),
                        "SupplyCrate_Base_Horde_Medium_C".into(),
                        "SupplyCrate_Base_Horde_Hard_C".into(),
                    ],
                    max_num_crates: 2,
                    delay_first_min: 115.0,
                    delay_first_max: 145.0,
                    interval_min: 120.0,
                    interval_max: 165.0,
                    instantaneous: false,
                    is_artifact: false,
                    spawn_points: vec![pt],
                });
            } else if crate::cdo_compiler::name_has_token(&cls_name, "NPCZoneManager") {
                let Ok(data) = pkg.export_data(&bytes, exp) else {
                    continue;
                };
                let Ok(body) = pkg.read_body(data, exp.class, exp.object_flags) else {
                    continue;
                };
                let Some(props) = body.props else {
                    continue;
                };
                let mut min_desired = -1i32;
                let mut max_num_npc = 2i32;
                let mut inc_min = 60.0f32;
                let mut inc_max = 120.0f32;
                let mut force_in_editor = false;
                let mut container_name = String::new();
                let mut zone_loc = actor_locs.get(&exp_idx).copied();

                for p in &props.props {
                    let pname = pkg.name(p.name);
                    if pname.eq_ignore_ascii_case("bForceInEditor") {
                        if let ark_package::props::Tag::Bool(b) = p.tag {
                            force_in_editor = b != 0;
                        }
                    } else if pname.eq_ignore_ascii_case("MinDesiredNumberOfNPC") {
                        if let PkgValue::I32(v) = p.value {
                            min_desired = v;
                        }
                    } else if pname.eq_ignore_ascii_case("MaxNumberOfNPC") {
                        if let PkgValue::I32(v) = p.value {
                            max_num_npc = v;
                        }
                    } else if pname.eq_ignore_ascii_case("TheIncreaseNPCInterval") {
                        if let PkgValue::F32(b) = p.value {
                            inc_min = f32::from_bits(b);
                        }
                    } else if pname.eq_ignore_ascii_case("TheIncreaseNPCIntervalMax") {
                        if let PkgValue::F32(b) = p.value {
                            inc_max = f32::from_bits(b);
                        }
                    } else if pname.eq_ignore_ascii_case("NPCSpawnEntriesContainerObject") {
                        if let PkgValue::Object(ref_idx) = p.value
                            && let Some(cn) = pkg_obj_name(&pkg, ref_idx)
                        {
                            container_name = cn;
                        }
                    } else if zone_loc.is_none()
                        && (pname.eq_ignore_ascii_case("LinkedZoneVolumes")
                            || pname.eq_ignore_ascii_case("LinkedSpawnVolumes"))
                        && let PkgValue::Array(items) = &p.value
                    {
                        for item in items {
                            if let PkgValue::Object(ref_idx) = item
                                && let Some(&loc) = actor_locs.get(ref_idx)
                            {
                                zone_loc = Some(loc);
                                break;
                            }
                        }
                    }
                }

                let lower_name = obj_name.to_ascii_lowercase();
                let lower_cont = container_name.to_ascii_lowercase();
                let is_bee_zone = crate::cdo_compiler::name_has_token(&lower_name, "bee")
                    || crate::cdo_compiler::name_has_token(&lower_cont, "bee");
                let loc = zone_loc.unwrap_or_else(|| {
                    if is_bee_zone && !bee_points.is_empty() {
                        let p = bee_points[bee_zone_idx % bee_points.len()];
                        bee_zone_idx += 1;
                        p
                    } else {
                        [0.0, 0.0, 0.0]
                    }
                });
                let spawn_class = if is_bee_zone {
                    "Bee_Queen_Character_BP_C".to_string()
                } else if crate::cdo_compiler::name_has_any_token(&lower_cont, &["water", "ocean"]) {
                    "Coel_Character_BP_C".to_string()
                } else if crate::cdo_compiler::name_has_token(&lower_cont, "cave") {
                    "SpiderS_Character_BP_C".to_string()
                } else if crate::cdo_compiler::name_has_token(&lower_cont, "beaver") {
                    "Beaver_Character_BP_C".to_string()
                } else {
                    "Dodo_Character_BP_C".to_string()
                };
                // `ANPCZoneManager` C++ constructor (`0x003aafd2`) defaults `MinDesiredNumberOfNPC`
                // to `-1`, meaning use `MaxNumberOfNPC` (2 on small Bee zones, >=10 on BeeRedwood).
                let effective_desired = if min_desired > 0 {
                    if is_bee_zone && min_desired == 1 {
                        max_num_npc.clamp(2, 4) as u32
                    } else {
                        min_desired as u32
                    }
                } else if min_desired == 0 {
                    0
                } else if is_bee_zone {
                    max_num_npc.clamp(2, 4) as u32
                } else {
                    max_num_npc.clamp(1, 80) as u32
                };
                if effective_desired > 0 {
                    // Non-editor BeeZoneManagers (TheIsland) use fast 32.5 s initial-wave refill
                    // even when cooked `TheIncreaseNPCInterval` is 10000 s (post-cap interval);
                    // `bForceInEditor=true` BeeZoneManagers (Gen2) keep their 10000 s marker so
                    // empty-phase stays quiet.
                    let eff_inc_min = if is_bee_zone && !force_in_editor {
                        inc_min.min(60.0)
                    } else {
                        inc_min
                    };
                    npc_zones.push(CookedNpcZoneSpec {
                        zone_name: obj_name,
                        location: loc,
                        min_desired_npc: effective_desired,
                        increase_interval_min: eff_inc_min,
                        increase_interval_max: inc_max.max(eff_inc_min),
                        is_bee_zone,
                        spawn_class,
                    });
                }
            }
        }
    }

    (crate_volumes, npc_zones)
}

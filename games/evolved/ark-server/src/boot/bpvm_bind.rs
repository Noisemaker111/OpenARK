use super::*;

pub(super) struct BpBindStats {
    pub(super) classes_loaded: usize,
    pub(super) functions_loaded: usize,
    pub(super) pkgs_loaded: usize,
    pub(super) bound_actors: usize,
    pub(super) static_missing_thunks: usize,
    pub(super) static_covered_pct: f64,
}

pub(super) fn bind_bpvm_from_runtime(
    mod_runtime: &mut ModRuntime,
    world: &mut World,
    gameplay: &mut GameplayWorld,
    physics: &mut PhysicsWorld,
    diag: &mut DiagRecorder,
    stem_to_vpath: &HashMap<String, String>,
) -> BpBindStats {
    let mut classes_loaded = 0usize;
    let mut functions_loaded = 0usize;
    let mut pkgs_loaded = 0usize;
    let mut census = CensusBuilder::new();
    let census_started = Instant::now();

    // Prioritized BFS worklist (earlier tiers load first when the package cap bites):
    // 0. PGD `ServerExtraWorldSingletonActorClasses` (base + mods)
    // 1. Blueprint classes of actors already present in the loaded world save
    //    (mod structures/dinos/buffs/items and base classes alike)
    // 2. Mod PGD-referenced classes (items/structures/dinos/engrams)
    // 3. Mod PrimalGameData packages, then mod function-library/singleton scans
    // Cross-package dependencies discovered while loading are appended as discovered.
    let mut queue: VecDeque<(String, bool, Option<String>)> = VecDeque::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut enqueue = |queue: &mut VecDeque<(String, bool, Option<String>)>,
                       path: String,
                       is_singleton: bool,
                       preferred_class: Option<String>| {
        let norm = normalize_bp_vpath(&path);
        let key = norm.to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            queue.push_back((norm, is_singleton, preferred_class));
        }
    };

    for singleton in mod_runtime.pgd.server_extra_world_singletons() {
        enqueue(
            &mut queue,
            singleton.path.clone(),
            true,
            Some(singleton.short_name.clone()),
        );
    }

    // Tier 1: every distinct class present in the world save. Previously only PGD
    // singletons and token-matched mod files were seeded, so mod/base structure,
    // dino, buff, and item Blueprint classes never loaded and could never run
    // `ReceiveBeginPlay`/`ReceiveTick` (`bp_boot_ok`/`bp_tick_ok` stayed 0).
    {
        let mut world_classes: Vec<String> = Vec::new();
        let mut world_class_seen: HashSet<String> = HashSet::new();
        for id in world.objects().iter_ids() {
            if !world.objects().is_alive(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let resolved = world.names().resolve(cls_ref);
            let short = resolved
                .rsplit(['.', '/'])
                .next()
                .unwrap_or(resolved.as_str())
                .trim_end_matches('_')
                .to_string();
            if !short.is_empty() && world_class_seen.insert(short.to_ascii_lowercase()) {
                world_classes.push(short);
            }
        }
        for short in world_classes {
            let lower = short.to_ascii_lowercase();
            let stem = lower.strip_suffix("_c").unwrap_or(&lower);
            if let Some(vpath) = stem_to_vpath.get(stem).or_else(|| stem_to_vpath.get(&lower)) {
                enqueue(&mut queue, vpath.clone(), false, Some(short));
            }
        }
    }

    // Tier 2: classes referenced by mod PrimalGameData layers (master items,
    // additional structures/dinos/engrams), resolved through the VFS stem index
    // when the ClassRef path itself is not directly readable.
    for layer in mod_runtime.pgd.layers() {
        if layer.mod_id.is_none() {
            continue;
        }
        for class_ref in layer
            .master_item_list
            .iter()
            .chain(layer.additional_structures_to_place.iter())
            .chain(layer.additional_dino_entries.iter())
            .chain(layer.additional_engram_blueprint_classes.iter())
        {
            enqueue(
                &mut queue,
                class_ref.path.clone(),
                false,
                Some(class_ref.short_name.clone()),
            );
        }
    }
    for layer in mod_runtime.pgd.layers() {
        if layer.mod_id.is_some() {
            enqueue(&mut queue, layer.package_path.clone(), false, None);
        }
    }
    // Discover mod Blueprint Function Libraries (e.g. S+ libraries) and mod CCA/Singleton helpers.
    for mounted in mod_runtime.vfs.mounted_mods() {
        let mod_prefix = format!("/Game/Mods/{}/", mounted.mod_id);
        for entry in mod_runtime.vfs.list_prefix(&mod_prefix) {
            let lower = entry.virtual_path.to_ascii_lowercase();
            if !lower.ends_with(".uasset") {
                continue;
            }
            let stem = lower
                .rsplit('/')
                .next()
                .unwrap_or(&lower)
                .trim_end_matches(".uasset");
            let is_func_lib = crate::cdo_compiler::name_has_any_token(
                stem,
                &["functionlibrary", "funclib", "bplibrary", "globalfunctions", "singleton", "cca"],
            );
            if is_func_lib {
                let is_singleton = crate::cdo_compiler::name_has_any_token(stem, &["singleton", "cca"])
                    && !crate::cdo_compiler::name_has_any_token(stem, &["buff", "widget", "ui"]);
                enqueue(&mut queue, entry.virtual_path.clone(), is_singleton, None);
            }
        }
    }

    // Canonical loaded class (lowercase) -> (canonical name, package vpath).
    let mut loaded_class_packages: HashMap<String, (String, String)> = HashMap::new();
    // Singleton classes to bind/spawn after the load sweep: (canonical class, vpath).
    let mut singleton_classes: Vec<(String, String)> = Vec::new();

    while let Some((vpath, is_singleton, preferred_class)) = queue.pop_front() {
        if pkgs_loaded >= MAX_BP_LINKED_PACKAGES {
            break;
        }
        let Ok(bytes) = mod_runtime.vfs.read_bytes(&vpath) else {
            continue;
        };
        let Ok(pkg) = Package::read(&bytes) else {
            continue;
        };
        census.scan_package(&vpath, &pkg, &bytes);

        if let Ok(loaded) = gameplay.bp_host.load_package(&pkg, &bytes) {
            pkgs_loaded += 1;
            classes_loaded += loaded.classes.len();
            functions_loaded += loaded.functions.len();

            for cls_name in &loaded.classes {
                loaded_class_packages
                    .entry(cls_name.to_ascii_lowercase())
                    .or_insert_with(|| (cls_name.clone(), vpath.clone()));
            }

            if is_singleton {
                // Prefer the PGD-declared singleton class; fall back to the package's
                // generated class (`*_C`) rather than blindly taking `classes.first()`.
                let cls_name = preferred_class
                    .as_ref()
                    .and_then(|pref| {
                        loaded
                            .classes
                            .iter()
                            .find(|c| c.eq_ignore_ascii_case(pref))
                            .cloned()
                    })
                    .or_else(|| {
                        loaded
                            .classes
                            .iter()
                            .find(|c| c.ends_with("_C"))
                            .cloned()
                    })
                    .or_else(|| loaded.classes.first().cloned());
                if let Some(cls_name) = cls_name
                    && !singleton_classes
                        .iter()
                        .any(|(c, _)| c.eq_ignore_ascii_case(&cls_name))
                {
                    singleton_classes.push((cls_name, vpath.clone()));
                }
            }

            // Follow cross-package Blueprint class/struct/function-library dependencies in `pkg.imports`
            // so superclasses, user structs, and S+/mod Blueprint libraries link cleanly at runtime.
            for dep_pkg in extract_bp_dependency_packages(&pkg) {
                enqueue(&mut queue, dep_pkg, false, None);
            }
        }
    }

    // Bind PGD singletons: reuse the actor already in the save when present (spawning a
    // second copy would double-execute singleton BeginPlay), otherwise spawn it once.
    for (cls_name, vpath) in &singleton_classes {
        let cls_stem = cls_name
            .to_ascii_lowercase()
            .strip_suffix("_c")
            .unwrap_or(&cls_name.to_ascii_lowercase())
            .to_string();
        let existing = world.objects().iter_ids().find(|&id| {
            world.objects().is_alive(id)
                && world.objects().class_of(id).is_some_and(|cls_ref| {
                    let resolved = world.names().resolve(cls_ref);
                    let short = resolved
                        .rsplit(['.', '/'])
                        .next()
                        .unwrap_or(resolved.as_str())
                        .trim_end_matches('_')
                        .to_ascii_lowercase();
                    short == cls_name.to_ascii_lowercase()
                        || short.strip_suffix("_c").unwrap_or(&short) == cls_stem
                })
        });
        let world_id = match existing {
            Some(id) => id,
            None => world.spawn_actor(cls_name, [0.0; 6]),
        };
        if gameplay.bp_host.world_to_vm.contains_key(&world_id) {
            continue;
        }
        let vm_id = gameplay
            .bp_host
            .memory
            .spawn_object(format!("{cls_name}_{}", world_id.index), cls_name);
        gameplay.bp_host.vm_to_world.insert(vm_id, world_id);
        gameplay.bp_host.world_to_vm.insert(world_id, vm_id);
        gameplay
            .bp_singleton_packages
            .insert(cls_name.to_ascii_lowercase(), vpath.clone());
        if !gameplay.bp_singletons.iter().any(|(wid, _, _)| *wid == world_id) {
            gameplay
                .bp_singletons
                .push((world_id, vm_id, cls_name.clone()));
        }
    }

    // Bind every remaining live world actor whose class loaded (mod structures,
    // dinos, buffs, items and base actors alike) to a VM object, and register the
    // ones whose class chain implements a lifecycle/tick event with the existing
    // `run_bp_singleton_boot` / `tick_bp_singletons_live` drivers. This is what makes
    // mod actors execute `ReceiveBeginPlay` at boot and `ReceiveTick` per tick.
    let mut bound_actors = 0usize;
    let mut lifecycle_cache: HashMap<String, bool> = HashMap::new();
    let live_ids: Vec<ark_world::ObjectId> = world
        .objects()
        .iter_ids()
        .filter(|&id| world.objects().is_alive(id))
        .collect();
    for world_id in live_ids {
        if gameplay.bp_host.world_to_vm.contains_key(&world_id) {
            continue;
        }
        let Some(cls_ref) = world.objects().class_of(world_id) else {
            continue;
        };
        let resolved = world.names().resolve(cls_ref);
        let short = resolved
            .rsplit(['.', '/'])
            .next()
            .unwrap_or(resolved.as_str())
            .trim_end_matches('_')
            .to_string();
        let Some((canonical, vpath)) = loaded_class_packages.get(&short.to_ascii_lowercase()) else {
            continue;
        };
        let canonical = canonical.clone();
        let vpath = vpath.clone();
        let vm_id = gameplay
            .bp_host
            .memory
            .spawn_object(format!("{canonical}_{}", world_id.index), &canonical);
        gameplay.bp_host.vm_to_world.insert(vm_id, world_id);
        gameplay.bp_host.world_to_vm.insert(world_id, vm_id);
        gameplay
            .bp_singleton_packages
            .entry(canonical.to_ascii_lowercase())
            .or_insert(vpath);
        bound_actors += 1;
        let has_lifecycle = *lifecycle_cache.entry(canonical.to_ascii_lowercase()).or_insert_with(|| {
            crate::gameplay_world::find_bp_class_function(
                &gameplay.bp_host,
                &canonical,
                &["receivebeginplay", "beginplay", "bpserverinitialize"],
            )
            .is_some()
                || crate::gameplay_world::find_bp_class_function(
                    &gameplay.bp_host,
                    &canonical,
                    &["receivetick"],
                )
                .is_some()
        });
        if has_lifecycle && !gameplay.bp_singletons.iter().any(|(wid, _, _)| *wid == world_id) {
            gameplay
                .bp_singletons
                .push((world_id, vm_id, canonical));
        }
    }

    // Execute boot-time lifecycle events (`ReceiveBeginPlay` / `BeginPlay` / `BPServerInitialize`)
    // on all registered mod world singletons with `ArkNativeHost` live context.
    gameplay.run_bp_singleton_boot(world, physics, mod_runtime);

    // Evaluate static thunk coverage against `ark-bp-thunks` (608 native thunks + Kismet builtins)
    // and surface only truly unimplemented `/Script/*` thunks into `ark-server-diag/v1`.
    let report = census.finish(census_started);
    let cov = evaluate_census_coverage(&report, 64);
    let mut static_missing_thunks = 0usize;
    for t in &report.thunks {
        let cls_hint = (!t.class_name.is_empty()).then_some(t.class_name.as_str());
        let fn_key = t.function_name.to_ascii_lowercase();
        if !is_supported_thunk(cls_hint, &t.function_name)
            && !gameplay.bp_host.memory.custom_natives.contains_key(&fn_key)
        {
            static_missing_thunks += 1;
            diag.record_unhandled(
                UnhandledKind::Thunk,
                t.full_path.clone(),
                t.call_sites,
                t.sample_packages.first().cloned(),
                Some("bind_bpvm:missing_thunk".into()),
                Severity::Warn,
            );
        }
    }

    // Surface any runtime missing-thunk telemetry captured during singleton boot execution.
    for rec in gameplay.bp_host.missing_thunks().ranked() {
        let ctx = if rec.sample_callers.is_empty() {
            Some("runtime:missing_thunk".into())
        } else {
            Some(format!("missing_thunk callers={}", rec.sample_callers.join(",")))
        };
        diag.record_unhandled(
            UnhandledKind::Thunk,
            rec.symbol,
            rec.count,
            rec.sample_packages.first().cloned(),
            ctx,
            Severity::Warn,
        );
    }
    gameplay.bp_host.clear_missing_thunks();

    BpBindStats {
        classes_loaded,
        functions_loaded,
        pkgs_loaded,
        bound_actors,
        static_missing_thunks,
        static_covered_pct: cov.covered_percent(),
    }
}

pub(super) fn normalize_bp_vpath(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_obj = trimmed.split('.').next().unwrap_or(trimmed);
    if without_obj.to_ascii_lowercase().ends_with(".uasset")
        || without_obj.to_ascii_lowercase().ends_with(".umap")
    {
        without_obj.to_string()
    } else {
        format!("{without_obj}.uasset")
    }
}

/// Extracts `/Game/...` package paths referenced by cross-package Blueprint function calls,
/// Blueprint function libraries, user structs, and class `super_index` parents (without pulling
/// unrelated data-table `BlueprintGeneratedClass` asset references like dino spawn lists).
pub(super) fn extract_bp_dependency_packages(pkg: &Package) -> Vec<String> {
    let mut out = Vec::new();
    let resolve_root_pkg = |mut cur: i32| -> Option<String> {
        let mut depth = 0usize;
        while cur < 0 && depth < 16 {
            depth += 1;
            let idx = (-cur - 1) as usize;
            let parent = pkg.imports.get(idx)?;
            if parent.outer == 0 {
                let pkg_path = pkg.name(parent.object_name);
                if pkg_path.starts_with("/Game/") && !is_non_script_asset_path(&pkg_path) {
                    return Some(pkg_path);
                }
                return None;
            }
            cur = parent.outer;
        }
        None
    };

    // 1. Cross-package called functions, function libraries, and user-defined structs.
    for imp in &pkg.imports {
        let cls = pkg.name(imp.class_name);
        let is_callable_or_struct = cls.eq_ignore_ascii_case("Function")
            || cls.eq_ignore_ascii_case("UserDefinedStruct")
            || cls.eq_ignore_ascii_case("BlueprintFunctionLibrary");
        if is_callable_or_struct
            && let Some(p) = resolve_root_pkg(imp.outer)
        {
            out.push(p);
        }
    }

    // 2. Super-class inheritance parents for exported Blueprint classes.
    for exp in &pkg.exports {
        if exp.super_index < 0
            && let Some(p) = resolve_root_pkg(exp.super_index)
        {
            out.push(p);
        }
    }
    out
}

pub(super) fn is_non_script_asset_path(vpath: &str) -> bool {
    let lower = vpath.to_ascii_lowercase();
    const SKIP_DIRS: &[&str] = &[
        "materials",
        "textures",
        "meshes",
        "animations",
        "audio",
        "sounds",
        "icons",
        "particles",
        "effects",
        "fx",
    ];
    SKIP_DIRS
        .iter()
        .any(|d| crate::cdo_compiler::name_has_token(&lower, d))
}


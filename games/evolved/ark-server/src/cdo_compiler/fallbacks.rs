use super::*;

// ---------- shared name-token helpers (replace string-literal `.contains("...")` heuristics) ----------

pub use ark_package::class_names::{name_tokens, name_has_token, name_has_exact_token, name_has_any_token};

pub fn stem_has_token(class_name: &str, needle: &str) -> bool {
    name_has_token(&class_stem(class_name), needle)
}

pub fn stem_has_any_token(class_name: &str, needles: &[&str]) -> bool {
    let stem = class_stem(class_name);
    needles.iter().any(|n| name_has_token(&stem, n))
}

/// True for dino/character Blueprint names (`Rex_Character_BP_C`, `Coel_Character_BP_C`, ...).
pub fn is_dino_like_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(&stem, &["dino_character", "character_bp"])
        || (name_has_exact_token(&stem, "character")
            && !name_has_any_token(&stem, &["buff", "weap", "proj", "status"]))
}

/// True for `DinoCharacterStatusComponent*` / `PrimalCharacterStatusComponent*` classes.
pub fn is_status_component_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_tokens(&stem).iter().any(|t| {
        t.starts_with("characterstatus")
            || t.starts_with("dinocharacterstatus")
            || t.starts_with("primalcharacterstatus")
            || t == "statuscomponent"
    }) || name_has_token(&stem, "characterstatus")
}

/// Container spoilage preset from the container/structure class name.
pub fn container_spoil_preset(class_name: &str) -> ContainerSpoilPreset {
    let stem = class_stem(class_name);
    if name_has_any_token(&stem, &["fridge", "refrigerator"]) {
        ContainerSpoilPreset::Refrigerator
    } else if name_has_token(&stem, "preserving") {
        ContainerSpoilPreset::PreservingBin
    } else if name_has_token(&stem, "dino") {
        ContainerSpoilPreset::TamedDino
    } else {
        ContainerSpoilPreset::PlayerOrGround
    }
}

/// True for classes that are cooked structures (excludes items, engrams and transient crates).
pub fn is_structure_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    if name_has_any_token(
        &stem,
        &[
            "primalitem",
            "engramentry",
            "primalinventory",
            "inventorycomponent",
            "statuscomponent",
        ],
    ) {
        return false;
    }
    if is_transient_crate_or_bee_class(class_name) {
        return false;
    }
    if name_has_token(&stem, "structure") {
        return true;
    }
    matches!(
        CompiledStructureCdo::fallback(class_name).kind,
        StructureClassKind::Foundation
            | StructureClassKind::Wall
            | StructureClassKind::Ceiling
            | StructureClassKind::Pillar
            | StructureClassKind::Door
            | StructureClassKind::Bed
            | StructureClassKind::Turret
            | StructureClassKind::ItemContainer
            | StructureClassKind::CropPlot
            | StructureClassKind::WaterPipe
            | StructureClassKind::ElectricalGenerator
            | StructureClassKind::ElectricalOutlet
            | StructureClassKind::ElectricalCable
            | StructureClassKind::Sign
            | StructureClassKind::Ladder
            | StructureClassKind::Trap
            | StructureClassKind::CraftingStation
    )
}

/// Transient supply/artifact/orbital crates and wild bee hives/queens never hydrate as
/// permanent structures.
pub fn is_transient_crate_or_bee_class(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(&stem, &["supplycrate", "artifactcrate", "orbitalcrate", "beehive"])
        || name_has_token(&stem, "bee_queen")
        || (name_has_exact_token(&stem, "bee") && name_has_any_token(&stem, &["hive", "queen"]))
}

/// `PrimalInventory*` component/structure-name check used for container hydration.
pub fn is_inventory_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_token(&stem, "primalinventory")
        && name_has_any_token(&stem, &["player", "bp", "container", "dino", "saddle"])
}

/// True for `PrimalItem*` / `EngramEntry*` actors.
pub fn is_item_like_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(&stem, &["primalitem", "engramentry"])
}

/// True for `PlayerPawn*` actor classes.
pub fn is_player_pawn_class_name(class_name: &str) -> bool {
    name_has_token(&class_stem(class_name), "playerpawn")
}

/// True for dino classes considered rideable by the tame/steed helper.
pub fn is_rideable_species_class_name(class_name: &str) -> bool {
    let stem = class_stem(class_name);
    name_has_any_token(
        &stem,
        &[
            "para", "parasaur", "trike", "triceratops", "raptor", "stego", "stegosaurus", "phiomia", "carbonemys",
            "turtle", "ptero", "pteranodon", "carno", "carnotaurus", "rex", "tyrannosaurus", "ankylo", "ankylosaurus",
            "bronto", "brontosaurus", "mammoth", "sabertooth", "direwolf", "spino", "baryonyx", "therizino", "megalodon",
            "mosasaur", "plesiosaur", "argentavis", "quetz", "dodo", "dilophosaur", "dilo", "allo", "allosaurus",
            "pachyrhino", "moschops", "iguanodon", "gallimimus", "beelzebufo", "pulmono", "scorpion", "kairuku",
        ],
    )
}

/// Fallback `WeaponDef` for a class name using exact word tokens (no substring scans).
pub fn weapon_def_for_item_class(class_name: &str) -> Option<WeaponDef> {
    let stem = class_stem(class_name);
    if name_has_any_token(&stem, &["simplepistol", "pistol"]) && !name_has_token(&stem, "flare") {
        Some(WeaponDef::simple_pistol())
    } else if name_has_token(&stem, "longneck") {
        Some(WeaponDef::longneck_rifle())
    } else if name_has_any_token(&stem, &["sniper", "fabricatedrifle"]) {
        Some(WeaponDef::fabricated_sniper())
    } else if name_has_token(&stem, "shotgun") {
        Some(WeaponDef::pump_shotgun())
    } else if name_has_token(&stem, "compoundbow") {
        Some(WeaponDef::compound_bow())
    } else if name_has_token(&stem, "crossbow") {
        Some(WeaponDef::crossbow())
    } else if name_has_token(&stem, "bow") {
        Some(WeaponDef::bow())
    } else if name_has_token(&stem, "grappling") {
        Some(WeaponDef::grappling_hook())
    } else if name_has_token(&stem, "rocketlauncher") {
        Some(WeaponDef::rocket_launcher())
    } else if name_has_token(&stem, "grenade") {
        Some(WeaponDef::frag_grenade())
    } else if name_has_any_token(&stem, &["c4", "charge"]) {
        Some(WeaponDef::c4_charge())
    } else if name_has_token(&stem, "bola") {
        Some(WeaponDef::bola())
    } else if name_has_token(&stem, "pike") {
        Some(WeaponDef::pike())
    } else if name_has_token(&stem, "sword") {
        Some(WeaponDef::metal_sword())
    } else if name_has_token(&stem, "club") {
        Some(WeaponDef::club())
    } else if name_has_token(&stem, "hatchet") {
        Some(WeaponDef::metal_hatchet())
    } else if name_has_token(&stem, "pick") {
        Some(WeaponDef::stone_pick())
    } else {
        None
    }
}

/// Fallback species status defaults (exact stem lookup; headless tests without content).
pub fn fallback_species_status_defaults(class_name: &str) -> StatusSpeciesDefaults {
    let stem = class_stem(class_name);
    if name_has_any_token(&stem, &["human", "playerpawn"]) {
        StatusSpeciesDefaults::human_player()
    } else if name_has_token(&stem, "kairuku") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 220.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 600.0;
        d
    } else if name_has_token(&stem, "para") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 600.0;
        d.base_max_values[ark_gameplay::status::Stat::Torpidity.index()] = 150.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 1000.0;
        d
    } else if name_has_token(&stem, "dodo") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 250.0;
        d.base_max_values[ark_gameplay::status::Stat::Torpidity.index()] = 30.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 400.0;
        d
    } else if name_has_token(&stem, "trike") {
        let mut d = StatusSpeciesDefaults::rex();
        d.base_max_values[ark_gameplay::status::Stat::Health.index()] = 500.0;
        d.base_max_values[ark_gameplay::status::Stat::Torpidity.index()] = 250.0;
        d.base_max_values[ark_gameplay::status::Stat::Food.index()] = 1500.0;
        d
    } else {
        StatusSpeciesDefaults::rex()
    }
}

/// Fallback species classification (exact token tables; preserves headless parity tests).
pub fn fallback_species_profile(class_name: &str) -> DinoClassificationProfile {
    let stem = class_stem(class_name);
    // Aquatic carnivores.
    if name_has_any_token(
        &stem,
        &["megalodon", "mosasaur", "plesiosaur", "anglerfish", "piranha", "prehistoricshark", "shark"],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: DinoHabitat::Aquatic,
        };
    }
    // Aquatic passive.
    if name_has_any_token(
        &stem,
        &[
            "coel", "salmon", "trilobite", "euryp", "leedsichthys", "cnidaria", "jellyfish", "dunkleosteus", "ichthyo",
            "mantis_shrimp", "mantisshrimp",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Passive,
            habitat: DinoHabitat::Aquatic,
        };
    }
    if name_has_any_token(&stem, &["basilosaurus", "titanoboa"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::HerbivoreDefensive,
            habitat: DinoHabitat::Aquatic,
        };
    }
    // Amphibious.
    if name_has_any_token(&stem, &["spino", "baryonyx", "sarco", "kapro", "deinosuchus", "carcharodontosaurus"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: DinoHabitat::Amphibious,
        };
    }
    if name_has_any_token(&stem, &["beelzebufo", "diplocaulus", "salamander"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Passive,
            habitat: DinoHabitat::Amphibious,
        };
    }
    // Flyers.
    let flyer_habitat = DinoHabitat::Flyer {
        min_alt_cm: ark_ai::dino_ai::DEFAULT_FLYER_MIN_ALT_CM,
        max_alt_cm: ark_ai::dino_ai::DEFAULT_FLYER_MAX_ALT_CM,
    };
    if name_has_any_token(&stem, &["wyvern", "griffin", "phoenix"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: flyer_habitat,
        };
    }
    if name_has_any_token(&stem, &["argentavis", "dimorphodon"]) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::HerbivoreDefensive,
            habitat: flyer_habitat,
        };
    }
    if name_has_any_token(
        &stem,
        &[
            "ptero", "pteranodon", "quetzal", "tapejara", "pelagornis", "tropeognathus", "ichthyornis", "hesperornis",
            "dragonfly", "flyingant", "moth",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Passive,
            habitat: flyer_habitat,
        };
    }
    // Land carnivores.
    if name_has_any_token(
        &stem,
        &[
            "rex", "tyrannosaurus", "carno", "raptor", "allo", "abelisaurus", "yuty", "yutyrannus", "troodon",
            "deinonychus", "compy", "compsognathus", "dilo", "dilophosaurus", "terror", "phorusrhacos", "thylacoleo",
            "sabertooth", "direwolf", "hyenadon", "hyaenodon", "microraptor", "ceratosaurus", "concavenator",
            "megalosaurus", "shadowmane", "andrewsarchus", "fenrir", "giganotosaurus", "carcha",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::Carnivore,
            habitat: DinoHabitat::Land,
        };
    }
    // Defensive herbivores / omnivores.
    if name_has_any_token(
        &stem,
        &[
            "trike", "triceratops", "pachyrhino", "stego", "stegosaurus", "bronto", "brontosaurus", "sauropod", "ankylo",
            "ankylosaurus", "pachycephalosaurus", "rhino", "mammoth", "therizino", "direbear", "bear", "deinotherium",
            "castoroides", "moschops",
        ],
    ) {
        return DinoClassificationProfile {
            temperament: DinoTemperament::HerbivoreDefensive,
            habitat: DinoHabitat::Land,
        };
    }
    // Fleeing herbivores / small passives.
    if name_has_any_token(
        &stem,
        &[
            "dodo", "para", "parasaur", "phiomia", "pegomastax", "lystro", "mesopithecus", "ovis", "sheep", "kairuku",
            "giganto", "procoptodon", "purlovia", "carbonemys", "turtle", "ant", "flying_ant", "titanomyrma", "bee",
            "bunny", "rabbit",
        ],
    ) {
        let temperament = if name_has_any_token(&stem, &["carbonemys", "turtle", "bee"]) {
            DinoTemperament::Passive
        } else {
            DinoTemperament::HerbivoreFlee
        };
        return DinoClassificationProfile {
            temperament,
            habitat: DinoHabitat::Land,
        };
    }
    DinoClassificationProfile {
        temperament: DinoTemperament::Passive,
        habitat: DinoHabitat::Land,
    }
}

/// Minimal species profile returned by [`fallback_species_profile`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoClassificationProfile {
    pub temperament: DinoTemperament,
    pub habitat: DinoHabitat,
}

pub(super) fn fallback_species_melee_damage(stem: &str) -> f32 {
    if name_has_token(stem, "rex") {
        60.0
    } else if name_has_token(stem, "dodo") {
        5.0
    } else if name_has_token(stem, "trike") {
        24.0
    } else if name_has_token(stem, "raptor") {
        15.0
    } else {
        0.0
    }
}

/// Exact class-stem fallback classification for foliage-harvest mesh paths.
pub fn harvest_mesh_word_kind(mesh_path: &str) -> HarvestMeshKind {
    let leaf = mesh_path.rsplit('/').next().unwrap_or(mesh_path);
    let stem = leaf.strip_suffix(".uasset").unwrap_or(leaf);
    if name_has_any_token(
        stem,
        &["crystal", "obsidian", "metalrock", "metal_rock", "ore", "richmetal", "oilrock", "oilnode", "silica"],
    ) {
        return HarvestMeshKind::OreRock;
    }
    if name_has_any_token(
        stem,
        &[
            "rock", "boulder", "stonechunk", "bigstone", "pebble", "stone", "cliffrock", "riverrock", "smallrock",
            "medrock", "rocksm",
        ],
    ) {
        return HarvestMeshKind::Rock;
    }
    if name_has_any_token(
        stem,
        &[
            "tree", "palm", "redwood", "driftwood", "mangrove", "stump", "trunk", "bamboo", "cypress", "pine",
            "sequoia", "bananatree", "log", "fallenlog", "trunklanded",
        ],
    ) {
        return HarvestMeshKind::Tree;
    }
    if name_has_any_token(
        stem,
        &[
            "bush", "fern", "berry", "bramble", "shrub", "plant", "bananaplant", "zamia", "thimbleberry", "cattail",
            "rhododendron", "foliage", "undergrowth", "weed", "palmfrond",
        ],
    ) {
        return HarvestMeshKind::Bush;
    }
    HarvestMeshKind::None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarvestMeshKind {
    Tree,
    Rock,
    OreRock,
    Bush,
    None,
}

pub(super) fn fallback_consumable(stem: &str) -> (f32, [f32; 12], bool) {
    let mut deltas = [0.0f32; 12];
    // Exact class-stem fallback values (mirrors cooked CDOs for headless tests).
    match stem {
        "primalitemconsumable_berry_amarberry" | "primalitemconsumable_berry_berry_amarberry" => {
            deltas[4] = 1.5;
            deltas[5] = 0.5;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_azulberry" => {
            deltas[4] = 1.5;
            deltas[5] = 0.5;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_mejoberry" => {
            deltas[4] = 2.5;
            deltas[5] = 1.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_narcoberry" => {
            deltas[4] = 4.0;
            deltas[2] = 8.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_stimberry" => {
            deltas[4] = 1.5;
            deltas[2] = -10.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_berry_tintoberry" => {
            deltas[4] = 1.5;
            deltas[5] = 0.5;
            (600.0, deltas, true)
        }
        "primalitemconsumable_rawmeat" => {
            deltas[4] = 10.0;
            (600.0, deltas, true)
        }
        "primalitemconsumable_cookedmeat" => {
            deltas[4] = 20.0;
            deltas[0] = 5.0;
            (1200.0, deltas, true)
        }
        "primalitemconsumable_waterskincraftable" => {
            deltas[5] = 100.0;
            (0.0, deltas, true)
        }
        "primalitemconsumable_stimulant" => {
            deltas[2] = -40.0;
            (0.0, deltas, true)
        }
        "primalitemconsumable_healsoup" => {
            deltas[0] = 40.0;
            (7200.0, deltas, true)
        }
        _ => (0.0, deltas, false),
    }
}

pub(super) fn fallback_item_type(stem: &str) -> Option<u8> {
    if name_has_token(stem, "structure") {
        Some(4)
    } else if name_has_any_token(stem, &["weapon", "tool", "torch"]) {
        Some(2)
    } else if name_has_token(stem, "ammo") {
        Some(3)
    } else if name_has_token(stem, "resource") {
        Some(5)
    } else if name_has_any_token(stem, &["armor", "saddle", "shield"]) {
        Some(1)
    } else if name_has_token(stem, "consumable") {
        Some(0)
    } else {
        None
    }
}

pub(super) fn fallback_structure_to_build(stem: &str) -> Option<(String, String)> {
    let world = match stem {
        "primalitemstructure_campfire" => "Campfire_C",
        "primalitemstructure_thatchfloor" => "Thatch_Floor_C",
        "primalitemstructure_thatchwall" => "Thatch_Wall_C",
        "primalitemstructure_woodfloor" => "Floor_Wood_SM_New_C",
        "primalitemstructure_storagebox_small" => "StorageBox_Small_C",
        "primalitemstructure_bed_simple" => "SimpleBed_C",
        "primalitemstructure_standingtorch" => "StandingTorch_C",
        _ => return None,
    };
    Some((String::new(), world.to_string()))
}

pub(super) fn fallback_weapon_template(stem: &str) -> Option<(String, String)> {
    match stem {
        "primalitem_weaponstonepick" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStonePick".to_string(),
            "WeapStonePick_C".to_string(),
        )),
        "primalitem_weaponmetalpick" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMetalPick".to_string(),
            "WeapMetalPick_C".to_string(),
        )),
        "primalitem_weaponstonehatchet" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapStoneHatchet".to_string(),
            "WeapStoneHatchet_C".to_string(),
        )),
        "primalitem_weaponmetalhatchet" => Some((
            "/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMetalHatchet".to_string(),
            "WeapMetalHatchet_C".to_string(),
        )),
        _ => None,
    }
}

pub(super) fn fallback_weapon_numbers(stem: &str) -> (Option<f32>, Option<f32>) {
    let melee = if name_has_token(stem, "chainsaw") {
        8.0
    } else if name_has_token(stem, "metalpick") {
        32.0
    } else if name_has_token(stem, "stonepick") {
        16.0
    } else if name_has_token(stem, "metalhatchet") {
        40.0
    } else if name_has_token(stem, "stonehatchet") {
        20.0
    } else if name_has_token(stem, "pike") {
        50.0
    } else if name_has_token(stem, "spear") {
        30.0
    } else {
        8.0
    };
    // Preserve the legacy headless harvest multipliers as exact stem lookups.
    let mult = if name_has_token(stem, "chainsaw") {
        3.5
    } else if name_has_token(stem, "metalpick") {
        3.0
    } else if name_has_token(stem, "metalhatchet") {
        2.5
    } else if name_has_token(stem, "stonepick") {
        2.0
    } else if name_has_token(stem, "stonehatchet") {
        1.6
    } else if name_has_any_token(stem, &["pike", "spear"]) {
        1.2
    } else {
        1.0
    };
    (Some(mult), Some(melee))
}

/// Free fallback harvest efficiency preserving the legacy table without content.
pub fn fallback_harvest_tool_efficiency(equipped_class: Option<&str>) -> f32 {
    match equipped_class.filter(|c| !c.trim().is_empty()) {
        Some(class) => CompiledItemCdo::fallback(class).harvest_efficiency(),
        None => 1.0,
    }
}


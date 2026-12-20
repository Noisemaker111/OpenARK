use super::*;

/// Configuration for one dino species/archetype (mirrors `APrimalDinoAIController` `0x14058e310` defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct DinoAiConfig {
    pub temperament: DinoTemperament,
    /// `Passive` wild dinos flee when damaged only when this is set; they never retaliate.
    pub flee_on_damage: bool,
    /// Species identifier used for pack/neighbor call-for-help & `NumAlliesToAttack` matching.
    pub species_tag: u32,
    /// Additional species tags notified by `AddToAggro` (`AggroNotifyNeighborsClasses`).
    pub notify_neighbor_species: Vec<u32>,
    pub habitat: DinoHabitat,
    pub capsule_half_height_cm: f32,
    pub capsule_radius_cm: f32,
    pub max_health: f32,
    pub max_torpor: f32,
    pub torpor_drain_per_s: f32,
    pub can_be_torpid: bool,
    pub move_speed_cm_s: f32,
    pub sprint_multiplier: f32,
    pub attack_range_cm: f32,
    pub attack_destination_offset_cm: f32,
    pub attack_interval_s: f32,
    pub attack_damage: f32,
    pub wander_radius_cm: f32,
    pub wander_fixed_distance_cm: f32,
    pub wander_random_distance_cm: f32,
    pub wander_wait_s: f32,
    pub flee_distance_cm: f32,
    pub flee_time_limit_s: f32,
    /// Stock `ForcedFleeDuration` (`12.0 s` in `ShouldForceFlee` `0x1405c9d80`).
    pub forced_flee_duration_s: f32,
    /// Stock early-stop threshold during forced flee (`4.6 s` in `ShouldForceFlee` `0x1405c9d80`).
    pub min_forced_flee_before_early_stop_s: f32,
    pub disable_force_flee: bool,
    /// Health fraction (`0.0..1.0`) below which even carnivores flee (`ForceFleeUnderHealthPercentage`).
    pub force_flee_health_pct: f32,
    /// Torpor fraction (`0.0..1.0`) strictly above which wild dinos flee (`PercentageTorporForFleeing`).
    pub flee_torpor_pct: f32,
    /// Wild attack-interval timeout (`MinAttackIntervalForFleeing = 70.0 s`).
    pub min_attack_interval_for_fleeing_s: f32,
    /// Wild pack-courage ally minimum (`NumAlliesToAttack`; `0` disables).
    pub num_allies_to_attack: u32,
    /// Wild stuck-in-combat check interval (`MinLocChangeIntervalForFleeing = 5.0 s`).
    pub min_loc_change_interval_for_fleeing_s: f32,
    /// Wild stuck-in-combat minimum 2D displacement (`6.0 cm`).
    pub min_loc_change_dist_for_fleeing_cm: f32,
    pub follow_stopping_distance_cm: f32,
    pub tamed_max_follow_distance_cm: f32,
    pub natural_targeting_range_cm: f32,
    pub tamed_targeting_range_cm: f32,
    /// Wild walking dino upward Z targeting cap (`WildAboveDeltaZTargetingRange = 2000.0`).
    pub wild_above_delta_z_range_cm: f32,
    /// Wild walking dino downward Z targeting cap (`WildBelowDeltaZTargetingRange = 1250.0`).
    pub wild_below_delta_z_range_cm: f32,
    /// Land dino vs flying target delta-Z cap (`LandDinoMaxFlyerTargetDeltaZ = 200.0`).
    pub land_dino_max_flyer_target_delta_z_cm: f32,
    /// Strict aquatic dino flag (`bDieIfLeftWater` in `GetTargetingDesire`).
    pub die_if_left_water: bool,
    pub allow_unsubmerged_targets: bool,
    pub die_if_left_water_unsubmerged_timeout_s: f32,
    /// Wild deep-sea Z ceiling (`NaturalMaxDepthZ`).
    pub natural_max_depth_z: Option<f32>,
    pub only_target_conscious: bool,
    pub use_improved_aggro_falloff: bool,
    /// Stock `AggroEntries` parameters (`APrimalDinoAIController` `0x14058e310`).
    pub min_aggro_value: f32,
    pub aggro_to_add_upon_removing_target: f32,
    pub aggro_to_add_upon_acquiring_target: f32,
    pub aggro_factor_decrease_speed: f32,
    pub aggro_factor_decrease_grace_period_s: f64,
    pub aggro_factor_damage_pct_multiplier: f32,
    pub aggro_notify_neighbors_multiplier: f32,
    pub aggro_notify_neighbors_range_cm: f32,
    pub aggro_notify_neighbors_range_falloff: f32,
    pub mate_boost_aggro_notify_neighbors_multiplier: f32,
    pub damaged_force_aggro_interval_s: f64,
    /// Per-actor stasis range multiplier (`AActor::GetNetStasisAndRangeMultiplier` `0x142476df0`).
    pub net_stasis_range_multiplier: f32,
    pub perception: PerceptionConfig,
}

impl DinoAiConfig {
    pub fn carnivore_default() -> Self {
        Self {
            temperament: DinoTemperament::Carnivore,
            flee_on_damage: false,
            species_tag: 1,
            notify_neighbor_species: Vec::new(),
            habitat: DinoHabitat::Land,
            capsule_half_height_cm: 88.0,
            capsule_radius_cm: 50.0,
            max_health: 400.0,
            max_torpor: 200.0,
            torpor_drain_per_s: 2.0,
            can_be_torpid: true,
            move_speed_cm_s: 380.0,
            sprint_multiplier: 1.5,
            attack_range_cm: 220.0,
            attack_destination_offset_cm: DEFAULT_ATTACK_DESTINATION_OFFSET_CM,
            attack_interval_s: 1.0,
            attack_damage: 35.0,
            wander_radius_cm: 1200.0,
            wander_fixed_distance_cm: DEFAULT_WANDER_FIXED_DISTANCE_CM,
            wander_random_distance_cm: DEFAULT_WANDER_RANDOM_DISTANCE_CM,
            wander_wait_s: 2.0,
            flee_distance_cm: 1800.0,
            flee_time_limit_s: 8.0,
            forced_flee_duration_s: 12.0,
            min_forced_flee_before_early_stop_s: 4.6,
            disable_force_flee: false,
            force_flee_health_pct: 0.0,
            flee_torpor_pct: 0.75,
            min_attack_interval_for_fleeing_s: 70.0,
            num_allies_to_attack: 0,
            min_loc_change_interval_for_fleeing_s: 5.0,
            min_loc_change_dist_for_fleeing_cm: 6.0,
            follow_stopping_distance_cm: DEFAULT_FOLLOW_STOPPING_DISTANCE_CM,
            tamed_max_follow_distance_cm: DEFAULT_TAMED_MAX_FOLLOW_DISTANCE_CM,
            natural_targeting_range_cm: DEFAULT_NATURAL_TARGETING_RANGE_CM,
            tamed_targeting_range_cm: DEFAULT_TAMED_TARGETING_RANGE_CM,
            wild_above_delta_z_range_cm: 2000.0,
            wild_below_delta_z_range_cm: 1250.0,
            land_dino_max_flyer_target_delta_z_cm: 200.0,
            die_if_left_water: false,
            allow_unsubmerged_targets: false,
            die_if_left_water_unsubmerged_timeout_s: 1.5,
            natural_max_depth_z: None,
            only_target_conscious: true,
            use_improved_aggro_falloff: true,
            min_aggro_value: -1.0,
            aggro_to_add_upon_removing_target: -0.15,
            aggro_to_add_upon_acquiring_target: 0.17,
            aggro_factor_decrease_speed: 0.1,
            aggro_factor_decrease_grace_period_s: 9.0,
            aggro_factor_damage_pct_multiplier: 3.0,
            aggro_notify_neighbors_multiplier: 0.5,
            aggro_notify_neighbors_range_cm: 3500.0,
            aggro_notify_neighbors_range_falloff: 1.0,
            mate_boost_aggro_notify_neighbors_multiplier: 1.45,
            damaged_force_aggro_interval_s: 0.0,
            net_stasis_range_multiplier: 1.0,
            perception: PerceptionConfig::default(),
        }
    }

    pub fn herbivore_flee_default() -> Self {
        Self {
            temperament: DinoTemperament::Flee,
            flee_on_damage: true,
            species_tag: 2,
            max_health: 220.0,
            max_torpor: 150.0,
            torpor_drain_per_s: 1.8,
            move_speed_cm_s: 320.0,
            sprint_multiplier: 1.6,
            attack_range_cm: 160.0,
            attack_interval_s: 1.2,
            attack_damage: 12.0,
            wander_radius_cm: 1000.0,
            wander_wait_s: 2.5,
            flee_distance_cm: 2200.0,
            flee_time_limit_s: 10.0,
            force_flee_health_pct: 1.0,
            flee_torpor_pct: 0.5,
            ..Self::carnivore_default()
        }
    }

    /// Peaceful land creature: never aggros on sight; flees only when damaged (`flee_on_damage`).
    pub fn passive_land_default() -> Self {
        Self {
            temperament: DinoTemperament::Passive,
            flee_on_damage: true,
            force_flee_health_pct: 1.0,
            ..Self::herbivore_flee_default()
        }
    }

    /// Peaceful aquatic creature (Coelacanth, Sabertooth Salmon, Trilobite, ...): never targets
    /// players and stays strictly below `surface_z - min_depth_cm` in every movement mode.
    pub fn passive_water_default(surface_z: f32) -> Self {
        Self {
            temperament: DinoTemperament::Passive,
            flee_on_damage: true,
            habitat: DinoHabitat::Water { surface_z, min_depth_cm: DEFAULT_WATER_MIN_DEPTH_CM },
            die_if_left_water: true,
            force_flee_health_pct: 1.0,
            ..Self::herbivore_flee_default()
        }
    }

    /// Aquatic carnivore (Piranha, Megalodon, ...): hunts underwater prey but must break off
    /// at the surface instead of chasing onto land.
    pub fn carnivore_water_default(surface_z: f32) -> Self {
        Self {
            habitat: DinoHabitat::Water { surface_z, min_depth_cm: DEFAULT_WATER_MIN_DEPTH_CM },
            die_if_left_water: true,
            ..Self::carnivore_default()
        }
    }

    /// Defensive land creature (Trike, Stego, Bronto, ... and the unknown-species default):
    /// ignores everything until damaged, then retaliates against the attacker.
    pub fn neutral_land_default() -> Self {
        Self { temperament: DinoTemperament::Neutral, ..Self::carnivore_default() }
    }

    /// Non-hostile flyer bounded to `[min_alt_cm, max_alt_cm]` (passive, flees on damage).
    pub fn flyer_passive_default() -> Self {
        Self {
            temperament: DinoTemperament::Passive,
            flee_on_damage: true,
            habitat: DinoHabitat::Flyer {
                min_alt_cm: DEFAULT_FLYER_MIN_ALT_CM,
                max_alt_cm: DEFAULT_FLYER_MAX_ALT_CM,
            },
            force_flee_health_pct: 1.0,
            ..Self::herbivore_flee_default()
        }
    }

    /// Hostile flyer bounded to `[min_alt_cm, max_alt_cm]` (aggros on sight like a carnivore).
    pub fn flyer_carnivore_default() -> Self {
        Self {
            habitat: DinoHabitat::Flyer {
                min_alt_cm: DEFAULT_FLYER_MIN_ALT_CM,
                max_alt_cm: DEFAULT_FLYER_MAX_ALT_CM,
            },
            ..Self::carnivore_default()
        }
    }

    /// Fallback species classifier for known stock ARK class-name families.
    ///
    /// Matching is case-insensitive substring on `class_name` (e.g.
    /// `Coel_Character_BP_Ocean_C`). Groups are checked in an order that resolves substring
    /// collisions (`Salmon` before `Saber`, `Paracer` before `Para`, `Pachyrhino` before
    /// `Rhino`, `Mammoth` before `Moth`, `Ichthyornis` before `Ichthy`, `Megalania` before
    /// `Mega`). **Unknown classes default to `Neutral` land** — never `Carnivore` — so no
    /// unknown or modded passive creature ever turns into an unprovoked predator.
    pub fn for_species_class(class_name: &str, surface_z: f32) -> Self {
        let c = class_name.to_ascii_lowercase();
        let has = |token: &str| c.contains(token);
        let any = |tokens: &[&str]| tokens.iter().any(|t| c.contains(t));

        // Specific exceptions whose substrings would otherwise hit a wrong family.
        if has("ichthyornis") {
            return Self::flyer_passive_default();
        }
        if has("megalania") || has("paracer") || has("mammoth") {
            return Self::neutral_land_default();
        }

        // Aquatic passive: strictly underwater, never targets players.
        if any(&[
            "coel",
            "salmon",
            "trilobite",
            "ammonite",
            "ichthy",
            "dolphin",
            "basilo",
            "manta",
            "dunkle",
        ]) {
            return Self::passive_water_default(surface_z);
        }
        // Aquatic carnivore: hunts only below the surface.
        if any(&[
            "piranha",
            "megalodon",
            "mega",
            "mosa",
            "plesio",
            "cnidaria",
            "eel",
            "angler",
            "tusoteuthis",
            "electrophorus",
            "euryp",
        ]) {
            return Self::carnivore_water_default(surface_z);
        }
        // Flyers.
        if any(&["dimorph", "griffin", "wyvern"]) {
            return Self::flyer_carnivore_default();
        }
        if any(&[
            "ptero",
            "ptera",
            "argent",
            "quetz",
            "tapejara",
            "pela",
            "dragonfly",
            "moth",
            "snowowl",
        ]) {
            return Self::flyer_passive_default();
        }
        // Passive/flee land herbivores (before neutral: `Pachyrhino` contains `rhino`).
        if any(&[
            "dodo",
            "lystro",
            "parasaur",
            "para",
            "phiomia",
            "moschops",
            "jerboa",
            "ovis",
            "achatina",
            "dungbeetle",
            "mesopithecus",
            "pachyrhino",
            "gallimimus",
            "procoptodon",
            "pegomastax",
        ]) {
            return Self::herbivore_flee_default();
        }
        // Neutral land defenders.
        if any(&[
            "trike",
            "stego",
            "bronto",
            "sauropod",
            "ankylo",
            "doed",
            "turtle",
            "carbonemys",
            "beaver",
            "castoroides",
            "rhino",
            "equus",
            "iguanodon",
            "diplodocus",
            "therizino",
            "titanosaur",
        ]) {
            return Self::neutral_land_default();
        }
        // Land carnivores.
        if any(&[
            "raptor",
            "carno",
            "rex",
            "spino",
            "dilo",
            "allo",
            "giga",
            "carcha",
            "bary",
            "kaprosuchus",
            "sarco",
            "saber",
            "direwolf",
            "terrorbird",
            "troodon",
            "compy",
            "microraptor",
            "thyla",
            "yuty",
            "pulmonoscorpius",
            "scorpion",
            "spider",
            "arthro",
            "titanoboa",
            "boa",
            "purlovia",
        ]) {
            return Self::carnivore_default();
        }

        // Critical default: unknown/modded species are Neutral, never Carnivore.
        Self::neutral_land_default()
    }

    /// Projects `pos` into this config's habitat (see [`DinoHabitat::clamp_position`]).
    #[inline]
    pub fn clamp_position(&self, pos: Vec3) -> Vec3 {
        self.habitat.clamp_position(pos)
    }
}

/// Builds the standard UE 4.5 Behavior Tree matching ARK's `Dino_BT` top-level selector structure:
/// 1. `ShouldFlee` (`FlowAbortMode::Both`) -> `FleeTask`
/// 2. `Target` set (`FlowAbortMode::Both`) -> Selector(`WithinAttackRange` -> `AttackTask`, else `MoveTo(Target)`)
/// 3. `MoveToOrder` set (`FlowAbortMode::Both`) -> `MoveTo(NavigationTargetPoint)`
/// 4. `FollowTarget` set (`FlowAbortMode::Both`) -> `FollowTask`
/// 5. Fallback -> `WanderOrIdle` sequence (`PickWanderPoint` -> `MoveTo(NavigationTargetPoint)` -> `Wait`).
pub fn build_default_dino_behavior_tree(wander_wait_s: f32) -> BehaviorTreeAsset {
    let mut nodes = Vec::new();
    let mut push = |n: BtNode| -> BtNodeId {
        let id = BtNodeId(nodes.len());
        nodes.push(n);
        id
    };

    let flee_task = push(BtNode::Task(TaskNode {
        name: "DinoFlee".into(),
        kind: TaskKind::Custom { class_name: "BTTask_DinoFlee".into(), params: HashMap::new() },
        services: Vec::new(),
    }));

    let attack_task = push(BtNode::Task(TaskNode {
        name: "DinoAttack".into(),
        kind: TaskKind::Custom { class_name: "BTTask_AttackTarget".into(), params: HashMap::new() },
        services: Vec::new(),
    }));

    let pursue_task = push(BtNode::Task(TaskNode {
        name: "MoveToTarget".into(),
        kind: TaskKind::MoveTo {
            target_key: "Target".into(),
            acceptable_radius: 180.0,
            acceptable_radius_key: Some("AttackDestinationOffsetKey".into()),
            direct_move: false,
        },
        services: Vec::new(),
    }));

    let combat_selector = push(BtNode::Composite(CompositeNode {
        name: "CombatSelector".into(),
        kind: CompositeKind::Selector,
        children: vec![
            CompositeChild {
                child: attack_task,
                decorators: vec![DecoratorNode {
                    name: "WithinAttackRange?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "WithinAttackRange".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ResultChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: pursue_task,
                decorators: Vec::new(),
                decorator_ops: Vec::new(),
            },
        ],
        services: Vec::new(),
    }));

    let move_order_task = push(BtNode::Task(TaskNode {
        name: "MoveToOrderPoint".into(),
        kind: TaskKind::MoveTo {
            target_key: "NavigationTargetPoint".into(),
            acceptable_radius: 120.0,
            acceptable_radius_key: None,
            direct_move: false,
        },
        services: Vec::new(),
    }));

    let follow_task = push(BtNode::Task(TaskNode {
        name: "FollowOwner".into(),
        kind: TaskKind::Custom { class_name: "BTTask_DinoFollow".into(), params: HashMap::new() },
        services: Vec::new(),
    }));

    let pick_wander_task = push(BtNode::Task(TaskNode {
        name: "GetRandomWanderDestination".into(),
        kind: TaskKind::Custom {
            class_name: "BTTask_GetRandomWanderDestination".into(),
            params: HashMap::new(),
        },
        services: Vec::new(),
    }));

    let wander_move_task = push(BtNode::Task(TaskNode {
        name: "WanderMoveTo".into(),
        kind: TaskKind::MoveTo {
            target_key: "NavigationTargetPoint".into(),
            acceptable_radius: 100.0,
            acceptable_radius_key: None,
            direct_move: false,
        },
        services: Vec::new(),
    }));

    let wander_wait_task = push(BtNode::Task(TaskNode {
        name: "WanderWait".into(),
        kind: TaskKind::Wait { wait_time_s: wander_wait_s, random_deviation_s: 0.5 },
        services: Vec::new(),
    }));

    let wander_seq = push(BtNode::Composite(CompositeNode {
        name: "WanderSequence".into(),
        kind: CompositeKind::Sequence,
        children: vec![
            CompositeChild { child: pick_wander_task, decorators: Vec::new(), decorator_ops: Vec::new() },
            CompositeChild { child: wander_move_task, decorators: Vec::new(), decorator_ops: Vec::new() },
            CompositeChild { child: wander_wait_task, decorators: Vec::new(), decorator_ops: Vec::new() },
        ],
        services: Vec::new(),
    }));

    let root = push(BtNode::Composite(CompositeNode {
        name: "DinoRootSelector".into(),
        kind: CompositeKind::Selector,
        children: vec![
            CompositeChild {
                child: flee_task,
                decorators: vec![DecoratorNode {
                    name: "ShouldFlee?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "ShouldFlee".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ResultChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: combat_selector,
                decorators: vec![DecoratorNode {
                    name: "HasTarget?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "Target".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ValueChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: move_order_task,
                decorators: vec![DecoratorNode {
                    name: "HasMoveOrder?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "HasMoveOrder".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ValueChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: follow_task,
                decorators: vec![DecoratorNode {
                    name: "HasFollowTarget?".into(),
                    flow_abort_mode: FlowAbortMode::Both,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "NavigationTargetActor".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ValueChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
            CompositeChild {
                child: wander_seq,
                decorators: vec![DecoratorNode {
                    name: "AllowWandering?".into(),
                    flow_abort_mode: FlowAbortMode::Self_,
                    inverse_condition: false,
                    kind: DecoratorKind::Blackboard {
                        key: "AllowWandering".into(),
                        op: BlackboardOp::IsSet,
                        int_value: 0,
                        float_value: 0.0,
                        string_value: String::new(),
                        notify_observer: BlackboardNotifyObserver::ResultChange,
                    },
                }],
                decorator_ops: Vec::new(),
            },
        ],
        services: Vec::new(),
    }));

    BehaviorTreeAsset {
        name: "Dino_BT".into(),
        blackboard_name: Some("Dino_BB".into()),
        root,
        root_decorators: Vec::new(),
        root_decorator_ops: Vec::new(),
        nodes,
    }
}

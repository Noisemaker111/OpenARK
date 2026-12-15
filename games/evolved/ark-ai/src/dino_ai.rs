//! ARK Dino AI Controller state machine (`APrimalDinoAIController`), Stasis/Unstasis wake
//! manager matching `ark-server-abi::sim::WILD_AI_WAKE`, and deterministic multi-dino world simulator.

use std::collections::HashMap;

use crate::bt::{
    BehaviorTreeAsset, BehaviorTreeRunner, Blackboard, BlackboardNotifyObserver, BlackboardOp,
    BtContext, BtNode, BtNodeId, BtStatus, CompositeChild, CompositeKind, CompositeNode,
    DecoratorKind, DecoratorNode, FlowAbortMode, TaskKind, TaskNode,
};
use crate::math::{DetRng, Vec3};
use crate::navmesh::{NavMesh, NavQuery, QueryFilter};
use crate::perception::{
    ActorId, PerceivableActor, PerceptionConfig, PerceptionState, TargetingTeam,
};

/// Measured wild-dino unstasis radius on TheIsland (250 m = 25,000 cm; `ark-server-abi/src/sim.rs`).
pub const DEFAULT_UNSTASIS_RADIUS_CM: f32 = 25_000.0;
/// Hysteresis re-stasis radius (275 m = 27,500 cm) to prevent boundary thrashing.
pub const DEFAULT_RESTASIS_RADIUS_CM: f32 = 27_500.0;
/// Default `FollowStoppingDistance` from `Default__Dino_AIController_BP_C` (400 cm).
pub const DEFAULT_FOLLOW_STOPPING_DISTANCE_CM: f32 = 400.0;

/// Potential unstasis caster (`AWorldSettings::ShouldStasis` + `AShooterCharacter::IsValidUnStasisCaster`).
///
/// Mirrors the live-measured `WILD_AI_WAKE` truth table (`games/evolved/ark-server-abi/src/sim.rs`):
/// only a `PlayerController` in the world controller list possessing a valid pawn (or whose pawn
/// was stamped as controlled recently) wakes wild dinos. Bare positions, unpossessed pawns, and
/// pawnless controllers never wake wild AI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnstasisCaster {
    pub controller_id: Option<ActorId>,
    pub pawn_id: Option<ActorId>,
    pub pos: Vec3,
    pub possessed: bool,
    pub time_since_last_controller_s: f64,
}

impl UnstasisCaster {
    /// Constructs a valid player caster (`pc_pawn` mode in `WILD_AI_WAKE`).
    pub const fn player_with_pawn(controller_id: ActorId, pawn_id: ActorId, pos: Vec3) -> Self {
        Self {
            controller_id: Some(controller_id),
            pawn_id: Some(pawn_id),
            pos,
            possessed: true,
            time_since_last_controller_s: 0.0,
        }
    }

    /// Evaluates `AWorldSettings::ShouldStasis` + `AShooterCharacter::IsValidUnStasisCaster`.
    pub fn is_valid_unstasis_caster(&self, controller_grace_s: f64) -> bool {
        self.controller_id.is_some()
            && self.pawn_id.is_some()
            && (self.possessed || self.time_since_last_controller_s <= controller_grace_s)
    }
}

/// Manages actor stasis / unstasis transitions around active player controllers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StasisManager {
    pub unstasis_radius_cm: f32,
    pub restasis_radius_cm: f32,
    pub controller_grace_s: f64,
}

impl Default for StasisManager {
    fn default() -> Self {
        Self {
            unstasis_radius_cm: DEFAULT_UNSTASIS_RADIUS_CM,
            restasis_radius_cm: DEFAULT_RESTASIS_RADIUS_CM,
            controller_grace_s: 1.0,
        }
    }
}

impl StasisManager {
    /// Returns `true` if an actor at `actor_pos` should remain/enter stasis given `casters`.
    pub fn should_stasis(
        &self,
        actor_pos: Vec3,
        currently_stasised: bool,
        casters: &[UnstasisCaster],
    ) -> bool {
        let radius = if currently_stasised {
            self.unstasis_radius_cm
        } else {
            self.restasis_radius_cm.max(self.unstasis_radius_cm)
        };
        let r2 = radius * radius;
        for c in casters {
            if c.is_valid_unstasis_caster(self.controller_grace_s) && actor_pos.dist_sq(c.pos) <= r2 {
                return false;
            }
        }
        true
    }
}

/// Wild dino temperament determining default reaction to players/threats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DinoTemperament {
    /// Flees when damaged or threatened (e.g. Parasaur, Phiomia, Dodo).
    HerbivoreFlee,
    /// Passive until attacked, then fights back (e.g. Trike, Stego, Bronto).
    HerbivoreDefensive,
    /// Actively hunts hostile targets on sight/hearing/damage (e.g. Raptor, Rex, Carno).
    Carnivore,
    /// Never attacks; wanders peacefully.
    Passive,
}

/// Tamed dino aggression stance (radial wheel / whistle commands).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TamedStance {
    Passive,
    PassiveFlee,
    Neutral,
    AttackYourTarget,
    Aggressive,
}

/// Player whistle commands issued to a tamed dino.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WhistleCommand {
    Follow(ActorId),
    StopFollow,
    Stay,
    MoveTo(Vec3),
    AttackTarget(ActorId),
    SetStance(TamedStance),
    SetFollowDistance(f32),
}

/// High-level observable state of a [`DinoAIController`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DinoAiState {
    Stasised,
    Unconscious,
    Taming,
    Idle,
    Wander,
    Flee,
    AggroPursue,
    Attack,
    Follow,
    MoveToOrder,
}

/// Configuration for one dino species/archetype (mirrors `APrimalDinoAIController` defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct DinoAiConfig {
    pub temperament: DinoTemperament,
    pub max_health: f32,
    pub max_torpor: f32,
    pub torpor_drain_per_s: f32,
    pub move_speed_cm_s: f32,
    pub sprint_multiplier: f32,
    pub attack_range_cm: f32,
    pub attack_interval_s: f32,
    pub attack_damage: f32,
    pub wander_radius_cm: f32,
    pub wander_wait_s: f32,
    pub flee_distance_cm: f32,
    pub flee_time_limit_s: f32,
    /// Health fraction (`0.0..1.0`) below which even carnivores flee (`ForceFleeUnderHealthPercentage`).
    pub force_flee_health_pct: f32,
    /// Torpor fraction (`0.0..1.0`) above which wild dinos flee (`PercentageTorporForFleeing`).
    pub flee_torpor_pct: f32,
    pub follow_stopping_distance_cm: f32,
    pub perception: PerceptionConfig,
}

impl DinoAiConfig {
    pub fn carnivore_default() -> Self {
        Self {
            temperament: DinoTemperament::Carnivore,
            max_health: 400.0,
            max_torpor: 200.0,
            torpor_drain_per_s: 2.0,
            move_speed_cm_s: 380.0,
            sprint_multiplier: 1.5,
            attack_range_cm: 220.0,
            attack_interval_s: 1.0,
            attack_damage: 35.0,
            wander_radius_cm: 1200.0,
            wander_wait_s: 2.0,
            flee_distance_cm: 1800.0,
            flee_time_limit_s: 8.0,
            force_flee_health_pct: 0.0,
            flee_torpor_pct: 0.75,
            follow_stopping_distance_cm: DEFAULT_FOLLOW_STOPPING_DISTANCE_CM,
            perception: PerceptionConfig::default(),
        }
    }

    pub fn herbivore_flee_default() -> Self {
        Self {
            temperament: DinoTemperament::HerbivoreFlee,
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
            follow_stopping_distance_cm: DEFAULT_FOLLOW_STOPPING_DISTANCE_CM,
            perception: PerceptionConfig::default(),
        }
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

/// Event emitted when a dino executes an attack on a target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DinoAttackEvent {
    pub attacker: ActorId,
    pub target: ActorId,
    pub damage: f32,
    pub time: f64,
}

/// Complete state of one ARK Dino + its `APrimalDinoAIController`.
#[derive(Clone, Debug)]
pub struct DinoAIController {
    pub id: ActorId,
    pub team: TargetingTeam,
    pub config: DinoAiConfig,
    pub pos: Vec3,
    pub forward: Vec3,
    pub velocity: Vec3,
    pub health: f32,
    pub torpor: f32,
    pub is_tamed: bool,
    pub owner_tribe: Option<u32>,
    pub taming_progress: f32,
    pub taming_tribe: Option<u32>,
    pub stance: TamedStance,
    pub allow_wandering: bool,
    pub follow_target: Option<ActorId>,
    pub follow_stopping_distance: f32,
    pub forced_target: Option<ActorId>,
    pub move_to_order: Option<Vec3>,
    pub state: DinoAiState,
    pub stasised: bool,
    pub flee_until_time: f64,
    pub flee_threat_pos: Vec3,
    pub last_attack_time: f64,
    pub attacks_executed: u64,
    pub active_path: Vec<Vec3>,
    pub path_waypoint_idx: usize,
    pub path_goal: Option<Vec3>,
    pub perception: PerceptionState,
    pub blackboard: Blackboard,
    pub bt_runner: BehaviorTreeRunner,
    pub bt_asset: BehaviorTreeAsset,
    pub rng: DetRng,
}

impl DinoAIController {
    pub fn new(id: ActorId, team: TargetingTeam, pos: Vec3, config: DinoAiConfig, seed: u64) -> Self {
        let bt_asset = build_default_dino_behavior_tree(config.wander_wait_s);
        let mut blackboard = Blackboard::new();
        blackboard.set_object("SelfActor", id.0);
        blackboard.set_float("AttackDestinationOffsetKey", config.attack_range_cm * 0.85);
        blackboard.set_float("AttackIntervalKey", config.attack_interval_s);
        blackboard.set_float("FleeTimeLimit", config.flee_time_limit_s);
        blackboard.set_float("FollowStoppingDistance", config.follow_stopping_distance_cm);
        blackboard.set_bool("AllowWandering", true);

        let health = config.max_health;
        let follow_stopping_distance = config.follow_stopping_distance_cm;
        let perception = PerceptionState::new(config.perception);

        Self {
            id,
            team,
            config,
            pos,
            forward: Vec3::new(1.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
            health,
            torpor: 0.0,
            is_tamed: false,
            owner_tribe: None,
            taming_progress: 0.0,
            taming_tribe: None,
            stance: TamedStance::Neutral,
            allow_wandering: true,
            follow_target: None,
            follow_stopping_distance,
            forced_target: None,
            move_to_order: None,
            state: DinoAiState::Idle,
            stasised: false,
            flee_until_time: 0.0,
            flee_threat_pos: Vec3::ZERO,
            last_attack_time: -100.0,
            attacks_executed: 0,
            active_path: Vec::new(),
            path_waypoint_idx: 0,
            path_goal: None,
            perception,
            blackboard,
            bt_runner: BehaviorTreeRunner::new(),
            bt_asset,
            rng: DetRng::new(seed),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.health > 0.0
    }

    pub fn is_unconscious(&self) -> bool {
        matches!(self.state, DinoAiState::Unconscious | DinoAiState::Taming)
    }

    /// Applies health and torpor damage, updating perception, unconscious lockout, and flee triggers.
    pub fn apply_damage(
        &mut self,
        now: f64,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        damage: f32,
        torpor_damage: f32,
    ) {
        if !self.is_alive() {
            return;
        }
        self.health = (self.health - damage.max(0.0)).max(0.0);
        self.torpor = (self.torpor + torpor_damage.max(0.0)).min(self.config.max_torpor);

        if self.torpor >= self.config.max_torpor && !self.is_unconscious() {
            self.enter_unconscious();
            return;
        }
        if self.is_unconscious() {
            return;
        }

        self.perception
            .notify_damage(now, self.id, attacker_id, attacker_team, attacker_pos, damage.max(1.0));

        let should_flee = if self.is_tamed {
            self.stance == TamedStance::PassiveFlee
        } else {
            let hp_pct = self.health / self.config.max_health.max(1.0);
            let torpor_pct = self.torpor / self.config.max_torpor.max(1.0);
            self.config.temperament == DinoTemperament::HerbivoreFlee
                || hp_pct < self.config.force_flee_health_pct
                || torpor_pct >= self.config.flee_torpor_pct
        };

        if should_flee {
            self.flee_until_time = now + self.config.flee_time_limit_s as f64;
            self.flee_threat_pos = attacker_pos;
            self.blackboard.set_bool("ShouldFlee", true);
        }
    }

    /// Feeds taming food while unconscious, progressing toward taming completion (`0.0..=1.0`).
    pub fn feed_taming_food(&mut self, tribe_id: u32, affinity_delta: f32) -> bool {
        if self.is_tamed || !self.is_unconscious() {
            return false;
        }
        self.state = DinoAiState::Taming;
        self.taming_tribe = Some(tribe_id);
        self.taming_progress = (self.taming_progress + affinity_delta.max(0.0)).min(1.0);
        if self.taming_progress >= 1.0 {
            self.complete_taming(tribe_id);
        }
        true
    }

    fn complete_taming(&mut self, tribe_id: u32) {
        self.is_tamed = true;
        self.owner_tribe = Some(tribe_id);
        self.team = TargetingTeam::Tribe(tribe_id);
        self.torpor = 0.0;
        self.taming_progress = 1.0;
        self.stance = TamedStance::Neutral;
        self.allow_wandering = false;
        self.flee_until_time = 0.0;
        self.forced_target = None;
        self.move_to_order = None;
        self.perception.clear();
        self.blackboard.clear("Target");
        self.blackboard.set_bool("ShouldFlee", false);
        self.blackboard.set_bool("IsFleeing", false);
        self.blackboard.set_bool("WithinAttackRange", false);
        self.blackboard.set_bool("AllowWandering", false);
        self.state = DinoAiState::Idle;
    }

    fn enter_unconscious(&mut self) {
        self.state = DinoAiState::Unconscious;
        self.velocity = Vec3::ZERO;
        self.active_path.clear();
        self.path_waypoint_idx = 0;
        self.path_goal = None;
        self.forced_target = None;
        self.move_to_order = None;
        self.flee_until_time = 0.0;
        self.blackboard.clear("Target");
        self.blackboard.set_bool("ShouldFlee", false);
        self.blackboard.set_bool("IsFleeing", false);
        self.blackboard.set_bool("IsAttacking", false);
        self.blackboard.set_bool("WithinAttackRange", false);
        self.blackboard.set_bool("HasMoveOrder", false);
    }

    /// Processes a player whistle command (only affects tamed, conscious dinos).
    pub fn issue_whistle(&mut self, cmd: WhistleCommand) -> bool {
        if !self.is_tamed || self.is_unconscious() || !self.is_alive() {
            return false;
        }
        match cmd {
            WhistleCommand::Follow(target) => {
                self.follow_target = Some(target);
                self.move_to_order = None;
                self.blackboard.set_object("NavigationTargetActor", target.0);
                self.blackboard.set_bool("HasMoveOrder", false);
            }
            WhistleCommand::StopFollow | WhistleCommand::Stay => {
                self.follow_target = None;
                self.move_to_order = None;
                self.allow_wandering = false;
                self.active_path.clear();
                self.blackboard.clear("NavigationTargetActor");
                self.blackboard.set_bool("HasMoveOrder", false);
                self.blackboard.set_bool("AllowWandering", false);
                if matches!(cmd, WhistleCommand::Stay) {
                    self.forced_target = None;
                    self.blackboard.clear("Target");
                    self.state = DinoAiState::Idle;
                }
            }
            WhistleCommand::MoveTo(dest) => {
                self.move_to_order = Some(dest);
                self.forced_target = None;
                self.blackboard.clear("Target");
                self.blackboard.set_vector("NavigationTargetPoint", dest);
                self.blackboard.set_bool("HasMoveOrder", true);
            }
            WhistleCommand::AttackTarget(target) => {
                if self.stance != TamedStance::Passive {
                    self.forced_target = Some(target);
                    self.blackboard.set_object("Target", target.0);
                }
            }
            WhistleCommand::SetStance(stance) => {
                self.stance = stance;
                if matches!(stance, TamedStance::Passive | TamedStance::PassiveFlee) {
                    self.forced_target = None;
                    self.blackboard.clear("Target");
                }
            }
            WhistleCommand::SetFollowDistance(dist) => {
                self.follow_stopping_distance = dist.max(150.0);
                self.blackboard
                    .set_float("FollowStoppingDistance", self.follow_stopping_distance);
            }
        }
        true
    }

    /// Advances this dino's AI controller by `dt` seconds inside the world.
    pub fn tick(
        &mut self,
        now: f64,
        dt: f32,
        nav: &NavMesh,
        stasis: &StasisManager,
        casters: &[UnstasisCaster],
        world_actors: &[PerceivableActor],
        attacks_out: &mut Vec<DinoAttackEvent>,
    ) {
        if !self.is_alive() {
            self.velocity = Vec3::ZERO;
            return;
        }

        // 1. Stasis evaluation (WILD_AI_WAKE rules).
        let should_stasis = stasis.should_stasis(self.pos, self.stasised, casters);
        if should_stasis {
            self.stasised = true;
            self.state = DinoAiState::Stasised;
            self.velocity = Vec3::ZERO;
            return;
        } else if self.stasised {
            self.stasised = false;
            if self.state == DinoAiState::Stasised {
                self.state = DinoAiState::Idle;
            }
        }

        // 2. Unconscious / Taming lockout: AI & BT are completely suspended while torpor > 0.
        if self.is_unconscious() {
            self.velocity = Vec3::ZERO;
            self.torpor = (self.torpor - self.config.torpor_drain_per_s * dt).max(0.0);
            if self.torpor <= 0.0 {
                self.taming_progress = 0.0;
                self.taming_tribe = None;
                self.state = DinoAiState::Idle;
            }
            return;
        } else if self.torpor > 0.0 {
            self.torpor = (self.torpor - self.config.torpor_drain_per_s * dt).max(0.0);
        }

        // 3. AI Perception update (sight cone + navmesh LOS + memory decay).
        let query = NavQuery::new(nav);
        let filter = QueryFilter::default();
        let half_extents = Vec3::new(300.0, 300.0, 400.0);
        let my_poly = query.find_nearest_poly(self.pos, half_extents, &filter);
        self.perception.update_sight(
            now,
            self.id,
            self.team,
            self.pos,
            self.forward,
            world_actors,
            |from, to| {
                if let Some(sp) = my_poly
                    && let Some(hit) = query.navmesh_raycast(sp.poly_ref, from, to, &filter)
                {
                    hit.t >= 0.99
                } else {
                    true
                }
            },
        );
        self.perception.decay_memory(now, dt);

        // 4. Sync controller decisions -> Blackboard keys (flee, target selection, attack range, orders).
        self.sync_blackboard(now, world_actors);

        // 5. Execute UE 4.5 Behavior Tree VM with a borrowed DinoBtContext.
        let mut runner = std::mem::take(&mut self.bt_runner);
        let bt_asset = self.bt_asset.clone();
        let mut bb = std::mem::take(&mut self.blackboard);
        let mut rng = self.rng.clone();

        {
            let mut ctx = DinoBtContext {
                ctrl: self,
                nav,
                world_actors,
                now,
                attacks_out,
            };
            let _ = runner.tick(&bt_asset, &mut bb, &mut ctx, &mut rng, dt);
        }

        self.bt_runner = runner;
        self.blackboard = bb;
        self.rng = rng;
    }

    fn sync_blackboard(&mut self, now: f64, world_actors: &[PerceivableActor]) {
        // Flee expiry check.
        if self.flee_until_time > 0.0 && now >= self.flee_until_time {
            self.flee_until_time = 0.0;
            self.blackboard.set_bool("ShouldFlee", false);
            self.blackboard.set_bool("IsFleeing", false);
        } else if self.flee_until_time > now {
            self.blackboard.set_bool("ShouldFlee", true);
        }

        // Resolve target according to wild temperament or tamed stance.
        let best_perceived = self.perception.highest_threat_target();
        let chosen_target = if self.is_tamed {
            match self.stance {
                TamedStance::Passive | TamedStance::PassiveFlee => None,
                TamedStance::Neutral | TamedStance::AttackYourTarget => {
                    if let Some(ft) = self.forced_target
                        && world_actors.iter().any(|a| a.id == ft && a.alive)
                    {
                        Some(ft)
                    } else {
                        best_perceived
                            .filter(|t| t.threat >= 20.0)
                            .map(|t| t.id)
                    }
                }
                TamedStance::Aggressive => self
                    .forced_target
                    .filter(|&ft| world_actors.iter().any(|a| a.id == ft && a.alive))
                    .or_else(|| best_perceived.map(|t| t.id)),
            }
        } else {
            match self.config.temperament {
                DinoTemperament::Passive | DinoTemperament::HerbivoreFlee => None,
                DinoTemperament::HerbivoreDefensive => best_perceived
                    .filter(|t| t.threat >= 20.0)
                    .map(|t| t.id),
                DinoTemperament::Carnivore => best_perceived.map(|t| t.id),
            }
        };

        // Ensure chosen target is still alive.
        let target_actor = chosen_target.and_then(|tid| world_actors.iter().find(|a| a.id == tid && a.alive));
        if let Some(ta) = target_actor {
            self.blackboard.set_object("Target", ta.id.0);
            let in_range = self.pos.dist(ta.pos) <= self.config.attack_range_cm;
            self.blackboard.set_bool("WithinAttackRange", in_range);
        } else {
            self.forced_target = None;
            self.blackboard.clear("Target");
            self.blackboard.set_bool("WithinAttackRange", false);
        }

        // Sync follow & wander flags.
        if let Some(ft) = self.follow_target {
            self.blackboard.set_object("NavigationTargetActor", ft.0);
        } else {
            self.blackboard.clear("NavigationTargetActor");
        }
        self.blackboard.set_bool("HasMoveOrder", self.move_to_order.is_some());
        self.blackboard.set_bool("AllowWandering", self.allow_wandering);
    }

    fn move_along_navmesh(
        &mut self,
        nav: &NavMesh,
        goal: Vec3,
        acceptable_radius: f32,
        speed: f32,
        dt: f32,
    ) -> BtStatus {
        if self.pos.dist_2d(goal) <= acceptable_radius {
            self.velocity = Vec3::ZERO;
            self.active_path.clear();
            self.path_goal = None;
            return BtStatus::Succeeded;
        }

        let need_repath = self.active_path.is_empty()
            || self.path_waypoint_idx >= self.active_path.len()
            || self.path_goal.is_none_or(|g| g.dist_2d(goal) > 100.0);

        if need_repath {
            let query = NavQuery::new(nav);
            let filter = QueryFilter::default();
            let ext = Vec3::new(400.0, 400.0, 500.0);
            if let Some(res) = query.find_path(self.pos, goal, ext, &filter) {
                self.active_path = res.waypoints.iter().map(|w| w.pos).collect();
                self.path_waypoint_idx = if self.active_path.len() > 1 { 1 } else { 0 };
                self.path_goal = Some(goal);
            } else {
                // Direct fallback if outside navmesh bounds.
                self.active_path = vec![goal];
                self.path_waypoint_idx = 0;
                self.path_goal = Some(goal);
            }
        }

        let mut remaining_move = speed * dt;
        while remaining_move > 1e-3 && self.path_waypoint_idx < self.active_path.len() {
            let wp = self.active_path[self.path_waypoint_idx];
            let delta = wp.sub(self.pos);
            let dist = delta.length_2d();
            if dist <= 15.0 {
                self.path_waypoint_idx += 1;
                continue;
            }
            let dir = delta.normalize_2d_or_zero();
            self.forward = dir;
            if dist <= remaining_move {
                self.pos = Vec3::new(wp.x, wp.y, wp.z);
                remaining_move -= dist;
                self.path_waypoint_idx += 1;
            } else {
                self.pos = Vec3::new(
                    self.pos.x + dir.x * remaining_move,
                    self.pos.y + dir.y * remaining_move,
                    self.pos.z + (wp.z - self.pos.z) * (remaining_move / dist),
                );
                self.velocity = dir.scale(speed);
                remaining_move = 0.0;
            }
        }

        if self.pos.dist_2d(goal) <= acceptable_radius || self.path_waypoint_idx >= self.active_path.len() {
            self.velocity = Vec3::ZERO;
            self.active_path.clear();
            self.path_goal = None;
            BtStatus::Succeeded
        } else {
            BtStatus::InProgress
        }
    }
}

struct DinoBtContext<'a> {
    ctrl: &'a mut DinoAIController,
    nav: &'a NavMesh,
    world_actors: &'a [PerceivableActor],
    now: f64,
    attacks_out: &'a mut Vec<DinoAttackEvent>,
}

impl<'a> DinoBtContext<'a> {
    fn actor_pos(&self, id: ActorId) -> Option<Vec3> {
        self.world_actors.iter().find(|a| a.id == id && a.alive).map(|a| a.pos)
    }
}

impl<'a> BtContext for DinoBtContext<'a> {
    fn tick_move_to(
        &mut self,
        bb: &mut Blackboard,
        target_key: &str,
        acceptable_radius: f32,
        _direct_move: bool,
        dt: f32,
    ) -> BtStatus {
        let (goal, sprint, new_state) = if target_key == "Target" {
            let Some(tid) = bb.get_object("Target").map(ActorId) else {
                return BtStatus::Failed;
            };
            let Some(pos) = self.actor_pos(tid) else {
                return BtStatus::Failed;
            };
            (pos, true, DinoAiState::AggroPursue)
        } else {
            let Some(pos) = bb.get_vector(target_key) else {
                return BtStatus::Failed;
            };
            let st = if self.ctrl.move_to_order.is_some() {
                DinoAiState::MoveToOrder
            } else {
                DinoAiState::Wander
            };
            (pos, false, st)
        };

        self.ctrl.state = new_state;
        let speed = if sprint {
            self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier
        } else {
            self.ctrl.config.move_speed_cm_s
        };
        let status = self.ctrl.move_along_navmesh(self.nav, goal, acceptable_radius, speed, dt);
        if status == BtStatus::Succeeded && new_state == DinoAiState::MoveToOrder {
            self.ctrl.move_to_order = None;
            bb.set_bool("HasMoveOrder", false);
            self.ctrl.state = DinoAiState::Idle;
        }
        status
    }

    fn tick_custom_task(
        &mut self,
        bb: &mut Blackboard,
        class_name: &str,
        _node_name: &str,
        _params: &HashMap<String, String>,
        dt: f32,
    ) -> BtStatus {
        match class_name {
            "BTTask_DinoFlee" => {
                self.ctrl.state = DinoAiState::Flee;
                bb.set_bool("IsFleeing", true);
                let away = self.ctrl.pos.sub(self.ctrl.flee_threat_pos).normalize_2d_or_zero();
                let dir = if away.length_sq() > 1e-4 { away } else { Vec3::new(1.0, 0.0, 0.0) };
                let desired = self.ctrl.pos.add(dir.scale(self.ctrl.config.flee_distance_cm));
                let query = NavQuery::new(self.nav);
                let filter = QueryFilter::default();
                let ext = Vec3::new(600.0, 600.0, 600.0);
                let flee_goal = query
                    .find_nearest_poly(desired, ext, &filter)
                    .map_or(desired, |np| np.pos);
                let speed = self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier;
                let _ = self.ctrl.move_along_navmesh(self.nav, flee_goal, 120.0, speed, dt);
                if self.now >= self.ctrl.flee_until_time {
                    bb.set_bool("ShouldFlee", false);
                    bb.set_bool("IsFleeing", false);
                    BtStatus::Succeeded
                } else {
                    BtStatus::InProgress
                }
            }
            "BTTask_AttackTarget" => {
                let Some(tid) = bb.get_object("Target").map(ActorId) else {
                    return BtStatus::Failed;
                };
                let Some(tpos) = self.actor_pos(tid) else {
                    return BtStatus::Failed;
                };
                self.ctrl.state = DinoAiState::Attack;
                self.ctrl.velocity = Vec3::ZERO;
                let to_target = tpos.sub(self.ctrl.pos).normalize_2d_or_zero();
                if to_target.length_sq() > 1e-4 {
                    self.ctrl.forward = to_target;
                }
                if self.ctrl.pos.dist(tpos) > self.ctrl.config.attack_range_cm {
                    bb.set_bool("WithinAttackRange", false);
                    return BtStatus::Failed;
                }
                if self.now - self.ctrl.last_attack_time >= self.ctrl.config.attack_interval_s as f64 {
                    self.ctrl.last_attack_time = self.now;
                    self.ctrl.attacks_executed += 1;
                    bb.set_bool("IsAttacking", true);
                    self.attacks_out.push(DinoAttackEvent {
                        attacker: self.ctrl.id,
                        target: tid,
                        damage: self.ctrl.config.attack_damage,
                        time: self.now,
                    });
                }
                BtStatus::InProgress
            }
            "BTTask_DinoFollow" => {
                let Some(fid) = bb.get_object("NavigationTargetActor").map(ActorId) else {
                    return BtStatus::Failed;
                };
                let Some(fpos) = self.actor_pos(fid) else {
                    self.ctrl.state = DinoAiState::Idle;
                    self.ctrl.velocity = Vec3::ZERO;
                    return BtStatus::InProgress;
                };
                let stop_dist = self.ctrl.follow_stopping_distance;
                if self.ctrl.pos.dist_2d(fpos) <= stop_dist {
                    self.ctrl.state = DinoAiState::Idle;
                    self.ctrl.velocity = Vec3::ZERO;
                    self.ctrl.active_path.clear();
                    return BtStatus::InProgress;
                }
                self.ctrl.state = DinoAiState::Follow;
                let speed = if self.ctrl.pos.dist_2d(fpos) > stop_dist * 2.5 {
                    self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier
                } else {
                    self.ctrl.config.move_speed_cm_s
                };
                let _ = self.ctrl.move_along_navmesh(self.nav, fpos, stop_dist, speed, dt);
                BtStatus::InProgress
            }
            "BTTask_GetRandomWanderDestination" => {
                let query = NavQuery::new(self.nav);
                let filter = QueryFilter::default();
                let ext = Vec3::new(400.0, 400.0, 500.0);
                let dest = if let Some(sp) = query.find_nearest_poly(self.ctrl.pos, ext, &filter) {
                    query
                        .find_random_point_around_circle(
                            sp.poly_ref,
                            sp.pos,
                            self.ctrl.config.wander_radius_cm,
                            &filter,
                            &mut self.ctrl.rng,
                        )
                        .map_or(sp.pos, |np| np.pos)
                } else {
                    let ang = self.ctrl.rng.range_f32(0.0, std::f32::consts::TAU);
                    let r = self.ctrl.rng.range_f32(200.0, self.ctrl.config.wander_radius_cm);
                    Vec3::new(self.ctrl.pos.x + ang.cos() * r, self.ctrl.pos.y + ang.sin() * r, self.ctrl.pos.z)
                };
                bb.set_vector("NavigationTargetPoint", dest);
                BtStatus::Succeeded
            }
            _ => BtStatus::Succeeded,
        }
    }

    fn abort_task(&mut self, bb: &mut Blackboard, _node_name: &str) {
        self.ctrl.active_path.clear();
        self.ctrl.path_waypoint_idx = 0;
        self.ctrl.path_goal = None;
        bb.set_bool("IsAttacking", false);
    }
}

/// Deterministic multi-dino world simulation harness for parity & determinism verification.
#[derive(Clone, Debug)]
pub struct DinoAiWorld {
    pub nav: NavMesh,
    pub stasis: StasisManager,
    pub dinos: Vec<DinoAIController>,
    pub casters: Vec<UnstasisCaster>,
    pub extra_actors: Vec<PerceivableActor>,
    pub time: f64,
    pub attacks: Vec<DinoAttackEvent>,
}

impl DinoAiWorld {
    pub fn new(nav: NavMesh) -> Self {
        Self {
            nav,
            stasis: StasisManager::default(),
            dinos: Vec::new(),
            casters: Vec::new(),
            extra_actors: Vec::new(),
            time: 0.0,
            attacks: Vec::new(),
        }
    }

    /// Advances every dino in deterministic index order by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        self.time += dt as f64;
        // Snapshot perceivable actors at start of tick so order of dino updates is unbiased.
        let mut actors = Vec::with_capacity(self.extra_actors.len() + self.dinos.len());
        actors.extend_from_slice(&self.extra_actors);
        for d in &self.dinos {
            actors.push(PerceivableActor {
                id: d.id,
                team: d.team,
                pos: d.pos,
                alive: d.is_alive(),
            });
        }

        let mut new_attacks = Vec::new();
        for dino in &mut self.dinos {
            dino.tick(
                self.time,
                dt,
                &self.nav,
                &self.stasis,
                &self.casters,
                &actors,
                &mut new_attacks,
            );
        }

        // Apply attack damage to target dinos.
        for ev in &new_attacks {
            let attacker_info = self
                .dinos
                .iter()
                .find(|d| d.id == ev.attacker)
                .map(|d| (d.team, d.pos));
            if let Some((ateam, apos)) = attacker_info
                && let Some(victim) = self.dinos.iter_mut().find(|d| d.id == ev.target)
            {
                victim.apply_damage(ev.time, ev.attacker, ateam, apos, ev.damage, 0.0);
            }
        }
        self.attacks.extend(new_attacks);
    }

    /// Deterministic 64-bit FNV-1a digest of every dino's position, state, health, torpor,
    /// active target, and attack count (used to prove identical seeds -> bit-identical simulation).
    pub fn state_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= b as u64;
                *h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for d in &self.dinos {
            mix(&mut h, &d.id.0.to_le_bytes());
            mix(&mut h, &[d.state as u8, d.stasised as u8, d.is_tamed as u8]);
            mix(&mut h, &d.pos.x.to_bits().to_le_bytes());
            mix(&mut h, &d.pos.y.to_bits().to_le_bytes());
            mix(&mut h, &d.pos.z.to_bits().to_le_bytes());
            mix(&mut h, &d.health.to_bits().to_le_bytes());
            mix(&mut h, &d.torpor.to_bits().to_le_bytes());
            mix(&mut h, &d.attacks_executed.to_le_bytes());
            let target = d.blackboard.get_object("Target").unwrap_or(0);
            mix(&mut h, &target.to_le_bytes());
        }
        h
    }
}

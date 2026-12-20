//! UE 4.5 Behavior Tree execution VM: Selector, Sequence, SimpleParallel, Blackboard/TimeLimit/
//! Cooldown/ForceSuccess/Loop/Custom decorators, DecoratorOps boolean expressions, periodic
//! Services, MoveTo/Wait/RunBehavior/RotateToFace/RunEQS/Custom tasks, and exact observer aborts
//! (`Self`, `LowerPriority`, `Both`) with `ResultChange` / `ValueChange` modes.

use std::collections::HashMap;

use crate::math::DetRng;

use super::asset::{
    BehaviorTreeAsset, BlackboardNotifyObserver, BlackboardOp, BtNode, BtNodeId, CompositeChild,
    CompositeKind, DecoratorKind, DecoratorLogicOp, DecoratorNode, ParallelFinishMode, ServiceNode,
    TaskKind, TaskNode,
};
use super::blackboard::{Blackboard, BlackboardValue};

/// Result of executing a Behavior Tree node (`EBTNodeResult::Type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtStatus {
    Succeeded,
    Failed,
    InProgress,
    Aborted,
}

/// Host callbacks implemented by an AI controller (or test harness) to execute tasks, services,
/// custom decorators, EQS queries, and resolve `RunBehavior` subtrees.
pub trait BtContext {
    fn tick_move_to(
        &mut self,
        bb: &mut Blackboard,
        target_key: &str,
        acceptable_radius: f32,
        direct_move: bool,
        dt: f32,
    ) -> BtStatus {
        let _ = (bb, target_key, acceptable_radius, direct_move, dt);
        BtStatus::Succeeded
    }

    fn tick_rotate_to_face(
        &mut self,
        bb: &mut Blackboard,
        target_key: &str,
        precision_deg: f32,
        dt: f32,
    ) -> BtStatus {
        let _ = (bb, target_key, precision_deg, dt);
        BtStatus::Succeeded
    }

    fn run_eqs(&mut self, bb: &mut Blackboard, query_name: &str, result_key: &str) -> BtStatus {
        let _ = (bb, query_name, result_key);
        BtStatus::Succeeded
    }

    fn tick_custom_task(
        &mut self,
        bb: &mut Blackboard,
        class_name: &str,
        node_name: &str,
        params: &HashMap<String, String>,
        dt: f32,
    ) -> BtStatus {
        let _ = (bb, class_name, node_name, params, dt);
        BtStatus::Succeeded
    }

    fn abort_task(&mut self, bb: &mut Blackboard, node_name: &str) {
        let _ = (bb, node_name);
    }

    fn tick_service(
        &mut self,
        bb: &mut Blackboard,
        class_name: &str,
        node_name: &str,
        params: &HashMap<String, String>,
        dt: f32,
    ) {
        let _ = (bb, class_name, node_name, params, dt);
    }

    fn eval_custom_decorator(
        &mut self,
        bb: &Blackboard,
        class_name: &str,
        node_name: &str,
        params: &HashMap<String, String>,
    ) -> bool {
        let _ = (bb, class_name, node_name, params);
        true
    }

    /// Resolves a `BTTask_RunBehavior` subtree by asset name or controller property name
    /// (e.g. `HasEnemyTree`, `NoEnemyTree`, `FleeFromAttackTree`, `TamedNoEnemyTree`).
    fn resolve_subtree(
        &self,
        subtree_name: &str,
        controller_property: Option<&str>,
    ) -> Option<&BehaviorTreeAsset> {
        let _ = (subtree_name, controller_property);
        None
    }
}

/// Evaluates a single `BTDecorator_Blackboard` condition against `bb`.
pub fn eval_blackboard_condition(
    bb: &Blackboard,
    key: &str,
    op: BlackboardOp,
    int_value: i32,
    float_value: f32,
    string_value: &str,
) -> bool {
    match op {
        BlackboardOp::IsSet => bb.is_set(key),
        BlackboardOp::IsNotSet => !bb.is_set(key),
        BlackboardOp::Equal
        | BlackboardOp::NotEqual
        | BlackboardOp::Less
        | BlackboardOp::LessOrEqual
        | BlackboardOp::Greater
        | BlackboardOp::GreaterOrEqual => {
            let Some(val) = bb.get(key) else {
                return false;
            };
            let (lhs, rhs) = match val {
                BlackboardValue::Int(v) => (*v as f64, int_value as f64),
                BlackboardValue::Float(v) => (*v as f64, float_value as f64),
                BlackboardValue::Enum(v) => (*v as f64, int_value as f64),
                BlackboardValue::Bool(v) => (if *v { 1.0 } else { 0.0 }, int_value as f64),
                _ => return false,
            };
            match op {
                BlackboardOp::Equal => (lhs - rhs).abs() <= 1e-5,
                BlackboardOp::NotEqual => (lhs - rhs).abs() > 1e-5,
                BlackboardOp::Less => lhs < rhs,
                BlackboardOp::LessOrEqual => lhs <= rhs,
                BlackboardOp::Greater => lhs > rhs,
                BlackboardOp::GreaterOrEqual => lhs >= rhs,
                _ => unreachable!(),
            }
        }
        BlackboardOp::TextEqual
        | BlackboardOp::TextNotEqual
        | BlackboardOp::TextContain
        | BlackboardOp::TextNotContain => {
            let s = bb.get_string(key).unwrap_or("");
            match op {
                BlackboardOp::TextEqual => s == string_value,
                BlackboardOp::TextNotEqual => s != string_value,
                BlackboardOp::TextContain => s.contains(string_value),
                BlackboardOp::TextNotContain => !s.contains(string_value),
                _ => unreachable!(),
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ChildRuntimeState {
    /// Timestamp when this child last exited (`f64::NEG_INFINITY` = never run / ready),
    /// matching `UBTDecorator_Cooldown::OnNodeDeactivation` (`0x1422738b0`).
    cooldown_last_deactivation: HashMap<usize, f64>,
    /// Whether each cooldown decorator already fired its expiry request (`UBTDecorator_Cooldown::TickNode` `0x142273900`).
    cooldown_requested_restart: HashMap<usize, bool>,
    /// Elapsed active time for `TimeLimit` decorators on this child.
    time_limit_elapsed: f32,
    /// Captured `TimeLimit` duration latched on child activation (`UBTDecorator_TimeLimit::OnBecomeRelevant` `0x142275760`).
    time_limit_captured: Option<f32>,
    /// Completed iterations for `Loop` decorator on this child.
    loop_count: i32,
    /// Last seen Blackboard revision per observer decorator `(dec_idx -> (bb_rev, last_result))`.
    observer_state: HashMap<usize, (u64, bool)>,
}

#[derive(Clone, Debug)]
struct ServiceTimer {
    remaining_s: f32,
    activated: bool,
}

#[derive(Clone, Debug)]
struct CompositeState {
    active_child: Option<usize>,
    /// For `SimpleParallel`: tracks whether the main task (child 0) finished while waiting for background (child 1).
    parallel_main_result: Option<BtStatus>,
    parallel_bg_running: bool,
    children_state: HashMap<usize, ChildRuntimeState>,
    service_timers: Vec<ServiceTimer>,
}

impl CompositeState {
    fn new(service_count: usize) -> Self {
        Self {
            active_child: None,
            parallel_main_result: None,
            parallel_bg_running: false,
            children_state: HashMap::new(),
            service_timers: vec![ServiceTimer { remaining_s: 0.0, activated: false }; service_count],
        }
    }
}

#[derive(Clone, Debug, Default)]
struct TaskState {
    wait_remaining_s: Option<f32>,
    service_timers: Vec<ServiceTimer>,
    subtree_runner: Option<Box<BehaviorTreeRunner>>,
    active_subtree_key: Option<String>,
}

/// Stateful UE 4.5 Behavior Tree VM instance (`UBehaviorTreeComponent`).
#[derive(Clone, Debug)]
pub struct BehaviorTreeRunner {
    elapsed_time: f64,
    composites: HashMap<BtNodeId, CompositeState>,
    tasks: HashMap<BtNodeId, TaskState>,
    /// Whether logic execution is paused (`UBehaviorTreeComponent::PauseLogic` `0x14225fac0`).
    paused: bool,
    /// Optional delta-time multiplier (`UBehaviorTreeComponent::GetCurrentTickDeltaTimeMultiplier` `0x142261830`).
    /// Values `> 1.0` scale `dt`; `0.0` skips ticking.
    pub tick_dt_multiplier: f32,
    /// Total ticks executed (useful for diagnostics and determinism checks).
    pub tick_count: u64,
    /// Total observer aborts triggered since start.
    pub abort_count: u64,
}

impl Default for BehaviorTreeRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl BehaviorTreeRunner {
    pub fn new() -> Self {
        Self {
            elapsed_time: 0.0,
            composites: HashMap::new(),
            tasks: HashMap::new(),
            paused: false,
            tick_dt_multiplier: 1.0,
            tick_count: 0,
            abort_count: 0,
        }
    }

    pub fn elapsed_time(&self) -> f64 {
        self.elapsed_time
    }

    /// Stock `UBehaviorTreeComponent::PauseLogic`
    pub fn pause_logic(&mut self) {
        self.paused = true;
    }

    /// Stock `UBehaviorTreeComponent::ResumeLogic`
    pub fn resume_logic(&mut self) {
        self.paused = false;
    }

    /// Stock `UBehaviorTreeComponent::IsPaused`
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Full cleanup matching `UBehaviorTreeComponent::Cleanup` (`0x14225ff40`), used by
    /// `APrimalDinoAIController::Unstasis` (`0x1405a5df0`) and `RebootBrainComponent` (`0x1405cc000`).
    pub fn cleanup<C: BtContext>(&mut self, tree: &BehaviorTreeAsset, bb: &mut Blackboard, ctx: &mut C) {
        self.abort_subtree(tree, tree.root, bb, ctx);
        self.composites.clear();
        self.tasks.clear();
        self.paused = false;
    }

    /// Clears runtime composite/task state so the next tick restarts cleanly from the root
    /// (`APrimalDinoCharacter::ProcessOrderAttackTarget` BT reboot without an active `BtContext`).
    pub fn reset(&mut self) {
        self.composites.clear();
        self.tasks.clear();
        self.paused = false;
    }

    /// Resets active execution state while preserving cooldown timers.
    pub fn abort_all<C: BtContext>(&mut self, tree: &BehaviorTreeAsset, bb: &mut Blackboard, ctx: &mut C) {
        self.abort_subtree(tree, tree.root, bb, ctx);
    }

    /// Advances the Behavior Tree by `dt` seconds (`UBehaviorTreeComponent::TickComponent` `0x142261590`).
    pub fn tick<C: BtContext>(
        &mut self,
        tree: &BehaviorTreeAsset,
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) -> BtStatus {
        if self.paused || self.tick_dt_multiplier == 0.0 {
            return BtStatus::InProgress;
        }
        let eff_dt = if self.tick_dt_multiplier > 1.0 {
            dt * self.tick_dt_multiplier
        } else {
            dt
        };
        self.elapsed_time += eff_dt as f64;
        self.tick_count += 1;

        if !tree.root_decorators.is_empty() {
            let dummy_state = ChildRuntimeState::default();
            if !self.eval_decorators(
                &tree.root_decorators,
                &tree.root_decorator_ops,
                &dummy_state,
                bb,
                ctx,
            ) {
                self.abort_subtree(tree, tree.root, bb, ctx);
                return BtStatus::Failed;
            }
        }

        self.tick_node(tree, tree.root, bb, ctx, rng, eff_dt)
    }

    fn tick_node<C: BtContext>(
        &mut self,
        tree: &BehaviorTreeAsset,
        node_id: BtNodeId,
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) -> BtStatus {
        match tree.node(node_id) {
            BtNode::Composite(comp) => self.tick_composite(tree, node_id, comp, bb, ctx, rng, dt),
            BtNode::Task(task) => self.tick_task(node_id, task, bb, ctx, rng, dt),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_composite<C: BtContext>(
        &mut self,
        tree: &BehaviorTreeAsset,
        node_id: BtNodeId,
        comp: &super::asset::CompositeNode,
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) -> BtStatus {
        self.composites
            .entry(node_id)
            .or_insert_with(|| CompositeState::new(comp.services.len()));

        // Tick attached services before evaluating observers/children so service-updated BB keys
        // take effect on the same tick (matching UE 4.5 BTService execution).
        self.tick_composite_services(node_id, &comp.services, bb, ctx, rng, dt);

        match comp.kind {
            CompositeKind::Selector | CompositeKind::Sequence => {
                self.tick_selector_or_sequence(tree, node_id, comp, bb, ctx, rng, dt)
            }
            CompositeKind::SimpleParallel { finish_mode } => {
                self.tick_simple_parallel(tree, node_id, comp, finish_mode, bb, ctx, rng, dt)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_selector_or_sequence<C: BtContext>(
        &mut self,
        tree: &BehaviorTreeAsset,
        node_id: BtNodeId,
        comp: &super::asset::CompositeNode,
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) -> BtStatus {
        let is_selector = matches!(comp.kind, CompositeKind::Selector);

        // Step 1: Check observer aborts (LowerPriority on earlier siblings, Self/Both on active child)
        // and TimeLimit expiry on the active child.
        if let Some(active_idx) = self.composites.get(&node_id).and_then(|s| s.active_child) {
            // 1a. Check higher-priority siblings [0..active_idx) with LowerPriority or Both.
            let mut preempt_idx = None;
            for hi in 0..active_idx {
                if let Some(child_spec) = comp.children.get(hi) {
                    let triggered = self.check_lower_priority_abort(node_id, hi, child_spec, bb, ctx);
                    if triggered {
                        preempt_idx = Some(hi);
                        break;
                    }
                }
            }
            if let Some(hi) = preempt_idx {
                let old_child = comp.children[active_idx].child;
                self.abort_subtree(tree, old_child, bb, ctx);
                self.on_child_exit(node_id, active_idx, &comp.children[active_idx], bb);
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = Some(hi);
                }
                self.abort_count += 1;
            } else {
                // 1b. Check Self/Both observer abort on active child itself.
                let self_abort = self.check_self_abort(node_id, active_idx, &comp.children[active_idx], bb, ctx);
                // 1c. Check TimeLimit on active child.
                let time_limit_hit = self.advance_time_limit(node_id, active_idx, &comp.children[active_idx], bb, dt);
                if self_abort || time_limit_hit {
                    let old_child = comp.children[active_idx].child;
                    self.abort_subtree(tree, old_child, bb, ctx);
                    self.on_child_exit(node_id, active_idx, &comp.children[active_idx], bb);
                    self.abort_count += 1;
                    let force_success = has_force_success(&comp.children[active_idx]);
                    if is_selector {
                        if force_success {
                            if let Some(st) = self.composites.get_mut(&node_id) {
                                st.active_child = None;
                            }
                            return BtStatus::Succeeded;
                        }
                        // Selector advances to next sibling after active_idx.
                        if let Some(st) = self.composites.get_mut(&node_id) {
                            st.active_child = Some(active_idx + 1);
                        }
                    } else if force_success {
                        if let Some(st) = self.composites.get_mut(&node_id) {
                            st.active_child = Some(active_idx + 1);
                        }
                    } else {
                        // Sequence fails when an active child aborts / times out.
                        if let Some(st) = self.composites.get_mut(&node_id) {
                            st.active_child = None;
                        }
                        return BtStatus::Failed;
                    }
                }
            }
        }

        // Step 2: Execute from active_child (or 0 if fresh).
        let mut idx = self
            .composites
            .get(&node_id)
            .and_then(|s| s.active_child)
            .unwrap_or(0);

        while idx < comp.children.len() {
            let child_spec = &comp.children[idx];
            let was_active = self
                .composites
                .get(&node_id)
                .and_then(|s| s.active_child)
                == Some(idx);

            // Evaluate entry decorators when entering a child (or if not yet running).
            if !was_active {
                let cstate = self
                    .composites
                    .get(&node_id)
                    .and_then(|s| s.children_state.get(&idx))
                    .cloned()
                    .unwrap_or_default();
                let passed = self.eval_decorators(
                    &child_spec.decorators,
                    &child_spec.decorator_ops,
                    &cstate,
                    bb,
                    ctx,
                );
                // Snapshot observer revisions so LowerPriority/Self aborts know the baseline.
                self.snapshot_observers(node_id, idx, child_spec, bb, ctx);
                if !passed {
                    if is_selector {
                        idx += 1;
                        continue;
                    } else {
                        if let Some(st) = self.composites.get_mut(&node_id) {
                            st.active_child = None;
                        }
                        return BtStatus::Failed;
                    }
                }
                // Fresh entry: latch TimeLimit (`UBTDecorator_TimeLimit::OnBecomeRelevant` @ 0x142275760)
                // and reset per-activation timers/loops.
                let captured_limit = capture_time_limit(child_spec, bb);
                if let Some(st) = self.composites.get_mut(&node_id) {
                    let cs = st.children_state.entry(idx).or_default();
                    cs.time_limit_elapsed = 0.0;
                    cs.time_limit_captured = captured_limit;
                    cs.loop_count = 0;
                    st.active_child = Some(idx);
                }
            }

            let mut status = self.tick_node(tree, child_spec.child, bb, ctx, rng, dt);
            if status == BtStatus::InProgress {
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = Some(idx);
                }
                return BtStatus::InProgress;
            }

            // Apply ForceSuccess decorator.
            if status == BtStatus::Failed && has_force_success(child_spec) {
                status = BtStatus::Succeeded;
            }

            // Apply Loop decorator (re-runs child while loop count remains).
            if let Some((num_loops, infinite)) = find_loop_decorator(child_spec) {
                let should_continue = if let Some(st) = self.composites.get_mut(&node_id) {
                    let cs = st.children_state.entry(idx).or_default();
                    cs.loop_count += 1;
                    infinite || cs.loop_count < num_loops
                } else {
                    false
                };
                if should_continue {
                    // Stay on this child and return InProgress so loops don't spin infinitely in one tick.
                    return BtStatus::InProgress;
                }
            }

            // Child finished: arm cooldown decorators and clear active child.
            self.on_child_exit(node_id, idx, child_spec, bb);

            if is_selector {
                if status == BtStatus::Succeeded {
                    if let Some(st) = self.composites.get_mut(&node_id) {
                        st.active_child = None;
                    }
                    return BtStatus::Succeeded;
                }
                idx += 1;
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = None;
                }
            } else {
                if status != BtStatus::Succeeded {
                    if let Some(st) = self.composites.get_mut(&node_id) {
                        st.active_child = None;
                    }
                    return BtStatus::Failed;
                }
                idx += 1;
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = None;
                }
            }
        }

        if let Some(st) = self.composites.get_mut(&node_id) {
            st.active_child = None;
        }
        if is_selector { BtStatus::Failed } else { BtStatus::Succeeded }
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_simple_parallel<C: BtContext>(
        &mut self,
        tree: &BehaviorTreeAsset,
        node_id: BtNodeId,
        comp: &super::asset::CompositeNode,
        finish_mode: ParallelFinishMode,
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) -> BtStatus {
        if comp.children.is_empty() {
            return BtStatus::Succeeded;
        }
        let main_child = &comp.children[0];
        let bg_child = comp.children.get(1);

        let main_already = self.composites.get(&node_id).and_then(|s| s.parallel_main_result);
        let main_res = if let Some(prev) = main_already {
            prev
        } else {
            let cstate = self
                .composites
                .get(&node_id)
                .and_then(|s| s.children_state.get(&0))
                .cloned()
                .unwrap_or_default();
            if self.composites.get(&node_id).and_then(|s| s.active_child).is_none()
                && !self.eval_decorators(&main_child.decorators, &main_child.decorator_ops, &cstate, bb, ctx)
            {
                return BtStatus::Failed;
            }
            if let Some(st) = self.composites.get_mut(&node_id) {
                st.active_child = Some(0);
            }
            self.tick_node(tree, main_child.child, bb, ctx, rng, dt)
        };

        if main_res == BtStatus::InProgress {
            // Tick background branch alongside main task.
            if let Some(bg) = bg_child {
                let cstate = self
                    .composites
                    .get(&node_id)
                    .and_then(|s| s.children_state.get(&1))
                    .cloned()
                    .unwrap_or_default();
                let bg_running = self.composites.get(&node_id).is_some_and(|s| s.parallel_bg_running);
                let bg_ok = bg_running
                    || self.eval_decorators(&bg.decorators, &bg.decorator_ops, &cstate, bb, ctx);
                if bg_ok {
                    let bg_res = self.tick_node(tree, bg.child, bb, ctx, rng, dt);
                    if let Some(st) = self.composites.get_mut(&node_id) {
                        st.parallel_bg_running = bg_res == BtStatus::InProgress;
                    }
                }
            }
            return BtStatus::InProgress;
        }

        // Main task finished!
        match finish_mode {
            ParallelFinishMode::AbortBackground => {
                if let Some(bg) = bg_child {
                    self.abort_subtree(tree, bg.child, bb, ctx);
                }
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = None;
                    st.parallel_main_result = None;
                    st.parallel_bg_running = false;
                }
                main_res
            }
            ParallelFinishMode::WaitForBackground => {
                if let Some(bg) = bg_child
                    && self.composites.get(&node_id).is_some_and(|s| s.parallel_bg_running)
                {
                    let bg_res = self.tick_node(tree, bg.child, bb, ctx, rng, dt);
                    if bg_res == BtStatus::InProgress {
                        if let Some(st) = self.composites.get_mut(&node_id) {
                            st.parallel_main_result = Some(main_res);
                        }
                        return BtStatus::InProgress;
                    }
                }
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = None;
                    st.parallel_main_result = None;
                    st.parallel_bg_running = false;
                }
                main_res
            }
        }
    }

    fn tick_task<C: BtContext>(
        &mut self,
        node_id: BtNodeId,
        task: &TaskNode,
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) -> BtStatus {
        self.tick_task_services(node_id, &task.services, bb, ctx, rng, dt);

        match &task.kind {
            TaskKind::Wait { wait_time_s, random_deviation_s } => {
                let st = self.tasks.entry(node_id).or_default();
                let rem = st.wait_remaining_s.get_or_insert_with(|| {
                    let dev = if *random_deviation_s > 0.0 {
                        rng.range_f32(-*random_deviation_s, *random_deviation_s)
                    } else {
                        0.0
                    };
                    (*wait_time_s + dev).max(0.0)
                });
                *rem -= dt;
                if *rem <= 0.0 {
                    st.wait_remaining_s = None;
                    BtStatus::Succeeded
                } else {
                    BtStatus::InProgress
                }
            }
            TaskKind::MoveTo { target_key, acceptable_radius, acceptable_radius_key, direct_move } => {
                let radius = acceptable_radius_key
                    .as_deref()
                    .and_then(|k| bb.get_float(k))
                    .unwrap_or(*acceptable_radius);
                ctx.tick_move_to(bb, target_key, radius, *direct_move, dt)
            }
            TaskKind::RotateToFace { target_key, precision_deg } => {
                ctx.tick_rotate_to_face(bb, target_key, *precision_deg, dt)
            }
            TaskKind::RunEqs { query_name, result_key } => {
                ctx.run_eqs(bb, query_name, result_key)
            }
            TaskKind::RunBehavior { subtree_name, controller_property } => {
                let subtree = ctx
                    .resolve_subtree(subtree_name, controller_property.as_deref())
                    .cloned();
                let Some(sub_asset) = subtree else {
                    return BtStatus::Failed;
                };
                let key = controller_property
                    .as_deref()
                    .unwrap_or(subtree_name)
                    .to_string();
                let st = self.tasks.entry(node_id).or_default();
                if st.active_subtree_key.as_deref() != Some(key.as_str()) {
                    st.subtree_runner = Some(Box::new(BehaviorTreeRunner::new()));
                    st.active_subtree_key = Some(key);
                }
                let runner = st.subtree_runner.get_or_insert_with(|| Box::new(BehaviorTreeRunner::new()));
                let res = runner.tick(&sub_asset, bb, ctx, rng, dt);
                if res != BtStatus::InProgress {
                    st.subtree_runner = None;
                    st.active_subtree_key = None;
                }
                res
            }
            TaskKind::Custom { class_name, params } => {
                ctx.tick_custom_task(bb, class_name, &task.name, params, dt)
            }
        }
    }

    fn abort_subtree<C: BtContext>(
        &mut self,
        tree: &BehaviorTreeAsset,
        node_id: BtNodeId,
        bb: &mut Blackboard,
        ctx: &mut C,
    ) {
        match tree.node(node_id) {
            BtNode::Composite(comp) => {
                let active = self.composites.get(&node_id).and_then(|s| s.active_child);
                if let Some(ci) = active
                    && let Some(child_spec) = comp.children.get(ci)
                {
                    self.abort_subtree(tree, child_spec.child, bb, ctx);
                }
                if matches!(comp.kind, CompositeKind::SimpleParallel { .. })
                    && comp.children.len() > 1
                {
                    self.abort_subtree(tree, comp.children[1].child, bb, ctx);
                }
                if let Some(st) = self.composites.get_mut(&node_id) {
                    st.active_child = None;
                    st.parallel_main_result = None;
                    st.parallel_bg_running = false;
                    for t in &mut st.service_timers {
                        t.activated = false;
                    }
                }
            }
            BtNode::Task(task) => {
                if let Some(st) = self.tasks.get_mut(&node_id) {
                    st.wait_remaining_s = None;
                    st.subtree_runner = None;
                    st.active_subtree_key = None;
                    for t in &mut st.service_timers {
                        t.activated = false;
                    }
                }
                ctx.abort_task(bb, &task.name);
            }
        }
    }

    fn tick_composite_services<C: BtContext>(
        &mut self,
        node_id: BtNodeId,
        services: &[ServiceNode],
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) {
        if services.is_empty() {
            return;
        }
        let st = self
            .composites
            .entry(node_id)
            .or_insert_with(|| CompositeState::new(services.len()));
        if st.service_timers.len() != services.len() {
            st.service_timers
                .resize(services.len(), ServiceTimer { remaining_s: 0.0, activated: false });
        }
        for (i, svc) in services.iter().enumerate() {
            let timer = &mut st.service_timers[i];
            let fire = if !timer.activated {
                timer.activated = true;
                true
            } else {
                timer.remaining_s -= dt;
                timer.remaining_s <= 0.0
            };
            if fire {
                let dev = if svc.random_deviation_s > 0.0 {
                    rng.range_f32(-svc.random_deviation_s, svc.random_deviation_s)
                } else {
                    0.0
                };
                timer.remaining_s = (svc.interval_s + dev).max(0.001);
                ctx.tick_service(bb, &svc.class_name, &svc.name, &svc.params, dt);
            }
        }
    }

    fn tick_task_services<C: BtContext>(
        &mut self,
        node_id: BtNodeId,
        services: &[ServiceNode],
        bb: &mut Blackboard,
        ctx: &mut C,
        rng: &mut DetRng,
        dt: f32,
    ) {
        if services.is_empty() {
            return;
        }
        let st = self.tasks.entry(node_id).or_default();
        if st.service_timers.len() != services.len() {
            st.service_timers
                .resize(services.len(), ServiceTimer { remaining_s: 0.0, activated: false });
        }
        for (i, svc) in services.iter().enumerate() {
            let timer = &mut st.service_timers[i];
            let fire = if !timer.activated {
                timer.activated = true;
                true
            } else {
                timer.remaining_s -= dt;
                timer.remaining_s <= 0.0
            };
            if fire {
                let dev = if svc.random_deviation_s > 0.0 {
                    rng.range_f32(-svc.random_deviation_s, svc.random_deviation_s)
                } else {
                    0.0
                };
                timer.remaining_s = (svc.interval_s + dev).max(0.001);
                ctx.tick_service(bb, &svc.class_name, &svc.name, &svc.params, dt);
            }
        }
    }

    fn eval_single_decorator<C: BtContext>(
        &self,
        dec: &DecoratorNode,
        dec_idx: usize,
        cstate: &ChildRuntimeState,
        bb: &Blackboard,
        ctx: &mut C,
    ) -> bool {
        let raw = match &dec.kind {
            DecoratorKind::Blackboard {
                key,
                op,
                int_value,
                float_value,
                string_value,
                ..
            } => eval_blackboard_condition(bb, key, *op, *int_value, *float_value, string_value),
            DecoratorKind::Cooldown { cooldown_s, cooldown_key } => {
                // Matches `UBTDecorator_Cooldown::CalculateRawConditionValue` (@ 0x142273740):
                // read `CoolDownTimeKey` from Blackboard only when `cooldown_s == 0.0`, and check
                // `cooldown <= (now - last_deactivation_time)`.
                let cd = resolve_cooldown_duration(*cooldown_s, cooldown_key.as_deref(), bb);
                let last_deact = cstate
                    .cooldown_last_deactivation
                    .get(&dec_idx)
                    .copied()
                    .unwrap_or(f64::NEG_INFINITY);
                (self.elapsed_time - last_deact) >= cd as f64
            }
            DecoratorKind::TimeLimit { .. }
            | DecoratorKind::ForceSuccess
            | DecoratorKind::Loop { .. } => true,
            DecoratorKind::Custom { class_name, params } => {
                ctx.eval_custom_decorator(bb, class_name, &dec.name, params)
            }
        };
        if dec.inverse_condition { !raw } else { raw }
    }

    fn eval_decorators<C: BtContext>(
        &self,
        decs: &[DecoratorNode],
        ops: &[DecoratorLogicOp],
        cstate: &ChildRuntimeState,
        bb: &Blackboard,
        ctx: &mut C,
    ) -> bool {
        if decs.is_empty() {
            return true;
        }
        if ops.is_empty() {
            return decs
                .iter()
                .enumerate()
                .all(|(i, d)| self.eval_single_decorator(d, i, cstate, bb, ctx));
        }
        // Evaluate UE 4.5 prefix expression ops (`FBTDecoratorLogic`).
        let mut cursor = 0usize;
        eval_logic_ops(ops, &mut cursor, &mut |idx| {
            decs.get(idx as usize)
                .map(|d| self.eval_single_decorator(d, idx as usize, cstate, bb, ctx))
                .unwrap_or(true)
        })
    }

    fn snapshot_observers<C: BtContext>(
        &mut self,
        node_id: BtNodeId,
        child_idx: usize,
        child_spec: &CompositeChild,
        bb: &Blackboard,
        ctx: &mut C,
    ) {
        let mut snaps = Vec::new();
        let cstate = self
            .composites
            .get(&node_id)
            .and_then(|s| s.children_state.get(&child_idx))
            .cloned()
            .unwrap_or_default();
        for (di, dec) in child_spec.decorators.iter().enumerate() {
            if let DecoratorKind::Blackboard { key, .. } = &dec.kind {
                let rev = bb.key_revision(key);
                let res = self.eval_single_decorator(dec, di, &cstate, bb, ctx);
                snaps.push((di, rev, res));
            }
        }
        if let Some(st) = self.composites.get_mut(&node_id) {
            let cs = st.children_state.entry(child_idx).or_default();
            for (di, rev, res) in snaps {
                cs.observer_state.insert(di, (rev, res));
            }
        }
    }

    fn check_lower_priority_abort<C: BtContext>(
        &mut self,
        node_id: BtNodeId,
        child_idx: usize,
        child_spec: &CompositeChild,
        bb: &Blackboard,
        ctx: &mut C,
    ) -> bool {
        let has_lp = child_spec
            .decorators
            .iter()
            .any(|d| d.flow_abort_mode.aborts_lower_priority());
        if !has_lp {
            return false;
        }
        let cstate = self
            .composites
            .get(&node_id)
            .and_then(|s| s.children_state.get(&child_idx))
            .cloned()
            .unwrap_or_default();

        let mut observer_fired = false;
        let mut updates = Vec::new();
        let mut cd_restarted = Vec::new();
        for (di, dec) in child_spec.decorators.iter().enumerate() {
            if !dec.flow_abort_mode.aborts_lower_priority() {
                continue;
            }
            match &dec.kind {
                DecoratorKind::Blackboard { key, notify_observer, .. } => {
                    let rev = bb.key_revision(key);
                    let now_res = self.eval_single_decorator(dec, di, &cstate, bb, ctx);
                    let (prev_rev, prev_res) = cstate.observer_state.get(&di).copied().unwrap_or((0, false));
                    if rev != prev_rev {
                        updates.push((di, rev, now_res));
                        match notify_observer {
                            BlackboardNotifyObserver::ResultChange => {
                                if now_res && !prev_res {
                                    observer_fired = true;
                                }
                            }
                            BlackboardNotifyObserver::ValueChange => {
                                if now_res {
                                    observer_fired = true;
                                }
                            }
                        }
                    }
                }
                DecoratorKind::Cooldown { cooldown_s, cooldown_key } => {
                    // Matches `UBTDecorator_Cooldown::TickNode` (@ 0x142273900): when a
                    // LowerPriority/Both cooldown expires, request execution once.
                    let already = cstate.cooldown_requested_restart.get(&di).copied().unwrap_or(false);
                    if !already {
                        let cd = resolve_cooldown_duration(*cooldown_s, cooldown_key.as_deref(), bb);
                        let last_deact = cstate
                            .cooldown_last_deactivation
                            .get(&di)
                            .copied()
                            .unwrap_or(f64::NEG_INFINITY);
                        if (self.elapsed_time - last_deact) >= cd as f64 {
                            cd_restarted.push(di);
                            observer_fired = true;
                        }
                    }
                }
                _ => {
                    // Custom decorator with LowerPriority: evaluate dynamically.
                    if self.eval_single_decorator(dec, di, &cstate, bb, ctx) {
                        observer_fired = true;
                    }
                }
            }
        }
        if let Some(st) = self.composites.get_mut(&node_id) {
            let cs = st.children_state.entry(child_idx).or_default();
            for (di, rev, res) in updates {
                cs.observer_state.insert(di, (rev, res));
            }
            for di in cd_restarted {
                cs.cooldown_requested_restart.insert(di, true);
            }
        }
        if !observer_fired {
            return false;
        }
        // Only preempt if ALL decorators on this higher-priority child now pass.
        self.eval_decorators(&child_spec.decorators, &child_spec.decorator_ops, &cstate, bb, ctx)
    }

    fn check_self_abort<C: BtContext>(
        &mut self,
        node_id: BtNodeId,
        child_idx: usize,
        child_spec: &CompositeChild,
        bb: &Blackboard,
        ctx: &mut C,
    ) -> bool {
        let has_self = child_spec
            .decorators
            .iter()
            .any(|d| d.flow_abort_mode.aborts_self());
        if !has_self {
            return false;
        }
        let cstate = self
            .composites
            .get(&node_id)
            .and_then(|s| s.children_state.get(&child_idx))
            .cloned()
            .unwrap_or_default();

        let mut value_change_abort = false;
        let mut result_change_abort = false;
        let mut updates = Vec::new();
        for (di, dec) in child_spec.decorators.iter().enumerate() {
            if !dec.flow_abort_mode.aborts_self() {
                continue;
            }
            if let DecoratorKind::Blackboard { key, notify_observer, .. } = &dec.kind {
                let rev = bb.key_revision(key);
                let now_res = self.eval_single_decorator(dec, di, &cstate, bb, ctx);
                let (prev_rev, prev_res) = cstate.observer_state.get(&di).copied().unwrap_or((rev, true));
                if rev != prev_rev {
                    updates.push((di, rev, now_res));
                    match notify_observer {
                        BlackboardNotifyObserver::ResultChange => {
                            if !now_res && prev_res {
                                result_change_abort = true;
                            }
                        }
                        BlackboardNotifyObserver::ValueChange => {
                            value_change_abort = true;
                        }
                    }
                } else if !now_res {
                    result_change_abort = true;
                }
            } else if !self.eval_single_decorator(dec, di, &cstate, bb, ctx) {
                result_change_abort = true;
            }
        }
        if let Some(st) = self.composites.get_mut(&node_id) {
            let cs = st.children_state.entry(child_idx).or_default();
            for (di, rev, res) in updates {
                cs.observer_state.insert(di, (rev, res));
            }
        }
        if value_change_abort {
            return true;
        }
        if result_change_abort {
            // If compound DecoratorOps (e.g. OR/NOT) are present, only abort when the combined
            // condition actually evaluates to false (`UBTDecorator_Blackboard::OnBlackboardChange`).
            if child_spec.decorator_ops.is_empty() {
                return true;
            }
            return !self.eval_decorators(&child_spec.decorators, &child_spec.decorator_ops, &cstate, bb, ctx);
        }
        false
    }

    fn advance_time_limit(
        &mut self,
        node_id: BtNodeId,
        child_idx: usize,
        child_spec: &CompositeChild,
        bb: &Blackboard,
        dt: f32,
    ) -> bool {
        if let Some(st) = self.composites.get_mut(&node_id) {
            let cs = st.children_state.entry(child_idx).or_default();
            let limit = match cs.time_limit_captured {
                Some(v) => v,
                None => match capture_time_limit(child_spec, bb) {
                    Some(v) => {
                        cs.time_limit_captured = Some(v);
                        v
                    }
                    None => return false,
                },
            };
            cs.time_limit_elapsed += dt;
            return cs.time_limit_elapsed >= limit;
        }
        false
    }

    fn on_child_exit(
        &mut self,
        node_id: BtNodeId,
        child_idx: usize,
        child_spec: &CompositeChild,
        _bb: &Blackboard,
    ) {
        let now = self.elapsed_time;
        if let Some(st) = self.composites.get_mut(&node_id) {
            let cs = st.children_state.entry(child_idx).or_default();
            cs.time_limit_elapsed = 0.0;
            cs.time_limit_captured = None;
            cs.loop_count = 0;
            for (di, dec) in child_spec.decorators.iter().enumerate() {
                if matches!(dec.kind, DecoratorKind::Cooldown { .. }) {
                    // Matches `UBTDecorator_Cooldown::OnNodeDeactivation` (@ 0x1422738b0):
                    // record deactivation timestamp and clear `bRequestedRestart`.
                    cs.cooldown_last_deactivation.insert(di, now);
                    cs.cooldown_requested_restart.insert(di, false);
                }
            }
        }
    }
}

/// Resolves `UBTDecorator_Cooldown` duration (`0x142273740`): uses `CoolDownTimeKey` only when
/// static `cooldown_s == 0.0`.
fn resolve_cooldown_duration(cooldown_s: f32, cooldown_key: Option<&str>, bb: &Blackboard) -> f32 {
    if cooldown_s == 0.0 {
        cooldown_key.and_then(|k| bb.get_float(k)).unwrap_or(0.0)
    } else {
        cooldown_s
    }
}

/// Latches `UBTDecorator_TimeLimit` duration on child entry (`0x142275760`).
fn capture_time_limit(child_spec: &CompositeChild, bb: &Blackboard) -> Option<f32> {
    let mut min_limit = f32::INFINITY;
    for dec in &child_spec.decorators {
        if let DecoratorKind::TimeLimit { time_limit_s, time_limit_key } = &dec.kind {
            let lim = time_limit_key
                .as_deref()
                .and_then(|k| bb.get_float(k))
                .unwrap_or(*time_limit_s);
            min_limit = min_limit.min(lim);
        }
    }
    min_limit.is_finite().then_some(min_limit)
}

fn has_force_success(child: &CompositeChild) -> bool {
    child
        .decorators
        .iter()
        .any(|d| matches!(d.kind, DecoratorKind::ForceSuccess))
}

fn find_loop_decorator(child: &CompositeChild) -> Option<(i32, bool)> {
    child.decorators.iter().find_map(|d| match d.kind {
        DecoratorKind::Loop { num_loops, infinite } => Some((num_loops, infinite)),
        _ => None,
    })
}

fn eval_logic_ops(
    ops: &[DecoratorLogicOp],
    cursor: &mut usize,
    test: &mut impl FnMut(u16) -> bool,
) -> bool {
    let Some(&op) = ops.get(*cursor) else {
        return true;
    };
    *cursor += 1;
    match op {
        DecoratorLogicOp::Test(idx) => test(idx),
        DecoratorLogicOp::Not => !eval_logic_ops(ops, cursor, test),
        DecoratorLogicOp::And(n) => {
            let mut acc = true;
            for _ in 0..n {
                let v = eval_logic_ops(ops, cursor, test);
                acc = acc && v;
            }
            acc
        }
        DecoratorLogicOp::Or(n) => {
            let mut acc = false;
            for _ in 0..n {
                let v = eval_logic_ops(ops, cursor, test);
                acc = acc || v;
            }
            acc
        }
    }
}

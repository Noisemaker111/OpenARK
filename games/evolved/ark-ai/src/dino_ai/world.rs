use super::*;

pub(super) struct DinoBtContext<'a> {
    pub(super) ctrl: &'a mut DinoAIController,
    pub(super) nav: &'a NavMesh,
    pub(super) world_actors: &'a [PerceivableActor],
    pub(super) now: f64,
    pub(super) attacks_out: &'a mut Vec<DinoAttackEvent>,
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
                let flee_goal = self.ctrl.config.habitat.clamp_position(flee_goal);
                let speed = self.ctrl.config.move_speed_cm_s * self.ctrl.config.sprint_multiplier;
                let _ = self.ctrl.move_along_navmesh(self.nav, flee_goal, 120.0, speed, dt);
                if self.now >= self.ctrl.flee_until_time {
                    // `OnMoveCompleted` (`0x1405cb9c0`): restore any buff flee duration override.
                    self.ctrl.buff_flee_duration_override_s = None;
                    self.ctrl.last_forced_flee_time = -1000.0;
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
                    self.ctrl.desired_forward = Some(to_target);
                }
                if self.ctrl.pos.dist(tpos) > self.ctrl.config.attack_range_cm {
                    bb.set_bool("WithinAttackRange", false);
                    return BtStatus::Failed;
                }
                if self.now - self.ctrl.last_attack_time >= self.ctrl.config.attack_interval_s as f64 {
                    self.ctrl.last_attack_time = self.now;
                    self.ctrl.last_executed_attack_time = self.now;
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
                let dist_3d = self.ctrl.pos.dist(fpos);
                if dist_3d > self.ctrl.config.tamed_max_follow_distance_cm {
                    self.ctrl.state = DinoAiState::Idle;
                    self.ctrl.velocity = Vec3::ZERO;
                    self.ctrl.active_path.clear();
                    return BtStatus::InProgress;
                }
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
                // `APawn::IsWithinTether` (`0x14261c6f0`) + `GetWanderAroundActorDestination`
                // (`0x1405b6cd0`): if outside tether, return to center; else clamp inside tether.
                if let Some(tether) = self.ctrl.tether
                    && tether.is_active()
                    && !tether.is_within(self.ctrl.pos)
                {
                    let center =
                        self.ctrl.config.habitat.clamp_position(tether.center);
                    bb.set_vector("NavigationTargetPoint", center);
                    return BtStatus::Succeeded;
                }
                let query = NavQuery::new(self.nav);
                let filter = QueryFilter::default();
                let ext = Vec3::new(400.0, 400.0, 500.0);
                let raw_dest = if let Some(sp) = query.find_nearest_poly(self.ctrl.pos, ext, &filter)
                {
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
                    let r = self.ctrl.rng.range_f32(
                        self.ctrl.config.wander_fixed_distance_cm,
                        self.ctrl.config.wander_radius_cm.max(self.ctrl.config.wander_fixed_distance_cm),
                    );
                    Vec3::new(
                        self.ctrl.pos.x + ang.cos() * r,
                        self.ctrl.pos.y + ang.sin() * r,
                        self.ctrl.pos.z,
                    )
                };
                let dest = self.ctrl.tether.map_or(raw_dest, |t| t.clamp_point(raw_dest));
                let dest = self.ctrl.config.habitat.clamp_position(dest);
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

    /// `APrimalDinoAIController::AddToAggro` (`0x1405b0bf0`) pack/neighbor call-for-help.
    ///
    /// - Wild victim notifies wild neighbors within `aggro_notify_neighbors_range_cm` (`3500 cm`)
    ///   sharing `species_tag` + `team` (or listed in `notify_neighbor_species`).
    /// - Tamed victim notifies tamed neighbors sharing `owner_tribe`.
    /// - Applies linear/power distance falloff `(1.0 - clamp(dist / range, 0, 1))^falloff` and
    ///   `mate_boost_aggro_notify_neighbors_multiplier` (`1.45x`) for opposite-sex same-species
    ///   neighbors.
    /// - Does NOT recurse (`bNotifyNeighbors = false`).
    #[allow(clippy::too_many_arguments)]
    pub fn notify_neighbors_aggro(
        &mut self,
        now: f64,
        caller_idx: usize,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        base_aggro: f32,
    ) -> usize {
        if base_aggro <= 0.0 || caller_idx >= self.dinos.len() {
            return 0;
        }
        let caller_id = self.dinos[caller_idx].id;
        let caller_pos = self.dinos[caller_idx].pos;
        let caller_team = self.dinos[caller_idx].team;
        let caller_tamed = self.dinos[caller_idx].is_tamed;
        let caller_tribe = self.dinos[caller_idx].owner_tribe;
        let caller_species = self.dinos[caller_idx].config.species_tag;
        let caller_female = self.dinos[caller_idx].is_female;
        let range = self.dinos[caller_idx].config.aggro_notify_neighbors_range_cm;
        let mult = self.dinos[caller_idx].config.aggro_notify_neighbors_multiplier;
        let falloff = self.dinos[caller_idx].config.aggro_notify_neighbors_range_falloff;
        let mate_mult = self.dinos[caller_idx].config.mate_boost_aggro_notify_neighbors_multiplier;
        let extra_species = self.dinos[caller_idx].config.notify_neighbor_species.clone();
        let force_aggro_until = if !caller_tamed
            && self.dinos[caller_idx].config.damaged_force_aggro_interval_s > 0.0
        {
            Some(self.dinos[caller_idx].forced_aggro_until_time)
        } else {
            None
        };

        if range <= 0.0 || mult <= 0.0 {
            return 0;
        }

        let mut notified = 0usize;
        for (idx, neighbor) in self.dinos.iter_mut().enumerate() {
            if idx == caller_idx
                || neighbor.id == caller_id
                || neighbor.id == attacker_id
                || !neighbor.is_alive()
                || neighbor.is_unconscious()
                || neighbor.stasised
                || !neighbor.team.is_hostile_to(attacker_team)
            {
                continue;
            }
            let eligible = if caller_tamed {
                neighbor.is_tamed && caller_tribe.is_some() && neighbor.owner_tribe == caller_tribe
            } else {
                !neighbor.is_tamed
                    && neighbor.team == caller_team
                    && (neighbor.config.species_tag == caller_species
                        || extra_species.contains(&neighbor.config.species_tag))
            };
            if !eligible {
                continue;
            }
            let dist = caller_pos.dist(neighbor.pos);
            if dist >= range {
                continue;
            }
            let dist_scale = (1.0 - (dist / range).clamp(0.0, 1.0)).powf(falloff);
            let same_species_opposite_sex = neighbor.config.species_tag == caller_species
                && neighbor.is_female != caller_female;
            let mate_scale = if same_species_opposite_sex { mate_mult } else { 1.0 };
            let add_amount = base_aggro * mult * dist_scale * mate_scale;
            if add_amount > 0.0 {
                neighbor.add_to_aggro(now, attacker_id, add_amount, false);
                neighbor.perception.notify_damage(
                    now,
                    neighbor.id,
                    attacker_id,
                    attacker_team,
                    attacker_pos,
                    (add_amount * 10.0).max(1.0),
                );
                if let Some(until) = force_aggro_until {
                    neighbor.forced_aggro_until_time = neighbor.forced_aggro_until_time.max(until);
                }
                notified += 1;
            }
        }
        notified
    }

    /// Applies damage to `victim_id` and broadcasts `AddToAggro` neighbor call-for-help.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_damage_with_pack_notify(
        &mut self,
        now: f64,
        victim_id: ActorId,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        damage: f32,
        torpor_damage: f32,
    ) -> usize {
        let Some(victim_idx) = self.dinos.iter().position(|d| d.id == victim_id) else {
            return 0;
        };
        let aggro_delta = self.dinos[victim_idx].apply_damage(
            now,
            attacker_id,
            attacker_team,
            attacker_pos,
            damage,
            torpor_damage,
        );
        self.notify_neighbors_aggro(
            now,
            victim_idx,
            attacker_id,
            attacker_team,
            attacker_pos,
            aggro_delta,
        )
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

        // Apply attack damage to target dinos and notify pack/tribe neighbors.
        for ev in &new_attacks {
            let attacker_info = self
                .dinos
                .iter()
                .find(|d| d.id == ev.attacker)
                .map(|d| (d.team, d.pos));
            if let Some((ateam, apos)) = attacker_info {
                let _ = self.apply_damage_with_pack_notify(
                    ev.time,
                    ev.target,
                    ev.attacker,
                    ateam,
                    apos,
                    ev.damage,
                    0.0,
                );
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


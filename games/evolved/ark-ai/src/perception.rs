//! UE 4.5 AI Perception system: sight cone (with peripheral vision angle & lose-sight hysteresis),
//! hearing radius, damage stimuli, target memory decay, and deterministic threat ranking.

use std::collections::BTreeMap;

use crate::math::Vec3;

/// Unique actor identifier in the native server world.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActorId(pub u64);

/// Affiliation / targeting team (`TargetingTeam` in ARK).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetingTeam {
    Wild(u32),
    Tribe(u32),
}

impl TargetingTeam {
    pub fn is_hostile_to(self, other: Self) -> bool {
        match (self, other) {
            (TargetingTeam::Tribe(a), TargetingTeam::Tribe(b)) => a != b,
            (TargetingTeam::Wild(a), TargetingTeam::Wild(b)) => a != b,
            _ => true,
        }
    }
}

/// Sight sense configuration (`UAISenseConfig_Sight`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SightConfig {
    /// Distance (cm) at which a new target can be spotted.
    pub sight_radius: f32,
    /// Distance (cm) beyond which an already-seen target is lost (>= `sight_radius`).
    pub lose_sight_radius: f32,
    /// Half-angle of the vision cone in degrees (`90.0` = 180 deg hemisphere).
    pub peripheral_vision_half_angle_deg: f32,
    /// Memory retention after target leaves sight (seconds).
    pub max_age_s: f32,
}

impl Default for SightConfig {
    fn default() -> Self {
        Self {
            sight_radius: 2500.0,
            lose_sight_radius: 3200.0,
            peripheral_vision_half_angle_deg: 75.0,
            max_age_s: 12.0,
        }
    }
}

/// Hearing sense configuration (`UAISenseConfig_Hearing`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HearingConfig {
    pub hearing_range: f32,
    pub max_age_s: f32,
}

impl Default for HearingConfig {
    fn default() -> Self {
        Self { hearing_range: 1800.0, max_age_s: 8.0 }
    }
}

/// Damage sense configuration (`UAISenseConfig_Damage`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DamageConfig {
    pub max_age_s: f32,
    pub threat_per_damage: f32,
}

impl Default for DamageConfig {
    fn default() -> Self {
        Self { max_age_s: 20.0, threat_per_damage: 2.0 }
    }
}

/// Combined perception configuration for one AI controller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerceptionConfig {
    pub sight: SightConfig,
    pub hearing: HearingConfig,
    pub damage: DamageConfig,
    /// Threat lost per second while a target is not actively sensed.
    pub threat_decay_per_s: f32,
}

impl Default for PerceptionConfig {
    fn default() -> Self {
        Self {
            sight: SightConfig::default(),
            hearing: HearingConfig::default(),
            damage: DamageConfig::default(),
            threat_decay_per_s: 1.5,
        }
    }
}

/// Which sense last refreshed a perceived target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StimulusKind {
    Sight,
    Hearing,
    Damage,
}

/// Candidate actor visible/present in the world for perception evaluation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerceivableActor {
    pub id: ActorId,
    pub team: TargetingTeam,
    pub pos: Vec3,
    pub alive: bool,
}

/// Memory record for one perceived actor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerceivedTarget {
    pub id: ActorId,
    pub team: TargetingTeam,
    pub last_known_pos: Vec3,
    pub last_sensed_time: f64,
    pub currently_visible: bool,
    pub last_stimulus: StimulusKind,
    pub threat: f32,
}

/// Per-controller AI Perception state (`UAIPerceptionComponent`).
/// Uses `BTreeMap` keyed by `ActorId` so iteration and tie-breaking are 100% deterministic.
#[derive(Clone, Debug)]
pub struct PerceptionState {
    pub config: PerceptionConfig,
    targets: BTreeMap<ActorId, PerceivedTarget>,
}

impl Default for PerceptionState {
    fn default() -> Self {
        Self::new(PerceptionConfig::default())
    }
}

impl PerceptionState {
    pub fn new(config: PerceptionConfig) -> Self {
        Self { config, targets: BTreeMap::new() }
    }

    pub fn targets(&self) -> &BTreeMap<ActorId, PerceivedTarget> {
        &self.targets
    }

    pub fn get(&self, id: ActorId) -> Option<&PerceivedTarget> {
        self.targets.get(&id)
    }

    pub fn forget(&mut self, id: ActorId) {
        self.targets.remove(&id);
    }

    pub fn clear(&mut self) {
        self.targets.clear();
    }

    /// Evaluates sight cone against `candidates`. `los_clear(observer_pos, target_pos)` is called
    /// only when distance and FOV checks pass.
    pub fn update_sight(
        &mut self,
        now: f64,
        self_id: ActorId,
        self_team: TargetingTeam,
        observer_pos: Vec3,
        observer_forward: Vec3,
        candidates: &[PerceivableActor],
        mut los_clear: impl FnMut(Vec3, Vec3) -> bool,
    ) {
        let fwd = observer_forward.normalize_2d_or_zero();
        let cos_half = self
            .config
            .sight
            .peripheral_vision_half_angle_deg
            .clamp(0.0, 180.0)
            .to_radians()
            .cos();

        for target in self.targets.values_mut() {
            target.currently_visible = false;
        }

        for cand in candidates {
            if cand.id == self_id || !cand.alive || !self_team.is_hostile_to(cand.team) {
                continue;
            }
            let was_visible = self
                .targets
                .get(&cand.id)
                .is_some_and(|t| t.last_stimulus == StimulusKind::Sight && now - t.last_sensed_time < 0.5);
            let max_dist = if was_visible {
                self.config.sight.lose_sight_radius.max(self.config.sight.sight_radius)
            } else {
                self.config.sight.sight_radius
            };
            let delta = cand.pos.sub(observer_pos);
            let dist = delta.length();
            if dist > max_dist {
                continue;
            }
            // Close-proximity awareness (< 150 cm) always passes FOV, otherwise check sight cone.
            if dist > 150.0 && fwd.length_sq() > 1e-4 {
                let dir2d = delta.normalize_2d_or_zero();
                let dot = fwd.x * dir2d.x + fwd.y * dir2d.y;
                if dot < cos_half {
                    continue;
                }
            }
            if !los_clear(observer_pos, cand.pos) {
                continue;
            }

            let prox_threat = (1.0 - (dist / max_dist.max(1.0)).clamp(0.0, 1.0)) * 10.0 + 5.0;
            let entry = self.targets.entry(cand.id).or_insert(PerceivedTarget {
                id: cand.id,
                team: cand.team,
                last_known_pos: cand.pos,
                last_sensed_time: now,
                currently_visible: true,
                last_stimulus: StimulusKind::Sight,
                threat: 0.0,
            });
            entry.team = cand.team;
            entry.last_known_pos = cand.pos;
            entry.last_sensed_time = now;
            entry.currently_visible = true;
            entry.last_stimulus = StimulusKind::Sight;
            entry.threat = entry.threat.max(prox_threat);
        }
    }

    /// Processes a noise stimulus emitted at `sound_pos` with `loudness` multiplier (default 1.0).
    pub fn notify_hearing(
        &mut self,
        now: f64,
        self_id: ActorId,
        self_team: TargetingTeam,
        observer_pos: Vec3,
        source_id: ActorId,
        source_team: TargetingTeam,
        sound_pos: Vec3,
        loudness: f32,
    ) -> bool {
        if source_id == self_id || !self_team.is_hostile_to(source_team) {
            return false;
        }
        let range = self.config.hearing.hearing_range * loudness.max(0.0);
        let dist = observer_pos.dist(sound_pos);
        if dist > range {
            return false;
        }
        let entry = self.targets.entry(source_id).or_insert(PerceivedTarget {
            id: source_id,
            team: source_team,
            last_known_pos: sound_pos,
            last_sensed_time: now,
            currently_visible: false,
            last_stimulus: StimulusKind::Hearing,
            threat: 0.0,
        });
        entry.last_known_pos = sound_pos;
        entry.last_sensed_time = now;
        entry.last_stimulus = StimulusKind::Hearing;
        entry.threat = (entry.threat + 6.0 * loudness).min(1000.0);
        true
    }

    /// Processes a damage stimulus (`AISense_Damage`): immediately injects high threat regardless of FOV/range.
    pub fn notify_damage(
        &mut self,
        now: f64,
        self_id: ActorId,
        attacker_id: ActorId,
        attacker_team: TargetingTeam,
        attacker_pos: Vec3,
        damage: f32,
    ) {
        if attacker_id == self_id || damage <= 0.0 {
            return;
        }
        let add_threat = damage * self.config.damage.threat_per_damage + 25.0;
        let entry = self.targets.entry(attacker_id).or_insert(PerceivedTarget {
            id: attacker_id,
            team: attacker_team,
            last_known_pos: attacker_pos,
            last_sensed_time: now,
            currently_visible: false,
            last_stimulus: StimulusKind::Damage,
            threat: 0.0,
        });
        entry.team = attacker_team;
        entry.last_known_pos = attacker_pos;
        entry.last_sensed_time = now;
        entry.last_stimulus = StimulusKind::Damage;
        entry.threat += add_threat;
    }

    /// Decays unseen target threat and forgets expired targets whose age exceeds their sense's `max_age_s`.
    pub fn decay_memory(&mut self, now: f64, dt: f32) {
        let cfg = self.config;
        self.targets.retain(|_, t| {
            let max_age = match t.last_stimulus {
                StimulusKind::Sight => cfg.sight.max_age_s,
                StimulusKind::Hearing => cfg.hearing.max_age_s,
                StimulusKind::Damage => cfg.damage.max_age_s,
            };
            let age = (now - t.last_sensed_time) as f32;
            if !t.currently_visible {
                t.threat = (t.threat - cfg.threat_decay_per_s * dt).max(0.0);
            }
            age <= max_age
        });
    }

    /// Returns the highest-threat perceived target (deterministic tie-break by ascending `ActorId`).
    pub fn highest_threat_target(&self) -> Option<PerceivedTarget> {
        let mut best: Option<PerceivedTarget> = None;
        for &t in self.targets.values() {
            match best {
                None => best = Some(t),
                Some(b) => {
                    if t.threat > b.threat + 1e-4
                        || ((t.threat - b.threat).abs() <= 1e-4 && t.id < b.id)
                    {
                        best = Some(t);
                    }
                }
            }
        }
        best
    }
}

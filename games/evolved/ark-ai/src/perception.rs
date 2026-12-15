//! UE 4.5 AI Perception system (`UAIPerceptionComponent`, `UAISense_Sight`, `UAISense_Hearing`,
//! `UAISense_Damage`): 3D sight cone with `FAISightQuery::bLastResult` lose-sight hysteresis,
//! loudness-scaled squared hearing range & propagation delay, damage stimuli, explicit stimulus
//! aging (`AgeStimuli`), and deterministic threat ranking.

use std::collections::BTreeMap;

use crate::math::Vec3;

/// `UAISense_Hearing::Update` (`0x14229abf0`) sound-propagation delay coefficient:
/// `delay_s = dist_sq * (1.0 / 900_000.0)`.
pub const HEARING_DELAY_PER_CM_SQ_S: f32 = 1.111_111_1e-6;

/// Unique actor identifier in the native server world.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActorId(pub u64);

/// Affiliation / targeting team (`TargetingTeam` in ARK; `UPrimalGameData::CanTeamDamage` `0x14072f0b0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetingTeam {
    Wild(u32),
    Tribe(u32),
}

impl TargetingTeam {
    /// ARK `TargetingTeam` boundary (`UPrimalGameData::CanTeamDamage` `0x14072f0b0`):
    /// wild / named species teams are `< 50_000`, player / tribe teams are `>= 50_000`.
    pub const TAMED_TEAM_THRESHOLD: u32 = 50_000;

    #[inline]
    pub const fn is_wild(self) -> bool {
        matches!(self, TargetingTeam::Wild(_))
    }

    #[inline]
    pub const fn is_tribe(self) -> bool {
        matches!(self, TargetingTeam::Tribe(_))
    }

    /// Maps into ARK's flat `int32 TargetingTeam` namespace (`< 50_000` wild, `>= 50_000` tribe).
    #[inline]
    pub const fn raw_team_id(self) -> u32 {
        match self {
            TargetingTeam::Wild(id) => id,
            TargetingTeam::Tribe(id) => {
                if id >= Self::TAMED_TEAM_THRESHOLD {
                    id
                } else {
                    Self::TAMED_TEAM_THRESHOLD.saturating_add(id)
                }
            }
        }
    }

    #[inline]
    pub const fn from_raw_team_id(raw: u32) -> Self {
        if raw >= Self::TAMED_TEAM_THRESHOLD {
            TargetingTeam::Tribe(raw)
        } else {
            TargetingTeam::Wild(raw)
        }
    }

    pub fn is_hostile_to(self, other: Self) -> bool {
        match (self, other) {
            (TargetingTeam::Tribe(a), TargetingTeam::Tribe(b)) => a != b,
            (TargetingTeam::Wild(a), TargetingTeam::Wild(b)) => a != b,
            _ => true,
        }
    }

    /// Evaluates `UPrimalGameData::CanTeamDamage` (`0x14072f0b0`) including tribe alliances.
    pub fn can_team_damage(self, other: Self, allied_tribes: &[(u32, u32)]) -> bool {
        if !self.is_hostile_to(other) {
            return false;
        }
        if let (TargetingTeam::Tribe(a), TargetingTeam::Tribe(b)) = (self, other)
            && allied_tribes.iter().any(|&(x, y)| (x == a && y == b) || (x == b && y == a))
        {
            return false;
        }
        true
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

/// Queued hearing stimulus awaiting acoustic propagation delay (`UAISense_Hearing::Update` `0x14229abf0`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct DelayedHearingStimulus {
    deliver_at: f64,
    source_id: ActorId,
    source_team: TargetingTeam,
    sound_pos: Vec3,
    loudness: f32,
}

/// Computes `UAISense_Hearing::Update` (`0x14229abf0`) propagation delay in seconds:
/// `dist_sq * 1.1111111e-6` (`dist_sq / 900_000.0`).
#[inline]
pub fn hearing_stimulus_delay_s(dist_sq: f32) -> f32 {
    dist_sq.max(0.0) * HEARING_DELAY_PER_CM_SQ_S
}

/// Per-controller AI Perception state (`UAIPerceptionComponent`).
/// Uses `BTreeMap` keyed by `ActorId` so iteration and tie-breaking are 100% deterministic.
#[derive(Clone, Debug)]
pub struct PerceptionState {
    pub config: PerceptionConfig,
    targets: BTreeMap<ActorId, PerceivedTarget>,
    /// Explicit per-target stimulus age in seconds (`UAIPerceptionComponent::AgeStimuli` `0x1422990f0`).
    stimulus_ages: BTreeMap<ActorId, f32>,
    delayed_hearing: Vec<DelayedHearingStimulus>,
}

impl Default for PerceptionState {
    fn default() -> Self {
        Self::new(PerceptionConfig::default())
    }
}

impl PerceptionState {
    pub fn new(config: PerceptionConfig) -> Self {
        Self {
            config,
            targets: BTreeMap::new(),
            stimulus_ages: BTreeMap::new(),
            delayed_hearing: Vec::new(),
        }
    }

    pub fn targets(&self) -> &BTreeMap<ActorId, PerceivedTarget> {
        &self.targets
    }

    pub fn get(&self, id: ActorId) -> Option<&PerceivedTarget> {
        self.targets.get(&id)
    }

    /// Returns the accumulated `AgeStimuli` age (seconds) for `id`, if perceived.
    pub fn stimulus_age(&self, id: ActorId) -> Option<f32> {
        self.stimulus_ages.get(&id).copied()
    }

    pub fn forget(&mut self, id: ActorId) {
        self.targets.remove(&id);
        self.stimulus_ages.remove(&id);
    }

    pub fn clear(&mut self) {
        self.targets.clear();
        self.stimulus_ages.clear();
        self.delayed_hearing.clear();
    }

    /// Evaluates sight cone against `candidates` (`UAISense_Sight::Update` `0x14229b4d0`).
    ///
    /// - Uses `lose_sight_radius` iff `currently_visible` was `true` on the previous sight update
    ///   (`FAISightQuery::bLastResult`).
    /// - Checks 3D unit-vector dot product `dot(dir, forward) > cos(half_angle)` (strict `>`).
    /// - Calls `los_clear(observer_pos, target_pos)` only when distance and FOV checks pass.
    #[allow(clippy::too_many_arguments)]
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
        let fwd = observer_forward.normalize_or_zero();
        let cos_half = self
            .config
            .sight
            .peripheral_vision_half_angle_deg
            .clamp(0.0, 180.0)
            .to_radians()
            .cos();

        let sight_r = self.config.sight.sight_radius.max(0.0);
        let lose_r = self.config.sight.lose_sight_radius.max(sight_r);
        let sight_r_sq = sight_r * sight_r;
        let lose_r_sq = lose_r * lose_r;

        // Snapshot previous visibility (`FAISightQuery::bLastResult`) before resetting.
        let prev_visible: BTreeMap<ActorId, bool> = self
            .targets
            .iter()
            .map(|(&id, t)| (id, t.currently_visible))
            .collect();
        for target in self.targets.values_mut() {
            target.currently_visible = false;
        }

        for cand in candidates {
            if cand.id == self_id || !cand.alive || !self_team.is_hostile_to(cand.team) {
                continue;
            }
            let was_visible = prev_visible.get(&cand.id).copied().unwrap_or(false);
            let (max_dist, max_dist_sq) = if was_visible {
                (lose_r, lose_r_sq)
            } else {
                (sight_r, sight_r_sq)
            };
            let delta = cand.pos.sub(observer_pos);
            let dist_sq = delta.length_sq();
            if dist_sq > max_dist_sq {
                continue;
            }
            let dist = dist_sq.sqrt();
            // Close-proximity awareness (< 150 cm) always passes FOV; otherwise check 3D sight cone
            // with strict `>` (`UAISense_Sight::Update` `0x14229b4d0`).
            if dist > 150.0 && fwd.length_sq() > 1e-4 {
                let dir = delta.normalize_or_zero();
                let dot = fwd.dot(dir);
                if dot <= cos_half {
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
            self.stimulus_ages.insert(cand.id, 0.0);
        }
    }

    /// Processes a noise stimulus emitted at `sound_pos` with `loudness` multiplier (default 1.0).
    ///
    /// Matches `UAISense_Hearing::Update` (`0x14229abf0`): range check is
    /// `dist_sq <= loudness * hearing_range^2`.
    #[allow(clippy::too_many_arguments)]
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
        if source_id == self_id || !self_team.is_hostile_to(source_team) || loudness <= 0.0 {
            return false;
        }
        let base_r = self.config.hearing.hearing_range.max(0.0);
        let max_dist_sq = loudness * base_r * base_r;
        let dist_sq = observer_pos.dist_sq(sound_pos);
        if dist_sq > max_dist_sq {
            return false;
        }
        self.apply_hearing_stimulus(now, source_id, source_team, sound_pos, loudness);
        true
    }

    /// Queues a noise stimulus with `UAISense_Hearing::Update` (`0x14229abf0`) sound-propagation
    /// delay (`dist_sq * 1.1111111e-6` s). Returns the delivery timestamp if within range.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_hearing(
        &mut self,
        now: f64,
        self_id: ActorId,
        self_team: TargetingTeam,
        observer_pos: Vec3,
        source_id: ActorId,
        source_team: TargetingTeam,
        sound_pos: Vec3,
        loudness: f32,
    ) -> Option<f64> {
        if source_id == self_id || !self_team.is_hostile_to(source_team) || loudness <= 0.0 {
            return None;
        }
        let base_r = self.config.hearing.hearing_range.max(0.0);
        let max_dist_sq = loudness * base_r * base_r;
        let dist_sq = observer_pos.dist_sq(sound_pos);
        if dist_sq > max_dist_sq {
            return None;
        }
        let delay = hearing_stimulus_delay_s(dist_sq) as f64;
        let deliver_at = now + delay;
        if delay <= 1e-6 {
            self.apply_hearing_stimulus(now, source_id, source_team, sound_pos, loudness);
        } else {
            self.delayed_hearing.push(DelayedHearingStimulus {
                deliver_at,
                source_id,
                source_team,
                sound_pos,
                loudness,
            });
        }
        Some(deliver_at)
    }

    /// Delivers all queued hearing stimuli whose propagation time has elapsed (`deliver_at <= now`).
    pub fn flush_delayed_stimuli(&mut self, now: f64) -> usize {
        let mut ready = Vec::new();
        self.delayed_hearing.retain(|ev| {
            if ev.deliver_at <= now {
                ready.push(*ev);
                false
            } else {
                true
            }
        });
        let count = ready.len();
        for ev in ready {
            self.apply_hearing_stimulus(
                ev.deliver_at,
                ev.source_id,
                ev.source_team,
                ev.sound_pos,
                ev.loudness,
            );
        }
        count
    }

    fn apply_hearing_stimulus(
        &mut self,
        now: f64,
        source_id: ActorId,
        source_team: TargetingTeam,
        sound_pos: Vec3,
        loudness: f32,
    ) {
        let entry = self.targets.entry(source_id).or_insert(PerceivedTarget {
            id: source_id,
            team: source_team,
            last_known_pos: sound_pos,
            last_sensed_time: now,
            currently_visible: false,
            last_stimulus: StimulusKind::Hearing,
            threat: 0.0,
        });
        entry.team = source_team;
        entry.last_known_pos = sound_pos;
        entry.last_sensed_time = now;
        entry.last_stimulus = StimulusKind::Hearing;
        entry.threat = (entry.threat + 6.0 * loudness).min(1000.0);
        self.stimulus_ages.insert(source_id, 0.0);
    }

    /// Processes a damage stimulus (`UAISense_Damage::Update` `0x14229aa20`): immediately injects
    /// high threat regardless of FOV/range.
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
        self.stimulus_ages.insert(attacker_id, 0.0);
    }

    /// Advances explicit stimulus ages by `dt` (`UAIPerceptionComponent::AgeStimuli` `0x1422990f0`),
    /// decaying unseen threat and expiring stimuli whose age exceeds their sense's `max_age_s`.
    pub fn age_stimuli(&mut self, dt: f32) {
        let cfg = self.config;
        let step = dt.max(0.0);
        let ages = &mut self.stimulus_ages;
        self.targets.retain(|id, t| {
            let max_age = match t.last_stimulus {
                StimulusKind::Sight => cfg.sight.max_age_s,
                StimulusKind::Hearing => cfg.hearing.max_age_s,
                StimulusKind::Damage => cfg.damage.max_age_s,
            };
            let age = ages.entry(*id).or_insert(0.0);
            if !t.currently_visible {
                *age += step;
                t.threat = (t.threat - cfg.threat_decay_per_s * step).max(0.0);
            }
            let keep = *age <= max_age;
            if !keep {
                ages.remove(id);
            }
            keep
        });
    }

    /// Decays unseen target threat and forgets expired targets whose age exceeds their sense's `max_age_s`.
    /// Combines explicit `AgeStimuli` delta stepping with timestamp-delta floor so callers jumping
    /// `now` forward also expire stale stimuli cleanly.
    pub fn decay_memory(&mut self, now: f64, dt: f32) {
        self.flush_delayed_stimuli(now);
        let cfg = self.config;
        let step = dt.max(0.0);
        let ages = &mut self.stimulus_ages;
        self.targets.retain(|id, t| {
            let max_age = match t.last_stimulus {
                StimulusKind::Sight => cfg.sight.max_age_s,
                StimulusKind::Hearing => cfg.hearing.max_age_s,
                StimulusKind::Damage => cfg.damage.max_age_s,
            };
            let age = ages.entry(*id).or_insert(0.0);
            let wall_age = (now - t.last_sensed_time).max(0.0) as f32;
            if !t.currently_visible {
                *age = (*age + step).max(wall_age);
                t.threat = (t.threat - cfg.threat_decay_per_s * step).max(0.0);
            } else {
                *age = 0.0;
            }
            let keep = *age <= max_age;
            if !keep {
                ages.remove(id);
            }
            keep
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

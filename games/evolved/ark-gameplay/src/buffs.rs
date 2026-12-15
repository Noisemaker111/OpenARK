//! Buffs & status effects (`APrimalBuff`).
//!
//! Audited 1:1 against decompiled `ShooterGameServer.exe` C++ source:
//! - `APrimalBuff::AddBuff` (`0x14043a5c0`: `bPreventOn*` dino/player gates, `AddBuffMaxNumStacks`
//!   rejection at cap, `bAddResetsBuffTime`, `bAddExtendBuffTime`)
//! - `APrimalBuff::StaticAddBuff` (`0x14043c800`)
//! - `APrimalBuff::ExtendBuffTime` (`0x14043df80`: requires `add > 0 && deactivate_after_time > 0`)
//! - `APrimalBuff::Tick` (`0x140431540`: `XPtoAdd`, `bDeactivateAfterAddingXP`, `ValuesToAddPerSecond`)
//! - `APrimalBuff::Deactivate` (`0x14042a370`: `BuffToGiveOnDeactivation`)
//! - `APrimalBuff::SetupForInstigator` (`0x14042dc40`)
//! - `APrimalBuff::BuffAdjustDamage` (`0x141394fe0`)

use crate::status::STAT_COUNT;

/// Target archetype flags for `APrimalBuff::bPreventOn*` checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuffTargetKind {
    pub is_player: bool,
    pub is_dino: bool,
    pub is_wild_dino: bool,
    pub is_boss_dino: bool,
}

/// Stacking / re-application policy when adding a buff class already active on a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuffStackPolicy {
    /// Rejects new application while an instance of the same class is active.
    RejectIfActive,
    /// Replaces existing instance (resets duration and causer).
    Replace,
    /// Keeps existing instance and resets its remaining duration to full `deactivate_after_time`.
    RefreshDuration,
    /// Extends remaining duration by `extend_buff_time_override` (or `deactivate_after_time`).
    ExtendDuration,
    /// Allows up to `max_stacks` concurrent stacks (`AddBuffMaxNumStacks`).
    StackUpTo(u32),
}

/// Static buff definition matching `APrimalBuff` CDO properties.
#[derive(Clone, Debug, PartialEq)]
pub struct BuffDef {
    pub class_name: String,
    /// `DeactivateAfterTime` (+0x0570). `0.0` = infinite until explicitly removed.
    pub deactivate_after_time: f32,
    pub stack_policy: BuffStackPolicy,
    /// `ExtendBuffTimeOverride` (+0x09a4); if `0.0`, uses `deactivate_after_time`.
    pub extend_buff_time_override: f32,
    /// `ActivePreventsBuffClasses` (+0x07b0): buff classes prevented while this buff is active.
    pub prevents_classes: Vec<String>,
    /// `BuffToGiveOnDeactivation` (+0x0798): optional chained buff class spawned on natural expiration.
    pub buff_to_give_on_deactivation: Option<String>,
    pub prevent_on_player: bool,
    pub prevent_on_dino: bool,
    pub prevent_on_wild_dino: bool,
    pub prevent_on_boss_dino: bool,
    /// `ReceiveDamageMultiplier` (+0x0578), default `1.0`.
    pub receive_damage_mult: f32,
    /// `MeleeDamageMultiplier` (+0x057c), default `1.0`.
    pub melee_damage_mult: f32,
    /// `UnsubmergedMaxSpeedModifier` (+0x06c8), default `1.0`.
    pub unsubmerged_speed_mult: f32,
    /// `SubmergedMaxSpeedModifier` (+0x06c4), default `1.0`.
    pub submerged_speed_mult: f32,
    /// `StaminaDrainMultiplier` (+0x0984), default `1.0`.
    pub stamina_drain_mult: f32,
    /// `CharacterMultiplier_ExtraFoodConsumptionMultiplier` (+0x0614), default `1.0`.
    pub food_consumption_mult: f32,
    /// `CharacterMultiplier_ExtraWaterConsumptionMultiplier` (+0x0610), default `1.0`.
    pub water_consumption_mult: f32,
    /// `CharacterMultiplier_SubmergedOxygenDecreaseSpeed` (+0x0618), default `1.0`.
    pub oxygen_drain_mult: f32,
    /// `XPEarningMultiplier` (+0x07e0), default `1.0`.
    pub xp_earning_mult: f32,
    /// `CharacterAdd_DefaultHypothermicInsulation` (+0x060c).
    pub add_hypo_insulation: f32,
    /// `CharacterAdd_DefaultHyperthermicInsulation` (+0x0608).
    pub add_hyper_insulation: f32,
    /// `ValuesToAddPerSecond[12]` (+0x0584).
    pub values_to_add_per_sec: [f32; STAT_COUNT],
    /// `XPtoAdd` (+0x0624) & `XPtoAddRate` (+0x0628) (e.g., Explorer Note / Broth of Enlightenment).
    pub xp_to_add: f32,
    pub xp_to_add_rate: f32,
    /// `bDeactivateAfterAddingXP` (`APrimalBuff::Tick` `0x140431540` line 11948).
    pub deactivate_after_adding_xp: bool,
    pub prevent_jump: bool,
    pub prevent_dino_riding: bool,
    pub prevent_attack: bool,
}

impl BuffDef {
    pub fn new(class_name: impl Into<String>, duration_secs: f32) -> Self {
        Self {
            class_name: class_name.into(),
            deactivate_after_time: duration_secs,
            stack_policy: BuffStackPolicy::RefreshDuration,
            extend_buff_time_override: 0.0,
            prevents_classes: Vec::new(),
            buff_to_give_on_deactivation: None,
            prevent_on_player: false,
            prevent_on_dino: false,
            prevent_on_wild_dino: false,
            prevent_on_boss_dino: false,
            receive_damage_mult: 1.0,
            melee_damage_mult: 1.0,
            unsubmerged_speed_mult: 1.0,
            submerged_speed_mult: 1.0,
            stamina_drain_mult: 1.0,
            food_consumption_mult: 1.0,
            water_consumption_mult: 1.0,
            oxygen_drain_mult: 1.0,
            xp_earning_mult: 1.0,
            add_hypo_insulation: 0.0,
            add_hyper_insulation: 0.0,
            values_to_add_per_sec: [0.0; STAT_COUNT],
            xp_to_add: 0.0,
            xp_to_add_rate: 0.0,
            deactivate_after_adding_xp: false,
            prevent_jump: false,
            prevent_dino_riding: false,
            prevent_attack: false,
        }
    }

    /// Exact `APrimalBuff::AddBuff` target checks (`0x14043a5c0`, lines 480-507):
    /// `bPreventOnWildDino` and `bPreventOnBossDino` apply only when `target.is_dino`.
    pub fn allows_target(&self, target: BuffTargetKind) -> bool {
        if target.is_player && self.prevent_on_player {
            return false;
        }
        if target.is_dino {
            if self.prevent_on_dino {
                return false;
            }
            if target.is_wild_dino && self.prevent_on_wild_dino {
                return false;
            }
            if target.is_boss_dino && self.prevent_on_boss_dino {
                return false;
            }
        }
        true
    }
}

/// Active buff instance on a character.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveBuff {
    pub def: BuffDef,
    pub remaining_secs: f32,
    pub remaining_xp: f32,
    pub stacks: u32,
    pub causer_id: u64,
}

/// Aggregated effects emitted by one `BuffContainer::tick` step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuffTickOutput {
    pub status_deltas: [f32; STAT_COUNT],
    pub xp_granted: f32,
    pub expired_classes: Vec<String>,
    pub follow_up_classes: Vec<String>,
}

/// Character's active buff list (`APrimalCharacter::Buffs`).
#[derive(Clone, Debug, Default)]
pub struct BuffContainer {
    pub active: Vec<ActiveBuff>,
}

impl BuffContainer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks whether any active buff prevents `class_name` (`ActivePreventsBuffClasses`).
    pub fn is_prevented(&self, class_name: &str) -> bool {
        self.active
            .iter()
            .any(|b| b.def.prevents_classes.iter().any(|p| p == class_name))
    }

    /// Applies `def` to a character of `target` kind (`APrimalBuff::StaticAddBuff`).
    /// Returns `true` if added, stacked, refreshed, or extended.
    pub fn add_buff(&mut self, def: BuffDef, target: BuffTargetKind, causer_id: u64) -> bool {
        if !def.allows_target(target) || self.is_prevented(&def.class_name) {
            return false;
        }

        if let Some(existing) = self.active.iter_mut().find(|b| b.def.class_name == def.class_name) {
            match def.stack_policy {
                BuffStackPolicy::RejectIfActive => return false,
                BuffStackPolicy::Replace => {
                    existing.remaining_secs = def.deactivate_after_time;
                    existing.remaining_xp = def.xp_to_add;
                    existing.stacks = 1;
                    existing.causer_id = causer_id;
                    existing.def = def;
                    return true;
                }
                BuffStackPolicy::RefreshDuration => {
                    existing.remaining_secs = def.deactivate_after_time;
                    existing.causer_id = causer_id;
                    return true;
                }
                BuffStackPolicy::ExtendDuration => {
                    // Exact `APrimalBuff::ExtendBuffTime` (0x14043df80):
                    // fails if `existing.deactivate_after_time <= 0.0` or `add <= 0.0`.
                    let add = if def.extend_buff_time_override > 0.0 {
                        def.extend_buff_time_override
                    } else {
                        existing.def.deactivate_after_time
                    };
                    if existing.def.deactivate_after_time <= 0.0 || add <= 0.0 {
                        return false;
                    }
                    existing.remaining_secs += add;
                    existing.causer_id = causer_id;
                    return true;
                }
                BuffStackPolicy::StackUpTo(max_stacks) => {
                    // Exact `APrimalBuff::AddBuff` (0x14043a5c0, lines 668-670):
                    // rejects once `existing.stacks >= AddBuffMaxNumStacks`.
                    let cap = max_stacks.max(1);
                    if existing.stacks >= cap {
                        return false;
                    }
                    existing.stacks += 1;
                    existing.remaining_secs = def.deactivate_after_time;
                    existing.causer_id = causer_id;
                    return true;
                }
            }
        }

        let remaining_secs = def.deactivate_after_time;
        let remaining_xp = def.xp_to_add;
        self.active.push(ActiveBuff {
            def,
            remaining_secs,
            remaining_xp,
            stacks: 1,
            causer_id,
        });
        true
    }

    pub fn remove_buff(&mut self, class_name: &str) -> bool {
        let before = self.active.len();
        self.active.retain(|b| b.def.class_name != class_name);
        self.active.len() != before
    }

    pub fn has_buff(&self, class_name: &str) -> bool {
        self.active.iter().any(|b| b.def.class_name == class_name)
    }

    /// Ticks all active buffs for `dt` seconds, accumulating per-second stat deltas, XP grants,
    /// and expiring timed buffs (recording any chained `BuffToGiveOnDeactivation`).
    pub fn tick(&mut self, dt: f32) -> BuffTickOutput {
        let mut out = BuffTickOutput::default();
        if dt <= 0.0 {
            return out;
        }
        let mut i = 0;
        while i < self.active.len() {
            let b = &mut self.active[i];
            let effective_dt = if b.def.deactivate_after_time > 0.0 {
                dt.min(b.remaining_secs.max(0.0))
            } else {
                dt
            };
            let stacks_f = b.stacks as f32;
            for s in 0..STAT_COUNT {
                let rate = b.def.values_to_add_per_sec[s];
                if rate != 0.0 {
                    out.status_deltas[s] += rate * stacks_f * effective_dt;
                }
            }
            if b.remaining_xp > 0.0 && b.def.xp_to_add_rate > 0.0 {
                let grant = (b.def.xp_to_add_rate * effective_dt).min(b.remaining_xp);
                b.remaining_xp -= grant;
                out.xp_granted += grant;
            }
            let mut expired = if b.def.deactivate_after_time > 0.0 {
                b.remaining_secs -= dt;
                b.remaining_secs <= 0.0
            } else {
                false
            };
            // Exact `APrimalBuff::Tick` (0x140431540, line 11948):
            // `if (bDeactivateAfterAddingXP && XPtoAdd <= 0.0) Deactivate()`.
            if b.def.deactivate_after_adding_xp && b.remaining_xp <= 0.0 {
                expired = true;
            }
            if expired {
                let removed = self.active.remove(i);
                out.expired_classes.push(removed.def.class_name);
                if let Some(follow_up) = removed.def.buff_to_give_on_deactivation {
                    out.follow_up_classes.push(follow_up);
                }
            } else {
                i += 1;
            }
        }
        out
    }

    pub fn combined_receive_damage_mult(&self) -> f32 {
        self.active
            .iter()
            .fold(1.0, |acc, b| acc * b.def.receive_damage_mult.powi(b.stacks as i32))
    }

    pub fn combined_melee_damage_mult(&self) -> f32 {
        self.active
            .iter()
            .fold(1.0, |acc, b| acc * b.def.melee_damage_mult.powi(b.stacks as i32))
    }

    pub fn combined_speed_mult(&self, submerged: bool) -> f32 {
        self.active.iter().fold(1.0, |acc, b| {
            let m = if submerged {
                b.def.submerged_speed_mult
            } else {
                b.def.unsubmerged_speed_mult
            };
            acc * m.powi(b.stacks as i32)
        })
    }

    pub fn combined_xp_mult(&self) -> f32 {
        self.active
            .iter()
            .fold(1.0, |acc, b| acc * b.def.xp_earning_mult.powi(b.stacks as i32))
    }

    pub fn combined_insulation(&self) -> (f32, f32) {
        self.active.iter().fold((0.0, 0.0), |(hypo, hyper), b| {
            let s = b.stacks as f32;
            (
                hypo + b.def.add_hypo_insulation * s,
                hyper + b.def.add_hyper_insulation * s,
            )
        })
    }

    pub fn combined_status_deltas_per_sec(&self) -> [f32; STAT_COUNT] {
        let mut out = [0.0; STAT_COUNT];
        for b in &self.active {
            let s = b.stacks as f32;
            for (slot, delta) in out.iter_mut().zip(b.def.values_to_add_per_sec) {
                *slot += delta * s;
            }
        }
        out
    }

    pub fn prevents_jump(&self) -> bool {
        self.active.iter().any(|b| b.def.prevent_jump)
    }

    pub fn prevents_riding(&self) -> bool {
        self.active.iter().any(|b| b.def.prevent_dino_riding)
    }

    pub fn prevents_attack(&self) -> bool {
        self.active.iter().any(|b| b.def.prevent_attack)
    }
}

//! Pure net-rate and dedicated-server animation/hitbox planning state (`net-rate.kv`).
use ark_server_abi::offsets::{
    BIT_ALWAYS_FORCE_KINEMATICS_DEDI, BIT_DEDI_FORCE_EVERY_FRAME, BIT_FORCE_DISABLE_PHYSICS_DEDI,
    BIT_NEVER_TICK_DEDI, BIT_ONLY_TICK_DONT_DISABLE_DEDI, COMBAT_RADIUS_CM, TICK_BIT_CAN_EVER_TICK,
    TICK_BIT_ENABLED,
};
use std::collections::HashMap;

pub const DEFAULT_RATE_BPS: i32 = 1_000_000;
pub const DEFAULT_NEAR_HZ: f32 = 1_000.0;
pub const DEFAULT_RADIUS_CM: f32 = COMBAT_RADIUS_CM;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knobs {
    pub rate: Option<i32>,
    pub near_hz: Option<f32>,
    pub near_anim: bool,
    pub radius: f32,
    pub log: bool,
}

impl Knobs {
    pub const fn off(log: bool) -> Self {
        Self { rate: None, near_hz: None, near_anim: false, radius: DEFAULT_RADIUS_CM, log }
    }
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            rate: Some(DEFAULT_RATE_BPS),
            near_hz: Some(DEFAULT_NEAR_HZ),
            near_anim: true,
            radius: DEFAULT_RADIUS_CM,
            log: false,
        }
    }
}

pub fn parse_knobs(text: &str) -> Knobs {
    let mut k = Knobs::default();
    let mut off = false;
    for line in text.lines() {
        let Some((key, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match key.trim() {
            "off" if v == "1" => off = true,
            "rate" => {
                if v == "0" {
                    k.rate = None;
                } else if let Some(r) = v.parse::<i32>().ok().filter(|r| (1_000..=10_000_000).contains(r)) {
                    k.rate = Some(r);
                }
            }
            "near_hz" => {
                if v == "0" {
                    k.near_hz = None;
                } else if let Some(h) = v.parse::<f32>().ok().filter(|h| (1.0..=10_000.0).contains(h)) {
                    k.near_hz = Some(h);
                }
            }
            "near_anim" => {
                if v == "0" {
                    k.near_anim = false;
                } else if v == "1" {
                    k.near_anim = true;
                }
            }
            "radius" => {
                if let Some(r) = v.parse::<f32>().ok().filter(|r| (100.0..=100_000.0).contains(r)) {
                    k.radius = r;
                }
            }
            "log" => k.log = v == "1",
            _ => {}
        }
    }
    if off { Knobs::off(k.log) } else { k }
}

#[derive(Debug, Default, PartialEq)]
pub struct RatePlan {
    pub raise: Vec<(usize, f32)>,
    pub reenforce: Vec<usize>,
    pub restore: Vec<(usize, f32)>,
}

pub fn plan_rates(raised: &HashMap<usize, f32>, near: &[(usize, f32)], target_hz: Option<f32>) -> RatePlan {
    let mut out = RatePlan::default();
    if let Some(hz) = target_hz {
        for &(c, now) in near {
            if raised.contains_key(&c) {
                if now < hz {
                    out.reenforce.push(c);
                }
            } else if now < hz {
                out.raise.push((c, now));
            }
        }
    }
    for (&c, &own) in raised {
        if target_hz.is_none() || !near.iter().any(|&(n, _)| n == c) {
            out.restore.push((c, own));
        }
    }
    out.restore.sort_by_key(|r| r.0);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimFlags {
    pub update_flag: u8,
    pub flags_874: u32,
    pub flags_a10: u32,
    pub tick_flags_39: u16,
}

impl AnimFlags {
    pub fn enabled(self) -> Self {
        let mut f874 = self.flags_874;
        f874 |= BIT_ONLY_TICK_DONT_DISABLE_DEDI | BIT_ALWAYS_FORCE_KINEMATICS_DEDI;
        f874 &= !(BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI);
        let fa10 = self.flags_a10 | BIT_DEDI_FORCE_EVERY_FRAME;
        let t39 = self.tick_flags_39 | TICK_BIT_CAN_EVER_TICK | TICK_BIT_ENABLED;
        Self { update_flag: 0, flags_874: f874, flags_a10: fa10, tick_flags_39: t39 }
    }

    pub fn is_enabled(self) -> bool {
        self.update_flag == 0
            && (self.flags_874 & (BIT_ONLY_TICK_DONT_DISABLE_DEDI | BIT_ALWAYS_FORCE_KINEMATICS_DEDI))
                == (BIT_ONLY_TICK_DONT_DISABLE_DEDI | BIT_ALWAYS_FORCE_KINEMATICS_DEDI)
            && (self.flags_874 & (BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI)) == 0
            && (self.flags_a10 & BIT_DEDI_FORCE_EVERY_FRAME) != 0
            && (self.tick_flags_39 & (TICK_BIT_CAN_EVER_TICK | TICK_BIT_ENABLED))
                == (TICK_BIT_CAN_EVER_TICK | TICK_BIT_ENABLED)
    }

    pub fn restore_from(current: Self, saved: Self) -> Self {
        const MASK_874: u32 = BIT_ONLY_TICK_DONT_DISABLE_DEDI
            | BIT_NEVER_TICK_DEDI
            | BIT_FORCE_DISABLE_PHYSICS_DEDI
            | BIT_ALWAYS_FORCE_KINEMATICS_DEDI;
        const MASK_A10: u32 = BIT_DEDI_FORCE_EVERY_FRAME;
        const MASK_39: u16 = TICK_BIT_CAN_EVER_TICK;
        Self {
            update_flag: saved.update_flag,
            flags_874: (current.flags_874 & !MASK_874) | (saved.flags_874 & MASK_874),
            flags_a10: (current.flags_a10 & !MASK_A10) | (saved.flags_a10 & MASK_A10),
            tick_flags_39: (current.tick_flags_39 & !MASK_39) | (saved.tick_flags_39 & MASK_39),
        }
    }

    pub fn was_tick_enabled(self) -> bool {
        (self.tick_flags_39 & TICK_BIT_ENABLED) != 0
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct AnimPlan {
    pub enable: Vec<(usize, AnimFlags)>,
    pub reenforce: Vec<usize>,
    pub restore: Vec<(usize, AnimFlags)>,
}

pub fn plan_anim(animated: &HashMap<usize, AnimFlags>, near: &[(usize, AnimFlags)], on: bool) -> AnimPlan {
    let mut out = AnimPlan::default();
    if on {
        for &(c, cur) in near {
            if animated.contains_key(&c) {
                if !cur.is_enabled() {
                    out.reenforce.push(c);
                }
            } else if !cur.is_enabled() {
                out.enable.push((c, cur));
            }
        }
    }
    for (&c, &saved) in animated {
        if !on || !near.iter().any(|&(n, _)| n == c) {
            out.restore.push((c, saved));
        }
    }
    out.restore.sort_by_key(|r| r.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_abi::offsets::TICK_BIT_REGISTERED;

    #[test]
    fn parses_overrides_ignores_garbage_and_reverts_on_off() {
        assert_eq!(parse_knobs(""), Knobs::default());
        assert_eq!(
            parse_knobs("rate=500000\nnear_hz=500\nradius=8000\nnear_anim=0\nlog=1\n"),
            Knobs { rate: Some(500_000), near_hz: Some(500.0), near_anim: false, radius: 8000.0, log: true }
        );
        assert_eq!(parse_knobs("rate=0\nnear_hz=0\nnear_anim=0\n"), Knobs::off(false));
        assert_eq!(parse_knobs("rate=5\nnear_hz=99999\nradius=-1"), Knobs::default());
        assert_eq!(parse_knobs("rate=1000000\nnear_hz=1000\nnear_anim=1\noff=1\nlog=1\n"), Knobs::off(true));
    }

    #[test]
    fn raises_reenforces_after_ai_reset_and_restores_original_rate() {
        let mut raised = HashMap::new();
        let p = plan_rates(&raised, &[(1, 7.0), (2, 9.0), (3, 1200.0)], Some(1000.0));
        assert_eq!(p.raise, vec![(1, 7.0), (2, 9.0)]);
        assert!(p.reenforce.is_empty() && p.restore.is_empty());
        raised.extend(p.raise);

        let p = plan_rates(&raised, &[(1, 7.0)], Some(1000.0));
        assert!(p.raise.is_empty());
        assert_eq!(p.reenforce, vec![1]);
        assert_eq!(p.restore, vec![(2, 9.0)]);

        raised.remove(&2);
        let p = plan_rates(&raised, &[(1, 1000.0)], None);
        assert_eq!(p.restore, vec![(1, 7.0)]);
    }

    #[test]
    fn anim_flags_enable_and_restore_without_clobbering_unrelated_bits() {
        let stock_dino = AnimFlags {
            update_flag: 2,
            flags_874: BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI | 0x0000_0035,
            flags_a10: 0x0000_0010,
            tick_flags_39: TICK_BIT_REGISTERED,
        };
        assert!(!stock_dino.is_enabled() && !stock_dino.was_tick_enabled());

        let on = stock_dino.enabled();
        assert!(on.is_enabled());
        assert_eq!(on.flags_874 & 0x35, 0x35);

        let mut mutated = on;
        mutated.flags_a10 |= 1 << 7;
        mutated.flags_874 |= 1 << 24;
        let restored = AnimFlags::restore_from(mutated, stock_dino);
        assert_eq!(restored.update_flag, 2);
        assert_eq!(restored.flags_874 & (BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI), BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI);
        assert_eq!(restored.flags_874 & (1 << 24), 1 << 24);
        assert_eq!(restored.flags_a10 & BIT_DEDI_FORCE_EVERY_FRAME, 0);
        assert_eq!(restored.flags_a10 & (1 << 7), 1 << 7);
    }

    #[test]
    fn anim_plan_reenforces_if_engine_disables_mesh_tick_mid_fight() {
        let stock = AnimFlags {
            update_flag: 2,
            flags_874: BIT_NEVER_TICK_DEDI,
            flags_a10: 0,
            tick_flags_39: TICK_BIT_REGISTERED,
        };
        let mut animated = HashMap::new();
        let p = plan_anim(&animated, &[(10, stock)], true);
        assert_eq!(p.enable, vec![(10, stock)]);
        animated.insert(10, stock);

        let mut disabled = stock.enabled();
        disabled.tick_flags_39 &= !TICK_BIT_ENABLED;
        let p = plan_anim(&animated, &[(10, disabled)], true);
        assert_eq!(p.reenforce, vec![10]);
        assert!(p.restore.is_empty());

        let p = plan_anim(&animated, &[], true);
        assert_eq!(p.restore, vec![(10, stock)]);
    }
}

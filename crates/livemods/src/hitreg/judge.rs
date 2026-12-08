//! Pure client-reported arrow hit claim parser and server-authoritative verdict judge.
use ark_server_abi::offsets::COMBAT_RADIUS_CM;
pub use ark_server_abi::ue::{to_local, to_world};

pub const MAX_RANGE_CM: f32 = COMBAT_RADIUS_CM;
pub const LAG_ALLOWANCE_CM: f32 = 1_000.0;
pub const SHORT_ALLOWANCE_CM: f32 = 300.0;
pub const PAIR_WINDOW_S: f32 = 1.2;
pub const SETTLE_S: f32 = 0.3;

#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub class: String,
    pub seen_at: [f32; 3],
    pub local: [f32; 3],
    pub bone: String,
    pub bone_local: Option<[f32; 3]>,
    pub mesh_local: Option<[f32; 3]>,
}

pub fn parse(text: &str) -> Option<Claim> {
    let rest = text.trim().strip_prefix("arkmods hit ")?;
    let v: Vec<&str> = rest.split(' ').collect();
    let [class, x, y, z, dx, dy, dz, bone] = *v.get(..8)? else { return None };
    let f = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7);
    let ok = |s: &str| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (ok(class) && ok(bone)).then_some(())?;
    let (bone_local, mesh_local) = match v[8..] {
        [] => (None, None),
        [bx, by, bz] => (Some([f(bx)?, f(by)?, f(bz)?]), None),
        [bx, by, bz, mx, my, mz] => (Some([f(bx)?, f(by)?, f(bz)?]), Some([f(mx)?, f(my)?, f(mz)?])),
        _ => return None,
    };
    Some(Claim {
        class: class.into(),
        seen_at: [f(x)?, f(y)?, f(z)?],
        local: [f(dx)?, f(dy)?, f(dz)?],
        bone: bone.into(),
        bone_local,
        mesh_local,
    })
}

pub fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Apply,
    ServerCounted,
    NoTarget,
    Dead,
    TooFar,
    OtherCharacter,
    Blocked,
    NoServerArrow,
    Redirected,
}

impl Verdict {
    pub fn key(self) -> &'static str {
        match self {
            Verdict::Apply => "applied",
            Verdict::ServerCounted => "server_counted",
            Verdict::NoTarget => "no_target",
            Verdict::Dead => "dead",
            Verdict::TooFar => "too_far",
            Verdict::OtherCharacter => "other_character",
            Verdict::Blocked => "blocked",
            Verdict::NoServerArrow => "no_server_arrow",
            Verdict::Redirected => "redirected",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Landing {
    pub point: [f32; 3],
    pub on_target: bool,
    pub on_other_character: bool,
    pub in_flight: bool,
    pub held: bool,
}

pub fn judge(shooter: [f32; 3], point: [f32; 3], landing: Landing) -> Verdict {
    if landing.on_target {
        return Verdict::ServerCounted;
    }
    if landing.on_other_character && !landing.held {
        return Verdict::OtherCharacter;
    }
    let reach = dist(shooter, point);
    if reach > MAX_RANGE_CM {
        return Verdict::TooFar;
    }
    if !landing.in_flight && !landing.held && dist(shooter, landing.point) < reach - SHORT_ALLOWANCE_CM {
        return Verdict::Blocked;
    }
    Verdict::Apply
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldHit {
    GoesToClaimed,
    Stands,
}

pub fn held_hit(v: Verdict) -> HeldHit {
    if v == Verdict::Apply { HeldHit::GoesToClaimed } else { HeldHit::Stands }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_claim_and_refuses_junk() {
        let c = parse("arkmods hit Raptor_Character_BP_C 100 -200 30.5 40 0 12 Cnt_Head_JNT_SKL").unwrap();
        assert_eq!(c.class, "Raptor_Character_BP_C");
        assert_eq!(c.seen_at, [100.0, -200.0, 30.5]);
        assert_eq!(c.bone, "Cnt_Head_JNT_SKL");
        assert!(parse("arkmods hit Raptor 1 2 3 4 5 6").is_none());
        assert!(parse("arkmods hit Rap\"tor 1 2 3 4 5 6 None").is_none());
        assert!(parse("arkmods hit Raptor 1 2 NaN 4 5 6 None").is_none());
    }

    #[test]
    fn a_claim_may_carry_where_its_bone_was() {
        let c = parse("arkmods hit Raptor_Character_BP_C 100 -200 30 40 0 12 Cnt_Head_JNT_SKL 80 -5 60").unwrap();
        assert_eq!(c.bone_local, Some([80.0, -5.0, 60.0]));
        assert!(parse("arkmods hit Raptor_Character_BP_C 100 -200 30 40 0 12 Cnt_Head_JNT_SKL 80 -5").is_none());
        let c = parse("arkmods hit Raptor_Character_BP_C 100 -200 30 40 0 12 Cnt_Head_JNT_SKL 80 -5 60 -30 0 -88").unwrap();
        assert_eq!(c.mesh_local, Some([-30.0, 0.0, -88.0]));
    }

    #[test]
    fn to_local_undoes_to_world() {
        let at = [500.0, -300.0, 20.0];
        let w = to_world(at, 37.0, [120.0, -40.0, 55.0]);
        let l = to_local(at, 37.0, w);
        assert!((l[0] - 120.0).abs() < 1e-3 && (l[1] + 40.0).abs() < 1e-3 && (l[2] - 55.0).abs() < 1e-3);
    }

    #[test]
    fn local_point_turns_with_the_creature() {
        let p = to_world([100.0, 0.0, 0.0], 90.0, [50.0, 0.0, 0.0]);
        assert!((p[0] - 100.0).abs() < 1e-3 && (p[1] - 50.0).abs() < 1e-3);
    }

    fn land(point: [f32; 3]) -> Landing {
        Landing { point, on_target: false, on_other_character: false, in_flight: false, held: false }
    }

    #[test]
    fn a_server_arrow_still_flying_short_of_the_creature_is_not_blocked() {
        let mut l = land([1500.0, 0.0, 0.0]);
        l.in_flight = true;
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], l), Verdict::Apply);
    }

    #[test]
    fn a_server_arrow_that_flew_past_lets_the_hit_count() {
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], land([3600.0, 200.0, -100.0])), Verdict::Apply);
    }

    #[test]
    fn a_server_arrow_that_landed_short_was_blocked() {
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], land([1500.0, 0.0, 0.0])), Verdict::Blocked);
    }

    #[test]
    fn the_servers_own_hit_and_other_targets_are_never_doubled() {
        let mut l = land([3000.0, 0.0, 0.0]);
        l.on_target = true;
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], l), Verdict::ServerCounted);
        let mut l = land([1000.0, 0.0, 0.0]);
        l.on_other_character = true;
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], l), Verdict::OtherCharacter);
    }

    #[test]
    fn a_held_hit_on_a_packmate_goes_to_the_creature_the_player_saw() {
        let mut l = land([1000.0, 0.0, 0.0]);
        l.on_other_character = true;
        l.held = true;
        let v = judge([0.0; 3], [1200.0, 0.0, 0.0], l);
        assert_eq!(v, Verdict::Apply);
        assert_eq!(held_hit(v), HeldHit::GoesToClaimed);
    }

    #[test]
    fn a_held_hit_stands_when_the_claim_fails_or_the_server_hit_the_same_creature() {
        let mut l = land([21_000.0, 0.0, 0.0]);
        l.on_other_character = true;
        l.held = true;
        assert_eq!(held_hit(judge([0.0; 3], [20_000.0, 0.0, 0.0], l)), HeldHit::Stands);
        let mut l = land([1200.0, 0.0, 0.0]);
        l.on_target = true;
        l.held = true;
        assert_eq!(held_hit(judge([0.0; 3], [1200.0, 0.0, 0.0], l)), HeldHit::Stands);
        for v in [Verdict::NoTarget, Verdict::Dead, Verdict::NoServerArrow, Verdict::Blocked] {
            assert_eq!(held_hit(v), HeldHit::Stands);
        }
    }

    #[test]
    fn out_of_bow_range_is_refused() {
        assert_eq!(judge([0.0; 3], [20_000.0, 0.0, 0.0], land([21_000.0, 0.0, 0.0])), Verdict::TooFar);
    }
}

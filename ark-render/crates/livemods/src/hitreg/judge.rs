//! Pure client-reported arrow hit claim parser and server-authoritative verdict judge.
use ark_server_abi::offsets::COMBAT_RADIUS_CM;
pub use ark_server_abi::ue::{to_local, to_world};

pub const MAX_RANGE_CM: f32 = COMBAT_RADIUS_CM;
pub const LAG_ALLOWANCE_CM: f32 = 1_000.0;
pub const SHORT_ALLOWANCE_CM: f32 = 300.0;
pub const PAIR_WINDOW_S: f32 = 1.2;
pub const SETTLE_S: f32 = 0.12;
/// Maximum time (s) a real server hit on a wild dino is held waiting for a client claim to
/// redirect it. Since the client's arrow flies ~RTT/2 BEFORE the server's arrow, any matching
/// client claim either arrived already or arrives within ~1 RTT; releasing at 120 ms eliminates
/// the 1.2 s lag spike on "maybe did I hit?" shots where only the server arrow connected.
pub const HELD_RELEASE_S: f32 = 0.12;
/// Maximum time (s) a client claim waits when the player already has an un-impacted server arrow
/// in flight (e.g. shooting a flying bird or cliff dino whose missed server arrow sails into the
/// sky for seconds instead of hitting ground).
pub const IN_FLIGHT_SETTLE_S: f32 = 0.08;
/// Maximum time (s) a non-character landing may precede a claim and still pair with it.
/// Older non-character landings belong to a previous missed shot, never the current arrow.
pub const PRE_CLAIM_GROUND_WINDOW_S: f32 = 0.35;
/// A non-character landing older than this before the claim waits up to `SETTLE_S` instead of
/// 0 ms instant-settling so the current shot's server arrow still has time to spawn and land.
pub const PRE_CLAIM_INSTANT_S: f32 = 0.15;
/// Minimum deferred lifespan (s) stamped on non-character arrow impacts so broken arrows
/// survive `DisableAndDestroy` long enough for claim replay (> `PAIR_WINDOW_S`).
pub const KEEP_ALIVE_MIN_S: f32 = 1.5;

/// Clamps an arrow's `TornOffLifeSpan` / `PostExplosionKeepAliveLifeSpan` so break-on-impact
/// defers actor destruction past `PAIR_WINDOW_S` instead of destroying synchronously.
pub fn clamp_keep_alive(current: f32) -> f32 {
    if current.is_finite() { current.max(KEEP_ALIVE_MIN_S) } else { KEEP_ALIVE_MIN_S }
}

/// The two fields of a kept-alive arrow that decide what stock's 0.25 s `PickUpCheck` can get from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeptArrow {
    pub post_explosion_lifespan: f32,
    pub pickup_item: usize,
}

/// `PickUpCheck` gives the item and then calls `Destroy()`, which a projectile refuses for
/// `PostExplosionKeepAliveLifeSpan` seconds, so a clamped arrow is picked up again every 0.25 s.
/// An intact arrow gets its stock lifespan back and is gone on the first pickup. An arrow whose break
/// roll hit gives nothing and stays for claim replay.
pub fn after_kept_impact(kept: KeptArrow, stock_post_explosion_lifespan: f32, broke: bool) -> KeptArrow {
    if broke {
        KeptArrow { pickup_item: 0, ..kept }
    } else {
        KeptArrow { post_explosion_lifespan: stock_post_explosion_lifespan, ..kept }
    }
}

/// Whether a server landing at `landing_minus_claim_s` (`l.at - c.at`, negative if the server
/// landing happened before the client claim arrived) is within the causal pairing window.
pub fn is_pairable_landing(on_character: bool, landing_minus_claim_s: f32) -> bool {
    if !landing_minus_claim_s.is_finite() {
        return false;
    }
    if landing_minus_claim_s >= 0.0 {
        landing_minus_claim_s <= PAIR_WINDOW_S
    } else {
        let before = -landing_minus_claim_s;
        if on_character {
            before <= PAIR_WINDOW_S
        } else {
            before <= PRE_CLAIM_GROUND_WINDOW_S
        }
    }
}

/// Whether a paired landing should settle immediately instead of waiting for a later direct hit.
/// Direct character hits and fresh post-claim/near-simultaneous ground hits with no other
/// un-impacted arrow in flight settle in 0 ms; rapid-fire shots with another arrow genuinely
/// airborne or an older pre-claim ground landing wait up to `SETTLE_S`.
pub fn should_settle_landing(
    on_character: bool,
    claim_age_s: f32,
    has_in_flight_arrow: bool,
    landing_before_claim_s: f32,
) -> bool {
    on_character
        || claim_age_s >= SETTLE_S
        || (!has_in_flight_arrow && landing_before_claim_s <= PRE_CLAIM_INSTANT_S)
}

/// Whether an unpaired client claim can settle immediately against an already-airborne server arrow
/// (e.g. shooting flyers into open sky where the missed server arrow won't hit ground for seconds).
pub fn should_settle_in_flight(claim_age_s: f32, has_in_flight_arrow: bool) -> bool {
    has_in_flight_arrow && claim_age_s >= IN_FLIGHT_SETTLE_S
}

/// Whether a held wild-dino server hit should release its real server damage now rather than
/// continuing to wait for a client claim that isn't coming.
pub fn should_release_held(held_age_s: f32) -> bool {
    held_age_s >= HELD_RELEASE_S
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ArrowDamageSnap {
    pub direct_damage: f32,
    pub direct_impulse: f32,
    pub damage_type: usize,
    pub controller: usize,
    pub causer: usize,
}

impl ArrowDamageSnap {
    pub fn usable(&self) -> bool {
        self.direct_damage.is_finite() && self.direct_damage > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Native,
    Fallback,
    MissingArrow,
}

pub fn choose_apply_path(arrow_alive: bool, snap: Option<&ArrowDamageSnap>) -> ApplyOutcome {
    if arrow_alive {
        ApplyOutcome::Native
    } else if snap.is_some_and(ArrowDamageSnap::usable) {
        ApplyOutcome::Fallback
    } else {
        ApplyOutcome::MissingArrow
    }
}

pub fn resolve_applied_verdict(v: Verdict, is_held: bool, apply: ApplyOutcome) -> Verdict {
    if is_held {
        if held_hit(v) == HeldHit::GoesToClaimed {
            match apply {
                ApplyOutcome::Native | ApplyOutcome::Fallback => Verdict::Redirected,
                ApplyOutcome::MissingArrow => Verdict::NoServerArrow,
            }
        } else {
            v
        }
    } else if v == Verdict::Apply {
        match apply {
            ApplyOutcome::Native | ApplyOutcome::Fallback => Verdict::Apply,
            ApplyOutcome::MissingArrow => Verdict::NoServerArrow,
        }
    } else {
        v
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub class: String,
    pub seen_at: [f32; 3],
    pub local: [f32; 3],
    pub bone: String,
    pub bone_local: Option<[f32; 3]>,
    pub mesh_local: Option<[f32; 3]>,
}

impl Claim {
    /// True when the client reported no skeletal-mesh bone hit (`bone == "None"` and no bone pose).
    /// Non-arrow `AShooterProjectile`s (e.g. client-local wild Dilo spit, bolas, slingshot rocks)
    /// collide against capsules and always produce boneless claims.
    pub fn is_boneless(&self) -> bool {
        self.bone == "None" && self.bone_local.is_none()
    }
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
    IgnoredNonArrow,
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
            Verdict::IgnoredNonArrow => "ignored_non_arrow",
            Verdict::Redirected => "redirected",
        }
    }
}

/// Verdict when a claim could not be paired with any server `PrimalProjectileArrow` (landed or in flight).
/// Boneless claims with no server arrow come from non-arrow `AShooterProjectile`s (e.g. wild Dilo spit,
/// bolas, slingshots) and are ignored rather than counted as rejected arrow shots; real boned arrow
/// claims still report `NoServerArrow` so real hitreg failures stay visible.
pub fn unpaired_verdict(claim: &Claim) -> Verdict {
    if claim.is_boneless() {
        Verdict::IgnoredNonArrow
    } else {
        Verdict::NoServerArrow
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

    #[test]
    fn single_arrow_hitting_landscape_settles_in_0_ms() {
        assert!(should_settle_landing(false, 0.0, false, 0.0));
        assert!(should_settle_landing(false, 0.0, false, 0.05));
        assert!(should_settle_landing(true, 0.0, false, 0.0));
        assert!(should_settle_landing(true, 0.0, true, 0.5));
    }

    #[test]
    fn two_arrows_in_flight_still_wait_up_to_settle_s_before_taking_ground_hit() {
        assert!(!should_settle_landing(false, 0.0, true, 0.0));
        assert!(!should_settle_landing(false, SETTLE_S - 0.001, true, 0.0));
        assert!(should_settle_landing(false, SETTLE_S, true, 0.0));
        assert!(should_settle_landing(false, SETTLE_S + 0.1, true, 0.0));
    }

    #[test]
    fn stale_prior_ground_landing_does_not_hijack_new_shot_in_0_ms() {
        // Prior missed shot that hit ground 0.8 s before the new claim is outside the causal window.
        assert!(!is_pairable_landing(false, -0.8));
        assert!(!is_pairable_landing(false, -(PRE_CLAIM_GROUND_WINDOW_S + 0.01)));
        // Arrow flying past dino and hitting landscape up to PAIR_WINDOW_S later pairs normally.
        assert!(is_pairable_landing(false, 0.0));
        assert!(is_pairable_landing(false, 0.8));
        assert!(is_pairable_landing(false, PAIR_WINDOW_S));
        assert!(!is_pairable_landing(false, PAIR_WINDOW_S + 0.01));
        // Direct character hits remain pairable across the full window even with client RPC lag.
        assert!(is_pairable_landing(true, -0.8));
        assert!(is_pairable_landing(true, 0.8));
        assert!(!is_pairable_landing(false, f32::NAN));

        // Ambiguous pre-claim ground landing (between PRE_CLAIM_INSTANT_S and PRE_CLAIM_GROUND_WINDOW_S)
        // waits up to SETTLE_S instead of 0 ms instant-settling so the new shot's server arrow can arrive.
        assert!(is_pairable_landing(false, -0.25));
        assert!(!should_settle_landing(false, 0.0, false, 0.25));
        assert!(!should_settle_landing(false, SETTLE_S - 0.01, false, 0.25));
        assert!(should_settle_landing(false, SETTLE_S, false, 0.25));
    }

    #[test]
    fn unpaired_boneless_non_arrow_claim_is_ignored_while_boned_arrow_stays_no_server_arrow() {
        // Live TheIsland spurious wild-Dilo-spit claims observed from client v8:
        let iguanodon = parse("arkmods hit Iguanodon_Character_BP_C -123373 173158 -9218 -83 115 -67 None").unwrap();
        let achatina = parse("arkmods hit Achatina_Character_BP_C -172558 143085 -14401 -53 -10 -11 None").unwrap();
        assert!(iguanodon.is_boneless());
        assert!(achatina.is_boneless());
        assert_eq!(unpaired_verdict(&iguanodon), Verdict::IgnoredNonArrow);
        assert_eq!(unpaired_verdict(&achatina).key(), "ignored_non_arrow");
        assert_eq!(held_hit(Verdict::IgnoredNonArrow), HeldHit::Stands);

        // Real bow/crossbow arrow claim with a hit bone still reports NoServerArrow when unpaired.
        let trike = parse("arkmods hit Trike_Character_BP_C -114384 182543 -7991 25 118 58 c_back2 -57 67 52 -0 0 -188").unwrap();
        assert!(!trike.is_boneless());
        assert_eq!(unpaired_verdict(&trike), Verdict::NoServerArrow);
    }

    #[test]
    fn keep_alive_clamp_lifts_broken_arrows_past_pair_window() {
        assert_eq!(clamp_keep_alive(-1.0), KEEP_ALIVE_MIN_S);
        assert_eq!(clamp_keep_alive(0.0), KEEP_ALIVE_MIN_S);
        assert_eq!(clamp_keep_alive(0.5), KEEP_ALIVE_MIN_S);
        assert_eq!(clamp_keep_alive(3.0), 3.0);
        assert_eq!(clamp_keep_alive(f32::NAN), KEEP_ALIVE_MIN_S);
        assert!(KEEP_ALIVE_MIN_S > PAIR_WINDOW_S);
    }

    /// Pickups by a player standing beside the arrow: stock's looping 0.25 s timer, where each
    /// `Destroy()` is refused while the arrow is younger than its post-explosion lifespan.
    fn pickups(arrow: KeptArrow) -> u32 {
        let mut given = 0;
        for tick in 1..=40 {
            let age = tick as f32 * 0.25;
            if age >= KEEP_ALIVE_MIN_S {
                break;
            }
            given += u32::from(arrow.pickup_item != 0);
            if age >= arrow.post_explosion_lifespan {
                break;
            }
        }
        given
    }

    #[test]
    fn a_kept_alive_arrow_is_picked_up_once_and_a_broken_one_never() {
        for stock in [-1.0, 0.0] {
            let clamped = KeptArrow { post_explosion_lifespan: clamp_keep_alive(stock), pickup_item: 0x1000 };
            assert_eq!(pickups(clamped), 5, "the duplication the live server showed");
            assert_eq!(pickups(after_kept_impact(clamped, stock, false)), 1);
            let broken = after_kept_impact(clamped, stock, true);
            assert_eq!(pickups(broken), 0);
            assert_eq!(broken.post_explosion_lifespan, KEEP_ALIVE_MIN_S);
        }
    }

    #[test]
    fn broken_or_expired_arrow_uses_damage_fallback_instead_of_no_server_arrow() {
        let snap = ArrowDamageSnap {
            direct_damage: 95.0,
            direct_impulse: 400.0,
            damage_type: 0xdead_beef,
            controller: 0x1000,
            causer: 0x2000,
        };
        assert_eq!(choose_apply_path(true, Some(&snap)), ApplyOutcome::Native);
        assert_eq!(choose_apply_path(false, Some(&snap)), ApplyOutcome::Fallback);
        assert_eq!(choose_apply_path(false, None), ApplyOutcome::MissingArrow);
        assert_eq!(
            choose_apply_path(false, Some(&ArrowDamageSnap { direct_damage: 0.0, ..snap })),
            ApplyOutcome::MissingArrow
        );

        assert_eq!(resolve_applied_verdict(Verdict::Apply, false, ApplyOutcome::Fallback), Verdict::Apply);
        assert_eq!(resolve_applied_verdict(Verdict::Apply, true, ApplyOutcome::Fallback), Verdict::Redirected);
        assert_eq!(resolve_applied_verdict(Verdict::Apply, false, ApplyOutcome::MissingArrow), Verdict::NoServerArrow);
        assert_eq!(resolve_applied_verdict(Verdict::Blocked, false, ApplyOutcome::MissingArrow), Verdict::Blocked);
    }

    #[test]
    fn held_server_hits_and_sky_in_flight_arrows_settle_in_tens_of_ms_not_1200ms() {
        assert!(!should_release_held(0.0));
        assert!(!should_release_held(HELD_RELEASE_S - 0.01));
        assert!(should_release_held(HELD_RELEASE_S));
        assert!(HELD_RELEASE_S <= 0.15 && HELD_RELEASE_S < PAIR_WINDOW_S);

        assert!(!should_settle_in_flight(0.0, true));
        assert!(!should_settle_in_flight(IN_FLIGHT_SETTLE_S, false));
        assert!(!should_settle_in_flight(IN_FLIGHT_SETTLE_S - 0.01, true));
        assert!(should_settle_in_flight(IN_FLIGHT_SETTLE_S, true));
        assert!(IN_FLIGHT_SETTLE_S <= 0.10 && IN_FLIGHT_SETTLE_S < PAIR_WINDOW_S);
    }
}

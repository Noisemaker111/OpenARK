use super::*;

const CROSSBOW: Config = Config { per_clip: 1, dont_take_ammo: false, full_from_single: false, allow_full_clip: false };

#[test]
fn clip_math_matches_reload_weapon() {
    assert_eq!(reloaded_clip(CROSSBOW, 0, 40), Some(1));
    assert_eq!(reloaded_clip(CROSSBOW, 1, 40), None, "full clip: ReloadWeapon changes nothing");
    assert_eq!(reloaded_clip(CROSSBOW, 0, 0), None, "no ammo: nothing to load");
    let rifle = Config { per_clip: 10, ..CROSSBOW };
    assert_eq!(reloaded_clip(rifle, 3, 40), Some(10));
    assert_eq!(reloaded_clip(rifle, 3, 4), Some(7), "partial: only the ammo there is");
    let single = Config { per_clip: 6, full_from_single: true, ..CROSSBOW };
    assert_eq!(reloaded_clip(single, 2, 1), Some(6), "one item fills the clip");
    assert_eq!(reloaded_clip(single, 2, 0), None);
    let free = Config { per_clip: 5, dont_take_ammo: true, ..CROSSBOW };
    assert_eq!(reloaded_clip(free, 0, 0), Some(5));
}

#[test]
fn first_server_clip_answers_the_prediction() {
    let p = Pending { weapon: 7, clip: 1, at_ms: 0 };
    assert_eq!(answer(&p, 7, 1), Some(Answer::Agrees));
    assert_eq!(answer(&p, 7, 0), Some(Answer::Overrules), "refused reload or no ammo on the server");
    assert_eq!(answer(&p, 8, 1), None, "another weapon's clip");
}

fn s(clip: i32, state: u32, pending: bool, wants_fire: bool) -> Option<Sample> {
    Some(Sample { weapon: 1, clip, state, pending, blocked: pending, wants_fire })
}

#[test]
fn round_trip_after_the_animation_is_dead_time_and_lost_clicks() {
    let mut t = Tracker::default();
    assert_eq!(t.step(0, s(0, 0, false, false)), None);
    assert_eq!(t.step(10, s(0, 2, true, false)), None);
    assert_eq!(t.step(1900, s(0, 2, true, false)), None);
    // This game's ReloadWeapon cleared bPendingReload; the server's clip is still on its way.
    assert_eq!(t.step(2000, s(0, 0, false, false)), None);
    assert_eq!(t.step(2050, s(0, 0, false, true)), None);
    assert_eq!(t.step(2100, s(0, 0, false, false)), None);
    assert_eq!(t.step(2150, s(0, 0, false, true)), None);
    let r = t.step(2300, s(1, 0, false, true)).unwrap();
    assert_eq!((r.outcome, r.anim_ms, r.dead_ms, r.fire_lost, r.restarts), (Outcome::Ready, 1990, 300, 2, 0));
}

#[test]
fn predicted_reload_is_ready_when_the_animation_ends() {
    let mut t = Tracker::default();
    t.step(0, s(0, 0, false, false));
    t.step(10, s(0, 2, true, false));
    t.mark_predicted();
    let r = t.step(2000, s(1, 0, false, false)).unwrap();
    assert_eq!((r.dead_ms, r.predicted, r.fire_lost), (0, true, 0));
}

#[test]
fn reload_started_again_before_ammo_is_a_double_reload() {
    let mut t = Tracker::default();
    t.step(0, s(0, 2, true, false));
    t.step(2000, s(0, 0, false, false));
    t.step(4000, s(0, 2, true, false));
    t.step(6000, s(0, 0, false, false));
    let r = t.step(6100, s(1, 0, false, false)).unwrap();
    assert_eq!((r.restarts, r.dead_ms), (1, 100));
}

#[test]
fn swap_and_give_up_close_the_reload() {
    let mut t = Tracker::default();
    t.step(0, s(0, 2, true, false));
    let r = t.step(500, Some(Sample { weapon: 2, ..Default::default() })).unwrap();
    assert_eq!(r.outcome, Outcome::Swapped);
    t.step(1000, Some(Sample { weapon: 2, pending: true, state: 2, ..Default::default() }));
    t.step(3000, Some(Sample { weapon: 2, ..Default::default() }));
    let r = t.step(3000 + GIVE_UP_MS, Some(Sample { weapon: 2, ..Default::default() })).unwrap();
    assert_eq!(r.outcome, Outcome::Stuck);
}

#[test]
fn totals_count_only_real_dead_time() {
    let mut tot = Totals::default();
    let r = Report { weapon: 1, outcome: Outcome::Ready, anim_ms: 2000, dead_ms: 20, fire_lost: 0, restarts: 0, predicted: true, refused: false };
    tot.add(&r);
    tot.add(&Report { dead_ms: 250, fire_lost: 1, predicted: false, ..r });
    assert_eq!((tot.reloads, tot.dead, tot.dead_ms_max, tot.fire_lost, tot.predicted), (2, 1, 250, 1, 1));
}

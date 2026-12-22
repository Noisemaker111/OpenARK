use std::sync::Arc;

use super::model::*;
use crate::map::tames::MapTame;

fn tame(id: u64, name: &str, x: f32) -> MapTame {
    MapTame { id, species_path: Arc::from("/Game/Rex"), species_name: Arc::from("Rex"), level: 150, flags: 0, world: [x, 0.0, 0.0], name: name.into() }
}

fn menu_with(state: &str, tames: &[MapTame], now: u64) -> Phone {
    let mut p = Phone::default();
    assert_eq!(p.on_key(true, VK_UP, true, now), (true, Effect::AskState));
    p.on_state(parse_state(state, now).expect(state), tames);
    p.tick(now + CALL_MS);
    assert_eq!(p.stage, Stage::Menu);
    p
}

/// The picture on the app's "tame phone" card: with `OPENARK_PHONE_DUMP=<file>` set, writes the
/// phone over a full tribe as a ui-dump, which `openark mod ui --dump` renders.
#[test]
fn picture_dump() {
    let Ok(out) = std::env::var("OPENARK_PHONE_DUMP") else { return };
    let named = |id, name: &str, species: &str, level| MapTame { id, species_path: Arc::from(species), species_name: Arc::from(species), level, flags: 0, world: [0.0; 3], name: name.into() };
    let tames = [named(1, "Blue", "Raptor", 224), named(2, "Big Bertha", "Rex", 301), named(3, "", "Argentavis", 188), named(4, "Pickle", "Parasaur", 96), named(5, "", "Ankylosaurus", 173), named(6, "Dumpling", "Doedicurus", 152)];
    let phone = menu_with("state|tek|0|", &tames, 0);
    let mut list = crate::hud::draw_cmd::DrawList::new(960.0, 600.0);
    super::draw::draw_phone(&mut list, &phone, 0, 10_000);
    let dump = ::ark_ui::dump::UiDump::new("phone", 1, (960.0, 600.0), vec![("phone".into(), list)], Default::default());
    std::fs::write(out, dump.to_json()).expect("write phone dump");
}

#[test]
fn up_arrow_rings_the_tracker_then_shows_the_menu_after_the_call_moment() {
    let mut p = Phone::default();
    assert_eq!(p.on_key(true, VK_UP, false, 0), (false, Effect::None), "chat or inventory open: Up goes to ARK");
    assert_eq!(p.on_key(true, VK_UP, true, 0), (true, Effect::AskState));
    assert!(matches!(p.stage, Stage::Calling { .. }));
    p.on_state(parse_state("state|tek|0|", 200).unwrap(), &[tame(1, "Blue", 0.0)]);
    p.tick(500);
    assert!(matches!(p.stage, Stage::Calling { .. }), "the calling moment lasts CALL_MS even when the server is quick");
    p.tick(CALL_MS);
    assert_eq!(p.stage, Stage::Menu);
    assert_eq!(p.on_key(false, VK_UP, true, CALL_MS), (true, Effect::None), "the Up key-up is taken too");
}

#[test]
fn no_answer_means_no_signal_and_the_phone_goes_away() {
    let mut p = Phone::default();
    p.on_key(true, VK_UP, true, 0);
    p.tick(NO_SIGNAL_MS);
    assert!(matches!(&p.stage, Stage::Done { ok: false, .. }));
    assert!(p.tick(NO_SIGNAL_MS + RESULT_MS));
    assert!(!p.is_open());
}

#[test]
fn picking_a_reachable_tame_calls_it_and_the_answer_starts_the_two_minute_cooldown() {
    let mut p = menu_with("state|radar|0|0,0,0", &[tame(7, "Blue", 500.0), tame(8, "Far", 50_000.0)], 0);
    assert_eq!(p.contacts.iter().map(|c| (c.name.as_str(), c.reachable)).collect::<Vec<_>>(), vec![("Blue", true), ("Far", false)]);
    assert_eq!(p.on_key(true, VK_RETURN, false, 2_000), (true, Effect::Summon(7)));
    p.on_result("ok|Blue|120", 2_100);
    assert!(matches!(&p.stage, Stage::Done { ok: true, text, .. } if text == "Blue is on the way"));
    assert_eq!(p.cooldown_s(2_100), 120);
    assert_eq!(p.cooldown_s(2_100 + 61_000), 59);
}

#[test]
fn a_tracker_only_reaches_100_m_a_tek_tracker_reaches_all() {
    let tames = [tame(1, "Near", 9_000.0), tame(2, "Far", 10_500.0)];
    let radar = parse_state("state|radar|0|0,0,0", 0).unwrap();
    assert_eq!(contacts(&tames, &radar).iter().map(|c| c.reachable).collect::<Vec<_>>(), vec![true, false]);
    let tek = parse_state("state|tek|0|", 0).unwrap();
    assert!(contacts(&tames, &tek).iter().all(|c| c.reachable));
    // Picking an out-of-range tame says so and sends nothing.
    let mut p = menu_with("state|radar|0|0,0,0", &tames, 0);
    p.select(1);
    assert_eq!(p.pick(2_000), Effect::None);
    assert!(matches!(&p.stage, Stage::Done { ok: false, text, .. } if text.contains("100 m")));
}

#[test]
fn no_tracker_unpowered_or_recharging_blocks_every_call_and_says_why() {
    let tames = [tame(1, "Blue", 0.0)];
    let p = menu_with("state|none|0|", &tames, 0);
    assert!(p.blocked(2_000).unwrap().starts_with("No tracker at your base"));
    let mut p = menu_with("state|unpowered|0|", &tames, 0);
    assert_eq!(p.blocked(2_000).as_deref(), Some("Your tracker has no power."));
    assert_eq!(p.pick(2_000), Effect::None);
    let mut p = menu_with("state|tek|95|", &tames, 0);
    assert_eq!(p.blocked(CALL_MS).as_deref(), Some("Tracker recharging: 1:34"));
    assert_eq!(p.on_key(true, VK_RETURN, false, CALL_MS), (true, Effect::None));
}

#[test]
fn arrows_and_number_keys_move_through_the_list_and_esc_hangs_up() {
    let tames: Vec<MapTame> = (0..10).map(|i| tame(i, &format!("T{i:02}"), 0.0)).collect();
    let mut p = menu_with("state|tek|0|", &tames, 0);
    p.on_key(true, VK_UP, false, 2_000);
    assert_eq!(p.selected, 9, "up from the top wraps to the bottom");
    assert_eq!(p.scroll, 3);
    p.on_key(true, VK_DOWN, false, 2_000);
    assert_eq!((p.selected, p.scroll), (0, 0));
    assert_eq!(p.on_key(true, 0x33, false, 2_000), (true, Effect::Summon(2)), "3 calls the third row");
    let mut p = menu_with("state|tek|0|", &tames, 0);
    assert_eq!(p.on_key(true, 0x57, false, 2_000), (false, Effect::None), "W still walks");
    assert_eq!(p.on_key(true, VK_ESCAPE, false, 2_000), (true, Effect::None));
    assert!(!p.is_open());
    assert_eq!(p.on_key(false, VK_ESCAPE, false, 2_100), (true, Effect::None), "Esc's key-up never reaches ARK's pause menu");
}

#[test]
fn server_error_codes_read_as_plain_words() {
    assert_eq!(error_text("cooldown:87"), "tracker recharging (1:27)");
    assert_eq!(error_text("no_tracker"), "no tracker at your base");
    assert_eq!(error_text("unpowered"), "your tracker has no power");
    assert_eq!(error_text("out_of_range"), "it's more than 100 m from your Tracker");
    let mut p = menu_with("state|tek|0|", &[tame(1, "Blue", 0.0)], 0);
    p.pick(2_000);
    p.on_result("err|cooldown:30", 2_100);
    assert_eq!(p.cooldown_s(2_100), 30);
    assert!(parse_state("state|weird|0|", 0).is_none());
}

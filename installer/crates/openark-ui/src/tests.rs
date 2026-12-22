use rune::{Env, Runtime};

use crate::content::FEATURES;
use crate::model::{Action, ModList, Page, Pad, UiModel};
use crate::{scenes, spec, view};

const FRAME_DT: f64 = 1.0 / 60.0;

type Rt = Runtime<UiModel>;

fn step_frames(rt: &mut Rt, count: usize) {
    for _ in 0..count {
        rt.step_headless(FRAME_DT);
    }
}

fn state(rt: &mut Rt) -> &mut UiModel {
    rt.split_state_and_text_mut().0
}

fn runtime(scene: fn(&mut UiModel), size: (f32, f32)) -> Rt {
    let mut model = UiModel::default();
    scene(&mut model);
    let mut rt = spec().with_state(model).headless_runtime(size, Env::new(true, 1.0));
    step_frames(&mut rt, 3);
    rt
}

#[test]
fn every_scene_fits_every_window() {
    let mut bad = Vec::new();
    for (name, scene) in scenes::SCENES {
        for size in [view::MIN_SIZE, view::DEFAULT_SIZE, (2560.0, 1440.0)] {
            let rt = runtime(*scene, size);
            for w in rt.overflow_warnings() {
                bad.push(format!("{name} {size:?}: {}", w.message));
            }
        }
    }
    assert!(bad.is_empty(), "{} overflows:\n{}", bad.len(), bad.join("\n"));
}

fn click(rt: &mut Rt, key: &str) -> Vec<Action> {
    rt.click(key);
    step_frames(rt, 2);
    state(rt).take_actions()
}

#[test]
fn a_player_can_reach_every_section_and_join() {
    let mut rt = runtime(scenes::base_ready, view::DEFAULT_SIZE);
    let last = state(&mut rt).current().expect("a last-played server").key.clone();
    let join = click(&mut rt, "join");
    assert!(matches!(join.as_slice(), [Action::Join(Some(k))] if *k == last), "{join:?}");
    click(&mut rt, "nav-mods");
    assert_eq!(state(&mut rt).page, Page::Mods);
    assert_eq!(state(&mut rt).mod_list, ModList::Ours);
    click(&mut rt, "nav-host");
    assert_eq!(state(&mut rt).page, Page::Host);
    click(&mut rt, "nav-settings");
    assert_eq!(state(&mut rt).page, Page::Settings);
}

#[test]
fn a_feature_card_opens_turns_and_closes() {
    let mut rt = runtime(scenes::base_ready, view::DEFAULT_SIZE);
    click(&mut rt, &format!("feature-{}", FEATURES[0].id));
    assert_eq!(state(&mut rt).feature_open, Some(0));
    click(&mut rt, "feature-following");
    assert_eq!(state(&mut rt).feature_open, Some(1));
    click(&mut rt, "feature-close");
    assert_eq!(state(&mut rt).feature_open, None);
}

#[test]
fn a_controller_moves_along_the_cards_and_opens_one() {
    let mut rt = runtime(scenes::base_ready, view::DEFAULT_SIZE);
    for pad in [Pad::Left, Pad::Right, Pad::Right, Pad::Open] {
        rt.update(|m, _| m.push(Action::Pad(pad)));
    }
    assert_eq!(state(&mut rt).feature_open, Some(2));
    rt.update(|m, _| m.push(Action::Pad(Pad::Back)));
    assert_eq!(state(&mut rt).feature_open, None);
}

/// Where the first card is drawn; it moves left as the strip scrolls.
fn first_card_x(rt: &mut Rt) -> f32 {
    step_frames(rt, 40);
    rt.find(&format!("feature-{}", FEATURES[0].id)).expect("first card").0
}

#[test]
fn the_arrows_move_the_card_strip() {
    let mut rt = runtime(scenes::base_ready, view::DEFAULT_SIZE);
    let start = first_card_x(&mut rt);
    click(&mut rt, "showcase-next");
    let after = first_card_x(&mut rt);
    assert!(after < start - 200.0, "{start} -> {after}");
    click(&mut rt, "showcase-back");
    let back = first_card_x(&mut rt);
    assert!(back > after + 200.0, "{after} -> {back}");
}

#[test]
fn a_new_player_is_offered_the_small_install() {
    let (_, scene) = scenes::SCENES.iter().find(|s| s.0 == "first-run-no-ark").expect("scene");
    let mut rt = runtime(*scene, view::DEFAULT_SIZE);
    let actions = click(&mut rt, "install-small");
    assert_eq!(actions, [Action::InstallSmall]);
}

#[test]
fn hosting_can_be_hidden_and_says_when_it_is_not_open() {
    let mut rt = runtime(scenes::base_ready, view::DEFAULT_SIZE);
    assert!(state(&mut rt).hosting.url.is_empty());
    rt.update(|m, _| m.hosting.hidden = true);
    step_frames(&mut rt, 2);
    assert!(rt.find("nav-host").is_none());
    assert!(rt.find("band-host").is_none());
}

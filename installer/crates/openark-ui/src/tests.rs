use rune::tooling::HeadlessStepperConfig;

use crate::content::FEATURES;
use crate::model::{Action, ModList, Page, Pad, UiModel};
use crate::{scenes, spec, view};

type Stepper = rune::tooling::HeadlessStepper<UiModel>;

fn stepper(scene: fn(&mut UiModel), size: (f32, f32)) -> Stepper {
    let mut state = UiModel::default();
    scene(&mut state);
    let config = HeadlessStepperConfig::default().size(size.0, size.1);
    let mut s = spec().with_state(state).headless_stepper(config).expect("headless renderer");
    s.step_frames(3).expect("frames");
    s
}

#[test]
fn every_scene_fits_every_window() {
    let mut bad = Vec::new();
    for (name, scene) in scenes::SCENES {
        for size in [view::MIN_SIZE, view::DEFAULT_SIZE, (2560.0, 1440.0)] {
            let s = stepper(*scene, size);
            for w in s.runtime().overflow_warnings() {
                bad.push(format!("{name} {size:?}: {}", w.message));
            }
        }
    }
    assert!(bad.is_empty(), "{} overflows:\n{}", bad.len(), bad.join("\n"));
}

fn click(s: &mut Stepper, key: &str) -> Vec<Action> {
    s.runtime_mut().click(key);
    s.step_frames(2).expect("frames");
    s.state_mut().take_actions()
}

#[test]
fn a_player_can_reach_every_section_and_join() {
    let mut s = stepper(scenes::base_ready, view::DEFAULT_SIZE);
    let last = s.state().current().expect("a last-played server").key.clone();
    let join = click(&mut s, "join");
    assert!(matches!(join.as_slice(), [Action::Join(Some(k))] if *k == last), "{join:?}");
    click(&mut s, "nav-mods");
    assert_eq!(s.state().page, Page::Mods);
    assert_eq!(s.state().mod_list, ModList::Ours);
    click(&mut s, "nav-host");
    assert_eq!(s.state().page, Page::Host);
    click(&mut s, "nav-settings");
    assert_eq!(s.state().page, Page::Settings);
}

#[test]
fn a_feature_card_opens_turns_and_closes() {
    let mut s = stepper(scenes::base_ready, view::DEFAULT_SIZE);
    click(&mut s, &format!("feature-{}", FEATURES[0].id));
    assert_eq!(s.state().feature_open, Some(0));
    click(&mut s, "feature-following");
    assert_eq!(s.state().feature_open, Some(1));
    click(&mut s, "feature-close");
    assert_eq!(s.state().feature_open, None);
}

#[test]
fn a_controller_moves_along_the_cards_and_opens_one() {
    let mut s = stepper(scenes::base_ready, view::DEFAULT_SIZE);
    for pad in [Pad::Left, Pad::Right, Pad::Right, Pad::Open] {
        s.update(|m, _| m.push(Action::Pad(pad)));
    }
    assert_eq!(s.state().feature_open, Some(2));
    s.update(|m, _| m.push(Action::Pad(Pad::Back)));
    assert_eq!(s.state().feature_open, None);
}

/// Where the first card is drawn; it moves left as the strip scrolls.
fn first_card_x(s: &mut Stepper) -> f32 {
    s.step_frames(40).expect("frames");
    s.runtime().find(&format!("feature-{}", FEATURES[0].id)).expect("first card").0
}

#[test]
fn the_arrows_move_the_card_strip() {
    let mut s = stepper(scenes::base_ready, view::DEFAULT_SIZE);
    let start = first_card_x(&mut s);
    click(&mut s, "showcase-next");
    let after = first_card_x(&mut s);
    assert!(after < start - 200.0, "{start} -> {after}");
    click(&mut s, "showcase-back");
    let back = first_card_x(&mut s);
    assert!(back > after + 200.0, "{after} -> {back}");
}

#[test]
fn a_new_player_is_offered_the_small_install() {
    let (_, scene) = scenes::SCENES.iter().find(|s| s.0 == "first-run-no-ark").expect("scene");
    let mut s = stepper(*scene, view::DEFAULT_SIZE);
    let actions = click(&mut s, "install-small");
    assert_eq!(actions, [Action::InstallSmall]);
}

#[test]
fn hosting_can_be_hidden_and_says_when_it_is_not_open() {
    let mut s = stepper(scenes::base_ready, view::DEFAULT_SIZE);
    assert!(s.state().hosting.url.is_empty());
    s.update(|m, _| m.hosting.hidden = true);
    s.step_frames(2).expect("frames");
    assert!(s.runtime().find("nav-host").is_none());
    assert!(s.runtime().find("band-host").is_none());
}

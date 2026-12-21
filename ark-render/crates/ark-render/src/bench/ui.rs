//! The UI proof steps (`phone`, `phone-close`, `wheel-open`, `wheel-close`, `ui-dump`): each
//! presses what a player presses, through the phone's and the wheel's own input paths, and fails
//! with what the game shows when the thing does not happen. `ui-dump` writes the next whole HUD
//! frame (`hud::capture`) as an `ark_ui::dump::UiDump`.

use core::ffi::c_void;
use std::collections::BTreeMap;
use std::path::PathBuf;

use ::ark_ui::dump::UiDump;

use crate::bench_script::{Step, WheelKey};
use crate::hud::capture;
use crate::phone::{self, BenchStage, model::{VK_ESCAPE, VK_UP}};
use crate::wheel::bench::{self as wheel, Key};

/// After a join the server takes a moment to speak arkmods, which the phone needs.
const PHONE_CAN_OPEN_S: f64 = 20.0;
/// The phone gives up on the server after `phone::model::NO_SIGNAL_MS` (6 s).
const PHONE_ANSWER_S: f64 = 10.0;
/// The ping key's hold time is 350 ms, R's 200 ms, the fade-in 90 ms.
const WHEEL_OPEN_S: f64 = 5.0;
const CLOSE_S: f64 = 3.0;
const DUMP_S: f64 = 10.0;

/// Where `ui-dump <name>` writes `<name>.json`; `winclient.ts` keeps it as `ui/<name>.json`
/// (`UI_DUMP_DIR` in tools/bench/winclient-payload.ts).
pub(super) fn dump_dir() -> PathBuf {
    crate::exe_dir().join("ark-bench-ui")
}

/// One UI step's progress, dropped when the step ends.
#[derive(Default)]
pub(super) struct UiStep {
    /// Seconds into the step when its key went down.
    pressed_at: Option<f64>,
    /// `ui-dump`: the HUD frame count when it asked for a frame.
    armed_at: Option<u64>,
}

impl Drop for UiStep {
    fn drop(&mut self) {
        if self.armed_at.is_some() {
            capture::disarm();
        }
    }
}

pub(super) enum Tick {
    Wait,
    Done(String),
    Fail(String),
}

fn key_of(k: WheelKey) -> (Key, &'static str) {
    match k {
        WheelKey::Commands => (Key::Middle, "the ping key"),
        WheelKey::Ammo => (Key::Reload, "R"),
    }
}

pub(super) fn tick(st: &mut UiStep, step: &Step, pc: *mut c_void, elapsed: f64) -> Tick {
    match step {
        Step::Phone => phone_open(st, elapsed),
        Step::PhoneClose => phone_close(st, elapsed),
        Step::WheelOpen(k) => wheel_open(st, *k, pc, elapsed),
        Step::WheelClose => wheel_close(st, elapsed),
        Step::UiDump(name) => ui_dump(st, name, elapsed),
        _ => Tick::Fail(format!("{} is not a UI step", step.short_label())),
    }
}

fn phone_open(st: &mut UiStep, elapsed: f64) -> Tick {
    let Some(at) = st.pressed_at else {
        if phone::bench_stage() != BenchStage::Closed {
            st.pressed_at = Some(elapsed); // already up: pressing up again would move the selection
            return Tick::Wait;
        }
        if !phone::bench_can_open() {
            return if elapsed >= PHONE_CAN_OPEN_S {
                Tick::Fail(format!("phone: the up arrow cannot open it after {PHONE_CAN_OPEN_S} s: not in the world on a server that speaks arkmods, or ARK UI (inventory, map, menu) or a wheel has the screen"))
            } else {
                Tick::Wait
            };
        }
        phone::bench_press(VK_UP);
        st.pressed_at = Some(elapsed);
        return Tick::Wait;
    };
    match phone::bench_stage() {
        BenchStage::Menu => Tick::Done(format!("phone: open, {}", phone::bench_describe())),
        BenchStage::Calling | BenchStage::Sending if elapsed - at < PHONE_ANSWER_S => Tick::Wait,
        BenchStage::Calling | BenchStage::Sending => Tick::Fail(format!("phone: still calling {PHONE_ANSWER_S} s after the up arrow ({})", phone::bench_describe())),
        BenchStage::Done(text) => Tick::Fail(format!("phone: opened, then said {text:?} instead of listing tames (the server did not answer phonestate)")),
        BenchStage::Closed => Tick::Fail("phone: the up arrow did not open it, or ARK's UI took the screen and put it away".into()),
    }
}

fn phone_close(st: &mut UiStep, elapsed: f64) -> Tick {
    if st.pressed_at.is_none() {
        if phone::bench_stage() == BenchStage::Closed {
            return Tick::Done("phone-close: the phone was not open".into());
        }
        phone::bench_press(VK_ESCAPE);
        st.pressed_at = Some(elapsed);
    }
    match phone::bench_stage() {
        BenchStage::Closed => Tick::Done("phone-close: Esc put the phone away".into()),
        _ if elapsed >= CLOSE_S => Tick::Fail(format!("phone-close: still open {CLOSE_S} s after Esc ({})", phone::bench_describe())),
        _ => Tick::Wait,
    }
}

fn wheel_open(st: &mut UiStep, k: WheelKey, pc: *mut c_void, elapsed: f64) -> Tick {
    let (key, key_name) = key_of(k);
    if st.pressed_at.is_none() {
        if let Err(why) = wheel::prepare() {
            return Tick::Fail(format!("wheel-open: {why}"));
        }
        if wheel::is_open() {
            return Tick::Fail(format!("wheel-open: a wheel is already open ({}); wheel-close first", wheel::describe()));
        }
        st.pressed_at = Some(elapsed);
    }
    // Again every tick: R's press is routed until the router holds it; a held key repeats nothing.
    wheel::press(key);
    match wheel::open_wheel() {
        Some(kind) if wheel::opens(key, kind) => {
            let equipped = match (key, wheel::equipped_ammo()) {
                (Key::Reload, Some(name)) => format!("; {name} says EQUIPPED"),
                (Key::Reload, None) => "; no slot says EQUIPPED (the type in the gun is not in the inventory)".into(),
                _ => String::new(),
            };
            Tick::Done(format!("wheel-open: holding {key_name}, {}{equipped}", wheel::describe()))
        }
        Some(kind) => {
            wheel::release(true);
            Tick::Fail(format!("wheel-open: holding {key_name} opened the {kind} wheel"))
        }
        None if elapsed >= WHEEL_OPEN_S => {
            let why = wheel::why_not(pc, key);
            wheel::release(true);
            Tick::Fail(format!("wheel-open: no wheel {WHEEL_OPEN_S} s into holding {key_name}: {why}"))
        }
        None => Tick::Wait,
    }
}

fn wheel_close(st: &mut UiStep, elapsed: f64) -> Tick {
    if st.pressed_at.is_none() {
        st.pressed_at = Some(elapsed);
        let held = wheel::held();
        if held == 0 {
            if !wheel::is_open() {
                return Tick::Done("wheel-close: no wheel was open".into());
            }
            // Open with no key held (a sticky tame sub-menu): Esc's cancel.
            wheel::release(true);
        } else {
            wheel::release(false);
        }
    }
    if !wheel::is_open() {
        Tick::Done("wheel-close: let go, the wheel closed".into())
    } else if elapsed >= CLOSE_S {
        wheel::release(true);
        Tick::Fail(format!("wheel-close: the wheel stayed open {CLOSE_S} s after the key was let go"))
    } else {
        Tick::Wait
    }
}

fn ui_dump(st: &mut UiStep, name: &str, elapsed: f64) -> Tick {
    let Some(armed_at) = st.armed_at else {
        st.armed_at = Some(capture::arm());
        return Tick::Wait;
    };
    let Some(frame) = capture::take_after(armed_at) else {
        return if elapsed >= DUMP_S {
            Tick::Fail(format!("ui-dump {name}: no whole HUD frame in {DUMP_S} s (AShooterHUD::DrawHUD did not run: no HUD, or the payload's HUD hook is off)"))
        } else {
            Tick::Wait
        };
    };
    capture::disarm();
    st.armed_at = None;
    let state = BTreeMap::from([("phone".to_string(), phone::bench_describe()), ("wheel".to_string(), wheel::describe())]);
    let lists = frame.lists.into_iter().map(|(s, l)| (s.to_string(), l)).collect();
    let dump = UiDump::new(name, frame.frame, frame.viewport, lists, state);
    let dir = dump_dir();
    let path = dir.join(format!("{name}.json"));
    let tmp = dir.join(format!("{name}.json.tmp"));
    let written = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&tmp, dump.to_json())).and_then(|_| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        return Tick::Fail(format!("ui-dump {name}: writing {}: {e}", path.display()));
    }
    let cmds: usize = dump.panels.iter().map(|p| p.list.cmds.len()).sum();
    let dropped: usize = dump.panels.iter().map(|p| p.dropped_non_finite).sum();
    Tick::Done(format!(
        "ui-dump {name}: frame {} at {}x{}, open [{}], {} panel(s), {cmds} draw command(s){} -> {}",
        dump.frame,
        dump.viewport.w,
        dump.viewport.h,
        dump.open.join(", "),
        dump.panels.len(),
        if dropped > 0 { format!(" ({dropped} non-finite left out)") } else { String::new() },
        path.display()
    ))
}

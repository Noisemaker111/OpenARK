//! The tame phone (Jon, Dec 20: "in gta 5 you can pull up your phone with up arrow ... select
//! whoever for your car and it arrived right infront of you"). Up arrow raises a phone that calls
//! the tribe's tracker, then lists the tribe's tames; pick one and it lands beside you. The server
//! decides (livemods `map_social::tames`): a placed, powered tracker is required (a running
//! Generator reaches 100 m around itself, a powered Tek Transmitter reaches everywhere), and one
//! call per two minutes, shared with the map's right-click "Teleport to me".
//!
//! Wiring, all on the game thread: `takes_window_message` runs in the map module's
//! `ProcessMessage` detour before the wheels; `draw_on_hud` runs every `AShooterHUD::DrawHUD`;
//! `on_server_reply` gets `phone_res`; `agent_action` serves `OpenARK.exe game action phone:<...>`
//! so screenshots and proofs need no real keyboard.

pub mod draw;
pub mod model;
#[cfg(test)]
mod tests;

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use self::model::{Effect, Phone, parse_state};
use crate::hud::canvas::CanvasCtx;
use crate::hud::draw_cmd::DrawList;

const WM_ACTIVATE: u32 = 0x0006;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12;

struct Live {
    phone: Phone,
    opened_ms: u64,
}

static STATE: Mutex<Live> = Mutex::new(Live { phone: Phone::new(), opened_ms: 0 });
/// Set every frame: in the world on a server that speaks arkmods, and nothing else has the keyboard.
static CAN_OPEN: AtomicBool = AtomicBool::new(false);
static OPEN_FLAG: AtomicBool = AtomicBool::new(false);

/// True while the tame phone overlay is open on screen.
pub fn is_open() -> bool {
    OPEN_FLAG.load(Ordering::Acquire)
}

fn now_ms() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn apply(effect: Effect) {
    match effect {
        Effect::None => {}
        Effect::AskState => crate::map::send_wire("phonestate".into()),
        Effect::Summon(id) => {
            crate::log(&format!("phone: calling tame {id}"));
            crate::map::send_wire(format!("phonesummon {id}"));
        }
    }
}

fn with<R>(f: impl FnOnce(&mut Live) -> R) -> Option<R> {
    STATE.lock().ok().map(|mut l| f(&mut l))
}

/// Up arrow opens the phone; while it is open it takes the arrows, Enter, Space, 1-9, Esc and
/// Backspace (each key's UP too). Everything else reaches ARK. Focus loss closes cleanly and
/// drops held-key state so ARK never sees stuck keys.
pub fn takes_window_message(msg: u32, wparam: usize, lparam: isize) -> bool {
    if msg == WM_KILLFOCUS || (msg == WM_ACTIVATE && (wparam & 0xFFFF) == 0) {
        with(|l| {
            l.phone.close();
            l.phone.release_keys();
            OPEN_FLAG.store(false, Ordering::Release);
        });
        return false;
    }
    if msg != WM_KEYDOWN && msg != WM_KEYUP {
        return false;
    }
    let down = msg == WM_KEYDOWN;
    let repeat = down && (lparam >> 30) & 1 == 1;
    let modifiers =
        crate::ue::is_key_down(VK_CONTROL) || crate::ue::is_key_down(VK_MENU) || crate::ue::is_key_down(VK_SHIFT);
    let now = now_ms();
    let can_open = CAN_OPEN.load(Ordering::Acquire) && crate::ue::ark_has_focus() && !repeat && !modifiers;
    let Some((swallow, effect)) = with(|l| {
        let was_open = l.phone.is_open();
        let r = l.phone.on_key(down, wparam, can_open, now);
        OPEN_FLAG.store(l.phone.is_open(), Ordering::Release);
        if !was_open && l.phone.is_open() {
            l.opened_ms = now;
            crate::log("phone: up arrow, calling the tracker");
        }
        r
    }) else {
        return false;
    };
    apply(effect);
    swallow
}

/// `phone_res <arg>` from the server: the tracker state or a call's result.
pub fn on_server_reply(arg: &str) {
    let now = now_ms();
    let tames = if arg.starts_with("state|") { crate::map::tames_snapshot() } else { Vec::new() };
    with(|l| {
        if !l.phone.is_open() {
            return;
        }
        if let Some(sig) = parse_state(arg, now) {
            l.phone.on_state(sig, &tames);
        } else {
            crate::log(&format!("phone: server says {arg}"));
            l.phone.on_result(arg, now);
        }
    });
}

/// Every `AShooterHUD::DrawHUD`: notes whether the phone may open, runs its timers, draws it.
pub fn draw_on_hud(ctx: &CanvasCtx, pc: *mut c_void) {
    let has_pc = game_toolkit::ptr::GamePtr::<c_void>::from_ptr(pc).is_some();
    let other_open = crate::chat::is_input_open() || crate::map::is_interactive_open() || crate::wheel::is_open();
    let in_world = has_pc
        && !other_open
        && crate::livemods::speaks()
        && crate::pings::ammo_wheel_blocked(pc).is_none()
        && !crate::pings::is_key_claimed_by_game(pc, model::VK_UP as i32);
    CAN_OPEN.store(in_world, Ordering::Release);
    let now = now_ms();
    with(|l| {
        // ARK or another OpenARK overlay took the screen (inventory, map, chat, wheel): put the phone away.
        if l.phone.is_open()
            && (other_open || (has_pc && unsafe { crate::map::is_ark_ui_consuming_input(pc) }))
        {
            l.phone.close();
        }
        l.phone.tick(now);
        OPEN_FLAG.store(l.phone.is_open(), Ordering::Release);
        if l.phone.is_open() {
            let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
            draw::draw_phone(&mut list, &l.phone, l.opened_ms, now);
            ctx.submit_draw_list(&list);
        }
    });
}

/// `game action phone:<what>`: `open`, `down`, `up`, `pick[:<n>]` (1-based row), `close`,
/// `status`. Each answer describes what the phone shows.
pub fn agent_action(arg: &str) -> Result<String, String> {
    let now = now_ms();
    let mut parts = arg.split(':');
    let verb = parts.next().unwrap_or("");
    let effect = with(|l| match verb {
        "open" => {
            if !CAN_OPEN.load(Ordering::Acquire) {
                return Err("the phone can't open here (not in the world on an OpenARK server, or ARK UI is open)".to_string());
            }
            l.opened_ms = now;
            Ok(l.phone.open(now))
        }
        "down" => Ok(l.phone.on_key(true, model::VK_DOWN, false, now).1),
        "up" => Ok(l.phone.on_key(true, model::VK_UP, false, now).1),
        "pick" => {
            if let Some(n) = parts.next().and_then(|s| s.parse::<usize>().ok()).filter(|&n| n >= 1) {
                l.phone.select(n - 1);
            }
            Ok(l.phone.pick(now))
        }
        "close" => {
            l.phone.close();
            Ok(Effect::None)
        }
        "status" | "" => Ok(Effect::None),
        other => Err(format!("unknown phone action '{other}' (open, down, up, pick[:n], close, status)")),
    })
    .ok_or("phone state unavailable")??;
    // The agent presses no real key, so nothing waits for a key-up.
    with(|l| {
        l.phone.release_keys();
        OPEN_FLAG.store(l.phone.is_open(), Ordering::Release);
    });
    apply(effect);
    Ok(with(|l| describe(&l.phone, now)).unwrap_or_default())
}

/// What a bench script's `phone` step waits on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchStage {
    Closed,
    Calling,
    Menu,
    Sending,
    Done(String),
}

/// The bench script's `phone` / `phone-close`: one press of `vk` (down, then up) as the keyboard
/// gives it to `takes_window_message`, minus the window-focus check (a headless client has none).
/// False: the phone may not open here (not in the world on an OpenARK server, or ARK UI is up).
pub fn bench_press(vk: usize) -> bool {
    let now = now_ms();
    let can_open = CAN_OPEN.load(Ordering::Acquire);
    let effect = with(|l| {
        let was_open = l.phone.is_open();
        let (_, effect) = l.phone.on_key(true, vk, can_open, now);
        if !was_open && l.phone.is_open() {
            l.opened_ms = now;
            crate::log("phone: up arrow (bench script), calling the tracker");
        }
        l.phone.on_key(false, vk, can_open, now);
        effect
    });
    let Some(effect) = effect else { return false };
    apply(effect);
    can_open || vk != model::VK_UP
}

/// The phone may open this frame (in the world on an OpenARK server, no ARK UI or wheel up).
pub fn bench_can_open() -> bool {
    CAN_OPEN.load(Ordering::Acquire)
}

pub fn bench_stage() -> BenchStage {
    with(|l| match &l.phone.stage {
        model::Stage::Closed => BenchStage::Closed,
        model::Stage::Calling { .. } => BenchStage::Calling,
        model::Stage::Menu => BenchStage::Menu,
        model::Stage::Sending { .. } => BenchStage::Sending,
        model::Stage::Done { text, .. } => BenchStage::Done(text.clone()),
    })
    .unwrap_or(BenchStage::Closed)
}

/// What the phone shows, as `game action phone:status` says it.
pub fn bench_describe() -> String {
    let now = now_ms();
    with(|l| describe(&l.phone, now)).unwrap_or_default()
}

fn describe(p: &Phone, now: u64) -> String {
    let stage = match &p.stage {
        model::Stage::Closed => "closed".to_string(),
        model::Stage::Calling { .. } => "calling".to_string(),
        model::Stage::Menu => "menu".to_string(),
        model::Stage::Sending { name, .. } => format!("calling {name}"),
        model::Stage::Done { ok, text, .. } => format!("{} {text}", if *ok { "ok" } else { "failed" }),
    };
    let tier = p.signal.as_ref().map_or("?".to_string(), |s| format!("{:?}", s.tier).to_lowercase());
    let rows: Vec<String> = p
        .contacts
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}{}={}{}", i + 1, if i == p.selected { "*" } else { "" }, c.name, if c.reachable { "" } else { " (out of range)" }))
        .collect();
    format!("phone {stage}; tracker {tier}; cooldown {}s; {}", p.cooldown_s(now), rows.join(", "))
}

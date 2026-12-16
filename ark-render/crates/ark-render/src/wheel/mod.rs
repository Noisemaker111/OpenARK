//! Hold-for-wheel (opt `wheel`, live toggle). Hold the ping key (middle mouse) for a dino-order
//! wheel; hold R with a weapon that has more than one ammo type in the inventory for an ammo
//! wheel. A short press still pings / reloads. Move the mouse to pick, then release the key or
//! click; Esc or right-click cancels. The camera holds still while a wheel is open.
//!
//! Wiring: `on_window_message` runs first in the map module's `ProcessMessage` detour (R key,
//! mouse while open), `draw_on_hud` runs every `AShooterHUD::DrawHUD` (hold timing, game calls,
//! drawing), and `pings::tick` takes the taps through `take_ping_tap` / `take_ping_order`.
//! All of it is on the game thread.

pub mod ammo;
pub mod draw;
pub mod game;
pub mod hold;
pub mod input;

use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use game_toolkit::ptr::GamePtr;

use self::ammo::{AmmoOption, build_options, format_count};
use self::draw::{SliceView, WheelLayout, WheelView, draw_wheel};
use self::game::Order;
use self::hold::{HoldEvent, HoldTimer, move_cursor, slice_at};
use self::input::{InputRouter, Route, RouteCtx, WM_INPUT, WheelInput};
use crate::game::field::AHUD_PlayerOwner;
use crate::hud::canvas::CanvasCtx;
use crate::hud::draw_cmd::DrawList;
use crate::opt_registry::{ids, is_enabled};

/// Raw mouse counts to wheel pixels at 1080p.
const MOUSE_TO_PX: f32 = 0.6;
/// How often the inventory is re-read for the ammo wheel.
const AMMO_SCAN_MS: u64 = 250;
const OPEN_FADE_MS: f32 = 90.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Orders,
    Ammo,
}

#[derive(Clone, Copy, Debug)]
struct OpenWheel {
    kind: Kind,
    cursor: [f32; 2],
    hovered: Option<usize>,
    opened_ms: u64,
    /// Raw mouse packets seen while open (in the close log: 0 means no movement reached us).
    moves: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Order(Order),
    Ammo { item: usize, weapon_item: usize },
}

struct State {
    started: Instant,
    middle: HoldTimer,
    reload: HoldTimer,
    router: InputRouter,
    open: Option<OpenWheel>,
    ammo: Vec<AmmoOption>,
    weapon_item: usize,
    ammo_scanned_ms: Option<u64>,
    can_open: bool,
    layout: WheelLayout,
    pending: Option<Pending>,
}

impl State {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            middle: HoldTimer::default(),
            reload: HoldTimer::default(),
            router: InputRouter::default(),
            open: None,
            ammo: Vec::new(),
            weapon_item: 0,
            ammo_scanned_ms: None,
            can_open: false,
            layout: WheelLayout::for_screen(1920.0, 1080.0),
            pending: None,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn slice_count(&self, kind: Kind) -> usize {
        match kind {
            Kind::Orders => Order::WHEEL.len(),
            Kind::Ammo => self.ammo.len(),
        }
    }

    fn open_wheel(&mut self, kind: Kind) {
        let now = self.now_ms();
        self.open = Some(OpenWheel { kind, cursor: [0.0, 0.0], hovered: None, opened_ms: now, moves: 0 });
        crate::log(&format!("wheel: {} wheel open", kind_name(kind)));
    }

    /// Confirms the hovered slice (if any) and closes.
    fn confirm(&mut self) {
        let Some(w) = self.open.take() else {
            return;
        };
        let choice = w.hovered.and_then(|i| match w.kind {
            Kind::Orders => Order::WHEEL.get(i).map(|o| Pending::Order(*o)),
            Kind::Ammo => self.ammo.get(i).filter(|a| !a.loaded).map(|a| Pending::Ammo { item: a.item, weapon_item: self.weapon_item }),
        });
        match choice {
            Some(p) => self.pending = Some(p),
            None => crate::log(&format!(
                "wheel: {} wheel closed without a choice ({} mouse moves, cursor {:.0},{:.0}, open {} ms)",
                kind_name(w.kind),
                w.moves,
                w.cursor[0],
                w.cursor[1],
                self.now_ms().saturating_sub(w.opened_ms)
            )),
        }
    }

    fn cancel(&mut self, why: &str) {
        if let Some(w) = self.open.take() {
            crate::log(&format!("wheel: {} wheel cancelled ({why})", kind_name(w.kind)));
        }
    }

    fn on_input(&mut self, ev: WheelInput) {
        let now = self.now_ms();
        match ev {
            WheelInput::ReloadDown => self.reload.press(now),
            WheelInput::ReloadUp => {}
            WheelInput::MouseMove { dx, dy } => {
                let l = self.layout;
                if let Some(w) = self.open.as_mut() {
                    let k = MOUSE_TO_PX * l.scale;
                    w.cursor = move_cursor(w.cursor, [dx as f32 * k, dy as f32 * k], l.r_outer);
                    w.moves = w.moves.saturating_add(1);
                }
                self.update_hover();
            }
            WheelInput::Click => {
                self.confirm();
                self.middle.swallow_release();
                self.reload.swallow_release();
            }
            WheelInput::Cancel => {
                self.cancel("Esc or right click");
                self.middle.swallow_release();
                self.reload.swallow_release();
            }
            WheelInput::FocusLost => {
                self.cancel("focus lost");
                self.middle.cancel();
                self.reload.cancel();
            }
        }
    }

    fn update_hover(&mut self) {
        let dead = self.layout.dead_zone();
        let counts = self.open.map(|w| self.slice_count(w.kind)).unwrap_or(0);
        if let Some(w) = self.open.as_mut() {
            w.hovered = slice_at(w.cursor[0], w.cursor[1], counts, dead);
        }
    }

    fn reset(&mut self) {
        let started = self.started;
        *self = Self::new();
        self.started = started;
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Orders => "dino order",
        Kind::Ammo => "ammo",
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static RESOLVED: AtomicBool = AtomicBool::new(false);
static PING_TAP: AtomicBool = AtomicBool::new(false);
static PING_ORDER: AtomicBool = AtomicBool::new(false);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut g = STATE.lock().ok()?;
    Some(f(g.get_or_insert_with(State::new)))
}

/// Opt on and the game calls resolved.
pub fn enabled() -> bool {
    RESOLVED.load(Ordering::Acquire) && is_enabled(ids::WHEEL) && !crate::host::is_deactivated()
}

/// True while the wheel owns the ping key (pings fire on tap release, not on press).
pub fn owns_ping_key() -> bool {
    enabled()
}

/// A short press of the ping key happened (pings::tick sends the ping).
pub fn take_ping_tap() -> bool {
    PING_TAP.swap(false, Ordering::AcqRel)
}

/// The wheel's Ping slice was picked.
pub fn take_ping_order() -> bool {
    PING_ORDER.swap(false, Ordering::AcqRel)
}

/// Resolves the game calls (payload activation). The opt is read on every use, so turning it on
/// later needs no swap.
pub fn install() {
    if !crate::in_shootergame() || crate::headless::requested() || crate::bench::is_bench_mode() {
        return;
    }
    let ok = game::resolve();
    RESOLVED.store(ok, Ordering::Release);
    if ok {
        crate::log(&format!(
            "wheel: ready (hold ping key: dino orders; hold R: ammo; opt {})",
            if is_enabled(ids::WHEEL) { "on" } else { "off" }
        ));
    }
}

pub fn on_deactivate() {
    RESOLVED.store(false, Ordering::Release);
    PING_TAP.store(false, Ordering::Release);
    PING_ORDER.store(false, Ordering::Release);
    with_state(State::reset);
}


/// First look at every window message (map module's `ProcessMessage` detour, game thread).
/// True: ARK must not see it. `replay_key_down(wparam, lparam)` hands ARK a held-back R press
/// (a tap) right before this R key-up goes on to ARK.
pub fn takes_window_message<R>(msg: u32, wparam: usize, lparam: isize, replay_key_down: impl FnOnce(usize, isize) -> R) -> bool {
    match route_window_message(msg, wparam, lparam) {
        Route::Pass => false,
        Route::Swallow => true,
        Route::ReplayKeyDownThenPass { wparam, lparam } => {
            replay_key_down(wparam, lparam);
            false
        }
    }
}

fn route_window_message(msg: u32, wparam: usize, lparam: isize) -> Route {
    let on = enabled();
    let has_focus = crate::ue::ark_has_focus();
    with_state(|st| {
        if !on && st.open.is_some() {
            st.cancel("opt turned off");
        }
        let ctx = RouteCtx {
            has_focus,
            wheel_open: st.open.is_some(),
            ammo_ready: on && st.can_open && !st.ammo.is_empty(),
        };
        let raw = (msg == WM_INPUT && ctx.wheel_open).then(|| crate::ue::raw_mouse_delta(lparam)).flatten();
        let mut reload_up: Option<HoldEvent> = None;
        let State { router, reload, .. } = &mut *st;
        let (route, ev) = router.route(msg, wparam, lparam, raw, ctx, || {
            reload_up = reload.release();
            reload_up != Some(HoldEvent::Release)
        });
        if reload_up == Some(HoldEvent::Release) && st.open.is_some_and(|w| w.kind == Kind::Ammo) {
            st.confirm();
        }
        if let Some(ev) = ev {
            st.on_input(ev);
        }
        route
    })
    .unwrap_or(Route::Pass)
}

/// Every HUD frame: hold timing, queued game calls, and the open wheel.
pub fn draw_on_hud(ctx: &CanvasCtx) {
    let on = enabled();
    let Some(pc) = GamePtr::<u8>::from_ptr(ctx.hud.cast())
        .and_then(|h| h.read_at::<usize>(AHUD_PlayerOwner))
        .and_then(GamePtr::<c_void>::new)
        .map(GamePtr::as_mut_ptr)
    else {
        return;
    };
    if !on {
        with_state(|st| {
            if st.open.is_some() || st.middle.is_down() {
                st.cancel("opt off");
                st.middle.cancel();
            }
        });
        return;
    }
    let blocked = crate::pings::wheel_blocked(pc);
    let can_open = blocked.is_none() && crate::ue::ark_has_focus();
    let ping_cfg = crate::map::settings::snapshot().ping;
    let middle_down = ping_cfg.enabled && ping_cfg.key_vk > 0 && crate::ue::is_key_down(ping_cfg.key_vk);

    // Ammo list refresh (cheap reads, 4 times a second, plus right before the wheel opens).
    let rescan = with_state(|st| {
        let now = st.now_ms();
        let due = st.ammo_scanned_ms.is_none_or(|t| now.saturating_sub(t) >= AMMO_SCAN_MS);
        let opening = st.reload.is_down() && !st.reload.is_open();
        (due || opening) && st.open.is_none_or(|w| w.kind != Kind::Ammo)
    })
    .unwrap_or(false);
    let scanned = rescan.then(|| game::scan_ammo(pc));

    let pending = with_state(|st| {
        let now = st.now_ms();
        st.can_open = can_open;
        st.layout = WheelLayout::for_screen(ctx.clip_x, ctx.clip_y);
        if let Some(scan) = scanned {
            st.ammo_scanned_ms = Some(now);
            match scan {
                Some(w) => {
                    st.ammo = build_options(&w.stacks, w.loaded_class);
                    st.weapon_item = w.weapon_item;
                }
                None => {
                    st.ammo.clear();
                    st.weapon_item = 0;
                }
            }
        }
        // Middle (ping key): polled, ARK keeps its own binding of the button.
        if middle_down && !st.middle.is_down() && st.open.is_none_or(|w| w.kind == Kind::Orders) {
            st.middle.press(now);
        }
        let may_open_orders = can_open && st.open.is_none();
        match st.middle.poll(now, middle_down, may_open_orders) {
            Some(HoldEvent::Tap) => PING_TAP.store(true, Ordering::Release),
            Some(HoldEvent::Open) => st.open_wheel(Kind::Orders),
            Some(HoldEvent::Release) if st.open.is_some_and(|w| w.kind == Kind::Orders) => st.confirm(),
            _ => {}
        }
        // R: pressed and released by window messages; only the opening is timed here.
        let may_open_ammo = can_open && st.open.is_none() && st.ammo.len() >= 2;
        if st.reload.poll(now, st.router.holding_reload(), may_open_ammo) == Some(HoldEvent::Open) {
            st.open_wheel(Kind::Ammo);
        }
        if st.open.is_some() && !can_open {
            st.cancel(blocked.unwrap_or("ARK lost focus"));
            st.middle.swallow_release();
            st.reload.swallow_release();
        }
        st.pending.take()
    })
    .flatten();

    if let Some(p) = pending {
        let _ = run_pending(pc, p);
    }
    let view = with_state(|st| st.open.map(|w| (build_view(st, w), st.layout))).flatten();
    if let Some((view, layout)) = view {
        let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
        draw_wheel(&mut list, &view, &layout);
        ctx.submit_draw_list(&list);
    }
}

fn run_pending(pc: *mut c_void, p: Pending) -> String {
    match p {
        Pending::Order(Order::Ping) => {
            PING_ORDER.store(true, Ordering::Release);
            crate::log("wheel: Ping");
            "wheel: Ping (sent)".into()
        }
        Pending::Order(o) => {
            let ok = game::run_order(pc, o);
            let line = format!("wheel: {} ({})", o.label(), if ok { "sent" } else { "no player character" });
            crate::log(&line);
            line
        }
        Pending::Ammo { item, weapon_item } => {
            let name = with_state(|st| st.ammo.iter().find(|a| a.item == item).map(|a| a.name.clone()))
                .flatten()
                .unwrap_or_default();
            let ok = game::switch_ammo(pc, item, weapon_item);
            let line = format!("wheel: load {name} ({})", if ok { "sent" } else { "weapon or ammo changed" });
            crate::log(&line);
            with_state(|st| st.ammo_scanned_ms = None);
            line
        }
    }
}

/// Agent drive (`game wheel`): open a wheel and confirm one slice through the same state
/// machine and game calls a real key hold uses, without needing window focus or OS input
/// (the accept rig's game sits on a hidden desktop, where the hold route can never fire).
/// `pick` matches a slice label by case-insensitive substring (`None` only opens). The held
/// key timers are swallowed so no tap/ping fires afterwards.
pub fn agent_drive(pc: *mut c_void, kind: &str, pick: Option<&str>) -> Result<String, String> {
    if !enabled() {
        return Err("the wheel is off or its game calls did not resolve (opt `wheel`); turn it on and retry".into());
    }
    if GamePtr::<c_void>::from_ptr(pc).is_none() {
        return Err("no local player controller yet; join a world first".into());
    }
    let kind = match kind.trim().to_ascii_lowercase().as_str() {
        "ammo" => Kind::Ammo,
        "orders" | "dino" | "dino-order" | "dino_orders" => Kind::Orders,
        other => return Err(format!("unknown wheel kind {other:?}; use \"ammo\" or \"orders\"")),
    };
    // Ammo slices come from the same inventory scan the HUD path runs.
    if kind == Kind::Ammo {
        let Some(scan) = game::scan_ammo(pc) else {
            return Err("no weapon with ammo in hand (equip a crossbow/bow/rifle with ammo loaded first: `game action equip:<weapon>`, then `game action attach-ammo:<ammo>:<weapon>`)".into());
        };
        with_state(|st| {
            st.ammo = build_options(&scan.stacks, scan.loaded_class);
            st.weapon_item = scan.weapon_item;
            st.ammo_scanned_ms = Some(st.now_ms());
        });
    }
    let (labels, loaded_flags): (Vec<String>, Vec<bool>) = with_state(|st| match kind {
        Kind::Orders => (
            Order::WHEEL.iter().map(|o| o.label().to_string()).collect(),
            vec![false; Order::WHEEL.len()],
        ),
        Kind::Ammo => (
            st.ammo.iter().map(|a| a.name.clone()).collect(),
            st.ammo.iter().map(|a| a.loaded).collect(),
        ),
    })
    .unwrap_or_default();
    if labels.is_empty() {
        return Err("the wheel has no slices right now (no ammo choice for the weapon in hand)".into());
    }
    let listing = labels
        .iter()
        .zip(&loaded_flags)
        .map(|(l, loaded)| if *loaded { format!("{l} [loaded]") } else { l.clone() })
        .collect::<Vec<_>>()
        .join(", ");
    let Some(pick) = pick.map(str::trim).filter(|p| !p.is_empty()) else {
        with_state(|st| st.open_wheel(kind));
        return Ok(format!("{} wheel open ({} slices: {listing}); pass --pick <slice> to confirm one", kind_name(kind), labels.len()));
    };
    let want = pick.to_ascii_lowercase();
    let Some(idx) = labels.iter().position(|l| l.to_ascii_lowercase().contains(&want)) else {
        return Err(format!("no {} wheel slice matching {pick:?}; slices: {listing}", kind_name(kind)));
    };
    if loaded_flags.get(idx) == Some(&true) {
        return Err(format!("{pick:?} is already loaded; pick another slice ({listing})"));
    }
    let pending = with_state(|st| {
        st.open_wheel(kind);
        let count = labels.len();
        let angle = hold::slice_angle(idx, count);
        let r = (st.layout.dead_zone() * 3.0).max(60.0);
        if let Some(w) = st.open.as_mut() {
            w.cursor = [angle.sin() * r, -angle.cos() * r];
        }
        st.update_hover();
        st.confirm();
        st.pending.take()
    })
    .flatten();
    let Some(pending) = pending else {
        return Err(format!("the {} wheel closed without a choice (cursor did not land on a slice)", kind_name(kind)));
    };
    // The key that would have been held goes nowhere: swallow both holds so their release
    // cannot fire a ping/reload tap on top of the agent's pick.
    with_state(|st| {
        st.middle.swallow_release();
        st.reload.swallow_release();
    });
    let line = run_pending(pc, pending);
    Ok(format!("{} wheel: picked {} (slice {}/{}: {listing}); {line}", kind_name(kind), labels[idx], idx + 1, labels.len()))
}

fn build_view(st: &State, w: OpenWheel) -> WheelView {
    let slices = match w.kind {
        Kind::Orders => Order::WHEEL
            .iter()
            .map(|o| SliceView { label: o.label().into(), sub: o.hint().into(), icon_res: 0, marked: false })
            .collect(),
        Kind::Ammo => st
            .ammo
            .iter()
            .map(|a| SliceView {
                label: a.name.clone(),
                sub: if a.loaded { format!("LOADED  {}", format_count(a.count)) } else { format_count(a.count) },
                icon_res: a.icon_res,
                marked: a.loaded,
            })
            .collect(),
    };
    let age = st.now_ms().saturating_sub(w.opened_ms) as f32;
    WheelView {
        title: match w.kind {
            Kind::Orders => "DINO ORDERS",
            Kind::Ammo => "AMMO",
        },
        slices,
        hovered: w.hovered,
        cursor: w.cursor,
        alpha: (age / OPEN_FADE_MS).clamp(0.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ammo(item: usize, loaded: bool) -> AmmoOption {
        AmmoOption { class: item * 10, item, name: format!("A{item}"), count: 5, icon_res: 0, loaded }
    }

    #[test]
    fn moving_up_then_releasing_picks_ping_and_click_never_double_fires() {
        let mut st = State::new();
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: -400 });
        assert_eq!(st.open.unwrap().hovered, Some(0));
        st.confirm();
        assert_eq!(st.pending.take(), Some(Pending::Order(Order::Ping)));
        assert!(st.open.is_none());

        st.middle.press(0);
        assert_eq!(st.middle.poll(300, true, true), Some(HoldEvent::Open));
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: 400, dy: 0 });
        st.on_input(WheelInput::Click);
        assert_eq!(st.pending.take(), Some(Pending::Order(Order::Attack)));
        assert_eq!(st.middle.poll(400, false, true), Some(HoldEvent::Release), "the release after a click is no tap");
    }

    #[test]
    fn no_move_no_choice_and_cancel_clears() {
        let mut st = State::new();
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: 2, dy: 1 });
        st.confirm();
        assert_eq!(st.pending, None, "inside the dead zone nothing is picked");
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: 400 });
        st.on_input(WheelInput::Cancel);
        assert!(st.open.is_none() && st.pending.is_none());
    }

    #[test]
    fn ammo_pick_targets_the_weapon_and_the_loaded_type_is_a_no_op() {
        let mut st = State::new();
        st.ammo = vec![ammo(1, true), ammo(2, false)];
        st.weapon_item = 77;
        st.open_wheel(Kind::Ammo);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: -400 });
        st.confirm();
        assert_eq!(st.pending, None, "already loaded");
        st.open_wheel(Kind::Ammo);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: 400 });
        st.confirm();
        assert_eq!(st.pending, Some(Pending::Ammo { item: 2, weapon_item: 77 }));
    }

    #[test]
    fn focus_loss_drops_holds_and_closes() {
        let mut st = State::new();
        st.middle.press(0);
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::FocusLost);
        assert!(st.open.is_none());
        assert_eq!(st.middle.poll(500, false, true), None, "no tap after focus loss");
    }

    #[test]
    fn view_marks_loaded_ammo_and_fades_in() {
        let mut st = State::new();
        st.ammo = vec![ammo(1, true), ammo(2, false)];
        st.open_wheel(Kind::Ammo);
        let w = st.open.unwrap();
        let v = build_view(&st, w);
        assert_eq!(v.title, "AMMO");
        assert!(v.slices[0].marked && v.slices[0].sub.starts_with("LOADED"));
        assert_eq!(v.slices[1].sub, "x5");
        assert!(v.alpha <= 1.0);
        let o = build_view(&st, OpenWheel { kind: Kind::Orders, cursor: [0.0, 0.0], hovered: None, opened_ms: 0, moves: 0 });
        assert_eq!(o.slices.len(), 8);
        assert_eq!(o.slices[1].label, "Move Here");
    }
}

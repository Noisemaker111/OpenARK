//! Hold-for-wheel (opt `wheel`, live toggle, off by default until the parity gate takes UI opts). Hold the ping key (middle mouse)
//! past 350 ms for the command wheel: the left half is the player side (ping, map, weapon light, name tags),
//! the right half the dino side (ARK's whistles: follow, stop, move here, attack, stances). Hold it
//! while aiming at one of your own tames and that tame's stock commands open instead (`tame.rs`).
//! Hold R with a weapon that has more than one ammo type in the inventory for an ammo wheel; a
//! pick swaps the ammo and puts the weapon straight back in hand to reload (`reequip.rs`). A quick
//! middle click places a quick waypoint (pinging is the wheel's Ping slice); a short R reloads. Move the mouse to pick, then release the key or click; Esc or
//! right-click cancels. The camera holds still while a wheel is open. Every slice has ARK's icon.
//!
//! Wiring: `on_window_message` runs first in the map module's `ProcessMessage` detour (R key,
//! mouse while open), `draw_on_hud` runs every `AShooterHUD::DrawHUD` (hold timing, game calls,
//! drawing), and `pings::tick` takes the clicks through `take_middle_click` / `take_ping_order`.
//! All of it is on the game thread.

mod agent;
pub mod ammo;
pub mod bench;
pub use ::ark_ui::wheel::{draw, hold, icons, tame};
pub mod game;
pub mod input;
pub mod reequip;

use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use game_toolkit::ptr::GamePtr;

use self::ammo::{AmmoOption, build_options, format_count};
use self::draw::{SliceView, Sides, WheelLayout, WheelView, draw_wheel};
use self::game::{Order, TameTarget};
use self::hold::{HoldEvent, HoldTimer, MIDDLE_HOLD_OPEN_MS, Ring, move_cursor};
use self::input::{InputRouter, Route, RouteCtx, WM_INPUT, WheelInput};
use self::reequip::{ReEquip, Step};
use self::tame::Command;
use crate::game::field::AHUD_PlayerOwner;
use crate::hud::ark_ui::tex_ref;
use crate::hud::ark_ui_tex::ArkUiTex;
use crate::hud::canvas::CanvasCtx;
use crate::hud::draw_cmd::{DrawList, TextureRef};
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
    Tame,
}

#[derive(Clone, Copy, Debug)]
struct OpenWheel {
    kind: Kind,
    cursor: [f32; 2],
    hovered: Option<usize>,
    opened_ms: u64,
    /// Raw mouse packets seen while open (in the close log: 0 means no movement reached us).
    moves: u32,
    /// Stays open without the key held (a tame sub-menu): click picks, Esc / right-click / the
    /// ping key closes.
    sticky: bool,
    /// Opened through the agent pipe (`agent.rs`) or a bench script's held key (`bench.rs`): ARK's
    /// window focus does not close it (the rig runs on a hidden desktop), the game UI still does.
    agent: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Pending {
    Order(Order),
    Ammo { item: usize, weapon_item: usize },
    Tame { actor: usize, cmd: Command },
}

/// The tame wheel's dino and its commands.
#[derive(Clone, Debug, PartialEq)]
struct TameMenu {
    target: TameTarget,
    /// Every command the dino offered (all categories).
    all: Vec<Command>,
    /// What the wheel shows (the current category).
    shown: Vec<Command>,
    category: i32,
    /// ARK's radial category when the wheel opened; put back when it closes.
    saved_category: i32,
}

/// What one frame of the middle button turned into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Middle {
    /// A quick click: pings::tick places a quick waypoint.
    Click,
    /// Held past [`MIDDLE_HOLD_OPEN_MS`]: open the command (or tame) wheel.
    OpenWheel,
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
    tame: Option<TameMenu>,
    /// ARK's radial category to restore on the next frame (the tame wheel closed).
    restore_category: Option<i32>,
    reequip: Option<ReEquip>,
    /// An agent-pipe call is running: wheels it opens are `agent` wheels.
    agent_driving: bool,
}

impl State {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            middle: HoldTimer::new(MIDDLE_HOLD_OPEN_MS),
            reload: HoldTimer::default(),
            router: InputRouter::default(),
            open: None,
            ammo: Vec::new(),
            weapon_item: 0,
            ammo_scanned_ms: None,
            can_open: false,
            layout: WheelLayout::for_screen(1920.0, 1080.0),
            pending: None,
            tame: None,
            restore_category: None,
            reequip: None,
            agent_driving: false,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn ring(&self, kind: Kind) -> Ring {
        match kind {
            Kind::Orders => Order::RING,
            Kind::Ammo => Ring::Full(self.ammo.len()),
            Kind::Tame => Ring::Full(self.tame.as_ref().map_or(0, |t| t.shown.len())),
        }
    }

    fn open_wheel(&mut self, kind: Kind) {
        let now = self.now_ms();
        self.open = Some(OpenWheel { kind, cursor: [0.0, 0.0], hovered: None, opened_ms: now, moves: 0, sticky: false, agent: self.agent_driving || bench::held() != 0 });
        crate::log(&format!("wheel: {} wheel open", kind_name(kind)));
    }

    /// Opens the tame wheel on `category` of `menu` (ARK's sub-menus are categories).
    fn open_tame(&mut self, mut menu: TameMenu, category: i32, sticky: bool) {
        menu.category = category;
        menu.shown = tame::visible(&menu.all, category);
        let labels: Vec<String> = menu.shown.iter().map(|c| format!("{}#{}", c.label, c.use_index)).collect();
        crate::log(&format!(
            "wheel: tame wheel open for {} (category {category}, {} of {} commands: {})",
            tame::title(&menu.target.tamed_name, &menu.target.species),
            menu.shown.len(),
            menu.all.len(),
            labels.join(", ")
        ));
        self.tame = Some(menu);
        let now = self.now_ms();
        self.open = Some(OpenWheel { kind: Kind::Tame, cursor: [0.0, 0.0], hovered: None, opened_ms: now, moves: 0, sticky, agent: self.agent_driving || bench::held() != 0 });
    }

    /// The tame wheel is gone for good: ARK's radial category goes back to what it was.
    fn close_tame(&mut self) {
        if let Some(t) = self.tame.take() {
            self.restore_category = Some(t.saved_category);
        }
    }

    /// Confirms the hovered slice (if any) and closes.
    fn confirm(&mut self) {
        let Some(w) = self.open.take() else {
            return;
        };
        let choice = w.hovered.and_then(|i| match w.kind {
            Kind::Orders => Order::WHEEL.get(i).map(|o| Pending::Order(*o)),
            Kind::Ammo => self.ammo.get(i).filter(|a| !a.equipped).map(|a| Pending::Ammo { item: a.item, weapon_item: self.weapon_item }),
            Kind::Tame => self
                .tame
                .as_ref()
                .and_then(|t| t.shown.get(i).filter(|c| !c.disabled).map(|c| Pending::Tame { actor: t.target.actor, cmd: c.clone() })),
        });
        let client_only_tame = matches!(&choice, Some(Pending::Tame { cmd, .. }) if cmd.client_only);
        if w.kind == Kind::Tame && !client_only_tame {
            self.close_tame();
        }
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
            if w.kind == Kind::Tame {
                self.close_tame();
            }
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

    /// Middle (ping key), once a frame: polled, ARK keeps its own binding of the button. A
    /// release before [`MIDDLE_HOLD_OPEN_MS`] is a click (quick waypoint); holding past it opens
    /// the command wheel, and letting go then confirms the hovered slice.
    fn poll_middle(&mut self, now: u64, down: bool, can_open: bool) -> Option<Middle> {
        if down && !self.middle.is_down() {
            if self.open.is_some_and(|w| w.sticky) {
                self.cancel("ping key");
                self.middle.press(now);
                self.middle.swallow_release();
            } else if self.open.is_none_or(|w| w.kind != Kind::Ammo) {
                self.middle.press(now);
            }
        }
        let may_open = can_open && self.open.is_none();
        match self.middle.poll(now, down, may_open)? {
            HoldEvent::Tap => Some(Middle::Click),
            HoldEvent::Open => Some(Middle::OpenWheel),
            HoldEvent::Release => {
                if self.open.is_some_and(|w| matches!(w.kind, Kind::Orders | Kind::Tame) && !w.sticky) {
                    self.confirm();
                }
                None
            }
        }
    }

    fn update_hover(&mut self) {
        let dead = self.layout.dead_zone();
        let ring = self.open.map(|w| self.ring(w.kind));
        if let (Some(w), Some(ring)) = (self.open.as_mut(), ring) {
            w.hovered = ring.pick(w.cursor[0], w.cursor[1], dead);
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
        Kind::Orders => "command",
        Kind::Ammo => "ammo",
        Kind::Tame => "tame",
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static RESOLVED: AtomicBool = AtomicBool::new(false);
static MIDDLE_CLICK: AtomicBool = AtomicBool::new(false);
static PING_ORDER: AtomicBool = AtomicBool::new(false);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut g = STATE.lock().ok()?;
    Some(f(g.get_or_insert_with(State::new)))
}

/// Opt on and the game calls resolved.
pub fn enabled() -> bool {
    RESOLVED.load(Ordering::Acquire) && is_enabled(ids::WHEEL) && !crate::host::is_deactivated()
}

/// True while the wheel owns the ping key (a click fires on release, not on press).
pub fn owns_ping_key() -> bool {
    enabled()
}

/// A quick click of the ping key happened (pings::tick places a quick waypoint).
pub fn take_middle_click() -> bool {
    MIDDLE_CLICK.swap(false, Ordering::AcqRel)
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
            "wheel: ready (hold ping key: commands, or a tame's own commands while aiming at it; hold R: ammo; opt {})",
            if is_enabled(ids::WHEEL) { "on" } else { "off" }
        ));
    }
}

pub fn on_deactivate() {
    RESOLVED.store(false, Ordering::Release);
    MIDDLE_CLICK.store(false, Ordering::Release);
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
    with_state(|st| st.route_message(msg, wparam, lparam, on, has_focus, crate::ue::raw_mouse_delta)).unwrap_or(Route::Pass)
}

impl State {
    /// One window message through the router into the wheel state. `raw_mouse` decodes a
    /// `WM_INPUT` (asked only while a wheel is open).
    fn route_message(
        &mut self,
        msg: u32,
        wparam: usize,
        lparam: isize,
        on: bool,
        has_focus: bool,
        raw_mouse: impl FnOnce(isize) -> Option<(i32, i32)>,
    ) -> Route {
        if !on && self.open.is_some() {
            self.cancel("opt turned off");
        }
        let ctx = RouteCtx { has_focus, wheel_open: self.open.is_some(), ammo_ready: on && self.can_open && !self.ammo.is_empty() };
        let raw = (msg == WM_INPUT && ctx.wheel_open).then(|| raw_mouse(lparam)).flatten();
        let mut reload_up: Option<HoldEvent> = None;
        let State { router, reload, .. } = self;
        let (route, ev) = router.route(msg, wparam, lparam, raw, ctx, || {
            reload_up = reload.release();
            reload_up != Some(HoldEvent::Release)
        });
        if reload_up == Some(HoldEvent::Release) && self.open.is_some_and(|w| w.kind == Kind::Ammo) {
            self.confirm();
        }
        if let Some(ev) = ev {
            self.on_input(ev);
        }
        route
    }

    /// Every frame: R held past the tap time opens the ammo wheel (when there is another type to
    /// switch to; `build_options` is empty otherwise).
    fn poll_reload_hold(&mut self, now: u64) {
        let may_open_ammo = self.can_open && self.open.is_none() && !self.ammo.is_empty();
        if self.reload.poll(now, self.router.holding_reload(), may_open_ammo) == Some(HoldEvent::Open) {
            self.open_wheel(Kind::Ammo);
        }
    }
}

pub use self::agent::agent_action;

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
    if let Some(c) = with_state(|st| st.restore_category.take()).flatten() {
        game::set_wheel_category(pc, c);
    }
    tick_reequip(pc);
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
    // A bench script's held key is the input, so it has the window's focus too (`bench.rs`).
    let bench = bench::held();
    let can_open = blocked.is_none() && (bench != 0 || crate::ue::ark_has_focus());
    let ping_cfg = crate::map::settings::snapshot().ping;
    let middle_down = ping_cfg.enabled && ((ping_cfg.key_vk > 0 && crate::ue::is_key_down(ping_cfg.key_vk)) || bench & bench::MIDDLE != 0);

    // Ammo list refresh (cheap reads, 4 times a second, plus right before the wheel opens).
    let rescan = with_state(|st| {
        let now = st.now_ms();
        let due = st.ammo_scanned_ms.is_none_or(|t| now.saturating_sub(t) >= AMMO_SCAN_MS);
        let opening = st.reload.is_down() && !st.reload.is_open();
        (due || opening) && st.open.is_none_or(|w| w.kind != Kind::Ammo)
    })
    .unwrap_or(false);
    let scanned = rescan.then(|| game::scan_ammo(pc));

    let (pending, open_middle) = with_state(|st| {
        let now = st.now_ms();
        st.can_open = can_open;
        st.layout = WheelLayout::for_screen(ctx.clip_x, ctx.clip_y);
        if let Some(scan) = scanned {
            st.ammo_scanned_ms = Some(now);
            match scan {
                Some(w) => {
                    st.ammo = build_options(&w.stacks, &w.loaded);
                    st.weapon_item = w.weapon_item;
                }
                None => {
                    st.ammo.clear();
                    st.weapon_item = 0;
                }
            }
        }
        let open_middle = match st.poll_middle(now, middle_down, can_open) {
            Some(Middle::Click) => {
                MIDDLE_CLICK.store(true, Ordering::Release);
                false
            }
            Some(Middle::OpenWheel) => true,
            None => false,
        };
        // R: pressed and released by window messages; only the opening is timed here.
        st.poll_reload_hold(now);
        let lost = st.open.is_some_and(|w| if w.agent { blocked.is_some() } else { !can_open });
        if lost {
            st.cancel(blocked.unwrap_or("ARK lost focus"));
            st.middle.swallow_release();
            st.reload.swallow_release();
        }
        (st.pending.take(), open_middle)
    })
    .unwrap_or((None, false));

    if open_middle {
        open_middle_wheel(pc);
    }
    if let Some(p) = pending {
        run_pending(pc, p);
    }
    let view = with_state(|st| st.open.map(|w| (build_view(st, w), st.layout))).flatten();
    if let Some((view, layout)) = view {
        let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
        draw_wheel(&mut list, &view, &layout);
        ctx.submit_draw_list(&list);
    }
}

/// Held past the tap time: the aimed tame's own commands, or the command wheel.
fn open_middle_wheel(pc: *mut c_void) {
    let menu = game::aimed_own_tame(pc).map(|target| {
        let all = game::tame_commands(pc, target.actor);
        let saved = game::wheel_category(pc);
        TameMenu { target, all, shown: Vec::new(), category: 0, saved_category: saved }
    });
    with_state(|st| match menu {
        Some(m) if !tame::visible(&m.all, m.saved_category.max(0)).is_empty() => {
            let category = m.saved_category.max(0);
            st.open_tame(m, category, false);
        }
        Some(m) => {
            crate::log(&format!("wheel: aimed tame offers no wheel commands ({} read); command wheel instead", m.all.len()));
            st.open_wheel(Kind::Orders);
        }
        None => st.open_wheel(Kind::Orders),
    });
}

fn run_pending(pc: *mut c_void, p: Pending) {
    match p {
        Pending::Order(Order::Ping) => {
            PING_ORDER.store(true, Ordering::Release);
            crate::log("wheel: Ping");
        }
        Pending::Order(o) => {
            let ok = game::run_order(pc, o);
            crate::log(&format!("wheel: {} ({})", o.label(), if ok { "sent" } else { "no player character" }));
        }
        Pending::Ammo { item, weapon_item } => {
            let name = with_state(|st| st.ammo.iter().find(|a| a.item == item).map(|a| a.name.clone()))
                .flatten()
                .unwrap_or_default();
            let ok = game::switch_ammo(pc, item, weapon_item);
            crate::log(&format!("wheel: load {name} ({})", if ok { "sent" } else { "weapon or ammo changed" }));
            with_state(|st| {
                st.ammo_scanned_ms = None;
                if ok {
                    st.reequip = Some(ReEquip::new(weapon_item, st.now_ms()));
                }
            });
        }
        Pending::Tame { actor, cmd } => {
            let before = game::wheel_category(pc);
            let ok = game::run_command(pc, actor, &cmd);
            let after = game::wheel_category(pc);
            crate::log(&format!(
                "wheel: tame {} #{} via {} ({}; category {before} -> {after})",
                cmd.label,
                cmd.use_index,
                if cmd.client_only { "ClientDoMultiUse" } else { "ServerMultiUse" },
                if ok { "sent" } else { "target gone" }
            ));
            // A client-only pick is ARK's sub-menu opener: show the new category, else close.
            let all = (cmd.client_only && after != before && after >= 0).then(|| game::tame_commands(pc, actor));
            with_state(|st| match (all, st.tame.take()) {
                (Some(all), Some(mut menu)) => {
                    menu.all = all;
                    st.open_tame(menu, after, true);
                }
                (_, menu) => {
                    st.tame = menu;
                    st.close_tame();
                }
            });
        }
    }
}

/// After an ammo pick: watch the server swap the ammo, put the weapon back in hand, reload.
fn tick_reequip(pc: *mut c_void) {
    let Some(weapon_item) = with_state(|st| st.reequip.map(|r| r.weapon_item)).flatten() else {
        return;
    };
    let seen = game::weapon_seen(pc, weapon_item);
    let Some(step) = with_state(|st| {
        let now = st.now_ms();
        st.reequip.as_mut().map(|r| r.step(now, seen))
    })
    .flatten() else {
        return;
    };
    let finished = match step {
        Step::Wait => false,
        Step::Equip => {
            let ok = game::equip_item(pc, weapon_item);
            crate::log(&format!("wheel: ammo swapped by the server; re-equipping the weapon ({})", if ok { "sent" } else { "failed" }));
            !ok
        }
        Step::Reload => {
            let ok = game::press_reload(pc);
            crate::log(&format!("wheel: weapon back in hand with an empty clip; reload ({})", if ok { "pressed" } else { "failed" }));
            true
        }
        Step::Done(what) => {
            crate::log(&format!("wheel: ammo switch done: {what} (clip {})", seen.clip));
            true
        }
        Step::GiveUp(why) => {
            crate::log(&format!("wheel: ammo switch re-equip stopped: {why}"));
            true
        }
    };
    if finished {
        with_state(|st| st.reequip = None);
    }
}

fn icon(tex: ArkUiTex) -> TextureRef {
    tex_ref(tex)
}

fn build_view(st: &State, w: OpenWheel) -> WheelView {
    let slice = |label: &str, icon: TextureRef| SliceView { label: label.into(), sub: String::new(), icon, marked: false, disabled: false };
    let (title, sides, centre_icon, slices) = match w.kind {
        Kind::Orders => (
            "COMMANDS".to_string(),
            Some(Sides { right: "DINOS", left: "YOU" }),
            TextureRef::White,
            Order::WHEEL.iter().map(|o| slice(o.label(), icon(icons::order_icon(*o)))).collect(),
        ),
        Kind::Ammo => (
            "AMMO".to_string(),
            None,
            TextureRef::White,
            st.ammo
                .iter()
                .map(|a| SliceView {
                    label: a.name.clone(),
                    sub: if a.equipped { format!("EQUIPPED  {}", format_count(a.count)) } else { format_count(a.count) },
                    icon: if a.icon_res != 0 {
                        TextureRef::ItemIcon { key: "wheel_ammo", native_res: a.icon_res }
                    } else {
                        icon(ArkUiTex::IconCrosshair)
                    },
                    marked: a.equipped,
                    disabled: false,
                })
                .collect(),
        ),
        Kind::Tame => {
            let t = st.tame.as_ref();
            (
                t.map_or_else(|| "YOUR TAME".to_string(), |t| tame::title(&t.target.tamed_name, &t.target.species)),
                None,
                t.filter(|t| t.target.icon_res != 0)
                    .map_or(TextureRef::White, |t| TextureRef::ItemIcon { key: "dino_species", native_res: t.target.icon_res }),
                t.map(|t| {
                    t.shown
                        .iter()
                        .map(|c| SliceView { disabled: c.disabled, ..slice(c.label.trim(), icon(icons::command_icon(&c.label))) })
                        .collect()
                })
                .unwrap_or_default(),
            )
        }
    };
    let age = st.now_ms().saturating_sub(w.opened_ms) as f32;
    WheelView {
        title,
        ring: st.ring(w.kind),
        sides,
        centre_icon,
        slices,
        hovered: w.hovered,
        cursor: w.cursor,
        alpha: (age / OPEN_FADE_MS).clamp(0.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ammo(item: usize, equipped: bool) -> AmmoOption {
        AmmoOption { class: item * 10, item, name: format!("A{item}"), count: 5, icon_res: 0, equipped }
    }

    #[test]
    fn moving_up_left_then_releasing_picks_ping_and_click_never_double_fires() {
        let mut st = State::new();
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: -100, dy: -400 });
        assert_eq!(st.open.unwrap().hovered, Some(10));
        st.confirm();
        assert_eq!(st.pending.take(), Some(Pending::Order(Order::Ping)));
        assert!(st.open.is_none());
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: 30, dy: -400 });
        st.confirm();
        assert_eq!(st.pending.take(), Some(Pending::Order(Order::FollowAll)), "just right of the top: the dino side");

        st.middle.press(0);
        assert_eq!(st.middle.poll(MIDDLE_HOLD_OPEN_MS, true, true), Some(HoldEvent::Open));
        st.open_wheel(Kind::Orders);
        st.on_input(WheelInput::MouseMove { dx: 400, dy: 0 });
        st.on_input(WheelInput::Click);
        assert_eq!(st.pending.take(), Some(Pending::Order(Order::Attack)));
        assert_eq!(st.middle.poll(400, false, true), Some(HoldEvent::Release), "the release after a click is no tap");
    }

    /// Middle button frame by frame at 60 fps (Jon: "make the waypoint not 2 middle clicks" and
    /// "wait till I can tell that's actually a hold"). One quick click is one waypoint; only a
    /// press held past 350 ms opens the wheel, and a release after it opened never also clicks.
    #[test]
    fn middle_click_is_one_waypoint_and_only_a_real_hold_opens_the_wheel() {
        const FRAME: u64 = 16;
        // Drives the button down over [down_at, up_at) and returns what each frame produced.
        fn press(st: &mut State, down_at: u64, up_at: u64, mut during: impl FnMut(&mut State, u64)) -> Vec<(u64, Middle)> {
            let mut out = Vec::new();
            let mut t = down_at;
            while t <= up_at + 2 * FRAME {
                let ev = st.poll_middle(t, t < up_at, true);
                if ev == Some(Middle::OpenWheel) {
                    st.open_wheel(Kind::Orders);
                }
                out.extend(ev.map(|e| (t, e)));
                during(st, t);
                t += FRAME;
            }
            out
        }
        let mut st = State::new();

        // Quick click (~110 ms): one Click on the release frame, no wheel.
        assert_eq!(press(&mut st, 1000, 1110, |_, _| {}), vec![(1112, Middle::Click)]);
        assert!(st.open.is_none());

        // Jon's slowest real clicks (log: the old 200 ms wheel opened 15-46 ms early, so ~250 ms
        // presses): still a click.
        let ev = press(&mut st, 2000, 2250, |_, _| {});
        assert_eq!(ev, vec![(2256, Middle::Click)], "a 250 ms click must not flash the wheel");

        // Two clicks 600 ms apart (Jon's pace in the log): two waypoints, nothing in between.
        let mut ev = press(&mut st, 3000, 3100, |_, _| {});
        ev.extend(press(&mut st, 3600, 3700, |_, _| {}));
        assert_eq!(ev.iter().map(|e| e.1).collect::<Vec<_>>(), vec![Middle::Click, Middle::Click]);

        // Hold: nothing before 350 ms, the wheel opens on the first frame at or past it, and the
        // release confirms the hovered slice instead of clicking.
        let ev = press(&mut st, 4000, 4900, |st, t| {
            assert_eq!(st.open.is_some(), (4350..4900).contains(&t), "wheel state at {t}");
            if t == 4496 {
                st.on_input(WheelInput::MouseMove { dx: -100, dy: -400 });
            }
        });
        assert_eq!(ev, vec![(4352, Middle::OpenWheel)]);
        assert!(st.open.is_none());
        assert_eq!(st.pending.take(), Some(Pending::Order(Order::Ping)), "Ping slice is the ping");

        // Left click during the hold (through the real message router): before the wheel opens
        // it goes to ARK and the hold still opens on time; once open the wheel takes it as the
        // pick, and the middle release afterwards does nothing.
        use self::input::{WM_LBUTTONDOWN, WM_LBUTTONUP};
        let ev = press(&mut st, 5000, 5800, |st, t| {
            let click = |st: &mut State| {
                let down = st.route_message(WM_LBUTTONDOWN, 1, 0, true, true, |_| None);
                (down, st.route_message(WM_LBUTTONUP, 0, 0, true, true, |_| None))
            };
            if t == 5160 {
                assert_eq!(click(st), (Route::Pass, Route::Pass), "wheel not open yet: ARK's click");
                assert!(st.pending.is_none() && st.open.is_none());
            }
            if t == 5480 {
                st.on_input(WheelInput::MouseMove { dx: 400, dy: 0 });
                assert_eq!(click(st), (Route::Swallow, Route::Swallow), "the wheel's click");
                assert_eq!(st.pending.take(), Some(Pending::Order(Order::Attack)));
            }
        });
        assert_eq!(ev, vec![(5352, Middle::OpenWheel)], "the release after the pick is no click");
        assert!(st.open.is_none());

        // Released just past the threshold, after the opening frame: the wheel showed, so the
        // release closes it (no choice, no waypoint).
        let ev = press(&mut st, 6000, 6000 + MIDDLE_HOLD_OPEN_MS + 5, |_, _| {});
        assert_eq!(ev, vec![(6352, Middle::OpenWheel)]);
        assert!(st.open.is_none() && st.pending.is_none());

        // Released just past the threshold but before any frame saw it (a 40 fps hitch): the wheel
        // never showed, so the player got a click.
        st.middle.press(7000);
        assert_eq!(st.poll_middle(7340, true, true), None);
        assert_eq!(st.poll_middle(7365, false, true), Some(Middle::Click));
        assert!(st.open.is_none());

        // The ammo wheel's R timing is unchanged.
        assert_eq!(st.reload, HoldTimer::new(hold::HOLD_OPEN_MS));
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
    fn ammo_pick_targets_the_weapon_and_the_equipped_type_is_a_no_op() {
        let mut st = State::new();
        st.ammo = vec![ammo(1, true), ammo(2, false)];
        st.weapon_item = 77;
        st.open_wheel(Kind::Ammo);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: -400 });
        st.confirm();
        assert_eq!(st.pending, None, "already in the gun");
        st.open_wheel(Kind::Ammo);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: 400 });
        st.confirm();
        assert_eq!(st.pending, Some(Pending::Ammo { item: 2, weapon_item: 77 }));
    }

    /// Jon's empty longneck with only tranq darts (rig `wheel:status`, 2026-12-14): R is held
    /// back from ARK, the hold opens the ammo wheel, and moving to the darts and letting go of R
    /// loads them; ARK never sees that R.
    #[test]
    fn holding_r_with_an_empty_longneck_and_tranq_darts_opens_the_wheel_and_loads_them() {
        use self::ammo::{LoadedAmmo, StackFacts};
        use self::input::{VK_R, WM_KEYDOWN, WM_KEYUP};
        let darts = StackFacts {
            item: 0x51,
            class: 0x5D20,
            name: "Tranquilizer Dart".into(),
            quantity: 25,
            icon_res: 0,
            drops_onto_weapon: true,
            has_ammo_weapon: true,
        };
        let mut st = State::new();
        st.ammo = build_options(&[darts], &LoadedAmmo { class: 0x5D10, name: "Simple Rifle Ammo".into(), icon_res: 0 });
        st.weapon_item = 0x77;
        st.can_open = true;
        let no_raw = |_| None;
        assert_eq!(st.route_message(WM_KEYDOWN, VK_R, 0x13, true, true, no_raw), Route::Swallow, "R is held back");
        st.poll_reload_hold(100);
        assert!(st.open.is_none(), "still a possible tap");
        st.poll_reload_hold(250);
        assert_eq!(st.open.map(|w| w.kind), Some(Kind::Ammo));
        st.on_input(WheelInput::MouseMove { dx: 0, dy: 400 });
        assert_eq!(st.route_message(WM_KEYUP, VK_R, 0x13, true, true, no_raw), Route::Swallow, "the confirming release");
        assert_eq!(st.pending, Some(Pending::Ammo { item: 0x51, weapon_item: 0x77 }));

        // Nothing in the bag but the type in the gun: R goes straight to ARK.
        let mut st = State::new();
        st.can_open = true;
        st.ammo = build_options(&[], &LoadedAmmo { class: 0x5D10, name: "Simple Rifle Ammo".into(), icon_res: 0 });
        assert_eq!(st.route_message(WM_KEYDOWN, VK_R, 0x13, true, true, no_raw), Route::Pass);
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
    fn view_marks_the_equipped_ammo_on_its_own_slot_and_fades_in() {
        let mut st = State::new();
        st.ammo = vec![ammo(1, true), ammo(2, false)];
        st.open_wheel(Kind::Ammo);
        let w = st.open.unwrap();
        let v = build_view(&st, w);
        assert_eq!(v.title, "AMMO");
        assert!(v.slices[0].marked && v.slices[0].sub == "EQUIPPED  x5");
        assert_eq!(v.slices[1].sub, "x5");
        assert!(v.alpha <= 1.0);
        let o = build_view(&st, OpenWheel { kind: Kind::Orders, cursor: [0.0, 0.0], hovered: None, opened_ms: 0, moves: 0, sticky: false, agent: false });
        assert_eq!(o.slices.len(), 11);
        assert_eq!(o.slices[2].label, "Move Here");
        assert_eq!(o.sides, Some(Sides { right: "DINOS", left: "YOU" }));
        assert!(o.slices.iter().all(|s| s.icon != TextureRef::White), "every order slice has an icon");
    }

    /// Jon (2026-12-20): the wheel is his options with the one in the gun saying EQUIPPED on its
    /// own slot, never a separate equipped/loaded slot. A crossbow on stone arrows, the bag's
    /// stone arrows in a stacking mod's class (Ultra Stacks remap), tranqs and flame arrows beside
    /// them: three slots as drawn, each name once, exactly one EQUIPPED, and it is Stone Arrow.
    #[test]
    fn drawn_ammo_wheel_shows_each_type_once_with_one_equipped_slot() {
        use self::ammo::{LoadedAmmo, StackFacts};
        let stack = |item: usize, class: usize, name: &str, quantity: i32| StackFacts {
            item,
            class,
            name: name.into(),
            quantity,
            icon_res: 0,
            drops_onto_weapon: true,
            has_ammo_weapon: true,
        };
        let bag = [
            stack(0x11, 0x7A99, "Stone Arrow", 60),
            stack(0x12, 0x7A10, "Tranquilizer Arrow", 37),
            stack(0x13, 0x7A99, "Stone Arrow", 40),
            stack(0x14, 0x7A30, "Flame Arrow", 12),
        ];
        let mut st = State::new();
        st.ammo = build_options(&bag, &LoadedAmmo { class: 0x7A00, name: "Stone Arrow".into(), icon_res: 0 });
        st.open_wheel(Kind::Ammo);
        let v = build_view(&st, st.open.unwrap());
        let labels: Vec<&str> = v.slices.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Stone Arrow", "Tranquilizer Arrow", "Flame Arrow"], "each type once, no extra slot");
        assert_eq!(v.ring.count(), v.slices.len());
        let equipped: Vec<(&str, &str)> = v.slices.iter().filter(|s| s.marked).map(|s| (s.label.as_str(), s.sub.as_str())).collect();
        assert_eq!(equipped, [("Stone Arrow", "EQUIPPED  x100")], "one slot says EQUIPPED, on the option itself");
        assert!(v.slices.iter().all(|s| s.marked == s.sub.starts_with("EQUIPPED")), "the mark and the word go together");
        assert!(v.slices.iter().all(|s| !s.sub.contains("LOADED")));
    }

    fn cmd(idx: i32, label: &str, client_only: bool, category: i32) -> Command {
        Command {
            use_index: idx,
            label: label.into(),
            priority: 0,
            category,
            hidden: false,
            disabled: false,
            client_only,
            hold_to_confirm: false,
            component: 0,
        }
    }

    fn menu(all: Vec<Command>) -> TameMenu {
        let target = TameTarget { actor: 0x7000, tamed_name: "Rexy".into(), species: "Rex".into(), icon_res: 0 };
        TameMenu { target, all, shown: Vec::new(), category: 0, saved_category: 3 }
    }

    #[test]
    fn tame_wheel_runs_stock_commands_and_puts_arks_category_back() {
        let mut st = State::new();
        let all = vec![cmd(10, "Ride", false, 0), cmd(11, "Behaviours", true, 0), cmd(12, "Passive", false, 4)];
        st.open_tame(menu(all.clone()), 0, false);
        let v = build_view(&st, st.open.unwrap());
        assert_eq!((v.title.as_str(), v.slices.len()), ("REXY", 2));
        assert!(v.slices.iter().all(|s| s.icon != TextureRef::White));
        // Slice 0 (Ride) is at the top: a server command closes the wheel and restores category 3.
        st.on_input(WheelInput::MouseMove { dx: 0, dy: -400 });
        st.confirm();
        assert!(matches!(&st.pending, Some(Pending::Tame { actor: 0x7000, cmd }) if cmd.use_index == 10));
        assert!(st.tame.is_none() && st.restore_category == Some(3));

        // The sub-menu opener (client only) keeps the menu so the next category can open.
        st.pending = None;
        st.restore_category = None;
        st.open_tame(menu(all), 0, false);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: 400 });
        st.confirm();
        assert!(matches!(&st.pending, Some(Pending::Tame { cmd, .. }) if cmd.client_only));
        assert!(st.tame.is_some() && st.restore_category.is_none());
        let m = st.tame.take().unwrap();
        st.open_tame(m, 4, true);
        assert!(st.open.unwrap().sticky);
        assert_eq!(st.tame.as_ref().unwrap().shown.len(), 1, "category 4 holds Passive");
        st.on_input(WheelInput::Cancel);
        assert!(st.open.is_none() && st.restore_category == Some(3), "cancel restores too");
    }

    #[test]
    fn disabled_tame_commands_are_shown_but_never_sent() {
        let mut st = State::new();
        let mut off = cmd(20, "Ride", false, 0);
        off.disabled = true;
        st.open_tame(menu(vec![off, cmd(21, "Pet", false, 0)]), 0, false);
        assert!(build_view(&st, st.open.unwrap()).slices[0].disabled);
        st.on_input(WheelInput::MouseMove { dx: 0, dy: -400 });
        st.confirm();
        assert_eq!(st.pending, None);
    }
}

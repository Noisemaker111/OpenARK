//! Which window messages the wheels take from ARK. Pure, so the pairing rules are tested.
//!
//! Called from the map module's `FWindowsApplication::ProcessMessage` detour (game thread).
//! While a wheel is open it takes the mouse: raw mouse movement (UE 4.5 turns the camera from
//! `WM_INPUT`), cursor moves, clicks and the scroll wheel, plus Esc. Every button or key whose
//! DOWN it took, it also takes the UP of, even after the wheel closed, so ARK never sees half a
//! click. The reload key is taken only while the equipped weapon has more than one ammo type and
//! no modifier is held: a short press is handed back to ARK as a normal reload press on key-up.

pub const WM_ACTIVATE: u32 = 0x0006;
pub const WM_KILLFOCUS: u32 = 0x0008;
pub const WM_INPUT: u32 = 0x00FF;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_RBUTTONDBLCLK: u32 = 0x0206;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;

pub const VK_ESCAPE: usize = 0x1B;
/// ARK's default Reload key.
pub const VK_R: usize = 0x52;

const BTN_LEFT: u8 = 1;
const BTN_RIGHT: u8 = 2;

/// What ARK gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Pass,
    Swallow,
    /// Hand ARK the reload press we held back (`WM_KEYDOWN`, this lparam), then this key-up.
    ReplayKeyDownThenPass { wparam: usize, lparam: isize },
}

/// What the wheel state should do with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelInput {
    ReloadDown,
    ReloadUp,
    MouseMove { dx: i32, dy: i32 },
    Click,
    Cancel,
    FocusLost,
}

/// Facts about the game the router needs for one message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RouteCtx {
    pub has_focus: bool,
    /// A wheel is open right now.
    pub wheel_open: bool,
    /// The equipped weapon has several ammo types and nothing blocks the ammo wheel.
    pub ammo_ready: bool,
    /// Virtual-key code bound to ARK's `Reload` action (default `VK_R`, `0` disables capture).
    pub reload_vk: usize,
    /// True when Ctrl, Alt, or Shift is held (modified presses pass through untouched).
    pub modifiers_held: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputRouter {
    /// The reload key press ARK has not seen yet (`(vk, lparam)`), while held.
    held_reload: Option<(usize, isize)>,
    captured_buttons: u8,
    captured_escape: bool,
}

impl InputRouter {
    pub fn holding_reload(&self) -> bool {
        self.held_reload.is_some()
    }

    /// Routes one message. `raw_mouse` is the movement of a raw mouse `WM_INPUT` (None for any
    /// other message). `reload_up_is_tap` is asked only on the reload key-up we hold the press of.
    pub fn route(
        &mut self,
        msg: u32,
        wparam: usize,
        lparam: isize,
        raw_mouse: Option<(i32, i32)>,
        ctx: RouteCtx,
        reload_up_is_tap: impl FnOnce() -> bool,
    ) -> (Route, Option<WheelInput>) {
        if msg == WM_KILLFOCUS || (msg == WM_ACTIVATE && (wparam & 0xFFFF) == 0) {
            *self = Self::default();
            return (Route::Pass, Some(WheelInput::FocusLost));
        }
        let reload_vk = ctx.reload_vk;
        match msg {
            WM_KEYDOWN if reload_vk != 0 && wparam == reload_vk => {
                if self.held_reload.is_some_and(|(vk, _)| vk == wparam) {
                    return (Route::Swallow, None); // key repeat
                }
                if ctx.has_focus && ctx.ammo_ready && !ctx.wheel_open && !ctx.modifiers_held {
                    self.held_reload = Some((wparam, lparam));
                    return (Route::Swallow, Some(WheelInput::ReloadDown));
                }
                (Route::Pass, None)
            }
            WM_KEYUP if self.held_reload.is_some_and(|(vk, _)| vk == wparam) => {
                let Some((held_vk, down_lparam)) = self.held_reload.take() else {
                    return (Route::Pass, None);
                };
                let route = if reload_up_is_tap() {
                    Route::ReplayKeyDownThenPass { wparam: held_vk, lparam: down_lparam }
                } else {
                    Route::Swallow
                };
                (route, Some(WheelInput::ReloadUp))
            }
            WM_KEYDOWN if wparam == VK_ESCAPE && ctx.wheel_open => {
                self.captured_escape = true;
                (Route::Swallow, Some(WheelInput::Cancel))
            }
            WM_KEYUP if wparam == VK_ESCAPE && self.captured_escape => {
                self.captured_escape = false;
                (Route::Swallow, None)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if ctx.wheel_open => {
                self.captured_buttons |= BTN_LEFT;
                (Route::Swallow, Some(WheelInput::Click))
            }
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK if ctx.wheel_open => {
                self.captured_buttons |= BTN_RIGHT;
                (Route::Swallow, Some(WheelInput::Cancel))
            }
            WM_LBUTTONUP => self.release_button(BTN_LEFT),
            WM_RBUTTONUP => self.release_button(BTN_RIGHT),
            WM_INPUT if ctx.wheel_open => match raw_mouse {
                Some((dx, dy)) => (Route::Swallow, Some(WheelInput::MouseMove { dx, dy })),
                None => (Route::Pass, None), // raw keyboard: WASD keeps working
            },
            WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_MOUSEHWHEEL if ctx.wheel_open => (Route::Swallow, None),
            _ => (Route::Pass, None),
        }
    }

    fn release_button(&mut self, btn: u8) -> (Route, Option<WheelInput>) {
        if self.captured_buttons & btn != 0 {
            self.captured_buttons &= !btn;
            (Route::Swallow, None)
        } else {
            (Route::Pass, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPEN: RouteCtx = RouteCtx { has_focus: true, wheel_open: true, ammo_ready: true, reload_vk: VK_R, modifiers_held: false };
    const CLOSED: RouteCtx = RouteCtx { has_focus: true, wheel_open: false, ammo_ready: true, reload_vk: VK_R, modifiers_held: false };
    const PLAIN_GUN: RouteCtx = RouteCtx { has_focus: true, wheel_open: false, ammo_ready: false, reload_vk: VK_R, modifiers_held: false };

    fn route(r: &mut InputRouter, msg: u32, w: usize, ctx: RouteCtx) -> (Route, Option<WheelInput>) {
        r.route(msg, w, 0x13, None, ctx, || panic!("not an R key-up"))
    }

    #[test]
    fn tap_r_hands_the_press_back_and_hold_r_keeps_it() {
        let mut r = InputRouter::default();
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_R, CLOSED), (Route::Swallow, Some(WheelInput::ReloadDown)));
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_R, CLOSED), (Route::Swallow, None), "repeat");
        let up = r.route(WM_KEYUP, VK_R, 0xC013, None, CLOSED, || true);
        assert_eq!(up, (Route::ReplayKeyDownThenPass { wparam: VK_R, lparam: 0x13 }, Some(WheelInput::ReloadUp)));

        assert_eq!(route(&mut r, WM_KEYDOWN, VK_R, CLOSED).0, Route::Swallow);
        let up = r.route(WM_KEYUP, VK_R, 0, None, OPEN, || false);
        assert_eq!(up, (Route::Swallow, Some(WheelInput::ReloadUp)), "wheel confirm eats the R");
    }

    #[test]
    fn r_with_one_ammo_type_or_modifiers_is_never_touched() {
        let mut r = InputRouter::default();
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_R, PLAIN_GUN), (Route::Pass, None));
        assert_eq!(route(&mut r, WM_KEYUP, VK_R, PLAIN_GUN), (Route::Pass, None));
        let unfocused = RouteCtx { has_focus: false, ..CLOSED };
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_R, unfocused), (Route::Pass, None));
        let modified = RouteCtx { modifiers_held: true, ..CLOSED };
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_R, modified), (Route::Pass, None));
    }

    #[test]
    fn open_wheel_takes_mouse_and_escape_with_paired_ups() {
        let mut r = InputRouter::default();
        assert_eq!(r.route(WM_INPUT, 0, 7, Some((3, -4)), OPEN, || true), (Route::Swallow, Some(WheelInput::MouseMove { dx: 3, dy: -4 })));
        assert_eq!(r.route(WM_INPUT, 0, 7, None, OPEN, || true), (Route::Pass, None), "raw keyboard passes");
        assert_eq!(route(&mut r, WM_MOUSEMOVE, 0, OPEN).0, Route::Swallow);
        assert_eq!(route(&mut r, WM_MOUSEWHEEL, 0, OPEN).0, Route::Swallow);
        assert_eq!(route(&mut r, WM_LBUTTONDOWN, 0, OPEN), (Route::Swallow, Some(WheelInput::Click)));
        // The click closed the wheel; its UP still never reaches ARK.
        assert_eq!(route(&mut r, WM_LBUTTONUP, 0, CLOSED), (Route::Swallow, None));
        assert_eq!(route(&mut r, WM_LBUTTONUP, 0, CLOSED), (Route::Pass, None));
        assert_eq!(route(&mut r, WM_RBUTTONDOWN, 0, OPEN), (Route::Swallow, Some(WheelInput::Cancel)));
        assert_eq!(route(&mut r, WM_RBUTTONUP, 0, CLOSED).0, Route::Swallow);
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_ESCAPE, OPEN), (Route::Swallow, Some(WheelInput::Cancel)));
        assert_eq!(route(&mut r, WM_KEYUP, VK_ESCAPE, CLOSED).0, Route::Swallow);
        assert_eq!(route(&mut r, WM_KEYUP, VK_ESCAPE, CLOSED).0, Route::Pass);
    }

    #[test]
    fn closed_wheel_leaves_the_mouse_alone() {
        let mut r = InputRouter::default();
        assert_eq!(r.route(WM_INPUT, 0, 7, Some((3, 4)), CLOSED, || true), (Route::Pass, None));
        assert_eq!(route(&mut r, WM_LBUTTONDOWN, 0, CLOSED), (Route::Pass, None));
        assert_eq!(route(&mut r, WM_LBUTTONUP, 0, CLOSED), (Route::Pass, None));
        assert_eq!(route(&mut r, WM_KEYDOWN, VK_ESCAPE, CLOSED), (Route::Pass, None));
        // A button ARK already held when the wheel opened keeps its UP.
        assert_eq!(route(&mut r, WM_LBUTTONUP, 0, OPEN), (Route::Pass, None));
    }

    #[test]
    fn focus_loss_forgets_everything() {
        let mut r = InputRouter::default();
        route(&mut r, WM_KEYDOWN, VK_R, CLOSED);
        route(&mut r, WM_LBUTTONDOWN, 0, OPEN);
        assert_eq!(route(&mut r, WM_KILLFOCUS, 0, OPEN), (Route::Pass, Some(WheelInput::FocusLost)));
        assert!(!r.holding_reload());
        assert_eq!(route(&mut r, WM_LBUTTONUP, 0, CLOSED).0, Route::Pass);
        assert_eq!(route(&mut r, WM_KEYUP, VK_R, CLOSED).0, Route::Pass, "ARK never saw that R press");
        assert_eq!(route(&mut r, WM_ACTIVATE, 0x0001, CLOSED), (Route::Pass, None), "activation is not focus loss");
    }
}

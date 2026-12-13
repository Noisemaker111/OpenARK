//! OpenARK chat (Stage 36): replaces ARK's chat box with a look-alike that scrolls properly.
//!
//! ARK's box (UMG `UUI_ChatBox`) scrolls by child index and re-scrolls on every message, so it
//! jumps while you read history and sometimes stops following. This one is bottom-anchored
//! (`scroll.rs`): it follows new lines unless you scrolled up, then holds still and shows an
//! "N new" pill. Wheel / PageUp / PageDown / Ctrl+Home / Ctrl+End scroll while typing; Up/Down
//! recall sent lines; Tab cycles global/tribe/alliance/local; Ctrl+V pastes. Lines render ARK
//! `<RichColor>` tags and markdown (`markup.rs`), with per-channel colours (`model.rs`).
//!
//! Opt `chat` (HotToggle). Off, or a payload without it: every hook runs stock and ARK's chat is
//! back. Game calls live in `hooks.rs`; everything else is pure and tested offline.

mod hooks;
pub mod input;
pub mod markup;
pub mod model;
pub mod render;
pub mod scroll;
pub mod state;
pub mod wrap;

use core::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use game_toolkit::ptr::GamePtr;

use crate::hud::canvas::{CanvasCtx, FontKind};
use crate::hud::draw_cmd::DrawList;
use crate::opt_registry::{ids, is_enabled};
use markup::SpanStyle;
use model::{Channel, ChatLine};
use state::ChatState;

static STATE: Mutex<Option<ChatState>> = Mutex::new(None);
static LAST_HUD: AtomicUsize = AtomicUsize::new(0);

pub fn enabled() -> bool {
    is_enabled(ids::CHAT)
}

pub fn install() {
    hooks::install();
}

pub fn on_deactivate() {
    hooks::on_deactivate();
}

/// Chat clock in seconds.
fn now() -> f64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn with_state<R>(f: impl FnOnce(&mut ChatState) -> R) -> Option<R> {
    let mut g = STATE.lock().ok()?;
    Some(f(g.get_or_insert_with(ChatState::default)))
}

/// The HUD the chat last drew on (for hiding ARK's box when the chat key opens ours).
fn last_hud() -> *mut c_void {
    GamePtr::<c_void>::new(LAST_HUD.load(Ordering::Acquire)).map_or(std::ptr::null_mut(), |p| p.as_mut_ptr())
}

fn push_line(line: ChatLine) {
    let t = now();
    with_state(|st| st.push(line, t));
}

fn open_input(channel: Channel) {
    let t = now();
    with_state(|st| st.open(channel, t));
}

const VK_CONTROL: i32 = 0x11;

/// Called from the `FWindowsApplication::AppWndProc` detour, before ARK (and the map module's
/// `ProcessMessage` detour) see the message. Returns true when ARK must not see it.
pub fn on_window_message(msg: u32, wparam: usize) -> bool {
    use input::*;
    if !matches!(
        msg,
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_CHAR | WM_MOUSEWHEEL | WM_KILLFOCUS | WM_ACTIVATE
    ) {
        return false;
    }
    let on = hooks::active();
    let ctrl = crate::ue::is_key_down(VK_CONTROL);
    let t = now();
    with_state(|st| {
        if !on && st.open {
            st.close();
        }
        let r = st.router.route(msg, wparam, st.open, ctrl);
        let paste = if r.action == KeyAction::Paste {
            clipboard_text()
        } else {
            None
        };
        st.apply(r.action, t, paste.as_deref());
        r.consume
    })
    .unwrap_or(false)
}

/// Draws the chat inside `AShooterHUD::DrawHUD` and sends queued lines (game thread).
pub fn draw_on_hud(ctx: &CanvasCtx) {
    if !hooks::active() {
        return;
    }
    LAST_HUD.store(
        GamePtr::<c_void>::from_ptr(ctx.hud).map_or(0, |p| p.addr()),
        Ordering::Release,
    );
    hooks::hide_ark_chat_box(ctx.hud);
    let p = render::panel(ctx.clip_x, ctx.clip_y);
    let measure = |t: &str, s: &SpanStyle| {
        let (font, scale) = ctx.resolve_styled_font(render::text_style(s), FontKind::Normal, p.scale);
        ctx.measure_text_with_font(font, t, scale).0
    };
    let t = now();
    let built = with_state(|st| {
        let dt = if st.last_frame > 0.0 {
            (t - st.last_frame) as f32
        } else {
            0.0
        };
        st.last_frame = t;
        st.layout(p.text_w, p.scale, p.row_h, p.hist_bottom - p.hist_top, &measure);
        st.scroll.tick(dt);
        let mut list = DrawList::new(ctx.clip_x, ctx.clip_y);
        render::draw(&mut list, st, &p, t, &measure);
        (list, std::mem::take(&mut st.outbox))
    });
    let Some((list, outbox)) = built else { return };
    if !list.cmds.is_empty() {
        ctx.submit_draw_list(&list);
    }
    for msg in &outbox {
        hooks::send(ctx.hud, msg);
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(owner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalLock(mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(mem: *mut c_void) -> i32;
}

const CF_UNICODETEXT: u32 = 13;

/// Clipboard text for Ctrl+V (Unicode text format only).
fn clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let mut out = None;
        if !h.is_null() {
            let p = GlobalLock(h);
            if !p.is_null() {
                out = crate::ue::wide_ptr_to_string(p.cast(), 1 << 16);
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input::{KeyAction, KeyRouter};

    fn route_for_test(r: &mut KeyRouter, msg: u32, wparam: usize, open: bool) -> input::Routed {
        r.route(msg, wparam, open, false)
    }

    #[test]
    fn message_path_types_only_while_open_and_ark_keeps_its_keys() {
        let mut st = ChatState::default();
        let mut r = KeyRouter::default();
        // ARK opens the chat on Enter (seen by ARK), then the player types "gg" and sends.
        assert!(!route_for_test(&mut r, input::WM_KEYDOWN, 0x0D, false).consume);
        st.open(Channel::Global, 0.0);
        r.on_open();
        for (msg, w) in [
            (input::WM_CHAR, 0x0D),
            (input::WM_KEYDOWN, 0x47),
            (input::WM_CHAR, 'g' as usize),
            (input::WM_KEYUP, 0x47),
        ] {
            let routed = route_for_test(&mut r, msg, w, st.open);
            assert!(routed.consume);
            st.apply(routed.action, 0.0, None);
        }
        assert!(
            !route_for_test(&mut r, input::WM_KEYUP, 0x0D, st.open).consume,
            "Enter release goes to ARK"
        );
        st.apply(KeyAction::Submit, 0.0, None);
        assert_eq!(st.outbox[0].text, "g");
        assert_eq!(st.outbox[0].channel, Channel::Global);
    }

    #[test]
    fn chat_opt_is_registered_hot_toggle_and_off_by_default() {
        let d = crate::opt_registry::OPT_REGISTRY
            .iter()
            .find(|d| d.id == ids::CHAT)
            .expect("chat opt");
        assert_eq!(d.reload_scope, crate::opt_registry::ReloadScope::HotToggle);
        assert!(!d.default_enabled, "chat stays off until proven live (Dec 13: Enter opened no input)");
        assert!(d.deps.contains(&ids::HOOKS_ROOT));
    }
}

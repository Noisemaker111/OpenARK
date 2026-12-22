//! OpenARK chat (Stage 36): replaces ARK's chat box with a look-alike that scrolls properly.
//!
//! ARK's box (UMG `UUI_ChatBox`) scrolls by child index and re-scrolls on every message, so it
//! jumps while you read history and sometimes stops following. This one is bottom-anchored
//! (`scroll.rs`): it follows new lines unless you scrolled up, then holds still and shows an
//! "N new" pill. Wheel / PageUp / PageDown / Ctrl+Home / Ctrl+End scroll while typing; Up/Down
//! recall sent lines; Tab cycles global/tribe/alliance/local; Ctrl+V pastes. Lines render ARK
//! `<RichColor>` tags and markdown (`markup.rs`), with per-channel colours (`model.rs`).
//!
//! Opt `chat` (HotToggle, applied live: editing `ark_opt_override.env` turns it on or off within a
//! second, no swap). Off, or a payload without it: every hook runs stock and ARK's chat is back.
//! Game calls live in `hooks.rs`; everything else is pure and tested offline.

mod hooks;
pub mod input;
pub mod markup;
pub mod model;
pub mod render;
pub mod scroll;
pub mod state;
pub mod wrap;

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::hud::canvas::{CanvasCtx, FontKind};
use crate::hud::draw_cmd::DrawList;
use crate::opt_registry::{ids, is_enabled};
use input::KeyAction;
use markup::SpanStyle;
use model::{Channel, ChatLine};
use state::ChatState;

static STATE: Mutex<Option<ChatState>> = Mutex::new(None);
static INPUT_OPEN: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    is_enabled(ids::CHAT)
}

/// True while OpenARK's replacement chat input bar is open for typing.
pub fn is_input_open() -> bool {
    INPUT_OPEN.load(Ordering::Acquire)
}

/// Sends one global chat line as player controller `pc` (agent pipe `chat`); false when the RPC is not found.
pub fn send_as(pc: *mut core::ffi::c_void, text: &str) -> bool {
    hooks::send_as(pc, text)
}

pub fn install() {
    hooks::install();
}

pub fn on_deactivate() {
    INPUT_OPEN.store(false, Ordering::Release);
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

fn push_line(line: ChatLine) {
    let t = now();
    with_state(|st| st.push(line, t));
}

fn open_input(channel: Channel) {
    let t = now();
    let opened = with_state(|st| {
        let was = st.open;
        st.open(channel, t);
        INPUT_OPEN.store(st.open, Ordering::Release);
        !was
    });
    if opened == Some(true) {
        crate::log(&format!("chat: input opened ({channel:?})"));
    }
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
    let (consume, closed) = with_state(|st| {
        let was_open = st.open;
        if !on && st.open {
            st.close();
        }
        let r = st.router.route(msg, wparam, st.open, ctrl);
        let paste = if r.action == KeyAction::Paste {
            clipboard_text()
        } else {
            None
        };
        let sent = st.outbox.len();
        st.apply(r.action, t, paste.as_deref());
        INPUT_OPEN.store(st.open, Ordering::Release);
        let closed = (was_open && !st.open).then(|| close_reason(on, r.action, st.outbox.len() > sent));
        (r.consume, closed)
    })
    .unwrap_or((false, None));
    if let Some(reason) = closed {
        crate::log(&format!("chat: input closed ({reason})"));
    }
    consume
}

/// Why the input closed, for the log (never the text).
fn close_reason(on: bool, action: KeyAction, queued: bool) -> &'static str {
    match action {
        _ if !on => "chat turned off",
        KeyAction::Submit if queued => "sent",
        KeyAction::Submit => "empty or /clear",
        KeyAction::Cancel => "cancelled",
        _ => "closed",
    }
}

/// Draws the chat inside `AShooterHUD::DrawHUD` and sends queued lines (game thread).
pub fn draw_on_hud(ctx: &CanvasCtx) {
    if !hooks::active() {
        if enabled() {
            // Turned on live (`ark_opt_override.env`): hook on this game-thread frame.
            hooks::ensure_installed();
        }
        return;
    }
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
        crate::log(&format!("chat: sent {} chars ({:?})", msg.text.chars().count(), msg.channel));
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

    /// A real `FChatMessage` (PDB layout) through the receive hook's own code, then drawn.
    #[test]
    fn received_message_reaches_the_screen() {
        use crate::game::field::{
            FChatMessage_ChatType, FChatMessage_Message, FChatMessage_SenderName, FChatMessage_SenderSteamName,
        };
        use crate::ue::FString;
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (name, steam, body) = (wide("Rex"), wide("Jon"), wide("hello **tribe** <RichColor Color=\"1,0.5,0,1\">orange</>"));
        let size = [FChatMessage_SenderName, FChatMessage_SenderSteamName, FChatMessage_Message, FChatMessage_ChatType]
            .into_iter()
            .max()
            .unwrap()
            + 16;
        let mut msg = vec![0u64; size.div_ceil(8)];
        let base = msg.as_mut_ptr().cast::<u8>();
        unsafe {
            for (off, s) in [(FChatMessage_SenderName, &name), (FChatMessage_SenderSteamName, &steam), (FChatMessage_Message, &body)] {
                // Read-only here (the hook reads, the stock function frees in game).
                base.add(off).cast::<FString>().write_unaligned(FString::borrowed(s));
            }
            *base.add(FChatMessage_ChatType) = 3; // EChatType::TribeChat
        }
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        STATE.lock().unwrap().take();
        assert!(hooks::capture_received(base.cast()));
        let mut st = STATE.lock().unwrap().take().expect("line stored");
        assert_eq!(st.entries.len(), 1);
        assert_eq!(st.entries[0].line.channel, Channel::Tribe);
        assert_eq!(st.entries[0].line.sender, "Rex");

        let p = render::panel(1920.0, 1080.0);
        // Half a second of 60 fps HUD frames, as `draw_on_hud` runs them (the line slides in).
        for _ in 0..30 {
            st.layout(p.text_w, p.scale, p.row_h, p.hist_bottom - p.hist_top, &wrap::fixed_measure);
            st.scroll.tick(1.0 / 60.0);
        }
        let mut list = DrawList::new(1920.0, 1080.0);
        render::draw(&mut list, &st, &p, st.entries[0].at + 0.5, &wrap::fixed_measure);
        let texts: Vec<&str> = list
            .cmds
            .iter()
            .filter_map(|c| match c {
                crate::hud::draw_cmd::DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        for want in ["tribe", "orange"] {
            assert!(texts.iter().any(|t| t.contains(want)), "{want} not drawn in {texts:?}");
        }
        assert!(texts.iter().any(|t| t.contains("Rex")), "sender drawn: {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("RichColor") || t.contains("**")), "markup is styled, not shown");
    }

    #[test]
    fn close_reasons_name_what_happened() {
        assert_eq!(close_reason(true, KeyAction::Submit, true), "sent");
        assert_eq!(close_reason(true, KeyAction::Submit, false), "empty or /clear");
        assert_eq!(close_reason(true, KeyAction::Cancel, false), "cancelled");
        assert_eq!(close_reason(false, KeyAction::Char('a'), false), "chat turned off");
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());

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

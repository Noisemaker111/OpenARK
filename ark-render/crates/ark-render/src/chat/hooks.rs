//! Game side of the chat: six detours and three plain calls, all from ShooterGame.pdb.
//!
//! Path (pdbscan, 2026-12-13): `AShooterPlayerController::ClientChatMessage_Implementation` ->
//! `AShooterHUD::ReceivedChatMessage(FChatMessage)` -> `ShowChatBox` + `UUI_ChatBox::ReceivedNewChatMessage`.
//! Server broadcasts arrive in `AShooterHUD::ReceivedServerChatMessage(FString, FLinearColor, bool)`.
//! Enter / Slash / Home / Insert are input actions (`SetupInputComponent`, IE_Pressed) bound to
//! `AShooterPlayerController::Show*Chat` -> `AShooterHUD::Show{Global,Tribe,Local,Alliance}Chat`.
//!
//! With the `chat` opt on: both receive hooks copy the line, then run stock (it frees the by-value
//! struct, keeps floating chat bubbles), then `HideChatBox`. The four `AShooterHUD::Show*Chat`
//! hooks open our input and skip ARK's (stock only reaches `UUI_ChatBox::StartNewChatMessage`
//! when `ChatBoxUI` already exists, so hooking that one left Enter dead whenever it did not).
//! Sending calls `AShooterPlayerController::ServerSendChatMessage(const FString&, EChatSendMode)`,
//! the same RPC ARK's `HandleChatTextCommitted` calls. Nothing is written into game memory, so
//! turning the opt off (live, or a payload without it) gives ARK's chat back as it was.
//! ARK's console `say` is an empty stub (`ABasePlayerController::Say`, 0x10 bytes): it sends nothing.

use core::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use game_toolkit::call::{GameFn, OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;

use super::model::{Channel, ChatLine};
use super::state::Outgoing;
use crate::game::field::{
    AHUD_PlayerOwner, FChatMessage_ChatType, FChatMessage_Message, FChatMessage_SenderName,
    FChatMessage_SenderSteamName,
};
use crate::hud::canvas::Color;
use crate::ue::{FString, OwnedFString, read_fstring, sym};

const SYM_RECEIVED: &str = "?ReceivedChatMessage@AShooterHUD@@QEAAXUFChatMessage@@@Z";
/// mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,118h - shipping exe at 0x10b8de0.
const PROLOGUE_RECEIVED: [u8; 17] = [
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x18, 0x01, 0x00, 0x00,
];

const SYM_SERVER: &str = "?ReceivedServerChatMessage@AShooterHUD@@QEAAXVFString@@UFLinearColor@@_N@Z";
/// mov [rsp+20h],r9b; mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx - shipping exe at 0x10b9530.
const PROLOGUE_SERVER: [u8; 20] = [
    0x44, 0x88, 0x4c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24,
    0x08,
];

const SYM_SHOW_GLOBAL: &str = "?ShowGlobalChat@AShooterHUD@@QEAAXXZ";
/// mov [rsp+8],rcx; sub rsp,68h; mov rcx,[rsp+70h] - shipping exe at 0x10b9030.
const PROLOGUE_SHOW_GLOBAL: [u8; 14] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x68, 0x48, 0x8b, 0x4c, 0x24, 0x70];

const SYM_SHOW_TRIBE: &str = "?ShowTribeChat@AShooterHUD@@QEAAXXZ";
/// mov [rsp+8],rcx; sub rsp,28h; mov rcx,[rsp+30h] - shipping exe at 0x10b90f0.
const PROLOGUE_SHOW_TRIBE: [u8; 14] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x4c, 0x24, 0x30];

const SYM_SHOW_LOCAL: &str = "?ShowLocalChat@AShooterHUD@@QEAAXXZ";
/// Same shape as ShowTribeChat - shipping exe at 0x10b9150.
const PROLOGUE_SHOW_LOCAL: [u8; 14] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x4c, 0x24, 0x30];

const SYM_SHOW_ALLIANCE: &str = "?ShowAllianceChat@AShooterHUD@@QEAAXXZ";
/// Same shape as ShowTribeChat - shipping exe at 0x10b91b0.
const PROLOGUE_SHOW_ALLIANCE: [u8; 14] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x4c, 0x24, 0x30];

/// The game window's WndProc; its only callee is `ProcessMessage` (map module's detour), and it
/// runs on the game thread (ensure `IsInGameThread()` at +0x14). Typing is taken here, first.
const SYM_WNDPROC: &str = "?AppWndProc@FWindowsApplication@@KA_JPEAUHWND__@@I_K_J@Z";
/// mov [rsp+8],rbx; mov [rsp+10h],rbp; mov [rsp+18h],rsi; push rdi; sub rsp,30h - shipping exe at 0x2299800.
const PROLOGUE_WNDPROC: [u8; 20] = [
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x57, 0x48, 0x83, 0xec,
    0x30,
];

const SYM_IS_VISIBLE: &str = "?IsChatBoxVisible@AShooterHUD@@QEAA_NXZ";
const SYM_HIDE: &str = "?HideChatBox@AShooterHUD@@QEAAXXZ";
const SYM_SEND: &str = "?ServerSendChatMessage@AShooterPlayerController@@QEAAXAEBVFString@@W4Type@EChatSendMode@@@Z";

/// `FChatMessage` is passed by value: a pointer to a caller copy that the callee destroys.
type ReceivedFn = unsafe extern "system" fn(*mut c_void, *mut c_void);
/// By-value `FString` and 16-byte `FLinearColor` both arrive as pointers; the bool in r9b.
type ServerFn = unsafe extern "system" fn(*mut c_void, *mut FString, *const [f32; 4], u8);
type ShowFn = unsafe extern "system" fn(*mut c_void);
type IsVisibleFn = unsafe extern "system" fn(*mut c_void) -> u8;
type HideFn = unsafe extern "system" fn(*mut c_void);
type SendFn = unsafe extern "system" fn(*mut c_void, *const FString, u32);
type WndProcFn = unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize;

static ORIG_WNDPROC: OrigSlot<WndProcFn> = OrigSlot::new();
static ORIG_RECEIVED: OrigSlot<ReceivedFn> = OrigSlot::new();
static ORIG_SERVER: OrigSlot<ServerFn> = OrigSlot::new();
static ORIG_SHOW: [OrigSlot<ShowFn>; 4] = [OrigSlot::new(), OrigSlot::new(), OrigSlot::new(), OrigSlot::new()];
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// One install attempt per payload: at activation when the opt is on, else on the first HUD
/// frame after the opt turns on live.
static ATTEMPTED: AtomicBool = AtomicBool::new(false);
static SAW_KEYS: AtomicBool = AtomicBool::new(false);
static SAW_LINE: AtomicBool = AtomicBool::new(false);

/// The chat keys ARK binds, in `EChatSendMode` order (Global, Tribe, Local, Alliance).
const SHOW_HOOKS: [(&str, &str, &[u8], ShowFn); 4] = [
    ("ShowGlobalChat", SYM_SHOW_GLOBAL, &PROLOGUE_SHOW_GLOBAL, show_global_hook),
    ("ShowTribeChat", SYM_SHOW_TRIBE, &PROLOGUE_SHOW_TRIBE, show_tribe_hook),
    ("ShowLocalChat", SYM_SHOW_LOCAL, &PROLOGUE_SHOW_LOCAL, show_local_hook),
    ("ShowAllianceChat", SYM_SHOW_ALLIANCE, &PROLOGUE_SHOW_ALLIANCE, show_alliance_hook),
];

struct Calls {
    is_visible: IsVisibleFn,
    hide: HideFn,
    send: SendFn,
}

fn calls() -> Option<&'static Calls> {
    static C: OnceLock<Option<Calls>> = OnceLock::new();
    C.get_or_init(|| {
        let f = |name: &str| sym(name).filter(|a| GameFn::<HideFn>::from_addr(*a).is_some());
        Some(Calls {
            is_visible: GameFn::<IsVisibleFn>::from_addr(f(SYM_IS_VISIBLE)?)?.as_fn(),
            hide: GameFn::<HideFn>::from_addr(f(SYM_HIDE)?)?.as_fn(),
            send: GameFn::<SendFn>::from_addr(f(SYM_SEND)?)?.as_fn(),
        })
    })
    .as_ref()
}

/// True while the chat replaces ARK's: opt on and every required hook in place.
pub fn active() -> bool {
    INSTALLED.load(Ordering::Acquire) && super::enabled()
}

fn detour(
    name: &str,
    sym_name: &str,
    prologue: &[u8],
    replacement: usize,
    slot: &std::sync::atomic::AtomicUsize,
) -> bool {
    let Some(addr) = sym(sym_name) else {
        crate::log(&format!("chat: {name} symbol missing"));
        return false;
    };
    match unsafe { crate::host::hook_detour(addr, prologue, replacement, slot) } {
        Ok(orig) if orig != 0 => true,
        Ok(_) | Err(_) => {
            crate::log(&format!("chat: {name} hook failed; ARK's chat stays"));
            false
        }
    }
}

/// Installs the hooks once per payload (game thread: payload activation or a HUD frame).
pub fn install() {
    if ATTEMPTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if !crate::in_shootergame() || crate::headless::requested() || crate::bench::is_bench_mode() {
        return;
    }
    if calls().is_none() {
        // Every name is checked against ShooterGame.pdb by `bun run check`; a miss here means the
        // symbol source (ark_symbols.bin on Tiny) is older than this payload.
        let missing: Vec<&str> = [SYM_IS_VISIBLE, SYM_HIDE, SYM_SEND].into_iter().filter(|n| sym(n).is_none()).collect();
        crate::log(&format!(
            "chat: not resolved {missing:?} (stale ark_symbols.bin?); ARK's chat stays"
        ));
        return;
    }
    let typing = detour(
        "AppWndProc",
        SYM_WNDPROC,
        &PROLOGUE_WNDPROC,
        fn_addr(wndproc_hook as WndProcFn),
        ORIG_WNDPROC.slot(),
    );
    let received = detour(
        "ReceivedChatMessage",
        SYM_RECEIVED,
        &PROLOGUE_RECEIVED,
        fn_addr(received_hook as ReceivedFn),
        ORIG_RECEIVED.slot(),
    );
    let keys = SHOW_HOOKS
        .iter()
        .zip(&ORIG_SHOW)
        .filter(|((name, sym_name, prologue, hook), slot)| detour(name, sym_name, prologue, fn_addr(*hook), slot.slot()))
        .count();
    let server = detour(
        "ReceivedServerChatMessage",
        SYM_SERVER,
        &PROLOGUE_SERVER,
        fn_addr(server_hook as ServerFn),
        ORIG_SERVER.slot(),
    );
    // Enter (global) must open ours; a missing tribe/local/alliance key falls back to ARK's box.
    let ok = typing && received && ORIG_SHOW[0].load().is_some();
    INSTALLED.store(ok, Ordering::Release);
    crate::log(&format!(
        "chat: {} (typing={typing} receive={received} keys={keys}/4 server={server})",
        if ok {
            "OpenARK chat replaces ARK's chat box"
        } else {
            "not active; ARK's chat stays"
        }
    ));
}

/// Installs on the first HUD frame after the opt turns on without a payload swap.
pub fn ensure_installed() {
    if !ATTEMPTED.load(Ordering::Acquire) {
        install();
    }
}

pub fn on_deactivate() {
    INSTALLED.store(false, Ordering::Release);
}

fn fstring_at(base: usize, off: usize) -> String {
    GamePtr::<FString>::new(base + off)
        .map(|p| read_fstring(p.as_ptr()))
        .unwrap_or_default()
}

/// Copies the fields the chat shows out of an `FChatMessage` (layout from the PDB).
fn read_message(msg: *mut c_void) -> Option<ChatLine> {
    let gp = GamePtr::<u8>::from_ptr(msg.cast())?;
    let base = gp.addr();
    let chat_type: u8 = gp.read_at(FChatMessage_ChatType)?;
    Some(ChatLine {
        channel: Channel::from_chat_type(chat_type),
        sender: fstring_at(base, FChatMessage_SenderName),
        steam_name: fstring_at(base, FChatMessage_SenderSteamName),
        body: fstring_at(base, FChatMessage_Message),
        color: None,
    })
}

/// The receive hook's own work: copies one `FChatMessage` into the chat. False when unreadable.
pub(super) fn capture_received(msg: *mut c_void) -> bool {
    let Some(line) = read_message(msg) else {
        return false;
    };
    if !SAW_LINE.swap(true, Ordering::AcqRel) {
        crate::log(&format!("chat: first line received ({:?})", line.channel));
    }
    super::push_line(line);
    true
}

/// Hides ARK's chat box when something showed it (new message, chat key, ARK's own timers).
pub fn hide_ark_chat_box(hud: *mut c_void) {
    let (Some(c), Some(h)) = (calls(), GamePtr::<c_void>::from_ptr(hud)) else {
        return;
    };
    unsafe {
        if (c.is_visible)(h.as_mut_ptr()) != 0 {
            (c.hide)(h.as_mut_ptr());
        }
    }
}

/// Sends one line through the player controller's chat RPC.
pub fn send(hud: *mut c_void, msg: &Outgoing) {
    let (Some(c), Some(h)) = (calls(), GamePtr::<u8>::from_ptr(hud.cast())) else {
        return;
    };
    let Some(pc) = h.read_at::<usize>(AHUD_PlayerOwner).and_then(GamePtr::<c_void>::new) else {
        return;
    };
    let text = OwnedFString::new(&msg.text);
    unsafe { (c.send)(pc.as_mut_ptr(), text.as_ptr(), msg.channel.send_mode()) };
}

/// Sends one global chat line as player controller `pc` (the agent pipe's `chat` verb).
pub fn send_as(pc: *mut c_void, text: &str) -> bool {
    let (Some(c), Some(pc)) = (calls(), GamePtr::<c_void>::from_ptr(pc)) else {
        return false;
    };
    let text = OwnedFString::new(text);
    unsafe { (c.send)(pc.as_mut_ptr(), text.as_ptr(), Channel::Global.send_mode()) };
    true
}

/// Window messages: while the chat is open ARK sees none of the keys typed into it.
unsafe extern "system" fn wndproc_hook(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize {
    if msg == super::input::WM_KEYDOWN && !SAW_KEYS.load(Ordering::Relaxed) && !SAW_KEYS.swap(true, Ordering::AcqRel) {
        crate::log("chat: window keys reach the typing hook");
    }
    if super::on_window_message(msg, wparam) {
        return 0;
    }
    match ORIG_WNDPROC.load() {
        Some(orig) => unsafe { orig(hwnd, msg, wparam, lparam) },
        None => 0,
    }
}

unsafe extern "system" fn received_hook(hud: *mut c_void, msg: *mut c_void) {
    let on = active();
    if on {
        capture_received(msg);
    }
    if let Some(orig) = ORIG_RECEIVED.load() {
        unsafe { orig(hud, msg) };
    }
    if on {
        hide_ark_chat_box(hud);
    }
}

unsafe extern "system" fn server_hook(hud: *mut c_void, text: *mut FString, color: *const [f32; 4], flag: u8) {
    let on = active();
    if on {
        let body = read_fstring(text);
        let tint = GamePtr::<[f32; 4]>::from_ptr(color)
            .and_then(|p| p.read_at::<[f32; 4]>(0))
            .filter(|c| c.iter().all(|v| v.is_finite()) && c[0] + c[1] + c[2] > 0.05)
            .map(|c| Color::rgba(c[0].clamp(0.0, 1.0), c[1].clamp(0.0, 1.0), c[2].clamp(0.0, 1.0), 1.0));
        super::push_line(ChatLine {
            channel: Channel::Server,
            sender: String::new(),
            steam_name: String::new(),
            body,
            color: tint,
        });
    }
    if let Some(orig) = ORIG_SERVER.load() {
        unsafe { orig(hud, text, color, flag) };
    }
    if on {
        hide_ark_chat_box(hud);
    }
}

/// ARK's chat key (any channel): ours opens instead of ARK's box; stock when the opt is off.
fn show_chat(hud: *mut c_void, mode: u8) {
    if active() {
        super::open_input(Channel::from_send_mode(mode));
        hide_ark_chat_box(hud);
        return;
    }
    if let Some(orig) = ORIG_SHOW[mode as usize].load() {
        unsafe { orig(hud) };
    }
}

unsafe extern "system" fn show_global_hook(hud: *mut c_void) {
    show_chat(hud, 0);
}

unsafe extern "system" fn show_tribe_hook(hud: *mut c_void) {
    show_chat(hud, 1);
}

unsafe extern "system" fn show_local_hook(hud: *mut c_void) {
    show_chat(hud, 2);
}

unsafe extern "system" fn show_alliance_hook(hud: *mut c_void) {
    show_chat(hud, 3);
}

//! Middle-mouse pings: the client half (the relay is crates/livemods/src/pings.rs).
//! Waypoints, the map and the minimap come from the Workshop map mod (ReworkedMinimap,
//! 2863707757), not from here.
//!
//! Pinging: on a middle mouse press with the game window in front, the DLL asks the game's
//! own ping trace (`AShooterPlayerController::DoPingTrace`) where the player looks and sends
//! `arkmods ping x y z`. Middle mouse is also the game's `FireAbilityC` (a ridden creature's
//! third attack), `ToggleRtsMode` and `SpectatorResetBaseSpeed` (DefaultInput.ini), and the
//! map mod's overlay is worked with the mouse, so no ping is sent while riding, while the
//! pawn isn't a survivor (spectating), or while the cursor is showing (any menu or map).
//! The key is only read, never taken: the game's own binding still runs.
//!
//! Showing: the server sends `pinged <id>|x|y|z|by` and `unping <id>`; each ping is drawn
//! after `AShooterHUD::DrawHUD` the way the game draws a name over a player's head
//! (`AShooterHUD::DrawPlayerInfo`): `ProjectWorldLocationToScreen`, then
//! `UCanvas::DrawTextCentered` with the HUD's font.
use crate::game::field::*;
use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const SYM_HUD_VTABLE: &str = "??_7AShooterHUD@@6B@";
const SYM_DRAW_HUD: &str = "?DrawHUD@AShooterHUD@@UEAAXXZ";
const SYM_PROJECT: &str = "?ProjectWorldLocationToScreen@APlayerController@@QEBA_NVFVector@@AEAUFVector2D@@@Z";
const SYM_DRAW_TEXT_CENTERED: &str = "?DrawTextCentered@UCanvas@@QEAAMPEAVUFont@@AEBVFString@@MMMM_N2AEBUFFontRenderInfo@@@Z";
const SYM_FONT_INFO: &str = "??0FFontRenderInfo@@QEAA@XZ";
const SYM_PING_TRACE: &str = "?DoPingTrace@AShooterPlayerController@@IEAA_NAEAUFReplicatePingData@@AEA_N@Z";
const SYM_PING_LOCATION: &str = "?GetPingWorldLocation@FPingData@@QEBA?AVFVector@@XZ";
const SYM_CHARACTER_CLASS: &str = "?StaticClass@AShooterCharacter@@SAPEAVUClass@@XZ";
const SYM_IS_A: &str = "?IsA@UObjectBaseUtility@@QEBA_NPEBVUClass@@@Z";

/// A ping the server never took back (a lost message, a left server) still goes away.
const PING_SECS: f32 = 30.0;

#[repr(C)]
struct FString {
    data: *const u16,
    num: i32,
    max: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u32,
    pub pos: [f32; 3],
    pub by: String,
}

/// `id|x|y|z|by` (the server's `pings::encode` without the verb).
pub fn decode(arg: &str) -> Option<Ping> {
    let f: Vec<&str> = arg.splitn(5, '|').collect();
    let [id, x, y, z, by] = f[..] else { return None };
    Some(Ping { id: id.parse().ok()?, pos: [x.parse().ok()?, y.parse().ok()?, z.parse().ok()?], by: by.into() })
}

pub fn label(p: &Ping, metres: f32) -> String {
    format!("{} pinged  {:.0} m", p.by, metres)
}

struct Fns {
    draw_hud: unsafe extern "system" fn(*mut c_void),
    project: unsafe extern "system" fn(*mut c_void, *const [f32; 3], *mut [f32; 2]) -> bool,
    draw_text: unsafe extern "system" fn(*mut c_void, *mut c_void, *const FString, f32, f32, f32, f32, bool, bool, *const u8) -> f32,
    font_info: unsafe extern "system" fn(*mut u8) -> *mut u8,
    ping_trace: unsafe extern "system" fn(*mut c_void, *mut u8, *mut bool) -> bool,
    ping_location: unsafe extern "system" fn(*const u8, *mut [f32; 3]) -> *mut [f32; 3],
    character_class: unsafe extern "system" fn() -> *mut c_void,
    is_a: unsafe extern "system" fn(*const c_void, *const c_void) -> bool,
}

static FNS: OnceLock<Fns> = OnceLock::new();

struct State {
    pings: Vec<(Ping, Instant)>,
    mmb_down: bool,
}

static STATE: Mutex<State> = Mutex::new(State { pings: Vec::new(), mmb_down: false });
static BENCH_TRIGGER: AtomicBool = AtomicBool::new(false);
static LAST_DRAWN_ID: AtomicU32 = AtomicU32::new(0);
static HUD_FRAMES_UNPROJECTED: AtomicU32 = AtomicU32::new(0);
static BENCH_SENT_AT: Mutex<Option<Instant>> = Mutex::new(None);
static PING_RECEIVED_AT: Mutex<Option<(u32, Instant)>> = Mutex::new(None);

/// Queues a single ping from a bench script (`ping` step), running the exact same
/// `blocked` + `DoPingTrace` + server relay + HUD draw path as a real middle-mouse press.
pub fn request_bench_ping() {
    BENCH_TRIGGER.store(true, Relaxed);
}

/// Puts our draw after `AShooterHUD::DrawHUD`; runs in DllMain (patches memory only).
pub fn install() {
    let at = |n: &str| crate::symbols().and_then(|s| s.rva(n)).map(|r| crate::exe_base() + r as usize);
    let need = [SYM_HUD_VTABLE, SYM_DRAW_HUD, SYM_PROJECT, SYM_DRAW_TEXT_CENTERED, SYM_FONT_INFO, SYM_PING_TRACE, SYM_PING_LOCATION, SYM_CHARACTER_CLASS, SYM_IS_A];
    let got: Vec<Option<usize>> = need.iter().map(|n| at(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("pings: symbol missing: {}", need[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let (vt, draw_hud) = (a[0], a[1]);
    let Some(slot) = (0..1200).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == draw_hud) else {
        crate::log("pings: AShooterHUD::DrawHUD isn't in its vtable");
        return;
    };
    let _ = FNS.set(unsafe {
        Fns {
            draw_hud: std::mem::transmute(draw_hud),
            project: std::mem::transmute(a[2]),
            draw_text: std::mem::transmute(a[3]),
            font_info: std::mem::transmute(a[4]),
            ping_trace: std::mem::transmute(a[5]),
            ping_location: std::mem::transmute(a[6]),
            character_class: std::mem::transmute(a[7]),
            is_a: std::mem::transmute(a[8]),
        }
    });
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let entry = (vt + slot * 8) as *mut usize;
    let mut old = 0u32;
    if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
        unsafe { *entry = draw_hud_hook as unsafe extern "system" fn(*mut c_void) as usize };
        unsafe { VirtualProtect(entry as *const c_void, 8, old, &mut old) };
        crate::log(&format!("pings: drawing pings after AShooterHUD::DrawHUD (slot {slot})"));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe fn read<T: Copy>(base: *const c_void, off: usize) -> T {
    unsafe { *((base as *const u8).add(off) as *const T) }
}

fn pawn(pc: *mut c_void) -> *mut c_void {
    unsafe { read(pc, AController_Pawn) }
}

/// The local player's world position: their pawn root's `ComponentToWorld` translation.
fn player_pos(pc: *mut c_void) -> Option<[f32; 3]> {
    let pawn = pawn(pc);
    if pawn.is_null() {
        return None;
    }
    let root: *mut c_void = unsafe { read(pawn, AActor_RootComponent) };
    (!root.is_null()).then(|| unsafe { read::<[f32; 3]>(root, USceneComponent_ComponentToWorld + 16) })
}

unsafe extern "system" fn draw_hud_hook(hud: *mut c_void) {
    let f = FNS.get().expect("hooked only after FNS is set");
    unsafe { (f.draw_hud)(hud) };
    if let Ok(st) = STATE.try_lock() {
        if !st.pings.is_empty() {
            let drew = unsafe { draw(f, hud, &st.pings) };
            if !drew {
                let newest = st.pings.last().map(|(p, _)| p.id).unwrap_or(0);
                if newest != 0 && LAST_DRAWN_ID.load(Relaxed) != newest && HUD_FRAMES_UNPROJECTED.fetch_add(1, Relaxed) + 1 == 60 {
                    crate::log("pings: ping received from server but never projected on HUD after 60 frames");
                    crate::diag::event("ping_failed", "ping received from server but never projected on HUD", "");
                }
            }
        }
    }
}

unsafe fn draw(f: &Fns, hud: *mut c_void, pings: &[(Ping, Instant)]) -> bool {
    let canvas: *mut c_void = unsafe { read(hud, AHUD_Canvas) };
    let pc: *mut c_void = unsafe { read(hud, AHUD_PlayerOwner) };
    let font: *mut c_void = unsafe { read(hud, AShooterHUD_NormalFont) };
    if canvas.is_null() || pc.is_null() || font.is_null() {
        return false;
    }
    let me = player_pos(pc);
    #[repr(C, align(16))]
    struct Info([u8; 64]);
    let mut info = Info([0; 64]);
    unsafe { (f.font_info)(info.0.as_mut_ptr()) };
    let color_at = unsafe { (canvas as *mut u8).add(UCanvas_DrawColor) as *mut u32 };
    let before = unsafe { *color_at };
    let mut drew_any = false;
    for (p, got) in pings {
        if got.elapsed().as_secs_f32() > PING_SECS {
            continue;
        }
        let mut at = [0f32; 2];
        if !unsafe { (f.project)(pc, &p.pos, &mut at) } {
            continue;
        }
        drew_any = true;
        let metres = me.map_or(0.0, |m| ((m[0] - p.pos[0]).powi(2) + (m[1] - p.pos[1]).powi(2) + (m[2] - p.pos[2]).powi(2)).sqrt() / 100.0);
        let label_text = label(p, metres);
        let text = wide(&label_text);
        let s = FString { data: text.as_ptr(), num: text.len() as i32, max: text.len() as i32 };
        // FColor is B, G, R, A in memory: orange.
        unsafe { *color_at = 0xFF_FF_A0_30 };
        unsafe { (f.draw_text)(canvas, font, &s, at[0], at[1], 1.0, 1.0, true, true, info.0.as_ptr()) };
        if LAST_DRAWN_ID.swap(p.id, Relaxed) != p.id {
            HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
            if let Ok(mut rx) = PING_RECEIVED_AT.try_lock() {
                *rx = None;
            }
            crate::log(&format!("pings: drew HUD label '{label_text}' at ({:.0}, {:.0})", at[0], at[1]));
            crate::diag::event("ping_drawn", &label_text, &format!("\"id\":{},\"x\":{:.0},\"y\":{:.0}", p.id, at[0], at[1]));
        }
    }
    unsafe { *color_at = before };
    drew_any
}

/// A server message (`pinged` or `unping`); game thread.
pub fn on_message(verb: &str, arg: &str) {
    let mut st = STATE.lock().unwrap();
    match verb {
        "pinged" => {
            let Some(p) = decode(arg) else {
                crate::log(&format!("pings: unreadable ping '{arg}'"));
                return;
            };
            crate::diag::event("ping", &p.by, "");
            if let Ok(mut s) = BENCH_SENT_AT.lock() {
                *s = None;
            }
            HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
            if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
                *rx = Some((p.id, Instant::now()));
            }
            st.pings.retain(|(q, _)| q.id != p.id);
            st.pings.push((p, Instant::now()));
        }
        "unping" => {
            if let Ok(id) = arg.trim().parse::<u32>() {
                st.pings.retain(|(q, _)| q.id != id);
            }
        }
        _ => {}
    }
}

/// Why a middle mouse press doesn't ping right now, if it doesn't.
fn blocked(f: &Fns, pc: *mut c_void) -> Option<&'static str> {
    let cursor: u32 = unsafe { read(pc, APlayerController_bShowMouseCursor) };
    if cursor & APlayerController_bShowMouseCursor_MASK != 0 {
        return Some("a menu or map is open");
    }
    let pawn = pawn(pc);
    if pawn.is_null() || !unsafe { (f.is_a)(pawn, (f.character_class)()) } {
        return Some("not on foot as a survivor");
    }
    let riding: u32 = unsafe { read(pawn, AShooterCharacter_bIsRiding) };
    (riding & AShooterCharacter_bIsRiding_MASK != 0).then_some("riding (middle mouse is the creature's third attack)")
}

/// Game thread, every tick while joined to a server that speaks our channel.
pub fn tick(pc: *mut c_void, send: impl Fn(&str)) {
    let Some(f) = FNS.get() else { return };
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    }
    const VK_MBUTTON: i32 = 4;
    let down = unsafe { GetAsyncKeyState(VK_MBUTTON) } as u16 & 0x8000 != 0;
    let pressed = {
        let mut st = STATE.lock().unwrap();
        let was = std::mem::replace(&mut st.mmb_down, down);
        down && !was
    };
    if let Ok(mut sent) = BENCH_SENT_AT.try_lock() {
        if sent.is_some_and(|t| t.elapsed().as_secs() >= 10) {
            *sent = None;
            crate::log("pings: server did not relay ping within 10 s (ping relay not loaded on server?)");
            crate::diag::event("ping_failed", "server did not relay ping within 10 s (ping relay not loaded on server?)", "");
        }
    }
    if let Ok(mut rx) = PING_RECEIVED_AT.try_lock() {
        if rx.is_some_and(|(id, t)| LAST_DRAWN_ID.load(Relaxed) != id && t.elapsed().as_secs() >= 10) {
            *rx = None;
            crate::log("pings: ping received from server but AShooterHUD::DrawHUD did not draw it within 10 s");
            crate::diag::event("ping_failed", "ping received from server but HUD did not draw it within 10 s", "");
        }
    }
    let bench_req = BENCH_TRIGGER.swap(false, Relaxed);
    if !pressed && !bench_req {
        return;
    }
    if !bench_req {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
        if pid != std::process::id() {
            return;
        }
    }
    if let Some(why) = blocked(f, pc) {
        crate::log(&format!("pings: middle mouse ignored: {why}"));
        if bench_req {
            // Re-arm once while a spawn UI or cursor finishes closing.
            BENCH_TRIGGER.store(true, Relaxed);
        }
        return;
    }
    // FReplicatePingData (40 bytes) shares FPingData's first 24 (id, location, component),
    // which is all GetPingWorldLocation reads; the buffer is FPingData-sized.
    #[repr(C, align(16))]
    struct Buf([u8; 96]);
    let mut ping = Buf([0; 96]);
    let mut response = false;
    let hit = unsafe { (f.ping_trace)(pc, ping.0.as_mut_ptr(), &mut response) };
    let pos = if hit {
        let mut out = [0f32; 3];
        unsafe { (f.ping_location)(ping.0.as_ptr(), &mut out) };
        Some(out)
    } else {
        player_pos(pc)
    };
    if let Some([x, y, z]) = pos.filter(|p| p.iter().all(|v| v.is_finite())) {
        crate::log(&format!("pings: ping at {x:.0} {y:.0} {z:.0} ({})", if hit { "where I look" } else { "where I stand" }));
        if bench_req {
            if let Ok(mut sent) = BENCH_SENT_AT.lock() {
                *sent = Some(Instant::now());
            }
        }
        send(&format!("ping {x:.0} {y:.0} {z:.0}"));
    }
}

/// Leaving a server: its pings go.
pub fn forget() {
    LAST_DRAWN_ID.store(0, Relaxed);
    HUD_FRAMES_UNPROJECTED.store(0, Relaxed);
    if let Ok(mut s) = BENCH_SENT_AT.lock() {
        *s = None;
    }
    if let Ok(mut rx) = PING_RECEIVED_AT.lock() {
        *rx = None;
    }
    if let Ok(mut st) = STATE.lock() {
        st.pings.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_server_sends() {
        assert_eq!(decode("7|80000|-40000|100|Jon"), Some(Ping { id: 7, pos: [80000.0, -40000.0, 100.0], by: "Jon".into() }));
        assert!(decode("7|1|2").is_none());
        assert_eq!(label(&decode("8|1|2|3|Sam").unwrap(), 12.4), "Sam pinged  12 m");
    }
}

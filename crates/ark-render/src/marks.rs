//! The client half of shared waypoints and pings (the server half, and the chat commands
//! that place them, are crates/livemods/src/marks.rs). The server sends `arkmods mark
//! <id>|<w|p>|x|y|z|lat|lon|by|name`, `unmark <id>`, and on join `marks-clear` ... `marks-end`;
//! livemods.rs hands those here.
//!
//! On screen: `AShooterHUD::DrawHUD` is wrapped (its vtable slot, found by address) and
//! each mark is drawn the way the game draws a player's name over their head
//! (`AShooterHUD::DrawPlayerInfo`): `APlayerController::ProjectWorldLocationToScreen`, then
//! `UCanvas::DrawTextCentered` with the HUD's own font.
//! On the map: waypoints go into the player's own map markers through
//! `UPrimalLocalProfile::AddMapMarker` (what the GPS "add marker" button calls), named
//! with a leading `* ` so they are told apart from the player's own and taken back out
//! with `RemoveMapMarkerAt` when the server removes them.
//! Pinging: middle mouse pings where the player looks, using the game's own ping trace
//! (`AShooterPlayerController::DoPingTrace`), or where they stand if it finds nothing.
use crate::game::field::*;
use core::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const SYM_HUD_VTABLE: &str = "??_7AShooterHUD@@6B@";
const SYM_DRAW_HUD: &str = "?DrawHUD@AShooterHUD@@UEAAXXZ";
const SYM_PROJECT: &str = "?ProjectWorldLocationToScreen@APlayerController@@QEBA_NVFVector@@AEAUFVector2D@@@Z";
const SYM_DRAW_TEXT_CENTERED: &str = "?DrawTextCentered@UCanvas@@QEAAMPEAVUFont@@AEBVFString@@MMMM_N2AEBUFFontRenderInfo@@@Z";
const SYM_FONT_INFO: &str = "??0FFontRenderInfo@@QEAA@XZ";
const SYM_MALLOC: &str = "?Malloc@FMemory@@SAPEAX_KI@Z";
const SYM_ADD_MARKER: &str = "?AddMapMarker@UPrimalLocalProfile@@QEAA_NVFString@@MMUFLinearColor@@@Z";
const SYM_REMOVE_MARKER: &str = "?RemoveMapMarkerAt@UPrimalLocalProfile@@QEAAXH@Z";
const SYM_PING_TRACE: &str = "?DoPingTrace@AShooterPlayerController@@IEAA_NAEAUFReplicatePingData@@AEA_N@Z";
const SYM_PING_LOCATION: &str = "?GetPingWorldLocation@FPingData@@QEBA?AVFVector@@XZ";

/// Ours on the map: the server's waypoints carry this prefix in the player's marker list.
const MAP_PREFIX: &str = "* ";
/// A ping the server never took back (lost message, left the server) still goes away.
const PING_SECS: f32 = 30.0;
/// `FPrimalMapMarkerEntryData`: 40 bytes, its name (`FString`) at +8.
const MARKER_SIZE: usize = 40;
const MARKER_NAME: usize = 8;

#[repr(C)]
struct FString {
    data: *const u16,
    num: i32,
    max: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub id: u32,
    pub ping: bool,
    pub pos: [f32; 3],
    pub lat_lon: Option<(f32, f32)>,
    pub by: String,
    pub name: String,
}

/// `id|w|x|y|z|lat|lon|by|name` (the server's `marks::encode` without the verb).
pub fn decode(arg: &str) -> Option<Mark> {
    let f: Vec<&str> = arg.splitn(9, '|').collect();
    let [id, kind, x, y, z, lat, lon, by, name] = f[..] else { return None };
    let ping = match kind {
        "p" => true,
        "w" => false,
        _ => return None,
    };
    let lat_lon = lat.parse().ok().zip(lon.parse().ok());
    Some(Mark { id: id.parse().ok()?, ping, pos: [x.parse().ok()?, y.parse().ok()?, z.parse().ok()?], lat_lon, by: by.into(), name: name.into() })
}

/// What a mark says on screen.
pub fn label(m: &Mark, metres: f32) -> String {
    let what = if m.ping { if m.name.is_empty() { format!("{} pinged", m.by) } else { format!("{}: {}", m.by, m.name) } } else { m.name.clone() };
    format!("{what}  {:.0} m", metres)
}

struct Fns {
    draw_hud: unsafe extern "system" fn(*mut c_void),
    project: unsafe extern "system" fn(*mut c_void, *const [f32; 3], *mut [f32; 2]) -> bool,
    draw_text: unsafe extern "system" fn(*mut c_void, *mut c_void, *const FString, f32, f32, f32, f32, bool, bool, *const u8) -> f32,
    font_info: unsafe extern "system" fn(*mut u8) -> *mut u8,
    malloc: unsafe extern "system" fn(usize, u32) -> *mut u8,
    add_marker: unsafe extern "system" fn(*mut c_void, *mut FString, f32, f32, *const [f32; 4]) -> bool,
    remove_marker: unsafe extern "system" fn(*mut c_void, i32),
    ping_trace: unsafe extern "system" fn(*mut c_void, *mut u8, *mut bool) -> bool,
    ping_location: unsafe extern "system" fn(*const u8, *mut [f32; 3]) -> *mut [f32; 3],
}

static FNS: OnceLock<Fns> = OnceLock::new();

struct Held {
    mark: Mark,
    got: Instant,
}

struct State {
    marks: Vec<Held>,
    /// Waypoint names (with prefix) this join's list put on the map; after `marks-end`,
    /// any other `* ` marker on the map is left over from an earlier session and goes.
    listed: Option<Vec<String>>,
    mmb_down: bool,
}

static STATE: Mutex<State> = Mutex::new(State { marks: Vec::new(), listed: None, mmb_down: false });

/// Puts our draw after `AShooterHUD::DrawHUD`; runs in DllMain (patches memory only).
pub fn install() {
    let at = |n: &str| crate::symbols().and_then(|s| s.rva(n)).map(|r| crate::exe_base() + r as usize);
    let need = [SYM_HUD_VTABLE, SYM_DRAW_HUD, SYM_PROJECT, SYM_DRAW_TEXT_CENTERED, SYM_FONT_INFO, SYM_MALLOC, SYM_ADD_MARKER, SYM_REMOVE_MARKER, SYM_PING_TRACE, SYM_PING_LOCATION];
    let got: Vec<Option<usize>> = need.iter().map(|n| at(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("marks: symbol missing: {}", need[i]));
        return;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let (vt, draw_hud) = (a[0], a[1]);
    let Some(slot) = (0..1200).find(|&i| unsafe { *((vt + i * 8) as *const usize) } == draw_hud) else {
        crate::log("marks: AShooterHUD::DrawHUD isn't in its vtable");
        return;
    };
    let _ = FNS.set(unsafe {
        Fns {
            draw_hud: std::mem::transmute(draw_hud),
            project: std::mem::transmute(a[2]),
            draw_text: std::mem::transmute(a[3]),
            font_info: std::mem::transmute(a[4]),
            malloc: std::mem::transmute(a[5]),
            add_marker: std::mem::transmute(a[6]),
            remove_marker: std::mem::transmute(a[7]),
            ping_trace: std::mem::transmute(a[8]),
            ping_location: std::mem::transmute(a[9]),
        }
    });
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let entry = (vt + slot * 8) as *mut usize;
    let mut old = 0u32;
    if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } != 0 {
        unsafe { *entry = draw_hud_hook as unsafe extern "system" fn(*mut c_void) as usize };
        unsafe { VirtualProtect(entry as *const c_void, 8, old, &mut old) };
        crate::log(&format!("marks: drawing waypoints and pings after AShooterHUD::DrawHUD (slot {slot})"));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe fn read<T: Copy>(base: *const c_void, off: usize) -> T {
    unsafe { *((base as *const u8).add(off) as *const T) }
}

/// The local player's world position: their pawn root's `ComponentToWorld` translation.
fn player_pos(pc: *mut c_void) -> Option<[f32; 3]> {
    let pawn: *mut c_void = unsafe { read(pc, AController_Pawn) };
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
        if !st.marks.is_empty() {
            unsafe { draw(f, hud, &st.marks) };
        }
    }
}

unsafe fn draw(f: &Fns, hud: *mut c_void, marks: &[Held]) {
    let canvas: *mut c_void = unsafe { read(hud, AHUD_Canvas) };
    let pc: *mut c_void = unsafe { read(hud, AHUD_PlayerOwner) };
    let font: *mut c_void = unsafe { read(hud, AShooterHUD_NormalFont) };
    if canvas.is_null() || pc.is_null() || font.is_null() {
        return;
    }
    let me = player_pos(pc);
    #[repr(C, align(16))]
    struct Info([u8; 64]);
    let mut info = Info([0; 64]);
    unsafe { (f.font_info)(info.0.as_mut_ptr()) };
    for h in marks {
        if h.mark.ping && h.got.elapsed().as_secs_f32() > PING_SECS {
            continue;
        }
        let mut at = [0f32; 2];
        if !unsafe { (f.project)(pc, &h.mark.pos, &mut at) } {
            continue;
        }
        let metres = me.map_or(0.0, |p| ((p[0] - h.mark.pos[0]).powi(2) + (p[1] - h.mark.pos[1]).powi(2) + (p[2] - h.mark.pos[2]).powi(2)).sqrt() / 100.0);
        let text = wide(&label(&h.mark, metres));
        let s = FString { data: text.as_ptr(), num: text.len() as i32, max: text.len() as i32 };
        // FColor is B, G, R, A in memory: waypoints cyan, pings orange.
        let color: u32 = if h.mark.ping { 0xFF_FF_A0_30 } else { 0xFF_50_E0_FF };
        unsafe { *((canvas as *mut u8).add(UCanvas_DrawColor) as *mut u32) = color };
        unsafe { (f.draw_text)(canvas, font, &s, at[0], at[1], 1.0, 1.0, true, true, info.0.as_ptr()) };
    }
    unsafe { *((canvas as *mut u8).add(UCanvas_DrawColor) as *mut u32) = 0xFF_FF_FF_FF };
}

fn profile(pc: *mut c_void) -> *mut c_void {
    unsafe { read(pc, AShooterPlayerController_PrimalLocalProfile) }
}

/// Names of the player's map markers, in list order.
fn map_names(profile: *mut c_void) -> Vec<String> {
    let base = unsafe { (profile as *const u8).add(UPrimalLocalProfile_MapMarkers) };
    let data: *const u8 = unsafe { *(base as *const *const u8) };
    let num: i32 = unsafe { *(base.add(8) as *const i32) };
    (0..num.max(0) as usize).map(|i| crate::ue::read_fstring(unsafe { data.add(i * MARKER_SIZE + MARKER_NAME) } as *const crate::ue::FString)).collect()
}

fn map_add(f: &Fns, pc: *mut c_void, m: &Mark) -> Option<String> {
    let (lat, lon) = m.lat_lon?;
    let p = profile(pc);
    if p.is_null() {
        return None;
    }
    let name = format!("{MAP_PREFIX}{}", m.name);
    if map_names(p).contains(&name) {
        return Some(name);
    }
    // Passed by value: the callee frees the text through the game's allocator.
    let text = wide(&name);
    let data = unsafe { (f.malloc)(text.len() * 2, 0) } as *mut u16;
    if data.is_null() {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), data, text.len()) };
    let mut s = FString { data, num: text.len() as i32, max: text.len() as i32 };
    let color = [0.3f32, 0.9, 1.0, 1.0];
    unsafe { (f.add_marker)(p, &mut s, lat, lon, &color) };
    Some(name)
}

fn map_remove(f: &Fns, pc: *mut c_void, name: &str) {
    let p = profile(pc);
    if p.is_null() {
        return;
    }
    if let Some(i) = map_names(p).iter().position(|n| n == name) {
        unsafe { (f.remove_marker)(p, i as i32) };
    }
}

/// A server message (`verb` is `mark`, `unmark`, `marks-clear` or `marks-end`); game thread.
pub fn on_message(pc: *mut c_void, verb: &str, arg: &str) {
    let Some(f) = FNS.get() else { return };
    let mut st = STATE.lock().unwrap();
    match verb {
        "marks-clear" => {
            st.marks.clear();
            st.listed = Some(Vec::new());
        }
        "marks-end" => {
            if let Some(keep) = st.listed.take() {
                let p = profile(pc);
                if !p.is_null() {
                    for stale in map_names(p).into_iter().filter(|n| n.starts_with(MAP_PREFIX) && !keep.contains(n)) {
                        map_remove(f, pc, &stale);
                    }
                }
            }
        }
        "mark" => {
            let Some(m) = decode(arg) else {
                crate::log(&format!("marks: unreadable mark '{arg}'"));
                return;
            };
            if !m.ping {
                if let Some(name) = map_add(f, pc, &m) {
                    if let Some(l) = st.listed.as_mut() {
                        l.push(name);
                    }
                }
            }
            crate::diag::event("mark", &m.name, &format!("\"ping\":{}", m.ping));
            st.marks.retain(|h| h.mark.id != m.id);
            st.marks.push(Held { mark: m, got: Instant::now() });
        }
        "unmark" => {
            let Ok(id) = arg.trim().parse::<u32>() else { return };
            if let Some(i) = st.marks.iter().position(|h| h.mark.id == id) {
                let h = st.marks.remove(i);
                if !h.mark.ping {
                    map_remove(f, pc, &format!("{MAP_PREFIX}{}", h.mark.name));
                }
            }
        }
        _ => {}
    }
}

/// Game thread, every tick while joined to a server that speaks our channel: a middle
/// mouse click (game window in front) pings where the player looks.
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
    if !pressed {
        return;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    if pid != std::process::id() {
        return;
    }
    // FReplicatePingData (40 bytes) shares FPingData's first 24 (id, location, component),
    // which is all GetPingWorldLocation reads; the buffer is FPingData-sized.
    #[repr(C, align(16))]
    struct Ping([u8; 96]);
    let mut ping = Ping([0; 96]);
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
        crate::log(&format!("marks: ping at {x:.0} {y:.0} {z:.0} ({})", if hit { "where I look" } else { "where I stand" }));
        send(&format!("mark ping {x:.0} {y:.0} {z:.0}"));
    }
}

/// Leaving a server: its marks go (map markers stay until the next join's list says).
pub fn forget() {
    if let Ok(mut st) = STATE.lock() {
        st.marks.clear();
        st.listed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_server_sends() {
        let m = decode("7|w|80000|-40000|100|45.0|60.0|Jon|Metal cave").unwrap();
        assert_eq!(m, Mark { id: 7, ping: false, pos: [80000.0, -40000.0, 100.0], lat_lon: Some((45.0, 60.0)), by: "Jon".into(), name: "Metal cave".into() });
        let p = decode("8|p|1|2|3|-|-|Sam|").unwrap();
        assert!(p.ping && p.lat_lon.is_none() && p.name.is_empty());
        assert!(decode("8|x|1|2|3|-|-|Sam|").is_none());
        assert!(decode("8|p|1|2").is_none());
    }

    #[test]
    fn labels() {
        let mut m = decode("8|p|1|2|3|-|-|Sam|").unwrap();
        assert_eq!(label(&m, 12.4), "Sam pinged  12 m");
        m.name = "rex".into();
        assert_eq!(label(&m, 0.0), "Sam: rex  0 m");
        assert_eq!(label(&decode("7|w|0|0|0|-|-|Jon|Base").unwrap(), 230.0), "Base  230 m");
    }
}

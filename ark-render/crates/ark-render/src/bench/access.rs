//! The `open <name>` bench step: face the nearest storage structure whose name holds `name`
//! and tap E, as a player does (`OnKeyboardUsePress`/`OnKeyboardUseRelease`, which trace for
//! the aimed actor and run its default multi-use entry, Access Inventory). It passes once the
//! HUD shows an inventory with a remote side, the check for "a live-added mod's container opens".
//! Also `look`: the view rotation both steps set.
use super::*;
use crate::game::field::*;
use crate::ue::sym;
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

const SYM_CONTAINER_CLASS: &str = "?StaticClass@APrimalStructureItemContainer@@SAPEAVUClass@@XZ";
const SYM_USE_PRESS: &str = "?OnKeyboardUsePress@AShooterPlayerController@@QEAAXXZ";
const SYM_USE_RELEASE: &str = "?OnKeyboardUseRelease@AShooterPlayerController@@QEAAXXZ";
const SYM_GET_SHOOTER_HUD: &str = "?GetShooterHUD@AShooterPlayerController@@QEBAPEAVAShooterHUD@@XZ";
const SYM_HUB_REMOVE: &str = "?RemoveFromViewport@UUI_Hub@@UEAAXXZ";
const SYM_UI_REMOVE: &str = "?RemoveFromViewport@UPrimalUI@@UEAAXXZ";
/// Seconds between E taps while nothing opens (the container may still be replicating).
const RETAP_S: f64 = 3.0;

type Obj = unsafe extern "system" fn(*mut c_void);
type GetHud = unsafe extern "system" fn(*mut c_void) -> *mut c_void;

struct Open {
    target: usize,
    tapped: Option<Instant>,
    released: bool,
    taps: u32,
    /// The step's `elapsed` when found; a smaller one is a new step (a failed run left this).
    found_at: f64,
}

/// The `open` step in progress (one at a time; the bench runs steps in order).
static OPEN: Mutex<Option<Open>> = Mutex::new(None);

fn func<F: Copy>(name: &str) -> Option<F> {
    sym(name).and_then(GameFn::from_addr).map(GameFn::as_fn)
}

fn at(addr: usize) -> Option<GamePtr<u8>> {
    GamePtr::new(addr)
}

/// Sets the player's view (pitch, yaw, roll in degrees), as moving the mouse does.
pub(super) fn set_view(pc: *mut c_void, rot: [f32; 3]) {
    let set = at(pc as usize).and_then(|p| p.vcall::<SetControlRotation>(slot::AController_SetControlRotation * size_of::<usize>()));
    if let Some(set) = set {
        unsafe { set(pc, &rot) };
    }
}

fn actor_location(actor: usize) -> Option<[f32; 3]> {
    at(at(actor)?.read_at::<usize>(AActor_RootComponent)?)?.read_at(USceneComponent_RelativeLocation)
}

/// The nearest container whose object name holds `needle` (case-insensitive), or none;
/// with `report`, logs what storage structures this client does see.
fn find_container(e: &Engine, me: [f32; 3], needle: &str, report: bool) -> Option<(usize, String)> {
    let (Some(get_all), Some(class)) = (e.get_all, func::<StaticClass>(SYM_CONTAINER_CLASS)) else {
        if report {
            say("open: GetAllActorsOfClass or APrimalStructureItemContainer::StaticClass is missing");
        }
        return None;
    };
    let world = at(at(e.world)?.read_at::<usize>(0)?)?;
    let mut arr = TArray { data: std::ptr::null_mut(), num: 0, max: 0 };
    unsafe { get_all(world.as_mut_ptr().cast(), class(), &mut arr) };
    let want = needle.to_ascii_lowercase();
    let mut best: Option<(f32, usize, String)> = None;
    let mut seen: Vec<(f32, String)> = Vec::new();
    let list = at(arr.data as usize);
    for i in 0..arr.num.max(0) as usize {
        let Some(actor) = list.and_then(|l| l.read_at::<usize>(i * size_of::<usize>())).and_then(at) else { continue };
        let (a, name) = (actor.addr(), object_name(e, actor.as_ptr()));
        let Some(loc) = actor_location(a) else { continue };
        let d = (0..3).map(|k| (loc[k] - me[k]).powi(2)).sum::<f32>();
        if report {
            seen.push((d.sqrt(), name.clone()));
        }
        if name.to_ascii_lowercase().contains(&want) && best.as_ref().is_none_or(|b| d < b.0) {
            best = Some((d, a, name));
        }
    }
    if !arr.data.is_null() {
        unsafe { (e.free)(arr.data.cast()) };
    }
    if report && best.is_none() {
        seen.sort_by(|a, b| a.0.total_cmp(&b.0));
        let near: Vec<String> = seen.iter().take(4).map(|(d, n)| format!("{n} ({d:.0} cm)")).collect();
        say(&format!("open: {} storage structure(s) here, none named like '{needle}'; nearest: {}", seen.len(), near.join(", ")));
    }
    best.map(|(_, a, n)| (a, n))
}

fn hud(pc: *mut c_void) -> Option<GamePtr<u8>> {
    let get = func::<GetHud>(SYM_GET_SHOOTER_HUD)?;
    at(unsafe { get(pc) } as usize)
}

/// What the HUD shows: (an inventory is open, it has a remote side).
fn opened_inventory(pc: *mut c_void) -> (bool, bool) {
    let Some(inv) = hud(pc).and_then(|h| at(h.read_at::<usize>(AShooterHUD_CurrentOpenedInventory)?)) else { return (false, false) };
    (true, inv.read_at::<u8>(UUI_Inventory_bHasRemoteInventory).is_some_and(|b| b != 0))
}

/// Closes the open inventory (its hub when it sits in one), as Escape does, so a later
/// `open` step starts from the world.
fn close_inventory(pc: *mut c_void) {
    let Some(h) = hud(pc) else { return };
    let hub = h.read_at::<usize>(AShooterHUD_CurrentlyOpenedHubUI).and_then(at);
    let inv = h.read_at::<usize>(AShooterHUD_CurrentOpenedInventory).and_then(at);
    let (ui, name) = match (hub, inv) {
        (Some(hub), _) => (hub, SYM_HUB_REMOVE),
        (None, Some(inv)) => (inv, SYM_UI_REMOVE),
        (None, None) => return,
    };
    if let Some(remove) = func::<Obj>(name) {
        unsafe { remove(ui.as_mut_ptr().cast()) };
    }
}

/// Items this client holds for a container's inventory (what the server replicated to it).
fn container_items(actor: usize) -> i32 {
    let inv = at(actor).and_then(|a| at(a.read_at::<usize>(APrimalStructureItemContainer_MyInventoryComponent)?));
    // `TArray::Num` follows the data pointer.
    inv.and_then(|i| i.read_at::<i32>(UPrimalInventoryComponent_InventoryItems + size_of::<usize>())).unwrap_or(-1)
}

/// One tick of `open`; true when done (opened, or the run failed).
pub(super) fn open_tick(e: &Engine, r: &mut Run, pc: *mut c_void, needle: &str, secs: f64, elapsed: f64) -> bool {
    let (Some(press), Some(release)) = (func::<Obj>(SYM_USE_PRESS), func::<Obj>(SYM_USE_RELEASE)) else {
        fail(e, r, "open: OnKeyboardUsePress/OnKeyboardUseRelease not in the PDB");
        return true;
    };
    let Some(me) = player_location(pc) else { return false };
    let mut guard = OPEN.lock().unwrap();
    if guard.as_ref().is_some_and(|o| elapsed < o.found_at) {
        *guard = None;
    }
    if guard.is_none() {
        // Report what is here once at the start, then every 10 s while nothing matches.
        static LAST_REPORT: Mutex<Option<Instant>> = Mutex::new(None);
        let report = {
            let mut last = LAST_REPORT.lock().unwrap();
            let due = last.is_none_or(|t| t.elapsed().as_secs() >= 10);
            if due {
                *last = Some(Instant::now());
            }
            due
        };
        match find_container(e, me, needle, report) {
            Some((a, name)) => {
                say(&format!("open: found {name}"));
                *guard = Some(Open { target: a, tapped: None, released: true, taps: 0, found_at: elapsed });
            }
            None if elapsed >= secs => {
                drop(guard);
                fail(e, r, &format!("open: no storage structure named like '{needle}' within {secs:.0} s"));
                return true;
            }
            None => return false,
        }
    }
    let st = guard.as_mut().expect("set above");
    let Some(loc) = actor_location(st.target) else {
        *guard = None;
        drop(guard);
        fail(e, r, &format!("open: '{needle}' went away"));
        return true;
    };
    // Eye height above the capsule centre; aim a little above the structure's origin.
    set_view(pc, look_at([me[0], me[1], me[2] + 60.0], [loc[0], loc[1], loc[2] + 30.0]));
    match opened_inventory(pc) {
        (true, _) if st.taps == 0 => {
            say("open: closing an inventory left open before the first tap");
            close_inventory(pc);
        }
        (true, true) => {
            let items = container_items(st.target);
            let dist = (0..3).map(|k| (loc[k] - me[k]).powi(2)).sum::<f32>().sqrt();
            say(&format!("open: '{needle}' opened after {} tap(s), {elapsed:.1} s ({items} item(s) replicated, {dist:.0} cm away)", st.taps));
            crate::diag::event("bench_open", needle, &format!("\"ok\":true,\"taps\":{},\"secs\":{elapsed:.2},\"items\":{items}", st.taps));
            *guard = None;
            close_inventory(pc);
            return true;
        }
        (true, false) => {
            say("open: an inventory without a remote side is open; closing it");
            close_inventory(pc);
        }
        _ => {}
    }
    if elapsed >= secs {
        let taps = st.taps;
        *guard = None;
        drop(guard);
        crate::diag::event("bench_open", needle, &format!("\"ok\":false,\"taps\":{taps},\"secs\":{elapsed:.2}"));
        fail(e, r, &format!("open: pressed E on '{needle}' {taps} time(s) over {secs:.0} s; its inventory never opened"));
        return true;
    }
    // Aim for a moment first, then tap: press this tick, release the next.
    match st.tapped {
        Some(_) if !st.released => {
            unsafe { release(pc) };
            st.released = true;
        }
        Some(t) if t.elapsed().as_secs_f64() < RETAP_S => {}
        _ if elapsed >= 0.5 => {
            unsafe { press(pc) };
            st.tapped = Some(Instant::now());
            st.released = false;
            st.taps += 1;
        }
        _ => {}
    }
    false
}

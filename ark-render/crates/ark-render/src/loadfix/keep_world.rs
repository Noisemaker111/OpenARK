//! A server handover's reconnect without `LoadMap`: the client keeps its world and only swaps the
//! network connection (opt `keep_world`, off by default; testmaps only until proven).
//!
//! A handover reconnects the client to the same address and map; stock then runs a full
//! `UEngine::LoadMap` (rig-2, TheIsland, Dec 14 2026: 2.4-2.9 s plus a 0.6-1.3 s first frame) to
//! rebuild the world it already has. Here, when the welcome names the loaded map and the same
//! mods, the hook does what LoadMap does for a pending net game, minus tearing the world down and
//! loading it again (UEngine::LoadMap, ShooterGame.exe 0x2d7dda0):
//! 1. destroys the old world's net driver (`DestroyNamedNetDriver`, 0x2d7eec8);
//! 2. for each local player destroys its PlayerController's pawn and the controller and clears
//!    `PlayerController` / `bSentSplitJoin` (0x2d7ef54-0x2d7ef9a);
//! 3. destroys every actor the old server replicated (`RemoteRole == ROLE_Authority` or torn
//!    off, and not a net-startup actor): stock frees them with the world, and the new server
//!    replicates its own; actors that came with the map stay and are matched by path, as on a
//!    fresh load;
//! 4. hands the pending net driver to the world as `MovePendingLevel` does (0x2d80ab0: world
//!    `NetDriver`, `NetDriverName = GameNetDriver`, `UNetDriver::SetWorld`), without its
//!    navigation-system reset (LoadMap builds a new one there; this world keeps its own);
//! 5. sets `LastURL` / `LastRemoteURL` and spawns each local player's placeholder controller
//!    (`ULocalPlayer::SpawnPlayActor`, 0x2d8033d), which the server's controller replaces; stock
//!    leaves it at the world origin, here it takes the old camera's view so the player keeps
//!    seeing the same spot until the server's controller and pawn arrive;
//! 6. re-arms the world's after-load first frame: `UGameViewportClient::Draw` broadcasts a
//!    delegate once per world on its first drawn frame (bit 2 of `UWorld+0x248`, 0x2ad7e09), and
//!    `UShooterGameInstance::OnPostLoadMap` listens there to hide the loading screen and set up the
//!    HUD's UI. A kept world spent it on its own load; without it the HUD never draws again (rig-2,
//!    Dec 14: hotbar, status icons and notices gone for good while the HUD actor was live);
//! 7. destroys LoadMap's by-value `FURL` (its epilogue does) and returns true, so
//!    `TickWorldTravel` sends `NMT_Join` as after any LoadMap.
//! Anything unexpected before step 1 falls back to the stock LoadMap.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

use crate::ue::{FString, read_fstring, sym};

const SYM_DESTROY_ACTOR: &str = "?DestroyActor@UWorld@@QEAA_NPEAVAActor@@_N1@Z";
const SYM_DESTROY_NAMED_NET_DRIVER: &str = "?DestroyNamedNetDriver@UEngine@@QEAAXPEAVUWorld@@VFName@@@Z";
const SYM_NET_DRIVER_SET_WORLD: &str = "?SetWorld@UNetDriver@@QEAAXPEAVUWorld@@@Z";
const SYM_FURL_ASSIGN: &str = "??4FURL@@QEAAAEAU0@AEBU0@@Z";
const SYM_FURL_DTOR: &str = "??1FURL@@QEAA@XZ";

/// `FWorldContext` (client PDB).
const CTX_LAST_URL: usize = 0xd0;
const CTX_LAST_REMOTE_URL: usize = 0x130;
const CTX_PENDING_NET_GAME: usize = 0x190;
const CTX_GAME_INSTANCE: usize = 0x208;
const CTX_WORLD: usize = 0x260;
/// `UWorld`.
const WORLD_NET_DRIVER: usize = 0x108;
const WORLD_GAME_STATE: usize = 0x128;
const WORLD_LEVELS: usize = 0x270;
const WORLD_URL: usize = 0x8f0;
/// `UWorld` bitfield word; bit 2 = the after-load first frame was broadcast.
const WORLD_FLAGS_248: usize = 0x248;
const FIRST_FRAME_BROADCAST: u32 = 1 << 2;
/// `ULevelBase::Actors` (`TTransArray<AActor*>`: data, num, max, owner).
const LEVEL_ACTORS: usize = 0x88;
/// `AActor`: `bNetStartup` (bit 4 of +0x80), `bTearOff` (bit 4 of +0x90), `RemoteRole`.
const ACTOR_FLAGS_80: usize = 0x80;
const ACTOR_FLAGS_90: usize = 0x90;
const NET_STARTUP_BIT: u32 = 1 << 4;
const TEAR_OFF_BIT: u32 = 1 << 4;
const ACTOR_REMOTE_ROLE: usize = 0x95;
const ROLE_AUTHORITY: u8 = 3;
/// `UObjectBase` flags: dead or dying objects are skipped.
const OBJ_FLAGS: usize = 0x08;
const RF_DEAD: u32 = 0x0001_C100;
/// `UPendingNetGame::NetDriver`; `UNetDriver::NetDriverName`; `NAME_GameNetDriver`.
const PENDING_NET_DRIVER: usize = 0x30;
const NET_DRIVER_NAME: usize = 0x118;
const NAME_GAME_NET_DRIVER: u64 = 0x11a;
/// `UGameInstance::LocalPlayers`; `UPlayer::PlayerController`; `ULocalPlayer::bSentSplitJoin`.
const GI_LOCAL_PLAYERS: usize = 0x38;
const PLAYER_CONTROLLER: usize = 0x30;
const LP_FLAGS_98: usize = 0x98;
/// `AController::Pawn`; `APlayerController::PlayerCameraManager`; its `CameraCache.POV`
/// (`FMinimalViewInfo`: Location then Rotation, 3 floats each).
const CONTROLLER_PAWN: usize = 0x498;
const PC_CAMERA_MANAGER: usize = 0x500;
const CAMERA_CACHE_POV: usize = 0x4e0 + 8;
/// `APlayerController::MyHUD`.
const PC_MY_HUD: usize = 0x4f8;
/// `AController::SetInitialLocationAndRotation(const FVector&, const FRotator&)`, vtable slot 332.
const VT_SET_INITIAL_LOCATION_AND_ROTATION: usize = 332 * 8;
/// `ULocalPlayer::SpawnPlayActor(const FString&, FString&, UWorld*)`, vtable slot 74.
const VT_SPAWN_PLAY_ACTOR: usize = 0x250;
/// `FURL`: `Map` FString +0x28, `Op` TArray<FString> +0x38.
const FURL_MAP: usize = 0x28;
const FURL_OP: usize = 0x38;
/// A reconnect's welcome comes seconds after the handover message; a later one is a new join.
const ARMED_FOR: Duration = Duration::from_secs(120);

type DestroyActorFn = unsafe extern "system" fn(usize, usize, bool, bool) -> bool;
type DestroyNamedNetDriverFn = unsafe extern "system" fn(usize, usize, u64);
type SetWorldFn = unsafe extern "system" fn(usize, usize);
type FurlAssignFn = unsafe extern "system" fn(usize, usize) -> usize;
type FurlDtorFn = unsafe extern "system" fn(usize);
type SpawnPlayActorFn = unsafe extern "system" fn(usize, *const FString, *mut FString, usize) -> bool;
type SetInitialLocationAndRotationFn = unsafe extern "system" fn(usize, *const [f32; 3], *const [f32; 3]);

static ARMED: Mutex<Option<Instant>> = Mutex::new(None);
/// After a kept-world reconnect until the player is back: when, the world, the placeholder controller.
static BACK_IN: Mutex<Option<(Instant, usize, usize)>> = Mutex::new(None);
/// Longer than any reconnect that works; past it the log names what never arrived.
const BACK_IN_LIMIT: Duration = Duration::from_secs(30);

fn enabled() -> bool {
    crate::opt_registry::is_enabled(crate::opt_registry::ids::KEEP_WORLD)
}

/// The server said it is handing over (game thread): the next LoadMap may keep the world, or,
/// with `keep_world` off, keep the world's assets (`keep_assets`).
pub fn arm_for_handover() {
    if enabled() {
        *ARMED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    } else {
        super::keep_assets::arm_for_handover();
    }
}

/// `UEngine::LoadMap` as the payload runs it: a handover reconnect keeps the world when it can,
/// anything else runs `stock` (keeping assets across it when they were rooted).
/// `args`: the engine, world context, by-value URL and pending net game LoadMap received.
pub fn load_map(real_map: bool, map: &str, args: [usize; 4], stock: impl FnOnce() -> bool) -> bool {
    if real_map && enabled() {
        let loaded = super::keep_assets::current_map();
        // SAFETY: `args` are LoadMap's own arguments, on the game thread.
        if let Some(ok) = unsafe { reconnect(args[0], args[1], args[2], args[3], &loaded) } {
            return ok;
        }
    }
    super::keep_assets::around_load_map(real_map, map, stock)
}

/// Game thread, each frame with the live controller: after a kept-world reconnect, logs when the
/// player is back (the server's controller with its pawn and HUD, and the new GameState), or after
/// [`BACK_IN_LIMIT`] what is still missing.
pub fn tick(pc: usize) {
    let mut back = BACK_IN.lock().unwrap_or_else(|e| e.into_inner());
    let Some((t0, world, placeholder)) = *back else { return };
    let live = |a: Option<usize>| a.filter(|&a| GamePtr::<u8>::new(a).is_some());
    let p = GamePtr::<u8>::new(pc).filter(|_| pc != placeholder);
    let missing: Vec<&str> = [
        ("controller", p.map(|p| p.addr())),
        ("pawn", live(p.and_then(|p| p.read_at::<usize>(CONTROLLER_PAWN)))),
        ("HUD", live(p.and_then(|p| p.read_at::<usize>(PC_MY_HUD)))),
        ("GameState", live(GamePtr::<u8>::new(world).and_then(|w| w.read_at::<usize>(WORLD_GAME_STATE)))),
    ]
    .into_iter()
    .filter_map(|(what, a)| a.is_none().then_some(what))
    .collect();
    let ms = t0.elapsed().as_millis();
    if missing.is_empty() {
        crate::log(&format!("keep_world: back in {ms} ms after the reconnect (controller, pawn, HUD, GameState)"));
    } else if t0.elapsed() >= BACK_IN_LIMIT {
        crate::log(&format!("keep_world: not back in {ms} ms: no {}", missing.join(", ")));
    } else {
        return;
    }
    *back = None;
}

/// What the reconnect may do, from what it can read before changing anything.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Keep,
    Stock(&'static str),
}

/// Keep the world only for a recent handover's reconnect to the loaded map with the same mods.
pub fn plan(armed_ago: Option<Duration>, loaded_map: &str, map: &str, loaded_mods: Option<&str>, mods: Option<&str>) -> Plan {
    match armed_ago {
        None => return Plan::Stock("not a handover reconnect"),
        Some(a) if a >= ARMED_FOR => return Plan::Stock("handover message too old"),
        _ => {}
    }
    if map.is_empty() || !loaded_map.eq_ignore_ascii_case(map) {
        return Plan::Stock("another map");
    }
    if loaded_mods != mods {
        return Plan::Stock("another mod list");
    }
    Plan::Keep
}

/// The `GameModIds=` option of the `FURL` at `url`, if any.
fn url_mods(url: usize) -> Option<String> {
    let u = GamePtr::<u8>::new(url)?;
    let data = u.read_at::<usize>(FURL_OP)?;
    let num = u.read_at::<i32>(FURL_OP + 8)?;
    (0..num.clamp(0, 256) as usize)
        .filter_map(|i| GamePtr::<FString>::new(data + i * 16))
        .map(|s| read_fstring(s.as_ptr()))
        .find_map(|op| op.strip_prefix("GameModIds=").map(str::to_string))
}

fn url_map(url: usize) -> String {
    GamePtr::<FString>::new(url + FURL_MAP).map(|s| read_fstring(s.as_ptr())).unwrap_or_default()
}

/// Every actor in the world's levels that the old server replicated.
fn server_actors(world: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let Some(w) = GamePtr::<u8>::new(world) else { return out };
    let (Some(levels), Some(nl)) = (w.read_at::<usize>(WORLD_LEVELS), w.read_at::<i32>(WORLD_LEVELS + 8)) else { return out };
    for li in 0..nl.clamp(0, 4096) as usize {
        let Some(level) = GamePtr::<u8>::new(levels).and_then(|l| l.read_at::<usize>(li * 8)).and_then(GamePtr::<u8>::new) else { continue };
        let (Some(actors), Some(na)) = (level.read_at::<usize>(LEVEL_ACTORS), level.read_at::<i32>(LEVEL_ACTORS + 8)) else { continue };
        for ai in 0..na.clamp(0, 1 << 22) as usize {
            let Some(a) = GamePtr::<u8>::new(actors).and_then(|p| p.read_at::<usize>(ai * 8)).and_then(GamePtr::<u8>::new) else { continue };
            let flags = a.read_at::<u32>(OBJ_FLAGS).unwrap_or(RF_DEAD);
            let startup = a.read_at::<u32>(ACTOR_FLAGS_80).unwrap_or(0) & NET_STARTUP_BIT != 0;
            let torn_off = a.read_at::<u32>(ACTOR_FLAGS_90).unwrap_or(0) & TEAR_OFF_BIT != 0;
            let from_server = a.read_at::<u8>(ACTOR_REMOTE_ROLE) == Some(ROLE_AUTHORITY);
            if flags & RF_DEAD == 0 && !startup && (from_server || torn_off) {
                out.push(a.addr());
            }
        }
    }
    out
}

/// `Class x count` for the log, most common first.
fn class_counts(actors: &[usize]) -> String {
    let mut by: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for &a in actors {
        *by.entry(crate::agent::ui::class_name(a)).or_default() += 1;
    }
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.iter().map(|(c, n)| format!("{c} x{n}")).collect::<Vec<_>>().join(", ")
}

fn local_players(ctx: usize) -> Vec<usize> {
    let Some(gi) = GamePtr::<u8>::new(ctx).and_then(|c| c.read_at::<usize>(CTX_GAME_INSTANCE)).and_then(GamePtr::<u8>::new) else {
        return Vec::new();
    };
    let (Some(data), Some(n)) = (gi.read_at::<usize>(GI_LOCAL_PLAYERS), gi.read_at::<i32>(GI_LOCAL_PLAYERS + 8)) else { return Vec::new() };
    (0..n.clamp(0, 8) as usize)
        .filter_map(|i| GamePtr::<u8>::new(data).and_then(|d| d.read_at::<usize>(i * 8)))
        .filter(|&lp| GamePtr::<u8>::new(lp).is_some())
        .collect()
}

fn f<F: Copy>(name: &str) -> Option<F> {
    sym(name).and_then(GameFn::<F>::from_addr).map(GameFn::as_fn)
}

/// The LoadMap a handover reconnect runs, without loading the map: `Some(true)` when the world
/// was kept (the caller returns that from LoadMap), `None` to run the stock LoadMap.
///
/// # Safety
/// The arguments of `UEngine::LoadMap` (engine, world context, by-value URL, pending net game),
/// on the game thread.
pub unsafe fn reconnect(engine: usize, ctx: usize, url: usize, pending: usize, loaded_map: &str) -> Option<bool> {
    let armed = ARMED.lock().unwrap_or_else(|e| e.into_inner()).take();
    let c = GamePtr::<u8>::new(ctx)?;
    let world = c.read_at::<usize>(CTX_WORLD)?;
    let map = url_map(url);
    let mods = url_mods(url);
    let loaded_mods = url_mods(ctx + CTX_LAST_URL);
    match plan(armed.map(|t| t.elapsed()), loaded_map, &map, loaded_mods.as_deref(), mods.as_deref()) {
        Plan::Keep => {}
        Plan::Stock(why) => {
            if armed.is_some() {
                crate::log(&format!("keep_world: stock LoadMap ({why})"));
            }
            return None;
        }
    }
    let new_driver = GamePtr::<u8>::new(pending).and_then(|p| p.read_at::<usize>(PENDING_NET_DRIVER))?;
    if c.read_at::<usize>(CTX_PENDING_NET_GAME)? != pending || GamePtr::<u8>::new(world).is_none() || GamePtr::<u8>::new(new_driver).is_none() {
        crate::log("keep_world: stock LoadMap (no pending net driver)");
        return None;
    }
    // Everything below changes the world: no early return after this point.
    let destroy_actor: DestroyActorFn = f(SYM_DESTROY_ACTOR)?;
    let destroy_driver: DestroyNamedNetDriverFn = f(SYM_DESTROY_NAMED_NET_DRIVER)?;
    let set_world: SetWorldFn = f(SYM_NET_DRIVER_SET_WORLD)?;
    let furl_assign: FurlAssignFn = f(SYM_FURL_ASSIGN)?;
    let furl_dtor: FurlDtorFn = f(SYM_FURL_DTOR)?;
    let (Some(w), Some(nd)) = (GamePtr::<u8>::new(world), GamePtr::<u8>::new(new_driver)) else { return None };
    let t0 = Instant::now();

    // 1. The old server's net driver.
    if let Some(old) = w.read_at::<usize>(WORLD_NET_DRIVER).and_then(GamePtr::<u8>::new) {
        let name = old.read_at::<u64>(NET_DRIVER_NAME).unwrap_or(NAME_GAME_NET_DRIVER);
        unsafe { destroy_driver(engine, world, name) };
    }
    // 2. Each local player's controller and pawn, keeping where its camera looked.
    let players = local_players(ctx);
    let mut views = Vec::with_capacity(players.len());
    for &lp in &players {
        let Some(p) = GamePtr::<u8>::new(lp) else { continue };
        let pc = p.read_at::<usize>(PLAYER_CONTROLLER).and_then(GamePtr::<u8>::new);
        views.push(pc.and_then(|pc| pc.read_at::<usize>(PC_CAMERA_MANAGER)).and_then(GamePtr::<u8>::new).and_then(|cm| cm.read_at::<[[f32; 3]; 2]>(CAMERA_CACHE_POV)));
        if let Some(pc) = pc {
            if let Some(pawn) = pc.read_at::<usize>(CONTROLLER_PAWN).filter(|&x| GamePtr::<u8>::new(x).is_some()) {
                unsafe { destroy_actor(world, pawn, true, true) };
            }
            unsafe { destroy_actor(world, pc.addr(), true, true) };
            p.write_at::<usize>(PLAYER_CONTROLLER, 0);
            let flags = p.read_at::<u32>(LP_FLAGS_98).unwrap_or(0);
            p.write_at::<u32>(LP_FLAGS_98, flags & !1);
        }
    }
    // 3. Everything else the old server replicated.
    let doomed = server_actors(world);
    let classes = class_counts(&doomed);
    let destroyed = doomed.iter().filter(|&&a| unsafe { destroy_actor(world, a, true, true) }).count();
    // A fresh load has no GameState until the server replicates one.
    if w.read_at::<usize>(WORLD_GAME_STATE).is_some_and(|gs| doomed.contains(&gs)) {
        w.write_at::<usize>(WORLD_GAME_STATE, 0);
    }
    // 4. The new connection, as MovePendingLevel hands it over.
    w.write_at::<usize>(WORLD_NET_DRIVER, new_driver);
    nd.write_at::<u64>(NET_DRIVER_NAME, NAME_GAME_NET_DRIVER);
    unsafe { set_world(new_driver, world) };
    // 5. The URLs LoadMap records, and the placeholder controllers it spawns.
    unsafe {
        furl_assign(ctx + CTX_LAST_URL, url);
        furl_assign(ctx + CTX_LAST_REMOTE_URL, url);
        furl_assign(world + WORLD_URL, url);
    }
    let url_text = crate::ue::OwnedFString::new(&map);
    let mut spawned = 0usize;
    for (&lp, view) in players.iter().zip(&views) {
        let Some(p) = GamePtr::<u8>::new(lp) else { continue };
        let Some(spawn) = p.vtable().and_then(|vt| GamePtr::<u8>::new(vt)?.read_at::<usize>(VT_SPAWN_PLAY_ACTOR)).and_then(GameFn::<SpawnPlayActorFn>::from_addr) else {
            continue;
        };
        let mut err = FString::empty();
        if unsafe { spawn.as_fn()(lp, url_text.as_ptr(), &mut err, world) } {
            spawned += 1;
            let pc = p.read_at::<usize>(PLAYER_CONTROLLER).and_then(GamePtr::<u8>::new);
            let place = pc.and_then(|pc| GamePtr::<u8>::new(pc.vtable()?)?.read_at::<usize>(VT_SET_INITIAL_LOCATION_AND_ROTATION)).and_then(GameFn::<SetInitialLocationAndRotationFn>::from_addr);
            if let (Some(pc), Some(place), Some([loc, rot])) = (pc, place, view) {
                unsafe { place.as_fn()(pc.addr(), loc, rot) };
            }
        } else {
            crate::log(&format!("keep_world: SpawnPlayActor failed: {}", read_fstring(&err)));
        }
    }
    // 6. The next drawn frame is this world's first after a load again.
    if let Some(flags) = w.read_at::<u32>(WORLD_FLAGS_248) {
        w.write_at::<u32>(WORLD_FLAGS_248, flags & !FIRST_FRAME_BROADCAST);
    }
    let placeholder = players.first().and_then(|&lp| GamePtr::<u8>::new(lp)?.read_at::<usize>(PLAYER_CONTROLLER)).unwrap_or(0);
    *BACK_IN.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), world, placeholder));
    // 7. LoadMap's by-value URL is the callee's to destroy.
    unsafe { furl_dtor(url) };
    crate::log(&format!("keep_world: destroyed by class: {classes}"));
    crate::log(&format!(
        "keep_world: handover reconnect to {map} kept the world: {} local player(s), {destroyed}/{} server actors destroyed, {spawned} placeholder controller(s) ({} at the old view), {:.0} ms",
        players.len(),
        doomed.len(),
        views.iter().flatten().count(),
        t0.elapsed().as_secs_f64() * 1000.0
    ));
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_world_only_for_a_recent_handover_to_the_same_map_and_mods() {
        let map = "/Game/Maps/TheIslandSubMaps/TheIsland";
        let recent = Some(Duration::from_secs(4));
        let mods = Some("731604991,1999447172");
        assert_eq!(plan(recent, map, map, mods, mods), Plan::Keep);
        assert_eq!(plan(recent, map, &map.to_lowercase(), None, None), Plan::Keep);
        assert_eq!(plan(None, map, map, mods, mods), Plan::Stock("not a handover reconnect"));
        assert_eq!(plan(Some(ARMED_FOR), map, map, mods, mods), Plan::Stock("handover message too old"));
        assert_eq!(plan(recent, map, "/Game/Maps/Ragnarok", mods, mods), Plan::Stock("another map"));
        assert_eq!(plan(recent, "", map, mods, mods), Plan::Stock("another map"));
        assert_eq!(plan(recent, map, map, mods, Some("731604991")), Plan::Stock("another mod list"));
    }
}

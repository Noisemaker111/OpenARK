//! The client half of a live mod install (the server half is crates/livemods, which
//! says the order): the server sends `arkmods ...` through the game's own
//! `ClientRunLocalConsoleCommand` RPC; this takes those before the console sees them,
//! downloads while the player keeps playing (modsync's `Install`: Steam, or anonymous
//! SteamCMD into this game's `Content/Mods` when Steam won't, e.g. Tiny), and
//! answers through `ServerGlobalCommand`. On `mount` it makes the calls `UEngine::LoadMap`
//! makes for the mod list (ConvertIdsToModInfos, ActiveMods, LoadGameMods,
//! PostLoadedMods) without loading a map.
use crate::modsync::{self, Install, Progress};
use crate::ue::rpc::Rpc;
use crate::ue::{FString, TArray, read_fstring, sym, wide};
use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Instant;

const SYM_RUN_LOCAL: &str = "?ClientRunLocalConsoleCommand_Implementation@AShooterPlayerController@@UEAAXAEBVFString@@_N@Z";
const SYM_PC_VTABLE: &str = "??_7AShooterPlayerController@@6BAActor@@@";
const SYM_GLOBAL_COMMAND: &str = "?ServerGlobalCommand@AShooterPlayerController@@QEAAXAEBVFString@@@Z";
const SYM_CHEAT: &str = "?ServerCheat@ABasePlayerController@@QEAAXAEBVFString@@@Z";
/// The `FName`s those two stubs look their `UFunction` up by (`ue::rpc`).
const SYM_GLOBAL_COMMAND_NAME: &str = "?SHOOTERGAME_ServerGlobalCommand@@3VFName@@A";
const SYM_CHEAT_NAME: &str = "?SHOOTERGAME_ServerCheat@@3VFName@@A";
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
const SYM_ACTIVE_MODS: &str = "?ActiveMods@FPackageName@@0V?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@A";
const SYM_ASSIGN: &str = "??4?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAAAEAV0@AEBV0@@Z";
const SYM_FREE_MODS: &str = "??1?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAA@XZ";
const SYM_LOAD_GAME_MODS: &str = "?LoadGameMods@UShooterEngine@@UEAA_NAEBV?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@_N@Z";
const SYM_POST_LOADED_MODS: &str = "?PostLoadedMods@UShooterEngine@@UEAAXXZ";
const SYM_LOAD_INSTALLED_MODS: &str = "?LoadInstalledMods@FSteamWorkshop@@AEAAXXZ";
const SYM_SUBSCRIBE_COMPOSITE: &str = "?SubscribeAndInstall@FSteamEOSCompositeSubsystem@@UEAA_N_K@Z";
const SYM_SUBSCRIBE_STEAM: &str = "?SubscribeAndInstall@FOnlineSubsystemSteam@@UEAA_N_K@Z";
/// Verified `ShooterGame.pdb` offsets:
/// - `FSteamEOSCompositeSubsystem::Steam` (`TSharedPtr<FOnlineSubsystemImpl, 1>`, ptr at +0) = `+0x0108`
/// - `FOnlineSubsystemSteam::SteamWorkshop` (`TSharedPtr<FSteamWorkshop, 1>`, ptr at +0) = `+0x0108`
const OFF_COMPOSITE_STEAM: usize = 0x0108;
const OFF_STEAM_WORKSHOP: usize = 0x0108;
/// `IOnlineSubsystem::ConvertIdsToModInfos`, the slot client LoadMap calls (`[vtable+10h]`).
const SLOT_CONVERT_IDS: usize = 2;

type RunLocal = unsafe extern "system" fn(*mut c_void, *const FString, bool);
type ServerRpc = unsafe extern "system" fn(*mut c_void, *const FString);

struct Fns {
    run_local: RunLocal,
    global_command: Option<Rpc<ServerRpc>>,
    cheat: Option<Rpc<ServerRpc>>,
}

static FNS: OnceLock<Fns> = OnceLock::new();
/// Commands taken from the RPC, run on the next game tick: (player controller, text).
static INBOX: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
static DOWNLOAD: Mutex<Option<(usize, Install)>> = Mutex::new(None);
/// The controller whose server has spoken our channel (its `ping` hello); pings only go to it.
static SPEAKS: Mutex<usize> = Mutex::new(0);

/// True once the joined server has greeted our channel (`arkmods ping` -> `hello`).
pub fn speaks() -> bool {
    SPEAKS.lock().map_or(false, |g| *g != 0)
}

/// True while a background live-mod download is active (its own stall watchdog governs it).
pub fn downloading() -> bool {
    DOWNLOAD.lock().map_or(false, |d| d.is_some())
}

/// Raises the joined server connection's send rate ceiling on the client side (stock
/// `BaseEngine.ini` caps `ConfiguredInternetSpeed` and `CurrentNetSpeed` at 15,000 B/s),
/// so client movement and weapon RPCs (`ServerMove`, `ServerFireProjectile`) never throttle.
fn raise_client_netspeed(pc: usize) {
    use crate::game::field::{
        APlayerController_NetConnection, UPlayer_ConfiguredInternetSpeed, UPlayer_ConfiguredLanSpeed,
        UPlayer_CurrentNetSpeed,
    };
    const WANT_SPEED: i32 = 1_000_000;
    let conn = unsafe { *((pc + APlayerController_NetConnection) as *const usize) };
    if conn < 0x10000 {
        return;
    }
    for off in [UPlayer_CurrentNetSpeed, UPlayer_ConfiguredInternetSpeed, UPlayer_ConfiguredLanSpeed] {
        let slot = (conn + off) as *mut i32;
        if unsafe { *slot } < WANT_SPEED {
            unsafe { *slot = WANT_SPEED };
        }
    }
}

/// Puts our function in `ClientRunLocalConsoleCommand_Implementation`'s vtable slot.
pub fn install() {
    let (Some(run_local), Some(vt)) = (sym(SYM_RUN_LOCAL), sym(SYM_PC_VTABLE)) else {
        crate::log("livemods: symbols missing");
        return;
    };
    let _ = FNS.set(Fns {
        run_local: unsafe { std::mem::transmute::<usize, RunLocal>(run_local) },
        global_command: Rpc::resolve(SYM_GLOBAL_COMMAND, SYM_GLOBAL_COMMAND_NAME),
        cheat: Rpc::resolve(SYM_CHEAT, SYM_CHEAT_NAME),
    });
    if unsafe { crate::host::hook_vtable_cached(vt, 1200, run_local, run_local_hook as RunLocal as usize) }.is_ok() {
        crate::log("livemods: listening for the server's live mod installs");
    } else {
        crate::log("livemods: ClientRunLocalConsoleCommand_Implementation isn't in the player controller's vtable");
    }
}

unsafe extern "system" fn run_local_hook(pc: *mut c_void, cmd: *const FString, write_to_log: bool) {
    let t = read_fstring(cmd);
    if let Some(rest) = t.strip_prefix("arkmods ") {
        INBOX.lock().unwrap().push((pc as usize, rest.to_string()));
        return;
    }
    let f = FNS.get().expect("hooked only after FNS is set");
    unsafe { (f.run_local)(pc, cmd, write_to_log) };
}

/// Answers the server with `arkmods <text>` through the player controller's own RPC
/// stub (`ServerGlobalCommand`, with `ServerCheat` fallback), returning `(rpc_name, rpc_us, log_us)`
/// so latency-sensitive callers (pings) can separate RPC time from log I/O time.
pub(crate) fn send_cmd_timed(pc: usize, text: &str) -> Option<(&'static str, u64, u64)> {
    let f = FNS.get()?;
    if let Some(why) = text.strip_prefix("failed") {
        crate::diag::event("livemods_failed", why.trim(), "");
    }
    let msg = wide(&format!("arkmods {text}"));
    let arg = FString::borrowed(&msg);
    // Only a controller whose class has the RPC: the stub hands ProcessEvent whatever
    // FindFunction returns, and a menu controller's null crashed ARK (Stage 86).
    let stub_for = |rpc: &Option<Rpc<ServerRpc>>| rpc.as_ref().and_then(|r| r.stub_for(std::ptr::with_exposed_provenance(pc)));
    let (name, stub) = match (stub_for(&f.global_command), stub_for(&f.cheat)) {
        (Some(s), _) => ("ServerGlobalCommand", s),
        (None, Some(s)) => ("ServerCheat", s),
        (None, None) => {
            crate::log(&format!("livemods: not sent '{text}': this controller has no ServerGlobalCommand"));
            return None;
        }
    };
    let t_rpc = Instant::now();
    unsafe { stub(pc as *mut c_void, &arg) };
    let rpc_us = t_rpc.elapsed().as_micros() as u64;
    let t_log = Instant::now();
    crate::log(&format!("livemods: told the server '{text}' via {name} (rpc={rpc_us}us)"));
    let log_us = t_log.elapsed().as_micros() as u64;
    Some((name, rpc_us, log_us))
}

fn answer(pc: usize, text: &str) {
    let _ = send_cmd_timed(pc, text);
}

fn ids(s: &str) -> Vec<u64> {
    s.split(',').filter_map(|x| x.trim().parse().ok()).collect()
}

/// `FModInfo` is 0x30 bytes with the Workshop id at +0 (`ShooterGame.pdb`).
const FMODINFO_SIZE: usize = 0x30;

/// The mods this client has mounted, in load order (`FPackageName::ActiveMods`).
fn mounted_mods() -> Vec<u64> {
    use game_toolkit::ptr::GamePtr;
    let Some(active) = sym(SYM_ACTIVE_MODS).and_then(GamePtr::<u8>::new) else { return Vec::new() };
    // `TArray`: data pointer, then `Num`.
    let num = active.read_at::<i32>(size_of::<usize>()).unwrap_or(0).max(0) as usize;
    let Some(data) = active.read_at::<usize>(0).and_then(GamePtr::<u8>::new) else { return Vec::new() };
    (0..num).filter_map(|i| data.read_at::<u64>(i * FMODINFO_SIZE)).collect()
}

/// `hello v<N> mods=<ids> dir=<folder>`: a fresh payload's greeting, with what it has mounted,
/// so the server sends `get`/`mount` for any mod it runs that this client lacks (a mod added
/// while this client was joining, or whose download died with a hot-swapped payload), and the
/// game folder it runs from (always last: it may hold spaces), so the server can tell a Steam
/// copy from Tiny when a player stays on an old payload (`livemods/src/sync.rs`, Stage 93).
fn hello_text(ver: u64, mods: &[u64], dir: &str) -> String {
    let mods = mods.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    let dir: String = dir.chars().filter(|c| !c.is_control()).map(|c| if c == '\\' { '/' } else { c }).collect();
    let ver = if ver > 0 { format!("v{ver} ") } else { String::new() };
    format!("hello {ver}mods={mods} dir={dir}")
}

/// This client's `hello`, from the running payload version, mounted mods and game folder.
fn hello_now() -> String {
    hello_text(crate::host::payload_version(), &mounted_mods(), &crate::exe_dir().to_string_lossy())
}

/// Server-to-client `arkmods` verbs routed to `crate::map::on_message` when custom map UI is active.
fn is_map_ui_verb(verb: &str) -> bool {
    matches!(
        verb,
        "mapwp"
            | "mapwp_sync"
            | "mapwp_sync_begin"
            | "mapwp_sync_end"
            | "wp_set"
            | "mapwp_del"
            | "wp_del"
            | "mapdraw"
            | "mapdraw_sync"
            | "draw_add"
            | "mapdraw_del"
            | "draw_del"
            | "server_activity"
            | "maptames"
            | "mapheat"
            | "death_wp"
            | "death_wp_clear"
            | "mapbeds"
            | "beds"
            | "bedwake_res"
            | "suicide_res"
            | "maptp_res"
            | "tamesummon_res"
            | "phone_res"
            | "mapplayers"
            | "plist"
            | "mapmeta"
            | "map_policy"
            | "admin"
            | "inspect_data"
            | "inspect_res"
            | "inspect_part"
    )
}

/// Decides whether a freshly loaded hot-swap payload should immediately announce `hello v<N>`
/// and re-arm `SPEAKS` on its first tick: only when it hot-swapped while ALREADY connected to
/// a server (`live_pc.is_some()` on the first tick). If it hot-swapped in the main menu
/// (`live_pc.is_none()`), marks the one-shot flag consumed so a later join to a non-arkmods
/// server won't falsely send `hello` or arm `SPEAKS`.
fn should_announce_hotswap(
    is_hotswap: bool,
    payload_version: u64,
    live_pc: bool,
    announced: &std::sync::atomic::AtomicBool,
) -> bool {
    if !live_pc {
        if is_hotswap {
            announced.store(true, std::sync::atomic::Ordering::Release);
        }
        return false;
    }
    is_hotswap && payload_version > 0 && !announced.swap(true, std::sync::atomic::Ordering::AcqRel)
}

/// Game thread, every tick: runs what the server sent and follows the download.
/// `live_pc` is the current joined player controller; stale pointers from an earlier
/// connection are dropped instead of dereferenced.
pub fn tick(live_pc: Option<*mut c_void>) {
    static HOTSWAP_ANNOUNCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let my_ver = crate::host::payload_version();
    let announce = should_announce_hotswap(
        crate::host::is_hotswap(),
        my_ver,
        live_pc.is_some(),
        &HOTSWAP_ANNOUNCED,
    );
    let reloaded = modsync::builtin_reload::tick(mounted_mods);
    let Some(cur_pc) = live_pc.map(|p| p as usize) else {
        INBOX.lock().unwrap().clear();
        *DOWNLOAD.lock().unwrap() = None;
        crate::hitreg::set_local_pawn(0);
        crate::crafting::set_local_pc(None);
        if std::mem::take(&mut *SPEAKS.lock().unwrap()) != 0 {
            crate::pings::forget();
            crate::map::forget();
            crate::hitreg::forget();
            crate::weapons::forget();
            crate::mod_disable::forget();
            crate::buildfix::forget();
            crate::dino_collision::forget();
            crate::shrink_gate::forget();
            crate::spell_book::forget();
        }
        return;
    };
    crate::hitreg::set_local_pawn(crate::ue::pawn_of(cur_pc as *mut c_void) as usize);
    crate::crafting::set_local_pc(speaks().then_some(cur_pc));
    if announce {
        *SPEAKS.lock().unwrap() = cur_pc;
        answer(cur_pc, &hello_now());
    }
    let inbox = std::mem::take(&mut *INBOX.lock().unwrap());
    for (pc, cmd) in inbox {
        if pc != cur_pc {
            continue;
        }
        let (verb, arg) = cmd.split_once(' ').unwrap_or((&cmd, ""));
        match verb {
            "ping" => {
                *SPEAKS.lock().unwrap() = pc;
                let my_ver = crate::host::payload_version();
                answer(pc, &hello_now());
                if let Ok(wanted) = arg.trim().trim_start_matches('v').parse::<u64>() {
                    if wanted > my_ver {
                        crate::log(&format!("livemods: server wants payload v{wanted} (running v{my_ver}); requesting hot-swap"));
                        crate::self_update::on_server_wants(wanted, my_ver);
                    }
                }
            }
            "payload" => {
                if let Ok(wanted) = arg.trim().trim_start_matches('v').parse::<u64>() {
                    let my_ver = crate::host::payload_version();
                    if wanted > my_ver {
                        crate::log(&format!("livemods: server advertised payload v{wanted} (running v{my_ver}); requesting hot-swap"));
                        crate::self_update::on_server_wants(wanted, my_ver);
                    }
                }
            }
            "pinged" | "unping" | "ping_rates" => crate::pings::on_message(verb, arg),
            "shrink" => crate::shrink_gate::on_message(arg),
            "spellbook" => {
                if crate::spell_book::dino_books_enabled() {
                    crate::spell_book::on_message(arg);
                }
            }
            "weapons" => crate::weapons::on_weapons(arg),
            "reload_refused" => crate::weapons::on_refused(arg),
            v if is_map_ui_verb(v) => {
                if crate::hud::custom_map_ui_enabled() {
                    crate::map::on_message(verb, arg);
                }
            }
            "get" => {
                let mods = ids(arg);
                crate::log(&format!("livemods: server is adding [{arg}]; downloading in the background"));
                crate::diag::event("livemods_get", arg, "");
                crate::hud::activity::push_local(
                    crate::hud::activity::ActivityKind::Mod,
                    crate::hud::activity::ActivityState::Active,
                    30_000,
                    &format!("Downloading mod {}...", arg.trim()),
                );
                // Live adds carry ids only (no advertised hash): presence decides.
                let wanted: Vec<crate::modsync::AdvertisedMod> = mods.iter().map(|&id| crate::modsync::AdvertisedMod::bare(id)).collect();
                match Install::start(mods, wanted) {
                    Ok(i) => *DOWNLOAD.lock().unwrap() = Some((pc, i)),
                    Err(e) => {
                        crate::hud::activity::push_local(
                            crate::hud::activity::ActivityKind::Mod,
                            crate::hud::activity::ActivityState::Warn,
                            6_000,
                            "Mod download failed",
                        );
                        answer(pc, &format!("failed {e}"));
                    }
                }
            }
            "mount" => {
                crate::hud::activity::push_local(
                    crate::hud::activity::ActivityKind::Mod,
                    crate::hud::activity::ActivityState::Active,
                    15_000,
                    "Mounting live mod...",
                );
                let t = Instant::now();
                match mount(&ids(arg)) {
                    Ok(()) => {
                        let ms = t.elapsed().as_secs_f64() * 1000.0;
                        crate::log(&format!("livemods: mounted [{arg}] in {ms:.0} ms"));
                        crate::diag::event("livemods_mounted", arg, &format!("\"ms\":{ms:.1}"));
                        crate::hud::activity::push_local(
                            crate::hud::activity::ActivityKind::Mod,
                            crate::hud::activity::ActivityState::Done,
                            4_000,
                            &format!("Live mod mounted ({ms:.0} ms)"),
                        );
                        answer(pc, &format!("mounted {ms:.1}"));
                    }
                    Err(e) => {
                        crate::log(&format!("livemods: mount failed: {e}"));
                        crate::hud::activity::push_local(
                            crate::hud::activity::ActivityKind::Mod,
                            crate::hud::activity::ActivityState::Warn,
                            6_000,
                            "Live mod mount failed",
                        );
                        answer(pc, &format!("failed mount: {e}"));
                    }
                }
            }
            "mod_disable" => crate::mod_disable::handle_mod_disable(arg),
            "modshown" => modsync::builtin_reload::on_shown(arg),
            "reconnect" => {
                let shown = arg.split('|').next().unwrap_or("");
                crate::log(&format!("livemods: server handover; reconnecting to {shown}"));
                crate::diag::event("livemods_reconnect", shown, "");
                crate::bench::queue_reconnect(arg);
            }
            _ => crate::log(&format!("livemods: unknown server message '{cmd}'")),
        }
    }
    crate::mod_disable::tick_pending_disables();
    while let Some(reply) = crate::mod_disable::pop_reply() {
        answer(cur_pc, &reply);
    }
    let speaks = *SPEAKS.lock().unwrap() == cur_pc;
    if speaks {
        if let Some(line) = reloaded {
            answer(cur_pc, &line);
        }
        raise_client_netspeed(cur_pc);
        crate::pings::tick(cur_pc as *mut c_void, |t| answer(cur_pc, t));
        crate::map::tick_server(|t| answer(cur_pc, t));
        crate::hitreg::tick(|t| answer(cur_pc, t));
        crate::buildfix::tick(cur_pc as *mut c_void);
        if crate::spell_book::dino_books_enabled() {
            crate::spell_book::tick(|t| answer(cur_pc, t));
        }
    }
    crate::dino_collision::tick(cur_pc as *mut c_void, speaks);
    crate::shrink_gate::tick(cur_pc, speaks);
    crate::weapons::tick(cur_pc);
    crate::loadfix::keep_world::tick(cur_pc);
    let mut d = DOWNLOAD.lock().unwrap();
    if let Some((pc, install)) = d.as_mut() {
        if *pc != cur_pc {
            *d = None;
            return;
        }
        match install.poll() {
            Progress::Waiting { .. } => {}
            Progress::Ready { seconds } => {
                crate::log(&format!("livemods: downloaded in {seconds:.1} s"));
                crate::hud::activity::push_local(
                    crate::hud::activity::ActivityKind::Mod,
                    crate::hud::activity::ActivityState::Active,
                    15_000,
                    "Mod ready — waiting for server...",
                );
                answer(*pc, "have");
                *d = None;
            }
            Progress::Failed(why) => {
                crate::hud::activity::push_local(
                    crate::hud::activity::ActivityKind::Mod,
                    crate::hud::activity::ActivityState::Warn,
                    6_000,
                    "Mod download failed",
                );
                answer(*pc, &format!("failed {why}"));
                *d = None;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubsystemKind {
    Composite,
    Steam,
    Unknown,
}

fn classify_subsystem_vtable(
    vtable_entries: &[usize],
    composite_fn: Option<usize>,
    steam_fn: Option<usize>,
) -> SubsystemKind {
    if composite_fn.is_some_and(|f| vtable_entries.contains(&f)) {
        SubsystemKind::Composite
    } else if steam_fn.is_some_and(|f| vtable_entries.contains(&f)) {
        SubsystemKind::Steam
    } else {
        SubsystemKind::Unknown
    }
}

/// Refreshes `FSteamWorkshop`'s in-memory installed-mod table from `Content/Mods/*.mod` on
/// disk so `ConvertIdsToModInfos` immediately sees mods unpacked in-game by `modsync`.
pub(crate) fn refresh_steam_workshop(sub: *mut c_void) {
    if (sub as usize) < 0x10000 {
        return;
    }
    let Some(load_addr) = sym(SYM_LOAD_INSTALLED_MODS) else {
        crate::log("livemods: FSteamWorkshop::LoadInstalledMods symbol missing");
        return;
    };
    let vt = unsafe { *(sub as *const *const usize) };
    if (vt as usize) < 0x10000 {
        return;
    }
    let entries = unsafe { std::slice::from_raw_parts(vt, 64) };
    let workshop = match classify_subsystem_vtable(
        entries,
        sym(SYM_SUBSCRIBE_COMPOSITE),
        sym(SYM_SUBSCRIBE_STEAM),
    ) {
        SubsystemKind::Composite => {
            let steam_sub = unsafe { *((sub as *const u8).add(OFF_COMPOSITE_STEAM) as *const *mut c_void) };
            if (steam_sub as usize) < 0x10000 {
                crate::log("livemods: FSteamEOSCompositeSubsystem::Steam is null");
                return;
            }
            unsafe { *((steam_sub as *const u8).add(OFF_STEAM_WORKSHOP) as *const *mut c_void) }
        }
        SubsystemKind::Steam => {
            unsafe { *((sub as *const u8).add(OFF_STEAM_WORKSHOP) as *const *mut c_void) }
        }
        SubsystemKind::Unknown => {
            crate::log("livemods: unrecognized online subsystem vtable; skipping FSteamWorkshop refresh");
            return;
        }
    };
    if (workshop as usize) < 0x10000 {
        crate::log("livemods: FSteamWorkshop pointer is null");
        return;
    }
    let load_installed: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(load_addr) };
    unsafe { load_installed(workshop) };
    crate::log("livemods: refreshed FSteamWorkshop installed mods from disk");
}

pub(crate) fn mount(wanted: &[u64]) -> Result<(), String> {
    crate::loadfix::invalidate_file_index();
    let need = |n: &str| sym(n).ok_or_else(|| format!("missing {n}"));
    let engine = unsafe { *(need(SYM_GENGINE)? as *const *mut c_void) };
    let active = need(SYM_ACTIVE_MODS)? as *mut TArray;
    let assign: unsafe extern "system" fn(*mut TArray, *const TArray) -> *mut TArray = unsafe { std::mem::transmute(need(SYM_ASSIGN)?) };
    let free_mods: unsafe extern "system" fn(*mut TArray) = unsafe { std::mem::transmute(need(SYM_FREE_MODS)?) };
    let load: unsafe extern "system" fn(*mut c_void, *const TArray, bool) -> bool = unsafe { std::mem::transmute(need(SYM_LOAD_GAME_MODS)?) };
    let post: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(need(SYM_POST_LOADED_MODS)?) };
    let sub = modsync::subsystem().ok_or("no online subsystem")?;
    refresh_steam_workshop(sub);
    let convert: unsafe extern "system" fn(*mut c_void, *const TArray, *mut TArray) =
        unsafe { std::mem::transmute(*(*(sub as *const *const usize)).add(SLOT_CONVERT_IDS)) };
    let ids = TArray { data: wanted.as_ptr() as *mut u8, num: wanted.len() as i32, max: wanted.len() as i32 };
    let mut mods = TArray::empty();
    unsafe { convert(sub, &ids, &mut mods) };
    let got: Vec<u64> = (0..mods.num.max(0) as usize).map(|i| unsafe { *(mods.data.add(i * FMODINFO_SIZE) as *const u64) }).collect();
    let r = if got != wanted {
        Err(format!("Steam lists only [{}] of [{}] as installed", crate::modsync::join(&got), crate::modsync::join(wanted)))
    } else {
        unsafe { assign(active, &mods) };
        let ok = unsafe { load(engine, &mods, false) };
        unsafe { post(engine) };
        if ok { Ok(()) } else { Err("LoadGameMods found no PrimalGameData for a mod".into()) }
    };
    unsafe { free_mods(&mut mods) };
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn hotswap_announces_once_in_server_and_suppresses_after_main_menu_swap() {
        // Mid-server hot-swap: first tick has live_pc=true -> announces once, never twice.
        let flag = AtomicBool::new(false);
        assert!(should_announce_hotswap(true, 7, true, &flag));
        assert!(!should_announce_hotswap(true, 7, true, &flag));

        // Main-menu hot-swap: first tick has live_pc=false -> does not announce later when joining a server.
        let menu_flag = AtomicBool::new(false);
        assert!(!should_announce_hotswap(true, 7, false, &menu_flag));
        assert!(!should_announce_hotswap(true, 7, true, &menu_flag));

        // Cold boot (not a hotswap): never self-announces before server `ping`.
        let boot_flag = AtomicBool::new(false);
        assert!(!should_announce_hotswap(false, 7, true, &boot_flag));
    }

    #[test]
    fn hello_says_version_and_mounted_mods() {
        let steam = r"C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\Binaries\Win64";
        assert_eq!(
            hello_text(1014, &[1404697612, 731604991], steam),
            "hello v1014 mods=1404697612,731604991 dir=C:/Program Files (x86)/Steam/steamapps/common/ARK/ShooterGame/Binaries/Win64"
        );
        assert_eq!(hello_text(0, &[], ""), "hello mods= dir=");
    }

    #[test]
    fn forwards_mapmeta_and_mapplayers_verbs_to_map_ui() {
        for v in [
            "mapmeta",
            "mapplayers",
            "plist",
            "map_policy",
            "mapwp_sync",
            "mapdraw_sync",
            "bedwake_res",
            "suicide_res",
            "maptp_res",
            "tamesummon_res",
            "phone_res",
            "death_wp",
            "death_wp_clear",
            "inspect_res",
            "inspect_part",
        ] {
            assert!(is_map_ui_verb(v), "expected '{v}' to forward to map::on_message");
        }
        assert!(!is_map_ui_verb("ping"));
        assert!(!is_map_ui_verb("unknown_verb"));
    }

    #[test]
    fn classifies_composite_and_steam_subsystems_from_vtable_slots() {
        let vt_comp = [0x1000, 0x2000, 0xDEAD_BEEF, 0x3000];
        let vt_steam = [0x1000, 0xCAFE_BABE, 0x3000];
        let vt_eos = [0x1000, 0x2000, 0x3000];
        assert_eq!(
            classify_subsystem_vtable(&vt_comp, Some(0xDEAD_BEEF), Some(0xCAFE_BABE)),
            SubsystemKind::Composite
        );
        assert_eq!(
            classify_subsystem_vtable(&vt_steam, Some(0xDEAD_BEEF), Some(0xCAFE_BABE)),
            SubsystemKind::Steam
        );
        assert_eq!(
            classify_subsystem_vtable(&vt_eos, Some(0xDEAD_BEEF), Some(0xCAFE_BABE)),
            SubsystemKind::Unknown
        );
    }
}

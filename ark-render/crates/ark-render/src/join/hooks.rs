//! PDB-verified vtable slot hooks (`Browse`, `LoadGameMods`, `LoadMap`, `NotifyControlMessage`)
//! feeding the single [`JoinCoordinator`](super::coordinator::JoinCoordinator).
//!
//! Uses `game_toolkit` (`GamePtr`, `OrigSlot`, `fn_addr`) with zero inline detours, zero raw
//! pointer casts, and zero transmutes.

use core::ffi::c_void;

use ark_contracts::join::{JoinSource, JoinStage, StageSubstate};
use game_toolkit::call::{OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;

use crate::ue::{FString, read_fstring};

// PDB-verified vtable symbols & slots (`ShooterGame.exe`).
const SYM_VT_SHOOTER_ENGINE: &str = "??_7UShooterEngine@@6BUObject@@@";
const SLOT_LOAD_GAME_MODS: usize = 70;
const SLOT_BROWSE: usize = 129;
const SLOT_LOAD_MAP: usize = 130;

const SYM_VT_PENDING_NET_GAME: &str = "??_7UPendingNetGame@@6BFNetworkNotify@@@";
const SLOT_NOTIFY_CONTROL_MESSAGE: usize = 3;

// PDB-verified `FURL` field offsets (`pdbscan client class FURL`).
const FURL_HOST_OFF: usize = 0x10;
const FURL_MAP_OFF: usize = 0x28;
const TARRAY_NUM_OFF: usize = 8;

// UE4 `NMT_*` control message IDs.
const NMT_WELCOME: u8 = 1;
const NMT_CHALLENGE: u8 = 3;
const NMT_MOD_LIST: u8 = 18;

type BrowseFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32;
type LoadGameModsFn = unsafe extern "system" fn(*mut c_void, *const c_void, bool) -> bool;
type LoadMapFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void) -> bool;
type NotifyControlMsgFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u8, *mut c_void);

static ORIG_BROWSE: OrigSlot<BrowseFn> = OrigSlot::new();
static ORIG_LOAD_GAME_MODS: OrigSlot<LoadGameModsFn> = OrigSlot::new();
static ORIG_LOAD_MAP: OrigSlot<LoadMapFn> = OrigSlot::new();
static ORIG_NOTIFY_CTRL_MSG: OrigSlot<NotifyControlMsgFn> = OrigSlot::new();

fn read_furl_host_map(url: *mut c_void) -> (String, String) {
    let Some(gp) = GamePtr::<c_void>::from_ptr(url) else {
        return (String::new(), String::new());
    };
    let host = GamePtr::<FString>::new(gp.addr().saturating_add(FURL_HOST_OFF))
        .map(|s| read_fstring(s.as_ptr()))
        .unwrap_or_default();
    let map = GamePtr::<FString>::new(gp.addr().saturating_add(FURL_MAP_OFF))
        .map(|s| read_fstring(s.as_ptr()))
        .unwrap_or_default();
    (host, map)
}

unsafe extern "system" fn browse_hook(
    this: *mut c_void,
    world_ctx: *mut c_void,
    url: *mut c_void,
    error: *mut c_void,
) -> i32 {
    let (host, map) = read_furl_host_map(url);
    if !host.is_empty() || (!map.is_empty() && !super::coordinator::is_menu_map(&map)) {
        crate::modsync::ready::start_held_media();
    }
    if !host.is_empty() {
        crate::loadfix::set_mem_cache_enabled(true);
        super::on_connecting(&host, JoinSource::InGameBrowser, StageSubstate::ConnectBrowseEntered);
    } else if !map.is_empty() && !super::coordinator::is_menu_map(&map) {
        crate::loadfix::set_mem_cache_enabled(true);
        super::on_load_map(&map);
    }
    let _profile = crate::diag::LoadProfileScope::enter(&format!("browse:{host}"));
    let _scope = crate::focusfix::LoadingScope::enter();
    match ORIG_BROWSE.load() {
        Some(f) => unsafe { f(this, world_ctx, url, error) },
        None => 0,
    }
}

unsafe extern "system" fn load_game_mods_hook(
    this: *mut c_void,
    mods_tarray: *const c_void,
    b_send_net_keep_alive: bool,
) -> bool {
    let fingerprints = unsafe { crate::loadfix::mod_cache::extract_mod_fingerprints(mods_tarray) };
    let (mod_count, mod_ids) = match &fingerprints {
        Some(mods) => (mods.len(), mods.iter().map(|m| m.id).collect::<Vec<u64>>()),
        None => {
            let n = GamePtr::<c_void>::from_ptr(mods_tarray)
                .and_then(|p| p.read_at::<i32>(TARRAY_NUM_OFF))
                .unwrap_or(0)
                .max(0) as usize;
            (n, Vec::new())
        }
    };

    if let Some(ref mods) = fingerprints {
        if unsafe { crate::loadfix::mod_cache::try_skip_same_mods(this, mods) } {
            return true;
        }
        if !mods.is_empty() {
            crate::loadfix::set_mem_cache_enabled(true);
            crate::loadfix::trigger_mod_prewarm(&mod_ids);
        }
    }

    let prev_map = {
        let snap = super::snapshot();
        (snap.stage == JoinStage::LoadMap)
            .then_some(snap.map)
            .flatten()
            .filter(|s| !s.is_empty())
    };

    super::on_load_game_data(mod_count, &mod_ids, crate::modsync::ready::game_media_loaded());
    let _profile = crate::diag::LoadProfileScope::enter("load_game_mods");
    let _scope = crate::focusfix::LoadingScope::enter();
    let ok = match ORIG_LOAD_GAME_MODS.load() {
        Some(f) => unsafe { f(this, mods_tarray, b_send_net_keep_alive) },
        None => false,
    };

    if ok {
        if let Some(mods) = fingerprints.filter(|m| !m.is_empty()) {
            unsafe { crate::loadfix::mod_cache::record_loaded_mods(this, mods) };
        } else {
            crate::loadfix::mod_cache::invalidate();
        }
        if let Some(map) = prev_map {
            super::on_load_map(&map);
        }
    } else {
        crate::loadfix::mod_cache::invalidate();
    }
    ok
}

unsafe extern "system" fn load_map_hook(
    this: *mut c_void,
    world_ctx: *mut c_void,
    url: *mut c_void,
    pending: *mut c_void,
    error: *mut c_void,
) -> bool {
    let (_host, map) = read_furl_host_map(url);
    let real_map = !map.is_empty() && !super::coordinator::is_menu_map(&map);
    if real_map {
        crate::loadfix::set_mem_cache_enabled(true);
        super::on_load_map(&map);
    }
    let _profile = crate::diag::LoadProfileScope::enter(&format!("load_map:{map}"));
    let _scope = crate::focusfix::LoadingScope::enter();
    let orig = ORIG_LOAD_MAP.load();
    let ok = crate::loadfix::keep_world::load_map(real_map, &map, [this, world_ctx, url, pending].map(|p| p as usize), || {
        orig.is_some_and(|f| unsafe { f(this, world_ctx, url, pending, error) })
    });
    if ok && real_map {
        super::on_spawning(&map);
    }
    ok
}

unsafe extern "system" fn notify_control_msg_hook(
    this: *mut c_void,
    conn: *mut c_void,
    msg_type: u8,
    bunch: *mut c_void,
) {
    match msg_type {
        NMT_CHALLENGE => super::on_connect_substate(StageSubstate::ConnectChallenge),
        NMT_WELCOME => super::on_connect_substate(StageSubstate::ConnectWelcome),
        NMT_MOD_LIST => super::on_connect_substate(StageSubstate::ConnectModList),
        _ => {}
    }
    if let Some(f) = ORIG_NOTIFY_CTRL_MSG.load() {
        unsafe { f(this, conn, msg_type, bunch) };
    }
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkjoinoverlay") {
        return;
    }
    let mut hooked = 0usize;
    if let Some(vt) = crate::ue::sym(SYM_VT_SHOOTER_ENGINE) {
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_BROWSE, fn_addr(browse_hook as BrowseFn), ORIG_BROWSE.slot()) }.is_ok() {
            hooked += 1;
        }
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_LOAD_GAME_MODS, fn_addr(load_game_mods_hook as LoadGameModsFn), ORIG_LOAD_GAME_MODS.slot()) }.is_ok() {
            hooked += 1;
        }
        if unsafe { crate::host::hook_vtable_slot(vt, SLOT_LOAD_MAP, fn_addr(load_map_hook as LoadMapFn), ORIG_LOAD_MAP.slot()) }.is_ok() {
            hooked += 1;
        }
    }
    if let Some(vt) = crate::ue::sym(SYM_VT_PENDING_NET_GAME) {
        if unsafe {
            crate::host::hook_vtable_slot(
                vt,
                SLOT_NOTIFY_CONTROL_MESSAGE,
                fn_addr(notify_control_msg_hook as NotifyControlMsgFn),
                ORIG_NOTIFY_CTRL_MSG.slot(),
            )
        }
        .is_ok()
        {
            hooked += 1;
        }
    }
    crate::log(&format!("join/hooks: hooked {hooked}/4 vtable slots"));
}

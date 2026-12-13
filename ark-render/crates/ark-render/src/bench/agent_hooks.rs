//! Agent-channel hooks (Stage 24.1): thin wrappers so `crate::agent` runs requests on the
//! bench game thread through the same Engine/Fields/helpers the bench steps use.
//! Game-thread only. Split out of `bench/mod.rs` so that file stays within its size ceiling.
use super::*;
use ark_contracts::agent::ServerRow;
use core::ffi::c_void;

fn pc_ptr(pc: usize) -> *mut c_void {
    std::ptr::without_provenance_mut(pc)
}

pub(crate) fn agent_engine_ready() -> bool {
    ENGINE.get().is_some()
}

pub(crate) fn agent_any_controller() -> usize {
    ENGINE.get().and_then(|e| any_controller(e)).map_or(0, |p| p as usize)
}

pub(crate) fn agent_controller() -> usize {
    ENGINE.get().and_then(|e| controller(e)).map_or(0, |p| p as usize)
}

pub(crate) fn agent_pawn(pc: usize) -> bool {
    pc != 0 && pawn(pc_ptr(pc))
}

/// (map, net mode, loading, has pawn, has controller) for the agent `State` snapshot.
pub(crate) fn agent_view() -> (String, Option<i32>, bool, bool, bool) {
    match ENGINE.get() {
        Some(e) => {
            let s = observe(e, None);
            (s.map, s.mode, s.loading, s.pawn, s.controller)
        }
        None => (String::new(), None, false, false, false),
    }
}

/// (world location, control rotation) of the joined-game player, for agent `State`.
pub(crate) fn agent_place() -> (Option<[f32; 3]>, Option<[f32; 3]>) {
    let (Some(e), Some(f)) = (ENGINE.get(), fields()) else { return (None, None) };
    let Some(pc) = controller(e) else { return (None, None) };
    let rot = unsafe { *pc.cast::<u8>().byte_add(f.control_rotation).cast::<[f32; 3]>() };
    (place(f, pc), Some(rot))
}

/// Runs a console command on the local controller and returns its captured output.
pub(crate) fn agent_console(cmd: &str) -> String {
    match ENGINE.get().and_then(|e| any_controller(e).map(|pc| (e, pc))) {
        Some((e, pc)) => console(e, pc, cmd),
        None => String::new(),
    }
}

/// Opens the main-menu server browser (the `open-browser` step's click), if the menu is up.
pub(crate) fn agent_open_browser() -> bool {
    const OFF_LIST_SESSIONS_BTN: usize = 0x630;
    let Some(e) = ENGINE.get() else { return false };
    let (Some(get_vc), Some(get_ui), Some(cls_fn), Some(clicked)) = (e.get_viewport_client, e.get_ui_scene, e.ui_main_menu_class, e.ui_main_menu_clicked) else {
        return false;
    };
    unsafe {
        let world = *std::ptr::without_provenance::<*mut c_void>(e.world);
        let vc = if world.is_null() { std::ptr::null_mut() } else { get_vc(world) };
        let cls = cls_fn();
        let menu = if !vc.is_null() && !cls.is_null() {
            let mut ui = get_ui(vc, cls, std::ptr::null_mut());
            if ui.is_null() {
                if let Some(apc) = any_controller(e) {
                    ui = get_ui(vc, cls, apc);
                }
            }
            ui
        } else {
            std::ptr::null_mut()
        };
        if menu.is_null() {
            return false;
        }
        let btn = *menu.cast::<u8>().byte_add(OFF_LIST_SESSIONS_BTN).cast::<*mut c_void>();
        if btn.is_null() {
            return false;
        }
        clicked(menu, btn);
        true
    }
}

/// Rows of the open server browser, or None when it is not open / symbols are missing.
/// Row `address` stays empty: the in-game list widget carries no host:port (the agent
/// `Join` op takes the address from its caller).
pub(crate) fn agent_browser_rows() -> Option<Vec<ServerRow>> {
    const OFF_ENTRY_WIDGETS: usize = 0x928;
    const OFF_GAME_NAME: usize = 0x5b8;
    const OFF_MAP_NAME: usize = 0x5e8;
    const OFF_NUM_PLAYERS: usize = 0x608;
    const OFF_MAX_PLAYERS: usize = 0x60c;
    const OFF_PING: usize = 0x620;
    const OFF_HAS_PW: usize = 0x628;
    let e = ENGINE.get()?;
    let ui = list_sessions_ui(e)?;
    if ui.is_null() {
        return None;
    }
    unsafe {
        let arr = &*ui.cast::<u8>().byte_add(OFF_ENTRY_WIDGETS).cast::<TArray>();
        if arr.data.is_null() || arr.num <= 0 {
            return Some(Vec::new());
        }
        let mut out = Vec::with_capacity(arr.num as usize);
        for i in 0..arr.num as usize {
            let row = (*arr.data.add(i)).cast::<u8>();
            if row.is_null() {
                continue;
            }
            out.push(ServerRow {
                name: read_fstring(&*row.byte_add(OFF_GAME_NAME).cast::<FString>()),
                address: String::new(),
                map: read_fstring(&*row.byte_add(OFF_MAP_NAME).cast::<FString>()),
                players: *row.byte_add(OFF_NUM_PLAYERS).cast::<u32>(),
                max_players: *row.byte_add(OFF_MAX_PLAYERS).cast::<u32>(),
                ping: *row.byte_add(OFF_PING).cast::<u64>() as u32,
                password: *row.byte_add(OFF_HAS_PW) != 0,
            });
        }
        Some(out)
    }
}

/// Whether the open server browser is still querying (its find-sessions flag).
pub(crate) fn agent_browser_searching() -> bool {
    const OFF_B_FIND_SESSIONS: usize = 0x71a;
    match ENGINE.get().and_then(|e| list_sessions_ui(e)) {
        Some(ui) if !ui.is_null() => unsafe { *ui.cast::<u8>().byte_add(OFF_B_FIND_SESSIONS) != 0 },
        _ => false,
    }
}

/// One `spawn` press on the joined controller (creates the character first when missing,
/// as the bench `spawn` step does). Returns (pressed, created_done); timing is the caller's.
pub(crate) fn agent_spawn_press(pc: usize, created_done: bool) -> (bool, bool) {
    let Some(e) = ENGINE.get() else { return (false, created_done) };
    let Some(respawn) = e.respawn else { return (false, created_done) };
    let pc = pc_ptr(pc);
    if pc.is_null() || !has_function(e, pc, e.respawn_name) {
        return (false, created_done);
    }
    let created = create_player_if_missing(e, pc, created_done);
    unsafe { respawn(pc, -1, 0) };
    (true, created_done || created)
}

/// Queues a join through the same IPC path as `ark-join-now.txt` (mods check, Steam ticket,
/// `open <address>` on the game thread). The password travels in memory only, never logged.
pub(crate) fn agent_join(addr: &str, password: &str) {
    accept_ipc_join_line(&format!("{addr}|27015|{password}"), "agent");
}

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

/// The replicated world clock (`World->GameState`: day, time of day, network time), if any.
pub(crate) fn agent_clock() -> Option<ark_contracts::agent::WorldClock> {
    use crate::game::field::{AShooterGameState_DayNumber, AShooterGameState_DayTime, AShooterGameState_NetworkTime, UWorld_GameState};
    use game_toolkit::ptr::GamePtr;
    let e = ENGINE.get()?;
    let world = GamePtr::<u8>::new(e.world)?.read_at::<usize>(0).and_then(GamePtr::<u8>::new)?;
    let gs = world.read_at::<usize>(UWorld_GameState).and_then(GamePtr::<u8>::new)?;
    Some(ark_contracts::agent::WorldClock {
        day: gs.read_at(AShooterGameState_DayNumber)?,
        day_time: gs.read_at(AShooterGameState_DayTime)?,
        network_time: gs.read_at(AShooterGameState_NetworkTime)?,
    })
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

/// Sets the open server browser's session filter to `search_type` (an `EListSessionStatus`
/// code, see `ark_contracts::agent::browser_search_type`), the "Show Password Protected"
/// checkbox to `checked`, and the name-filter box to `search_text`, then starts a fresh
/// search — so the rows that stream in are queried and filtered for that type, and the
/// game's own row filter keeps only servers whose name contains `search_text`. The stock
/// default is Official (0), which ASE shut down. PDB evidence (ShooterGame.pdb):
/// - the type filter lives in the `ShowServersTypeComboBox` at UUI_ListSessions+0x980 with
///   its enum mapping at +0x9f0; `SetSelectedSearchType` selects the combo index whose
///   mapping equals the type.
/// - `ShowProtectedSessionsCheckBox` (+0x950, `UCheckBox`) is read by `DoFindSessions`
///   (checked adds a `SERVERPASSWORD=true` search setting, so passworded servers are
///   queried at all) and again by `AddSessionEntry` per row. For the unofficial types
///   (1, 7) it is strict: checked keeps only passworded rows, unchecked only
///   non-passworded rows (`Tick_Implementation` also mirrors it into
///   `ShowProtectedSessionsCheckBoxPrev` +0xa4b). Other types ignore it.
/// - the name box is `FindSessionTextField` (+0x918, `UEditableTextBox`);
///   `AddSessionEntry` reads its `GetText()` and drops rows whose game name does not
///   contain the text (case-insensitive `FString::Find`).
/// Starting a search is `FindSessions()`, which only sets `bFindSessions` (+0x71a); the
/// widget Tick then cancels any running search and calls `FindSessions_Internal`, which
/// re-reads the combo and checkboxes when it starts.
/// Returns Ok(true) once applied+requested, Ok(false) while the list widget is not up yet
/// (retry next tick), Err when the filter can never be applied (symbol missing, or the
/// widget offers no such type). `checked`/`search_text` are only applied for the
/// unofficial types / when the text box exists.
pub(crate) fn agent_apply_browser_filter(search_type: i32, checked: bool) -> Result<bool, String> {
    const OFF_B_FIND_SESSIONS: usize = 0x71a;
    const OFF_SHOW_PROTECTED_CB: usize = 0x950;
    const OFF_CHECKBOX_SLATE: usize = 0x758; // UCheckBox::MyCheckbox
    // UUI_ListSessions::SetSelectedSearchType(EListSessionStatus::Type) -> bool (PDB-verified).
    type SetSearchTypeFn = unsafe extern "system" fn(*mut c_void, i32) -> bool;
    let Some(e) = ENGINE.get() else { return Ok(false) };
    let Some(set_type_addr) = crate::ue::sym("?SetSelectedSearchType@UUI_ListSessions@@IEAA_NW4Type@EListSessionStatus@@@Z") else {
        return Err("the payload could not resolve SetSelectedSearchType for the server browser filter".into());
    };
    let set_type: SetSearchTypeFn = unsafe { game_toolkit::call::transmute_addr(set_type_addr) };
    let Some(ui) = list_sessions_ui(e) else { return Ok(false) };
    if ui.is_null() {
        return Ok(false);
    }
    // SetSelectedIndex dereferences the combo's Slate widget (UComboBoxString::MyComboBox
    // at +0x608, Options at +0x5f8/`Num` at +0x600); until the list is constructed that is
    // null, so wait a tick instead of calling into an unbuilt widget.
    unsafe {
        let combo = *ui.cast::<u8>().byte_add(0x980).cast::<*mut c_void>();
        if combo.is_null() || (*combo.cast::<u8>().byte_add(0x608).cast::<*mut c_void>()).is_null() || *combo.cast::<u8>().byte_add(0x600).cast::<i32>() <= 0 {
            return Ok(false);
        }
    }
    // The checkbox is only meaningful for the unofficial types; its Slate widget must
    // exist before SetIsChecked (it asserts/dereferences MyCheckbox otherwise).
    let cb: *mut c_void = if search_type == 1 || search_type == 7 {
        let cb = unsafe { *ui.cast::<u8>().byte_add(OFF_SHOW_PROTECTED_CB).cast::<*mut c_void>() };
        if cb.is_null() || unsafe { *cb.cast::<u8>().byte_add(OFF_CHECKBOX_SLATE).cast::<*mut c_void>() }.is_null() {
            return Ok(false);
        }
        cb
    } else {
        std::ptr::null_mut()
    };
    unsafe {
        if !set_type(ui, search_type) {
            return Err(format!("the server browser offers no filter for search type {search_type}"));
        }
        if !cb.is_null() {
            agent_set_checkbox(cb, checked)?;
        }
        // DEAD-END: filling the NAME FILTER box via FText::FromString(FString by value) showed a
        // garbage glyph live (2026-12-13) and filtered every row out; the agent matches names itself.
        // FindSessions(): ask the widget Tick to (re)run the search with the new filter.
        *ui.cast::<u8>().byte_add(OFF_B_FIND_SESSIONS) = 1;
    }
    Ok(true)
}

/// `UCheckBox::SetIsChecked(bool)` (PDB-verified): stores the checked state and updates
/// Slate, firing `OnCheckStateChanged` (bound to `OnCheckBoxChecked`, which starts a
/// search — harmless here, the caller sets `bFindSessions` right after anyway).
fn agent_set_checkbox(cb: *mut c_void, checked: bool) -> Result<(), String> {
    type SetIsCheckedFn = unsafe extern "system" fn(*mut c_void, bool);
    let Some(addr) = crate::ue::sym("?SetIsChecked@UCheckBox@@QEAAX_N@Z") else {
        return Err("the payload could not resolve UCheckBox::SetIsChecked for the server browser".into());
    };
    let f: SetIsCheckedFn = unsafe { game_toolkit::call::transmute_addr(addr) };
    unsafe { f(cb, checked) };
    Ok(())
}


/// Rows of the open server browser, or None when it is not open / symbols are missing.
/// Row `address` is the row's cached `HostAddrWithPort` (joinable host:game-port), falling
/// back to the row's `UniqueId` (the same string for every type except listen servers).
pub(crate) fn agent_browser_rows() -> Option<Vec<ServerRow>> {
    const OFF_ENTRY_WIDGETS: usize = 0x928;
    const OFF_UNIQUE_ID: usize = 0x5a8;
    const OFF_GAME_NAME: usize = 0x5b8;
    const OFF_MAP_NAME: usize = 0x5e8;
    const OFF_NUM_PLAYERS: usize = 0x608;
    const OFF_MAX_PLAYERS: usize = 0x60c;
    const OFF_PING: usize = 0x620;
    const OFF_HAS_PW: usize = 0x628;
    // UDataListEntryButton_ListSession::CachedSessionResult (+0x678) ::HostAddrWithPort (+0x58).
    const OFF_CACHED_HOST_ADDR_PORT: usize = 0x678 + 0x58;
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
            let mut address = read_fstring(&*row.byte_add(OFF_CACHED_HOST_ADDR_PORT).cast::<FString>());
            if address.is_empty() {
                address = read_fstring(&*row.byte_add(OFF_UNIQUE_ID).cast::<FString>());
            }
            out.push(ServerRow {
                name: read_fstring(&*row.byte_add(OFF_GAME_NAME).cast::<FString>()),
                address,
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

/// Address of the open server-browser widget (0 when it is not open): identifies the list
/// a filter was applied to, so a later request on the same list reuses its search.
pub(crate) fn agent_browser_ui() -> usize {
    ENGINE.get().and_then(|e| list_sessions_ui(e)).map_or(0, |ui| ui as usize)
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
pub(crate) fn agent_join(addr: &str, query_port: Option<u16>, password: &str) {
    accept_ipc_join_line(&format!("{}|{password}", agent_join_target(addr, query_port)), "agent");
}

/// The join line (`host:game_port|query_port`) for an agent `Join`. The game connects to the
/// game port only; the query port is for A2S. `host:0` makes modsync read the game port from
/// A2S_INFO. Using the query port as the game port connected to 27015 and timed out at 65 s
/// (2026-12-13, Tiny ark-render.log). With `query_port` the CLI sent the listed game address;
/// without it (older CLIs) `addr` is `host:query_port`.
fn agent_join_target(addr: &str, query_port: Option<u16>) -> String {
    let addr = addr.trim();
    if let Some(q) = query_port.filter(|q| *q != 0) {
        return match addr.rsplit_once(':') {
            Some((host, p)) if p.parse::<u16>().is_ok() => format!("{host}:{p}|{q}"),
            _ => format!("{addr}:0|{q}"),
        };
    }
    match addr.rsplit_once(':') {
        Some((host, q)) if q.parse::<u16>().is_ok_and(|q| q != 0) => format!("{host}:0|{q}"),
        _ => format!("{addr}:0|27015"),
    }
}

#[cfg(test)]
mod join_target_tests {
    use super::agent_join_target as t;

    #[test]
    fn listed_game_port_is_used_and_query_port_stays_for_a2s() {
        assert_eq!(t("play.ark.noisemakerjon.com:7777", Some(27015)), "play.ark.noisemakerjon.com:7777|27015");
        assert_eq!(t("1.2.3.4:0", Some(27019)), "1.2.3.4:0|27019", "unknown game port resolves from A2S");
        assert_eq!(t("host", Some(27020)), "host:0|27020");
    }

    #[test]
    fn old_clients_send_the_query_port_and_the_game_port_resolves_from_a2s() {
        assert_eq!(t("play.ark.noisemakerjon.com:27015", None), "play.ark.noisemakerjon.com:0|27015");
        assert_eq!(t("1.2.3.4:27019", Some(0)), "1.2.3.4:0|27019");
        assert_eq!(t("host", None), "host:0|27015");
    }
}

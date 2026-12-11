//! UUI_ListSessions incremental OnFoundSession, RefreshSlotButtons, row widget pool, and O(N) clear.
use super::*;

// ---------------------------------------------------------------------------
// Engine call wrappers
// ---------------------------------------------------------------------------
pub(super) unsafe fn ui_get_game_session(ui: *mut c_void) -> *mut c_void {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_GET_GAME_SESSION))) };
    unsafe { f(ui) }
}

pub(super) unsafe fn ui_get_world(ui: *mut c_void) -> *mut c_void {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_GET_WORLD))) };
    unsafe { f(ui) }
}

pub(super) unsafe fn ui_get_dlc_search_type(ui: *mut c_void) -> i32 {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_GET_DLC_SEARCH_TYPE))) };
    unsafe { f(ui) }
}

pub(super) unsafe fn ui_set_controls_enabled(ui: *mut c_void, enabled: bool) {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_SET_CONTROLS_ENABLED))) };
    unsafe { f(ui, enabled) }
}

pub(super) unsafe fn ui_set_button_string(btn: *mut c_void, text: &str) {
    if btn.is_null() {
        return;
    }
    // UButton::SetButtonString asserts `Slots.Num() > 0` before indexing `Slots[0]`.
    let slots = unsafe { &*(btn.byte_add(PANEL_SLOTS_OFF) as *const RawTArray) };
    if slots.data.is_null() || slots.num <= 0 {
        return;
    }
    let vt = unsafe { *(btn as *const *const usize) };
    if vt.is_null() {
        return;
    }
    let set_str: unsafe extern "system" fn(*mut c_void, *const FString) =
        unsafe { std::mem::transmute(*(vt.byte_add(BUTTON_VT_SET_STRING))) };
    let fs = unsafe { OwnedUeFString::from_str(text) };
    unsafe { set_str(btn, fs.as_ptr()) };
}

/// Schedules a clean cancel-then-search via `UUI_ListSessions::bFindSessions = true`
/// (exact equivalent of `UUI_ListSessions::FindSessions()`). Unlike calling
/// `FindSessions_Internal` directly, `Tick_Implementation` cancels any active/paused
/// Steam search on frame 1 so `FOnlineSessionSteam::FindSessions` accepts the new search
/// on frame 2 instead of silently ignoring it while `CurrentSessionSearch != null`.
pub(super) unsafe fn ui_request_find_sessions(ui: *mut c_void) {
    if !ui.is_null() {
        unsafe { *(ui.byte_add(UI_B_FIND_SESSIONS) as *mut u8) = 1 };
    }
}

/// Pure-Rust policy for which browser controls must be enabled in a given UI state.
/// Navigation/filter controls (Refresh, Cancel/Back, Session Filter, Password Protected,
/// Hide Full Servers) are NEVER locked out by search or zero-match filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ControlStates {
    pub navigation_enabled: bool,
    pub join_enabled: bool,
    pub favorites_enabled: bool,
    pub join_last_enabled: bool,
    pub refresh_ready: bool,
}

pub(crate) fn compute_control_states(
    row_count: usize,
    has_selection: bool,
    waiting_on_selected: bool,
    last_played_idx: i32,
    search_paused_or_idle: bool,
) -> ControlStates {
    let has_row = row_count > 0 && has_selection;
    ControlStates {
        navigation_enabled: true,
        join_enabled: has_row && !waiting_on_selected,
        favorites_enabled: has_row,
        join_last_enabled: row_count > 0 && last_played_idx >= 0,
        refresh_ready: search_paused_or_idle,
    }
}

/// Bounds how many row widgets `RefreshSlotButtons` materializes in a single frame.
/// - Always builds at least `target` (typically 2 screens).
/// - Always builds through `pinned_dialog_pos` (active password popup or join queue row)
///   so `SelectedIndexForPassword` / `WaitingSessionIndex` never loses its row.
/// - Preserves plain selection up to `target + 2 * screen`, avoiding a multi-second freeze
///   if re-sorting moves the selected row to index 995 off-screen.
pub(crate) fn compute_build_limit(
    filtered_len: usize,
    target: usize,
    screen: usize,
    selected_pos: Option<usize>,
    pinned_dialog_pos: Option<usize>,
) -> usize {
    if filtered_len == 0 {
        return 0;
    }
    let mut want = target.max(screen);
    if let Some(pos) = pinned_dialog_pos {
        want = want.max(pos + 1);
    }
    if let Some(pos) = selected_pos {
        let sel_cap = target.saturating_add(2 * screen.max(1));
        if pos + 1 <= sel_cap {
            want = want.max(pos + 1);
        }
    }
    want.min(filtered_len)
}

/// Returns `true` when clearing the search box after a server-side `name_match` query
/// should kick off a fresh unfiltered Steam search so all servers reappear.
pub(crate) fn should_requery_on_search_change(query_name_filter: &str, new_search_text: &str) -> bool {
    !query_name_filter.trim().is_empty() && new_search_text.trim().is_empty()
}

/// Resolves which built row should be selected after filtering/sorting/recycling.
/// Preserves the previously selected server by `unique_id` when it remains within
/// `0..built_len`; otherwise selects row 0 (or `None` when the list is empty).
pub(crate) fn resolve_selection_after_refresh(
    built_specs: &[RowSpec],
    selected_uid: Option<&str>,
) -> Option<usize> {
    if built_specs.is_empty() {
        return None;
    }
    if let Some(uid) = selected_uid {
        if let Some(pos) = built_specs.iter().position(|spec| spec.unique_id == uid) {
            return Some(pos);
        }
    }
    Some(0)
}

/// Ensures Refresh, Back/Cancel, Session Filter, Password Protected, and Hide Full Servers
/// controls stay enabled & clickable, and flips `RefreshButton` from `"SEARCHING..."` back to
/// `"REFRESH"` whenever `set_refresh_ready` is true so `ClickedButton` accepts clicks on it.
pub(super) unsafe fn enable_navigation_controls(h: &Helpers, ui: *mut c_void, set_refresh_ready: bool) {
    if ui.is_null() {
        return;
    }
    let set_en: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(h.widget_set_enabled) };
    for off in [
        UI_REFRESH_BUTTON,
        UI_CANCEL_BUTTON,
        UI_SHOW_SERVERS_TYPE_CB,
        UI_SHOW_PROTECTED_CB,
        UI_SHOW_AVAILABLE_CB,
    ] {
        let w = unsafe { *(ui.byte_add(off) as *const *mut c_void) };
        if !w.is_null() {
            unsafe { set_en(w, true) };
        }
    }
    if set_refresh_ready {
        let refresh_btn = unsafe { *(ui.byte_add(UI_REFRESH_BUTTON) as *const *mut c_void) };
        unsafe { ui_set_button_string(refresh_btn, "REFRESH") };
    }
}

/// Applies the full [`ControlStates`] decision onto `UUI_ListSessions` widgets.
pub(super) unsafe fn apply_control_states(h: &Helpers, ui: *mut c_void, ctrl: ControlStates) {
    if ui.is_null() {
        return;
    }
    unsafe { ui_set_controls_enabled(ui, ctrl.navigation_enabled) };
    if ctrl.navigation_enabled {
        unsafe { enable_navigation_controls(h, ui, ctrl.refresh_ready) };
    }
    let set_en: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(h.widget_set_enabled) };
    for (off, en) in [
        (UI_JOIN_BUTTON, ctrl.join_enabled),
        (UI_FAVORITES_BUTTON, ctrl.favorites_enabled),
        (UI_JOIN_LAST_PLAYED_BTN, ctrl.join_last_enabled),
    ] {
        let w = unsafe { *(ui.byte_add(off) as *const *mut c_void) };
        if !w.is_null() {
            unsafe { set_en(w, en) };
        }
    }
}

pub(super) unsafe fn ui_clicked_button(ui: *mut c_void, btn: *mut c_void) {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_CLICKED_BUTTON))) };
    unsafe { f(ui, btn) }
}

pub(super) unsafe fn row_set_selected(row: *mut c_void, selected: bool) {
    let vt = unsafe { *(row as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(*(vt.byte_add(ROW_VT_SET_SELECTED))) };
    unsafe { f(row, selected) }
}

pub(super) unsafe fn row_is_selected(row: *mut c_void) -> bool {
    let vt = unsafe { *(row as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> bool =
        unsafe { std::mem::transmute(*(vt.byte_add(ROW_VT_IS_SELECTED))) };
    unsafe { f(row) }
}

pub(super) unsafe fn row_get_button(row: *mut c_void) -> *mut c_void {
    let vt = unsafe { *(row as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(*(vt.byte_add(ROW_VT_GET_BUTTON))) };
    unsafe { f(row) }
}

pub(super) unsafe fn read_editbox_text(h: &Helpers, editbox: *mut c_void) -> String {
    if editbox.is_null() {
        return String::new();
    }
    let get_text: unsafe extern "system" fn(*mut c_void, *mut RawFText) -> *mut RawFText =
        unsafe { std::mem::transmute(h.edittext_get_text) };
    let to_string: unsafe extern "system" fn(*const RawFText) -> *const FString =
        unsafe { std::mem::transmute(h.ftext_to_string) };
    let dtor: unsafe extern "system" fn(*mut RawFText) = unsafe { std::mem::transmute(h.ftext_dtor) };
    let mut ft = std::mem::MaybeUninit::<RawFText>::zeroed();
    let ptr = unsafe { get_text(editbox, ft.as_mut_ptr()) };
    let s = read_fstring(unsafe { to_string(ptr) });
    unsafe { dtor(ft.as_mut_ptr()) };
    s
}

pub(super) unsafe fn read_official_ips(h: &Helpers) -> HashSet<String> {
    let mut set = HashSet::new();
    let oss_get: unsafe extern "system" fn(*const RawFName) -> *mut c_void =
        unsafe { std::mem::transmute(h.oss_get) };
    let name_none = RawFName { index: 0, number: 0 };
    let oss = unsafe { oss_get(&name_none) };
    if oss.is_null() {
        return set;
    }
    let vt = unsafe { *(oss as *const *const usize) };
    if vt.is_null() {
        return set;
    }
    let get_ips: unsafe extern "system" fn(*mut c_void, *mut RawTArray) -> *mut RawTArray =
        unsafe { std::mem::transmute(*(vt.byte_add(OSS_VT_GET_OFFICIAL_IPS))) };
    let dtor: unsafe extern "system" fn(*mut RawTArray) =
        unsafe { std::mem::transmute(h.tarray_fstring_dtor) };
    let mut arr = RawTArray {
        data: std::ptr::null_mut(),
        num: 0,
        max: 0,
    };
    unsafe { get_ips(oss, &mut arr) };
    if !arr.data.is_null() && arr.num > 0 {
        set.reserve(arr.num as usize);
        let base = arr.data as *const FString;
        for i in 0..arr.num as usize {
            set.insert(read_fstring(unsafe { base.add(i) }));
        }
    }
    unsafe { dtor(&mut arr) };
    set
}

pub(super) unsafe fn read_last_joined_name(h: &Helpers, search_type: i32) -> Option<String> {
    if search_type < 0 {
        return None;
    }
    let gengine = unsafe { *(h.gengine as *const *mut c_void) };
    if gengine.is_null() {
        return None;
    }
    let get_gus: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(h.get_game_user_settings) };
    let gus = unsafe { get_gus(gengine) };
    if gus.is_null() {
        return None;
    }
    let arr = unsafe { &*(gus.byte_add(USER_SETTINGS_LAST_JOINED_OFF) as *const RawTArray) };
    if arr.data.is_null() || search_type >= arr.num {
        return None;
    }
    let s = read_fstring(unsafe { (arr.data as *const FString).add(search_type as usize) });
    if s.is_empty() { None } else { Some(s) }
}

// ---------------------------------------------------------------------------
// Fix 3 & 5 helper: O(K) tail trim on `UScrollBox` + `SScrollPanel`
// ---------------------------------------------------------------------------
pub(super) unsafe fn trim_scrollbox_tail(h: &Helpers, ui: *mut c_void, want: usize) {
    let entries = unsafe { &mut *(ui.byte_add(UI_ENTRY_WIDGETS) as *mut RawTArray) };
    let have = entries.num.max(0) as usize;
    if want >= have {
        return;
    }
    let scrollbox = unsafe { *(ui.byte_add(UI_MY_SCROLLBOX) as *const *mut c_void) };
    if !scrollbox.is_null() {
        let slots = unsafe { &mut *(scrollbox.byte_add(PANEL_SLOTS_OFF) as *mut RawTArray) };
        let slots_num = slots.num.max(0) as usize;
        let sscroll = unsafe { *(scrollbox.byte_add(SCROLLBOX_MY_SCROLLBOX_OFF) as *const *mut c_void) };
        let spanel = if !sscroll.is_null() {
            unsafe { *(sscroll.byte_add(SSCROLLBOX_SCROLL_PANEL_OFF) as *const *mut c_void) }
        } else {
            std::ptr::null_mut()
        };
        let fast_ok = if !spanel.is_null() {
            let children = unsafe { &*(spanel.byte_add(SSCROLLPANEL_CHILDREN_OFF) as *const RawTArray) };
            slots_num == have && children.num.max(0) as usize == have
        } else {
            slots_num == have
        };

        if fast_ok {
            // 1. Detach UPanelSlot[want..have] in O(K)
            if !slots.data.is_null() {
                let slot_ptrs = slots.data as *const *mut c_void;
                for i in want..have {
                    let slot = unsafe { *slot_ptrs.add(i) };
                    if !slot.is_null() {
                        let content = unsafe { *(slot.byte_add(PANEL_SLOT_CONTENT_OFF) as *const *mut c_void) };
                        if !content.is_null() {
                            unsafe { *(content.byte_add(WIDGET_SLOT_OFF) as *mut *mut c_void) = std::ptr::null_mut() };
                        }
                        unsafe {
                            *(slot.byte_add(PANEL_SLOT_PARENT_OFF) as *mut *mut c_void) = std::ptr::null_mut();
                            *(slot.byte_add(PANEL_SLOT_CONTENT_OFF) as *mut *mut c_void) = std::ptr::null_mut();
                        }
                    }
                }
                slots.num = want as i32;
            }
            // 2. Destroy SScrollPanel::Children[want..have] in O(K) via DestructAndFreeItems
            if !spanel.is_null() {
                let children = unsafe { &mut *(spanel.byte_add(SSCROLLPANEL_CHILDREN_OFF) as *mut RawTArray) };
                if !children.data.is_null() && (children.num as usize) > want {
                    let trim_n = (children.num as usize - want) as i32;
                    let mut tail_slice = RawTArray {
                        data: unsafe { (children.data as *mut *mut c_void).add(want) }.cast(),
                        num: trim_n,
                        max: trim_n,
                    };
                    let destruct_free: unsafe extern "system" fn(*mut RawTArray) =
                        unsafe { std::mem::transmute(h.scrollslot_destruct_free) };
                    unsafe { destruct_free(&mut tail_slice) };
                    children.num = want as i32;
                }
                // Keep Slate virtualization bounds strictly within [0..want]
                let vis_off = unsafe { &mut *(spanel.byte_add(SSCROLLPANEL_VIS_OFFSET_OFF) as *mut i32) };
                let vis_cnt = unsafe { &mut *(spanel.byte_add(SSCROLLPANEL_VIS_COUNT_OFF) as *mut i32) };
                if want == 0 {
                    *vis_off = 0;
                    *vis_cnt = 0;
                } else {
                    if *vis_off < 0 || (*vis_off as usize) >= want {
                        *vis_off = 0;
                    }
                    let rem = (want as i32 - *vis_off).max(0);
                    if *vis_cnt < 0 || *vis_cnt > rem {
                        *vis_cnt = rem;
                    }
                }
            }
            if !sscroll.is_null() {
                // Whenever the list shrinks (search/filter/clear), reset scroll to top so
                // matching rows are immediately visible and never stranded above the viewport.
                unsafe { *(sscroll.byte_add(SSCROLLBOX_DESIRED_OFFSET_OFF) as *mut f32) = 0.0 };
                let set_off: unsafe extern "system" fn(*mut c_void, f32) =
                    unsafe { std::mem::transmute(h.scrollbox_set_offset) };
                unsafe { set_off(scrollbox, 0.0) };
            }
        } else {
            // Fallback when UPanelWidget::Slots / SScrollPanel::Children diverged from
            // EntryWidgets: clear the ScrollBox and re-attach [0..want] so no orphan/ghost
            // rows remain visible and unclickable.
            let clear_children: unsafe extern "system" fn(*mut c_void) =
                unsafe { std::mem::transmute(h.panel_clear_children) };
            unsafe { clear_children(scrollbox) };
            if want > 0 && !entries.data.is_null() {
                let add_child: unsafe extern "system" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    unsafe { std::mem::transmute(h.panel_add_child) };
                let set_parent: unsafe extern "system" fn(*mut c_void, *mut c_void) =
                    unsafe { std::mem::transmute(h.row_set_parent_scrollbox) };
                let ptrs = entries.data as *const *mut c_void;
                for i in 0..want {
                    let row = unsafe { *ptrs.add(i) };
                    if !row.is_null() {
                        unsafe {
                            add_child(scrollbox, row);
                            set_parent(row, scrollbox);
                        }
                    }
                }
            }
            if !sscroll.is_null() {
                unsafe { *(sscroll.byte_add(SSCROLLBOX_DESIRED_OFFSET_OFF) as *mut f32) = 0.0 };
            }
            let set_off: unsafe extern "system" fn(*mut c_void, f32) =
                unsafe { std::mem::transmute(h.scrollbox_set_offset) };
            unsafe { set_off(scrollbox, 0.0) };
        }
    }
    entries.num = want as i32;
}

// ---------------------------------------------------------------------------
// Row creation and in-place reuse helpers
// ---------------------------------------------------------------------------
pub(super) unsafe fn populate_row_widget(
    h: &Helpers,
    row: *mut c_void,
    raw_sd: *const c_void,
    spec: &RowSpec,
    show_build_col: bool,
    force_update: bool,
) -> bool {
    // Check if an existing reused row already shows the exact same server & display fields.
    if !force_update {
        let same = unsafe {
            *(row.byte_add(ROW_IDENTIFIER) as *const [u8; 16]) == spec.identifier
                && *(row.byte_add(ROW_NUM_PLAYERS) as *const i32) == spec.num_players
                && *(row.byte_add(ROW_MAX_PLAYERS) as *const i32) == spec.max_players
                && *(row.byte_add(ROW_PING) as *const i64) == spec.ping as i64
                && *(row.byte_add(ROW_IS_FAV) as *const u8) == spec.is_fav as u8
                && *(row.byte_add(ROW_HAS_PASSWORD) as *const u8) == spec.has_password as u8
                && *(row.byte_add(ROW_IS_OFFICIAL) as *const u8) == spec.is_official_row as u8
                && *(row.byte_add(ROW_SHOW_BUILD_COL) as *const u8) == show_build_col as u8
                && *(row.byte_add(ROW_CACHED_SESSION + SD_LAST_PLAYED) as *const u8)
                    == spec.is_last_played as u8
                && *(row.byte_add(ROW_CACHED_SESSION + SD_ENTRY_INDEX) as *const i32)
                    == *(raw_sd.byte_add(SD_ENTRY_INDEX) as *const i32)
                && *(row.byte_add(ROW_MOD_ID) as *const u64) == *(raw_sd.byte_add(SD_MOD_ID) as *const u64)
                && *(row.byte_add(ROW_TC_ID) as *const u64) == spec.tc_id
                && *(row.byte_add(ROW_HAS_ACTIVE_MODS) as *const u8)
                    == *(raw_sd.byte_add(SD_HAS_ACTIVE_MODS) as *const u8)
                && *(row.byte_add(ROW_IS_PVE) as *const u8) == *(raw_sd.byte_add(SD_PVE) as *const u8)
                && *(row.byte_add(ROW_BATTLEYE) as *const u8) == *(raw_sd.byte_add(SD_BATTLEYE) as *const u8)
                && *(row.byte_add(ROW_ALLOW_DL_CHARS) as *const u8)
                    == *(raw_sd.byte_add(SD_ALLOW_DL_CHARS) as *const u8)
                && *(row.byte_add(ROW_ALLOW_DL_ITEMS) as *const u8)
                    == *(raw_sd.byte_add(SD_ALLOW_DL_ITEMS) as *const u8)
                && *(row.byte_add(ROW_CACHED_SESSION + SD_QUERY_PORT) as *const i32)
                    == *(raw_sd.byte_add(SD_QUERY_PORT) as *const i32)
                && read_fstring(row.byte_add(ROW_BUILD_ID) as *const FString) == spec.build_str
                && fstring_u16_slice(row.byte_add(ROW_OWNER_NAME) as *const FString)
                    == fstring_u16_slice(raw_sd.byte_add(SD_OWNER_NAME) as *const FString)
                && fstring_u16_slice(row.byte_add(ROW_CACHED_SESSION + SD_HOST_ADDR_PORT) as *const FString)
                    == fstring_u16_slice(raw_sd.byte_add(SD_HOST_ADDR_PORT) as *const FString)
                && read_fstring(row.byte_add(ROW_UNIQUE_ID) as *const FString) == spec.unique_id
                && read_fstring(row.byte_add(ROW_GAME_NAME) as *const FString) == spec.display_name
                && read_fstring(row.byte_add(ROW_MAP_NAME) as *const FString) == spec.map_name
                && read_fstring(row.byte_add(ROW_DAY_TIME) as *const FString) == spec.day_time
        };
        if same {
            return false;
        }
    }

    unsafe {
        write_fstring_str(row.byte_add(ROW_GAME_NAME) as *mut FString, &spec.display_name);
        write_fstring_str(row.byte_add(ROW_BUILD_ID) as *mut FString, &spec.build_str);
        write_fstring_u16(
            row.byte_add(ROW_OWNER_NAME) as *mut FString,
            fstring_u16_slice(raw_sd.byte_add(SD_OWNER_NAME) as *const FString),
        );
        write_fstring_u16(
            row.byte_add(ROW_MAP_NAME) as *mut FString,
            fstring_u16_slice(raw_sd.byte_add(SD_MAP_NAME) as *const FString),
        );
        write_fstring_u16(
            row.byte_add(ROW_DAY_TIME) as *mut FString,
            fstring_u16_slice(raw_sd.byte_add(SD_DAY_TIME) as *const FString),
        );
        write_fstring_str(row.byte_add(ROW_UNIQUE_ID) as *mut FString, &spec.unique_id);

        *(row.byte_add(ROW_HAS_ACTIVE_MODS) as *mut u8) = *(raw_sd.byte_add(SD_HAS_ACTIVE_MODS) as *const u8);
        *(row.byte_add(ROW_NUM_PLAYERS) as *mut i32) = spec.num_players;
        *(row.byte_add(ROW_MAX_PLAYERS) as *mut i32) = spec.max_players;
        *(row.byte_add(ROW_MOD_ID) as *mut u64) = *(raw_sd.byte_add(SD_MOD_ID) as *const u64);
        *(row.byte_add(ROW_TC_ID) as *mut u64) = spec.tc_id;
        *(row.byte_add(ROW_PING) as *mut i64) = spec.ping as i64;
        *(row.byte_add(ROW_HAS_PASSWORD) as *mut u8) = spec.has_password as u8;
        *(row.byte_add(ROW_IS_OFFICIAL) as *mut u8) = spec.is_official_row as u8;
        *(row.byte_add(ROW_IDENTIFIER) as *mut [u8; 16]) = spec.identifier;
        *(row.byte_add(ROW_IS_PVE) as *mut u8) = *(raw_sd.byte_add(SD_PVE) as *const u8);
        *(row.byte_add(ROW_ALLOW_DL_CHARS) as *mut u8) = *(raw_sd.byte_add(SD_ALLOW_DL_CHARS) as *const u8);
        *(row.byte_add(ROW_ALLOW_DL_ITEMS) as *mut u8) = *(raw_sd.byte_add(SD_ALLOW_DL_ITEMS) as *const u8);
        *(row.byte_add(ROW_BATTLEYE) as *mut u8) = *(raw_sd.byte_add(SD_BATTLEYE) as *const u8);
        *(row.byte_add(ROW_IS_FAV) as *mut u8) = spec.is_fav as u8;

        let assign: unsafe extern "system" fn(*mut c_void, *const c_void) -> *mut c_void =
            std::mem::transmute(h.session_data_assign);
        assign(row.byte_add(ROW_CACHED_SESSION), raw_sd);
        *(row.byte_add(ROW_CACHED_SESSION + SD_LAST_PLAYED) as *mut u8) = spec.is_last_played as u8;

        let set_last: unsafe extern "system" fn(*mut c_void, bool) =
            std::mem::transmute(h.row_set_last_joined);
        set_last(row, spec.is_last_played);

        let set_show_build: unsafe extern "system" fn(*mut c_void, bool) =
            std::mem::transmute(h.row_set_show_build);
        set_show_build(row, show_build_col);

        let update_btn: unsafe extern "system" fn(*mut c_void) =
            std::mem::transmute(h.row_update_button);
        update_btn(row);
    }
    true
}

pub(super) unsafe fn create_and_append_row_widget(
    h: &Helpers,
    ui: *mut c_void,
    raw_sd: *const c_void,
    spec: &RowSpec,
    show_build_col: bool,
) -> *mut c_void {
    let tpl_cls = unsafe { *(ui.byte_add(UI_SLOT_TEMPLATE) as *const *mut c_void) };
    let mut use_cls = std::ptr::null_mut();
    if !tpl_cls.is_null() {
        let static_cls: unsafe extern "system" fn() -> *mut c_void =
            unsafe { std::mem::transmute(h.row_static_class) };
        let is_child_of: unsafe extern "system" fn(*mut c_void, *mut c_void) -> bool =
            unsafe { std::mem::transmute(h.ustr_is_child_of) };
        let base_cls = unsafe { static_cls() };
        if !base_cls.is_null() && unsafe { is_child_of(tpl_cls, base_cls) } {
            use_cls = tpl_cls;
        }
    }
    let world = unsafe { ui_get_world(ui) };
    let create_widget: unsafe extern "system" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(h.create_row_widget) };
    let t_create = Instant::now();
    let row = unsafe { create_widget(world, use_cls) };
    if row.is_null() {
        return std::ptr::null_mut();
    }
    let t_add = Instant::now();

    let scrollbox = unsafe { *(ui.byte_add(UI_MY_SCROLLBOX) as *const *mut c_void) };
    if !scrollbox.is_null() {
        let add_child: unsafe extern "system" fn(*mut c_void, *mut c_void) -> *mut c_void =
            unsafe { std::mem::transmute(h.panel_add_child) };
        unsafe { add_child(scrollbox, row) };
        let set_parent: unsafe extern "system" fn(*mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(h.row_set_parent_scrollbox) };
        unsafe { set_parent(row, scrollbox) };
    }

    // Push onto EntryWidgets TArray
    let entries = unsafe { &mut *(ui.byte_add(UI_ENTRY_WIDGETS) as *mut RawTArray) };
    if unsafe { raw_tarray_reserve(entries, entries.num + 1, std::mem::size_of::<*mut c_void>()) } {
        unsafe {
            *(entries.data as *mut *mut c_void).add(entries.num as usize) = row;
            entries.num += 1;
        }
    }

    let t_init = Instant::now();
    let init_me: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(h.row_init_me) };
    unsafe { init_me(row) };

    let t_fill = Instant::now();
    unsafe { populate_row_widget(h, row, raw_sd, spec, show_build_col, true) };
    let t_bind = Instant::now();

    // Bind Button->OnClicked dynamic delegate to &UUI_ListSessions::SlotButtonSelected
    let btn = unsafe { row_get_button(row) };
    if !btn.is_null() {
        let delegate_ptr = unsafe { btn.byte_add(CUSTOM_BTN_ON_CLICKED_OFF) };
        let fn_name = unsafe { OwnedUeFString::from_str("&UUI_ListSessions::SlotButtonSelected") };
        let add_dyn: unsafe extern "system" fn(*mut c_void, *mut c_void, usize, *const FString) =
            unsafe { std::mem::transmute(h.add_dynamic) };
        // Non-null dummy method ptr satisfies __Internal_AddDynamic's assert; binding uses fn_name.
        let method_hint = UI_SLOT_SELECTED_ORIG.load(Ordering::Relaxed).max(1);
        unsafe { add_dyn(delegate_ptr, ui, method_hint, fn_name.as_ptr()) };
    }
    if let Ok(mut s) = STREAM_STATS.try_lock() {
        let end = Instant::now();
        for (i, (a, b)) in [(t_create, t_add), (t_add, t_init), (t_init, t_fill), (t_fill, t_bind), (t_bind, end)]
            .into_iter()
            .enumerate()
        {
            s.row_phase_us[i] += (b - a).as_micros() as u64;
        }
    }
    row
}

/// Reads current filter parameters from `UUI_ListSessions`.
pub(super) unsafe fn gather_filter_context(
    h: &Helpers,
    ui: *mut c_void,
) -> (i32, i32, i32, bool, String, i32, Option<HashSet<String>>, Option<String>) {
    let get_search: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(h.get_search_type) };
    let get_gm: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(h.get_gamemode_type) };
    let get_build: unsafe extern "system" fn() -> u32 =
        unsafe { std::mem::transmute(h.get_build_unique_id) };
    let is_checked: unsafe extern "system" fn(*mut c_void) -> bool =
        unsafe { std::mem::transmute(h.checkbox_is_checked) };

    let search_type = unsafe { get_search(ui) };
    let dlc_type = unsafe { ui_get_dlc_search_type(ui) };
    let gamemode_type = unsafe { get_gm(ui) };
    let cb = unsafe { *(ui.byte_add(UI_SHOW_PROTECTED_CB) as *const *mut c_void) };
    let show_protected = if cb.is_null() { false } else { unsafe { is_checked(cb) } };
    let editbox = unsafe { *(ui.byte_add(UI_FIND_TEXT_FIELD) as *const *mut c_void) };
    let search_text = unsafe { read_editbox_text(h, editbox) };
    let client_build_id = unsafe { get_build() } as i32;
    let official_ips = if search_type == 0 {
        Some(unsafe { read_official_ips(h) })
    } else {
        None
    };
    let last_joined = unsafe { read_last_joined_name(h, search_type) };
    (
        search_type,
        dlc_type,
        gamemode_type,
        show_protected,
        search_text,
        client_build_id,
        official_ips,
        last_joined,
    )
}

pub(super) unsafe fn eval_raw_session(
    raw_sd: *const c_void,
    raw_idx: usize,
    params: &FilterParams<'_>,
) -> Option<RowSpec> {
    let raw_game_name = read_fstring(unsafe { raw_sd.byte_add(SD_GAME_NAME) } as *const FString);
    let map_name = read_fstring(unsafe { raw_sd.byte_add(SD_MAP_NAME) } as *const FString);
    let host_addr = read_fstring(unsafe { raw_sd.byte_add(SD_HOST_ADDR) } as *const FString);
    let host_addr_port = read_fstring(unsafe { raw_sd.byte_add(SD_HOST_ADDR_PORT) } as *const FString);
    let session_id = read_fstring(unsafe { raw_sd.byte_add(SD_SESSION_ID) } as *const FString);
    let is_official_flag = unsafe { *(raw_sd.byte_add(SD_IS_OFFICIAL) as *const u8) } != 0;
    let is_legacy = unsafe { *(raw_sd.byte_add(SD_IS_LEGACY) as *const u8) } != 0;
    let has_password = unsafe { *(raw_sd.byte_add(SD_HAS_PASSWORD) as *const u8) } != 0;
    let is_pve = unsafe { *(raw_sd.byte_add(SD_PVE) as *const u8) } != 0;
    let lobby_build_id = unsafe { *(raw_sd.byte_add(SD_LOBBY_BUILD_ID) as *const i32) };

    let Passed { display_name, build_str, unique_id, is_last_played, is_pinned } = filter_session_fields(
        params,
        &raw_game_name,
        &map_name,
        &host_addr,
        &host_addr_port,
        &session_id,
        is_official_flag,
        is_legacy,
        has_password,
        is_pve,
        lobby_build_id,
    )?;

    let query_port = unsafe { *(raw_sd.byte_add(SD_QUERY_PORT) as *const i32) };
    let is_fav = if params.search_type == 3 {
        true
    } else {
        is_favorite_fast(&host_addr_port, "", query_port)
    };
    let day_time = read_fstring(unsafe { raw_sd.byte_add(SD_DAY_TIME) } as *const FString);
    let num_players = unsafe { *(raw_sd.byte_add(SD_NUM_PLAYERS) as *const i32) };
    let max_players = unsafe { *(raw_sd.byte_add(SD_MAX_PLAYERS) as *const i32) };
    let ping = unsafe { *(raw_sd.byte_add(SD_PING) as *const i32) };
    let tc_id = unsafe { *(raw_sd.byte_add(SD_TC_ID) as *const u64) };
    let identifier = unsafe { *(raw_sd.byte_add(SD_IDENTIFIER) as *const [u8; 16]) };

    Some(RowSpec {
        raw_idx,
        display_name,
        build_str,
        map_name,
        day_time,
        unique_id,
        num_players,
        max_players,
        ping,
        tc_id,
        is_fav,
        is_last_played,
        is_pinned,
        is_official_row: params.search_type == 0,
        has_password,
        identifier,
    })
}

// ---------------------------------------------------------------------------
// Fix 2: O(1) incremental `AShooterGameSession::OnFoundSession`
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_gs_on_found(gs: *mut c_void) {
    let orig_addr = GS_ON_FOUND_ORIG.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    let orig: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig_addr) };
    let t0 = Instant::now();

    if !ENABLED.load(Ordering::Relaxed) || gs.is_null() {
        unsafe { orig(gs) };
        let us = t0.elapsed().as_micros() as u64;
        if let Ok(mut s) = STREAM_STATS.try_lock() {
            s.gs_calls += 1;
            s.gs_total_us += us;
            s.gs_max_us = s.gs_max_us.max(us);
        }
        return;
    }

    let settings = unsafe { *(gs.byte_add(GS_SEARCH_SETTINGS_OFF) as *const *mut c_void) };
    if settings.is_null() {
        unsafe { orig(gs) };
        return;
    }
    let search_results = unsafe { &mut *(settings.byte_add(SEARCH_SETTINGS_RESULTS_OFF) as *mut RawTArray) };
    let orig_data = search_results.data;
    let orig_num = search_results.num;
    let orig_max = search_results.max;

    let (last_settings, last_raw) = GS_RAW_CURSORS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&(gs as usize)).copied()))
        .unwrap_or((0, 0));
    let cur_settings = settings as usize;

    let delta = if orig_num <= 0 || last_raw <= 0 || last_settings != cur_settings || orig_num < last_raw || orig_data.is_null() {
        // Fresh search or reset: let stock parse from 0 cleanly.
        unsafe { orig(gs) };
        if let Ok(mut g) = GS_RAW_CURSORS.lock() {
            g.get_or_insert_with(HashMap::new)
                .insert(gs as usize, (cur_settings, orig_num.max(0)));
        }
        orig_num.max(0) as u64
    } else if orig_num == last_raw {
        // Nothing new added to SearchResults.
        0
    } else {
        // Incremental path: parse ONLY `[last_raw..orig_num]`, deferring UI callback until
        // `ThreadSafeSearchResults` is merged and `EntryIndex` values are shifted by `last_raw`.
        let delta_n = orig_num - last_raw;
        let ts_arr = unsafe { &mut *(gs.byte_add(GS_THREAD_SAFE_RESULTS_OFF) as *mut RawTArray) };
        let cs = unsafe { gs.byte_add(GS_SEARCH_RESULTS_CS_OFF) as *mut CRITICAL_SECTION };

        // Move existing parsed ThreadSafeSearchResults aside under SearchResultsCS and HOLD the
        // recursive Windows CRITICAL_SECTION across orig(gs) + merge so no other thread (e.g.
        // Game Thread reading ThreadSafeSearchResults while Steam async thread parses) can ever
        // observe a partial or empty array.
        unsafe { EnterCriticalSection(cs) };
        let mut saved_ts = *ts_arr;
        *ts_arr = RawTArray {
            data: std::ptr::null_mut(),
            num: 0,
            max: 0,
        };

        // Temporarily slice SearchResults to the newly arrived tail.
        search_results.data = unsafe { orig_data.byte_add(last_raw as usize * SEARCH_RESULT_SIZE) };
        search_results.num = delta_n;
        search_results.max = (orig_max - last_raw).max(delta_n);

        DEFERRED_UI_WIDGET.store(0, Ordering::Release);
        IN_INCREMENTAL_GS_FOUND.store(true, Ordering::Release);
        unsafe { orig(gs) };
        IN_INCREMENTAL_GS_FOUND.store(false, Ordering::Release);

        // Immediately restore SearchResults before anything else touches it.
        search_results.data = orig_data;
        search_results.num = orig_num;
        search_results.max = orig_max;

        // Merge newly parsed delta onto saved_ts (raw 192B move — zero FString copy!).
        let delta_ts = *ts_arr;
        let d_num = delta_ts.num.max(0) as usize;
        if d_num > 0 && !delta_ts.data.is_null() {
            // Adjust each newly parsed entry's EntryIndex (+0x00) back to its true index.
            for i in 0..d_num {
                let entry_idx_ptr =
                    unsafe { delta_ts.data.byte_add(i * SESSION_DATA_SIZE + SD_ENTRY_INDEX) as *mut i32 };
                unsafe { *entry_idx_ptr += last_raw };
            }
            let new_total = saved_ts.num.max(0) + delta_ts.num;
            if unsafe { raw_tarray_reserve(&mut saved_ts, new_total, SESSION_DATA_SIZE) } {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        delta_ts.data as *const u8,
                        saved_ts.data.byte_add(saved_ts.num.max(0) as usize * SESSION_DATA_SIZE) as *mut u8,
                        d_num * SESSION_DATA_SIZE,
                    );
                }
                saved_ts.num = new_total;
            }
        }
        // Free ONLY the temporary outer TArray buffer; element FString ownership moved to saved_ts.
        if !delta_ts.data.is_null() {
            unsafe { fmemory_free(delta_ts.data) };
        }
        *ts_arr = saved_ts;
        unsafe { LeaveCriticalSection(cs) };

        if let Ok(mut g) = GS_RAW_CURSORS.lock() {
            g.get_or_insert_with(HashMap::new)
                .insert(gs as usize, (cur_settings, orig_num));
        }

        // Now run the deferred UI callback against the complete, consistent ThreadSafeSearchResults.
        let ui_ptr = DEFERRED_UI_WIDGET.swap(0, Ordering::AcqRel) as *mut c_void;
        if !ui_ptr.is_null() {
            unsafe { ui_on_found_dispatch(ui_ptr) };
        }
        delta_n as u64
    };

    let us = t0.elapsed().as_micros() as u64;
    if let Ok(mut s) = STREAM_STATS.try_lock() {
        s.gs_calls += 1;
        s.gs_total_us += us;
        s.gs_max_us = s.gs_max_us.max(us);
        s.gs_rows_delta += delta;
    }
    let now_ms = crate::diag::elapsed_ms();
    let prev = LAST_STATS_LOG_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) >= 2000 && LAST_STATS_LOG_MS.swap(now_ms, Ordering::Relaxed) == prev {
        flush_stream_stats("streaming");
    }
}

// ---------------------------------------------------------------------------
// Fix 3: O(N) bulk `UUI_ListSessions::RemoveAllSlots`
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_ui_remove_all(ui: *mut c_void) {
    let t0 = Instant::now();
    let had = if !ui.is_null() {
        unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num.max(0) }
    } else {
        0
    };

    if !ENABLED.load(Ordering::Relaxed) || ui.is_null() {
        let orig = UI_REMOVE_ALL_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig) };
            unsafe { f(ui) };
        }
        log_step("remove_all", t0.elapsed().as_micros() as u64, &format!("rows={had}"));
        return;
    }

    let Some(h) = HELPERS.get() else {
        return;
    };
    unsafe {
        trim_scrollbox_tail(h, ui, 0);
        let ips = ui.byte_add(UI_ENTRY_WIDGET_IPS);
        let empty_set: unsafe extern "system" fn(*mut c_void, i32) =
            std::mem::transmute(h.tset_fstring_empty);
        empty_set(ips, 0);

        *(ui.byte_add(UI_LAST_PLAYED_IDX) as *mut i32) = -1;
        *(ui.byte_add(UI_SELECTED_IDX_FOR_PW) as *mut i32) = -1;
        *(ui.byte_add(UI_WAITING_SESSION_IDX) as *mut i32) = -1;

        let last_btn = *(ui.byte_add(UI_JOIN_LAST_PLAYED_BTN) as *const *mut c_void);
        if !last_btn.is_null() {
            let set_en: unsafe extern "system" fn(*mut c_void, bool) =
                std::mem::transmute(h.widget_set_enabled);
            set_en(last_btn, false);
        }
    }
    if let Ok(mut g) = UI_STATES.lock() {
        if let Some(st) = g.get_or_insert_with(HashMap::new).get_mut(&(ui as usize)) {
            st.consumed_count = 0;
            st.seen_keys.clear();
            st.unbuilt.clear();
            st.target = 0;
            st.grown_at = None;
        }
    }
    log_step("remove_all", t0.elapsed().as_micros() as u64, &format!("rows={had}"));
}

// ---------------------------------------------------------------------------
// Fix 4: O(delta) incremental `UUI_ListSessions::OnFoundSession`
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_ui_on_found(ui: *mut c_void) {
    if ENABLED.load(Ordering::Relaxed) && IN_INCREMENTAL_GS_FOUND.load(Ordering::Acquire) {
        DEFERRED_UI_WIDGET.store(ui as usize, Ordering::Release);
        return;
    }
    if ENABLED.load(Ordering::Relaxed) {
        unsafe { ui_on_found_dispatch(ui) };
    } else {
        unsafe { ui_on_found_impl(ui) };
    }
}

/// Builds row widgets at the end of the list, in order.
pub(super) unsafe fn build_rows(h: &Helpers, ui: *mut c_void, rows: &[(RowSpec, OwnedSession)], show_build_col: bool) {
    let set_en: unsafe extern "system" fn(*mut c_void, bool) = unsafe { std::mem::transmute(h.widget_set_enabled) };
    for (spec, sd) in rows {
        let row = unsafe { create_and_append_row_widget(h, ui, sd.as_ptr(), spec, show_build_col) };
        if !row.is_null() && spec.is_last_played {
            let cur_n = unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num };
            unsafe { *(ui.byte_add(UI_LAST_PLAYED_IDX) as *mut i32) = cur_n - 1 };
            let last_btn = unsafe { *(ui.byte_add(UI_JOIN_LAST_PLAYED_BTN) as *const *mut c_void) };
            if !last_btn.is_null() {
                unsafe { set_en(last_btn, true) };
            }
        }
    }
}

/// Tells the Steam search (fix 10) how many servers the list shows and wants.
pub(super) unsafe fn publish_list_need(ui: *mut c_void, gs: *mut c_void) {
    if ACTIVE_UI.load(Ordering::Relaxed) != ui as usize {
        return;
    }
    let raw = GS_RAW_CURSORS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&(gs as usize)).map(|&(_, n)| n)))
        .unwrap_or(0)
        .max(0) as usize;
    let g = UI_STATES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(st) = g.as_ref().and_then(|m| m.get(&(ui as usize))) {
        LIST_SEEN.store(raw, Ordering::Relaxed);
        LIST_SHOWN.store(st.seen_keys.len(), Ordering::Relaxed);
        LIST_WANT.store(st.target() + st.screen(), Ordering::Relaxed);
    }
}

/// As the player scrolls toward the last built row, builds the next screen of rows.
pub(super) unsafe fn grow_rows(h: &Helpers, ui: *mut c_void) {
    let sb = unsafe { *(ui.byte_add(UI_MY_SCROLLBOX) as *const *mut c_void) };
    if sb.is_null() {
        return;
    }
    let get_off: unsafe extern "system" fn(*mut c_void) -> f32 = unsafe { std::mem::transmute(h.scrollbox_get_offset) };
    let get_max: unsafe extern "system" fn(*mut c_void) -> f32 = unsafe { std::mem::transmute(h.scrollbox_get_max) };
    let content: unsafe extern "system" fn(*mut c_void, *mut [f32; 2]) -> *mut [f32; 2] =
        unsafe { std::mem::transmute(h.scrollbox_content_size) };
    let built = unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num.max(0) } as usize;
    let to_build: Vec<_> = {
        let mut g = UI_STATES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(st) = g.as_mut().and_then(|m| m.get_mut(&(ui as usize))) else {
            return;
        };
        if st.unbuilt.is_empty() {
            return;
        }
        let mut size = [0f32; 2];
        unsafe { content(sb, &mut size) };
        let (content_h, max, off) = (size[1], unsafe { get_max(sb) }, unsafe { get_off(sb) });
        if st.grown_at == Some(content_h) {
            return;
        }
        if max > 0.0 && built > 0 {
            let viewport = content_h - max;
            st.screen_rows = ((viewport * built as f32 / content_h).ceil() as usize).max(1);
            if max - off >= viewport {
                return;
            }
        }
        let n = st.screen().min(st.unbuilt.len());
        st.target = built + n;
        st.grown_at = Some(content_h);
        st.unbuilt.drain(..n).collect()
    };
    let t0 = Instant::now();
    let show_build_col = unsafe { *(ui.byte_add(UI_SHOW_BUILD_COL) as *const u8) } != 0;
    unsafe { build_rows(h, ui, &to_build, show_build_col) };
    let gs = unsafe { ui_get_game_session(ui) };
    unsafe { publish_list_need(ui, gs) };
    log_step("rows_on_scroll", t0.elapsed().as_micros() as u64, &format!("built={} rows={}", to_build.len(), built + to_build.len()));
}

/// Bench `scroll-list`: scrolls the list to its end as a player dragging the scrollbar
/// would, and returns the rows built and the servers listed.
pub(crate) unsafe fn scroll_list_to_end(ui: *mut c_void) -> (usize, usize) {
    let Some(h) = HELPERS.get() else {
        return (0, 0);
    };
    let sb = unsafe { *(ui.byte_add(UI_MY_SCROLLBOX) as *const *mut c_void) };
    if !sb.is_null() {
        let get_max: unsafe extern "system" fn(*mut c_void) -> f32 = unsafe { std::mem::transmute(h.scrollbox_get_max) };
        let set_off: unsafe extern "system" fn(*mut c_void, f32) = unsafe { std::mem::transmute(h.scrollbox_set_offset) };
        unsafe { set_off(sb, get_max(sb)) };
    }
    let built = unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num.max(0) } as usize;
    let listed = UI_STATES
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&(ui as usize)).map(|st| st.seen_keys.len())))
        .unwrap_or(0);
    (built, listed)
}

pub(super) unsafe fn ui_on_found_impl(ui: *mut c_void) {
    let t0 = Instant::now();
    if !ENABLED.load(Ordering::Relaxed) || ui.is_null() {
        let orig = UI_ON_FOUND_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig) };
            unsafe { f(ui) };
        }
        let us = t0.elapsed().as_micros() as u64;
        if let Ok(mut s) = STREAM_STATS.try_lock() {
            s.ui_calls += 1;
            s.ui_total_us += us;
            s.ui_max_us = s.ui_max_us.max(us);
        }
        return;
    }

    let Some(h) = HELPERS.get() else {
        return;
    };
    // If an off-frame website Join / reconnect arrived, immediately cancel the server search
    // so the game thread returns straight to UGameEngine::Tick and executes `open`.
    if crate::bench::has_pending_ipc_join() {
        let cancel: unsafe extern "system" fn(*mut c_void) =
            unsafe { std::mem::transmute(h.ui_cancel_find) };
        unsafe { cancel(ui) };
        log_step("ui_on_found_yield", t0.elapsed().as_micros() as u64, "pending_ipc_join");
        return;
    }
    // If the off-thread Steam favorites snapshot finished after earlier rows were rendered,
    // update only the rows whose favorite star changed (O(N) pure memory check, zero IPC).
    if FAV_STAR_SYNC_NEEDED.swap(false, Ordering::AcqRel) {
        unsafe { sync_existing_row_fav_stars(h, ui) };
    }
    let gs = unsafe { ui_get_game_session(ui) };
    if gs.is_null() {
        return;
    }

    let (search_type, dlc_type, gamemode_type, show_protected, search_text, client_build_id, official_ips, last_joined) =
        unsafe { gather_filter_context(h, ui) };
    SEARCH_HAS_TEXT.store(!search_text.trim().is_empty(), Ordering::Relaxed);
    let show_hidden = SHOW_HIDDEN_SERVERS.load(Ordering::Relaxed);
    let show_build_col = unsafe { *(ui.byte_add(UI_SHOW_BUILD_COL) as *const u8) } != 0;

    let mut start_idx = {
        let mut g = UI_STATES.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(HashMap::new).entry(ui as usize).or_default();
        if st.last_search_type != search_type {
            st.consumed_count = 0;
            st.seen_keys.clear();
            st.unbuilt.clear();
            st.target = 0;
            st.grown_at = None;
            st.last_search_type = search_type;
        }
        st.consumed_count
    };

    let cs = unsafe { gs.byte_add(GS_SEARCH_RESULTS_CS_OFF) as *mut CRITICAL_SECTION };
    let ts_arr = unsafe { gs.byte_add(GS_THREAD_SAFE_RESULTS_OFF) as *const RawTArray };

    let mut to_add: Vec<(RowSpec, OwnedSession)> = Vec::new();
    let total_num: i32;
    let params = FilterParams {
        search_type,
        dlc_type,
        gamemode_type,
        show_protected,
        search_text: &search_text,
        client_build_id,
        show_hidden_servers: show_hidden,
        official_ips: official_ips.as_ref(),
        last_joined_name: last_joined.as_deref(),
        pinned_host: pinned_host(),
    };

    unsafe { EnterCriticalSection(cs) };
    let snap = unsafe { *ts_arr };
    total_num = snap.num.max(0);
    if total_num < start_idx {
        start_idx = 0;
        if let Ok(mut g) = UI_STATES.lock() {
            if let Some(st) = g.get_or_insert_with(HashMap::new).get_mut(&(ui as usize)) {
                st.consumed_count = 0;
                st.seen_keys.clear();
                st.unbuilt.clear();
                st.target = 0;
                st.grown_at = None;
            }
        }
    }
    if !snap.data.is_null() && start_idx < total_num {
        let mut g = UI_STATES.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(HashMap::new).entry(ui as usize).or_default();
        for idx in start_idx as usize..total_num as usize {
            let raw_sd = unsafe { snap.data.byte_add(idx * SESSION_DATA_SIZE) };
            if let Some(spec) = unsafe { eval_raw_session(raw_sd, idx, &params) } {
                if st.seen_keys.insert(spec.unique_id.clone()) {
                    to_add.push((spec, unsafe { OwnedSession::copy_of(h, raw_sd) }));
                }
            }
        }
        st.consumed_count = total_num;
    }
    unsafe { LeaveCriticalSection(cs) };

    let added = to_add.len() as u64;
    let pinned = to_add.iter().filter(|(s, _)| s.is_pinned).count();
    let on_top = to_add.iter().filter(|(s, _)| s.is_pinned || s.is_last_played).count();
    if !to_add.is_empty() {
        // Every listed server counts ("%d Servers"), built or not.
        let ips_set = unsafe { ui.byte_add(UI_ENTRY_WIDGET_IPS) };
        let emplace_ip: unsafe extern "system" fn(*mut c_void, *mut i32, *const FString, *mut bool) -> *mut i32 =
            unsafe { std::mem::transmute(h.tset_fstring_emplace) };
        for (spec, _) in &to_add {
            let key_fs = unsafe { OwnedUeFString::from_str(&spec.unique_id) };
            let mut elem_id = 0i32;
            unsafe { emplace_ip(ips_set, &mut elem_id, key_fs.as_ptr(), std::ptr::null_mut()) };
        }
        let built = unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num.max(0) } as usize;
        let to_build: Vec<_> = {
            let mut g = UI_STATES.lock().unwrap_or_else(|e| e.into_inner());
            let st = g.get_or_insert_with(HashMap::new).entry(ui as usize).or_default();
            st.unbuilt.extend(to_add);
            let n = st.target().saturating_sub(built).min(st.unbuilt.len());
            st.unbuilt.drain(..n).collect()
        };
        unsafe { build_rows(h, ui, &to_build, show_build_col) };
    }
    unsafe { publish_list_need(ui, gs) };

    let us = t0.elapsed().as_micros() as u64;
    // Match stock UUI_ListSessions::OnFoundSession (0x0154ae41): re-enable browser controls
    // as soon as results stream in so Cancel, Session Filter, Password Protected, Hide Full
    // Servers, and Refresh are never left greyed out.
    unsafe {
        ui_set_controls_enabled(ui, true);
        enable_navigation_controls(h, ui, feed_is_paused());
    }
    // Our servers (and the last played) go on top at once: rows are appended in arrival
    // order while streaming, so the first of ours re-sorts the list instead of waiting.
    if on_top > 0 {
        let rows = unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num.max(0) } as usize;
        if rows > 1 || rows != on_top {
            unsafe { hook_ui_refresh_slots(ui) };
        }
        if pinned > 0 {
            note_pinned_listed(rows);
        }
    }

    let refresh_text: unsafe extern "system" fn(*mut c_void) =
        unsafe { std::mem::transmute(h.refresh_searching_text) };
    unsafe { refresh_text(ui) };

    if let Ok(mut s) = STREAM_STATS.try_lock() {
        s.ui_calls += 1;
        s.ui_total_us += us;
        s.ui_max_us = s.ui_max_us.max(us);
        s.ui_rows_added += added;
    }
}

// ---------------------------------------------------------------------------
// Fix 5: Fast widget-reusing `UUI_ListSessions::RefreshSlotButtons`
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_ui_refresh_slots(ui: *mut c_void) {
    let t0 = Instant::now();
    if !ENABLED.load(Ordering::Relaxed) || ui.is_null() {
        let orig = UI_REFRESH_SLOTS_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig) };
            unsafe { f(ui) };
        }
        let rows = if !ui.is_null() {
            unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num }
        } else {
            0
        };
        flush_stream_stats("before_refresh");
        log_step("refresh", t0.elapsed().as_micros() as u64, &format!("rows={rows}"));
        return;
    }

    let Some(h) = HELPERS.get() else {
        return;
    };
    if crate::bench::has_pending_ipc_join() {
        let cancel: unsafe extern "system" fn(*mut c_void) =
            unsafe { std::mem::transmute(h.ui_cancel_find) };
        unsafe { cancel(ui) };
        log_step("refresh_yield", t0.elapsed().as_micros() as u64, "pending_ipc_join");
        return;
    }
    FAV_STAR_SYNC_NEEDED.store(false, Ordering::Relaxed);
    let gs = unsafe { ui_get_game_session(ui) };
    if gs.is_null() {
        return;
    }

    // 1. Capture currently selected row UniqueId, plus password/waiting FGuids so sorting
    //    never silently redirects password submission or join-waiting to a different server.
    let entries_arr = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
    let existing_len = entries_arr.num.max(0) as usize;
    let mut selected_uid: Option<String> = None;
    let mut password_guid: Option<[u8; 16]> = None;
    let mut waiting_guid: Option<[u8; 16]> = None;

    if !entries_arr.data.is_null() && existing_len > 0 {
        let rows = unsafe { std::slice::from_raw_parts(entries_arr.data as *const *mut c_void, existing_len) };
        for &row in rows {
            if !row.is_null() && unsafe { row_is_selected(row) } {
                selected_uid = Some(read_fstring(unsafe { row.byte_add(ROW_UNIQUE_ID) } as *const FString));
                break;
            }
        }
        let pw_idx = unsafe { *(ui.byte_add(UI_SELECTED_IDX_FOR_PW) as *const i32) };
        if pw_idx >= 0 && (pw_idx as usize) < existing_len {
            let r = rows[pw_idx as usize];
            if !r.is_null() {
                password_guid = Some(unsafe { *(r.byte_add(ROW_IDENTIFIER) as *const [u8; 16]) });
            }
        }
        let wait_idx = unsafe { *(ui.byte_add(UI_WAITING_SESSION_IDX) as *const i32) };
        if wait_idx >= 0 && (wait_idx as usize) < existing_len {
            let r = rows[wait_idx as usize];
            if !r.is_null() {
                waiting_guid = Some(unsafe { *(r.byte_add(ROW_IDENTIFIER) as *const [u8; 16]) });
            }
        }
    }

    // 2. Gather filter & sort settings once.
    let (search_type, dlc_type, gamemode_type, show_protected, search_text, client_build_id, official_ips, last_joined) =
        unsafe { gather_filter_context(h, ui) };
    SEARCH_HAS_TEXT.store(!search_text.trim().is_empty(), Ordering::Relaxed);
    let get_sort: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(h.get_sort_type) };
    let sort_type = unsafe { get_sort(ui) };
    let sort_asc = unsafe { *(ui.byte_add(UI_SORT_ASC) as *const u8) } != 0;
    let show_build_col = unsafe { *(ui.byte_add(UI_SHOW_BUILD_COL) as *const u8) } != 0;
    let show_hidden = SHOW_HIDDEN_SERVERS.load(Ordering::Relaxed);

    let params = FilterParams {
        search_type,
        dlc_type,
        gamemode_type,
        show_protected,
        search_text: &search_text,
        client_build_id,
        show_hidden_servers: show_hidden,
        official_ips: official_ips.as_ref(),
        last_joined_name: last_joined.as_deref(),
        pinned_host: pinned_host(),
    };

    // 3. Filter, dedupe, and sort directly from ThreadSafeSearchResults under CS.
    let cs = unsafe { gs.byte_add(GS_SEARCH_RESULTS_CS_OFF) as *mut CRITICAL_SECTION };
    let ts_arr = unsafe { gs.byte_add(GS_THREAD_SAFE_RESULTS_OFF) as *const RawTArray };

    unsafe { EnterCriticalSection(cs) };
    let snap = unsafe { *ts_arr };
    let total_num = snap.num.max(0) as usize;
    let mut filtered: Vec<(RowSpec, OwnedSession)> = Vec::with_capacity(total_num.min(4096));
    let mut seen: HashSet<String> = HashSet::with_capacity(total_num.min(4096));
    if !snap.data.is_null() && total_num > 0 {
        for idx in 0..total_num {
            let raw_sd = unsafe { snap.data.byte_add(idx * SESSION_DATA_SIZE) };
            if let Some(spec) = unsafe { eval_raw_session(raw_sd, idx, &params) } {
                if seen.insert(spec.unique_id.clone()) {
                    filtered.push((spec, unsafe { OwnedSession::copy_of(h, raw_sd) }));
                }
            }
        }
    }
    unsafe { LeaveCriticalSection(cs) };

    filtered.sort_unstable_by(|a, b| compare_rows(&a.0, &b.0, sort_type, sort_asc));

    // 4. Sync EntryWidgetIPs (used by Tick_Implementation for "%d Servers").
    let ips_set = unsafe { ui.byte_add(UI_ENTRY_WIDGET_IPS) };
    let empty_set: unsafe extern "system" fn(*mut c_void, i32) =
        unsafe { std::mem::transmute(h.tset_fstring_empty) };
    let emplace_ip: unsafe extern "system" fn(*mut c_void, *mut i32, *const FString, *mut bool) -> *mut i32 =
        unsafe { std::mem::transmute(h.tset_fstring_emplace) };
    unsafe { empty_set(ips_set, filtered.len() as i32) };
    for (spec, _) in &filtered {
        let key_fs = unsafe { OwnedUeFString::from_str(&spec.unique_id) };
        let mut elem_id = 0i32;
        unsafe { emplace_ip(ips_set, &mut elem_id, key_fs.as_ptr(), std::ptr::null_mut()) };
    }

    // 5. Reset LastPlayedSessionIndex & JoinLastPlayedButton before populating.
    unsafe { *(ui.byte_add(UI_LAST_PLAYED_IDX) as *mut i32) = -1 };
    let set_en: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(h.widget_set_enabled) };
    let last_btn = unsafe { *(ui.byte_add(UI_JOIN_LAST_PLAYED_BTN) as *const *mut c_void) };
    if !last_btn.is_null() {
        unsafe { set_en(last_btn, false) };
    }

    // 6. Build rows down to the target (and any password/waiting row, plus selected row if
    //    within a reasonable window); the rest wait for a scroll. Reuse existing
    //    EntryWidgets[0..min(have, want)] in place; trim tail in O(K).
    let (target, screen) = UI_STATES
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref()
                .and_then(|m| m.get(&(ui as usize)).map(|st| (st.target(), st.screen())))
        })
        .unwrap_or((2 * FIRST_SCREEN_ROWS, FIRST_SCREEN_ROWS));
    let selected_pos = selected_uid.as_deref().and_then(|uid| {
        filtered.iter().position(|(spec, _)| spec.unique_id == uid)
    });
    let pinned_dialog_pos = filtered.iter().rposition(|(spec, _)| {
        password_guid.is_some_and(|g| g == spec.identifier)
            || waiting_guid.is_some_and(|g| g == spec.identifier)
    });
    let build_n = compute_build_limit(filtered.len(), target, screen, selected_pos, pinned_dialog_pos);
    let unbuilt = filtered.split_off(build_n);
    let listed = filtered.len() + unbuilt.len();
    let want = filtered.len();
    let reuse_n = existing_len.min(want);
    let mut updated_rows = 0usize;
    let mut skipped_rows = 0usize;
    let mut created_rows = 0usize;
    let mut new_pw_idx: i32 = -1;
    let mut new_wait_idx: i32 = -1;
    let mut updated_indices: Vec<bool> = vec![false; want];

    {
        for (i, (spec, sd)) in filtered.iter().enumerate() {
            let raw_sd = sd.as_ptr();
            let row = if i < reuse_n {
                let entries_now = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
                let r = unsafe { *(entries_now.data as *const *mut c_void).add(i) };
                if unsafe { populate_row_widget(h, r, raw_sd, spec, show_build_col, false) } {
                    updated_rows += 1;
                    updated_indices[i] = true;
                } else {
                    skipped_rows += 1;
                }
                r
            } else {
                created_rows += 1;
                updated_indices[i] = true;
                unsafe { create_and_append_row_widget(h, ui, raw_sd, spec, show_build_col) }
            };
            if row.is_null() {
                continue;
            }
            if spec.is_last_played {
                unsafe { *(ui.byte_add(UI_LAST_PLAYED_IDX) as *mut i32) = i as i32 };
                if !last_btn.is_null() {
                    unsafe { set_en(last_btn, true) };
                }
            }
            if password_guid.is_some_and(|g| g == spec.identifier) {
                new_pw_idx = i as i32;
            }
            if waiting_guid.is_some_and(|g| g == spec.identifier) {
                new_wait_idx = i as i32;
            }
        }
    }

    if existing_len > want {
        unsafe { trim_scrollbox_tail(h, ui, want) };
    }

    unsafe {
        *(ui.byte_add(UI_SELECTED_IDX_FOR_PW) as *mut i32) = new_pw_idx;
        *(ui.byte_add(UI_WAITING_SESSION_IDX) as *mut i32) = new_wait_idx;
    }

    // 7. Restore selection cleanly and ALWAYS keep navigation/filter controls unlocked
    //    (matching stock RefreshSlotButtons `SetControlsEnabled(true)` at 0x0155b5a2;
    //    only row-action buttons are disabled when 0 rows match).
    let final_entries = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
    let final_len = final_entries.num.max(0) as usize;
    let paused_or_idle = feed_is_paused() || !SEARCHING.load(Ordering::Acquire);
    let last_played_now = unsafe { *(ui.byte_add(UI_LAST_PLAYED_IDX) as *const i32) };
    let waiting_now = unsafe { *(ui.byte_add(UI_WAITING_TO_JOIN) as *const u8) } != 0;
    let built_specs: Vec<RowSpec> = filtered.iter().take(final_len).map(|(s, _)| s.clone()).collect();
    let resolved_sel = resolve_selection_after_refresh(&built_specs, selected_uid.as_deref());

    if let (Some(target_sel), false) = (resolved_sel, final_entries.data.is_null()) {
        let rows = unsafe { std::slice::from_raw_parts(final_entries.data as *const *mut c_void, final_len) };
        for (i, &r) in rows.iter().enumerate() {
            if r.is_null() {
                continue;
            }
            let is_sel = unsafe { row_is_selected(r) };
            let want_sel = i == target_sel;
            let force_reselect = want_sel && updated_indices.get(i).copied().unwrap_or(false);
            if is_sel != want_sel || force_reselect {
                unsafe { row_set_selected(r, want_sel) };
            }
        }
        let ctrl = compute_control_states(
            final_len,
            true,
            waiting_now && target_sel as i32 == new_wait_idx,
            last_played_now,
            paused_or_idle,
        );
        unsafe { apply_control_states(h, ui, ctrl) };
        // Sync Favorites / Join button labels and enabled states with the selected row.
        let sel_row = rows[target_sel];
        if !sel_row.is_null() {
            unsafe { sync_selection_buttons(h, ui, sel_row, target_sel as i32) };
        }
    } else {
        let ctrl = compute_control_states(0, false, false, -1, paused_or_idle);
        unsafe { apply_control_states(h, ui, ctrl) };
    }

    // Update incremental state so subsequent OnFoundSession packets know where we are.
    if let Ok(mut g) = UI_STATES.lock() {
        let st = g.get_or_insert_with(HashMap::new).entry(ui as usize).or_default();
        st.consumed_count = total_num as i32;
        st.seen_keys = seen;
        st.last_search_type = search_type;
        st.target = want.max(2 * st.screen());
        st.unbuilt = unbuilt.into();
        st.grown_at = None;
    }
    unsafe { publish_list_need(ui, gs) };

    let refresh_text: unsafe extern "system" fn(*mut c_void) =
        unsafe { std::mem::transmute(h.refresh_searching_text) };
    unsafe { refresh_text(ui) };

    flush_stream_stats("refresh");
    log_step(
        "refresh",
        t0.elapsed().as_micros() as u64,
        &format!(
            "total={total_num} listed={listed} rows={final_len} reused_skip={skipped_rows} reused_upd={updated_rows} created={created_rows} trimmed={}",
            existing_len.saturating_sub(want)
        ),
    );
}

// ---------------------------------------------------------------------------
// Fix 6: Instant search (`OnTextChanged`) & Password Enter (`OnTextCommitted`)
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_ui_on_text_changed(ui: *mut c_void, text: *const c_void) {
    let t0 = Instant::now();
    if !ENABLED.load(Ordering::Relaxed) || ui.is_null() {
        let orig = UI_ON_TEXT_CHANGED_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *const c_void) =
                unsafe { std::mem::transmute(orig) };
            unsafe { f(ui, text) };
        }
        log_step("search_changed", t0.elapsed().as_micros() as u64, "stock_1s_timer");
        return;
    }
    // `OnTextChanged` is bound to both `FindSessionTextField` and `PasswordTextField`.
    // Only run instant filtering when the search box has keyboard focus; otherwise defer
    // to stock so `PasswordTextField` keeps its `MaxPasswordChars` validation untouched.
    let search_focused = HELPERS.get().is_some_and(|h| {
        let field = unsafe { *(ui.byte_add(UI_FIND_TEXT_FIELD) as *const *mut c_void) };
        if field.is_null() {
            return false;
        }
        let has_focus: unsafe extern "system" fn(*mut c_void) -> bool =
            unsafe { std::mem::transmute(h.widget_has_kb_focus) };
        unsafe { has_focus(field) }
    });
    if !search_focused {
        let orig = UI_ON_TEXT_CHANGED_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *const c_void) =
                unsafe { std::mem::transmute(orig) };
            unsafe { f(ui, text) };
        }
        return;
    }
    if let Some(h) = HELPERS.get() {
        let editbox = unsafe { *(ui.byte_add(UI_FIND_TEXT_FIELD) as *const *mut c_void) };
        let new_text = unsafe { read_editbox_text(h, editbox) };
        SEARCH_HAS_TEXT.store(!new_text.trim().is_empty(), Ordering::Relaxed);
        let prev_query_filter = QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if should_requery_on_search_change(&prev_query_filter, &new_text) {
            QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).clear();
            SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()).clear();
            unsafe { ui_request_find_sessions(ui) };
            log_step("search_changed", t0.elapsed().as_micros() as u64, "cleared_name_match_requery");
            return;
        }
    }
    unsafe { hook_ui_refresh_slots(ui) };
    log_step("search_changed", t0.elapsed().as_micros() as u64, "instant");
}

pub(super) unsafe extern "system" fn hook_ui_on_text_committed(ui: *mut c_void, text: *const c_void, commit_method: i32) {
    let t0 = Instant::now();
    if !ENABLED.load(Ordering::Relaxed) || ui.is_null() {
        let orig = UI_ON_TEXT_COMMITTED_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *const c_void, i32) =
                unsafe { std::mem::transmute(orig) };
            unsafe { f(ui, text, commit_method) };
        }
        log_step("text_committed", t0.elapsed().as_micros() as u64, &format!("method={commit_method}"));
        return;
    }

    // ETextCommit::OnEnter == 1
    if commit_method == 1 {
        if let Some(h) = HELPERS.get() {
            let pw_panel = unsafe { *(ui.byte_add(UI_PASSWORD_PANEL) as *const *mut c_void) };
            let pw_btn = unsafe { *(ui.byte_add(UI_PASSWORD_ACCEPT_BTN) as *const *mut c_void) };
            if !pw_panel.is_null() && !pw_btn.is_null() {
                let is_vis: unsafe extern "system" fn(*mut c_void) -> bool =
                    unsafe { std::mem::transmute(h.widget_is_visible) };
                if unsafe { is_vis(pw_panel) } {
                    unsafe { ui_clicked_button(ui, pw_btn) };
                    log_step("password_enter", t0.elapsed().as_micros() as u64, "submitted");
                    return;
                }
            }
        }
        // Schedule via `bFindSessions = 1` (like `UUI_ListSessions::FindSessions()`) so
        // `Tick_Implementation` cancels any active/paused Steam search FIRST before calling
        // `FindSessions_Internal`, preventing `FOnlineSessionSteam::FindSessions` from silently
        // dropping the search while `CurrentSessionSearch != null`.
        unsafe { ui_request_find_sessions(ui) };
        log_step("search_enter", t0.elapsed().as_micros() as u64, "queued cancel+search by name");
    }
}

// ---------------------------------------------------------------------------
// Fix 7: O(1) `UUI_ListSessions::SlotButtonSelected`
// ---------------------------------------------------------------------------
pub(super) unsafe fn sync_selection_buttons(h: &Helpers, ui: *mut c_void, row: *mut c_void, idx: i32) {
    let set_str: unsafe extern "system" fn(*mut c_void, *const FString) =
        unsafe { std::mem::transmute(h.textblock_set_string) };
    let set_en: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(h.widget_set_enabled) };

    let fav_label = unsafe { *(ui.byte_add(UI_FAV_BTN_LABEL) as *const *mut c_void) };
    if !fav_label.is_null() {
        let is_fav = unsafe { *(row.byte_add(ROW_IS_FAV) as *const u8) } != 0;
        let text_ptr = unsafe { ui.byte_add(if is_fav { UI_UNFAV_LABEL } else { UI_FAV_LABEL }) as *const FString };
        unsafe { set_str(fav_label, text_ptr) };
    }

    let waiting_idx = unsafe { *(ui.byte_add(UI_WAITING_SESSION_IDX) as *const i32) };
    let waiting = unsafe { *(ui.byte_add(UI_WAITING_TO_JOIN) as *const u8) } != 0;
    let join_label = unsafe { *(ui.byte_add(UI_JOIN_LABEL) as *const *mut c_void) };
    let join_btn = unsafe { *(ui.byte_add(UI_JOIN_BUTTON) as *const *mut c_void) };
    let fav_btn = unsafe { *(ui.byte_add(UI_FAVORITES_BUTTON) as *const *mut c_void) };

    if idx == waiting_idx && waiting {
        if !join_label.is_null() {
            unsafe { set_str(join_label, ui.byte_add(UI_WAITING_TEXT) as *const FString) };
        }
        if !join_btn.is_null() {
            unsafe { set_en(join_btn, false) };
        }
    } else {
        if !join_label.is_null() {
            unsafe { set_str(join_label, ui.byte_add(UI_JOIN_TEXT) as *const FString) };
        }
        if !join_btn.is_null() {
            unsafe { set_en(join_btn, true) };
        }
    }
    if !fav_btn.is_null() {
        unsafe { set_en(fav_btn, true) };
    }
}

pub(super) unsafe extern "system" fn hook_ui_slot_selected(ui: *mut c_void, clicked_btn: *mut c_void) {
    let t0 = Instant::now();
    if !ENABLED.load(Ordering::Relaxed) || ui.is_null() {
        let orig = UI_SLOT_SELECTED_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void) =
                unsafe { std::mem::transmute(orig) };
            unsafe { f(ui, clicked_btn) };
        }
        let rows = if !ui.is_null() {
            unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num }
        } else {
            0
        };
        log_step("select_row", t0.elapsed().as_micros() as u64, &format!("rows={rows}"));
        return;
    }

    let Some(h) = HELPERS.get() else {
        return;
    };
    let entries = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
    let len = entries.num.max(0) as usize;
    let mut toggled = 0usize;
    if !entries.data.is_null() && len > 0 {
        let rows = unsafe { std::slice::from_raw_parts(entries.data as *const *mut c_void, len) };
        for (i, &row) in rows.iter().enumerate() {
            if row.is_null() {
                continue;
            }
            if unsafe { row_get_button(row) } == clicked_btn {
                if !unsafe { row_is_selected(row) } {
                    unsafe { row_set_selected(row, true) };
                    toggled += 1;
                }
                unsafe { sync_selection_buttons(h, ui, row, i as i32) };
            } else if unsafe { row_is_selected(row) } {
                unsafe { row_set_selected(row, false) };
                toggled += 1;
            }
        }
    }
    log_step(
        "select_row",
        t0.elapsed().as_micros() as u64,
        &format!("rows={len} toggled={toggled}"),
    );
}

// ---------------------------------------------------------------------------
// Fix 8: O(1) `UUI_ListSessions::GetSessionResultFromData`
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_ui_get_session_result(
    ui: *mut c_void,
    out_sret: *mut c_void,
    data: *mut c_void,
) -> *mut c_void {
    let t0 = Instant::now();
    if !data.is_null() {
        let host = read_fstring(unsafe { data.byte_add(SD_HOST_ADDR_PORT) as *const FString });
        let name = read_fstring(unsafe { data.byte_add(SD_GAME_NAME) as *const FString });
        let target = if !host.is_empty() { host } else { name };
        crate::join_overlay::on_connecting(&target);
    }
    if ENABLED.load(Ordering::Relaxed) && !ui.is_null() && !out_sret.is_null() && !data.is_null() {
        if let Some(h) = HELPERS.get() {
            let gs = unsafe { ui_get_game_session(ui) };
            if !gs.is_null() {
                let get_res: unsafe extern "system" fn(*mut c_void) -> *const RawTArray =
                    unsafe { std::mem::transmute(h.gs_get_results) };
                let results = unsafe { get_res(gs) };
                if !results.is_null() {
                    let arr = unsafe { *results };
                    let idx = unsafe { *(data.byte_add(SD_ENTRY_INDEX) as *const i32) };
                    if idx >= 0 && idx < arr.num && !arr.data.is_null() {
                        let elem = unsafe { arr.data.byte_add(idx as usize * SEARCH_RESULT_SIZE) };
                        let has_info =
                            unsafe { !(*(elem.byte_add(SEARCH_RESULT_SESSION_INFO_OFF) as *const *mut c_void)).is_null() };
                        let owner_a = unsafe { fstring_u16_slice(elem.byte_add(SEARCH_RESULT_OWNER_NAME_OFF) as *const FString) };
                        let owner_b = unsafe { fstring_u16_slice(data.byte_add(SD_OWNER_NAME) as *const FString) };
                        if has_info && owner_a == owner_b {
                            let copy_ctor: unsafe extern "system" fn(*mut c_void, *const c_void) -> *mut c_void =
                                unsafe { std::mem::transmute(h.search_result_copy_ctor) };
                            unsafe { copy_ctor(out_sret, elem) };
                            log_step(
                                "join_lookup",
                                t0.elapsed().as_micros() as u64,
                                &format!("fast_hit idx={idx}/{}", arr.num),
                            );
                            return out_sret;
                        }
                    }
                }
            }
        }
    }
    let orig = UI_GET_SESSION_RESULT_ORIG.load(Ordering::Acquire);
    let res = if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
            unsafe { std::mem::transmute(orig) };
        unsafe { f(ui, out_sret, data) }
    } else {
        out_sret
    };
    log_step("join_lookup", t0.elapsed().as_micros() as u64, "stock_scan");
    res
}

// ---------------------------------------------------------------------------
// Sync favorite stars on existing rows once background Steam favorites load
// ---------------------------------------------------------------------------
pub(super) unsafe fn sync_existing_row_fav_stars(h: &Helpers, ui: *mut c_void) {
    let get_search: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(h.get_search_type) };
    if unsafe { get_search(ui) } == 3 {
        return;
    }
    let entries = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
    let len = entries.num.max(0) as usize;
    if entries.data.is_null() || len == 0 {
        return;
    }
    let update_btn: unsafe extern "system" fn(*mut c_void) =
        unsafe { std::mem::transmute(h.row_update_button) };
    let rows = unsafe { std::slice::from_raw_parts(entries.data as *const *mut c_void, len) };
    for &row in rows {
        if row.is_null() {
            continue;
        }
        let host_port = read_fstring(unsafe { row.byte_add(ROW_CACHED_SESSION + SD_HOST_ADDR_PORT) } as *const FString);
        let qport = unsafe { *(row.byte_add(ROW_CACHED_SESSION + SD_QUERY_PORT) as *const i32) };
        let want_fav = is_favorite_fast(&host_port, "", qport);
        let cur_fav = unsafe { *(row.byte_add(ROW_IS_FAV) as *const u8) } != 0;
        if cur_fav != want_fav {
            unsafe {
                *(row.byte_add(ROW_IS_FAV) as *mut u8) = want_fav as u8;
                update_btn(row);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Lifecycle hooks (`AddToViewport`, `RemoveFromViewport`, `FindSessions_Internal`)
// ---------------------------------------------------------------------------
pub(super) unsafe extern "system" fn hook_ui_add_to_viewport(ui: *mut c_void) {
    let t0 = Instant::now();
    if ENABLED.load(Ordering::Relaxed) {
        trigger_favorites_refresh_async();
    }
    if let Ok(mut g) = UI_STATES.lock() {
        g.get_or_insert_with(HashMap::new).remove(&(ui as usize));
    }
    LIVE_UI.store(ui as usize, Ordering::Release);
    let orig = UI_ADD_TO_VIEWPORT_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig) };
        unsafe { f(ui) };
    }
    log_step("open_browser", t0.elapsed().as_micros() as u64, "");
}

pub(super) unsafe extern "system" fn hook_ui_remove_from_viewport(ui: *mut c_void) {
    let was_searching = SEARCHING.swap(false, Ordering::AcqRel);
    flush_stream_stats("close_browser");
    if was_searching && !ui.is_null() {
        if let Some(h) = HELPERS.get() {
            let gs = unsafe { ui_get_game_session(ui) };
            let refresh_btn = unsafe { *(ui.byte_add(UI_REFRESH_BUTTON) as *const *mut c_void) };
            let searching_txt = unsafe { *(ui.byte_add(UI_SEARCHING_TEXT_BLOCK) as *const *mut c_void) };
            if !gs.is_null() && !refresh_btn.is_null() && !searching_txt.is_null() {
                let cancel: unsafe extern "system" fn(*mut c_void) =
                    unsafe { std::mem::transmute(h.ui_cancel_find) };
                unsafe { cancel(ui) };
            }
        }
    }
    let cur_live = LIVE_UI.load(Ordering::Acquire);
    if cur_live == 0 || cur_live == ui as usize {
        reset_browser_session_state();
    } else if let Ok(mut g) = UI_STATES.lock() {
        if let Some(m) = g.as_mut() {
            m.remove(&(ui as usize));
        }
    }
    let orig = UI_REMOVE_FROM_VIEWPORT_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig) };
        unsafe { f(ui) };
    }
}

pub(super) unsafe extern "system" fn hook_ui_find_sessions(ui: *mut c_void) {
    let t0 = Instant::now();
    flush_stream_stats("new_search");
    if ENABLED.load(Ordering::Relaxed) && crate::bench::has_pending_ipc_join() {
        log_step("find_sessions_skipped", t0.elapsed().as_micros() as u64, "pending_ipc_join");
        return;
    }
    PENDING_UI.store(0, Ordering::Release);
    let pauses = LIST_PAUSES.load(Ordering::Acquire);
    LIST_PAUSES_SORTED.store(pauses, Ordering::Release);
    SEARCH_START_MS.store(crate::diag::elapsed_ms().max(1), Ordering::Release);
    ACTIVE_UI.store(ui as usize, Ordering::Release);
    LIST_SEEN.store(0, Ordering::Relaxed);
    LIST_SHOWN.store(0, Ordering::Relaxed);
    LIST_WANT.store(3 * FIRST_SCREEN_ROWS, Ordering::Relaxed);
    if let (false, Some(h)) = (ui.is_null(), HELPERS.get()) {
        let editbox = unsafe { *(ui.byte_add(UI_FIND_TEXT_FIELD) as *const *mut c_void) };
        let text = unsafe { read_editbox_text(h, editbox) };
        SEARCH_HAS_TEXT.store(!text.trim().is_empty(), Ordering::Relaxed);
        *SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()) = text;
    }
    if !ui.is_null() {
        let gs = unsafe { ui_get_game_session(ui) };
        if !gs.is_null() {
            if let Ok(mut g) = GS_RAW_CURSORS.lock() {
                g.get_or_insert_with(HashMap::new).remove(&(gs as usize));
            }
        }
        if let Ok(mut g) = UI_STATES.lock() {
            g.get_or_insert_with(HashMap::new).insert(ui as usize, UiWidgetState::default());
        }
    }
    let orig = UI_FIND_SESSIONS_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(orig) };
        unsafe { f(ui) };
        SEARCHING.store(true, Ordering::Release);
        // Stock `FindSessions_Internal` calls `SetControlsEnabled(false)` (disabling Cancel,
        // Session Filter, Password Protected, Hide Full Servers, and Refresh). Immediately
        // keep navigation/filter controls clickable even before the first server arrives or
        // on empty tabs (Favorites/LAN/zero-match).
        if let (true, false, Some(h)) = (ENABLED.load(Ordering::Relaxed), ui.is_null(), HELPERS.get()) {
            unsafe { enable_navigation_controls(h, ui, false) };
        }
    }
    log_step("find_sessions", t0.elapsed().as_micros() as u64, "");
}

// ---------------------------------------------------------------------------
// Fix 9: our servers first. The stock search asks Steam's master for every ARK server on
// the internet and they trickle in at ~80/s, capped at the search's MaxSearchResults, so
// our host's servers can arrive minutes in or never. Next to it we ask the master for the
// same filters plus `gameaddr=<our host>`, which answers in about a second, and feed each
// answer to the live task's own `ParseSearchResult`, exactly as its `ServerResponded`
// would: the rows then go through the game's rules query and the normal list path.
// Everything here runs on the online thread (task Tick and Steam's server-list callbacks).
// ---------------------------------------------------------------------------
pub(super) static FS_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_pause_controls_stay_unlocked_for_both_nonempty_and_zero_row_lists() {
        // Post-pause with rows & selection: ALL nav/filter controls + Join + Favorites + Refresh ready.
        let with_rows = compute_control_states(6, true, false, 0, true);
        assert!(with_rows.navigation_enabled);
        assert!(with_rows.join_enabled);
        assert!(with_rows.favorites_enabled);
        assert!(with_rows.join_last_enabled);
        assert!(with_rows.refresh_ready);

        // Zero-match filter/search: ONLY row-action buttons disabled; nav/filter/Refresh MUST remain unlocked!
        let empty = compute_control_states(0, false, false, -1, true);
        assert!(empty.navigation_enabled, "Cancel/Refresh/SessionFilter/Checkboxes must stay unlocked on 0 rows");
        assert!(empty.refresh_ready, "Refresh must remain clickable when paused with 0 rows");
        assert!(!empty.join_enabled);
        assert!(!empty.favorites_enabled);
        assert!(!empty.join_last_enabled);

        // Waiting in queue on selected row: Join disabled, Favorites & nav still unlocked.
        let waiting = compute_control_states(10, true, true, -1, true);
        assert!(waiting.navigation_enabled);
        assert!(!waiting.join_enabled);
        assert!(waiting.favorites_enabled);
        assert!(!waiting.join_last_enabled);

        // Initial active wave before pause: nav controls STILL enabled so user can cancel or switch tabs!
        let streaming = compute_control_states(0, false, false, -1, false);
        assert!(streaming.navigation_enabled);
        assert!(!streaming.refresh_ready);
    }

    #[test]
    fn build_limit_preserves_password_dialog_row_but_prevents_sort_freeze() {
        // Normal list of 500 rows, target 40, selected row moved to index 50 -> builds 51 rows.
        assert_eq!(compute_build_limit(500, 40, 20, Some(50), None), 51);
        // Re-sorting moved selected row way off-screen to index 495 -> caps at target (40), no 1.5s freeze!
        assert_eq!(compute_build_limit(500, 40, 20, Some(495), None), 40);
        // Active password popup or join queue row at index 495 -> MUST build through 496 so index stays valid!
        assert_eq!(compute_build_limit(500, 40, 20, Some(495), Some(495)), 496);
        // Empty list -> 0.
        assert_eq!(compute_build_limit(0, 40, 20, None, None), 0);
    }

    #[test]
    fn clearing_search_after_name_match_triggers_full_requery_only_when_needed() {
        // After Enter narrowed Steam query to "noisemaker", clearing the box must requery full list.
        assert!(should_requery_on_search_change("noisemaker", ""));
        assert!(should_requery_on_search_change("noisemaker", "   "));
        // Editing within a narrowed search does NOT spam new Steam queries on each keystroke.
        assert!(!should_requery_on_search_change("noisemaker", "noise"));
        // Normal unfiltered search: clearing box is pure local filter (zero network).
        assert!(!should_requery_on_search_change("", ""));
        assert!(!should_requery_on_search_change("", "ragnarok"));
    }

    #[test]
    fn recycled_row_selection_follows_server_across_sort_and_search_clear() {
        let mk = |idx: usize, name: &str, players: i32, pinned: bool| RowSpec {
            raw_idx: idx,
            display_name: name.to_string(),
            build_str: "361.8".to_string(),
            map_name: "TheIsland".to_string(),
            day_time: "10".to_string(),
            unique_id: format!("77.216.152.253:{}", 7777 + idx * 2),
            num_players: players,
            max_players: 70,
            ping: 25,
            tc_id: 0,
            is_fav: false,
            is_last_played: false,
            is_pinned: pinned,
            is_official_row: false,
            has_password: true,
            identifier: [idx as u8; 16],
        };
        let mut rows = vec![
            mk(0, "Alpha", 2, false),
            mk(1, "Noisemakerjon - Ragnarok", 5, true),
            mk(2, "Zulu", 20, false),
        ];
        // Sort by players descending (sort_type=1, asc=true): pinned stays first, then Zulu (20), Alpha (2).
        rows.sort_unstable_by(|a, b| compare_rows(a, b, 1, true));
        assert_eq!(rows[0].display_name, "Noisemakerjon - Ragnarok");
        assert_eq!(rows[1].display_name, "Zulu");
        assert_eq!(rows[2].display_name, "Alpha");

        // User had "Zulu" selected before sort; recycled row selection follows "Zulu" to index 1.
        let zulu_uid = rows[1].unique_id.clone();
        assert_eq!(resolve_selection_after_refresh(&rows, Some(&zulu_uid)), Some(1));

        // Reverse sort (sort_type=1, asc=false): pinned still first, then Alpha (2), Zulu (20).
        rows.sort_unstable_by(|a, b| compare_rows(a, b, 1, false));
        assert_eq!(resolve_selection_after_refresh(&rows, Some(&zulu_uid)), Some(2));

        // Filtering out "Zulu" falls back cleanly to index 0 (never out of bounds).
        let filtered_out: Vec<RowSpec> = rows.iter().filter(|r| r.display_name.contains("Noisemaker")).cloned().collect();
        assert_eq!(resolve_selection_after_refresh(&filtered_out, Some(&zulu_uid)), Some(0));

        // Zero-match filter returns None.
        assert_eq!(resolve_selection_after_refresh(&[], Some(&zulu_uid)), None);
    }

    #[test]
    fn close_browser_resets_all_session_statics_cleanly_for_reopen() {
        // Pollute every browser static as if a paused search + search filter + UI state were active.
        ACTIVE_UI.store(0x1234, Ordering::Relaxed);
        LIVE_UI.store(0x1234, Ordering::Relaxed);
        PENDING_UI.store(0x1234, Ordering::Relaxed);
        DEFERRED_UI_WIDGET.store(0x1234, Ordering::Relaxed);
        IN_INCREMENTAL_GS_FOUND.store(true, Ordering::Relaxed);
        SEARCHING.store(true, Ordering::Relaxed);
        SEARCH_START_MS.store(999, Ordering::Relaxed);
        SEARCH_QUERY_MS.store(888, Ordering::Relaxed);
        SEARCH_HAS_TEXT.store(true, Ordering::Relaxed);
        LIST_SEEN.store(250, Ordering::Relaxed);
        LIST_SHOWN.store(12, Ordering::Relaxed);
        LIST_WANT.store(200, Ordering::Relaxed);
        LIST_PAUSES.fetch_add(1, Ordering::AcqRel);
        *SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()) = "noisemaker".to_string();
        *QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()) = "noisemaker".to_string();
        PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(0xDEAD);
        *FEED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Feed {
            task: 0xBEEF,
            paused: true,
            ..Feed::default()
        });
        UI_STATES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(0x1234, UiWidgetState::default());
        GS_RAW_CURSORS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(0x5678, (0x9999, 42));

        assert!(feed_is_paused());

        reset_browser_session_state();

        assert_eq!(ACTIVE_UI.load(Ordering::Acquire), 0);
        assert_eq!(LIVE_UI.load(Ordering::Acquire), 0);
        assert_eq!(PENDING_UI.load(Ordering::Acquire), 0);
        assert_eq!(DEFERRED_UI_WIDGET.load(Ordering::Acquire), 0);
        assert!(!IN_INCREMENTAL_GS_FOUND.load(Ordering::Acquire));
        assert!(!SEARCHING.load(Ordering::Acquire));
        assert_eq!(SEARCH_START_MS.load(Ordering::Acquire), 0);
        assert_eq!(SEARCH_QUERY_MS.load(Ordering::Acquire), 0);
        assert!(!SEARCH_HAS_TEXT.load(Ordering::Acquire));
        assert_eq!(LIST_SEEN.load(Ordering::Acquire), 0);
        assert_eq!(LIST_SHOWN.load(Ordering::Acquire), 0);
        assert_eq!(LIST_WANT.load(Ordering::Acquire), 3 * FIRST_SCREEN_ROWS);
        assert_eq!(
            LIST_PAUSES.load(Ordering::Acquire),
            LIST_PAUSES_SORTED.load(Ordering::Acquire)
        );
        assert!(SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        assert!(QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        assert!(PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        assert!(!feed_is_paused());
        assert!(FEED.lock().unwrap_or_else(|e| e.into_inner()).is_none());
        assert!(UI_STATES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|m| m.is_empty()));
        assert!(GS_RAW_CURSORS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|m| m.is_empty()));
    }
}

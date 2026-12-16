//! Server browser hook installer, PDB constants, shared UI state, and lifecycle coordinator.
mod alloc;
mod favorites;
mod filter;
mod rows;
mod steam_feed;

pub(crate) use favorites::on_game_tick;
pub(crate) use rows::scroll_list_to_end;
use alloc::*;
use favorites::*;
use filter::*;
use rows::*;
use steam_feed::*;


use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows_sys::Win32::System::Threading::{EnterCriticalSection, LeaveCriticalSection, CRITICAL_SECTION};

use crate::ue::{FString, OwnedFString, read_fstring};

// ---------------------------------------------------------------------------
// PDB-verified symbols and Windows x64 prologues (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_GS_ON_FOUND: &str = "?OnFoundSession@AShooterGameSession@@IEAAXXZ";
pub const SYM_UI_FIND_SESSIONS: &str = "?FindSessions_Internal@UUI_ListSessions@@IEAAXXZ";
pub const SYM_UI_ON_FOUND: &str = "?OnFoundSession@UUI_ListSessions@@IEAAXXZ";
pub const SYM_UI_REFRESH_SLOTS: &str = "?RefreshSlotButtons@UUI_ListSessions@@QEAAXXZ";
pub const SYM_UI_REMOVE_ALL: &str = "?RemoveAllSlots@UUI_ListSessions@@IEAAXXZ";
pub const SYM_UI_ON_TEXT_CHANGED: &str = "?OnTextChanged@UUI_ListSessions@@QEAAXAEBVFText@@@Z";
pub const SYM_UI_ON_TEXT_COMMITTED: &str =
    "?OnTextCommitted@UUI_ListSessions@@QEAAXAEBVFText@@W4Type@ETextCommit@@@Z";
pub const SYM_UI_GET_SESSION_RESULT: &str =
    "?GetSessionResultFromData@UUI_ListSessions@@IEAA?AVFOnlineSessionSearchResult@@AEAUFShooterSessionData@@@Z";

pub const SYM_VT_LIST_SESSIONS: &str = "??_7UUI_ListSessions@@6B@";
pub const SYM_VT_CLUSTER_LIST_SESSIONS: &str = "??_7UUI_ClusterServersListSessions@@6B@";
pub const SYM_UI_ADD_TO_VIEWPORT: &str = "?AddToViewport@UUI_ListSessions@@UEAAXXZ";
pub const SYM_UI_REMOVE_FROM_VIEWPORT: &str = "?RemoveFromViewport@UUI_ListSessions@@UEAAXXZ";
pub const SYM_UI_SLOT_SELECTED: &str = "?SlotButtonSelected@UUI_ListSessions@@UEAAXPEAVUWidget@@@Z";

pub const SYM_VT_ONLINE_SESSION_STEAM: &str = "??_7FOnlineSessionSteam@@6B@";
pub const SYM_STEAM_ADD_FAV: &str = "?AddToFavoritesList@FOnlineSessionSteam@@UEAAXVFString@@0H@Z";
pub const SYM_STEAM_REM_FAV: &str = "?RemoveFromFavoritesList@FOnlineSessionSteam@@UEAAXVFString@@0H@Z";
pub const SYM_STEAM_IS_FAV: &str = "?IsFavoriteServer@FOnlineSessionSteam@@UEAA_NVFString@@0H@Z";
pub const SYM_IMP_STEAM_MATCHMAKING: &str = "__imp_SteamMatchmaking";

// Helper functions resolved from ShooterGame.pdb
pub const SYM_REFRESH_SEARCHING_TEXT: &str = "?RefreshSearchingTextBlock@UUI_ListSessions@@IEAAXXZ";
pub const SYM_UI_CANCEL_FIND: &str = "?CancelFindSessions@UUI_ListSessions@@IEAAXXZ";
pub const SYM_GET_SEARCH_TYPE: &str =
    "?GetSelectedSearchType@UUI_ListSessions@@IEAA?AW4Type@EListSessionStatus@@XZ";
pub const SYM_GET_SORT_TYPE: &str =
    "?GetSelectedSortType@UUI_ListSessions@@IEAA?AW4Type@EListSessionSort@@XZ";
pub const SYM_GET_GAMEMODE_TYPE: &str =
    "?GetSelectedGameModeType@UUI_ListSessions@@IEAA?AW4Type@EListSessionPVE@@XZ";
pub const SYM_GS_GET_RESULTS: &str =
    "?GetSearchResults@AShooterGameSession@@QEBAAEBV?$TArray@VFOnlineSessionSearchResult@@V?$TSizedDefaultAllocator@$0CA@@@@@XZ";
pub const SYM_SEARCH_RESULT_COPY_CTOR: &str = "??0FOnlineSessionSearchResult@@QEAA@AEBV0@@Z";
pub const SYM_GET_BUILD_UNIQUE_ID: &str = "?GetBuildUniqueId@@YAIXZ";
pub const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
pub const SYM_GET_GAME_USER_SETTINGS: &str = "?GetGameUserSettings@UEngine@@QEAAPEAVUGameUserSettings@@XZ";
pub const SYM_ONLINE_SUBSYSTEM_GET: &str = "?Get@IOnlineSubsystem@@SAPEAV1@AEBVFName@@@Z";
pub const SYM_TARRAY_FSTRING_DTOR: &str =
    "??1?$TArray@VFString@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAA@XZ";
pub const SYM_WIDGET_SET_ENABLED: &str = "?SetIsEnabled@UWidget@@QEAAX_N@Z";
pub const SYM_WIDGET_IS_VISIBLE: &str = "?IsVisible@UWidget@@QEAA_NXZ";
pub const SYM_WIDGET_HAS_KB_FOCUS: &str = "?HasKeyboardFocus@UWidget@@QEBA_NXZ";
pub const SYM_CHECKBOX_IS_CHECKED: &str = "?IsChecked@UCheckBox@@QEBA_NXZ";
pub const SYM_EDITTEXT_GET_TEXT: &str = "?GetText@UEditableTextBox@@QEBA?AVFText@@XZ";
pub const SYM_FTEXT_TO_STRING: &str = "?ToString@FText@@QEBAAEBVFString@@XZ";
pub const SYM_FTEXT_DTOR: &str = "??1FText@@QEAA@XZ";
pub const SYM_TEXTBLOCK_SET_STRING: &str = "?SetString@UTextBlock@@QEAAXAEBVFString@@@Z";
pub const SYM_PANEL_ADD_CHILD: &str = "?AddChild@UPanelWidget@@QEAAPEAVUPanelSlot@@PEAVUWidget@@@Z";
pub const SYM_PANEL_CLEAR_CHILDREN: &str = "?ClearChildren@UPanelWidget@@QEAAXXZ";
pub const SYM_SCROLLBOX_SET_OFFSET: &str = "?SetScrollOffset@UScrollBox@@QEAAXM@Z";
pub const SYM_SCROLLBOX_GET_OFFSET: &str = "?GetScrollOffset@UScrollBox@@QEAAMXZ";
pub const SYM_SCROLLBOX_GET_MAX: &str = "?GetScrollMax@UScrollBox@@QEAAMXZ";
pub const SYM_SCROLLBOX_CONTENT_SIZE: &str = "?GetScrollContentSize@UScrollBox@@QEAA?AUFVector2D@@XZ";
pub const SYM_ROW_STATIC_CLASS: &str = "?StaticClass@UDataListEntryButton_ListSession@@SAPEAVUClass@@XZ";
pub const SYM_USTR_IS_CHILD_OF: &str = "?IsChildOf@UStruct@@QEBA_NPEBV1@@Z";
pub const SYM_CREATE_ROW_WIDGET: &str =
    "??$CreateWidget@VUDataListEntryButton_ListSession@@@@YAPEAVUDataListEntryButton_ListSession@@PEAVUWorld@@PEAVUClass@@@Z";
pub const SYM_ROW_INIT_ME: &str = "?InitializeMe@UDataListEntryButton_ListSession@@QEAAXXZ";
pub const SYM_ROW_SET_PARENT_SCROLLBOX: &str =
    "?SetParentScrollBox@UDataListEntryButton_ListSession@@QEAAXPEAVUScrollBox@@@Z";
pub const SYM_ROW_SET_LAST_JOINED: &str = "?SetLastJoinedSession@UDataListEntryButton_ListSession@@QEAAX_N@Z";
pub const SYM_ROW_SET_SHOW_BUILD: &str = "?SetShowBuildColumn@UDataListEntryButton_ListSession@@QEAAX_N@Z";
pub const SYM_ROW_UPDATE_BUTTON: &str = "?UpdateButton@UDataListEntryButton_ListSession@@QEAAXXZ";
pub const SYM_SESSION_DATA_ASSIGN: &str = "??4FShooterSessionData@@QEAAAEAU0@AEBU0@@Z";
pub const SYM_SESSION_DATA_COPY: &str = "??0FShooterSessionData@@QEAA@AEBU0@@Z";
pub const SYM_SESSION_DATA_DTOR: &str = "??1FShooterSessionData@@QEAA@XZ";
pub const SYM_SCROLLSLOT_DESTRUCT_FREE: &str =
    "?DestructAndFreeItems@?$TIndirectArray@VFSlot@SScrollBox@@V?$TSizedDefaultAllocator@$0CA@@@@@AEAAXXZ";
pub const SYM_TSET_FSTRING_EMPTY: &str =
    "?Empty@?$TSet@VFString@@U?$DefaultKeyFuncs@VFString@@$0A@@@VFDefaultSetAllocator@@@@QEAAXH@Z";
pub const SYM_TSET_FSTRING_EMPLACE: &str =
    "??$Emplace@AEBVFString@@@?$TSet@VFString@@U?$DefaultKeyFuncs@VFString@@$0A@@@VFDefaultSetAllocator@@@@QEAA?AVFSetElementId@@AEBVFString@@PEA_N@Z";
pub const SYM_ADD_DYNAMIC: &str =
    "??$__Internal_AddDynamic@VUAllClustersInventory@@@?$TBaseDynamicMulticastDelegate_ThreeParams@X_NAEBVFString@@_NUFWeakObjectPtr@@@@QEAAXPEAVUAllClustersInventory@@P81@EAAX_NAEBVFString@@1@Z2@Z";
pub const SYM_FMEMORY_MALLOC: &str = "?Malloc@FMemory@@SAPEAX_KI@Z";
pub const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";

// Fix 9 (our servers first): the Steam server-list task of the Join ARK search.
pub const SYM_VT_FIND_SERVERS: &str = "??_7FOnlineAsyncTaskSteamFindServers@@6BFOnlineAsyncTaskSteam@@@";
pub const SYM_FS_TICK: &str = "?Tick@FOnlineAsyncTaskSteamFindServerBase@@UEAAXXZ";
pub const SYM_FS_CREATE_QUERY: &str =
    "?CreateQuery@FOnlineAsyncTaskSteamFindServerBase@@UEAAXPEAPEAUMatchMakingKeyValuePair_t@@AEAH@Z";
pub const SYM_FS_PARSE_RESULT: &str =
    "?ParseSearchResult@FOnlineAsyncTaskSteamFindServerBase@@QEAAXPEAVgameserveritem_t@@@Z";
/// The task's `ISteamMatchmakingServerListResponse` (at task + 0x28): Steam's answers per server.
pub const SYM_VT_FS_RESPONSE: &str = "??_7FOnlineAsyncTaskSteamFindServers@@6BISteamMatchmakingServerListResponse@@@";
pub const SYM_FS_SERVER_RESPONDED: &str = "?ServerResponded@FOnlineAsyncTaskSteamFindServerBase@@UEAAXPEAXH@Z";
pub const SYM_FS_SERVER_FAILED: &str = "?ServerFailedToRespond@FOnlineAsyncTaskSteamFindServerBase@@UEAAXPEAXH@Z";

// Exact RIP-independent prologues verified via `pdbscan disasm` on ShooterGame.exe:
pub const PROLOGUE_GS_ON_FOUND: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0x48, 0x0a, 0x00, 0x00,
];
pub const PROLOGUE_UI_FIND_SESSIONS: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0xe8, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x84, 0x24,
    0xf0, 0x01, 0x00, 0x00,
];
pub const PROLOGUE_UI_ON_FOUND: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x78, 0x06, 0x00, 0x00, 0x48, 0x8b, 0x8c, 0x24,
    0x80, 0x06, 0x00, 0x00,
];
pub const PROLOGUE_UI_REFRESH_SLOTS: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0xd8, 0x07, 0x00, 0x00,
];
pub const PROLOGUE_UI_REMOVE_ALL: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x58, 0xc7, 0x44, 0x24, 0x30, 0x00, 0x00, 0x00,
    0x00,
];
pub const PROLOGUE_UI_ON_TEXT_CHANGED: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x28, 0x02, 0x00,
    0x00,
];
pub const PROLOGUE_UI_ON_TEXT_COMMITTED: &[u8] = &[
    0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48,
    0x83, 0xec, 0x28,
];
pub const PROLOGUE_UI_GET_SESSION_RESULT: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];

// ---------------------------------------------------------------------------
// PDB-verified struct offsets (ShooterGame.exe)
// ---------------------------------------------------------------------------
const GS_SEARCH_RESULTS_CS_OFF: usize = 0x490;
const GS_THREAD_SAFE_RESULTS_OFF: usize = 0x4c8;
const GS_SEARCH_SETTINGS_OFF: usize = 0x5c0;
const SEARCH_SETTINGS_RESULTS_OFF: usize = 0x08;
const SEARCH_RESULT_SIZE: usize = 0x90;
const SEARCH_RESULT_OWNER_NAME_OFF: usize = 0x18;
const SEARCH_RESULT_SESSION_INFO_OFF: usize = 0x58;

const SESSION_DATA_SIZE: usize = 0xc0; // 192 bytes
const SD_ENTRY_INDEX: usize = 0x00;
const SD_GAME_NAME: usize = 0x08;
const SD_MAP_NAME: usize = 0x18;
const SD_OWNER_NAME: usize = 0x28;
const SD_DAY_TIME: usize = 0x38;
const SD_NUM_PLAYERS: usize = 0x48;
const SD_MAX_PLAYERS: usize = 0x4c;
const SD_PING: usize = 0x50;
const SD_HOST_ADDR_PORT: usize = 0x58;
const SD_HOST_ADDR: usize = 0x68;
const SD_MOD_ID: usize = 0x78;
const SD_IS_OFFICIAL: usize = 0x80;
const SD_HAS_PASSWORD: usize = 0x81;
const SD_PVE: usize = 0x82;
const SD_BATTLEYE: usize = 0x83;
const SD_ALLOW_DL_CHARS: usize = 0x84;
const SD_ALLOW_DL_ITEMS: usize = 0x85;
const SD_IS_LEGACY: usize = 0x86;
const SD_LAST_PLAYED: usize = 0x87;
const SD_HAS_ACTIVE_MODS: usize = 0x88;
const SD_QUERY_PORT: usize = 0x8c;
const SD_LOBBY_BUILD_ID: usize = 0x90;
const SD_SESSION_ID: usize = 0x98;
const SD_TC_ID: usize = 0xa8;
const SD_IDENTIFIER: usize = 0xb0;

const UI_SLOT_TEMPLATE: usize = 0x610;
const UI_B_FIND_SESSIONS: usize = 0x71a;
const UI_SHOW_BUILD_COL: usize = 0x71b;
const UI_SORT_ASC: usize = 0x71e;
const UI_JOIN_BUTTON: usize = 0x810;
const UI_PASSWORD_ACCEPT_BTN: usize = 0x818;
const UI_FAVORITES_BUTTON: usize = 0x828;
const UI_JOIN_LAST_PLAYED_BTN: usize = 0x830;
const UI_REFRESH_BUTTON: usize = 0x838;
const UI_CANCEL_BUTTON: usize = 0x840;
const UI_SEARCHING_TEXT_BLOCK: usize = 0x850;
const UI_FAV_BTN_LABEL: usize = 0x860;
const UI_JOIN_LABEL: usize = 0x880;
const UI_FAV_LABEL: usize = 0x890;
const UI_UNFAV_LABEL: usize = 0x8a0;
const UI_JOIN_TEXT: usize = 0x8b0;
const UI_WAITING_TEXT: usize = 0x8e0;
const UI_FIND_TEXT_FIELD: usize = 0x918;
const UI_ENTRY_WIDGETS: usize = 0x928;
const UI_MY_SCROLLBOX: usize = 0x938;
const UI_PASSWORD_PANEL: usize = 0x940;
const UI_SHOW_PROTECTED_CB: usize = 0x950;
const UI_SHOW_AVAILABLE_CB: usize = 0x968;
const UI_SHOW_SERVERS_TYPE_CB: usize = 0x980;
const UI_WAITING_TO_JOIN: usize = 0xa4d;
const UI_SELECTED_IDX_FOR_PW: usize = 0xae8;
const UI_LAST_PLAYED_IDX: usize = 0xaec;
const UI_WAITING_SESSION_IDX: usize = 0xaf0;
const UI_ENTRY_WIDGET_IPS: usize = 0xaf8;

const UI_VT_GET_WORLD: usize = 0x108;
const UI_VT_CLICKED_BUTTON: usize = 0x390;
const UI_VT_SET_CONTROLS_ENABLED: usize = 0x4e0;
const UI_VT_GET_GAME_SESSION: usize = 0x4e8;
const UI_VT_GET_DLC_SEARCH_TYPE: usize = 0x4f8;
const BUTTON_VT_SET_STRING: usize = 0x270;

const ROW_UNIQUE_ID: usize = 0x5a8;
const ROW_GAME_NAME: usize = 0x5b8;
const ROW_BUILD_ID: usize = 0x5c8;
const ROW_OWNER_NAME: usize = 0x5d8;
const ROW_MAP_NAME: usize = 0x5e8;
const ROW_DAY_TIME: usize = 0x5f8;
const ROW_NUM_PLAYERS: usize = 0x608;
const ROW_MAX_PLAYERS: usize = 0x60c;
const ROW_MOD_ID: usize = 0x610;
const ROW_TC_ID: usize = 0x618;
const ROW_PING: usize = 0x620;
const ROW_HAS_PASSWORD: usize = 0x628;
const ROW_IS_FAV: usize = 0x629;
const ROW_IS_PVE: usize = 0x62a;
const ROW_HAS_ACTIVE_MODS: usize = 0x62b;
const ROW_IS_OFFICIAL: usize = 0x638;
const ROW_BATTLEYE: usize = 0x639;
const ROW_ALLOW_DL_CHARS: usize = 0x63a;
const ROW_ALLOW_DL_ITEMS: usize = 0x63b;
const ROW_CACHED_SESSION: usize = 0x678;
const ROW_IDENTIFIER: usize = 0x738;
const ROW_SHOW_BUILD_COL: usize = 0x7b0;

const ROW_VT_SET_SELECTED: usize = 0x4d8;
const ROW_VT_IS_SELECTED: usize = 0x4e0;
const ROW_VT_GET_BUTTON: usize = 0x4e8;
const CUSTOM_BTN_ON_CLICKED_OFF: usize = 0x430;

const PANEL_SLOTS_OFF: usize = 0x188;
const PANEL_SLOT_PARENT_OFF: usize = 0x28;
const PANEL_SLOT_CONTENT_OFF: usize = 0x30;
const WIDGET_SLOT_OFF: usize = 0x30;
const SCROLLBOX_MY_SCROLLBOX_OFF: usize = 0x630;
const SSCROLLBOX_DESIRED_OFFSET_OFF: usize = 0x2a0;
const SSCROLLBOX_SCROLL_PANEL_OFF: usize = 0x2a8;
const SSCROLLPANEL_CHILDREN_OFF: usize = 0x1e8;
const SSCROLLPANEL_VIS_OFFSET_OFF: usize = 0x208;
const SSCROLLPANEL_VIS_COUNT_OFF: usize = 0x20c;

const USER_SETTINGS_LAST_JOINED_OFF: usize = 0x1d8;
const OSS_VT_GET_OFFICIAL_IPS: usize = 0xd8;

const STEAM_FAV_FLAG_FAVORITE: u32 = 1;

// FOnlineAsyncTaskSteamFindServerBase (`pdbscan client summary ...::Tick`).
const FS_SUBSYSTEM: usize = 0x10;
const FS_IS_COMPLETE: usize = 0x18;
const FS_RESPONSE: usize = 0x28; // ISteamMatchmakingServerListResponse base
const FS_REFRESH_DONE: usize = 0x31; // bServerRefreshComplete: Steam has asked every server
const FS_ELAPSED: usize = 0x4c; // ElapsedTime, s; the search gives up at 240 s without answers
const FS_MM_SERVERS: usize = 0x38;
const FS_QUERY_FLAGS: usize = 0x40; // bHistory, bFavorites, bFriends, bLAN, bDirectJoin
const FS_PENDING: usize = 0x50; // TIndirectArray<FPendingSearchResultSteam>
const FS_SEARCH_SETTINGS: usize = 0x60; // TSharedPtr<FOnlineSessionSearch>
const FS_REQUEST: usize = 0x70; // HServerListRequest
const OSS_STEAM_APP_ID: usize = 0x11c;
const GSI_QUERY_PORT: usize = 0x02; // netadr_t.m_usQueryPort (after m_usConnectionPort at +0)
const GSI_IP: usize = 0x04; // netadr_t.m_unIP
const GSI_DO_NOT_REFRESH: usize = 0x0d;
const GSI_APP_ID: usize = 0x90;
// ISteamMatchmakingServers (SteamMatchmakingServers002) slots, as the task's Tick calls them.
const MMS_VT_REQUEST_INTERNET: usize = 0x00;
const MMS_VT_RELEASE: usize = 0x30;
const MMS_VT_DETAILS: usize = 0x38;
const MMS_VT_CANCEL: usize = 0x40;
const MMS_VT_COUNT: usize = 0x58;
const MMS_VT_REFRESH_SERVER: usize = 0x60;
const MM_KV_LEN: usize = 256;

/// The owner's server host; `-arkpinhost=<ip>` names another, `-arkpinhost=none` turns it off.
const PINNED_HOST_DEFAULT: &str = crate::ue::win::DEFAULT_CLUSTER_HOST;
/// Rows to a screen until the list has been laid out once and the real number is known.
const FIRST_SCREEN_ROWS: usize = 20;

// ---------------------------------------------------------------------------
// Global state & resolved addresses
// ---------------------------------------------------------------------------
static ENABLED: AtomicBool = AtomicBool::new(true);
static SHOW_HIDDEN_SERVERS: AtomicBool = AtomicBool::new(false);

static GS_ON_FOUND_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_FIND_SESSIONS_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_ON_FOUND_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_REFRESH_SLOTS_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_REMOVE_ALL_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_ON_TEXT_CHANGED_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_ON_TEXT_COMMITTED_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_GET_SESSION_RESULT_ORIG: AtomicUsize = AtomicUsize::new(0);

static UI_ADD_TO_VIEWPORT_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_REMOVE_FROM_VIEWPORT_ORIG: AtomicUsize = AtomicUsize::new(0);
static UI_SLOT_SELECTED_ORIG: AtomicUsize = AtomicUsize::new(0);

static STEAM_ADD_FAV_ORIG: AtomicUsize = AtomicUsize::new(0);
static STEAM_REM_FAV_ORIG: AtomicUsize = AtomicUsize::new(0);
static STEAM_IS_FAV_ORIG: AtomicUsize = AtomicUsize::new(0);
static IMP_STEAM_MATCHMAKING_ADDR: AtomicUsize = AtomicUsize::new(0);

struct Helpers {
    refresh_searching_text: usize,
    ui_cancel_find: usize,
    get_search_type: usize,
    get_sort_type: usize,
    get_gamemode_type: usize,
    gs_get_results: usize,
    search_result_copy_ctor: usize,
    get_build_unique_id: usize,
    gengine: usize,
    get_game_user_settings: usize,
    oss_get: usize,
    tarray_fstring_dtor: usize,
    widget_set_enabled: usize,
    widget_is_visible: usize,
    widget_has_kb_focus: usize,
    checkbox_is_checked: usize,
    edittext_get_text: usize,
    ftext_to_string: usize,
    ftext_dtor: usize,
    textblock_set_string: usize,
    panel_add_child: usize,
    panel_clear_children: usize,
    scrollbox_set_offset: usize,
    scrollbox_get_offset: usize,
    scrollbox_get_max: usize,
    scrollbox_content_size: usize,
    row_static_class: usize,
    ustr_is_child_of: usize,
    create_row_widget: usize,
    row_init_me: usize,
    row_set_parent_scrollbox: usize,
    row_set_last_joined: usize,
    row_set_show_build: usize,
    row_update_button: usize,
    session_data_assign: usize,
    session_data_copy: usize,
    session_data_dtor: usize,
    scrollslot_destruct_free: usize,
    tset_fstring_empty: usize,
    tset_fstring_emplace: usize,
    add_dynamic: usize,
    fmemory_malloc: usize,
    fmemory_free: usize,
}

static HELPERS: std::sync::OnceLock<Helpers> = std::sync::OnceLock::new();

static FAV_CACHE: Mutex<Option<Arc<HashSet<(u32, u16, u16)>>>> = Mutex::new(None);
static FAV_REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static FAV_BOOT_WARMED: AtomicBool = AtomicBool::new(false);
static FAV_STAR_SYNC_NEEDED: AtomicBool = AtomicBool::new(false);

/// Per-`AShooterGameSession` `(search_settings_ptr, raw_results_watermark)`.
static GS_RAW_CURSORS: Mutex<Option<HashMap<usize, (usize, i32)>>> = Mutex::new(None);

/// Per-`UUI_ListSessions` incremental state.
#[derive(Default)]
struct UiWidgetState {
    consumed_count: i32,
    seen_keys: HashSet<String>,
    last_search_type: i32,
    /// Listed servers whose row widget is not built yet: rows are built only down to a
    /// screen below what the player sees (~1.5 ms each), the rest as they scroll.
    unbuilt: std::collections::VecDeque<(RowSpec, OwnedSession)>,
    /// Rows to keep built; 0 = two screens.
    target: usize,
    /// Rows a screen holds, measured from the laid-out list; 0 = not measured yet.
    screen_rows: usize,
    /// Content height when rows were last added; more wait until the layout has taken them in.
    grown_at: Option<f32>,
}

impl UiWidgetState {
    fn screen(&self) -> usize {
        if self.screen_rows == 0 { FIRST_SCREEN_ROWS } else { self.screen_rows }
    }
    fn target(&self) -> usize {
        if self.target == 0 { 2 * self.screen() } else { self.target }
    }
}

static UI_STATES: Mutex<Option<HashMap<usize, UiWidgetState>>> = Mutex::new(None);

// Re-entrancy coordination between incremental `AShooterGameSession::OnFoundSession`
// and `UUI_ListSessions::OnFoundSession`.
static IN_INCREMENTAL_GS_FOUND: AtomicBool = AtomicBool::new(false);
static DEFERRED_UI_WIDGET: AtomicUsize = AtomicUsize::new(0);

// Steam's rules callback (`FPendingSearchResultSteam::RulesRefreshComplete`) fires
// OnFoundSession on the online thread, but row widgets may only be built on the game
// thread (`StaticFindObjectFastInternal` asserts `IsInGameThread`). Off-thread calls park
// the list here and `on_game_tick` adds the rows; the cursor in `UI_STATES` coalesces them.
static GAME_TID: AtomicU32 = AtomicU32::new(0);
static PENDING_UI: AtomicUsize = AtomicUsize::new(0);
/// The server list on screen (between its AddToViewport and RemoveFromViewport).
static LIVE_UI: AtomicUsize = AtomicUsize::new(0);
/// A search started since the last join stopped one.
static SEARCHING: AtomicBool = AtomicBool::new(false);

/// Resets all per-session browser statics cleanly (used on close, hot-swap teardown, and tests).
pub(super) fn reset_browser_session_state() {
    ACTIVE_UI.store(0, Ordering::Release);
    LIVE_UI.store(0, Ordering::Release);
    PENDING_UI.store(0, Ordering::Release);
    DEFERRED_UI_WIDGET.store(0, Ordering::Release);
    IN_INCREMENTAL_GS_FOUND.store(false, Ordering::Release);
    SEARCHING.store(false, Ordering::Release);
    SEARCH_START_MS.store(0, Ordering::Release);
    SEARCH_QUERY_MS.store(0, Ordering::Release);
    SEARCH_HAS_TEXT.store(false, Ordering::Release);
    LIST_SEEN.store(0, Ordering::Release);
    LIST_SHOWN.store(0, Ordering::Release);
    LIST_WANT.store(3 * FIRST_SCREEN_ROWS, Ordering::Release);
    let pauses = LIST_PAUSES.load(Ordering::Acquire);
    LIST_PAUSES_SORTED.store(pauses, Ordering::Release);
    SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()).clear();
    QUERY_NAME_FILTER.lock().unwrap_or_else(|e| e.into_inner()).clear();
    PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    clear_seen_servers();
    *FEED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Ok(mut g) = UI_STATES.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
    if let Ok(mut g) = GS_RAW_CURSORS.lock() {
        if let Some(m) = g.as_mut() {
            m.clear();
        }
    }
}

/// Hot-swap teardown: releases any live Steam pinned-host query (so Steam cannot invoke our
/// static `PIN_RESPONSE` callback after payload unload) and resets all browser statics.
#[allow(dead_code)]
pub(crate) fn on_deactivate() {
    ENABLED.store(false, Ordering::Release);
    if let Some(q) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe { release_pin_query(&q) };
    }
    FAV_STAR_SYNC_NEEDED.store(false, Ordering::Release);
    if let Ok(mut g) = FAV_CACHE.lock() {
        *g = None;
    }
    reset_browser_session_state();
}

/// Stops the server list's search as soon as a join starts, before it asks the server
/// anything. Its thousands of server pings
/// fill the router's table of open UDP routes, and a new route (the join's own connection,
/// its Steam query) then gets no replies: a fresh socket to 8.8.8.8 lost replies like one
/// to our server while the list streamed (2026-12-07, 13 of ~130 each), and a website
/// rejoin timed out after 65 s. Game thread only.
pub(crate) fn stop_search_for_join() {
    let ui = LIVE_UI.load(Ordering::Acquire) as *mut c_void;
    let Some(h) = HELPERS.get() else { return };
    if ui.is_null() || !on_game_thread() || !SEARCHING.swap(false, Ordering::AcqRel) {
        return;
    }
    let _ = ACTIVE_UI.compare_exchange(ui as usize, 0, Ordering::AcqRel, Ordering::Relaxed);
    if unsafe { ui_get_game_session(ui) }.is_null() {
        return;
    }
    let cancel: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(h.ui_cancel_find) };
    let t0 = Instant::now();
    unsafe { cancel(ui) };
    log_step("join_stops_search", t0.elapsed().as_micros() as u64, "");
}

fn on_game_thread() -> bool {
    let t = GAME_TID.load(Ordering::Relaxed);
    t != 0 && t == unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

unsafe fn ui_on_found_dispatch(ui: *mut c_void) {
    if on_game_thread() {
        unsafe { ui_on_found_impl(ui) };
    } else {
        PENDING_UI.store(ui as usize, Ordering::Release);
    }
}

// Aggregated streaming counters (flushed on Refresh/FindSessions/Close so we don't spam JSONL).
#[derive(Default)]
struct StreamStats {
    gs_calls: u64,
    gs_total_us: u64,
    gs_max_us: u64,
    gs_rows_delta: u64,
    ui_calls: u64,
    ui_total_us: u64,
    ui_max_us: u64,
    ui_rows_added: u64,
    fav_calls: u64,
    fav_total_us: u64,
    /// Where new row widgets spend game-thread time: [CreateWidget, AddChild, InitializeMe, fill, OnClicked bind].
    row_phase_us: [u64; 5],
}

static STREAM_STATS: Mutex<StreamStats> = Mutex::new(StreamStats {
    gs_calls: 0,
    gs_total_us: 0,
    gs_max_us: 0,
    gs_rows_delta: 0,
    ui_calls: 0,
    ui_total_us: 0,
    ui_max_us: 0,
    ui_rows_added: 0,
    fav_calls: 0,
    fav_total_us: 0,
    row_phase_us: [0; 5],
});
static LAST_STATS_LOG_MS: AtomicU64 = AtomicU64::new(0);

fn flush_stream_stats(reason: &str) {
    let Ok(mut s) = STREAM_STATS.try_lock() else {
        return;
    };
    if s.gs_calls == 0 && s.ui_calls == 0 && s.fav_calls == 0 {
        return;
    }
    let fix = ENABLED.load(Ordering::Relaxed);
    let gs_ms = s.gs_total_us as f64 / 1000.0;
    let gs_max_ms = s.gs_max_us as f64 / 1000.0;
    let ui_ms = s.ui_total_us as f64 / 1000.0;
    let ui_max_ms = s.ui_max_us as f64 / 1000.0;
    let fav_ms = s.fav_total_us as f64 / 1000.0;
    let ph = s.row_phase_us.map(|u| u as f64 / 1000.0);
    crate::log(&format!(
        "browserfix({reason}, fix={fix}): gs_found={} ({gs_ms:.2}ms, max {gs_max_ms:.2}ms, delta={}) ui_found={} ({ui_ms:.2}ms, max {ui_max_ms:.2}ms, added={}) is_fav={} ({fav_ms:.2}ms) rows: create {:.1} add {:.1} init {:.1} fill {:.1} bind {:.1} ms",
        s.gs_calls, s.gs_rows_delta, s.ui_calls, s.ui_rows_added, s.fav_calls, ph[0], ph[1], ph[2], ph[3], ph[4]
    ));
    crate::diag::event(
        "browser_stream",
        reason,
        &format!(
            "\"fix\":{fix},\"gs_calls\":{},\"gs_total_ms\":{gs_ms:.3},\"gs_max_ms\":{gs_max_ms:.3},\"gs_delta\":{},\"ui_calls\":{},\"ui_total_ms\":{ui_ms:.3},\"ui_max_ms\":{ui_max_ms:.3},\"ui_added\":{},\"fav_calls\":{},\"fav_total_ms\":{fav_ms:.3},\"row_ms\":[{:.3},{:.3},{:.3},{:.3},{:.3}]",
            s.gs_calls, s.gs_rows_delta, s.ui_calls, s.ui_rows_added, s.fav_calls, ph[0], ph[1], ph[2], ph[3], ph[4]
        ),
    );
    *s = StreamStats::default();
}

fn log_step(step: &str, dur_us: u64, extra: &str) {
    let fix = ENABLED.load(Ordering::Relaxed);
    let ms = dur_us as f64 / 1000.0;
    crate::log(&format!("browserfix({step}, fix={fix}): {ms:.3}ms {extra}"));
    crate::diag::event(
        "browser_step",
        step,
        &format!("\"fix\":{fix},\"ms\":{ms:.3},\"info\":\"{}\"", extra.replace('"', "'")),
    );
}

// ---------------------------------------------------------------------------
// Low-level UE4 containers and FMemory helpers

pub fn install() {
    let fix_enabled = !crate::has_switch("-noarkbrowserfix");
    ENABLED.store(fix_enabled, Ordering::Relaxed);
    SHOW_HIDDEN_SERVERS.store(crate::has_switch("-showhiddenservers"), Ordering::Relaxed);

    let Some(s) = crate::symbols() else {
        return;
    };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);

    // Resolve all required helper symbols first.
    let helpers = (|| {
        Some(Helpers {
            refresh_searching_text: at(SYM_REFRESH_SEARCHING_TEXT)?,
            ui_cancel_find: at(SYM_UI_CANCEL_FIND)?,
            get_search_type: at(SYM_GET_SEARCH_TYPE)?,
            get_sort_type: at(SYM_GET_SORT_TYPE)?,
            get_gamemode_type: at(SYM_GET_GAMEMODE_TYPE)?,
            gs_get_results: at(SYM_GS_GET_RESULTS)?,
            search_result_copy_ctor: at(SYM_SEARCH_RESULT_COPY_CTOR)?,
            get_build_unique_id: at(SYM_GET_BUILD_UNIQUE_ID)?,
            gengine: at(SYM_GENGINE)?,
            get_game_user_settings: at(SYM_GET_GAME_USER_SETTINGS)?,
            oss_get: at(SYM_ONLINE_SUBSYSTEM_GET)?,
            tarray_fstring_dtor: at(SYM_TARRAY_FSTRING_DTOR)?,
            widget_set_enabled: at(SYM_WIDGET_SET_ENABLED)?,
            widget_is_visible: at(SYM_WIDGET_IS_VISIBLE)?,
            widget_has_kb_focus: at(SYM_WIDGET_HAS_KB_FOCUS)?,
            checkbox_is_checked: at(SYM_CHECKBOX_IS_CHECKED)?,
            edittext_get_text: at(SYM_EDITTEXT_GET_TEXT)?,
            ftext_to_string: at(SYM_FTEXT_TO_STRING)?,
            ftext_dtor: at(SYM_FTEXT_DTOR)?,
            textblock_set_string: at(SYM_TEXTBLOCK_SET_STRING)?,
            panel_add_child: at(SYM_PANEL_ADD_CHILD)?,
            panel_clear_children: at(SYM_PANEL_CLEAR_CHILDREN)?,
            scrollbox_set_offset: at(SYM_SCROLLBOX_SET_OFFSET)?,
            scrollbox_get_offset: at(SYM_SCROLLBOX_GET_OFFSET)?,
            scrollbox_get_max: at(SYM_SCROLLBOX_GET_MAX)?,
            scrollbox_content_size: at(SYM_SCROLLBOX_CONTENT_SIZE)?,
            row_static_class: at(SYM_ROW_STATIC_CLASS)?,
            ustr_is_child_of: at(SYM_USTR_IS_CHILD_OF)?,
            create_row_widget: at(SYM_CREATE_ROW_WIDGET)?,
            row_init_me: at(SYM_ROW_INIT_ME)?,
            row_set_parent_scrollbox: at(SYM_ROW_SET_PARENT_SCROLLBOX)?,
            row_set_last_joined: at(SYM_ROW_SET_LAST_JOINED)?,
            row_set_show_build: at(SYM_ROW_SET_SHOW_BUILD)?,
            row_update_button: at(SYM_ROW_UPDATE_BUTTON)?,
            session_data_assign: at(SYM_SESSION_DATA_ASSIGN)?,
            session_data_copy: at(SYM_SESSION_DATA_COPY)?,
            session_data_dtor: at(SYM_SESSION_DATA_DTOR)?,
            scrollslot_destruct_free: at(SYM_SCROLLSLOT_DESTRUCT_FREE)?,
            tset_fstring_empty: at(SYM_TSET_FSTRING_EMPTY)?,
            tset_fstring_emplace: at(SYM_TSET_FSTRING_EMPLACE)?,
            add_dynamic: at(SYM_ADD_DYNAMIC)?,
            fmemory_malloc: at(SYM_FMEMORY_MALLOC)?,
            fmemory_free: at(SYM_FMEMORY_FREE)?,
        })
    })();
    let Some(helpers) = helpers else {
        crate::log("browserfix: missing helper symbol(s); skipped");
        return;
    };
    let _ = HELPERS.set(helpers);

    let mut installed = 0usize;

    let host = crate::ue::switch_value("-arkpinhost=").unwrap_or_else(|| PINNED_HOST_DEFAULT.to_string());
    let _ = PINNED_HOST.set((!host.eq_ignore_ascii_case("none")).then_some(host));
    if let (Some(vt), Some(tick), Some(cq), Some(parse)) =
        (at(SYM_VT_FIND_SERVERS), at(SYM_FS_TICK), at(SYM_FS_CREATE_QUERY), at(SYM_FS_PARSE_RESULT))
    {
        FS_TICK_ORIG.store(tick, Ordering::Release);
        FS_CREATE_QUERY_ORIG.store(cq, Ordering::Release);
        FS_PARSE_RESULT.store(parse, Ordering::Release);
        let ok1 = unsafe { crate::host::hook_vtable_cached(vt, 16, tick, hook_fs_tick as *const () as usize) }.is_ok();
        // The Tick hook frees our query when the task ends, so the query only starts with it.
        let ok2 = ok1 && unsafe { crate::host::hook_vtable_cached(vt, 16, cq, hook_fs_create_query as *const () as usize) }.is_ok();
        if ok1 && ok2 {
            installed += 2;
        } else {
            crate::log("browserfix: FindServers Tick/CreateQuery not in its vtable; our servers come in with the rest");
        }
        // Fix 10 follows each server's answer; without both hooks the search stays stock.
        if let (true, Some(rvt), Some(resp), Some(fail)) =
            (ok1 && ok2, at(SYM_VT_FS_RESPONSE), at(SYM_FS_SERVER_RESPONDED), at(SYM_FS_SERVER_FAILED))
        {
            FS_FAILED_ORIG.store(fail, Ordering::Release);
            FS_RESPONDED_ORIG.store(resp, Ordering::Release);
            let ok3 = unsafe { crate::host::hook_vtable_cached(rvt, 3, fail, hook_fs_failed as *const () as usize) }.is_ok();
            let ok4 = ok3 && unsafe { crate::host::hook_vtable_cached(rvt, 3, resp, hook_fs_responded as *const () as usize) }.is_ok();
            if ok4 {
                installed += 2;
            } else {
                FS_RESPONDED_ORIG.store(0, Ordering::Release);
                crate::log("browserfix: FindServers answers not in their vtable; Steam asks every server at once");
            }
        }
    }

    // 1. Steam favorites vtable hooks (`FOnlineSessionSteam`)
    if let (Some(vt), Some(add_f), Some(rem_f), Some(is_f), Some(imp_mm)) = (
        at(SYM_VT_ONLINE_SESSION_STEAM),
        at(SYM_STEAM_ADD_FAV),
        at(SYM_STEAM_REM_FAV),
        at(SYM_STEAM_IS_FAV),
        at(SYM_IMP_STEAM_MATCHMAKING),
    ) {
        IMP_STEAM_MATCHMAKING_ADDR.store(imp_mm, Ordering::Release);
        STEAM_ADD_FAV_ORIG.store(add_f, Ordering::Release);
        STEAM_REM_FAV_ORIG.store(rem_f, Ordering::Release);
        STEAM_IS_FAV_ORIG.store(is_f, Ordering::Release);
        let ok1 = unsafe { crate::host::hook_vtable_cached(vt, 64, add_f, hook_steam_add_fav as *const () as usize) }.is_ok();
        let ok2 = unsafe { crate::host::hook_vtable_cached(vt, 64, rem_f, hook_steam_rem_fav as *const () as usize) }.is_ok();
        let ok3 = unsafe { crate::host::hook_vtable_cached(vt, 64, is_f, hook_steam_is_fav as *const () as usize) }.is_ok();
        if ok1 && ok2 && ok3 {
            installed += 3;
        }
    }

    // 2. UUI_ListSessions & UUI_ClusterServersListSessions vtable hooks
    if let (Some(add_vp), Some(rem_vp), Some(sel)) = (
        at(SYM_UI_ADD_TO_VIEWPORT),
        at(SYM_UI_REMOVE_FROM_VIEWPORT),
        at(SYM_UI_SLOT_SELECTED),
    ) {
        UI_ADD_TO_VIEWPORT_ORIG.store(add_vp, Ordering::Release);
        UI_REMOVE_FROM_VIEWPORT_ORIG.store(rem_vp, Ordering::Release);
        UI_SLOT_SELECTED_ORIG.store(sel, Ordering::Release);
        for vt_sym in [SYM_VT_LIST_SESSIONS, SYM_VT_CLUSTER_LIST_SESSIONS] {
            if let Some(vt) = at(vt_sym) {
                if unsafe { crate::host::hook_vtable_cached(vt, 220, add_vp, hook_ui_add_to_viewport as *const () as usize) }.is_ok() {
                    installed += 1;
                }
                if unsafe { crate::host::hook_vtable_cached(vt, 220, rem_vp, hook_ui_remove_from_viewport as *const () as usize) }.is_ok() {
                    installed += 1;
                }
                if unsafe { crate::host::hook_vtable_cached(vt, 220, sel, hook_ui_slot_selected as *const () as usize) }.is_ok() {
                    installed += 1;
                }
            }
        }
    }

    // 3. Prologue-verified x64 detours
    let detours: [(&str, &[u8], &AtomicUsize, usize); 8] = [
        (SYM_GS_ON_FOUND, PROLOGUE_GS_ON_FOUND, &GS_ON_FOUND_ORIG, hook_gs_on_found as *const () as usize),
        (SYM_UI_FIND_SESSIONS, PROLOGUE_UI_FIND_SESSIONS, &UI_FIND_SESSIONS_ORIG, hook_ui_find_sessions as *const () as usize),
        (SYM_UI_ON_FOUND, PROLOGUE_UI_ON_FOUND, &UI_ON_FOUND_ORIG, hook_ui_on_found as *const () as usize),
        (SYM_UI_REFRESH_SLOTS, PROLOGUE_UI_REFRESH_SLOTS, &UI_REFRESH_SLOTS_ORIG, hook_ui_refresh_slots as *const () as usize),
        (SYM_UI_REMOVE_ALL, PROLOGUE_UI_REMOVE_ALL, &UI_REMOVE_ALL_ORIG, hook_ui_remove_all as *const () as usize),
        (SYM_UI_ON_TEXT_CHANGED, PROLOGUE_UI_ON_TEXT_CHANGED, &UI_ON_TEXT_CHANGED_ORIG, hook_ui_on_text_changed as *const () as usize),
        (SYM_UI_ON_TEXT_COMMITTED, PROLOGUE_UI_ON_TEXT_COMMITTED, &UI_ON_TEXT_COMMITTED_ORIG, hook_ui_on_text_committed as *const () as usize),
        (SYM_UI_GET_SESSION_RESULT, PROLOGUE_UI_GET_SESSION_RESULT, &UI_GET_SESSION_RESULT_ORIG, hook_ui_get_session_result as *const () as usize),
    ];
    let mut detour_ok = 0usize;
    for (sym, prologue, slot, hook_fn) in detours {
        if let Some(addr) = at(sym) {
            match unsafe { crate::host::hook_detour(addr, prologue, hook_fn, slot) } {
                Ok(_) => {
                    detour_ok += 1;
                }
                Err(e) => {
                    crate::log(&format!("browserfix: detour {sym} skipped ({e})"));
                }
            }
        }
    }

    crate::log(&format!(
        "browserfix: installed (enabled={fix_enabled}, vtable_hooks={installed}, detours={detour_ok}/8)"
    ));
}


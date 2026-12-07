//! Root-cause fixes and step-by-step timing telemetry for ARK's in-game server
//! browser (`Join ARK` / `UUI_ListSessions`, `AShooterGameSession`, `FOnlineSessionSteam`).
//!
//! Every target address is resolved by mangled name from `ShooterGame.pdb` at load
//! time, every detoured function prologue is verified byte-for-byte before patching,
//! and every vtable patch matches the exact target function address (no hardcoded
//! RVAs or vtable indices).
//!
//! What this removes (all by eliminating quadratic / redundant work, zero caches with
//! timers and zero caps/throttling):
//! 1. `FOnlineSessionSteam::IsFavoriteServer` (vtable): O(1) `HashSet<(u32, u16, u16)>`
//!    built from `ISteamMatchmaking::GetFavoriteGame` (filtering `(flags & 1) != 0` so
//!    History entries no longer masquerade as Favorites), synced on `AddToViewport`,
//!    `AddToFavoritesList`, and `RemoveFromFavoritesList` instead of scanning 1,500+
//!    Steam history entries per row.
//! 2. `AShooterGameSession::OnFoundSession`: O(1) incremental parsing — slices
//!    `SearchSettings->SearchResults` to `[last_raw..num]` so each arriving Steam server
//!    packet parses only the newly received delta instead of re-parsing `0..N` (O(N^2)).
//! 3. `UUI_ListSessions::RemoveAllSlots`: O(N) bulk clear via `TIndirectArray::DestructAndFreeItems`
//!    + slot detach + `TSet::Empty` instead of `UPanelWidget::ClearChildren`'s O(N^2)
//!    front-removal loop (`Slots.RemoveAt(0)` + `SScrollBox::RemoveSlot` linear scan).
//! 4. `UUI_ListSessions::OnFoundSession`: O(delta) incremental filter + row append in
//!    pure Rust (zero `FShooterSessionData` array copies, zero per-packet `SortList`,
//!    zero per-row `GetOfficialServerIPs` copies).
//! 5. `UUI_ListSessions::RefreshSlotButtons`: pure-Rust filter + 8-comparator sort +
//!    in-place `EntryWidgets` reuse (skipping `UpdateButton()` for unchanged rows) +
//!    O(K) tail trim + `FGuid`/`UniqueId` selection and password-index preservation.
//! 6. `UUI_ListSessions::OnTextChanged` & `OnTextCommitted`: instant filter on every
//!    keystroke (removes the 1.0 s `FTimerManager` delay) and Enter-to-submit in the
//!    password dialog.
//! 7. `UUI_ListSessions::SlotButtonSelected` (vtable): O(1) deselection — only calls
//!    `SetSelected(false)` on rows where `IsSelected()` is true (at most one row).
//! 8. `UUI_ListSessions::GetSessionResultFromData`: O(1) direct `SearchResults[EntryIndex]`
//!    lookup with seamless fallback to stock scan.
//! 9. Our servers first (`FOnlineAsyncTaskSteamFindServers` Tick/CreateQuery, vtable): next to
//!    the stock internet query, a second one with the same filters plus `gameaddr=<our host>`
//!    feeds the live task's own `ParseSearchResult`, so our host's servers are listed in about
//!    a second instead of somewhere in the stream (or never, past MaxSearchResults). They sort
//!    right after last-played and show without ticking Password Protected (all of ours have a
//!    join password). `-arkpinhost=<ip>` names the host, `-arkpinhost=none` turns it off.
//!    The `browser_pinned` diag event says how long after the search start they showed.
//! 10. Servers asked as the list scrolls (`FOnlineAsyncTaskSteamFindServers` Tick and its
//!    ServerResponded/ServerFailedToRespond, vtable): row widgets are built only down to a
//!    screen below what the player sees, and Steam's query pauses once that many servers are
//!    in, instead of pinging all ~5,000 at once; scrolling builds the next screen and asks the
//!    next servers on the master's list. Same servers in the end, fetched as they are wanted.
//!
//! Disable optimizations with `-noarkbrowserfix` for apples-to-apples A/B benchmarks
//! (timing wrappers still record every step in `ark-render.log` and `ark-render-diag.jsonl`).

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::{EnterCriticalSection, LeaveCriticalSection, CRITICAL_SECTION};

use crate::ue::{FString, read_fstring};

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
const UI_SHOW_BUILD_COL: usize = 0x71b;
const UI_SORT_ASC: usize = 0x71e;
const UI_JOIN_BUTTON: usize = 0x810;
const UI_PASSWORD_ACCEPT_BTN: usize = 0x818;
const UI_JOIN_LAST_PLAYED_BTN: usize = 0x830;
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
const PINNED_HOST_DEFAULT: &str = "77.216.152.253";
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

/// Per-`AShooterGameSession` raw `SearchResults` watermark.
static GS_RAW_CURSORS: Mutex<Option<HashMap<usize, i32>>> = Mutex::new(None);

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
// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy)]
struct RawTArray {
    data: *mut c_void,
    num: i32,
    max: i32,
}

#[repr(C)]
struct RawFText {
    _opaque: [u8; 0x28],
}

#[repr(C)]
struct RawFName {
    index: i32,
    number: i32,
}

#[inline]
unsafe fn fmemory_malloc(size: usize) -> *mut c_void {
    let Some(h) = HELPERS.get() else {
        return std::ptr::null_mut();
    };
    let f: unsafe extern "system" fn(usize, u32) -> *mut c_void = unsafe { std::mem::transmute(h.fmemory_malloc) };
    unsafe { f(size, 0) }
}

#[inline]
unsafe fn fmemory_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let Some(h) = HELPERS.get() else {
        return;
    };
    let f: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(h.fmemory_free) };
    unsafe { f(ptr) }
}

#[inline]
unsafe fn free_fstring_in_place(s: *mut FString) {
    if s.is_null() {
        return;
    }
    let data = unsafe { (*s).data };
    if !data.is_null() {
        unsafe {
            fmemory_free(data.cast());
            (*s).data = std::ptr::null_mut();
            (*s).num = 0;
            (*s).max = 0;
        }
    }
}

#[inline]
unsafe fn fstring_u16_slice<'a>(s: *const FString) -> &'a [u16] {
    if s.is_null() {
        return &[];
    }
    let (data, num) = unsafe { ((*s).data, (*s).num) };
    if data.is_null() || num <= 1 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(data, (num - 1) as usize) }
}

unsafe fn write_fstring_str(dst: *mut FString, val: &str) {
    if dst.is_null() {
        return;
    }
    if val.is_empty() {
        unsafe { free_fstring_in_place(dst) };
        return;
    }
    let utf16: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
    let need = utf16.len() as i32;
    let cur_data = unsafe { (*dst).data };
    let cur_max = unsafe { (*dst).max };
    if !cur_data.is_null() && cur_max >= need {
        unsafe {
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), cur_data, utf16.len());
            (*dst).num = need;
        }
        return;
    }
    let new_buf = unsafe { fmemory_malloc(utf16.len() * 2) } as *mut u16;
    if new_buf.is_null() {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), new_buf, utf16.len());
        if !cur_data.is_null() {
            fmemory_free(cur_data.cast());
        }
        (*dst).data = new_buf;
        (*dst).num = need;
        (*dst).max = need;
    }
}

unsafe fn write_fstring_u16(dst: *mut FString, src: &[u16]) {
    if dst.is_null() {
        return;
    }
    if src.is_empty() {
        unsafe { free_fstring_in_place(dst) };
        return;
    }
    let need_len = src.len() + 1;
    let need = need_len as i32;
    let cur_data = unsafe { (*dst).data };
    let cur_max = unsafe { (*dst).max };
    if !cur_data.is_null() && cur_max >= need {
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), cur_data, src.len());
            *cur_data.add(src.len()) = 0;
            (*dst).num = need;
        }
        return;
    }
    let new_buf = unsafe { fmemory_malloc(need_len * 2) } as *mut u16;
    if new_buf.is_null() {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), new_buf, src.len());
        *new_buf.add(src.len()) = 0;
        if !cur_data.is_null() {
            fmemory_free(cur_data.cast());
        }
        (*dst).data = new_buf;
        (*dst).num = need;
        (*dst).max = need;
    }
}

struct OwnedUeFString(FString);

impl OwnedUeFString {
    unsafe fn from_str(s: &str) -> Self {
        let mut inner = FString {
            data: std::ptr::null_mut(),
            num: 0,
            max: 0,
        };
        unsafe { write_fstring_str(&mut inner, s) };
        Self(inner)
    }

    fn as_ptr(&self) -> *const FString {
        &self.0
    }
}

impl Drop for OwnedUeFString {
    fn drop(&mut self) {
        unsafe { free_fstring_in_place(&mut self.0) };
    }
}

/// A copy of one `FShooterSessionData`, so row widgets are built after `SearchResultsCS` is
/// released: building them takes ~1.5 ms a row, and while the game thread held the lock the
/// online thread (Steam's callbacks, the next results) stood still for up to 0.7 s.
struct OwnedSession(Box<[u64; SESSION_DATA_SIZE / 8]>);

impl OwnedSession {
    unsafe fn copy_of(h: &Helpers, src: *const c_void) -> Self {
        let mut buf = Box::new([0u64; SESSION_DATA_SIZE / 8]);
        let copy: unsafe extern "system" fn(*mut c_void, *const c_void) -> *mut c_void =
            unsafe { std::mem::transmute(h.session_data_copy) };
        unsafe { copy(buf.as_mut_ptr().cast(), src) };
        Self(buf)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast()
    }
}

impl Drop for OwnedSession {
    fn drop(&mut self) {
        if let Some(h) = HELPERS.get() {
            let dtor: unsafe extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(h.session_data_dtor) };
            unsafe { dtor(self.0.as_mut_ptr().cast()) };
        }
    }
}

/// Ensures `arr` has capacity for at least `min_cap` elements of `elem_size` bytes.
unsafe fn raw_tarray_reserve(arr: *mut RawTArray, min_cap: i32, elem_size: usize) -> bool {
    let cur_max = unsafe { (*arr).max };
    if cur_max >= min_cap {
        return true;
    }
    let new_max = (cur_max + (cur_max / 2).max(16)).max(min_cap);
    let new_buf = unsafe { fmemory_malloc(new_max as usize * elem_size) };
    if new_buf.is_null() {
        return false;
    }
    let cur_data = unsafe { (*arr).data };
    let cur_num = unsafe { (*arr).num }.max(0) as usize;
    if !cur_data.is_null() && cur_num > 0 {
        unsafe { std::ptr::copy_nonoverlapping(cur_data as *const u8, new_buf as *mut u8, cur_num * elem_size) };
    }
    if !cur_data.is_null() {
        unsafe { fmemory_free(cur_data) };
    }
    unsafe {
        (*arr).data = new_buf;
        (*arr).max = new_max;
    }
    true
}

// ---------------------------------------------------------------------------
// Pure Rust logic (100% unit-testable offline)
// ---------------------------------------------------------------------------

/// Parses IPv4 address (host byte order) and connection port from `(host, port)`.
/// `host` may be `"1.2.3.4"` or `"1.2.3.4:7777"`. Matches `FInternetAddrBSD::SetIp`
/// + `GetPort` semantics while also honoring an explicit `port` string when `host`
/// has no `:port` suffix.
pub(crate) fn parse_host_port(host: &str, port: &str) -> Option<(u32, u16)> {
    let trimmed = host.trim();
    let (ip_part, inline_port) = match trimmed.split_once(':') {
        Some((ip, p)) => (ip.trim(), Some(p.trim())),
        None => (trimmed, None),
    };
    let mut octets = [0u8; 4];
    let mut count = 0usize;
    for part in ip_part.split('.') {
        if count >= 4 {
            return None;
        }
        octets[count] = part.parse::<u8>().ok()?;
        count += 1;
    }
    if count != 4 {
        return None;
    }
    let ip_host = u32::from_be_bytes(octets);
    let conn_port = inline_port
        .and_then(|p| p.parse::<u16>().ok())
        .or_else(|| port.trim().parse::<u16>().ok())
        .unwrap_or(0);
    Some((ip_host, conn_port))
}

/// Exact stock map-prefix filter (`UUI_ListSessions::OnFoundSession` / `RefreshSlotButtons`).
/// Known prefixes map to DLC codes 1..=14. Unknown/custom mod maps return `None` and
/// PASS for all `dlc_type` values (matching ARK's exact behavior).
pub(crate) fn classify_map_dlc(map_name: &str) -> Option<i32> {
    let lower = map_name.to_ascii_lowercase();
    const PREFIXES: [(&str, i32); 14] = [
        ("theisland", 1),
        ("thecenter", 2),
        ("ragnarok", 3),
        ("lostisland", 4),
        ("fjordur", 5),
        ("crystalisles", 6),
        ("valguero", 7),
        ("scorchedearth", 8),
        ("aberration", 9),
        ("extinction", 10),
        ("genesis", 11),
        ("gen2", 12),
        ("pgark", 13),
        ("aquatica", 14),
    ];
    for (prefix, code) in PREFIXES {
        if lower.starts_with(prefix) {
            return Some(code);
        }
    }
    None
}

pub(crate) fn passes_map_filter(map_name: &str, dlc_type: i32) -> bool {
    if dlc_type == 0 {
        return true;
    }
    match classify_map_dlc(map_name) {
        Some(code) => code == dlc_type,
        None => true,
    }
}

pub(crate) fn passes_gamemode_filter(is_pve: bool, gamemode_type: i32) -> bool {
    match gamemode_type {
        1 => !is_pve,
        2 => is_pve,
        _ => true,
    }
}

/// Exact stock version suffix parser (`AddSessionEntry` at `0x0155e23c`..`0x0155ed2a`).
/// Input: `"Noisemakerjon - TheIsland - (v361.8)"`, `lobby_build_id`.
/// Returns `(display_name, build_str, major_build)`.
pub(crate) fn parse_session_version(game_name: &str, lobby_build_id: i32) -> (String, String, i32) {
    if game_name.ends_with(')') {
        if let Some(pos) = game_name.rfind(" - (v") {
            if pos + 7 < game_name.len() {
                let ver = &game_name[pos + 5..game_name.len() - 1];
                let mut parts = ver.split('.');
                if let (Some(p0), Some(p1), None) = (parts.next(), parts.next(), parts.next()) {
                    if !p0.is_empty()
                        && !p1.is_empty()
                        && p0.bytes().all(|b| b.is_ascii_digit())
                        && p1.bytes().all(|b| b.is_ascii_digit())
                    {
                        if let Ok(major) = p0.parse::<i32>() {
                            return (game_name[..pos].to_string(), ver.to_string(), major);
                        }
                    }
                }
            }
        }
    }
    if lobby_build_id > 0 {
        return (game_name.to_string(), lobby_build_id.to_string(), lobby_build_id);
    }
    (game_name.to_string(), String::new(), 0)
}

/// ASCII case-insensitive substring check without allocating.
pub(crate) fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Natural string-number comparison matching ARK's `CustomStringNumberCompare`
/// (case-insensitive ASCII text, numeric comparison on embedded digit runs).
pub(crate) fn natural_compare(a: &str, b: &str) -> CmpOrdering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let mut ai = i;
            while ai < ab.len() && ab[ai] == b'0' {
                ai += 1;
            }
            let mut a_end = ai;
            while a_end < ab.len() && ab[a_end].is_ascii_digit() {
                a_end += 1;
            }
            let mut bj = j;
            while bj < bb.len() && bb[bj] == b'0' {
                bj += 1;
            }
            let mut b_end = bj;
            while b_end < bb.len() && bb[b_end].is_ascii_digit() {
                b_end += 1;
            }
            let a_sig = &ab[ai..a_end];
            let b_sig = &bb[bj..b_end];
            match a_sig.len().cmp(&b_sig.len()).then_with(|| a_sig.cmp(b_sig)) {
                CmpOrdering::Equal => {
                    // Preserve deterministic tie-break on leading zero count only after suffix
                    i = a_end;
                    j = b_end;
                }
                ord => return ord,
            }
        } else {
            let ca = ab[i].to_ascii_lowercase();
            let cb = bb[j].to_ascii_lowercase();
            match ca.cmp(&cb) {
                CmpOrdering::Equal => {
                    i += 1;
                    j += 1;
                }
                ord => return ord,
            }
        }
    }
    ab.len().cmp(&bb.len())
}

/// Compact representation of a filtered row ready for sorting and UI materialization.
#[derive(Clone, Debug)]
pub(crate) struct RowSpec {
    pub raw_idx: usize,
    pub display_name: String,
    pub build_str: String,
    pub map_name: String,
    pub day_time: String,
    pub unique_id: String,
    pub num_players: i32,
    pub max_players: i32,
    pub ping: i32,
    pub tc_id: u64,
    pub is_fav: bool,
    pub is_last_played: bool,
    pub is_pinned: bool,
    pub is_official_row: bool,
    pub has_password: bool,
    pub identifier: [u8; 16],
}

/// Exact comparator matching all 8 stock `SortList` comparators verified in `ShooterGame.exe`:
/// - `is_last_played == true` is ALWAYS pinned first regardless of `sort_asc`.
/// - then our own servers (`is_pinned`), then everything else.
/// - `sort_type == 0` (Name): `sort_asc=true` -> ascending, `false` -> descending.
/// - `sort_type == 1` (Players): non-TC (`tc_id == 0`) BEFORE TC (`tc_id != 0`), then
///   **`sort_asc=true` -> DESCENDING (fullest first)**, `false` -> ASCENDING (verified at
///   `0x01556a70` vs `0x01556b20`!).
/// - `sort_type == 2` (Ping): non-TC BEFORE TC, then `sort_asc=true` -> ascending (lowest
///   ping first), `false` -> descending.
/// - `sort_type == 3` (Day): `sort_asc=true` -> natural ascending, `false` -> descending.
pub(crate) fn compare_rows(a: &RowSpec, b: &RowSpec, sort_type: i32, sort_asc: bool) -> CmpOrdering {
    match (a.is_last_played, b.is_last_played) {
        (true, false) => return CmpOrdering::Less,
        (false, true) => return CmpOrdering::Greater,
        _ => {}
    }
    match (a.is_pinned, b.is_pinned) {
        (true, false) => return CmpOrdering::Less,
        (false, true) => return CmpOrdering::Greater,
        _ => {}
    }
    let ord = match sort_type {
        1 => {
            let tc_ord = (a.tc_id != 0).cmp(&(b.tc_id != 0));
            if tc_ord != CmpOrdering::Equal {
                return tc_ord;
            }
            if sort_asc {
                b.num_players.cmp(&a.num_players)
            } else {
                a.num_players.cmp(&b.num_players)
            }
        }
        2 => {
            let tc_ord = (a.tc_id != 0).cmp(&(b.tc_id != 0));
            if tc_ord != CmpOrdering::Equal {
                return tc_ord;
            }
            if sort_asc {
                a.ping.cmp(&b.ping)
            } else {
                b.ping.cmp(&a.ping)
            }
        }
        3 => {
            let c = natural_compare(&a.day_time, &b.day_time);
            if sort_asc { c } else { c.reverse() }
        }
        _ => {
            let c = natural_compare(&a.display_name, &b.display_name);
            if sort_asc { c } else { c.reverse() }
        }
    };
    ord.then_with(|| a.raw_idx.cmp(&b.raw_idx))
}

#[derive(Clone, Debug)]
pub(crate) struct FilterParams<'a> {
    pub search_type: i32,
    pub dlc_type: i32,
    pub gamemode_type: i32,
    pub show_protected: bool,
    pub search_text: &'a str,
    pub client_build_id: i32,
    pub show_hidden_servers: bool,
    pub official_ips: Option<&'a HashSet<String>>,
    pub last_joined_name: Option<&'a str>,
    /// Our own server host: its servers are listed first and never hidden for having a password.
    pub pinned_host: Option<&'a str>,
}

/// What a session that passes the filters shows as.
#[derive(Debug, PartialEq)]
pub(crate) struct Passed {
    pub display_name: String,
    pub build_str: String,
    pub unique_id: String,
    pub is_last_played: bool,
    pub is_pinned: bool,
}

/// Evaluates whether one session passes all active browser filters and computes how it shows.
#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_session_fields(
    params: &FilterParams<'_>,
    raw_game_name: &str,
    map_name: &str,
    host_addr: &str,
    host_addr_with_port: &str,
    session_id: &str,
    is_official_flag: bool,
    is_legacy: bool,
    has_password: bool,
    is_pve: bool,
    lobby_build_id: i32,
) -> Option<Passed> {
    let is_pinned = params.pinned_host.is_some_and(|h| h == host_addr);
    // 1. Official / Official Legacy flags
    if params.search_type == 0 && is_official_flag && is_legacy {
        return None;
    }
    if params.search_type == 8 && !is_legacy {
        return None;
    }
    // 2. Game mode (PvP / PvE) and Map/DLC prefix
    if !passes_gamemode_filter(is_pve, params.gamemode_type) {
        return None;
    }
    if !passes_map_filter(map_name, params.dlc_type) {
        return None;
    }
    // 3. Search box substring against raw GameName (matches stock AddSessionEntry)
    if !params.search_text.is_empty() && !contains_ascii_ci(raw_game_name, params.search_text) {
        return None;
    }
    // 4. Version / major build match
    let (display_name, build_str, major_build) = parse_session_version(raw_game_name, lobby_build_id);
    if major_build != 0 && params.client_build_id != 0 && major_build != params.client_build_id {
        return None;
    }
    // 5. Password Protected checkbox (only active on Unofficial=1 and Unofficial PC=7);
    //    our own servers all have a join password and show either way.
    if (params.search_type == 1 || params.search_type == 7) && !is_pinned {
        if params.show_protected && !has_password {
            return None;
        }
        if !params.show_protected && has_password {
            return None;
        }
    }
    // 6. Official IP whitelist (only when search_type == 0)
    if params.search_type == 0 {
        if let Some(ips) = params.official_ips {
            if !ips.contains(host_addr) {
                return None;
            }
        }
    }
    // 7. "OfficialHidden" filter
    if !params.show_hidden_servers && display_name.eq_ignore_ascii_case("OfficialHidden") {
        return None;
    }
    // 8. Unique dedupe key (SessionId for Non-Dedicated=6, else HostAddrWithPort)
    let unique_id = if params.search_type == 6 {
        session_id.to_string()
    } else {
        host_addr_with_port.to_string()
    };
    let is_last_played = params
        .last_joined_name
        .is_some_and(|last| !last.is_empty() && display_name == last);
    Some(Passed { display_name, build_str, unique_id, is_last_played, is_pinned })
}

// ---------------------------------------------------------------------------
// Fix 1: O(1) Steam Favorites set (`FOnlineSessionSteam` vtable)
// All `ISteamMatchmaking::GetFavoriteGame` IPC runs strictly OFF the game thread.
// ---------------------------------------------------------------------------
fn read_favorites_from_steam_bg() {
    let imp = IMP_STEAM_MATCHMAKING_ADDR.load(Ordering::Relaxed);
    if imp == 0 {
        return;
    }
    let get_mm_ptr = unsafe { *(imp as *const usize) };
    if get_mm_ptr == 0 {
        return;
    }
    let get_mm: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(get_mm_ptr) };
    let mm = unsafe { get_mm() };
    if mm.is_null() {
        return;
    }
    let vt = unsafe { *(mm as *const *const usize) };
    if vt.is_null() {
        return;
    }
    type GetFavCountFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type GetFavGameFn = unsafe extern "C" fn(
        *mut c_void,
        i32,
        *mut u32,
        *mut u32,
        *mut u16,
        *mut u16,
        *mut u32,
        *mut u32,
    ) -> bool;
    let get_count: GetFavCountFn = unsafe { std::mem::transmute(*vt.add(0)) };
    let get_game: GetFavGameFn = unsafe { std::mem::transmute(*vt.add(1)) };

    let t0 = Instant::now();
    let count = unsafe { get_count(mm) }.max(0);
    let mut set = HashSet::with_capacity((count as usize).min(256));
    for i in 0..count {
        let mut app_id = 0u32;
        let mut ip = 0u32;
        let mut conn_port = 0u16;
        let mut query_port = 0u16;
        let mut flags = 0u32;
        let mut last_played = 0u32;
        if unsafe {
            get_game(
                mm,
                i,
                &mut app_id,
                &mut ip,
                &mut conn_port,
                &mut query_port,
                &mut flags,
                &mut last_played,
            )
        } && (flags & STEAM_FAV_FLAG_FAVORITE) != 0
        {
            set.insert((ip, conn_port, query_port));
        }
    }
    let fav_len = set.len();
    let arc = Arc::new(set);
    if let Ok(mut g) = FAV_CACHE.lock() {
        *g = Some(arc);
    }
    FAV_STAR_SYNC_NEEDED.store(true, Ordering::Release);
    log_step(
        "fav_sync_bg",
        t0.elapsed().as_micros() as u64,
        &format!("steam_total={count} favorites={fav_len}"),
    );
}

/// Triggers ONE off-thread read of Steam's favorites/history list if one is not
/// already running. Never blocks the game thread or calls `steamclient64` on it.
fn trigger_favorites_refresh_async() {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if IMP_STEAM_MATCHMAKING_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    if FAV_REFRESH_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    if std::thread::Builder::new()
        .name("ark-fav-sync".into())
        .spawn(|| {
            read_favorites_from_steam_bg();
            FAV_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
        })
        .is_err()
    {
        FAV_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Called from `bench::engine_tick` on the client: kicks off a single background
/// favorites read once Steam is up so the set is already warm before Join ARK opens.
pub(crate) fn on_game_tick() {
    GAME_TID.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Ordering::Relaxed);
    let pending = PENDING_UI.swap(0, Ordering::AcqRel) as *mut c_void;
    if !pending.is_null() && ENABLED.load(Ordering::Relaxed) {
        unsafe { ui_on_found_impl(pending) };
    }
    let active = ACTIVE_UI.load(Ordering::Relaxed) as *mut c_void;
    if let (false, true, Some(h)) = (active.is_null(), ENABLED.load(Ordering::Relaxed), HELPERS.get()) {
        // The Steam search paused with a screen to spare: sort what is in, as the end of a
        // stock search does.
        let paused = LIST_PAUSES.load(Ordering::Acquire);
        if LIST_PAUSES_SORTED.swap(paused, Ordering::AcqRel) != paused {
            unsafe { hook_ui_refresh_slots(active) };
        }
        unsafe { grow_rows(h, active) };
    }
    if !ENABLED.load(Ordering::Relaxed) || FAV_BOOT_WARMED.load(Ordering::Relaxed) {
        return;
    }
    let imp = IMP_STEAM_MATCHMAKING_ADDR.load(Ordering::Relaxed);
    if imp == 0 {
        return;
    }
    let get_mm_ptr = unsafe { *(imp as *const usize) };
    if get_mm_ptr == 0 {
        return;
    }
    let get_mm: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(get_mm_ptr) };
    if unsafe { get_mm() }.is_null() {
        return;
    }
    if !FAV_BOOT_WARMED.swap(true, Ordering::AcqRel) {
        trigger_favorites_refresh_async();
    }
}

/// Non-blocking O(1) lookup against the off-thread favorites snapshot.
/// Never calls into `steamclient64` on the game thread.
fn is_favorite_fast(host: &str, port: &str, query_port: i32) -> bool {
    let Some((ip, conn_port)) = parse_host_port(host, port) else {
        return false;
    };
    let qp = query_port.clamp(0, u16::MAX as i32) as u16;
    let snap = FAV_CACHE.try_lock().ok().and_then(|g| g.clone());
    match snap {
        Some(set) => set.contains(&(ip, conn_port, qp)),
        None => {
            trigger_favorites_refresh_async();
            false
        }
    }
}

unsafe extern "system" fn hook_steam_add_fav(
    this: *mut c_void,
    host: *mut FString,
    port: *mut FString,
    query_port: i32,
) {
    let parsed = parse_host_port(&read_fstring(host), &read_fstring(port));
    let orig = STEAM_ADD_FAV_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut FString, *mut FString, i32) =
            unsafe { std::mem::transmute(orig) };
        unsafe { f(this, host, port, query_port) };
    }
    if let Some((ip, conn_port)) = parsed {
        if let Ok(mut g) = FAV_CACHE.lock() {
            if let Some(arc) = g.as_mut() {
                Arc::make_mut(arc).insert((ip, conn_port, query_port.clamp(0, u16::MAX as i32) as u16));
            }
        }
    }
}

unsafe extern "system" fn hook_steam_rem_fav(
    this: *mut c_void,
    host: *mut FString,
    port: *mut FString,
    query_port: i32,
) {
    let parsed = parse_host_port(&read_fstring(host), &read_fstring(port));
    let orig = STEAM_REM_FAV_ORIG.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut FString, *mut FString, i32) =
            unsafe { std::mem::transmute(orig) };
        unsafe { f(this, host, port, query_port) };
    }
    if let Some((ip, conn_port)) = parsed {
        if let Ok(mut g) = FAV_CACHE.lock() {
            if let Some(arc) = g.as_mut() {
                Arc::make_mut(arc).remove(&(ip, conn_port, query_port.clamp(0, u16::MAX as i32) as u16));
            }
        }
    }
}

unsafe extern "system" fn hook_steam_is_fav(
    this: *mut c_void,
    host: *mut FString,
    port: *mut FString,
    query_port: i32,
) -> bool {
    let t0 = Instant::now();
    let res = if ENABLED.load(Ordering::Relaxed) {
        let h_str = read_fstring(host);
        let p_str = read_fstring(port);
        // MSVC x64 by-value FString parameters are caller-copied and callee-destroyed.
        unsafe {
            free_fstring_in_place(host);
            free_fstring_in_place(port);
        }
        is_favorite_fast(&h_str, &p_str, query_port)
    } else {
        let orig = STEAM_IS_FAV_ORIG.load(Ordering::Acquire);
        if orig != 0 {
            let f: unsafe extern "system" fn(*mut c_void, *mut FString, *mut FString, i32) -> bool =
                unsafe { std::mem::transmute(orig) };
            unsafe { f(this, host, port, query_port) }
        } else {
            false
        }
    };
    let us = t0.elapsed().as_micros() as u64;
    if let Ok(mut s) = STREAM_STATS.try_lock() {
        s.fav_calls += 1;
        s.fav_total_us += us;
    }
    res
}

// ---------------------------------------------------------------------------
// Engine call wrappers
// ---------------------------------------------------------------------------
unsafe fn ui_get_game_session(ui: *mut c_void) -> *mut c_void {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_GET_GAME_SESSION))) };
    unsafe { f(ui) }
}

unsafe fn ui_get_world(ui: *mut c_void) -> *mut c_void {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_GET_WORLD))) };
    unsafe { f(ui) }
}

unsafe fn ui_get_dlc_search_type(ui: *mut c_void) -> i32 {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> i32 =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_GET_DLC_SEARCH_TYPE))) };
    unsafe { f(ui) }
}

unsafe fn ui_set_controls_enabled(ui: *mut c_void, enabled: bool) {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_SET_CONTROLS_ENABLED))) };
    unsafe { f(ui, enabled) }
}

unsafe fn ui_clicked_button(ui: *mut c_void, btn: *mut c_void) {
    let vt = unsafe { *(ui as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(*(vt.byte_add(UI_VT_CLICKED_BUTTON))) };
    unsafe { f(ui, btn) }
}

unsafe fn row_set_selected(row: *mut c_void, selected: bool) {
    let vt = unsafe { *(row as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void, bool) =
        unsafe { std::mem::transmute(*(vt.byte_add(ROW_VT_SET_SELECTED))) };
    unsafe { f(row, selected) }
}

unsafe fn row_is_selected(row: *mut c_void) -> bool {
    let vt = unsafe { *(row as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> bool =
        unsafe { std::mem::transmute(*(vt.byte_add(ROW_VT_IS_SELECTED))) };
    unsafe { f(row) }
}

unsafe fn row_get_button(row: *mut c_void) -> *mut c_void {
    let vt = unsafe { *(row as *const *const usize) };
    let f: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(*(vt.byte_add(ROW_VT_GET_BUTTON))) };
    unsafe { f(row) }
}

unsafe fn read_editbox_text(h: &Helpers, editbox: *mut c_void) -> String {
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

unsafe fn read_official_ips(h: &Helpers) -> HashSet<String> {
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

unsafe fn read_last_joined_name(h: &Helpers, search_type: i32) -> Option<String> {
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
unsafe fn trim_scrollbox_tail(h: &Helpers, ui: *mut c_void, want: usize) {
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
            if want == 0 && !sscroll.is_null() {
                unsafe { *(sscroll.byte_add(SSCROLLBOX_DESIRED_OFFSET_OFF) as *mut f32) = 0.0 };
                let set_off: unsafe extern "system" fn(*mut c_void, f32) =
                    unsafe { std::mem::transmute(h.scrollbox_set_offset) };
                unsafe { set_off(scrollbox, 0.0) };
            }
        } else if want == 0 {
            let clear_children: unsafe extern "system" fn(*mut c_void) =
                unsafe { std::mem::transmute(h.panel_clear_children) };
            unsafe { clear_children(scrollbox) };
        }
    }
    entries.num = want as i32;
}

// ---------------------------------------------------------------------------
// Row creation and in-place reuse helpers
// ---------------------------------------------------------------------------
unsafe fn populate_row_widget(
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

unsafe fn create_and_append_row_widget(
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
unsafe fn gather_filter_context(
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

unsafe fn eval_raw_session(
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
unsafe extern "system" fn hook_gs_on_found(gs: *mut c_void) {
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

    let last_raw = GS_RAW_CURSORS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&(gs as usize)).copied()))
        .unwrap_or(0);

    let delta = if orig_num <= 0 || last_raw <= 0 || orig_num < last_raw || orig_data.is_null() {
        // Fresh search or reset: let stock parse from 0 cleanly.
        unsafe { orig(gs) };
        if let Ok(mut g) = GS_RAW_CURSORS.lock() {
            g.get_or_insert_with(HashMap::new).insert(gs as usize, orig_num.max(0));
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
            g.get_or_insert_with(HashMap::new).insert(gs as usize, orig_num);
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
unsafe extern "system" fn hook_ui_remove_all(ui: *mut c_void) {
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
unsafe extern "system" fn hook_ui_on_found(ui: *mut c_void) {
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
unsafe fn build_rows(h: &Helpers, ui: *mut c_void, rows: &[(RowSpec, OwnedSession)], show_build_col: bool) {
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
unsafe fn publish_list_need(ui: *mut c_void, gs: *mut c_void) {
    if ACTIVE_UI.load(Ordering::Relaxed) != ui as usize {
        return;
    }
    let raw = GS_RAW_CURSORS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&(gs as usize)).copied()))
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
unsafe fn grow_rows(h: &Helpers, ui: *mut c_void) {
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

unsafe fn ui_on_found_impl(ui: *mut c_void) {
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
    let show_hidden = SHOW_HIDDEN_SERVERS.load(Ordering::Relaxed);
    let show_build_col = unsafe { *(ui.byte_add(UI_SHOW_BUILD_COL) as *const u8) } != 0;

    let mut start_idx = {
        let mut g = UI_STATES.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(HashMap::new).entry(ui as usize).or_default();
        if st.last_search_type != search_type {
            st.consumed_count = 0;
            st.seen_keys.clear();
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
    // Our servers (and the last played) go on top at once: rows are appended in arrival
    // order while streaming, so the first of ours re-sorts the list instead of waiting.
    if on_top > 0 {
        let rows = unsafe { (*(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray)).num.max(0) } as usize;
        if rows != on_top {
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
unsafe extern "system" fn hook_ui_refresh_slots(ui: *mut c_void) {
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

    // 6. Build rows down to the target (and the rows the player picked); the rest wait for
    //    a scroll. Reuse existing EntryWidgets[0..min(have, want)] in place; trim tail in O(K).
    let target = UI_STATES
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&(ui as usize)).map(UiWidgetState::target)))
        .unwrap_or(2 * FIRST_SCREEN_ROWS);
    let picked = filtered
        .iter()
        .rposition(|(spec, _)| {
            selected_uid.as_deref() == Some(spec.unique_id.as_str())
                || password_guid.is_some_and(|g| g == spec.identifier)
                || waiting_guid.is_some_and(|g| g == spec.identifier)
        })
        .map_or(0, |i| i + 1);
    let unbuilt = filtered.split_off(target.max(picked).min(filtered.len()));
    let listed = filtered.len() + unbuilt.len();
    let want = filtered.len();
    let reuse_n = existing_len.min(want);
    let mut updated_rows = 0usize;
    let mut skipped_rows = 0usize;
    let mut created_rows = 0usize;
    let mut new_pw_idx: i32 = -1;
    let mut new_wait_idx: i32 = -1;
    let mut matched_sel_idx: Option<usize> = None;

    {
        for (i, (spec, sd)) in filtered.iter().enumerate() {
            let raw_sd = sd.as_ptr();
            let row = if i < reuse_n {
                let entries_now = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
                let r = unsafe { *(entries_now.data as *const *mut c_void).add(i) };
                if unsafe { populate_row_widget(h, r, raw_sd, spec, show_build_col, false) } {
                    updated_rows += 1;
                } else {
                    skipped_rows += 1;
                }
                r
            } else {
                created_rows += 1;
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
            if matched_sel_idx.is_none() && selected_uid.as_deref() == Some(spec.unique_id.as_str()) {
                matched_sel_idx = Some(i);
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

    // 7. Restore selection cleanly (only toggling rows whose selection state changes).
    let final_entries = unsafe { *(ui.byte_add(UI_ENTRY_WIDGETS) as *const RawTArray) };
    let final_len = final_entries.num.max(0) as usize;
    if final_len == 0 {
        unsafe { ui_set_controls_enabled(ui, false) };
    } else if !final_entries.data.is_null() {
        let target_sel = matched_sel_idx.unwrap_or(0).min(final_len - 1);
        let rows = unsafe { std::slice::from_raw_parts(final_entries.data as *const *mut c_void, final_len) };
        for (i, &r) in rows.iter().enumerate() {
            if r.is_null() {
                continue;
            }
            let is_sel = unsafe { row_is_selected(r) };
            let want_sel = i == target_sel;
            if is_sel != want_sel {
                unsafe { row_set_selected(r, want_sel) };
            }
        }
        // Sync Favorites / Join button labels with the selected row.
        let sel_row = rows[target_sel];
        if !sel_row.is_null() {
            unsafe { sync_selection_buttons(h, ui, sel_row, target_sel as i32) };
        }
    }

    // Update incremental state so subsequent OnFoundSession packets know where we are.
    if let Ok(mut g) = UI_STATES.lock() {
        let st = g.get_or_insert_with(HashMap::new).entry(ui as usize).or_default();
        st.consumed_count = total_num as i32;
        st.seen_keys = seen;
        st.last_search_type = search_type;
        st.target = st.target().max(want);
        st.unbuilt = unbuilt.into();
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
unsafe extern "system" fn hook_ui_on_text_changed(ui: *mut c_void, text: *const c_void) {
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
    unsafe { hook_ui_refresh_slots(ui) };
    log_step("search_changed", t0.elapsed().as_micros() as u64, "instant");
}

unsafe extern "system" fn hook_ui_on_text_committed(ui: *mut c_void, text: *const c_void, commit_method: i32) {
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
        // Servers are asked as the list scrolls, so Enter asks Steam for that name directly.
        unsafe { hook_ui_find_sessions(ui) };
        log_step("search_enter", t0.elapsed().as_micros() as u64, "new search by name");
    }
}

// ---------------------------------------------------------------------------
// Fix 7: O(1) `UUI_ListSessions::SlotButtonSelected`
// ---------------------------------------------------------------------------
unsafe fn sync_selection_buttons(h: &Helpers, ui: *mut c_void, row: *mut c_void, idx: i32) {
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
}

unsafe extern "system" fn hook_ui_slot_selected(ui: *mut c_void, clicked_btn: *mut c_void) {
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
unsafe extern "system" fn hook_ui_get_session_result(
    ui: *mut c_void,
    out_sret: *mut c_void,
    data: *mut c_void,
) -> *mut c_void {
    let t0 = Instant::now();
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
unsafe fn sync_existing_row_fav_stars(h: &Helpers, ui: *mut c_void) {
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
unsafe extern "system" fn hook_ui_add_to_viewport(ui: *mut c_void) {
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

unsafe extern "system" fn hook_ui_remove_from_viewport(ui: *mut c_void) {
    let _ = PENDING_UI.compare_exchange(ui as usize, 0, Ordering::AcqRel, Ordering::Relaxed);
    let _ = ACTIVE_UI.compare_exchange(ui as usize, 0, Ordering::AcqRel, Ordering::Relaxed);
    let _ = LIVE_UI.compare_exchange(ui as usize, 0, Ordering::AcqRel, Ordering::Relaxed);
    flush_stream_stats("close_browser");
    if let Ok(mut g) = UI_STATES.lock() {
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

unsafe extern "system" fn hook_ui_find_sessions(ui: *mut c_void) {
    let t0 = Instant::now();
    flush_stream_stats("new_search");
    if ENABLED.load(Ordering::Relaxed) && crate::bench::has_pending_ipc_join() {
        log_step("find_sessions_skipped", t0.elapsed().as_micros() as u64, "pending_ipc_join");
        return;
    }
    SEARCH_START_MS.store(crate::diag::elapsed_ms().max(1), Ordering::Release);
    ACTIVE_UI.store(ui as usize, Ordering::Release);
    LIST_SEEN.store(0, Ordering::Relaxed);
    LIST_SHOWN.store(0, Ordering::Relaxed);
    LIST_WANT.store(3 * FIRST_SCREEN_ROWS, Ordering::Relaxed);
    if let (false, Some(h)) = (ui.is_null(), HELPERS.get()) {
        let editbox = unsafe { *(ui.byte_add(UI_FIND_TEXT_FIELD) as *const *mut c_void) };
        *SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()) = unsafe { read_editbox_text(h, editbox) };
    }
    if !ui.is_null() {
        let gs = unsafe { ui_get_game_session(ui) };
        if !gs.is_null() {
            if let Ok(mut g) = GS_RAW_CURSORS.lock() {
                g.get_or_insert_with(HashMap::new).insert(gs as usize, 0);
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
static FS_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static FS_CREATE_QUERY_ORIG: AtomicUsize = AtomicUsize::new(0);
static FS_PARSE_RESULT: AtomicUsize = AtomicUsize::new(0);
static PINNED_HOST: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
/// Ms (diag clock) when the current Join ARK search started; 0 once our first row is shown.
static SEARCH_START_MS: AtomicU64 = AtomicU64::new(0);
/// Ms (diag clock) when the Steam query of the current search was sent.
static SEARCH_QUERY_MS: AtomicU64 = AtomicU64::new(0);
/// The search box text when the current search started; Steam's master narrows by it.
static SEARCH_NAME: Mutex<String> = Mutex::new(String::new());
/// Our servers' rules queries still in the task's PendingSearchResults.
static PIN_PENDING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

unsafe fn fs_pending(task: usize) -> &'static [usize] {
    let arr = unsafe { &*((task + FS_PENDING) as *const RawTArray) };
    if arr.data.is_null() || arr.num <= 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(arr.data as *const usize, arr.num as usize) }
}

/// Steam's `name_match` value for search box text: `*text*`, without the master's separators.
pub(crate) fn name_match_value(text: &str) -> Option<String> {
    let clean: String = text.trim().chars().filter(|&c| c != '\\' && c != '*' && !c.is_control()).collect();
    (!clean.is_empty()).then(|| format!("*{}*", clean.chars().take(MM_KV_LEN - 3).collect::<String>()))
}

fn pinned_host() -> Option<&'static str> {
    PINNED_HOST.get().and_then(|h| h.as_deref())
}

#[derive(Clone, Copy)]
struct PinQuery {
    task: usize,
    mms: usize,
    req: usize,
    app_id: u32,
    started_ms: u64,
    answered: u32,
    done: bool,
}
static PIN_QUERY: Mutex<Option<PinQuery>> = Mutex::new(None);

type ListCallback = unsafe extern "system" fn(*const c_void, *mut c_void, i32);
/// An `ISteamMatchmakingServerListResponse`: ServerResponded, ServerFailedToRespond, RefreshComplete.
#[repr(C)]
struct ListResponse {
    vt: &'static [ListCallback; 3],
}
static PIN_RESPONSE_VT: [ListCallback; 3] = [pin_server_responded, pin_server_failed, pin_refresh_complete];
static PIN_RESPONSE: ListResponse = ListResponse { vt: &PIN_RESPONSE_VT };

unsafe fn mms_fn(mms: usize, slot: usize) -> usize {
    unsafe { *((*(mms as *const usize)) as *const usize).byte_add(slot) }
}

unsafe extern "system" fn pin_server_responded(_this: *const c_void, req: *mut c_void, server: i32) {
    let Some(q) = *PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let parse = FS_PARSE_RESULT.load(Ordering::Acquire);
    if q.req != req as usize || q.done || parse == 0 || unsafe { *((q.task + FS_IS_COMPLETE) as *const u8) } != 0 {
        return;
    }
    let details: unsafe extern "system" fn(usize, *mut c_void, i32) -> *const u8 =
        unsafe { std::mem::transmute(mms_fn(q.mms, MMS_VT_DETAILS)) };
    let item = unsafe { details(q.mms, req, server) };
    // The same checks the stock ServerResponded makes before parsing.
    if item.is_null()
        || unsafe { *item.add(GSI_DO_NOT_REFRESH) } != 0
        || unsafe { *(item.add(GSI_APP_ID) as *const u32) } != q.app_id
    {
        return;
    }
    let parse: unsafe extern "system" fn(usize, *const u8) = unsafe { std::mem::transmute(parse) };
    let before = unsafe { fs_pending(q.task) }.len();
    unsafe { parse(q.task, item) };
    let after = unsafe { fs_pending(q.task) };
    if after.len() > before {
        PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(after[after.len() - 1]);
    }
    if let Some(cur) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        cur.answered += 1;
    }
}

unsafe extern "system" fn pin_server_failed(_this: *const c_void, _req: *mut c_void, _server: i32) {}

unsafe extern "system" fn pin_refresh_complete(_this: *const c_void, req: *mut c_void, _response: i32) {
    if let Some(q) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        if q.req == req as usize {
            q.done = true;
            // Released from the task's next Tick, outside Steam's callback.
        }
    }
}

/// Cancels (if still running) and frees our host query.
unsafe fn release_pin_query(q: &PinQuery) {
    let release: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(mms_fn(q.mms, MMS_VT_RELEASE)) };
    if !q.done {
        let cancel: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(mms_fn(q.mms, MMS_VT_CANCEL)) };
        unsafe { cancel(q.mms, q.req) };
    }
    unsafe { release(q.mms, q.req) };
    let ms = crate::diag::elapsed_ms().saturating_sub(q.started_ms);
    let state = if q.done { "answered" } else { "cancelled" };
    log_step("pinned_query", ms * 1000, &format!("{state}: {} servers", q.answered));
}

unsafe extern "system" fn hook_fs_create_query(task: usize, out_filters: *mut *mut u8, out_num: *mut i32) {
    let orig: unsafe extern "system" fn(usize, *mut *mut u8, *mut i32) =
        unsafe { std::mem::transmute(FS_CREATE_QUERY_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(task, out_filters, out_num) };
    // Only the internet list; history, favorites, friends, LAN and direct-join queries stay stock.
    if !ENABLED.load(Ordering::Relaxed) || unsafe { *((task + FS_QUERY_FLAGS) as *const [u8; 5]) } != [0; 5] {
        return;
    }
    // Fed on demand only when a list is open to say what it shows.
    let fed = FS_RESPONDED_ORIG.load(Ordering::Acquire) != 0 && ACTIVE_UI.load(Ordering::Relaxed) != 0;
    *FEED.lock().unwrap_or_else(|e| e.into_inner()) = fed.then(|| Feed {
        task,
        mms: unsafe { *((task + FS_MM_SERVERS) as *const usize) },
        ..Feed::default()
    });
    PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    SEARCH_QUERY_MS.store(crate::diag::elapsed_ms(), Ordering::Relaxed);
    // Enter in the search box asks the master for that name, so a server far down the
    // unqueried part of the list is found without scrolling to it.
    let name = name_match_value(&SEARCH_NAME.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(name) = name.as_deref() {
        let n = unsafe { (*out_num).max(0) } as usize;
        let grown = unsafe { fmemory_malloc((n + 1) * 2 * MM_KV_LEN) } as *mut u8;
        if !grown.is_null() {
            unsafe {
                std::ptr::write_bytes(grown, 0, 2 * MM_KV_LEN);
                std::ptr::copy_nonoverlapping(b"name_match".as_ptr(), grown, 10);
                std::ptr::copy_nonoverlapping(name.as_ptr(), grown.add(MM_KV_LEN), name.len());
                let old = *out_filters;
                if n > 0 && !old.is_null() {
                    std::ptr::copy_nonoverlapping(old, grown.add(2 * MM_KV_LEN), n * 2 * MM_KV_LEN);
                }
                if !old.is_null() {
                    fmemory_free(old.cast());
                }
                *out_filters = grown;
                *out_num = (n + 1) as i32;
            }
            log_step("search_name", 0, &format!("name_match={name}"));
        }
    }
    let Some(host) = pinned_host() else {
        return;
    };
    if let Some(old) = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).take() {
        unsafe { release_pin_query(&old) };
    }
    let mms = unsafe { *((task + FS_MM_SERVERS) as *const usize) };
    let oss = unsafe { *((task + FS_SUBSYSTEM) as *const usize) };
    if mms == 0 || oss == 0 {
        return;
    }
    let app_id = unsafe { *((oss + OSS_STEAM_APP_ID) as *const u32) };
    let n = unsafe { (*out_num).max(0) } as usize;
    let stock = unsafe { *out_filters };
    // [gameaddr=<host>] + the stock filters: the same servers the stock search wants, ours only.
    let mut filters = vec![0u8; (n + 1) * 2 * MM_KV_LEN];
    filters[..8].copy_from_slice(b"gameaddr");
    filters[MM_KV_LEN..MM_KV_LEN + host.len().min(MM_KV_LEN - 1)]
        .copy_from_slice(&host.as_bytes()[..host.len().min(MM_KV_LEN - 1)]);
    if n > 0 && !stock.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(stock, filters.as_mut_ptr().add(2 * MM_KV_LEN), n * 2 * MM_KV_LEN) };
    }
    let mut list = filters.as_mut_ptr();
    let request: unsafe extern "system" fn(usize, u32, *mut *mut u8, u32, *const ListResponse) -> usize =
        unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_REQUEST_INTERNET)) };
    let req = unsafe { request(mms, app_id, &mut list, (n + 1) as u32, &PIN_RESPONSE) };
    if req != 0 {
        *PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()) = Some(PinQuery {
            task,
            mms,
            req,
            app_id,
            started_ms: crate::diag::elapsed_ms(),
            answered: 0,
            done: false,
        });
    }
    log_step("pinned_query_start", 0, &format!("host={host} filters={} req={}", n + 1, req != 0));
}

// ---------------------------------------------------------------------------
// Fix 10: ask Steam only about the servers the list shows. Stock, the master's whole list
// (~5,000 ARK servers) is pinged at once and every answer becomes a row. Here the query is
// paused (`CancelQuery`, the request and its list kept) once a screen more than the player
// sees is in, and `RefreshServer` asks the next unasked servers on that same list as they
// scroll, so the list ends up with the same servers, fetched as they are wanted. The search
// ends, as stock, once every server on the master's list has been asked.
// ---------------------------------------------------------------------------
/// The list the player has open (set by its search, cleared when it closes).
static ACTIVE_UI: AtomicUsize = AtomicUsize::new(0);
/// Raw search results the list has taken in, servers it lists, and servers it wants
/// (built rows and a screen more); written on the game thread, read by the search.
static LIST_SEEN: AtomicUsize = AtomicUsize::new(0);
static LIST_SHOWN: AtomicUsize = AtomicUsize::new(0);
static LIST_WANT: AtomicUsize = AtomicUsize::new(3 * FIRST_SCREEN_ROWS);
/// Times the search paused; the game thread sorts the list once per pause.
static LIST_PAUSES: AtomicU32 = AtomicU32::new(0);
static LIST_PAUSES_SORTED: AtomicU32 = AtomicU32::new(0);
static FS_RESPONDED_ORIG: AtomicUsize = AtomicUsize::new(0);
static FS_FAILED_ORIG: AtomicUsize = AtomicUsize::new(0);

/// The internet search being fed on demand.
#[derive(Default)]
struct Feed {
    task: usize,
    mms: usize,
    req: usize,
    paused: bool,
    /// Every server on the master's list has been asked.
    exhausted: bool,
    /// Servers (by list index) that answered or failed to.
    answered: Vec<bool>,
    in_flight: HashSet<i32>,
    answered_n: usize,
    /// First list index not yet looked at for asking.
    cursor: usize,
    asked: usize,
}
static FEED: Mutex<Option<Feed>> = Mutex::new(None);

/// Servers the list will show once what is in flight lands: `raw` results (and `pending`
/// rules queries) at the rate results have been shown, `asking` servers at the rate asked
/// servers have been (dead servers included, which take ~2 s to time out).
pub(crate) fn expected_shown(shown: usize, seen: usize, raw: usize, pending: usize, asking: usize, answered: usize) -> f64 {
    shown as f64
        + (raw.saturating_sub(seen) + pending) as f64 * pass_rate(shown, seen)
        + asking as f64 * pass_rate(shown, answered)
}

/// Share of results the list shows (filters, duplicates); never 0, so asking goes on.
pub(crate) fn pass_rate(shown: usize, seen: usize) -> f64 {
    (shown as f64 + 1.0) / (seen as f64 + 1.0)
}

fn note_answer(iface: usize, req: usize, server: i32) {
    let mut g = FEED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = g.as_mut().filter(|f| f.task + FS_RESPONSE == iface && (f.req == 0 || f.req == req)) {
        let i = server.max(0) as usize;
        if f.answered.len() <= i {
            f.answered.resize(i + 1, false);
        }
        if !f.answered[i] {
            f.answered[i] = true;
            f.answered_n += 1;
        }
        f.in_flight.remove(&server);
    }
}

unsafe extern "system" fn hook_fs_responded(iface: usize, req: usize, server: i32) {
    note_answer(iface, req, server);
    let orig: unsafe extern "system" fn(usize, usize, i32) = unsafe { std::mem::transmute(FS_RESPONDED_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(iface, req, server) };
}

unsafe extern "system" fn hook_fs_failed(iface: usize, req: usize, server: i32) {
    note_answer(iface, req, server);
    let orig: unsafe extern "system" fn(usize, usize, i32) = unsafe { std::mem::transmute(FS_FAILED_ORIG.load(Ordering::Acquire)) };
    unsafe { orig(iface, req, server) };
}

enum FeedStep {
    Wait,
    Pause { mms: usize, req: usize },
    Ask { mms: usize, req: usize, servers: Vec<i32> },
}

/// What the fed search does after this Tick. Steam is called by the caller, outside the lock.
unsafe fn feed_step(f: &mut Feed, task: usize, ours_waiting: bool) -> FeedStep {
    if f.req == 0 {
        f.req = unsafe { *((task + FS_REQUEST) as *const usize) };
    }
    let settings = unsafe { *((task + FS_SEARCH_SETTINGS) as *const usize) };
    if f.req == 0 || f.mms == 0 || settings == 0 || f.exhausted {
        return FeedStep::Wait;
    }
    let raw = unsafe { (*((settings + SEARCH_SETTINGS_RESULTS_OFF) as *const RawTArray)).num.max(0) } as usize;
    let (shown, seen, want) =
        (LIST_SHOWN.load(Ordering::Relaxed), LIST_SEEN.load(Ordering::Relaxed), LIST_WANT.load(Ordering::Relaxed));
    let pending = unsafe { fs_pending(task) }.len();
    let expect = expected_shown(shown, seen, raw, pending, f.in_flight.len(), f.answered_n);
    if !f.paused {
        // Steam finished on its own (a short list, or a name search): nothing to pause.
        let stock_done = unsafe { *((task + FS_REFRESH_DONE) as *const u8) } != 0;
        if ours_waiting || stock_done || expect < want as f64 {
            return FeedStep::Wait;
        }
        f.paused = true;
        return FeedStep::Pause { mms: f.mms, req: f.req };
    }
    // Servers still being asked count for what they are likely to add, so a scroll never
    // waits on the dead ones timing out.
    if expect >= want as f64 {
        return FeedStep::Wait;
    }
    let count: unsafe extern "system" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(mms_fn(f.mms, MMS_VT_COUNT)) };
    let listed = unsafe { count(f.mms, f.req) }.max(0) as usize;
    let need = ((want as f64 - expect) / pass_rate(shown, f.answered_n)).ceil() as usize;
    let mut servers = Vec::with_capacity(need.min(listed));
    while servers.len() < need && f.cursor < listed {
        let i = f.cursor;
        f.cursor += 1;
        if !f.answered.get(i).copied().unwrap_or(false) {
            servers.push(i as i32);
        }
    }
    if servers.is_empty() {
        if !f.in_flight.is_empty() {
            return FeedStep::Wait;
        }
        f.exhausted = true;
        log_step("list_all_asked", 0, &format!("listed={listed} asked_on_scroll={}", f.asked));
        return FeedStep::Wait;
    }
    f.asked += servers.len();
    f.in_flight.extend(servers.iter().copied());
    FeedStep::Ask { mms: f.mms, req: f.req, servers }
}

unsafe extern "system" fn hook_fs_tick(task: usize) {
    let orig: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(FS_TICK_ORIG.load(Ordering::Acquire)) };
    if let Some(f) = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|f| f.task == task && f.paused) {
        // A paused search is waiting for the player, not for Steam: it must not time out,
        // and the RefreshComplete that cancelling sends must not end it while servers are unasked.
        unsafe {
            *((task + FS_ELAPSED) as *mut f32) = 0.0;
            *((task + FS_REFRESH_DONE) as *mut u8) = (f.exhausted && f.in_flight.is_empty()) as u8;
        }
    }
    unsafe { orig(task) };
    let complete = unsafe { *((task + FS_IS_COMPLETE) as *const u8) } != 0;
    // The task ends once complete (and then cancels Steam's queries); never pause it before
    // our own servers have come through.
    let ours_waiting = !complete
        && (PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|q| q.task == task && !q.done) || {
            let pending = unsafe { fs_pending(task) };
            let mut ours = PIN_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            ours.retain(|p| pending.contains(p));
            !ours.is_empty()
        });
    let step = {
        let mut g = FEED.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_mut().filter(|f| f.task == task) {
            Some(f) if complete => {
                let settings = unsafe { *((task + FS_SEARCH_SETTINGS) as *const usize) };
                let found = if settings != 0 { unsafe { (*((settings + SEARCH_SETTINGS_RESULTS_OFF) as *const RawTArray)).num } } else { 0 };
                let ms = crate::diag::elapsed_ms().saturating_sub(SEARCH_QUERY_MS.load(Ordering::Relaxed));
                log_step("search_done", ms * 1000, &format!("servers={found} paused={} asked_on_scroll={}", f.paused, f.asked));
                *g = None;
                FeedStep::Wait
            }
            Some(f) => unsafe { feed_step(f, task, ours_waiting) },
            None => FeedStep::Wait,
        }
    };
    match step {
        FeedStep::Wait => {}
        FeedStep::Pause { mms, req } => {
            let cancel: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_CANCEL)) };
            let count: unsafe extern "system" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_COUNT)) };
            unsafe { cancel(mms, req) };
            let listed = unsafe { count(mms, req) };
            let answered = FEED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |f| f.answered_n);
            let ms = crate::diag::elapsed_ms().saturating_sub(SEARCH_QUERY_MS.load(Ordering::Relaxed));
            log_step(
                "list_paused",
                ms * 1000,
                &format!(
                    "listed={listed} answered={answered} shown={} wanted={}",
                    LIST_SHOWN.load(Ordering::Relaxed),
                    LIST_WANT.load(Ordering::Relaxed)
                ),
            );
            LIST_PAUSES.fetch_add(1, Ordering::AcqRel);
        }
        FeedStep::Ask { mms, req, servers } => {
            let refresh: unsafe extern "system" fn(usize, usize, i32) =
                unsafe { std::mem::transmute(mms_fn(mms, MMS_VT_REFRESH_SERVER)) };
            for &i in &servers {
                unsafe { refresh(mms, req, i) };
            }
            log_step("list_more", 0, &format!("asked={} first={}", servers.len(), servers[0]));
        }
    }
    let mut g = PIN_QUERY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(q) = *g {
        // Once the stock task is complete it is never ticked again and may be freed.
        if q.task == task && (q.done || complete) {
            *g = None;
            drop(g);
            unsafe { release_pin_query(&q) };
        }
    }
}

/// Logs once per search how long our first server took to reach the list.
fn note_pinned_listed(rows: usize) {
    let start = SEARCH_START_MS.swap(0, Ordering::AcqRel);
    if start == 0 {
        return;
    }
    let ms = crate::diag::elapsed_ms().saturating_sub(start);
    crate::log(&format!("browserfix: our servers listed {ms} ms after the search started ({rows} rows)"));
    crate::diag::event(
        "browser_pinned",
        &format!("our servers listed {ms} ms after the search started"),
        &format!("\"ms\":{ms},\"rows\":{rows}"),
    );
}

// ---------------------------------------------------------------------------
// Vtable patching helper (matches by exact function address, no hardcoded slot)
// ---------------------------------------------------------------------------
unsafe fn patch_vtable_fn(vt_addr: usize, max_slots: usize, original: usize, replacement: usize) -> bool {
    let Some(slot) = (0..max_slots).find(|&i| unsafe { *((vt_addr + i * 8) as *const usize) } == original) else {
        return false;
    };
    let entry = (vt_addr + slot * 8) as *mut usize;
    let mut old = 0u32;
    if unsafe { VirtualProtect(entry as *const c_void, 8, PAGE_READWRITE, &mut old) } == 0 {
        return false;
    }
    unsafe {
        *entry = replacement;
        let mut _ign = 0u32;
        VirtualProtect(entry as *const c_void, 8, old, &mut _ign);
    }
    true
}

// ---------------------------------------------------------------------------
// Entry point called from `DllMain` (`ShooterGame.exe` only)
// ---------------------------------------------------------------------------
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

    let host = crate::bench::switch_value("-arkpinhost=").unwrap_or_else(|| PINNED_HOST_DEFAULT.to_string());
    let _ = PINNED_HOST.set((!host.eq_ignore_ascii_case("none")).then_some(host));
    if let (Some(vt), Some(tick), Some(cq), Some(parse)) =
        (at(SYM_VT_FIND_SERVERS), at(SYM_FS_TICK), at(SYM_FS_CREATE_QUERY), at(SYM_FS_PARSE_RESULT))
    {
        FS_TICK_ORIG.store(tick, Ordering::Release);
        FS_CREATE_QUERY_ORIG.store(cq, Ordering::Release);
        FS_PARSE_RESULT.store(parse, Ordering::Release);
        let ok1 = unsafe { patch_vtable_fn(vt, 16, tick, hook_fs_tick as *const () as usize) };
        // The Tick hook frees our query when the task ends, so the query only starts with it.
        let ok2 = ok1 && unsafe { patch_vtable_fn(vt, 16, cq, hook_fs_create_query as *const () as usize) };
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
            let ok3 = unsafe { patch_vtable_fn(rvt, 3, fail, hook_fs_failed as *const () as usize) };
            let ok4 = ok3 && unsafe { patch_vtable_fn(rvt, 3, resp, hook_fs_responded as *const () as usize) };
            if ok4 {
                FS_RESPONDED_ORIG.store(resp, Ordering::Release);
                installed += 2;
            } else {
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
        let ok1 = unsafe { patch_vtable_fn(vt, 64, add_f, hook_steam_add_fav as *const () as usize) };
        let ok2 = unsafe { patch_vtable_fn(vt, 64, rem_f, hook_steam_rem_fav as *const () as usize) };
        let ok3 = unsafe { patch_vtable_fn(vt, 64, is_f, hook_steam_is_fav as *const () as usize) };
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
                if unsafe { patch_vtable_fn(vt, 220, add_vp, hook_ui_add_to_viewport as *const () as usize) } {
                    installed += 1;
                }
                if unsafe { patch_vtable_fn(vt, 220, rem_vp, hook_ui_remove_from_viewport as *const () as usize) } {
                    installed += 1;
                }
                if unsafe { patch_vtable_fn(vt, 220, sel, hook_ui_slot_selected as *const () as usize) } {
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
            match unsafe { crate::cpufix::install_detour(addr, prologue, hook_fn) } {
                Ok(tramp) => {
                    slot.store(tramp, Ordering::Release);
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

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_host_port_handles_plain_and_colon_formats() {
        assert_eq!(parse_host_port("192.168.1.42:7777", ""), Some((0xC0A8012A, 7777)));
        assert_eq!(parse_host_port("192.168.1.42:7777", "7778"), Some((0xC0A8012A, 7777)));
        assert_eq!(parse_host_port("10.0.0.1", "27015"), Some((0x0A000001, 27015)));
        assert_eq!(parse_host_port("127.0.0.1", ""), Some((0x7F000001, 0)));
        assert_eq!(parse_host_port("bad.ip", "7777"), None);
        assert_eq!(parse_host_port("999.0.0.1:7777", ""), None);
    }

    #[test]
    fn search_text_becomes_a_steam_name_match() {
        assert_eq!(name_match_value("  Noisemakerjon "), Some("*Noisemakerjon*".to_string()));
        assert_eq!(name_match_value("a\\b*c"), Some("*abc*".to_string()));
        assert_eq!(name_match_value("   "), None);
    }

    #[test]
    fn search_asks_for_what_the_list_will_show() {
        // Half of what came in was listed: 100 more raw results should list about 50.
        assert!((expected_shown(100, 200, 300, 0, 0, 0) - (100.0 + 100.0 * 101.0 / 201.0)).abs() < 1e-9);
        // Nothing taken in yet: every result counts.
        assert_eq!(expected_shown(0, 0, 60, 0, 0, 0), 60.0);
        // Servers being asked count at the rate asked servers were shown (a third here).
        assert!((expected_shown(99, 99, 99, 0, 30, 299) - (99.0 + 30.0 * 100.0 / 300.0)).abs() < 1e-9);
        // Filters that hide everything still leave a rate above zero, so asking goes on.
        assert!(pass_rate(0, 5000) > 0.0);
    }

    #[test]
    fn map_filter_matches_all_14_dlc_maps_and_passes_custom_mod_maps() {
        assert_eq!(classify_map_dlc("TheIsland"), Some(1));
        assert_eq!(classify_map_dlc("TheCenter"), Some(2));
        assert_eq!(classify_map_dlc("Ragnarok"), Some(3));
        assert_eq!(classify_map_dlc("LostIsland"), Some(4));
        assert_eq!(classify_map_dlc("Fjordur"), Some(5));
        assert_eq!(classify_map_dlc("CrystalIsles"), Some(6));
        assert_eq!(classify_map_dlc("Valguero_P"), Some(7));
        assert_eq!(classify_map_dlc("ScorchedEarth_P"), Some(8));
        assert_eq!(classify_map_dlc("Aberration_P"), Some(9));
        assert_eq!(classify_map_dlc("Extinction"), Some(10));
        assert_eq!(classify_map_dlc("Genesis"), Some(11));
        assert_eq!(classify_map_dlc("Gen2"), Some(12));
        assert_eq!(classify_map_dlc("PGARK1"), Some(13));
        assert_eq!(classify_map_dlc("Aquatica"), Some(14));
        assert_eq!(classify_map_dlc("Caballus_P"), None);

        assert!(passes_map_filter("TheIsland", 0));
        assert!(passes_map_filter("TheIsland", 1));
        assert!(!passes_map_filter("TheIsland", 3));
        // Custom mod maps pass every DLC filter in stock ARK.
        assert!(passes_map_filter("Caballus_P", 0));
        assert!(passes_map_filter("Caballus_P", 3));
    }

    #[test]
    fn version_parser_strips_noisemakerjon_suffix_and_extracts_major_build() {
        let (name, ver, major) = parse_session_version("Noisemakerjon - TheIsland - (v361.8)", 0);
        assert_eq!(name, "Noisemakerjon - TheIsland");
        assert_eq!(ver, "361.8");
        assert_eq!(major, 361);

        let (name2, ver2, major2) = parse_session_version("Noisemakerjon - Ragnarok", 361);
        assert_eq!(name2, "Noisemakerjon - Ragnarok");
        assert_eq!(ver2, "361");
        assert_eq!(major2, 361);

        let (name3, ver3, major3) = parse_session_version("BadSuffix - (vabc.1)", 0);
        assert_eq!(name3, "BadSuffix - (vabc.1)");
        assert_eq!(ver3, "");
        assert_eq!(major3, 0);
    }

    #[test]
    fn natural_compare_sorts_server_numbers_and_days_naturally() {
        assert_eq!(natural_compare("Server 2", "Server 10"), CmpOrdering::Less);
        assert_eq!(natural_compare("Day 99", "Day 100"), CmpOrdering::Less);
        assert_eq!(natural_compare("noisemakerjon", "NOISEMAKERJON"), CmpOrdering::Equal);
        assert_eq!(natural_compare("Alpha 02", "Alpha 10"), CmpOrdering::Less);
    }

    fn mk_row(idx: usize, name: &str, players: i32, ping: i32, day: &str, tc: u64, last: bool) -> RowSpec {
        RowSpec {
            raw_idx: idx,
            display_name: name.to_string(),
            build_str: "361.8".to_string(),
            map_name: "TheIsland".to_string(),
            day_time: day.to_string(),
            unique_id: format!("1.2.3.{idx}:7777"),
            num_players: players,
            max_players: 70,
            ping,
            tc_id: tc,
            is_fav: false,
            is_last_played: last,
            is_pinned: false,
            is_official_row: false,
            has_password: false,
            identifier: [idx as u8; 16],
        }
    }

    #[test]
    fn sort_comparators_match_all_8_modes_plus_last_played_and_tc() {
        let rows = [
            mk_row(0, "Server 10", 5, 40, "100", 0, false),
            mk_row(1, "Server 2", 25, 80, "20", 0, false),
            mk_row(2, "LastPlayed", 1, 200, "5", 999, true),
            mk_row(3, "TCServer", 50, 10, "300", 12345, false),
        ];

        // LastPlayed is ALWAYS index 0 regardless of sort_type / sort_asc
        for sort_type in 0..=3 {
            for sort_asc in [true, false] {
                let mut v = rows.to_vec();
                v.sort_unstable_by(|a, b| compare_rows(a, b, sort_type, sort_asc));
                assert_eq!(v[0].display_name, "LastPlayed", "type={sort_type} asc={sort_asc}");
            }
        }

        // Our servers come right after last-played in every sort.
        let mut with_ours = rows.to_vec();
        with_ours[3].is_pinned = true;
        for sort_type in 0..=3 {
            for sort_asc in [true, false] {
                let mut v = with_ours.clone();
                v.sort_unstable_by(|a, b| compare_rows(a, b, sort_type, sort_asc));
                assert_eq!(v[1].display_name, "TCServer", "type={sort_type} asc={sort_asc}");
            }
        }

        // Players (type=1): non-TC before TC, sort_asc=true => FULLEST first (25, 5, then TC 50)
        let mut p_asc = rows.to_vec();
        p_asc.sort_unstable_by(|a, b| compare_rows(a, b, 1, true));
        assert_eq!(
            p_asc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 2", "Server 10", "TCServer"]
        );

        // Players (type=1): sort_asc=false => EMPTIEST first (5, 25, then TC 50)
        let mut p_desc = rows.to_vec();
        p_desc.sort_unstable_by(|a, b| compare_rows(a, b, 1, false));
        assert_eq!(
            p_desc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 10", "Server 2", "TCServer"]
        );

        // Ping (type=2): non-TC before TC, sort_asc=true => LOWEST ping first (40, 80, then TC 10)
        let mut ping_asc = rows.to_vec();
        ping_asc.sort_unstable_by(|a, b| compare_rows(a, b, 2, true));
        assert_eq!(
            ping_asc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 10", "Server 2", "TCServer"]
        );

        // Name (type=0): natural ascending (Server 2, Server 10, TCServer)
        let mut name_asc = rows.to_vec();
        name_asc.sort_unstable_by(|a, b| compare_rows(a, b, 0, true));
        assert_eq!(
            name_asc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "Server 2", "Server 10", "TCServer"]
        );

        // Day (type=3): natural descending (300, 100, 20)
        let mut day_desc = rows.to_vec();
        day_desc.sort_unstable_by(|a, b| compare_rows(a, b, 3, false));
        assert_eq!(
            day_desc.iter().map(|r| r.display_name.as_str()).collect::<Vec<_>>(),
            vec!["LastPlayed", "TCServer", "Server 10", "Server 2"]
        );
    }

    #[test]
    fn filter_passes_noisemakerjon_passworded_unofficial_server() {
        let params = FilterParams {
            search_type: 1, // Unofficial
            dlc_type: 1,    // TheIsland
            gamemode_type: 2, // PvE
            show_protected: true,
            search_text: "noisemaker",
            client_build_id: 361,
            show_hidden_servers: false,
            official_ips: None,
            last_joined_name: Some("Noisemakerjon - TheIsland"),
            pinned_host: None,
        };
        let res = filter_session_fields(
            &params,
            "Noisemakerjon - TheIsland - (v361.8)",
            "TheIsland",
            "1.2.3.4",
            "1.2.3.4:7777",
            "sess1",
            false,
            false,
            true,
            true,
            361,
        );
        let p = res.expect("server should pass");
        assert_eq!(p.display_name, "Noisemakerjon - TheIsland");
        assert_eq!(p.build_str, "361.8");
        assert_eq!(p.unique_id, "1.2.3.4:7777");
        assert!(p.is_last_played);
        assert!(!p.is_pinned);

        // Same server rejected when Show Password Protected is unchecked on Unofficial tab
        let mut p2 = params.clone();
        p2.show_protected = false;
        assert!(
            filter_session_fields(
                &p2,
                "Noisemakerjon - TheIsland - (v361.8)",
                "TheIsland",
                "1.2.3.4",
                "1.2.3.4:7777",
                "sess1",
                false,
                false,
                true,
                true,
                361,
            )
            .is_none()
        );

        // Our own host's servers show with the checkbox unticked, and are marked to go on top.
        let mut ours = p2.clone();
        ours.pinned_host = Some("1.2.3.4");
        let pinned = filter_session_fields(
            &ours,
            "Noisemakerjon - TheIsland - (v361.8)",
            "TheIsland",
            "1.2.3.4",
            "1.2.3.4:7777",
            "sess1",
            false,
            false,
            true,
            true,
            361,
        )
        .expect("our server shows without ticking Password Protected");
        assert!(pinned.is_pinned);

        // On Favorites tab (search_type=3), password checkbox does NOT filter out passworded servers
        let mut p3 = p2;
        p3.search_type = 3;
        assert!(
            filter_session_fields(
                &p3,
                "Noisemakerjon - TheIsland - (v361.8)",
                "TheIsland",
                "1.2.3.4",
                "1.2.3.4:7777",
                "sess1",
                false,
                false,
                true,
                true,
                361,
            )
            .is_some()
        );
    }
}

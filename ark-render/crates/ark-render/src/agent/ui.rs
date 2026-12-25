//! Screens, dialogs and their controls for the agent (`Ui`, `UiClick`, `UiFill`, `UiClose`).
//! Game thread only.
//!
//! Every open `UPrimalUI` sits in `UShooterGameViewportClient::ViewportContentStack` (bottom
//! to top). Each widget is named by its class and the first native class in its chain
//! (`UI_MainMenu` for the `MainMenu_C` Blueprint). [`PANELS`] lists, per native class, the
//! buttons and text fields the agent may use (offsets are PDB fields generated into
//! `game::field`, checked at build time) and the class's own `ClickedButton(UWidget*)`,
//! which is what a mouse click on that button runs (the main menu's server-list click is
//! the proven bench path). Text is read through `FText::ToString` on `UTextBlock::Text`
//! (a const reference, nothing to free). Field text is set with `UEditableTextBox::SetText`
//! taking an `FText` built by `FText::FromString` from a game-heap `OwnedFString`; both
//! by-value arguments are owned and destroyed by the callee (MSVC x64 callee-destroy).

use ark_contracts::agent_ui::{ScreenFacts, UiControl, UiDialog, UiState, UiWidget, classify_screen, dialog_kind};
use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::game::field::*;
use crate::ue::{FString, OwnedFString, read_fstring};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

/// `[ViewportContentStack[i].Object + 0x28]` is the widget's UObject: `GetOpenedScenes`,
/// `GetUISceneFromClass` and `GetTopUI` all read it like this before `Cast<UPrimalUI>`
/// (ShooterGame.exe RVA 0x107233d). The Slate wrapper type is not in the PDB.
const SLATE_WIDGET_OBJECT: usize = 0x28;
/// `TSharedRef<SWidget>` element size in the stack (object + reference controller).
const STACK_ELEMENT: usize = 16;
const MAX_WIDGETS: usize = 64;
const MAX_CHAIN: usize = 16;

const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
const SYM_FNAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_FTEXT_TO_STRING: &str = "?ToString@FText@@QEBAAEBVFString@@XZ";
const SYM_FTEXT_FROM_STRING: &str = "?FromString@FText@@SA?AV1@VFString@@@Z";
const SYM_EDIT_SET_TEXT: &str = "?SetText@UEditableTextBox@@QEAAXVFText@@@Z";
const SYM_IS_SHOWING_MAP: &str = "?IsShowingMap@APrimalWeaponGPS@@QEAA_NXZ";

type FNameToString = unsafe extern "system" fn(*const c_void, *mut FString);
type FreeFn = unsafe extern "system" fn(*mut c_void);
type FTextToString = unsafe extern "system" fn(*const c_void) -> *const FString;
type FTextFromString = unsafe extern "system" fn(*mut c_void, *const FString) -> *mut c_void;
type EditSetText = unsafe extern "system" fn(*mut c_void, *mut c_void);
type ClickedButton = unsafe extern "system" fn(*mut c_void, *mut c_void);
type IsShowingMap = unsafe extern "system" fn(*mut c_void) -> bool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Button,
    Field,
}

/// When a control is usable: always, or only while the browser's password panel is (not) up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    PasswordUp,
    PasswordDown,
}

#[derive(Debug)]
pub struct Control {
    pub name: &'static str,
    pub off: usize,
    pub kind: Kind,
    pub when: When,
}

#[derive(Debug)]
pub struct Panel {
    pub native: &'static str,
    /// `<Class>::ClickedButton(UWidget*)`.
    pub click: &'static str,
    /// Title / message `UTextBlock*` fields when the panel is a dialog.
    pub title: Option<usize>,
    pub message: Option<usize>,
    pub dialog: bool,
    pub controls: &'static [Control],
}

const fn button(name: &'static str, off: usize) -> Control {
    Control { name, off, kind: Kind::Button, when: When::Always }
}
const fn field(name: &'static str, off: usize) -> Control {
    Control { name, off, kind: Kind::Field, when: When::Always }
}
const fn only(c: Control, when: When) -> Control {
    Control { when, ..c }
}

/// Buttons and fields per native UI class (names are what `UiClick`/`UiFill` accept).
pub const PANELS: &[Panel] = &[
    Panel {
        native: "UI_GenericConfirmationDialog",
        click: "?ClickedButton@UUI_GenericConfirmationDialog@@UEAAXPEAVUWidget@@@Z",
        title: Some(UUI_GenericConfirmationDialog_TitleTextBlock),
        message: Some(UUI_GenericConfirmationDialog_MessageTextBlock),
        dialog: true,
        controls: &[button("accept", UUI_GenericConfirmationDialog_AcceptButton), button("cancel", UUI_GenericConfirmationDialog_CancelButton)],
    },
    Panel {
        native: "UI_Notification",
        click: "?ClickedButton@UUI_Notification@@UEAAXPEAVUWidget@@@Z",
        title: Some(UUI_Notification_TitleLabel),
        message: Some(UUI_Notification_MessageLabel),
        dialog: true,
        controls: &[button("ok", UUI_Notification_OkButton)],
    },
    Panel {
        native: "UI_TextEntry",
        click: "?ClickedButton@UUI_TextEntry@@UEAAXPEAVUWidget@@@Z",
        title: Some(UUI_TextEntry_TitleLabel),
        message: None,
        dialog: true,
        controls: &[button("accept", UUI_TextEntry_AcceptButton), button("close", UUI_TextEntry_CloseButton), field("text", UUI_TextEntry_EditTextBox)],
    },
    Panel {
        native: "UI_PinEntry",
        click: "?ClickedButton@UUI_PinEntry@@UEAAXPEAVUWidget@@@Z",
        title: Some(UUI_PinEntry_TitleLabel),
        message: None,
        dialog: true,
        controls: &[button("close", UUI_PinEntry_CloseButton)],
    },
    Panel {
        native: "UI_SteamInventoryStatusPopup",
        click: "?ClickedButton@UUI_SteamInventoryStatusPopup@@UEAAXPEAVUWidget@@@Z",
        title: Some(UUI_SteamInventoryStatusPopup_TitleTextBlock),
        message: None,
        dialog: true,
        controls: &[button("close", UUI_SteamInventoryStatusPopup_CloseButton)],
    },
    Panel {
        native: "UI_ListSessions",
        click: "?ClickedButton@UUI_ListSessions@@UEAAXPEAVUWidget@@@Z",
        title: None,
        message: Some(UUI_ListSessions_errorBlock),
        dialog: false,
        controls: &[
            only(button("accept", UUI_ListSessions_PasswordAcceptButton), When::PasswordUp),
            only(button("cancel", UUI_ListSessions_PasswordCancelButton), When::PasswordUp),
            only(field("password", UUI_ListSessions_PasswordTextField), When::PasswordUp),
            only(button("join", UUI_ListSessions_JoinButton), When::PasswordDown),
            only(button("refresh", UUI_ListSessions_RefreshButton), When::PasswordDown),
            only(button("back", UUI_ListSessions_CancelButton), When::PasswordDown),
            only(field("search", UUI_ListSessions_FindSessionTextField), When::PasswordDown),
        ],
    },
    Panel {
        native: "UI_MainMenu",
        click: "?ClickedButton@UUI_MainMenu@@UEAAXPEAVUWidget@@@Z",
        title: None,
        message: None,
        dialog: false,
        controls: &[
            button("servers", UUI_MainMenu_ListSessionsButton),
            button("join_ip", UUI_MainMenu_JoinButton),
            button("host", UUI_MainMenu_HostButton),
            button("options", UUI_MainMenu_OptionsButton),
            button("exit", UUI_MainMenu_ExitButton),
            field("address", UUI_MainMenu_EditableTextJoin),
        ],
    },
    Panel {
        native: "UI_PauseMenu",
        click: "?ClickedButton@UUI_PauseMenu@@UEAAXPEAVUWidget@@@Z",
        title: None,
        message: None,
        dialog: false,
        controls: &[
            button("resume", UUI_PauseMenu_CloseButton),
            button("inventory", UUI_PauseMenu_InventoryButton),
            button("options", UUI_PauseMenu_OptionsButton),
            button("quit", UUI_PauseMenu_QuitButton),
        ],
    },
    // Stage 56: the hub (inventory/engrams/tribe host) and the options menu get
    // real panels from the PDB field table, so `game ui` lists their controls
    // and `game close`/`game goto` can leave them by button id instead of a
    // guessed key. UUI_Hub::ClickedButton is protected (MEAA in the PDB),
    // reached through the vtable like the other panels' `UEAA` handlers.
    Panel {
        native: "UI_Hub",
        click: "?ClickedButton@UUI_Hub@@MEAAXPEAVUWidget@@@Z",
        title: None,
        message: None,
        dialog: false,
        controls: &[
            button("inventory", UUI_Hub_InventoryMenuButton),
            button("engrams", UUI_Hub_EngramsMenuButton),
            button("tribe", UUI_Hub_TribeManagerMenuButton),
            button("options", UUI_Hub_OptionsMenuButton),
            button("close", UUI_Hub_CloseHubButton),
        ],
    },
    Panel {
        native: "UI_TribeManager",
        click: "?ClickedButton@UUI_TribeManager@@UEAAXPEAVUWidget@@@Z",
        title: None,
        message: None,
        dialog: false,
        controls: &[
            button("create_tribe", UUI_TribeManager_CreateNewTribeButton),
            button("leave_tribe", UUI_TribeManager_LeaveTribeButton),
            button("rename_tribe", UUI_TribeManager_RenameTribeButton),
            button("set_government", UUI_TribeManager_SetTribeGovernmentButton),
            button("ranks", UUI_TribeManager_ShowGroupRanksButton),
            button("add_rank", UUI_TribeManager_AddNewGroupRankButton),
            button("apply_rank", UUI_TribeManager_ApplyGroupRankSettingsButton),
            button("close_ranks", UUI_TribeManager_CloseGroupRanksButton),
            button("create_alliance", UUI_TribeManager_CreateNewAllianceButton),
            field("tribe_name", UUI_TribeManager_TribeNameEditBox),
            field("rename_to", UUI_TribeManager_RenameTribeEditBox),
            field("alliance_name", UUI_TribeManager_TribeAllianceNameEditBox),
            field("rank_name", UUI_TribeManager_GroupRankSettingsNameEditBox),
        ],
    },
    Panel {
        native: "UI_OptionsMenu",
        click: "?ClickedButton@UUI_OptionsMenu@@UEAAXPEAVUWidget@@@Z",
        title: None,
        message: None,
        dialog: false,
        controls: &[button("cancel", UUI_OptionsMenu_CancelButton), button("apply", UUI_OptionsMenu_ApplyButton), button("save", UUI_OptionsMenu_SaveButton)],
    },
    Panel {
        native: "UI_Spawn",
        click: "?ClickedButton@UUI_Spawn@@UEAAXPEAVUWidget@@@Z",
        title: None,
        message: None,
        dialog: false,
        controls: &[
            button("respawn", UUI_Spawn_RespawnButton),
            button("new_survivor", UUI_Spawn_CreateNewPlayerButton),
            button("create", UUI_Spawn_DoCreateNewPlayerButton),
            button("close", UUI_Spawn_CloseButton),
            field("name", UUI_Spawn_CharacterNameBox),
        ],
    },
];

/// Button names `UiClose` tries on the top panel, in order.
pub const CLOSE_ORDER: [&str; 6] = ["cancel", "close", "ok", "back", "resume", "accept"];

pub fn panel(native: &str) -> Option<&'static Panel> {
    PANELS.iter().find(|p| p.native == native)
}

/// Controls of `panel` usable now (the browser's password panel swaps its controls).
pub fn active(panel: &Panel, password_up: bool) -> impl Iterator<Item = &'static Control> + '_ {
    let controls: &'static [Control] = panel.controls;
    controls.iter().filter(move |c| match c.when {
        When::Always => true,
        When::PasswordUp => password_up,
        When::PasswordDown => !password_up,
    })
}

/// `ESlateVisibility`: 0 Visible, 1 Collapsed, 2 Hidden, 3/4 HitTestInvisible (drawn).
pub fn shown(visibility: u8) -> bool {
    !matches!(visibility, 1 | 2)
}

/// The first native class in a class chain (most derived first): Blueprint classes end in
/// `_C`; the first name without it is the C++ class (`UI_MainMenu`).
pub fn native_of(chain: &[String]) -> String {
    chain.iter().find(|n| !n.ends_with("_C")).or(chain.first()).cloned().unwrap_or_default()
}

// ---- game reads (all pointers validity-checked through GamePtr) ----

struct Fns {
    fname_to_string: Option<FNameToString>,
    free: Option<FreeFn>,
    ftext_to_string: Option<FTextToString>,
    ftext_from_string: Option<FTextFromString>,
    edit_set_text: Option<EditSetText>,
    is_showing_map: Option<IsShowingMap>,
    gengine: Option<usize>,
}

fn fns() -> &'static Fns {
    static F: OnceLock<Fns> = OnceLock::new();
    F.get_or_init(|| Fns {
        fname_to_string: resolve(SYM_FNAME_TO_STRING),
        free: resolve(SYM_FREE),
        ftext_to_string: resolve(SYM_FTEXT_TO_STRING),
        ftext_from_string: resolve(SYM_FTEXT_FROM_STRING),
        edit_set_text: resolve(SYM_EDIT_SET_TEXT),
        is_showing_map: resolve(SYM_IS_SHOWING_MAP),
        gengine: crate::ue::sym(SYM_GENGINE),
    })
}

fn resolve<F: Copy>(name: &str) -> Option<F> {
    crate::ue::sym(name).and_then(GameFn::<F>::from_addr).map(GameFn::as_fn)
}

fn read<T: Copy>(base: usize, off: usize) -> Option<T> {
    GamePtr::<u8>::new(base)?.read_at(off)
}

fn ptr_at(base: usize, off: usize) -> Option<usize> {
    read::<usize>(base, off).filter(|p| GamePtr::<u8>::new(*p).is_some())
}

fn raw(addr: usize) -> *mut c_void {
    std::ptr::without_provenance_mut(addr)
}

fn fname_text(name_field: usize) -> String {
    let f = fns();
    let (Some(to_string), Some(_)) = (f.fname_to_string, GamePtr::<u8>::new(name_field)) else { return String::new() };
    let mut out = FString::empty();
    unsafe { to_string(raw(name_field), &mut out) };
    let text = read_fstring(&out);
    if let (Some(free), false) = (f.free, out.data.is_null()) {
        unsafe { free(out.data.cast()) };
    }
    text
}

/// Class object -> (class name, native class name). Cleared on map change (`forget_classes`).
static CLASS_CACHE: Mutex<Option<HashMap<usize, (String, String)>>> = Mutex::new(None);

/// Class name and its native class, cached per class object.
fn class_names(class: usize) -> (String, String) {
    let mut cache = CLASS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some(hit) = map.get(&class) {
        return hit.clone();
    }
    let mut chain = Vec::new();
    let mut cur = Some(class);
    while let Some(c) = cur.filter(|_| chain.len() < MAX_CHAIN) {
        chain.push(fname_text(c + UObjectBase_Name));
        cur = ptr_at(c, UStruct_SuperStruct);
    }
    let names = (chain.first().cloned().unwrap_or_default(), native_of(&chain));
    if map.len() > 512 {
        map.clear();
    }
    map.insert(class, names.clone());
    names
}

/// Forget cached class names: a new world may unload Blueprint classes and reuse addresses.
pub fn forget_classes() {
    *CLASS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// A `UClass*`'s own name (`ShooterPlayerController`, `PrimalInventoryComponent`, ...).
pub(crate) fn uclass_name(class: usize) -> String {
    if GamePtr::<u8>::new(class).is_none() {
        return String::new();
    }
    class_names(class).0
}

/// An object's class name (`WeapCrossbow_C`), cached per class.
pub fn class_name(obj: usize) -> String {
    object_names(obj).0
}

fn object_names(obj: usize) -> (String, String) {
    ptr_at(obj, UObjectBase_Class).map(class_names).unwrap_or_default()
}

fn text_block(tb: usize) -> String {
    let Some(to_string) = fns().ftext_to_string else { return String::new() };
    if GamePtr::<u8>::new(tb).is_none() {
        return String::new();
    }
    let fs = unsafe { to_string(raw(tb + UTextBlock_Text)) };
    if fs.is_null() { String::new() } else { read_fstring(fs) }
}

fn widget_shown(w: usize) -> bool {
    read::<u8>(w, UWidget_Visiblity).is_some_and(shown)
}

/// One open widget (bottom to top).
#[derive(Clone, Debug)]
pub struct Open {
    pub obj: usize,
    pub class: String,
    pub native: String,
    pub visible: bool,
}

fn viewport_client() -> Option<usize> {
    let engine = ptr_at(fns().gengine?, 0)?;
    ptr_at(engine, UEngine_GameViewport)
}

/// Every open UI widget, bottom to top.
pub fn open_widgets() -> Vec<Open> {
    let Some(vc) = viewport_client() else { return Vec::new() };
    let (Some(data), Some(num)) = (ptr_at(vc, UShooterGameViewportClient_ViewportContentStack), read::<i32>(vc, UShooterGameViewportClient_ViewportContentStack + 8)) else {
        return Vec::new();
    };
    let n = usize::try_from(num).unwrap_or(0).min(MAX_WIDGETS);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let Some(slate) = ptr_at(data, i * STACK_ELEMENT) else { continue };
        let Some(obj) = ptr_at(slate, SLATE_WIDGET_OBJECT) else { continue };
        let (class, native) = object_names(obj);
        if class.is_empty() {
            continue;
        }
        let hub = native == "UI_Hub";
        out.push(Open { obj, class, native, visible: widget_shown(obj) });
        // The hub's page (tribe manager, ...) is drawn over it and is not on the stack itself.
        if hub && let Some(page) = ptr_at(obj, UUI_Hub_ActiveSubMenu) {
            let (class, native) = object_names(page);
            out.push(Open { obj: page, class, native, visible: widget_shown(page) });
        }
    }
    out
}

fn password_up(w: &Open) -> bool {
    w.native == "UI_ListSessions" && ptr_at(w.obj, UUI_ListSessions_PasswordPanel).is_some_and(widget_shown)
}

fn connecting_up(w: &Open) -> bool {
    w.native == "UI_MainMenu" && ptr_at(w.obj, UUI_MainMenu_ConnectingDialogPanel).is_some_and(widget_shown)
}

fn names(p: &Panel, up: bool, kind: Kind) -> Vec<String> {
    active(p, up).filter(|c| c.kind == kind).map(|c| c.name.to_string()).collect()
}

/// Every control on every open panel (Stage 56): stable `<panel>:<name>` ids,
/// kind, and whether the widget actually exists right now.
pub fn all_controls(open: &[Open]) -> Vec<UiControl> {
    let mut out: Vec<UiControl> = Vec::new();
    for w in open.iter().filter(|w| w.visible) {
        let Some(p) = panel(&w.native) else { continue };
        for c in active(p, password_up(w)) {
            let id = format!("{}:{}", w.native, c.name);
            if out.iter().any(|e: &UiControl| e.id == id) {
                continue;
            }
            out.push(UiControl {
                id,
                label: c.name.to_string(),
                kind: match c.kind {
                    Kind::Button => "button".into(),
                    Kind::Field => "field".into(),
                },
                enabled: ptr_at(w.obj, c.off).is_some(),
                panel: w.native.clone(),
            });
        }
    }
    out
}

/// The dialog on top, if any (visible widgets, top first).
fn top_dialog(open: &[Open]) -> Option<UiDialog> {
    for w in open.iter().rev().filter(|w| w.visible) {
        let Some(p) = panel(&w.native) else { continue };
        let up = password_up(w);
        if !(p.dialog || up || connecting_up(w)) {
            continue;
        }
        let read_tb = |off: Option<usize>| off.and_then(|o| ptr_at(w.obj, o)).map(text_block).unwrap_or_default();
        let (title, message) = (read_tb(p.title), read_tb(p.message));
        return Some(UiDialog {
            kind: dialog_kind(&w.native, &title, &message).to_string(),
            title,
            message,
            buttons: names(p, up, Kind::Button),
            fields: names(p, up, Kind::Field),
        });
    }
    None
}

fn hub_tab(open: &[Open]) -> Option<i32> {
    open.iter().rev().find(|w| w.visible && w.native == "UI_Hub").and_then(|w| read::<i32>(w.obj, UUI_Hub_ActiveSubMenuType))
}

fn chat_open(open: &[Open]) -> bool {
    open.last().is_some_and(|w| w.native == "UI_ChatBox" && w.visible && ptr_at(w.obj, UUI_ChatBox_ChatEditableBox).is_some_and(widget_shown))
}

/// Whether the player holds the map item with the map up (`APrimalWeaponGPS::IsShowingMap`).
fn map_open(pc: usize) -> bool {
    // The survivor, not the pawn: riding possesses the dino, whose memory at
    // CurrentWeapon's offset is not a pointer.
    let Some(survivor) = crate::ue::player_character(raw(pc)) else { return false };
    let Some(weapon) = ptr_at(survivor.ptr() as usize, AShooterCharacter_CurrentWeapon) else { return false };
    // Only a real APrimalWeaponGPS (the map/GPS item): IsShowingMap reads its own fields.
    let gps = object_names(weapon).1 == "PrimalWeaponGPS";
    match (gps, fns().is_showing_map) {
        (true, Some(f)) => unsafe { f(raw(weapon)) },
        _ => false,
    }
}

/// What is on screen now. `phase` is `GameState::phase`; `pc` the local controller (0 if none).
pub fn snapshot(phase: &str, pc: usize) -> UiState {
    let open = open_widgets();
    let dialog = top_dialog(&open);
    let visible: Vec<&str> = open.iter().filter(|w| w.visible).map(|w| w.native.as_str()).collect();
    // Stage 56 facts: dead = the spawn widget is up for a survivor the event
    // tracker already saw living in this world (never a first character
    // creation); mod download = the loading screen with mods still installing.
    let dead = phase == "character_creation" && crate::agent::events::survivor_died_here();
    let mod_download = crate::mod_panel::downloading(crate::diag::elapsed_ms());
    let facts = ScreenFacts {
        phase,
        dialog: dialog.as_ref().map(|d| d.kind.as_str()),
        hub_tab: hub_tab(&open),
        chat_open: chat_open(&open),
        map_open: pc != 0 && map_open(pc),
        dead,
        mod_download: phase == "loading" && mod_download,
    };
    let screen = classify_screen(&visible, facts).to_string();
    let top_panel = open.iter().rev().filter(|w| w.visible).find_map(|w| panel(&w.native).map(|p| (w, p)));
    let (mut buttons, mut fields) = (Vec::new(), Vec::new());
    if let Some(d) = &dialog {
        buttons.extend(d.buttons.iter().cloned());
        fields.extend(d.fields.iter().cloned());
    } else if let Some((w, p)) = top_panel {
        buttons = names(p, password_up(w), Kind::Button);
        fields = names(p, password_up(w), Kind::Field);
    }
    UiState {
        screen,
        phase: phase.to_string(),
        top: open.iter().rev().find(|w| w.visible).map(|w| w.native.clone()),
        widgets: open.iter().map(|w| UiWidget { class: w.class.clone(), native: w.native.clone(), visible: w.visible }).collect(),
        dialog,
        buttons,
        fields,
        controls: all_controls(&open),
    }
}

/// The visible widget (top first) whose panel has an active control `name` of `kind`.
fn find(open: &[Open], name: &str, kind: Kind) -> Option<(Open, &'static Panel, &'static Control)> {
    open.iter().rev().filter(|w| w.visible).find_map(|w| {
        let p = panel(&w.native)?;
        let c = active(p, password_up(w)).find(|c| c.kind == kind && c.name.eq_ignore_ascii_case(name))?;
        Some((w.clone(), p, c))
    })
}

fn listed(open: &[Open], kind: Kind) -> String {
    let mut all: Vec<&str> = open
        .iter()
        .rev()
        .filter(|w| w.visible)
        .filter_map(|w| panel(&w.native).map(|p| (w, p)))
        .flat_map(|(w, p)| active(p, password_up(w)).filter(move |c| c.kind == kind).map(|c| c.name))
        .collect();
    all.dedup();
    if all.is_empty() { "none on this screen".into() } else { all.join(", ") }
}

/// Clicks button `name` on the topmost widget that has it.
pub fn click(name: &str) -> Result<String, String> {
    let open = open_widgets();
    let Some((w, p, c)) = find(&open, name, Kind::Button) else {
        return Err(format!("no button '{name}' on this screen; buttons: {}", listed(&open, Kind::Button)));
    };
    let btn = ptr_at(w.obj, c.off).ok_or_else(|| format!("{} has no '{name}' button built yet; retry in a moment", w.native))?;
    let clicked: ClickedButton = crate::ue::sym(p.click)
        .and_then(GameFn::from_addr)
        .map(GameFn::as_fn)
        .ok_or_else(|| format!("the payload could not resolve {}::ClickedButton", w.native))?;
    unsafe { clicked(raw(w.obj), raw(btn)) };
    crate::log(&format!("agent: clicked {} on {}", c.name, w.native));
    Ok(format!("clicked {} on {}", c.name, w.native))
}

/// Types `text` into field `name` (never logged: it may be a password).
pub fn fill(name: &str, text: &str) -> Result<String, String> {
    let open = open_widgets();
    let Some((w, _, c)) = find(&open, name, Kind::Field) else {
        return Err(format!("no field '{name}' on this screen; fields: {}", listed(&open, Kind::Field)));
    };
    let edit = ptr_at(w.obj, c.off).ok_or_else(|| format!("{} has no '{name}' field built yet; retry in a moment", w.native))?;
    let f = fns();
    let (Some(from_string), Some(set_text)) = (f.ftext_from_string, f.edit_set_text) else {
        return Err("the payload could not resolve FText::FromString / UEditableTextBox::SetText".into());
    };
    // FText is 0x28 bytes (UTextBlock::Text); FromString and SetText both take their
    // argument by value, so each callee owns and destroys it: no destructor runs here.
    let mut ftext = [0u64; 5];
    let by_value = OwnedFString::new(text).into_by_value();
    unsafe {
        from_string(ftext.as_mut_ptr().cast(), &by_value);
        set_text(raw(edit), ftext.as_mut_ptr().cast());
    }
    crate::log(&format!("agent: filled {} on {} ({} chars)", c.name, w.native, text.chars().count()));
    Ok(format!("filled {} on {}", c.name, w.native))
}

/// Closes the top dialog or menu through its cancel/close/ok/back button.
pub fn close() -> Result<String, String> {
    let open = open_widgets();
    for w in open.iter().rev().filter(|w| w.visible) {
        let Some(p) = panel(&w.native) else { continue };
        let up = password_up(w);
        if let Some(name) = CLOSE_ORDER.iter().find(|n| active(p, up).any(|c| c.kind == Kind::Button && c.name == **n)) {
            return click(name);
        }
    }
    Err(format!("nothing to close here (top: {})", open.iter().rev().find(|w| w.visible).map_or("no menu", |w| w.native.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_are_unique_and_name_their_own_click_handler() {
        let mut seen = std::collections::HashSet::new();
        for p in PANELS {
            assert!(seen.insert(p.native), "duplicate panel {}", p.native);
            let class = p.click.strip_prefix("?ClickedButton@U").and_then(|r| r.split_once("@@")); // not-a-symbol
            assert_eq!(class.map(|c| c.0), Some(p.native), "{}", p.click);
            for up in [false, true] {
                let names: Vec<_> = active(p, up).map(|c| (c.name, c.kind == Kind::Button)).collect();
                let mut uniq = names.clone();
                uniq.sort();
                uniq.dedup();
                assert_eq!(uniq.len(), names.len(), "{} has a duplicate control", p.native);
            }
            assert!(p.controls.iter().all(|c| c.off > 0x100), "{}: offsets come from the PDB field table", p.native);
        }
    }

    #[test]
    fn the_password_panel_swaps_the_browser_controls() {
        let p = panel("UI_ListSessions").unwrap();
        let up: Vec<_> = active(p, true).map(|c| c.name).collect();
        let down: Vec<_> = active(p, false).map(|c| c.name).collect();
        assert_eq!(up, ["accept", "cancel", "password"]);
        assert_eq!(down, ["join", "refresh", "back", "search"]);
    }

    #[test]
    fn every_dialog_can_be_closed() {
        for p in PANELS.iter().filter(|p| p.dialog) {
            assert!(
                CLOSE_ORDER.iter().any(|n| active(p, false).any(|c| c.name == *n)),
                "{} has no close-like button",
                p.native
            );
        }
        let browser = panel("UI_ListSessions").unwrap();
        assert!(CLOSE_ORDER.iter().any(|n| active(browser, true).any(|c| c.name == *n)));
    }

    #[test]
    fn hub_and_options_panels_carry_the_exit_controls() {
        // Stage 56: leaving inventory/options must be a named button, not a guess.
        let hub = panel("UI_Hub").expect("hub panel");
        assert!(active(hub, false).any(|c| c.name == "close"), "hub needs its close button");
        assert!(CLOSE_ORDER.contains(&"close"));
        let opt = panel("UI_OptionsMenu").expect("options panel");
        assert!(active(opt, false).any(|c| c.name == "cancel"), "options needs its cancel button");
    }

    #[test]
    fn visibility_and_native_names() {
        assert!(shown(0) && shown(3) && shown(4));
        assert!(!shown(1) && !shown(2));
        let chain = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(native_of(&chain(&["MainMenu_C", "UI_MainMenu", "PrimalUI", "UserWidget"])), "UI_MainMenu");
        assert_eq!(native_of(&chain(&["UI_Spawn", "PrimalUI"])), "UI_Spawn");
        assert_eq!(native_of(&chain(&["Weird_C"])), "Weird_C");
        assert_eq!(native_of(&[]), "");
    }
}

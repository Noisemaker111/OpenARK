//! Player actions for the agent channel: movement, look, level-up, engrams, named actions,
//! and the player stats shown in `State`. Called on the game thread only.
//!
//! Movement is *held*, not pulsed: [`handle`] with `Move` applies one frame immediately and
//! registers the hold; the agent core must then call [`tick`] once per game tick with the
//! engine dt so the input keeps applying across ticks until the hold's `ms` elapses (then
//! axes are zeroed, sprint cleared, crouch released). A new `Move`/`Look`, or a finished
//! hold, replaces/releases the previous one.
//!
//! Live calls mirror the proven bench paths (`bench/mod.rs`, `bench/combat.rs`): movement via
//! `APrimalCharacter::MoveForward/MoveRight` + `SetRunning` on the pawn, look via the
//! `AController::SetControlRotation` vtable slot, fire/reload/hotbar via the controller/pawn
//! input handlers, level-up via `AShooterPlayerController::ServerRequestLevelUp`, engram
//! learning via `AShooterPlayerState::ServerRequestApplyEngramPoints`. All symbol names and
//! field offsets are resolved from `ShooterGame.pdb` (see `games/evolved/arkpdb`); the
//! engram/stat field constants are generated into `game::field` from the PDB at build time.
use ark_contracts::agent::{AgentRequest, AgentResponse, EngramRow, HudDiag, MoveInput, PlayerStats, RemoteInventory};
use core::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use crate::game::field::*;
use crate::game::slot;
use crate::ue::{FString, pawn_of, read_fstring};
use game_toolkit::call::GameFn;
use game_toolkit::ptr::{DefaultUserAddr, GamePtr, Validity};

type PlayerInput = unsafe extern "system" fn(*mut c_void);
type SetRunningFn = unsafe extern "system" fn(*mut c_void, bool);
type AxisFn = unsafe extern "system" fn(*mut c_void, f32);
type ServerLevelUp = unsafe extern "system" fn(*mut c_void, *mut c_void, u8);
type GetNumLevelUps = unsafe extern "system" fn(*const c_void) -> i32;
type ApplyEngram = unsafe extern "system" fn(*mut c_void, *mut c_void);
type UseItem = unsafe extern "system" fn(*mut c_void, *mut c_void, u64);
type ServerCraftItem = unsafe extern "system" fn(*mut c_void, *mut c_void, u64);
type IsCraftingAllowed = unsafe extern "system" fn(*mut c_void, *mut c_void) -> bool;
// (item, inventory, quantity, controller, craft-queue check, queued-only)
type MeetCrafting = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut c_void, bool, bool) -> bool;
type TransferToRemote = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, bool, i32);
type TransferFromRemote = unsafe extern "system" fn(*mut c_void, *mut c_void, u64, i32, i32, bool);
type PlayEmote = unsafe extern "system" fn(*mut c_void, u8);
type FNameToString = unsafe extern "system" fn(*const c_void, *mut FString);
type FreeFn = unsafe extern "system" fn(*mut c_void);
type TryAccessInventory = unsafe extern "system" fn(*mut c_void) -> bool;
type GetShooterHud = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
type WeakGet = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type ConsoleCommand = unsafe extern "system" fn(*mut c_void, *mut FString, *const FString, bool) -> *mut FString;
type VFn0 = unsafe extern "system" fn(*mut c_void);
type VFnBool = unsafe extern "system" fn(*mut c_void, bool);
type SetRot = unsafe extern "system" fn(*mut c_void, *const [f32; 3]);

// Mangled names in ShooterGame.pdb (client), verified with `pdbscan find`.
const SYM_SET_RUNNING: &str = "?SetRunning@APrimalCharacter@@UEAAX_N@Z";
const SYM_MOVE_FORWARD: &str = "?MoveForward@APrimalCharacter@@UEAAXM@Z";
const SYM_MOVE_RIGHT: &str = "?MoveRight@APrimalCharacter@@UEAAXM@Z";
const SYM_START_FIRE: &str = "?OnStartFire@AShooterPlayerController@@QEAAXXZ";
const SYM_STOP_FIRE: &str = "?OnStopFire@AShooterPlayerController@@QEAAXXZ";
const SYM_ON_RELOAD: &str = "?OnReload@AShooterCharacter@@QEAAXXZ";
/// What the inventory key runs: opens the hub on the inventory tab (`game click engrams` next).
const SYM_SHOW_INVENTORY: &str = "?ShowMyInventory@AShooterPlayerController@@QEAAXXZ";
const SYM_USE_PRESS: &str = "?OnKeyboardUsePress@AShooterPlayerController@@QEAAXXZ";
const SYM_USE_RELEASE: &str = "?OnKeyboardUseRelease@AShooterPlayerController@@QEAAXXZ";
const SYM_TRY_ACCESS_INVENTORY: &str = "?TryAccessInventory@AShooterCharacter@@UEAA_NXZ";
const SYM_GET_SHOOTER_HUD: &str = "?GetShooterHUD@AShooterPlayerController@@QEBAPEAVAShooterHUD@@XZ";
const SYM_WEAK_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
const SYM_PLAY_EMOTE: &str = "?PlayEmoteAnimation@AShooterCharacter@@QEAAXE@Z";
const SYM_SERVER_LEVEL_UP: &str = "?ServerRequestLevelUp@AShooterPlayerController@@QEAAXPEAVUPrimalCharacterStatusComponent@@W4Type@EPrimalCharacterStatusValue@@@Z";
const SYM_GET_NUM_LEVEL_UPS: &str = "?GetNumLevelUpsAvailable@UPrimalCharacterStatusComponent@@QEAAHXZ";
const SYM_APPLY_ENGRAM: &str = "?ServerRequestApplyEngramPoints@AShooterPlayerState@@QEAAXV?$TSubclassOf@VUPrimalItem@@@@@Z";
const SYM_USE_ITEM: &str = "?ServerRequestInventoryUseItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z";
const SYM_SERVER_CRAFT_ITEM: &str = "?ServerCraftItem@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@@Z";
const SYM_IS_CRAFTING_ALLOWED: &str = "?IsCraftingAllowed@UPrimalInventoryComponent@@QEAA_NPEAVUPrimalItem@@@Z";
const SYM_MEET_CRAFTING: &str = "?MeetBlueprintCraftingRequirements@UPrimalItem@@QEAA_NPEAVUPrimalInventoryComponent@@HPEAVAShooterPlayerController@@_N2@Z";
const SYM_TRANSFER_TO_REMOTE: &str = "?ServerTransferToRemoteInventory@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@_NH@Z";
const SYM_TRANSFER_FROM_REMOTE: &str = "?ServerTransferFromRemoteInventory@AShooterPlayerController@@QEAAXPEAVUPrimalInventoryComponent@@UFItemNetID@@HH_N@Z";
const SYM_FNAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";

/// `AShooterPlayerController::OnUseItemSlot<0..9>` (hotbar keys 1..0), as ShooterGame.pdb spells
/// them: template value 0 is `$0A@`, N in 1..=10 is the single digit `$0<N-1>` with no `@`.
/// Literals, not `format!`: `ark_symbols.bin` holds only the names written out in the source.
// DEAD-END: format!("...$0{n}@@...") resolved slot 0 only (9 of 10 names were not in the PDB).
pub(crate) const SYMS_USE_SLOT: [&str; 10] = [
    "??$OnUseItemSlot@$0A@@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$00@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$01@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$02@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$03@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$04@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$05@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$06@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$07@AShooterPlayerController@@QEAAXXZ",
    "??$OnUseItemSlot@$08@AShooterPlayerController@@QEAAXXZ",
];

/// `AShooterPlayerController::OnReleaseItemSlot<0..9>`: weapons/tools only dispatch
/// `LocalUseItemSlot` -> `ServerRequestInventoryUseItem` on key release (consumables fire on press).
pub(crate) const SYMS_RELEASE_SLOT: [&str; 10] = [
    "??$OnReleaseItemSlot@$0A@@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$00@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$01@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$02@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$03@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$04@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$05@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$06@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$07@AShooterPlayerController@@QEAAXXZ",
    "??$OnReleaseItemSlot@$08@AShooterPlayerController@@QEAAXXZ",
];

struct Fns {
    set_running: Option<SetRunningFn>,
    move_forward: Option<AxisFn>,
    move_right: Option<AxisFn>,
    start_fire: Option<PlayerInput>,
    stop_fire: Option<PlayerInput>,
    on_reload: Option<PlayerInput>,
    show_inventory: Option<PlayerInput>,
    use_press: Option<PlayerInput>,
    use_release: Option<PlayerInput>,
    try_access_inventory: Option<TryAccessInventory>,
    get_shooter_hud: Option<GetShooterHud>,
    weak_get: Option<WeakGet>,
    play_emote: Option<PlayEmote>,
    server_level_up: Option<ServerLevelUp>,
    get_num_level_ups: Option<GetNumLevelUps>,
    apply_engram: Option<ApplyEngram>,
    use_item: Option<UseItem>,
    server_craft_item: Option<ServerCraftItem>,
    is_crafting_allowed: Option<IsCraftingAllowed>,
    meet_crafting: Option<MeetCrafting>,
    transfer_to_remote: Option<TransferToRemote>,
    transfer_from_remote: Option<TransferFromRemote>,
    fname_to_string: Option<FNameToString>,
    free: Option<FreeFn>,
    hotbar: [Option<PlayerInput>; 10],
    hotbar_release: [Option<PlayerInput>; 10],
}

fn fns() -> Option<&'static Fns> {
    static F: OnceLock<Option<Fns>> = OnceLock::new();
    F.get_or_init(|| {
        let at = |n: &str| crate::ue::sym(n);
        Some(Fns {
            set_running: at(SYM_SET_RUNNING).and_then(GameFn::from_addr).map(GameFn::as_fn),
            move_forward: at(SYM_MOVE_FORWARD).and_then(GameFn::from_addr).map(GameFn::as_fn),
            move_right: at(SYM_MOVE_RIGHT).and_then(GameFn::from_addr).map(GameFn::as_fn),
            start_fire: at(SYM_START_FIRE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            stop_fire: at(SYM_STOP_FIRE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            on_reload: at(SYM_ON_RELOAD).and_then(GameFn::from_addr).map(GameFn::as_fn),
            show_inventory: at(SYM_SHOW_INVENTORY).and_then(GameFn::from_addr).map(GameFn::as_fn),
            use_press: at(SYM_USE_PRESS).and_then(GameFn::from_addr).map(GameFn::as_fn),
            use_release: at(SYM_USE_RELEASE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            try_access_inventory: at(SYM_TRY_ACCESS_INVENTORY).and_then(GameFn::from_addr).map(GameFn::as_fn),
            get_shooter_hud: at(SYM_GET_SHOOTER_HUD).and_then(GameFn::from_addr).map(GameFn::as_fn),
            weak_get: at(SYM_WEAK_GET).and_then(GameFn::from_addr).map(GameFn::as_fn),
            play_emote: at(SYM_PLAY_EMOTE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            server_level_up: at(SYM_SERVER_LEVEL_UP).and_then(GameFn::from_addr).map(GameFn::as_fn),
            get_num_level_ups: at(SYM_GET_NUM_LEVEL_UPS).and_then(GameFn::from_addr).map(GameFn::as_fn),
            apply_engram: at(SYM_APPLY_ENGRAM).and_then(GameFn::from_addr).map(GameFn::as_fn),
            use_item: at(SYM_USE_ITEM).and_then(GameFn::from_addr).map(GameFn::as_fn),
            server_craft_item: at(SYM_SERVER_CRAFT_ITEM).and_then(GameFn::from_addr).map(GameFn::as_fn),
            is_crafting_allowed: at(SYM_IS_CRAFTING_ALLOWED).and_then(GameFn::from_addr).map(GameFn::as_fn),
            meet_crafting: at(SYM_MEET_CRAFTING).and_then(GameFn::from_addr).map(GameFn::as_fn),
            transfer_to_remote: at(SYM_TRANSFER_TO_REMOTE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            transfer_from_remote: at(SYM_TRANSFER_FROM_REMOTE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            fname_to_string: at(SYM_FNAME_TO_STRING).and_then(GameFn::from_addr).map(GameFn::as_fn),
            free: at(SYM_FREE).and_then(GameFn::from_addr).map(GameFn::as_fn),
            hotbar: SYMS_USE_SLOT.map(|name| at(name).and_then(GameFn::from_addr).map(GameFn::as_fn)),
            hotbar_release: SYMS_RELEASE_SLOT.map(|name| at(name).and_then(GameFn::from_addr).map(GameFn::as_fn)),
        })
    })
    .as_ref()
}

fn valid(p: *const c_void) -> bool {
    DefaultUserAddr::is_valid(p.addr())
}

/// Typed, validity-checked view of a raw game pointer (`None` when implausible).
fn view<T>(p: *const c_void) -> Option<GamePtr<T>> {
    GamePtr::new(p.addr())
}

fn at<T: Copy>(p: *const c_void, off: usize) -> Option<T> {
    view::<T>(p)?.read_at(off)
}

fn read_or<T: Copy + Default>(p: *const c_void, off: usize) -> T {
    at(p, off).unwrap_or_default()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Vtable call: `slot` is a `game::slot` index into the object's primary vtable.
unsafe fn vcall<T: Copy>(object: *mut c_void, slot: usize) -> Option<T> {
    let gp: GamePtr<c_void> = GamePtr::from_ptr(object.cast_const())?;
    gp.vcall(slot * size_of::<usize>())
}

fn pawn(pc: *mut c_void) -> *mut c_void {
    pawn_of(pc)
}

fn status_of(p: *mut c_void) -> *mut c_void {
    read_or(p.cast_const(), APrimalCharacter_MyCharacterStatusComponent)
}

fn player_state(pc: *mut c_void) -> *mut c_void {
    read_or(pc.cast_const(), AController_PlayerState)
}

fn read12(base: *const c_void, off: usize) -> [f32; 12] {
    at(base, off).unwrap_or_default()
}

/// `TArray` head (`data`/`num`) read field-by-field (`TArray` is not `Copy` in `ue`).
struct Arr {
    data: *mut *mut c_void,
    num: i32,
}

fn arr_at(base: *const c_void, off: usize) -> Arr {
    Arr {
        data: at(base, off).unwrap_or_else(std::ptr::null_mut),
        num: at(base, off + 8).unwrap_or(0),
    }
}

/// `GEngine->GameSingleton (UPrimalGlobals) -> PrimalGameDataOverride`, falling back to
/// `PrimalGameData` (the same chain `hud/ark_ui::current_primal_game_data` uses).
fn game_data() -> *mut c_void {
    let Some(addr) = crate::ue::sym(SYM_GENGINE) else { return std::ptr::null_mut() };
    let Some(ge) = GamePtr::<u8>::new(addr) else { return std::ptr::null_mut() };
    let engine: *const c_void = ge.read_at(0).unwrap_or_default();
    if !valid(engine) {
        return std::ptr::null_mut();
    }
    let globals: *const c_void = read_or(engine, UEngine_GameSingleton);
    if !valid(globals) {
        return std::ptr::null_mut();
    }
    let ovr: *const c_void = read_or(globals, UPrimalGlobals_PrimalGameDataOverride);
    if valid(ovr) {
        return ovr.cast_mut();
    }
    let base: *const c_void = read_or(globals, UPrimalGlobals_PrimalGameData);
    if valid(base) { base.cast_mut() } else { std::ptr::null_mut() }
}

/// Address of the field at `off` inside `base`, as a typed pointer, when plausible.
fn field_ptr<T>(base: *const c_void, off: usize) -> Option<*const T> {
    if !valid(base) {
        return None;
    }
    let addr = base.addr().checked_add(off)?;
    GamePtr::<T>::new(addr).map(GamePtr::as_ptr)
}

/// An object's `UObjectBase::Name` (FName at `UObjectBase_Name`) as text, `""` if unresolved.
fn fname_text(f: &Fns, obj: *const c_void) -> String {
    let Some(to_string) = f.fname_to_string else { return String::new() };
    let Some(name_ptr) = field_ptr::<c_void>(obj, UObjectBase_Name) else { return String::new() };
    let mut out = FString::empty();
    unsafe { to_string(name_ptr, &mut out) };
    let text = read_fstring(&out);
    if !out.data.is_null() {
        if let Some(free) = f.free {
            unsafe { free(out.data.cast()) };
        }
    }
    text
}

/// Display name for an item blueprint class: its CDO's `DescriptiveNameBase`, else the class
/// name with the generated-class `_C` suffix trimmed.
fn item_display_name(f: &Fns, class: *const c_void) -> String {
    let cdo: *const c_void = at(class, UClass_ClassDefaultObject).unwrap_or_default();
    if valid(cdo) {
        if let Some(p) = field_ptr::<FString>(cdo, UPrimalItem_DescriptiveNameBase) {
            let name = read_fstring(p);
            if !name.is_empty() {
                return name;
            }
        }
    }
    fname_text(f, class).trim_end_matches("_C").to_string()
}

// -----------------------------------------------------------------------------------------
// Pure logic (unit-tested without a live game).

/// `(agent name, EPrimalCharacterStatusValue index)` for every levelable/shown stat.
/// Index 6 has no player-facing stat (no icon in `hud/ark_ui::for_status_index`).
const STAT_TABLE: [(&str, usize); 11] = [
    ("health", 0),
    ("stamina", 1),
    ("torpidity", 2),
    ("oxygen", 3),
    ("food", 4),
    ("water", 5),
    ("weight", 6 + 1),
    ("melee", 8),
    ("speed", 9),
    ("fortitude", 10),
    ("crafting", 11),
];

fn stat_index(name: &str) -> Option<u8> {
    let n = name.trim().to_ascii_lowercase();
    let n = match n.as_str() {
        "torpor" => "torpidity",
        "melee damage" | "meleedamage" => "melee",
        "movement speed" | "movementspeed" => "speed",
        "crafting speed" | "craftingspeed" => "crafting",
        other => other,
    };
    STAT_TABLE.iter().find(|(k, _)| *k == n).map(|&(_, i)| i as u8)
}

fn stat_names() -> String {
    STAT_TABLE.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")
}

/// Current/max rows for [`STAT_TABLE`], in table order.
fn build_stats(current: &[f32; 12], max: &[f32; 12]) -> Vec<(String, f32, f32)> {
    STAT_TABLE.iter().map(|(name, i)| (name.to_string(), current[*i], max[*i])).collect()
}

/// The replicated copy reaches remote clients; a listen/single-player host keeps the live
/// array current and the replicated one may lag at zero on a fresh spawn.
fn pick_current(replicated: &[f32; 12], current: &[f32; 12]) -> [f32; 12] {
    if replicated.iter().any(|v| *v != 0.0) {
        *replicated
    } else {
        *current
    }
}

fn level_of(base: i32, extra: u16) -> u32 {
    base.max(0) as u32 + extra as u32
}

fn clamp_axis(x: f32) -> f32 {
    if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 }
}

fn clean(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// One tick's worth of held input produced by [`Hold::advance`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    forward: f32,
    right: f32,
    /// Yaw/pitch slice to add this tick (degrees).
    yaw: f32,
    pitch: f32,
    sprint: bool,
    jump_edge: bool,
    crouch: bool,
}

/// A `Move` input held over `input.ms` milliseconds, advanced by successive [`tick`] calls.
struct Hold {
    input: MoveInput,
    elapsed_ms: f32,
    jumped: bool,
    crouch_active: bool,
    done: bool,
}

impl Hold {
    fn new(mut input: MoveInput) -> Self {
        input.forward = clamp_axis(input.forward);
        input.right = clamp_axis(input.right);
        input.yaw = clean(input.yaw);
        input.pitch = clean(input.pitch);
        Self { input, elapsed_ms: 0.0, jumped: false, crouch_active: false, done: false }
    }

    /// Advance by `dt_ms`; `Some(frame)` while the hold is still running, `None` once the
    /// full `ms` has elapsed (the caller then releases the input). `ms == 0` is a single
    /// pulse frame carrying the full yaw/pitch.
    fn advance(&mut self, dt_ms: f32) -> Option<Frame> {
        if self.done {
            return None;
        }
        let total = self.input.ms as f32;
        let scale = if total <= 0.0 {
            self.done = true;
            1.0
        } else {
            let remaining = total - self.elapsed_ms;
            if remaining <= 0.0 {
                self.done = true;
                return None;
            }
            let slice = dt_ms.max(0.0).min(remaining);
            self.elapsed_ms += slice;
            slice / total
        };
        if total > 0.0 && self.elapsed_ms >= total {
            self.done = true;
        }
        let jump_edge = self.input.jump && !self.jumped;
        self.jumped |= self.input.jump;
        if self.input.crouch {
            self.crouch_active = true;
        }
        Some(Frame {
            forward: self.input.forward,
            right: self.input.right,
            yaw: self.input.yaw * scale,
            pitch: self.input.pitch * scale,
            sprint: self.input.sprint,
            jump_edge,
            crouch: self.input.crouch,
        })
    }

    fn finished(&self) -> bool {
        self.done
    }
}

#[derive(Clone, Debug, PartialEq)]
enum ParsedAction {
    Fire,
    Reload,
    Hotbar(u8),
    Emote(u8),
    Eat,
    Drink,
    Suicide,
    Wheel(String),
    Phone(String),
    Inventory,
    Jump,
    Use,
    AccessInventory,
    TransferList,
    Transfer(TransferSpec),
    Key(String, drive::Press),
    HotbarAssign(transfer::ItemSelector, i32),
    UseItem(transfer::ItemSelector),
    Tree,
    Target,
    LookAt(String),
    Menu(String),
    Craft(CraftSpec),
    Place(PlaceSpec),
    Invalid(String),
    Unknown,
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &s[prefix.len()..])
}

fn parse_action(raw: &str) -> ParsedAction {
    let trimmed = raw.trim();
    let name = trimmed.to_ascii_lowercase();
    match name.as_str() {
        "fire" => ParsedAction::Fire,
        "reload" => ParsedAction::Reload,
        "eat" => ParsedAction::Eat,
        "drink" => ParsedAction::Drink,
        "suicide" => ParsedAction::Suicide,
        "inventory" => ParsedAction::Inventory,
        "jump" => ParsedAction::Jump,
        "use" | "pickup" => ParsedAction::Use,
        "access-inventory" | "access_inventory" => ParsedAction::AccessInventory,
        "transfer:list" => ParsedAction::TransferList,
        "tree" => ParsedAction::Tree,
        "target" => ParsedAction::Target,
        "deposit" | "withdraw" => ParsedAction::Invalid(format!(
            "{name} requires parameters: {name}:id=<id1>:<id2>|item=<name>,target=<container>[,qty=<n>]"
        )),
        "craft" => ParsedAction::Invalid(
            "craft requires parameters: craft:id=<id1>:<id2>|item=<name_or_class>".into(),
        ),
        "place" => ParsedAction::Invalid(
            "place requires subcommand: place:status, place:equip:id=<id1>:<id2>|item=<name>, or place:confirm:id=<id1>:<id2>|item=<name>".into(),
        ),
        _ => {
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "key:") {
                return match drive::parse_key(rest) {
                    Ok((key, press)) => ParsedAction::Key(key, press),
                    Err(msg) => ParsedAction::Invalid(msg),
                };
            }
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "hotbar-assign:") {
                return match drive::parse_assign(rest) {
                    Ok((item, slot)) => ParsedAction::HotbarAssign(item, slot),
                    Err(msg) => ParsedAction::Invalid(msg),
                };
            }
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "use:") {
                return drive::parse_use(rest).map_or_else(ParsedAction::Invalid, ParsedAction::UseItem);
            }
            if let Some(query) = strip_prefix_ascii_ci(trimmed, "look-at:") {
                return ParsedAction::LookAt(query.to_string());
            }
            if let Some(label) = strip_prefix_ascii_ci(trimmed, "menu:") {
                return ParsedAction::Menu(label.to_string());
            }
            if let Some(n) = name.strip_prefix("hotbar:") {
                return n.parse::<u8>().ok().filter(|v| *v <= 9).map_or(ParsedAction::Unknown, ParsedAction::Hotbar);
            }
            if let Some(w) = name.strip_prefix("wheel:") {
                return ParsedAction::Wheel(w.into());
            }
            if let Some(w) = name.strip_prefix("phone:") {
                return ParsedAction::Phone(w.into());
            }
            if let Some(n) = name.strip_prefix("emote:") {
                return n.parse::<u8>().map_or(ParsedAction::Unknown, ParsedAction::Emote);
            }
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "deposit:") {
                return match parse_transfer_spec(TransferDir::Deposit, rest) {
                    Ok(spec) => ParsedAction::Transfer(spec),
                    Err(msg) => ParsedAction::Invalid(msg),
                };
            }
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "withdraw:") {
                return match parse_transfer_spec(TransferDir::Withdraw, rest) {
                    Ok(spec) => ParsedAction::Transfer(spec),
                    Err(msg) => ParsedAction::Invalid(msg),
                };
            }
            if let Some(sub) = strip_prefix_ascii_ci(trimmed, "transfer:") {
                return ParsedAction::Invalid(format!("unknown transfer subcommand {sub:?}; expected transfer:list"));
            }
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "craft:") {
                return match parse_craft_spec(rest) {
                    Ok(spec) => ParsedAction::Craft(spec),
                    Err(msg) => ParsedAction::Invalid(msg),
                };
            }
            if let Some(rest) = strip_prefix_ascii_ci(trimmed, "place:") {
                return match parse_place_spec(rest) {
                    Ok(spec) => ParsedAction::Place(spec),
                    Err(msg) => ParsedAction::Invalid(msg),
                };
            }
            ParsedAction::Unknown
        }
    }
}

const KNOWN_ACTIONS: &str = "jump, use, pickup, access-inventory, transfer:list, deposit:id=<id1>:<id2>|item=<name>,target=<container>[,qty=<n>], withdraw:id=<id1>:<id2>|item=<name>,target=<container>[,qty=<n>], craft:id=<id1>:<id2>|item=<name>, place:status, place:equip:id=<id1>:<id2>|item=<name>, place:confirm:id=<id1>:<id2>|item=<name>, fire, reload, hotbar:<0-9>, emote:<n>, eat, drink, suicide, inventory, wheel:<commands|ammo|tame>[:<n>], tree, target, look-at:<class>, menu:<use menu label>, key:<UE key>[:press|release], hotbar-assign:id=<id1>:<id2>|item=<name>,slot=<0-9>";

fn filter_engrams(rows: &[EngramRow], learnable_only: bool) -> Vec<EngramRow> {
    rows.iter().filter(|r| !learnable_only || r.learnable).cloned().collect()
}

/// Re-read verdict for a learn attempt: did the row for `blueprint` flip to learned?
pub(crate) fn learned_now(rows: &[EngramRow], blueprint: &str) -> bool {
    rows.iter()
        .find(|r| !blueprint.is_empty() && r.blueprint.eq_ignore_ascii_case(blueprint))
        .is_some_and(|r| r.learned)
}

/// The honest one-line result of a learn attempt, with the engram-point delta.
pub(crate) fn learn_outcome_text(row: &EngramRow, learned: bool, points_before: u32, points_after: u32) -> String {
    if learned {
        format!(
            "learned {} ({}): learned=true, engram points {points_before} -> {points_after}",
            row.name, row.blueprint
        )
    } else {
        format!(
            "learn did not take for {} ({}): learned=false, engram points {points_before} -> {points_after}",
            row.name, row.blueprint
        )
    }
}

/// Exact (case-insensitive) match on display name or blueprint first, then substring.
fn find_engram<'a>(rows: &'a [EngramRow], query: &str) -> Option<&'a EngramRow> {
    let q = query.trim().to_ascii_lowercase();
    rows.iter()
        .find(|r| r.name.eq_ignore_ascii_case(&q) || r.blueprint.eq_ignore_ascii_case(&q))
        .or_else(|| rows.iter().find(|r| r.name.to_ascii_lowercase().contains(&q) || r.blueprint.to_ascii_lowercase().contains(&q)))
}

// -----------------------------------------------------------------------------------------
// Live application.

static HELD: Mutex<Option<Hold>> = Mutex::new(None);
/// Milliseconds of trigger still held after an `Action("fire")` press; `tick` releases it.
static FIRE_LEFT_MS: Mutex<f32> = Mutex::new(0.0);
const FIRE_HOLD_MS: f32 = 150.0;
/// Nominal frame used for the immediate first frame of a `Move`.
const FIRST_FRAME_MS: f32 = 16.0;

fn look_relative(pc: *mut c_void, yaw_delta: f32, pitch_delta: f32) {
    if yaw_delta == 0.0 && pitch_delta == 0.0 {
        return;
    }
    let cur: [f32; 3] = read_or(pc.cast_const(), AController_ControlRotation);
    let mut yaw = cur[1] + yaw_delta;
    while yaw > 180.0 {
        yaw -= 360.0;
    }
    while yaw < -180.0 {
        yaw += 360.0;
    }
    let rot = [cur[0] + pitch_delta, yaw, 0.0];
    if let Some(set_rot) = unsafe { vcall::<SetRot>(pc, slot::AController_SetControlRotation) } {
        unsafe { set_rot(pc, &rot) };
    }
}

fn look_absolute(pc: *mut c_void, yaw: f32, pitch: f32) {
    let rot = [pitch, yaw, 0.0];
    if let Some(set_rot) = unsafe { vcall::<SetRot>(pc, slot::AController_SetControlRotation) } {
        unsafe { set_rot(pc, &rot) };
    }
}

fn apply_frame(f: &Fns, pc: *mut c_void, p: *mut c_void, frame: &Frame) {
    look_relative(pc, frame.yaw, frame.pitch);
    if let Some(set_running) = f.set_running {
        unsafe { set_running(p, frame.sprint) };
    }
    if let Some(mf) = f.move_forward {
        unsafe { mf(p, frame.forward) };
    }
    if let Some(mr) = f.move_right {
        unsafe { mr(p, frame.right) };
    }
    if frame.jump_edge {
        if let Some(jump) = unsafe { vcall::<VFn0>(p, slot::ACharacter_Jump) } {
            unsafe { jump(p) };
        }
    }
    if frame.crouch {
        if let Some(crouch) = unsafe { vcall::<VFnBool>(p, slot::ACharacter_Crouch) } {
            unsafe { crouch(p, true) };
        }
    }
}

/// Zero the held input: axes, sprint, and crouch if it was engaged.
fn release_input(f: &Fns, p: *mut c_void, was_crouching: bool) {
    if !valid(p.cast_const()) {
        return;
    }
    if let Some(set_running) = f.set_running {
        unsafe { set_running(p, false) };
    }
    if let Some(mf) = f.move_forward {
        unsafe { mf(p, 0.0) };
    }
    if let Some(mr) = f.move_right {
        unsafe { mr(p, 0.0) };
    }
    if was_crouching {
        if let Some(uncrouch) = unsafe { vcall::<VFnBool>(p, slot::ACharacter_UnCrouch) } {
            unsafe { uncrouch(p, true) };
        }
    }
}

fn stop_held(f: &Fns, pc: *mut c_void) {
    let was_crouching = lock(&HELD).take().is_some_and(|h| h.crouch_active);
    release_input(f, pawn(pc), was_crouching);
}

/// Advance held movement/fire by one game tick. The agent core calls this every tick.
pub fn tick(pc: *mut c_void, dt_secs: f32) {
    if !valid(pc.cast_const()) {
        return;
    }
    let Some(f) = fns() else { return };
    let dt_ms = if dt_secs.is_finite() && dt_secs > 0.0 { dt_secs * 1000.0 } else { FIRST_FRAME_MS };

    {
        let mut left = lock(&FIRE_LEFT_MS);
        if *left > 0.0 {
            *left -= dt_ms;
            if *left <= 0.0 {
                if let Some(stop) = f.stop_fire {
                    unsafe { stop(pc) };
                }
            }
        }
    }

    let frame = {
        let mut held = lock(&HELD);
        match held.as_mut() {
            Some(h) => h.advance(dt_ms),
            None => None,
        }
    };
    let (frame, finished_crouch) = {
        let mut held = lock(&HELD);
        let finished = held.as_ref().is_some_and(|h| h.finished());
        let crouch = held.as_ref().is_some_and(|h| h.crouch_active);
        if finished {
            *held = None;
        }
        (frame, finished.then_some(crouch))
    };
    let p = pawn(pc);
    match frame {
        Some(fr) => apply_frame(f, pc, p, &fr),
        None => {
            if let Some(was) = finished_crouch {
                release_input(f, p, was);
            }
        }
    }
}

fn no_pc() -> AgentResponse {
    AgentResponse::err("no local player controller yet; join a world or spawn first")
}

fn no_pawn() -> AgentResponse {
    AgentResponse::err("no possessed character yet; spawn into the world first")
}

/// Handles `Move`, `Look`, `LevelUp`, `Engrams`, `LearnEngram` and `Action`.
/// `pc` is the local `AShooterPlayerController*` (null when there is none).
pub fn handle(pc: *mut c_void, req: &AgentRequest) -> AgentResponse {
    if !valid(pc.cast_const()) {
        return no_pc();
    }
    let Some(f) = fns() else {
        return AgentResponse::err("game symbols unavailable in this process; cannot drive the player");
    };
    match req {
        AgentRequest::Move(input) => {
            let p = pawn(pc);
            if !valid(p.cast_const()) {
                return no_pawn();
            }
            stop_held(f, pc);
            let mut hold = Hold::new(*input);
            if let Some(frame) = hold.advance(FIRST_FRAME_MS) {
                apply_frame(f, pc, p, &frame);
            }
            let held_note = if hold.finished() || input.ms == 0 {
                " (single pulse)"
            } else {
                " (held across ticks until the core tick releases it)"
            };
            if !hold.finished() {
                *lock(&HELD) = Some(hold);
            }
            let mut r = AgentResponse::ok();
            r.text = Some(format!(
                "moving forward={} right={} sprint={} jump={} crouch={} for {} ms{held_note}",
                input.forward, input.right, input.sprint, input.jump, input.crouch, input.ms
            ));
            r
        }
        AgentRequest::Look { yaw, pitch } => {
            if !valid(pawn(pc).cast_const()) {
                return no_pawn();
            }
            look_absolute(pc, clean(*yaw), clean(*pitch));
            let mut r = AgentResponse::ok();
            r.text = Some(format!("looking yaw={yaw:.1} pitch={pitch:.1}"));
            r
        }
        AgentRequest::LevelUp { stat } => level_up(f, pc, stat),
        AgentRequest::Engrams { learnable_only } => match engram_rows(pc) {
            Ok(rows) => {
                let mut r = AgentResponse::ok();
                r.engrams = Some(filter_engrams(&rows, *learnable_only));
                r
            }
            Err(e) => AgentResponse::err(e),
        },
        AgentRequest::LearnEngram { name } => learn_once(pc, name),
        AgentRequest::Action { name } => action(f, pc, name),
        _ => AgentResponse::err(format!("{req:?}: not a play request")),
    }
}

fn level_up(f: &Fns, pc: *mut c_void, stat: &str) -> AgentResponse {
    let Some(idx) = stat_index(stat) else {
        return AgentResponse::err(format!("unknown stat {stat:?}; known stats: {}", stat_names()));
    };
    let p = pawn(pc);
    if !valid(p.cast_const()) {
        return no_pawn();
    }
    let status = status_of(p);
    if !valid(status.cast_const()) {
        return AgentResponse::err("character status component not ready yet; try again in the world");
    }
    let Some(call) = f.server_level_up else {
        return AgentResponse::err("ServerRequestLevelUp not in this build's symbols");
    };
    unsafe { call(pc, status, idx) };
    let mut r = AgentResponse::ok();
    r.text = Some(format!("level-up requested for {}", stat.trim().to_ascii_lowercase()));
    if let Some(stats) = player_stats(pc) {
        let unspent = stats.unspent_points;
        r.state = Some(ark_contracts::agent::GameState { player: Some(stats), ..Default::default() });
        r.text = Some(format!("level-up requested for {}; {} point(s) unspent afterwards", stat.trim().to_ascii_lowercase(), unspent));
    }
    r
}

/// Item classes of the engrams this survivor has learned.
fn learned_blueprints(pc: *mut c_void) -> Vec<usize> {
    let ps = player_state(pc);
    if !valid(ps.cast_const()) {
        return Vec::new();
    }
    let learned = arr_at(ps.cast_const(), AShooterPlayerState_EngramItemBlueprints);
    if learned.data.is_null() || learned.num <= 0 || learned.num > 100_000 {
        return Vec::new();
    }
    (0..learned.num as usize).map(|i| (unsafe { *learned.data.add(i) }).addr()).collect()
}

pub(crate) fn engram_rows(pc: *mut c_void) -> Result<Vec<EngramRow>, String> {
    let gd = game_data();
    if !valid(gd.cast_const()) {
        return Err("game data not loaded yet; join a world first".into());
    }
    let Some(f) = fns() else { return Err("game symbols unavailable in this process".into()) };
    let entries = arr_at(gd.cast_const(), UPrimalGameData_EngramBlueprintEntries);
    if entries.data.is_null() || entries.num <= 0 {
        return Err("no engram entries published yet; join a world first".into());
    }
    let stats = player_stats(pc);
    let level = stats.as_ref().map_or(0, |s| s.level);
    let free_points = stats.as_ref().map_or(0, |s| s.engram_points as i32);

    let learned_addrs = learned_blueprints(pc);

    let total = (entries.num as usize).min(10_000);
    let mut rows = Vec::with_capacity(total);
    for i in 0..total {
        let entry = unsafe { *entries.data.add(i) };
        if !valid(entry.cast_const()) {
            continue;
        }
        let bp: *mut c_void = read_or(entry.cast_const(), UPrimalEngramEntry_BluePrintEntry);
        if !valid(bp.cast_const()) {
            continue;
        }
        let req_level: i32 = read_or(entry.cast_const(), UPrimalEngramEntry_RequiredCharacterLevel);
        let cost: i32 = read_or(entry.cast_const(), UPrimalEngramEntry_RequiredEngramPoints);
        let flags: u32 = read_or(entry.cast_const(), UPrimalEngramEntry_bCanBeManuallyUnlocked);
        let manual = flags & UPrimalEngramEntry_bCanBeManuallyUnlocked_MASK != 0;
        let learned = learned_addrs.contains(&bp.addr());
        let learnable = manual && !learned && (level as i32) >= req_level && free_points >= cost && cost >= 0;
        rows.push(EngramRow {
            name: item_display_name(f, bp),
            blueprint: fname_text(f, bp),
            level: req_level.max(0) as u32,
            cost: cost.max(0) as u32,
            learned,
            learnable,
        });
    }
    if rows.is_empty() {
        return Err("no engram entries published yet; join a world first".into());
    }
    Ok(rows)
}

/// A learn RPC has been issued; the caller verifies by re-reading until the row flips
/// to learned (replication of the unlock lags the RPC, so an instant re-read lies).
pub(crate) struct LearnBegin {
    pub row: EngramRow,
    pub points_before: u32,
}

/// Resolve `name`, refuse only what is certainly refused (already learned, or not
/// manually unlockable — the server's `ServerRequestApplyEngramPoints` checks the same
/// flag), and issue the RPC once. Client-side level/points are deliberately not a
/// refusal reason: at a fresh spawn their replicated values lag the server, which is
/// authoritative, and refusing on them is why "Stone Pick doesn't learn" failed even
/// though the server had points to spend. Level/cost/prerequisite rejection happens
/// server-side; the caller then verifies the outcome by re-reading.
pub(crate) fn begin_learn(pc: *mut c_void, name: &str) -> Result<LearnBegin, AgentResponse> {
    let Some(f) = fns() else {
        return Err(AgentResponse::err("game symbols unavailable in this process"));
    };
    let rows = engram_rows(pc).map_err(AgentResponse::err)?;
    let Some(row) = find_engram(&rows, name).cloned() else {
        return Err(AgentResponse::err(format!("no engram matching {name:?} among {} engrams; list with Engrams first", rows.len())));
    };
    if row.learned {
        return Err(AgentResponse::err(format!("{:?} is already learned", row.name)));
    }
    let points_before = player_stats(pc).map_or(0, |s| s.engram_points);
    let Some(call) = f.apply_engram else {
        return Err(AgentResponse::err("ServerRequestApplyEngramPoints not in this build's symbols"));
    };
    // Re-resolve the blueprint class pointer (and the manual flag) from the entry list so
    // the RPC gets the exact TSubclassOf the game published (row only carries strings).
    let gd = game_data();
    let entries = arr_at(gd.cast_const(), UPrimalGameData_EngramBlueprintEntries);
    let mut bp: *mut c_void = std::ptr::null_mut();
    let mut manual = false;
    for i in 0..(entries.num.max(0) as usize).min(10_000) {
        let entry = unsafe { *entries.data.add(i) };
        if !valid(entry.cast_const()) {
            continue;
        }
        let cand: *mut c_void = read_or(entry.cast_const(), UPrimalEngramEntry_BluePrintEntry);
        if valid(cand.cast_const()) {
            let row2 = EngramRow {
                name: item_display_name(f, cand),
                blueprint: fname_text(f, cand),
                level: 0,
                cost: 0,
                learned: false,
                learnable: false,
            };
            // Match the exact row resolved above (blueprint, else display name), not a
            // substring of some other candidate encountered first.
            if (!row.blueprint.is_empty() && row2.blueprint.eq_ignore_ascii_case(&row.blueprint))
                || row2.name.eq_ignore_ascii_case(&row.name)
            {
                bp = cand;
                let flags: u32 = read_or(entry.cast_const(), UPrimalEngramEntry_bCanBeManuallyUnlocked);
                manual = flags & UPrimalEngramEntry_bCanBeManuallyUnlocked_MASK != 0;
                break;
            }
        }
    }
    if !valid(bp.cast_const()) {
        return Err(AgentResponse::err(format!("engram {name:?} vanished from the entry list; list Engrams again")));
    }
    if !manual {
        return Err(AgentResponse::err(format!(
            "{} ({}) is not manually unlockable; it is granted another way, so there is nothing to learn",
            row.name, row.blueprint
        )));
    }
    let ps = player_state(pc);
    if !valid(ps.cast_const()) {
        return Err(AgentResponse::err("player state not ready yet; try again in the world"));
    }
    unsafe { call(ps, bp) };
    Ok(LearnBegin { row, points_before })
}

/// The verified-outcome response for a learn attempt (immediate and pending paths share it):
/// `learned=true` only when the re-read row now reads learned.
pub(crate) fn learn_response(begin: &LearnBegin, rows: &[EngramRow], learned: bool, points_after: u32) -> AgentResponse {
    let after_row = rows.iter().find(|r| r.blueprint.eq_ignore_ascii_case(&begin.row.blueprint)).cloned();
    let shown = after_row.as_ref().unwrap_or(&begin.row);
    let text = learn_outcome_text(shown, learned, begin.points_before, points_after);
    let mut r = if learned {
        let mut ok = AgentResponse::ok();
        ok.text = Some(text);
        ok
    } else {
        AgentResponse::err(format!(
            "{text} — the server did not apply it (check level/cost/prerequisites with `game engrams --learnable`)"
        ))
    };
    if let Some(a) = after_row {
        r.engrams = Some(vec![a]);
    }
    r
}

/// Immediate-verify learn for direct callers: issue once, re-read once, report honestly.
/// (The agent core's pending path re-reads until the unlock replicates instead.)
fn learn_once(pc: *mut c_void, name: &str) -> AgentResponse {
    let begin = match begin_learn(pc, name) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let points_after = player_stats(pc).map_or(begin.points_before, |s| s.engram_points);
    let rows = engram_rows(pc).unwrap_or_default();
    let learned = learned_now(&rows, &begin.row.blueprint);
    learn_response(&begin, &rows, learned, points_after)
}

fn action(f: &Fns, pc: *mut c_void, name: &str) -> AgentResponse {
    let p = pawn(pc);
    match parse_action(name) {
        ParsedAction::Fire => {
            let Some(start) = f.start_fire else {
                return AgentResponse::err("OnStartFire not in this build's symbols");
            };
            unsafe { start(pc) };
            *lock(&FIRE_LEFT_MS) = FIRE_HOLD_MS;
            let mut r = AgentResponse::ok();
            r.text = Some("fire pressed (held 150 ms, released by tick)".into());
            r
        }
        ParsedAction::Reload => {
            if !valid(p.cast_const()) {
                return no_pawn();
            }
            let Some(reload) = f.on_reload else {
                return AgentResponse::err("OnReload not in this build's symbols");
            };
            unsafe { reload(p) };
            AgentResponse::ok()
        }
        ParsedAction::Key(key, press) => drive::key(pc, &key, press),
        ParsedAction::HotbarAssign(item, slot) => drive::assign(f, pc, &item, slot),
        ParsedAction::UseItem(item) => drive::use_item(f, pc, &item),
        ParsedAction::Tree => drive::tree(f, pc),
        ParsedAction::Target => drive::target(pc),
        ParsedAction::LookAt(query) => drive::look_at(pc, &query),
        ParsedAction::Menu(label) => drive::menu(pc, &label),
        ParsedAction::Hotbar(n) => {
            let Some(call) = f.hotbar[n as usize] else {
                return AgentResponse::err(format!("hotbar slot {n} handler not in this build's symbols"));
            };
            unsafe { call(pc) };
            if let Some(release) = f.hotbar_release[n as usize] {
                unsafe { release(pc) };
            }
            let mut r = AgentResponse::ok();
            r.text = Some(format!("hotbar slot {n} used (0 = first slot)"));
            r
        }
        ParsedAction::Emote(n) => {
            if !valid(p.cast_const()) {
                return no_pawn();
            }
            let Some(emote) = f.play_emote else {
                return AgentResponse::err("PlayEmoteAnimation not in this build's symbols");
            };
            unsafe { emote(p, n) };
            let mut r = AgentResponse::ok();
            r.text = Some(format!("emote {n} requested"));
            r
        }
        ParsedAction::Eat => use_consumable(f, pc, p, true),
        ParsedAction::Drink => use_consumable(f, pc, p, false),
        ParsedAction::Suicide => suicide(f, pc),
        ParsedAction::Wheel(arg) => match crate::wheel::agent_action(pc, &arg) {
            Ok(text) => AgentResponse { text: Some(text), ..AgentResponse::ok() },
            Err(e) => AgentResponse::err(e),
        },
        ParsedAction::Phone(arg) => match crate::phone::agent_action(&arg) {
            Ok(text) => AgentResponse { text: Some(text), ..AgentResponse::ok() },
            Err(e) => AgentResponse::err(e),
        },
        ParsedAction::Inventory => match f.show_inventory {
            Some(show) => {
                unsafe { show(pc) };
                AgentResponse::ok()
            }
            None => AgentResponse::err("ShowMyInventory not in this build's symbols"),
        },
        ParsedAction::Jump => {
            if !valid(p.cast_const()) {
                return no_pawn();
            }
            match unsafe { vcall::<VFn0>(p, slot::ACharacter_Jump) } {
                Some(jump) => {
                    unsafe { jump(p) };
                    let mut r = AgentResponse::ok();
                    r.text = Some("jump pressed (ACharacter::Jump)".into());
                    r
                }
                None => AgentResponse::err("ACharacter Jump vtable slot unavailable in this build"),
            }
        }
        ParsedAction::Use => {
            let (Some(press), Some(release)) = (f.use_press, f.use_release) else {
                return AgentResponse::err("OnKeyboardUsePress/OnKeyboardUseRelease not in this build's symbols");
            };
            unsafe { press(pc) };
            unsafe { release(pc) };
            let mut r = AgentResponse::ok();
            r.text = Some("use pressed (OnKeyboardUsePress/OnKeyboardUseRelease)".into());
            r
        }
        ParsedAction::AccessInventory => {
            let Some(call) = f.try_access_inventory else {
                return AgentResponse::err("TryAccessInventory not in this build's symbols");
            };
            let Some(survivor) = crate::ue::player_character(pc) else {
                return no_pawn();
            };
            if unsafe { call(survivor.ptr()) } {
                let mut r = AgentResponse::ok();
                r.text = Some("access-inventory opened (TryAccessInventory returned true)".into());
                r
            } else {
                AgentResponse::err(format!("TryAccessInventory returned false: {}", drive::aim_text(pc)))
            }
        }
        ParsedAction::TransferList => list_transferable(f, pc),
        ParsedAction::Transfer(spec) => execute_transfer(f, pc, &spec),
        ParsedAction::Craft(spec) => execute_craft(f, pc, p, &spec),
        ParsedAction::Place(spec) => execute_place(f, pc, p, &spec),
        ParsedAction::Invalid(msg) => AgentResponse::err(msg),
        ParsedAction::Unknown => AgentResponse::err(format!("unknown action {name:?}; known actions: {KNOWN_ACTIONS}")),
    }
}

/// Level, XP, points and per-stat current/max for the local player's character, if any.
pub fn player_stats(pc: *mut c_void) -> Option<PlayerStats> {
    if !valid(pc.cast_const()) {
        return None;
    }
    let p = pawn(pc);
    if !valid(p.cast_const()) {
        return None;
    }
    let status = status_of(p);
    if !valid(status.cast_const()) {
        return None;
    }
    let base_level: i32 = read_or(status.cast_const(), UPrimalCharacterStatusComponent_BaseCharacterLevel);
    let extra_level: u16 = read_or(status.cast_const(), UPrimalCharacterStatusComponent_ExtraCharacterLevel);
    let xp: f32 = read_or(status.cast_const(), UPrimalCharacterStatusComponent_ReplicatedExperiencePoints);
    let current = pick_current(
        &read12(status.cast_const(), UPrimalCharacterStatusComponent_ReplicatedCurrentStatusValues),
        &read12(status.cast_const(), UPrimalCharacterStatusComponent_CurrentStatusValues),
    );
    let max = read12(status.cast_const(), UPrimalCharacterStatusComponent_MaxStatusValues);
    let unspent = fns()
        .and_then(|f| f.get_num_level_ups)
        .map(|g| unsafe { g(status) }.max(0) as u32)
        .unwrap_or(0);
    let ps = player_state(pc);
    let engram_points = if valid(ps.cast_const()) {
        let free: i32 = read_or(ps.cast_const(), AShooterPlayerState_FreeEngramPoints);
        free.max(0) as u32
    } else {
        0
    };
    Some(PlayerStats {
        level: level_of(base_level, extra_level),
        xp,
        unspent_points: unspent,
        engram_points,
        stats: build_stats(&current, &max),
    })
}

/// Live playability facts for [`crate::agent`] state: the HUD, weapon/dino/inventory,
/// and movement facts the Playability Gate reads instead of guessing. All defaults
/// (blind / bare-handed / not riding / unreadable) when a pointer or symbol is missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveFacts {
    pub hud_visible: bool,
    pub hud: Option<HudDiag>,
    pub equipped_weapon: Option<String>,
    pub mounted_dino: Option<String>,
    pub is_riding: bool,
    pub own_inventory_items: Option<u32>,
    pub remote_inventory: Option<RemoteInventory>,
    pub is_falling: bool,
    pub movement_mode: Option<u8>,
}

/// The HUD is playing only when every layer is actually up and nothing hides it:
/// a live `MyHUD` + player HUD (shown), no hidden/force/extra hide flags, and the
/// hotbar slot list present and shown. Pure, so the gate's rule is unit-tested.
pub fn compute_hud_visible(d: &HudDiag) -> bool {
    d.myhud
        && d.show_hud
        && d.player_hud
        && d.player_hud_visible
        && d.root_visible
        && d.slot_panel_visible
        && d.slot_list_present
        && d.slot_list_visible
        && !d.b_hud_hidden
        && !d.b_force_hidden
        && !d.b_extra_hide
        && !d.b_extra_console_hide
}

fn bool8(p: *const c_void, off: usize) -> bool {
    at::<u8>(p, off).unwrap_or(0) != 0
}

/// A replicated array count worth trusting (a garbage pointer reads as a huge or
/// negative `num` instead of a plausible item count).
fn sane_count(num: i32) -> Option<u32> {
    (0..=2048).contains(&num).then_some(num as u32)
}

/// `TWeakObjectPtr::Get` at `base + off`: these fields are packed index+serial
/// pairs, never raw pointers, so they resolve only through the game's own getter.
fn weak_obj(f: &Fns, base: *const c_void, off: usize) -> *mut c_void {
    let (Some(get), Some(ptr)) = (f.weak_get, field_ptr::<c_void>(base, off)) else {
        return std::ptr::null_mut();
    };
    unsafe { get(ptr) }
}

fn shooter_hud(f: &Fns, pc: *mut c_void) -> *mut c_void {
    f.get_shooter_hud.map(|g| unsafe { g(pc) }).filter(|p| valid(p.cast_const())).unwrap_or(std::ptr::null_mut())
}

fn hud_diag(f: &Fns, pc: *mut c_void) -> HudDiag {
    let mut myhud_ptr: *const c_void = read_or(pc.cast_const(), APlayerController_MyHUD);
    if !valid(myhud_ptr) {
        myhud_ptr = shooter_hud(f, pc).cast_const();
    }
    let myhud = valid(myhud_ptr);
    let player_hud_ptr: *const c_void = if myhud { read_or(myhud_ptr, AShooterHUD_MyPlayerHUD) } else { std::ptr::null() };
    let player_hud = valid(player_hud_ptr);
    let slot_ptr: *const c_void = if player_hud { read_or(player_hud_ptr, UPlayerHUDUI_SlotItemsDataList) } else { std::ptr::null() };
    let slot_list_present = valid(slot_ptr);
    let widget_tree: *const c_void = if player_hud { read_or(player_hud_ptr, UUserWidget_WidgetTree) } else { std::ptr::null() };
    let root_ptr: *const c_void = if valid(widget_tree) { read_or(widget_tree, UWidgetTree_RootWidget) } else { std::ptr::null() };
    let slot_panel_ptr: *const c_void = if player_hud { read_or(player_hud_ptr, UPlayerHUDUI_SlotItemPanel) } else { std::ptr::null() };
    let primary_bars_ptr: *const c_void = if player_hud { read_or(player_hud_ptr, UPlayerHUDUI_PrimaryStatusBarsWidget) } else { std::ptr::null() };
    let show_hud = myhud && (read_or::<u32>(myhud_ptr, AHUD_bShowHUD) & AHUD_bShowHUD_MASK) != 0;
    let allow_game_actions = (read_or::<u8>(pc.cast_const(), ABasePlayerController_bAllowGameActions) & (ABasePlayerController_bAllowGameActions_MASK as u8)) != 0;
    HudDiag {
        myhud,
        player_hud,
        player_hud_visible: player_hud && crate::agent::ui::shown(read_or::<u8>(player_hud_ptr, UWidget_Visiblity)),
        slot_list_present,
        slot_list_visible: slot_list_present && crate::agent::ui::shown(read_or::<u8>(slot_ptr, UWidget_Visiblity)),
        root_visible: valid(root_ptr) && crate::agent::ui::shown(read_or::<u8>(root_ptr, UWidget_Visiblity)),
        slot_panel_visible: valid(slot_panel_ptr) && crate::agent::ui::shown(read_or::<u8>(slot_panel_ptr, UWidget_Visiblity)),
        primary_bars_visible: valid(primary_bars_ptr) && crate::agent::ui::shown(read_or::<u8>(primary_bars_ptr, UWidget_Visiblity)),
        show_hud,
        allow_game_actions,
        b_hud_hidden: myhud && bool8(myhud_ptr, AShooterHUD_bHudHidden),
        b_force_hidden: myhud && bool8(myhud_ptr, AShooterHUD_bForceHUDHidden),
        b_extra_hide: myhud && bool8(myhud_ptr, AShooterHUD_bExtraHideHUD),
        b_extra_console_hide: myhud && bool8(myhud_ptr, AShooterHUD_bExtraConsoleHideHUD),
        initialized_ui_scenes: myhud && bool8(myhud_ptr, AShooterHUD_bInitializedUIScenes),
        hub_visible: player_hud && bool8(player_hud_ptr, UPlayerHUDUI_bHubVisible),
    }
}

fn remote_inventory(f: &Fns, pc: *mut c_void) -> Option<RemoteInventory> {
    let hud = shooter_hud(f, pc);
    if !valid(hud.cast_const()) {
        return None;
    }
    let ui_inv: *const c_void = read_or(hud.cast_const(), AShooterHUD_CurrentOpenedInventory);
    if !valid(ui_inv) || read_or::<u8>(ui_inv, UUI_Inventory_bHasRemoteInventory) == 0 {
        return None;
    }
    let comp = weak_obj(f, ui_inv, UUI_Inventory_ViewingInventoryComp);
    if !valid(comp.cast_const()) {
        return None;
    }
    let item_count = sane_count(arr_at(comp.cast_const(), UPrimalInventoryComponent_InventoryItems).num)?;
    let outer: *const c_void = read_or(comp.cast_const(), UObjectBase_Outer);
    let mut name = if valid(outer) { crate::agent::ui::class_name(outer.addr()) } else { String::new() };
    if name.is_empty() {
        name = crate::agent::ui::class_name(comp.addr());
    }
    Some(RemoteInventory { name, item_count })
}

/// Probe the live game for the playability facts. Survivor fields always read
/// through `crate::ue::player_character(pc)` (riding possesses the dino, so the
/// pawn is the mount, never the survivor); movement reads the possessed pawn.
pub fn live_facts(pc: *mut c_void) -> LiveFacts {
    let mut facts = LiveFacts::default();
    if !valid(pc.cast_const()) {
        return facts;
    }
    let Some(f) = fns() else { return facts };

    let p = pawn(pc);
    if valid(p.cast_const()) {
        let movement: *const c_void = read_or(p.cast_const(), ACharacter_CharacterMovement);
        if valid(movement) {
            if let Some(mode) = at::<u8>(movement, UCharacterMovementComponent_MovementMode) {
                facts.movement_mode = Some(mode);
                facts.is_falling = mode == 2;
            }
        }
    }

    if let Some(survivor) = crate::ue::player_character(pc) {
        let s = survivor.ptr().cast_const();
        let weapon: *const c_void = read_or(s, AShooterCharacter_CurrentWeapon);
        if valid(weapon) {
            let name = crate::agent::ui::class_name(weapon.addr());
            if !name.is_empty() {
                facts.equipped_weapon = Some(name);
            }
        }
        let riding_flags: u32 = read_or(s, AShooterCharacter_bIsRiding);
        facts.is_riding = riding_flags & AShooterCharacter_bIsRiding_MASK != 0;
        let dino = weak_obj(f, s, AShooterCharacter_RidingDino);
        if valid(dino.cast_const()) {
            let name = crate::agent::ui::class_name(dino.addr());
            if !name.is_empty() {
                facts.mounted_dino = Some(name);
            }
        }
        let inv: *const c_void = read_or(s, AShooterCharacter_MyInventoryComponent);
        if valid(inv) {
            facts.own_inventory_items = sane_count(arr_at(inv, UPrimalInventoryComponent_InventoryItems).num);
        }
    }

    facts.remote_inventory = remote_inventory(f, pc);
    let diag = hud_diag(f, pc);
    facts.hud_visible = compute_hud_visible(&diag);
    facts.hud = Some(diag);
    facts
}

mod consume;
mod craft;
mod drive;
mod transfer;
pub(super) use transfer::StackWait;
use consume::{suicide, use_consumable};
use craft::{execute_craft, execute_place, parse_craft_spec, parse_place_spec, CraftSpec, PlaceSpec};
use transfer::{
    execute_transfer, list_transferable, parse_transfer_spec, TransferDir, TransferSpec,
};

#[cfg(test)]
mod tests;

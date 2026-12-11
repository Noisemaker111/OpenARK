//! Client-side `<1 ms` zero-restart Workshop mod teardown (`arkmods mod_disable <id> [<folder>]`):
//! walks `GUObjectArray` on the game thread with a per-`UClass*` cache, collapses and detaches any
//! `UUserWidget` / `UPrimalUI` from `/Game/Mods/<mod_id>/` or `/Game/Mods/<mod_folder>/` via
//! `UWidget::SetVisibility(Collapsed)` + virtual `RemoveFromViewport()` + `UWidget::RemoveFromParent()`
//! (never manually freeing or marking pending kill — UE4 GC collects safely), deactivates any
//! lingering client `APrimalBuff`, prunes client `FPackageName::ActiveMods` & `PrimalGameDataOverride`,
//! and keeps the disabled mod list active for the session to suppress Blueprint timer re-spawns.

use crate::ue::{FString, TArray, gframe_counter, pe_image_size, read_fstring, sym};
use core::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

// ---------------------------------------------------------------------------
// Verified ShooterGame.exe PDB symbols & offsets
// ---------------------------------------------------------------------------

const SYM_GUOBJECT_ARRAY: &str = "?GUObjectArray@@3VFUObjectArray@@A";
const SYM_FNAME_GETNAMES: &str =
    "?GetNames@FName@@CAAEAV?$TStaticIndirectArrayThreadSafeRead@UFNameEntry@@$0EAAAAA@$0EAAA@@@XZ";
const SYM_NAME_TO_STRING: &str = "?ToString@FName@@QEBAXAEAVFString@@@Z";
const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
const SYM_USTR_IS_CHILD_OF: &str = "?IsChildOf@UStruct@@QEBA_NPEBV1@@Z";
const SYM_USER_WIDGET_STATIC_CLASS: &str = "?StaticClass@UUserWidget@@SAPEAVUClass@@XZ";
const SYM_PRIMAL_BUFF_STATIC_CLASS: &str = "?StaticClass@APrimalBuff@@SAPEAVUClass@@XZ";
const SYM_USER_WIDGET_VT: &str = "??_7UUserWidget@@6B@";
const SYM_REMOVE_FROM_VIEWPORT: &str = "?RemoveFromViewport@UUserWidget@@UEAAXXZ";
const SYM_WIDGET_IS_VISIBLE: &str = "?IsVisible@UWidget@@QEAA_NXZ";
const SYM_PRIMAL_BUFF_DEACTIVATE: &str = "?Deactivate@APrimalBuff@@UEAAXXZ";
const SYM_GENGINE: &str = "?GEngine@@3PEAVUEngine@@EA";
const SYM_ACTIVE_MODS: &str =
    "?ActiveMods@FPackageName@@0V?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@A";
const SYM_ASSIGN_MODS: &str =
    "??4?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAAAEAV0@AEBV0@@Z";
const SYM_FREE_MODS: &str =
    "??1?$TArray@VFModInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@QEAA@XZ";

const SYMS_SET_VISIBILITY: &[&str] = &[
    "?SetVisibility@UWidget@@UEAAXW4ESlateVisibility@@@Z",
    "?SetVisibility@UWidget@@QEAAXW4ESlateVisibility@@@Z",
    "?SetVisibility@UWidget@@UEAAXW4Type@ESlateVisibility@@@Z",
    "?SetVisibility@UWidget@@QEAAXW4Type@ESlateVisibility@@@Z",
    "?SetVisibility@UWidget@@UEAAXV?$TEnumAsByte@W4Type@ESlateVisibility@@@@@Z",
    "?SetVisibility@UWidget@@QEAAXV?$TEnumAsByte@W4Type@ESlateVisibility@@@@@Z",
];

const SYMS_REMOVE_FROM_PARENT: &[&str] = &[
    "?RemoveFromParent@UWidget@@UEAAXXZ",
    "?RemoveFromParent@UWidget@@QEAAXXZ",
];

const SYMS_SET_ACTOR_TICK_ENABLED: &[&str] = &[
    "?SetActorTickEnabled@AActor@@QEAAX_N@Z",
    "?SetActorTickEnabled@AActor@@UEAAX_N@Z",
];

const SYMS_PRIMAL_BUFF_VT: &[&str] = &[
    "??_7APrimalBuff@@6B@",
    "??_7APrimalBuff@@6BAActor@@@",
];

/// Verified Windows client vtable slot for `UUserWidget::RemoveFromViewport` (`+0x358`).
const FALLBACK_SLOT_REMOVE_FROM_VIEWPORT: usize = 107;
/// Verified Windows client vtable slot for `APrimalBuff::Deactivate` (`+0xa50`).
const FALLBACK_SLOT_PRIMAL_BUFF_DEACTIVATE: usize = 330;
/// `IOnlineSubsystem::ConvertIdsToModInfos` slot (`[vtable+10h]`, matches `livemods.rs`).
const SLOT_CONVERT_IDS: usize = 2;

/// `ESlateVisibility::Collapsed = 1`: immediately stops Slate layout, paint & input hit-testing.
const SLATE_VISIBILITY_COLLAPSED: u8 = 1;
/// `RF_ClassDefaultObject | RF_ArchetypeObject | RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
const INVALID_OBJ_FLAGS: u32 = 0x1c130;

/// Verified Windows `UObjectBase` / `UStruct` / `APrimalBuff` / `UPrimalGameData` offsets.
const OBJ_FLAGS_OFF: usize = 0x08;
const OBJ_CLASS_OFF: usize = 0x10;
const OBJ_NAME_OFF: usize = 0x18;
const OBJ_OUTER_OFF: usize = 0x20;
const USTRUCT_SUPER_OFF: usize = 0x30;
const PRIMAL_BUFF_DEACTIVATED_OFF: usize = 0x544;
const PRIMAL_BUFF_DEACTIVATED_BIT: u8 = 1 << 1;
const UENGINE_GAME_SINGLETON_OFF: usize = 0x01d0;
const UPRIMAL_GLOBALS_GAMEDATA_OVERRIDE_OFF: usize = 0x0030;
const PGD_ADDITIONAL_DEFAULT_BUFFS_OFF: usize = 0x1a10;
const FBUFF_ADDITION_STRIDE: usize = 0x18;
const FBUFF_ADDITION_BUFFS_OFF: usize = 0x08;
const FMODINFO_SIZE: usize = 0x30;

/// Suppression sweep cadence: frequent for ~5 s after a disable (catches Blueprint timers),
/// then once per ~60 frames (~1 s) for the rest of the session.
const FAST_SUPPRESS_FRAMES: u32 = 300;
const FAST_SUPPRESS_STRIDE: u32 = 10;
const STEADY_SUPPRESS_STRIDE: u32 = 60;

#[repr(C)]
struct FUObjectItem16 {
    object: *mut u8,
    serial_number: i32,
    _pad: i32,
}
const _: () = assert!(core::mem::size_of::<FUObjectItem16>() == 16);

#[repr(C)]
struct FNameEntry {
    index: i32,
    _pad: i32,
    _hash_next: *const FNameEntry,
}

#[repr(C)]
struct NameEntryArray {
    chunks: [*const *const FNameEntry; 256],
    _num_elements: i32,
    num_chunks: i32,
}

type GetNamesFn = unsafe extern "system" fn() -> *const NameEntryArray;
type NameToStringFn = unsafe extern "system" fn(*const u8, *mut FString);
type FreeFn = unsafe extern "system" fn(*mut c_void);
type IsChildOfFn = unsafe extern "system" fn(*const c_void, *const c_void) -> bool;
type StaticClassFn = unsafe extern "system" fn() -> *const c_void;
/// MSVC Win64 ABI passes non-trivial `TEnumAsByte<ESlateVisibility::Type>` by pointer in `rdx`
/// (verified at `ShooterGame.exe!UWidget::SetVisibility+0x0a`: `movzx eax, byte ptr [rdx]`).
type SetVisibilityFn = unsafe extern "system" fn(*mut c_void, *const u8);
type VoidMethodFn = unsafe extern "system" fn(*mut c_void);
type IsVisibleFn = unsafe extern "system" fn(*mut c_void) -> bool;
type SetActorTickFn = unsafe extern "system" fn(*mut c_void, bool);
type AssignModsFn = unsafe extern "system" fn(*mut TArray, *const TArray) -> *mut TArray;
type FreeModsFn = unsafe extern "system" fn(*mut TArray);
type ConvertIdsFn = unsafe extern "system" fn(*mut c_void, *const TArray, *mut TArray);

struct Fns {
    exe_start: usize,
    exe_end: usize,
    guobject_array: usize,
    get_names: Option<GetNamesFn>,
    name_to_string: Option<NameToStringFn>,
    free: Option<FreeFn>,
    is_child_of: IsChildOfFn,
    user_widget_class: StaticClassFn,
    primal_buff_class: Option<StaticClassFn>,
    set_visibility: Option<SetVisibilityFn>,
    remove_from_parent: Option<VoidMethodFn>,
    is_visible: Option<IsVisibleFn>,
    set_actor_tick_enabled: Option<SetActorTickFn>,
    remove_from_viewport_slot: usize,
    primal_buff_deactivate_slot: usize,
    gengine: usize,
    active_mods: usize,
    assign_mods: Option<AssignModsFn>,
    free_mods: Option<FreeModsFn>,
}

static FNS: OnceLock<Option<Fns>> = OnceLock::new();
static HAS_WORK: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Mutex<DisableState>> = OnceLock::new();

fn state() -> &'static Mutex<DisableState> {
    STATE.get_or_init(|| Mutex::new(DisableState::default()))
}

#[derive(Default)]
struct DisableState {
    pending: Vec<DisabledMod>,
    active: Vec<DisabledMod>,
    /// Live widget instances already collapsed & detached: `(obj_ptr, item_index, serial_number)`.
    detached: HashSet<(usize, usize, i32)>,
    last_disable_frame: u32,
    last_sweep_frame: u32,
    outbox: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisabledMod {
    matcher: ModPrefixMatcher,
}

// ---------------------------------------------------------------------------
// Pure, offline-tested prefix resolution & wire codec
// ---------------------------------------------------------------------------

#[inline]
fn is_canonical_ptr(ptr: usize) -> bool {
    ptr >= 0x10000 && ptr < 0x0000_8000_0000_0000 && (ptr & 0x7) == 0
}

fn sanitize_folder(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/').trim_matches('\\').trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn push_unique_ci(out: &mut Vec<String>, candidate: String) {
    if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&candidate)) {
        out.push(candidate);
    }
}

fn read_ue_fstring(data: &[u8], at: &mut usize) -> Option<String> {
    let hdr = data.get(*at..*at + 4)?;
    let raw_len = i32::from_le_bytes(hdr.try_into().ok()?);
    *at += 4;
    if raw_len == 0 {
        return Some(String::new());
    }
    if raw_len > 0 {
        let n = usize::try_from(raw_len).ok()?;
        let bytes = data.get(*at..*at + n)?;
        *at += n;
        let stripped = bytes.strip_suffix(&[0]).unwrap_or(bytes);
        Some(String::from_utf8_lossy(stripped).into_owned())
    } else {
        let units = usize::try_from(raw_len.checked_neg()?).ok()?;
        let byte_len = units.checked_mul(2)?;
        let bytes = data.get(*at..*at + byte_len)?;
        *at += byte_len;
        let mut u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if u16s.last() == Some(&0) {
            u16s.pop();
        }
        Some(String::from_utf16_lossy(&u16s))
    }
}

/// Extracts the cooked folder name from `Content/Mods/<id>/mod.info`.
pub fn parse_mod_info_folder(info: &[u8]) -> Option<String> {
    let mut at = 0usize;
    let raw = read_ue_fstring(info, &mut at)?;
    sanitize_folder(&raw)
}

/// Extracts `/Game/Mods/<folder>/` references from `Content/Mods/<id>/modmeta.info`.
pub fn parse_modmeta_folders(meta: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if meta.len() >= 4 {
        let count = u32::from_le_bytes([meta[0], meta[1], meta[2], meta[3]]) as usize;
        if count <= 1024 {
            let mut at = 4usize;
            for _ in 0..count {
                let Some(_k) = read_ue_fstring(meta, &mut at) else { break };
                let Some(v) = read_ue_fstring(meta, &mut at) else { break };
                extract_game_mods_folders(&v, &mut out);
            }
        }
    }
    let lossy = String::from_utf8_lossy(meta);
    extract_game_mods_folders(&lossy, &mut out);
    out
}

fn extract_game_mods_folders(text: &str, out: &mut Vec<String>) {
    const NEEDLE: &[u8] = b"/game/mods/";
    let bytes = text.as_bytes();
    if bytes.len() < NEEDLE.len() {
        return;
    }
    let mut i = 0usize;
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            let start = i + NEEDLE.len();
            let mut end = start;
            while end < bytes.len() {
                let b = bytes[end];
                if b == b'/' || b == b'\\' || b == 0 || b == b'\r' || b == b'\n' || b == b' ' || b == b'"' || b == b'\'' {
                    break;
                }
                end += 1;
            }
            if end > start
                && let Ok(seg) = std::str::from_utf8(&bytes[start..end])
                && let Some(clean) = sanitize_folder(seg)
            {
                push_unique_ci(out, clean);
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
}

fn resolve_local_mod_folders(mods_dir: &Path, mod_id: u64) -> Vec<String> {
    let dir = mods_dir.join(mod_id.to_string());
    let mut folders = Vec::new();
    if let Ok(info) = std::fs::read(dir.join("mod.info"))
        && let Some(folder) = parse_mod_info_folder(&info)
    {
        push_unique_ci(&mut folders, folder);
    }
    if let Ok(meta) = std::fs::read(dir.join("modmeta.info")) {
        for folder in parse_modmeta_folders(&meta) {
            push_unique_ci(&mut folders, folder);
        }
    }
    folders
}

/// Parses the wire argument of `arkmods mod_disable <mod_id> [<folder>[,<folder2>...]]`.
pub fn parse_mod_disable_arg(arg: &str) -> Option<(u64, Vec<String>)> {
    let mut parts = arg.split_whitespace();
    let mod_id = parts.next()?.parse::<u64>().ok().filter(|&id| id > 0)?;
    let id_str = mod_id.to_string();
    let mut folders = Vec::new();
    for tok in parts {
        for piece in tok.split(',') {
            if let Some(clean) = sanitize_folder(piece)
                && !clean.eq_ignore_ascii_case(&id_str)
            {
                push_unique_ci(&mut folders, clean);
            }
        }
    }
    Some((mod_id, folders))
}

/// Dual-prefix matcher covering BOTH `/Game/Mods/<mod_id>/` and `/Game/Mods/<mod_folder>/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModPrefixMatcher {
    mod_id: u64,
    folders: Vec<String>,
    prefixes: Vec<String>,
}

impl ModPrefixMatcher {
    pub fn from_id_and_folders(mod_id: u64, folders: &[String]) -> Self {
        let id_str = mod_id.to_string();
        let mut clean_folders = Vec::new();
        let mut prefixes = vec![format!("/game/mods/{id_str}/")];
        for raw in folders {
            if let Some(f) = sanitize_folder(raw) {
                if !f.eq_ignore_ascii_case(&id_str) {
                    push_unique_ci(&mut clean_folders, f.clone());
                }
                let p = format!("/game/mods/{}/", f.to_ascii_lowercase());
                if !prefixes.contains(&p) {
                    prefixes.push(p);
                }
            }
        }
        Self { mod_id, folders: clean_folders, prefixes }
    }

    pub fn merge_folders(&mut self, more: &[String]) {
        let id_str = self.mod_id.to_string();
        for raw in more {
            if let Some(f) = sanitize_folder(raw) {
                if !f.eq_ignore_ascii_case(&id_str) {
                    push_unique_ci(&mut self.folders, f.clone());
                }
                let p = format!("/game/mods/{}/", f.to_ascii_lowercase());
                if !self.prefixes.contains(&p) {
                    self.prefixes.push(p);
                }
            }
        }
    }

    pub fn mod_id(&self) -> u64 {
        self.mod_id
    }

    pub fn primary_folder(&self) -> Option<&str> {
        self.folders.first().map(String::as_str)
    }

    /// True iff `package_path` belongs to `/Game/Mods/<mod_id>/` or `/Game/Mods/<mod_folder>/`
    /// (case-insensitive, enforcing segment boundaries).
    pub fn matches_package(&self, package_path: &str) -> bool {
        let pb = package_path.as_bytes();
        for prefix in &self.prefixes {
            let pre = prefix.as_bytes();
            if pb.len() >= pre.len() && pb[..pre.len()].eq_ignore_ascii_case(pre) {
                return true;
            }
            let bare = &pre[..pre.len() - 1];
            if pb.len() == bare.len() && pb.eq_ignore_ascii_case(bare) {
                return true;
            }
        }
        false
    }
}

/// Decides whether a periodic suppression sweep is due on `frame`.
fn suppression_sweep_due(frame: u32, last_disable_frame: u32, last_sweep_frame: u32) -> bool {
    let since_disable = frame.wrapping_sub(last_disable_frame);
    let stride = if since_disable <= FAST_SUPPRESS_FRAMES {
        FAST_SUPPRESS_STRIDE
    } else {
        STEADY_SUPPRESS_STRIDE
    };
    frame.wrapping_sub(last_sweep_frame) >= stride
}

// ---------------------------------------------------------------------------
// Public entry points for `livemods.rs`
// ---------------------------------------------------------------------------

/// Queues a zero-restart live mod disable received from the server (`arkmods mod_disable <arg>`).
/// Safe to call from the inbox dispatcher; actual UE4 object/widget teardown runs on the game
/// thread in [`tick_pending_disables`].
pub fn handle_mod_disable(arg: &str) {
    let Some((mod_id, mut folders)) = parse_mod_disable_arg(arg) else {
        crate::log(&format!("mod_disable: ignoring malformed argument '{arg}'"));
        return;
    };

    // Enrich with local `ShooterGame/Content/Mods/<mod_id>/{mod.info,modmeta.info}` if present.
    let dir = crate::exe_dir();
    if let Some(sg) = dir.parent().and_then(|p| p.parent()) {
        let mods_dir = sg.join("Content").join("Mods");
        for f in resolve_local_mod_folders(&mods_dir, mod_id) {
            push_unique_ci(&mut folders, f);
        }
    }

    let matcher = ModPrefixMatcher::from_id_and_folders(mod_id, &folders);
    crate::log(&format!(
        "mod_disable: queued live removal of mod {} (folder={})",
        matcher.mod_id(),
        matcher.primary_folder().unwrap_or("-")
    ));
    if let Ok(mut st) = state().lock() {
        if let Some(existing) = st.pending.iter_mut().find(|m| m.matcher.mod_id() == mod_id) {
            existing.matcher.merge_folders(&folders);
        } else {
            st.pending.push(DisabledMod { matcher });
        }
        HAS_WORK.store(true, Ordering::Release);
    }
}

/// Game-thread per-tick driver: immediately detaches widgets & syncs mod state for any newly
/// queued `mod_disable` requests, and periodically suppresses widgets re-created by Blueprint
/// timers for any mod disabled during this session. Costs 1 atomic load (~1 ns) when idle.
pub fn tick_pending_disables() {
    if !HAS_WORK.load(Ordering::Relaxed) {
        return;
    }

    let frame = gframe_counter();
    let (pending, active_snapshot, should_suppress) = {
        let Ok(mut st) = state().lock() else { return };
        let pending = std::mem::take(&mut st.pending);
        for item in &pending {
            if let Some(existing) = st
                .active
                .iter_mut()
                .find(|m| m.matcher.mod_id() == item.matcher.mod_id())
            {
                existing.matcher.merge_folders(&item.matcher.folders);
            } else {
                st.active.push(item.clone());
            }
        }
        if !pending.is_empty() {
            st.last_disable_frame = frame;
            st.last_sweep_frame = frame;
        }
        let should_suppress = pending.is_empty()
            && !st.active.is_empty()
            && suppression_sweep_due(frame, st.last_disable_frame, st.last_sweep_frame);
        if should_suppress {
            st.last_sweep_frame = frame;
        }
        if st.active.is_empty() && st.pending.is_empty() {
            HAS_WORK.store(false, Ordering::Release);
            return;
        }
        let snap: Vec<ModPrefixMatcher> = st.active.iter().map(|m| m.matcher.clone()).collect();
        (pending, snap, should_suppress)
    };

    if pending.is_empty() && !should_suppress {
        return;
    }

    let Some(fns) = resolve_fns() else {
        if !pending.is_empty() {
            crate::log("mod_disable: UE4 symbols unavailable; cannot detach widgets");
        }
        return;
    };

    if !pending.is_empty() {
        for item in &pending {
            let t0 = Instant::now();
            let (widgets_detached, buffs_deactivated) =
                sweep_and_detach(fns, std::slice::from_ref(&item.matcher), true);
            let active_pruned = prune_client_active_mods(item.matcher.mod_id(), fns);
            let pgd_pruned = prune_client_pgd_default_buffs(&item.matcher, fns);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            crate::log(&format!(
                "mod_disable: mod {} (folder={}) detached {} widget(s), deactivated {} buff(s), active_mods_pruned={}, pgd_buffs_pruned={} in {:.2} ms",
                item.matcher.mod_id(),
                item.matcher.primary_folder().unwrap_or("-"),
                widgets_detached,
                buffs_deactivated,
                active_pruned,
                pgd_pruned,
                ms
            ));
            crate::diag::event(
                "livemods_mod_disabled",
                &item.matcher.mod_id().to_string(),
                &format!(
                    "\"widgets\":{widgets_detached},\"buffs\":{buffs_deactivated},\"ms\":{ms:.2}"
                ),
            );
            if let Ok(mut st) = state().lock() {
                st.outbox.push(format!(
                    "mod_disabled {} {} {:.2}",
                    item.matcher.mod_id(),
                    widgets_detached,
                    ms
                ));
            }
        }
    } else if should_suppress {
        let (widgets_detached, buffs_deactivated) = sweep_and_detach(fns, &active_snapshot, false);
        if widgets_detached > 0 || buffs_deactivated > 0 {
            crate::log(&format!(
                "mod_disable: suppressed {} re-spawned widget(s) and {} buff(s)",
                widgets_detached, buffs_deactivated
            ));
        }
    }
}

/// Pops the next `mod_disabled <mod_id> <widgets> <ms>` reply queued for the server.
#[allow(dead_code)]
pub fn pop_reply() -> Option<String> {
    let mut st = state().lock().ok()?;
    if st.outbox.is_empty() {
        None
    } else {
        Some(st.outbox.remove(0))
    }
}

/// Clears session-scoped disabled-mod state (e.g. when returning to the main menu).
#[allow(dead_code)]
pub fn forget() {
    HAS_WORK.store(false, Ordering::Release);
    if let Ok(mut st) = state().lock() {
        st.pending.clear();
        st.active.clear();
        st.detached.clear();
        st.outbox.clear();
    }
}

// ---------------------------------------------------------------------------
// PDB symbol resolution & safe game-thread UE4 helpers
// ---------------------------------------------------------------------------

fn sym_any(candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|&name| sym(name))
}

fn find_vtable_slot(vt_addr: usize, target_fn: usize, max_slots: usize) -> Option<usize> {
    if !is_canonical_ptr(vt_addr) || target_fn == 0 {
        return None;
    }
    let vt = vt_addr as *const usize;
    for slot in 0..max_slots {
        if unsafe { *vt.add(slot) } == target_fn {
            return Some(slot);
        }
    }
    None
}

fn resolve_fns() -> Option<&'static Fns> {
    FNS.get_or_init(|| {
        let guobject_array = sym(SYM_GUOBJECT_ARRAY)?;
        let is_child_of = unsafe { std::mem::transmute::<usize, IsChildOfFn>(sym(SYM_USTR_IS_CHILD_OF)?) };
        let user_widget_class =
            unsafe { std::mem::transmute::<usize, StaticClassFn>(sym(SYM_USER_WIDGET_STATIC_CLASS)?) };

        let exe_start = crate::exe_base();
        let raw_size = unsafe { pe_image_size(exe_start) };
        let exe_size = if raw_size > 0 { raw_size } else { 0x0800_0000 };
        let exe_end = exe_start.saturating_add(exe_size);

        let remove_from_viewport_slot = sym(SYM_USER_WIDGET_VT)
            .zip(sym(SYM_REMOVE_FROM_VIEWPORT))
            .and_then(|(vt, target)| find_vtable_slot(vt, target, 256))
            .unwrap_or(FALLBACK_SLOT_REMOVE_FROM_VIEWPORT);

        let primal_buff_deactivate_slot = sym_any(SYMS_PRIMAL_BUFF_VT)
            .zip(sym(SYM_PRIMAL_BUFF_DEACTIVATE))
            .and_then(|(vt, target)| find_vtable_slot(vt, target, 512))
            .unwrap_or(FALLBACK_SLOT_PRIMAL_BUFF_DEACTIVATE);

        Some(Fns {
            exe_start,
            exe_end,
            guobject_array,
            get_names: sym(SYM_FNAME_GETNAMES).map(|a| unsafe { std::mem::transmute::<usize, GetNamesFn>(a) }),
            name_to_string: sym(SYM_NAME_TO_STRING).map(|a| unsafe { std::mem::transmute::<usize, NameToStringFn>(a) }),
            free: sym(SYM_FMEMORY_FREE).map(|a| unsafe { std::mem::transmute::<usize, FreeFn>(a) }),
            is_child_of,
            user_widget_class,
            primal_buff_class: sym(SYM_PRIMAL_BUFF_STATIC_CLASS)
                .map(|a| unsafe { std::mem::transmute::<usize, StaticClassFn>(a) }),
            set_visibility: sym_any(SYMS_SET_VISIBILITY)
                .map(|a| unsafe { std::mem::transmute::<usize, SetVisibilityFn>(a) }),
            remove_from_parent: sym_any(SYMS_REMOVE_FROM_PARENT)
                .map(|a| unsafe { std::mem::transmute::<usize, VoidMethodFn>(a) }),
            is_visible: sym(SYM_WIDGET_IS_VISIBLE)
                .map(|a| unsafe { std::mem::transmute::<usize, IsVisibleFn>(a) }),
            set_actor_tick_enabled: sym_any(SYMS_SET_ACTOR_TICK_ENABLED)
                .map(|a| unsafe { std::mem::transmute::<usize, SetActorTickFn>(a) }),
            remove_from_viewport_slot,
            primal_buff_deactivate_slot,
            gengine: sym(SYM_GENGINE).unwrap_or(0),
            active_mods: sym(SYM_ACTIVE_MODS).unwrap_or(0),
            assign_mods: sym(SYM_ASSIGN_MODS).map(|a| unsafe { std::mem::transmute::<usize, AssignModsFn>(a) }),
            free_mods: sym(SYM_FREE_MODS).map(|a| unsafe { std::mem::transmute::<usize, FreeModsFn>(a) }),
        })
    })
    .as_ref()
}

fn read_fname_text(fns: &Fns, name_idx: i32) -> Option<String> {
    if name_idx < 0 {
        return None;
    }
    if let Some(get_names) = fns.get_names {
        let table = unsafe { get_names() };
        if is_canonical_ptr(table as usize) {
            let ci = (name_idx as usize) >> 14;
            let ei = (name_idx as usize) & 0x3fff;
            let num_chunks = unsafe { (*table).num_chunks };
            if ci < 256 && (ci as i32) < num_chunks {
                let chunk = unsafe { (*table).chunks[ci] };
                if is_canonical_ptr(chunk as usize) {
                    let entry = unsafe { *chunk.add(ei) };
                    if is_canonical_ptr(entry as usize) {
                        let is_wide = (unsafe { (*entry).index } & 1) != 0;
                        let base = unsafe { (entry as *const u8).add(0x10) };
                        if is_wide {
                            let p = base as *const u16;
                            let len = (0..512).take_while(|&i| unsafe { *p.add(i) } != 0).count();
                            return Some(String::from_utf16_lossy(unsafe {
                                std::slice::from_raw_parts(p, len)
                            }));
                        } else {
                            let len = (0..512).take_while(|&i| unsafe { *base.add(i) } != 0).count();
                            return Some(
                                String::from_utf8_lossy(unsafe {
                                    std::slice::from_raw_parts(base, len)
                                })
                                .into_owned(),
                            );
                        }
                    }
                }
            }
        }
    }
    if let (Some(to_str), Some(free)) = (fns.name_to_string, fns.free) {
        let raw = [name_idx, 0i32];
        let mut out = FString::empty();
        unsafe { to_str(raw.as_ptr() as *const u8, &mut out) };
        let text = read_fstring(&out);
        if !out.data.is_null() {
            unsafe { free(out.data as *mut c_void) };
        }
        return Some(text);
    }
    None
}

fn outermost_package_name(fns: &Fns, obj: usize) -> Option<String> {
    if !is_canonical_ptr(obj) {
        return None;
    }
    let mut cur = obj;
    for _ in 0..32 {
        let next = unsafe { *((cur + OBJ_OUTER_OFF) as *const usize) };
        if next == 0 {
            let name_idx = unsafe { *((cur + OBJ_NAME_OFF) as *const i32) };
            return read_fname_text(fns, name_idx);
        }
        if !is_canonical_ptr(next) {
            return None;
        }
        cur = next;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClassKind {
    Other,
    ModWidget,
    ModBuff,
}

fn class_matches_any(fns: &Fns, cls: usize, matchers: &[ModPrefixMatcher]) -> bool {
    let mut cur = cls;
    for _ in 0..32 {
        if !is_canonical_ptr(cur) {
            break;
        }
        if let Some(pkg) = outermost_package_name(fns, cur) {
            if pkg.starts_with("/Script/") {
                break;
            }
            if matchers.iter().any(|m| m.matches_package(&pkg)) {
                return true;
            }
        }
        cur = unsafe { *((cur + USTRUCT_SUPER_OFF) as *const usize) };
    }
    false
}

/// Linear scan of `GUObjectArray` with per-`UClass*` cache. Collects matching widgets & buffs
/// first, then collapses + detaches widgets cleanly without manual destruction (UE4 GC collects).
fn sweep_and_detach(
    fns: &Fns,
    matchers: &[ModPrefixMatcher],
    force_all: bool,
) -> (u32, u32) {
    if matchers.is_empty() || !is_canonical_ptr(fns.guobject_array) {
        return (0, 0);
    }
    let uw_cls = unsafe { (fns.user_widget_class)() };
    if !is_canonical_ptr(uw_cls as usize) {
        return (0, 0);
    }
    let buff_cls = fns.primal_buff_class.map(|f| unsafe { f() }).filter(|&p| is_canonical_ptr(p as usize));

    let num_elements = unsafe { *((fns.guobject_array + 0x24) as *const i32) };
    let num_chunks = unsafe { *((fns.guobject_array + 0x2C) as *const i32) };
    let objects = unsafe { *((fns.guobject_array + 0x10) as *const *const *const FUObjectItem16) };
    if !is_canonical_ptr(objects as usize) || num_elements <= 0 || num_chunks <= 0 || num_chunks > 1024 {
        return (0, 0);
    }

    let total = (num_elements as usize).min((num_chunks as usize) * 65_536);
    let mut class_cache: HashMap<usize, ClassKind> = HashMap::with_capacity(512);
    let mut widgets: Vec<(usize, usize, i32)> = Vec::new();
    let mut buffs: Vec<usize> = Vec::new();

    for ci in 0..(num_chunks as usize) {
        let chunk = unsafe { *objects.add(ci) };
        if !is_canonical_ptr(chunk as usize) {
            continue;
        }
        let chunk_start = ci * 65_536;
        if chunk_start >= total {
            break;
        }
        let chunk_len = (total - chunk_start).min(65_536);
        for ei in 0..chunk_len {
            let item = unsafe { &*chunk.add(ei) };
            let obj = item.object as usize;
            if !is_canonical_ptr(obj) {
                continue;
            }
            let flags = unsafe { *((obj + OBJ_FLAGS_OFF) as *const u32) };
            if (flags & INVALID_OBJ_FLAGS) != 0 {
                continue;
            }
            let cls = unsafe { *((obj + OBJ_CLASS_OFF) as *const usize) };
            if !is_canonical_ptr(cls) {
                continue;
            }
            let kind = *class_cache.entry(cls).or_insert_with(|| {
                if !class_matches_any(fns, cls, matchers) {
                    return ClassKind::Other;
                }
                if unsafe { (fns.is_child_of)(cls as *const c_void, uw_cls) } {
                    ClassKind::ModWidget
                } else if buff_cls.is_some_and(|bc| unsafe { (fns.is_child_of)(cls as *const c_void, bc) }) {
                    ClassKind::ModBuff
                } else {
                    ClassKind::Other
                }
            });
            match kind {
                ClassKind::ModWidget => widgets.push((obj, chunk_start + ei, item.serial_number)),
                ClassKind::ModBuff => buffs.push(obj),
                ClassKind::Other => {}
            }
        }
    }

    let mut widgets_detached = 0u32;
    let mut newly_detached: Vec<(usize, usize, i32)> = Vec::new();
    let already_detached: HashSet<(usize, usize, i32)> = if force_all {
        HashSet::new()
    } else {
        state()
            .lock()
            .map(|st| st.detached.clone())
            .unwrap_or_default()
    };

    for (obj, idx, serial) in widgets {
        let flags = unsafe { *((obj + OBJ_FLAGS_OFF) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        let key = (obj, idx, serial);
        if !force_all && already_detached.contains(&key) {
            let visible = fns
                .is_visible
                .is_some_and(|is_vis| unsafe { is_vis(obj as *mut c_void) });
            if !visible {
                continue;
            }
        }
        let ptr = obj as *mut c_void;
        if let Some(set_vis) = fns.set_visibility {
            let collapsed = SLATE_VISIBILITY_COLLAPSED;
            unsafe { set_vis(ptr, &collapsed as *const u8) };
        }
        // Virtual `UUserWidget::RemoveFromViewport` (dispatches to `UPrimalUI::RemoveFromViewport`).
        let vt = unsafe { *(obj as *const *const usize) };
        if is_canonical_ptr(vt as usize) {
            let fn_ptr = unsafe { *vt.add(fns.remove_from_viewport_slot) };
            if fn_ptr >= fns.exe_start && fn_ptr < fns.exe_end {
                let remove_vp: VoidMethodFn = unsafe { std::mem::transmute(fn_ptr) };
                unsafe { remove_vp(ptr) };
            }
        }
        if let Some(remove_parent) = fns.remove_from_parent {
            unsafe { remove_parent(ptr) };
        }
        newly_detached.push(key);
        widgets_detached += 1;
    }

    if !newly_detached.is_empty()
        && let Ok(mut st) = state().lock()
    {
        for key in newly_detached {
            st.detached.insert(key);
        }
        // Cap tracking set so long sessions never accumulate stale entries after GC.
        if st.detached.len() > 2048 {
            st.detached.clear();
        }
    }

    let mut buffs_deactivated = 0u32;
    for obj in buffs {
        let flags = unsafe { *((obj + OBJ_FLAGS_OFF) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            continue;
        }
        let ptr = obj as *mut c_void;
        if let Some(set_tick) = fns.set_actor_tick_enabled {
            unsafe { set_tick(ptr, false) };
        }
        let deactivated = (unsafe { *((obj + PRIMAL_BUFF_DEACTIVATED_OFF) as *const u8) }
            & PRIMAL_BUFF_DEACTIVATED_BIT)
            != 0;
        if !deactivated {
            let vt = unsafe { *(obj as *const *const usize) };
            if is_canonical_ptr(vt as usize) {
                let fn_ptr = unsafe { *vt.add(fns.primal_buff_deactivate_slot) };
                if fn_ptr >= fns.exe_start && fn_ptr < fns.exe_end {
                    let deactivate: VoidMethodFn = unsafe { std::mem::transmute(fn_ptr) };
                    unsafe { deactivate(ptr) };
                    buffs_deactivated += 1;
                }
            }
        }
    }

    (widgets_detached, buffs_deactivated)
}

/// Removes `mod_id` from client `FPackageName::ActiveMods` using UE4's own `ConvertIdsToModInfos`
/// + `TArray<FModInfo>::operator=` + destructor (zero memory leaks, keeps fast-reconnect valid).
fn prune_client_active_mods(mod_id: u64, fns: &Fns) -> bool {
    let (Some(assign), Some(free_mods)) = (fns.assign_mods, fns.free_mods) else {
        return false;
    };
    if !is_canonical_ptr(fns.active_mods) {
        return false;
    }
    let active = fns.active_mods as *mut TArray;
    let (data, num) = unsafe { ((*active).data, (*active).num) };
    if data.is_null() || num <= 0 || num > 1024 {
        return false;
    }
    let current: Vec<u64> = (0..num as usize)
        .map(|i| unsafe { *(data.add(i * FMODINFO_SIZE) as *const u64) })
        .collect();
    let remaining: Vec<u64> = current.iter().copied().filter(|&id| id != mod_id).collect();
    if remaining.len() == current.len() {
        return false;
    }
    if remaining.is_empty() {
        let empty = TArray::empty();
        unsafe { assign(active, &empty) };
        return true;
    }
    let Some(sub) = crate::modsync::subsystem() else {
        return false;
    };
    if !is_canonical_ptr(sub as usize) {
        return false;
    }
    let vt = unsafe { *(sub as *const *const usize) };
    if !is_canonical_ptr(vt as usize) {
        return false;
    }
    let convert: ConvertIdsFn = unsafe { std::mem::transmute(*vt.add(SLOT_CONVERT_IDS)) };
    let ids = TArray {
        data: remaining.as_ptr() as *mut u8,
        num: remaining.len() as i32,
        max: remaining.len() as i32,
    };
    let mut mods = TArray::empty();
    unsafe { convert(sub, &ids, &mut mods) };
    let got: Vec<u64> = if !mods.data.is_null() && mods.num > 0 {
        (0..mods.num as usize)
            .map(|i| unsafe { *(mods.data.add(i * FMODINFO_SIZE) as *const u64) })
            .collect()
    } else {
        Vec::new()
    };
    let updated = if got == remaining {
        unsafe { assign(active, &mods) };
        true
    } else {
        false
    };
    unsafe { free_mods(&mut mods) };
    updated
}

/// Prunes matching buff classes from client `UPrimalGlobals->PrimalGameDataOverride->AdditionalDefaultBuffs`
/// (`+0x1a10`) in-place (inner `BuffAdditions` pointer arrays only — zero outer struct moves).
fn prune_client_pgd_default_buffs(matcher: &ModPrefixMatcher, fns: &Fns) -> usize {
    if !is_canonical_ptr(fns.gengine) {
        return 0;
    }
    let engine = unsafe { *(fns.gengine as *const usize) };
    if !is_canonical_ptr(engine) {
        return 0;
    }
    let globals = unsafe { *((engine + UENGINE_GAME_SINGLETON_OFF) as *const usize) };
    if !is_canonical_ptr(globals) {
        return 0;
    }
    let pgd = unsafe { *((globals + UPRIMAL_GLOBALS_GAMEDATA_OVERRIDE_OFF) as *const usize) };
    if !is_canonical_ptr(pgd) {
        return 0;
    }
    let flags = unsafe { *((pgd + OBJ_FLAGS_OFF) as *const u32) };
    if (flags & INVALID_OBJ_FLAGS) != 0 {
        return 0;
    }
    let arr = (pgd + PGD_ADDITIONAL_DEFAULT_BUFFS_OFF) as *const TArray;
    let (data, num) = unsafe { ((*arr).data as usize, (*arr).num) };
    if !is_canonical_ptr(data) || num <= 0 || num > 4096 {
        return 0;
    }
    let matchers = std::slice::from_ref(matcher);
    let mut pruned = 0usize;
    for i in 0..num as usize {
        let entry = data + i * FBUFF_ADDITION_STRIDE;
        let inner = (entry + FBUFF_ADDITION_BUFFS_OFF) as *mut TArray;
        let (bdata, bnum) = unsafe { ((*inner).data as *mut usize, (*inner).num) };
        if !is_canonical_ptr(bdata as usize) || bnum <= 0 || bnum > 1024 {
            continue;
        }
        let mut write_idx = 0usize;
        for read_idx in 0..bnum as usize {
            let buff_cls = unsafe { *bdata.add(read_idx) };
            if is_canonical_ptr(buff_cls) && class_matches_any(fns, buff_cls, matchers) {
                pruned += 1;
            } else {
                if write_idx != read_idx {
                    unsafe { *bdata.add(write_idx) = buff_cls };
                }
                write_idx += 1;
            }
        }
        if write_idx != bnum as usize {
            unsafe { (*inner).num = write_idx as i32 };
        }
    }
    pruned
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fstring(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as i32 + 1).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
    }

    #[test]
    fn parses_mod_info_and_modmeta_and_matches_dual_prefixes() {
        let mut info = Vec::new();
        write_fstring(&mut info, "ReworkedMinimap");
        assert_eq!(parse_mod_info_folder(&info).as_deref(), Some("ReworkedMinimap"));

        let mut meta = Vec::new();
        meta.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut meta, "PrimalGameData");
        write_fstring(&mut meta, "/Game/Mods/ReworkedMinimap/PrimalGameDataBP_BetterMap");
        assert_eq!(parse_modmeta_folders(&meta), vec!["ReworkedMinimap".to_string()]);

        let m = ModPrefixMatcher::from_id_and_folders(2863707757, &["ReworkedMinimap".into()]);
        assert!(m.matches_package("/Game/Mods/2863707757/MinimapOverlay"));
        assert!(m.matches_package("/Game/Mods/ReworkedMinimap/UI/MinimapUIWidget"));
        assert!(m.matches_package("/game/mods/reworkedminimap/UI/HUDPointWidget"));
        assert!(!m.matches_package("/Game/Mods/ReworkedMinimap2/UI/Widget"));
        assert!(!m.matches_package("/Game/Mods/1404697612/UI/SpyglassUI"));
        assert!(!m.matches_package("/Game/PrimalEarth/UI/HUD"));
    }

    #[test]
    fn parses_wire_args_and_handles_suppression_cadence() {
        assert_eq!(
            parse_mod_disable_arg("2863707757 ReworkedMinimap"),
            Some((2863707757, vec!["ReworkedMinimap".into()]))
        );
        assert_eq!(
            parse_mod_disable_arg("2863707757"),
            Some((2863707757, vec![]))
        );
        assert_eq!(
            parse_mod_disable_arg("2863707757 ReworkedMinimap,ExtraFolder"),
            Some((2863707757, vec!["ReworkedMinimap".into(), "ExtraFolder".into()]))
        );
        assert_eq!(parse_mod_disable_arg("0 ReworkedMinimap"), None);
        assert_eq!(parse_mod_disable_arg("bad"), None);

        // Fast cadence during first 300 frames after disable, steady 60-frame cadence afterward.
        assert!(!suppression_sweep_due(105, 100, 100));
        assert!(suppression_sweep_due(110, 100, 100));
        assert!(!suppression_sweep_due(520, 100, 500));
        assert!(suppression_sweep_due(560, 100, 500));
    }
}

//! Game-thread CPU fix installer, PDB symbols/prologues, and fallback counters.
mod engrams;
mod fname;
mod fog;
mod gc;
mod gc_walk;
pub(crate) mod game_first;
mod hud_view;
pub(crate) mod search_lists;
mod slate_patches;
mod stream;
mod weakptr;

use fname::*;
use fog::*;
use slate_patches::*;
use weakptr::*;

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};


// ---------------------------------------------------------------------------
// PDB-verified symbols and Windows x64 prologues (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_FIND_FUNCTION: &str =
    "?FindFunctionByName@UClass@@QEBAPEAVUFunction@@VFName@@W4Type@EIncludeSuperFlag@@@Z";
pub const SYM_FNAME_ANSI: &str =
    "??$InitInternal_FindOrAddNameEntry@D@FName@@CA_NPEBDW4EFindName@@W4ENameCase@@AEAH@Z";
pub const SYM_FNAME_WIDE: &str =
    "??$InitInternal_FindOrAddNameEntry@_W@FName@@CA_NPEB_WW4EFindName@@W4ENameCase@@AEAH@Z";
pub const SYM_FNAME_GETNAMES: &str =
    "?GetNames@FName@@CAAEAV?$TStaticIndirectArrayThreadSafeRead@UFNameEntry@@$0EAAAAA@$0EAAA@@@XZ";
pub const SYM_GFRAME_COUNTER: &str = "?GFrameCounter@@3_KA";
pub const SYM_TICK_STASIS: &str =
    "?TickStasisForCharacter@AShooterPlayerController@@SAXPEAVUWorld@@PEAVAPrimalCharacter@@VFVector@@@Z";
pub const SYM_SET_NEXT_TICK: &str =
    "?InternalSetTimerForNextTick@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@_N@Z";
pub const SYM_TIMER_TICK: &str = "?Tick@FTimerManager@@QEAAXM@Z";
pub const SYM_WEAK_PTR_GET: &str = "?Get@FWeakObjectPtr@@QEBAPEAVUObject@@XZ";
pub const SYM_UPDATE_BUFFER: &str = "?UpdateBuffer@@YAXPEAEHHPEAVFColor@@HHHHM@Z";
pub const SYM_TICK_SEARCH_POIS: &str = "?Tick_SearchForPOIs@AShooterPlayerController@@QEAAXM@Z";
pub const SYM_PAINTING_TICK: &str =
    "?TickComponent@UPaintingStreamingComponent@@UEAAXMW4ELevelTick@@PEAUFActorComponentTickFunction@@@Z";
pub const SYM_POPULATE_WIDGET_GEOM: &str =
    "?PopulateWidgetGeometryCache@UPrimalUI@@QEAAXAEAVFArrangedWidget@@@Z";
pub const SYM_TICK_WINDOW_AND_CHILDREN: &str =
    "?TickWindowAndChildren@FSlateApplication@@IEAAXV?$TSharedRef@VSWindow@@$0A@@@@Z";
pub const SYM_SLATE_PREPASS: &str = "?SlatePrepass@SWidget@@QEAAXXZ";
pub const SYM_TAG_FRIENDLY_STRUCTS: &str = "?TagFriendlyStructures@APrimalCharacter@@QEAAXXZ";
pub const SYM_IS_POINT_IN_VACUUM: &str = "?IsPointInVacuumBase@ABiomeZoneVolume@@SA_NPEAVUWorld@@VFVector@@@Z";
pub const SYM_DRAW_UI_HUD: &str = "?DrawUIHUD@AShooterHUD@@UEAAXPEAVUCanvas@@@Z";
pub const SYM_OVERLAPPING_ACTORS: &str =
    "?OverlappingActors@UVictoryCore@@SA_NPEAVUWorld@@AEAV?$TArray@UFOverlapResult@@V?$TSizedDefaultAllocator@$0CA@@@@@VFVector@@MHPEAVAActor@@VFName@@_N@Z";
pub const SYM_FMEMORY_MALLOC: &str = "?Malloc@FMemory@@SAPEAX_KI@Z";
pub const SYM_FMEMORY_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
pub const SYM_GET_WIDGET_GEOM: &str = "?GetWidgetGeometry@UPrimalUI@@QEAA_NPEAVUWidget@@AEAUFGeometry@@@Z";
pub const SYM_GET_CACHED_WIDGET: &str = "?GetCachedWidget@UWidget@@QEBA?AV?$TSharedPtr@VSWidget@@$0A@@@XZ";
pub const SYM_SHARED_PTR_SWIDGET_DTOR: &str = "??1?$TSharedPtr@VSWidget@@$0A@@@QEAA@XZ";
pub const SYM_VOICE_STEAM_TICK: &str = "?Tick@FVoiceEngineSteam@@UEAAXM@Z";
pub const SYM_SETUP_VISIBLE_HF: &str =
    "?SetupVisibleHeightfields@FHeightfieldLightingViewInfo@@QEAAXAEBVFViewInfo@@AEAVFRHICommandListImmediate@@@Z";
pub const SYM_HF_DESC_ASSIGN: &str = "??4FHeightfieldDescription@@QEAAAEAV0@AEBV0@@Z";
pub const SYM_VIEW_INFO_DTOR: &str = "??1FViewInfo@@QEAA@XZ";
pub const SYM_TICK_WIDGETS_REC: &str = "?TickWidgetsRecursively@SWidget@@QEAAXAEBUFGeometry@@NM@Z";
pub const SYM_SWIDGET_TICK: &str = "?Tick@SWidget@@UEAAXAEBUFGeometry@@NM@Z";
pub const SYM_EVISIBILITY_ALL: &str = "?All@EVisibility@@2U1@B";
pub const SYM_PHYS_ASSET_CALC_AABB: &str =
    "?CalcAABB@UPhysicsAsset@@QEBA?AUFBox@@PEBVUSkinnedMeshComponent@@@Z";
pub const SYM_SKINNED_GET_BONE_IDX: &str = "?GetBoneIndex@USkinnedMeshComponent@@QEBAHVFName@@@Z";
pub const SYM_AGG_GEOM_CALC_AABB: &str = "?CalcAABB@FKAggregateGeom@@QEBA?AUFBox@@AEBVFTransform@@@Z";
pub const SYM_WEAK_PTR_IS_VALID: &str = "?IsValid@FWeakObjectPtr@@QEBA_N_N0@Z";
pub const SYM_GUOBJECT_ARRAY: &str = "?GUObjectArray@@3VFUObjectArray@@A";
pub const SYM_GET_INTERFACE_ADDR: &str = "?GetInterfaceAddress@UObjectBaseUtility@@QEAAPEAXPEAVUClass@@@Z";
pub const SYM_FIND_FLOOR: &str =
    "?FindFloor@UCharacterMovementComponent@@MEBAXAEBVFVector@@AEAUFFindFloorResult@@_NPEBUFHitResult@@@Z";

// Exact RIP-independent prologues verified via `pdbscan disasm` on ShooterGame.exe:
// FindFunctionByName (15B): mov [rsp+8],rbx; mov [rsp+18h],r8d; mov [rsp+10h],rdx
pub const PROLOGUE_FIND_FUNCTION: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x44, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10,
];
// FName ANSI (17B): mov [rsp+18h],rbx; push rbp; push rsi; push r13..r15; sub rsp, 60h
pub const PROLOGUE_FNAME_ANSI: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x83, 0xec, 0x60,
];
// FName Wide (15B): mov [rsp+8],rbx; mov [rsp+10h],rbp; mov [rsp+18h],rsi
pub const PROLOGUE_FNAME_WIDE: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18,
];
// TickStasisForCharacter (17B, compiled /Od): mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi
pub const PROLOGUE_TICK_STASIS: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57,
];
// InternalSetTimerForNextTick (20B): push rdi; push r12; push r15; sub rsp,90h; cmp byte ptr [rip+disp32],0
// RIP-relative disp32 at bytes 15..19, instruction ends at byte 20.
pub const PROLOGUE_SET_NEXT_TICK: &[u8] = &[
    0x40, 0x57, 0x41, 0x54, 0x41, 0x57, 0x48, 0x81, 0xec, 0x90, 0x00, 0x00, 0x00, 0x80, 0x3d, 0xfc, 0x46, 0xe1, 0x01, 0x00,
];
// FTimerManager::Tick (17B): push rbx; push rdi; push r12; sub rsp,50h; movss xmm0,[rip+disp32]
// RIP-relative disp32 at bytes 13..17, instruction ends at byte 17.
pub const PROLOGUE_TIMER_TICK: &[u8] = &[
    0x40, 0x53, 0x57, 0x41, 0x54, 0x48, 0x83, 0xec, 0x50, 0xf3, 0x0f, 0x10, 0x05, 0xc3, 0x98, 0xe9, 0x01,
];
// UpdateBuffer (19B, compiled /Od): mov [rsp+20h],r9; mov [rsp+18h],r8d; mov [rsp+10h],edx; mov [rsp+8],rcx
pub const PROLOGUE_UPDATE_BUFFER: &[u8] = &[
    0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
// Tick_SearchForPOIs (18B, compiled /Od): movss [rsp+10h],xmm1; mov [rsp+8],rcx; push rsi; push rdi; mov eax,3848h
pub const PROLOGUE_TICK_SEARCH_POIS: &[u8] = &[
    0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x48, 0x38, 0x00, 0x00,
];
// UPaintingStreamingComponent::TickComponent (21B, /Od): spill r9, r8d, xmm1, rcx
pub const PROLOGUE_PAINTING_TICK: &[u8] = &[
    0x4c, 0x89, 0x4c, 0x24, 0x20, 0x44, 0x89, 0x44, 0x24, 0x18, 0xf3, 0x0f, 0x11, 0x4c, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
// UPrimalUI::PopulateWidgetGeometryCache (14B, /Od): mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,58h
pub const PROLOGUE_POPULATE_WIDGET_GEOM: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x58,
];
// APrimalCharacter::TagFriendlyStructures (14B, /Od): mov [rsp+8],rcx; push rsi; push rdi; sub rsp,168h
pub const PROLOGUE_TAG_FRIENDLY_STRUCTS: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0x68, 0x01, 0x00, 0x00,
];
// ABiomeZoneVolume::IsPointInVacuumBase (17B, /Od): mov [rsp+10h],rdx; mov [rsp+8],rcx; sub rsp,128h
pub const PROLOGUE_IS_POINT_IN_VACUUM: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x81, 0xec, 0x28, 0x01, 0x00, 0x00,
];
// AShooterHUD::DrawUIHUD (17B, /Od): mov [rsp+10h],rdx; mov [rsp+8],rcx; push rsi; push rdi; mov eax,5968h
pub const PROLOGUE_DRAW_UI_HUD: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0xb8, 0x68, 0x59, 0x00, 0x00,
];
// UVictoryCore::OverlappingActors (17B): mov [rsp+18h],rbx; push rbp..r15; lea rbp,[rsp-40h]
pub const PROLOGUE_OVERLAPPING_ACTORS: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x55, 0x56, 0x57, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0xc0,
];
// UPrimalUI::GetWidgetGeometry (15B, /Od): mov [rsp+18h],r8; mov [rsp+10h],rdx; mov [rsp+8],rcx
pub const PROLOGUE_GET_WIDGET_GEOM: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08,
];
// FVoiceEngineSteam::Tick (16B): push rbx; sub rsp,20h; mov rbx,rcx; mov rcx,[rcx+10h]; xor r9d,r9d
pub const PROLOGUE_VOICE_STEAM_TICK: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0x48, 0x8b, 0x49, 0x10, 0x45, 0x33, 0xc9,
];
// FHeightfieldLightingViewInfo::SetupVisibleHeightfields (18B): spill r8, rdx; push rbp,rbx,rsi,rdi,r12,r13
pub const PROLOGUE_SETUP_VISIBLE_HF: &[u8] = &[
    0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55,
];
// FHeightfieldDescription::operator= (15B): push rbx; sub rsp,20h; mov eax,[rdx]; mov rbx,rcx; add rdx,70h
pub const PROLOGUE_HF_DESC_ASSIGN: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x02, 0x48, 0x8b, 0xd9, 0x48, 0x83, 0xc2, 0x70,
];
// FViewInfo::~FViewInfo (18B): mov [rsp+10h],rbx; mov [rsp+18h],rbp; push rsi,rdi,r14; sub rsp,30h
pub const PROLOGUE_VIEW_INFO_DTOR: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30,
];
// SWidget::TickWidgetsRecursively (18B): mov [rsp+8],rbx; push rdi; sub rsp,70h; mov rax,[rcx]; movaps [rsp+60h],xmm6
pub const PROLOGUE_TICK_WIDGETS_REC: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x70, 0x48, 0x8b, 0x01, 0x0f, 0x29, 0x74, 0x24, 0x60,
];
// UPhysicsAsset::CalcAABB (17B, ZERO RIP-relative): mov [rsp+10h],rdx; push rbp,r12,r14,r15; lea rbp,[rsp-68h]
pub const PROLOGUE_PHYS_ASSET_CALC_AABB: &[u8] = &[
    0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x41, 0x54, 0x41, 0x56, 0x41, 0x57, 0x48, 0x8d, 0x6c, 0x24, 0x98,
];
// FWeakObjectPtr::IsValid (20B, replaced in full): push r14; sub rsp,40h; cmp [rcx+4],0; mov [rsp+58h],rbp; mov [rsp+38h],rdi
pub const PROLOGUE_WEAK_PTR_IS_VALID: &[u8] = &[
    0x41, 0x56, 0x48, 0x83, 0xec, 0x40, 0x83, 0x79, 0x04, 0x00, 0x48, 0x89, 0x6c, 0x24, 0x58, 0x48, 0x89, 0x7c, 0x24, 0x38,
];
// FWeakObjectPtr::Get (17B, replaced in full): mov [rsp+18h],rbx; push rdi; sub rsp,30h; cmp [rcx+4],0; mov rdi,rcx
pub const PROLOGUE_WEAK_PTR_GET: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x18, 0x57, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x04, 0x00, 0x48, 0x8b, 0xf9,
];
// UObjectBaseUtility::GetInterfaceAddress (16B, ZERO RIP-relative): spill rbp, rdi; push r14; sub rsp,30h
pub const PROLOGUE_GET_INTERFACE_ADDR: &[u8] = &[
    0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x7c, 0x24, 0x20, 0x41, 0x56, 0x48, 0x83, 0xec, 0x30,
];
// UCharacterMovementComponent::FindFloor (18B, ZERO RIP-relative): spill rbx, rbp, rsi; push rdi, r12
pub const PROLOGUE_FIND_FLOOR: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x10, 0x48, 0x89, 0x6c, 0x24, 0x18, 0x48, 0x89, 0x74, 0x24, 0x20, 0x57, 0x41, 0x54,
];

// Detours and trampoline allocation live in `ark-loader::hook_registry` (`crate::host`).

/// Like `install_detour`, routing through the loader's atomic hook registry so hot-swaps
/// reuse the trampoline and flip the stub target atomically AFTER publishing `orig_slot`.

fn count(which: usize, fell_back: bool) {
    COUNTS[which][0].fetch_add(1, Ordering::Relaxed);
    if fell_back {
        COUNTS[which][1].fetch_add(1, Ordering::Relaxed);
    }
}

static FNAME_ANSI_ORIG: AtomicUsize = AtomicUsize::new(0);
static FNAME_WIDE_ORIG: AtomicUsize = AtomicUsize::new(0);
static GFRAME_COUNTER_ADDR: AtomicUsize = AtomicUsize::new(0);

static GUOBJECT_ARRAY_ADDR: AtomicUsize = AtomicUsize::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static TIMER_TICKS: AtomicU64 = AtomicU64::new(0);
static TIMER_BAD_DELTAS: AtomicU64 = AtomicU64::new(0);

/// Whether `cpufix.gc_incremental_purge` is active (respects both `-noarkgcfix` and Layer-4
/// `opt_registry::is_enabled`, including transitive `cpufix` / `hooks.root` dependencies).
#[inline]
pub fn is_gc_incremental_purge_enabled() -> bool {
    gc::should_install_with(
        crate::has_switch("-noarkgcfix"),
        crate::opt_registry::is_enabled(crate::opt_registry::ids::CPUFIX_GC_INCREMENTAL_PURGE),
    )
}

/// Zero-overhead `FTimerManager::Tick(delta)` conservation observer. Healthy finite `delta >= 0`
/// takes a single relaxed atomic increment; corrupted negative/non-finite deltas publish a
/// Layer-2 `WORLD_CLOCK_OR_SAVE_DRIFT` probe immediately.
#[inline]
pub(crate) fn observe_timer_tick(delta: f32) -> bool {
    TIMER_TICKS.fetch_add(1, Ordering::Relaxed);
    if delta.is_finite() && delta >= 0.0 {
        return true;
    }
    TIMER_BAD_DELTAS.fetch_add(1, Ordering::Relaxed);
    crate::invariants::publish_clock_save(crate::invariants::WorldClockSaveProbe {
        active: true,
        paused_or_loading: false,
        sample_window_secs: crate::invariants::WORLD_CLOCK_MIN_WINDOW_SECS,
        clock_rate: 0.0,
        ..Default::default()
    });
    false
}

#[inline]
fn gframe_counter() -> u64 { crate::ue::gframe_counter() as u64 }

pub fn report() -> String {
    let mut out = String::new();
    for (i, name) in COUNT_NAMES.iter().enumerate() {
        let calls = COUNTS[i][0].swap(0, Ordering::Relaxed);
        let back = COUNTS[i][1].swap(0, Ordering::Relaxed);
        let missed = COUNTS[i][2].swap(0, Ordering::Relaxed);
        if calls > 0 {
            out += &format!("{name}: {calls} calls, {back} ({:.0}%) ran the original, {missed} of them for an answer we had\n", back as f64 * 100.0 / calls as f64);
        }
    }
    out
}

pub fn install() {
    if !crate::in_shootergame() || crate::has_switch("-noarkcpufix") {
        return;
    }
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);

    let Some(get_names) = at(SYM_FNAME_GETNAMES) else {
        crate::log("cpufix: FName::GetNames missing from PDB, skipping");
        return;
    };
    let Some(gframe) = at(SYM_GFRAME_COUNTER) else {
        crate::log("cpufix: GFrameCounter missing from PDB, skipping");
        return;
    };
    FNAME_GETNAMES_ADDR.store(get_names, Ordering::Relaxed);
    GFRAME_COUNTER_ADDR.store(gframe, Ordering::Relaxed);
    // The 2026-12-07 audit (target/audit, PR #1) found the caches and movement/time gates
    // below can return stale results, free-after-use or skip real updates; they only run
    // with -arkriskyfixes until each is removed or rebuilt without caching.
    let risky = crate::has_switch("-arkriskyfixes");

    let specs: [(&str, &str, &[u8], usize, &AtomicUsize); 4] = [
        ("FName ANSI index", SYM_FNAME_ANSI, PROLOGUE_FNAME_ANSI, fname_find_or_add_ansi as *const () as usize, &FNAME_ANSI_ORIG),
        ("FName Wide index", SYM_FNAME_WIDE, PROLOGUE_FNAME_WIDE, fname_find_or_add_wide as *const () as usize, &FNAME_WIDE_ORIG),
        ("UClass::FindFunctionByName cache", SYM_FIND_FUNCTION, PROLOGUE_FIND_FUNCTION, find_function_by_name as *const () as usize, &FIND_FUNC_ORIG),
        ("TickStasisForCharacter movement gate", SYM_TICK_STASIS, PROLOGUE_TICK_STASIS, tick_stasis_for_character as *const () as usize, &TICK_STASIS_ORIG),
    ];

    let mut ok = 0usize;
    let hotswap = crate::host::is_hotswap();
    let unused_orig = AtomicUsize::new(0);
    for (label, sym, prologue, hook, orig_slot) in specs {
        if !risky && label != "FName ANSI index" {
            continue;
        }
        let Some(addr) = at(sym) else {
            crate::log(&format!("cpufix: {label}: symbol not found"));
            continue;
        };
        match unsafe { crate::host::hook_detour(addr, prologue, hook, orig_slot) } {
            Ok(_) => {
                ok += 1;
                crate::log(&format!("cpufix: {label} installed"));
            }
            Err(e) => {
                crate::log(&format!("cpufix: {label} skipped ({e})"));
            }
        }
    }
    crate::log(&format!("cpufix: {ok} core game-thread patches active"));

    if let Some(ub_addr) = at(SYM_UPDATE_BUFFER) {
        match unsafe { crate::host::hook_detour(ub_addr, PROLOGUE_UPDATE_BUFFER, fast_update_buffer as *const () as usize, &unused_orig) } {
            Ok(_) => crate::log("cpufix: FogOfWar UpdateBuffer fast row-major LUT installed"),
            Err(e) => crate::log(&format!("cpufix: UpdateBuffer skipped ({e})")),
        }
    }

    engrams::install(&at);
    stream::install(&at);
    gc_walk::install(&at);
    search_lists::install(&at);
    hud_view::install(&at);

    if is_gc_incremental_purge_enabled() {
        gc::install(&at);
    } else {
        crate::log("cpufix: cpufix.gc_incremental_purge disabled (skipping incremental GC byte patches)");
    }

    let extra_specs: [(&str, &str, &[u8], usize, &AtomicUsize); 5] = [
        ("Tick_SearchForPOIs movement gate", SYM_TICK_SEARCH_POIS, PROLOGUE_TICK_SEARCH_POIS, tick_search_for_pois as *const () as usize, &TICK_POI_ORIG),
        ("PaintingStreaming idle/movement gate", SYM_PAINTING_TICK, PROLOGUE_PAINTING_TICK, painting_streaming_tick as *const () as usize, &PAINTING_TICK_ORIG),
        ("TagFriendlyStructures movement/2s gate", SYM_TAG_FRIENDLY_STRUCTS, PROLOGUE_TAG_FRIENDLY_STRUCTS, tag_friendly_structures as *const () as usize, &TAG_FRIENDLY_ORIG),
        ("IsPointInVacuumBase spatial/100ms cache", SYM_IS_POINT_IN_VACUUM, PROLOGUE_IS_POINT_IN_VACUUM, is_point_in_vacuum_base as *const () as usize, &VACUUM_BASE_ORIG),
        ("VoiceEngineSteam::Tick 50Hz idle gate", SYM_VOICE_STEAM_TICK, PROLOGUE_VOICE_STEAM_TICK, voice_steam_tick as *const () as usize, &VOICE_STEAM_TICK_ORIG),
    ];
    for (label, sym, prologue, hook, orig_slot) in extra_specs.into_iter().filter(|_| risky) {
        if let Some(addr) = at(sym) {
            match unsafe { crate::host::hook_detour(addr, prologue, hook, orig_slot) } {
                Ok(_) => {
                    crate::log(&format!("cpufix: {label} installed"));
                }
                Err(e) => crate::log(&format!("cpufix: {label} skipped ({e})")),
            }
        }
    }

    // Slate/PrimalUI experimental hooks caused sluggish menu clicks & Esc on live GUI runs;
    // keep them opt-in via `-arkslatefix` until visually verified across all menus.
    let enable_slate_fix = risky && crate::has_switch("-arkslatefix");
    if enable_slate_fix {
        if let Some(addr) = at(SYM_POPULATE_WIDGET_GEOM) {
            if unsafe { crate::host::hook_detour(addr, PROLOGUE_POPULATE_WIDGET_GEOM, populate_widget_geom as *const () as usize, &POPULATE_GEOM_ORIG) }.is_ok() {
                crate::log("cpufix: PopulateWidgetGeometryCache gate installed (-arkslatefix)");
            }
        }
        if let (Some(gwg_addr), Some(gcw_addr), Some(sp_dtor)) = (
            at(SYM_GET_WIDGET_GEOM),
            at(SYM_GET_CACHED_WIDGET),
            at(SYM_SHARED_PTR_SWIDGET_DTOR),
        ) {
            GET_CACHED_WIDGET_ADDR.store(gcw_addr, Ordering::Relaxed);
            SHARED_SWIDGET_DTOR_ADDR.store(sp_dtor, Ordering::Relaxed);
            if unsafe { crate::host::hook_detour(gwg_addr, PROLOGUE_GET_WIDGET_GEOM, get_widget_geom_lazy as *const () as usize, &GET_WIDGET_GEOM_ORIG) }.is_ok() {
                crate::log("cpufix: UPrimalUI::GetWidgetGeometry lazy on-demand rebuild installed (-arkslatefix)");
            }
        }
    } else {
        crate::log("cpufix: Slate/UI menu hooks disabled by default for crisp menu input (pass -arkslatefix to opt in)");
    }

    if let (true, Some(shf_addr), Some(hfa_addr), Some(vid_addr)) = (
        risky,
        at(SYM_SETUP_VISIBLE_HF),
        at(SYM_HF_DESC_ASSIGN),
        at(SYM_VIEW_INFO_DTOR),
    ) {
        let ok1 = hotswap || unsafe { std::slice::from_raw_parts(shf_addr as *const u8, PROLOGUE_SETUP_VISIBLE_HF.len()) == PROLOGUE_SETUP_VISIBLE_HF };
        let ok2 = hotswap || unsafe { std::slice::from_raw_parts(hfa_addr as *const u8, PROLOGUE_HF_DESC_ASSIGN.len()) == PROLOGUE_HF_DESC_ASSIGN };
        let ok3 = hotswap || unsafe { std::slice::from_raw_parts(vid_addr as *const u8, PROLOGUE_VIEW_INFO_DTOR.len()) == PROLOGUE_VIEW_INFO_DTOR };
        if ok1 && ok2 && ok3 {
            if let (Ok(_), Ok(_), Ok(_)) = (
                unsafe { crate::host::hook_detour(shf_addr, PROLOGUE_SETUP_VISIBLE_HF, setup_visible_hf_hook as *const () as usize, &SETUP_HF_ORIG) },
                unsafe { crate::host::hook_detour(hfa_addr, PROLOGUE_HF_DESC_ASSIGN, hf_desc_assign_hook as *const () as usize, &HF_ASSIGN_ORIG) },
                unsafe { crate::host::hook_detour(vid_addr, PROLOGUE_VIEW_INFO_DTOR, view_info_dtor_hook as *const () as usize, &VIEW_INFO_DTOR_ORIG) },
            ) {
                crate::log("cpufix: FHeightfieldDescription zero-copy RenderThread borrow installed");
            }
        }
    }

    if enable_slate_fix {
        if let (Some(twr_addr), Some(empty_tick), Some(evis_all), Some(sp_dtor)) = (
            at(SYM_TICK_WIDGETS_REC),
            at(SYM_SWIDGET_TICK),
            at(SYM_EVISIBILITY_ALL),
            at(SYM_SHARED_PTR_SWIDGET_DTOR),
        ) {
            SWIDGET_EMPTY_TICK_ADDR.store(empty_tick, Ordering::Relaxed);
            EVISIBILITY_ALL_ADDR.store(evis_all, Ordering::Relaxed);
            SHARED_SWIDGET_DTOR_ADDR.store(sp_dtor, Ordering::Relaxed);
            if unsafe { crate::host::hook_detour(twr_addr, PROLOGUE_TICK_WIDGETS_REC, tick_widgets_recursively_fast as *const () as usize, &unused_orig) }.is_ok() {
                crate::log("cpufix: SWidget::TickWidgetsRecursively subtree-pruned zero-alloc rewrite installed (-arkslatefix)");
            }
        }
    }

    if let (true, Some(calc_aabb), Some(get_bone), Some(agg_aabb)) = (
        risky,
        at(SYM_PHYS_ASSET_CALC_AABB),
        at(SYM_SKINNED_GET_BONE_IDX),
        at(SYM_AGG_GEOM_CALC_AABB),
    ) {
        SKINNED_GET_BONE_IDX_ADDR.store(get_bone, Ordering::Relaxed);
        AGG_GEOM_CALC_AABB_ADDR.store(agg_aabb, Ordering::Relaxed);
        if unsafe { crate::host::hook_detour(calc_aabb, PROLOGUE_PHYS_ASSET_CALC_AABB, phys_asset_calc_aabb_hook as *const () as usize, &PHYS_CALC_AABB_ORIG) }.is_ok() {
            crate::log("cpufix: UPhysicsAsset::CalcAABB cached-bone fast path installed");
        }
    }

    if let Some(guobj) = at(SYM_GUOBJECT_ARRAY) {
        GUOBJECT_ARRAY_ADDR.store(guobj, Ordering::Release);
        if let Some(is_valid_addr) = at(SYM_WEAK_PTR_IS_VALID) {
            if unsafe { crate::host::hook_detour(is_valid_addr, PROLOGUE_WEAK_PTR_IS_VALID, fast_weak_ptr_is_valid as *const () as usize, &unused_orig) }.is_ok() {
                crate::log("cpufix: FWeakObjectPtr::IsValid zero-assert leaf replacement installed");
            }
        }
        if let Some(get_addr) = at(SYM_WEAK_PTR_GET) {
            if unsafe { crate::host::hook_detour(get_addr, PROLOGUE_WEAK_PTR_GET, fast_weak_ptr_get as *const () as usize, &unused_orig) }.is_ok() {
                crate::log("cpufix: FWeakObjectPtr::Get zero-assert leaf replacement installed");
            }
        }
    }

    if let Some(iface_addr) = at(SYM_GET_INTERFACE_ADDR).filter(|_| risky) {
        if unsafe { crate::host::hook_detour(iface_addr, PROLOGUE_GET_INTERFACE_ADDR, get_interface_addr_hook as *const () as usize, &GET_INTERFACE_ORIG) }.is_ok() {
            crate::log("cpufix: UObjectBaseUtility::GetInterfaceAddress 256-slot cache installed");
        }
    }

    if let Some(ff_addr) = at(SYM_FIND_FLOOR).filter(|_| risky) {
        if unsafe { crate::host::hook_detour(ff_addr, PROLOGUE_FIND_FLOOR, find_floor_hook as *const () as usize, &FIND_FLOOR_ORIG) }.is_ok() {
            crate::log("cpufix: UCharacterMovementComponent::FindFloor stationary cache installed");
        }
    }

    if let (true, Some(hud_addr), Some(ov_addr), Some(fmalloc), Some(ffree)) = (
        risky,
        at(SYM_DRAW_UI_HUD),
        at(SYM_OVERLAPPING_ACTORS),
        at(SYM_FMEMORY_MALLOC),
        at(SYM_FMEMORY_FREE),
    ) {
        FMEM_MALLOC_ADDR.store(fmalloc, Ordering::Relaxed);
        FMEM_FREE_ADDR.store(ffree, Ordering::Relaxed);
        let hud_ok = hotswap || unsafe { std::slice::from_raw_parts(hud_addr as *const u8, PROLOGUE_DRAW_UI_HUD.len()) == PROLOGUE_DRAW_UI_HUD };
        let ov_ok = hotswap || unsafe { std::slice::from_raw_parts(ov_addr as *const u8, PROLOGUE_OVERLAPPING_ACTORS.len()) == PROLOGUE_OVERLAPPING_ACTORS };
        if hud_ok && ov_ok {
            if let (Ok(_), Ok(_)) = (
                unsafe { crate::host::hook_detour(hud_addr, PROLOGUE_DRAW_UI_HUD, draw_ui_hud as *const () as usize, &DRAW_UI_HUD_ORIG) },
                unsafe { crate::host::hook_detour(ov_addr, PROLOGUE_OVERLAPPING_ACTORS, overlapping_actors_hook as *const () as usize, &OVERLAPPING_ACTORS_ORIG) },
            ) {
                crate::log("cpufix: DrawUIHUD OverlappingActors 100ms/50cm cache installed");
            }
        }
    }

    // 9. Fix UE4.5 Slate double-prepass bug in `FSlateApplication::TickWindowAndChildren`:
    // Stock code calls `SWidget::SlatePrepass()` unconditionally (3.3% of GT) BEFORE checking
    // `Window->SizingRule == ESizingRule::Autosized` (`[rcx+0x2F0] == 1`), throwing away the
    // result on fixed/fullscreen windows because `DrawPrepass` runs `SlatePrepass` again
    // immediately after `TickWidgetsRecursively`. Reordering those two adjacent statements
    // in place (exact 20B -> 20B) matches Epic's later UE4 fix with zero trampoline overhead.
    if enable_slate_fix {
        if let (Some(twac), Some(prepass)) = (at(SYM_TICK_WINDOW_AND_CHILDREN), at(SYM_SLATE_PREPASS)) {
        const TAIL: [u8; 12] = [0x48, 0x8b, 0x0e, 0x83, 0xb9, 0xf0, 0x02, 0x00, 0x00, 0x01, 0x75, 0x13];
        let code = unsafe { std::slice::from_raw_parts(twac as *const u8, 0x200) };
        if let Some(off) = (0..code.len().saturating_sub(20)).find(|&i| {
            if code[i..i + 4] != [0x48, 0x8b, 0x0e, 0xe8] || code[i + 8..i + 20] != TAIL {
                return false;
            }
            let rel = i32::from_le_bytes(code[i + 4..i + 8].try_into().unwrap()) as isize;
            (twac + i + 8).wrapping_add_signed(rel) == prepass
        }) {
            let site = twac + off;
            let new_rel = (prepass as isize - (site + 12 + 5) as isize) as i32;
            let mut patched = [0u8; 20];
            patched[0..3].copy_from_slice(&[0x48, 0x8b, 0x0e]); // mov rcx, [rsi]
            patched[3..10].copy_from_slice(&[0x83, 0xb9, 0xf0, 0x02, 0x00, 0x00, 0x01]); // cmp [rcx+2F0h], 1
            patched[10..12].copy_from_slice(&[0x75, 0x1b]); // jne +0x1b (same target +0x27 from site)
            patched[12] = 0xe8;
            patched[13..17].copy_from_slice(&new_rel.to_le_bytes()); // call SlatePrepass
            patched[17..20].copy_from_slice(&[0x48, 0x8b, 0x0e]); // mov rcx, [rsi]
            let expected = unsafe { std::slice::from_raw_parts(site as *const u8, 20) };
            if unsafe { crate::host::patch_bytes_once(site, expected, &patched) }.is_ok() {
                crate::log("cpufix: TickWindowAndChildren SlatePrepass gated on SizingRule==Autosized");
            }
            } else {
                crate::log("cpufix: TickWindowAndChildren SlatePrepass pattern not found; skipped");
            }
        }
    }

    if let Some(weak_get) = at(SYM_WEAK_PTR_GET) {
        WEAK_PTR_GET_ADDR.store(weak_get, Ordering::Relaxed);
        if let (true, Some(set_addr), Some(tick_addr)) = (risky, at(SYM_SET_NEXT_TICK), at(SYM_TIMER_TICK)) {
            let set_ok = hotswap || unsafe { std::slice::from_raw_parts(set_addr as *const u8, PROLOGUE_SET_NEXT_TICK.len()) == PROLOGUE_SET_NEXT_TICK };
            let tick_ok = hotswap || unsafe { std::slice::from_raw_parts(tick_addr as *const u8, PROLOGUE_TIMER_TICK.len()) == PROLOGUE_TIMER_TICK };
            if set_ok && tick_ok {
                match (
                    unsafe { crate::host::hook_detour_rip(set_addr, PROLOGUE_SET_NEXT_TICK, 15, 20, set_timer_for_next_tick as *const () as usize, &SET_NEXT_TICK_ORIG) },
                    unsafe { crate::host::hook_detour_rip(tick_addr, PROLOGUE_TIMER_TICK, 13, 17, timer_manager_tick as *const () as usize, &TIMER_TICK_ORIG) },
                ) {
                    (Ok(_), Ok(_)) => {
                        crate::log("cpufix: FTimerManager stasis next-tick parking installed (2/2 RIP-relocated detours)");
                    }
                    (r1, r2) => {
                        crate::log(&format!("cpufix: FTimerManager stasis parking skipped ({r1:?}, {r2:?})"));
                    }
                }
            } else {
                crate::log(&format!("cpufix: FTimerManager prologue mismatch (set={set_ok}, tick={tick_ok})"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invariants::{InvariantCode, evaluate_invariants};
    use crate::opt_registry::{self, ids};

    struct OptRestore {
        id: &'static str,
    }
    impl Drop for OptRestore {
        fn drop(&mut self) {
            opt_registry::set_enabled_live(self.id, true);
        }
    }

    #[test]
    fn gc_incremental_purge_respects_leaf_and_parent_opt_registry_toggles() {
        let _lock = opt_registry::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _r1 = OptRestore { id: ids::CPUFIX_GC_INCREMENTAL_PURGE };
        let _r2 = OptRestore { id: ids::CPUFIX };

        assert!(gc::should_install_with(false, opt_registry::is_enabled(ids::CPUFIX_GC_INCREMENTAL_PURGE)));
        assert!(!gc::should_install_with(true, opt_registry::is_enabled(ids::CPUFIX_GC_INCREMENTAL_PURGE)));

        assert!(opt_registry::set_enabled_live(ids::CPUFIX_GC_INCREMENTAL_PURGE, false));
        assert!(!gc::should_install_with(false, opt_registry::is_enabled(ids::CPUFIX_GC_INCREMENTAL_PURGE)));
        assert!(opt_registry::is_enabled(ids::CPUFIX), "disabling leaf must leave parent cpufix enabled");

        assert!(opt_registry::set_enabled_live(ids::CPUFIX_GC_INCREMENTAL_PURGE, true));
        assert!(opt_registry::set_enabled_live(ids::CPUFIX, false));
        assert!(
            !gc::should_install_with(false, opt_registry::is_enabled(ids::CPUFIX_GC_INCREMENTAL_PURGE)),
            "disabling parent cpufix must transitively disable cpufix.gc_incremental_purge"
        );
    }

    #[test]
    fn observe_timer_tick_ignores_healthy_deltas_and_traps_corrupted_delta() {
        let _lock = crate::invariants::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::invariants::on_activate();
        assert!(observe_timer_tick(0.016));
        assert!(observe_timer_tick(0.0));
        assert!(evaluate_invariants(&crate::invariants::snapshot()).is_empty());

        assert!(!observe_timer_tick(-0.05));
        let codes: Vec<InvariantCode> = evaluate_invariants(&crate::invariants::snapshot())
            .into_iter()
            .map(|f| f.code)
            .collect();
        assert_eq!(codes, vec![InvariantCode::WorldClockOrSaveDrift]);
        crate::invariants::on_activate();
    }
}


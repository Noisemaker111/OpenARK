//! Render-thread visibility pass installer, stats summary, and PrimitiveOcclusionHistorySet rol-4 hash patch.
mod cvar_leaf;
mod fetch_vis;
mod near_box;
mod shadow_gather;
mod frustum;


use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};


// Patching and detours are owned by `ark-loader::hook_registry` (`crate::host`).

// ---------------------------------------------------------------------------
// PDB-verified symbols and offsets (ShooterGame.exe)
// ---------------------------------------------------------------------------
pub const SYM_IS_DISTANCE_CULLED: &str =
    "?IsDistanceCulled@FViewInfo@@QEAA_NMMMPEBVFPrimitiveSceneInfo@@@Z";
pub const SYM_OPERATOR_NEW_FVIEWINFO: &str =
    "??$?2VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@YAPEAX_KAEAV?$TArray@VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
pub const SYM_GET_SCALABILITY_CVARS: &str =
    "?GetCachedScalabilityCVars@@YAAEBUFCachedSystemScalabilityCVars@@XZ";
pub const SYM_PARALLEL_FOR: &str =
    "?ParallelFor@@YAXHV?$TFunctionRef@$$A6AXH@Z@@_N@Z";
pub const SYM_SHOULD_USE_THREADING: &str =
    "?ShouldUseThreadingForPerformance@FApp@@SA_NXZ";
pub const SYM_PROXY_IS_DETAIL: &str =
    "?IsDetailMesh@FPrimitiveSceneProxy@@UEBA_NXZ";
pub const SYM_PROXY_IS_VIEW_DEP: &str =
    "?IsViewDependentMesh@FPrimitiveSceneProxy@@UEBA_NXZ";
pub const SYM_GROUND_CLUTTER_CTOR: &str =
    "??0FGroundClutterSceneProxy@@QEAA@PEAVUGroundClutterComponent@@W4Type@ERHIFeatureLevel@@@Z";
pub const SYM_GROUND_CLUTTER_DTOR: &str =
    "??1FGroundClutterSceneProxy@@UEAA@XZ";
pub const SYM_OCC_REHASH: &str =
    "?Rehash@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@AEBAXXZ";
pub const SYM_OCC_EMPLACE: &str =
    "??$Emplace@VFPrimitiveOcclusionHistory@@@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@QEAA?AVFSetElementId@@$$QEAVFPrimitiveOcclusionHistory@@PEA_N@Z";
pub const SYM_OCC_FIND_ID: &str =
    "?FindId@?$TSet@VFPrimitiveOcclusionHistory@@UFPrimitiveOcclusionHistoryKeyFuncs@@VFDefaultSetAllocator@@@@QEBA?AVFSetElementId@@UFPrimitiveOcclusionHistoryKey@@@Z";

// Engine-wide CVar & thread-check leaf symbols (ShooterGame.exe ships DO_ENSURE=1 so every
// CVar read calls kernel32!GetCurrentThreadId 1-2x and checks IsInGameThread/IsInParallelRenderingThread).
pub const SYM_CVAR_FLOAT_RT: &str = "?GetValueOnRenderThread@?$TConsoleVariableData@M@@QEBAMXZ";
pub const SYM_CVAR_INT_RT: &str = "?GetValueOnRenderThread@?$TConsoleVariableData@H@@QEBAHXZ";
pub const SYM_CVAR_FLOAT_GT: &str = "?GetValueOnGameThread@?$TConsoleVariableData@M@@QEBAMXZ";
pub const SYM_CVAR_INT_GT: &str = "?GetValueOnGameThread@?$TConsoleVariableData@H@@QEBAHXZ";
pub const SYM_CVAR_FLOAT_SHADOW_IDX: &str = "?GetShadowIndex@?$TConsoleVariableData@M@@CAIXZ";
pub const SYM_CVAR_INT_ANY: &str = "?GetValueOnAnyThread@?$TConsoleVariableData@H@@QEBAHXZ";
pub const SYM_IS_IN_GAME_THREAD: &str = "?IsInGameThread@@YA_NXZ";
pub const SYM_G_IS_GT_INIT: &str = "?GIsGameThreadIdInitialized@@3_NA";
pub const SYM_G_GAME_THREAD_ID: &str = "?GGameThreadId@@3IA";
pub const SYM_G_SLATE_THREAD_ID: &str = "?GSlateLoadingThreadId@@3IA";

pub const PROLOGUE_CVAR_FLOAT_RT: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x3d, 0xca, 0x03, 0x0c, 0x02, 0x00, 0x48, 0x8b,
];
pub const PROLOGUE_CVAR_INT_RT: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x3d, 0xfa, 0x82, 0x50, 0x02, 0x00, 0x48, 0x8b,
];
pub const PROLOGUE_CVAR_FLOAT_GT: &[u8] = &[
    0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x38, 0xe8, 0x92, 0xc2, 0xee, 0x00, 0x0f, 0xb6,
];
pub const PROLOGUE_CVAR_INT_GT: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x80, 0x3d, 0x13, 0x2c, 0xa5, 0x04, 0x00, 0x48, 0x8b, 0xd9,
];
pub const PROLOGUE_IS_IN_GAME_THREAD: &[u8] = &[
    0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0xe5, 0x5c, 0x97, 0x02, 0x00, 0x74, 0x23, 0xff, 0x15, 0xcd,
];
pub const PROLOGUE_CVAR_FLOAT_SHADOW_IDX: &[u8] = &[
    0x48, 0x83, 0xec, 0x38, 0xe8, 0xf7, 0xc1, 0xee, 0x00, 0x0f, 0xb6, 0xc0, 0x85, 0xc0, 0x74, 0x0a,
];
pub const PROLOGUE_CVAR_INT_ANY: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20, 0x33, 0xdb, 0x48, 0x8b, 0xf9, 0x38,
];

// Static function offsets relative to adjacent public symbols (verified by exact byte match).
pub const OFF_FRUSTUM_CULL_FROM_IS_DIST_CULLED: usize = 0xE0; // 03913140 + E0 = 03913220
pub const OFF_FETCH_VIS_PARALLEL_FROM_OP_NEW: usize = 0xA0; // 03936a60 + A0 = 03936b00
pub const OFF_FETCH_VIS_SERIAL_FROM_OP_NEW: usize = 0x13E0; // 03936a60 + 13E0 = 03937e40

// Exact prologues verified via `pdbscan disasm` on ShooterGame.exe.
// FrustumCull (15B): mov r11,rsp; push rbx; sub rsp,70h; cmp byte ptr [bIsOverriden],0
// prologue-at: SYM_IS_DISTANCE_CULLED + OFF_FRUSTUM_CULL_FROM_IS_DIST_CULLED
pub const PROLOGUE_FRUSTUM_CULL: &[u8] = &[
    0x4c, 0x8b, 0xdc, 0x53, 0x48, 0x83, 0xec, 0x70, 0x80, 0x3d, 0x75, 0xae, 0x27, 0x01, 0x00,
];
// FetchVisibilityForPrimitives_Range<false> (19B, ZERO RIP-relative):
// mov r11,rsp; push rbp; push rsi; lea rbp,[r11-178h]; sub rsp,268h
// prologue-at: SYM_OPERATOR_NEW_FVIEWINFO + OFF_FETCH_VIS_SERIAL_FROM_OP_NEW
pub const PROLOGUE_FETCH_VIS_SERIAL: &[u8] = &[
    0x4c, 0x8b, 0xdc, 0x55, 0x56, 0x49, 0x8d, 0xab, 0x88, 0xfe, 0xff, 0xff, 0x48, 0x81, 0xec, 0x68,
    0x02, 0x00, 0x00,
];
// FGroundClutterSceneProxy ctor (20B, ZERO RIP-relative): spill rbx, rbp, rsi, rdi
pub const PROLOGUE_GROUND_CLUTTER_CTOR: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x48,
    0x89, 0x7c, 0x24, 0x20,
];
// FGroundClutterSceneProxy dtor (15B, ZERO RIP-relative): spill rbx, rsi; push rdi; sub rsp,20h
pub const PROLOGUE_GROUND_CLUTTER_DTOR: &[u8] = &[
    0x48, 0x89, 0x5c, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x57, 0x48, 0x83, 0xec, 0x20,
];

// All 5 sites of `FPrimitiveOcclusionHistoryKeyFuncs::GetKeyHash` (`shr reg, 0x14` -> `rol reg, 4`).
// Patched atomically: ONLY if all 5 exact byte patterns match.
pub const OCC_HASH_SITES: [(&str, usize, &[u8], &[u8]); 5] = [
    // TSet::Rehash + 0x10d (0393066d): 41 c1 e9 14 (shr r9d, 20) -> 41 c1 c1 04 (rol r9d, 4)
    (SYM_OCC_REHASH, 0x10d, &[0x41, 0xc1, 0xe9, 0x14], &[0x41, 0xc1, 0xc1, 0x04]),
    // TSet::Emplace + 0x127 (03939047): c1 ea 14 (shr edx, 20) -> c1 c2 04 (rol edx, 4)
    (SYM_OCC_EMPLACE, 0x127, &[0xc1, 0xea, 0x14], &[0xc1, 0xc2, 0x04]),
    // TSet::FindId + 0x29 (0393a999): 41 c1 e9 14 (shr r9d, 20) -> 41 c1 c1 04 (rol r9d, 4)
    (SYM_OCC_FIND_ID, 0x29, &[0x41, 0xc1, 0xe9, 0x14], &[0x41, 0xc1, 0xc1, 0x04]),
    // FetchVisibilityForPrimitives_Range<true> (03936ff0 = op_new + 0x590): c1 ea 14 -> c1 c2 04
    (SYM_OPERATOR_NEW_FVIEWINFO, 0x590, &[0xc1, 0xea, 0x14], &[0xc1, 0xc2, 0x04]),
    // FetchVisibilityForPrimitives_Range<false> (03938205 = op_new + 0x17a5): c1 ea 14 -> c1 c2 04
    (SYM_OPERATOR_NEW_FVIEWINFO, 0x17a5, &[0xc1, 0xea, 0x14], &[0xc1, 0xc2, 0x04]),
];

// FScene / FViewInfo / FPrimitiveSceneInfo / FPrimitiveSceneProxy field offsets (PDB-verified).
const SCENE_PRIMITIVES_OFF: usize = 0x1580; // TArray<FPrimitiveSceneInfo*>
const SCENE_PRIMITIVE_BOUNDS_OFF: usize = 0x1590; // TArray<FPrimitiveBounds>
const VIEW_FAMILY_OFF: usize = 0x0000; // const FSceneViewFamily*
const VIEW_ORIGIN_OFF: usize = 0x0190; // FVector
const VIEW_FRUSTUM_PERMUTED_OFF: usize = 0x06F0; // FViewInfo::ViewFrustum (+0x670) + PermutedPlanes (+0x80)
const VIEW_VIS_MAP_OFF: usize = 0x0D40; // TBitArray PrimitiveVisibilityMap
const VIEW_FAMILY_SHOW_FLAGS_3C_OFF: usize = 0x003C; // bit 0x40 = ignore non-detail cull distance

const PRIM_INFO_REPL_OFF: usize = 0x0018; // UPrimitiveComponent* ReplacementPrimitive
const PRIM_INFO_IS_PROXY_PARENT_OFF: usize = 0x0020; // bool
const PRIM_INFO_HAS_ACTIVE_CHILDREN_OFF: usize = 0x0021; // bool
const PRIM_INFO_DIST_SQ_OFF: usize = 0x0024; // float DistanceSQ
const PRIM_INFO_PROXY_OFF: usize = 0x0028; // FPrimitiveSceneProxy*
const PRIM_INFO_SCENE_OFF: usize = 0x00F0; // FScene*
const PRIM_INFO_PACKED_IDX_OFF: usize = 0x00F8; // int32 PackedIndex

const PROXY_FLAGS_40_OFF: usize = 0x0040; // bit 26 = bUseAbsoluteDrawDistances
const PROXY_FLAGS_48_OFF: usize = 0x0048; // bit 0 = bIncludeBoundsRadiusInDrawDistances
const PROXY_MIN_DRAW_DIST_OFF: usize = 0x005C; // float
const PROXY_BOUNDS_ORIGIN_OFF: usize = 0x00A0; // FVector Bounds.Origin
const PROXY_PRIM_INFO_OFF: usize = 0x0108; // FPrimitiveSceneInfo*

const REPL_BOUNDS_ORIGIN_OFF: usize = 0x0118; // UPrimitiveComponent::Bounds.Origin
const REPL_MIN_DRAW_DIST_OFF: usize = 0x01E0; // UPrimitiveComponent::MinDrawDistance

const SCALABILITY_VIEW_DIST_SCALE_OFF: usize = 0x0014;
const SCALABILITY_PROXY_DIST_SCALE_OFF: usize = 0x0018;

// FViewInfo::ViewMatrices.ProjMatrix.M[3][3]: 1 for an orthographic view.
const VIEW_PROJ_33_OFF: usize = 0x00AC;
// UEngine::PrimitiveProbablyVisibleTime
const ENGINE_PROBABLY_VISIBLE_OFF: usize = 0x0680;
const FETCH_PARAMS_VIEW_OFF: usize = 0x0008;
const FETCH_PARAMS_START_OFF: usize = 0x0018;
const FETCH_PARAMS_NUM_OFF: usize = 0x001C;
const FETCH_PARAMS_OUT_OCCLUDED_OFF: usize = 0x0048;

#[repr(C)]
#[derive(Clone, Copy)]
struct FPrimitiveBounds {
    origin: [f32; 3],
    sphere_radius: f32,
    box_extent: [f32; 3],
    min_draw_distance: f32,
    max_draw_distance: f32,
}
const _: () = assert!(std::mem::size_of::<FPrimitiveBounds>() == 36);

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct TFunctionRef {
    callable: unsafe extern "C" fn(*mut c_void, *const i32),
    obj: *mut c_void,
}
const _: () = assert!(std::mem::size_of::<TFunctionRef>() == 16);
const _: () = assert!(std::mem::align_of::<TFunctionRef>() == 16);

type GetScalabilityFn = unsafe extern "C" fn() -> *const u8;
type ParallelForFn = unsafe extern "C" fn(i32, *const TFunctionRef, u8);
type ShouldUseThreadingFn = unsafe extern "C" fn() -> u8;
type ProxyBoolVirtFn = unsafe extern "C" fn(*const u8) -> u8;
type GroundClutterCtorFn = unsafe extern "C" fn(*mut u8, *mut u8, i32) -> *mut u8;
type GroundClutterDtorFn = unsafe extern "C" fn(*mut u8);
type FetchVisSerialFn = unsafe extern "C" fn(*mut u8);

static INSTALLED: AtomicBool = AtomicBool::new(false);
static GET_SCALABILITY: AtomicUsize = AtomicUsize::new(0);
static PARALLEL_FOR: AtomicUsize = AtomicUsize::new(0);
static SHOULD_USE_THREADING: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_IS_DETAIL: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_IS_VIEW_DEP: AtomicUsize = AtomicUsize::new(0);
static ORIG_GROUND_CLUTTER_CTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_GROUND_CLUTTER_DTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_FETCH_VIS_SERIAL: AtomicUsize = AtomicUsize::new(0);
/// Address of the near-plane branch, 0 when its bytes are not the known ones.
static NEAR_BRANCH: AtomicUsize = AtomicUsize::new(0);
static G_ENGINE: AtomicUsize = AtomicUsize::new(0);

static GROUND_CLUTTER_PROXIES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

// Stats
static FRUSTUM_CALLS: AtomicU64 = AtomicU64::new(0);
static FRUSTUM_PRIMS_TOTAL: AtomicU64 = AtomicU64::new(0);
static FRUSTUM_PRIMS_CULLED_EARLY: AtomicU64 = AtomicU64::new(0);
static FRUSTUM_PRIMS_VISIBLE: AtomicU64 = AtomicU64::new(0);
static FETCH_CALLS: AtomicU64 = AtomicU64::new(0);
static FETCH_PRIMS_TOTAL: AtomicU64 = AtomicU64::new(0);
static FETCH_PRIMS_SCANNED: AtomicU64 = AtomicU64::new(0);
static FETCH_RUNS: AtomicU64 = AtomicU64::new(0);
static OCC_HASH_PATCHED: AtomicBool = AtomicBool::new(false);
static CVAR_LEAF_PATCHES: AtomicU64 = AtomicU64::new(0);

pub fn stats_summary() -> String {
    if !INSTALLED.load(Ordering::Relaxed) {
        return String::new();
    }
    let fc = FRUSTUM_CALLS.load(Ordering::Relaxed);
    let fp = FRUSTUM_PRIMS_TOTAL.load(Ordering::Relaxed);
    let fe = FRUSTUM_PRIMS_CULLED_EARLY.load(Ordering::Relaxed);
    let fv = FRUSTUM_PRIMS_VISIBLE.load(Ordering::Relaxed);
    let early_pct = if fp > 0 { fe * 100 / fp } else { 0 };

    let vc = FETCH_CALLS.load(Ordering::Relaxed);
    let vp = FETCH_PRIMS_TOTAL.load(Ordering::Relaxed);
    let vs = FETCH_PRIMS_SCANNED.load(Ordering::Relaxed);
    let vr = FETCH_RUNS.load(Ordering::Relaxed);
    let skip_pct = if vp > 0 { vp.saturating_sub(vs) * 100 / vp } else { 0 };

    format!(
        "visfix: frustum calls={fc} prims={fp} early_culled={fe}({early_pct}%) vis={fv} | fetch calls={vc} runs={vr} scanned={vs}/{vp} (skipped {skip_pct}%) | occ_hash_fix={} cvar_leaf={}/7",
        OCC_HASH_PATCHED.load(Ordering::Relaxed),
        CVAR_LEAF_PATCHES.load(Ordering::Relaxed)
    )
}

// ---------------------------------------------------------------------------
// SSE2 fused sphere + box frustum plane test (4 planes per group)

pub fn install() {
    if crate::has_switch("-noarkcpufix") || crate::has_switch("-noarkvisfix") {
        crate::log("visfix: disabled by -noarkcpufix/-noarkvisfix");
        return;
    }
    let Some(syms) = crate::symbols() else { return };
    shadow_gather::install();
    let base = crate::exe_base();
    let at = |name: &str| syms.rva(name).map(|r| base + r as usize);

    // 1. Atomic patch of all 5 FPrimitiveOcclusionHistoryKeyFuncs::GetKeyHash sites.
    let mut resolved_sites: Vec<(usize, &'static [u8], &'static [u8])> = Vec::with_capacity(OCC_HASH_SITES.len());
    let mut all_ok = true;
    for &(sym, off, expected, replacement) in &OCC_HASH_SITES {
        let Some(sym_addr) = at(sym) else {
            all_ok = false;
            break;
        };
        let addr = sym_addr + off;
        let actual = unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) };
        if actual != expected && actual != replacement {
            all_ok = false;
            break;
        }
        resolved_sites.push((addr, expected, replacement));
    }
    if all_ok && resolved_sites.len() == OCC_HASH_SITES.len() {
        let mut patched = 0usize;
        for (addr, expected, replacement) in resolved_sites {
            if unsafe { crate::host::patch_bytes_once(addr, expected, replacement) }.is_ok() {
                patched += 1;
            }
        }
        if patched == OCC_HASH_SITES.len() {
            OCC_HASH_PATCHED.store(true, Ordering::Relaxed);
            crate::log("visfix: patched 5/5 PrimitiveOcclusionHistorySet hash sites (shr 20 -> rol 4)");
        }
    } else {
        crate::log("visfix: skipped PrimitiveOcclusionHistorySet hash patch (signature mismatch)");
    }

    // 2. Zero-word-skipping detour on FetchVisibilityForPrimitives_Range<false>.
    let mut fetch_ok = false;
    if let Some(op_new) = at(SYM_OPERATOR_NEW_FVIEWINFO) {
        let target = op_new + OFF_FETCH_VIS_SERIAL_FROM_OP_NEW;
        let near = target + near_box::BRANCH_OFF;
        let cur = game_toolkit::ptr::GamePtr::<()>::new(near).and_then(|p| p.read_at::<near_box::Branch>(0));
        // A payload swapped in while the last one had the rule changed finds it changed: start from stock.
        if cur == Some(near_box::STOCK)
            || cur == Some(near_box::INSIDE) && unsafe { game_toolkit::patch::patch_bytes(near, &near_box::STOCK) }.is_ok()
        {
            G_ENGINE.store(at(crate::browserfix::SYM_GENGINE).unwrap_or(0), Ordering::Relaxed);
            NEAR_BRANCH.store(near, Ordering::Relaxed);
        } else {
            crate::log("visfix: skipped near_box (signature mismatch)");
        }
        if unsafe {
            crate::host::hook_detour(
                target,
                PROLOGUE_FETCH_VIS_SERIAL,
                fetch_vis::hook_fetch_vis_serial as *const () as usize,
                &ORIG_FETCH_VIS_SERIAL,
            )
        }
        .is_ok()
        {
            fetch_ok = true;
            crate::log("visfix: hooked FetchVisibilityForPrimitives_Range<false> (zero-word skip)");
        } else {
            crate::log("visfix: skipped FetchVisibilityForPrimitives_Range<false> (prologue mismatch)");
        }
    }

    // 3. Pure-Rust parallel SSE2 FrustumCull + FGroundClutterSceneProxy tracker.
    let mut frustum_ok = false;
    if let (
        Some(is_dist),
        Some(get_scal),
        Some(pfor),
        Some(use_thr),
        Some(def_detail),
        Some(def_view_dep),
        Some(gc_ctor),
        Some(gc_dtor),
    ) = (
        at(SYM_IS_DISTANCE_CULLED),
        at(SYM_GET_SCALABILITY_CVARS),
        at(SYM_PARALLEL_FOR),
        at(SYM_SHOULD_USE_THREADING),
        at(SYM_PROXY_IS_DETAIL),
        at(SYM_PROXY_IS_VIEW_DEP),
        at(SYM_GROUND_CLUTTER_CTOR),
        at(SYM_GROUND_CLUTTER_DTOR),
    ) {
        let frustum_target = (is_dist + OFF_FRUSTUM_CULL_FROM_IS_DIST_CULLED) as *mut u8;
        if let (Ok(_), Ok(_)) = (
            unsafe {
                crate::host::hook_detour(
                    gc_ctor,
                    PROLOGUE_GROUND_CLUTTER_CTOR,
                    frustum::hook_ground_clutter_ctor as *const () as usize,
                    &ORIG_GROUND_CLUTTER_CTOR,
                )
            },
            unsafe {
                crate::host::hook_detour(
                    gc_dtor,
                    PROLOGUE_GROUND_CLUTTER_DTOR,
                    frustum::hook_ground_clutter_dtor as *const () as usize,
                    &ORIG_GROUND_CLUTTER_DTOR,
                )
            },
        ) {
            GET_SCALABILITY.store(get_scal, Ordering::Release);
            PARALLEL_FOR.store(pfor, Ordering::Release);
            SHOULD_USE_THREADING.store(use_thr, Ordering::Release);
            DEFAULT_IS_DETAIL.store(def_detail, Ordering::Release);
            DEFAULT_IS_VIEW_DEP.store(def_view_dep, Ordering::Release);

            // Use RIP-relocated detour (bytes 8..15 are `cmp byte ptr [rip+disp32], 0`:
            // disp32 at 10..14, insn end at 15) so detach_all/hotswap flips the 8-byte stub
            // target atomically without ever rewriting live RenderThread `.text`.
            let unused_orig = AtomicUsize::new(0);
            if unsafe {
                crate::host::hook_detour_rip(
                    frustum_target as usize,
                    PROLOGUE_FRUSTUM_CULL,
                    10,
                    15,
                    frustum::hook_frustum_cull as *const () as usize,
                    &unused_orig,
                )
            }
            .is_ok()
            {
                frustum_ok = true;
                crate::log("visfix: installed fused SSE2 parallel FrustumCull + GroundClutter tracker");
            } else {
                crate::log("visfix: skipped FrustumCull (prologue mismatch)");
            }
        } else {
            crate::log("visfix: skipped FrustumCull (GroundClutter ctor/dtor prologue mismatch)");
        }
    }

    // 4. Engine-wide leaf CVar & TEB gs:[0x48] thread-check patches (removes kernel32!GetCurrentThreadId
    //    and DO_ENSURE overhead from GatherShadowsForPrimitiveInner, foliage, BasePass, and Game Thread).
    let mut cvar_patched = 0u64;
    let direct_leaf_patches: [(&str, &[u8], &[u8]); 4] = [
        (SYM_CVAR_FLOAT_RT, PROLOGUE_CVAR_FLOAT_RT, &[0xf3, 0x0f, 0x10, 0x41, 0x04, 0xc3]), // movss xmm0,[rcx+4]; ret
        (SYM_CVAR_INT_RT, PROLOGUE_CVAR_INT_RT, &[0x8b, 0x41, 0x04, 0xc3]),                 // mov eax,[rcx+4]; ret
        (SYM_CVAR_FLOAT_GT, PROLOGUE_CVAR_FLOAT_GT, &[0xf3, 0x0f, 0x10, 0x01, 0xc3]),       // movss xmm0,[rcx]; ret
        (SYM_CVAR_INT_GT, PROLOGUE_CVAR_INT_GT, &[0x8b, 0x01, 0xc3]),                       // mov eax,[rcx]; ret
    ];
    for (sym, expected, replacement) in direct_leaf_patches {
        if let Some(addr) = at(sym) {
            if unsafe { crate::host::patch_bytes_once(addr, &expected[..replacement.len()], replacement) }.is_ok() {
                cvar_patched += 1;
            }
        }
    }
    if let (Some(init_a), Some(gt_a), Some(slate_a)) = (
        at(SYM_G_IS_GT_INIT),
        at(SYM_G_GAME_THREAD_ID),
        at(SYM_G_SLATE_THREAD_ID),
    ) {
        if let Some(addr) = at(SYM_IS_IN_GAME_THREAD) {
            if let Some(stub) = cvar_leaf::build_is_in_game_thread_stub(addr, init_a, gt_a, slate_a) {
                let exp = &PROLOGUE_IS_IN_GAME_THREAD;
                let actual = unsafe { std::slice::from_raw_parts(addr as *const u8, exp.len()) };
                let cur_stub = unsafe { std::slice::from_raw_parts(addr as *const u8, stub.len()) };
                if cur_stub == &stub[..] {
                    cvar_patched += 1;
                } else if actual == *exp
                    && unsafe { crate::host::patch_bytes_once(addr, cur_stub, &stub) }.is_ok()
                {
                    cvar_patched += 1;
                }
            }
        }
        if let Some(addr) = at(SYM_CVAR_FLOAT_SHADOW_IDX) {
            if let Some(stub) = cvar_leaf::build_get_shadow_index_stub(addr, init_a, gt_a, slate_a) {
                let exp = &PROLOGUE_CVAR_FLOAT_SHADOW_IDX;
                let actual = unsafe { std::slice::from_raw_parts(addr as *const u8, exp.len()) };
                let cur_stub = unsafe { std::slice::from_raw_parts(addr as *const u8, stub.len()) };
                if cur_stub == &stub[..] {
                    cvar_patched += 1;
                } else if actual == *exp
                    && unsafe { crate::host::patch_bytes_once(addr, cur_stub, &stub) }.is_ok()
                {
                    cvar_patched += 1;
                }
            }
        }
        if let Some(addr) = at(SYM_CVAR_INT_ANY) {
            if let Some(stub) = cvar_leaf::build_cvar_int_any_stub(addr, init_a, gt_a, slate_a) {
                let exp = &PROLOGUE_CVAR_INT_ANY;
                let actual = unsafe { std::slice::from_raw_parts(addr as *const u8, exp.len()) };
                let cur_stub = unsafe { std::slice::from_raw_parts(addr as *const u8, stub.len()) };
                if cur_stub == &stub[..] {
                    cvar_patched += 1;
                } else if actual == *exp
                    && unsafe { crate::host::patch_bytes_once(addr, cur_stub, &stub) }.is_ok()
                {
                    cvar_patched += 1;
                }
            }
        }
    }
    if cvar_patched > 0 {
        CVAR_LEAF_PATCHES.store(cvar_patched, Ordering::Relaxed);
        crate::log(&format!("visfix: patched {cvar_patched}/7 CVar/TEB leaf getters"));
    }

    if OCC_HASH_PATCHED.load(Ordering::Relaxed) || fetch_ok || frustum_ok || cvar_patched > 0 {
        INSTALLED.store(true, Ordering::Relaxed);
    }
}


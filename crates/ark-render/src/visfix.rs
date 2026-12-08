//! Render-thread visibility acceleration (`FrustumCull` + `FetchVisibilityForPrimitives_Range`).
//!
//! Together these two passes account for ~22% of active Render Thread CPU time in every scene
//! (empty island, dense forest, or 3,000-structure base, on D3D11, Vulkan, and headless):
//!
//! 1. **Fused SSE2 `FrustumCull` (`FSceneRenderer` static `03913220`, ~6.6% active RT):**
//!    UE4.5's Shipping `FrustumCull` performs 5 `TArray` bounds checks, 4 heap pointer chases
//!    (`Scene->Primitives[i] -> Proxy`), 1-2 virtual calls (`IsDetailMesh`, `IsViewDependentMesh`),
//!    a `GetCachedScalabilityCVars()` call, and two out-of-line `FConvexVolume` calls (recomputing
//!    the same 6-plane dot product twice plus `|normal|` every time) on EVERY primitive in the
//!    world before checking if the primitive is even in front of the camera.
//!    Our pure-Rust SSE2 replacement:
//!    - Preloads `PermutedPlanes` + precomputed `|px|, |py|, |pz|`, `ViewOrigin`, and scalability
//!      CVars ONCE per view.
//!    - Runs a fused sphere+box SSE2 frustum check directly on the contiguous 36-byte
//!      `Scene->PrimitiveBounds` array FIRST, rejecting ~85-90% of all world primitives in pure
//!      sequential L1/L2 memory with ZERO heap pointer chases and ZERO virtual calls.
//!    - Runs the exact ARK distance, HLOD/proxy-mesh, and fade checks ONLY on primitives inside
//!      the frustum, and dispatches across UE4's own `ParallelFor` worker threads.
//!    - Tracks the sole `IsViewDependentMesh() == true` subclass in `ShooterGame.exe`
//!      (`FGroundClutterSceneProxy`) via ctor/dtor hooks and marks those 0-4 proxies visible.
//!
//! 2. **Zero-word-skipping `FetchVisibilityForPrimitives_Range` + O(1) `PrimitiveOcclusionHistorySet`
//!    hash fix (`03937e40`, ~15.5% active RT):**
//!    - **Hash bug fix:** UE4.5's `FPrimitiveOcclusionHistoryKeyFuncs::GetKeyHash` computes
//!      `(CustomIndex >> 20) ^ PrimitiveId`, which is `0 ^ PrimitiveId` for all `CustomIndex < 1M`.
//!      Every foliage component's 32-256 sub-primitive occlusion queries hash to the exact same
//!      bucket, turning lookup into an O(N^2) linked-list walk. Patching all 5 verified sites
//!      atomically from `shr r32, 20` to `rol r32, 4` makes lookups O(1).
//!    - **Zero-word skip:** `FetchVisibilityForPrimitives_Range<false>` iterates all ~25,000 scene
//!      primitives one bit at a time, bounds-checking and loading `PrimitiveOcclusionFlags[i]`
//!      before testing `View.PrimitiveVisibilityMap[i]` (which is 0 for ~90% of primitives).
//!      Our detour scans `View.PrimitiveVisibilityMap` 32 bits per instruction, coalesces active
//!      bit runs (bridging <=1 empty word), and calls the original range function ONLY on active
//!      runs.
//!
//! Disable with `-noarkvisfix` for clean A/B comparisons.

use std::arch::x86_64::*;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

#[cfg(test)]
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(test)]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
};
#[cfg(test)]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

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
pub const PROLOGUE_FRUSTUM_CULL: &[u8] = &[
    0x4c, 0x8b, 0xdc, 0x53, 0x48, 0x83, 0xec, 0x70, 0x80, 0x3d, 0x75, 0xae, 0x27, 0x01, 0x00,
];
// FetchVisibilityForPrimitives_Range<false> (19B, ZERO RIP-relative):
// mov r11,rsp; push rbp; push rsi; lea rbp,[r11-178h]; sub rsp,268h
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
const VIEW_FADE_MAP_OFF: usize = 0x0D80; // TBitArray PotentiallyFadingPrimitiveMap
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
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
struct PlaneGroup {
    px: [f32; 4],
    py: [f32; 4],
    pz: [f32; 4],
    pw: [f32; 4],
    abs_px: [f32; 4],
    abs_py: [f32; 4],
    abs_pz: [f32; 4],
}

impl PlaneGroup {
    #[inline]
    fn from_permuted(px: [f32; 4], py: [f32; 4], pz: [f32; 4], pw: [f32; 4]) -> Self {
        Self {
            px,
            py,
            pz,
            pw,
            abs_px: [px[0].abs(), px[1].abs(), px[2].abs(), px[3].abs()],
            abs_py: [py[0].abs(), py[1].abs(), py[2].abs(), py[3].abs()],
            abs_pz: [pz[0].abs(), pz[1].abs(), pz[2].abs(), pz[3].abs()],
        }
    }
}

/// Fused SSE2 `IntersectSphere` + `IntersectBox` against pre-transposed 4-plane groups.
/// Computes `dot = px*ox + py*oy + pz*oz - pw` ONCE per 4-plane group (instead of twice in UE4)
/// and uses precomputed `|px|, |py|, |pz|`.
#[inline]
unsafe fn frustum_intersect_sphere_box_sse2(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
) -> bool {
    unsafe {
        let ox = _mm_set1_ps(origin[0]);
        let oy = _mm_set1_ps(origin[1]);
        let oz = _mm_set1_ps(origin[2]);
        let rad = _mm_set1_ps(radius);
        let ex = _mm_set1_ps(extent[0].abs());
        let ey = _mm_set1_ps(extent[1].abs());
        let ez = _mm_set1_ps(extent[2].abs());

        for g in groups {
            let px = _mm_loadu_ps(g.px.as_ptr());
            let py = _mm_loadu_ps(g.py.as_ptr());
            let pz = _mm_loadu_ps(g.pz.as_ptr());
            let pw = _mm_loadu_ps(g.pw.as_ptr());

            let dot = _mm_sub_ps(
                _mm_add_ps(_mm_add_ps(_mm_mul_ps(px, ox), _mm_mul_ps(py, oy)), _mm_mul_ps(pz, oz)),
                pw,
            );
            // Sphere test: culled if any(radius < dot)
            if _mm_movemask_ps(_mm_cmplt_ps(rad, dot)) != 0 {
                return false;
            }
            // Box test reusing `dot` and precomputed `|px|, |py|, |pz|`
            let apx = _mm_loadu_ps(g.abs_px.as_ptr());
            let apy = _mm_loadu_ps(g.abs_py.as_ptr());
            let apz = _mm_loadu_ps(g.abs_pz.as_ptr());
            let pushout = _mm_add_ps(
                _mm_add_ps(_mm_mul_ps(apx, ex), _mm_mul_ps(apy, ey)),
                _mm_mul_ps(apz, ez),
            );
            if _mm_movemask_ps(_mm_cmplt_ps(pushout, dot)) != 0 {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// FGroundClutterSceneProxy tracking (sole `IsViewDependentMesh() == true` class)
// ---------------------------------------------------------------------------
unsafe extern "C" fn hook_ground_clutter_ctor(this: *mut u8, comp: *mut u8, fl: i32) -> *mut u8 {
    let orig: GroundClutterCtorFn =
        unsafe { std::mem::transmute(ORIG_GROUND_CLUTTER_CTOR.load(Ordering::Relaxed)) };
    let res = unsafe { orig(this, comp, fl) };
    if let Ok(mut list) = GROUND_CLUTTER_PROXIES.lock() {
        let addr = this as usize;
        if !list.contains(&addr) {
            list.push(addr);
        }
    }
    res
}

unsafe extern "C" fn hook_ground_clutter_dtor(this: *mut u8) {
    if let Ok(mut list) = GROUND_CLUTTER_PROXIES.lock() {
        let addr = this as usize;
        if let Some(pos) = list.iter().position(|&p| p == addr) {
            list.swap_remove(pos);
        }
    }
    let orig: GroundClutterDtorFn =
        unsafe { std::mem::transmute(ORIG_GROUND_CLUTTER_DTOR.load(Ordering::Relaxed)) };
    unsafe { orig(this) };
}

// ---------------------------------------------------------------------------
// Pure-Rust parallel SSE2 `FrustumCull(FScene*, FViewInfo*)`
// ---------------------------------------------------------------------------
const MAX_INLINE_PLANE_GROUPS: usize = 8; // up to 32 frustum planes inline on stack
const WORDS_PER_TASK: usize = 64; // 2,048 primitives per ParallelFor task

struct FrustumCullCtx {
    primitives: *const *mut u8,
    bounds: *const FPrimitiveBounds,
    vis_words: *mut u32,
    fade_words: *mut u32,
    num_prims: usize,
    num_words: usize,
    view_origin: [f32; 3],
    view_dist_scale: f32,
    min_dist_scale: f32,
    proxy_dist_scale: f32,
    ignore_non_detail_cull: bool,
    default_is_detail: usize,
    default_is_view_dep: usize,
    groups: [PlaneGroup; MAX_INLINE_PLANE_GROUPS],
    num_groups: usize,
    extra_groups: *const PlaneGroup, // non-null only if > 32 planes
    extra_count: usize,
    early_culled: AtomicU64,
    visible_count: AtomicU64,
}

#[inline]
unsafe fn frustum_cull_word_range(ctx: &FrustumCullCtx, w_start: usize, w_end: usize) {
    let groups: &[PlaneGroup] = if ctx.extra_groups.is_null() {
        &ctx.groups[..ctx.num_groups]
    } else {
        unsafe { std::slice::from_raw_parts(ctx.extra_groups, ctx.extra_count) }
    };

    let vx = ctx.view_origin[0];
    let vy = ctx.view_origin[1];
    let vz = ctx.view_origin[2];
    let vds = ctx.view_dist_scale;
    let mds = ctx.min_dist_scale;
    let pds = ctx.proxy_dist_scale;
    let ignore_non_detail = ctx.ignore_non_detail_cull;
    let def_detail = ctx.default_is_detail;
    let def_view_dep = ctx.default_is_view_dep;

    let mut local_early = 0u64;
    let mut local_vis = 0u64;

    for w in w_start..w_end {
        let base_idx = w << 5;
        let limit = (base_idx + 32).min(ctx.num_prims);
        let mut vis_mask = 0u32;
        let mut fade_mask = 0u32;
        for i in base_idx..limit {
            let bit = 1u32 << (i - base_idx);
            let b = unsafe { &*ctx.bounds.add(i) };
            // FAST PATH: contiguous 36B FPrimitiveBounds fused SSE2 frustum test!
            // Rejects ~85-90% of world primitives with ZERO heap pointer chases.
            if !unsafe { frustum_intersect_sphere_box_sse2(groups, b.origin, b.sphere_radius, b.box_extent) } {
                local_early += 1;
                continue;
            }

            // Inside frustum (~10-15% of scene): run exact ARK distance & HLOD checks.
            let info = unsafe { *ctx.primitives.add(i) };
            if info.is_null() {
                continue;
            }
            let proxy = unsafe { *(info.add(PRIM_INFO_PROXY_OFF) as *const *const u8) };
            if proxy.is_null() {
                continue;
            }

            let dx = b.origin[0] - vx;
            let dy = b.origin[1] - vy;
            let dz = b.origin[2] - vz;
            let raw_dist_sq = dx * dx + dy * dy + dz * dz;

            let flags48 = unsafe { *(proxy.add(PROXY_FLAGS_48_OFF) as *const u32) };
            let dist_sq = if (flags48 & 1) != 0 {
                let d = (raw_dist_sq.sqrt() - b.sphere_radius).max(0.0);
                d * d
            } else {
                raw_dist_sq
            };

            let flags40 = unsafe { *(proxy.add(PROXY_FLAGS_40_OFF) as *const u32) };
            let scale = if (flags40 & (1 << 26)) != 0 { 1.0 } else { vds };
            let mut max_dd = scale * b.max_draw_distance;

            let is_proxy_parent = unsafe { *info.add(PRIM_INFO_IS_PROXY_PARENT_OFF) } != 0;
            let min_dd = if is_proxy_parent { 0.0 } else { mds * b.min_draw_distance };

            let vtable = unsafe { *(proxy as *const *const usize) };
            if ignore_non_detail {
                let detail_fn = unsafe { *vtable.add(32) };
                let is_detail = if detail_fn == def_detail {
                    false
                } else {
                    let f: ProxyBoolVirtFn = unsafe { std::mem::transmute(detail_fn) };
                    unsafe { f(proxy) != 0 }
                };
                if !is_detail {
                    max_dd = f32::MAX;
                }
            }

            let view_dep_fn = unsafe { *vtable.add(33) };
            if view_dep_fn != def_view_dep {
                let f: ProxyBoolVirtFn = unsafe { std::mem::transmute(view_dep_fn) };
                if unsafe { f(proxy) != 0 } {
                    vis_mask |= bit;
                    local_vis += 1;
                    continue;
                }
            }

            // HLOD / ProxyMesh parent-child switching (exact match to 0391367e..03913750)
            let has_active_children = unsafe { *info.add(PRIM_INFO_HAS_ACTIVE_CHILDREN_OFF) } != 0;
            let repl_prim = unsafe { *(info.add(PRIM_INFO_REPL_OFF) as *const *const u8) };
            if is_proxy_parent && has_active_children {
                let px = unsafe { *(proxy.add(PROXY_BOUNDS_ORIGIN_OFF) as *const f32) } - vx;
                let py = unsafe { *(proxy.add(PROXY_BOUNDS_ORIGIN_OFF + 4) as *const f32) } - vy;
                let pz = unsafe { *(proxy.add(PROXY_BOUNDS_ORIGIN_OFF + 8) as *const f32) } - vz;
                let pd_sq = px * px + py * py + pz * pz;
                let min_d = unsafe { *(proxy.add(PROXY_MIN_DRAW_DIST_OFF) as *const f32) };
                let thresh = pds * min_d;
                if !(pd_sq > thresh * thresh) {
                    continue;
                }
            } else if !repl_prim.is_null() {
                let rx = unsafe { *(repl_prim.add(REPL_BOUNDS_ORIGIN_OFF) as *const f32) } - vx;
                let ry = unsafe { *(repl_prim.add(REPL_BOUNDS_ORIGIN_OFF + 4) as *const f32) } - vy;
                let rz = unsafe { *(repl_prim.add(REPL_BOUNDS_ORIGIN_OFF + 8) as *const f32) } - vz;
                let rd_sq = rx * rx + ry * ry + rz * rz;
                let min_d = unsafe { *(repl_prim.add(REPL_MIN_DRAW_DIST_OFF) as *const f32) };
                let thresh = pds * min_d;
                if !(thresh * thresh >= rd_sq) {
                    continue;
                }
            }

            // Store DistanceSQ for visible/in-frustum primitives
            unsafe { *(info.add(PRIM_INFO_DIST_SQ_OFF) as *mut f32) = dist_sq };

            let max_sq = max_dd * max_dd;
            let min_sq = min_dd * min_dd;
            if dist_sq > max_sq || dist_sq < min_sq {
                continue;
            }

            if dist_sq > max_sq {
                fade_mask |= bit;
            } else {
                vis_mask |= bit;
                local_vis += 1;
            }
        }

        if fade_mask != 0 {
            unsafe { *ctx.fade_words.add(w) = fade_mask };
        }
        if vis_mask != 0 {
            unsafe { *ctx.vis_words.add(w) = vis_mask };
        }
    }

    ctx.early_culled.fetch_add(local_early, Ordering::Relaxed);
    ctx.visible_count.fetch_add(local_vis, Ordering::Relaxed);
}

unsafe extern "C" fn frustum_cull_task(obj: *mut c_void, idx_ptr: *const i32) {
    let ctx = unsafe { &*(obj as *const FrustumCullCtx) };
    let task_idx = unsafe { *idx_ptr } as usize;
    let w_start = task_idx * WORDS_PER_TASK;
    if w_start >= ctx.num_words {
        return;
    }
    let w_end = (w_start + WORDS_PER_TASK).min(ctx.num_words);
    unsafe { frustum_cull_word_range(ctx, w_start, w_end) };
}

#[inline]
unsafe fn tbitarray_data_mut(bit_array: *mut u8) -> (*mut u32, usize) {
    let num_bits = unsafe { *(bit_array.add(0x18) as *const i32) };
    if num_bits <= 0 {
        return (std::ptr::null_mut(), 0);
    }
    let secondary = unsafe { *(bit_array.add(0x10) as *const *mut u32) };
    let ptr = if secondary.is_null() { bit_array as *mut u32 } else { secondary };
    (ptr, num_bits as usize)
}

unsafe extern "C" fn hook_frustum_cull(scene: *const u8, view: *mut u8) -> i32 {
    FRUSTUM_CALLS.fetch_add(1, Ordering::Relaxed);
    if scene.is_null() || view.is_null() {
        return 0;
    }

    let prims_ptr = unsafe { *(scene.add(SCENE_PRIMITIVES_OFF) as *const *const *mut u8) };
    let prims_num = unsafe { *(scene.add(SCENE_PRIMITIVES_OFF + 8) as *const i32) };
    let bounds_ptr = unsafe { *(scene.add(SCENE_PRIMITIVE_BOUNDS_OFF) as *const *const FPrimitiveBounds) };
    let bounds_num = unsafe { *(scene.add(SCENE_PRIMITIVE_BOUNDS_OFF + 8) as *const i32) };
    let (vis_words, vis_bits) = unsafe { tbitarray_data_mut(view.add(VIEW_VIS_MAP_OFF)) };
    let (fade_words, fade_bits) = unsafe { tbitarray_data_mut(view.add(VIEW_FADE_MAP_OFF)) };

    if prims_ptr.is_null()
        || bounds_ptr.is_null()
        || vis_words.is_null()
        || fade_words.is_null()
        || prims_num <= 0
        || bounds_num <= 0
    {
        return 0;
    }

    let num_prims = (prims_num as usize).min(bounds_num as usize).min(vis_bits).min(fade_bits);
    if num_prims == 0 {
        return 0;
    }
    let num_words = (num_prims + 31) >> 5;
    FRUSTUM_PRIMS_TOTAL.fetch_add(num_prims as u64, Ordering::Relaxed);

    // Hoist scalability CVars once per view.
    let get_scal: GetScalabilityFn =
        unsafe { std::mem::transmute(GET_SCALABILITY.load(Ordering::Relaxed)) };
    let scal = unsafe { get_scal() };
    let view_dist_scale = unsafe { *(scal.add(SCALABILITY_VIEW_DIST_SCALE_OFF) as *const f32) };
    let proxy_dist_scale = unsafe { *(scal.add(SCALABILITY_PROXY_DIST_SCALE_OFF) as *const f32) };

    let view_origin = unsafe { *(view.add(VIEW_ORIGIN_OFF) as *const [f32; 3]) };
    let family = unsafe { *(view.add(VIEW_FAMILY_OFF) as *const *const u8) };
    let ignore_non_detail_cull = !family.is_null()
        && (unsafe { *family.add(VIEW_FAMILY_SHOW_FLAGS_3C_OFF) } & 0x40) != 0;

    // Load FConvexVolume::PermutedPlanes once per view (4 planes = 4 x FPlane = 64B per group).
    let perm_base = unsafe { view.add(VIEW_FRUSTUM_PERMUTED_OFF) };
    let perm_secondary = unsafe { *(perm_base.add(0x80) as *const *const [f32; 4]) };
    let perm_num = unsafe { *(perm_base.add(0x90) as *const i32) }.max(0) as usize;
    let perm_ptr = if perm_secondary.is_null() {
        perm_base as *const [f32; 4]
    } else {
        perm_secondary
    };
    let total_groups = perm_num / 4;

    let zero_group = PlaneGroup::from_permuted([0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4]);
    let mut inline_groups = [zero_group; MAX_INLINE_PLANE_GROUPS];
    let mut heap_groups: Vec<PlaneGroup> = Vec::new();

    if total_groups <= MAX_INLINE_PLANE_GROUPS {
        for g in 0..total_groups {
            let p = unsafe { perm_ptr.add(g * 4) };
            inline_groups[g] = PlaneGroup::from_permuted(
                unsafe { *p },
                unsafe { *p.add(1) },
                unsafe { *p.add(2) },
                unsafe { *p.add(3) },
            );
        }
    } else {
        heap_groups.reserve(total_groups);
        for g in 0..total_groups {
            let p = unsafe { perm_ptr.add(g * 4) };
            heap_groups.push(PlaneGroup::from_permuted(
                unsafe { *p },
                unsafe { *p.add(1) },
                unsafe { *p.add(2) },
                unsafe { *p.add(3) },
            ));
        }
    }

    let mut ctx = FrustumCullCtx {
        primitives: prims_ptr,
        bounds: bounds_ptr,
        vis_words,
        fade_words,
        num_prims,
        num_words,
        view_origin,
        view_dist_scale,
        min_dist_scale: view_dist_scale.min(1.0),
        proxy_dist_scale,
        ignore_non_detail_cull,
        default_is_detail: DEFAULT_IS_DETAIL.load(Ordering::Relaxed),
        default_is_view_dep: DEFAULT_IS_VIEW_DEP.load(Ordering::Relaxed),
        groups: inline_groups,
        num_groups: total_groups.min(MAX_INLINE_PLANE_GROUPS),
        extra_groups: if heap_groups.is_empty() { std::ptr::null() } else { heap_groups.as_ptr() },
        extra_count: heap_groups.len(),
        early_culled: AtomicU64::new(0),
        visible_count: AtomicU64::new(0),
    };

    let num_tasks = num_words.div_ceil(WORDS_PER_TASK);
    let use_parallel = num_tasks > 1 && {
        let f: ShouldUseThreadingFn =
            unsafe { std::mem::transmute(SHOULD_USE_THREADING.load(Ordering::Relaxed)) };
        unsafe { f() != 0 }
    };

    if use_parallel {
        let pfor: ParallelForFn =
            unsafe { std::mem::transmute(PARALLEL_FOR.load(Ordering::Relaxed)) };
        let fref = TFunctionRef {
            callable: frustum_cull_task,
            obj: (&mut ctx as *mut FrustumCullCtx).cast(),
        };
        unsafe { pfor(num_tasks as i32, &fref, 0) };
    } else {
        unsafe { frustum_cull_word_range(&ctx, 0, num_words) };
    }

    // Mark tracked FGroundClutterSceneProxy instances (sole IsViewDependentMesh()==true class)
    // visible unconditionally even if their bounds were frustum-culled.
    if let Ok(list) = GROUND_CLUTTER_PROXIES.lock() {
        for &proxy_addr in list.iter() {
            let proxy = proxy_addr as *const u8;
            let info = unsafe { *(proxy.add(PROXY_PRIM_INFO_OFF) as *const *const u8) };
            if info.is_null() {
                continue;
            }
            if unsafe { *(info.add(PRIM_INFO_SCENE_OFF) as *const *const u8) } != scene {
                continue;
            }
            if unsafe { *(info.add(PRIM_INFO_PROXY_OFF) as *const *const u8) } != proxy {
                continue;
            }
            let idx = unsafe { *(info.add(PRIM_INFO_PACKED_IDX_OFF) as *const i32) };
            if idx >= 0 && (idx as usize) < num_prims {
                let u = idx as usize;
                unsafe { *vis_words.add(u >> 5) |= 1u32 << (u & 31) };
            }
        }
    }

    FRUSTUM_PRIMS_CULLED_EARLY.fetch_add(ctx.early_culled.load(Ordering::Relaxed), Ordering::Relaxed);
    FRUSTUM_PRIMS_VISIBLE.fetch_add(ctx.visible_count.load(Ordering::Relaxed), Ordering::Relaxed);
    0
}

// ---------------------------------------------------------------------------
// Zero-word-skipping `FetchVisibilityForPrimitives_Range<false>`
// ---------------------------------------------------------------------------
/// Finds active `[start, end)` sub-ranges covering every set bit in `words` within
/// `[range_start, range_end)`, skipping runs of > `max_zero_word_gap` empty 32-bit words.
fn collect_active_bit_runs(
    words: &[u32],
    range_start: usize,
    range_end: usize,
    max_zero_word_gap: usize,
    out: &mut Vec<(i32, i32)>,
) {
    out.clear();
    if range_start >= range_end {
        return;
    }
    let w_first = range_start >> 5;
    let w_last = (range_end - 1) >> 5;
    if w_last >= words.len() {
        return;
    }

    let mut run_start: Option<usize> = None;
    let mut run_end: usize = 0;
    let mut zero_gap: usize = 0;

    for w in w_first..=w_last {
        let mut word = words[w];
        if w == w_first {
            let lo = range_start & 31;
            if lo != 0 {
                word &= !0u32 << lo;
            }
        }
        if w == w_last {
            let hi = range_end & 31;
            if hi != 0 {
                word &= (1u32 << hi) - 1;
            }
        }

        if word != 0 {
            let first_bit = (w << 5) + word.trailing_zeros() as usize;
            let last_bit_excl = (w << 5) + 32 - word.leading_zeros() as usize;
            if run_start.is_none() {
                run_start = Some(first_bit);
            }
            run_end = last_bit_excl;
            zero_gap = 0;
        } else if let Some(rs) = run_start {
            zero_gap += 1;
            if zero_gap > max_zero_word_gap {
                out.push((rs as i32, (run_end - rs) as i32));
                run_start = None;
                zero_gap = 0;
            }
        }
    }

    if let Some(rs) = run_start {
        out.push((rs as i32, (run_end - rs) as i32));
    }
}

unsafe extern "C" fn hook_fetch_vis_serial(params: *mut u8) {
    let orig: FetchVisSerialFn =
        unsafe { std::mem::transmute(ORIG_FETCH_VIS_SERIAL.load(Ordering::Relaxed)) };
    if params.is_null() {
        unsafe { orig(params) };
        return;
    }

    let view = unsafe { *(params.add(FETCH_PARAMS_VIEW_OFF) as *const *mut u8) };
    let orig_start = unsafe { *(params.add(FETCH_PARAMS_START_OFF) as *const i32) };
    let orig_num = unsafe { *(params.add(FETCH_PARAMS_NUM_OFF) as *const i32) };
    if view.is_null() || orig_start < 0 || orig_num <= 0 {
        unsafe { orig(params) };
        return;
    }

    let (vis_words, vis_bits) = unsafe { tbitarray_data_mut(view.add(VIEW_VIS_MAP_OFF)) };
    if vis_words.is_null() || vis_bits == 0 {
        unsafe { orig(params) };
        return;
    }

    let range_start = orig_start as usize;
    let range_end = (range_start + orig_num as usize).min(vis_bits);
    if range_start >= range_end {
        unsafe { *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *mut i32) = 0 };
        return;
    }

    let num_words = (vis_bits + 31) >> 5;
    let words = unsafe { std::slice::from_raw_parts(vis_words, num_words) };

    FETCH_CALLS.fetch_add(1, Ordering::Relaxed);
    FETCH_PRIMS_TOTAL.fetch_add((range_end - range_start) as u64, Ordering::Relaxed);

    thread_local! {
        static RUNS: std::cell::RefCell<Vec<(i32, i32)>> =
            std::cell::RefCell::new(Vec::with_capacity(64));
    }

    let mut total_occluded = 0i32;
    let mut scanned = 0u64;
    let mut run_count = 0u64;

    RUNS.with(|cell| {
        let mut runs = cell.borrow_mut();
        // Bridge <= 1 empty word (32 primitives) to keep call count low while skipping
        // >90% of empty frustum-culled ranges.
        collect_active_bit_runs(words, range_start, range_end, 1, &mut runs);
        run_count = runs.len() as u64;
        for &(start, count) in runs.iter() {
            scanned += count as u64;
            unsafe {
                *(params.add(FETCH_PARAMS_START_OFF) as *mut i32) = start;
                *(params.add(FETCH_PARAMS_NUM_OFF) as *mut i32) = count;
                *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *mut i32) = 0;
                orig(params);
                total_occluded += *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *const i32);
            }
        }
    });

    unsafe {
        *(params.add(FETCH_PARAMS_START_OFF) as *mut i32) = orig_start;
        *(params.add(FETCH_PARAMS_NUM_OFF) as *mut i32) = orig_num;
        *(params.add(FETCH_PARAMS_OUT_OCCLUDED_OFF) as *mut i32) = total_occluded;
    }

    FETCH_PRIMS_SCANNED.fetch_add(scanned, Ordering::Relaxed);
    FETCH_RUNS.fetch_add(run_count, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Detour / patch installation helpers
// ---------------------------------------------------------------------------
unsafe fn install_trampoline(target: *mut u8, expected: &[u8], hook: usize, orig_slot: &AtomicUsize) -> Option<usize> {
    unsafe { crate::host::hook_detour(target as usize, expected, hook, orig_slot) }.ok()
}

/// Builds a leaf Win64 x86-64 `IsInGameThread` stub using TEB `gs:[0x48]` (38 bytes, 0 calls).
fn build_is_in_game_thread_stub(
    fn_addr: usize,
    init_addr: usize,
    gt_id_addr: usize,
    slate_id_addr: usize,
) -> Option<[u8; 38]> {
    let d1 = i32::try_from(init_addr as isize - (fn_addr + 7) as isize).ok()?;
    let d2 = i32::try_from(gt_id_addr as isize - (fn_addr + 23) as isize).ok()?;
    let d3 = i32::try_from(slate_id_addr as isize - (fn_addr + 31) as isize).ok()?;
    let mut b = [0u8; 38];
    b[0..2].copy_from_slice(&[0x80, 0x3d]);
    b[2..6].copy_from_slice(&d1.to_le_bytes());
    b[6] = 0x00;
    b[7..9].copy_from_slice(&[0x74, 26]); // je +26 -> 35
    b[9..17].copy_from_slice(&[0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    b[17..19].copy_from_slice(&[0x3b, 0x05]);
    b[19..23].copy_from_slice(&d2.to_le_bytes());
    b[23..25].copy_from_slice(&[0x74, 10]); // je +10 -> 35
    b[25..27].copy_from_slice(&[0x3b, 0x05]);
    b[27..31].copy_from_slice(&d3.to_le_bytes());
    b[31..35].copy_from_slice(&[0x0f, 0x94, 0xc0, 0xc3]); // sete al; ret
    b[35..38].copy_from_slice(&[0xb0, 0x01, 0xc3]); // mov al, 1; ret
    Some(b)
}

/// Builds a leaf Win64 x86-64 `TConsoleVariableData<float>::GetShadowIndex` stub (41 bytes, 0 calls).
fn build_get_shadow_index_stub(
    fn_addr: usize,
    init_addr: usize,
    gt_id_addr: usize,
    slate_id_addr: usize,
) -> Option<[u8; 41]> {
    let d1 = i32::try_from(init_addr as isize - (fn_addr + 7) as isize).ok()?;
    let d2 = i32::try_from(gt_id_addr as isize - (fn_addr + 23) as isize).ok()?;
    let d3 = i32::try_from(slate_id_addr as isize - (fn_addr + 31) as isize).ok()?;
    let mut b = [0u8; 41];
    b[0..2].copy_from_slice(&[0x80, 0x3d]);
    b[2..6].copy_from_slice(&d1.to_le_bytes());
    b[6] = 0x00;
    b[7..9].copy_from_slice(&[0x74, 29]); // je +29 -> 38
    b[9..17].copy_from_slice(&[0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    b[17..19].copy_from_slice(&[0x3b, 0x05]);
    b[19..23].copy_from_slice(&d2.to_le_bytes());
    b[23..25].copy_from_slice(&[0x74, 13]); // je +13 -> 38
    b[25..27].copy_from_slice(&[0x3b, 0x05]);
    b[27..31].copy_from_slice(&d3.to_le_bytes());
    b[31..38].copy_from_slice(&[0x0f, 0x95, 0xc0, 0x0f, 0xb6, 0xc0, 0xc3]); // setne al; movzx eax,al; ret
    b[38..41].copy_from_slice(&[0x31, 0xc0, 0xc3]); // xor eax, eax; ret
    Some(b)
}

/// Builds a leaf Win64 x86-64 `TConsoleVariableData<int>::GetValueOnAnyThread` stub (40 bytes, 0 calls).
fn build_cvar_int_any_stub(
    fn_addr: usize,
    init_addr: usize,
    gt_id_addr: usize,
    slate_id_addr: usize,
) -> Option<[u8; 40]> {
    let d1 = i32::try_from(init_addr as isize - (fn_addr + 7) as isize).ok()?;
    let d2 = i32::try_from(gt_id_addr as isize - (fn_addr + 23) as isize).ok()?;
    let d3 = i32::try_from(slate_id_addr as isize - (fn_addr + 31) as isize).ok()?;
    let mut b = [0u8; 40];
    b[0..2].copy_from_slice(&[0x80, 0x3d]);
    b[2..6].copy_from_slice(&d1.to_le_bytes());
    b[6] = 0x00;
    b[7..9].copy_from_slice(&[0x74, 28]); // je +28 -> 37 (.gt)
    b[9..17].copy_from_slice(&[0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]); // mov eax, gs:[0x48]
    b[17..19].copy_from_slice(&[0x3b, 0x05]);
    b[19..23].copy_from_slice(&d2.to_le_bytes());
    b[23..25].copy_from_slice(&[0x74, 12]); // je +12 -> 37 (.gt)
    b[25..27].copy_from_slice(&[0x3b, 0x05]);
    b[27..31].copy_from_slice(&d3.to_le_bytes());
    b[31..33].copy_from_slice(&[0x74, 4]); // je +4 -> 37 (.gt)
    b[33..37].copy_from_slice(&[0x8b, 0x41, 0x04, 0xc3]); // mov eax, [rcx+4]; ret
    b[37..40].copy_from_slice(&[0x8b, 0x01, 0xc3]); // mov eax, [rcx]; ret
    Some(b)
}

pub fn install() {
    if crate::has_switch("-noarkcpufix") || crate::has_switch("-noarkvisfix") {
        crate::log("visfix: disabled by -noarkcpufix/-noarkvisfix");
        return;
    }
    let Some(syms) = crate::symbols() else { return };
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
        let target = (op_new + OFF_FETCH_VIS_SERIAL_FROM_OP_NEW) as *mut u8;
        if unsafe {
            install_trampoline(
                target,
                PROLOGUE_FETCH_VIS_SERIAL,
                hook_fetch_vis_serial as *const () as usize,
                &ORIG_FETCH_VIS_SERIAL,
            )
        }
        .is_some()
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
        if let (Some(_), Some(_)) = (
            unsafe {
                install_trampoline(
                    gc_ctor as *mut u8,
                    PROLOGUE_GROUND_CLUTTER_CTOR,
                    hook_ground_clutter_ctor as *const () as usize,
                    &ORIG_GROUND_CLUTTER_CTOR,
                )
            },
            unsafe {
                install_trampoline(
                    gc_dtor as *mut u8,
                    PROLOGUE_GROUND_CLUTTER_DTOR,
                    hook_ground_clutter_dtor as *const () as usize,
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
                    hook_frustum_cull as *const () as usize,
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
            if let Some(stub) = build_is_in_game_thread_stub(addr, init_a, gt_a, slate_a) {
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
            if let Some(stub) = build_get_shadow_index_stub(addr, init_a, gt_a, slate_a) {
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
            if let Some(stub) = build_cvar_int_any_stub(addr, init_a, gt_a, slate_a) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_intersect_sphere_box(
        planes: &[[f32; 4]],
        origin: [f32; 3],
        radius: f32,
        extent: [f32; 3],
    ) -> bool {
        let ex = extent[0].abs();
        let ey = extent[1].abs();
        let ez = extent[2].abs();
        for p in planes {
            let dot = p[0] * origin[0] + p[1] * origin[1] + p[2] * origin[2] - p[3];
            if radius < dot {
                return false;
            }
            let pushout = p[0].abs() * ex + p[1].abs() * ey + p[2].abs() * ez;
            if pushout < dot {
                return false;
            }
        }
        true
    }

    #[test]
    fn sse2_frustum_matches_scalar_reference() {
        // 6-plane box frustum [-100..100] x [-100..100] x [10..500] padded to 8 planes.
        // UE4 FPlane equation: normal.dot(p) - w <= 0 is inside.
        let planes: [[f32; 4]; 8] = [
            [1.0, 0.0, 0.0, 100.0],    // x <= 100
            [-1.0, 0.0, 0.0, 100.0],   // -x <= 100  (x >= -100)
            [0.0, 1.0, 0.0, 100.0],    // y <= 100
            [0.0, -1.0, 0.0, 100.0],   // -y <= 100
            [0.0, 0.0, 1.0, 500.0],    // z <= 500
            [0.0, 0.0, -1.0, -10.0],   // -z <= -10  (z >= 10)
            [0.70710677, 0.70710677, 0.0, 120.0],
            [-0.70710677, -0.70710677, 0.0, 120.0],
        ];
        let groups = [
            PlaneGroup::from_permuted(
                [planes[0][0], planes[1][0], planes[2][0], planes[3][0]],
                [planes[0][1], planes[1][1], planes[2][1], planes[3][1]],
                [planes[0][2], planes[1][2], planes[2][2], planes[3][2]],
                [planes[0][3], planes[1][3], planes[2][3], planes[3][3]],
            ),
            PlaneGroup::from_permuted(
                [planes[4][0], planes[5][0], planes[6][0], planes[7][0]],
                [planes[4][1], planes[5][1], planes[6][1], planes[7][1]],
                [planes[4][2], planes[5][2], planes[6][2], planes[7][2]],
                [planes[4][3], planes[5][3], planes[6][3], planes[7][3]],
            ),
        ];

        // Deterministic PRNG over 2,000 spheres/boxes (inside, straddling, outside, negative extent).
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_f = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let bits = ((seed >> 32) as u32) as f32 / (u32::MAX as f32);
            bits * 2.0 - 1.0
        };
        let mut inside = 0usize;
        for _ in 0..2000 {
            let origin = [next_f() * 250.0, next_f() * 250.0, next_f() * 400.0 + 200.0];
            let extent = [next_f() * 40.0, next_f() * 40.0, next_f() * 40.0];
            let radius = (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
            let got = unsafe { frustum_intersect_sphere_box_sse2(&groups, origin, radius, extent) };
            let want = scalar_intersect_sphere_box(&planes, origin, radius, extent);
            assert_eq!(got, want, "mismatch for origin={origin:?} r={radius} ext={extent:?}");
            if got {
                inside += 1;
            }
        }
        assert!(inside > 50 && inside < 1950);
        // Empty frustum always passes.
        assert!(unsafe { frustum_intersect_sphere_box_sse2(&[], [1e6, 1e6, 1e6], 1.0, [1.0; 3]) });
    }

    #[test]
    fn active_bit_runs_cover_exact_set_bits_and_skip_zero_words() {
        let mut words = vec![0u32; 32]; // 1,024 primitives
        let set_bits = [0usize, 5, 31, 65, 66, 500, 501, 550, 1020, 1023];
        for &b in &set_bits {
            words[b >> 5] |= 1u32 << (b & 31);
        }

        let mut runs = Vec::new();
        collect_active_bit_runs(&words, 0, 1024, 1, &mut runs);
        // Word 0, 1(gap=1), 2 -> coalesced into one run [0..67);
        // Word 15, 16(gap=1), 17 -> coalesced into [500..551);
        // Word 31 -> [1020..1024).
        assert_eq!(runs, vec![(0, 67), (500, 51), (1020, 4)]);

        // Every set bit must be covered exactly once, and total scanned << 1024.
        let total_scanned: i32 = runs.iter().map(|&(_, c)| c).sum();
        assert_eq!(total_scanned, 122);
        for &b in &set_bits {
            let covered = runs.iter().filter(|&&(s, c)| (b as i32) >= s && (b as i32) < s + c).count();
            assert_eq!(covered, 1, "bit {b} not covered once");
        }

        // Sub-range clipping respects unaligned start/end.
        collect_active_bit_runs(&words, 6, 501, 0, &mut runs);
        assert_eq!(runs, vec![(31, 1), (65, 2), (500, 1)]);

        // All-zero slice returns empty.
        let empty = vec![0u32; 16];
        collect_active_bit_runs(&empty, 0, 512, 1, &mut runs);
        assert!(runs.is_empty());
    }

    #[test]
    fn occlusion_history_rol4_eliminates_foliage_bucket_collisions() {
        let prim_id = 0x1234u32;
        let mask = 2048u32 - 1;
        let mut vanilla_buckets = std::collections::HashSet::new();
        let mut fixed_buckets = std::collections::HashSet::new();
        for custom_idx in 0..128u32 {
            vanilla_buckets.insert(((custom_idx >> 20) ^ prim_id) & mask);
            fixed_buckets.insert((custom_idx.rotate_left(4) ^ prim_id) & mask);
        }
        assert_eq!(vanilla_buckets.len(), 1, "vanilla hashes all 128 sub-prims to 1 bucket");
        assert_eq!(fixed_buckets.len(), 128, "rol 4 spreads all 128 sub-prims to distinct buckets");
    }

    #[test]
    fn teb_leaf_stubs_execute_and_match_win32_thread_id() {
        let mem = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!mem.is_null());
        let init_ptr = unsafe { mem.add(512) };
        let gt_ptr = unsafe { mem.add(516) as *mut u32 };
        let slate_ptr = unsafe { mem.add(520) as *mut u32 };
        let cvar_ptr = unsafe { mem.add(528) as *mut [i32; 2] };

        let fn_is_gt = mem as usize;
        let fn_shadow = unsafe { mem.add(64) as usize };
        let fn_any = unsafe { mem.add(128) as usize };

        let s1 = build_is_in_game_thread_stub(fn_is_gt, init_ptr as usize, gt_ptr as usize, slate_ptr as usize).unwrap();
        let s2 = build_get_shadow_index_stub(fn_shadow, init_ptr as usize, gt_ptr as usize, slate_ptr as usize).unwrap();
        let s3 = build_cvar_int_any_stub(fn_any, init_ptr as usize, gt_ptr as usize, slate_ptr as usize).unwrap();

        unsafe {
            std::ptr::copy_nonoverlapping(s1.as_ptr(), fn_is_gt as *mut u8, s1.len());
            std::ptr::copy_nonoverlapping(s2.as_ptr(), fn_shadow as *mut u8, s2.len());
            std::ptr::copy_nonoverlapping(s3.as_ptr(), fn_any as *mut u8, s3.len());
            *cvar_ptr = [111, 222];
            FlushInstructionCache(GetCurrentProcess(), mem.cast(), 512);
        }

        let is_gt: unsafe extern "C" fn() -> u8 = unsafe { std::mem::transmute(fn_is_gt) };
        let shadow_idx: unsafe extern "C" fn() -> u32 = unsafe { std::mem::transmute(fn_shadow) };
        let any_val: unsafe extern "C" fn(*const [i32; 2]) -> i32 = unsafe { std::mem::transmute(fn_any) };
        let cur_tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };

        // Case 1: uninitialized (init == 0) -> treated as game thread (true, 0, 111).
        unsafe {
            *init_ptr = 0;
            *gt_ptr = 0xDEAD;
            *slate_ptr = 0xBEEF;
            assert_eq!(is_gt(), 1);
            assert_eq!(shadow_idx(), 0);
            assert_eq!(any_val(cvar_ptr), 111);

            // Case 2: initialized, neither gt nor slate matches -> render/worker thread (false, 1, 222).
            *init_ptr = 1;
            assert_eq!(is_gt(), 0);
            assert_eq!(shadow_idx(), 1);
            assert_eq!(any_val(cvar_ptr), 222);

            // Case 3: matches GGameThreadId -> game thread (true, 0, 111).
            *gt_ptr = cur_tid;
            assert_eq!(is_gt(), 1);
            assert_eq!(shadow_idx(), 0);
            assert_eq!(any_val(cvar_ptr), 111);

            // Case 4: matches GSlateLoadingThreadId -> game thread (true, 0, 111).
            *gt_ptr = 0xDEAD;
            *slate_ptr = cur_tid;
            assert_eq!(is_gt(), 1);
            assert_eq!(shadow_idx(), 0);
            assert_eq!(any_val(cvar_ptr), 111);
        }
    }

    #[test]
    fn frustum_cull_rip_detour_relocates_detaches_and_reattaches_without_text_rewrite() {
        // Mirrors PROLOGUE_FRUSTUM_CULL layout:
        //   0..3:  mov r11, rsp            (4c 8b dc)
        //   3..4:  push rbx                (53)
        //   4..8:  sub rsp, 0x70           (48 83 ec 70)
        //   8..15: cmp byte ptr [rip+d], 0 (80 3d <disp32> 00) -> disp_off=10, insn_end=15
        //  15..29: setne al; movzx eax, al; add rsp, 0x70; pop rbx; ret
        let mem = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!mem.is_null());
        let flag_ptr = unsafe { mem.add(128) };
        let disp = (128i32 - 15i32).to_le_bytes();
        let mut code = [0u8; 32];
        code[0..10].copy_from_slice(&PROLOGUE_FRUSTUM_CULL[0..10]);
        code[10..14].copy_from_slice(&disp);
        code[14] = 0x00;
        // setne al (0f 95 c0); movzx eax, al (0f b6 c0); add rsp, 0x70 (48 83 c4 70); pop rbx (5b); ret (c3)
        code[15..27].copy_from_slice(&[0x0f, 0x95, 0xc0, 0x0f, 0xb6, 0xc0, 0x48, 0x83, 0xc4, 0x70, 0x5b, 0xc3]);

        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), mem, code.len());
            *flag_ptr = 1;
            FlushInstructionCache(GetCurrentProcess(), mem.cast(), 256);
        }

        unsafe extern "C" fn v1() -> i32 {
            101
        }
        unsafe extern "C" fn v2() -> i32 {
            202
        }

        let orig_slot = AtomicUsize::new(0);
        let f: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(mem) };
        assert_eq!(unsafe { f() }, 1);

        // First install (boot): patches target once and directs stub to v1.
        unsafe { crate::host::hook_detour_rip(mem as usize, &code[..15], 10, 15, v1 as *const () as usize, &orig_slot) }.unwrap();
        assert_eq!(unsafe { f() }, 101);
        let patched_bytes = unsafe { std::slice::from_raw_parts(mem, 15) }.to_vec();

        // Detach between frames: target .text stays identical, trampoline runs relocated cmp!
        d3d11::hook_registry::detach_all();
        assert_eq!(unsafe { std::slice::from_raw_parts(mem, 15) }, patched_bytes.as_slice());
        assert_eq!(unsafe { f() }, 1);
        unsafe { *flag_ptr = 0 };
        assert_eq!(unsafe { f() }, 0);

        // Hot-swap re-attach (v2): atomic stub flip, target .text still untouched!
        unsafe { crate::host::hook_detour_rip(mem as usize, &code[..15], 10, 15, v2 as *const () as usize, &orig_slot) }.unwrap();
        assert_eq!(unsafe { std::slice::from_raw_parts(mem, 15) }, patched_bytes.as_slice());
        assert_eq!(unsafe { f() }, 202);
    }
}

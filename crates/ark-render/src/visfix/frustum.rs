//! Fused SSE2 parallel FrustumCull replacement and FGroundClutterSceneProxy tracker.
use super::*;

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
pub(super) unsafe extern "C" fn hook_ground_clutter_ctor(this: *mut u8, comp: *mut u8, fl: i32) -> *mut u8 {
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

pub(super) unsafe extern "C" fn hook_ground_clutter_dtor(this: *mut u8) {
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

            vis_mask |= bit;
            local_vis += 1;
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
pub(super) unsafe fn tbitarray_data_mut(bit_array: *mut u8) -> (*mut u32, usize) {
    let num_bits = unsafe { *(bit_array.add(0x18) as *const i32) };
    if num_bits <= 0 {
        return (std::ptr::null_mut(), 0);
    }
    let secondary = unsafe { *(bit_array.add(0x10) as *const *mut u32) };
    let ptr = if secondary.is_null() { bit_array as *mut u32 } else { secondary };
    (ptr, num_bits as usize)
}

pub(super) unsafe extern "C" fn hook_frustum_cull(scene: *const u8, view: *mut u8) -> i32 {
    FRUSTUM_CALLS.fetch_add(1, Ordering::Relaxed);
    if scene.is_null() || view.is_null() {
        return 0;
    }

    let prims_ptr = unsafe { *(scene.add(SCENE_PRIMITIVES_OFF) as *const *const *mut u8) };
    let prims_num = unsafe { *(scene.add(SCENE_PRIMITIVES_OFF + 8) as *const i32) };
    let bounds_ptr = unsafe { *(scene.add(SCENE_PRIMITIVE_BOUNDS_OFF) as *const *const FPrimitiveBounds) };
    let bounds_num = unsafe { *(scene.add(SCENE_PRIMITIVE_BOUNDS_OFF + 8) as *const i32) };
    let (vis_words, vis_bits) = unsafe { tbitarray_data_mut(view.add(VIEW_VIS_MAP_OFF)) };

    if prims_ptr.is_null()
        || bounds_ptr.is_null()
        || vis_words.is_null()
        || prims_num <= 0
        || bounds_num <= 0
    {
        return 0;
    }

    let num_prims = (prims_num as usize).min(bounds_num as usize).min(vis_bits);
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

    // Seed existing FGroundClutterSceneProxy instances once per FScene* after a mid-game hot-swap
    // (when ctor hooks missed already-constructed clutter proxies).
    static SEEDED_SCENE: AtomicUsize = AtomicUsize::new(0);
    let scene_addr = scene as usize;
    if SEEDED_SCENE.load(Ordering::Relaxed) != scene_addr {
        let def_view_dep = DEFAULT_IS_VIEW_DEP.load(Ordering::Relaxed);
        if def_view_dep != 0 {
            let mut found = Vec::new();
            for i in 0..num_prims {
                let info = unsafe { *prims_ptr.add(i) };
                if info.is_null() {
                    continue;
                }
                let proxy = unsafe { *(info.add(PRIM_INFO_PROXY_OFF) as *const *const u8) };
                if proxy.is_null() {
                    continue;
                }
                let vtable = unsafe { *(proxy as *const *const usize) };
                let view_dep_fn = unsafe { *vtable.add(33) };
                if view_dep_fn != def_view_dep {
                    let f: ProxyBoolVirtFn = unsafe { std::mem::transmute(view_dep_fn) };
                    if unsafe { f(proxy) != 0 } {
                        found.push(proxy as usize);
                    }
                }
            }
            if let Ok(mut list) = GROUND_CLUTTER_PROXIES.lock() {
                for addr in found {
                    if !list.contains(&addr) {
                        list.push(addr);
                    }
                }
            }
            SEEDED_SCENE.store(scene_addr, Ordering::Relaxed);
        }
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

}

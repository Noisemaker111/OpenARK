//! Parallel Skeletal Animation & Bone Hierarchy Evaluator.
//!
//! Replaces slow UE `USkeletalMeshComponent::RefreshBoneTransforms` with a cache-friendly
//! Structure-of-Arrays (SoA) TRS hierarchy evaluator, quaternion NLERP/SLERP blending,
//! `[!CanSee] -> Zero Work` visibility-gated LOD with **0-frame instant wake-on-visible**
//! (zero T-pose / stale-pose frames), and a zero-dependency persistent worker pool.

use crate::math::{Mat3x4, Quat, Transform, Vec3};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

/// Blend algorithm for combining two local-space poses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendMode {
    /// Shortest-path hemisphere-aligned normalized linear interpolation.
    Nlerp,
    /// Exact spherical linear interpolation with linear fallback near `dot > 0.9995`.
    Slerp,
}

/// Visibility-driven LOD tier (`[!CanSee] -> Zero Work`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityLod {
    /// Outside frustum / occluded: 0 bone ops, 0 blending, clock still advances in O(1).
    Hidden = 0,
    /// Visible in foreground: evaluate every frame.
    Full = 1,
    /// Visible at mid-distance: evaluate every 2 frames (always evaluates immediately on wake).
    Lod1 = 2,
    /// Visible at far distance: evaluate every 4 frames (always evaluates immediately on wake).
    Lod2 = 3,
}

/// Topologically sorted skeleton hierarchy (`parent[i] < i`, `-1` for root).
#[derive(Clone, Debug)]
pub struct SkeletonDef {
    pub parents: Vec<i16>,
}

impl SkeletonDef {
    /// Construct a validated topologically sorted skeleton hierarchy.
    pub fn new(parents: Vec<i16>) -> Self {
        for (i, &p) in parents.iter().enumerate() {
            assert!(
                p < i as i16 && p >= -1,
                "SkeletonDef must be topologically sorted: bone {i} has invalid parent {p}"
            );
        }
        Self { parents }
    }

    #[inline(always)]
    pub fn bone_count(&self) -> usize {
        self.parents.len()
    }

    /// Generate a realistic branching ARK dino-like skeleton (pelvis -> spine -> neck/head/jaw,
    /// tail chain, and 4 limb chains) of `bone_count` bones.
    pub fn dino_hierarchy(bone_count: usize) -> Self {
        assert!(bone_count >= 1);
        let mut parents = Vec::with_capacity(bone_count);
        parents.push(-1); // 0: root / pelvis
        if bone_count == 1 {
            return Self::new(parents);
        }

        // Branching structure mimicking a ~60-bone Rex/Giga rig:
        // Spine: 1..=8 (chained from 0)
        // Neck/Head/Jaw: 9..=16 (attached to spine tip)
        // Tail: 17..=28 (attached to pelvis 0)
        // 4 Limbs: remaining bones distributed across pelvis (hind) and chest (fore)
        let spine_end = (bone_count - 1).min(8);
        for i in 1..=spine_end {
            parents.push((i - 1) as i16);
        }
        let chest = spine_end as i16;

        let head_start = parents.len();
        let head_end = (head_start + 8).min(bone_count);
        for i in head_start..head_end {
            parents.push(if i == head_start { chest } else { (i - 1) as i16 });
        }

        let tail_start = parents.len();
        let tail_end = (tail_start + 12).min(bone_count);
        for i in tail_start..tail_end {
            parents.push(if i == tail_start { 0 } else { (i - 1) as i16 });
        }

        // Distribute remaining bones into 4 limb chains
        let rem = bone_count - parents.len();
        let per_limb = (rem + 3) / 4;
        for limb in 0..4 {
            let anchor = if limb < 2 { 0 } else { chest };
            for step in 0..per_limb {
                if parents.len() >= bone_count {
                    break;
                }
                let idx = parents.len();
                parents.push(if step == 0 { anchor } else { (idx - 1) as i16 });
            }
        }
        Self::new(parents)
    }
}

/// Structure-of-Arrays (SoA) pose storage for cache-friendly SIMD bone blending & FK.
#[derive(Clone, Debug)]
pub struct SoaPose {
    pub tx: Vec<f32>,
    pub ty: Vec<f32>,
    pub tz: Vec<f32>,
    pub qx: Vec<f32>,
    pub qy: Vec<f32>,
    pub qz: Vec<f32>,
    pub qw: Vec<f32>,
    pub sx: Vec<f32>,
    pub sy: Vec<f32>,
    pub sz: Vec<f32>,
}

impl SoaPose {
    /// Create an identity pose with `bone_count` bones.
    pub fn identity(bone_count: usize) -> Self {
        Self {
            tx: vec![0.0; bone_count],
            ty: vec![0.0; bone_count],
            tz: vec![0.0; bone_count],
            qx: vec![0.0; bone_count],
            qy: vec![0.0; bone_count],
            qz: vec![0.0; bone_count],
            qw: vec![1.0; bone_count],
            sx: vec![1.0; bone_count],
            sy: vec![1.0; bone_count],
            sz: vec![1.0; bone_count],
        }
    }

    /// Convert AoS `&[Transform]` into SoA layout.
    pub fn from_transforms(transforms: &[Transform]) -> Self {
        let n = transforms.len();
        let mut pose = Self {
            tx: Vec::with_capacity(n),
            ty: Vec::with_capacity(n),
            tz: Vec::with_capacity(n),
            qx: Vec::with_capacity(n),
            qy: Vec::with_capacity(n),
            qz: Vec::with_capacity(n),
            qw: Vec::with_capacity(n),
            sx: Vec::with_capacity(n),
            sy: Vec::with_capacity(n),
            sz: Vec::with_capacity(n),
        };
        for t in transforms {
            pose.tx.push(t.translation.x);
            pose.ty.push(t.translation.y);
            pose.tz.push(t.translation.z);
            pose.qx.push(t.rotation.x);
            pose.qy.push(t.rotation.y);
            pose.qz.push(t.rotation.z);
            pose.qw.push(t.rotation.w);
            pose.sx.push(t.scale.x);
            pose.sy.push(t.scale.y);
            pose.sz.push(t.scale.z);
        }
        pose
    }

    /// Convert SoA pose back to AoS `Vec<Transform>`.
    pub fn to_transforms(&self) -> Vec<Transform> {
        let n = self.len();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(Transform {
                translation: Vec3::new(self.tx[i], self.ty[i], self.tz[i]),
                rotation: Quat::new(self.qx[i], self.qy[i], self.qz[i], self.qw[i]),
                scale: Vec3::new(self.sx[i], self.sy[i], self.sz[i]),
            });
        }
        out
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.tx.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.tx.is_empty()
    }
}

/// Shortest-path hemisphere-aligned NLERP pose blend (`out = lerp(a, b, alpha)`).
#[inline]
pub fn blend_poses_nlerp(a: &SoaPose, b: &SoaPose, alpha: f32, out: &mut SoaPose) {
    let n = a.len();
    debug_assert_eq!(n, b.len());
    debug_assert_eq!(n, out.len());
    let inv_a = 1.0 - alpha;

    // Linear blends for translation & scale (exact endpoint preservation + matches Vec3::lerp)
    for i in 0..n {
        out.tx[i] = a.tx[i] + (b.tx[i] - a.tx[i]) * alpha;
        out.ty[i] = a.ty[i] + (b.ty[i] - a.ty[i]) * alpha;
        out.tz[i] = a.tz[i] + (b.tz[i] - a.tz[i]) * alpha;
        out.sx[i] = a.sx[i] + (b.sx[i] - a.sx[i]) * alpha;
        out.sy[i] = a.sy[i] + (b.sy[i] - a.sy[i]) * alpha;
        out.sz[i] = a.sz[i] + (b.sz[i] - a.sz[i]) * alpha;
    }

    // Hemisphere-aligned NLERP for rotations
    for i in 0..n {
        let ax = a.qx[i];
        let ay = a.qy[i];
        let az = a.qz[i];
        let aw = a.qw[i];
        let bx = b.qx[i];
        let by = b.qy[i];
        let bz = b.qz[i];
        let bw = b.qw[i];

        let dot = ax * bx + ay * by + az * bz + aw * bw;
        let s = if dot < 0.0 { -alpha } else { alpha };

        let rx = ax * inv_a + bx * s;
        let ry = ay * inv_a + by * s;
        let rz = az * inv_a + bz * s;
        let rw = aw * inv_a + bw * s;
        let len_sq = rx * rx + ry * ry + rz * rz + rw * rw;
        if len_sq > 1e-20 {
            let inv_len = len_sq.sqrt().recip();
            out.qx[i] = rx * inv_len;
            out.qy[i] = ry * inv_len;
            out.qz[i] = rz * inv_len;
            out.qw[i] = rw * inv_len;
        } else {
            out.qx[i] = 0.0;
            out.qy[i] = 0.0;
            out.qz[i] = 0.0;
            out.qw[i] = 1.0;
        }
    }
}

/// Shortest-path spherical linear interpolation pose blend.
#[inline]
pub fn blend_poses_slerp(a: &SoaPose, b: &SoaPose, alpha: f32, out: &mut SoaPose) {
    let n = a.len();
    debug_assert_eq!(n, b.len());
    debug_assert_eq!(n, out.len());

    for i in 0..n {
        out.tx[i] = a.tx[i] + (b.tx[i] - a.tx[i]) * alpha;
        out.ty[i] = a.ty[i] + (b.ty[i] - a.ty[i]) * alpha;
        out.tz[i] = a.tz[i] + (b.tz[i] - a.tz[i]) * alpha;
        out.sx[i] = a.sx[i] + (b.sx[i] - a.sx[i]) * alpha;
        out.sy[i] = a.sy[i] + (b.sy[i] - a.sy[i]) * alpha;
        out.sz[i] = a.sz[i] + (b.sz[i] - a.sz[i]) * alpha;
    }

    for i in 0..n {
        let qa = Quat::new(a.qx[i], a.qy[i], a.qz[i], a.qw[i]);
        let qb = Quat::new(b.qx[i], b.qy[i], b.qz[i], b.qw[i]);
        let q = qa.slerp(qb, alpha);
        out.qx[i] = q.x;
        out.qy[i] = q.y;
        out.qz[i] = q.z;
        out.qw[i] = q.w;
    }
}

/// Evaluate local SoA TRS hierarchy into world-space 3x4 affine skinning matrices.
///
/// Zero heap allocations: uses caller-owned `world_scratch` (L1-resident for <= 256 bones)
/// and writes directly into `out_mats`. Matches UE `FTransform::Multiply` + matrix conversion.
#[inline]
pub fn evaluate_skeleton_soa(
    skel: &SkeletonDef,
    local: &SoaPose,
    world_scratch: &mut SoaPose,
    out_mats: &mut [Mat3x4],
) {
    let n = skel.parents.len();
    debug_assert_eq!(local.len(), n);
    debug_assert_eq!(world_scratch.len(), n);
    debug_assert_eq!(out_mats.len(), n);

    let parents = skel.parents.as_slice();
    let ltx = local.tx.as_slice();
    let lty = local.ty.as_slice();
    let ltz = local.tz.as_slice();
    let lqx = local.qx.as_slice();
    let lqy = local.qy.as_slice();
    let lqz = local.qz.as_slice();
    let lqw = local.qw.as_slice();
    let lsx = local.sx.as_slice();
    let lsy = local.sy.as_slice();
    let lsz = local.sz.as_slice();

    let wtx = world_scratch.tx.as_mut_slice();
    let wty = world_scratch.ty.as_mut_slice();
    let wtz = world_scratch.tz.as_mut_slice();
    let wqx = world_scratch.qx.as_mut_slice();
    let wqy = world_scratch.qy.as_mut_slice();
    let wqz = world_scratch.qz.as_mut_slice();
    let wqw = world_scratch.qw.as_mut_slice();
    let wsx = world_scratch.sx.as_mut_slice();
    let wsy = world_scratch.sy.as_mut_slice();
    let wsz = world_scratch.sz.as_mut_slice();

    for i in 0..n {
        let p = parents[i];
        let (tx, ty, tz, qx, qy, qz, qw, sx, sy, sz) = if p < 0 {
            (
                ltx[i], lty[i], ltz[i], lqx[i], lqy[i], lqz[i], lqw[i], lsx[i], lsy[i], lsz[i],
            )
        } else {
            let pi = p as usize;
            let ptx = wtx[pi];
            let pty = wty[pi];
            let ptz = wtz[pi];
            let pqx = wqx[pi];
            let pqy = wqy[pi];
            let pqz = wqz[pi];
            let pqw = wqw[pi];
            let psx = wsx[pi];
            let psy = wsy[pi];
            let psz = wsz[pi];

            // Scale child translation by parent scale
            let vx = psx * ltx[i];
            let vy = psy * lty[i];
            let vz = psz * ltz[i];

            // Rotate scaled translation by parent quaternion (sum local offset before adding world root for precision)
            let rtx = 2.0 * (pqy * vz - pqz * vy);
            let rty = 2.0 * (pqz * vx - pqx * vz);
            let rtz = 2.0 * (pqx * vy - pqy * vx);
            let tx = ptx + (vx + pqw * rtx + (pqy * rtz - pqz * rty));
            let ty = pty + (vy + pqw * rty + (pqz * rtx - pqx * rtz));
            let tz = ptz + (vz + pqw * rtz + (pqx * rty - pqy * rtx));

            // Hamilton product pq * lq
            let cx = lqx[i];
            let cy = lqy[i];
            let cz = lqz[i];
            let cw = lqw[i];
            let qx = pqw * cx + pqx * cw + pqy * cz - pqz * cy;
            let qy = pqw * cy - pqx * cz + pqy * cw + pqz * cx;
            let qz = pqw * cz + pqx * cy - pqy * cx + pqz * cw;
            let qw = pqw * cw - pqx * cx - pqy * cy - pqz * cz;

            // Component-wise scale product
            let sx = psx * lsx[i];
            let sy = psy * lsy[i];
            let sz = psz * lsz[i];

            (tx, ty, tz, qx, qy, qz, qw, sx, sy, sz)
        };

        wtx[i] = tx;
        wty[i] = ty;
        wtz[i] = tz;
        wqx[i] = qx;
        wqy[i] = qy;
        wqz[i] = qz;
        wqw[i] = qw;
        wsx[i] = sx;
        wsy[i] = sy;
        wsz[i] = sz;

        // Fused world TRS -> 3x4 affine matrix while values remain in registers
        let x2 = qx + qx;
        let y2 = qy + qy;
        let z2 = qz + qz;
        let xx = qx * x2;
        let xy = qx * y2;
        let xz = qx * z2;
        let yy = qy * y2;
        let yz = qy * z2;
        let zz = qz * z2;
        let wx = qw * x2;
        let wy = qw * y2;
        let wz = qw * z2;

        out_mats[i] = Mat3x4 {
            rows: [
                [(1.0 - (yy + zz)) * sx, (xy - wz) * sy, (xz + wy) * sz, tx],
                [(xy + wz) * sx, (1.0 - (xx + zz)) * sy, (yz - wx) * sz, ty],
                [(xz - wy) * sx, (yz + wx) * sy, (1.0 - (xx + yy)) * sz, tz],
            ],
        };
    }
}

/// Per-dino/character animated skeletal instance with `[!CanSee]` gating and 0-frame wake.
#[derive(Clone, Debug)]
pub struct AnimInstance {
    pub entity_id: u32,
    pub visibility: VisibilityLod,
    pub was_visible: bool,
    pub anim_time: f32,
    pub clip_duration: f32,
    pub blend_mode: BlendMode,
    pub last_eval_frame: u64,
    pub evaluated_this_frame: bool,
    pub woke_this_frame: bool,
    pub pose_a: SoaPose,
    pub pose_b: SoaPose,
    pub blended: SoaPose,
    pub world_scratch: SoaPose,
    pub world_matrices: Vec<Mat3x4>,
}

impl AnimInstance {
    pub fn new(
        entity_id: u32,
        bone_count: usize,
        pose_a: SoaPose,
        pose_b: SoaPose,
        blend_mode: BlendMode,
        visibility: VisibilityLod,
    ) -> Self {
        assert_eq!(pose_a.len(), bone_count);
        assert_eq!(pose_b.len(), bone_count);
        Self {
            entity_id,
            visibility,
            was_visible: false,
            anim_time: 0.0,
            clip_duration: 1.0,
            blend_mode,
            last_eval_frame: u64::MAX,
            evaluated_this_frame: false,
            woke_this_frame: false,
            pose_a,
            pose_b,
            blended: SoaPose::identity(bone_count),
            world_scratch: SoaPose::identity(bone_count),
            world_matrices: vec![Mat3x4::IDENTITY; bone_count],
        }
    }

    /// Compute ping-pong blend alpha `[0, 1]` purely from `anim_time` and `clip_duration`.
    /// Deterministic at any timestamp so waking from hidden produces the exact frame pose
    /// with 0 T-pose or stale frames.
    #[inline(always)]
    pub fn current_alpha(&self) -> f32 {
        let cycle = (self.anim_time / self.clip_duration).rem_euclid(2.0);
        if cycle <= 1.0 {
            cycle
        } else {
            2.0 - cycle
        }
    }

    /// Step one frame for this dino instance.
    ///
    /// - If `Hidden`: advances `anim_time` only (`0` bone ops, `0` matrix writes).
    /// - If transitioning `Hidden -> Visible*`: evaluates immediately on this exact frame
    ///   (0-frame instant wake, bypassing LOD frame-skip).
    /// - Otherwise respects `VisibilityLod` cadence.
    #[inline]
    pub fn evaluate_frame(&mut self, skel: &SkeletonDef, frame_index: u64, dt: f32) -> bool {
        self.anim_time += dt;
        self.woke_this_frame = false;

        if self.visibility == VisibilityLod::Hidden {
            self.was_visible = false;
            self.evaluated_this_frame = false;
            return false;
        }

        let waking = !self.was_visible;
        self.was_visible = true;

        let should_eval = if waking {
            self.woke_this_frame = true;
            true
        } else {
            match self.visibility {
                VisibilityLod::Hidden => false,
                VisibilityLod::Full => true,
                VisibilityLod::Lod1 => ((frame_index.wrapping_add(self.entity_id as u64)) & 1) == 0,
                VisibilityLod::Lod2 => ((frame_index.wrapping_add(self.entity_id as u64)) & 3) == 0,
            }
        };

        if !should_eval {
            self.evaluated_this_frame = false;
            return false;
        }

        let alpha = self.current_alpha();
        match self.blend_mode {
            BlendMode::Nlerp => blend_poses_nlerp(&self.pose_a, &self.pose_b, alpha, &mut self.blended),
            BlendMode::Slerp => blend_poses_slerp(&self.pose_a, &self.pose_b, alpha, &mut self.blended),
        }
        evaluate_skeleton_soa(skel, &self.blended, &mut self.world_scratch, &mut self.world_matrices);
        self.last_eval_frame = frame_index;
        self.evaluated_this_frame = true;
        true
    }
}

/// Statistics returned by a single animation frame pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnimFrameStats {
    pub total_instances: usize,
    pub evaluated_instances: usize,
    pub skipped_hidden: usize,
    pub skipped_lod: usize,
    pub woke_instant: usize,
    pub evaluated_bones: usize,
}

/// Evaluate all animation instances serially on the calling thread.
pub fn evaluate_batch_serial(
    skel: &SkeletonDef,
    instances: &mut [AnimInstance],
    frame_index: u64,
    dt: f32,
) -> AnimFrameStats {
    let mut stats = AnimFrameStats {
        total_instances: instances.len(),
        ..Default::default()
    };
    let bones = skel.bone_count();
    for inst in instances.iter_mut() {
        if inst.evaluate_frame(skel, frame_index, dt) {
            stats.evaluated_instances += 1;
            stats.evaluated_bones += bones;
            if inst.woke_this_frame {
                stats.woke_instant += 1;
            }
        } else if inst.visibility == VisibilityLod::Hidden {
            stats.skipped_hidden += 1;
        } else {
            stats.skipped_lod += 1;
        }
    }
    stats
}

// ---------------------------------------------------------------------------
// Zero-dependency persistent worker pool for parallel animation evaluation
// ---------------------------------------------------------------------------

struct JobDispatch {
    generation: usize,
    shutdown: bool,
    /// Type-erased function pointer `fn(*const (), usize)` invoked per item index.
    run_item: Option<unsafe fn(*const (), usize)>,
    ctx_ptr: usize,
    item_count: usize,
    chunk_size: usize,
}

struct PoolShared {
    job: Mutex<JobDispatch>,
    wake_workers: Condvar,
    next_index: AtomicUsize,
    finished_workers: AtomicUsize,
    done_lock: Mutex<()>,
    wake_main: Condvar,
    worker_count: usize,
    active: AtomicBool,
}

/// Zero-dependency persistent worker pool with atomic dynamic chunk stealing.
/// Spawns background threads once and reuses them every frame with zero heap allocations.
pub struct AnimWorkerPool {
    shared: Arc<PoolShared>,
    handles: Vec<JoinHandle<()>>,
}

impl AnimWorkerPool {
    /// Spawn a pool with `total_threads` total concurrency (including calling thread).
    /// Passing `0` auto-detects `available_parallelism`.
    pub fn new(total_threads: usize) -> Self {
        let total = if total_threads == 0 {
            thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
        } else {
            total_threads
        };
        let worker_count = total.saturating_sub(1);
        let shared = Arc::new(PoolShared {
            job: Mutex::new(JobDispatch {
                generation: 0,
                shutdown: false,
                run_item: None,
                ctx_ptr: 0,
                item_count: 0,
                chunk_size: 16,
            }),
            wake_workers: Condvar::new(),
            next_index: AtomicUsize::new(0),
            finished_workers: AtomicUsize::new(0),
            done_lock: Mutex::new(()),
            wake_main: Condvar::new(),
            worker_count,
            active: AtomicBool::new(false),
        });

        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let s = Arc::clone(&shared);
            handles.push(thread::spawn(move || worker_loop(&s)));
        }

        Self { shared, handles }
    }

    #[inline]
    pub fn thread_count(&self) -> usize {
        self.shared.worker_count + 1
    }

    /// Run `f(index, &mut slice[index])` across all threads in parallel, waiting until
    /// every item completes before returning.
    pub fn parallel_for_mut<T, F>(&self, slice: &mut [T], chunk_size: usize, f: F)
    where
        T: Send,
        F: Fn(usize, &mut T) + Sync,
    {
        let n = slice.len();
        if n == 0 {
            return;
        }
        if self.shared.worker_count == 0 || n <= chunk_size {
            for (i, item) in slice.iter_mut().enumerate() {
                f(i, item);
            }
            return;
        }

        struct Ctx<T, F> {
            base: *mut T,
            f: F,
        }

        unsafe fn trampoline<T, F: Fn(usize, &mut T)>(ctx: *const (), idx: usize) {
            let ctx = &*(ctx as *const Ctx<T, F>);
            // SAFETY: Each `idx` in `0..n` is claimed by at most one thread via `next_index.fetch_add`.
            let item = &mut *ctx.base.add(idx);
            (ctx.f)(idx, item);
        }

        let ctx = Ctx {
            base: slice.as_mut_ptr(),
            f,
        };
        let chunk = chunk_size.max(1);

        self.shared.next_index.store(0, Ordering::Relaxed);
        self.shared.finished_workers.store(0, Ordering::Relaxed);
        self.shared.active.store(true, Ordering::Release);

        {
            let mut job = self.shared.job.lock().unwrap();
            job.run_item = Some(trampoline::<T, F>);
            job.ctx_ptr = (&ctx as *const Ctx<T, F>) as usize;
            job.item_count = n;
            job.chunk_size = chunk;
            job.generation = job.generation.wrapping_add(1);
        }
        self.shared.wake_workers.notify_all();

        // Calling thread participates as worker 0
        run_stolen_chunks(
            &self.shared.next_index,
            n,
            chunk,
            trampoline::<T, F>,
            (&ctx as *const Ctx<T, F>) as *const (),
        );

        // Wait for all background workers to finish before `ctx` and `slice` leave scope
        let target = self.shared.worker_count;
        let mut spins = 0u32;
        while self.shared.finished_workers.load(Ordering::Acquire) < target {
            if spins < 256 {
                spins += 1;
                std::hint::spin_loop();
            } else {
                let mut guard = self.shared.done_lock.lock().unwrap();
                while self.shared.finished_workers.load(Ordering::Acquire) < target {
                    guard = self.shared.wake_main.wait(guard).unwrap();
                }
                drop(guard);
            }
        }
        self.shared.active.store(false, Ordering::Release);
    }
}

impl Drop for AnimWorkerPool {
    fn drop(&mut self) {
        {
            let mut job = self.shared.job.lock().unwrap();
            job.shutdown = true;
            job.generation = job.generation.wrapping_add(1);
        }
        self.shared.wake_workers.notify_all();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[inline]
fn run_stolen_chunks(
    next_index: &AtomicUsize,
    item_count: usize,
    chunk_size: usize,
    run_item: unsafe fn(*const (), usize),
    ctx_ptr: *const (),
) {
    loop {
        let start = next_index.fetch_add(chunk_size, Ordering::Relaxed);
        if start >= item_count {
            break;
        }
        let end = (start + chunk_size).min(item_count);
        for idx in start..end {
            // SAFETY: Disjoint index range `[start, end)` owned exclusively by this worker.
            unsafe { run_item(ctx_ptr, idx) };
        }
    }
}

fn worker_loop(shared: &PoolShared) {
    let mut seen_gen = 0usize;
    loop {
        let (run_item, ctx_ptr, item_count, chunk_size) = {
            let mut job = shared.job.lock().unwrap();
            while job.generation == seen_gen {
                job = shared.wake_workers.wait(job).unwrap();
            }
            if job.shutdown {
                return;
            }
            seen_gen = job.generation;
            (
                job.run_item.unwrap(),
                job.ctx_ptr as *const (),
                job.item_count,
                job.chunk_size,
            )
        };

        run_stolen_chunks(&shared.next_index, item_count, chunk_size, run_item, ctx_ptr);

        let done = shared.finished_workers.fetch_add(1, Ordering::AcqRel) + 1;
        if done == shared.worker_count {
            let _guard = shared.done_lock.lock().unwrap();
            shared.wake_main.notify_one();
        }
    }
}

/// Evaluate all animation instances in parallel using `pool`.
pub fn evaluate_batch_parallel(
    pool: &AnimWorkerPool,
    skel: &SkeletonDef,
    instances: &mut [AnimInstance],
    frame_index: u64,
    dt: f32,
) -> AnimFrameStats {
    let chunk = (instances.len() / (pool.thread_count() * 4)).clamp(8, 32);
    pool.parallel_for_mut(instances, chunk, |_idx, inst| {
        inst.evaluate_frame(skel, frame_index, dt);
    });

    let mut stats = AnimFrameStats {
        total_instances: instances.len(),
        ..Default::default()
    };
    let bones = skel.bone_count();
    for inst in instances.iter() {
        if inst.evaluated_this_frame {
            stats.evaluated_instances += 1;
            stats.evaluated_bones += bones;
            if inst.woke_this_frame {
                stats.woke_instant += 1;
            }
        } else if inst.visibility == VisibilityLod::Hidden {
            stats.skipped_hidden += 1;
        } else {
            stats.skipped_lod += 1;
        }
    }
    stats
}

/// Naive scalar AoS reference evaluator used as differential parity oracle.
pub fn reference_evaluate_scalar(
    skel: &SkeletonDef,
    pose_a: &[Transform],
    pose_b: &[Transform],
    alpha: f32,
    mode: BlendMode,
) -> Vec<Mat3x4> {
    let n = skel.bone_count();
    let mut world = vec![Transform::IDENTITY; n];
    let mut mats = vec![Mat3x4::IDENTITY; n];

    for i in 0..n {
        let a = pose_a[i];
        let b = pose_b[i];
        let local = Transform {
            translation: a.translation.lerp(b.translation, alpha),
            rotation: match mode {
                BlendMode::Nlerp => a.rotation.nlerp(b.rotation, alpha),
                BlendMode::Slerp => a.rotation.slerp(b.rotation, alpha),
            },
            scale: a.scale.lerp(b.scale, alpha),
        };
        let p = skel.parents[i];
        world[i] = if p < 0 {
            local
        } else {
            Transform::compose(world[p as usize], local)
        };
        mats[i] = world[i].to_mat3x4();
    }
    mats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::FastRng;
    use std::time::Instant;

    fn random_pose(rng: &mut FastRng, bone_count: usize) -> Vec<Transform> {
        let mut out = Vec::with_capacity(bone_count);
        for i in 0..bone_count {
            let t = if i == 0 {
                Vec3::new(
                    rng.range_f32(-500.0, 500.0),
                    rng.range_f32(-500.0, 500.0),
                    rng.range_f32(0.0, 200.0),
                )
            } else {
                Vec3::new(
                    rng.range_f32(-40.0, 40.0),
                    rng.range_f32(-40.0, 40.0),
                    rng.range_f32(-40.0, 40.0),
                )
            };
            let q = rng.unit_quat();
            let s = Vec3::new(
                rng.range_f32(0.85, 1.15),
                rng.range_f32(0.85, 1.15),
                rng.range_f32(0.85, 1.15),
            );
            out.push(Transform {
                translation: t,
                rotation: q,
                scale: s,
            });
        }
        out
    }

    #[test]
    fn anim_differential_parity_nlerp_and_slerp_60k_bones() {
        let skel = SkeletonDef::dino_hierarchy(60);
        let mut rng = FastRng::new(0xA11CE_0001);
        let mut max_err_nlerp = 0.0f32;
        let mut max_err_slerp = 0.0f32;

        // Check across 1,000 dinos x 60 bones = 60,000 bones
        for dino in 0..1000u32 {
            let pa = random_pose(&mut rng, 60);
            let pb = random_pose(&mut rng, 60);
            let alpha = rng.next_f32();

            for mode in [BlendMode::Nlerp, BlendMode::Slerp] {
                let expected = reference_evaluate_scalar(&skel, &pa, &pb, alpha, mode);

                let soa_a = SoaPose::from_transforms(&pa);
                let soa_b = SoaPose::from_transforms(&pb);
                let mut blended = SoaPose::identity(60);
                let mut scratch = SoaPose::identity(60);
                let mut actual = vec![Mat3x4::IDENTITY; 60];

                match mode {
                    BlendMode::Nlerp => blend_poses_nlerp(&soa_a, &soa_b, alpha, &mut blended),
                    BlendMode::Slerp => blend_poses_slerp(&soa_a, &soa_b, alpha, &mut blended),
                }
                evaluate_skeleton_soa(&skel, &blended, &mut scratch, &mut actual);

                for b in 0..60 {
                    let err = actual[b].max_abs_diff(&expected[b]);
                    match mode {
                        BlendMode::Nlerp => max_err_nlerp = max_err_nlerp.max(err),
                        BlendMode::Slerp => max_err_slerp = max_err_slerp.max(err),
                    }
                    assert!(
                        err < 1e-5,
                        "dino {dino} bone {b} mode {mode:?} matrix error {err} >= 1e-5"
                    );
                }
            }
        }
        eprintln!(
            "[PARITY anim] 60,000 bones vs scalar oracle: max_err_nlerp={:.2e} | max_err_slerp={:.2e}",
            max_err_nlerp, max_err_slerp
        );
        assert!(max_err_nlerp < 1e-5, "max_err_nlerp = {max_err_nlerp}");
        assert!(max_err_slerp < 1e-5, "max_err_slerp = {max_err_slerp}");
    }

    #[test]
    fn anim_visibility_zero_work_and_zero_frame_instant_wake() {
        let skel = SkeletonDef::dino_hierarchy(60);
        let mut rng = FastRng::new(0xBEEF_5512);
        let pa = random_pose(&mut rng, 60);
        let pb = random_pose(&mut rng, 60);

        let mut visible_ref = AnimInstance::new(
            1,
            60,
            SoaPose::from_transforms(&pa),
            SoaPose::from_transforms(&pb),
            BlendMode::Nlerp,
            VisibilityLod::Full,
        );
        // Starts hidden (unseen behind a mountain/cave wall)
        let mut waking_dino = AnimInstance::new(
            2,
            60,
            SoaPose::from_transforms(&pa),
            SoaPose::from_transforms(&pb),
            BlendMode::Nlerp,
            VisibilityLod::Hidden,
        );

        let dt = 1.0 / 60.0;
        // 120 frames hidden: 0 bone evaluations, matrices stay untouched
        for frame in 0..120u64 {
            assert!(visible_ref.evaluate_frame(&skel, frame, dt));
            assert!(!waking_dino.evaluate_frame(&skel, frame, dt));
            assert!(!waking_dino.evaluated_this_frame);
            assert_eq!(waking_dino.last_eval_frame, u64::MAX);
        }

        // Frame 120: dino suddenly enters frustum even at Lod2 (normally 1-in-4 frames)
        // Must wake IMMEDIATELY on frame 120 with 0 T-pose frames and exact match to reference!
        waking_dino.visibility = VisibilityLod::Lod2;
        assert!(visible_ref.evaluate_frame(&skel, 120, dt));
        assert!(waking_dino.evaluate_frame(&skel, 120, dt));
        assert!(waking_dino.woke_this_frame);
        assert!(waking_dino.evaluated_this_frame);
        assert_eq!(waking_dino.last_eval_frame, 120);

        for b in 0..60 {
            let err = waking_dino.world_matrices[b].max_abs_diff(&visible_ref.world_matrices[b]);
            assert!(
                err < 1e-5,
                "wake bone {b} mismatch: {err} (T-pose / stale pose regression!)"
            );
        }
    }

    #[test]
    fn anim_bench_1000_dinos_60_bones_serial_vs_parallel() {
        let skel = SkeletonDef::dino_hierarchy(60);
        let mut rng = FastRng::new(0xCAFE_6000);
        let mut instances_serial = Vec::with_capacity(1000);
        for i in 0..1000u32 {
            let pa = SoaPose::from_transforms(&random_pose(&mut rng, 60));
            let pb = SoaPose::from_transforms(&random_pose(&mut rng, 60));
            let mut inst = AnimInstance::new(i, 60, pa, pb, BlendMode::Nlerp, VisibilityLod::Full);
            inst.anim_time = rng.range_f32(0.0, 2.0);
            instances_serial.push(inst);
        }
        let mut instances_parallel = instances_serial.clone();
        let mut instances_90pct_hidden = instances_serial.clone();
        for (idx, inst) in instances_90pct_hidden.iter_mut().enumerate() {
            if idx % 10 != 0 {
                inst.visibility = VisibilityLod::Hidden;
            }
        }

        let pool = AnimWorkerPool::new(0);
        let dt = 1.0 / 60.0;

        // Warmup
        for f in 0..5u64 {
            evaluate_batch_serial(&skel, &mut instances_serial, f, dt);
            evaluate_batch_parallel(&pool, &skel, &mut instances_parallel, f, dt);
        }

        let iters = 200u64;
        let t0 = Instant::now();
        let mut stats_s = AnimFrameStats::default();
        for f in 5..(5 + iters) {
            stats_s = evaluate_batch_serial(&skel, &mut instances_serial, f, dt);
        }
        let serial_total = t0.elapsed();

        let t1 = Instant::now();
        let mut stats_p = AnimFrameStats::default();
        for f in 5..(5 + iters) {
            stats_p = evaluate_batch_parallel(&pool, &skel, &mut instances_parallel, f, dt);
        }
        let parallel_total = t1.elapsed();

        // Prove exact serial == parallel parity across all 60,000 bones
        assert_eq!(stats_s.evaluated_bones, 60_000);
        assert_eq!(stats_p.evaluated_bones, 60_000);
        for i in 0..1000 {
            for b in 0..60 {
                let err = instances_serial[i].world_matrices[b].max_abs_diff(&instances_parallel[i].world_matrices[b]);
                assert!(err == 0.0, "serial vs parallel mismatch on dino {i} bone {b}: {err}");
            }
        }

        // Benchmark 90% [!CanSee] hidden (100 visible, 900 hidden)
        let t2 = Instant::now();
        let mut stats_h = AnimFrameStats::default();
        for f in 0..iters {
            stats_h = evaluate_batch_serial(&skel, &mut instances_90pct_hidden, f, dt);
        }
        let hidden_total = t2.elapsed();
        assert_eq!(stats_h.skipped_hidden, 900);
        assert_eq!(stats_h.evaluated_instances, 100);

        let serial_ms = serial_total.as_secs_f64() * 1000.0 / iters as f64;
        let parallel_ms = parallel_total.as_secs_f64() * 1000.0 / iters as f64;
        let hidden_ms = hidden_total.as_secs_f64() * 1000.0 / iters as f64;
        eprintln!(
            "[BENCH anim] 1000 dinos x 60 bones (60k bones): serial={:.3} ms ({:.1} ns/bone, {:.0} ns/dino) | parallel({}T)={:.3} ms ({:.1} ns/bone, {:.0} ns/dino) | 90% hidden={:.3} ms",
            serial_ms,
            serial_ms * 1e6 / 60_000.0,
            serial_ms * 1e6 / 1_000.0,
            pool.thread_count(),
            parallel_ms,
            parallel_ms * 1e6 / 60_000.0,
            parallel_ms * 1e6 / 1_000.0,
            hidden_ms,
        );
    }
}

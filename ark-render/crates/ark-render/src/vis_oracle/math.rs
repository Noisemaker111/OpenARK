//! Shared SSE2 4-plane frustum intersection math used by `visfix` (render thread culling) and the
//! `vis_oracle` camera snapshot (streaming prefetch ranking).

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

pub const MAX_CAMERA_PLANE_GROUPS: usize = 8; // up to 32 frustum planes inline

/// 4 frustum planes packed SOA (`px, py, pz, pw`) with precomputed `|px|, |py|, |pz|`.
/// Matches UE4's `FConvexVolume::PermutedPlanes` (4 `FPlane`s = 64 bytes per group).
#[derive(Clone, Copy, Debug)]
pub struct PlaneGroup {
    pub px: [f32; 4],
    pub py: [f32; 4],
    pub pz: [f32; 4],
    pub pw: [f32; 4],
    pub abs_px: [f32; 4],
    pub abs_py: [f32; 4],
    pub abs_pz: [f32; 4],
}

impl PlaneGroup {
    pub const ZERO: Self = Self {
        px: [0.0; 4],
        py: [0.0; 4],
        pz: [0.0; 4],
        pw: [0.0; 4],
        abs_px: [0.0; 4],
        abs_py: [0.0; 4],
        abs_pz: [0.0; 4],
    };

    #[inline]
    pub fn from_permuted(px: [f32; 4], py: [f32; 4], pz: [f32; 4], pw: [f32; 4]) -> Self {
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

    /// Builds a `PlaneGroup` from up to 4 standard `(nx, ny, nz, w)` planes where a point
    /// is **outside** the convex volume when `nx*x + ny*y + nz*z - w > 0` (UE4 `FConvexVolume`
    /// outward-pointing normal convention). Unused lanes are padded with `(0, 0, 0, 1e30)` so
    /// `dot = -1e30` never rejects.
    pub fn from_planes(planes: &[[f32; 4]]) -> Self {
        let mut px = [0.0f32; 4];
        let mut py = [0.0f32; 4];
        let mut pz = [0.0f32; 4];
        let mut pw = [1e30f32; 4];
        for (i, p) in planes.iter().take(4).enumerate() {
            px[i] = p[0];
            py[i] = p[1];
            pz[i] = p[2];
            pw[i] = p[3];
        }
        Self::from_permuted(px, py, pz, pw)
    }
}

/// Fused SSE2 `IntersectSphere` + `IntersectBox` against pre-transposed 4-plane groups.
/// Computes `dot = px*ox + py*oy + pz*oz - pw` ONCE per 4-plane group and uses precomputed
/// `|px|, |py|, |pz|`. Returns `true` if the sphere+box intersects the convex volume.
#[inline]
pub fn frustum_intersect_sphere_box(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        frustum_intersect_sphere_box_sse2(groups, origin, radius, extent)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        frustum_intersect_sphere_box_scalar(groups, origin, radius, extent)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn frustum_intersect_sphere_box_sse2(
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

#[inline]
pub fn frustum_intersect_sphere_box_scalar(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
) -> bool {
    let ex = extent[0].abs();
    let ey = extent[1].abs();
    let ez = extent[2].abs();
    for g in groups {
        for i in 0..4 {
            let dot = g.px[i] * origin[0] + g.py[i] * origin[1] + g.pz[i] * origin[2] - g.pw[i];
            if radius < dot {
                return false;
            }
            let pushout = g.abs_px[i] * ex + g.abs_py[i] * ey + g.abs_pz[i] * ez;
            if pushout < dot {
                return false;
            }
        }
    }
    true
}

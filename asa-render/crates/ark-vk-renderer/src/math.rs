//! Lightweight column-major 4x4 & row-major 3x4 math helpers shared by the ABI, culler, and backend.

/// Column-major 4x4 matrix (`m[col][row]`), matching WGSL `mat4x4<f32>` memory layout directly.
pub type Mat4 = [[f32; 4]; 4];

/// Row-major 3x4 affine transform (`rows[0..3]` = X/Y/Z rows with translation in `.w`).
/// 48 bytes instead of 64 bytes (25% smaller than `Mat4` for 100k instances and GPU bone palettes).
pub type Mat3x4 = [[f32; 4]; 3];

#[inline]
pub fn vec3_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn vec3_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn vec3_normalize(v: [f32; 3]) -> [f32; 3] {
    let len_sq = vec3_dot(v, v);
    if len_sq > 1e-20 {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
pub const fn mat4_identity() -> Mat4 {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

#[inline]
pub const fn mat3x4_identity() -> Mat3x4 {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ]
}

#[inline]
pub fn mat3x4_trs(pos: [f32; 3], yaw_rad: f32, scale: [f32; 3]) -> Mat3x4 {
    let (s, c) = yaw_rad.sin_cos();
    [
        [c * scale[0], 0.0, s * scale[2], pos[0]],
        [0.0, scale[1], 0.0, pos[1]],
        [-s * scale[0], 0.0, c * scale[2], pos[2]],
    ]
}

#[inline]
pub fn mat3x4_pitch_translate(pos: [f32; 3], pitch_rad: f32, scale: [f32; 3]) -> Mat3x4 {
    let (s, c) = pitch_rad.sin_cos();
    [
        [scale[0], 0.0, 0.0, pos[0]],
        [0.0, c * scale[1], -s * scale[2], pos[1]],
        [0.0, s * scale[1], c * scale[2], pos[2]],
    ]
}

#[inline]
pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = a[0][r] * b[c][0]
                + a[1][r] * b[c][1]
                + a[2][r] * b[c][2]
                + a[3][r] * b[c][3];
        }
    }
    out
}

#[inline]
pub fn mat4_mul_vec4(m: &Mat4, v: [f32; 4]) -> [f32; 4] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0] * v[3],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1] * v[3],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2] * v[3],
        m[0][3] * v[0] + m[1][3] * v[1] + m[2][3] * v[2] + m[3][3] * v[3],
    ]
}

/// Right-handed look-at view matrix (Y-up, -Z forward in view space, matching WGSL/Vulkan clip).
pub fn mat4_look_at_rh(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> Mat4 {
    let f = vec3_normalize(vec3_sub(target, eye));
    let s = vec3_normalize(vec3_cross(f, up));
    let u = vec3_cross(s, f);
    [
        [s[0], u[0], -f[0], 0.0],
        [s[1], u[1], -f[1], 0.0],
        [s[2], u[2], -f[2], 0.0],
        [-vec3_dot(s, eye), -vec3_dot(u, eye), vec3_dot(f, eye), 1.0],
    ]
}

/// Right-handed perspective projection mapping depth to `[0.0, 1.0]` (standard Vulkan/DX12/WGPU).
pub fn mat4_perspective_rh_zo(fov_y_rad: f32, aspect: f32, z_near: f32, z_far: f32) -> Mat4 {
    let f = (0.5 * fov_y_rad).tan().recip();
    let inv_range = 1.0 / (z_near - z_far);
    [
        [f / aspect, 0.0, 0.0, 0.0],
        [0.0, f, 0.0, 0.0],
        [0.0, 0.0, z_far * inv_range, -1.0],
        [0.0, 0.0, z_near * z_far * inv_range, 0.0],
    ]
}

/// Right-handed orthographic projection mapping depth to `[0.0, 1.0]` for directional shadow maps.
pub fn mat4_ortho_rh_zo(
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
    z_near: f32,
    z_far: f32,
) -> Mat4 {
    let rml = 1.0 / (right - left);
    let tmb = 1.0 / (top - bottom);
    let nmf = 1.0 / (z_near - z_far);
    [
        [2.0 * rml, 0.0, 0.0, 0.0],
        [0.0, 2.0 * tmb, 0.0, 0.0],
        [0.0, 0.0, nmf, 0.0],
        [
            -(right + left) * rml,
            -(top + bottom) * tmb,
            z_near * nmf,
            1.0,
        ],
    ]
}

/// Extracts 6 normalized inward-pointing frustum planes `(nx, ny, nz, d)` from a column-major
/// `[0, 1]`-depth `view_proj` matrix using Gribb-Hartmann row extraction.
/// A point `p` is inside the frustum iff `dot(plane.xyz, p) + plane.w >= 0.0` for all 6 planes.
pub fn extract_frustum_planes_zo(vp: &Mat4) -> [[f32; 4]; 6] {
    // Rows of the matrix (since Mat4 is column-major: row i is [vp[0][i], vp[1][i], vp[2][i], vp[3][i]])
    let row = |r: usize| [vp[0][r], vp[1][r], vp[2][r], vp[3][r]];
    let r0 = row(0);
    let r1 = row(1);
    let r2 = row(2);
    let r3 = row(3);

    let add = |a: [f32; 4], b: [f32; 4]| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
    let sub = |a: [f32; 4], b: [f32; 4]| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];

    let raw = [
        add(r3, r0), // Left:   x + w >= 0
        sub(r3, r0), // Right: -x + w >= 0
        add(r3, r1), // Bottom: y + w >= 0
        sub(r3, r1), // Top:   -y + w >= 0
        r2,          // Near:   z >= 0 (ZO clip space)
        sub(r3, r2), // Far:   -z + w >= 0
    ];

    let mut out = [[0.0f32; 4]; 6];
    for (i, p) in raw.iter().enumerate() {
        let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        let inv = if len > 1e-12 { len.recip() } else { 1.0 };
        out[i] = [p[0] * inv, p[1] * inv, p[2] * inv, p[3] * inv];
    }
    out
}

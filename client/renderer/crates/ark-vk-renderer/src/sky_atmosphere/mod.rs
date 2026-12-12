//! Physical Hillaire-2020 / UE5 `SkyAtmosphereCommon.ush` atmosphere LUTs.
//! Generates CPU reference LUTs (mirrored by WGSL compute in [`wgsl`]):
//! transmittance `256x64`, multi-scattering `32x32`, sky-view `192x104`, plus a
//! 2nd-order 9-coefficient sky-SH irradiance fit. Radii/distances in km,
//! scattering coefficients per km at sea level. UV conventions (verified
//! against captures in `aov-ref`): transmittance `u` zenith->horizon via
//! `x_mu = 1-sqrt((mu-mu_h)/(1-mu_h))`, `v` altitude via `x_r = sqrt(rho/H)`
//! (`rho=sqrt(r^2-Bottom^2)`); multi-scattering `u` -> `mu_s=2u-1` (zero on the
//! night side), `v` altitude as above; sky-view `u` azimuth relative to sun
//! (`u=1` toward sun), `v<0.5` sky zenith->horizon (`sin(lat)=1-(2v)^2`),
//! `v>=0.5` ground to nadir. Captured DXGI `R11G11B10_FLOAT` packs R in the
//! low 11 bits, G in the next 11, B in the high 10 (see [`load_captured_lut`]).

pub mod wgsl;
use std::f32::consts::PI;

pub const TRANSMITTANCE_WIDTH: usize = 256;
pub const TRANSMITTANCE_HEIGHT: usize = 64;
pub const MULTI_SCATTERING_WIDTH: usize = 32;
pub const MULTI_SCATTERING_HEIGHT: usize = 32;
pub const SKY_VIEW_WIDTH: usize = 192;
pub const SKY_VIEW_HEIGHT: usize = 104;
/// Midpoint integration steps for analytic transmittance (CPU == WGSL).
pub const TRANSMITTANCE_STEPS: usize = 32;
/// Sphere quadrature directions for multi-scattering (CPU == WGSL).
pub const MULTI_SCATTERING_DIRECTIONS: usize = 64;
pub const SKY_VIEW_STEPS: usize = 16;
pub const SKY_SUN_STEPS: usize = 16;

/// UE5-standard Earth atmosphere parameters (Hillaire 2020 defaults).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyAtmosphereParams {
    pub bottom_radius_km: f32, pub top_radius_km: f32,
    pub rayleigh_scattering: [f32; 3], pub rayleigh_scale_height_km: f32,
    pub mie_scattering: [f32; 3], pub mie_extinction: [f32; 3],
    pub mie_anisotropy: f32, pub mie_scale_height_km: f32,
    pub ozone_absorption: [f32; 3], pub ozone_center_km: f32, pub ozone_half_width_km: f32,
    pub ground_albedo: [f32; 3],
    /// Sun elevation for the sky-view LUT (degrees above horizon).
    pub sun_elevation_deg: f32,
    /// Sun irradiance baked into the sky-view LUT (UE capture is ~1.0).
    pub sun_irradiance: f32,
}

impl Default for SkyAtmosphereParams {
    fn default() -> Self {
        Self {
            bottom_radius_km: 6360.0, top_radius_km: 6420.0,
            rayleigh_scattering: [0.005802, 0.013558, 0.033100], rayleigh_scale_height_km: 8.0,
            mie_scattering: [0.003996; 3], mie_extinction: [0.004440; 3],
            mie_anisotropy: 0.8, mie_scale_height_km: 1.2,
            ozone_absorption: [0.000650, 0.001881, 0.000085], ozone_center_km: 25.0, ozone_half_width_km: 15.0,
            ground_albedo: [0.1; 3], sun_elevation_deg: 45.0, sun_irradiance: 1.0,
        }
    }
}

impl SkyAtmosphereParams {
    /// Builds bake parameters from live frame values (directional sun + SkyLight).
    ///
    /// Only the sun *elevation* reaches the LUT bake: both LUTs are sun-relative
    /// (azimuth is applied per-pixel in the shader by rotating the view ray into
    /// the sun frame), so azimuth changes never trigger a rebake. The bake keeps
    /// `sun_irradiance = 1.0` — the exact scale of the captured UE5 LUTs — while
    /// live `sun_intensity` / `sun_color` / `sky_intensity` are applied shader-side
    /// as the sky luminance factor, sun-disc scale, and Sky SH scale. Non-finite
    /// or degenerate sun directions fall back to the 45° default elevation.
    #[must_use]
    pub fn from_live_sun(
        sun_dir: [f32; 3],
        _sun_intensity: f32,
        _sun_color: [f32; 3],
        _sky_intensity: f32,
    ) -> Self {
        let mut p = Self::default();
        let len = (sun_dir[0] * sun_dir[0] + sun_dir[1] * sun_dir[1] + sun_dir[2] * sun_dir[2]).sqrt();
        if sun_dir.iter().all(|v| v.is_finite()) && len > 1e-5 && len.is_finite() {
            p.sun_elevation_deg = (sun_dir[2] / len).clamp(-1.0, 1.0).asin().to_degrees();
        }
        p
    }

    /// Dirty-check key for the cached bake: `true` when the sun elevation moved by
    /// more than ~0.05° or any atmosphere parameter changed (azimuth alone never
    /// dirties, since the LUTs are sun-relative).
    #[must_use]
    pub fn needs_regenerate(&self, other: &Self) -> bool {
        let (mut a, mut b) = (*self, *other);
        a.sun_elevation_deg = 0.0;
        b.sun_elevation_deg = 0.0;
        a != b || (self.sun_elevation_deg - other.sun_elevation_deg).abs() > 0.05
    }

    #[must_use]
    pub fn sun_direction(&self) -> [f32; 3] {
        let el = self.sun_elevation_deg.to_radians();
        [el.cos(), 0.0, el.sin()]
    }
    /// Parameter pack shared with WGSL (storage-buffer `array<f32>` order):
    /// radii, rayleigh xyz+height, mie scat/ext xyz, g, mie height, ozone
    /// xyz+center+half-width, albedo xyz, sun elevation rad, irradiance,
    /// then step/dir counts (transmittance, sky ray, sun ray, MS dirs).
    #[must_use]
    pub fn to_gpu_array(&self) -> [f32; 32] {
        let (m, o) = (self.mie_scattering, self.ozone_absorption);
        [
            self.bottom_radius_km, self.top_radius_km,
            self.rayleigh_scattering[0], self.rayleigh_scattering[1], self.rayleigh_scattering[2], self.rayleigh_scale_height_km,
            m[0], m[1], m[2], self.mie_extinction[0], self.mie_extinction[1], self.mie_extinction[2],
            self.mie_anisotropy, self.mie_scale_height_km,
            o[0], o[1], o[2], self.ozone_center_km, self.ozone_half_width_km,
            self.ground_albedo[0], self.ground_albedo[1], self.ground_albedo[2],
            self.sun_elevation_deg.to_radians(), self.sun_irradiance,
            TRANSMITTANCE_STEPS as f32, SKY_VIEW_STEPS as f32, SKY_SUN_STEPS as f32, MULTI_SCATTERING_DIRECTIONS as f32,
            0.0, 0.0, 0.0, 0.0,
        ]
    }
}

/// Row-major RGB LUT image (`data[y * width + x]`).
#[derive(Clone, Debug, PartialEq)]
pub struct LutImage { pub width: usize, pub height: usize, pub data: Vec<[f32; 3]> }

impl LutImage {
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self { Self { width, height, data: vec![[0.0; 3]; width * height] } }
    #[must_use]
    pub fn at(&self, x: usize, y: usize) -> [f32; 3] { self.data[y * self.width + x] }
    /// Bilinear sample with texel-center convention (matches WGSL manual bilinear).
    #[must_use]
    pub fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 3] {
        let px = (u.clamp(0.0, 1.0) * self.width as f32 - 0.5).clamp(0.0, self.width as f32 - 1.0);
        let py = (v.clamp(0.0, 1.0) * self.height as f32 - 0.5).clamp(0.0, self.height as f32 - 1.0);
        let (x0, y0) = (px.floor() as usize, py.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (px - x0 as f32, py - y0 as f32);
        let mut out = [0f32; 3];
        for (x, y, w) in [(x0, y0, (1.0 - fx) * (1.0 - fy)), (x1, y0, fx * (1.0 - fy)), (x0, y1, (1.0 - fx) * fy), (x1, y1, fx * fy)] {
            let c = self.at(x, y);
            for k in 0..3 { out[k] += c[k] * w; }
        }
        out
    }
}

#[must_use] pub fn rayleigh_density(p: &SkyAtmosphereParams, altitude_km: f32) -> f32 { (-altitude_km / p.rayleigh_scale_height_km).exp() }
#[must_use] pub fn mie_density(p: &SkyAtmosphereParams, altitude_km: f32) -> f32 { (-altitude_km / p.mie_scale_height_km).exp() }
#[must_use] pub fn ozone_density(p: &SkyAtmosphereParams, altitude_km: f32) -> f32 { (1.0 - (altitude_km - p.ozone_center_km).abs() / p.ozone_half_width_km).max(0.0) }
/// Cosine of the horizon direction at radius `r` (grazing ray tangent to ground).
#[must_use] pub fn horizon_mu(p: &SkyAtmosphereParams, r_km: f32) -> f32 { -(r_km * r_km - p.bottom_radius_km * p.bottom_radius_km).max(0.0).sqrt() / r_km }
#[must_use] pub fn phase_rayleigh(cos_theta: f32) -> f32 { 0.75 * (1.0 + cos_theta * cos_theta) }
#[must_use]
pub fn phase_mie(p: &SkyAtmosphereParams, cos_theta: f32) -> f32 {
    let g = p.mie_anisotropy;
    let denom = (1.0 + g * g - 2.0 * g * cos_theta).max(1e-6);
    (1.0 - g * g) / (denom * denom.sqrt())
}
/// Deterministic Fibonacci sphere direction (unit, z-up local frame).
#[must_use]
pub fn fibonacci_direction(i: usize, n: usize) -> [f32; 3] {
    let z = 1.0 - (2.0 * i as f32 + 1.0) / n as f32;
    let r = (1.0 - z * z).max(0.0).sqrt();
    let phi = i as f32 * 2.39996323;
    [r * phi.cos(), r * phi.sin(), z]
}

fn ray_distance(r_km: f32, mu: f32, target_radius_km: f32) -> f32 {
    let disc = r_km * r_km * mu * mu - (r_km * r_km - target_radius_km * target_radius_km);
    if disc <= 0.0 { 0.0 } else { (-r_km * mu + disc.sqrt()).max(0.0) }
}
fn ground_hit_distance(p: &SkyAtmosphereParams, r_km: f32, mu: f32) -> Option<f32> {
    if mu >= 0.0 { return None; }
    let disc = r_km * r_km * mu * mu - (r_km * r_km - p.bottom_radius_km * p.bottom_radius_km);
    if disc < 0.0 { return None; }
    let t = -r_km * mu - disc.sqrt();
    (t > 1e-4).then_some(t)
}
fn optical_depth(p: &SkyAtmosphereParams, r_km: f32, mu: f32, dist_km: f32, steps: usize) -> [f32; 3] {
    let steps = steps.max(1);
    let ds = dist_km / steps as f32;
    let mut tau = [0f32; 3];
    for i in 0..steps {
        let s = (i as f32 + 0.5) * ds;
        let rr = (r_km * r_km + 2.0 * r_km * mu * s + s * s).max(p.bottom_radius_km * p.bottom_radius_km).sqrt();
        let h = rr - p.bottom_radius_km;
        let (rd, md, od) = (rayleigh_density(p, h), mie_density(p, h), ozone_density(p, h));
        for c in 0..3 { tau[c] += (p.rayleigh_scattering[c] * rd + p.mie_extinction[c] * md + p.ozone_absorption[c] * od) * ds; }
    }
    tau
}
fn transmittance_impl(p: &SkyAtmosphereParams, r_km: f32, mu: f32, to_top_only: bool) -> [f32; 3] {
    let t_top = ray_distance(r_km, mu, p.top_radius_km);
    let t = match ground_hit_distance(p, r_km, mu) {
        Some(tg) if to_top_only && tg < t_top => return [0.0; 3],
        Some(tg) if !to_top_only => t_top.min(tg),
        _ => t_top,
    };
    optical_depth(p, r_km, mu, t, TRANSMITTANCE_STEPS).map(|v| (-v).exp())
}
/// Transmittance from `r_km` along cosine `mu` to the top, or to the ground
/// intersection when the ray hits the ground first.
#[must_use]
pub fn transmittance_at(p: &SkyAtmosphereParams, r_km: f32, mu: f32) -> [f32; 3] { transmittance_impl(p, r_km, mu, false) }
/// Transmittance to the top only; zero when the ray hits the ground first.
#[must_use]
pub fn transmittance_to_top(p: &SkyAtmosphereParams, r_km: f32, mu: f32) -> [f32; 3] { transmittance_impl(p, r_km, mu, true) }

#[must_use]
pub fn transmittance_uv_to_params(p: &SkyAtmosphereParams, u: f32, v: f32) -> (f32, f32) {
    let h_len = (p.top_radius_km * p.top_radius_km - p.bottom_radius_km * p.bottom_radius_km).sqrt();
    let rho = h_len * v * v;
    let r = (p.bottom_radius_km * p.bottom_radius_km + rho * rho).sqrt();
    let mu_h = horizon_mu(p, r);
    (mu_h + (1.0 - mu_h) * (1.0 - u) * (1.0 - u), r)
}
#[must_use]
pub fn transmittance_params_to_uv(p: &SkyAtmosphereParams, mu: f32, r_km: f32) -> (f32, f32) {
    let h_len = (p.top_radius_km * p.top_radius_km - p.bottom_radius_km * p.bottom_radius_km).sqrt();
    let rho = (r_km * r_km - p.bottom_radius_km * p.bottom_radius_km).max(0.0).sqrt();
    let mu_h = horizon_mu(p, r_km);
    let frac = ((mu - mu_h) / (1.0 - mu_h)).clamp(0.0, 1.0);
    (1.0 - frac.sqrt(), (rho / h_len).sqrt())
}

fn build_lut(width: usize, height: usize, texel: impl Fn(usize, usize) -> [f32; 3]) -> LutImage {
    let mut lut = LutImage::new(width, height);
    for y in 0..height { for x in 0..width { lut.data[y * width + x] = texel(x, y); } }
    lut
}
#[must_use]
pub fn generate_transmittance_lut(p: &SkyAtmosphereParams) -> LutImage {
    build_lut(TRANSMITTANCE_WIDTH, TRANSMITTANCE_HEIGHT, |x, y| {
        let (mu, r) = transmittance_uv_to_params(p, (x as f32 + 0.5) / TRANSMITTANCE_WIDTH as f32, (y as f32 + 0.5) / TRANSMITTANCE_HEIGHT as f32);
        transmittance_at(p, r, mu)
    })
}

/// Stored multi-scattering LUT value at `(r_km, mu_s)`: sphere-averaged
/// phase-weighted transmittance flux `F/(1-F*albedo)` (infinite-bounce series
/// against the ground), scaled by `mu_s/(2*pi)` as in the captured UE layout.
/// Zero for `mu_s <= 0`; sky-view reconstructs flux via [`sample_multi_scattering`].
#[must_use]
pub fn multi_scattering_at(p: &SkyAtmosphereParams, r_km: f32, mu_s: f32) -> [f32; 3] {
    if mu_s <= 0.0 { return [0.0; 3]; }
    let altitude = (r_km - p.bottom_radius_km).max(0.0);
    let (rd, md) = (rayleigh_density(p, altitude), mie_density(p, altitude));
    let sun_local = [(1.0 - mu_s * mu_s).max(0.0).sqrt(), 0.0, mu_s];
    let mut f = [0f32; 3];
    for i in 0..MULTI_SCATTERING_DIRECTIONS {
        let d = fibonacci_direction(i, MULTI_SCATTERING_DIRECTIONS);
        let cos_t = d[0] * sun_local[0] + d[2] * sun_local[2];
        let t = transmittance_to_top(p, r_km, d[2]);
        for c in 0..3 {
            let (sr, sm) = (p.rayleigh_scattering[c] * rd, p.mie_scattering[c] * md);
            let mix = (sr * phase_rayleigh(cos_t) + sm * phase_mie(p, cos_t)) / (sr + sm).max(1e-12);
            f[c] += t[c] * mix;
        }
    }
    let n = MULTI_SCATTERING_DIRECTIONS as f32;
    let mut out = [0f32; 3];
    for c in 0..3 {
        let base = f[c] / n;
        let flux = (base / (1.0 - base * p.ground_albedo[c]).max(0.05)).min(4.0);
        out[c] = flux * mu_s / (2.0 * PI);
    }
    out
}
#[must_use]
pub fn multi_scattering_uv_to_params(p: &SkyAtmosphereParams, u: f32, v: f32) -> (f32, f32) {
    let (_, r) = transmittance_uv_to_params(p, 0.0, v);
    (2.0 * u - 1.0, r)
}
#[must_use]
pub fn generate_multi_scattering_lut(p: &SkyAtmosphereParams) -> LutImage {
    build_lut(MULTI_SCATTERING_WIDTH, MULTI_SCATTERING_HEIGHT, |x, y| {
        let (mu_s, r) = multi_scattering_uv_to_params(p, (x as f32 + 0.5) / MULTI_SCATTERING_WIDTH as f32, (y as f32 + 0.5) / MULTI_SCATTERING_HEIGHT as f32);
        multi_scattering_at(p, r, mu_s)
    })
}
/// Multi-scattering flux sample in `(r_km, mu_s)` space, inverting the stored
/// `mu_s/(2*pi)` scaling (clamped near the horizon) for sky-view integration.
#[must_use]
pub fn sample_multi_scattering(ms: &LutImage, p: &SkyAtmosphereParams, r_km: f32, mu_s: f32) -> [f32; 3] {
    let (_, v) = transmittance_params_to_uv(p, 1.0, r_km);
    let stored = ms.sample_bilinear((mu_s + 1.0) * 0.5, v);
    let scale = 2.0 * PI / mu_s.max(0.05);
    stored.map(|s| (s * scale).min(4.0))
}

#[must_use]
pub fn sky_view_uv_to_direction(u: f32, v: f32) -> [f32; 3] {
    let sin_lat = if v < 0.5 { 1.0 - (2.0 * v).powi(2) } else { -((2.0 * v - 1.0).powi(2)) };
    let lat = sin_lat.clamp(-1.0, 1.0).asin();
    let phi = (u - 1.0) * 2.0 * PI;
    [lat.cos() * phi.cos(), lat.cos() * phi.sin(), lat.sin()]
}
#[must_use]
pub fn sky_view_direction_to_uv(dir: [f32; 3]) -> (f32, f32) {
    let lat = dir[2].clamp(-1.0, 1.0).asin();
    let mut phi = dir[1].atan2(dir[0]);
    if phi > 0.0 { phi -= 2.0 * PI; }
    let u = (phi / (2.0 * PI) + 1.0).clamp(0.0, 1.0);
    let v = if lat >= 0.0 { (1.0 - lat.sin()).max(0.0).sqrt() * 0.5 } else { 0.5 + (-lat.sin()).max(0.0).sqrt() * 0.5 };
    (u, v)
}

fn sky_radiance_at(p: &SkyAtmosphereParams, ms: &LutImage, dir: [f32; 3]) -> [f32; 3] {
    let sun = p.sun_direction();
    let (mu, r0) = (dir[2], p.bottom_radius_km);
    let mut lum = [0f32; 3];
    if mu < 0.0 {
        // Observer sits on the ground: downward rays meet ground at ~0 km,
        // leaving only the ground-bounce term.
        let f_ms = sample_multi_scattering(ms, p, r0, sun[2]);
        for c in 0..3 { lum[c] += p.ground_albedo[c] * f_ms[c] * p.sun_irradiance / PI; }
        return lum;
    }
    let t_end = ray_distance(r0, mu, p.top_radius_km);
    let cos_theta = dir[0] * sun[0] + dir[1] * sun[1] + dir[2] * sun[2];
    let ds = t_end / SKY_VIEW_STEPS as f32;
    for i in 0..SKY_VIEW_STEPS {
        let s = (i as f32 + 0.5) * ds;
        let rr = (r0 * r0 + 2.0 * r0 * mu * s + s * s).sqrt();
        let h = rr - r0;
        let (rd, md) = (rayleigh_density(p, h), mie_density(p, h));
        let t_v = optical_depth(p, r0, mu, s, 8).map(|v| (-v).exp());
        let mu_s_local = (s * (dir[0] * sun[0] + dir[1] * sun[1]) + (r0 + s * mu) * sun[2]) / rr;
        let t_sun = if ground_hit_distance(p, rr, mu_s_local).is_some() { [0.0; 3] } else { optical_depth(p, rr, mu_s_local, ray_distance(rr, mu_s_local, p.top_radius_km), SKY_SUN_STEPS).map(|v| (-v).exp()) };
        let f_ms = sample_multi_scattering(ms, p, rr, sun[2]);
        for c in 0..3 {
            let single = (p.rayleigh_scattering[c] * rd * phase_rayleigh(cos_theta) + p.mie_scattering[c] * md * phase_mie(p, cos_theta)) * t_sun[c] * p.sun_irradiance;
            let multi = (p.rayleigh_scattering[c] * rd + p.mie_scattering[c] * md) * f_ms[c] * p.sun_irradiance;
            lum[c] += t_v[c] * (single + multi) * ds;
        }
    }
    lum
}
#[must_use]
pub fn generate_sky_view_lut(p: &SkyAtmosphereParams, ms: &LutImage) -> LutImage {
    build_lut(SKY_VIEW_WIDTH, SKY_VIEW_HEIGHT, |x, y| {
        let dir = sky_view_uv_to_direction((x as f32 + 0.5) / SKY_VIEW_WIDTH as f32, (y as f32 + 0.5) / SKY_VIEW_HEIGHT as f32);
        sky_radiance_at(p, ms, dir)
    })
}

/// 2nd-order sky SH coefficients `[9][RGB]` (see [`sh_basis`]); frame x = sun
/// azimuth, y = cross, z = up.
pub type SkySh = [[f32; 3]; 9];
/// Orthonormal L2 SH basis: `[Y00, Y1z, Y1y, Y1x, Y_xy, Y_yz, Y_zx, Y_x2-y2, Y_3z2-1]`.
#[must_use]
pub fn sh_basis(n: [f32; 3]) -> [f32; 9] {
    let (x, y, z) = (n[0], n[1], n[2]);
    let (c0, c1) = (1.0 / (4.0 * PI).sqrt(), (3.0 / (4.0 * PI)).sqrt());
    let (c2a, c2b, c2c) = ((15.0 / (4.0 * PI)).sqrt(), (15.0 / (16.0 * PI)).sqrt(), (5.0 / (16.0 * PI)).sqrt());
    [c0, c1 * z, c1 * y, c1 * x, c2a * x * y, c2a * y * z, c2a * z * x, c2b * (x * x - y * y), c2c * (3.0 * z * z - 1.0)]
}
#[must_use]
pub fn sky_sh_from_lut(lut: &LutImage) -> SkySh {
    let mut coeffs = [[0f32; 3]; 9];
    let (n_lat, n_az) = (180usize, 360usize);
    let d_lat = PI / n_lat as f32;
    let d_az = 2.0 * PI / n_az as f32;
    for iy in 0..n_lat {
        let lat = -PI * 0.5 + (iy as f32 + 0.5) * d_lat;
        let w = lat.cos() * d_lat * d_az;
        for ix in 0..n_az {
            let az = (ix as f32 + 0.5) * d_az - PI;
            let dir = [lat.cos() * az.cos(), lat.cos() * az.sin(), lat.sin()];
            let (u, v) = sky_view_direction_to_uv(dir);
            let lum = lut.sample_bilinear(u, v);
            let basis = sh_basis(dir);
            for k in 0..9 { for c in 0..3 { coeffs[k][c] += lum[c] * basis[k] * w; } }
        }
    }
    coeffs
}
fn eval_sh(coeffs: &SkySh, n: [f32; 3], weights: [f32; 9]) -> [f32; 3] {
    let basis = sh_basis(n);
    let mut out = [0f32; 3];
    for k in 0..9 { for c in 0..3 { out[c] += coeffs[k][c] * basis[k] * weights[k]; } }
    out
}
/// Raw SH radiance reconstruction `sum(c_k Y_k(n))`.
#[must_use]
pub fn eval_sky_sh(coeffs: &SkySh, n: [f32; 3]) -> [f32; 3] { eval_sh(coeffs, n, [1.0; 9]) }
/// Diffuse sky irradiance for normal `n` (`(n.w)+` cosine-lobe SH weights
/// `A = [pi, 2pi/3 x3, pi/4 x5]`).
#[must_use]
pub fn eval_sky_sh_irradiance(coeffs: &SkySh, n: [f32; 3]) -> [f32; 3] {
    eval_sh(coeffs, n, [PI, 2.0943952, 2.0943952, 2.0943952, 0.7853982, 0.7853982, 0.7853982, 0.7853982, 0.7853982])
}

fn decode_r11g11b10(word: u32) -> [f32; 3] {
    let dec = |field: u32, mant_bits: u32| -> f32 {
        let exp = ((field >> mant_bits) & 0x1f) as i32;
        let mant = (field & ((1u32 << mant_bits) - 1)) as f32;
        let scale = (1u32 << mant_bits) as f32;
        if exp == 0 { mant / scale * 2f32.powi(-14) } else if exp == 31 { if mant == 0.0 { f32::INFINITY } else { f32::NAN } } else { (1.0 + mant / scale) * 2f32.powi(exp - 15) }
    };
    [dec(word & 0x7ff, 6), dec((word >> 11) & 0x7ff, 6), dec(word >> 22, 5)]
}
/// Loads a captured `.raw.bin` + `.meta.json` pair. DXGI `R11G11B10_FLOAT`
/// packs R in the low 11 bits, G in the next 11, B in the high 10; the generic
/// `combine_lut` decoder assumes the opposite channel order, so decode here.
pub fn load_captured_lut(raw_path: &str, meta_path: &str) -> Result<LutImage, String> {
    let meta_text = std::fs::read_to_string(meta_path).map_err(|e| format!("read {meta_path}: {e}"))?;
    let meta = crate::combine_lut::parse_meta_json(&meta_text)?;
    if meta.dxgi_format != 26 || meta.bytes_per_pixel != 4 || meta.depth != 1 {
        return Err(format!("unsupported captured LUT format {} ({}bpp, depth {})", meta.dxgi_format, meta.bytes_per_pixel, meta.depth));
    }
    let bytes = std::fs::read(raw_path).map_err(|e| format!("read {raw_path}: {e}"))?;
    let (w, h) = (meta.width as usize, meta.height as usize);
    let need = meta.row_pitch * h.saturating_sub(1) + w * 4;
    if bytes.len() < need { return Err(format!("raw {raw_path}: {}B < required {need}B", bytes.len())); }
    let mut lut = LutImage::new(w, h);
    for y in 0..h { for x in 0..w {
        let o = y * meta.row_pitch + x * 4;
        let word = u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        lut.data[y * w + x] = decode_r11g11b10(word);
    } }
    Ok(lut)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LutScore {
    pub rmse: f32, pub mean_abs_err: f32, pub cosine_similarity: f32,
    /// Global single-window SSIM on luminance.
    pub ssim: f32,
    /// `mean(generated)/mean(reference)` per channel (zero when ref mean is 0).
    pub mean_rgb_ratio: [f32; 3],
}
/// Scores a generated LUT against a same-sized reference LUT.
pub fn score_lut(generated: &LutImage, reference: &LutImage) -> Result<LutScore, String> {
    if generated.width != reference.width || generated.height != reference.height {
        return Err(format!("score: size {}x{} != {}x{}", generated.width, generated.height, reference.width, reference.height));
    }
    let (mut se, mut ae, mut dot, mut na, mut nb) = (0f64, 0f64, 0f64, 0f64, 0f64);
    let (mut mg, mut mr) = ([0f64; 3], [0f64; 3]);
    let (mut sa, mut sb, mut sa2, mut sb2, mut sab) = (0f64, 0f64, 0f64, 0f64, 0f64);
    for (g, r) in generated.data.iter().zip(&reference.data) {
        for c in 0..3 {
            let (gv, rv) = (f64::from(g[c].clamp(-1e5, 1e5)), f64::from(r[c].clamp(-1e5, 1e5)));
            se += (gv - rv) * (gv - rv); ae += (gv - rv).abs(); mg[c] += gv; mr[c] += rv;
        }
        let (la, lb) = (f64::from(0.299 * g[0] + 0.587 * g[1] + 0.114 * g[2]), f64::from(0.299 * r[0] + 0.587 * r[1] + 0.114 * r[2]));
        dot += la * lb; na += la * la; nb += lb * lb;
        sa += la; sb += lb; sa2 += la * la; sb2 += lb * lb; sab += la * lb;
    }
    let npix = generated.data.len().max(1) as f64;
    let (ma, mb) = (sa / npix, sb / npix);
    let (va, vb) = ((sa2 / npix - ma * ma).max(0.0), (sb2 / npix - mb * mb).max(0.0));
    let cov = sab / npix - ma * mb;
    let ssim = ((2.0 * ma * mb + 0.0001) * (2.0 * cov + 0.0009)) / ((ma * ma + mb * mb + 0.0001) * (va + vb + 0.0009));
    Ok(LutScore {
        rmse: (se / (3.0 * npix)).sqrt() as f32,
        mean_abs_err: (ae / (3.0 * npix)) as f32,
        cosine_similarity: (dot / (na.sqrt() * nb.sqrt()).max(1e-30)) as f32,
        ssim: ssim.clamp(-1.0, 1.0) as f32,
        mean_rgb_ratio: [0, 1, 2].map(|c| if mr[c].abs() > 1e-12 { (mg[c] / mr[c]) as f32 } else { 0.0 }),
    })
}

#[cfg(test)]
mod tests;

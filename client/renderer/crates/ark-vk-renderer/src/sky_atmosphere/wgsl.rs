//! WGSL compute mirrors of the CPU LUT generators in [`super`], plus
//! reusable sampling snippets for Stage V2.3 integration into `live.wgsl`.
//! Parameter pack order matches `SkyAtmosphereParams::to_gpu_array` and is
//! bound as a storage buffer (`array<f32>`), avoiding uniform alignment traps.

use super::{LutImage, SkyAtmosphereParams, MULTI_SCATTERING_HEIGHT, MULTI_SCATTERING_WIDTH, SKY_VIEW_HEIGHT, SKY_VIEW_WIDTH, TRANSMITTANCE_HEIGHT, TRANSMITTANCE_WIDTH};
use std::sync::mpsc;

const COMMON_WGSL: &str = r#"
@group(0) @binding(0) var<storage, read> P: array<f32>;
fn rayleigh_density(h: f32) -> f32 { return exp(-h / P[5]); }
fn mie_density(h: f32) -> f32 { return exp(-h / P[13]); }
fn ozone_density(h: f32) -> f32 { return max(0.0, 1.0 - abs(h - P[17]) / P[18]); }
fn horizon_mu(r: f32) -> f32 { return -sqrt(max(r * r - P[0] * P[0], 0.0)) / r; }
fn ray_distance(r: f32, mu: f32, target_r: f32) -> f32 {
    let disc = r * r * mu * mu - (r * r - target_r * target_r);
    if (disc <= 0.0) { return 0.0; }
    return max(-r * mu + sqrt(disc), 0.0);
}
fn ground_hit_distance(r: f32, mu: f32) -> f32 {
    if (mu >= 0.0) { return 1e30; }
    let disc = r * r * mu * mu - (r * r - P[0] * P[0]);
    if (disc < 0.0) { return 1e30; }
    let t = -r * mu - sqrt(disc);
    if (t > 1e-4) { return t; }
    return 1e30;
}
fn batch(r: f32, mu: f32, dist: f32, steps_in: u32) -> vec3<f32> {
    let steps = max(steps_in, 1u);
    var tau = vec3<f32>(0.0);
    let ds = dist / f32(steps);
    for (var i = 0u; i < steps; i++) {
        let s = (f32(i) + 0.5) * ds;
        let rr = sqrt(max(r * r + 2.0 * r * mu * s + s * s, P[0] * P[0]));
        let h = rr - P[0];
        let rd = rayleigh_density(h); let md = mie_density(h); let od = ozone_density(h);
        tau += (vec3<f32>(P[2], P[3], P[4]) * rd + vec3<f32>(P[9], P[10], P[11]) * md + vec3<f32>(P[14], P[15], P[16]) * od) * ds;
    }
    return tau;
}
fn transmittance_at(r: f32, mu: f32, steps: u32) -> vec3<f32> {
    var t = ray_distance(r, mu, P[1]);
    t = min(t, ground_hit_distance(r, mu));
    return exp(-batch(r, mu, t, steps));
}
fn transmittance_to_top(r: f32, mu: f32, steps: u32) -> vec3<f32> {
    if (ground_hit_distance(r, mu) < ray_distance(r, mu, P[1])) { return vec3<f32>(0.0); }
    return exp(-batch(r, mu, ray_distance(r, mu, P[1]), steps));
}
fn phase_rayleigh(c: f32) -> f32 { return 0.75 * (1.0 + c * c); }
fn phase_mie(c: f32) -> f32 {
    let g = P[12];
    let d = max(1.0 + g * g - 2.0 * g * c, 1e-6);
    return (1.0 - g * g) / (d * sqrt(d));
}
fn fibonacci_direction(i: u32, n: u32) -> vec3<f32> {
    let z = 1.0 - (2.0 * f32(i) + 1.0) / f32(n);
    let r = sqrt(max(1.0 - z * z, 0.0));
    let phi = f32(i) * 2.39996323;
    return vec3<f32>(r * cos(phi), r * sin(phi), z);
}
fn transmittance_uv_to_params(uv: vec2<f32>) -> vec2<f32> {
    let h_len = sqrt(P[1] * P[1] - P[0] * P[0]);
    let rho = h_len * uv.y * uv.y;
    let r = sqrt(P[0] * P[0] + rho * rho);
    let mu_h = horizon_mu(r);
    return vec2<f32>(mu_h + (1.0 - mu_h) * (1.0 - uv.x) * (1.0 - uv.x), r);
}
fn multi_scattering_at(r: f32, mu_s: f32) -> vec3<f32> {
    if (mu_s <= 0.0) { return vec3<f32>(0.0); }
    let altitude = max(r - P[0], 0.0);
    let rd = rayleigh_density(altitude); let md = mie_density(altitude);
    let sun_local = vec3<f32>(sqrt(max(1.0 - mu_s * mu_s, 0.0)), 0.0, mu_s);
    let steps = u32(P[24]); let n = u32(P[27]);
    var f = vec3<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let d = fibonacci_direction(i, n);
        let cos_t = d.x * sun_local.x + d.z * sun_local.z;
        let t = transmittance_to_top(r, d.z, steps);
        let sr = vec3<f32>(P[2], P[3], P[4]) * rd;
        let sm = vec3<f32>(P[6], P[7], P[8]) * md;
        let mix = (sr * phase_rayleigh(cos_t) + sm * phase_mie(cos_t)) / max(sr + sm, vec3<f32>(1e-12));
        f += t * mix;
    }
    let base = f / f32(max(n, 1u));
    let albedo = vec3<f32>(P[19], P[20], P[21]);
    let flux = min(base / max(vec3<f32>(1.0) - base * albedo, vec3<f32>(0.05)), vec3<f32>(4.0));
    return flux * mu_s / 6.28318530718;
}
fn sample_ms_bilinear(tex: texture_2d<f32>, dims: vec2<f32>, uv: vec2<f32>) -> vec3<f32> {
    let px = clamp(uv.x * dims.x - 0.5, 0.0, dims.x - 1.0);
    let py = clamp(uv.y * dims.y - 0.5, 0.0, dims.y - 1.0);
    let x0 = i32(floor(px)); let y0 = i32(floor(py));
    let x1 = min(x0 + 1, i32(dims.x) - 1); let y1 = min(y0 + 1, i32(dims.y) - 1);
    let fx = px - floor(px); let fy = py - floor(py);
    let c00 = textureLoad(tex, vec2<i32>(x0, y0), 0).rgb;
    let c10 = textureLoad(tex, vec2<i32>(x1, y0), 0).rgb;
    let c01 = textureLoad(tex, vec2<i32>(x0, y1), 0).rgb;
    let c11 = textureLoad(tex, vec2<i32>(x1, y1), 0).rgb;
    return mix(mix(c00, c10, fx), mix(c01, c11, fx), fy);
}
fn sky_uv_to_direction(uv: vec2<f32>) -> vec3<f32> {
    var sin_lat = 0.0;
    if (uv.y < 0.5) { sin_lat = 1.0 - (2.0 * uv.y) * (2.0 * uv.y); } else { let t = 2.0 * uv.y - 1.0; sin_lat = -t * t; }
    let lat = asin(clamp(sin_lat, -1.0, 1.0));
    let phi = (uv.x - 1.0) * 6.28318530718;
    return vec3<f32>(cos(lat) * cos(phi), cos(lat) * sin(phi), sin(lat));
}
"#;

fn transmittance_wgsl() -> String {
    let mut s = COMMON_WGSL.to_string();
    s.push_str(r#"
@group(0) @binding(1) var out_img: texture_storage_2d<rgba32float, write>;
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= 256u || gid.y >= 64u) { return; }
    let uv = vec2<f32>((f32(gid.x) + 0.5) / 256.0, (f32(gid.y) + 0.5) / 64.0);
    let mr = transmittance_uv_to_params(uv);
    let t = transmittance_at(mr.y, mr.x, u32(P[24]));
    textureStore(out_img, vec2<i32>(gid.xy), vec4<f32>(t, 1.0));
}
"#);
    s
}

fn multi_scattering_wgsl() -> String {
    let mut s = COMMON_WGSL.to_string();
    s.push_str(r#"
@group(0) @binding(1) var out_img: texture_storage_2d<rgba32float, write>;
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= 32u || gid.y >= 32u) { return; }
    let uv = vec2<f32>((f32(gid.x) + 0.5) / 32.0, (f32(gid.y) + 0.5) / 32.0);
    let mr = transmittance_uv_to_params(vec2<f32>(0.0, uv.y));
    let mu_s = 2.0 * uv.x - 1.0;
    let v = multi_scattering_at(mr.y, mu_s);
    textureStore(out_img, vec2<i32>(gid.xy), vec4<f32>(v, 1.0));
}
"#);
    s
}

fn sky_view_wgsl() -> String {
    let mut s = COMMON_WGSL.to_string();
    s.push_str(r#"
@group(0) @binding(1) var ms_tex: texture_2d<f32>;
@group(0) @binding(2) var out_img: texture_storage_2d<rgba32float, write>;
fn sky_radiance(dir: vec3<f32>) -> vec3<f32> {
    let sun = vec3<f32>(cos(P[22]), 0.0, sin(P[22]));
    let mu = dir.z; let r0 = P[0];
    let cos_theta = dot(dir, sun);
    var lum = vec3<f32>(0.0);
    if (mu < 0.0) {
        let h_len = sqrt(P[1] * P[1] - P[0] * P[0]);
        let rho = sqrt(max(r0 * r0 - P[0] * P[0], 0.0));
        let f_ms = min(sample_ms_bilinear(ms_tex, vec2<f32>(32.0, 32.0), vec2<f32>((sun.z + 1.0) * 0.5, sqrt(rho / h_len))) * (6.28318530718 / max(sun.z, 0.05)), vec3<f32>(4.0));
        return vec3<f32>(P[19], P[20], P[21]) * f_ms * P[23] / 3.14159265359;
    }
    let t_end = ray_distance(r0, mu, P[1]);
    let steps = u32(P[25]); let sun_steps = u32(P[26]);
    let ds = t_end / f32(max(steps, 1u));
    for (var i = 0u; i < steps; i++) {
        let s = (f32(i) + 0.5) * ds;
        let rr = sqrt(r0 * r0 + 2.0 * r0 * mu * s + s * s);
        let h = rr - r0;
        let rd = rayleigh_density(h); let md = mie_density(h);
        let t_v = exp(-batch(r0, mu, s, 8u));
        let mu_s_local = (s * (dir.x * sun.x + dir.y * sun.y) + (r0 + s * mu) * sun.z) / rr;
        var t_sun = vec3<f32>(0.0);
        if (ground_hit_distance(rr, mu_s_local) >= ray_distance(rr, mu_s_local, P[1])) {
            t_sun = exp(-batch(rr, mu_s_local, ray_distance(rr, mu_s_local, P[1]), sun_steps));
        }
        let h_len = sqrt(P[1] * P[1] - P[0] * P[0]);
        let rho = sqrt(max(rr * rr - P[0] * P[0], 0.0));
        let f_ms = min(sample_ms_bilinear(ms_tex, vec2<f32>(32.0, 32.0), vec2<f32>((sun.z + 1.0) * 0.5, sqrt(rho / h_len))) * (6.28318530718 / max(sun.z, 0.05)), vec3<f32>(4.0));
        let single = (vec3<f32>(P[2], P[3], P[4]) * rd * phase_rayleigh(cos_theta) + vec3<f32>(P[6], P[7], P[8]) * md * phase_mie(cos_theta)) * t_sun * P[23];
        let multi = (vec3<f32>(P[2], P[3], P[4]) * rd + vec3<f32>(P[6], P[7], P[8]) * md) * f_ms * P[23];
        lum += t_v * (single + multi) * ds;
    }
    return lum;
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= 192u || gid.y >= 104u) { return; }
    let uv = vec2<f32>((f32(gid.x) + 0.5) / 192.0, (f32(gid.y) + 0.5) / 104.0);
    let lum = sky_radiance(sky_uv_to_direction(uv));
    textureStore(out_img, vec2<i32>(gid.xy), vec4<f32>(lum, 1.0));
}
"#);
    s
}

/// Reusable snippet for Stage V2.3: sample the transmittance LUT by (mu, r).
pub const SAMPLE_TRANSMITTANCE_WGSL: &str = r#"
fn sample_transmittance_lut(tex: texture_2d<f32>, p: vec3<f32>, r_km: f32, mu: f32) -> vec3<f32> {
    let h_len = sqrt(6420.0 * 6420.0 - 6360.0 * 6360.0);
    let rho = sqrt(max(r_km * r_km - 6360.0 * 6360.0, 0.0));
    let mu_h = -rho / r_km;
    let frac = clamp((mu - mu_h) / max(1.0 - mu_h, 1e-5), 0.0, 1.0);
    let uv = vec2<f32>(1.0 - sqrt(frac), sqrt(rho / h_len));
    return textureSampleLevel(tex, tex_s24, uv, 0.0).rgb;
}
"#;

/// Reusable snippet for Stage V2.3: sample the sky-view LUT by direction
/// (local frame x = sun azimuth, z = up; sampler declared by the caller).
pub const SAMPLE_SKY_VIEW_WGSL: &str = r#"
fn sky_view_uv_from_direction(dir: vec3<f32>) -> vec2<f32> {
    let lat = asin(clamp(dir.z, -1.0, 1.0));
    var phi = atan2(dir.y, dir.x);
    if (phi > 0.0) { phi -= 6.28318530718; }
    let u = clamp(phi / 6.28318530718 + 1.0, 0.0, 1.0);
    var v = 0.0;
    if (lat >= 0.0) { v = sqrt(max(1.0 - sin(lat), 0.0)) * 0.5; } else { v = 0.5 + sqrt(max(-sin(lat), 0.0)) * 0.5; }
    return vec2<f32>(u, v);
}
fn sample_sky_view_lut(tex: texture_2d<f32>, dir: vec3<f32>) -> vec3<f32> {
    return textureSampleLevel(tex, tex_s24, sky_view_uv_from_direction(dir), 0.0).rgb;
}
"#;

fn ext(w: u32, h: u32) -> wgpu::Extent3d {
    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }
}

fn run_compute(shader_src: &str, label: &str, width: usize, height: usize, params: &SkyAtmosphereParams, ms: Option<&LutImage>) -> Result<LutImage, String> {
    let (w, h) = (width as u32, height as u32);
    let mut idesc = wgpu::InstanceDescriptor::new_without_display_handle();
    idesc.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(idesc);
    let mut aopt = wgpu::RequestAdapterOptions::default();
    aopt.power_preference = wgpu::PowerPreference::HighPerformance;
    let adapter = pollster::block_on(instance.request_adapter(&aopt))
        .or_else(|_| pollster::block_on(instance.request_adapter(&Default::default())))
        .map_err(|e| format!("request_adapter: {e}"))?;
    let (dev, queue) = pollster::block_on(adapter.request_device(&Default::default())).map_err(|e| format!("request_device: {e}"))?;
    let mk = |label: &str, size: wgpu::Extent3d, usage: wgpu::TextureUsages| {
        dev.create_texture(&wgpu::TextureDescriptor { label: Some(label), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba32Float, usage, view_formats: &[] })
    };
    let tex_use = wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC;
    let out_tex = mk("sky_out", ext(w, h), tex_use);
    let out_view = out_tex.create_view(&Default::default());
    let pack = params.to_gpu_array();
    let pbuf = dev.create_buffer(&wgpu::BufferDescriptor { label: Some("sky_params"), size: (pack.len() * 4) as u64, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    queue.write_buffer(&pbuf, 0, bytemuck::cast_slice(&pack));
    let mut ms_view_holder = None;
    let mut ms_tex_holder = None;
    if let Some(ms_lut) = ms {
        let (mw, mh) = (ms_lut.width as u32, ms_lut.height as u32);
        let mtex = mk("sky_ms", ext(mw, mh), wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
        let mut bytes = Vec::with_capacity(ms_lut.data.len() * 16);
        for px in &ms_lut.data {
            bytes.extend(bytemuck::bytes_of(&[px[0], px[1], px[2], 1.0f32]));
        }
        let row = (mw as usize * 16).next_multiple_of(256).max(256);
        let mut padded = vec![0u8; row * mh as usize];
        for y in 0..mh as usize {
            padded[y * row..y * row + mw as usize * 16].copy_from_slice(&bytes[y * mw as usize * 16..(y + 1) * mw as usize * 16]);
        }
        queue.write_texture(wgpu::TexelCopyTextureInfo { texture: &mtex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All }, &padded, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(mh) }, ext(mw, mh));
        ms_view_holder = Some(mtex.create_view(&Default::default()));
        ms_tex_holder = Some(mtex);
    }
    let _ = &ms_tex_holder;
    let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(shader_src.into()) });
    let pipeline = dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some(label), layout: None, module: &module, entry_point: Some("main"), compilation_options: Default::default(), cache: None });
    let bgl = pipeline.get_bind_group_layout(0);
    let mut entries: Vec<wgpu::BindGroupEntry<'_>> = vec![wgpu::BindGroupEntry { binding: 0, resource: pbuf.as_entire_binding() }];
    if let Some(view) = &ms_view_holder {
        entries.push(wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) });
        entries.push(wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&out_view) });
    } else {
        entries.push(wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&out_view) });
    }
    let bg = dev.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("sky_bg"), layout: &bgl, entries: &entries });
    let padded_row = (w as usize * 16).next_multiple_of(256);
    let readback = dev.create_buffer(&wgpu::BufferDescriptor { label: Some("sky_read"), size: (padded_row * h as usize) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let mut encoder = dev.create_command_encoder(&Default::default());
    {
        let mut cp = encoder.begin_compute_pass(&Default::default());
        cp.set_pipeline(&pipeline);
        cp.set_bind_group(0, &bg, &[]);
        cp.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
    }
    encoder.copy_texture_to_buffer(wgpu::TexelCopyTextureInfo { texture: &out_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All }, wgpu::TexelCopyBufferInfo { buffer: &readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded_row as u32), rows_per_image: Some(h) } }, ext(w, h));
    let submission = queue.submit(Some(encoder.finish()));
    let slice = readback.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = dev.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: None });
    rx.recv().map_err(|e| e.to_string())?.map_err(|e| format!("map: {e}"))?;
    let mapped = slice.get_mapped_range().map_err(|e| e.to_string())?;
    let mut lut = LutImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let o = y * padded_row + x * 16;
            lut.data[y * width + x] = [f32::from_le_bytes(mapped[o..o + 4].try_into().unwrap()), f32::from_le_bytes(mapped[o + 4..o + 8].try_into().unwrap()), f32::from_le_bytes(mapped[o + 8..o + 12].try_into().unwrap())];
        }
    }
    drop(mapped);
    readback.unmap();
    Ok(lut)
}

/// GPU transmittance LUT (mirrors [`super::generate_transmittance_lut`]).
pub fn generate_transmittance_gpu(p: &SkyAtmosphereParams) -> Result<LutImage, String> {
    run_compute(&transmittance_wgsl(), "sky_transmittance", TRANSMITTANCE_WIDTH, TRANSMITTANCE_HEIGHT, p, None)
}
/// GPU multi-scattering LUT (mirrors [`super::generate_multi_scattering_lut`]).
pub fn generate_multi_scattering_gpu(p: &SkyAtmosphereParams) -> Result<LutImage, String> {
    run_compute(&multi_scattering_wgsl(), "sky_multi_scattering", MULTI_SCATTERING_WIDTH, MULTI_SCATTERING_HEIGHT, p, None)
}
/// GPU sky-view LUT sampling the CPU-generated MS LUT texture (mirrors
/// [`super::generate_sky_view_lut`] with the same MS data).
pub fn generate_sky_view_gpu(p: &SkyAtmosphereParams, ms: &LutImage) -> Result<LutImage, String> {
    run_compute(&sky_view_wgsl(), "sky_view", SKY_VIEW_WIDTH, SKY_VIEW_HEIGHT, p, Some(ms))
}

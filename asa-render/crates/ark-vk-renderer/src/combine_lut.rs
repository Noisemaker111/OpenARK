//! Stage V1 Test 2: standalone UE5 `CombineLUTs` verifier. Decodes captured
//! `.raw.bin`/`.meta.json`, builds/samples the 32^3 log-space LUT on CPU and
//! wgpu/Vulkan, scores LDR vs UE5. Mode A (captured LUT) is authoritative;
//! Mode B (generated filmic LUT) uses the exact UE5.8 ACES pipeline in
//! [`aces`] (transcribed from the captured pass-461 shader).

pub mod aces;
pub use aces::{film_tonemap, parse_film_settings_json, FilmSettings};

use std::sync::mpsc;

use wgpu::{Extent3d as Ext, TextureDimension as TexDim, TextureFormat as TexFmt, TextureUsages as TexUse};

pub const LUT_DIM: usize = 32;
pub const LUT_TEXELS: usize = LUT_DIM * LUT_DIM * LUT_DIM;
const LOG_GREY: f32 = 0.18;
const LOG_EXP_BIAS: f32 = 444.0 / 1023.0;
const LOG_RANGE: f32 = 14.0;

#[derive(Clone, Debug, PartialEq)]
pub struct RawMeta {
    pub dxgi_format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub row_pitch: usize,
    pub slice_pitch: usize,
    pub bytes_per_pixel: usize,
}

fn json_num(text: &str, key: &str) -> Option<f64> {
    let pat = format!("\"{key}\"");
    let after = &text[text.find(&pat)? + pat.len()..];
    let rest = after[after.find(':')? + 1..].trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | 'e' | 'E' | '+')))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

pub(crate) fn json_num_any(text: &str, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| json_num(text, k))
}

/// Parses the Test-1A `.meta.json` contract (manual scan, no new crates).
pub fn parse_meta_json(text: &str) -> Result<RawMeta, String> {
    let dxgi_format = json_num(text, "dxgi_format").ok_or("meta: missing dxgi_format")? as u32;
    let width = json_num(text, "width").ok_or("meta: missing width")? as u32;
    let height = json_num(text, "height").ok_or("meta: missing height")? as u32;
    let depth = json_num(text, "depth").unwrap_or(1.0) as u32;
    let bpp = json_num(text, "bytes_per_pixel")
        .map(|v| v as usize)
        .unwrap_or_else(|| bytes_per_pixel(dxgi_format).unwrap_or(4));
    let row_pitch = json_num(text, "row_pitch")
        .map(|v| v as usize)
        .unwrap_or(width as usize * bpp);
    let slice_pitch = json_num(text, "slice_pitch")
        .map(|v| v as usize)
        .unwrap_or(row_pitch * height as usize);
    if width == 0 || height == 0 || depth == 0 {
        return Err("meta: width/height/depth must be > 0".into());
    }
    Ok(RawMeta {
        dxgi_format,
        width,
        height,
        depth,
        row_pitch,
        slice_pitch,
        bytes_per_pixel: bpp,
    })
}

#[must_use]
pub fn bytes_per_pixel(format: u32) -> Option<usize> {
    Some(match format {
        2 => 16,
        10 => 8,
        24 | 26 | 28 | 29 | 87 | 91 => 4,
        _ => return None,
    })
}

pub fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let mant = (h & 0x3ff) as f32;
    sign * match exp {
        0 => mant / 1024.0 * 2f32.powi(-14),
        31 if mant == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + mant / 1024.0) * 2f32.powi(exp - 15),
    }
}

pub fn f32_to_f16(v: f32) -> u16 {
    if v.is_nan() {
        return 0x7e00;
    }
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x7f_ffff;
    let e = exp - 127 + 15;
    if exp == 255 || e >= 31 {
        sign | 0x7c00
    } else if e <= 0 {
        if e < -10 {
            sign
        } else {
            sign | (((mant | 0x80_0000) >> (14 - e)) & 0x3ff) as u16
        }
    } else {
        sign | ((e as u16) << 10) | ((mant >> 13) as u16)
    }
}

fn decode_wide(p: u32, mant_bits: u32) -> f32 {
    let exp = (p >> mant_bits) & 0x1f;
    let mant = p & ((1u32 << mant_bits) - 1);
    let scale = (1u32 << mant_bits) as f32;
    match exp {
        0 => mant as f32 / scale * 2f32.powi(-14),
        31 if mant == 0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + mant as f32 / scale) * 2f32.powi(exp as i32 - 15),
    }
}

/// Exact `r11g11b10_to_rgb` (R bits 31..21, G 20..10, B 9..0, bias 15).
#[must_use]
pub fn r11g11b10_to_rgb(w: u32) -> [f32; 3] {
    [
        decode_wide((w >> 21) & 0x7ff, 6),
        decode_wide((w >> 10) & 0x7ff, 6),
        decode_wide(w & 0x3ff, 5),
    ]
}

/// Exact `r10g10b10a2_to_rgba` (A bits 31..30, R 29..20, G 19..10, B 9..0).
#[must_use]
pub fn r10g10b10a2_to_rgba(w: u32) -> [f32; 4] {
    let d = |s: u32| ((w >> s) & 0x3ff) as f32 / 1023.0;
    [d(20), d(10), d(0), ((w >> 30) & 0x3) as f32 / 3.0]
}

#[must_use]
pub fn srgb_to_linear(s: f32) -> f32 {
    match s.clamp(0.0, 1.0) {
        x if x <= 0.04045 => x / 12.92,
        x => ((x + 0.055) / 1.055).powf(2.4),
    }
}

#[must_use]
pub fn linear_to_srgb(l: f32) -> f32 {
    match l.clamp(0.0, 1.0) {
        x if x <= 0.0031308 => x * 12.92,
        x => 1.055 * x.powf(1.0 / 2.4) - 0.055,
    }
}

fn decode_pixel(b: &[u8], format: u32) -> [f32; 4] {
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let f32_at = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u8n = |i: usize| f32::from(b[i]) / 255.0;
    match format {
        2 => [f32_at(0), f32_at(4), f32_at(8), f32_at(12)],
        10 => [0, 2, 4, 6].map(|o| f16_to_f32(u16::from_le_bytes(b[o..o + 2].try_into().unwrap()))),
        24 => r10g10b10a2_to_rgba(u32_at(0)),
        26 => {
            let c = r11g11b10_to_rgb(u32_at(0));
            [c[0], c[1], c[2], 1.0]
        }
        28 => [u8n(0), u8n(1), u8n(2), u8n(3)],
        29 => [0, 1, 2, 3].map(|i| srgb_to_linear(u8n(i))),
        87 => [u8n(2), u8n(1), u8n(0), u8n(3)],
        91 => [2, 1, 0, 3].map(|i| srgb_to_linear(u8n(i))),
        _ => [0.0, 0.0, 0.0, 1.0],
    }
}

/// Decodes respecting `row_pitch`/`slice_pitch` (slice-major, row, column).
pub fn decode_raw(bytes: &[u8], meta: &RawMeta) -> Result<Vec<[f32; 4]>, String> {
    let bpp =
        bytes_per_pixel(meta.dxgi_format).ok_or_else(|| format!("unsupported dxgi_format {}", meta.dxgi_format))?;
    let need = meta.slice_pitch * (meta.depth.saturating_sub(1) as usize)
        + meta.row_pitch * (meta.height.saturating_sub(1) as usize)
        + meta.width as usize * bpp;
    if bytes.len() < need {
        return Err(format!(
            "raw {}B < required {}B for {}x{}x{} fmt {}",
            bytes.len(),
            need,
            meta.width,
            meta.height,
            meta.depth,
            meta.dxgi_format
        ));
    }
    let mut out = Vec::with_capacity(meta.width as usize * meta.height as usize * meta.depth as usize);
    for z in 0..meta.depth as usize {
        for y in 0..meta.height as usize {
            let row = z * meta.slice_pitch + y * meta.row_pitch;
            for x in 0..meta.width as usize {
                let o = row + x * bpp;
                out.push(decode_pixel(&bytes[o..o + bpp], meta.dxgi_format));
            }
        }
    }
    Ok(out)
}

/// UE5 `LinToLog`: `saturate(log2(x/0.18)/14 + 444/1023)` (`TonemapCommon.ush`).
#[must_use]
pub fn lin_to_log(x: f32) -> f32 {
    if x <= 0.0 {
        0.0
    } else {
        ((x / LOG_GREY).log2() / LOG_RANGE + LOG_EXP_BIAS).clamp(0.0, 1.0)
    }
}

/// UE5 `LogToLin`: inverse of [`lin_to_log`].
#[must_use]
pub fn log_to_lin(y: f32) -> f32 {
    ((y.clamp(0.0, 1.0) - LOG_EXP_BIAS) * LOG_RANGE).exp2() * LOG_GREY
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LutEncoding {
    Ue5Log,
    Srgb,
    Linear,
}

impl LutEncoding {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ue5-log" | "ue5log" | "log" => Some(Self::Ue5Log),
            "srgb" => Some(Self::Srgb),
            "linear" => Some(Self::Linear),
            _ => None,
        }
    }
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ue5Log => "ue5-log",
            Self::Srgb => "srgb",
            Self::Linear => "linear",
        }
    }
    #[must_use]
    pub fn code(self) -> u32 {
        match self {
            Self::Ue5Log => 0,
            Self::Srgb => 1,
            Self::Linear => 2,
        }
    }
}

#[must_use]
pub fn encode_rgb(rgb: [f32; 3], enc: LutEncoding) -> [f32; 3] {
    rgb.map(|c| match enc {
        LutEncoding::Ue5Log => lin_to_log(c),
        LutEncoding::Srgb => linear_to_srgb(c),
        LutEncoding::Linear => c.clamp(0.0, 1.0),
    })
}

#[must_use]
pub fn decode_rgb(uvw: [f32; 3], enc: LutEncoding) -> [f32; 3] {
    uvw.map(|c| match enc {
        LutEncoding::Ue5Log => log_to_lin(c),
        LutEncoding::Srgb => srgb_to_linear(c),
        LutEncoding::Linear => c.clamp(0.0, 1.0),
    })
}

const SRGB_TO_XYZ: [[f32; 3]; 3] = [
    [0.4124, 0.3576, 0.1805],
    [0.2126, 0.7152, 0.0722],
    [0.0193, 0.1192, 0.9505],
];

pub(crate) fn mul3(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// Builds 32^3 LUT texels (x=R, y=G, z=B) storing linear tonemapped color.
#[must_use]
pub fn build_lut(pp: &FilmSettings, enc: LutEncoding) -> Vec<f32> {
    let mut lut = vec![0f32; LUT_TEXELS * 4];
    for (idx, texel) in lut.chunks_exact_mut(4).enumerate() {
        let (bz, rem) = (idx / (LUT_DIM * LUT_DIM), idx % (LUT_DIM * LUT_DIM));
        let uvw = [rem % LUT_DIM, rem / LUT_DIM, bz].map(|i| i as f32 / (LUT_DIM - 1) as f32);
        texel[0..3].copy_from_slice(&film_tonemap(decode_rgb(uvw, enc), pp));
        texel[3] = 1.0;
    }
    lut
}

/// CPU trilinear sample mirroring `UVW*(31/32)+0.5/32` hardware filtering.
#[must_use]
pub fn sample_lut_cpu(lut: &[f32], uvw: [f32; 3]) -> [f32; 4] {
    let p = uvw.map(|c| c.clamp(0.0, 1.0) * (LUT_DIM - 1) as f32);
    let lo = p.map(|c| (c.floor() as usize).min(LUT_DIM - 1));
    let hi = lo.map(|i| (i + 1).min(LUT_DIM - 1));
    let f = [p[0] - lo[0] as f32, p[1] - lo[1] as f32, p[2] - lo[2] as f32];
    let mut out = [0f32; 4];
    for dz in 0..2 {
        for dy in 0..2 {
            for dx in 0..2 {
                let (x, y, z) = ([lo[0], hi[0]][dx], [lo[1], hi[1]][dy], [lo[2], hi[2]][dz]);
                let idx = ((z * LUT_DIM + y) * LUT_DIM + x) * 4;
                let w = [f[0], 1.0 - f[0]][1 - dx] * [f[1], 1.0 - f[1]][1 - dy] * [f[2], 1.0 - f[2]][1 - dz];
                for c in 0..4 {
                    out[c] += lut[idx + c] * w;
                }
            }
        }
    }
    out
}

fn lut_byte(v: f32, lut_output_srgb: bool) -> u8 {
    let s = if lut_output_srgb {
        v.clamp(0.0, 1.0)
    } else {
        linear_to_srgb(v)
    };
    (s * 255.0).round_ties_even().clamp(0.0, 255.0) as u8
}

/// CPU reference apply: HDR RGBA f32 texels -> LDR RGBA8 bytes.
#[must_use]
pub fn apply_lut_cpu(hdr: &[[f32; 4]], lut: &[f32], enc: LutEncoding, exposure_mult: f32, out_srgb: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(hdr.len() * 4);
    for px in hdr {
        let uvw = encode_rgb(
            [px[0] * exposure_mult, px[1] * exposure_mult, px[2] * exposure_mult],
            enc,
        );
        let c = sample_lut_cpu(lut, uvw);
        out.extend([
            lut_byte(c[0], out_srgb),
            lut_byte(c[1], out_srgb),
            lut_byte(c[2], out_srgb),
            255,
        ]);
    }
    out
}

pub const WGSL_COMBINE_LUT: &str = r#"
struct Params { exposure: f32, lut_output_srgb: u32, encoding: u32, _pad: u32 }
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var hdr_tex: texture_2d<f32>;
@group(0) @binding(2) var lut_tex: texture_3d<f32>;
fn lin_to_log(x: f32) -> f32 { return clamp(log2(max(x, 1e-6) / 0.18) / 14.0 + 444.0 / 1023.0, 0.0, 1.0); }
fn lin_to_srgb(x: f32) -> f32 { let l = clamp(x, 0.0, 1.0); return select(1.055 * exp2(log2(max(l, 1e-9)) / 2.4) - 0.055, l * 12.92, l <= 0.0031308); }
fn encode(c: vec3<f32>) -> vec3<f32> {
    if (params.encoding == 0u) { return vec3<f32>(lin_to_log(c.x), lin_to_log(c.y), lin_to_log(c.z)); }
    if (params.encoding == 1u) { return vec3<f32>(lin_to_srgb(c.x), lin_to_srgb(c.y), lin_to_srgb(c.z)); }
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}
@vertex fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment fn fs_main(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let hdr = textureLoad(hdr_tex, vec2<i32>(i32(frag.x), i32(frag.y)), 0).rgb * params.exposure;
    // Manual fp32 trilinear (UVW*(31/32)+0.5/32 texel-center mapping): NVIDIA fp16
    // hardware filtering deviates ~0.3 LSB, exceeding the SSIM>0.9999 gate.
    let p = clamp(encode(hdr), vec3<f32>(0.0), vec3<f32>(1.0)) * 31.0;
    let base = min(vec3<i32>(p), vec3<i32>(30, 30, 30));
    let f = p - vec3<f32>(base);
    var col = vec3<f32>(0.0);
    for (var dz = 0u; dz < 2u; dz++) {
        for (var dy = 0u; dy < 2u; dy++) {
            for (var dx = 0u; dx < 2u; dx++) {
                let c = textureLoad(lut_tex, base + vec3<i32>(i32(dx), i32(dy), i32(dz)), 0).rgb;
                let w = select(1.0 - f.x, f.x, dx == 1u) * select(1.0 - f.y, f.y, dy == 1u) * select(1.0 - f.z, f.z, dz == 1u);
                col += c * w;
            }
        }
    }
    if (params.lut_output_srgb == 0u) { col = vec3<f32>(lin_to_srgb(col.x), lin_to_srgb(col.y), lin_to_srgb(col.z)); }
    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

fn f16_bytes(texels: &[[f32; 4]]) -> Vec<u8> {
    texels
        .iter()
        .flat_map(|p| p.iter().flat_map(|c| f32_to_f16(*c).to_le_bytes()))
        .collect()
}

fn ext(w: u32, h: u32, d: u32) -> Ext {
    Ext {
        width: w,
        height: h,
        depth_or_array_layers: d,
    }
}

fn mk_tex(dev: &wgpu::Device, label: &str, size: Ext, dim: TexDim, fmt: TexFmt, usage: TexUse) -> wgpu::Texture {
    let d = wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: dim,
        format: fmt,
        usage,
        view_formats: &[],
    };
    dev.create_texture(&d)
}

fn bg_entry<'a>(binding: u32, resource: wgpu::BindingResource<'a>) -> wgpu::BindGroupEntry<'a> {
    wgpu::BindGroupEntry { binding, resource }
}

fn copy_tex_info<'a>(texture: &'a wgpu::Texture) -> wgpu::TexelCopyTextureInfo<'a> {
    wgpu::TexelCopyTextureInfo {
        texture,
        mip_level: 0,
        origin: wgpu::Origin3d::ZERO,
        aspect: wgpu::TextureAspect::All,
    }
}

/// Runs `WGSL_COMBINE_LUT` on headless wgpu (Vulkan), returns RGBA8 bytes.
pub fn run_lut_gpu(
    hdr: &[[f32; 4]],
    width: u32,
    height: u32,
    lut: &[f32],
    enc: LutEncoding,
    exposure: f32,
    out_srgb: bool,
) -> Result<Vec<u8>, String> {
    if lut.len() != LUT_TEXELS * 4 {
        return Err(format!("lut texels {} != {LUT_TEXELS}", lut.len() / 4));
    }
    let mut idesc = wgpu::InstanceDescriptor::new_without_display_handle();
    idesc.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(idesc);
    let mut aopt = wgpu::RequestAdapterOptions::default();
    aopt.power_preference = wgpu::PowerPreference::HighPerformance;
    let adapter = pollster::block_on(instance.request_adapter(&aopt))
        .or_else(|_| pollster::block_on(instance.request_adapter(&Default::default())))
        .map_err(|e| format!("request_adapter: {e}"))?;
    let (dev, queue) =
        pollster::block_on(adapter.request_device(&Default::default())).map_err(|e| format!("request_device: {e}"))?;
    let size = ext(width, height, 1);
    let ht = mk_tex(
        &dev,
        "hdr",
        size,
        TexDim::D2,
        TexFmt::Rgba16Float,
        TexUse::TEXTURE_BINDING | TexUse::COPY_DST,
    );
    let row16 = (width as usize * 8).next_multiple_of(256).max(256);
    let mut padded = vec![0u8; row16 * height as usize];
    let raw16 = f16_bytes(hdr);
    for y in 0..height as usize {
        padded[y * row16..y * row16 + width as usize * 8]
            .copy_from_slice(&raw16[y * width as usize * 8..(y + 1) * width as usize * 8]);
    }
    let lay = |bpr: u32, rpi: u32| wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(bpr),
        rows_per_image: Some(rpi),
    };
    queue.write_texture(copy_tex_info(&ht), &padded, lay(row16 as u32, height), size);
    let ltels: Vec<[f32; 4]> = lut.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
    let lut_size = ext(32, 32, 32);
    let lt = mk_tex(
        &dev,
        "lut32",
        lut_size,
        TexDim::D3,
        TexFmt::Rgba16Float,
        TexUse::TEXTURE_BINDING | TexUse::COPY_DST,
    );
    queue.write_texture(copy_tex_info(&lt), &f16_bytes(&ltels), lay(32 * 8, 32), lut_size);
    let ot = mk_tex(
        &dev,
        "out",
        size,
        TexDim::D2,
        TexFmt::Rgba8Unorm,
        TexUse::RENDER_ATTACHMENT | TexUse::COPY_SRC,
    );
    let out_view = ot.create_view(&Default::default());
    let hdr_view = ht.create_view(&Default::default());
    let mut vdesc = wgpu::TextureViewDescriptor::default();
    vdesc.dimension = Some(wgpu::TextureViewDimension::D3);
    let lut_view = lt.create_view(&vdesc);
    let bdesc = wgpu::BufferDescriptor {
        label: Some("params"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    };
    let param_buf = dev.create_buffer(&bdesc);
    let pdata = [exposure.to_bits(), u32::from(out_srgb), enc.code(), 0];
    queue.write_buffer(&param_buf, 0, bytemuck::bytes_of(&pdata));
    let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("WGSL_COMBINE_LUT"),
        source: wgpu::ShaderSource::Wgsl(WGSL_COMBINE_LUT.into()),
    });
    let tgt = wgpu::ColorTargetState {
        format: TexFmt::Rgba8Unorm,
        blend: None,
        write_mask: wgpu::ColorWrites::ALL,
    };
    let targets = [Some(tgt)];
    let vst = wgpu::VertexState {
        module: &module,
        entry_point: Some("vs_main"),
        compilation_options: Default::default(),
        buffers: &[],
    };
    let fst = wgpu::FragmentState {
        module: &module,
        entry_point: Some("fs_main"),
        compilation_options: Default::default(),
        targets: &targets,
    };
    let pdesc = wgpu::RenderPipelineDescriptor {
        label: Some("combine_lut"),
        layout: None,
        vertex: vst,
        fragment: Some(fst),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    };
    let pipeline = dev.create_render_pipeline(&pdesc);
    let bgl = pipeline.get_bind_group_layout(0);
    let mut bgdesc = wgpu::BindGroupDescriptor {
        label: Some("bg"),
        layout: &bgl,
        entries: &[],
    };
    let entries = [
        bg_entry(0, param_buf.as_entire_binding()),
        bg_entry(1, wgpu::BindingResource::TextureView(&hdr_view)),
        bg_entry(2, wgpu::BindingResource::TextureView(&lut_view)),
    ];
    bgdesc.entries = &entries;
    let bg = dev.create_bind_group(&bgdesc);
    let padded_row = (width as usize * 4).next_multiple_of(256);
    let rdesc = wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (padded_row * height as usize) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    };
    let readback = dev.create_buffer(&rdesc);
    let mut encoder = dev.create_command_encoder(&Default::default());
    {
        let att = wgpu::RenderPassColorAttachment {
            view: &out_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        };
        let atts = [Some(att)];
        let rpdesc = wgpu::RenderPassDescriptor {
            label: Some("pass"),
            color_attachments: &atts,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        };
        let mut rp = encoder.begin_render_pass(&rpdesc);
        rp.set_pipeline(&pipeline);
        rp.set_bind_group(0, &bg, &[]);
        rp.draw(0..3, 0..1);
    }
    let copy_info = wgpu::TexelCopyBufferInfo {
        buffer: &readback,
        layout: lay(padded_row as u32, height),
    };
    encoder.copy_texture_to_buffer(copy_tex_info(&ot), copy_info, size);
    let submission = queue.submit(Some(encoder.finish()));
    let slice = readback.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = dev.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: None,
    });
    rx.recv().map_err(|e| e.to_string())?.map_err(|e| format!("map: {e}"))?;
    let mapped = slice.get_mapped_range().map_err(|e| e.to_string())?;
    let mut rgba = vec![0u8; width as usize * 4 * height as usize];
    for y in 0..height as usize {
        rgba[y * width as usize * 4..(y + 1) * width as usize * 4]
            .copy_from_slice(&mapped[y * padded_row..y * padded_row + width as usize * 4]);
    }
    drop(mapped);
    readback.unmap();
    Ok(rgba)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageScore {
    pub mean_de: f32,
    pub p95_de: f32,
    pub max_de: f32,
    pub ssim: f32,
}

impl ImageScore {
    #[must_use]
    pub fn gate_pass(self) -> bool {
        self.mean_de < 1.0 && self.ssim >= 0.995
    }
}

fn lum(img: &[u8], i: usize) -> f32 {
    (0.299 * img[i * 4] as f32 + 0.587 * img[i * 4 + 1] as f32 + 0.114 * img[i * 4 + 2] as f32) / 255.0
}

fn to_lab(px: &[u8]) -> [f32; 3] {
    let lin = [0, 1, 2].map(|i| srgb_to_linear(px[i] as f32 / 255.0));
    let xyz = mul3(SRGB_TO_XYZ, lin);
    let f = |t: f32| match t {
        x if x > 0.008856 => x.cbrt(),
        x => 7.787 * x + 16.0 / 116.0,
    };
    let (fx, fy, fz) = (f(xyz[0] / 0.95047), f(xyz[1]), f(xyz[2] / 1.08883));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Scores RGBA8 pair: CIE76 ΔE (sRGB->CIELAB D65) + mean 8x8-block SSIM.
pub fn score_images(a: &[u8], b: &[u8], width: u32, height: u32) -> Result<ImageScore, String> {
    let (w, h) = (width as usize, height as usize);
    if a.len() < w * h * 4 || b.len() < w * h * 4 {
        return Err("score: image buffer too small".into());
    }
    let mut des = Vec::with_capacity(w * h);
    for i in 0..w * h {
        let (la, lb) = (to_lab(&a[i * 4..]), to_lab(&b[i * 4..]));
        des.push(((la[0] - lb[0]).powi(2) + (la[1] - lb[1]).powi(2) + (la[2] - lb[2]).powi(2)).sqrt());
    }
    let mut sorted = des.clone();
    sorted.sort_by(|x, y| x.total_cmp(y));
    let mean_de = des.iter().sum::<f32>() / des.len().max(1) as f32;
    let p95_de = sorted[((sorted.len().saturating_sub(1)) as f32 * 0.95) as usize];
    let (c1, c2) = (0.01f32.powi(2), 0.03f32.powi(2));
    let (mut ssim_sum, mut blocks) = (0f32, 0u32);
    for by in (0..h).step_by(8) {
        for bx in (0..w).step_by(8) {
            let mut s = [0f32; 5];
            for y in by..(by + 8).min(h) {
                for x in bx..(bx + 8).min(w) {
                    let i = y * w + x;
                    let (va, vb) = (lum(a, i), lum(b, i));
                    for (slot, v) in s.iter_mut().zip([va, vb, va * va, vb * vb, va * vb]) {
                        *slot += v;
                    }
                }
            }
            let n = (((bx + 8).min(w) - bx) * ((by + 8).min(h) - by)) as f32;
            let (ma, mb) = (s[0] / n, s[1] / n);
            let (va, vb) = ((s[2] / n - ma * ma).max(0.0), (s[3] / n - mb * mb).max(0.0));
            let cov = (s[4] / n - ma * mb).clamp(-(va * vb).sqrt(), (va * vb).sqrt());
            ssim_sum += ((2.0 * ma * mb + c1) * (2.0 * cov + c2)) / ((ma * ma + mb * mb + c1) * (va + vb + c2));
            blocks += 1;
        }
    }
    Ok(ImageScore {
        mean_de,
        p95_de,
        max_de: *sorted.last().unwrap_or(&0.0),
        ssim: if blocks > 0 { ssim_sum / blocks as f32 } else { 1.0 },
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResidualReport {
    pub score: ImageScore,
    /// Mean signed error (a - b) per RGB channel, sRGB units (0..1).
    pub bias_rgb: [f32; 3],
    /// Mean signed luma error per reference-luminance bucket [dark, mid, bright].
    pub bucket_bias: [f32; 3],
    pub bucket_counts: [u32; 3],
}

/// Scores RGBA8 pair plus per-channel / per-brightness signed residual bias,
/// so spline-math error is separable from ASA post-process overrides.
pub fn residual_report(a: &[u8], b: &[u8], width: u32, height: u32) -> Result<ResidualReport, String> {
    let score = score_images(a, b, width, height)?;
    let (w, h) = (width as usize, height as usize);
    let mut bias = [0f64; 3];
    let mut bucket = [0f64; 3];
    let mut counts = [0u32; 3];
    for i in 0..w * h {
        for c in 0..3 {
            bias[c] += (a[i * 4 + c] as f64 - b[i * 4 + c] as f64) / 255.0;
        }
        let lb = lum(b, i);
        let bk = if lb < 0.25 {
            0
        } else if lb < 0.75 {
            1
        } else {
            2
        };
        bucket[bk] += (lum(a, i) - lb) as f64;
        counts[bk] += 1;
    }
    let n = (w * h).max(1) as f64;
    Ok(ResidualReport {
        score,
        bias_rgb: bias.map(|v| (v / n) as f32),
        bucket_bias: [0, 1, 2].map(|k| {
            if counts[k] > 0 {
                (bucket[k] / counts[k] as f64) as f32
            } else {
                0.0
            }
        }),
        bucket_counts: counts,
    })
}

#[cfg(test)]
mod tests;

//! Pure bounds-checked D3D12 `D3D12_PIPELINE_STATE_STREAM_DESC` subobject decoder
//! plus Win64 compile-time ABI assertions and `D3D12_*_DESC` conversion helpers.

use std::fmt;

use super::container::{read_f32_le, read_i32_le, read_u32_le, read_u64_le};

const MAX_STREAM_SUBOBJECTS: usize = 128;

/// Standard `D3D12_PIPELINE_STATE_SUBOBJECT_TYPE` discriminants (`d3d12.h`).
pub mod subobject_type {
    pub const ROOT_SIGNATURE: u32 = 0;
    pub const VS: u32 = 1;
    pub const PS: u32 = 2;
    pub const DS: u32 = 3;
    pub const HS: u32 = 4;
    pub const GS: u32 = 5;
    pub const CS: u32 = 6;
    pub const STREAM_OUTPUT: u32 = 7;
    pub const BLEND: u32 = 8;
    pub const SAMPLE_MASK: u32 = 9;
    pub const RASTERIZER: u32 = 10;
    pub const DEPTH_STENCIL: u32 = 11;
    pub const INPUT_LAYOUT: u32 = 12;
    pub const IB_STRIP_CUT_VALUE: u32 = 13;
    pub const PRIMITIVE_TOPOLOGY: u32 = 14;
    pub const RENDER_TARGET_FORMATS: u32 = 15;
    pub const DEPTH_STENCIL_FORMAT: u32 = 16;
    pub const SAMPLE_DESC: u32 = 17;
    pub const NODE_MASK: u32 = 18;
    pub const CACHED_PSO: u32 = 19;
    pub const FLAGS: u32 = 20;
    pub const DEPTH_STENCIL1: u32 = 21;
    pub const VIEW_INSTANCING: u32 = 22;
    pub const AS: u32 = 24;
    pub const MS: u32 = 25;
    pub const DEPTH_STENCIL2: u32 = 26;
    pub const RASTERIZER1: u32 = 27;
    pub const RASTERIZER2: u32 = 28;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShaderBytecodeRef {
    pub ptr: u64,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderTargetBlendSummary {
    pub blend_enable: bool,
    pub logic_op_enable: bool,
    pub src_blend: u32,
    pub dest_blend: u32,
    pub blend_op: u32,
    pub src_blend_alpha: u32,
    pub dest_blend_alpha: u32,
    pub blend_op_alpha: u32,
    pub logic_op: u32,
    pub write_mask: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlendStateSummary {
    pub alpha_to_coverage_enable: bool,
    pub independent_blend_enable: bool,
    pub render_targets: [RenderTargetBlendSummary; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RasterizerStateSummary {
    pub fill_mode: u32,
    pub cull_mode: u32,
    pub front_counter_clockwise: bool,
    pub depth_bias: f32,
    pub depth_bias_clamp: f32,
    pub slope_scaled_depth_bias: f32,
    pub depth_clip_enable: bool,
    pub multisample_enable: bool,
    pub antialiased_line_enable: bool,
    pub forced_sample_count: u32,
    pub conservative_raster: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthStencilStateSummary {
    pub depth_enable: bool,
    pub depth_write_mask: u32,
    pub depth_func: u32,
    pub stencil_enable: bool,
    pub stencil_read_mask: u8,
    pub stencil_write_mask: u8,
    pub depth_bounds_test_enable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SampleDescSummary {
    pub count: u32,
    pub quality: u32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecodedPipelineStream {
    pub root_signature_ptr: Option<u64>,
    pub vs: Option<ShaderBytecodeRef>,
    pub ps: Option<ShaderBytecodeRef>,
    pub ds: Option<ShaderBytecodeRef>,
    pub hs: Option<ShaderBytecodeRef>,
    pub gs: Option<ShaderBytecodeRef>,
    pub cs: Option<ShaderBytecodeRef>,
    pub as_shader: Option<ShaderBytecodeRef>,
    pub ms: Option<ShaderBytecodeRef>,
    pub blend: Option<BlendStateSummary>,
    pub sample_mask: Option<u32>,
    pub rasterizer: Option<RasterizerStateSummary>,
    pub depth_stencil: Option<DepthStencilStateSummary>,
    pub input_element_count: Option<u32>,
    pub ib_strip_cut_value: Option<u32>,
    pub primitive_topology_type: Option<u32>,
    pub rt_formats: Vec<u32>,
    pub dsv_format: Option<u32>,
    pub sample_desc: Option<SampleDescSummary>,
    pub node_mask: Option<u32>,
    pub flags: Option<u32>,
    pub subobject_count: usize,
    pub stopped_at_unknown_type: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDecodeError {
    TruncatedHeader { offset: usize, stream_len: usize },
    TruncatedSubobject {
        subobject_type: u32,
        offset: usize,
        needed: usize,
        stream_len: usize,
    },
    TooManySubobjects,
}

impl fmt::Display for StreamDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { offset, stream_len } => {
                write!(f, "stream header truncated at {offset}/{stream_len}")
            }
            Self::TruncatedSubobject {
                subobject_type,
                offset,
                needed,
                stream_len,
            } => write!(
                f,
                "subobject type {subobject_type} at {offset} needs {needed} bytes (len {stream_len})"
            ),
            Self::TooManySubobjects => write!(f, "pipeline state stream exceeded subobject cap"),
        }
    }
}

impl std::error::Error for StreamDecodeError {}

#[inline]
const fn align_up(val: usize, align: usize) -> usize {
    (val + (align - 1)) & !(align - 1)
}

fn parse_blend_desc_bytes(b: &[u8]) -> Option<BlendStateSummary> {
    if b.len() < 328 {
        return None;
    }
    let alpha_to_coverage_enable = read_i32_le(b, 0)? != 0;
    let independent_blend_enable = read_i32_le(b, 4)? != 0;
    let mut render_targets = [RenderTargetBlendSummary::default(); 8];
    for (i, rt) in render_targets.iter_mut().enumerate() {
        let base = 8 + i * 40;
        *rt = RenderTargetBlendSummary {
            blend_enable: read_i32_le(b, base)? != 0,
            logic_op_enable: read_i32_le(b, base + 4)? != 0,
            src_blend: read_u32_le(b, base + 8)?,
            dest_blend: read_u32_le(b, base + 12)?,
            blend_op: read_u32_le(b, base + 16)?,
            src_blend_alpha: read_u32_le(b, base + 20)?,
            dest_blend_alpha: read_u32_le(b, base + 24)?,
            blend_op_alpha: read_u32_le(b, base + 28)?,
            logic_op: read_u32_le(b, base + 32)?,
            write_mask: *b.get(base + 36)?,
        };
    }
    Some(BlendStateSummary {
        alpha_to_coverage_enable,
        independent_blend_enable,
        render_targets,
    })
}

fn parse_rasterizer_desc_bytes(
    b: &[u8],
    depth_bias_is_float: bool,
) -> Option<RasterizerStateSummary> {
    if b.len() < 44 {
        return None;
    }
    let depth_bias = if depth_bias_is_float {
        read_f32_le(b, 12)?
    } else {
        read_i32_le(b, 12)? as f32
    };
    Some(RasterizerStateSummary {
        fill_mode: read_u32_le(b, 0)?,
        cull_mode: read_u32_le(b, 4)?,
        front_counter_clockwise: read_i32_le(b, 8)? != 0,
        depth_bias,
        depth_bias_clamp: read_f32_le(b, 16)?,
        slope_scaled_depth_bias: read_f32_le(b, 20)?,
        depth_clip_enable: read_i32_le(b, 24)? != 0,
        multisample_enable: read_i32_le(b, 28)? != 0,
        antialiased_line_enable: read_i32_le(b, 32)? != 0,
        forced_sample_count: read_u32_le(b, 36)?,
        conservative_raster: read_u32_le(b, 40)?,
    })
}

fn parse_rasterizer_desc2_bytes(b: &[u8]) -> Option<RasterizerStateSummary> {
    if b.len() < 40 {
        return None;
    }
    let line_mode = read_u32_le(b, 28)?;
    Some(RasterizerStateSummary {
        fill_mode: read_u32_le(b, 0)?,
        cull_mode: read_u32_le(b, 4)?,
        front_counter_clockwise: read_i32_le(b, 8)? != 0,
        depth_bias: read_f32_le(b, 12)?,
        depth_bias_clamp: read_f32_le(b, 16)?,
        slope_scaled_depth_bias: read_f32_le(b, 20)?,
        depth_clip_enable: read_i32_le(b, 24)? != 0,
        multisample_enable: line_mode == 1,
        antialiased_line_enable: line_mode == 2,
        forced_sample_count: read_u32_le(b, 32)?,
        conservative_raster: read_u32_le(b, 36)?,
    })
}

fn parse_depth_stencil_desc_bytes(
    b: &[u8],
    has_depth_bounds: bool,
) -> Option<DepthStencilStateSummary> {
    let min_len = if has_depth_bounds { 56 } else { 52 };
    if b.len() < min_len {
        return None;
    }
    Some(DepthStencilStateSummary {
        depth_enable: read_i32_le(b, 0)? != 0,
        depth_write_mask: read_u32_le(b, 4)?,
        depth_func: read_u32_le(b, 8)?,
        stencil_enable: read_i32_le(b, 12)? != 0,
        stencil_read_mask: *b.get(16)?,
        stencil_write_mask: *b.get(17)?,
        depth_bounds_test_enable: if has_depth_bounds {
            read_i32_le(b, 52)? != 0
        } else {
            false
        },
    })
}

fn parse_depth_stencil_desc2_bytes(b: &[u8]) -> Option<DepthStencilStateSummary> {
    if b.len() < 60 {
        return None;
    }
    Some(DepthStencilStateSummary {
        depth_enable: read_i32_le(b, 0)? != 0,
        depth_write_mask: read_u32_le(b, 4)?,
        depth_func: read_u32_le(b, 8)?,
        stencil_enable: read_i32_le(b, 12)? != 0,
        stencil_read_mask: *b.get(32)?,
        stencil_write_mask: *b.get(33)?,
        depth_bounds_test_enable: read_i32_le(b, 56)? != 0,
    })
}

/// Decodes a 64-bit D3D12 `D3D12_PIPELINE_STATE_STREAM_DESC` subobject byte stream in pure,
/// bounds-checked Rust.
pub fn decode_pipeline_state_stream(
    stream: &[u8],
) -> Result<DecodedPipelineStream, StreamDecodeError> {
    let mut out = DecodedPipelineStream::default();
    let mut cursor = 0usize;

    while cursor < stream.len() {
        cursor = align_up(cursor, 8);
        if cursor >= stream.len() {
            break;
        }
        if out.subobject_count >= MAX_STREAM_SUBOBJECTS {
            return Err(StreamDecodeError::TooManySubobjects);
        }
        let Some(ty) = read_u32_le(stream, cursor) else {
            return Err(StreamDecodeError::TruncatedHeader {
                offset: cursor,
                stream_len: stream.len(),
            });
        };

        let layout: Option<(usize, usize)> = match ty {
            subobject_type::ROOT_SIGNATURE => Some((8, 8)),
            subobject_type::VS
            | subobject_type::PS
            | subobject_type::DS
            | subobject_type::HS
            | subobject_type::GS
            | subobject_type::CS
            | subobject_type::AS
            | subobject_type::MS
            | subobject_type::INPUT_LAYOUT
            | subobject_type::CACHED_PSO => Some((8, 16)),
            subobject_type::STREAM_OUTPUT => Some((8, 32)),
            subobject_type::VIEW_INSTANCING => Some((8, 24)),
            subobject_type::BLEND => Some((4, 328)),
            subobject_type::RASTERIZER | subobject_type::RASTERIZER1 => Some((4, 44)),
            subobject_type::RASTERIZER2 => Some((4, 40)),
            subobject_type::DEPTH_STENCIL => Some((4, 52)),
            subobject_type::DEPTH_STENCIL1 => Some((4, 56)),
            subobject_type::DEPTH_STENCIL2 => Some((4, 60)),
            subobject_type::RENDER_TARGET_FORMATS => Some((4, 36)),
            subobject_type::SAMPLE_DESC => Some((4, 8)),
            subobject_type::SAMPLE_MASK
            | subobject_type::IB_STRIP_CUT_VALUE
            | subobject_type::PRIMITIVE_TOPOLOGY
            | subobject_type::DEPTH_STENCIL_FORMAT
            | subobject_type::NODE_MASK
            | subobject_type::FLAGS => Some((4, 4)),
            _ => None,
        };

        let Some((inner_align, inner_size)) = layout else {
            out.stopped_at_unknown_type = Some(ty);
            break;
        };

        let inner_start = align_up(cursor + 4, inner_align);
        let Some(inner_end) = inner_start.checked_add(inner_size) else {
            return Err(StreamDecodeError::TruncatedSubobject {
                subobject_type: ty,
                offset: cursor,
                needed: inner_size,
                stream_len: stream.len(),
            });
        };
        if inner_end > stream.len() {
            return Err(StreamDecodeError::TruncatedSubobject {
                subobject_type: ty,
                offset: cursor,
                needed: inner_end - cursor,
                stream_len: stream.len(),
            });
        }
        let payload = &stream[inner_start..inner_end];

        match ty {
            subobject_type::ROOT_SIGNATURE => {
                let ptr = read_u64_le(payload, 0).unwrap_or(0);
                if ptr != 0 {
                    out.root_signature_ptr = Some(ptr);
                }
            }
            subobject_type::VS
            | subobject_type::PS
            | subobject_type::DS
            | subobject_type::HS
            | subobject_type::GS
            | subobject_type::CS
            | subobject_type::AS
            | subobject_type::MS => {
                let ptr = read_u64_le(payload, 0).unwrap_or(0);
                let len = read_u64_le(payload, 8).unwrap_or(0) as usize;
                let sref = if ptr != 0 && len > 0 {
                    Some(ShaderBytecodeRef { ptr, len })
                } else {
                    None
                };
                match ty {
                    subobject_type::VS => out.vs = sref,
                    subobject_type::PS => out.ps = sref,
                    subobject_type::DS => out.ds = sref,
                    subobject_type::HS => out.hs = sref,
                    subobject_type::GS => out.gs = sref,
                    subobject_type::CS => out.cs = sref,
                    subobject_type::AS => out.as_shader = sref,
                    subobject_type::MS => out.ms = sref,
                    _ => {}
                }
            }
            subobject_type::BLEND => out.blend = parse_blend_desc_bytes(payload),
            subobject_type::SAMPLE_MASK => out.sample_mask = read_u32_le(payload, 0),
            subobject_type::RASTERIZER => out.rasterizer = parse_rasterizer_desc_bytes(payload, false),
            subobject_type::RASTERIZER1 => out.rasterizer = parse_rasterizer_desc_bytes(payload, true),
            subobject_type::RASTERIZER2 => out.rasterizer = parse_rasterizer_desc2_bytes(payload),
            subobject_type::DEPTH_STENCIL => {
                out.depth_stencil = parse_depth_stencil_desc_bytes(payload, false)
            }
            subobject_type::DEPTH_STENCIL1 => {
                out.depth_stencil = parse_depth_stencil_desc_bytes(payload, true)
            }
            subobject_type::DEPTH_STENCIL2 => {
                out.depth_stencil = parse_depth_stencil_desc2_bytes(payload)
            }
            subobject_type::INPUT_LAYOUT => out.input_element_count = read_u32_le(payload, 8),
            subobject_type::IB_STRIP_CUT_VALUE => out.ib_strip_cut_value = read_u32_le(payload, 0),
            subobject_type::PRIMITIVE_TOPOLOGY => {
                out.primitive_topology_type = read_u32_le(payload, 0)
            }
            subobject_type::RENDER_TARGET_FORMATS => {
                let num_rts = read_u32_le(payload, 32).unwrap_or(0).min(8) as usize;
                let mut fmts = Vec::with_capacity(num_rts);
                for i in 0..num_rts {
                    fmts.push(read_u32_le(payload, i * 4).unwrap_or(0));
                }
                out.rt_formats = fmts;
            }
            subobject_type::DEPTH_STENCIL_FORMAT => out.dsv_format = read_u32_le(payload, 0),
            subobject_type::SAMPLE_DESC => {
                out.sample_desc = Some(SampleDescSummary {
                    count: read_u32_le(payload, 0).unwrap_or(1),
                    quality: read_u32_le(payload, 4).unwrap_or(0),
                });
            }
            subobject_type::NODE_MASK => out.node_mask = read_u32_le(payload, 0),
            subobject_type::FLAGS => out.flags = read_u32_le(payload, 0),
            subobject_type::STREAM_OUTPUT
            | subobject_type::CACHED_PSO
            | subobject_type::VIEW_INSTANCING => {}
            _ => {}
        }

        out.subobject_count += 1;
        cursor = align_up(inner_end, 8);
    }

    Ok(out)
}

#[cfg(windows)]
pub(crate) mod win_abi {
    use std::mem::{align_of, size_of};

    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BLEND_DESC, D3D12_CACHED_PIPELINE_STATE, D3D12_DEPTH_STENCIL_DESC,
        D3D12_DEPTH_STENCIL_DESC1, D3D12_DEPTH_STENCIL_DESC2, D3D12_INPUT_LAYOUT_DESC,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING,
        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_RASTERIZER_DESC, D3D12_RASTERIZER_DESC1,
        D3D12_RASTERIZER_DESC2, D3D12_RT_FORMAT_ARRAY, D3D12_SHADER_BYTECODE,
        D3D12_STREAM_OUTPUT_DESC, D3D12_VIEW_INSTANCING_DESC,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    use super::{
        BlendStateSummary, DepthStencilStateSummary, RasterizerStateSummary,
        RenderTargetBlendSummary, subobject_type as st,
    };

    // Compile-time proofs that our pure stream decoder matches Win64 `d3d12.h` 1:1.
    const _: () = {
        assert!(size_of::<D3D12_SHADER_BYTECODE>() == 16);
        assert!(align_of::<D3D12_SHADER_BYTECODE>() == 8);
        assert!(size_of::<D3D12_STREAM_OUTPUT_DESC>() == 32);
        assert!(align_of::<D3D12_STREAM_OUTPUT_DESC>() == 8);
        assert!(size_of::<D3D12_BLEND_DESC>() == 328);
        assert!(align_of::<D3D12_BLEND_DESC>() == 4);
        assert!(size_of::<D3D12_RASTERIZER_DESC>() == 44);
        assert!(align_of::<D3D12_RASTERIZER_DESC>() == 4);
        assert!(size_of::<D3D12_RASTERIZER_DESC1>() == 44);
        assert!(align_of::<D3D12_RASTERIZER_DESC1>() == 4);
        assert!(size_of::<D3D12_RASTERIZER_DESC2>() == 40);
        assert!(align_of::<D3D12_RASTERIZER_DESC2>() == 4);
        assert!(size_of::<D3D12_DEPTH_STENCIL_DESC>() == 52);
        assert!(align_of::<D3D12_DEPTH_STENCIL_DESC>() == 4);
        assert!(size_of::<D3D12_DEPTH_STENCIL_DESC1>() == 56);
        assert!(align_of::<D3D12_DEPTH_STENCIL_DESC1>() == 4);
        assert!(size_of::<D3D12_DEPTH_STENCIL_DESC2>() == 60);
        assert!(align_of::<D3D12_DEPTH_STENCIL_DESC2>() == 4);
        assert!(size_of::<D3D12_INPUT_LAYOUT_DESC>() == 16);
        assert!(align_of::<D3D12_INPUT_LAYOUT_DESC>() == 8);
        assert!(size_of::<D3D12_RT_FORMAT_ARRAY>() == 36);
        assert!(align_of::<D3D12_RT_FORMAT_ARRAY>() == 4);
        assert!(size_of::<DXGI_SAMPLE_DESC>() == 8);
        assert!(align_of::<DXGI_SAMPLE_DESC>() == 4);
        assert!(size_of::<D3D12_CACHED_PIPELINE_STATE>() == 16);
        assert!(align_of::<D3D12_CACHED_PIPELINE_STATE>() == 8);
        assert!(size_of::<D3D12_VIEW_INSTANCING_DESC>() == 24);
        assert!(align_of::<D3D12_VIEW_INSTANCING_DESC>() == 8);

        assert!(st::ROOT_SIGNATURE == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE.0 as u32);
        assert!(st::VS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS.0 as u32);
        assert!(st::PS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS.0 as u32);
        assert!(st::DS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS.0 as u32);
        assert!(st::HS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS.0 as u32);
        assert!(st::GS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS.0 as u32);
        assert!(st::CS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0 as u32);
        assert!(st::STREAM_OUTPUT == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT.0 as u32);
        assert!(st::BLEND == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND.0 as u32);
        assert!(st::SAMPLE_MASK == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK.0 as u32);
        assert!(st::RASTERIZER == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER.0 as u32);
        assert!(st::DEPTH_STENCIL == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL.0 as u32);
        assert!(st::INPUT_LAYOUT == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT.0 as u32);
        assert!(
            st::IB_STRIP_CUT_VALUE
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE.0 as u32
        );
        assert!(
            st::PRIMITIVE_TOPOLOGY
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY.0 as u32
        );
        assert!(
            st::RENDER_TARGET_FORMATS
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS.0 as u32
        );
        assert!(
            st::DEPTH_STENCIL_FORMAT
                == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT.0 as u32
        );
        assert!(st::SAMPLE_DESC == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC.0 as u32);
        assert!(st::NODE_MASK == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK.0 as u32);
        assert!(st::CACHED_PSO == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO.0 as u32);
        assert!(st::FLAGS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS.0 as u32);
        assert!(st::DEPTH_STENCIL1 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1.0 as u32);
        assert!(
            st::VIEW_INSTANCING == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING.0 as u32
        );
        assert!(st::AS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS.0 as u32);
        assert!(st::MS == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS.0 as u32);
        assert!(st::DEPTH_STENCIL2 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2.0 as u32);
        assert!(st::RASTERIZER1 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1.0 as u32);
        assert!(st::RASTERIZER2 == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2.0 as u32);
    };

    pub(crate) fn blend_from_win32(d: &D3D12_BLEND_DESC) -> BlendStateSummary {
        let mut rts = [RenderTargetBlendSummary::default(); 8];
        for (i, rt) in rts.iter_mut().enumerate() {
            let src = &d.RenderTarget[i];
            *rt = RenderTargetBlendSummary {
                blend_enable: src.BlendEnable.as_bool(),
                logic_op_enable: src.LogicOpEnable.as_bool(),
                src_blend: src.SrcBlend.0 as u32,
                dest_blend: src.DestBlend.0 as u32,
                blend_op: src.BlendOp.0 as u32,
                src_blend_alpha: src.SrcBlendAlpha.0 as u32,
                dest_blend_alpha: src.DestBlendAlpha.0 as u32,
                blend_op_alpha: src.BlendOpAlpha.0 as u32,
                logic_op: src.LogicOp.0 as u32,
                write_mask: src.RenderTargetWriteMask,
            };
        }
        BlendStateSummary {
            alpha_to_coverage_enable: d.AlphaToCoverageEnable.as_bool(),
            independent_blend_enable: d.IndependentBlendEnable.as_bool(),
            render_targets: rts,
        }
    }

    pub(crate) fn rasterizer_from_win32(d: &D3D12_RASTERIZER_DESC) -> RasterizerStateSummary {
        RasterizerStateSummary {
            fill_mode: d.FillMode.0 as u32,
            cull_mode: d.CullMode.0 as u32,
            front_counter_clockwise: d.FrontCounterClockwise.as_bool(),
            depth_bias: d.DepthBias as f32,
            depth_bias_clamp: d.DepthBiasClamp,
            slope_scaled_depth_bias: d.SlopeScaledDepthBias,
            depth_clip_enable: d.DepthClipEnable.as_bool(),
            multisample_enable: d.MultisampleEnable.as_bool(),
            antialiased_line_enable: d.AntialiasedLineEnable.as_bool(),
            forced_sample_count: d.ForcedSampleCount,
            conservative_raster: d.ConservativeRaster.0 as u32,
        }
    }

    pub(crate) fn depth_stencil_from_win32(
        d: &D3D12_DEPTH_STENCIL_DESC,
    ) -> DepthStencilStateSummary {
        DepthStencilStateSummary {
            depth_enable: d.DepthEnable.as_bool(),
            depth_write_mask: d.DepthWriteMask.0 as u32,
            depth_func: d.DepthFunc.0 as u32,
            stencil_enable: d.StencilEnable.as_bool(),
            stencil_read_mask: d.StencilReadMask,
            stencil_write_mask: d.StencilWriteMask,
            depth_bounds_test_enable: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_stream_subobject(buf: &mut Vec<u8>, ty: u32, inner_align: usize, payload: &[u8]) {
        while buf.len() % 8 != 0 {
            buf.push(0);
        }
        buf.extend_from_slice(&ty.to_le_bytes());
        while buf.len() % inner_align != 0 {
            buf.push(0);
        }
        buf.extend_from_slice(payload);
        while buf.len() % 8 != 0 {
            buf.push(0);
        }
    }

    #[test]
    fn decodes_full_d3d12_pipeline_state_stream_with_mixed_alignments() {
        let mut stream = Vec::new();
        push_stream_subobject(
            &mut stream,
            subobject_type::ROOT_SIGNATURE,
            8,
            &0x1234_5678_9ABC_0000u64.to_le_bytes(),
        );
        let mut bc = [0u8; 16];
        bc[0..8].copy_from_slice(&0x1000_1000u64.to_le_bytes());
        bc[8..16].copy_from_slice(&512u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::AS, 8, &bc);
        bc[0..8].copy_from_slice(&0x1000_2000u64.to_le_bytes());
        bc[8..16].copy_from_slice(&1024u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::MS, 8, &bc);
        bc[0..8].copy_from_slice(&0x1000_3000u64.to_le_bytes());
        bc[8..16].copy_from_slice(&2048u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::PS, 8, &bc);

        let mut blend = [0u8; 328];
        blend[0..4].copy_from_slice(&1i32.to_le_bytes());
        blend[8..12].copy_from_slice(&1i32.to_le_bytes());
        blend[16..20].copy_from_slice(&5u32.to_le_bytes());
        blend[20..24].copy_from_slice(&6u32.to_le_bytes());
        blend[24..28].copy_from_slice(&1u32.to_le_bytes());
        blend[44] = 0x0F;
        push_stream_subobject(&mut stream, subobject_type::BLEND, 4, &blend);

        let mut rast = [0u8; 44];
        rast[0..4].copy_from_slice(&3u32.to_le_bytes());
        rast[4..8].copy_from_slice(&3u32.to_le_bytes());
        rast[8..12].copy_from_slice(&1i32.to_le_bytes());
        rast[24..28].copy_from_slice(&1i32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::RASTERIZER, 4, &rast);

        let mut ds1 = [0u8; 56];
        ds1[0..4].copy_from_slice(&1i32.to_le_bytes());
        ds1[4..8].copy_from_slice(&1u32.to_le_bytes());
        ds1[8..12].copy_from_slice(&6u32.to_le_bytes());
        ds1[52..56].copy_from_slice(&1i32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::DEPTH_STENCIL1, 4, &ds1);

        let mut rts = [0u8; 36];
        rts[0..4].copy_from_slice(&10u32.to_le_bytes());
        rts[4..8].copy_from_slice(&28u32.to_le_bytes());
        rts[8..12].copy_from_slice(&24u32.to_le_bytes());
        rts[32..36].copy_from_slice(&3u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::RENDER_TARGET_FORMATS, 4, &rts);

        push_stream_subobject(
            &mut stream,
            subobject_type::DEPTH_STENCIL_FORMAT,
            4,
            &20u32.to_le_bytes(),
        );

        let mut sd = [0u8; 8];
        sd[0..4].copy_from_slice(&4u32.to_le_bytes());
        sd[4..8].copy_from_slice(&1u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::SAMPLE_DESC, 4, &sd);

        let dec = decode_pipeline_state_stream(&stream).expect("valid stream");
        assert_eq!(dec.subobject_count, 10);
        assert_eq!(dec.stopped_at_unknown_type, None);
        assert_eq!(dec.root_signature_ptr, Some(0x1234_5678_9ABC_0000));
        assert_eq!(
            dec.as_shader,
            Some(ShaderBytecodeRef {
                ptr: 0x1000_1000,
                len: 512
            })
        );
        assert_eq!(
            dec.ms,
            Some(ShaderBytecodeRef {
                ptr: 0x1000_2000,
                len: 1024
            })
        );
        assert_eq!(
            dec.ps,
            Some(ShaderBytecodeRef {
                ptr: 0x1000_3000,
                len: 2048
            })
        );
        let b = dec.blend.expect("blend");
        assert!(b.alpha_to_coverage_enable);
        assert!(b.render_targets[0].blend_enable);
        assert_eq!(b.render_targets[0].src_blend, 5);
        assert_eq!(b.render_targets[0].dest_blend, 6);
        assert_eq!(b.render_targets[0].write_mask, 0x0F);

        let r = dec.rasterizer.expect("rasterizer");
        assert_eq!(r.fill_mode, 3);
        assert_eq!(r.cull_mode, 3);
        assert!(r.front_counter_clockwise);
        assert!(r.depth_clip_enable);

        let d = dec.depth_stencil.expect("depth_stencil");
        assert!(d.depth_enable);
        assert_eq!(d.depth_write_mask, 1);
        assert_eq!(d.depth_func, 6);
        assert!(d.depth_bounds_test_enable);

        assert_eq!(dec.rt_formats, vec![10, 28, 24]);
        assert_eq!(dec.dsv_format, Some(20));
        assert_eq!(
            dec.sample_desc,
            Some(SampleDescSummary {
                count: 4,
                quality: 1
            })
        );
    }

    #[test]
    fn stream_decoder_rejects_truncated_subobject_and_stops_cleanly_on_unknown() {
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&subobject_type::BLEND.to_le_bytes());
        truncated.extend_from_slice(&[0u8; 20]);
        assert!(matches!(
            decode_pipeline_state_stream(&truncated),
            Err(StreamDecodeError::TruncatedSubobject {
                subobject_type: subobject_type::BLEND,
                ..
            })
        ));

        let mut with_unknown = Vec::new();
        push_stream_subobject(
            &mut with_unknown,
            subobject_type::DEPTH_STENCIL_FORMAT,
            4,
            &40u32.to_le_bytes(),
        );
        push_stream_subobject(&mut with_unknown, 9999, 4, &[0u8; 8]);
        let dec = decode_pipeline_state_stream(&with_unknown).expect("graceful unknown stop");
        assert_eq!(dec.dsv_format, Some(40));
        assert_eq!(dec.subobject_count, 1);
        assert_eq!(dec.stopped_at_unknown_type, Some(9999));
    }

    #[test]
    fn decodes_extended_stream_subobjects_rasterizer2_ds2_stream_output_and_compute() {
        let mut stream = Vec::new();
        push_stream_subobject(&mut stream, subobject_type::STREAM_OUTPUT, 8, &[0u8; 32]);
        let mut il = [0u8; 16];
        il[8..12].copy_from_slice(&5u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::INPUT_LAYOUT, 8, &il);
        push_stream_subobject(
            &mut stream,
            subobject_type::SAMPLE_MASK,
            4,
            &0xFFFF_FFFFu32.to_le_bytes(),
        );
        push_stream_subobject(
            &mut stream,
            subobject_type::IB_STRIP_CUT_VALUE,
            4,
            &2u32.to_le_bytes(),
        );
        push_stream_subobject(
            &mut stream,
            subobject_type::PRIMITIVE_TOPOLOGY,
            4,
            &3u32.to_le_bytes(),
        );
        push_stream_subobject(&mut stream, subobject_type::NODE_MASK, 4, &1u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::FLAGS, 4, &0u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::VIEW_INSTANCING, 8, &[0u8; 24]);
        push_stream_subobject(&mut stream, subobject_type::CACHED_PSO, 8, &[0u8; 16]);
        let mut r2 = [0u8; 40];
        r2[0..4].copy_from_slice(&3u32.to_le_bytes());
        r2[4..8].copy_from_slice(&2u32.to_le_bytes());
        r2[12..16].copy_from_slice(&(-1.5f32).to_le_bytes());
        r2[28..32].copy_from_slice(&2u32.to_le_bytes());
        r2[36..40].copy_from_slice(&1u32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::RASTERIZER2, 4, &r2);
        let mut ds2 = [0u8; 60];
        ds2[0..4].copy_from_slice(&1i32.to_le_bytes());
        ds2[4..8].copy_from_slice(&1u32.to_le_bytes());
        ds2[8..12].copy_from_slice(&4u32.to_le_bytes());
        ds2[12..16].copy_from_slice(&1i32.to_le_bytes());
        ds2[32] = 0xAA;
        ds2[33] = 0x55;
        ds2[56..60].copy_from_slice(&1i32.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::DEPTH_STENCIL2, 4, &ds2);
        let mut cs_bc = [0u8; 16];
        cs_bc[0..8].copy_from_slice(&0x2000_0000u64.to_le_bytes());
        cs_bc[8..16].copy_from_slice(&768u64.to_le_bytes());
        push_stream_subobject(&mut stream, subobject_type::CS, 8, &cs_bc);

        let dec = decode_pipeline_state_stream(&stream).expect("extended stream");
        assert_eq!(dec.subobject_count, 12);
        assert_eq!(dec.input_element_count, Some(5));
        assert_eq!(dec.sample_mask, Some(u32::MAX));
        assert_eq!(dec.ib_strip_cut_value, Some(2));
        assert_eq!(dec.primitive_topology_type, Some(3));
        assert_eq!(dec.node_mask, Some(1));
        assert_eq!(dec.flags, Some(0));
        let rast = dec.rasterizer.expect("rasterizer2");
        assert_eq!(rast.depth_bias, -1.5);
        assert!(rast.antialiased_line_enable);
        assert_eq!(rast.conservative_raster, 1);
        let ds = dec.depth_stencil.expect("depth_stencil2");
        assert!(ds.stencil_enable);
        assert_eq!(ds.stencil_read_mask, 0xAA);
        assert_eq!(ds.stencil_write_mask, 0x55);
        assert!(ds.depth_bounds_test_enable);
        assert_eq!(
            dec.cs,
            Some(ShaderBytecodeRef {
                ptr: 0x2000_0000,
                len: 768
            })
        );
    }
}

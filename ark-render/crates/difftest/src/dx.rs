//! D3D11 side of the comparison: runs the game's original DXBC against the same
//! resources and reads every writable one back in the same tight layout as Vulkan.
use crate::{Draw, Resource};
use dxbc::spirv::{BindingKind, Ty};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub struct Dx {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Stage {
    Vs,
    Ps,
    Cs,
}

fn format(t: Ty, components: u32) -> DXGI_FORMAT {
    match (t, components) {
        (Ty::F, 1) => DXGI_FORMAT_R32_FLOAT,
        (Ty::I, 1) => DXGI_FORMAT_R32_SINT,
        (Ty::U, 1) => DXGI_FORMAT_R32_UINT,
        (Ty::F, _) => DXGI_FORMAT_R32G32B32A32_FLOAT,
        (Ty::I, _) => DXGI_FORMAT_R32G32B32A32_SINT,
        (Ty::U, _) => DXGI_FORMAT_R32G32B32A32_UINT,
    }
}

enum Out {
    None,
    Buffer(ID3D11Buffer),
    /// (texture, 32-bit words per row, rows, layers or depth)
    Tex2D(ID3D11Texture2D, u32, u32, u32),
    Tex3D(ID3D11Texture3D, u32, u32, u32),
}

/// What one resource became on the D3D11 side: something to read back, and for a
/// pixel shader UAV the view to hand to the output merger.
struct Bound {
    out: Out,
    uav: Option<ID3D11UnorderedAccessView>,
}

impl Dx {
    pub fn new() -> Dx {
        let mut dev = None;
        let mut ctx = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .unwrap();
        }
        Dx { dev: dev.unwrap(), ctx: ctx.unwrap() }
    }

    fn buffer(&self, data: &[u32], bind: D3D11_BIND_FLAG, usage: D3D11_USAGE, cpu: u32) -> ID3D11Buffer {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: (data.len() * 4) as u32,
            Usage: usage,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: cpu,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as _, SysMemPitch: 0, SysMemSlicePitch: 0 };
        let mut b = None;
        unsafe { self.dev.CreateBuffer(&desc, Some(&init), Some(&mut b)).unwrap() };
        b.unwrap()
    }

    unsafe fn set_cb(&self, s: Stage, slot: u32, b: ID3D11Buffer) {
        let v = Some(&[Some(b)][..]);
        match s {
            Stage::Cs => self.ctx.CSSetConstantBuffers(slot, v),
            Stage::Ps => self.ctx.PSSetConstantBuffers(slot, v),
            Stage::Vs => self.ctx.VSSetConstantBuffers(slot, v),
        }
    }

    unsafe fn set_sampler(&self, s: Stage, slot: u32, x: Option<ID3D11SamplerState>) {
        let v = Some(&[x][..]);
        match s {
            Stage::Cs => self.ctx.CSSetSamplers(slot, v),
            Stage::Ps => self.ctx.PSSetSamplers(slot, v),
            Stage::Vs => self.ctx.VSSetSamplers(slot, v),
        }
    }

    unsafe fn set_srv(&self, s: Stage, slot: u32, x: Option<ID3D11ShaderResourceView>) {
        let v = Some(&[x][..]);
        match s {
            Stage::Cs => self.ctx.CSSetShaderResources(slot, v),
            Stage::Ps => self.ctx.PSSetShaderResources(slot, v),
            Stage::Vs => self.ctx.VSSetShaderResources(slot, v),
        }
    }

    /// Compute shaders take UAVs directly; pixel shaders get them through the output
    /// merger, so they are handed back to the caller.
    unsafe fn set_uav(&self, s: Stage, slot: u32, v: Option<ID3D11UnorderedAccessView>) -> Result<Option<ID3D11UnorderedAccessView>, String> {
        match s {
            Stage::Cs => {
                self.ctx.CSSetUnorderedAccessViews(slot, 1, Some(&v), None);
                Ok(None)
            }
            Stage::Ps => Ok(v),
            Stage::Vs => Err("UAVs in a vertex shader".into()),
        }
    }

    unsafe fn bind(&self, s: Stage, r: &Resource) -> Result<Bound, String> {
        let mut out = Out::None;
        let mut uav_out = None;
        match r.kind {
            BindingKind::UniformBuffer => {
                let b = self.buffer(&r.data, D3D11_BIND_CONSTANT_BUFFER, D3D11_USAGE_DEFAULT, 0);
                self.set_cb(s, r.slot, b);
            }
            BindingKind::Sampler => {
                let desc = D3D11_SAMPLER_DESC {
                    Filter: if r.comparison { D3D11_FILTER_COMPARISON_MIN_MAG_MIP_POINT } else { D3D11_FILTER_MIN_MAG_MIP_POINT },
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MipLODBias: 0.0,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_LESS_EQUAL,
                    BorderColor: [0.0; 4],
                    MinLOD: 0.0,
                    MaxLOD: 16.0,
                };
                let mut x = None;
                self.dev.CreateSamplerState(&desc, Some(&mut x)).unwrap();
                self.set_sampler(s, r.slot, x);
            }
            BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer => {
                let uav = r.kind == BindingKind::StorageTexelBuffer;
                let bind = if uav { D3D11_BIND_UNORDERED_ACCESS } else { D3D11_BIND_SHADER_RESOURCE };
                let b = self.buffer(&r.data, bind, D3D11_USAGE_DEFAULT, 0);
                let n = r.data.len() as u32 / r.components;
                if uav {
                    let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                        Format: format(r.ty, r.components),
                        ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D11_BUFFER_UAV { FirstElement: 0, NumElements: n, Flags: 0 } },
                    };
                    let mut v = None;
                    self.dev.CreateUnorderedAccessView(&b, Some(&desc), Some(&mut v)).map_err(|e| e.to_string())?;
                    uav_out = self.set_uav(s, r.slot, v)?;
                    out = Out::Buffer(b);
                } else {
                    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                        Format: format(r.ty, r.components),
                        ViewDimension: D3D11_SRV_DIMENSION_BUFFER,
                        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D11_BUFFER_SRV { Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 }, Anonymous2: D3D11_BUFFER_SRV_1 { NumElements: n } },
                        },
                    };
                    let mut v = None;
                    self.dev.CreateShaderResourceView(&b, Some(&desc), Some(&mut v)).map_err(|e| e.to_string())?;
                    self.set_srv(s, r.slot, v);
                }
            }
            BindingKind::SampledImage if matches!(r.dim, 4 | 9) => {
                let t = self.ms_texture(r)?;
                let array = r.dim == 9;
                let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: format(r.ty, r.components),
                    ViewDimension: if array { D3D11_SRV_DIMENSION_TEXTURE2DMSARRAY } else { D3D11_SRV_DIMENSION_TEXTURE2DMS },
                    Anonymous: if array {
                        D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DMSArray: D3D11_TEX2DMS_ARRAY_SRV { FirstArraySlice: 0, ArraySize: r.shape.layers } }
                    } else {
                        D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DMS: D3D11_TEX2DMS_SRV { UnusedField_NothingToDefine: 0 } }
                    },
                };
                let mut v = None;
                self.dev.CreateShaderResourceView(&t, Some(&desc), Some(&mut v)).map_err(|e| e.to_string())?;
                self.set_srv(s, r.slot, v);
            }
            BindingKind::SampledImage | BindingKind::StorageImage => {
                if !matches!(r.dim, 3 | 5 | 6 | 8 | 10) {
                    return Err(format!("texture dimension {} not in the harness yet", r.dim));
                }
                let uav = r.kind == BindingKind::StorageImage;
                let sh = r.shape;
                let bind = if uav { D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_SHADER_RESOURCE.0 } else { D3D11_BIND_SHADER_RESOURCE.0 };
                let row = sh.w * 4 * r.components;
                if r.dim == 5 {
                    let desc = D3D11_TEXTURE3D_DESC {
                        Width: sh.w,
                        Height: sh.h,
                        Depth: sh.d,
                        MipLevels: 1,
                        Format: format(r.ty, r.components),
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: bind as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: 0,
                    };
                    let init = D3D11_SUBRESOURCE_DATA { pSysMem: r.data.as_ptr() as _, SysMemPitch: row, SysMemSlicePitch: row * sh.h };
                    let mut t = None;
                    self.dev.CreateTexture3D(&desc, Some(&init), Some(&mut t)).map_err(|e| e.to_string())?;
                    let t = t.unwrap();
                    if uav {
                        let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                            Format: format(r.ty, r.components),
                            ViewDimension: D3D11_UAV_DIMENSION_TEXTURE3D,
                            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 { Texture3D: D3D11_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: sh.d } },
                        };
                        let mut v = None;
                        self.dev.CreateUnorderedAccessView(&t, Some(&desc), Some(&mut v)).map_err(|e| e.to_string())?;
                        uav_out = self.set_uav(s, r.slot, v)?;
                        out = Out::Tex3D(t, sh.w * r.components, sh.h, sh.d);
                    } else {
                        let mut v = None;
                        self.dev.CreateShaderResourceView(&t, None, Some(&mut v)).map_err(|e| e.to_string())?;
                        self.set_srv(s, r.slot, v);
                    }
                } else {
                    let cube = r.dim == 6 || r.dim == 10;
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: sh.w,
                        Height: sh.h,
                        MipLevels: 1,
                        ArraySize: sh.layers,
                        Format: format(r.ty, r.components),
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: bind as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: if cube { D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32 } else { 0 },
                    };
                    let layer = (row * sh.h / 4) as usize;
                    let inits: Vec<D3D11_SUBRESOURCE_DATA> = (0..sh.layers as usize)
                        .map(|l| D3D11_SUBRESOURCE_DATA { pSysMem: r.data[l * layer..].as_ptr() as _, SysMemPitch: row, SysMemSlicePitch: 0 })
                        .collect();
                    let mut t = None;
                    self.dev.CreateTexture2D(&desc, Some(inits.as_ptr()), Some(&mut t)).map_err(|e| e.to_string())?;
                    let t = t.unwrap();
                    if uav {
                        let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                            Format: format(r.ty, r.components),
                            ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
                            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 } },
                        };
                        let mut v = None;
                        self.dev.CreateUnorderedAccessView(&t, Some(&desc), Some(&mut v)).map_err(|e| e.to_string())?;
                        uav_out = self.set_uav(s, r.slot, v)?;
                        out = Out::Tex2D(t, sh.w * r.components, sh.h, sh.layers);
                    } else {
                        let desc = srv_desc(r.dim, r.ty, r.components, sh.layers);
                        let mut v = None;
                        self.dev.CreateShaderResourceView(&t, Some(&desc), Some(&mut v)).map_err(|e| e.to_string())?;
                        self.set_srv(s, r.slot, v);
                    }
                }
            }
            BindingKind::StorageBuffer => {
                return Err("structured/raw buffers not in the D3D11 harness yet".into());
            }
        }
        Ok(Bound { out, uav: uav_out })
    }

    /// A 4x multisampled texture filled by drawing `crate::ms_fill` into each layer.
    /// Leaves the context's shaders as it found them.
    unsafe fn ms_texture(&self, r: &Resource) -> Result<ID3D11Texture2D, String> {
        let ctx = &self.ctx;
        let sh = r.shape;
        let f = format(r.ty, r.components);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: sh.w,
            Height: sh.h,
            MipLevels: 1,
            ArraySize: sh.layers,
            Format: f,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        self.dev.CreateTexture2D(&desc, None, Some(&mut t)).map_err(|e| e.to_string())?;
        let t = t.unwrap();
        let (mut old_vs, mut old_ps) = (None, None);
        ctx.VSGetShader(&mut old_vs, None, None);
        ctx.PSGetShader(&mut old_ps, None, None);
        let rs = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), MultisampleEnable: true.into(), ..Default::default() };
        let mut rso = None;
        self.dev.CreateRasterizerState(&rs, Some(&mut rso)).unwrap();
        ctx.RSSetState(rso.as_ref());
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: sh.w as f32, Height: sh.h as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
        for l in 0..sh.layers {
            let (vs, ps) = crate::ms_fill(r.ty, l);
            let (mut v, mut p) = (None, None);
            self.dev.CreateVertexShader(&vs, None, Some(&mut v)).map_err(|e| format!("ms fill vs: {e}"))?;
            self.dev.CreatePixelShader(&ps, None, Some(&mut p)).map_err(|e| format!("ms fill ps: {e}"))?;
            ctx.VSSetShader(v.as_ref(), None);
            ctx.PSSetShader(p.as_ref(), None);
            let rd = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: f,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DMSARRAY,
                Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2DMSArray: D3D11_TEX2DMS_ARRAY_RTV { FirstArraySlice: l, ArraySize: 1 } },
            };
            let mut rtv = None;
            self.dev.CreateRenderTargetView(&t, Some(&rd), Some(&mut rtv)).map_err(|e| e.to_string())?;
            ctx.OMSetRenderTargets(Some(&[rtv]), None);
            ctx.Draw(3, 0);
        }
        ctx.OMSetRenderTargets(None, None);
        ctx.VSSetShader(old_vs.as_ref(), None);
        ctx.PSSetShader(old_ps.as_ref(), None);
        Ok(t)
    }

    unsafe fn read(&self, o: Out) -> Option<Vec<u32>> {
        let ctx = &self.ctx;
        match o {
            Out::None => None,
            Out::Buffer(b) => {
                let mut desc = D3D11_BUFFER_DESC::default();
                b.GetDesc(&mut desc);
                let sd = D3D11_BUFFER_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc };
                let mut s = None;
                self.dev.CreateBuffer(&sd, None, Some(&mut s)).unwrap();
                let s = s.unwrap();
                ctx.CopyResource(&s, &b);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let v = std::slice::from_raw_parts(m.pData as *const u32, (desc.ByteWidth / 4) as usize).to_vec();
                ctx.Unmap(&s, 0);
                Some(v)
            }
            Out::Tex2D(t, w, h, layers) => {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                t.GetDesc(&mut desc);
                let sd = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
                let mut s = None;
                self.dev.CreateTexture2D(&sd, None, Some(&mut s)).unwrap();
                let s = s.unwrap();
                ctx.CopyResource(&s, &t);
                let mut v = vec![];
                for l in 0..layers {
                    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(&s, l, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                    for y in 0..h {
                        let row = (m.pData as *const u8).add((y * m.RowPitch) as usize) as *const u32;
                        v.extend_from_slice(std::slice::from_raw_parts(row, w as usize));
                    }
                    ctx.Unmap(&s, l);
                }
                Some(v)
            }
            Out::Tex3D(t, w, h, d) => {
                let mut desc = D3D11_TEXTURE3D_DESC::default();
                t.GetDesc(&mut desc);
                let sd = D3D11_TEXTURE3D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc };
                let mut s = None;
                self.dev.CreateTexture3D(&sd, None, Some(&mut s)).unwrap();
                let s = s.unwrap();
                ctx.CopyResource(&s, &t);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let mut v = vec![];
                for z in 0..d {
                    for y in 0..h {
                        let row = (m.pData as *const u8).add((z * m.DepthPitch + y * m.RowPitch) as usize) as *const u32;
                        v.extend_from_slice(std::slice::from_raw_parts(row, w as usize));
                    }
                }
                ctx.Unmap(&s, 0);
                Some(v)
            }
        }
    }

    pub fn run_compute(&self, blob: &[u8], resources: &[Resource]) -> Result<Vec<Option<Vec<u32>>>, String> {
        unsafe {
            let mut cs = None;
            self.dev.CreateComputeShader(blob, None, Some(&mut cs)).map_err(|e| e.to_string())?;
            self.ctx.ClearState();
            self.ctx.CSSetShader(&cs.unwrap(), None);
            let mut outs = vec![];
            for r in resources {
                outs.push(self.bind(Stage::Cs, r)?.out);
            }
            self.ctx.Dispatch(1, 1, 1);
            Ok(outs.into_iter().map(|o| self.read(o)).collect())
        }
    }

    /// Draws one full-screen triangle with `vs` feeding the game's pixel shader `ps`.
    /// Returns every writable resource, then every render target (in `draw.targets`
    /// order), then the depth buffer if the shader writes depth.
    pub fn run_pixel(&self, vs: &[u8], ps: &[u8], resources: &[Resource], draw: &Draw) -> Result<(Vec<Option<Vec<u32>>>, Vec<Vec<u32>>, Option<Vec<u32>>), String> {
        unsafe {
            let ctx = &self.ctx;
            let (mut v, mut p) = (None, None);
            self.dev.CreateVertexShader(vs, None, Some(&mut v)).map_err(|e| format!("feeder vs: {e}"))?;
            self.dev.CreatePixelShader(ps, None, Some(&mut p)).map_err(|e| e.to_string())?;
            ctx.ClearState();
            ctx.VSSetShader(&v.unwrap(), None);
            ctx.PSSetShader(&p.unwrap(), None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let mut outs = vec![];
            let mut uavs: Vec<(u32, Option<ID3D11UnorderedAccessView>)> = vec![];
            for r in resources {
                let b = self.bind(Stage::Ps, r)?;
                if b.uav.is_some() {
                    uavs.push((r.slot, b.uav));
                }
                outs.push(b.out);
            }
            let (w, h) = (draw.w, draw.h);
            let count = draw.targets.iter().map(|t| t.0 + 1).max().unwrap_or(0);
            let mut rtvs: Vec<Option<ID3D11RenderTargetView>> = vec![None; count as usize];
            let mut rts = vec![];
            for &(slot, ty) in &draw.targets {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format(ty, 4),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                self.dev.CreateTexture2D(&desc, None, Some(&mut t)).map_err(|e| e.to_string())?;
                let t = t.unwrap();
                let mut rtv = None;
                self.dev.CreateRenderTargetView(&t, None, Some(&mut rtv)).map_err(|e| e.to_string())?;
                // Float targets clear to -12345, integer ones to 0xCAFE: pixels the
                // shader discards keep it on both sides.
                let clear = if ty == Ty::F { [-12345.0f32; 4] } else { [51966.0; 4] };
                ctx.ClearRenderTargetView(rtv.as_ref().unwrap(), &clear);
                rtvs[slot as usize] = rtv;
                rts.push(t);
            }
            let mut dsv = None;
            let mut depth_tex = None;
            if draw.depth {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_D32_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_DEPTH_STENCIL.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                self.dev.CreateTexture2D(&desc, None, Some(&mut t)).map_err(|e| e.to_string())?;
                let t = t.unwrap();
                self.dev.CreateDepthStencilView(&t, None, Some(&mut dsv)).map_err(|e| e.to_string())?;
                ctx.ClearDepthStencilView(dsv.as_ref().unwrap(), D3D11_CLEAR_DEPTH.0 as u32, 1.0, 0);
                let ds = D3D11_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D11_COMPARISON_ALWAYS,
                    ..Default::default()
                };
                let mut st = None;
                self.dev.CreateDepthStencilState(&ds, Some(&mut st)).unwrap();
                ctx.OMSetDepthStencilState(st.as_ref(), 0);
                depth_tex = Some(t);
            }
            if uavs.is_empty() {
                ctx.OMSetRenderTargets(Some(&rtvs), dsv.as_ref());
            } else {
                let first = uavs.iter().map(|u| u.0).min().unwrap();
                let last = uavs.iter().map(|u| u.0).max().unwrap();
                if first < count {
                    return Err("pixel shader UAV slot overlaps a render target".into());
                }
                let mut list: Vec<Option<ID3D11UnorderedAccessView>> = vec![None; (last - first + 1) as usize];
                for (s, u) in uavs {
                    list[(s - first) as usize] = u;
                }
                ctx.OMSetRenderTargetsAndUnorderedAccessViews(Some(&rtvs), dsv.as_ref(), first, list.len() as u32, Some(list.as_ptr()), None);
            }
            let rs = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut rso = None;
            self.dev.CreateRasterizerState(&rs, Some(&mut rso)).unwrap();
            ctx.RSSetState(rso.as_ref());
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w as f32, Height: h as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.Draw(3, 0);
            let resources = outs.into_iter().map(|o| self.read(o)).collect();
            let targets = rts.into_iter().map(|t| self.read(Out::Tex2D(t, w * 4, h, 1)).unwrap()).collect();
            let depth = depth_tex.and_then(|t| self.read(Out::Tex2D(t, w, h, 1)));
            Ok((resources, targets, depth))
        }
    }

    /// Runs a vertex shader over `count` vertices as a point list and streams its
    /// outputs out (a geometry shader made from the vertex shader's own bytecode, the
    /// D3D11 way to stream out of a vertex shader). Returns writable resources and the
    /// streamed outputs: per vertex, each output element's components in signature
    /// order.
    pub fn run_vertex(&self, blob: &[u8], resources: &[Resource], vertices: &[u32], regs_in: u32, count: u32, inputs: &[dxbc::sig::Element], outputs: &[dxbc::sig::Element]) -> Result<(Vec<Option<Vec<u32>>>, Vec<u32>), String> {
        unsafe {
            let ctx = &self.ctx;
            let mut vs = None;
            self.dev.CreateVertexShader(blob, None, Some(&mut vs)).map_err(|e| e.to_string())?;
            let names: Vec<std::ffi::CString> = inputs.iter().chain(outputs).map(|e| std::ffi::CString::new(e.name.clone()).unwrap()).collect();
            let layout: Vec<D3D11_INPUT_ELEMENT_DESC> = inputs
                .iter()
                .enumerate()
                .filter(|(_, e)| e.system_value == 0)
                .map(|(k, e)| D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: windows::core::PCSTR(names[k].as_ptr() as _),
                    SemanticIndex: e.index,
                    Format: format(match e.component_type { 1 => Ty::U, 2 => Ty::I, _ => Ty::F }, 4),
                    InputSlot: 0,
                    AlignedByteOffset: e.vertex_location() * 16,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                })
                .collect();
            let mut il = None;
            if !layout.is_empty() {
                self.dev.CreateInputLayout(&layout, blob, Some(&mut il)).map_err(|e| format!("input layout: {e}"))?;
            }
            let so: Vec<D3D11_SO_DECLARATION_ENTRY> = outputs
                .iter()
                .enumerate()
                .map(|(k, e)| D3D11_SO_DECLARATION_ENTRY {
                    Stream: 0,
                    SemanticName: windows::core::PCSTR(names[inputs.len() + k].as_ptr() as _),
                    SemanticIndex: e.index,
                    // Counted within the element, not the register: an element packed
                    // into .zw still starts at its own component 0.
                    StartComponent: 0,
                    ComponentCount: e.mask.count_ones() as u8,
                    OutputSlot: 0,
                })
                .collect();
            let stride: u32 = outputs.iter().map(|e| e.mask.count_ones() * 4).sum();
            let mut gs = None;
            self.dev
                .CreateGeometryShaderWithStreamOutput(blob, Some(&so), Some(&[stride]), D3D11_SO_NO_RASTERIZED_STREAM, None, Some(&mut gs))
                .map_err(|e| format!("stream out: {e}"))?;
            ctx.ClearState();
            ctx.VSSetShader(vs.as_ref(), None);
            ctx.GSSetShader(gs.as_ref(), None);
            ctx.IASetInputLayout(il.as_ref());
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
            let vdata = if vertices.is_empty() { vec![0u32; 4] } else { vertices.to_vec() };
            let vb = self.buffer(&vdata, D3D11_BIND_VERTEX_BUFFER, D3D11_USAGE_DEFAULT, 0);
            let vstride = regs_in.max(1) * 16;
            ctx.IASetVertexBuffers(0, 1, Some(&Some(vb)), Some(&vstride), Some(&0));
            let mut outs = vec![];
            for r in resources {
                outs.push(self.bind(Stage::Vs, r)?.out);
            }
            let sob = self.buffer(&vec![0u32; (count * stride / 4) as usize], D3D11_BIND_STREAM_OUTPUT, D3D11_USAGE_DEFAULT, 0);
            ctx.SOSetTargets(1, Some(&Some(sob.clone())), Some(&0));
            ctx.Draw(count, 0);
            ctx.SOSetTargets(0, None, None);
            let streamed = self.read(Out::Buffer(sob)).unwrap();
            Ok((outs.into_iter().map(|o| self.read(o)).collect(), streamed))
        }
    }
}

fn srv_desc(dim: u32, ty: Ty, components: u32, layers: u32) -> D3D11_SHADER_RESOURCE_VIEW_DESC {
    let (vd, anon) = match dim {
        6 => (D3D11_SRV_DIMENSION_TEXTURECUBE, D3D11_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D11_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: 1 } }),
        10 => (
            D3D11_SRV_DIMENSION_TEXTURECUBEARRAY,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0 { TextureCubeArray: D3D11_TEXCUBE_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, First2DArrayFace: 0, NumCubes: layers / 6 } },
        ),
        8 => (
            D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D11_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: 0, ArraySize: layers } },
        ),
        _ => (D3D11_SRV_DIMENSION_TEXTURE2D, D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } }),
    };
    D3D11_SHADER_RESOURCE_VIEW_DESC { Format: format(ty, components), ViewDimension: vd, Anonymous: anon }
}

//! D3D11 side of the comparison: runs the game's original DXBC against the same
//! resources and reads every writable one back in the same tight layout as Vulkan.
use crate::Resource;
use dxbc::spirv::{BindingKind, Ty};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub struct Dx {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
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
        Dx {
            dev: dev.unwrap(),
            ctx: ctx.unwrap(),
        }
    }

    fn buffer(
        &self,
        data: &[u32],
        bind: D3D11_BIND_FLAG,
        usage: D3D11_USAGE,
        cpu: u32,
    ) -> ID3D11Buffer {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: (data.len() * 4) as u32,
            Usage: usage,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: cpu,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr() as _,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut b = None;
        unsafe {
            self.dev
                .CreateBuffer(&desc, Some(&init), Some(&mut b))
                .unwrap()
        };
        b.unwrap()
    }

    pub fn run_compute(
        &self,
        blob: &[u8],
        resources: &[Resource],
    ) -> Result<Vec<Option<Vec<u32>>>, String> {
        unsafe {
            let mut cs = None;
            self.dev
                .CreateComputeShader(blob, None, Some(&mut cs))
                .map_err(|e| e.to_string())?;
            let cs = cs.unwrap();
            let ctx = &self.ctx;
            ctx.ClearState();
            ctx.CSSetShader(&cs, None);
            let mut outs = vec![];
            for r in resources {
                let mut out = Out::None;
                match r.kind {
                    BindingKind::UniformBuffer => {
                        let b = self.buffer(
                            &r.data,
                            D3D11_BIND_CONSTANT_BUFFER,
                            D3D11_USAGE_DEFAULT,
                            0,
                        );
                        ctx.CSSetConstantBuffers(r.slot, Some(&[Some(b)]));
                    }
                    BindingKind::Sampler => {
                        let desc = D3D11_SAMPLER_DESC {
                            Filter: if r.comparison {
                                D3D11_FILTER_COMPARISON_MIN_MAG_MIP_POINT
                            } else {
                                D3D11_FILTER_MIN_MAG_MIP_POINT
                            },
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
                        let mut s = None;
                        self.dev.CreateSamplerState(&desc, Some(&mut s)).unwrap();
                        ctx.CSSetSamplers(r.slot, Some(&[s]));
                    }
                    BindingKind::UniformTexelBuffer | BindingKind::StorageTexelBuffer => {
                        let uav = r.kind == BindingKind::StorageTexelBuffer;
                        let bind = if uav {
                            D3D11_BIND_UNORDERED_ACCESS
                        } else {
                            D3D11_BIND_SHADER_RESOURCE
                        };
                        let b = self.buffer(&r.data, bind, D3D11_USAGE_DEFAULT, 0);
                        let n = r.data.len() as u32 / r.components;
                        if uav {
                            let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                                Format: format(r.ty, r.components),
                                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                                Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Buffer: D3D11_BUFFER_UAV {
                                        FirstElement: 0,
                                        NumElements: n,
                                        Flags: 0,
                                    },
                                },
                            };
                            let mut v = None;
                            self.dev
                                .CreateUnorderedAccessView(&b, Some(&desc), Some(&mut v))
                                .map_err(|e| e.to_string())?;
                            ctx.CSSetUnorderedAccessViews(r.slot, 1, Some(&v), None);
                            out = Out::Buffer(b);
                        } else {
                            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                                Format: format(r.ty, r.components),
                                ViewDimension: D3D11_SRV_DIMENSION_BUFFER,
                                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Buffer: D3D11_BUFFER_SRV {
                                        Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                                        Anonymous2: D3D11_BUFFER_SRV_1 { NumElements: n },
                                    },
                                },
                            };
                            let mut v = None;
                            self.dev
                                .CreateShaderResourceView(&b, Some(&desc), Some(&mut v))
                                .map_err(|e| e.to_string())?;
                            ctx.CSSetShaderResources(r.slot, Some(&[v]));
                        }
                    }
                    BindingKind::SampledImage | BindingKind::StorageImage => {
                        let uav = r.kind == BindingKind::StorageImage;
                        let sh = r.shape;
                        let bind = if uav {
                            D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_SHADER_RESOURCE.0
                        } else {
                            D3D11_BIND_SHADER_RESOURCE.0
                        };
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
                            let init = D3D11_SUBRESOURCE_DATA {
                                pSysMem: r.data.as_ptr() as _,
                                SysMemPitch: row,
                                SysMemSlicePitch: row * sh.h,
                            };
                            let mut t = None;
                            self.dev
                                .CreateTexture3D(&desc, Some(&init), Some(&mut t))
                                .map_err(|e| e.to_string())?;
                            let t = t.unwrap();
                            if uav {
                                let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                                    Format: format(r.ty, r.components),
                                    ViewDimension: D3D11_UAV_DIMENSION_TEXTURE3D,
                                    Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                                        Texture3D: D3D11_TEX3D_UAV {
                                            MipSlice: 0,
                                            FirstWSlice: 0,
                                            WSize: sh.d,
                                        },
                                    },
                                };
                                let mut v = None;
                                self.dev
                                    .CreateUnorderedAccessView(&t, Some(&desc), Some(&mut v))
                                    .map_err(|e| e.to_string())?;
                                ctx.CSSetUnorderedAccessViews(r.slot, 1, Some(&v), None);
                                out = Out::Tex3D(t, sh.w * r.components, sh.h, sh.d);
                            } else {
                                let mut v = None;
                                self.dev
                                    .CreateShaderResourceView(&t, None, Some(&mut v))
                                    .map_err(|e| e.to_string())?;
                                ctx.CSSetShaderResources(r.slot, Some(&[v]));
                            }
                        } else {
                            let cube = r.dim == 6 || r.dim == 10;
                            let desc = D3D11_TEXTURE2D_DESC {
                                Width: sh.w,
                                Height: sh.h,
                                MipLevels: 1,
                                ArraySize: sh.layers,
                                Format: format(r.ty, r.components),
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Usage: D3D11_USAGE_DEFAULT,
                                BindFlags: bind as u32,
                                CPUAccessFlags: 0,
                                MiscFlags: if cube {
                                    D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32
                                } else {
                                    0
                                },
                            };
                            let layer = (row * sh.h / 4) as usize;
                            let inits: Vec<D3D11_SUBRESOURCE_DATA> = (0..sh.layers as usize)
                                .map(|l| D3D11_SUBRESOURCE_DATA {
                                    pSysMem: r.data[l * layer..].as_ptr() as _,
                                    SysMemPitch: row,
                                    SysMemSlicePitch: 0,
                                })
                                .collect();
                            let mut t = None;
                            self.dev
                                .CreateTexture2D(&desc, Some(inits.as_ptr()), Some(&mut t))
                                .map_err(|e| e.to_string())?;
                            let t = t.unwrap();
                            if uav {
                                let desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                                    Format: format(r.ty, r.components),
                                    ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
                                    Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                                        Texture2D: D3D11_TEX2D_UAV { MipSlice: 0 },
                                    },
                                };
                                let mut v = None;
                                self.dev
                                    .CreateUnorderedAccessView(&t, Some(&desc), Some(&mut v))
                                    .map_err(|e| e.to_string())?;
                                ctx.CSSetUnorderedAccessViews(r.slot, 1, Some(&v), None);
                                out = Out::Tex2D(t, sh.w * r.components, sh.h, sh.layers);
                            } else {
                                let desc = srv_desc(r.dim, r.ty, r.components, sh.layers);
                                let mut v = None;
                                self.dev
                                    .CreateShaderResourceView(&t, Some(&desc), Some(&mut v))
                                    .map_err(|e| e.to_string())?;
                                ctx.CSSetShaderResources(r.slot, Some(&[v]));
                            }
                        }
                    }
                    BindingKind::StorageBuffer => {
                        return Err("structured/raw buffers not in the D3D11 harness yet".into());
                    }
                }
                outs.push(out);
            }
            ctx.Dispatch(1, 1, 1);
            let mut result = vec![];
            for o in outs {
                result.push(match o {
                    Out::None => None,
                    Out::Buffer(b) => {
                        let mut desc = D3D11_BUFFER_DESC::default();
                        b.GetDesc(&mut desc);
                        let staging_desc = D3D11_BUFFER_DESC {
                            Usage: D3D11_USAGE_STAGING,
                            BindFlags: 0,
                            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                            ..desc
                        };
                        let mut s = None;
                        self.dev
                            .CreateBuffer(&staging_desc, None, Some(&mut s))
                            .unwrap();
                        let s = s.unwrap();
                        ctx.CopyResource(&s, &b);
                        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                        ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                        let v = std::slice::from_raw_parts(
                            m.pData as *const u32,
                            (desc.ByteWidth / 4) as usize,
                        )
                        .to_vec();
                        ctx.Unmap(&s, 0);
                        Some(v)
                    }
                    Out::Tex2D(t, w, h, layers) => {
                        let mut desc = D3D11_TEXTURE2D_DESC::default();
                        t.GetDesc(&mut desc);
                        let sd = D3D11_TEXTURE2D_DESC {
                            Usage: D3D11_USAGE_STAGING,
                            BindFlags: 0,
                            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                            MiscFlags: 0,
                            ..desc
                        };
                        let mut s = None;
                        self.dev.CreateTexture2D(&sd, None, Some(&mut s)).unwrap();
                        let s = s.unwrap();
                        ctx.CopyResource(&s, &t);
                        let mut v = vec![];
                        for l in 0..layers {
                            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                            ctx.Map(&s, l, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                            for y in 0..h {
                                let row = (m.pData as *const u8).add((y * m.RowPitch) as usize)
                                    as *const u32;
                                v.extend_from_slice(std::slice::from_raw_parts(row, w as usize));
                            }
                            ctx.Unmap(&s, l);
                        }
                        Some(v)
                    }
                    Out::Tex3D(t, w, h, d) => {
                        let mut desc = D3D11_TEXTURE3D_DESC::default();
                        t.GetDesc(&mut desc);
                        let sd = D3D11_TEXTURE3D_DESC {
                            Usage: D3D11_USAGE_STAGING,
                            BindFlags: 0,
                            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                            ..desc
                        };
                        let mut s = None;
                        self.dev.CreateTexture3D(&sd, None, Some(&mut s)).unwrap();
                        let s = s.unwrap();
                        ctx.CopyResource(&s, &t);
                        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                        ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                        let mut v = vec![];
                        for z in 0..d {
                            for y in 0..h {
                                let row = (m.pData as *const u8)
                                    .add((z * m.DepthPitch + y * m.RowPitch) as usize)
                                    as *const u32;
                                v.extend_from_slice(std::slice::from_raw_parts(row, w as usize));
                            }
                        }
                        ctx.Unmap(&s, 0);
                        Some(v)
                    }
                });
            }
            Ok(result)
        }
    }
}

fn srv_desc(dim: u32, ty: Ty, components: u32, layers: u32) -> D3D11_SHADER_RESOURCE_VIEW_DESC {
    let (vd, anon) = match dim {
        6 => (
            D3D11_SRV_DIMENSION_TEXTURECUBE,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCube: D3D11_TEXCUBE_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        ),
        10 => (
            D3D11_SRV_DIMENSION_TEXTURECUBEARRAY,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCubeArray: D3D11_TEXCUBE_ARRAY_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    First2DArrayFace: 0,
                    NumCubes: layers / 6,
                },
            },
        ),
        8 => (
            D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    FirstArraySlice: 0,
                    ArraySize: layers,
                },
            },
        ),
        _ => (
            D3D11_SRV_DIMENSION_TEXTURE2D,
            D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        ),
    };
    D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format(ty, components),
        ViewDimension: vd,
        Anonymous: anon,
    }
}

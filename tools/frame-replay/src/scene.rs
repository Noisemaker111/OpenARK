//! Rebuilds a recording on a live device: every resource with its contents at the start of the frame, the pipeline
//! state the frame began with, and the frame itself as a list of calls.
use crate::ops::{Op, STAGES, Shader, Stage};
use crate::recording::{Chunk, Error, Node, Recording, Tag};
use std::collections::{BTreeMap, HashMap, HashSet};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR};

#[derive(Clone)]
pub enum Texture {
    Buffer(ID3D11Buffer),
    D1(ID3D11Texture1D),
    D2(ID3D11Texture2D),
    D3(ID3D11Texture3D),
}

impl Texture {
    pub fn resource(&self) -> ID3D11Resource {
        match self {
            Texture::Buffer(b) => b.cast(),
            Texture::D1(t) => t.cast(),
            Texture::D2(t) => t.cast(),
            Texture::D3(t) => t.cast(),
        }
        .expect("every buffer and texture is a resource")
    }
}

/// Every object of the recording by its recorded id.
#[derive(Default)]
pub struct Objects {
    pub textures: HashMap<u64, Texture>,
    pub shaders: HashMap<u64, Shader>,
    /// Shader id to the FNV-1a hash of its code, the name used for a shader everywhere in the project.
    pub shader_hash: HashMap<u64, u64>,
    srvs: HashMap<u64, ID3D11ShaderResourceView>,
    rtvs: HashMap<u64, ID3D11RenderTargetView>,
    dsvs: HashMap<u64, ID3D11DepthStencilView>,
    uavs: HashMap<u64, ID3D11UnorderedAccessView>,
    /// View id to the resource it shows.
    pub view_of: HashMap<u64, u64>,
    samplers: HashMap<u64, ID3D11SamplerState>,
    layouts: HashMap<u64, ID3D11InputLayout>,
    blends: HashMap<u64, ID3D11BlendState>,
    depths: HashMap<u64, ID3D11DepthStencilState>,
    rasters: HashMap<u64, ID3D11RasterizerState>,
    queries: HashMap<u64, ID3D11Asynchronous>,
    predicates: HashMap<u64, ID3D11Predicate>,
    contexts: HashMap<u64, usize>,
    lists: HashMap<u64, usize>,
}

/// One call of the frame: which context it is made on (0 is the immediate one) and what it was in the recording.
#[derive(Clone)]
pub struct Call {
    pub context: usize,
    pub op: Op,
    /// Index into [`Recording::chunks`].
    pub chunk: usize,
}

pub struct Scene {
    pub device: ID3D11Device,
    pub contexts: Vec<ID3D11DeviceContext>,
    pub objects: Objects,
    pub start: Vec<Op>,
    pub calls: Vec<Call>,
    pub list_count: usize,
    /// Resources the frame writes, with a copy of their contents at its start: (live, copy).
    pub restore: Vec<(ID3D11Resource, ID3D11Resource)>,
    /// The texture the frame presents.
    pub screen: Option<u64>,
    /// Calls the replayer leaves out, by name and count: reads back to the CPU and the present.
    pub skipped: BTreeMap<String, usize>,
}

pub fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3))
}

/// Copies 4-byte fields into a description made only of 4-byte fields.
///
/// # Safety
/// `T` must be plain data that is valid for any bit pattern.
unsafe fn plain<T: Default>(words: &[u32]) -> T {
    let mut t = T::default();
    let n = (words.len() * 4).min(size_of::<T>());
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, &mut t as *mut T as *mut u8, n) };
    t
}

/// A view description, or none when the game asked for the default one.
unsafe fn view_desc<T: Default>(n: &Node) -> Option<T> {
    (n.tag != Tag::Null).then(|| unsafe { plain(&n.words()) })
}

fn made<T>(o: Option<T>) -> Result<T, Error> {
    o.ok_or_else(|| "the driver returned nothing".into())
}

struct Builder<'a> {
    rec: &'a Recording,
    dev: ID3D11Device,
    imm: ID3D11DeviceContext,
    o: Objects,
    contexts: Vec<ID3D11DeviceContext>,
    screen: Option<u64>,
}

impl Builder<'_> {
    fn initial(&self, n: &Node) -> Vec<D3D11_SUBRESOURCE_DATA> {
        let data = n.children.iter().filter(|c| c.name == "SubresourceContents").map(|c| self.rec.blob(c));
        let pitches = n.find("pInitialData").map(|p| p.children.iter().collect::<Vec<_>>()).unwrap_or_default();
        data.zip(pitches)
            .filter(|(d, _)| !d.is_empty())
            .map(|(d, p)| D3D11_SUBRESOURCE_DATA {
                pSysMem: d.as_ptr() as _,
                SysMemPitch: p.num("SysMemPitch").unwrap_or(0),
                SysMemSlicePitch: p.num("SysMemSlicePitch").unwrap_or(0),
            })
            .collect()
    }

    /// Creates the object a creation call made. False when the call creates nothing the replay needs.
    unsafe fn create(&mut self, c: &Chunk) -> Result<bool, Error> {
        let n = &c.root;
        let d = self.dev.clone();
        let Some(call) = c.name.strip_prefix("ID3D11Device").and_then(|s| s.split_once("::")).map(|s| s.1) else {
            return Ok(false);
        };
        unsafe {
            match call {
                "CreateClassLinkage" => return Ok(false),
                "CreateBuffer" => {
                    let desc: D3D11_BUFFER_DESC = plain(&n.get("pDesc")?.words());
                    let bytes = self.rec.blob(n.get("InitialData")?);
                    let init = D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr() as _, ..Default::default() };
                    let given = bytes.len() >= desc.ByteWidth as usize;
                    let mut b = None;
                    d.CreateBuffer(&desc, given.then_some(&init as *const _), Some(&mut b))?;
                    self.o.textures.insert(n.id("pBuffer")?, Texture::Buffer(made(b)?));
                }
                "CreateTexture1D" | "CreateTexture2D" | "CreateTexture2D1" | "CreateTexture3D" | "CreateTexture3D1" => {
                    let words = n.get("Descriptor").or_else(|_| n.get("pDesc"))?.words();
                    let init = self.initial(n);
                    let id = n.id("pTexture").or_else(|_| n.id("pTexture1D")).or_else(|_| n.id("pTexture2D")).or_else(|_| n.id("pTexture3D"))?;
                    let made_tex = match call {
                        "CreateTexture1D" => {
                            let desc: D3D11_TEXTURE1D_DESC = plain(&words);
                            let mut t = None;
                            d.CreateTexture1D(&desc, (!init.is_empty()).then_some(init.as_ptr()), Some(&mut t))?;
                            Texture::D1(made(t)?)
                        }
                        "CreateTexture3D" | "CreateTexture3D1" => {
                            let desc: D3D11_TEXTURE3D_DESC = plain(&words);
                            let full = init.len() >= levels(desc.MipLevels, desc.Width.max(desc.Height).max(desc.Depth)) as usize;
                            let mut t = None;
                            d.CreateTexture3D(&desc, full.then_some(init.as_ptr()), Some(&mut t))?;
                            Texture::D3(made(t)?)
                        }
                        _ => {
                            let mut desc: D3D11_TEXTURE2D_DESC = plain(&words);
                            // Sharing between processes means nothing here.
                            desc.MiscFlags &= !(D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32;
                            let full = init.len() >= (levels(desc.MipLevels, desc.Width.max(desc.Height)) * desc.ArraySize) as usize;
                            let mut t = None;
                            d.CreateTexture2D(&desc, full.then_some(init.as_ptr()), Some(&mut t))?;
                            Texture::D2(made(t)?)
                        }
                    };
                    self.o.textures.insert(id, made_tex);
                }
                "CreateVertexShader" | "CreatePixelShader" | "CreateComputeShader" | "CreateHullShader" | "CreateDomainShader" | "CreateGeometryShader" => {
                    let code = self.rec.blob(n.get("pShaderBytecode")?);
                    let id = n.id("pShader")?;
                    macro_rules! shader {
                        ($f:ident, $k:ident) => {{
                            let mut s = None;
                            d.$f(code, None, Some(&mut s))?;
                            Shader::$k(made(s)?)
                        }};
                    }
                    let s = match call {
                        "CreateVertexShader" => shader!(CreateVertexShader, Vs),
                        "CreatePixelShader" => shader!(CreatePixelShader, Ps),
                        "CreateComputeShader" => shader!(CreateComputeShader, Cs),
                        "CreateHullShader" => shader!(CreateHullShader, Hs),
                        "CreateDomainShader" => shader!(CreateDomainShader, Ds),
                        _ => shader!(CreateGeometryShader, Gs),
                    };
                    self.o.shaders.insert(id, s);
                    self.o.shader_hash.insert(id, fnv(code));
                }
                "CreateInputLayout" => {
                    let code = self.rec.blob(n.get("pShaderBytecodeWithInputSignature")?);
                    let els = &n.get("pInputElementDescs")?.children;
                    let names: Vec<Vec<u8>> = els.iter().map(|e| Ok([e.get("SemanticName")?.text.as_bytes(), &[0]].concat())).collect::<Result<_, Error>>()?;
                    let desc: Vec<D3D11_INPUT_ELEMENT_DESC> = els
                        .iter()
                        .zip(&names)
                        .map(|(e, name)| {
                            Ok(D3D11_INPUT_ELEMENT_DESC {
                                SemanticName: PCSTR(name.as_ptr()),
                                SemanticIndex: e.num("SemanticIndex")?,
                                Format: DXGI_FORMAT(e.num("Format")? as i32),
                                InputSlot: e.num("InputSlot")?,
                                AlignedByteOffset: e.num("AlignedByteOffset")?,
                                InputSlotClass: D3D11_INPUT_CLASSIFICATION(e.num("InputSlotClass")? as i32),
                                InstanceDataStepRate: e.num("InstanceDataStepRate")?,
                            })
                        })
                        .collect::<Result<_, Error>>()?;
                    let mut l = None;
                    d.CreateInputLayout(&desc, code, Some(&mut l))?;
                    self.o.layouts.insert(n.id("pInputLayout")?, made(l)?);
                }
                "CreateShaderResourceView" | "CreateRenderTargetView" | "CreateDepthStencilView" | "CreateUnorderedAccessView" => {
                    let of = n.id("pResource")?;
                    let r = self.o.textures.get(&of).ok_or_else(|| format!("{call} of unknown resource {of}"))?.resource();
                    let (id, desc) = (n.id("pView")?, n.get("pDesc")?);
                    macro_rules! view {
                        ($f:ident, $desc:ty, $map:ident) => {{
                            let desc: Option<$desc> = view_desc(desc);
                            let mut v = None;
                            d.$f(&r, desc.as_ref().map(|x| x as *const _), Some(&mut v))?;
                            self.o.$map.insert(id, made(v)?);
                        }};
                    }
                    match call {
                        "CreateShaderResourceView" => view!(CreateShaderResourceView, D3D11_SHADER_RESOURCE_VIEW_DESC, srvs),
                        "CreateRenderTargetView" => view!(CreateRenderTargetView, D3D11_RENDER_TARGET_VIEW_DESC, rtvs),
                        "CreateDepthStencilView" => view!(CreateDepthStencilView, D3D11_DEPTH_STENCIL_VIEW_DESC, dsvs),
                        _ => view!(CreateUnorderedAccessView, D3D11_UNORDERED_ACCESS_VIEW_DESC, uavs),
                    }
                    self.o.view_of.insert(id, of);
                }
                "CreateSamplerState" => {
                    let desc: D3D11_SAMPLER_DESC = plain(&first_struct(n)?.words());
                    let mut s = None;
                    d.CreateSamplerState(&desc, Some(&mut s))?;
                    self.o.samplers.insert(last_id(n)?, made(s)?);
                }
                "CreateRasterizerState" => {
                    let desc: D3D11_RASTERIZER_DESC = plain(&first_struct(n)?.words());
                    let mut s = None;
                    d.CreateRasterizerState(&desc, Some(&mut s))?;
                    self.o.rasters.insert(last_id(n)?, made(s)?);
                }
                "CreateDepthStencilState" => {
                    let x = first_struct(n)?;
                    let face = |k: &str| -> Result<D3D11_DEPTH_STENCILOP_DESC, Error> { Ok(plain(&x.get(k)?.words())) };
                    let desc = D3D11_DEPTH_STENCIL_DESC {
                        DepthEnable: (x.num("DepthEnable")? != 0).into(),
                        DepthWriteMask: D3D11_DEPTH_WRITE_MASK(x.num("DepthWriteMask")? as i32),
                        DepthFunc: D3D11_COMPARISON_FUNC(x.num("DepthFunc")? as i32),
                        StencilEnable: (x.num("StencilEnable")? != 0).into(),
                        StencilReadMask: x.num("StencilReadMask")? as u8,
                        StencilWriteMask: x.num("StencilWriteMask")? as u8,
                        FrontFace: face("FrontFace")?,
                        BackFace: face("BackFace")?,
                    };
                    let mut s = None;
                    d.CreateDepthStencilState(&desc, Some(&mut s))?;
                    self.o.depths.insert(last_id(n)?, made(s)?);
                }
                "CreateBlendState" => {
                    let x = first_struct(n)?;
                    let mut desc = D3D11_BLEND_DESC {
                        AlphaToCoverageEnable: (x.num("AlphaToCoverageEnable")? != 0).into(),
                        IndependentBlendEnable: (x.num("IndependentBlendEnable")? != 0).into(),
                        ..Default::default()
                    };
                    for (t, n) in desc.RenderTarget.iter_mut().zip(&x.get("RenderTarget")?.children) {
                        let w = n.words();
                        *t = plain(&w[..7]);
                        t.RenderTargetWriteMask = w[7] as u8;
                    }
                    let mut s = None;
                    d.CreateBlendState(&desc, Some(&mut s))?;
                    self.o.blends.insert(last_id(n)?, made(s)?);
                }
                "CreateQuery" => {
                    let desc: D3D11_QUERY_DESC = plain(&first_struct(n)?.words());
                    let mut q = None;
                    d.CreateQuery(&desc, Some(&mut q))?;
                    self.o.queries.insert(last_id(n)?, made(q)?.cast()?);
                }
                "CreatePredicate" => {
                    let desc: D3D11_QUERY_DESC = plain(&first_struct(n)?.words());
                    let mut q = None;
                    d.CreatePredicate(&desc, Some(&mut q))?;
                    let (id, p) = (last_id(n)?, made(q)?);
                    self.o.queries.insert(id, p.cast()?);
                    self.o.predicates.insert(id, p);
                }
                "CreateDeferredContext" => {
                    let mut x = None;
                    d.CreateDeferredContext(0, Some(&mut x))?;
                    self.o.contexts.insert(last_id(n)?, self.contexts.len());
                    self.contexts.push(made(x)?);
                }
                other => return Err(format!("the replayer does not know ID3D11Device::{other}").into()),
            }
        }
        Ok(true)
    }

    /// The window's back buffer, recorded as a texture the game never created itself.
    unsafe fn back_buffer(&mut self, n: &Node) -> Result<(), Error> {
        let words = n.children.iter().find(|c| c.tag == Tag::Struct && c.name.contains("esc")).ok_or("back buffer without a description")?.words();
        let mut desc: D3D11_TEXTURE2D_DESC = unsafe { plain(&words) };
        desc.MiscFlags = 0;
        let id = last_id(n)?;
        let mut t = None;
        unsafe { self.dev.CreateTexture2D(&desc, None, Some(&mut t))? };
        self.o.textures.insert(id, Texture::D2(made(t)?));
        self.screen = Some(id);
        Ok(())
    }

    /// Puts recorded contents into a resource through a CPU-side copy, the only way that works for depth textures.
    unsafe fn fill(&self, n: &Node) -> Result<(), Error> {
        let id = n.id("id")?;
        let Some(t) = self.o.textures.get(&id) else { return Ok(()) };
        let mut rows = vec![];
        let (mut row, mut slice) = (0, 0);
        for c in &n.children {
            match c.name.as_str() {
                "RowPitch" => row = c.u32(),
                "DepthPitch" => slice = c.u32(),
                "SubresourceContents" | "MapData" | "Contents" => {
                    let b = self.rec.blob(c);
                    if !b.is_empty() {
                        rows.push(D3D11_SUBRESOURCE_DATA { pSysMem: b.as_ptr() as _, SysMemPitch: row, SysMemSlicePitch: slice });
                    }
                }
                _ => {}
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        let (stage, read) = (D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32);
        unsafe {
            match t {
                Texture::D2(t) => {
                    let mut d = D3D11_TEXTURE2D_DESC::default();
                    t.GetDesc(&mut d);
                    if d.SampleDesc.Count > 1 || rows.len() < (d.MipLevels * d.ArraySize) as usize {
                        return Err(format!("start contents of texture {id}: {} of {} parts, {} samples", rows.len(), d.MipLevels * d.ArraySize, d.SampleDesc.Count).into());
                    }
                    (d.Usage, d.BindFlags, d.CPUAccessFlags) = (stage, 0, read);
                    d.MiscFlags &= D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32;
                    let mut s = None;
                    self.dev.CreateTexture2D(&d, Some(rows.as_ptr()), Some(&mut s))?;
                    self.imm.CopyResource(t, &made(s)?);
                }
                Texture::D3(t) => {
                    let mut d = D3D11_TEXTURE3D_DESC::default();
                    t.GetDesc(&mut d);
                    if rows.len() < d.MipLevels as usize {
                        return Err(format!("start contents of volume {id} are incomplete").into());
                    }
                    (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (stage, 0, read, 0);
                    let mut s = None;
                    self.dev.CreateTexture3D(&d, Some(rows.as_ptr()), Some(&mut s))?;
                    self.imm.CopyResource(t, &made(s)?);
                }
                Texture::Buffer(b) => {
                    let mut d = D3D11_BUFFER_DESC::default();
                    b.GetDesc(&mut d);
                    if d.Usage == D3D11_USAGE_DEFAULT {
                        self.imm.UpdateSubresource(b, 0, None, rows[0].pSysMem, 0, 0);
                    }
                }
                Texture::D1(_) => return Err(format!("start contents of 1D texture {id} are not supported").into()),
            }
        }
        Ok(())
    }
}

fn levels(given: u32, size: u32) -> u32 {
    if given == 0 { 32 - size.leading_zeros() } else { given }
}
fn first_struct(n: &Node) -> Result<&Node, Error> {
    n.children.iter().find(|c| c.tag == Tag::Struct).ok_or_else(|| "creation call without a description".into())
}
fn last_id(n: &Node) -> Result<u64, Error> {
    Ok(n.children.iter().rfind(|c| c.tag == Tag::Id).ok_or("creation call without a result")?.u64())
}

/// Looks up each id, where 0 is an empty slot and an unknown id is an error naming it.
fn slots<T: Clone>(map: &HashMap<u64, T>, ids: &[u64], what: &str) -> Result<Vec<Option<T>>, Error> {
    ids.iter().map(|i| one(map, *i, what)).collect()
}
fn one<T: Clone>(map: &HashMap<u64, T>, id: u64, what: &str) -> Result<Option<T>, Error> {
    if id == 0 {
        return Ok(None);
    }
    map.get(&id).cloned().map(Some).ok_or_else(|| format!("unknown {what} {id}").into())
}

impl Objects {
    fn buffer(&self, id: u64) -> Result<Option<ID3D11Buffer>, Error> {
        match self.textures.get(&id) {
            None if id == 0 => Ok(None),
            Some(Texture::Buffer(b)) => Ok(Some(b.clone())),
            _ => Err(format!("unknown buffer {id}").into()),
        }
    }
    fn buffers(&self, ids: &[u64]) -> Result<Vec<Option<ID3D11Buffer>>, Error> {
        ids.iter().map(|i| self.buffer(*i)).collect()
    }
    fn need(&self, n: &Node, key: &str) -> Result<ID3D11Resource, Error> {
        let id = n.id(key)?;
        Ok(self.textures.get(&id).ok_or_else(|| format!("unknown resource {id}"))?.resource())
    }
}

/// Turns one recorded call into an op, noting the resources it writes. None for calls with nothing to replay.
fn frame_op(o: &mut Objects, call: &str, n: &Node, writes: &mut HashSet<u64>) -> Result<Option<Op>, Error> {
    let stage = STAGES.iter().find(|(_, p)| call.starts_with(p)).map(|s| s.0);
    let mut wrote = |id: u64| {
        writes.insert(id);
    };
    let view = |o: &Objects, id: u64| o.view_of.get(&id).copied().unwrap_or(0);
    let boxed = |n: &Node, k: &str| n.find(k).filter(|b| b.tag == Tag::Struct).map(|b| unsafe { plain::<D3D11_BOX>(&b.words()) });
    let four = |n: &Node, k: &str| -> Result<[u32; 4], Error> { Ok(n.nums(k)?.get(..4).ok_or("expected 4 values")?.try_into()?) };
    if let Some(s) = stage {
        let rest = &call[2..];
        return Ok(Some(match rest {
            "SetShader" => {
                let id = n.children.iter().find(|c| c.tag == Tag::Id && c.name != "Context").ok_or("no shader id")?.u64();
                Op::Shader(s, one(&o.shaders, id, "shader")?)
            }
            "SetConstantBuffers" => Op::ConstantBuffers(s, n.num("StartSlot")?, o.buffers(&n.ids("ppConstantBuffers")?)?),
            "SetShaderResources" => Op::Views(s, n.num("StartSlot")?, slots(&o.srvs, &n.ids("ppShaderResourceViews")?, "view")?),
            "SetSamplers" => Op::Samplers(s, n.num("StartSlot")?, slots(&o.samplers, &n.ids("ppSamplers")?, "sampler")?),
            "SetUnorderedAccessViews" => {
                let ids = n.ids("ppUnorderedAccessViews")?;
                ids.iter().for_each(|i| wrote(view(o, *i)));
                Op::CsUavs(n.num("StartSlot")?, slots(&o.uavs, &ids, "writable view")?, n.nums("pUAVInitialCounts")?)
            }
            other => return Err(format!("the replayer does not know {}{other}", &call[..2]).into()),
        }));
    }
    let targets = |o: &Objects, n: &Node, writes: &mut dyn FnMut(u64)| -> Result<_, Error> {
        let (ids, d) = (n.ids("ppRenderTargetViews")?, n.id("pDepthStencilView")?);
        ids.iter().chain([&d]).for_each(|i| writes(view(o, *i)));
        Ok((slots(&o.rtvs, &ids, "target")?, one(&o.dsvs, d, "depth view")?))
    };
    Ok(Some(match call {
        "IASetInputLayout" => Op::InputLayout(one(&o.layouts, n.id("pInputLayout")?, "layout")?),
        "IASetVertexBuffers" => Op::VertexBuffers(n.num("StartSlot")?, o.buffers(&n.ids("ppVertexBuffers")?)?, n.nums("pStrides")?, n.nums("pOffsets")?),
        "IASetIndexBuffer" => Op::IndexBuffer(o.buffer(n.id("pIndexBuffer")?)?, DXGI_FORMAT(n.num("Format")? as i32), n.num("Offset")?),
        "IASetPrimitiveTopology" => Op::Topology(D3D_PRIMITIVE_TOPOLOGY(n.num("Topology")? as i32)),
        "RSSetViewports" => Op::Viewports(n.get("pViewports")?.children.iter().map(|v| unsafe { plain(&v.words()) }).collect()),
        "RSSetScissorRects" | "RSSetScissors" => Op::Scissors(n.get("pRects")?.children.iter().map(|v| unsafe { plain::<RECT>(&v.words()) }).collect()),
        "RSSetState" => Op::Raster(one(&o.rasters, last_id(n)?, "raster state")?),
        "OMSetBlendState" => {
            let f = four(n, "BlendFactor").unwrap_or([1f32.to_bits(); 4]).map(f32::from_bits);
            Op::Blend(one(&o.blends, n.id("pBlendState")?, "blend state")?, f, n.num("SampleMask")?)
        }
        "OMSetDepthStencilState" => Op::DepthStencil(one(&o.depths, n.id("pDepthStencilState")?, "depth state")?, n.num("StencilRef")?),
        "OMSetRenderTargets" => {
            let (t, d) = targets(o, n, &mut wrote)?;
            Op::Targets(t, d)
        }
        "OMSetRenderTargetsAndUnorderedAccessViews" => {
            let u = n.ids("ppUnorderedAccessViews")?;
            u.iter().for_each(|i| wrote(view(o, *i)));
            let (t, d) = targets(o, n, &mut wrote)?;
            Op::TargetsAndUavs(t, d, n.num("UAVStartSlot")?, slots(&o.uavs, &u, "writable view")?, n.nums("pUAVInitialCounts")?)
        }
        "SOSetTargets" => {
            let ids = n.ids("ppSOTargets")?;
            ids.iter().for_each(|i| wrote(*i));
            Op::StreamOut(o.buffers(&ids)?, n.nums("pOffsets")?)
        }
        "Draw" => Op::Draw(n.num("VertexCount")?, n.num("StartVertexLocation")?),
        "DrawIndexed" => Op::DrawIndexed(n.num("IndexCount")?, n.num("StartIndexLocation")?, n.num("BaseVertexLocation")? as i32),
        "DrawInstanced" => {
            Op::DrawInstanced(n.num("VertexCountPerInstance")?, n.num("InstanceCount")?, n.num("StartVertexLocation")?, n.num("StartInstanceLocation")?)
        }
        "DrawIndexedInstanced" => Op::DrawIndexedInstanced(
            n.num("IndexCountPerInstance")?,
            n.num("InstanceCount")?,
            n.num("StartIndexLocation")?,
            n.num("BaseVertexLocation")? as i32,
            n.num("StartInstanceLocation")?,
        ),
        "DrawAuto" => Op::DrawAuto,
        "DrawInstancedIndirect" | "DrawIndexedInstancedIndirect" | "DispatchIndirect" => {
            let b = o.buffer(n.id("pBufferForArgs")?)?.ok_or("indirect draw without arguments")?;
            let at = n.num("AlignedByteOffsetForArgs")?;
            match call {
                "DrawInstancedIndirect" => Op::DrawIndirect(b, at),
                "DispatchIndirect" => Op::DispatchIndirect(b, at),
                _ => Op::DrawIndexedIndirect(b, at),
            }
        }
        "Dispatch" => Op::Dispatch(n.num("ThreadGroupCountX")?, n.num("ThreadGroupCountY")?, n.num("ThreadGroupCountZ")?),
        "ClearRenderTargetView" => {
            let id = n.id("pRenderTargetView")?;
            wrote(view(o, id));
            Op::ClearTarget(one(&o.rtvs, id, "target")?.ok_or("clear of no target")?, four(n, "ColorRGBA")?.map(f32::from_bits))
        }
        "ClearDepthStencilView" => {
            let id = n.id("pDepthStencilView")?;
            wrote(view(o, id));
            Op::ClearDepth(one(&o.dsvs, id, "depth view")?.ok_or("clear of no depth")?, n.num("ClearFlags")?, n.get("Depth")?.f32(), n.num("Stencil")? as u8)
        }
        "ClearUnorderedAccessViewUint" | "ClearUnorderedAccessViewFloat" => {
            let id = n.id("pUnorderedAccessView")?;
            wrote(view(o, id));
            let v = one(&o.uavs, id, "writable view")?.ok_or("clear of no view")?;
            let w = four(n, "Values")?;
            if call.ends_with("Uint") { Op::ClearUavUint(v, w) } else { Op::ClearUavFloat(v, w.map(f32::from_bits)) }
        }
        "CopyResource" => {
            wrote(n.id("pDstResource")?);
            Op::Copy(o.need(n, "pDstResource")?, o.need(n, "pSrcResource")?)
        }
        "CopySubresourceRegion" | "CopySubresourceRegion1" => {
            wrote(n.id("pDstResource")?);
            let at = [n.num("DstX")?, n.num("DstY")?, n.num("DstZ")?];
            Op::CopyRegion(o.need(n, "pDstResource")?, n.num("DstSubresource")?, at, o.need(n, "pSrcResource")?, n.num("SrcSubresource")?, boxed(n, "pSrcBox"))
        }
        "CopyStructureCount" => {
            wrote(n.id("pDstBuffer")?);
            let u = one(&o.uavs, n.id("pSrcView")?, "writable view")?.ok_or("count of no view")?;
            Op::CopyStructureCount(o.buffer(n.id("pDstBuffer")?)?.ok_or("count into no buffer")?, n.num("DstAlignedByteOffset")?, u)
        }
        "ResolveSubresource" => {
            wrote(n.id("pDstResource")?);
            Op::Resolve(o.need(n, "pDstResource")?, n.num("DstSubresource")?, o.need(n, "pSrcResource")?, n.num("SrcSubresource")?, DXGI_FORMAT(n.num("Format")? as i32))
        }
        "UpdateSubresource" | "UpdateSubresource1" => {
            wrote(n.id("pDstResource")?);
            let data = n.children.iter().find(|c| c.tag == Tag::Blob).ok_or("update without data")?;
            Op::Update(o.need(n, "pDstResource")?, n.num("DstSubresource")?, boxed(n, "pDstBox"), n.num("SrcRowPitch")?, n.num("SrcDepthPitch")?, data.u64() as usize)
        }
        "Unmap" => {
            let kind = D3D11_MAP(n.num("MapType")? as i32);
            let data = n.children.iter().find(|c| c.tag == Tag::Blob);
            match data {
                Some(data) if kind != D3D11_MAP_READ => {
                    wrote(n.id("pResource")?);
                    let at = n.children.iter().find(|c| c.name.contains("start of written")).map_or(0, Node::u32);
                    Op::Write(o.need(n, "pResource")?, n.num("Subresource")?, kind, at, data.u64() as usize)
                }
                _ => return Ok(None),
            }
        }
        "GenerateMips" => {
            let id = last_id(n)?;
            wrote(view(o, id));
            Op::GenerateMips(one(&o.srvs, id, "view")?.ok_or("mips of no view")?)
        }
        "Begin" | "End" => {
            let q = one(&o.queries, last_id(n)?, "query")?.ok_or("no query")?;
            if call == "Begin" { Op::Begin(q) } else { Op::End(q) }
        }
        "SetPredication" => Op::Predicate(one(&o.predicates, n.id("pPredicate")?, "predicate")?, n.num("PredicateValue")? != 0),
        "ClearState" => Op::ClearState,
        "Flush" => Op::Flush,
        "FinishCommandlist" | "FinishCommandList" => {
            let next = o.lists.len();
            let i = *o.lists.entry(n.id("pCommandList")?).or_insert(next);
            Op::Finish(i, n.num("RestoreDeferredContextState")? != 0)
        }
        // Reads back to the CPU cost the GPU nothing; debug names and priorities change nothing.
        "Map" | "DiscardResource" | "DiscardView" | "SetResourceMinLOD" | "PushMarker" | "SetMarker" | "PopMarker" | "BeginEvent" | "EndEvent" => {
            return Ok(None);
        },
        other => return Err(format!("the replayer does not know ID3D11DeviceContext::{other}").into()),
    }))
}

/// The pipeline state the frame started with, as calls.
fn start_ops(o: &mut Objects, n: &Node) -> Result<Vec<Op>, Error> {
    let s = n.get("state")?;
    let ia = s.get("IA")?;
    let vb: Vec<u64> = ia.ids("VBs")?;
    let mut out = vec![
        Op::InputLayout(one(&o.layouts, ia.id("Layout")?, "layout")?),
        Op::VertexBuffers(0, o.buffers(&vb)?, ia.nums("Strides")?, ia.nums("Offsets")?),
        Op::IndexBuffer(o.buffer(ia.id("IndexBuffer")?)?, DXGI_FORMAT(ia.num("IndexFormat")? as i32), ia.num("IndexOffset")?),
        Op::Topology(D3D_PRIMITIVE_TOPOLOGY(ia.num("Topo")? as i32)),
    ];
    for (stage, name) in STAGES {
        let x = s.get(name)?;
        out.push(Op::Shader(stage, one(&o.shaders, x.id("Object")?, "shader")?));
        out.push(Op::ConstantBuffers(stage, 0, o.buffers(&x.ids("ConstantBuffers")?)?));
        out.push(Op::Views(stage, 0, slots(&o.srvs, &x.ids("SRVs")?, "view")?));
        out.push(Op::Samplers(stage, 0, slots(&o.samplers, &x.ids("Samplers")?, "sampler")?));
    }
    let rs = s.get("RS")?;
    let some = |k: &str, count: &str| -> Result<Vec<&Node>, Error> { Ok(rs.get(k)?.children.iter().take(rs.num(count)? as usize).collect()) };
    out.push(Op::Viewports(some("Viewports", "NumViews")?.iter().map(|v| unsafe { plain(&v.words()) }).collect()));
    out.push(Op::Scissors(some("Scissors", "NumScissors")?.iter().map(|v| unsafe { plain::<RECT>(&v.words()) }).collect()));
    out.push(Op::Raster(one(&o.rasters, rs.id("State")?, "raster state")?));
    let om = s.get("OM")?;
    let factor = om.nums("BlendFactor")?;
    out.push(Op::Blend(one(&o.blends, om.id("BlendState")?, "blend state")?, std::array::from_fn(|i| f32::from_bits(factor[i])), om.num("SampleMask")?));
    out.push(Op::DepthStencil(one(&o.depths, om.id("DepthStencilState")?, "depth state")?, om.num("StencRef")?));
    out.push(Op::Targets(slots(&o.rtvs, &om.ids("RenderTargets")?, "target")?, one(&o.dsvs, om.id("DepthView")?, "depth view")?));
    Ok(out)
}

impl Scene {
    /// # Safety
    /// `device` must be a working D3D11 device; `rec` must outlive nothing here (its bytes are copied by the driver).
    pub unsafe fn build(rec: &Recording, device: &ID3D11Device) -> Result<Self, Error> {
        let imm = unsafe { device.GetImmediateContext()? };
        let mut b = Builder { rec, dev: device.clone(), imm: imm.clone(), o: Objects::default(), contexts: vec![imm.clone()], screen: None };
        let mut skipped = BTreeMap::new();
        let mut contents = vec![];
        let mut start_node = None;
        let mut frame = rec.chunks.len();
        for (i, c) in rec.chunks.iter().enumerate() {
            let named = |e: String| -> Error { format!("call {i} {}: {e}", c.name).into() };
            match c.name.as_str() {
                "Internal::DeviceInitialisation" => {
                    b.o.contexts.insert(c.root.id("ImmediateContext")?, 0);
                }
                "Internal::Initial Contents" => contents.push(&c.root),
                "Internal::Beginning of Capture" => {
                    start_node = Some(&c.root);
                    frame = i + 1;
                    break;
                }
                "IDXGISwapChain::GetBuffer" => unsafe { b.back_buffer(&c.root) }.map_err(|e| named(e.to_string()))?,
                // Loaded once before the frame and never changed since: these are that resource's contents.
                "ID3D11DeviceContext::UpdateSubresource" | "ID3D11DeviceContext::UpdateSubresource1" | "ID3D11DeviceContext::Unmap" => {
                    let call = c.name.rsplit("::").next().unwrap_or_default();
                    let op = frame_op(&mut b.o, call, &c.root, &mut HashSet::new()).map_err(|e| named(e.to_string()))?;
                    if let Some(op) = op {
                        unsafe { op.issue(&imm, &rec.blobs, &mut []) };
                    }
                }
                name => {
                    if !unsafe { b.create(c) }.map_err(|e| named(e.to_string()))? {
                        *skipped.entry(name.to_string()).or_default() += 1;
                    }
                }
            }
        }
        for n in contents {
            unsafe { b.fill(n)? };
        }
        let start = start_ops(&mut b.o, start_node.ok_or("the recording has no start state")?)?;
        let (mut calls, mut writes) = (vec![], HashSet::new());
        for (i, c) in rec.chunks.iter().enumerate().skip(frame) {
            let n = &c.root;
            let named = |e: Error| -> Error { format!("call {i} {}: {e}", c.name).into() };
            let context = n.find("Context").map_or(0, |x| b.o.contexts.get(&x.u64()).copied().unwrap_or(0));
            let op = match c.name.split_once("::") {
                // A list appears twice: where it was issued, then again after its contents, which is where it runs here.
                Some((_, "ExecuteCommandList")) => {
                    if n.find("DebugMessages").is_some() {
                        None
                    } else {
                        let id = n.id("CommandList")?;
                        let list = *b.o.lists.get(&id).ok_or_else(|| named("runs a list it never finished".into()))?;
                        Some(Op::Execute(list, n.num("RestoreContextState")? != 0))
                    }
                }
                Some((of, call)) if of.starts_with("ID3D11DeviceContext") || of.starts_with("ID3DUserDefined") => frame_op(&mut b.o, call, n, &mut writes).map_err(named)?,
                Some(("IDXGISwapChain", "Present")) => Some(Op::Present),
                _ => None,
            };
            match op {
                Some(op) => calls.push(Call { context, op, chunk: i }),
                None => *skipped.entry(c.name.clone()).or_default() += 1,
            }
        }
        let mut restore = vec![];
        for id in writes {
            let Some(t) = b.o.textures.get(&id) else { continue };
            if let Some(copy) = unsafe { spare(device, t)? } {
                unsafe { imm.CopyResource(&copy, &t.resource()) };
                restore.push((t.resource(), copy));
            }
        }
        unsafe { imm.Flush() };
        let list_count = b.o.lists.len();
        Ok(Scene { device: device.clone(), contexts: b.contexts, objects: b.o, start, calls, list_count, restore, screen: b.screen, skipped })
    }
}

/// An identical resource to keep the starting contents in, or none for one the CPU rewrites every time.
unsafe fn spare(dev: &ID3D11Device, t: &Texture) -> Result<Option<ID3D11Resource>, Error> {
    unsafe {
        Ok(match t {
            Texture::Buffer(b) => {
                let mut d = D3D11_BUFFER_DESC::default();
                b.GetDesc(&mut d);
                if d.Usage != D3D11_USAGE_DEFAULT {
                    return Ok(None);
                }
                let mut c = None;
                dev.CreateBuffer(&d, None, Some(&mut c))?;
                Some(made(c)?.cast()?)
            }
            Texture::D2(x) => {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                x.GetDesc(&mut d);
                if d.Usage != D3D11_USAGE_DEFAULT {
                    return Ok(None);
                }
                let mut c = None;
                dev.CreateTexture2D(&d, None, Some(&mut c))?;
                Some(made(c)?.cast()?)
            }
            Texture::D3(x) => {
                let mut d = D3D11_TEXTURE3D_DESC::default();
                x.GetDesc(&mut d);
                if d.Usage != D3D11_USAGE_DEFAULT {
                    return Ok(None);
                }
                let mut c = None;
                dev.CreateTexture3D(&d, None, Some(&mut c))?;
                Some(made(c)?.cast()?)
            }
            Texture::D1(_) => None,
        })
    }
}

/// The stage a shader belongs to.
pub fn stage_of(s: &Shader) -> Stage {
    match s {
        Shader::Vs(_) => Stage::Vs,
        Shader::Hs(_) => Stage::Hs,
        Shader::Ds(_) => Stage::Ds,
        Shader::Gs(_) => Stage::Gs,
        Shader::Ps(_) => Stage::Ps,
        Shader::Cs(_) => Stage::Cs,
    }
}

//! A small off-screen D3D11 program that records itself with RenderDoc, so the recorder, the exporter and the
//! replayer can be tested on the software renderer without ARK and without using the graphics card.
//! `record-sample <quiet renderdoc.dll> <capture path without extension>` records itself once;
//! `record-sample --loop <seconds> [card] [ark]` presents frames in a window that is never shown, for `recorder` to record from
//! outside; `card` uses the graphics card instead of the software renderer, `ark` a full-size window and buffer like
//! ARK's. That window is only opened on a desktop nobody sees.
use std::ffi::{c_char, c_void};
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{HSTRING, PCSTR, Result, s};

const HLSL: &str = r#"
cbuffer Object : register(b0) { float4 offset; float4 tint; };
Texture2D<float4> tex : register(t0);
SamplerState smp : register(s0);
RWTexture2D<float4> outp : register(u0);
struct V { float4 p : SV_Position; float2 uv : TEXCOORD0; };
V vs(float3 p : POSITION, float2 uv : TEXCOORD0, float2 inst : INST) {
  V o; o.p = float4(p + offset.xyz + float3(inst, 0), 1); o.uv = uv; return o;
}
float4 ps(V i) : SV_Target { return tex.Sample(smp, i.uv) * tint; }
[numthreads(8,8,1)] void cs(uint3 id : SV_DispatchThreadID) { outp[id.xy] = tex.Load(int3(id.xy % 4, 0)).bgra * tint; }
"#;

unsafe fn compile(entry: PCSTR, target: PCSTR) -> Vec<u8> {
    let (mut code, mut err) = (None, None);
    let r = unsafe { D3DCompile(HLSL.as_ptr() as _, HLSL.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut err)) };
    let text = |b: &ID3DBlob| unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec() };
    if r.is_err() {
        panic!("{}", String::from_utf8_lossy(&err.as_ref().map(text).unwrap_or_default()));
    }
    text(code.as_ref().unwrap())
}

/// `RENDERDOC_API_1_1_2` is a table of function pointers; these are the slots used here.
struct Recorder(*const *const c_void);
const SET_PATH_TEMPLATE: usize = 11;
const START_FRAME: usize = 19;
const END_FRAME: usize = 21;

impl Recorder {
    unsafe fn load(dll: &str, template: &str) -> Self {
        unsafe {
            let m = LoadLibraryW(&HSTRING::from(dll)).expect("renderdoc.dll");
            let get: extern "C" fn(i32, *mut *const *const c_void) -> i32 =
                std::mem::transmute(GetProcAddress(m, s!("RENDERDOC_GetAPI")).unwrap());
            let mut api = std::ptr::null();
            assert_eq!(get(10102, &mut api), 1);
            let path = std::ffi::CString::new(template).unwrap();
            let set: extern "C" fn(*const c_char) = std::mem::transmute(*api.add(SET_PATH_TEMPLATE));
            set(path.as_ptr());
            Recorder(api)
        }
    }
    unsafe fn call(&self, slot: usize) -> u32 {
        type Capture = extern "C" fn(*const c_void, *const c_void) -> u32;
        unsafe { std::mem::transmute::<*const c_void, Capture>(*self.0.add(slot))(std::ptr::null(), std::ptr::null()) }
    }
}

/// Whether this thread's desktop is the one on the screen.
fn on_seen_desktop() -> bool {
    use windows::Win32::System::StationsAndDesktops::*;
    let mut name = [0u16; 64];
    let desktop = unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) };
    let known = desktop.and_then(|d| unsafe { GetUserObjectInformationW(HANDLE(d.0), UOI_NAME, Some(name.as_mut_ptr().cast()), 128, None) });
    known.is_err() || String::from_utf16_lossy(&name).trim_end_matches('\0').eq_ignore_ascii_case("default")
}

/// Presents changing frames like a game does. The window is created hidden and never shown.
fn present_loop(seconds: u64, card: bool, ark: bool) -> Result<()> {
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let none = Default::default();
        let (width, height) = if ark { (1920, 1080) } else { (320, 200) };
        let w = CreateWindowExW(none, windows::core::w!("STATIC"), windows::core::w!("sample"), WS_POPUP, 0, 0, width as i32, height as i32, None, None, None, None)?;
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC { Width: width, Height: height, Format: if ark { DXGI_FORMAT_R10G10B10A2_UNORM } else { DXGI_FORMAT_R8G8B8A8_UNORM }, ..Default::default() },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | if ark { DXGI_USAGE_SHADER_INPUT } else { DXGI_USAGE(0) },
            BufferCount: if ark { 1 } else { 2 },
            Flags: if ark { DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH.0 as u32 } else { 0 },
            OutputWindow: w,
            Windowed: true.into(),
            ..Default::default()
        };
        if ark && !on_seen_desktop() {
            let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
        }
        let (mut chain, mut dev, mut ctx) = (None, None, None);
        let level = [D3D_FEATURE_LEVEL_11_0];
        D3D11CreateDeviceAndSwapChain(
            None, if card { D3D_DRIVER_TYPE_HARDWARE } else { D3D_DRIVER_TYPE_WARP }, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), Some(&level), D3D11_SDK_VERSION,
            Some(&desc), Some(&mut chain), Some(&mut dev), None, Some(&mut ctx),
        )?;
        let (chain, dev, ctx) = (chain.unwrap(), dev.unwrap(), ctx.unwrap());
        let back: ID3D11Texture2D = chain.GetBuffer(0)?;
        let mut v = None;
        dev.CreateRenderTargetView(&back, None, Some(&mut v))?;
        let started = std::time::Instant::now();
        let mut n = 0u32;
        while started.elapsed().as_secs() < seconds {
            ctx.ClearRenderTargetView(v.as_ref().unwrap(), &[(n % 100) as f32 / 100.0, 0.5, 0.2, 1.0]);
            chain.Present(0, DXGI_PRESENT(0)).ok()?;
            n += 1;
            std::thread::sleep(std::time::Duration::from_millis(33)); // watch-run: ok (the pace of the test pictures)
        }
        println!("presented {n} frames");
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args[1] == "--loop" {
        let has = |what: &str| args[3..].iter().any(|a| a == what);
        // Leaves time to load the recorder before the graphics device exists, as a game does.
        std::thread::sleep(std::time::Duration::from_secs(3)); // watch-run: ok (stands in for a game's own start-up)
        return present_loop(args[2].parse().expect("seconds"), has("card"), has("ark"));
    }
    unsafe {
        frame_replay::quiet::check(&std::fs::read(&args[1]).expect("renderdoc.dll")).expect("recorder must not open a port");
        frame_replay::no_ports::lock().expect("port lock");
        let rec = Recorder::load(&args[1], &args[2]);
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
        let (vsb, psb, csb) = (compile(s!("vs"), s!("vs_5_0")), compile(s!("ps"), s!("ps_5_0")), compile(s!("cs"), s!("cs_5_0")));
        let (mut vs, mut ps, mut cs, mut il) = (None, None, None, None);
        dev.CreateVertexShader(&vsb, None, Some(&mut vs))?;
        dev.CreatePixelShader(&psb, None, Some(&mut ps))?;
        dev.CreateComputeShader(&csb, None, Some(&mut cs))?;
        let el = |name, slot, off, fmt, class, step| D3D11_INPUT_ELEMENT_DESC {
            SemanticName: name,
            SemanticIndex: 0,
            Format: fmt,
            InputSlot: slot,
            AlignedByteOffset: off,
            InputSlotClass: class,
            InstanceDataStepRate: step,
        };
        dev.CreateInputLayout(
            &[
                el(s!("POSITION"), 0, 0, DXGI_FORMAT_R32G32B32_FLOAT, D3D11_INPUT_PER_VERTEX_DATA, 0),
                el(s!("TEXCOORD"), 0, 12, DXGI_FORMAT_R32G32_FLOAT, D3D11_INPUT_PER_VERTEX_DATA, 0),
                el(s!("INST"), 1, 0, DXGI_FORMAT_R32G32_FLOAT, D3D11_INPUT_PER_INSTANCE_DATA, 1),
            ],
            &vsb,
            Some(&mut il),
        )?;
        let buffer = |bytes: &[u8], bind: D3D11_BIND_FLAG, dynamic: bool| -> Result<ID3D11Buffer> {
            let d = D3D11_BUFFER_DESC {
                ByteWidth: bytes.len() as u32,
                Usage: if dynamic { D3D11_USAGE_DYNAMIC } else { D3D11_USAGE_DEFAULT },
                BindFlags: bind.0 as u32,
                CPUAccessFlags: if dynamic { D3D11_CPU_ACCESS_WRITE.0 as u32 } else { 0 },
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr() as _, ..Default::default() };
            let mut b = None;
            dev.CreateBuffer(&d, Some(&init), Some(&mut b))?;
            Ok(b.unwrap())
        };
        let bytes = |f: &[f32]| f.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let quad = [-0.3, -0.3, 0.5, 0., 1., -0.3, 0.3, 0.5, 0., 0., 0.3, 0.3, 0.5, 1., 0., 0.3, -0.3, 0.5, 1., 1.];
        let vb = buffer(&bytes(&quad), D3D11_BIND_VERTEX_BUFFER, false)?;
        let inst = buffer(&bytes(&[-0.5, 0., 0.5, 0.2]), D3D11_BIND_VERTEX_BUFFER, true)?;
        let ib = buffer(&[0u16, 1, 2, 0, 2, 3].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(), D3D11_BIND_INDEX_BUFFER, false)?;
        let cb = buffer(&[0; 32], D3D11_BIND_CONSTANT_BUFFER, true)?;
        let cb2 = buffer(&[0; 32], D3D11_BIND_CONSTANT_BUFFER, false)?;
        let tex = |w: u32, h: u32, fmt, bind: i32, init: Option<&[u8]>| -> Result<ID3D11Texture2D> {
            let d = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BindFlags: bind as u32,
                ..Default::default()
            };
            let i = init.map(|b| D3D11_SUBRESOURCE_DATA { pSysMem: b.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 });
            let mut t = None;
            dev.CreateTexture2D(&d, i.as_ref().map(|p| p as *const _), Some(&mut t))?;
            Ok(t.unwrap())
        };
        let checker: Vec<u8> = (0..16u8).flat_map(|i| if (i / 4 + i) % 2 == 0 { [255, 200, 40, 255] } else { [20, 40, 220, 255] }).collect();
        let (rt, sr, ua) = (D3D11_BIND_RENDER_TARGET.0, D3D11_BIND_SHADER_RESOURCE.0, D3D11_BIND_UNORDERED_ACCESS.0);
        let src = tex(4, 4, DXGI_FORMAT_R8G8B8A8_UNORM, sr, Some(&checker))?;
        let target = tex(256, 256, DXGI_FORMAT_R8G8B8A8_UNORM, rt | sr, None)?;
        let depth = tex(256, 256, DXGI_FORMAT_D32_FLOAT, D3D11_BIND_DEPTH_STENCIL.0, None)?;
        let uavt = tex(256, 256, DXGI_FORMAT_R8G8B8A8_UNORM, ua | sr, None)?;
        let (mut srv, mut rtv, mut dsv, mut uav) = (None, None, None, None);
        let (mut smp, mut ds, mut rs, mut bs, mut q) = (None, None, None, None, None);
        dev.CreateShaderResourceView(&src, None, Some(&mut srv))?;
        dev.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
        dev.CreateDepthStencilView(&depth, None, Some(&mut dsv))?;
        dev.CreateUnorderedAccessView(&uavt, None, Some(&mut uav))?;
        let wrap = D3D11_TEXTURE_ADDRESS_WRAP;
        dev.CreateSamplerState(
            &D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_POINT, AddressU: wrap, AddressV: wrap, AddressW: wrap, MaxLOD: 10., ..Default::default() },
            Some(&mut smp),
        )?;
        dev.CreateDepthStencilState(
            &D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D11_COMPARISON_GREATER_EQUAL,
                ..Default::default()
            },
            Some(&mut ds),
        )?;
        dev.CreateRasterizerState(
            &D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() },
            Some(&mut rs),
        )?;
        let mut bd = D3D11_BLEND_DESC::default();
        bd.RenderTarget[0].RenderTargetWriteMask = 15;
        dev.CreateBlendState(&bd, Some(&mut bs))?;
        dev.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_OCCLUSION, MiscFlags: 0 }, Some(&mut q))?;
        let q = q.unwrap();
        let mut dc = None;
        dev.CreateDeferredContext(0, Some(&mut dc))?;
        let dc = dc.unwrap();

        // Work before the recorded frame, so the recording has to carry contents it did not see being made.
        ctx.ClearRenderTargetView(rtv.as_ref().unwrap(), &[0.0, 0.5, 0.0, 1.0]);
        ctx.ClearDepthStencilView(dsv.as_ref().unwrap(), D3D11_CLEAR_DEPTH.0 as u32, 0.25, 0);
        ctx.ClearUnorderedAccessViewFloat(uav.as_ref().unwrap(), &[0.25, 0.5, 0.75, 1.0]);
        ctx.UpdateSubresource(&cb2, 0, None, bytes(&[9.0; 8]).as_ptr() as _, 0, 0);
        ctx.UpdateSubresource(&vb, 0, None, bytes(&quad).as_ptr() as _, 0, 0);

        rec.call(START_FRAME);
        let draw = |c: &ID3D11DeviceContext, off: f32, tint: [f32; 4]| -> Result<()> {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            c.Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            let b = bytes(&[off, 0., 0., 0., tint[0], tint[1], tint[2], tint[3]]);
            std::ptr::copy_nonoverlapping(b.as_ptr(), m.pData as *mut u8, 32);
            c.Unmap(&cb, 0);
            c.IASetInputLayout(il.as_ref());
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.IASetIndexBuffer(&ib, DXGI_FORMAT_R16_UINT, 0);
            let vbs = [Some(vb.clone()), Some(inst.clone())];
            c.IASetVertexBuffers(0, 2, Some(vbs.as_ptr()), Some([20u32, 8].as_ptr()), Some([0u32, 0].as_ptr()));
            c.VSSetShader(vs.as_ref(), None);
            c.PSSetShader(ps.as_ref(), None);
            c.VSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            c.PSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            c.PSSetShaderResources(0, Some(&[srv.clone()]));
            c.PSSetSamplers(0, Some(&[smp.clone()]));
            c.RSSetState(rs.as_ref());
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: 256., Height: 256., MaxDepth: 1., ..Default::default() }]));
            c.OMSetDepthStencilState(ds.as_ref(), 0);
            c.OMSetBlendState(bs.as_ref(), None, u32::MAX);
            c.OMSetRenderTargets(Some(&[rtv.clone()]), dsv.as_ref());
            c.DrawIndexedInstanced(6, 2, 0, 0, 0);
            Ok(())
        };
        ctx.ClearRenderTargetView(rtv.as_ref().unwrap(), &[0.1, 0.1, 0.1, 1.0]);
        ctx.ClearDepthStencilView(dsv.as_ref().unwrap(), D3D11_CLEAR_DEPTH.0 as u32, 0.0, 0);
        ctx.Begin(&q);
        draw(&ctx, 0.0, [1.; 4])?;
        ctx.End(&q);
        draw(&dc, 0.1, [0.5, 1., 0.5, 1.])?;
        let mut list = None;
        dc.FinishCommandList(false, Some(&mut list))?;
        ctx.ExecuteCommandList(list.as_ref().unwrap(), true);
        ctx.UpdateSubresource(&cb2, 0, None, bytes(&[0., 0., 0., 0., 1., 0.5, 1., 1.]).as_ptr() as _, 0, 0);
        ctx.CSSetShader(cs.as_ref(), None);
        ctx.CSSetConstantBuffers(0, Some(&[Some(cb2.clone())]));
        ctx.CSSetShaderResources(0, Some(&[srv.clone()]));
        ctx.CSSetUnorderedAccessViews(0, 1, Some(&uav), None);
        ctx.Dispatch(32, 32, 1);
        ctx.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
        let corner = D3D11_BOX { left: 0, top: 0, front: 0, right: 64, bottom: 64, back: 1 };
        ctx.CopySubresourceRegion(&target, 0, 0, 0, 0, &uavt, 0, Some(&corner));
        ctx.Flush();
        println!("recorded: {}; attempts to open a port: {}", rec.call(END_FRAME), frame_replay::no_ports::tries());
    }
    Ok(())
}

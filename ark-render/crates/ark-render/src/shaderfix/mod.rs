//! ARK's own full-screen shaders, rewritten to give the same bits with less work.
//!
//! `terrain_shadow`: at height-field shadow quality 3 (Epic) `TShadowRayTracedCS<2>` walks 299 steps toward the sun for
//! every second pixel each way, sky included, even when the ray left the map or rose above every mountain long before.
//! The rewrite (`terrain_shadow.hlsl`) wrote the same 518,400 pixels in every recorded scene that runs it, in about
//! 0.3 ms instead of 1.7 ms on an RTX 3070. To check a change: `bun tools/perf-loop.ts gpu <session> --swap
//! ba661bf2457e5c93=<file.hlsl>`, then `frame-replay --compile <file.hlsl> <file.dxbc>` and update `SOURCE` below.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::d3d11::{ComputeSwap, Swapped};
use game_toolkit::ptr::GamePtr;

use crate::opt_registry::{self, ids};

const SYM_RENDER: &str = "?RenderRayTracedShadows@FHeightfieldLightingViewInfo@@QEBAXAEBVFViewInfo@@AEAVFRHICommandListImmediate@@PEBVFProjectedShadowInfo@@AEAV?$TRefCountPtr@UIPooledRenderTarget@@@@AEBUFIntPoint@@AEBUFIntRect@@H@Z";
/// mov r11,rsp; push rbp; push rsi; push r13; push r15; sub rsp,88h
const PROLOGUE_RENDER: &[u8] = &[0x4c, 0x8b, 0xdc, 0x55, 0x56, 0x41, 0x55, 0x41, 0x57, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00];
/// `TShaderMap<FGlobalShaderType>::GetShader<TShadowRayTracedCS<2>>`: 038455d0 + 30800 = 03875dd0.
const OFF_GET_SHADER_FROM_RENDER: usize = 0x30800;
/// push rbx; sub rsp,30h; lea r8,[TShadowRayTracedCS<2>::StaticType]; lea rdx,[rsp+40h]; mov rbx,rcx
// prologue-at: SYM_RENDER + OFF_GET_SHADER_FROM_RENDER
const PROLOGUE_GET_SHADER: [u8; 21] =
    [0x40, 0x53, 0x48, 0x83, 0xec, 0x30, 0x4c, 0x8d, 0x05, 0x83, 0x9e, 0x3b, 0x01, 0x48, 0x8d, 0x54, 0x24, 0x40, 0x48, 0x8b, 0xd9];

/// `FViewInfo::ShaderMap`
const VIEW_SHADER_MAP: usize = 0x1c10;
/// `FShader::Resource`
const SHADER_RESOURCE: usize = 0x40;
/// `FShaderResource::ComputeShader`
const RESOURCE_COMPUTE: usize = 0x60;
/// `FShaderResource::OutputHash`
const RESOURCE_HASH: usize = 0x88;
/// `FD3D11ComputeShader::Resource`
const RHI_COMPUTE: usize = 0x90;
/// The engine's hash of the exact code this replaces, from `GlobalShaderCache-PCD3D_SM5.bin`.
const STOCK_HASH: [u8; 20] =
    [0x65, 0x8d, 0x37, 0x1b, 0xe3, 0xbb, 0x3e, 0x5b, 0x62, 0x1a, 0xae, 0x54, 0x67, 0xc1, 0x63, 0x85, 0xa0, 0x9c, 0xa7, 0x91];
/// The height-field shadow quality (`r.HFShadowQuality`) that uses this shader.
const EPIC: i32 = 3;

static TERRAIN: ComputeSwap = ComputeSwap::new(include_bytes!("terrain_shadow.dxbc"));

type RenderFn = unsafe extern "system" fn(usize, usize, usize, usize, usize, usize, usize, i32);
type GetShaderFn = unsafe extern "system" fn(usize) -> usize;
static ORIG: AtomicUsize = AtomicUsize::new(0);
static GET_SHADER: AtomicUsize = AtomicUsize::new(0);
/// A shader that isn't the known one, or a driver that refused ours, is left alone for good.
static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// The field that holds the shader's `ID3D11ComputeShader`, once the engine has made it.
unsafe fn terrain_field(view: usize) -> Result<Option<usize>, &'static str> {
    let read = |at: usize, off: usize| GamePtr::<()>::new(at)?.read_at::<usize>(off).filter(|p| *p != 0);
    let Some(map) = read(view, VIEW_SHADER_MAP) else { return Ok(None) };
    let get: GetShaderFn = unsafe { transmute_addr(GET_SHADER.load(Relaxed)) };
    // SAFETY: the call the hooked function is about to make itself.
    let shader = unsafe { get(map) };
    let Some(resource) = read(shader, SHADER_RESOURCE) else { return Ok(None) };
    if GamePtr::<()>::new(resource).and_then(|r| r.read_at::<[u8; 20]>(RESOURCE_HASH)) != Some(STOCK_HASH) {
        return Err("this game's shader is not the one the rewrite copies");
    }
    Ok(read(resource, RESOURCE_COMPUTE).map(|rhi| rhi + RHI_COMPUTE))
}

unsafe extern "system" fn render(this: usize, view: usize, list: usize, shadow: usize, target: usize, groups: usize, rect: usize, quality: i32) {
    if quality == EPIC && !GIVEN_UP.load(Relaxed) {
        let want = opt_registry::is_enabled(ids::SHADERFIX_TERRAIN_SHADOW);
        // SAFETY: the render thread, inside the engine's own use of this view and shader.
        let done = unsafe { terrain_field(view).and_then(|f| f.map_or(Ok(Swapped::Unchanged), |f| TERRAIN.place(f, want))) };
        match done {
            Ok(Swapped::Unchanged) => {}
            Ok(Swapped::Ours) => crate::log("shaderfix: terrain shadows use the rewrite"),
            Ok(Swapped::Original) => crate::log("shaderfix: terrain shadows use the game's shader"),
            Err(why) => {
                GIVEN_UP.store(true, Relaxed);
                crate::log(&format!("shaderfix: terrain shadows left alone: {why}"));
            }
        }
    }
    let original: RenderFn = unsafe { transmute_addr(ORIG.load(Relaxed)) };
    unsafe { original(this, view, list, shadow, target, groups, rect, quality) };
}

pub fn install() {
    let Some(at) = crate::ue::sym(SYM_RENDER) else { return };
    let get = at + OFF_GET_SHADER_FROM_RENDER;
    if GamePtr::<()>::new(get).and_then(|p| p.read_at::<[u8; 21]>(0)) != Some(PROLOGUE_GET_SHADER) {
        crate::log("shaderfix: skipped (this build's shader lookup looks different)");
        return;
    }
    GET_SHADER.store(get, Relaxed);
    // SAFETY: a whole-instruction prologue of a function with this signature.
    match unsafe { crate::host::hook_detour(at, PROLOGUE_RENDER, fn_addr(render as RenderFn), &ORIG) } {
        Ok(_) => crate::log("shaderfix: hooked terrain shadows"),
        Err(why) => crate::log(&format!("shaderfix: skipped: {why}")),
    }
}

#[cfg(test)]
mod tests {
    /// FNV-1a of `terrain_shadow.hlsl` when `terrain_shadow.dxbc` was compiled from it.
    const SOURCE: u64 = 0x64b3_a0a3_57bd_9bde;

    #[test]
    fn the_compiled_shader_is_this_source() {
        let text = include_str!("terrain_shadow.hlsl").replace('\r', "");
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
        assert_eq!(hash, SOURCE, "recompile terrain_shadow.dxbc (see the module's first lines), then set SOURCE to {hash:#x}");
        assert_eq!(&include_bytes!("terrain_shadow.dxbc")[..4], b"DXBC");
    }
}

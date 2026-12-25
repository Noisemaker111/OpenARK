//! `-arkheadless`: the client plays the whole game (simulation, animation, scene
//! building, every draw the renderer issues) but hands every GPU call to Unreal's own
//! null renderer, `FNullDynamicRHI`, which the exe links and `RHIInit` only picks for
//! console servers. Nothing touches the GPU, so client changes can be measured while
//! the GPU is busy with other work. With `-arkbench` each recording then reports CPU
//! per frame on the game and render threads and the draws issued, which is what sets
//! the frame rate on the CPU side; the GPU side needs a real run.
//!
//! The client's own `-nullrhi` is not read by `RHIInit` (only by the automation test
//! list), hence the patch. `InitNullRHI` also sets `GUsingNullRHI`, which makes every
//! world's scene an empty stub and caps the client at 8 ticks a second; the patch keeps
//! it 0, so the real scene renderer runs and only the GPU calls go nowhere. Texture
//! streaming stays off (`GRHISupportsTextureStreaming`), as the null renderer has none.
use crate::rhi;
use crate::rhi_table::Swapped;
use core::ffi::c_void;

pub fn requested() -> bool {
    crate::in_shootergame() && crate::has_switch("-arkheadless")
}

pub fn install() {
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let (Some(rhi_init), Some(cs), Some(init_null), Some(dyn_vt), Some(ctx_vt)) = (
        s.rva("?RHIInit@@YAX_N@Z"),
        s.rva("?GIsConsoleServer@@3_NA"),
        s.rva("?InitNullRHI@@YAXXZ"),
        s.rva("??_7FNullDynamicRHI@@6BFDynamicRHI@@@"),
        s.rva("??_7FNullDynamicRHI@@6BIRHICommandContext@@@"),
    ) else {
        crate::log("headless: symbols missing");
        return;
    };
    let code = unsafe { std::slice::from_raw_parts((base + rhi_init as usize) as *const u8, 0x60) };
    let Some(je) = crate::rhi_init::find_null_branch(code, rhi_init, cs, init_null) else {
        crate::log("headless: RHIInit is not the expected console-server branch; running normally");
        return;
    };
    // Wrap the null renderer's tables in place before anything creates it, so the
    // same per-method counters as a real run (draws, calls per frame) keep working.
    let wrap = |rva: u32, len: usize| -> Option<Swapped> {
        let at = (base + rva as usize) as *mut usize;
        let original: &'static [usize] = Box::leak(unsafe { std::slice::from_raw_parts(at, len) }.to_vec().into_boxed_slice());
        writable(at as *mut u8, len * 8)?;
        Some(Swapped { original, table: unsafe { std::slice::from_raw_parts_mut(at, len) } })
    };
    // The D3D11 FDynamicRHI table, which the wrappers were generated from, ends in
    // D3D11-only methods; the null one stops at the interface, where its other table starts.
    let dyn_len = (((ctx_vt - dyn_vt) / 8) as usize).min(rhi::dynamic_rhi::SLOTS);
    let (Some(d), Some(c)) = (wrap(dyn_vt, dyn_len), wrap(ctx_vt, rhi::command_context::SLOTS)) else {
        crate::log("headless: null RHI tables not writable");
        return;
    };
    let Some(flag) = s.rva("?GUsingNullRHI@@3_NA").and_then(|f| {
        let code = unsafe { std::slice::from_raw_parts((base + init_null as usize) as *const u8, 0x200) };
        crate::rhi_init::find_null_flag_store(code, init_null, f)
    }) else {
        crate::log("headless: InitNullRHI does not set GUsingNullRHI where expected; running normally");
        return;
    };
    let (je, flag) = ((base + je as usize) as *mut u8, (base + flag as usize) as *mut u8);
    if !unsafe { crate::ue::patch_bytes(je, &[0x90, 0x90]) } || !unsafe { crate::ue::patch_bytes(flag, &[0]) } {
        crate::log("headless: RHIInit not writable");
        return;
    }
    // The scene renderer asserts a GPU vendor (`ShouldPrepareDistanceFieldScene`) and
    // picks vendor-specific paths by it; the null renderer never sets one. NVIDIA, as in
    // the owner's PC (RTX 3070), so the paths match a real run there.
    match s.rva("?GRHIVendorId@@3IA") {
        Some(v) => unsafe { *((base + v as usize) as *mut u32) = 0x10de },
        None => crate::log("headless: GRHIVendorId missing; the renderer will assert"),
    }
    // `FDynamicRHI::Lock{Vertex,Index}Buffer_RenderThread` check that a buffer isn't
    // locked twice (RHICommandList.cpp:1790). `RenderLandscapeInfo` does that with the
    // null renderer's buffers; the check only compares addresses, so it is passed.
    let assert_failed = s.rva("?AssertFailed@FDebug@@SAXPEBD0HPEB_WZZ");
    for name in [
        "?LockVertexBuffer_RenderThread@FDynamicRHI@@UEAAPEAXAEAVFRHICommandListImmediate@@PEAVFRHIVertexBuffer@@IIW4EResourceLockMode@@@Z",
        "?LockIndexBuffer_RenderThread@FDynamicRHI@@UEAAPEAXAEAVFRHICommandListImmediate@@PEAVFRHIIndexBuffer@@IIW4EResourceLockMode@@@Z",
    ] {
        let skip = s.rva(name).zip(assert_failed).and_then(|(f, a)| {
            let code = unsafe { std::slice::from_raw_parts((base + f as usize) as *const u8, 0x400) };
            crate::rhi_init::find_check_skip(code, 1790, a, f).map(|o| (base + f as usize + o) as *mut u8)
        });
        match skip {
            Some(j) if unsafe { crate::ue::patch_bytes(j, &[0xeb]) } => {}
            _ => crate::log(&format!("headless: double-lock check not found in {name}")),
        }
    }
    // What the FD3D11DynamicRHI constructor sets: the engine then runs an RHI thread and
    // parallel command translation as in a real run, so render-thread numbers match, and
    // write-only buffer locks take the deferred path (the direct path's lock tracker
    // asserts on a double lock in `RenderLandscapeInfo` that D3D11 never reaches).
    for flag in ["?GRHISupportsRHIThread@@3_NA", "?GRHISupportsParallelRHIExecute@@3_NA"] {
        match s.rva(flag) {
            Some(v) => unsafe { *((base + v as usize) as *mut u8) = 1 },
            None => crate::log(&format!("headless: {flag} missing")),
        }
    }
    crate::hooks::install(d, c);
    guard_worldless_draw(s, base);
    // TrueSky (the sky and clouds) renders in its own D3D11 DLL from the native texture
    // pointers of the engine's render targets, which the null renderer doesn't have. Its
    // per-frame calls return at once, so headless numbers leave out the sky's own cost.
    crate::ue::disable_truesky("headless");
    // The music player (loading-screen music, movies) runs XAudio2 on its own thread
    // whatever -nosound says. Under Wine with no sound device that thread allocates until
    // the process is killed (8 GB in 20 s, 2026-12-07). A headless client plays no sound:
    // its `Init` says no, so the thread ends at once and the game goes on without it.
    // Likewise the intro and loading movies (Media Foundation, into a texture on the
    // render thread): nothing shows them, and under Wine, which has no decoder for them,
    // the render thread asserts. The streamer's `Init` saying no means "no movie".
    // The inventory screen's preview scene captures its sky light, and this reads the
    // filtered cube back to the CPU: the null renderer returns no pixels and the read
    // asserts (ReflectionEnvironmentDiffuseIrradiance.cpp:370). Nothing is lit here.
    let irradiance = "?ComputeDiffuseIrradiance@@YAXAEAVFRHICommandListImmediate@@W4Type@ERHIFeatureLevel@@V?$TRefCountPtr@VFRHITexture@@@@HPEAV?$TSHVectorRGB@$02@@@Z";
    // `xor eax, eax; ret` for an `Init` that answers no, `ret` for the capture read.
    let no: &[u8] = &[0x31, 0xc0, 0xc3];
    for (name, stub) in [
        ("?Init@FThreadedMusicPlayer@@UEAA_NXZ", no),
        ("?Init@FMediaFoundationMovieStreamer@@UEAA_NAEBV?$TArray@VFString@@V?$TSizedDefaultAllocator@$0CA@@@@@M_N@Z", no),
        (irradiance, &[0xc3]),
        // Ray traced distance field shadows release textures the null renderer never made: the
        // render thread crashes under The Island's sun a few seconds after joining.
        ("?BeginRenderRayTracedDistanceFieldProjection@FProjectedShadowInfo@@QEAAXAEAVFRHICommandListImmediate@@AEBVFViewInfo@@@Z", &[0xc3]),
        ("?RenderRayTracedDistanceFieldProjection@FProjectedShadowInfo@@QEAAXAEAVFRHICommandListImmediate@@AEBVFViewInfo@@@Z", &[0xc3]),
    ] {
        match s.rva(name).map(|r| (base + r as usize) as *mut u8) {
            Some(f) if unsafe { crate::ue::patch_bytes(f, stub) } => {}
            _ => crate::log(&format!("headless: could not turn off {name}")),
        }
    }
    // `-arkoffpc`: the VPS client (tools/bench/winclient.sh). It runs on the Goldberg
    // Steam emulator, whose workshop answers make `InstallSubscriptions` (Steam init, in
    // PreInit) walk items without end and allocate until killed (8 GB in 60 s,
    // 2026-12-07); its mods are the server's own files, linked in place. And it runs on
    // the server's copy of the game files, which has no mesh vertex data, so the GPU
    // buffers for meshes (which the null renderer never reads) are not built: their
    // `InitRHI` asserts on the missing data (StaticMesh.cpp:205). Its streamed sounds have
    // no audio data either, and nothing plays them: they are not handed to the audio
    // streaming manager, whose `Initialize` reads the missing chunks (access violation in
    // `FStreamingWaveData::Initialize` during the map load, 2026-12-07).
    if crate::has_switch("-arkoffpc") {
        for name in [
            "?InstallSubscriptions@FSteamWorkshop@@QEAAXXZ",
            "?AddStreamingSoundWave@FAudioStreamingManager@@UEAAXPEAVUSoundWave@@@Z",
            "?InitRHI@FStaticMeshVertexBuffer@@UEAAXXZ",
            "?InitRHI@FPositionVertexBuffer@@UEAAXXZ",
            "?InitRHI@FColorVertexBuffer@@UEAAXXZ",
            "?InitRHI@FRawStaticIndexBuffer@@UEAAXXZ",
            // The monitor list (`FDisplayMetrics`), which a safe-zone widget asks for several times a frame. Wine walks
            // its registry each time: 90% of the game thread, 300 ms a frame (2026-12-21). The widget only reads the
            // padding, which this function never sets. The real client on Windows showed no samples in it.
            "?GetMonitorInfoW@@YAXAEAV?$TArray@UFMonitorInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z",
        ] {
            match s.rva(name).map(|r| (base + r as usize) as *mut u8) {
                Some(f) if unsafe { crate::ue::patch_bytes(f, &[0xc3]) } => {}
                _ => crate::log(&format!("headless: could not skip {name}")),
            }
        }
        // Meshes from those files can't be drawn at all: building their GPU resources and
        // vertex factories reads the missing data (asserts in `InitVertexFactory` and
        // `FSkeletalMeshVertexBuffer::InitRHI`, 2026-12-07). So the off-PC client draws
        // nothing: no component enters the scene (`ShouldComponentAddToScene` says no,
        // as for a hidden one, so skinned meshes make no render object either) and mesh
        // resources are never built. Collision, animation and gameplay are untouched,
        // except what the engine skips for meshes it never renders.
        // The viewport (world and HUD) isn't drawn either: the HUD's textures are missing
        // too (`UCanvas::K2_DrawTexture` asserts in `AShooterHUD::DrawHUD`).
        DRAW_NOTHING.store(true, std::sync::atomic::Ordering::Relaxed);
        match s.rva("?ShouldComponentAddToScene@UPrimitiveComponent@@UEBA_NXZ").map(|r| (base + r as usize) as *mut u8) {
            Some(f) if unsafe { crate::ue::patch_bytes(f, &[0x31, 0xc0, 0xc3]) } => {}
            _ => crate::log("headless: could not turn off UPrimitiveComponent::ShouldComponentAddToScene"),
        }
        // Scene captures (map and camera render targets) and material tiles drawn on a
        // canvas (`FCanvas` render targets) would render with scene textures too.
        for name in [
            "?DrawTileMesh@FRendererModule@@UEAAXAEAVFRHICommandListImmediate@@AEBVFSceneView@@AEBUFMeshBatch@@_NAEBVFHitProxyId@@@Z",
            "?InitResources@FStaticMeshLODResources@@QEAAXPEAVUStaticMesh@@@Z",
            "?InitResources@FSkeletalMeshResource@@QEAAX_N@Z",
            "?UpdateSceneCaptureContents@FScene@@UEAAXPEAVUSceneCaptureComponent2D@@@Z",
            "?UpdateSceneCaptureContents@FScene@@UEAAXPEAVUSceneCaptureComponentCube@@@Z",
        ] {
            match s.rva(name).map(|r| (base + r as usize) as *mut u8) {
                Some(f) if unsafe { crate::ue::patch_bytes(f, &[0xc3]) } => {}
                _ => crate::log(&format!("headless: could not skip {name}")),
            }
        }
        // The client loads cooked packages from SeekFreeContent first, and quits (via the
        // BattlEye launcher) when a core one such as PrimalGameData_BP is missing there.
        // The server's copy has no SeekFreeContent; with seek-free loading off the client
        // reads Content like the server does, and a package the server lacks too
        // (MESHBUNDLE, render meshes) is just not loaded, as on the server.
        match s.rva("?GAllowSeekFreeLoading@@3_NA") {
            Some(v) => unsafe { *((base + v as usize) as *mut u8) = 0 },
            None => crate::log("headless: GAllowSeekFreeLoading missing"),
        }
    }
    crate::log("headless: RHIInit now creates the null renderer; GPU untouched");
}

type Draw = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);
type GetWorld = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
static DRAW: std::sync::OnceLock<(Draw, GetWorld)> = std::sync::OnceLock::new();
static DRAW_NOTHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// On the null renderer `UShooterGameInstance::StartGameInstance` redraws the viewport
/// before any world exists, and `UGameViewportClient::Draw` reads the world's scene
/// without checking (crash at Draw+0x4c2, 2026-12-06). A frame with no world has nothing
/// to draw, so it is skipped. The engine calls Draw through the client's
/// FViewportClient table, so `this` is that sub-object, which the PDB's adjustor thunk
/// for GetWorld takes as is.
fn guard_worldless_draw(s: &crate::symbols::Symbols, base: usize) {
    let (Some(draw), Some(get_world)) = (
        s.rva("?Draw@UGameViewportClient@@UEAAXPEAVFViewport@@PEAVFCanvas@@@Z"),
        s.rva("?GetWorld@UGameViewportClient@@WCI@EBAPEAVUWorld@@XZ"),
    ) else {
        crate::log("headless: viewport Draw symbols missing");
        return;
    };
    let draw = base + draw as usize;
    DRAW.get_or_init(|| unsafe { (std::mem::transmute::<usize, Draw>(draw), std::mem::transmute::<usize, GetWorld>(base + get_world as usize)) });
    let mut patched = 0;
    for (name, rva) in s.iter().filter(|(n, _)| {
        n.starts_with("??_7UGameViewportClient@@") || n.starts_with("??_7UShooterGameViewportClient@@")
    }) {
        let vt = base + rva as usize;
        for i in 0..400 {
            let entry = (vt + i * 8) as *mut usize;
            if unsafe { *entry } == draw && writable(entry as *mut u8, 8).is_some() {
                unsafe { *entry = draw_with_world as Draw as usize };
                patched += 1;
                crate::log(&format!("headless: viewport Draw guarded in {name} slot {i}"));
            }
        }
    }
    if patched == 0 {
        crate::log("headless: no viewport table holds UGameViewportClient::Draw");
    }
}

unsafe extern "system" fn draw_with_world(this: *mut c_void, viewport: *mut c_void, canvas: *mut c_void) {
    let (draw, get_world) = DRAW.get().expect("set before patching");
    if !DRAW_NOTHING.load(std::sync::atomic::Ordering::Relaxed) && !unsafe { get_world(this) }.is_null() {
        unsafe { draw(this, viewport, canvas) };
    }
}

fn writable(at: *mut u8, len: usize) -> Option<()> {
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let mut old = 0;
    (unsafe { VirtualProtect(at as *const c_void, len, PAGE_EXECUTE_READWRITE, &mut old) } != 0).then_some(())
}

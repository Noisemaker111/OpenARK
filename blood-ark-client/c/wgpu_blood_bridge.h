/* Temporary Wave 3-5 bridge letting pure-Blood WgpuFfi passes plug into wgpu_shim.c's
 * command encoder until Wave 6 deletes wgpu_shim.c completely.
 * @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
#ifndef OPENARK_WGPU_BLOOD_BRIDGE_H
#define OPENARK_WGPU_BLOOD_BRIDGE_H

typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup ps_bg, vs_bg; WGPUBuffer dome_vbo, dome_ibo; uint32_t dome_idx_count; } ArkSkyPass;
typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup bg; WGPUBuffer vbo; uint32_t active; } ArkEhfPass;
typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup bg[4]; uint32_t count; } ArkPtPass;
typedef struct { WGPURenderPipeline pipeline, res_pipe; WGPUBindGroup ps_bg, vs_bg, res_bg, res_bg_vm; WGPUBuffer vbo; uint32_t slot, has_vbo, cb3_loaded; WGPUTexture noise_tex; WGPUTextureView noise_view; float cb3_cooked[28]; } ArkWaterPass;
typedef struct {
    WGPUTextureView mip_view[5], ping_view[5], out_view[5];
    WGPURenderPipeline stage_pipe[10]; WGPUBindGroup bg[10];
    WGPUTextureView lf_out_view; WGPURenderPipeline lf_base_pipe, lf_flare_pipe; WGPUBindGroup lf_base_bg, lf_flare_bg[8]; WGPUBuffer lf_vbo;
    WGPUTexture dirt_tex; WGPUTextureView dirt_view;
} ArkBloomPass;
typedef struct {
    WGPUTexture rough_tex, hzb_tex; WGPUTextureView rough_view, hzb_view;
    WGPURenderPipeline ssr_pipeline, ibl_pipeline; WGPUBindGroup ssr_bg, ibl_bg;
} ArkSsrPass;

static ArkSkyPass g_sky_pass; static ArkEhfPass g_ehf_pass; static ArkPtPass g_pt_pass; static ArkWaterPass g_wat_pass;
static ArkBloomPass g_bloom; static ArkSsrPass g_ssr;
extern uint64_t wgpu_ffi_wrap_existing(void *ptr, uint32_t kind);

/* @derived ShooterGame.exe FRCPassPostProcessTonemap::Process */
static void rebuild_tonemap_bg(void) {
    if (g_host.tonemap_bg) { g_api.wgpuBindGroupRelease(g_host.tonemap_bg); g_host.tonemap_bg = NULL; }
    if (!g_host.tonemap_bgl || !g_host.tonemap_cb0 || !g_host.tonemap_cb1 || !g_host.clamp_sampler || !g_host.default_black_view || !g_host.default_white_view || !g_host.lut_3d_view) return;
    WGPUBindGroupEntry te[10]; for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; te[i] = init; }
    te[0].binding = 0; te[0].buffer = g_host.tonemap_cb0; te[0].size = 33u * 16u;
    te[1].binding = 1; te[1].buffer = g_host.tonemap_cb1; te[1].size = 16u;
    for (uint32_t i = 0; i < 4u; i++) { te[2u + i].binding = 16u + i; te[2u + i].sampler = g_host.clamp_sampler; }
    te[6].binding = 32; te[6].textureView = g_bloom.dirt_view ? g_bloom.dirt_view : g_host.default_black_view;
    te[7].binding = 33; te[7].textureView = g_host.gbuf_dir_view;
    te[8].binding = 34; te[8].textureView = (g_bloom.lf_out_view && g_bloom.lf_base_pipe && g_bloom.lf_flare_pipe && g_host.bloom_setup_pipeline) ? g_bloom.lf_out_view : ((g_bloom.out_view[0] && g_host.bloom_setup_pipeline) ? g_bloom.out_view[0] : g_host.default_black_view);
    te[9].binding = 35; te[9].textureView = g_host.lut_3d_view;
    WGPUBindGroupDescriptor tbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; tbgd.layout = g_host.tonemap_bgl; tbgd.entryCount = 10; tbgd.entries = te;
    g_host.tonemap_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &tbgd);
}

/* @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
int32_t ark_wgpu_set_sky_pass(uint64_t pipe, uint64_t ps_bg, uint64_t vs_bg, uint64_t vbo, uint64_t ibo, uint32_t idx_cnt) {
    g_sky_pass = (ArkSkyPass){ (WGPURenderPipeline)wgpu_ffi_unwrap_handle(pipe), (WGPUBindGroup)wgpu_ffi_unwrap_handle(ps_bg), (WGPUBindGroup)wgpu_ffi_unwrap_handle(vs_bg), (WGPUBuffer)wgpu_ffi_unwrap_handle(vbo), (WGPUBuffer)wgpu_ffi_unwrap_handle(ibo), idx_cnt }; return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1> */
int32_t ark_wgpu_set_ehf_pass(uint64_t pipe, uint64_t bg, uint64_t vbo, uint32_t active) {
    g_ehf_pass = (ArkEhfPass){ (WGPURenderPipeline)wgpu_ffi_unwrap_handle(pipe), (WGPUBindGroup)wgpu_ffi_unwrap_handle(bg), (WGPUBuffer)wgpu_ffi_unwrap_handle(vbo), active }; return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
int32_t ark_wgpu_set_pt_pass(uint64_t pipe, uint64_t b0, uint64_t b1, uint64_t b2, uint64_t b3, uint32_t cnt) {
    g_pt_pass.pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(pipe); g_pt_pass.bg[0] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(b0); g_pt_pass.bg[1] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(b1); g_pt_pass.bg[2] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(b2); g_pt_pass.bg[3] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(b3); g_pt_pass.count = cnt; return 0;
}
/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
int32_t ark_wgpu_set_water_pass(uint64_t pipe, uint64_t pbg, uint64_t vbg, uint64_t rpipe, uint64_t rbg, uint64_t rbg_vm, uint32_t cb3_ok, const uint8_t *cb3, size_t cb3_len) {
    g_wat_pass.pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(pipe); g_wat_pass.ps_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(pbg); g_wat_pass.vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(vbg); g_wat_pass.res_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(rpipe); g_wat_pass.res_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(rbg); g_wat_pass.res_bg_vm = (WGPUBindGroup)wgpu_ffi_unwrap_handle(rbg_vm); g_wat_pass.cb3_loaded = cb3_ok; if (cb3 && cb3_len >= 112u) memcpy(g_wat_pass.cb3_cooked, cb3, 112u); return 0;
}
/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
int32_t ark_wgpu_set_water_vbo(uint32_t slot, uint64_t vbo) {
    g_wat_pass.slot = slot; g_wat_pass.vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(vbo); g_wat_pass.has_vbo = g_wat_pass.vbo ? 1u : 0u; return 0;
}
/* @derived FPostProcessing::AddBloom (ShooterGame.exe rva 0x39a7730) */
int32_t ark_wgpu_set_bloom_pass(const uint8_t *pkt, size_t len) {
    if (!pkt || len < 48u * 8u) return -1;
    uint64_t h[48]; memcpy(h, pkt, sizeof(h));
    for (uint32_t i = 0; i < 5u; i++) {
        g_bloom.mip_view[i] = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[i]);
        g_bloom.ping_view[i] = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[5u + i]);
        g_bloom.out_view[i] = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[10u + i]);
    }
    for (uint32_t i = 0; i < 10u; i++) {
        g_bloom.stage_pipe[i] = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[15u + i]);
        g_bloom.bg[i] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[25u + i]);
    }
    g_bloom.lf_out_view = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[35]);
    g_bloom.lf_base_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[36]);
    g_bloom.lf_flare_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[37]);
    g_bloom.lf_base_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[38]);
    g_bloom.lf_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[39]);
    for (uint32_t i = 0; i < 8u; i++) g_bloom.lf_flare_bg[i] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[40u + i]);
    if (g_host.device && g_host.downsample_bgl && g_host.clamp_sampler) {
        for (uint32_t i = 0; i < 4u; i++) {
            if (g_host.downsample_bg[i]) { g_api.wgpuBindGroupRelease(g_host.downsample_bg[i]); g_host.downsample_bg[i] = NULL; }
            if (!g_host.downsample_cb0[i] || !g_bloom.mip_view[i]) continue;
            WGPUBindGroupEntry de[3]; for (uint32_t k = 0; k < 3u; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; de[k] = init; }
            de[0].binding = 0; de[0].buffer = g_host.downsample_cb0[i]; de[0].size = 16u;
            de[1].binding = 16; de[1].sampler = g_host.clamp_sampler;
            de[2].binding = 32; de[2].textureView = g_bloom.mip_view[i];
            WGPUBindGroupDescriptor dbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; dbgd.layout = g_host.downsample_bgl; dbgd.entryCount = 3; dbgd.entries = de;
            g_host.downsample_bg[i] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &dbgd);
        }
    }
    rebuild_tonemap_bg();
    return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
int32_t ark_wgpu_set_ssr_pass(uint64_t sp, uint64_t sbg, uint64_t ip, uint64_t ibg) {
    g_ssr.ssr_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(sp); g_ssr.ssr_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(sbg);
    g_ssr.ibl_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(ip); g_ssr.ibl_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(ibg);
    return 0;
}

/* @derived FD3D11DynamicRHI::Init */
int32_t ark_wgpu_get_shared_handles(uint8_t *out, size_t len) {
    if (!out || len < 64u) return -1;
    WGPUTextureView oc_nrm = (g_wat_pass.has_vbo && g_wat_pass.slot < MAX_MESH_SLOTS) ? g_host.meshes[g_wat_pass.slot].norm_view : NULL;
    uint64_t h[26] = {
        wgpu_ffi_wrap_existing(g_host.linear_sampler, 4u), wgpu_ffi_wrap_existing(g_host.default_black_view, 3u),
        wgpu_ffi_wrap_existing(g_host.default_white_view, 3u), wgpu_ffi_wrap_existing(g_host.default_norm_view, 3u),
        wgpu_ffi_wrap_existing(g_host.sky_clouds_view, 3u), wgpu_ffi_wrap_existing(g_host.nearest_sampler, 4u),
        wgpu_ffi_wrap_existing(g_host.clamp_sampler, 4u), wgpu_ffi_wrap_existing(g_host.gbuf_nrm_view, 3u),
        wgpu_ffi_wrap_existing(g_host.gbuf_msk_view, 3u), wgpu_ffi_wrap_existing(g_host.gbuf_alb_view, 3u),
        wgpu_ffi_wrap_existing(g_ssr.rough_view, 3u), wgpu_ffi_wrap_existing(g_host.gbuf_depth_view, 3u),
        wgpu_ffi_wrap_existing(g_ssr.hzb_view, 3u), wgpu_ffi_wrap_existing(g_host.depth_view, 3u),
        wgpu_ffi_wrap_existing(g_host.vm_depth_view, 3u), wgpu_ffi_wrap_existing(g_eye.dl_vs_shader, 5u),
        wgpu_ffi_wrap_existing(g_eye.dl_vs_bgl, 6u), wgpu_ffi_wrap_existing(g_eye.scr_vs_shader, 5u),
        wgpu_ffi_wrap_existing(g_eye.vs_bgl, 6u), wgpu_ffi_wrap_existing(g_eye.pp_vs_shader, 5u),
        wgpu_ffi_wrap_existing(oc_nrm, 3u), wgpu_ffi_wrap_existing(g_wat_pass.noise_view, 3u),
        wgpu_ffi_wrap_existing(g_host.hdr_sky_view, 3u), ((uint64_t)g_host.width << 32) | (uint64_t)g_host.height,
        wgpu_ffi_wrap_existing(g_host.ssao_view, 3u), 0u
    };
    memcpy(out, h, len < sizeof(h) ? len : sizeof(h)); return 0;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static void ark_ssr_release_bg(void) {
    if (g_ssr.rough_view) { g_api.wgpuTextureViewRelease(g_ssr.rough_view); g_ssr.rough_view = NULL; }
    if (g_ssr.rough_tex) { g_api.wgpuTextureRelease(g_ssr.rough_tex); g_ssr.rough_tex = NULL; }
    if (g_ssr.hzb_view) { g_api.wgpuTextureViewRelease(g_ssr.hzb_view); g_ssr.hzb_view = NULL; }
    if (g_ssr.hzb_tex) { g_api.wgpuTextureRelease(g_ssr.hzb_tex); g_ssr.hzb_tex = NULL; }
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static void ark_ssr_create_targets(void) {
    ark_ssr_release_bg();
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ g_host.width, g_host.height, 1u }; td.mipLevelCount = 1; td.sampleCount = 1;
    td.dimension = WGPUTextureDimension_2D; td.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    td.format = WGPUTextureFormat_RGBA8Unorm; g_ssr.rough_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    td.format = WGPUTextureFormat_R32Float; g_ssr.hzb_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (g_ssr.rough_tex) g_ssr.rough_view = g_api.wgpuTextureCreateView(g_ssr.rough_tex, NULL);
    if (g_ssr.hzb_tex) g_ssr.hzb_view = g_api.wgpuTextureCreateView(g_ssr.hzb_tex, NULL);
    ark_eye_init(); ark_eye_rebuild_bg();
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121, FExponentialHeightFogPS<1> */
static uint32_t ark_ssr_encode(WGPUCommandEncoder enc) {
    uint32_t d = 0u;
    if (g_ssr.ssr_pipeline && g_ssr.ssr_bg && g_host.gbuf_dir_tex && g_host.hdr_sky_tex) {
        WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT, dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        src.texture = g_host.gbuf_dir_tex; src.aspect = WGPUTextureAspect_All; dst.texture = g_host.hdr_sky_tex; dst.aspect = WGPUTextureAspect_All;
        WGPUExtent3D ext = { g_host.width, g_host.height, 1u }; g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &src, &dst, &ext);
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_ssr.ssr_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_ssr.ssr_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, ark_eye_vs_bg(1), 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p); d++;
        if (g_ssr.ibl_pipeline && g_ssr.ibl_bg) {
            ca.loadOp = WGPULoadOp_Load; WGPURenderPassEncoder ip = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(ip, g_ssr.ibl_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(ip, 0, g_ssr.ibl_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(ip, 1, ark_eye_vs_bg(1), 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(ip, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDraw(ip, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(ip); g_api.wgpuRenderPassEncoderRelease(ip); d++;
        }
    }
    if (g_pt_pass.count && g_pt_pass.pipeline && g_host.gbuf_dir_view) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(rp, g_pt_pass.pipeline);
        if (g_eye.dl_vs_bg) g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1, g_eye.dl_vs_bg, 0, NULL);
        if (g_eye.vs_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        for (uint32_t i = 0; i < g_pt_pass.count && i < 4u; i++) { if (g_pt_pass.bg[i]) { g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0, g_pt_pass.bg[i], 0, NULL); g_api.wgpuRenderPassEncoderDraw(rp, 3, 1, 0, 0); d++; } }
        g_api.wgpuRenderPassEncoderEnd(rp); g_api.wgpuRenderPassEncoderRelease(rp);
    }
    if (g_ehf_pass.active && g_ehf_pass.pipeline && g_ehf_pass.bg && g_ehf_pass.vbo && g_host.gbuf_dir_view) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(rp, g_ehf_pass.pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0, g_ehf_pass.bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0, g_ehf_pass.vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(rp, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(rp); g_api.wgpuRenderPassEncoderRelease(rp); d++;
    }
    return d + ark_eye_encode(enc);
}

/* @derived FPostProcessing::AddBloom (ShooterGame.exe rva 0x39a7730) */
static void ark_bloom_pass(WGPUCommandEncoder enc, WGPUTextureView dst, WGPURenderPipeline pipe, WGPUBindGroup bg, WGPUBindGroup eye_bg, WGPUBuffer eye_vbo) {
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = dst; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rd.colorAttachmentCount = 1; rd.colorAttachments = &ca;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
    if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
    if (eye_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, eye_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
}
/* @derived FPostProcessing::AddBloom (ShooterGame.exe rva 0x39a7730) */
static uint32_t ark_bloom_encode(WGPUCommandEncoder enc, WGPUBindGroup eye_bg, WGPUBuffer eye_vbo) {
    if (!g_host.bloom_setup_pipeline || !g_host.bloom_setup_bg || !g_host.downsample_pipeline || !g_bloom.bg[0] || !g_bloom.stage_pipe[0]) return 0u;
    ark_bloom_pass(enc, g_bloom.mip_view[0], g_host.bloom_setup_pipeline, g_host.bloom_setup_bg, eye_bg, eye_vbo);
    for (uint32_t i = 0; i < 4u; i++) ark_bloom_pass(enc, g_bloom.mip_view[i + 1u], g_host.downsample_pipeline, g_host.downsample_bg[i], eye_bg, eye_vbo);
    for (uint32_t s = 0; s < 5u; s++) {
        uint32_t m = 4u - s;
        ark_bloom_pass(enc, g_bloom.ping_view[m], g_bloom.stage_pipe[s * 2u], g_bloom.bg[s * 2u], eye_bg, eye_vbo);
        ark_bloom_pass(enc, g_bloom.out_view[m], g_bloom.stage_pipe[s * 2u + 1u], g_bloom.bg[s * 2u + 1u], eye_bg, eye_vbo);
    }
    uint32_t d = 15u;
    if (g_bloom.lf_out_view && g_bloom.lf_base_pipe && g_bloom.lf_base_bg && g_bloom.lf_flare_pipe) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_bloom.lf_out_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rd.colorAttachmentCount = 1; rd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_bloom.lf_base_pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_bloom.lf_base_bg, 0, NULL);
        if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
        if (eye_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, eye_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0); d++;
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_bloom.lf_flare_pipe);
        if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
        if (g_bloom.lf_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, g_bloom.lf_vbo, 0, WGPU_WHOLE_SIZE);
        for (uint32_t i = 0; i < 8u; i++) { if (g_bloom.lf_flare_bg[i] && g_bloom.lf_vbo) { g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_bloom.lf_flare_bg[i], 0, NULL); g_api.wgpuRenderPassEncoderDraw(p, 6, 1, i * 6u, 0); d++; } }
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
    }
    return d;
}

/* @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static uint32_t ark_sky_dxbc_encode(WGPUCommandEncoder enc) {
    if (!g_sky_pass.pipeline || !g_sky_pass.ps_bg || !g_sky_pass.vs_bg || !g_sky_pass.dome_vbo || !g_sky_pass.dome_ibo || !g_host.sky_clouds_ready || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return 0u;
    WGPURenderPassColorAttachment ca[6]; for (uint32_t i = 0; i < 6u; i++) { WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init; ca[i].loadOp = WGPULoadOp_Load; ca[i].storeOp = WGPUStoreOp_Store; }
    ca[0].view = g_host.gbuf_dir_view; ca[1].view = g_host.gbuf_nrm_view; ca[2].view = g_host.gbuf_msk_view; ca[3].view = g_host.gbuf_alb_view; ca[4].view = g_ssr.rough_view; ca[5].view = g_host.gbuf_e_view;
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT; da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Load; da.depthStoreOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_sky_pass.pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, g_sky_pass.ps_bg, 0u, NULL); g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_sky_pass.vs_bg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, g_sky_pass.dome_vbo, 0u, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderSetIndexBuffer(p, g_sky_pass.dome_ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDrawIndexed(p, g_sky_pass.dome_idx_count, 1u, 0u, 0, 0u); g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p); return 1u;
}
/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static uint32_t ark_ocean_dxbc_encode(WGPUCommandEncoder enc, const uint8_t *cam_vis) {
    if (!g_wat_pass.pipeline || !g_wat_pass.ps_bg || !g_wat_pass.vs_bg || !g_wat_pass.has_vbo || !g_wat_pass.vbo || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return 0u;
    uint32_t slot = g_wat_pass.slot; if (slot >= MAX_MESH_SLOTS || !cam_vis[slot]) return 0u;
    MeshSlot *ms = &g_host.meshes[slot]; if (!ms->active || ms->slot_kind != SLOT_KIND_OCEAN || !ms->ibo || !ms->index_count) return 0u;
    WGPURenderPassColorAttachment ca[6]; for (uint32_t i = 0; i < 6u; i++) { WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init; ca[i].loadOp = WGPULoadOp_Load; ca[i].storeOp = WGPUStoreOp_Store; }
    ca[0].view = g_host.gbuf_dir_view; ca[1].view = g_host.gbuf_nrm_view; ca[2].view = g_host.gbuf_msk_view; ca[3].view = g_host.gbuf_alb_view; ca[4].view = g_ssr.rough_view; ca[5].view = g_host.gbuf_e_view;
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT; da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Load; da.depthStoreOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_wat_pass.pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, g_wat_pass.ps_bg, 0u, NULL); g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_wat_pass.vs_bg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, g_wat_pass.vbo, 0u, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, 1u, 0u, 0, 0u); g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p); return 1u;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS */
static uint32_t ark_ocean_dxbc_resolve_depth(WGPUCommandEncoder enc, int has_vm) {
    WGPUBindGroup rbg = (has_vm && g_wat_pass.res_bg_vm) ? g_wat_pass.res_bg_vm : g_wat_pass.res_bg;
    if (!g_wat_pass.res_pipe || !rbg || !ark_eye_vs_bg(0) || !g_eye.vs_vbo || !g_host.gbuf_depth_view || !g_ssr.hzb_view) return 0u;
    WGPURenderPassColorAttachment rca[2] = { WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT };
    rca[0].view = g_host.gbuf_depth_view; rca[0].loadOp = WGPULoadOp_Clear; rca[0].storeOp = WGPUStoreOp_Store; rca[1].view = g_ssr.hzb_view; rca[1].loadOp = WGPULoadOp_Clear; rca[1].storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rrpd.colorAttachmentCount = 2u; rrpd.colorAttachments = rca;
    WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rrpd);
    g_api.wgpuRenderPassEncoderSetPipeline(rp, g_wat_pass.res_pipe); g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0u, rbg, 0u, NULL); g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1u, ark_eye_vs_bg(0), 0u, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0u, g_eye.vs_vbo, 0u, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderDraw(rp, 3u, 1u, 0u, 0u); g_api.wgpuRenderPassEncoderEnd(rp); g_api.wgpuRenderPassEncoderRelease(rp); return 1u;
}

#endif /* OPENARK_WGPU_BLOOD_BRIDGE_H */

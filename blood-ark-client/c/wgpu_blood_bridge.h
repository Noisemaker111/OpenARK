/* Temporary Wave 3-5 bridge letting pure-Blood WgpuFfi passes plug into wgpu_shim.c's
 * command encoder until Wave 6 deletes wgpu_shim.c completely.
 * @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
#ifndef OPENARK_WGPU_BLOOD_BRIDGE_H
#define OPENARK_WGPU_BLOOD_BRIDGE_H

typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup ps_bg, vs_bg; WGPUBuffer dome_vbo, dome_ibo; uint32_t dome_idx_count; } ArkSkyPass;
typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup bg; WGPUBuffer vbo; uint32_t active; } ArkEhfPass;
typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup bg[4]; uint32_t count; } ArkPtPass;
typedef struct { WGPURenderPipeline pipeline, res_pipe; WGPUBindGroup ps_bg, vs_bg, res_bg, res_bg_vm; WGPUBuffer vbo; uint32_t slot, has_vbo, cb3_loaded; WGPUTexture noise_tex; WGPUTextureView noise_view; float cb3_cooked[28]; } ArkWaterPass;
static ArkSkyPass g_sky_pass; static ArkEhfPass g_ehf_pass; static ArkPtPass g_pt_pass; static ArkWaterPass g_wat_pass;
extern uint64_t wgpu_ffi_wrap_existing(void *ptr, uint32_t kind);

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
/* @derived FD3D11DynamicRHI::Init */
int32_t ark_wgpu_get_shared_handles(uint8_t *out, size_t len) {
    if (!out || len < 64u) return -1;
    WGPUTextureView oc_nrm = (g_wat_pass.has_vbo && g_wat_pass.slot < MAX_MESH_SLOTS) ? g_host.meshes[g_wat_pass.slot].norm_view : NULL;
    uint64_t h[24] = {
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
        0u, ((uint64_t)g_host.width << 32) | (uint64_t)g_host.height
    };
    memcpy(out, h, len < sizeof(h) ? len : sizeof(h)); return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1>, TDeferredLightPSfalsetruefalsefalsefalse */
static uint32_t ark_blood_fog_pt_encode(WGPUCommandEncoder enc) {
    uint32_t d = 0u;
    if (g_pt_pass.count && g_pt_pass.pipeline && g_host.gbuf_dir_view) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(rp, g_pt_pass.pipeline);
        if (g_eye.dl_vs_bg) g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1, g_eye.dl_vs_bg, 0, NULL);
        if (g_eye.vs_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        for (uint32_t i = 0; i < g_pt_pass.count && i < 4u; i++) {
            if (g_pt_pass.bg[i]) { g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0, g_pt_pass.bg[i], 0, NULL); g_api.wgpuRenderPassEncoderDraw(rp, 3, 1, 0, 0); d++; }
        }
        g_api.wgpuRenderPassEncoderEnd(rp); g_api.wgpuRenderPassEncoderRelease(rp);
    }
    if (g_ehf_pass.active && g_ehf_pass.pipeline && g_ehf_pass.bg && g_ehf_pass.vbo && g_host.gbuf_dir_view) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(rp, g_ehf_pass.pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0, g_ehf_pass.bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0, g_ehf_pass.vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(rp, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(rp); g_api.wgpuRenderPassEncoderRelease(rp); d++;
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

/* Temporary Wave 3-5 bridge letting pure-Blood WgpuFfi passes plug into wgpu_shim.c's
 * command encoder until Wave 6 deletes wgpu_shim.c completely.
 * @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
#ifdef WGPU_BRIDGE_ENV_CB
static uint32_t g_trace_snap[68];
static int g_trace_ready;
/* @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
int32_t ark_wgpu_read_trace_snapshot(uint8_t *out, size_t len) {
    if (!out || len < sizeof(g_trace_snap) || !g_trace_ready) return -1;
    memcpy(out, g_trace_snap, sizeof(g_trace_snap)); return 0;
}
/* @derived FDeferredShadingSceneRenderer::Render (ShooterGame.pdb) */
static void ark_env_update_frame_cbs(const float *u_f, const float *inv_vp, float camx, float camy, float camz, float sx, float sy, float sz, float hr, float hg, float hb, float fog_dens, float zr, float zg, float zb, float expo, float sunr, float sung, float sunb, float amb_sc) {
    (void)u_f; (void)sx; (void)sy; (void)sz; (void)hr; (void)hg; (void)hb; (void)fog_dens; (void)zr; (void)zg; (void)zb; (void)expo; (void)sunr; (void)sung; (void)sunb; (void)amb_sc;
    if (g_host.preview_enabled && g_world_dx.vs_cb0_preview && g_world_dx.opq_cb1_preview) {
        float vcb0[51u * 4u]; memset(vcb0, 0, sizeof(vcb0)); memcpy(vcb0, g_host.preview_vp_mat, 64u);
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.vs_cb0_preview, 0, vcb0, sizeof(vcb0));
        float ocb1[55u * 4u]; memset(ocb1, 0, sizeof(ocb1)); memcpy(ocb1, g_host.preview_vp_mat, 64u);
        ocb1[168] = (float)g_host.width; ocb1[169] = (float)g_host.height; ocb1[187] = ocb1[191] = ocb1[195] = ocb1[197] = ocb1[207] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.opq_cb1_preview, 0, ocb1, sizeof(ocb1));
    }
    (void)inv_vp;
    if (!g_trace_ready) {
        g_trace_ready = 1;
        uint32_t pb = 0u, fb = 0u;
        if (g_land_pass.pipeline) pb |= (1u<<0); if (g_wat_pass.pipeline) pb |= (1u<<1); if (g_sky_pass.pipeline) pb |= (1u<<2);
        if (g_world_dx.opq_pipeline) pb |= (1u<<3); if (g_world_dx.msk_pipeline) pb |= (1u<<4); if (g_world_dx.fx_beam_pipeline) pb |= (1u<<5);
        if (g_sh_pass.ism_pipeline) pb |= (1u<<6); if (g_sh_pass.land_pipeline) pb |= (1u<<7); if (g_sh_pass.msk_pipeline) pb |= (1u<<8);
        if (g_host.shadow_proj_pipeline) pb |= (1u<<9); if (g_host.def_light_pipeline) pb |= (1u<<10); if (g_pt_pass.pipeline) pb |= (1u<<11);
        if (g_host.skylight_pipeline) pb |= (1u<<12); if (g_host.ssao_pipeline) pb |= (1u<<13); if (g_host.atmo_fog_pipeline) pb |= (1u<<14);
        if (g_ssr.ssr_pipeline) pb |= (1u<<15); if (g_ssr.ibl_pipeline) pb |= (1u<<16); if (g_ehf_pass.pipeline) pb |= (1u<<17);
        if (g_host.bloom_setup_pipeline) pb |= (1u<<18); if (g_bloom.lf_base_pipe && g_bloom.lf_flare_pipe) pb |= (1u<<19);
        if (g_eye.eye_pipe) pb |= (1u<<20); if (g_host.tonemap_pipeline) pb |= (1u<<21); if (g_host.fxaa_pipeline) pb |= (1u<<22);
        if (g_land_pass.cb4_loaded) fb |= 1u; if (g_wat_pass.cb3_loaded) fb |= 2u;
        if (g_host.shadow_proj_pipeline && g_host.shadow_proj_bg[0]) fb |= 4u; if (g_eye.lut_has_strip) fb |= 8u;
        g_trace_snap[0] = g_host.width; g_trace_snap[1] = g_host.height; g_trace_snap[2] = pb; g_trace_snap[3] = fb;
        float fv[64] = {
            camx, camy, camz, g_land_pass.cb4_trace[0], g_land_pass.cb4_trace[1], g_land_pass.cb4_trace[2], g_land_pass.cb4_trace[3],
            g_wat_pass.cb3_cooked[8], g_wat_pass.cb3_cooked[9], g_wat_pass.cb3_cooked[10], g_wat_pass.cb3_cooked[12], g_wat_pass.cb3_cooked[13], g_wat_pass.cb3_cooked[14],
            g_wat_pass.cb3_cooked[17], g_wat_pass.cb3_cooked[23], g_wat_pass.cb3_cooked[24]
        };
        memcpy(&fv[16], g_env_trace, sizeof(g_env_trace));
        memcpy(&g_trace_snap[4], fv, sizeof(fv));
    }
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
int32_t ark_wgpu_get_shadow_handles(uint8_t *out, size_t len) {
    if (!out || len < 64u) return -1;
    uint64_t h[8] = {
        wgpu_ffi_wrap_existing(g_world_dx.ism_vs_mod, 5u), wgpu_ffi_wrap_existing(g_world_dx.ism_vs_bgl, 6u),
        wgpu_ffi_wrap_existing(g_world_dx.vs_cb1, 1u), wgpu_ffi_wrap_existing(g_host.mat_bgl, 6u),
        wgpu_ffi_wrap_existing(g_host.shadow_view, 3u), wgpu_ffi_wrap_existing(g_eye.scr_vs_shader, 5u),
        wgpu_ffi_wrap_existing(g_eye.vs_bgl, 6u), 0u
    };
    memcpy(out, h, sizeof(h)); return 0;
}
static int frustum_accepts_slot(const CFrustum *f, const MeshSlot *ms);
/* @derived FDeferredShadingSceneRenderer::RenderBasePass (ShooterGame.pdb) */
static void ark_land_dxbc_encode(WGPUCommandEncoder enc, const uint8_t *cam_vis, FrameStats *fstats) {
    if (!g_host.gbuf_dir_view || !g_host.gbuf_nrm_view || !g_host.gbuf_msk_view || !g_host.gbuf_alb_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return;
    WGPURenderPassColorAttachment ca[6]; for (uint32_t i = 0; i < 6u; i++) { WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init; ca[i].loadOp = WGPULoadOp_Clear; ca[i].storeOp = WGPUStoreOp_Store; }
    ca[0].view = g_host.gbuf_dir_view; ca[0].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    ca[1].view = g_host.gbuf_nrm_view; ca[1].clearValue = (WGPUColor){ 0.5, 1.0, 0.5, 1.0 };
    ca[2].view = g_host.gbuf_msk_view; ca[2].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 0.0 };
    ca[3].view = g_host.gbuf_alb_view; ca[3].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    ca[4].view = g_ssr.rough_view;     ca[4].clearValue = (WGPUColor){ 1.0, 0.0, 0.0, 1.0 };
    ca[5].view = g_host.gbuf_e_view;   ca[5].clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Clear; da.depthStoreOp = WGPUStoreOp_Store; da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    if (g_land_pass.pipeline && g_land_pass.ps_bg && g_land_pass.vs_bg) {
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_land_pass.pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_land_pass.ps_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, g_land_pass.vs_bg, 0, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_LANDSCAPE || !ms->dxbc_vbo || !ms->ibo) continue;
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, ms->dxbc_vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, 1u, 0, 0, 0);
            if (fstats) { fstats->main_draw_calls++; fstats->drawn_instances += 1ULL; fstats->drawn_triangles += (uint64_t)ms->index_count / 3ULL; }
        }
    }
    g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_shadow_dxbc_encode(WGPUCommandEncoder enc, const CFrustum *cascade_frust, FrameStats *fstats) {
    if (!g_sh_pass.ism_pipeline || !g_sh_pass.res_pipeline || !g_sh_pass.res_bg || !g_host.shadow_view || !g_host.shadow_r32_view || !g_host.shadow_proj_pipeline || !g_host.light_atten_view || !g_eye.vs_vbo) return;
    for (uint32_t ci = 0u; ci < SHADOW_CASCADES; ci++) {
        if (!g_sh_pass.ism_bg[ci] || !g_host.shadow_proj_bg[ci]) continue;
        WGPURenderPassDepthStencilAttachment sda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        sda.view = g_host.shadow_view; sda.depthLoadOp = WGPULoadOp_Clear; sda.depthStoreOp = WGPUStoreOp_Store; sda.depthClearValue = 1.0f;
        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; srpd.depthStencilAttachment = &sda;
        WGPURenderPassEncoder sp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        g_api.wgpuRenderPassEncoderSetScissorRect(sp, 1u, 1u, SHADOW_MAP_SIZE - 2u, SHADOW_MAP_SIZE - 2u);
        g_api.wgpuRenderPassEncoderSetPipeline(sp, g_sh_pass.ism_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0u, g_sh_pass.ism_bg[ci], 0u, NULL);
        int has_masked = 0, has_land = 0;
        for (uint32_t i = 0u; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!ms->active || !ms->ibo || !ms->index_count) continue;
            if (ms->slot_kind == SLOT_KIND_LANDSCAPE) { if (ci >= 1u && ms->vbo && frustum_accepts_slot(&cascade_frust[ci], ms)) has_land = 1; continue; }
            if (ms->slot_kind != SLOT_KIND_WORLD || !ms->dxbc_vbo) continue;
            if (ci >= 1u && ms->has_bounds && (ms->bounds_max[0] - ms->bounds_min[0]) < 2.5f && (ms->bounds_max[1] - ms->bounds_min[1]) < 2.5f && (ms->bounds_max[2] - ms->bounds_min[2]) < 2.5f) continue;
            if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
            if (ms->mat_data.flags[2] > 0.0f && g_sh_pass.msk_pipeline) { has_masked = 1; continue; }
            g_api.wgpuRenderPassEncoderSetVertexBuffer(sp, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(sp, 1u, ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(sp, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(sp, ms->index_count, ms->inst_buf ? ms->instance_count : 1u, 0u, 0, 0u);
            fstats->shadow_draw_calls++;
        }
        if (has_land && g_sh_pass.land_pipeline && g_sh_pass.land_bg[ci]) {
            g_api.wgpuRenderPassEncoderSetPipeline(sp, g_sh_pass.land_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0u, g_sh_pass.land_bg[ci], 0u, NULL);
            for (uint32_t i = 0u; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_LANDSCAPE || !ms->vbo || !ms->ibo || !ms->index_count || !frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                g_api.wgpuRenderPassEncoderSetVertexBuffer(sp, 0u, ms->vbo, 0u, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderSetIndexBuffer(sp, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(sp, ms->index_count, 1u, 0u, 0, 0u); fstats->shadow_draw_calls++;
            }
        }
        g_api.wgpuRenderPassEncoderEnd(sp); g_api.wgpuRenderPassEncoderRelease(sp);
        if (has_masked && g_sh_pass.msk_pipeline && g_sh_pass.msk_vs_bg[ci] && g_sh_pass.msk_cb_bg) {
            WGPURenderPassColorAttachment mca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; mca.view = g_host.shadow_r32_view; mca.loadOp = WGPULoadOp_Clear; mca.storeOp = WGPUStoreOp_Store; mca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
            WGPURenderPassDepthStencilAttachment mda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT; mda.view = g_host.shadow_view; mda.depthLoadOp = WGPULoadOp_Load; mda.depthStoreOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor mrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; mrpd.colorAttachmentCount = 1u; mrpd.colorAttachments = &mca; mrpd.depthStencilAttachment = &mda;
            WGPURenderPassEncoder mp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &mrpd);
            g_api.wgpuRenderPassEncoderSetScissorRect(mp, 1u, 1u, SHADOW_MAP_SIZE - 2u, SHADOW_MAP_SIZE - 2u);
            g_api.wgpuRenderPassEncoderSetPipeline(mp, g_sh_pass.msk_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(mp, 1u, g_sh_pass.msk_vs_bg[ci], 0u, NULL); g_api.wgpuRenderPassEncoderSetBindGroup(mp, 2u, g_sh_pass.msk_cb_bg, 0u, NULL);
            for (uint32_t i = 0u; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || !ms->dxbc_vbo || !ms->ibo || !ms->index_count || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f || !frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                g_api.wgpuRenderPassEncoderSetBindGroup(mp, 0u, ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg, 0u, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(mp, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(mp, 1u, ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(mp, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(mp, ms->index_count, ms->inst_buf ? ms->instance_count : 1u, 0u, 0, 0u); fstats->shadow_draw_calls++;
            }
            g_api.wgpuRenderPassEncoderEnd(mp); g_api.wgpuRenderPassEncoderRelease(mp);
        }
        WGPURenderPassColorAttachment rca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; rca.view = g_host.shadow_r32_view; rca.loadOp = WGPULoadOp_Clear; rca.storeOp = WGPUStoreOp_Store; rca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
        WGPURenderPassDescriptor rrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rrpd.colorAttachmentCount = 1u; rrpd.colorAttachments = &rca;
        WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(rp, g_sh_pass.res_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0u, g_sh_pass.res_bg, 0u, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1u, ark_eye_vs_bg(0), 0u, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0u, g_eye.vs_vbo, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(rp, 3u, 1u, 0u, 0u); g_api.wgpuRenderPassEncoderEnd(rp); g_api.wgpuRenderPassEncoderRelease(rp);
        WGPURenderPassColorAttachment shca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; shca.view = g_host.light_atten_view; shca.loadOp = (ci == 0u) ? WGPULoadOp_Clear : WGPULoadOp_Load; shca.storeOp = WGPUStoreOp_Store; shca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
        WGPURenderPassDescriptor shrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; shrpd.colorAttachmentCount = 1u; shrpd.colorAttachments = &shca;
        WGPURenderPassEncoder shp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &shrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(shp, (ci == 0u || !g_host.shadow_proj_min_pipeline) ? g_host.shadow_proj_pipeline : g_host.shadow_proj_min_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(shp, 0u, g_host.shadow_proj_bg[ci], 0u, NULL); g_api.wgpuRenderPassEncoderSetBindGroup(shp, 1u, g_eye.sp_vs_bg, 0u, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(shp, 0u, g_eye.ndc_vbo, 0u, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderDraw(shp, 3u, 1u, 0u, 0u);
        g_api.wgpuRenderPassEncoderEnd(shp); g_api.wgpuRenderPassEncoderRelease(shp); fstats->main_draw_calls++;
    }
}
#undef WGPU_BRIDGE_ENV_CB
#elif !defined(OPENARK_WGPU_BLOOD_BRIDGE_H)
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
typedef struct { WGPURenderPipeline pipeline; WGPUBindGroup ps_bg, vs_bg; uint32_t cb4_loaded; float cb4_trace[4]; } ArkLandPass;
typedef struct { WGPURenderPipeline ism_pipeline, land_pipeline, msk_pipeline, res_pipeline; WGPUBindGroup res_bg, msk_cb_bg, ism_bg[3], land_bg[3], msk_vs_bg[3]; } ArkShadowPass;
typedef struct {
    WGPUShaderModule ism_vs_mod;
    WGPUBindGroupLayout ism_vs_bgl, opq_ps_bgl, msk_ps_bgl, fx_vs_bgl, fx_ps_bgl;
    WGPURenderPipeline opq_pipeline, msk_pipeline, fx_beam_pipeline, fx_flame_pipeline, fx_translucent_pipeline;
    WGPUBuffer vs_cb0, vs_cb0_preview, vs_cb1, opq_cb0, opq_cb1, opq_cb1_preview, opq_cb2, msk_cb0, msk_cb1, msk_cb2, fx_vs_cb0, fx_vs_cb1, fx_ps_cb0, fx_ps_cb1;
    WGPUBindGroup vs_bg, vs_bg_preview, fx_vs_bg;
} ArkWorldPass;

static ArkSkyPass g_sky_pass; static ArkEhfPass g_ehf_pass; static ArkPtPass g_pt_pass; static ArkWaterPass g_wat_pass;
static ArkBloomPass g_bloom; static ArkSsrPass g_ssr; static ArkLandPass g_land_pass; static ArkShadowPass g_sh_pass; static ArkWorldPass g_world_dx;
static struct {
    WGPUTextureView eye_view[2], red_view, lut_slice_view;
    WGPUTexture lut_strip_tex, lut_slice_tex;
    WGPUShaderModule vs_shader, bs_vs_shader, ds_vs_shader, pp_vs_shader, scr_vs_shader, dl_vs_shader, sp_vs_shader, lut_vs_shader, fxaa_vs_shader;
    WGPUBindGroupLayout vs_bgl, dl_vs_bgl, sp_vs_bgl, lut_vs_bgl, fxaa_vs_bgl;
    WGPUBuffer vs_cb0, vs_cb1, dl_vs_cb1, atmo_vs_cb1, fxaa_vs_cb0, vs_vbo, vs_preview_vbo, ndc_vbo, lut_vbo, lut_inst_vbo, hist_cb, red_cb0, eye_cb0;
    WGPUBindGroup vs_bg[2], vs_bg_one, dl_vs_bg, atmo_vs_bg, sp_vs_bg, lut_vs_bg, fxaa_vs_bg, hist_bg, red_vs_bg, red_bg[2], eye_bg, lut_bg, lut2_bg;
    WGPUComputePipeline hist_pipe;
    WGPURenderPipeline red_pipe, eye_pipe, lut_pipe, lut2_pipe;
    uint32_t hist_gx, hist_gy, hist_rows, ping;
    int lut_done, lut_has_strip;
} g_eye;
static int32_t create_render_targets(uint32_t width, uint32_t height);
extern uint64_t wgpu_ffi_wrap_existing(void *ptr, uint32_t kind);
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessVS */
static WGPUShaderModule ark_eye_pp_vs_shader(void) { return g_eye.pp_vs_shader; }
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessVS */
static WGPUBindGroupLayout ark_eye_vs_bgl(void) { return g_eye.vs_bgl; }
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessEyeAdaptationPS */
static WGPUBindGroup ark_eye_vs_bg(int one) { return one ? g_eye.vs_bg_one : (g_eye.vs_bg[g_eye.ping & 1u] ? g_eye.vs_bg[g_eye.ping & 1u] : g_eye.vs_bg_one); }
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin */
int32_t ark_wgpu_get_post_ps_handles(uint8_t *out, size_t len) {
    if (!out || len < 128u) return -1;
    uint64_t h[16] = {
        wgpu_ffi_wrap_existing(g_host.default_white_view, 3u), wgpu_ffi_wrap_existing(g_host.bloom_setup_shader, 5u),
        wgpu_ffi_wrap_existing(g_host.downsample_shader, 5u), wgpu_ffi_wrap_existing(g_host.skylight_shader, 5u),
        wgpu_ffi_wrap_existing(g_host.ssao_setup_shader, 5u), wgpu_ffi_wrap_existing(g_host.ssao_shader, 5u),
        wgpu_ffi_wrap_existing(g_host.basepass_ao_shader, 5u), wgpu_ffi_wrap_existing(g_host.shadow_proj_shader, 5u),
        wgpu_ffi_wrap_existing(g_host.def_light_shader, 5u), wgpu_ffi_wrap_existing(g_host.atmo_fog_shader, 5u),
        wgpu_ffi_wrap_existing(g_host.tonemap_shader, 5u), wgpu_ffi_wrap_existing(g_host.fxaa_shader, 5u),
        ((uint64_t)g_host.width << 32) | (uint64_t)g_host.height, 0u, 0u, 0u
    };
    memcpy(out, h, sizeof(h)); return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin */
int32_t ark_wgpu_set_post_vs_pass(const uint8_t *in, size_t len) {
    if (!in || len < 77u * 8u) return -1;
    uint64_t h[77]; memcpy(h, in, sizeof(h));
    g_eye.eye_view[0] = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[0]); g_eye.eye_view[1] = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[1]);
    g_eye.vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[2]); g_eye.bs_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[3]);
    g_eye.ds_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[4]); g_eye.pp_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[5]);
    g_eye.scr_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[6]); g_eye.dl_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[7]);
    g_eye.sp_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[8]); g_eye.lut_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[9]);
    g_eye.fxaa_vs_shader = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[10]);
    g_eye.vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[11]); g_eye.dl_vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[12]);
    g_eye.sp_vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[13]); g_eye.lut_vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[14]);
    g_eye.fxaa_vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[15]);
    g_eye.vs_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[16]); g_eye.vs_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[17]);
    g_eye.dl_vs_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[18]); g_eye.atmo_vs_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[19]);
    g_eye.fxaa_vs_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[20]); g_eye.vs_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[21]);
    g_eye.vs_preview_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[22]); g_eye.ndc_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[23]);
    g_eye.lut_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[24]); g_eye.lut_inst_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[25]);
    g_eye.vs_bg[0] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[26]); g_eye.vs_bg[1] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[27]);
    g_eye.vs_bg_one = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[28]); g_eye.dl_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[29]);
    g_eye.atmo_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[30]); g_eye.sp_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[31]);
    g_eye.lut_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[32]); g_eye.fxaa_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[33]);
    g_host.bloom_setup_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[34]); g_host.bloom_setup_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[35]);
    g_host.bloom_setup_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[36]);
    g_host.downsample_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[37]); g_host.downsample_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[38]);
    for (uint32_t i = 0; i < 4u; i++) g_host.downsample_cb0[i] = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[39u + i]);
    g_host.skylight_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[43]); g_host.skylight_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[44]);
    g_host.ssao_setup_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[45]); g_host.ssao_setup_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[46]);
    g_host.ssao_setup_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[47]); g_host.ssao_setup_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[48]);
    g_host.ssao_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[49]); g_host.ssao_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[50]);
    g_host.ssao_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[51]); g_host.ssao_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[52]);
    g_host.basepass_ao_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[53]); g_host.basepass_ao_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[54]);
    g_host.basepass_ao_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[55]);
    g_host.shadow_proj_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[56]); g_host.shadow_proj_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[57]);
    g_host.shadow_proj_min_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[58]);
    for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) g_host.shadow_proj_cb0[ci] = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[59u + ci]);
    g_host.shadow_proj_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[62]);
    g_host.def_light_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[63]); g_host.def_light_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[64]);
    g_host.def_light_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[65]); g_host.def_light_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[66]);
    g_host.atmo_fog_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[67]); g_host.atmo_fog_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[68]);
    g_host.atmo_fog_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[69]); g_host.atmo_fog_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[70]);
    g_host.tonemap_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[71]); g_host.tonemap_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[72]);
    g_host.tonemap_preview_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[73]);
    g_host.fxaa_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[74]); g_host.fxaa_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[75]);
    g_host.fxaa_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[76]);
    if (g_host.width > 0u && g_host.height > 0u) create_render_targets(g_host.width, g_host.height);
    return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS */
int32_t ark_wgpu_get_eye_rt_handles(uint8_t *out, size_t len) {
    if (!out || len < 64u) return -1;
    uint64_t h[8] = {
        wgpu_ffi_wrap_existing(g_host.clamp_sampler, 4u), wgpu_ffi_wrap_existing(g_host.default_white_view, 3u),
        wgpu_ffi_wrap_existing(g_host.gbuf_dir_view, 3u), ((uint64_t)g_host.width << 32) | (uint64_t)g_host.height,
        0u, 0u, 0u, 0u
    };
    memcpy(out, h, sizeof(h)); return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessEyeAdaptationPS */
int32_t ark_wgpu_set_eye_pass(const uint8_t *in, size_t len) {
    if (!in || len < 21u * 8u) return -1;
    uint64_t h[21]; memcpy(h, in, sizeof(h));
    g_eye.hist_pipe = (WGPUComputePipeline)wgpu_ffi_unwrap_handle(h[0]); g_eye.hist_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[1]);
    g_eye.hist_gx = (uint32_t)(h[2] >> 32); g_eye.hist_gy = (uint32_t)(h[2] & 0xFFFFFFFFu); g_eye.hist_rows = (uint32_t)h[3];
    g_eye.red_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[4]); g_eye.red_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[5]);
    g_eye.red_bg[0] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[6]); g_eye.red_bg[1] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[7]);
    g_eye.red_view = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[8]);
    g_eye.eye_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[9]); g_eye.eye_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[10]);
    g_eye.lut_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[11]); g_eye.lut_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[12]);
    g_eye.lut2_pipe = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[13]); g_eye.lut2_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[14]);
    g_eye.lut_strip_tex = (WGPUTexture)wgpu_ffi_unwrap_handle(h[15]); g_eye.lut_slice_tex = (WGPUTexture)wgpu_ffi_unwrap_handle(h[16]);
    g_eye.lut_slice_view = (WGPUTextureView)wgpu_ffi_unwrap_handle(h[17]);
    g_eye.hist_cb = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[18]); g_eye.red_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[19]);
    g_eye.eye_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[20]);
    return 0;
}
/* @derived ShooterGame.exe FRCPassPostProcessEyeAdaptation::ComputeEyeAdaptationParamsValue */
int32_t ark_wgpu_get_eye_cb_handles(uint8_t *out, size_t len) {
    if (!out || len < 72u) return -1;
    uint64_t h[9] = {
        wgpu_ffi_wrap_existing(g_eye.hist_cb, 1u), wgpu_ffi_wrap_existing(g_eye.red_cb0, 1u),
        wgpu_ffi_wrap_existing(g_eye.eye_cb0, 1u), wgpu_ffi_wrap_existing(g_eye.vs_cb0, 1u),
        wgpu_ffi_wrap_existing(g_eye.fxaa_vs_cb0, 1u), wgpu_ffi_wrap_existing(g_eye.dl_vs_cb1, 1u),
        wgpu_ffi_wrap_existing(g_eye.atmo_vs_cb1, 1u), ((uint64_t)g_eye.hist_gx << 32) | (uint64_t)g_eye.hist_rows,
        ((uint64_t)g_host.width << 32) | (uint64_t)g_host.height
    };
    memcpy(out, h, sizeof(h)); return 0;
}
/* @derived PrimalEarth/Effects/PostProcess/t_colorenhance_lut.uasset, FLUTBlenderPS<2> */
static void ark_eye_set_lut_strip(const uint8_t *lut_rgba, size_t lut_len, uint32_t lut_w, uint32_t lut_h) {
    if (!lut_rgba || lut_w != 256u || lut_h != 16u || lut_len < (size_t)256u * 16u * 4u) return;
    if (g_eye.lut_strip_tex && g_eye.lut2_pipe && g_eye.lut2_bg) {
        WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; dst.texture = g_eye.lut_strip_tex; dst.aspect = WGPUTextureAspect_All;
        WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT; lay.bytesPerRow = 256u * 4u; lay.rowsPerImage = 16u;
        WGPUExtent3D ext = { 256u, 16u, 1u }; g_api.wgpuQueueWriteTexture(g_host.queue, &dst, lut_rgba, 256u * 16u * 4u, &lay, &ext);
        g_eye.lut_has_strip = 1; g_eye.lut_done = 0; return;
    }
    if (!g_host.lut_3d_tex) return;
    uint8_t lut3d[16 * 16 * 16 * 4];
    for (uint32_t b = 0; b < 16u; b++) for (uint32_t g = 0; g < 16u; g++) for (uint32_t r = 0; r < 16u; r++) {
        size_t si = ((size_t)g * 256u + (size_t)(b * 16u + r)) * 4u, di = ((size_t)(b * 16u + g) * 16u + (size_t)r) * 4u;
        lut3d[di] = lut_rgba[si]; lut3d[di + 1u] = lut_rgba[si + 1u]; lut3d[di + 2u] = lut_rgba[si + 2u]; lut3d[di + 3u] = 255u;
    }
    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; dst.texture = g_host.lut_3d_tex; dst.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT; lay.bytesPerRow = 16u * 4u; lay.rowsPerImage = 16u;
    WGPUExtent3D ext = { 16, 16, 16 }; g_api.wgpuQueueWriteTexture(g_host.queue, &dst, lut3d, sizeof(lut3d), &lay, &ext);
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS, FPostProcessEyeAdaptationPS */
static uint32_t ark_eye_encode(WGPUCommandEncoder enc) {
    if (!g_eye.hist_pipe || !g_eye.hist_bg || !g_eye.hist_gx || !g_eye.hist_gy || !g_eye.red_pipe || !g_eye.eye_pipe || !g_eye.eye_bg) return 0u;
    uint32_t prev = g_eye.ping & 1u, cur = prev ^ 1u; if (!g_eye.red_bg[prev]) return 0u;
    WGPUComputePassDescriptor cpd = WGPU_COMPUTE_PASS_DESCRIPTOR_INIT;
    WGPUComputePassEncoder cp = g_api.wgpuCommandEncoderBeginComputePass(enc, &cpd);
    g_api.wgpuComputePassEncoderSetPipeline(cp, g_eye.hist_pipe); g_api.wgpuComputePassEncoderSetBindGroup(cp, 0, g_eye.hist_bg, 0, NULL);
    g_api.wgpuComputePassEncoderDispatchWorkgroups(cp, g_eye.hist_gx, g_eye.hist_gy, 1u); g_api.wgpuComputePassEncoderEnd(cp); g_api.wgpuComputePassEncoderRelease(cp);
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
    ca.view = g_eye.red_view; WGPURenderPassEncoder p1 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p1, g_eye.red_pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p1, 0, g_eye.red_bg[prev], 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p1, 1, g_eye.red_vs_bg ? g_eye.red_vs_bg : ark_eye_vs_bg(1), 0, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p1, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderDraw(p1, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(p1); g_api.wgpuRenderPassEncoderRelease(p1);
    ca.view = g_eye.eye_view[cur]; WGPURenderPassEncoder p2 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p2, g_eye.eye_pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p2, 0, g_eye.eye_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p2, 1, ark_eye_vs_bg(1), 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p2, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(p2, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(p2); g_api.wgpuRenderPassEncoderRelease(p2);
    g_eye.ping = cur; uint32_t draws = 3u;
    WGPURenderPipeline ulp = (g_eye.lut_has_strip && g_eye.lut2_pipe && g_eye.lut2_bg) ? g_eye.lut2_pipe : g_eye.lut_pipe;
    WGPUBindGroup ubg = (g_eye.lut_has_strip && g_eye.lut2_pipe && g_eye.lut2_bg) ? g_eye.lut2_bg : g_eye.lut_bg;
    if (!g_eye.lut_done && ulp && ubg && g_eye.lut_vs_bg && g_eye.lut_vbo && g_eye.lut_inst_vbo && g_eye.lut_slice_tex && g_eye.lut_slice_view && g_host.lut_3d_tex) {
        g_eye.lut_done = 1;
        for (uint32_t z = 0u; z < 16u; z++) {
            ca.view = g_eye.lut_slice_view; WGPURenderPassEncoder lp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(lp, ulp); g_api.wgpuRenderPassEncoderSetBindGroup(lp, 0, ubg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(lp, 1, g_eye.lut_vs_bg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(lp, 0, g_eye.lut_vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(lp, 1, g_eye.lut_inst_vbo, 0, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderDraw(lp, 3, 1, 0, z);
            g_api.wgpuRenderPassEncoderEnd(lp); g_api.wgpuRenderPassEncoderRelease(lp);
            WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT, dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            src.texture = g_eye.lut_slice_tex; src.aspect = WGPUTextureAspect_All; dst.texture = g_host.lut_3d_tex; dst.origin = (WGPUOrigin3D){ 0u, 0u, z }; dst.aspect = WGPUTextureAspect_All;
            WGPUExtent3D ext = { 16u, 16u, 1u }; g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &src, &dst, &ext); draws++;
        }
    }
    return draws;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessTonemapVS, FPostProcessTonemapPS0 */
static uint32_t ark_tonemap_encode(WGPUCommandEncoder enc, WGPUTextureView dst_view) {
    if (!g_host.tonemap_pipeline || !g_host.tonemap_bg || !g_eye.vs_vbo) return 0u;
    WGPURenderPassColorAttachment tca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; tca.view = dst_view; tca.loadOp = WGPULoadOp_Clear; tca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor trpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; trpd.colorAttachmentCount = 1; trpd.colorAttachments = &tca;
    WGPURenderPassEncoder tp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &trpd);
    g_api.wgpuRenderPassEncoderSetPipeline(tp, g_host.tonemap_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(tp, 0, g_host.tonemap_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(tp, 1, ark_eye_vs_bg(0), 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(tp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(tp, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(tp); g_api.wgpuRenderPassEncoderRelease(tp); return 1u;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS, FPostProcessVS */
static uint32_t ark_eye_encode_skylight_and_ssao(WGPUCommandEncoder enc) {
    uint32_t draws = 0u; WGPUBindGroup vbg = ark_eye_vs_bg(1); if (!vbg || !g_eye.vs_vbo) return 0u;
    if (g_host.skylight_pipeline && g_host.skylight_bg) {
        WGPURenderPassColorAttachment sca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; sca.view = g_host.gbuf_dir_view; sca.loadOp = WGPULoadOp_Load; sca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; srpd.colorAttachmentCount = 1; srpd.colorAttachments = &sca;
        WGPURenderPassEncoder sp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        g_api.wgpuRenderPassEncoderSetPipeline(sp, g_host.skylight_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0, g_host.skylight_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(sp, 1, vbg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(sp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(sp, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(sp); g_api.wgpuRenderPassEncoderRelease(sp); draws++;
    }
    if (g_host.ssao_setup_pipeline && g_host.ssao_setup_bg && g_host.ssao_pipeline && g_host.ssao_bg && g_host.basepass_ao_pipeline && g_host.basepass_ao_bg) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        ca.view = g_host.ssao_setup_view; ca.loadOp = WGPULoadOp_Clear; WGPURenderPassEncoder p0 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p0, g_host.ssao_setup_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p0, 0, g_host.ssao_setup_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(p0, 1, vbg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p0, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p0, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(p0); g_api.wgpuRenderPassEncoderRelease(p0);
        ca.view = g_host.ssao_view; ca.loadOp = WGPULoadOp_Clear; ca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 }; WGPURenderPassEncoder p1 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p1, g_host.ssao_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p1, 0, g_host.ssao_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(p1, 1, vbg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p1, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p1, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(p1); g_api.wgpuRenderPassEncoderRelease(p1);
        ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; WGPURenderPassEncoder p2 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p2, g_host.basepass_ao_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p2, 0, g_host.basepass_ao_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(p2, 1, vbg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p2, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p2, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(p2); g_api.wgpuRenderPassEncoderRelease(p2); draws += 3u;
    }
    return draws;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightVS<false> */
static uint32_t ark_eye_encode_deferred_and_atmo(WGPUCommandEncoder enc) {
    uint32_t draws = 0u; if (!g_eye.vs_vbo) return 0u;
    if (g_host.def_light_pipeline && g_host.def_light_bg && g_eye.dl_vs_bg) {
        WGPURenderPassColorAttachment lca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; lca.view = g_host.gbuf_dir_view; lca.loadOp = WGPULoadOp_Load; lca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor lrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; lrpd.colorAttachmentCount = 1; lrpd.colorAttachments = &lca;
        WGPURenderPassEncoder lp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &lrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(lp, g_host.def_light_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(lp, 0, g_host.def_light_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(lp, 1, g_eye.dl_vs_bg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(lp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(lp, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(lp); g_api.wgpuRenderPassEncoderRelease(lp); draws++;
    }
    if (g_host.atmo_fog_pipeline && g_host.atmo_fog_bg && g_host.atmo_luts_ready && g_eye.atmo_vs_bg) {
        WGPURenderPassColorAttachment aca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; aca.view = g_host.gbuf_dir_view; aca.loadOp = WGPULoadOp_Load; aca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor arpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; arpd.colorAttachmentCount = 1; arpd.colorAttachments = &aca;
        WGPURenderPassEncoder ap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &arpd);
        g_api.wgpuRenderPassEncoderSetPipeline(ap, g_host.atmo_fog_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(ap, 0, g_host.atmo_fog_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(ap, 1, g_eye.atmo_vs_bg, 0, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(ap, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(ap, 3, 1, 0, 0); g_api.wgpuRenderPassEncoderEnd(ap); g_api.wgpuRenderPassEncoderRelease(ap); draws++;
    }
    return draws;
}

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
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TAtmosphericFogPS */
int32_t ark_wgpu_set_atmo_luts(uint64_t tv, uint64_t iv, uint64_t sv) {
    g_host.atmo_trans_view = (WGPUTextureView)wgpu_ffi_unwrap_handle(tv);
    g_host.atmo_irrad_view = (WGPUTextureView)wgpu_ffi_unwrap_handle(iv);
    g_host.atmo_inscatter_view = (WGPUTextureView)wgpu_ffi_unwrap_handle(sv);
    g_host.atmo_luts_ready = (g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view) ? 1u : 0u;
    if (g_host.atmo_fog_bg) { g_api.wgpuBindGroupRelease(g_host.atmo_fog_bg); g_host.atmo_fog_bg = NULL; }
    if (g_host.device && g_host.atmo_fog_bgl && g_host.atmo_fog_cb0 && g_host.atmo_fog_cb1 && g_host.clamp_sampler && g_host.nearest_sampler && g_host.gbuf_depth_view && g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view && g_host.default_white_view) {
        WGPUBindGroupEntry ae[12]; for (uint32_t i = 0; i < 12u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; ae[i] = init; }
        ae[0].binding = 0; ae[0].buffer = g_host.atmo_fog_cb0; ae[0].size = 16u;
        ae[1].binding = 1; ae[1].buffer = g_host.atmo_fog_cb1; ae[1].size = 110u * 16u;
        ae[2].binding = 16; ae[2].sampler = g_host.nearest_sampler;
        for (uint32_t i = 0; i < 4u; i++) { ae[3u + i].binding = 17u + i; ae[3u + i].sampler = g_host.clamp_sampler; }
        ae[7].binding = 32; ae[7].textureView = g_host.gbuf_depth_view;
        ae[8].binding = 33; ae[8].textureView = g_host.atmo_trans_view;
        ae[9].binding = 34; ae[9].textureView = g_host.atmo_irrad_view;
        ae[10].binding = 35; ae[10].textureView = g_host.atmo_inscatter_view;
        ae[11].binding = 36; ae[11].textureView = g_host.default_white_view;
        WGPUBindGroupDescriptor abgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; abgd.layout = g_host.atmo_fog_bgl; abgd.entryCount = 12; abgd.entries = ae;
        g_host.atmo_fog_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &abgd);
    }
    return 0;
}
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmospherePrecomputeVS */
int32_t ark_wgpu_get_atmo_pre_handles(uint8_t *out, size_t len) {
    if (!out || len < 64u) return -1;
    uint64_t h[8] = {
        wgpu_ffi_wrap_existing(g_host.clamp_sampler, 4u), wgpu_ffi_wrap_existing(ark_eye_vs_bg(0), 8u),
        wgpu_ffi_wrap_existing(g_eye.vs_bgl, 6u), wgpu_ffi_wrap_existing(g_eye.vs_vbo, 1u),
        wgpu_ffi_wrap_existing(g_eye.lut_vs_shader, 5u), wgpu_ffi_wrap_existing(g_eye.lut_vs_bgl, 6u),
        wgpu_ffi_wrap_existing(g_eye.lut_vs_bg, 8u), wgpu_ffi_wrap_existing(g_eye.lut_vbo, 1u)
    };
    memcpy(out, h, sizeof(h)); return 0;
}
/* @derived TDeferredLightPS, TDynamicSkyLightDiffusePS, TAtmosphericFogPS, FPostProcessTonemapPS0 */
int32_t ark_wgpu_get_env_cb_handles(uint8_t *out, size_t len) {
    if (!out || len < 128u) return -1;
    uint64_t fl = ((g_host.shadow_proj_pipeline && g_host.shadow_proj_bg[0]) ? 1u : 0u) | (g_bloom.dirt_view ? 2u : 0u);
    uint64_t h[16] = {
        wgpu_ffi_wrap_existing(g_host.bloom_setup_cb0, 1u), wgpu_ffi_wrap_existing(g_host.downsample_cb0[0], 1u),
        wgpu_ffi_wrap_existing(g_host.downsample_cb0[1], 1u), wgpu_ffi_wrap_existing(g_host.downsample_cb0[2], 1u),
        wgpu_ffi_wrap_existing(g_host.downsample_cb0[3], 1u), wgpu_ffi_wrap_existing(g_host.fxaa_cb0, 1u),
        wgpu_ffi_wrap_existing(g_host.def_light_cb0, 1u), wgpu_ffi_wrap_existing(g_host.def_light_cb1, 1u),
        wgpu_ffi_wrap_existing(g_host.skylight_cb0, 1u), wgpu_ffi_wrap_existing(g_host.skylight_cb1, 1u),
        wgpu_ffi_wrap_existing(g_host.atmo_fog_cb0, 1u), wgpu_ffi_wrap_existing(g_host.atmo_fog_cb1, 1u),
        wgpu_ffi_wrap_existing(g_host.tonemap_cb0, 1u), wgpu_ffi_wrap_existing(g_host.tonemap_cb1, 1u), fl, 0u
    };
    memcpy(out, h, sizeof(h)); return 0;
}
static float g_env_trace[48];
/* @derived TDeferredLightPS, TDynamicSkyLightDiffusePS, TAtmosphericFogPS, FPostProcessTonemapPS0 */
int32_t ark_wgpu_set_env_trace(const uint8_t *vals, size_t len) {
    if (!vals || len < sizeof(g_env_trace)) return -1;
    memcpy(g_env_trace, vals, sizeof(g_env_trace)); return 0;
}
/* @derived FLandscapeVertexFactory / FLocalVertexFactory (ShooterGame.pdb) */
int32_t ark_wgpu_set_slot_dxbc_vbo(uint32_t slot, uint64_t vbo) {
    if (slot >= MAX_MESH_SLOTS) return -1;
    g_host.meshes[slot].dxbc_vbo = (WGPUBuffer)wgpu_ffi_unwrap_handle(vbo); return 0;
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap */
int32_t ark_wgpu_set_land_pass(uint64_t pipe, uint64_t pbg, uint64_t vbg, uint32_t cb4_ok, const uint8_t *tr, size_t tr_len) {
    g_land_pass.pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(pipe);
    g_land_pass.ps_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(pbg);
    g_land_pass.vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(vbg);
    g_land_pass.cb4_loaded = cb4_ok;
    if (tr && tr_len >= 16u) memcpy(g_land_pass.cb4_trace, tr, 16u);
    return 0;
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
int32_t ark_wgpu_set_shadow_pass(const uint8_t *pkt, size_t len) {
    if (!pkt || len < 16u * 8u) return -1;
    uint64_t h[16]; memcpy(h, pkt, sizeof(h));
    g_sh_pass.ism_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[0]);
    g_sh_pass.land_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[1]);
    g_sh_pass.msk_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[2]);
    g_sh_pass.res_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[3]);
    g_sh_pass.res_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[4]);
    g_sh_pass.msk_cb_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[5]);
    for (uint32_t i = 0; i < 3u; i++) {
        g_sh_pass.ism_bg[i] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[6u + i]);
        g_sh_pass.land_bg[i] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[9u + i]);
        g_sh_pass.msk_vs_bg[i] = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[12u + i]);
    }
    return 0;
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
int32_t ark_wgpu_set_world_pass(const uint8_t *pkt, size_t len) {
    if (!pkt || len < 28u * 8u) return -1;
    uint64_t h[28]; memcpy(h, pkt, sizeof(h));
    g_world_dx.ism_vs_mod = (WGPUShaderModule)wgpu_ffi_unwrap_handle(h[0]);
    g_world_dx.ism_vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[1]);
    g_world_dx.opq_ps_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[2]);
    g_world_dx.msk_ps_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[3]);
    g_world_dx.fx_vs_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[4]);
    g_world_dx.fx_ps_bgl = (WGPUBindGroupLayout)wgpu_ffi_unwrap_handle(h[5]);
    g_world_dx.opq_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[6]);
    g_world_dx.msk_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[7]);
    g_world_dx.fx_beam_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[8]);
    g_world_dx.fx_flame_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[9]);
    g_world_dx.fx_translucent_pipeline = (WGPURenderPipeline)wgpu_ffi_unwrap_handle(h[10]);
    g_world_dx.vs_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[11]);
    g_world_dx.vs_cb0_preview = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[12]);
    g_world_dx.vs_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[13]);
    g_world_dx.vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[14]);
    g_world_dx.vs_bg_preview = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[15]);
    g_world_dx.opq_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[16]);
    g_world_dx.opq_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[17]);
    g_world_dx.opq_cb1_preview = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[18]);
    g_world_dx.opq_cb2 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[19]);
    g_world_dx.msk_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[20]);
    g_world_dx.msk_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[21]);
    g_world_dx.msk_cb2 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[22]);
    g_world_dx.fx_vs_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[23]);
    g_world_dx.fx_vs_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[24]);
    g_world_dx.fx_vs_bg = (WGPUBindGroup)wgpu_ffi_unwrap_handle(h[25]);
    g_world_dx.fx_ps_cb0 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[26]);
    g_world_dx.fx_ps_cb1 = (WGPUBuffer)wgpu_ffi_unwrap_handle(h[27]);
    return 0;
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_world_dxbc_rebuild_slot_bg(MeshSlot *ms) {
    if (!g_host.device || !ms || !g_host.linear_sampler) return;
    if (ms->dxbc_bg) { g_api.wgpuBindGroupRelease(ms->dxbc_bg); ms->dxbc_bg = NULL; }
    ms->dxbc_bg_kind = 0u;
    int is_fx = (ms->slot_kind == SLOT_KIND_BEAM || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT);
    int is_masked = (!is_fx && ms->slot_kind == SLOT_KIND_WORLD && ms->mat_data.flags[2] > 0.0f);
    int is_preview = (ms->slot_kind == SLOT_KIND_PREVIEW);
    WGPUTextureView dv = ms->diff_srgb_view ? ms->diff_srgb_view : (ms->diff_view ? ms->diff_view : g_host.default_white_view);
    WGPUTextureView nv = (ms->mat_data.flags[1] > 0.5f && ms->norm_view) ? ms->norm_view : g_host.default_norm_view;
    if (!dv || !nv) return;
    if (!ms->dxbc_cb3) {
        WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT; bd.size = 5u * 16u; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        ms->dxbc_cb3 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    }
    if (!ms->dxbc_cb3) return;
    if (is_fx) {
        if (!g_world_dx.fx_ps_bgl || !g_world_dx.fx_ps_cb0 || !g_world_dx.fx_ps_cb1) return;
        float cb2[4] = { 0,0,0,0 };
        if (ms->mat_data.flags[0] < 0.5f) { float eb = ms->mat_data.tuning[2] * ms->mat_data.flags[3] * ms->mat_data.flags[3]; cb2[0] = ms->mat_data.emissive_col[0] * eb; cb2[1] = ms->mat_data.emissive_col[1] * eb; cb2[2] = ms->mat_data.emissive_col[2] * eb; }
        g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_cb3, 0, cb2, 16u);
        WGPUTextureView blk = g_host.default_black_view ? g_host.default_black_view : g_host.default_white_view;
        WGPUBindGroupEntry e[7]; for (uint32_t i = 0; i < 7u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0u; e[0].buffer = g_world_dx.fx_ps_cb0; e[0].size = 51u * 16u; e[1].binding = 1u; e[1].buffer = g_world_dx.fx_ps_cb1; e[1].size = 10u * 16u; e[2].binding = 2u; e[2].buffer = ms->dxbc_cb3; e[2].size = 16u;
        e[3].binding = 16u; e[3].sampler = g_host.linear_sampler; e[4].binding = 17u; e[4].sampler = g_host.linear_sampler;
        e[5].binding = 32u; e[5].textureView = (ms->mat_data.flags[0] > 0.5f) ? dv : blk; e[6].binding = 33u; e[6].textureView = blk;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_world_dx.fx_ps_bgl; bgd.entryCount = 7u; bgd.entries = e;
        ms->dxbc_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd); ms->dxbc_bg_kind = 3u; return;
    }
    float rough = ms->mat_data.flags[3] < 0.04f ? 0.04f : (ms->mat_data.flags[3] > 1.0f ? 1.0f : ms->mat_data.flags[3]);
    float spec = ms->mat_data.tuning[0] < 0.0f ? 0.0f : (ms->mat_data.tuning[0] > 1.0f ? 1.0f : ms->mat_data.tuning[0]);
    if (is_masked) {
        if (!g_world_dx.msk_ps_bgl || !g_world_dx.msk_cb0 || !g_world_dx.msk_cb1 || !g_world_dx.msk_cb2) return;
        float cb3[16] = { 0,0,0,0, 1,1,0,0, spec,rough,0,0, 0,1,1,0 }; g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_cb3, 0, cb3, sizeof(cb3));
        WGPUBindGroupEntry e[8]; for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0u; e[0].buffer = g_world_dx.msk_cb0; e[0].size = 11u * 16u; e[1].binding = 1u; e[1].buffer = g_world_dx.msk_cb1; e[1].size = 130u * 16u; e[2].binding = 2u; e[2].buffer = g_world_dx.msk_cb2; e[2].size = 12u * 16u; e[3].binding = 3u; e[3].buffer = ms->dxbc_cb3; e[3].size = 4u * 16u;
        e[4].binding = 16u; e[4].sampler = g_host.linear_sampler; e[5].binding = 17u; e[5].sampler = g_host.linear_sampler; e[6].binding = 32u; e[6].textureView = nv; e[7].binding = 33u; e[7].textureView = dv;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_world_dx.msk_ps_bgl; bgd.entryCount = 8u; bgd.entries = e;
        ms->dxbc_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd); ms->dxbc_bg_kind = 2u;
    } else {
        WGPUBuffer cb1_use = (is_preview && g_world_dx.opq_cb1_preview) ? g_world_dx.opq_cb1_preview : g_world_dx.opq_cb1;
        if (!g_world_dx.opq_ps_bgl || !g_world_dx.opq_cb0 || !cb1_use || !g_world_dx.opq_cb2) return;
        float cb3[20] = { 0 };
        if (ms->mat_data.tuning[2] > 0.001f) { float eb = ms->mat_data.tuning[2]; cb3[0] = ms->mat_data.emissive_col[0] * eb; cb3[1] = ms->mat_data.emissive_col[1] * eb; cb3[2] = ms->mat_data.emissive_col[2] * eb; }
        cb3[4] = cb3[5] = 1.0f; cb3[10] = cb3[11] = spec; cb3[12] = 1.0f; cb3[13] = cb3[14] = rough; cb3[16] = cb3[17] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_cb3, 0, cb3, sizeof(cb3));
        WGPUBindGroupEntry e[10]; for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0u; e[0].buffer = g_world_dx.opq_cb0; e[0].size = 10u * 16u; e[1].binding = 1u; e[1].buffer = cb1_use; e[1].size = 55u * 16u; e[2].binding = 2u; e[2].buffer = g_world_dx.opq_cb2; e[2].size = 12u * 16u; e[3].binding = 3u; e[3].buffer = ms->dxbc_cb3; e[3].size = 5u * 16u;
        for (uint32_t i = 0; i < 3u; i++) { e[4u + i].binding = 16u + i; e[4u + i].sampler = g_host.linear_sampler; }
        e[7].binding = 32u; e[7].textureView = nv; e[8].binding = 33u; e[8].textureView = dv; e[9].binding = 34u; e[9].textureView = g_host.default_white_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_world_dx.opq_ps_bgl; bgd.entryCount = 10u; bgd.entries = e;
        ms->dxbc_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd); ms->dxbc_bg_kind = 1u;
    }
}
/* @derived Engine/Content/EngineMaterials/DefaultParticle.uasset */
static void ark_world_dxbc_rebuild_fx_vs_bg(MeshSlot *ms) {
    if (!g_host.device || !ms || !g_world_dx.fx_vs_bgl || !g_world_dx.fx_vs_cb0 || !g_world_dx.fx_vs_cb1) return;
    if (!ms->fx_vs_cb2) { WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT; bd.size = 15u * 16u; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst; ms->fx_vs_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd); }
    if (!ms->fx_vs_cb2) return;
    float f2[60] = { 0 };
    if (ms->has_inst0) { const float *m = ms->inst0; f2[0]=m[0]; f2[1]=m[4]; f2[2]=m[8]; f2[4]=m[1]; f2[5]=m[5]; f2[6]=m[9]; f2[8]=m[2]; f2[9]=m[6]; f2[10]=m[10]; f2[12]=m[3]; f2[13]=m[7]; f2[14]=m[11]; f2[15]=1.0f; }
    else { f2[0] = f2[5] = f2[10] = f2[15] = 1.0f; }
    f2[39] = f2[56] = f2[57] = f2[58] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->fx_vs_cb2, 0, f2, sizeof(f2));
    if (!ms->fx_vs_bg) {
        WGPUBindGroupEntry e[3] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        e[0].binding = 0u; e[0].buffer = g_world_dx.fx_vs_cb0; e[0].size = 13u * 16u; e[1].binding = 1u; e[1].buffer = g_world_dx.fx_vs_cb1; e[1].size = 51u * 16u; e[2].binding = 2u; e[2].buffer = ms->fx_vs_cb2; e[2].size = 15u * 16u;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_world_dx.fx_vs_bgl; bgd.entryCount = 3u; bgd.entries = e;
        ms->fx_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    }
    ms->fx_vs_dirty = 0u;
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static int ark_world_dxbc_encode_world(WGPUCommandEncoder enc, const uint8_t *cam_vis, FrameStats *fstats) {
    int has_vm = 0, has_masked = 0;
    if (!g_world_dx.opq_pipeline || !g_world_dx.msk_pipeline || !g_world_dx.vs_bg || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return 0;
    WGPURenderPassColorAttachment ca[6]; for (uint32_t i = 0; i < 6u; i++) { WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init; ca[i].loadOp = WGPULoadOp_Load; ca[i].storeOp = WGPUStoreOp_Store; }
    ca[0].view = g_host.gbuf_dir_view; ca[1].view = g_host.gbuf_nrm_view; ca[2].view = g_host.gbuf_msk_view; ca[3].view = g_host.gbuf_alb_view; ca[4].view = g_ssr.rough_view; ca[5].view = g_host.gbuf_e_view;
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT; da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Load; da.depthStoreOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_world_dx.opq_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_world_dx.vs_bg, 0u, NULL);
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i]; if (!ms->active || !ms->dxbc_vbo || !ms->ibo || !ms->index_count) continue;
        if (ms->slot_kind == SLOT_KIND_VIEWMODEL || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT) { has_vm = 1; continue; }
        if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_WORLD) continue;
        if (ms->mat_data.flags[2] > 0.0f) { has_masked = 1; continue; }
        if (!ms->dxbc_bg || ms->dxbc_bg_kind != 1u) ark_world_dxbc_rebuild_slot_bg(ms);
        if (!ms->dxbc_bg) continue;
        uint32_t ic = ms->inst_buf ? ms->instance_count : 1u;
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1u, ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, ic, 0u, 0, 0u);
        fstats->main_draw_calls++; fstats->drawn_instances += ic; fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * ic;
    }
    if (has_masked) {
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_world_dx.msk_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_world_dx.vs_bg, 0u, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i]; if (!cam_vis[i] || !ms->active || !ms->dxbc_vbo || !ms->ibo || !ms->index_count || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
            if (!ms->dxbc_bg || ms->dxbc_bg_kind != 2u) ark_world_dxbc_rebuild_slot_bg(ms);
            if (!ms->dxbc_bg) continue;
            uint32_t ic = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1u, ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, ic, 0u, 0, 0u);
            fstats->main_draw_calls++; fstats->drawn_instances += ic; fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * ic;
        }
    }
    g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p); return has_vm;
}
/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_world_dxbc_encode_kind(WGPUCommandEncoder enc, uint8_t want_kind, int clr, int use_pvp, WGPUTextureView dview, float vx, float vy, float vw, float vh, FrameStats *fstats) {
    WGPUBindGroup vbg = (use_pvp && g_world_dx.vs_bg_preview) ? g_world_dx.vs_bg_preview : g_world_dx.vs_bg;
    if (!g_world_dx.opq_pipeline || !vbg || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !dview) return;
    WGPURenderPassColorAttachment ca[6]; for (uint32_t i = 0; i < 6u; i++) { WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init; ca[i].loadOp = clr ? WGPULoadOp_Clear : WGPULoadOp_Load; ca[i].storeOp = WGPUStoreOp_Store; }
    ca[0].view = g_host.gbuf_dir_view; ca[0].clearValue = (WGPUColor){ 0,0,0,1 }; ca[1].view = g_host.gbuf_nrm_view; ca[1].clearValue = (WGPUColor){ 0.5,1,0.5,1 };
    ca[2].view = g_host.gbuf_msk_view; ca[2].clearValue = (WGPUColor){ 0,0,0,0 }; ca[3].view = g_host.gbuf_alb_view; ca[3].clearValue = (WGPUColor){ 0,0,0,1 };
    ca[4].view = g_ssr.rough_view; ca[4].clearValue = (WGPUColor){ 1,0,0,1 }; ca[5].view = g_host.gbuf_e_view; ca[5].clearValue = (WGPUColor){ 1,1,1,1 };
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT; da.view = dview; da.depthLoadOp = WGPULoadOp_Clear; da.depthStoreOp = WGPUStoreOp_Store; da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    if (vw > 0.0f && vh > 0.0f) { g_api.wgpuRenderPassEncoderSetViewport(p, vx, vy, vw, vh, 0.0f, 1.0f); g_api.wgpuRenderPassEncoderSetScissorRect(p, (uint32_t)vx, (uint32_t)vy, (uint32_t)vw, (uint32_t)vh); }
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_world_dx.opq_pipeline); g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, vbg, 0u, NULL);
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i]; if (!ms->active || ms->slot_kind != want_kind || !ms->dxbc_vbo || !ms->ibo || !ms->index_count) continue;
        if (!ms->dxbc_bg || ms->dxbc_bg_kind != 1u) ark_world_dxbc_rebuild_slot_bg(ms);
        if (!ms->dxbc_bg) continue;
        uint32_t ic = ms->inst_buf ? ms->instance_count : 1u;
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL); g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1u, ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, ic, 0u, 0, 0u);
        fstats->main_draw_calls++; fstats->drawn_instances += ic; fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * ic;
    }
    g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
}
/* @derived Engine/Content/EngineMaterials/DefaultParticle.uasset */
static void ark_world_dxbc_encode_fx(WGPUCommandEncoder enc, const uint8_t *cam_vis, int is_vm, FrameStats *fstats) {
    if (!g_world_dx.fx_beam_pipeline || !g_world_dx.fx_vs_bg || !g_host.gbuf_dir_view) return;
    WGPUTextureView dview = is_vm ? (g_host.vm_depth_view ? g_host.vm_depth_view : g_host.depth_view) : g_host.depth_view;
    if (!dview) return;
    int any = 0;
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i]; if (!ms->active || !ms->dxbc_vbo || !ms->ibo || !ms->index_count) continue;
        if (!is_vm && ms->slot_kind == SLOT_KIND_BEAM && (!cam_vis || cam_vis[i])) { any = 1; break; }
        if (is_vm && (ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW)) { any = 1; break; }
    }
    if (!any) return;
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT; da.view = dview; da.depthLoadOp = WGPULoadOp_Load; da.depthStoreOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1u; rpd.colorAttachments = &ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_world_dx.fx_vs_bg, 0u, NULL);
    for (int sub = 0; sub < (is_vm ? 2 : 1); sub++) {
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i]; if (!ms->active || !ms->dxbc_vbo || !ms->ibo || !ms->index_count) continue;
            if (!is_vm) { if (ms->slot_kind != SLOT_KIND_BEAM || (cam_vis && !cam_vis[i])) continue; }
            else if (ms->slot_kind != ((sub == 0) ? SLOT_KIND_VIEWMODEL_TRANSLUCENT : SLOT_KIND_VIEWMODEL_GLOW)) continue;
            if (!ms->dxbc_bg || ms->dxbc_bg_kind != 3u) ark_world_dxbc_rebuild_slot_bg(ms);
            if (!ms->dxbc_bg) continue;
            if (ms->has_inst0 && (!ms->fx_vs_bg || ms->fx_vs_dirty)) ark_world_dxbc_rebuild_fx_vs_bg(ms);
            WGPURenderPipeline pipe = g_world_dx.fx_beam_pipeline;
            if (ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT && g_world_dx.fx_translucent_pipeline) pipe = g_world_dx.fx_translucent_pipeline;
            else if (ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW && ms->mat_data.flags[0] > 0.5f && ms->mat_data.emissive_col[3] > 0.5f && g_world_dx.fx_flame_pipeline) pipe = g_world_dx.fx_flame_pipeline;
            g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, (ms->has_inst0 && ms->fx_vs_bg) ? ms->fx_vs_bg : g_world_dx.fx_vs_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE); g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, 1u, 0u, 0, 0u);
            fstats->main_draw_calls++; fstats->drawn_instances++; fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL);
        }
    }
    g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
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

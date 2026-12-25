/* Real cooked UE 4.5 Deferred Point Light (`TDeferredLightPSfalsetruefalsefalsefalse`,
 * 10012B DXBC, 335 SM5 ops, 0 skipped ops) transpiled directly from
 * `Engine/GlobalShaderCache-PCD3D_SM5.bin` via `dxbc_wgsl.c`.
 * Renders dynamic radial point lights (lit Campfires, held Torches, Tek lights from FrameData
 * `fire_lights[0..3]`) additively onto HDR `gbuf_dir_view` using the exact same 5-MRT G-buffer
 * + per-pixel Roughness/SSS `t3` (`g_ssr.rough_view`). Zero draws when `fire_light_count == 0`.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
#ifndef OPENARK_WGPU_POINT_LIGHT_H
#define OPENARK_WGPU_POINT_LIGHT_H

#define ARK_PT_MAX_LIGHTS 4u

static struct {
    WGPUShaderModule shader;
    WGPUBindGroupLayout bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline pipeline;
    WGPUBuffer cb0;
    WGPUBuffer cb1[ARK_PT_MAX_LIGHTS];
    WGPUBindGroup bg[ARK_PT_MAX_LIGHTS];
    uint32_t count;
} g_pt;

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
static void ark_pt_release_bgs(void) {
    for (uint32_t i = 0; i < ARK_PT_MAX_LIGHTS; i++) {
        if (g_pt.bg[i]) { g_api.wgpuBindGroupRelease(g_pt.bg[i]); g_pt.bg[i] = NULL; }
    }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
static void ark_pt_release(void) {
    ark_pt_release_bgs();
    for (uint32_t i = 0; i < ARK_PT_MAX_LIGHTS; i++) {
        if (g_pt.cb1[i]) g_api.wgpuBufferRelease(g_pt.cb1[i]);
    }
    if (g_pt.cb0) g_api.wgpuBufferRelease(g_pt.cb0);
    if (g_pt.pipeline) g_api.wgpuRenderPipelineRelease(g_pt.pipeline);
    if (g_pt.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_pt.pipe_layout);
    if (g_pt.bgl) g_api.wgpuBindGroupLayoutRelease(g_pt.bgl);
    if (g_pt.shader) g_api.wgpuShaderModuleRelease(g_pt.shader);
    memset(&g_pt, 0, sizeof(g_pt));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
static void ark_pt_rebuild_bg(void) {
    ark_pt_release_bgs();
    if (!g_host.device || !g_pt.bgl || !g_pt.cb0 || !g_host.gbuf_nrm_view || !g_host.gbuf_depth_view) return;
    WGPUTextureView rgh = g_ssr.rough_view ? g_ssr.rough_view : g_host.default_white_view;
    WGPUTextureView tv[9] = {
        g_host.gbuf_nrm_view, g_host.gbuf_msk_view, g_host.gbuf_alb_view,
        rgh, g_host.default_white_view, g_host.gbuf_depth_view,
        g_host.default_white_view, g_host.default_white_view, g_host.default_white_view
    };
    for (uint32_t li = 0; li < ARK_PT_MAX_LIGHTS; li++) {
        if (!g_pt.cb1[li]) continue;
        WGPUBindGroupEntry e[20];
        for (uint32_t i = 0; i < 20u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0; e[0].buffer = g_pt.cb0;     e[0].size = 48u * 16u;
        e[1].binding = 1; e[1].buffer = g_pt.cb1[li]; e[1].size = 6u * 16u;
        for (uint32_t i = 0; i < 9u; i++) {
            e[2u + i].binding = 16u + i;
            e[2u + i].sampler = (i == 5u) ? g_host.nearest_sampler : g_host.clamp_sampler;
            e[11u + i].binding = 32u + i;
            e[11u + i].textureView = tv[i];
        }
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        bgd.layout = g_pt.bgl; bgd.entryCount = 20; bgd.entries = e;
        g_pt.bg[li] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
static void ark_pt_init(void) {
    if (!g_host.device || g_pt.pipeline) return;
    char root[512], path[640], err[256];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);
    uint8_t *dx = NULL; size_t dx_len = 0;
    if (ark_dxbc_find_in_global_cache(path, "TDeferredLightPSfalsetruefalsefalsefalse", &dx, &dx_len) != 0 || !dx) return;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_pt_dxbc"; bm.preserve_cb_layout = 1;
    char *ps_wgsl = NULL; ArkDxbcInfo info; memset(&info, 0, sizeof(info));
    int rc = ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps_wgsl, &info, err, sizeof(err));
    free(dx);
    if (rc != 0 || !ps_wgsl) { free(ps_wgsl); return; }

    if (!g_eye.dl_vs_shader || !g_eye.dl_vs_bgl) { free(ps_wgsl); return; }
    WGPUShaderSourceWGSL wgsl = WGPU_SHADER_SOURCE_WGSL_INIT; wgsl.code = sv(ps_wgsl);
    WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &wgsl.chain;
    g_pt.shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
    free(ps_wgsl);
    if (!g_pt.shader) return;

    fprintf(stderr, "[DXBC->WGSL] loaded TDeferredLightPSfalsetruefalsefalsefalse (%uB DXBC, %u SM5 ops)\n",
            (unsigned)dx_len, (unsigned)info.num_instrs);

    WGPUBindGroupLayoutEntry le[20];
    for (uint32_t i = 0; i < 20u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        le[i] = init; le[i].visibility = WGPUShaderStage_Fragment;
    }
    le[0].binding = 0; le[0].buffer.type = WGPUBufferBindingType_Uniform;
    le[1].binding = 1; le[1].buffer.type = WGPUBufferBindingType_Uniform;
    for (uint32_t i = 0; i < 9u; i++) {
        le[2u + i].binding = 16u + i;
        le[2u + i].sampler.type = (i == 5u) ? WGPUSamplerBindingType_NonFiltering : WGPUSamplerBindingType_Filtering;
        le[11u + i].binding = 32u + i;
        le[11u + i].texture.sampleType = (i == 5u) ? WGPUTextureSampleType_UnfilterableFloat : WGPUTextureSampleType_Float;
        le[11u + i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    WGPUBindGroupLayoutDescriptor bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bgld.entryCount = 20; bgld.entries = le;
    g_pt.bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bgld);
    WGPUBindGroupLayout bgls[2] = { g_pt.bgl, g_eye.dl_vs_bgl };
    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pld.bindGroupLayoutCount = 2; pld.bindGroupLayouts = bgls;
    g_pt.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUBufferDescriptor bd0 = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd0.size = 48u * 16u; bd0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_pt.cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd0);
    WGPUBufferDescriptor bd1 = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd1.size = 6u * 16u; bd1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    for (uint32_t li = 0; li < ARK_PT_MAX_LIGHTS; li++) {
        g_pt.cb1[li] = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd1);
    }

    WGPUVertexAttribute dl_va[2] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
    };
    WGPUVertexBufferLayout dl_vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    dl_vbl.arrayStride = 32u; dl_vbl.stepMode = WGPUVertexStepMode_Vertex; dl_vbl.attributeCount = 2u; dl_vbl.attributes = dl_va;
    WGPUBlendState bl = WGPU_BLEND_STATE_INIT;
    bl.color.operation = WGPUBlendOperation_Add; bl.color.srcFactor = WGPUBlendFactor_One; bl.color.dstFactor = WGPUBlendFactor_One;
    bl.alpha.operation = WGPUBlendOperation_Add; bl.alpha.srcFactor = WGPUBlendFactor_Zero; bl.alpha.dstFactor = WGPUBlendFactor_One;
    WGPUColorTargetState ct = WGPU_COLOR_TARGET_STATE_INIT;
    ct.format = WGPUTextureFormat_RGBA16Float; ct.blend = &bl; ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    fs.module = g_pt.shader; fs.entryPoint = sv("fs_pt_dxbc"); fs.targetCount = 1; fs.targets = &ct;
    WGPURenderPipelineDescriptor rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rpd.layout = g_pt.pipe_layout; rpd.vertex.module = g_eye.dl_vs_shader; rpd.vertex.entryPoint = sv("vs_dl_dxbc");
    rpd.vertex.bufferCount = 1u; rpd.vertex.buffers = &dl_vbl;
    rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; rpd.primitive.frontFace = WGPUFrontFace_CCW;
    rpd.primitive.cullMode = WGPUCullMode_None; rpd.multisample.count = 1; rpd.multisample.mask = 0xFFFFFFFFu;
    rpd.fragment = &fs;
    g_pt.pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rpd);
    ark_pt_rebuild_bg();
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
static void ark_pt_update_cb(const float *u_f, const float *inv_vp, float camx, float camy, float camz) {
    g_pt.count = 0u;
    if (!g_pt.cb0 || !u_f || !inv_vp || fabsf(inv_vp[11]) < 1e-9f) return;
    int raw_cnt = (int)(u_f[75] + 0.5f);
    if (raw_cnt <= 0) return;
    if (raw_cnt > (int)ARK_PT_MAX_LIGHTS) raw_cnt = (int)ARK_PT_MAX_LIGHTS;

    float cz = inv_vp[11];
    float cw = -inv_vp[15];
    float inv_cz = 1.0f / cz;
    float w_over_z = cw * inv_cz;
    float cb0[48 * 4]; memset(cb0, 0, sizeof(cb0));
    for (int r = 0; r < 4; r++) {
        cb0[28 * 4 + r] = inv_vp[0 + r];
        cb0[29 * 4 + r] = inv_vp[4 + r];
        cb0[30 * 4 + r] = inv_vp[12 + r] + w_over_z * inv_vp[8 + r];
        cb0[31 * 4 + r] = inv_cz * inv_vp[8 + r];
    }
    cb0[39 * 4 + 2] = cz; cb0[39 * 4 + 3] = cw;
    cb0[40 * 4 + 0] = 0.5f; cb0[40 * 4 + 1] = -0.5f; cb0[40 * 4 + 2] = 0.5f; cb0[40 * 4 + 3] = 0.5f;
    cb0[43 * 4 + 0] = camx; cb0[43 * 4 + 1] = camy; cb0[43 * 4 + 2] = camz; cb0[43 * 4 + 3] = 1.0f;
    cb0[46 * 4 + 3] = 1.0f; cb0[47 * 4 + 3] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_pt.cb0, 0, cb0, sizeof(cb0));

    uint32_t out_n = 0u;
    for (int i = 0; i < raw_cnt; i++) {
        float lx = u_f[76 + i * 4 + 0];
        float ly = u_f[76 + i * 4 + 1];
        float lz = u_f[76 + i * 4 + 2];
        float li = u_f[76 + i * 4 + 3];
        float mag = fabsf(li);
        if (mag < 0.01f || !g_pt.cb1[out_n]) continue;
        float rad = (li < 0.0f) ? 14.0f : 9.0f;
        float lr = (li < 0.0f) ? (0.15f * mag) : (1.0f * mag);
        float lg = (li < 0.0f) ? (0.85f * mag) : (0.52f * mag);
        float lb = (li < 0.0f) ? (1.00f * mag) : (0.16f * mag);
        float cb1[6 * 4]; memset(cb1, 0, sizeof(cb1));
        cb1[0 * 4 + 0] = lx; cb1[0 * 4 + 1] = ly; cb1[0 * 4 + 2] = lz; cb1[0 * 4 + 3] = 1.0f / rad;
        cb1[1 * 4 + 0] = lr; cb1[1 * 4 + 1] = lg; cb1[1 * 4 + 2] = lb; cb1[1 * 4 + 3] = 2.0f;
        cb1[3 * 4 + 0] = -2.0f; cb1[3 * 4 + 1] = 1.0f; cb1[3 * 4 + 2] = 0.15f;
        cb1[4 * 4 + 0] = 0.04f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_pt.cb1[out_n], 0, cb1, sizeof(cb1));
        out_n++;
    }
    g_pt.count = out_n;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPSfalsetruefalsefalsefalse */
static uint32_t ark_pt_encode(WGPUCommandEncoder enc) {
    if (g_pt.count == 0u || !g_pt.pipeline || !g_host.gbuf_dir_view) return 0u;
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
    WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(rp, g_pt.pipeline);
    if (g_eye.dl_vs_bg) g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1, g_eye.dl_vs_bg, 0, NULL);
    if (g_eye.vs_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    uint32_t draws = 0u;
    for (uint32_t i = 0; i < g_pt.count; i++) {
        if (!g_pt.bg[i]) continue;
        g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0, g_pt.bg[i], 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(rp, 3, 1, 0, 0);
        draws++;
    }
    g_api.wgpuRenderPassEncoderEnd(rp);
    g_api.wgpuRenderPassEncoderRelease(rp);
    return draws;
}

#endif /* OPENARK_WGPU_POINT_LIGHT_H */

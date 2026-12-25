/* UE 4.5 Post-Process Lens Flares — 30th & 31st live transpiled DXBC shaders, included by wgpu_bloom.h.
 * @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0)
 * @derived ShooterGame.exe FPostProcessSettings::FPostProcessSettings (LensFlareTints[0..7])
 * @derived Maps/TheIslandSubMaps/TheIsland.umap [1888] Default__Global_PostProcess_Blueprint_C (LensFlareIntensity=0.5)
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessLensFlareBasePS (2 SM5 ops) & FPostProcessLensFlaresPS (14 SM5 ops) */
#ifndef OPENARK_WGPU_LENSFLARE_H
#define OPENARK_WGPU_LENSFLARE_H

#define ARK_LF_GHOSTS 8u

typedef struct {
    WGPUTexture out_tex;
    WGPUTextureView out_view;
    WGPUBindGroupLayout base_bgl, flare_bgl;
    WGPURenderPipeline base_pipe, flare_pipe;
    WGPUBuffer flare_cb[ARK_LF_GHOSTS];
    WGPUBuffer ghost_vbo;
    WGPUBindGroup base_bg, flare_bg[ARK_LF_GHOSTS];
    int init_attempted;
} ArkLensFlare;
static ArkLensFlare g_lf;

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessVS, FPostProcessLensFlareBasePS, FPostProcessLensFlaresPS */
static WGPURenderPipeline ark_lf_build_pipe(const char *shader_name, const char *entry,
                                            WGPUBindGroupLayout bgl, int additive) {
    char root[1024], path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return NULL;
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);
    uint8_t *dx = NULL; size_t dx_len = 0;
    if (ark_dxbc_find_in_global_cache(path, shader_name, &dx, &dx_len) != 0) return NULL;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = entry; bm.preserve_cb_layout = 1;
    char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
    int rc = ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err));
    free(dx);
    if (rc != 0 || !ps) {
        fprintf(stderr, "[DXBC->WGSL] %s transpile failed: %s\n", shader_name, err);
        return NULL;
    }
    WGPUShaderSourceWGSL src = WGPU_SHADER_SOURCE_WGSL_INIT; src.code = sv(ps);
    WGPUShaderModuleDescriptor md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; md.nextInChain = &src.chain;
    WGPUShaderModule mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &md);
    free(ps);
    if (!mod) return NULL;
    WGPUShaderModule pp_vs = ark_eye_pp_vs_shader();
    WGPUBindGroupLayout vs_bgl = ark_eye_vs_bgl();
    if (!pp_vs || !vs_bgl) { g_api.wgpuShaderModuleRelease(mod); return NULL; }
    WGPUBindGroupLayout bgls[2] = { bgl, vs_bgl };
    WGPUPipelineLayoutDescriptor pl = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pl.bindGroupLayoutCount = 2u; pl.bindGroupLayouts = bgls;
    WGPUPipelineLayout layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pl);
    WGPUVertexAttribute va[2] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
    };
    WGPUVertexBufferLayout vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    vbl.arrayStride = 32u; vbl.stepMode = WGPUVertexStepMode_Vertex; vbl.attributeCount = 2u; vbl.attributes = va;
    WGPUBlendState blend = WGPU_BLEND_STATE_INIT;
    blend.color.operation = WGPUBlendOperation_Add;
    blend.color.srcFactor = WGPUBlendFactor_One;
    blend.color.dstFactor = WGPUBlendFactor_One;
    blend.alpha.operation = WGPUBlendOperation_Add;
    blend.alpha.srcFactor = WGPUBlendFactor_Zero;
    blend.alpha.dstFactor = WGPUBlendFactor_One;
    WGPUColorTargetState ct = WGPU_COLOR_TARGET_STATE_INIT;
    ct.format = WGPUTextureFormat_RGBA16Float;
    ct.writeMask = WGPUColorWriteMask_All;
    if (additive) ct.blend = &blend;
    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    fs.module = mod; fs.entryPoint = sv(entry); fs.targetCount = 1; fs.targets = &ct;
    WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rp.layout = layout;
    rp.vertex.module = pp_vs;
    rp.vertex.entryPoint = sv("vs_pp_dxbc");
    rp.vertex.bufferCount = 1u;
    rp.vertex.buffers = &vbl;
    rp.primitive.topology = WGPUPrimitiveTopology_TriangleList; rp.primitive.cullMode = WGPUCullMode_None;
    rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
    WGPURenderPipeline pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
    g_api.wgpuPipelineLayoutRelease(layout);
    g_api.wgpuShaderModuleRelease(mod);
    if (pipe) {
        fprintf(stderr, "[DXBC->WGSL] loaded %s (%uB DXBC, %u SM5 ops)\n",
                shader_name, (unsigned)dx_len, (unsigned)info.num_instrs);
    }
    return pipe;
}

/* @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0) */
static void ark_lf_init_pipelines(void) {
    if (g_lf.init_attempted || !g_host.device) return;
    g_lf.init_attempted = 1;
    /* Base pass layout: s0 (16), t0 (32) */
    WGPUBindGroupLayoutEntry be[2];
    for (uint32_t i = 0; i < 2u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        be[i] = init; be[i].visibility = WGPUShaderStage_Fragment;
    }
    be[0].binding = 16u; be[0].sampler.type = WGPUSamplerBindingType_Filtering;
    be[1].binding = 32u; be[1].texture.sampleType = WGPUTextureSampleType_Float;
    be[1].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor bld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bld.entryCount = 2u; bld.entries = be;
    g_lf.base_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bld);

    /* Flare ghost pass layout: cb0 (0, FS), s0 (16, FS), t0 (32, FS) */
    WGPUBindGroupLayoutEntry fe[3];
    for (uint32_t i = 0; i < 3u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        fe[i] = init; fe[i].visibility = WGPUShaderStage_Fragment;
    }
    fe[0].binding = 0u; fe[0].buffer.type = WGPUBufferBindingType_Uniform;
    fe[1].binding = 16u; fe[1].sampler.type = WGPUSamplerBindingType_Filtering;
    fe[2].binding = 32u; fe[2].texture.sampleType = WGPUTextureSampleType_Float;
    fe[2].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor fld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    fld.entryCount = 3u; fld.entries = fe;
    g_lf.flare_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &fld);

    /* Both passes run cooked FPostProcessVS + FPostProcessLensFlareBasePS / FPostProcessLensFlaresPS (zero inline WGSL!) */
    if (g_lf.base_bgl) g_lf.base_pipe = ark_lf_build_pipe("FPostProcessLensFlareBasePS", "fs_lfb", g_lf.base_bgl, 0);
    if (g_lf.flare_bgl) g_lf.flare_pipe = ark_lf_build_pipe("FPostProcessLensFlaresPS", "fs_lf", g_lf.flare_bgl, 1);

    /* Pack 8 scaled ghost DrawRectangle quads into g_lf.ghost_vbo for cooked FPostProcessVS */
    static const float corners[6][2] = {
        { -1.0f, -1.0f }, { 1.0f, -1.0f }, { 1.0f, 1.0f },
        { -1.0f, -1.0f }, { 1.0f,  1.0f }, { -1.0f, 1.0f }
    };
    float gv[ARK_LF_GHOSTS * 6u * 8u];
    for (uint32_t i = 0; i < ARK_LF_GHOSTS; i++) {
        float sc = (0.60f - 0.064f * (float)i) * 7.0f - 3.5f;
        for (uint32_t v = 0; v < 6u; v++) {
            float qx = corners[v][0], qy = corners[v][1];
            float *o = &gv[(i * 6u + v) * 8u];
            o[0] = 0.5f + 0.5f * qx * sc;
            o[1] = 0.5f - 0.5f * qy * sc;
            o[2] = 0.0f; o[3] = 1.0f;
            o[4] = qx * 0.5f + 0.5f;
            o[5] = 0.5f - qy * 0.5f;
            o[6] = 0.0f; o[7] = 0.0f;
        }
    }
    WGPUBufferDescriptor vbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    vbd.size = sizeof(gv); vbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    g_lf.ghost_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
    if (g_lf.ghost_vbo) g_api.wgpuQueueWriteBuffer(g_host.queue, g_lf.ghost_vbo, 0, gv, sizeof(gv));

    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = 19u * 16u;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    for (uint32_t i = 0; i < ARK_LF_GHOSTS; i++) {
        g_lf.flare_cb[i] = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    }
}

/* @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0) + TheIsland.umap [1888] Default__Global_PostProcess_Blueprint_C */
static void ark_lf_write_from_bloom(const float *cooked_bloom) {
    if (!cooked_bloom) return;
    const float lf_intensity = 0.5f; /* TheIsland.umap [1888] Default__Global_PostProcess_Blueprint_C LensFlareIntensity */
    const float thresh_scale = 0.06f; /* LensFlareThreshold=10.0 vs BloomThreshold=1.0 attenuation */
    for (uint32_t i = 0; i < ARK_LF_GHOSTS; i++) {
        if (!g_lf.flare_cb[i]) continue;
        uint32_t stage = (i * 5u) / ARK_LF_GHOSTS;
        const float *row = cooked_bloom + stage * 4u;
        float pos_a = 0.60f - 0.064f * (float)i;
        float cb[19u * 4u]; memset(cb, 0, sizeof(cb));
        cb[0] = pos_a * 7.0f - 3.5f;
        cb[18u * 4u + 0u] = row[1] * lf_intensity * 0.25f * thresh_scale;
        cb[18u * 4u + 1u] = row[2] * lf_intensity * 0.25f * thresh_scale;
        cb[18u * 4u + 2u] = row[3] * lf_intensity * 0.25f * thresh_scale;
        cb[18u * 4u + 3u] = lf_intensity * pos_a;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_lf.flare_cb[i], 0, cb, sizeof(cb));
    }
}

/* @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0) */
static void ark_lf_release_targets(void) {
    if (g_lf.base_bg) { g_api.wgpuBindGroupRelease(g_lf.base_bg); g_lf.base_bg = NULL; }
    for (uint32_t i = 0; i < ARK_LF_GHOSTS; i++) {
        if (g_lf.flare_bg[i]) { g_api.wgpuBindGroupRelease(g_lf.flare_bg[i]); g_lf.flare_bg[i] = NULL; }
    }
    if (g_lf.out_view) { g_api.wgpuTextureViewRelease(g_lf.out_view); g_lf.out_view = NULL; }
    if (g_lf.out_tex) { g_api.wgpuTextureRelease(g_lf.out_tex); g_lf.out_tex = NULL; }
}

/* @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0) */
static void ark_lf_create_targets(uint32_t w, uint32_t h) {
    ark_lf_init_pipelines();
    WGPUTextureDescriptor d = WGPU_TEXTURE_DESCRIPTOR_INIT;
    d.mipLevelCount = 1; d.sampleCount = 1; d.dimension = WGPUTextureDimension_2D;
    d.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    d.format = WGPUTextureFormat_RGBA16Float;
    d.size = (WGPUExtent3D){ w, h, 1 };
    g_lf.out_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &d);
    if (g_lf.out_tex) g_lf.out_view = g_api.wgpuTextureCreateView(g_lf.out_tex, NULL);
}

/* @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0) */
static void ark_lf_create_bind_groups(WGPUTextureView bloom_out, WGPUTextureView flare_src) {
    if (!g_lf.base_bgl || !g_lf.flare_bgl || !g_host.clamp_sampler || !bloom_out || !flare_src) return;
    WGPUBindGroupEntry be[2];
    for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[i] = init; }
    be[0].binding = 16u; be[0].sampler = g_host.clamp_sampler;
    be[1].binding = 32u; be[1].textureView = bloom_out;
    WGPUBindGroupDescriptor bbg = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bbg.layout = g_lf.base_bgl; bbg.entryCount = 2u; bbg.entries = be;
    g_lf.base_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bbg);

    for (uint32_t i = 0; i < ARK_LF_GHOSTS; i++) {
        if (!g_lf.flare_cb[i]) continue;
        WGPUBindGroupEntry fe[3];
        for (uint32_t k = 0; k < 3u; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; fe[k] = init; }
        fe[0].binding = 0u;  fe[0].buffer = g_lf.flare_cb[i]; fe[0].size = 19u * 16u;
        fe[1].binding = 16u; fe[1].sampler = g_host.clamp_sampler;
        fe[2].binding = 32u; fe[2].textureView = flare_src;
        WGPUBindGroupDescriptor fbg = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        fbg.layout = g_lf.flare_bgl; fbg.entryCount = 3u; fbg.entries = fe;
        g_lf.flare_bg[i] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &fbg);
    }
}

/* @derived ShooterGame.exe FRCPassPostProcessLensFlares::Process (rva 0x39af0a0) */
static uint32_t ark_lf_encode(WGPUCommandEncoder enc, WGPUBindGroup eye_bg, WGPUBuffer eye_vbo) {
    if (!g_lf.out_view || !g_lf.base_pipe || !g_lf.base_bg || !g_lf.flare_pipe) return 0u;
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = g_lf.out_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rd.colorAttachmentCount = 1; rd.colorAttachments = &ca;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_lf.base_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_lf.base_bg, 0, NULL);
    if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
    if (eye_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, eye_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_lf.flare_pipe);
    if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
    if (g_lf.ghost_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, g_lf.ghost_vbo, 0, WGPU_WHOLE_SIZE);
    uint32_t draws = 1u;
    for (uint32_t i = 0; i < ARK_LF_GHOSTS; i++) {
        if (!g_lf.flare_bg[i] || !g_lf.ghost_vbo) continue;
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_lf.flare_bg[i], 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(p, 6, 1, i * 6u, 0);
        draws++;
    }
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
    return draws;
}

#endif /* OPENARK_WGPU_LENSFLARE_H */

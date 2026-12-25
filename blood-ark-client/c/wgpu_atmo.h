/* Real cooked UE 4.5 Bruneton Multi-Scattering Atmosphere LUT Precompute (9 live DXBC shaders):
 * - Single-scattering: FAtmosphereTransmittancePS, FAtmosphereIrradiance1PS,
 *                      FAtmosphereInscatter1PS, FAtmosphereCopyInscatter1PS
 * - Multi-scattering (orders 2..4, exact UE 4.5 PrecomputeParams.MaxScatteringOrder=4):
 *                      FAtmosphereInscatterSPS (327 ops), FAtmosphereIrradianceNPS (139 ops),
 *                      FAtmosphereInscatterNPS (361 ops), FAtmosphereCopyIrradiancePS (2 ops),
 *                      FAtmosphereCopyInscatterNPS (15 ops)
 * Extracts & transpiles all 9 shaders from Engine/GlobalShaderCache-PCD3D_SM5.bin, runs full
 * 4-order Bruneton precompute once on GPU, and caches the verbatim RGBA16F LUTs on disk
 * (ALUT0002, keyed by GlobalShaderCache size) for <2ms warm loads.
 * Included by wgpu_shim.c. */
#ifndef OPENARK_WGPU_ATMO_H
#define OPENARK_WGPU_ATMO_H

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmosphereTransmittancePS, FAtmosphereIrradiance1PS,
 *          FAtmosphereInscatter1PS, FAtmosphereCopyInscatter1PS, FAtmosphereInscatterSPS,
 *          FAtmosphereIrradianceNPS, FAtmosphereInscatterNPS, FAtmosphereCopyIrradiancePS, FAtmosphereCopyInscatterNPS */
static int build_atmo_lut_cache_path(char *out, size_t cap, const char *gsc_path, uint64_t *out_gsc_size) {
    FILE *fp = fopen(gsc_path, "rb");
    if (!fp) return -1;
    fseek(fp, 0, SEEK_END);
    long sz = ftell(fp);
    fclose(fp);
    if (sz <= 0) return -1;
    *out_gsc_size = (uint64_t)sz;
#ifdef _WIN32
    const char *base = getenv("LOCALAPPDATA");
    if (!base || !base[0]) base = getenv("TEMP");
    if (!base || !base[0]) return -1;
    char dir[1024];
    snprintf(dir, sizeof(dir), "%s\\OpenARK\\cache", base);
    ark_mkdir_p(dir);
    snprintf(out, cap, "%s\\atmo_luts_v2.bin", dir);
#else
    const char *base = getenv("HOME");
    if (!base || !base[0]) base = "/tmp";
    char dir[1024];
    snprintf(dir, sizeof(dir), "%s/.cache/openark", base);
    ark_mkdir_p(dir);
    snprintf(out, cap, "%s/atmo_luts_v2.bin", dir);
#endif
    return 0;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin Bruneton atmosphere LUT readback */
static int readback_rgba16f_tex(WGPUTexture tex, uint32_t w, uint32_t h, uint32_t d, uint8_t *dst) {
    uint32_t row_bytes = w * 8u;
    uint32_t bpr = align256(row_bytes);
    uint64_t total_rb = (uint64_t)bpr * (uint64_t)h * (uint64_t)d;
    WGPUBufferDescriptor rbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    rbd.size = total_rb;
    rbd.usage = WGPUBufferUsage_CopyDst | WGPUBufferUsage_MapRead;
    WGPUBuffer rb = g_api.wgpuDeviceCreateBuffer(g_host.device, &rbd);
    if (!rb) return -1;
    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
    WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    src.texture = tex; src.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferInfo db = WGPU_TEXEL_COPY_BUFFER_INFO_INIT;
    db.buffer = rb; db.layout.bytesPerRow = bpr; db.layout.rowsPerImage = h;
    WGPUExtent3D ext = { w, h, d };
    g_api.wgpuCommandEncoderCopyTextureToBuffer(enc, &src, &db, &ext);
    WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL);
    g_api.wgpuCommandEncoderRelease(enc);
    g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd);
    g_api.wgpuCommandBufferRelease(cmd);
    MapReq mreq = { -1, 0 };
    WGPUBufferMapCallbackInfo mcb = WGPU_BUFFER_MAP_CALLBACK_INFO_INIT;
    mcb.mode = WGPUCallbackMode_AllowSpontaneous; mcb.callback = on_map; mcb.userdata1 = &mreq;
    g_api.wgpuBufferMapAsync(rb, WGPUMapMode_Read, 0, (size_t)total_rb, mcb);
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    int rc = -2;
    if (mreq.done && mreq.status == 0) {
        const uint8_t *mapped = (const uint8_t *)g_api.wgpuBufferGetConstMappedRange(rb, 0, (size_t)total_rb);
        if (mapped) {
            for (uint32_t z = 0; z < d; z++) {
                for (uint32_t y = 0; y < h; y++) {
                    memcpy(
                        dst + ((size_t)z * (size_t)h + (size_t)y) * (size_t)row_bytes,
                        mapped + ((size_t)z * (size_t)h + (size_t)y) * (size_t)bpr,
                        (size_t)row_bytes
                    );
                }
            }
            rc = 0;
        }
        g_api.wgpuBufferUnmap(rb);
    }
    g_api.wgpuBufferRelease(rb);
    return rc;
}

/* Fills UE 4.5 Bruneton altitude slice constants (dmin, dmax, dminp, dmaxp, r, z) for z in [0..31].
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmosphereInscatter1PS, FAtmosphereInscatterSPS, FAtmosphereInscatterNPS */
static void ark_atmo_fill_slice_cb(float sb[12], uint32_t z, float first_order) {
    float t = (float)z / 31.0f;
    float r = sqrtf(6360.0f * 6360.0f + t * t * (6430.0f * 6430.0f - 6360.0f * 6360.0f));
    if (z == 0u) r += 0.01f; else if (z == 31u) r -= 0.001f;
    float dmin = 6430.0f - r;
    float dmax = sqrtf(r * r - 6360.0f * 6360.0f) + sqrtf(6430.0f * 6430.0f - 6360.0f * 6360.0f);
    float dminp = r - 6360.0f;
    float dmaxp = sqrtf(r * r - 6360.0f * 6360.0f);
    memset(sb, 0, 12u * sizeof(float));
    sb[0] = first_order;
    sb[4] = dmin; sb[5] = dmax; sb[6] = dminp; sb[7] = dmaxp;
    sb[8] = r;
    int32_t zi = (int32_t)z;
    memcpy(&sb[9], &zi, 4u);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmospherePrecomputeVS, FWriteToSliceVS */
static WGPURenderPipeline ark_atmo_make_pipe(
    WGPUBindGroupLayout bgl0, WGPUShaderModule ps_mod, WGPUShaderModule vs2_mod, int is3d,
    uint32_t target_count, int additive_rgb, int preserve_alpha, WGPUPipelineLayout *out_pl
) {
    WGPUBindGroupLayout bgls[2] = { bgl0, is3d ? g_eye.lut_vs_bgl : g_eye.vs_bgl };
    WGPUPipelineLayoutDescriptor pd = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pd.bindGroupLayoutCount = 2u; pd.bindGroupLayouts = bgls;
    WGPUPipelineLayout pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pd);
    *out_pl = pl;
    WGPUBlendState bs = WGPU_BLEND_STATE_INIT;
    bs.color.operation = WGPUBlendOperation_Add;
    bs.color.srcFactor = WGPUBlendFactor_One;
    bs.color.dstFactor = WGPUBlendFactor_One;
    bs.alpha.operation = WGPUBlendOperation_Add;
    bs.alpha.srcFactor = preserve_alpha ? WGPUBlendFactor_Zero : WGPUBlendFactor_One;
    bs.alpha.dstFactor = WGPUBlendFactor_One;
    WGPUColorTargetState cts[2] = { WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT };
    for (uint32_t i = 0; i < target_count && i < 2u; i++) {
        cts[i].format = WGPUTextureFormat_RGBA16Float;
        cts[i].writeMask = WGPUColorWriteMask_All;
        if (additive_rgb) cts[i].blend = &bs;
    }
    WGPUVertexAttribute va[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
    WGPUVertexAttribute iva = { NULL, WGPUVertexFormat_Float32x4, 0u, 2u };
    WGPUVertexBufferLayout vbls[2] = { WGPU_VERTEX_BUFFER_LAYOUT_INIT, WGPU_VERTEX_BUFFER_LAYOUT_INIT };
    vbls[0].arrayStride = 32u; vbls[0].stepMode = WGPUVertexStepMode_Vertex;   vbls[0].attributeCount = 2; vbls[0].attributes = va;
    vbls[1].arrayStride = 16u; vbls[1].stepMode = WGPUVertexStepMode_Instance; vbls[1].attributeCount = 1; vbls[1].attributes = &iva;
    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    fs.module = ps_mod; fs.entryPoint = sv("fs_pre"); fs.targetCount = target_count; fs.targets = cts;
    WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rp.layout = pl;
    rp.vertex.module = is3d ? g_eye.lut_vs_shader : vs2_mod;
    rp.vertex.entryPoint = sv(is3d ? "vs_lut_dxbc" : "vs_atmo_pre2");
    rp.vertex.bufferCount = is3d ? 2u : 1u;
    rp.vertex.buffers = vbls;
    rp.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    rp.primitive.frontFace = WGPUFrontFace_CCW; rp.primitive.cullMode = WGPUCullMode_None;
    rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
    return g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmospherePrecomputeVS, FWriteToSliceVS */
static void ark_atmo_draw_quad(WGPURenderPassEncoder p, int is3d, WGPUBindGroup vs2_bg) {
    if (is3d) {
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, g_eye.lut_vs_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, g_eye.lut_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1, g_eye.lut_inst_vbo, 0, WGPU_WHOLE_SIZE);
    } else {
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, vs2_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    }
    g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmosphereTransmittancePS, FAtmosphereIrradiance1PS,
 *          FAtmosphereInscatter1PS, FAtmosphereCopyInscatter1PS, FAtmosphereInscatterSPS,
 *          FAtmosphereIrradianceNPS, FAtmosphereInscatterNPS, FAtmosphereCopyIrradiancePS, FAtmosphereCopyInscatterNPS
 * Runs all 9 real cooked UE 4.5 Bruneton precompute DXBC shaders (single + orders 2..4 multi-scattering)
 * once and caches the verbatim RGBA16F LUTs on disk for <2ms warm reloads. */
static void precompute_ue4_atmosphere_luts(const char *gsc_path) {
    if (!g_host.device || !g_host.queue || !g_host.clamp_sampler || !gsc_path) return;
    const size_t sz_trans = (size_t)256u * 64u * 8u;
    const size_t sz_irrad = (size_t)64u * 16u * 8u;
    const size_t sz_insc  = (size_t)256u * 128u * 32u * 8u;
    char cache_path[1280] = {0};
    uint64_t gsc_size = 0;
    int have_cache_path = (build_atmo_lut_cache_path(cache_path, sizeof(cache_path), gsc_path, &gsc_size) == 0);

    if (have_cache_path) {
        FILE *cf = fopen(cache_path, "rb");
        if (cf) {
            uint8_t hdr[16];
            if (fread(hdr, 1, 16, cf) == 16 && memcmp(hdr, "ALUT0002", 8) == 0) {
                uint64_t saved_sz = 0;
                memcpy(&saved_sz, hdr + 8, 8);
                if (saved_sz == gsc_size) {
                    uint8_t *blob = (uint8_t *)malloc(sz_trans + sz_irrad + sz_insc);
                    if (blob && fread(blob, 1, sz_trans + sz_irrad + sz_insc, cf) == sz_trans + sz_irrad + sz_insc) {
                        fclose(cf);
                        WGPUTextureDescriptor td2 = WGPU_TEXTURE_DESCRIPTOR_INIT;
                        td2.mipLevelCount = 1; td2.sampleCount = 1; td2.dimension = WGPUTextureDimension_2D;
                        td2.format = WGPUTextureFormat_RGBA16Float;
                        td2.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
                        td2.size = (WGPUExtent3D){ 256, 64, 1 };
                        g_host.atmo_trans_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
                        g_host.atmo_trans_view = g_host.atmo_trans_tex ? g_api.wgpuTextureCreateView(g_host.atmo_trans_tex, NULL) : NULL;
                        td2.size = (WGPUExtent3D){ 64, 16, 1 };
                        g_host.atmo_irrad_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
                        g_host.atmo_irrad_view = g_host.atmo_irrad_tex ? g_api.wgpuTextureCreateView(g_host.atmo_irrad_tex, NULL) : NULL;
                        WGPUTextureDescriptor td3 = WGPU_TEXTURE_DESCRIPTOR_INIT;
                        td3.size = (WGPUExtent3D){ 256, 128, 32 }; td3.mipLevelCount = 1; td3.sampleCount = 1;
                        td3.dimension = WGPUTextureDimension_3D; td3.format = WGPUTextureFormat_RGBA16Float;
                        td3.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
                        g_host.atmo_inscatter_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
                        WGPUTextureViewDescriptor tv3 = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
                        tv3.dimension = WGPUTextureViewDimension_3D; tv3.format = WGPUTextureFormat_RGBA16Float;
                        tv3.mipLevelCount = 1; tv3.arrayLayerCount = 1;
                        g_host.atmo_inscatter_view = g_host.atmo_inscatter_tex ? g_api.wgpuTextureCreateView(g_host.atmo_inscatter_tex, &tv3) : NULL;
                        if (g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view) {
                            WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
                            WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
                            dst.aspect = WGPUTextureAspect_All;
                            dst.texture = g_host.atmo_trans_tex; lay.bytesPerRow = 256u * 8u; lay.rowsPerImage = 64u;
                            WGPUExtent3D e1 = { 256, 64, 1 };
                            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, blob, sz_trans, &lay, &e1);
                            dst.texture = g_host.atmo_irrad_tex; lay.bytesPerRow = 64u * 8u; lay.rowsPerImage = 16u;
                            WGPUExtent3D e2 = { 64, 16, 1 };
                            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, blob + sz_trans, sz_irrad, &lay, &e2);
                            dst.texture = g_host.atmo_inscatter_tex; lay.bytesPerRow = 256u * 8u; lay.rowsPerImage = 128u;
                            WGPUExtent3D e3 = { 256, 128, 32 };
                            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, blob + sz_trans + sz_irrad, sz_insc, &lay, &e3);
                            free(blob);
                            g_host.atmo_luts_ready = 1u;
                            fprintf(stderr, "[DXBC->WGSL] loaded cached UE 4.5 4-order Bruneton Atmosphere LUTs (ALUT0002)\n");
                            return;
                        }
                    }
                    if (blob) free(blob);
                }
            }
            fclose(cf);
        }
    }

    /* 61st live DXBC shader: FAtmospherePrecomputeVS (580B, 8 SM5 ops) + FWriteToSliceVS (504B, 5 SM5 ops) */
    WGPUShaderModule vs2_mod = NULL;
    {
        uint8_t *vdx = NULL; size_t vlen = 0;
        if (ark_dxbc_find_in_global_cache(gsc_path, "FAtmospherePrecomputeVS", &vdx, &vlen) == 0 && vdx) {
            ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
            bm.entry_name = "vs_atmo_pre2"; bm.preserve_cb_layout = 1;
            bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
            bm.cb_binding_base = 1; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
            char *vw = NULL; ArkDxbcInfo vinfo; char err[256] = {0};
            if (ark_dxbc_to_wgsl(vdx, vlen, &bm, &vw, &vinfo, err, sizeof(err)) == 0 && vw) {
                WGPUShaderSourceWGSL sw = WGPU_SHADER_SOURCE_WGSL_INIT; sw.code = sv(vw);
                WGPUShaderModuleDescriptor sm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; sm.nextInChain = &sw.chain;
                vs2_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &sm);
                if (vs2_mod) fprintf(stderr, "[DXBC->WGSL] loaded FAtmospherePrecomputeVS (%uB DXBC, %u SM5 ops)\n", (unsigned)vlen, (unsigned)vinfo.num_instrs);
                free(vw);
            }
            free(vdx);
        }
    }
    WGPUBindGroup vs2_bg = ark_eye_vs_bg(1);
    if (!vs2_mod || !vs2_bg || !g_eye.vs_bgl || !g_eye.vs_vbo || !g_eye.lut_vs_shader || !g_eye.lut_vs_bgl || !g_eye.lut_vs_bg) {
        if (vs2_mod) g_api.wgpuShaderModuleRelease(vs2_mod);
        return;
    }
    const char *names[9] = {
        "FAtmosphereTransmittancePS",
        "FAtmosphereIrradiance1PS",
        "FAtmosphereInscatter1PS",
        "FAtmosphereCopyInscatter1PS",
        "FAtmosphereInscatterSPS",
        "FAtmosphereIrradianceNPS",
        "FAtmosphereInscatterNPS",
        "FAtmosphereCopyIrradiancePS",
        "FAtmosphereCopyInscatterNPS",
    };
    const int is3d[9] = { 0, 0, 1, 1, 1, 0, 1, 0, 1 };
    WGPUShaderModule mods[9]; memset(mods, 0, sizeof(mods));
    for (int i = 0; i < 9; i++) {
        uint8_t *dx = NULL; size_t dx_len = 0;
        if (ark_dxbc_find_in_global_cache(gsc_path, names[i], &dx, &dx_len) != 0) continue;
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_pre";
        char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0 && ps) {
            const char *src = ps;
            char *patched = NULL;
            if (is3d[i]) {
                const char *needle = "@location(2) in2: vec4<f32>";
                const char *rep = "@location(2) @interpolate(flat) in2: vec4<f32>";
                char *hit = strstr(ps, needle);
                if (hit) {
                    size_t flen = strlen(ps) + (strlen(rep) - strlen(needle)) + 1u;
                    patched = (char *)malloc(flen);
                    if (patched) {
                        size_t pre = (size_t)(hit - ps);
                        memcpy(patched, ps, pre);
                        memcpy(patched + pre, rep, strlen(rep));
                        strcpy(patched + pre + strlen(rep), hit + strlen(needle));
                        src = patched;
                    }
                }
            }
            WGPUShaderSourceWGSL sw = WGPU_SHADER_SOURCE_WGSL_INIT; sw.code = sv(src);
            WGPUShaderModuleDescriptor sm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; sm.nextInChain = &sw.chain;
            mods[i] = g_api.wgpuDeviceCreateShaderModule(g_host.device, &sm);
            if (patched) free(patched);
            free(ps);
        }
        free(dx);
    }
    if (!mods[0] || !mods[1] || !mods[2] || !mods[3]) {
        for (int i = 0; i < 9; i++) if (mods[i]) g_api.wgpuShaderModuleRelease(mods[i]);
        g_api.wgpuShaderModuleRelease(vs2_mod);
        return;
    }
    int have_multi = (mods[4] && mods[5] && mods[6] && mods[7] && mods[8]) ? 1 : 0;

    /* Create permanent atmosphere LUT textures */
    WGPUTextureDescriptor td2 = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td2.mipLevelCount = 1; td2.sampleCount = 1; td2.dimension = WGPUTextureDimension_2D;
    td2.format = WGPUTextureFormat_RGBA16Float;
    td2.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopySrc | WGPUTextureUsage_CopyDst;
    td2.size = (WGPUExtent3D){ 256, 64, 1 };
    g_host.atmo_trans_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    g_host.atmo_trans_view = g_host.atmo_trans_tex ? g_api.wgpuTextureCreateView(g_host.atmo_trans_tex, NULL) : NULL;
    td2.size = (WGPUExtent3D){ 64, 16, 1 };
    g_host.atmo_irrad_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    g_host.atmo_irrad_view = g_host.atmo_irrad_tex ? g_api.wgpuTextureCreateView(g_host.atmo_irrad_tex, NULL) : NULL;
    WGPUTexture delta_e_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    WGPUTextureView delta_e_view = delta_e_tex ? g_api.wgpuTextureCreateView(delta_e_tex, NULL) : NULL;

    WGPUTextureDescriptor td3 = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td3.size = (WGPUExtent3D){ 256, 128, 32 }; td3.mipLevelCount = 1; td3.sampleCount = 1;
    td3.dimension = WGPUTextureDimension_3D; td3.format = WGPUTextureFormat_RGBA16Float;
    td3.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst | WGPUTextureUsage_CopySrc;
    g_host.atmo_inscatter_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTextureViewDescriptor tv3 = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
    tv3.dimension = WGPUTextureViewDimension_3D; tv3.format = WGPUTextureFormat_RGBA16Float;
    tv3.mipLevelCount = 1; tv3.arrayLayerCount = 1;
    g_host.atmo_inscatter_view = g_host.atmo_inscatter_tex ? g_api.wgpuTextureCreateView(g_host.atmo_inscatter_tex, &tv3) : NULL;

    /* Scratch 3D delta_sr, delta_sm, delta_j + 2D slice targets */
    WGPUTexture dsr_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTexture dsm_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTexture dj_tex  = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTextureView dsr_view = dsr_tex ? g_api.wgpuTextureCreateView(dsr_tex, &tv3) : NULL;
    WGPUTextureView dsm_view = dsm_tex ? g_api.wgpuTextureCreateView(dsm_tex, &tv3) : NULL;
    WGPUTextureView dj_view  = dj_tex  ? g_api.wgpuTextureCreateView(dj_tex,  &tv3) : NULL;
    td2.size = (WGPUExtent3D){ 256, 128, 1 };
    WGPUTexture sl0_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    WGPUTexture sl1_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    WGPUTextureView sl0_view = sl0_tex ? g_api.wgpuTextureCreateView(sl0_tex, NULL) : NULL;
    WGPUTextureView sl1_view = sl1_tex ? g_api.wgpuTextureCreateView(sl1_tex, NULL) : NULL;

    /* Shared uniform buffers for Bruneton precompute */
    WGPUBufferDescriptor bdu = WGPU_BUFFER_DESCRIPTOR_INIT; bdu.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bdu.size = 109u * 16u; WGPUBuffer cb_view = g_api.wgpuDeviceCreateBuffer(g_host.device, &bdu);
    bdu.size = 3u * 16u;   WGPUBuffer cb_slice = g_api.wgpuDeviceCreateBuffer(g_host.device, &bdu);
    bdu.size = 16u;        WGPUBuffer cb_ord = g_api.wgpuDeviceCreateBuffer(g_host.device, &bdu);
    float vbuf[109 * 4]; memset(vbuf, 0, sizeof(vbuf));
    vbuf[106 * 4 + 3] = 8.0f; /* Rayleigh scale height HR = 8.0 km */
    uint32_t alt_n = 32u; memcpy(&vbuf[108 * 4 + 0], &alt_n, 4u);
    g_api.wgpuQueueWriteBuffer(g_host.queue, cb_view, 0, vbuf, sizeof(vbuf));

    /* 1. FAtmosphereTransmittancePS (cb0=107 -> 256x64) */
    {
        WGPUBindGroupLayoutEntry e0 = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        e0.binding = 0; e0.visibility = WGPUShaderStage_Fragment; e0.buffer.type = WGPUBufferBindingType_Uniform;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 1; bd.entries = &e0;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayout pl = NULL;
        WGPURenderPipeline pipe = ark_atmo_make_pipe(bgl, mods[0], vs2_mod, 0, 1, 0, 0, &pl);
        WGPUBindGroupEntry be = WGPU_BIND_GROUP_ENTRY_INIT; be.binding = 0; be.buffer = cb_view; be.size = 107u * 16u;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 1; bgd.entries = &be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.atmo_trans_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
        ark_atmo_draw_quad(p, 0, vs2_bg);
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
        WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
        g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }

    /* 2. FAtmosphereIrradiance1PS (t0=trans -> delta_e 64x16; clear atmo_irrad_tex to 0 for multi-scatter accumulation) */
    {
        WGPUBindGroupLayoutEntry e[2] = { WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT };
        e[0].binding = 16; e[0].visibility = WGPUShaderStage_Fragment; e[0].sampler.type = WGPUSamplerBindingType_Filtering;
        e[1].binding = 32; e[1].visibility = WGPUShaderStage_Fragment; e[1].texture.sampleType = WGPUTextureSampleType_Float; e[1].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 2; bd.entries = e;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayout pl = NULL;
        WGPURenderPipeline pipe = ark_atmo_make_pipe(bgl, mods[1], vs2_mod, 0, 1, 0, 0, &pl);
        WGPUBindGroupEntry be[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        be[0].binding = 16; be[0].sampler = g_host.clamp_sampler;
        be[1].binding = 32; be[1].textureView = g_host.atmo_trans_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 2; bgd.entries = be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ca.view = have_multi ? delta_e_view : g_host.atmo_irrad_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
        ark_atmo_draw_quad(p, 0, vs2_bg);
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
        if (have_multi) {
            WGPURenderPassColorAttachment clr = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            clr.view = g_host.atmo_irrad_view; clr.loadOp = WGPULoadOp_Clear; clr.storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor crd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; crd.colorAttachmentCount = 1; crd.colorAttachments = &clr;
            WGPURenderPassEncoder cp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &crd);
            g_api.wgpuRenderPassEncoderEnd(cp); g_api.wgpuRenderPassEncoderRelease(cp);
        }
        WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
        g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }

    /* 3. FAtmosphereInscatter1PS (32 Z-slices -> dsr_tex & dsm_tex) */
    {
        WGPUBindGroupLayoutEntry e[4] = {
            WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
            WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT
        };
        e[0].binding = 0;  e[0].visibility = WGPUShaderStage_Fragment; e[0].buffer.type = WGPUBufferBindingType_Uniform;
        e[1].binding = 1;  e[1].visibility = WGPUShaderStage_Fragment; e[1].buffer.type = WGPUBufferBindingType_Uniform;
        e[2].binding = 16; e[2].visibility = WGPUShaderStage_Fragment; e[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e[3].binding = 32; e[3].visibility = WGPUShaderStage_Fragment; e[3].texture.sampleType = WGPUTextureSampleType_Float; e[3].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 4; bd.entries = e;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayout pl = NULL;
        WGPURenderPipeline pipe = ark_atmo_make_pipe(bgl, mods[2], vs2_mod, 1, 2, 0, 0, &pl);
        WGPUBindGroupEntry be[4] = {
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT
        };
        be[0].binding = 0;  be[0].buffer = cb_slice; be[0].size = 3u * 16u;
        be[1].binding = 1;  be[1].buffer = cb_view;  be[1].size = 107u * 16u;
        be[2].binding = 16; be[2].sampler = g_host.clamp_sampler;
        be[3].binding = 32; be[3].textureView = g_host.atmo_trans_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 4; bgd.entries = be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        for (uint32_t z = 0; z < 32u; z++) {
            float sb[12]; ark_atmo_fill_slice_cb(sb, z, 0.0f);
            g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
            WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
            WGPURenderPassColorAttachment cas[2] = { WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT };
            cas[0].view = sl0_view; cas[0].loadOp = WGPULoadOp_Clear; cas[0].storeOp = WGPUStoreOp_Store;
            cas[1].view = sl1_view; cas[1].loadOp = WGPULoadOp_Clear; cas[1].storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 2; rpd.colorAttachments = cas;
            WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
            ark_atmo_draw_quad(p, 1, vs2_bg);
            g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
            WGPUTexelCopyTextureInfo s0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s0.texture = sl0_tex; s0.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo d0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d0.texture = dsr_tex; d0.origin = (WGPUOrigin3D){ 0, 0, z }; d0.aspect = WGPUTextureAspect_All;
            WGPUExtent3D ext = { 256, 128, 1 };
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s0, &d0, &ext);
            WGPUTexelCopyTextureInfo s1 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s1.texture = sl1_tex; s1.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo d1 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d1.texture = dsm_tex; d1.origin = (WGPUOrigin3D){ 0, 0, z }; d1.aspect = WGPUTextureAspect_All;
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s1, &d1, &ext);
            WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
            g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        }
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }

    /* 4. FAtmosphereCopyInscatter1PS (32 Z-slices -> atmo_inscatter_tex) */
    {
        WGPUBindGroupLayoutEntry e[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; e[k] = init; e[k].visibility = WGPUShaderStage_Fragment; }
        e[0].binding = 0;  e[0].buffer.type = WGPUBufferBindingType_Uniform;
        e[1].binding = 1;  e[1].buffer.type = WGPUBufferBindingType_Uniform;
        e[2].binding = 16; e[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e[3].binding = 17; e[3].sampler.type = WGPUSamplerBindingType_Filtering;
        e[4].binding = 32; e[4].texture.sampleType = WGPUTextureSampleType_Float; e[4].texture.viewDimension = WGPUTextureViewDimension_3D;
        e[5].binding = 33; e[5].texture.sampleType = WGPUTextureSampleType_Float; e[5].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 6; bd.entries = e;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayout pl = NULL;
        WGPURenderPipeline pipe = ark_atmo_make_pipe(bgl, mods[3], vs2_mod, 1, 1, 0, 0, &pl);
        WGPUBindGroupEntry be[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[k] = init; }
        be[0].binding = 0;  be[0].buffer = cb_slice; be[0].size = 3u * 16u;
        be[1].binding = 1;  be[1].buffer = cb_view;  be[1].size = 109u * 16u;
        be[2].binding = 16; be[2].sampler = g_host.clamp_sampler;
        be[3].binding = 17; be[3].sampler = g_host.clamp_sampler;
        be[4].binding = 32; be[4].textureView = dsr_view;
        be[5].binding = 33; be[5].textureView = dsm_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 6; bgd.entries = be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        for (uint32_t z = 0; z < 32u; z++) {
            float sb[12]; memset(sb, 0, sizeof(sb));
            int32_t zi = (int32_t)z; memcpy(&sb[9], &zi, 4u);
            g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
            WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
            WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = sl0_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
            WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
            ark_atmo_draw_quad(p, 1, vs2_bg);
            g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
            WGPUTexelCopyTextureInfo s0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s0.texture = sl0_tex; s0.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo d0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d0.texture = g_host.atmo_inscatter_tex; d0.origin = (WGPUOrigin3D){ 0, 0, z }; d0.aspect = WGPUTextureAspect_All;
            WGPUExtent3D ext = { 256, 128, 1 };
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s0, &d0, &ext);
            WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
            g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        }
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }

    /* 5-9. Multi-scattering Bruneton orders 2..4 (exact UE 4.5 PrecomputeParams.MaxScatteringOrder=4) */
    if (have_multi && delta_e_view && dj_view) {
        /* Pipeline 5: FAtmosphereInscatterSPS (cb0=3, cb1=109, t0=2D trans, t1=2D delta_e, t2=3D dsr, t3=3D dsm -> dj) */
        WGPUBindGroupLayoutEntry e5[10];
        for (int k = 0; k < 10; k++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; e5[k] = init; e5[k].visibility = WGPUShaderStage_Fragment; }
        e5[0].binding = 0;  e5[0].buffer.type = WGPUBufferBindingType_Uniform;
        e5[1].binding = 1;  e5[1].buffer.type = WGPUBufferBindingType_Uniform;
        e5[2].binding = 16; e5[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e5[3].binding = 17; e5[3].sampler.type = WGPUSamplerBindingType_Filtering;
        e5[4].binding = 18; e5[4].sampler.type = WGPUSamplerBindingType_Filtering;
        e5[5].binding = 19; e5[5].sampler.type = WGPUSamplerBindingType_Filtering;
        e5[6].binding = 32; e5[6].texture.sampleType = WGPUTextureSampleType_Float; e5[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        e5[7].binding = 33; e5[7].texture.sampleType = WGPUTextureSampleType_Float; e5[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        e5[8].binding = 34; e5[8].texture.sampleType = WGPUTextureSampleType_Float; e5[8].texture.viewDimension = WGPUTextureViewDimension_3D;
        e5[9].binding = 35; e5[9].texture.sampleType = WGPUTextureSampleType_Float; e5[9].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor d5 = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; d5.entryCount = 10; d5.entries = e5;
        WGPUBindGroupLayout bgl5 = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &d5);
        WGPUPipelineLayout pl5 = NULL;
        WGPURenderPipeline pipe5 = ark_atmo_make_pipe(bgl5, mods[4], vs2_mod, 1, 1, 0, 0, &pl5);
        WGPUBindGroupEntry be5[10];
        for (int k = 0; k < 10; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be5[k] = init; }
        be5[0].binding = 0;  be5[0].buffer = cb_slice; be5[0].size = 3u * 16u;
        be5[1].binding = 1;  be5[1].buffer = cb_view;  be5[1].size = 109u * 16u;
        be5[2].binding = 16; be5[2].sampler = g_host.clamp_sampler;
        be5[3].binding = 17; be5[3].sampler = g_host.clamp_sampler;
        be5[4].binding = 18; be5[4].sampler = g_host.clamp_sampler;
        be5[5].binding = 19; be5[5].sampler = g_host.clamp_sampler;
        be5[6].binding = 32; be5[6].textureView = g_host.atmo_trans_view;
        be5[7].binding = 33; be5[7].textureView = delta_e_view;
        be5[8].binding = 34; be5[8].textureView = dsr_view;
        be5[9].binding = 35; be5[9].textureView = dsm_view;
        WGPUBindGroupDescriptor bgd5 = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd5.layout = bgl5; bgd5.entryCount = 10; bgd5.entries = be5;
        WGPUBindGroup bg5 = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd5);

        /* Pipeline 6: FAtmosphereIrradianceNPS (cb0=1, cb1=109, t0=3D dsr, t1=3D dsm -> delta_e) */
        WGPUBindGroupLayoutEntry e6[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; e6[k] = init; e6[k].visibility = WGPUShaderStage_Fragment; }
        e6[0].binding = 0;  e6[0].buffer.type = WGPUBufferBindingType_Uniform;
        e6[1].binding = 1;  e6[1].buffer.type = WGPUBufferBindingType_Uniform;
        e6[2].binding = 16; e6[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e6[3].binding = 17; e6[3].sampler.type = WGPUSamplerBindingType_Filtering;
        e6[4].binding = 32; e6[4].texture.sampleType = WGPUTextureSampleType_Float; e6[4].texture.viewDimension = WGPUTextureViewDimension_3D;
        e6[5].binding = 33; e6[5].texture.sampleType = WGPUTextureSampleType_Float; e6[5].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor d6 = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; d6.entryCount = 6; d6.entries = e6;
        WGPUBindGroupLayout bgl6 = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &d6);
        WGPUPipelineLayout pl6 = NULL;
        WGPURenderPipeline pipe6 = ark_atmo_make_pipe(bgl6, mods[5], vs2_mod, 0, 1, 0, 0, &pl6);
        WGPUBindGroupEntry be6[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be6[k] = init; }
        be6[0].binding = 0;  be6[0].buffer = cb_ord;  be6[0].size = 16u;
        be6[1].binding = 1;  be6[1].buffer = cb_view; be6[1].size = 109u * 16u;
        be6[2].binding = 16; be6[2].sampler = g_host.clamp_sampler;
        be6[3].binding = 17; be6[3].sampler = g_host.clamp_sampler;
        be6[4].binding = 32; be6[4].textureView = dsr_view;
        be6[5].binding = 33; be6[5].textureView = dsm_view;
        WGPUBindGroupDescriptor bgd6 = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd6.layout = bgl6; bgd6.entryCount = 6; bgd6.entries = be6;
        WGPUBindGroup bg6 = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd6);

        /* Pipeline 7: FAtmosphereInscatterNPS (cb0=3, cb1=109, t0=2D trans, t1=3D dj -> dsr) */
        WGPUBindGroupLayoutEntry e7[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; e7[k] = init; e7[k].visibility = WGPUShaderStage_Fragment; }
        e7[0].binding = 0;  e7[0].buffer.type = WGPUBufferBindingType_Uniform;
        e7[1].binding = 1;  e7[1].buffer.type = WGPUBufferBindingType_Uniform;
        e7[2].binding = 16; e7[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e7[3].binding = 17; e7[3].sampler.type = WGPUSamplerBindingType_Filtering;
        e7[4].binding = 32; e7[4].texture.sampleType = WGPUTextureSampleType_Float; e7[4].texture.viewDimension = WGPUTextureViewDimension_2D;
        e7[5].binding = 33; e7[5].texture.sampleType = WGPUTextureSampleType_Float; e7[5].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor d7 = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; d7.entryCount = 6; d7.entries = e7;
        WGPUBindGroupLayout bgl7 = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &d7);
        WGPUPipelineLayout pl7 = NULL;
        WGPURenderPipeline pipe7 = ark_atmo_make_pipe(bgl7, mods[6], vs2_mod, 1, 1, 0, 0, &pl7);
        WGPUBindGroupEntry be7[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be7[k] = init; }
        be7[0].binding = 0;  be7[0].buffer = cb_slice; be7[0].size = 3u * 16u;
        be7[1].binding = 1;  be7[1].buffer = cb_view;  be7[1].size = 109u * 16u;
        be7[2].binding = 16; be7[2].sampler = g_host.clamp_sampler;
        be7[3].binding = 17; be7[3].sampler = g_host.clamp_sampler;
        be7[4].binding = 32; be7[4].textureView = g_host.atmo_trans_view;
        be7[5].binding = 33; be7[5].textureView = dj_view;
        WGPUBindGroupDescriptor bgd7 = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd7.layout = bgl7; bgd7.entryCount = 6; bgd7.entries = be7;
        WGPUBindGroup bg7 = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd7);

        /* Pipeline 8: FAtmosphereCopyIrradiancePS (t0=2D delta_e -> additive atmo_irrad) */
        WGPUBindGroupLayoutEntry e8[2] = { WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT };
        e8[0].binding = 16; e8[0].visibility = WGPUShaderStage_Fragment; e8[0].sampler.type = WGPUSamplerBindingType_Filtering;
        e8[1].binding = 32; e8[1].visibility = WGPUShaderStage_Fragment; e8[1].texture.sampleType = WGPUTextureSampleType_Float; e8[1].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor d8 = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; d8.entryCount = 2; d8.entries = e8;
        WGPUBindGroupLayout bgl8 = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &d8);
        WGPUPipelineLayout pl8 = NULL;
        WGPURenderPipeline pipe8 = ark_atmo_make_pipe(bgl8, mods[7], vs2_mod, 0, 1, 1, 0, &pl8);
        WGPUBindGroupEntry be8[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        be8[0].binding = 16; be8[0].sampler = g_host.clamp_sampler;
        be8[1].binding = 32; be8[1].textureView = delta_e_view;
        WGPUBindGroupDescriptor bgd8 = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd8.layout = bgl8; bgd8.entryCount = 2; bgd8.entries = be8;
        WGPUBindGroup bg8 = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd8);

        /* Pipeline 9: FAtmosphereCopyInscatterNPS (cb0=3, cb1=109, t0=3D dsr -> additive RGB onto atmo_inscatter) */
        WGPUBindGroupLayoutEntry e9[4];
        for (int k = 0; k < 4; k++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; e9[k] = init; e9[k].visibility = WGPUShaderStage_Fragment; }
        e9[0].binding = 0;  e9[0].buffer.type = WGPUBufferBindingType_Uniform;
        e9[1].binding = 1;  e9[1].buffer.type = WGPUBufferBindingType_Uniform;
        e9[2].binding = 16; e9[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e9[3].binding = 32; e9[3].texture.sampleType = WGPUTextureSampleType_Float; e9[3].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor d9 = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; d9.entryCount = 4; d9.entries = e9;
        WGPUBindGroupLayout bgl9 = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &d9);
        WGPUPipelineLayout pl9 = NULL;
        WGPURenderPipeline pipe9 = ark_atmo_make_pipe(bgl9, mods[8], vs2_mod, 1, 1, 1, 1, &pl9);
        WGPUBindGroupEntry be9[4];
        for (int k = 0; k < 4; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be9[k] = init; }
        be9[0].binding = 0;  be9[0].buffer = cb_slice; be9[0].size = 3u * 16u;
        be9[1].binding = 1;  be9[1].buffer = cb_view;  be9[1].size = 109u * 16u;
        be9[2].binding = 16; be9[2].sampler = g_host.clamp_sampler;
        be9[3].binding = 32; be9[3].textureView = dsr_view;
        WGPUBindGroupDescriptor bgd9 = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd9.layout = bgl9; bgd9.entryCount = 4; bgd9.entries = be9;
        WGPUBindGroup bg9 = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd9);

        for (uint32_t order = 2u; order <= 4u; order++) {
            float first_ord = (order == 2u) ? 1.0f : 0.0f;
            float ord_cb[4] = { first_ord, 0.0f, 0.0f, 0.0f };
            g_api.wgpuQueueWriteBuffer(g_host.queue, cb_ord, 0, ord_cb, sizeof(ord_cb));
            /* 5. InscatterS -> dj_tex */
            for (uint32_t z = 0; z < 32u; z++) {
                float sb[12]; ark_atmo_fill_slice_cb(sb, z, first_ord);
                g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
                WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
                WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = sl0_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
                WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
                WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
                g_api.wgpuRenderPassEncoderSetPipeline(p, pipe5); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg5, 0, NULL);
                ark_atmo_draw_quad(p, 1, vs2_bg);
                g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
                WGPUTexelCopyTextureInfo s0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s0.texture = sl0_tex; s0.aspect = WGPUTextureAspect_All;
                WGPUTexelCopyTextureInfo d0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d0.texture = dj_tex; d0.origin = (WGPUOrigin3D){ 0, 0, z }; d0.aspect = WGPUTextureAspect_All;
                WGPUExtent3D ext = { 256, 128, 1 };
                g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s0, &d0, &ext);
                WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
                g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
            }
            /* 6. IrradianceN -> delta_e_view */
            {
                WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
                WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = delta_e_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
                WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
                WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
                g_api.wgpuRenderPassEncoderSetPipeline(p, pipe6); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg6, 0, NULL);
                ark_atmo_draw_quad(p, 0, vs2_bg);
                g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
                WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
                g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
            }
            /* 7. InscatterN -> dsr_tex */
            for (uint32_t z = 0; z < 32u; z++) {
                float sb[12]; ark_atmo_fill_slice_cb(sb, z, first_ord);
                g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
                WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
                WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = sl0_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
                WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
                WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
                g_api.wgpuRenderPassEncoderSetPipeline(p, pipe7); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg7, 0, NULL);
                ark_atmo_draw_quad(p, 1, vs2_bg);
                g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
                WGPUTexelCopyTextureInfo s0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s0.texture = sl0_tex; s0.aspect = WGPUTextureAspect_All;
                WGPUTexelCopyTextureInfo d0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d0.texture = dsr_tex; d0.origin = (WGPUOrigin3D){ 0, 0, z }; d0.aspect = WGPUTextureAspect_All;
                WGPUExtent3D ext = { 256, 128, 1 };
                g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s0, &d0, &ext);
                WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
                g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
            }
            /* 8. CopyIrradiance -> additive atmo_irrad */
            {
                WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
                WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.atmo_irrad_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
                WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
                WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
                g_api.wgpuRenderPassEncoderSetPipeline(p, pipe8); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg8, 0, NULL);
                ark_atmo_draw_quad(p, 0, vs2_bg);
                g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
                WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
                g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
            }
            /* 9. CopyInscatterN -> additive RGB onto atmo_inscatter_tex (preserving alpha Mie single-scatter) */
            for (uint32_t z = 0; z < 32u; z++) {
                float sb[12]; memset(sb, 0, sizeof(sb));
                int32_t zi = (int32_t)z; memcpy(&sb[9], &zi, 4u);
                g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
                WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
                WGPUTexelCopyTextureInfo s_in = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s_in.texture = g_host.atmo_inscatter_tex; s_in.origin = (WGPUOrigin3D){ 0, 0, z }; s_in.aspect = WGPUTextureAspect_All;
                WGPUTexelCopyTextureInfo d_sl = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d_sl.texture = sl0_tex; d_sl.aspect = WGPUTextureAspect_All;
                WGPUExtent3D ext = { 256, 128, 1 };
                g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s_in, &d_sl, &ext);
                WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = sl0_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
                WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
                WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
                g_api.wgpuRenderPassEncoderSetPipeline(p, pipe9); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg9, 0, NULL);
                ark_atmo_draw_quad(p, 1, vs2_bg);
                g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
                g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &d_sl, &s_in, &ext);
                WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
                g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
            }
        }
        g_api.wgpuBindGroupRelease(bg5); g_api.wgpuRenderPipelineRelease(pipe5); g_api.wgpuPipelineLayoutRelease(pl5); g_api.wgpuBindGroupLayoutRelease(bgl5);
        g_api.wgpuBindGroupRelease(bg6); g_api.wgpuRenderPipelineRelease(pipe6); g_api.wgpuPipelineLayoutRelease(pl6); g_api.wgpuBindGroupLayoutRelease(bgl6);
        g_api.wgpuBindGroupRelease(bg7); g_api.wgpuRenderPipelineRelease(pipe7); g_api.wgpuPipelineLayoutRelease(pl7); g_api.wgpuBindGroupLayoutRelease(bgl7);
        g_api.wgpuBindGroupRelease(bg8); g_api.wgpuRenderPipelineRelease(pipe8); g_api.wgpuPipelineLayoutRelease(pl8); g_api.wgpuBindGroupLayoutRelease(bgl8);
        g_api.wgpuBindGroupRelease(bg9); g_api.wgpuRenderPipelineRelease(pipe9); g_api.wgpuPipelineLayoutRelease(pl9); g_api.wgpuBindGroupLayoutRelease(bgl9);
    }

    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    g_api.wgpuBufferRelease(cb_view); g_api.wgpuBufferRelease(cb_slice); g_api.wgpuBufferRelease(cb_ord);
    if (sl0_view) g_api.wgpuTextureViewRelease(sl0_view);
    if (sl1_view) g_api.wgpuTextureViewRelease(sl1_view);
    if (sl0_tex) g_api.wgpuTextureRelease(sl0_tex);
    if (sl1_tex) g_api.wgpuTextureRelease(sl1_tex);
    if (delta_e_view) g_api.wgpuTextureViewRelease(delta_e_view);
    if (delta_e_tex) g_api.wgpuTextureRelease(delta_e_tex);
    if (dsr_view) g_api.wgpuTextureViewRelease(dsr_view);
    if (dsm_view) g_api.wgpuTextureViewRelease(dsm_view);
    if (dj_view)  g_api.wgpuTextureViewRelease(dj_view);
    if (dsr_tex) g_api.wgpuTextureRelease(dsr_tex);
    if (dsm_tex) g_api.wgpuTextureRelease(dsm_tex);
    if (dj_tex)  g_api.wgpuTextureRelease(dj_tex);
    for (int i = 0; i < 9; i++) if (mods[i]) g_api.wgpuShaderModuleRelease(mods[i]);
    g_api.wgpuShaderModuleRelease(vs2_mod);
    g_host.atmo_luts_ready = (g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view) ? 1u : 0u;
    if (g_host.atmo_luts_ready) {
        if (have_cache_path) {
            uint8_t *blob = (uint8_t *)malloc(sz_trans + sz_irrad + sz_insc);
            if (blob) {
                if (readback_rgba16f_tex(g_host.atmo_trans_tex, 256, 64, 1, blob) == 0 &&
                    readback_rgba16f_tex(g_host.atmo_irrad_tex, 64, 16, 1, blob + sz_trans) == 0 &&
                    readback_rgba16f_tex(g_host.atmo_inscatter_tex, 256, 128, 32, blob + sz_trans + sz_irrad) == 0) {
                    FILE *wf = fopen(cache_path, "wb");
                    if (wf) {
                        uint8_t hdr[16];
                        memcpy(hdr, "ALUT0002", 8);
                        memcpy(hdr + 8, &gsc_size, 8);
                        fwrite(hdr, 1, 16, wf);
                        fwrite(blob, 1, sz_trans + sz_irrad + sz_insc, wf);
                        fclose(wf);
                    }
                }
                free(blob);
            }
        }
        fprintf(stderr, "[DXBC->WGSL] precomputed UE 4.5 %s Bruneton Atmosphere LUTs (9 DXBC shaders: 256x64 Trans, 64x16 Irrad, 256x128x32 Inscatter)\n",
                have_multi ? "4-order multi-scattering" : "single-scattering");
    }
}

#endif /* OPENARK_WGPU_ATMO_H */

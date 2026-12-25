/* Real cooked UE 4.5 DXBC Eye Adaptation & Color Grading LUT pipeline (Pass 2.85):
 * - 62nd live transpiled DXBC shader: FPostProcessHistogramCS (2124B DXBC, 83 SM5 ops, cs_5_0 TGSM compute)
 * - 25th live transpiled DXBC shader: FPostProcessHistogramReducePS (788B DXBC, 22 SM5 ops)
 * - 26th live transpiled DXBC shader: FPostProcessEyeAdaptationPS (17572B DXBC, 555 SM5 ops)
 * - 27th live transpiled DXBC shader: FLUTBlenderPS<1> (732B DXBC, 13 SM5 ops) -> 16x16x16 3D LUT
 * - 28th live transpiled DXBC shader: FLUTBlenderPS<2> (1064B DXBC, 23 SM5 ops) -> 256x16 LUT strip -> 3D LUT
 * Driven by exact decompiled FRCPassPostProcessEyeAdaptation::ComputeEyeAdaptationParamsValue
 * (ShooterGame.exe rva 0x39a1a80) and Default__Global_PostProcess_Blueprint_C AutoExposure settings.
 * Included by wgpu_fog.h. */
#ifndef OPENARK_WGPU_EYE_H
#define OPENARK_WGPU_EYE_H

static struct {
    int inited;
    uint32_t ping;
    uint32_t hist_gx, hist_gy, hist_rows;
    WGPUShaderModule hist_shader;
    WGPUBindGroupLayout hist_bgl;
    WGPUPipelineLayout hist_pl;
    WGPUComputePipeline hist_pipe;
    WGPUBuffer hist_cb;
    WGPUBindGroup hist_bg;

    WGPUShaderModule red_shader;
    WGPUBindGroupLayout red_bgl;
    WGPUPipelineLayout red_pl;
    WGPURenderPipeline red_pipe;
    WGPUBuffer red_cb0;
    WGPUBuffer red_vs_cb1;
    WGPUBindGroup red_vs_bg;
    WGPUBindGroup red_bg[2];

    WGPUShaderModule eye_shader;
    WGPUBindGroupLayout eye_bgl;
    WGPUPipelineLayout eye_pl;
    WGPURenderPipeline eye_pipe;
    WGPUBuffer eye_cb0;
    WGPUBindGroup eye_bg;

    WGPUTexture hist_tex; WGPUTextureView hist_view;
    WGPUTexture red_tex;  WGPUTextureView red_view;
    WGPUTexture eye_tex[2]; WGPUTextureView eye_view[2];

    /* 32nd-39th & 60th live transpiled DXBC VS shaders: FPostProcessTonemapVS, FPostProcessBloomSetupVS,
     * FPostProcessDownsampleVS, FPostProcessVS, FScreenVS, TDeferredLightVS<false>, FShadowProjectionVS, FWriteToSliceVS, FFXAAVS */
    WGPUShaderModule vs_shader;
    WGPUShaderModule bs_vs_shader;
    WGPUShaderModule ds_vs_shader;
    WGPUShaderModule pp_vs_shader;
    WGPUShaderModule scr_vs_shader;
    WGPUShaderModule dl_vs_shader;
    WGPUShaderModule sp_vs_shader;
    WGPUShaderModule lut_vs_shader;
    WGPUShaderModule fxaa_vs_shader;
    WGPUBindGroupLayout vs_bgl;
    WGPUBindGroupLayout dl_vs_bgl;
    WGPUBindGroupLayout sp_vs_bgl;
    WGPUBindGroupLayout lut_vs_bgl;
    WGPUBindGroupLayout fxaa_vs_bgl;
    WGPUBuffer vs_cb0;
    WGPUBuffer vs_cb1;
    WGPUBuffer dl_vs_cb1;
    WGPUBuffer atmo_vs_cb1;
    WGPUBuffer sp_vs_cb0;
    WGPUBuffer sp_vs_cb1;
    WGPUBuffer lut_vs_cb0;
    WGPUBuffer fxaa_vs_cb0;
    WGPUBuffer vs_vbo;
    WGPUBuffer vs_preview_vbo;
    WGPUBuffer ndc_vbo;
    WGPUBuffer lut_vbo;
    WGPUBuffer lut_inst_vbo;
    WGPUBindGroup vs_bg[2];
    WGPUBindGroup vs_bg_one;
    WGPUBindGroup dl_vs_bg;
    WGPUBindGroup atmo_vs_bg;
    WGPUBindGroup sp_vs_bg;
    WGPUBindGroup lut_vs_bg;
    WGPUBindGroup fxaa_vs_bg;
    uint32_t frames;
    float last_cam[3];

    WGPUShaderModule lut_shader;
    WGPUBindGroupLayout lut_bgl;
    WGPUPipelineLayout lut_pl;
    WGPURenderPipeline lut_pipe;
    WGPUBuffer lut_cb0;
    WGPUBindGroup lut_bg;
    WGPUShaderModule lut2_shader;
    WGPUBindGroupLayout lut2_bgl;
    WGPUPipelineLayout lut2_pl;
    WGPURenderPipeline lut2_pipe;
    WGPUBuffer lut2_cb0;
    WGPUBindGroup lut2_bg;
    WGPUTexture lut_strip_tex; WGPUTextureView lut_strip_view;
    WGPUTexture lut_slice_tex; WGPUTextureView lut_slice_view;
    int lut_has_strip;
    int lut_done;
} g_eye;

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS, FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static void ark_eye_release_bg(void) {
    if (g_eye.hist_bg) { g_api.wgpuBindGroupRelease(g_eye.hist_bg); g_eye.hist_bg = NULL; }
    for (int i = 0; i < 2; i++) {
        if (g_eye.red_bg[i]) { g_api.wgpuBindGroupRelease(g_eye.red_bg[i]); g_eye.red_bg[i] = NULL; }
    }
    if (g_eye.hist_view) { g_api.wgpuTextureViewRelease(g_eye.hist_view); g_eye.hist_view = NULL; }
    if (g_eye.hist_tex) { g_api.wgpuTextureRelease(g_eye.hist_tex); g_eye.hist_tex = NULL; }
    g_eye.hist_gx = 0u; g_eye.hist_gy = 0u; g_eye.hist_rows = 0u;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS, FPostProcessHistogramReducePS */
static void ark_eye_rebuild_bg(void) {
    ark_eye_release_bg();
    if (!g_host.device || !g_eye.hist_bgl || !g_eye.hist_cb || !g_host.gbuf_dir_view || !g_host.clamp_sampler) return;
    uint32_t w = g_host.width ? g_host.width : 1280u;
    uint32_t h = g_host.height ? g_host.height : 720u;
    uint32_t gx = (w + 31u) / 32u;
    uint32_t gy = (h + 31u) / 32u;
    if (gx < 1u) gx = 1u;
    if (gy < 1u) gy = 1u;
    uint32_t rows = gx * gy;
    if (rows > 8192u) rows = 8192u;
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.mipLevelCount = 1; td.sampleCount = 1; td.dimension = WGPUTextureDimension_2D;
    td.format = WGPUTextureFormat_RGBA16Float;
    td.usage = WGPUTextureUsage_StorageBinding | WGPUTextureUsage_TextureBinding;
    td.size = (WGPUExtent3D){ 16u, rows, 1u };
    g_eye.hist_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (g_eye.hist_tex) g_eye.hist_view = g_api.wgpuTextureCreateView(g_eye.hist_tex, NULL);
    if (!g_eye.hist_view) return;
    g_eye.hist_gx = gx; g_eye.hist_gy = gy; g_eye.hist_rows = rows;
    WGPUBindGroupEntry he[3];
    for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; he[i] = init; }
    he[0].binding = 0;  he[0].buffer = g_eye.hist_cb; he[0].size = 23u * 16u;
    he[1].binding = 32; he[1].textureView = g_host.gbuf_dir_view;
    he[2].binding = 48; he[2].textureView = g_eye.hist_view;
    WGPUBindGroupDescriptor hbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    hbgd.layout = g_eye.hist_bgl; hbgd.entryCount = 3; hbgd.entries = he;
    g_eye.hist_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &hbgd);
    if (g_eye.red_bgl && g_eye.red_cb0 && g_eye.eye_view[0] && g_eye.eye_view[1]) {
        for (int i = 0; i < 2; i++) {
            WGPUBindGroupEntry rbe[4];
            for (uint32_t j = 0; j < 4u; j++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; rbe[j] = init; }
            rbe[0].binding = 0;  rbe[0].buffer = g_eye.red_cb0; rbe[0].size = 19u * 16u;
            rbe[1].binding = 16; rbe[1].sampler = g_host.clamp_sampler;
            rbe[2].binding = 32; rbe[2].textureView = g_eye.hist_view;
            rbe[3].binding = 33; rbe[3].textureView = g_eye.eye_view[i];
            WGPUBindGroupDescriptor rbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; rbgd.layout = g_eye.red_bgl; rbgd.entryCount = 4; rbgd.entries = rbe;
            g_eye.red_bg[i] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &rbgd);
        }
    }
    if (g_eye.red_vs_cb1) {
        float cb1[12] = { 1.0f, 1.0f, 0.0f, 0.0f,  1.0f, 2.0f / (float)rows, 0.0f, 0.0f,  1.0f, 1.0f, 1.0f, 1.0f };
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.red_vs_cb1, 0, cb1, sizeof(cb1));
    }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static void ark_eye_release(void) {
    ark_eye_release_bg();
    for (int i = 0; i < 2; i++) {
        if (g_eye.vs_bg[i]) g_api.wgpuBindGroupRelease(g_eye.vs_bg[i]);
        if (g_eye.red_bg[i]) g_api.wgpuBindGroupRelease(g_eye.red_bg[i]);
        if (g_eye.eye_view[i]) g_api.wgpuTextureViewRelease(g_eye.eye_view[i]);
        if (g_eye.eye_tex[i]) g_api.wgpuTextureRelease(g_eye.eye_tex[i]);
    }
    if (g_eye.fxaa_vs_bg) g_api.wgpuBindGroupRelease(g_eye.fxaa_vs_bg);
    if (g_eye.lut_vs_bg) g_api.wgpuBindGroupRelease(g_eye.lut_vs_bg);
    if (g_eye.sp_vs_bg) g_api.wgpuBindGroupRelease(g_eye.sp_vs_bg);
    if (g_eye.atmo_vs_bg) g_api.wgpuBindGroupRelease(g_eye.atmo_vs_bg);
    if (g_eye.dl_vs_bg) g_api.wgpuBindGroupRelease(g_eye.dl_vs_bg);
    if (g_eye.vs_bg_one) g_api.wgpuBindGroupRelease(g_eye.vs_bg_one);
    if (g_eye.lut_inst_vbo) g_api.wgpuBufferRelease(g_eye.lut_inst_vbo);
    if (g_eye.lut_vbo) g_api.wgpuBufferRelease(g_eye.lut_vbo);
    if (g_eye.ndc_vbo) g_api.wgpuBufferRelease(g_eye.ndc_vbo);
    if (g_eye.vs_preview_vbo) g_api.wgpuBufferRelease(g_eye.vs_preview_vbo);
    if (g_eye.vs_vbo) g_api.wgpuBufferRelease(g_eye.vs_vbo);
    if (g_eye.fxaa_vs_cb0) g_api.wgpuBufferRelease(g_eye.fxaa_vs_cb0);
    if (g_eye.lut_vs_cb0) g_api.wgpuBufferRelease(g_eye.lut_vs_cb0);
    if (g_eye.sp_vs_cb1) g_api.wgpuBufferRelease(g_eye.sp_vs_cb1);
    if (g_eye.sp_vs_cb0) g_api.wgpuBufferRelease(g_eye.sp_vs_cb0);
    if (g_eye.atmo_vs_cb1) g_api.wgpuBufferRelease(g_eye.atmo_vs_cb1);
    if (g_eye.dl_vs_cb1) g_api.wgpuBufferRelease(g_eye.dl_vs_cb1);
    if (g_eye.vs_cb1) g_api.wgpuBufferRelease(g_eye.vs_cb1);
    if (g_eye.vs_cb0) g_api.wgpuBufferRelease(g_eye.vs_cb0);
    if (g_eye.fxaa_vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.fxaa_vs_bgl);
    if (g_eye.lut_vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.lut_vs_bgl);
    if (g_eye.sp_vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.sp_vs_bgl);
    if (g_eye.dl_vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.dl_vs_bgl);
    if (g_eye.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.vs_bgl);
    if (g_eye.fxaa_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.fxaa_vs_shader);
    if (g_eye.lut_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.lut_vs_shader);
    if (g_eye.sp_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.sp_vs_shader);
    if (g_eye.dl_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.dl_vs_shader);
    if (g_eye.scr_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.scr_vs_shader);
    if (g_eye.pp_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.pp_vs_shader);
    if (g_eye.ds_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.ds_vs_shader);
    if (g_eye.bs_vs_shader) g_api.wgpuShaderModuleRelease(g_eye.bs_vs_shader);
    if (g_eye.vs_shader) g_api.wgpuShaderModuleRelease(g_eye.vs_shader);
    if (g_eye.eye_bg) g_api.wgpuBindGroupRelease(g_eye.eye_bg);
    if (g_eye.red_view) g_api.wgpuTextureViewRelease(g_eye.red_view);
    if (g_eye.red_tex) g_api.wgpuTextureRelease(g_eye.red_tex);
    if (g_eye.hist_view) g_api.wgpuTextureViewRelease(g_eye.hist_view);
    if (g_eye.hist_tex) g_api.wgpuTextureRelease(g_eye.hist_tex);
    if (g_eye.eye_cb0) g_api.wgpuBufferRelease(g_eye.eye_cb0);
    if (g_eye.red_cb0) g_api.wgpuBufferRelease(g_eye.red_cb0);
    if (g_eye.hist_cb) g_api.wgpuBufferRelease(g_eye.hist_cb);
    if (g_eye.eye_pipe) g_api.wgpuRenderPipelineRelease(g_eye.eye_pipe);
    if (g_eye.eye_pl) g_api.wgpuPipelineLayoutRelease(g_eye.eye_pl);
    if (g_eye.eye_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.eye_bgl);
    if (g_eye.eye_shader) g_api.wgpuShaderModuleRelease(g_eye.eye_shader);
    if (g_eye.red_vs_bg) g_api.wgpuBindGroupRelease(g_eye.red_vs_bg);
    if (g_eye.red_vs_cb1) g_api.wgpuBufferRelease(g_eye.red_vs_cb1);
    if (g_eye.red_pipe) g_api.wgpuRenderPipelineRelease(g_eye.red_pipe);
    if (g_eye.red_pl) g_api.wgpuPipelineLayoutRelease(g_eye.red_pl);
    if (g_eye.red_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.red_bgl);
    if (g_eye.red_shader) g_api.wgpuShaderModuleRelease(g_eye.red_shader);
    if (g_eye.hist_pipe) g_api.wgpuComputePipelineRelease(g_eye.hist_pipe);
    if (g_eye.hist_pl) g_api.wgpuPipelineLayoutRelease(g_eye.hist_pl);
    if (g_eye.hist_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.hist_bgl);
    if (g_eye.hist_shader) g_api.wgpuShaderModuleRelease(g_eye.hist_shader);
    if (g_eye.lut_bg) g_api.wgpuBindGroupRelease(g_eye.lut_bg);
    if (g_eye.lut_cb0) g_api.wgpuBufferRelease(g_eye.lut_cb0);
    if (g_eye.lut2_bg) g_api.wgpuBindGroupRelease(g_eye.lut2_bg);
    if (g_eye.lut2_cb0) g_api.wgpuBufferRelease(g_eye.lut2_cb0);
    if (g_eye.lut2_pipe) g_api.wgpuRenderPipelineRelease(g_eye.lut2_pipe);
    if (g_eye.lut2_pl) g_api.wgpuPipelineLayoutRelease(g_eye.lut2_pl);
    if (g_eye.lut2_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.lut2_bgl);
    if (g_eye.lut2_shader) g_api.wgpuShaderModuleRelease(g_eye.lut2_shader);
    if (g_eye.lut_strip_view) g_api.wgpuTextureViewRelease(g_eye.lut_strip_view);
    if (g_eye.lut_strip_tex) g_api.wgpuTextureRelease(g_eye.lut_strip_tex);
    if (g_eye.lut_slice_view) g_api.wgpuTextureViewRelease(g_eye.lut_slice_view);
    if (g_eye.lut_slice_tex) g_api.wgpuTextureRelease(g_eye.lut_slice_tex);
    if (g_eye.lut_pipe) g_api.wgpuRenderPipelineRelease(g_eye.lut_pipe);
    if (g_eye.lut_pl) g_api.wgpuPipelineLayoutRelease(g_eye.lut_pl);
    if (g_eye.lut_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.lut_bgl);
    if (g_eye.lut_shader) g_api.wgpuShaderModuleRelease(g_eye.lut_shader);
    memset(&g_eye, 0, sizeof(g_eye));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FLUTBlenderPS<1>, FLUTBlenderPS<2> */
static WGPUShaderModule ark_eye_build_lut_shader(
    const char *path, const char *name, const char *entry, uint32_t *out_len, uint32_t *out_ops
) {
    uint8_t *dx = NULL; size_t dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, name, &dx, &dlen) != 0 || !dx) return NULL;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = entry; bm.preserve_cb_layout = 1;
    char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
    int rc = ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err));
    free(dx);
    if (rc != 0 || !wgsl) { if (wgsl) free(wgsl); return NULL; }
    const char *needle = "@location(2) in2: vec4<f32>";
    const char *rep = "@location(2) @interpolate(flat) in2: vec4<f32>";
    char *hit = strstr(wgsl, needle);
    size_t extra = hit ? (strlen(rep) - strlen(needle)) : 0u;
    size_t flen = strlen(wgsl) + extra + 1u;
    WGPUShaderModule mod = NULL;
    char *full = (char *)malloc(flen);
    if (full) {
        if (hit) {
            size_t pre = (size_t)(hit - wgsl);
            memcpy(full, wgsl, pre);
            memcpy(full + pre, rep, strlen(rep));
            strcpy(full + pre + strlen(rep), hit + strlen(needle));
        } else {
            strcpy(full, wgsl);
        }
        WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(full);
        WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
        mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
        free(full);
    }
    free(wgsl);
    if (out_len) *out_len = (uint32_t)dlen;
    if (out_ops) *out_ops = (uint32_t)info.num_instrs;
    return mod;
}

/* Loads Wildcard's real cooked FPostProcessTonemapVS (1312B DXBC, 27 SM5 ops) and builds its
 * @group(1) eye-adaptation + vignette + DrawRectangleResources bind groups so Pass 3 (Tonemap)
 * and Pass 2.9 (BloomSetup) read live GPU FPostProcessEyeAdaptationPS output directly.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessTonemapVS */
static void ark_eye_tonemap_vs_init(void) {
    if (g_eye.vs_bgl || !g_host.device) return;
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.mipLevelCount = 1; td.sampleCount = 1; td.dimension = WGPUTextureDimension_2D;
    td.format = WGPUTextureFormat_RGBA16Float;
    td.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    td.size = (WGPUExtent3D){ 1u, 1u, 1u };
    for (int i = 0; i < 2; i++) {
        if (!g_eye.eye_tex[i]) {
            g_eye.eye_tex[i] = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
            if (g_eye.eye_tex[i]) g_eye.eye_view[i] = g_api.wgpuTextureCreateView(g_eye.eye_tex[i], NULL);
        }
    }
    WGPUBindGroupLayoutEntry ve[3];
    for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ve[i] = init; ve[i].visibility = WGPUShaderStage_Vertex; }
    ve[0].binding = 0;  ve[0].buffer.type = WGPUBufferBindingType_Uniform;
    ve[1].binding = 1;  ve[1].buffer.type = WGPUBufferBindingType_Uniform;
    ve[2].binding = 32; ve[2].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; ve[2].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor vbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; vbgld.entryCount = 3; vbgld.entries = ve;
    g_eye.vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &vbgld);
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bd.size = 34u * 16u; g_eye.vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 3u * 16u;  g_eye.vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (g_eye.vs_cb1) {
        float cb1[12] = { 1.0f, 1.0f, 0.0f, 0.0f,  1.0f, 1.0f, 0.0f, 0.0f,  1.0f, 1.0f, 1.0f, 1.0f };
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.vs_cb1, 0, cb1, sizeof(cb1));
    }
    WGPUBufferDescriptor vbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    vbd.size = 3u * 8u * sizeof(float); vbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    g_eye.vs_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
    g_eye.vs_preview_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
    if (g_eye.vs_vbo && g_eye.vs_preview_vbo) {
        float tri[24] = {
            0.0f, 0.0f, 0.0f, 1.0f,  0.0f, 0.0f, 0.0f, 0.0f,
            2.0f, 0.0f, 0.0f, 1.0f,  2.0f, 0.0f, 0.0f, 0.0f,
            0.0f, 2.0f, 0.0f, 1.0f,  0.0f, 2.0f, 0.0f, 0.0f,
        };
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.vs_vbo, 0, tri, sizeof(tri));
        tri[2] = 0.9999f; tri[10] = 0.9999f; tri[18] = 0.9999f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.vs_preview_vbo, 0, tri, sizeof(tri));
    }
    if (g_eye.vs_bgl && g_eye.vs_cb0 && g_eye.vs_cb1) {
        for (int i = 0; i < 3; i++) {
            WGPUTextureView tv = (i < 2) ? g_eye.eye_view[i] : g_host.default_white_view;
            if (!tv) continue;
            WGPUBindGroupEntry be[3];
            for (uint32_t j = 0; j < 3u; j++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[j] = init; }
            be[0].binding = 0;  be[0].buffer = g_eye.vs_cb0; be[0].size = 34u * 16u;
            be[1].binding = 1;  be[1].buffer = g_eye.vs_cb1; be[1].size = 3u * 16u;
            be[2].binding = 32; be[2].textureView = tv;
            WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_eye.vs_bgl; bgd.entryCount = 3; bgd.entries = be;
            WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
            if (i < 2) g_eye.vs_bg[i] = bg; else g_eye.vs_bg_one = bg;
        }
    }
    char root[512];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    char path[600];
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);
    uint8_t *dx = NULL; size_t dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FPostProcessTonemapVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_tm_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 0; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessTonemapVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
            }
            free(wgsl);
        }
        free(dx);
    }
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FPostProcessBloomSetupVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_bloom_setup_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 1; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.bs_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.bs_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessBloomSetupVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
            }
            free(wgsl);
        }
        free(dx);
    }
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FPostProcessDownsampleVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_downsample_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 1; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.ds_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.ds_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessDownsampleVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
            }
            free(wgsl);
        }
        free(dx);
    }
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FPostProcessVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_pp_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 1; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.pp_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.pp_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
            }
            free(wgsl);
        }
        free(dx);
    }
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FScreenVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_screen_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 1; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.scr_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.scr_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FScreenVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
            }
            free(wgsl);
        }
        free(dx);
    }
    /* 43rd live DXBC shader: TDeferredLightVS<false> (768B, 12 SM5 ops) for TDeferredLightPS & TAtmosphericFogPS */
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "TDeferredLightVS<false>", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_dl_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 0; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.dl_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.dl_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded TDeferredLightVS<false> (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
                WGPUBindGroupLayoutEntry de[2];
                for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; de[i] = init; de[i].visibility = WGPUShaderStage_Vertex; de[i].binding = i; de[i].buffer.type = WGPUBufferBindingType_Uniform; }
                WGPUBindGroupLayoutDescriptor dbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; dbgld.entryCount = 2; dbgld.entries = de;
                g_eye.dl_vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &dbgld);
                WGPUBufferDescriptor dbd = WGPU_BUFFER_DESCRIPTOR_INIT; dbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst; dbd.size = 35u * 16u;
                g_eye.dl_vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &dbd);
                g_eye.atmo_vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &dbd);
                if (g_eye.dl_vs_bgl && g_eye.vs_cb1 && g_eye.dl_vs_cb1 && g_eye.atmo_vs_cb1) {
                    WGPUBindGroupEntry be[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
                    be[0].binding = 0; be[0].buffer = g_eye.vs_cb1; be[0].size = 3u * 16u;
                    be[1].binding = 1; be[1].buffer = g_eye.dl_vs_cb1; be[1].size = 35u * 16u;
                    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_eye.dl_vs_bgl; bgd.entryCount = 2; bgd.entries = be;
                    g_eye.dl_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
                    be[1].buffer = g_eye.atmo_vs_cb1;
                    g_eye.atmo_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
                }
            }
            free(wgsl);
        }
        free(dx);
    }
    /* 44th live DXBC shader: FShadowProjectionVS (428B, 6 SM5 ops) for FShadowProjectionPS3false */
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FShadowProjectionVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_shproj_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 0; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.sp_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.sp_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FShadowProjectionVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
                WGPUBindGroupLayoutEntry se[2];
                for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; se[i] = init; se[i].visibility = WGPUShaderStage_Vertex; se[i].binding = i; se[i].buffer.type = WGPUBufferBindingType_Uniform; }
                WGPUBindGroupLayoutDescriptor sbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; sbgld.entryCount = 2; sbgld.entries = se;
                g_eye.sp_vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sbgld);
                WGPUBufferDescriptor sbd = WGPU_BUFFER_DESCRIPTOR_INIT; sbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
                sbd.size = 16u; g_eye.sp_vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &sbd);
                sbd.size = 64u; g_eye.sp_vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &sbd);
                WGPUBufferDescriptor nvbd = WGPU_BUFFER_DESCRIPTOR_INIT; nvbd.size = 3u * 16u; nvbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
                g_eye.ndc_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &nvbd);
                if (g_eye.sp_vs_cb0 && g_eye.sp_vs_cb1 && g_eye.ndc_vbo) {
                    float c0[4] = { 0.0f, 0.0f, 0.0f, 1.0f };
                    float c1[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
                    float ndc[12] = { -1.0f, -1.0f, 0.0f, 1.0f,  3.0f, -1.0f, 0.0f, 1.0f,  -1.0f, 3.0f, 0.0f, 1.0f };
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.sp_vs_cb0, 0, c0, sizeof(c0));
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.sp_vs_cb1, 0, c1, sizeof(c1));
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.ndc_vbo, 0, ndc, sizeof(ndc));
                    WGPUBindGroupEntry be[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
                    be[0].binding = 0; be[0].buffer = g_eye.sp_vs_cb0; be[0].size = 16u;
                    be[1].binding = 1; be[1].buffer = g_eye.sp_vs_cb1; be[1].size = 64u;
                    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_eye.sp_vs_bgl; bgd.entryCount = 2; bgd.entries = be;
                    g_eye.sp_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
                }
            }
            free(wgsl);
        }
        free(dx);
    }
    /* 45th live DXBC shader: FWriteToSliceVS (504B, 5 SM5 ops) for FLUTBlenderPS<1> & FLUTBlenderPS<2> */
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FWriteToSliceVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_lut_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 0; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            const char *needle = "@location(2) out2: vec4<f32>";
            const char *rep = "@location(2) @interpolate(flat) out2: vec4<f32>";
            char *hit = strstr(wgsl, needle);
            size_t flen = strlen(wgsl) + (hit ? (strlen(rep) - strlen(needle)) : 0u) + 1u;
            char *full = (char *)malloc(flen);
            if (full) {
                if (hit) {
                    size_t pre = (size_t)(hit - wgsl);
                    memcpy(full, wgsl, pre); memcpy(full + pre, rep, strlen(rep)); strcpy(full + pre + strlen(rep), hit + strlen(needle));
                } else {
                    strcpy(full, wgsl);
                }
                WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(full);
                WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
                g_eye.lut_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
                free(full);
            }
            if (g_eye.lut_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FWriteToSliceVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
                WGPUBindGroupLayoutEntry le = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
                le.binding = 0; le.visibility = WGPUShaderStage_Vertex; le.buffer.type = WGPUBufferBindingType_Uniform;
                WGPUBindGroupLayoutDescriptor lbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; lbgld.entryCount = 1; lbgld.entries = &le;
                g_eye.lut_vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &lbgld);
                WGPUBufferDescriptor lbd = WGPU_BUFFER_DESCRIPTOR_INIT; lbd.size = 16u; lbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
                g_eye.lut_vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &lbd);
                WGPUBufferDescriptor lvbd = WGPU_BUFFER_DESCRIPTOR_INIT; lvbd.size = 3u * 32u; lvbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
                g_eye.lut_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &lvbd);
                WGPUBufferDescriptor libd = WGPU_BUFFER_DESCRIPTOR_INIT; libd.size = 16u * 16u; libd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
                g_eye.lut_inst_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &libd);
                if (g_eye.lut_vs_bgl && g_eye.lut_vs_cb0 && g_eye.lut_vbo && g_eye.lut_inst_vbo) {
                    float c0[4] = { 1.0f, 1.0f, 0.0f, 0.0f };
                    float ltri[24] = {
                        -1.0f, -1.0f, 0.0f, 1.0f,  0.0f,  1.0f, 0.0f, 0.0f,
                         3.0f, -1.0f, 0.0f, 1.0f,  2.0f,  1.0f, 0.0f, 0.0f,
                        -1.0f,  3.0f, 0.0f, 1.0f,  0.0f, -1.0f, 0.0f, 0.0f,
                    };
                    uint32_t insts[16 * 4]; memset(insts, 0, sizeof(insts));
                    for (uint32_t z = 0u; z < 16u; z++) insts[z * 4u] = z;
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.lut_vs_cb0, 0, c0, sizeof(c0));
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.lut_vbo, 0, ltri, sizeof(ltri));
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.lut_inst_vbo, 0, insts, sizeof(insts));
                    WGPUBindGroupEntry be = WGPU_BIND_GROUP_ENTRY_INIT;
                    be.binding = 0; be.buffer = g_eye.lut_vs_cb0; be.size = 16u;
                    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_eye.lut_vs_bgl; bgd.entryCount = 1; bgd.entries = &be;
                    g_eye.lut_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
                }
            }
            free(wgsl);
        }
        free(dx);
    }
    /* 60th live DXBC shader: FFXAAVS (780B, 12 SM5 ops) for FPostProcessAntiAliasingPS3 */
    dx = NULL; dlen = 0;
    if (ark_dxbc_find_in_global_cache(path, "FFXAAVS", &dx, &dlen) == 0 && dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
        bm.entry_name = "vs_fxaa_dxbc"; bm.preserve_cb_layout = 1;
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 0; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.fxaa_vs_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            if (g_eye.fxaa_vs_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FFXAAVS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)dlen, (unsigned)info.num_instrs);
                WGPUBindGroupLayoutEntry fe[2];
                for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; fe[i] = init; fe[i].visibility = WGPUShaderStage_Vertex; fe[i].binding = i; fe[i].buffer.type = WGPUBufferBindingType_Uniform; }
                WGPUBindGroupLayoutDescriptor fbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; fbgld.entryCount = 2; fbgld.entries = fe;
                g_eye.fxaa_vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &fbgld);
                WGPUBufferDescriptor fbd = WGPU_BUFFER_DESCRIPTOR_INIT; fbd.size = 19u * 16u; fbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
                g_eye.fxaa_vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &fbd);
                if (g_eye.fxaa_vs_bgl && g_eye.fxaa_vs_cb0 && g_eye.vs_cb1) {
                    WGPUBindGroupEntry be[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
                    be[0].binding = 0; be[0].buffer = g_eye.fxaa_vs_cb0; be[0].size = 19u * 16u;
                    be[1].binding = 1; be[1].buffer = g_eye.vs_cb1;      be[1].size = 3u * 16u;
                    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_eye.fxaa_vs_bgl; bgd.entryCount = 2; bgd.entries = be;
                    g_eye.fxaa_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
                }
            }
            free(wgsl);
        }
        free(dx);
    }
}

/* Updates TDeferredLightVS<false> cb1[32..34] (ScreenToTranslatedWorld) for both renderer Y-up
 * (TDeferredLightPS) and UE4 Z-up (TAtmosphericFogPS) view rays.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightVS<false> */
static void ark_eye_update_dl_vs(const float *inv_vp, float camx, float camy, float camz) {
    if (!g_eye.dl_vs_cb1 && !g_eye.atmo_vs_cb1) return;
    float r[3][3];
    const float xs[3] = { 0.0f, 1.0f, 0.0f };
    const float ys[3] = { 0.0f, 0.0f, 1.0f };
    for (int k = 0; k < 3; k++) {
        float x = xs[k], y = ys[k];
        float wx = inv_vp[0]*x + inv_vp[4]*y + inv_vp[8]  + inv_vp[12];
        float wy = inv_vp[1]*x + inv_vp[5]*y + inv_vp[9]  + inv_vp[13];
        float wz = inv_vp[2]*x + inv_vp[6]*y + inv_vp[10] + inv_vp[14];
        float ww = inv_vp[3]*x + inv_vp[7]*y + inv_vp[11] + inv_vp[15];
        float inv_w = (fabsf(ww) > 1e-8f) ? (1.0f / ww) : 1.0f;
        r[k][0] = wx * inv_w - camx;
        r[k][1] = wy * inv_w - camy;
        r[k][2] = wz * inv_w - camz;
    }
    float dx[3] = { r[1][0] - r[0][0], r[1][1] - r[0][1], r[1][2] - r[0][2] };
    float dy[3] = { r[2][0] - r[0][0], r[2][1] - r[0][1], r[2][2] - r[0][2] };
    float cb[35 * 4]; memset(cb, 0, sizeof(cb));
    cb[32*4+0] = dx[0];   cb[32*4+1] = dx[1];   cb[32*4+2] = dx[2];
    cb[33*4+0] = dy[0];   cb[33*4+1] = dy[1];   cb[33*4+2] = dy[2];
    cb[34*4+0] = r[0][0]; cb[34*4+1] = r[0][1]; cb[34*4+2] = r[0][2];
    if (g_eye.dl_vs_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.dl_vs_cb1, 0, cb, sizeof(cb));
    cb[32*4+0] = dx[0];   cb[32*4+1] = dx[2];   cb[32*4+2] = dx[1];
    cb[33*4+0] = dy[0];   cb[33*4+1] = dy[2];   cb[33*4+2] = dy[1];
    cb[34*4+0] = r[0][0]; cb[34*4+1] = r[0][2]; cb[34*4+2] = r[0][1];
    if (g_eye.atmo_vs_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.atmo_vs_cb1, 0, cb, sizeof(cb));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessTonemapVS */
static WGPUBindGroup ark_eye_vs_bg(int force_one) {
    if (!g_eye.vs_bg_one && g_eye.vs_bgl && g_eye.vs_cb0 && g_eye.vs_cb1 && g_host.default_white_view) {
        WGPUBindGroupEntry be[3];
        for (uint32_t j = 0; j < 3u; j++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[j] = init; }
        be[0].binding = 0;  be[0].buffer = g_eye.vs_cb0; be[0].size = 34u * 16u;
        be[1].binding = 1;  be[1].buffer = g_eye.vs_cb1; be[1].size = 3u * 16u;
        be[2].binding = 32; be[2].textureView = g_host.default_white_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = g_eye.vs_bgl; bgd.entryCount = 3; bgd.entries = be;
        g_eye.vs_bg_one = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    }
    if (!force_one && g_eye.frames > 0u && g_eye.vs_bg[g_eye.ping & 1u]) return g_eye.vs_bg[g_eye.ping & 1u];
    return g_eye.vs_bg_one ? g_eye.vs_bg_one : g_eye.vs_bg[0];
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessTonemapVS, FFXAAVS */
static void ark_eye_update_tonemap_vs(uint32_t w, uint32_t h) {
    if (!g_eye.vs_cb0 || w == 0u || h == 0u) return;
    float fw = (float)w, fh = (float)h;
    float cb0[34 * 4]; memset(cb0, 0, sizeof(cb0));
    cb0[0 * 4 + 0]  = fw; cb0[0 * 4 + 1] = fh; cb0[0 * 4 + 2] = 1.0f / fw; cb0[0 * 4 + 3] = 1.0f / fh;
    cb0[14 * 4 + 1] = 1.0f / fw; cb0[14 * 4 + 2] = fh;
    cb0[16 * 4 + 0] = fw * 0.5f; cb0[16 * 4 + 1] = fh * 0.5f; cb0[16 * 4 + 2] = fw * 0.5f; cb0[16 * 4 + 3] = fh * 0.5f;
    cb0[33 * 4 + 0] = 1.0f; cb0[33 * 4 + 1] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.vs_cb0, 0, cb0, sizeof(cb0));
    if (g_eye.fxaa_vs_cb0) {
        float fcb[19 * 4]; memset(fcb, 0, sizeof(fcb));
        fcb[18 * 4 + 0] = 1.0f / fw;
        fcb[18 * 4 + 1] = 1.0f / fh;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.fxaa_vs_cb0, 0, fcb, sizeof(fcb));
    }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static void ark_eye_init(void) {
    if (g_eye.inited || !g_host.device || !g_host.clamp_sampler) return;
    g_eye.inited = 1;
    char root[512];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    char path[600];
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);

    /* Create fixed-size reduce & eye-adaptation targets: 16x2 red_tex, 2x 1x1 eye_tex ping-pong
     * (16 x hist_rows storage texture hist_tex is created dynamically in ark_eye_rebuild_bg for active viewport size). */
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.mipLevelCount = 1; td.sampleCount = 1; td.dimension = WGPUTextureDimension_2D;
    td.format = WGPUTextureFormat_RGBA16Float;
    td.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    td.size = (WGPUExtent3D){ 16u, 2u, 1u };
    g_eye.red_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (g_eye.red_tex) g_eye.red_view = g_api.wgpuTextureCreateView(g_eye.red_tex, NULL);
    td.size = (WGPUExtent3D){ 1u, 1u, 1u };
    for (int i = 0; i < 2; i++) {
        if (!g_eye.eye_tex[i]) {
            g_eye.eye_tex[i] = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
            if (g_eye.eye_tex[i]) g_eye.eye_view[i] = g_api.wgpuTextureCreateView(g_eye.eye_tex[i], NULL);
        }
    }
    if (!g_eye.red_view || !g_eye.eye_view[0] || !g_eye.eye_view[1]) return;

    /* 1. 62nd live cooked DXBC shader: FPostProcessHistogramCS (2124B, 83 SM5 ops, cs_5_0 TGSM compute) */
    {
        uint8_t *h_dx = NULL; size_t h_len = 0;
        if (ark_dxbc_find_in_global_cache(path, "FPostProcessHistogramCS", &h_dx, &h_len) == 0 && h_dx) {
            ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "cs_hist_dxbc"; bm.preserve_cb_layout = 1;
            char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
            int rc = ark_dxbc_to_wgsl(h_dx, h_len, &bm, &wgsl, &info, err, sizeof(err));
            free(h_dx);
            if (rc == 0 && wgsl) {
                WGPUShaderSourceWGSL hwg = WGPU_SHADER_SOURCE_WGSL_INIT; hwg.code = sv(wgsl);
                WGPUShaderModuleDescriptor hsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; hsmd.nextInChain = &hwg.chain;
                g_eye.hist_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &hsmd);
                free(wgsl);
            }
            if (g_eye.hist_shader) {
                fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessHistogramCS (%uB DXBC, %u SM5 ops)\n",
                        (unsigned)h_len, (unsigned)info.num_instrs);
                WGPUBindGroupLayoutEntry he[3];
                for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; he[i] = init; he[i].visibility = WGPUShaderStage_Compute; }
                he[0].binding = 0;  he[0].buffer.type = WGPUBufferBindingType_Uniform;
                he[1].binding = 32; he[1].texture.sampleType = WGPUTextureSampleType_Float; he[1].texture.viewDimension = WGPUTextureViewDimension_2D;
                he[2].binding = 48; he[2].storageTexture.access = WGPUStorageTextureAccess_WriteOnly; he[2].storageTexture.format = WGPUTextureFormat_RGBA16Float; he[2].storageTexture.viewDimension = WGPUTextureViewDimension_2D;
                WGPUBindGroupLayoutDescriptor hbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; hbgld.entryCount = 3; hbgld.entries = he;
                g_eye.hist_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &hbgld);
                WGPUPipelineLayoutDescriptor hpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; hpld.bindGroupLayoutCount = 1; hpld.bindGroupLayouts = &g_eye.hist_bgl;
                g_eye.hist_pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &hpld);
                WGPUBufferDescriptor hbd = WGPU_BUFFER_DESCRIPTOR_INIT; hbd.size = 23u * 16u; hbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
                g_eye.hist_cb = g_api.wgpuDeviceCreateBuffer(g_host.device, &hbd);
                WGPUComputePipelineDescriptor cpd = WGPU_COMPUTE_PIPELINE_DESCRIPTOR_INIT;
                cpd.layout = g_eye.hist_pl; cpd.compute.module = g_eye.hist_shader; cpd.compute.entryPoint = sv("cs_hist_dxbc");
                g_eye.hist_pipe = g_api.wgpuDeviceCreateComputePipeline(g_host.device, &cpd);
            }
        }
    }

    /* 2. Real cooked UE 4.5 DXBC FPostProcessHistogramReducePS (22 SM5 ops) + FPostProcessVS */
    uint8_t *r_dx = NULL; size_t r_len = 0;
    if (g_eye.pp_vs_shader && g_eye.vs_bgl && ark_dxbc_find_in_global_cache(path, "FPostProcessHistogramReducePS", &r_dx, &r_len) == 0 && r_dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_hr_dxbc"; bm.preserve_cb_layout = 1;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        int rc = ark_dxbc_to_wgsl(r_dx, r_len, &bm, &wgsl, &info, err, sizeof(err));
        free(r_dx);
        if (rc == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.red_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            free(wgsl);
        }
        if (g_eye.red_shader) {
            fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessHistogramReducePS (%uB DXBC, %u SM5 ops)\n",
                    (unsigned)r_len, (unsigned)info.num_instrs);
            WGPUBindGroupLayoutEntry re[4];
            for (uint32_t i = 0; i < 4u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; re[i] = init; re[i].visibility = WGPUShaderStage_Fragment; }
            re[0].binding = 0;  re[0].buffer.type = WGPUBufferBindingType_Uniform;
            re[1].binding = 16; re[1].sampler.type = WGPUSamplerBindingType_Filtering;
            re[2].binding = 32; re[2].texture.sampleType = WGPUTextureSampleType_Float; re[2].texture.viewDimension = WGPUTextureViewDimension_2D;
            re[3].binding = 33; re[3].texture.sampleType = WGPUTextureSampleType_Float; re[3].texture.viewDimension = WGPUTextureViewDimension_2D;
            WGPUBindGroupLayoutDescriptor rbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; rbgld.entryCount = 4; rbgld.entries = re;
            g_eye.red_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &rbgld);
            WGPUBindGroupLayout rbgls[2] = { g_eye.red_bgl, g_eye.vs_bgl };
            WGPUPipelineLayoutDescriptor rpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; rpld.bindGroupLayoutCount = 2u; rpld.bindGroupLayouts = rbgls;
            g_eye.red_pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &rpld);
            WGPUBufferDescriptor rbd = WGPU_BUFFER_DESCRIPTOR_INIT; rbd.size = 19u * 16u; rbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_eye.red_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &rbd);
            WGPUVertexAttribute rva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
            WGPUVertexBufferLayout rvbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; rvbl.arrayStride = 32u; rvbl.stepMode = WGPUVertexStepMode_Vertex; rvbl.attributeCount = 2; rvbl.attributes = rva;
            WGPUColorTargetState rct = WGPU_COLOR_TARGET_STATE_INIT; rct.format = WGPUTextureFormat_RGBA16Float; rct.writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState rfs = WGPU_FRAGMENT_STATE_INIT; rfs.module = g_eye.red_shader; rfs.entryPoint = sv("fs_hr_dxbc"); rfs.targetCount = 1; rfs.targets = &rct;
            WGPURenderPipelineDescriptor rrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            rrpd.layout = g_eye.red_pl; rrpd.vertex.module = g_eye.pp_vs_shader; rrpd.vertex.entryPoint = sv("vs_pp_dxbc"); rrpd.vertex.bufferCount = 1; rrpd.vertex.buffers = &rvbl;
            rrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; rrpd.multisample.count = 1; rrpd.multisample.mask = 0xFFFFFFFFu; rrpd.fragment = &rfs;
            g_eye.red_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rrpd);
            WGPUBufferDescriptor rvbd = WGPU_BUFFER_DESCRIPTOR_INIT; rvbd.size = 3u * 16u; rvbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_eye.red_vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &rvbd);
            if (g_eye.red_vs_cb1 && g_eye.vs_bgl && g_eye.vs_cb0 && g_host.default_white_view) {
                WGPUBindGroupEntry rvbe[3];
                for (uint32_t j = 0; j < 3u; j++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; rvbe[j] = init; }
                rvbe[0].binding = 0;  rvbe[0].buffer = g_eye.vs_cb0;     rvbe[0].size = 34u * 16u;
                rvbe[1].binding = 1;  rvbe[1].buffer = g_eye.red_vs_cb1; rvbe[1].size = 3u * 16u;
                rvbe[2].binding = 32; rvbe[2].textureView = g_host.default_white_view;
                WGPUBindGroupDescriptor rvbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; rvbgd.layout = g_eye.vs_bgl; rvbgd.entryCount = 3; rvbgd.entries = rvbe;
                g_eye.red_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &rvbgd);
            }
        }
    }

    /* 3. Real cooked UE 4.5 DXBC FPostProcessEyeAdaptationPS (555 SM5 ops) + FPostProcessVS */
    uint8_t *e_dx = NULL; size_t e_len = 0;
    if (g_eye.pp_vs_shader && g_eye.vs_bgl && ark_dxbc_find_in_global_cache(path, "FPostProcessEyeAdaptationPS", &e_dx, &e_len) == 0 && e_dx) {
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_eye_dxbc"; bm.preserve_cb_layout = 1;
        char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
        int rc = ark_dxbc_to_wgsl(e_dx, e_len, &bm, &wgsl, &info, err, sizeof(err));
        free(e_dx);
        if (rc == 0 && wgsl) {
            WGPUShaderSourceWGSL w = WGPU_SHADER_SOURCE_WGSL_INIT; w.code = sv(wgsl);
            WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; smd.nextInChain = &w.chain;
            g_eye.eye_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
            free(wgsl);
        }
        if (g_eye.eye_shader) {
            fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessEyeAdaptationPS (%uB DXBC, %u SM5 ops)\n",
                    (unsigned)e_len, (unsigned)info.num_instrs);
            WGPUBindGroupLayoutEntry ee[2];
            for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ee[i] = init; ee[i].visibility = WGPUShaderStage_Fragment; }
            ee[0].binding = 0;  ee[0].buffer.type = WGPUBufferBindingType_Uniform;
            ee[1].binding = 32; ee[1].texture.sampleType = WGPUTextureSampleType_Float; ee[1].texture.viewDimension = WGPUTextureViewDimension_2D;
            WGPUBindGroupLayoutDescriptor ebgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; ebgld.entryCount = 2; ebgld.entries = ee;
            g_eye.eye_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &ebgld);
            WGPUBindGroupLayout ebgls[2] = { g_eye.eye_bgl, g_eye.vs_bgl };
            WGPUPipelineLayoutDescriptor epld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; epld.bindGroupLayoutCount = 2u; epld.bindGroupLayouts = ebgls;
            g_eye.eye_pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &epld);
            WGPUBufferDescriptor ebd = WGPU_BUFFER_DESCRIPTOR_INIT; ebd.size = 21u * 16u; ebd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_eye.eye_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ebd);
            WGPUVertexAttribute eva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
            WGPUVertexBufferLayout evbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; evbl.arrayStride = 32u; evbl.stepMode = WGPUVertexStepMode_Vertex; evbl.attributeCount = 2; evbl.attributes = eva;
            WGPUColorTargetState ect = WGPU_COLOR_TARGET_STATE_INIT; ect.format = WGPUTextureFormat_RGBA16Float; ect.writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState efs = WGPU_FRAGMENT_STATE_INIT; efs.module = g_eye.eye_shader; efs.entryPoint = sv("fs_eye_dxbc"); efs.targetCount = 1; efs.targets = &ect;
            WGPURenderPipelineDescriptor erpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            erpd.layout = g_eye.eye_pl; erpd.vertex.module = g_eye.pp_vs_shader; erpd.vertex.entryPoint = sv("vs_pp_dxbc"); erpd.vertex.bufferCount = 1; erpd.vertex.buffers = &evbl;
            erpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; erpd.multisample.count = 1; erpd.multisample.mask = 0xFFFFFFFFu; erpd.fragment = &efs;
            g_eye.eye_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &erpd);
            WGPUBindGroupEntry ebe[2];
            for (uint32_t j = 0; j < 2u; j++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; ebe[j] = init; }
            ebe[0].binding = 0;  ebe[0].buffer = g_eye.eye_cb0; ebe[0].size = 21u * 16u;
            ebe[1].binding = 32; ebe[1].textureView = g_eye.red_view;
            WGPUBindGroupDescriptor ebgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; ebgd.layout = g_eye.eye_bgl; ebgd.entryCount = 2; ebgd.entries = ebe;
            g_eye.eye_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &ebgd);
        }
    }

    /* 4. Real cooked UE 4.5 DXBC FLUTBlenderPS<1> & FLUTBlenderPS<2> + FWriteToSliceVS */
    if (g_eye.lut_vs_shader && g_eye.lut_vs_bgl) {
        WGPUVertexAttribute lva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
        WGPUVertexAttribute liva = { NULL, WGPUVertexFormat_Float32x4, 0u, 2u };
        WGPUVertexBufferLayout lvbls[2] = { WGPU_VERTEX_BUFFER_LAYOUT_INIT, WGPU_VERTEX_BUFFER_LAYOUT_INIT };
        lvbls[0].arrayStride = 32u; lvbls[0].stepMode = WGPUVertexStepMode_Vertex;   lvbls[0].attributeCount = 2; lvbls[0].attributes = lva;
        lvbls[1].arrayStride = 16u; lvbls[1].stepMode = WGPUVertexStepMode_Instance; lvbls[1].attributeCount = 1; lvbls[1].attributes = &liva;
        uint32_t l_len = 0, l_ops = 0;
        g_eye.lut_shader = ark_eye_build_lut_shader(path, "FLUTBlenderPS<1>", "fs_lut_dxbc", &l_len, &l_ops);
        if (g_eye.lut_shader) {
            fprintf(stderr, "[DXBC->WGSL] loaded FLUTBlenderPS<1> (%uB DXBC, %u SM5 ops)\n", l_len, l_ops);
            WGPUTextureDescriptor ltd = WGPU_TEXTURE_DESCRIPTOR_INIT;
            ltd.size = (WGPUExtent3D){ 16u, 16u, 1u }; ltd.mipLevelCount = 1; ltd.sampleCount = 1;
            ltd.dimension = WGPUTextureDimension_2D; ltd.format = WGPUTextureFormat_RGBA8Unorm;
            ltd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_CopySrc;
            g_eye.lut_slice_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &ltd);
            if (g_eye.lut_slice_tex) g_eye.lut_slice_view = g_api.wgpuTextureCreateView(g_eye.lut_slice_tex, NULL);
            WGPUBindGroupLayoutEntry le = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
            le.binding = 0; le.visibility = WGPUShaderStage_Fragment; le.buffer.type = WGPUBufferBindingType_Uniform;
            WGPUBindGroupLayoutDescriptor lbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; lbgld.entryCount = 1; lbgld.entries = &le;
            g_eye.lut_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &lbgld);
            WGPUBindGroupLayout lbgls[2] = { g_eye.lut_bgl, g_eye.lut_vs_bgl };
            WGPUPipelineLayoutDescriptor lpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; lpld.bindGroupLayoutCount = 2; lpld.bindGroupLayouts = lbgls;
            g_eye.lut_pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &lpld);
            WGPUBufferDescriptor lbd = WGPU_BUFFER_DESCRIPTOR_INIT; lbd.size = 33u * 16u; lbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_eye.lut_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &lbd);
            if (g_eye.lut_cb0) {
                float lcb[33 * 4]; memset(lcb, 0, sizeof(lcb));
                lcb[17 * 4 + 1] = 1.0f; lcb[27 * 4 + 0] = 1.0f;
                lcb[31 * 4 + 1] = 1.0f; lcb[31 * 4 + 2] = 1.0f; lcb[31 * 4 + 3] = 1.0f;
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.lut_cb0, 0, lcb, sizeof(lcb));
            }
            WGPUColorTargetState lct = WGPU_COLOR_TARGET_STATE_INIT; lct.format = WGPUTextureFormat_RGBA8Unorm; lct.writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState lfs = WGPU_FRAGMENT_STATE_INIT; lfs.module = g_eye.lut_shader; lfs.entryPoint = sv("fs_lut_dxbc"); lfs.targetCount = 1; lfs.targets = &lct;
            WGPURenderPipelineDescriptor lrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            lrpd.layout = g_eye.lut_pl; lrpd.vertex.module = g_eye.lut_vs_shader; lrpd.vertex.entryPoint = sv("vs_lut_dxbc");
            lrpd.vertex.bufferCount = 2; lrpd.vertex.buffers = lvbls;
            lrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; lrpd.multisample.count = 1; lrpd.multisample.mask = 0xFFFFFFFFu; lrpd.fragment = &lfs;
            g_eye.lut_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &lrpd);
            WGPUBindGroupEntry lbe = WGPU_BIND_GROUP_ENTRY_INIT;
            lbe.binding = 0; lbe.buffer = g_eye.lut_cb0; lbe.size = 33u * 16u;
            WGPUBindGroupDescriptor lbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; lbgd.layout = g_eye.lut_bgl; lbgd.entryCount = 1; lbgd.entries = &lbe;
            g_eye.lut_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &lbgd);
        }
        uint32_t l2_len = 0, l2_ops = 0;
        g_eye.lut2_shader = ark_eye_build_lut_shader(path, "FLUTBlenderPS<2>", "fs_lut2_dxbc", &l2_len, &l2_ops);
        if (g_eye.lut2_shader && g_eye.lut_slice_view) {
            fprintf(stderr, "[DXBC->WGSL] loaded FLUTBlenderPS<2> (%uB DXBC, %u SM5 ops)\n", l2_len, l2_ops);
            WGPUTextureDescriptor std2 = WGPU_TEXTURE_DESCRIPTOR_INIT;
            std2.size = (WGPUExtent3D){ 256u, 16u, 1u }; std2.mipLevelCount = 1; std2.sampleCount = 1;
            std2.dimension = WGPUTextureDimension_2D; std2.format = WGPUTextureFormat_RGBA8Unorm;
            std2.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
            g_eye.lut_strip_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &std2);
            if (g_eye.lut_strip_tex) g_eye.lut_strip_view = g_api.wgpuTextureCreateView(g_eye.lut_strip_tex, NULL);
            WGPUBindGroupLayoutEntry l2e[3];
            for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; l2e[i] = init; l2e[i].visibility = WGPUShaderStage_Fragment; }
            l2e[0].binding = 0;  l2e[0].buffer.type = WGPUBufferBindingType_Uniform;
            l2e[1].binding = 16; l2e[1].sampler.type = WGPUSamplerBindingType_Filtering;
            l2e[2].binding = 32; l2e[2].texture.sampleType = WGPUTextureSampleType_Float; l2e[2].texture.viewDimension = WGPUTextureViewDimension_2D;
            WGPUBindGroupLayoutDescriptor l2bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; l2bgld.entryCount = 3; l2bgld.entries = l2e;
            g_eye.lut2_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &l2bgld);
            WGPUBindGroupLayout l2bgls[2] = { g_eye.lut2_bgl, g_eye.lut_vs_bgl };
            WGPUPipelineLayoutDescriptor l2pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; l2pld.bindGroupLayoutCount = 2; l2pld.bindGroupLayouts = l2bgls;
            g_eye.lut2_pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &l2pld);
            WGPUBufferDescriptor l2bd = WGPU_BUFFER_DESCRIPTOR_INIT; l2bd.size = 33u * 16u; l2bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_eye.lut2_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &l2bd);
            if (g_eye.lut2_cb0) {
                float lcb[33 * 4]; memset(lcb, 0, sizeof(lcb));
                lcb[17 * 4 + 1] = 1.0f; lcb[28 * 4 + 0] = 1.0f;
                lcb[31 * 4 + 1] = 1.0f; lcb[31 * 4 + 2] = 1.0f; lcb[31 * 4 + 3] = 1.0f;
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.lut2_cb0, 0, lcb, sizeof(lcb));
            }
            WGPUColorTargetState l2ct = WGPU_COLOR_TARGET_STATE_INIT; l2ct.format = WGPUTextureFormat_RGBA8Unorm; l2ct.writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState l2fs = WGPU_FRAGMENT_STATE_INIT; l2fs.module = g_eye.lut2_shader; l2fs.entryPoint = sv("fs_lut2_dxbc"); l2fs.targetCount = 1; l2fs.targets = &l2ct;
            WGPURenderPipelineDescriptor l2rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            l2rpd.layout = g_eye.lut2_pl; l2rpd.vertex.module = g_eye.lut_vs_shader; l2rpd.vertex.entryPoint = sv("vs_lut_dxbc");
            l2rpd.vertex.bufferCount = 2; l2rpd.vertex.buffers = lvbls;
            l2rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; l2rpd.multisample.count = 1; l2rpd.multisample.mask = 0xFFFFFFFFu; l2rpd.fragment = &l2fs;
            g_eye.lut2_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &l2rpd);
            if (g_eye.lut_strip_view) {
                WGPUBindGroupEntry l2be[3];
                for (uint32_t j = 0; j < 3u; j++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; l2be[j] = init; }
                l2be[0].binding = 0;  l2be[0].buffer = g_eye.lut2_cb0; l2be[0].size = 33u * 16u;
                l2be[1].binding = 16; l2be[1].sampler = g_host.clamp_sampler;
                l2be[2].binding = 32; l2be[2].textureView = g_eye.lut_strip_view;
                WGPUBindGroupDescriptor l2bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; l2bgd.layout = g_eye.lut2_bgl; l2bgd.entryCount = 3; l2bgd.entries = l2be;
                g_eye.lut2_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &l2bgd);
            }
        }
    }
    ark_eye_rebuild_bg();
}

/* Uploads cooked 256x16 ColorLookupTable strip to GPU for FLUTBlenderPS<2> (or CPU fallback when no cache).
 * @derived PrimalEarth/Effects/PostProcess/t_colorenhance_lut.uasset, FLUTBlenderPS<2> */
static void ark_eye_set_lut_strip(const uint8_t *lut_rgba, size_t lut_len, uint32_t lut_w, uint32_t lut_h) {
    if (!lut_rgba || lut_w != 256u || lut_h != 16u || lut_len < (size_t)256u * 16u * 4u) return;
    if (g_eye.lut_strip_tex && g_eye.lut2_pipe && g_eye.lut2_bg) {
        WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        dst.texture = g_eye.lut_strip_tex; dst.aspect = WGPUTextureAspect_All;
        WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
        lay.bytesPerRow = 256u * 4u; lay.rowsPerImage = 16u;
        WGPUExtent3D ext = { 256u, 16u, 1u };
        g_api.wgpuQueueWriteTexture(g_host.queue, &dst, lut_rgba, 256u * 16u * 4u, &lay, &ext);
        g_eye.lut_has_strip = 1;
        g_eye.lut_done = 0;
        return;
    }
    if (!g_host.lut_3d_tex) return;
    uint8_t lut3d[16 * 16 * 16 * 4];
    for (uint32_t b = 0; b < 16u; b++) {
        for (uint32_t g = 0; g < 16u; g++) {
            for (uint32_t r = 0; r < 16u; r++) {
                size_t si = ((size_t)g * 256u + (size_t)(b * 16u + r)) * 4u;
                size_t di = ((size_t)(b * 16u + g) * 16u + (size_t)r) * 4u;
                lut3d[di + 0u] = lut_rgba[si + 0u]; lut3d[di + 1u] = lut_rgba[si + 1u];
                lut3d[di + 2u] = lut_rgba[si + 2u]; lut3d[di + 3u] = 255u;
            }
        }
    }
    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    dst.texture = g_host.lut_3d_tex; dst.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
    lay.bytesPerRow = 16u * 4u; lay.rowsPerImage = 16u;
    WGPUExtent3D ext = { 16, 16, 16 };
    g_api.wgpuQueueWriteTexture(g_host.queue, &dst, lut3d, sizeof(lut3d), &lay, &ext);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessVS */
static WGPUShaderModule ark_eye_pp_vs_shader(void) { return g_eye.pp_vs_shader; }
/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessVS */
static WGPUBindGroupLayout ark_eye_vs_bgl(void) { return g_eye.vs_bgl; }

/* @derived ShooterGame.exe FRCPassPostProcessHistogram::Process, FRCPassPostProcessEyeAdaptation::ComputeEyeAdaptationParamsValue */
static void ark_eye_update_cb(const float *eye_params3, float camx, float camy, float camz) {
    if (!g_eye.hist_cb || !g_eye.red_cb0 || !g_eye.eye_cb0) return;
    float dx = camx - g_eye.last_cam[0], dy = camy - g_eye.last_cam[1], dz = camz - g_eye.last_cam[2];
    int cam_cut = (g_eye.frames == 0u || (dx * dx + dy * dy + dz * dz) > 4.0f) ? 1 : 0;
    g_eye.last_cam[0] = camx; g_eye.last_cam[1] = camy; g_eye.last_cam[2] = camz;
    uint32_t gx = g_eye.hist_gx ? g_eye.hist_gx : 1u;
    uint32_t rows = g_eye.hist_rows ? g_eye.hist_rows : 1u;
    float hcb[23 * 4]; memset(hcb, 0, sizeof(hcb));
    hcb[20 * 4 + 0] = eye_params3[8];
    hcb[20 * 4 + 1] = eye_params3[9];
    hcb[21 * 4 + 0] = (float)(g_host.width ? g_host.width : 1280u);
    hcb[21 * 4 + 1] = (float)(g_host.height ? g_host.height : 720u);
    memcpy(&hcb[22 * 4 + 0], &gx, 4u);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.hist_cb, 0, hcb, sizeof(hcb));
    float rcb[19 * 4]; memset(rcb, 0, sizeof(rcb));
    rcb[0 * 4 + 3] = 1.0f / (float)rows;
    memcpy(&rcb[18 * 4 + 0], &rows, 4u);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.red_cb0, 0, rcb, sizeof(rcb));
    float ecb[21 * 4]; memset(ecb, 0, sizeof(ecb));
    memcpy(&ecb[18 * 4], eye_params3, 12u * sizeof(float));
    if (cam_cut) ecb[19 * 4 + 1] = 100.0f; /* UE4 bCameraCut instant adaptation */
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.eye_cb0, 0, ecb, sizeof(ecb));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS, FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static uint32_t ark_eye_encode(WGPUCommandEncoder enc) {
    if (!g_eye.hist_pipe || !g_eye.hist_bg || !g_eye.hist_gx || !g_eye.hist_gy || !g_eye.red_pipe || !g_eye.eye_pipe || !g_eye.eye_bg) return 0u;
    uint32_t prev = g_eye.ping & 1u;
    uint32_t cur  = prev ^ 1u;
    if (!g_eye.red_bg[prev]) return 0u;

    WGPUComputePassDescriptor cpd = WGPU_COMPUTE_PASS_DESCRIPTOR_INIT;
    WGPUComputePassEncoder cp = g_api.wgpuCommandEncoderBeginComputePass(enc, &cpd);
    g_api.wgpuComputePassEncoderSetPipeline(cp, g_eye.hist_pipe);
    g_api.wgpuComputePassEncoderSetBindGroup(cp, 0, g_eye.hist_bg, 0, NULL);
    g_api.wgpuComputePassEncoderDispatchWorkgroups(cp, g_eye.hist_gx, g_eye.hist_gy, 1u);
    g_api.wgpuComputePassEncoderEnd(cp);
    g_api.wgpuComputePassEncoderRelease(cp);

    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;

    ca.view = g_eye.red_view;
    WGPURenderPassEncoder p1 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p1, g_eye.red_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(p1, 0, g_eye.red_bg[prev], 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p1, 1, g_eye.red_vs_bg ? g_eye.red_vs_bg : ark_eye_vs_bg(1), 0, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p1, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(p1, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(p1); g_api.wgpuRenderPassEncoderRelease(p1);

    ca.view = g_eye.eye_view[cur];
    WGPURenderPassEncoder p2 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p2, g_eye.eye_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(p2, 0, g_eye.eye_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p2, 1, ark_eye_vs_bg(1), 0, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p2, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(p2, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(p2); g_api.wgpuRenderPassEncoderRelease(p2);

    g_eye.ping = cur;
    g_eye.frames++;
    uint32_t draws = 3u;
    WGPURenderPipeline use_lp = (g_eye.lut_has_strip && g_eye.lut2_pipe && g_eye.lut2_bg) ? g_eye.lut2_pipe : g_eye.lut_pipe;
    WGPUBindGroup      use_bg = (g_eye.lut_has_strip && g_eye.lut2_pipe && g_eye.lut2_bg) ? g_eye.lut2_bg   : g_eye.lut_bg;
    if (!g_eye.lut_done && use_lp && use_bg && g_eye.lut_vs_bg && g_eye.lut_vbo && g_eye.lut_inst_vbo && g_eye.lut_slice_tex && g_eye.lut_slice_view && g_host.lut_3d_tex) {
        g_eye.lut_done = 1;
        for (uint32_t z = 0u; z < 16u; z++) {
            ca.view = g_eye.lut_slice_view;
            WGPURenderPassEncoder lp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(lp, use_lp);
            g_api.wgpuRenderPassEncoderSetBindGroup(lp, 0, use_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(lp, 1, g_eye.lut_vs_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(lp, 0, g_eye.lut_vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(lp, 1, g_eye.lut_inst_vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDraw(lp, 3, 1, 0, z);
            g_api.wgpuRenderPassEncoderEnd(lp); g_api.wgpuRenderPassEncoderRelease(lp);
            WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            src.texture = g_eye.lut_slice_tex; src.mipLevel = 0; src.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            dst.texture = g_host.lut_3d_tex; dst.mipLevel = 0; dst.origin = (WGPUOrigin3D){ 0u, 0u, z }; dst.aspect = WGPUTextureAspect_All;
            WGPUExtent3D ext = { 16u, 16u, 1u };
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &src, &dst, &ext);
            draws++;
        }
    }
    return draws;
}

/* Pass 3: Real Wildcard UE 4.5 DXBC FPostProcessTonemapVS + FPostProcessTonemapPS0 with live GPU EyeAdaptation.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessTonemapVS, FPostProcessTonemapPS0 */
static uint32_t ark_tonemap_encode(WGPUCommandEncoder enc, WGPUTextureView dst_view) {
    if (!g_host.tonemap_pipeline || !g_host.tonemap_bg || !g_eye.vs_vbo) return 0u;
    WGPURenderPassColorAttachment tca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    tca.view = dst_view; tca.loadOp = WGPULoadOp_Clear; tca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor trpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; trpd.colorAttachmentCount = 1; trpd.colorAttachments = &tca;
    WGPURenderPassEncoder tp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &trpd);
    g_api.wgpuRenderPassEncoderSetPipeline(tp, g_host.tonemap_pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(tp, 0, g_host.tonemap_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(tp, 1, ark_eye_vs_bg(0), 0, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(tp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(tp, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(tp); g_api.wgpuRenderPassEncoderRelease(tp);
    return 1u;
}

/* Builds BloomSetup (FPostProcessBloomSetupVS + PS) and Downsample (FPostProcessDownsampleVS + PS1)
 * pipelines sharing g_eye.vs_bgl (@group(1) DrawRectangleParameters + live EyeAdaptation).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessBloomSetupVS, FPostProcessDownsampleVS */
static void ark_eye_init_bloom_pipes(void) {
    if (g_host.bloom_setup_shader && g_eye.bs_vs_shader && g_eye.vs_bgl) {
        WGPUBindGroupLayoutEntry be[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; be[i] = init; be[i].visibility = WGPUShaderStage_Fragment; }
        be[0].binding = 0;  be[0].buffer.type = WGPUBufferBindingType_Uniform;
        be[1].binding = 16; be[1].sampler.type = WGPUSamplerBindingType_Filtering;
        be[2].binding = 32; be[2].texture.sampleType = WGPUTextureSampleType_Float; be[2].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor bbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bbgld.entryCount = 3; bbgld.entries = be;
        g_host.bloom_setup_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bbgld);
        WGPUBindGroupLayout bbgls[2] = { g_host.bloom_setup_bgl, g_eye.vs_bgl };
        WGPUPipelineLayoutDescriptor bpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; bpld.bindGroupLayoutCount = 2u; bpld.bindGroupLayouts = bbgls;
        g_host.bloom_setup_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &bpld);
        WGPUVertexAttribute bva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
        WGPUVertexBufferLayout bvbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; bvbl.arrayStride = 32u; bvbl.stepMode = WGPUVertexStepMode_Vertex; bvbl.attributeCount = 2; bvbl.attributes = bva;
        WGPUColorTargetState bct = WGPU_COLOR_TARGET_STATE_INIT; bct.format = WGPUTextureFormat_RGBA16Float; bct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState bf = WGPU_FRAGMENT_STATE_INIT; bf.module = g_host.bloom_setup_shader; bf.entryPoint = sv("fs_bloom_setup_dxbc"); bf.targetCount = 1; bf.targets = &bct;
        WGPURenderPipelineDescriptor brpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        brpd.layout = g_host.bloom_setup_pipe_layout; brpd.vertex.module = g_eye.bs_vs_shader; brpd.vertex.entryPoint = sv("vs_bloom_setup_dxbc"); brpd.vertex.bufferCount = 1; brpd.vertex.buffers = &bvbl;
        brpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; brpd.primitive.frontFace = WGPUFrontFace_CCW; brpd.primitive.cullMode = WGPUCullMode_None;
        brpd.multisample.count = 1; brpd.multisample.mask = 0xFFFFFFFFu; brpd.fragment = &bf;
        g_host.bloom_setup_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &brpd);
        WGPUBufferDescriptor bb0 = WGPU_BUFFER_DESCRIPTOR_INIT; bb0.size = 19u * 16u; bb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.bloom_setup_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bb0);
    }
    if (g_host.downsample_shader && g_eye.ds_vs_shader && g_eye.vs_bgl) {
        WGPUBindGroupLayoutEntry de[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; de[i] = init; de[i].visibility = WGPUShaderStage_Fragment; }
        de[0].binding = 0;  de[0].buffer.type = WGPUBufferBindingType_Uniform;
        de[1].binding = 16; de[1].sampler.type = WGPUSamplerBindingType_Filtering;
        de[2].binding = 32; de[2].texture.sampleType = WGPUTextureSampleType_Float; de[2].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor dbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; dbgld.entryCount = 3; dbgld.entries = de;
        g_host.downsample_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &dbgld);
        WGPUBindGroupLayout dbgls[2] = { g_host.downsample_bgl, g_eye.vs_bgl };
        WGPUPipelineLayoutDescriptor dpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; dpld.bindGroupLayoutCount = 2u; dpld.bindGroupLayouts = dbgls;
        g_host.downsample_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &dpld);
        WGPUVertexAttribute dva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
        WGPUVertexBufferLayout dvbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; dvbl.arrayStride = 32u; dvbl.stepMode = WGPUVertexStepMode_Vertex; dvbl.attributeCount = 2; dvbl.attributes = dva;
        WGPUColorTargetState dct = WGPU_COLOR_TARGET_STATE_INIT; dct.format = WGPUTextureFormat_RGBA16Float; dct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState df = WGPU_FRAGMENT_STATE_INIT; df.module = g_host.downsample_shader; df.entryPoint = sv("fs_downsample_dxbc"); df.targetCount = 1; df.targets = &dct;
        WGPURenderPipelineDescriptor drpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        drpd.layout = g_host.downsample_pipe_layout; drpd.vertex.module = g_eye.ds_vs_shader; drpd.vertex.entryPoint = sv("vs_downsample_dxbc"); drpd.vertex.bufferCount = 1; drpd.vertex.buffers = &dvbl;
        drpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; drpd.primitive.frontFace = WGPUFrontFace_CCW; drpd.primitive.cullMode = WGPUCullMode_None;
        drpd.multisample.count = 1; drpd.multisample.mask = 0xFFFFFFFFu; drpd.fragment = &df;
        g_host.downsample_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &drpd);
        WGPUBufferDescriptor db0 = WGPU_BUFFER_DESCRIPTOR_INIT; db0.size = 16u; db0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        for (uint32_t i = 0; i < 4u; i++) g_host.downsample_cb0[i] = g_api.wgpuDeviceCreateBuffer(g_host.device, &db0);
    }
}

/* Builds TDynamicSkyLightDiffusePS (with cooked FScreenVS) and the 3 SSAO passes (with cooked FPostProcessVS)
 * sharing g_eye.vs_bgl (@group(1) DrawRectangleParameters) and g_eye.vs_vbo.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS, FPostProcessVS */
static void ark_eye_init_skylight_and_ssao_pipes(void) {
    WGPUVertexAttribute dva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
    WGPUVertexBufferLayout dvbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; dvbl.arrayStride = 32u; dvbl.stepMode = WGPUVertexStepMode_Vertex; dvbl.attributeCount = 2; dvbl.attributes = dva;
    if (g_host.skylight_shader && g_eye.scr_vs_shader && g_eye.vs_bgl) {
        WGPUBindGroupLayoutEntry se[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; se[i] = init; se[i].visibility = WGPUShaderStage_Fragment; }
        se[0].binding = 0;  se[0].buffer.type = WGPUBufferBindingType_Uniform;
        se[1].binding = 1;  se[1].buffer.type = WGPUBufferBindingType_Uniform;
        se[2].binding = 16; se[2].sampler.type = WGPUSamplerBindingType_Filtering;
        se[3].binding = 17; se[3].sampler.type = WGPUSamplerBindingType_Filtering;
        se[4].binding = 18; se[4].sampler.type = WGPUSamplerBindingType_Filtering;
        se[5].binding = 32; se[5].texture.sampleType = WGPUTextureSampleType_Float; se[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        se[6].binding = 33; se[6].texture.sampleType = WGPUTextureSampleType_Float; se[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        se[7].binding = 34; se[7].texture.sampleType = WGPUTextureSampleType_Float; se[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor sbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; sbgld.entryCount = 8; sbgld.entries = se;
        g_host.skylight_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sbgld);
        WGPUBindGroupLayout sbgls[2] = { g_host.skylight_bgl, g_eye.vs_bgl };
        WGPUPipelineLayoutDescriptor spld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; spld.bindGroupLayoutCount = 2u; spld.bindGroupLayouts = sbgls;
        g_host.skylight_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &spld);
        WGPUBlendState sky_add = WGPU_BLEND_STATE_INIT;
        sky_add.color.operation = WGPUBlendOperation_Add; sky_add.color.srcFactor = WGPUBlendFactor_One; sky_add.color.dstFactor = WGPUBlendFactor_One;
        sky_add.alpha.operation = WGPUBlendOperation_Add; sky_add.alpha.srcFactor = WGPUBlendFactor_Zero; sky_add.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState hct = WGPU_COLOR_TARGET_STATE_INIT; hct.format = WGPUTextureFormat_RGBA16Float; hct.blend = &sky_add; hct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState sf = WGPU_FRAGMENT_STATE_INIT; sf.module = g_host.skylight_shader; sf.entryPoint = sv("fs_sky_dxbc"); sf.targetCount = 1; sf.targets = &hct;
        WGPURenderPipelineDescriptor srpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        srpd.layout = g_host.skylight_pipe_layout; srpd.vertex.module = g_eye.scr_vs_shader; srpd.vertex.entryPoint = sv("vs_screen_dxbc"); srpd.vertex.bufferCount = 1; srpd.vertex.buffers = &dvbl;
        srpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; srpd.primitive.frontFace = WGPUFrontFace_CCW; srpd.primitive.cullMode = WGPUCullMode_None;
        srpd.multisample.count = 1; srpd.multisample.mask = 0xFFFFFFFFu; srpd.fragment = &sf;
        g_host.skylight_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &srpd);
    }
    if (g_host.ssao_setup_shader && g_eye.pp_vs_shader && g_eye.vs_bgl) {
        WGPUBindGroupLayoutEntry sse[6];
        for (uint32_t i = 0; i < 6u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; sse[i] = init; sse[i].visibility = WGPUShaderStage_Fragment; }
        sse[0].binding = 0;  sse[0].buffer.type = WGPUBufferBindingType_Uniform;
        sse[1].binding = 1;  sse[1].buffer.type = WGPUBufferBindingType_Uniform;
        sse[2].binding = 16; sse[2].sampler.type = WGPUSamplerBindingType_Filtering;
        sse[3].binding = 17; sse[3].sampler.type = WGPUSamplerBindingType_NonFiltering;
        sse[4].binding = 32; sse[4].texture.sampleType = WGPUTextureSampleType_Float; sse[4].texture.viewDimension = WGPUTextureViewDimension_2D;
        sse[5].binding = 33; sse[5].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; sse[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor ssbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; ssbgld.entryCount = 6; ssbgld.entries = sse;
        g_host.ssao_setup_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &ssbgld);
        WGPUBindGroupLayout ssbgls[2] = { g_host.ssao_setup_bgl, g_eye.vs_bgl };
        WGPUPipelineLayoutDescriptor sspld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; sspld.bindGroupLayoutCount = 2u; sspld.bindGroupLayouts = ssbgls;
        g_host.ssao_setup_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &sspld);
        WGPUColorTargetState ssct = WGPU_COLOR_TARGET_STATE_INIT; ssct.format = WGPUTextureFormat_RGBA16Float; ssct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState ssf = WGPU_FRAGMENT_STATE_INIT; ssf.module = g_host.ssao_setup_shader; ssf.entryPoint = sv("fs_ssao_setup_dxbc"); ssf.targetCount = 1; ssf.targets = &ssct;
        WGPURenderPipelineDescriptor ssrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        ssrpd.layout = g_host.ssao_setup_pipe_layout; ssrpd.vertex.module = g_eye.pp_vs_shader; ssrpd.vertex.entryPoint = sv("vs_pp_dxbc"); ssrpd.vertex.bufferCount = 1; ssrpd.vertex.buffers = &dvbl;
        ssrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; ssrpd.primitive.frontFace = WGPUFrontFace_CCW; ssrpd.primitive.cullMode = WGPUCullMode_None;
        ssrpd.multisample.count = 1; ssrpd.multisample.mask = 0xFFFFFFFFu; ssrpd.fragment = &ssf;
        g_host.ssao_setup_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ssrpd);
        WGPUBufferDescriptor sb0 = WGPU_BUFFER_DESCRIPTOR_INIT; sb0.size = 20u * 16u; sb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_setup_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &sb0);
        WGPUBufferDescriptor sb1 = WGPU_BUFFER_DESCRIPTOR_INIT; sb1.size = 40u * 16u; sb1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_setup_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &sb1);
    }
    if (g_host.ssao_shader && g_eye.pp_vs_shader && g_eye.vs_bgl) {
        WGPUBindGroupLayoutEntry sae[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; sae[i] = init; sae[i].visibility = WGPUShaderStage_Fragment; }
        sae[0].binding = 0;  sae[0].buffer.type = WGPUBufferBindingType_Uniform;
        sae[1].binding = 1;  sae[1].buffer.type = WGPUBufferBindingType_Uniform;
        for (uint32_t i = 0; i < 3u; i++) { sae[2u + i].binding = 16u + i; sae[2u + i].sampler.type = WGPUSamplerBindingType_Filtering; }
        for (uint32_t i = 0; i < 3u; i++) { sae[5u + i].binding = 32u + i; sae[5u + i].texture.sampleType = WGPUTextureSampleType_Float; sae[5u + i].texture.viewDimension = WGPUTextureViewDimension_2D; }
        WGPUBindGroupLayoutDescriptor sabgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; sabgld.entryCount = 8; sabgld.entries = sae;
        g_host.ssao_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sabgld);
        WGPUBindGroupLayout sabgls[2] = { g_host.ssao_bgl, g_eye.vs_bgl };
        WGPUPipelineLayoutDescriptor sapld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; sapld.bindGroupLayoutCount = 2u; sapld.bindGroupLayouts = sabgls;
        g_host.ssao_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &sapld);
        WGPUColorTargetState sact = WGPU_COLOR_TARGET_STATE_INIT; sact.format = WGPUTextureFormat_RGBA8Unorm; sact.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState saf = WGPU_FRAGMENT_STATE_INIT; saf.module = g_host.ssao_shader; saf.entryPoint = sv("fs_ssao_dxbc"); saf.targetCount = 1; saf.targets = &sact;
        WGPURenderPipelineDescriptor sarpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        sarpd.layout = g_host.ssao_pipe_layout; sarpd.vertex.module = g_eye.pp_vs_shader; sarpd.vertex.entryPoint = sv("vs_pp_dxbc"); sarpd.vertex.bufferCount = 1; sarpd.vertex.buffers = &dvbl;
        sarpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; sarpd.primitive.frontFace = WGPUFrontFace_CCW; sarpd.primitive.cullMode = WGPUCullMode_None;
        sarpd.multisample.count = 1; sarpd.multisample.mask = 0xFFFFFFFFu; sarpd.fragment = &saf;
        g_host.ssao_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sarpd);
        WGPUBufferDescriptor ab0 = WGPU_BUFFER_DESCRIPTOR_INIT; ab0.size = 24u * 16u; ab0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab0);
        WGPUBufferDescriptor ab1 = WGPU_BUFFER_DESCRIPTOR_INIT; ab1.size = 76u * 16u; ab1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab1);
    }
    if (g_host.basepass_ao_shader && g_eye.pp_vs_shader && g_eye.vs_bgl) {
        WGPUBindGroupLayoutEntry bae[5];
        for (uint32_t i = 0; i < 5u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; bae[i] = init; bae[i].visibility = WGPUShaderStage_Fragment; }
        bae[0].binding = 0;  bae[0].buffer.type = WGPUBufferBindingType_Uniform;
        bae[1].binding = 16; bae[1].sampler.type = WGPUSamplerBindingType_Filtering;
        bae[2].binding = 17; bae[2].sampler.type = WGPUSamplerBindingType_Filtering;
        bae[3].binding = 32; bae[3].texture.sampleType = WGPUTextureSampleType_Float; bae[3].texture.viewDimension = WGPUTextureViewDimension_2D;
        bae[4].binding = 33; bae[4].texture.sampleType = WGPUTextureSampleType_Float; bae[4].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor babgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; babgld.entryCount = 5; babgld.entries = bae;
        g_host.basepass_ao_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &babgld);
        WGPUBindGroupLayout babgls[2] = { g_host.basepass_ao_bgl, g_eye.vs_bgl };
        WGPUPipelineLayoutDescriptor bapld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; bapld.bindGroupLayoutCount = 2u; bapld.bindGroupLayouts = babgls;
        g_host.basepass_ao_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &bapld);
        WGPUBlendState ao_mul = WGPU_BLEND_STATE_INIT;
        ao_mul.color.operation = WGPUBlendOperation_Add; ao_mul.color.srcFactor = WGPUBlendFactor_Dst; ao_mul.color.dstFactor = WGPUBlendFactor_Zero;
        ao_mul.alpha.operation = WGPUBlendOperation_Add; ao_mul.alpha.srcFactor = WGPUBlendFactor_Zero; ao_mul.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState bact = WGPU_COLOR_TARGET_STATE_INIT; bact.format = WGPUTextureFormat_RGBA16Float; bact.blend = &ao_mul; bact.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState baf = WGPU_FRAGMENT_STATE_INIT; baf.module = g_host.basepass_ao_shader; baf.entryPoint = sv("fs_basepass_ao_dxbc"); baf.targetCount = 1; baf.targets = &bact;
        WGPURenderPipelineDescriptor barpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        barpd.layout = g_host.basepass_ao_pipe_layout; barpd.vertex.module = g_eye.pp_vs_shader; barpd.vertex.entryPoint = sv("vs_pp_dxbc"); barpd.vertex.bufferCount = 1; barpd.vertex.buffers = &dvbl;
        barpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; barpd.primitive.frontFace = WGPUFrontFace_CCW; barpd.primitive.cullMode = WGPUCullMode_None;
        barpd.multisample.count = 1; barpd.multisample.mask = 0xFFFFFFFFu; barpd.fragment = &baf;
        g_host.basepass_ao_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &barpd);
        WGPUBufferDescriptor bab0 = WGPU_BUFFER_DESCRIPTOR_INIT; bab0.size = 24u * 16u; bab0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.basepass_ao_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bab0);
    }
}

/* Encodes Pass 1.5 (TDynamicSkyLightDiffusePS + FScreenVS) & Pass 1.6 (3x SSAO + FPostProcessVS).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS, FPostProcessVS */
static uint32_t ark_eye_encode_skylight_and_ssao(WGPUCommandEncoder enc) {
    uint32_t draws = 0u;
    WGPUBindGroup vbg = ark_eye_vs_bg(1);
    if (!vbg || !g_eye.vs_vbo) return 0u;
    if (g_host.skylight_pipeline && g_host.skylight_bg) {
        WGPURenderPassColorAttachment sca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        sca.view = g_host.gbuf_dir_view; sca.loadOp = WGPULoadOp_Load; sca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; srpd.colorAttachmentCount = 1; srpd.colorAttachments = &sca;
        WGPURenderPassEncoder sp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        g_api.wgpuRenderPassEncoderSetPipeline(sp, g_host.skylight_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0, g_host.skylight_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(sp, 1, vbg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(sp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(sp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(sp); g_api.wgpuRenderPassEncoderRelease(sp);
        draws++;
    }
    if (g_host.ssao_setup_pipeline && g_host.ssao_setup_bg && g_host.ssao_pipeline && g_host.ssao_bg && g_host.basepass_ao_pipeline && g_host.basepass_ao_bg) {
        WGPURenderPassColorAttachment ssca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ssca.view = g_host.ssao_setup_view; ssca.loadOp = WGPULoadOp_Clear; ssca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor ssrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; ssrpd.colorAttachmentCount = 1; ssrpd.colorAttachments = &ssca;
        WGPURenderPassEncoder ssp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &ssrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(ssp, g_host.ssao_setup_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(ssp, 0, g_host.ssao_setup_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(ssp, 1, vbg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(ssp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(ssp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(ssp); g_api.wgpuRenderPassEncoderRelease(ssp);

        WGPURenderPassColorAttachment saca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        saca.view = g_host.ssao_view; saca.loadOp = WGPULoadOp_Clear; saca.storeOp = WGPUStoreOp_Store;
        saca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
        WGPURenderPassDescriptor sarpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; sarpd.colorAttachmentCount = 1; sarpd.colorAttachments = &saca;
        WGPURenderPassEncoder sap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &sarpd);
        g_api.wgpuRenderPassEncoderSetPipeline(sap, g_host.ssao_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(sap, 0, g_host.ssao_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(sap, 1, vbg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(sap, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(sap, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(sap); g_api.wgpuRenderPassEncoderRelease(sap);

        WGPURenderPassColorAttachment baca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        baca.view = g_host.gbuf_dir_view; baca.loadOp = WGPULoadOp_Load; baca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor barpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; barpd.colorAttachmentCount = 1; barpd.colorAttachments = &baca;
        WGPURenderPassEncoder bap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &barpd);
        g_api.wgpuRenderPassEncoderSetPipeline(bap, g_host.basepass_ao_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(bap, 0, g_host.basepass_ao_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(bap, 1, vbg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(bap, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(bap, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(bap); g_api.wgpuRenderPassEncoderRelease(bap);
        draws += 3u;
    }
    return draws;
}

/* Builds FShadowProjectionPS3false (+ FShadowProjectionVS), TDeferredLightPS (+ TDeferredLightVS<false>),
 * and TAtmosphericFogPS<E_EnableAll> (+ TDeferredLightVS<false>) pipelines.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FShadowProjectionVS, TDeferredLightVS<false> */
static void ark_eye_init_deferred_and_shadow_pipes(void) {
    if (g_host.shadow_proj_shader && g_eye.sp_vs_shader && g_eye.sp_vs_bgl) {
        WGPUBindGroupLayoutEntry pe[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; pe[i] = init; pe[i].visibility = WGPUShaderStage_Fragment; }
        pe[0].binding = 0;  pe[0].buffer.type = WGPUBufferBindingType_Uniform;
        pe[1].binding = 1;  pe[1].buffer.type = WGPUBufferBindingType_Uniform;
        pe[2].binding = 16; pe[2].sampler.type = WGPUSamplerBindingType_Filtering;
        pe[3].binding = 17; pe[3].sampler.type = WGPUSamplerBindingType_NonFiltering;
        pe[4].binding = 18; pe[4].sampler.type = WGPUSamplerBindingType_NonFiltering;
        pe[5].binding = 32; pe[5].texture.sampleType = WGPUTextureSampleType_Float; pe[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        pe[6].binding = 33; pe[6].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; pe[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        pe[7].binding = 34; pe[7].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; pe[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor pbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; pbgld.entryCount = 8; pbgld.entries = pe;
        g_host.shadow_proj_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pbgld);
        WGPUBindGroupLayout pbgls[2] = { g_host.shadow_proj_bgl, g_eye.sp_vs_bgl };
        WGPUPipelineLayoutDescriptor ppld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; ppld.bindGroupLayoutCount = 2; ppld.bindGroupLayouts = pbgls;
        g_host.shadow_proj_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &ppld);
        WGPUVertexAttribute pva = { NULL, WGPUVertexFormat_Float32x4, 0u, 0u };
        WGPUVertexBufferLayout pvbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; pvbl.arrayStride = 16u; pvbl.stepMode = WGPUVertexStepMode_Vertex; pvbl.attributeCount = 1; pvbl.attributes = &pva;
        WGPUColorTargetState pct = WGPU_COLOR_TARGET_STATE_INIT; pct.format = WGPUTextureFormat_RGBA8Unorm; pct.writeMask = WGPUColorWriteMask_Red | WGPUColorWriteMask_Green;
        WGPUFragmentState pf = WGPU_FRAGMENT_STATE_INIT; pf.module = g_host.shadow_proj_shader; pf.entryPoint = sv("fs_shproj_dxbc"); pf.targetCount = 1; pf.targets = &pct;
        WGPURenderPipelineDescriptor prpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        prpd.layout = g_host.shadow_proj_pipe_layout; prpd.vertex.module = g_eye.sp_vs_shader; prpd.vertex.entryPoint = sv("vs_shproj_dxbc");
        prpd.vertex.bufferCount = 1; prpd.vertex.buffers = &pvbl;
        prpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; prpd.primitive.frontFace = WGPUFrontFace_CCW; prpd.primitive.cullMode = WGPUCullMode_None;
        prpd.multisample.count = 1; prpd.multisample.mask = 0xFFFFFFFFu; prpd.fragment = &pf;
        g_host.shadow_proj_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &prpd);
        WGPUBlendState sh_min = WGPU_BLEND_STATE_INIT;
        sh_min.color.operation = WGPUBlendOperation_Min; sh_min.color.srcFactor = WGPUBlendFactor_One; sh_min.color.dstFactor = WGPUBlendFactor_One;
        sh_min.alpha.operation = WGPUBlendOperation_Min; sh_min.alpha.srcFactor = WGPUBlendFactor_One; sh_min.alpha.dstFactor = WGPUBlendFactor_One;
        pct.blend = &sh_min;
        g_host.shadow_proj_min_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &prpd);
        WGPUBufferDescriptor pb0 = WGPU_BUFFER_DESCRIPTOR_INIT; pb0.size = 32u * 16u; pb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) g_host.shadow_proj_cb0[ci] = g_api.wgpuDeviceCreateBuffer(g_host.device, &pb0);
        WGPUBufferDescriptor pb1 = WGPU_BUFFER_DESCRIPTOR_INIT; pb1.size = 43u * 16u; pb1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.shadow_proj_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &pb1);
    }
    WGPUVertexAttribute dva[2] = { { NULL, WGPUVertexFormat_Float32x4, 0u, 0u }, { NULL, WGPUVertexFormat_Float32x4, 16u, 1u } };
    WGPUVertexBufferLayout dvbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT; dvbl.arrayStride = 32u; dvbl.stepMode = WGPUVertexStepMode_Vertex; dvbl.attributeCount = 2; dvbl.attributes = dva;
    if (g_host.def_light_shader && g_eye.dl_vs_shader && g_eye.dl_vs_bgl) {
        WGPUBindGroupLayoutEntry de[18];
        for (uint32_t i = 0; i < 18u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; de[i] = init; de[i].visibility = WGPUShaderStage_Fragment; }
        de[0].binding = 0; de[0].buffer.type = WGPUBufferBindingType_Uniform;
        de[1].binding = 1; de[1].buffer.type = WGPUBufferBindingType_Uniform;
        for (uint32_t i = 0; i < 8u; i++) { de[2u + i].binding = 16u + i; de[2u + i].sampler.type = WGPUSamplerBindingType_Filtering; }
        for (uint32_t i = 0; i < 8u; i++) { de[10u + i].binding = 32u + i; de[10u + i].texture.sampleType = WGPUTextureSampleType_Float; de[10u + i].texture.viewDimension = WGPUTextureViewDimension_2D; }
        WGPUBindGroupLayoutDescriptor dbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; dbgld.entryCount = 18; dbgld.entries = de;
        g_host.def_light_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &dbgld);
        WGPUBindGroupLayout dbgls[2] = { g_host.def_light_bgl, g_eye.dl_vs_bgl };
        WGPUPipelineLayoutDescriptor dpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; dpld.bindGroupLayoutCount = 2; dpld.bindGroupLayouts = dbgls;
        g_host.def_light_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &dpld);
        WGPUBlendState dl_add = WGPU_BLEND_STATE_INIT;
        dl_add.color.operation = WGPUBlendOperation_Add; dl_add.color.srcFactor = WGPUBlendFactor_One; dl_add.color.dstFactor = WGPUBlendFactor_One;
        dl_add.alpha.operation = WGPUBlendOperation_Add; dl_add.alpha.srcFactor = WGPUBlendFactor_Zero; dl_add.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState dct = WGPU_COLOR_TARGET_STATE_INIT; dct.format = WGPUTextureFormat_RGBA16Float; dct.blend = &dl_add; dct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState df = WGPU_FRAGMENT_STATE_INIT; df.module = g_host.def_light_shader; df.entryPoint = sv("fs_lit_dxbc"); df.targetCount = 1; df.targets = &dct;
        WGPURenderPipelineDescriptor drpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        drpd.layout = g_host.def_light_pipe_layout; drpd.vertex.module = g_eye.dl_vs_shader; drpd.vertex.entryPoint = sv("vs_dl_dxbc");
        drpd.vertex.bufferCount = 1; drpd.vertex.buffers = &dvbl;
        drpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; drpd.primitive.frontFace = WGPUFrontFace_CCW; drpd.primitive.cullMode = WGPUCullMode_None;
        drpd.multisample.count = 1; drpd.multisample.mask = 0xFFFFFFFFu; drpd.fragment = &df;
        g_host.def_light_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &drpd);
        WGPUBufferDescriptor db0 = WGPU_BUFFER_DESCRIPTOR_INIT; db0.size = 48u * 16u; db0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.def_light_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &db0);
        WGPUBufferDescriptor db1 = WGPU_BUFFER_DESCRIPTOR_INIT; db1.size = 6u * 16u; db1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.def_light_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &db1);
    }
    if (g_host.atmo_fog_shader && g_eye.dl_vs_shader && g_eye.dl_vs_bgl) {
        WGPUBindGroupLayoutEntry ae[12];
        for (uint32_t i = 0; i < 12u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ae[i] = init; ae[i].visibility = WGPUShaderStage_Fragment; }
        ae[0].binding = 0;  ae[0].buffer.type = WGPUBufferBindingType_Uniform;
        ae[1].binding = 1;  ae[1].buffer.type = WGPUBufferBindingType_Uniform;
        ae[2].binding = 16; ae[2].sampler.type = WGPUSamplerBindingType_NonFiltering;
        for (uint32_t i = 3u; i < 7u; i++) { ae[i].binding = 14u + i; ae[i].sampler.type = WGPUSamplerBindingType_Filtering; }
        ae[7].binding = 32; ae[7].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; ae[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        ae[8].binding = 33; ae[8].texture.sampleType = WGPUTextureSampleType_Float; ae[8].texture.viewDimension = WGPUTextureViewDimension_2D;
        ae[9].binding = 34; ae[9].texture.sampleType = WGPUTextureSampleType_Float; ae[9].texture.viewDimension = WGPUTextureViewDimension_2D;
        ae[10].binding = 35; ae[10].texture.sampleType = WGPUTextureSampleType_Float; ae[10].texture.viewDimension = WGPUTextureViewDimension_3D;
        ae[11].binding = 36; ae[11].texture.sampleType = WGPUTextureSampleType_Float; ae[11].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor abgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; abgld.entryCount = 12; abgld.entries = ae;
        g_host.atmo_fog_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &abgld);
        WGPUBindGroupLayout abgls[2] = { g_host.atmo_fog_bgl, g_eye.dl_vs_bgl };
        WGPUPipelineLayoutDescriptor apld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; apld.bindGroupLayoutCount = 2; apld.bindGroupLayouts = abgls;
        g_host.atmo_fog_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &apld);
        WGPUBlendState atmo_bl = WGPU_BLEND_STATE_INIT;
        atmo_bl.color.operation = WGPUBlendOperation_Add; atmo_bl.color.srcFactor = WGPUBlendFactor_One; atmo_bl.color.dstFactor = WGPUBlendFactor_SrcAlpha;
        atmo_bl.alpha.operation = WGPUBlendOperation_Add; atmo_bl.alpha.srcFactor = WGPUBlendFactor_Zero; atmo_bl.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState act = WGPU_COLOR_TARGET_STATE_INIT; act.format = WGPUTextureFormat_RGBA16Float; act.blend = &atmo_bl; act.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState af = WGPU_FRAGMENT_STATE_INIT; af.module = g_host.atmo_fog_shader; af.entryPoint = sv("fs_atmo_dxbc"); af.targetCount = 1; af.targets = &act;
        WGPURenderPipelineDescriptor arpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        arpd.layout = g_host.atmo_fog_pipe_layout; arpd.vertex.module = g_eye.dl_vs_shader; arpd.vertex.entryPoint = sv("vs_dl_dxbc");
        arpd.vertex.bufferCount = 1; arpd.vertex.buffers = &dvbl;
        arpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; arpd.primitive.frontFace = WGPUFrontFace_CCW; arpd.primitive.cullMode = WGPUCullMode_None;
        arpd.multisample.count = 1; arpd.multisample.mask = 0xFFFFFFFFu; arpd.fragment = &af;
        g_host.atmo_fog_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &arpd);
        WGPUBufferDescriptor ab0 = WGPU_BUFFER_DESCRIPTOR_INIT; ab0.size = 16u; ab0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.atmo_fog_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab0);
        WGPUBufferDescriptor ab1 = WGPU_BUFFER_DESCRIPTOR_INIT; ab1.size = 110u * 16u; ab1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.atmo_fog_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab1);
    }
}

/* Encodes Pass 2 (TDeferredLightPS + TDeferredLightVS<false>) & Pass 2.5 (TAtmosphericFogPS + TDeferredLightVS<false>).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightVS<false> */
static uint32_t ark_eye_encode_deferred_and_atmo(WGPUCommandEncoder enc) {
    uint32_t draws = 0u;
    if (!g_eye.vs_vbo) return 0u;
    if (g_host.def_light_pipeline && g_host.def_light_bg && g_eye.dl_vs_bg) {
        WGPURenderPassColorAttachment lca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; lca.view = g_host.gbuf_dir_view; lca.loadOp = WGPULoadOp_Load; lca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor lrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; lrpd.colorAttachmentCount = 1; lrpd.colorAttachments = &lca;
        WGPURenderPassEncoder lp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &lrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(lp, g_host.def_light_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(lp, 0, g_host.def_light_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(lp, 1, g_eye.dl_vs_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(lp, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(lp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(lp); g_api.wgpuRenderPassEncoderRelease(lp);
        draws++;
    }
    if (g_host.atmo_fog_pipeline && g_host.atmo_fog_bg && g_host.atmo_luts_ready && g_eye.atmo_vs_bg) {
        WGPURenderPassColorAttachment aca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; aca.view = g_host.gbuf_dir_view; aca.loadOp = WGPULoadOp_Load; aca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor arpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; arpd.colorAttachmentCount = 1; arpd.colorAttachments = &aca;
        WGPURenderPassEncoder ap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &arpd);
        g_api.wgpuRenderPassEncoderSetPipeline(ap, g_host.atmo_fog_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(ap, 0, g_host.atmo_fog_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(ap, 1, g_eye.atmo_vs_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(ap, 0, g_eye.vs_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(ap, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(ap); g_api.wgpuRenderPassEncoderRelease(ap);
        draws++;
    }
    return draws;
}

#endif /* OPENARK_WGPU_EYE_H */

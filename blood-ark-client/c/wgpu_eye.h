/* Real cooked UE 4.5 DXBC Eye Adaptation & Color Grading LUT pipeline (Pass 2.85):
 * - 25th live transpiled DXBC shader: FPostProcessHistogramReducePS (788B DXBC, 22 SM5 ops)
 * - 26th live transpiled DXBC shader: FPostProcessEyeAdaptationPS (17572B DXBC, 555 SM5 ops)
 * - 27th live transpiled DXBC shader: FLUTBlenderPS<1> (732B DXBC, 13 SM5 ops) -> 16x16x16 3D LUT
 * - 28th live transpiled DXBC shader: FLUTBlenderPS<2> (1064B DXBC, 23 SM5 ops) -> 256x16 LUT strip -> 3D LUT
 * Driven by exact decompiled FRCPassPostProcessEyeAdaptation::ComputeEyeAdaptationParamsValue
 * (ShooterGame.exe rva 0x39a1a80) and Default__Global_PostProcess_Blueprint_C AutoExposure settings.
 * Included by wgpu_fog.h. */
#ifndef OPENARK_WGPU_EYE_H
#define OPENARK_WGPU_EYE_H

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramCS, FPostProcessHistogramReducePS
 * Lightweight 64-bin log-luminance histogram adapter (16x1 RGBA16Float = 64 bins) sampling HDR scene. */
static const char *ARK_EYE_HIST_WGSL =
    "struct HistCb { p: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> hc: HistCb;\n"
    "@group(0) @binding(1) var t_hdr: texture_2d<f32>;\n"
    "@group(0) @binding(2) var s_lin: sampler;\n"
    "struct HOut { @builtin(position) pos: vec4<f32>, };\n"
    "@vertex fn vs_eye_hist(@builtin(vertex_index) vid: u32) -> HOut {\n"
    "  let three = 2.0 + 1.0;\n"
    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(three, -1.0), vec2<f32>(-1.0, three));\n"
    "  return HOut(vec4<f32>(p[vid], 0.0, 1.0));\n"
    "}\n"
    "@fragment fn fs_eye_hist(f: HOut) -> @location(0) vec4<f32> {\n"
    "  let bx = i32(f.pos.x) * 4;\n"
    "  var acc = vec4<f32>(0.0);\n"
    "  let scale = hc.p.x; let bias = hc.p.y; let inv_n = hc.p.z; let step_uv = hc.p.w;\n"
    "  for (var y = 0; y < 16; y = y + 1) {\n"
    "    for (var x = 0; x < 16; x = x + 1) {\n"
    "      let uv = vec2<f32>((f32(x) + 0.5) * step_uv, (f32(y) + 0.5) * step_uv);\n"
    "      let c = textureSampleLevel(t_hdr, s_lin, uv, 0.0).rgb;\n"
    "      let luma = max(max(c.r, max(c.g, c.b)), 0.0001);\n"
    "      let norm = clamp(log2(luma) * scale + bias, 0.0, 1.0);\n"
    "      let b = i32(clamp(norm * 63.0, 0.0, 63.0));\n"
    "      acc.x += f32(b == bx) * inv_n;\n"
    "      acc.y += f32(b == (bx + 1)) * inv_n;\n"
    "      acc.z += f32(b == (bx + 2)) * inv_n;\n"
    "      acc.w += f32(b == (bx + 3)) * inv_n;\n"
    "    }\n"
    "  }\n"
    "  return acc;\n"
    "}\n";

static struct {
    int inited;
    uint32_t ping;
    WGPUShaderModule hist_shader;
    WGPUBindGroupLayout hist_bgl;
    WGPUPipelineLayout hist_pl;
    WGPURenderPipeline hist_pipe;
    WGPUBuffer hist_cb;
    WGPUBindGroup hist_bg;

    WGPUShaderModule red_shader;
    WGPUBindGroupLayout red_bgl;
    WGPUPipelineLayout red_pl;
    WGPURenderPipeline red_pipe;
    WGPUBuffer red_cb0;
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

    /* 32nd-36th live transpiled DXBC VS shaders: FPostProcessTonemapVS, FPostProcessBloomSetupVS,
     * FPostProcessDownsampleVS, FPostProcessVS (10 ops), FScreenVS (8 ops) */
    WGPUShaderModule vs_shader;
    WGPUShaderModule bs_vs_shader;
    WGPUShaderModule ds_vs_shader;
    WGPUShaderModule pp_vs_shader;
    WGPUShaderModule scr_vs_shader;
    WGPUBindGroupLayout vs_bgl;
    WGPUBuffer vs_cb0;
    WGPUBuffer vs_cb1;
    WGPUBuffer vs_vbo;
    WGPUBuffer vs_preview_vbo;
    WGPUBindGroup vs_bg[2];
    WGPUBindGroup vs_bg_one;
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

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static void ark_eye_release_bg(void) {
    if (g_eye.hist_bg) { g_api.wgpuBindGroupRelease(g_eye.hist_bg); g_eye.hist_bg = NULL; }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static void ark_eye_rebuild_bg(void) {
    ark_eye_release_bg();
    if (!g_host.device || !g_eye.hist_bgl || !g_eye.hist_cb || !g_host.gbuf_dir_view || !g_host.clamp_sampler) return;
    WGPUBindGroupEntry he[3];
    for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; he[i] = init; }
    he[0].binding = 0; he[0].buffer = g_eye.hist_cb; he[0].size = 16u;
    he[1].binding = 1; he[1].textureView = g_host.gbuf_dir_view;
    he[2].binding = 2; he[2].sampler = g_host.clamp_sampler;
    WGPUBindGroupDescriptor hbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    hbgd.layout = g_eye.hist_bgl; hbgd.entryCount = 3; hbgd.entries = he;
    g_eye.hist_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &hbgd);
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
    if (g_eye.vs_bg_one) g_api.wgpuBindGroupRelease(g_eye.vs_bg_one);
    if (g_eye.vs_preview_vbo) g_api.wgpuBufferRelease(g_eye.vs_preview_vbo);
    if (g_eye.vs_vbo) g_api.wgpuBufferRelease(g_eye.vs_vbo);
    if (g_eye.vs_cb1) g_api.wgpuBufferRelease(g_eye.vs_cb1);
    if (g_eye.vs_cb0) g_api.wgpuBufferRelease(g_eye.vs_cb0);
    if (g_eye.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.vs_bgl);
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
    if (g_eye.red_pipe) g_api.wgpuRenderPipelineRelease(g_eye.red_pipe);
    if (g_eye.red_pl) g_api.wgpuPipelineLayoutRelease(g_eye.red_pl);
    if (g_eye.red_bgl) g_api.wgpuBindGroupLayoutRelease(g_eye.red_bgl);
    if (g_eye.red_shader) g_api.wgpuShaderModuleRelease(g_eye.red_shader);
    if (g_eye.hist_pipe) g_api.wgpuRenderPipelineRelease(g_eye.hist_pipe);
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
    static const char *lut_vs =
        "struct LutVOut { @builtin(position) pos: vec4<f32>, @location(0) in0: vec4<f32>, @location(2) @interpolate(flat) in2: vec4<f32>, };\n"
        "@vertex fn vs_lut_dxbc(@builtin(vertex_index) vid: u32, @builtin(instance_index) inst: u32) -> LutVOut {\n"
        "  let t = 2.0 + 1.0;\n"
        "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(t, -1.0), vec2<f32>(-1.0, t));\n"
        "  let xy = p[vid]; let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
        "  return LutVOut(vec4<f32>(xy, 0.0, 1.0), vec4<f32>(uv, 0.0, 1.0), vec4<f32>(bitcast<f32>(inst), 0.0, 0.0, 0.0));\n"
        "}\n";
    const char *needle = "@location(2) in2: vec4<f32>";
    const char *rep = "@location(2) @interpolate(flat) in2: vec4<f32>";
    char *hit = strstr(wgsl, needle);
    size_t extra = hit ? (strlen(rep) - strlen(needle)) : 0u;
    size_t flen = strlen(wgsl) + extra + strlen(lut_vs) + 1u;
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
        strcat(full, lut_vs);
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

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessTonemapVS */
static void ark_eye_update_tonemap_vs(uint32_t w, uint32_t h) {
    if (!g_eye.vs_cb0 || w == 0u || h == 0u) return;
    float fw = (float)w, fh = (float)h;
    float cb0[34 * 4]; memset(cb0, 0, sizeof(cb0));
    cb0[0 * 4 + 0]  = fw; cb0[0 * 4 + 1] = fh; cb0[0 * 4 + 2] = 1.0f / fw; cb0[0 * 4 + 3] = 1.0f / fh;
    cb0[14 * 4 + 1] = 1.0f / fw; cb0[14 * 4 + 2] = fh;
    cb0[16 * 4 + 0] = fw * 0.5f; cb0[16 * 4 + 1] = fh * 0.5f; cb0[16 * 4 + 2] = fw * 0.5f; cb0[16 * 4 + 3] = fh * 0.5f;
    cb0[33 * 4 + 0] = 1.0f; cb0[33 * 4 + 1] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.vs_cb0, 0, cb0, sizeof(cb0));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static void ark_eye_init(void) {
    if (g_eye.inited || !g_host.device || !g_host.clamp_sampler) return;
    g_eye.inited = 1;
    char root[512];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    char path[600];
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);

    /* Create tiny fixed-size targets: 16x1 hist_tex, 16x2 red_tex, 2x 1x1 eye_tex ping-pong */
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.mipLevelCount = 1; td.sampleCount = 1; td.dimension = WGPUTextureDimension_2D;
    td.format = WGPUTextureFormat_RGBA16Float;
    td.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    td.size = (WGPUExtent3D){ 16u, 1u, 1u };
    g_eye.hist_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (g_eye.hist_tex) g_eye.hist_view = g_api.wgpuTextureCreateView(g_eye.hist_tex, NULL);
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
    if (!g_eye.hist_view || !g_eye.red_view || !g_eye.eye_view[0] || !g_eye.eye_view[1]) return;

    /* 1. Histogram builder pass */
    WGPUShaderSourceWGSL hwg = WGPU_SHADER_SOURCE_WGSL_INIT; hwg.code = sv(ARK_EYE_HIST_WGSL);
    WGPUShaderModuleDescriptor hsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; hsmd.nextInChain = &hwg.chain;
    g_eye.hist_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &hsmd);
    if (g_eye.hist_shader) {
        WGPUBindGroupLayoutEntry he[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; he[i] = init; he[i].visibility = WGPUShaderStage_Fragment; }
        he[0].binding = 0; he[0].buffer.type = WGPUBufferBindingType_Uniform;
        he[1].binding = 1; he[1].texture.sampleType = WGPUTextureSampleType_Float; he[1].texture.viewDimension = WGPUTextureViewDimension_2D;
        he[2].binding = 2; he[2].sampler.type = WGPUSamplerBindingType_Filtering;
        WGPUBindGroupLayoutDescriptor hbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; hbgld.entryCount = 3; hbgld.entries = he;
        g_eye.hist_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &hbgld);
        WGPUPipelineLayoutDescriptor hpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; hpld.bindGroupLayoutCount = 1; hpld.bindGroupLayouts = &g_eye.hist_bgl;
        g_eye.hist_pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &hpld);
        WGPUBufferDescriptor hbd = WGPU_BUFFER_DESCRIPTOR_INIT; hbd.size = 16u; hbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_eye.hist_cb = g_api.wgpuDeviceCreateBuffer(g_host.device, &hbd);
        WGPUColorTargetState hct = WGPU_COLOR_TARGET_STATE_INIT; hct.format = WGPUTextureFormat_RGBA16Float; hct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState hfs = WGPU_FRAGMENT_STATE_INIT; hfs.module = g_eye.hist_shader; hfs.entryPoint = sv("fs_eye_hist"); hfs.targetCount = 1; hfs.targets = &hct;
        WGPURenderPipelineDescriptor hrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        hrpd.layout = g_eye.hist_pl; hrpd.vertex.module = g_eye.hist_shader; hrpd.vertex.entryPoint = sv("vs_eye_hist");
        hrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; hrpd.multisample.count = 1; hrpd.multisample.mask = 0xFFFFFFFFu; hrpd.fragment = &hfs;
        g_eye.hist_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &hrpd);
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

    /* 4. Real cooked UE 4.5 DXBC FLUTBlenderPS<1> (13 SM5 ops) & FLUTBlenderPS<2> (23 SM5 ops) */
    {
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
            WGPUPipelineLayoutDescriptor lpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; lpld.bindGroupLayoutCount = 1; lpld.bindGroupLayouts = &g_eye.lut_bgl;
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
            lrpd.layout = g_eye.lut_pl; lrpd.vertex.module = g_eye.lut_shader; lrpd.vertex.entryPoint = sv("vs_lut_dxbc");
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
            WGPUPipelineLayoutDescriptor l2pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; l2pld.bindGroupLayoutCount = 1; l2pld.bindGroupLayouts = &g_eye.lut2_bgl;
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
            l2rpd.layout = g_eye.lut2_pl; l2rpd.vertex.module = g_eye.lut2_shader; l2rpd.vertex.entryPoint = sv("vs_lut_dxbc");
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

/* @derived ShooterGame.exe FRCPassPostProcessEyeAdaptation::ComputeEyeAdaptationParamsValue */
static void ark_eye_update_cb(const float *eye_params3, float camx, float camy, float camz) {
    if (!g_eye.hist_cb || !g_eye.red_cb0 || !g_eye.eye_cb0) return;
    float dx = camx - g_eye.last_cam[0], dy = camy - g_eye.last_cam[1], dz = camz - g_eye.last_cam[2];
    int cam_cut = (g_eye.frames == 0u || (dx * dx + dy * dy + dz * dz) > 4.0f) ? 1 : 0;
    g_eye.last_cam[0] = camx; g_eye.last_cam[1] = camy; g_eye.last_cam[2] = camz;
    float hcb[4] = { eye_params3[8], eye_params3[9], 1.0f / 256.0f, 1.0f / 16.0f };
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.hist_cb, 0, hcb, sizeof(hcb));
    float rcb[19 * 4]; memset(rcb, 0, sizeof(rcb));
    rcb[0 * 4 + 3] = 1.0f;
    uint32_t rows = 1u; memcpy(&rcb[18 * 4 + 0], &rows, 4u);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.red_cb0, 0, rcb, sizeof(rcb));
    float ecb[21 * 4]; memset(ecb, 0, sizeof(ecb));
    memcpy(&ecb[18 * 4], eye_params3, 12u * sizeof(float));
    if (cam_cut) ecb[19 * 4 + 1] = 100.0f; /* UE4 bCameraCut instant adaptation */
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_eye.eye_cb0, 0, ecb, sizeof(ecb));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessHistogramReducePS, FPostProcessEyeAdaptationPS */
static uint32_t ark_eye_encode(WGPUCommandEncoder enc) {
    if (!g_eye.hist_pipe || !g_eye.hist_bg || !g_eye.red_pipe || !g_eye.eye_pipe || !g_eye.eye_bg) return 0u;
    uint32_t prev = g_eye.ping & 1u;
    uint32_t cur  = prev ^ 1u;
    if (!g_eye.red_bg[prev]) return 0u;
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;

    ca.view = g_eye.hist_view;
    WGPURenderPassEncoder p0 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p0, g_eye.hist_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(p0, 0, g_eye.hist_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderDraw(p0, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(p0); g_api.wgpuRenderPassEncoderRelease(p0);

    ca.view = g_eye.red_view;
    WGPURenderPassEncoder p1 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p1, g_eye.red_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(p1, 0, g_eye.red_bg[prev], 0, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p1, 1, ark_eye_vs_bg(1), 0, NULL);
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
    if (!g_eye.lut_done && use_lp && use_bg && g_eye.lut_slice_tex && g_eye.lut_slice_view && g_host.lut_3d_tex) {
        g_eye.lut_done = 1;
        for (uint32_t z = 0u; z < 16u; z++) {
            ca.view = g_eye.lut_slice_view;
            WGPURenderPassEncoder lp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(lp, use_lp);
            g_api.wgpuRenderPassEncoderSetBindGroup(lp, 0, use_bg, 0, NULL);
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

#endif /* OPENARK_WGPU_EYE_H */

/* UE 4.5 High bloom (r.BloomQuality=5), included by wgpu_shim.c.
 * @derived FPostProcessing::AddBloom (ShooterGame.exe rva 0x39a7730): 5 gaussian stages on the half..1/32
 *          downsample chain, coarsest first (Bloom5 .. Bloom1), stage tint * 0.2, each adding the coarser result.
 * @derived FRCPassPostProcessWeightedSampleSum::Process (rva 0x39e4900): radius = axis pixels * Size * 2 * 0.01.
 * @derived Compute1DGaussianFilterKernel (rva 0x39e45b0): weight exp(-x^2 / 2r), r <= 31, bilinear pair samples.
 * @derived GlobalShaderCache-PCD3D_SM5.bin TFilterPS<samples, combine>: the cooked filter DXBC itself.
 * @derived FPostProcessTonemapPS<0>::SetPS (rva 0x3a1a900): ColorScale1 = BloomIntensity, dirt tint * intensity.
 * Sizes, tints, threshold and intensity are the cooked PostProcess values (FPostProcessSettings defaults
 * where not overridden). Setup and downsample are the cooked DXBC pipelines built in wgpu_shim.c. */

#define ARK_BLOOM_STAGES 5u
#define ARK_BLOOM_SAMPLES 32u

typedef struct {
    WGPUTexture mip_tex[ARK_BLOOM_STAGES], ping_tex[ARK_BLOOM_STAGES], out_tex[ARK_BLOOM_STAGES];
    WGPUTextureView mip_view[ARK_BLOOM_STAGES], ping_view[ARK_BLOOM_STAGES], out_view[ARK_BLOOM_STAGES];
    WGPUBindGroupLayout bgl[2];
    WGPURenderPipeline pipe[ARK_BLOOM_SAMPLES + 1u][2];
    WGPURenderPipeline stage_pipe[ARK_BLOOM_STAGES][2];
    WGPUBuffer weights_cb[ARK_BLOOM_STAGES][2], offsets_cb[ARK_BLOOM_STAGES][2];
    WGPUBindGroup bg[ARK_BLOOM_STAGES][2];
    WGPUTexture dirt_tex;
    WGPUTextureView dirt_view;
    uint32_t w[ARK_BLOOM_STAGES], h[ARK_BLOOM_STAGES];
} ArkBloom;
static ArkBloom g_bloom;
/* Forward-declared cooked FPostProcessVS getters implemented in wgpu_eye.h */
static WGPUShaderModule ark_eye_pp_vs_shader(void);
static WGPUBindGroupLayout ark_eye_vs_bgl(void);

#include "wgpu_lensflare.h"

/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process (PostProcessWeightedSampleSum.cpp Compute1DGaussianFilterKernel)
static uint32_t ark_bloom_kernel(float radius, float *offsets, float *weights) {
    float r = fminf(fmaxf(radius, 1e-5f), (float)(ARK_BLOOM_SAMPLES - 1u));
    int ir = (int)ceilf(r);
    uint32_t n = 0;
    float total = 0.0f;
    for (int i = -ir; i <= ir && n < ARK_BLOOM_SAMPLES; i += 2) {
        float w0 = expf(-(float)(i * i) / (2.0f * r));
        float w1 = (i != ir) ? expf(-(float)((i + 1) * (i + 1)) / (2.0f * r)) : 0.0f;
        weights[n] = w0 + w1;
        offsets[n] = (float)i + w1 / (w0 + w1);
        total += w0 + w1;
        n++;
    }
    for (uint32_t i = 0; i < n; i++) weights[i] /= total;
    return n;
}

/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process (PostProcessing.cpp bloom stage targets)
static void ark_bloom_release_targets(void) {
    ark_lf_release_targets();
    for (uint32_t i = 0; i < ARK_BLOOM_STAGES; i++) {
        for (uint32_t a = 0; a < 2u; a++) {
            if (g_bloom.bg[i][a]) { g_api.wgpuBindGroupRelease(g_bloom.bg[i][a]); g_bloom.bg[i][a] = NULL; }
        }
        WGPUTextureView *views[3] = { &g_bloom.mip_view[i], &g_bloom.ping_view[i], &g_bloom.out_view[i] };
        WGPUTexture *texs[3] = { &g_bloom.mip_tex[i], &g_bloom.ping_tex[i], &g_bloom.out_tex[i] };
        for (uint32_t k = 0; k < 3u; k++) {
            if (*views[k]) { g_api.wgpuTextureViewRelease(*views[k]); *views[k] = NULL; }
            if (*texs[k]) { g_api.wgpuTextureRelease(*texs[k]); *texs[k] = NULL; }
        }
    }
}

/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process (PostProcessing.cpp half to 1/32 bloom mips)
static int32_t ark_bloom_create_targets(uint32_t width, uint32_t height) {
    WGPUTextureDescriptor d = WGPU_TEXTURE_DESCRIPTOR_INIT;
    d.mipLevelCount = 1; d.sampleCount = 1; d.dimension = WGPUTextureDimension_2D;
    d.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    d.format = WGPUTextureFormat_RGBA16Float;
    for (uint32_t i = 0; i < ARK_BLOOM_STAGES; i++) {
        g_bloom.w[i] = (width >> (i + 1u)) ? (width >> (i + 1u)) : 1u;
        g_bloom.h[i] = (height >> (i + 1u)) ? (height >> (i + 1u)) : 1u;
        d.size = (WGPUExtent3D){ g_bloom.w[i], g_bloom.h[i], 1 };
        g_bloom.mip_tex[i] = g_api.wgpuDeviceCreateTexture(g_host.device, &d);
        g_bloom.ping_tex[i] = g_api.wgpuDeviceCreateTexture(g_host.device, &d);
        g_bloom.out_tex[i] = g_api.wgpuDeviceCreateTexture(g_host.device, &d);
        if (!g_bloom.mip_tex[i] || !g_bloom.ping_tex[i] || !g_bloom.out_tex[i]) return -83;
        g_bloom.mip_view[i] = g_api.wgpuTextureCreateView(g_bloom.mip_tex[i], NULL);
        g_bloom.ping_view[i] = g_api.wgpuTextureCreateView(g_bloom.ping_tex[i], NULL);
        g_bloom.out_view[i] = g_api.wgpuTextureCreateView(g_bloom.out_tex[i], NULL);
    }
    ark_lf_create_targets(g_bloom.w[0], g_bloom.h[0]);
    return 0;
}

/* Loads cooked TFilterPS<n, combine>. Its offset interpolators exceed WebGPU's 16, so the same
 * UV + offset values are formed at the top of the fragment stage; the cooked math is untouched. */
/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process cooked Engine/GlobalShaderCache-PCD3D_SM5 TFilterPS shader
static char *ark_bloom_filter_wgsl(uint32_t n, uint32_t combine) {
    char root[1024], path[1280], name[32];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return NULL;
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);
    snprintf(name, sizeof(name), "TFilterPS%u%u", n, combine);
    uint8_t *dx = NULL; size_t dx_len = 0;
    if (ark_dxbc_find_in_global_cache(path, name, &dx, &dx_len) != 0) return NULL;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs";
    char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
    int rc = ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err));
    free(dx);
    if (rc != 0) { fprintf(stderr, "[DXBC->WGSL] %s transpile failed: %s\n", name, err); return NULL; }
    const char *st = strstr(ps, "struct DxbcIn {");
    const char *st_end = st ? strstr(st, "};") : NULL;
    size_t cap = strlen(ps) + 2048u, len = 0;
    char *out = st_end ? (char *)malloc(cap) : NULL;
    if (!out) { free(ps); return NULL; }
    len += (size_t)snprintf(out, cap, "%.*sstruct DxbcIn {\n  @builtin(position) pos: vec4<f32>,\n  @location(0) in0: vec4<f32>,\n", (int)(st - ps), ps);
    const char *cur = st_end;
    for (uint32_t i = 1u; i <= (n + 1u) / 2u; i++) {
        char from[64], to[96];
        snprintf(from, sizeof(from), "= dx_in.in%u;", i);
        snprintf(to, sizeof(to), "= vec4<f32>(dx_in.in0.xy, dx_in.in0.yx) + ofs[%uu];", i - 1u);
        const char *at = strstr(cur, from);
        if (!at) { free(out); free(ps); return NULL; }
        len += (size_t)snprintf(out + len, cap - len, "%.*s%s", (int)(at - cur), cur, to);
        cur = at + strlen(from);
    }
    snprintf(out + len, cap - len, "%s\n@group(0) @binding(1) var<uniform> ofs: array<vec4<f32>, 16>;\n", cur);
    free(ps);
    return out;
}

/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process TFilterPS shader bindings
static WGPUBindGroupLayout ark_bloom_layout(uint32_t combine) {
    if (g_bloom.bgl[combine]) return g_bloom.bgl[combine];
    const uint32_t bindings[6] = { 0u, 1u, 16u, 32u, 17u, 33u };
    uint32_t count = combine ? 6u : 4u;
    WGPUBindGroupLayoutEntry e[6];
    for (uint32_t i = 0; i < count; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        e[i] = init; e[i].binding = bindings[i]; e[i].visibility = WGPUShaderStage_Fragment;
        if (bindings[i] < 16u) e[i].buffer.type = WGPUBufferBindingType_Uniform;
        else if (bindings[i] < 32u) e[i].sampler.type = WGPUSamplerBindingType_Filtering;
        else { e[i].texture.sampleType = WGPUTextureSampleType_Float; e[i].texture.viewDimension = WGPUTextureViewDimension_2D; }
    }
    WGPUBindGroupLayoutDescriptor ld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; ld.entryCount = count; ld.entries = e;
    g_bloom.bgl[combine] = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &ld);
    return g_bloom.bgl[combine];
}

/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process TFilterPS shader permutation
static WGPURenderPipeline ark_bloom_pipeline(uint32_t n, uint32_t combine) {
    if (g_bloom.pipe[n][combine]) return g_bloom.pipe[n][combine];
    char *wgsl = ark_bloom_filter_wgsl(n, combine);
    if (!wgsl) return NULL;
    WGPUShaderSourceWGSL src = WGPU_SHADER_SOURCE_WGSL_INIT; src.code = sv(wgsl);
    WGPUShaderModuleDescriptor md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; md.nextInChain = &src.chain;
    WGPUShaderModule mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &md);
    free(wgsl);
    WGPUShaderModule pp_vs = ark_eye_pp_vs_shader();
    WGPUBindGroupLayout vs_bgl = ark_eye_vs_bgl();
    if (!pp_vs || !vs_bgl) { g_api.wgpuShaderModuleRelease(mod); return NULL; }
    WGPUBindGroupLayout bgl = ark_bloom_layout(combine);
    WGPUBindGroupLayout bgls[2] = { bgl, vs_bgl };
    WGPUPipelineLayoutDescriptor pl = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pl.bindGroupLayoutCount = 2; pl.bindGroupLayouts = bgls;
    WGPUPipelineLayout layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pl);
    WGPUVertexAttribute va[2] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
    };
    WGPUVertexBufferLayout vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    vbl.arrayStride = 32u; vbl.stepMode = WGPUVertexStepMode_Vertex; vbl.attributeCount = 2u; vbl.attributes = va;
    WGPUColorTargetState ct = WGPU_COLOR_TARGET_STATE_INIT; ct.format = WGPUTextureFormat_RGBA16Float; ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT; fs.module = mod; fs.entryPoint = sv("fs"); fs.targetCount = 1; fs.targets = &ct;
    WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rp.layout = layout; rp.vertex.module = pp_vs; rp.vertex.entryPoint = sv("vs_pp_dxbc");
    rp.vertex.bufferCount = 1u; rp.vertex.buffers = &vbl;
    rp.primitive.topology = WGPUPrimitiveTopology_TriangleList; rp.primitive.cullMode = WGPUCullMode_None;
    rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
    g_bloom.pipe[n][combine] = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
    g_api.wgpuPipelineLayoutRelease(layout);
    g_api.wgpuShaderModuleRelease(mod);
    fprintf(stderr, "[DXBC->WGSL] loaded TFilterPS<%u samples, combine %u>\n", n, combine);
    return g_bloom.pipe[n][combine];
}

/* Stage 0 is Bloom5 on the 1/32 mip, stage 4 is Bloom1 on the half-res setup output. The y pass of
 * every later stage adds the coarser stage's result through the shader's additive input. */
/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process (AddGaussianBlurPass X then Y inputs)
static void ark_bloom_create_bind_groups(void) {
    if (!g_bloom.weights_cb[0][0]) {
        WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
        bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        for (uint32_t i = 0; i < ARK_BLOOM_STAGES; i++) {
            for (uint32_t a = 0; a < 2u; a++) {
                bd.size = ARK_BLOOM_SAMPLES * 16u; g_bloom.weights_cb[i][a] = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
                bd.size = 16u * 16u; g_bloom.offsets_cb[i][a] = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
            }
        }
    }
    if (!g_bloom.mip_view[0] || !g_host.clamp_sampler) return;
    for (uint32_t st = 0; st < ARK_BLOOM_STAGES; st++) {
        uint32_t m = ARK_BLOOM_STAGES - 1u - st;
        for (uint32_t a = 0; a < 2u; a++) {
            uint32_t combine = (a && st) ? 1u : 0u;
            WGPUBindGroupEntry e[6];
            for (uint32_t i = 0; i < 6u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
            e[0].binding = 0;  e[0].buffer = g_bloom.weights_cb[st][a]; e[0].size = ARK_BLOOM_SAMPLES * 16u;
            e[1].binding = 1;  e[1].buffer = g_bloom.offsets_cb[st][a]; e[1].size = 16u * 16u;
            e[2].binding = 16; e[2].sampler = g_host.clamp_sampler;
            e[3].binding = 32; e[3].textureView = a ? g_bloom.ping_view[m] : g_bloom.mip_view[m];
            e[4].binding = 17; e[4].sampler = g_host.clamp_sampler;
            e[5].binding = 33; e[5].textureView = combine ? g_bloom.out_view[m + 1u] : NULL;
            WGPUBindGroupDescriptor bd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            bd.layout = ark_bloom_layout(combine); bd.entryCount = combine ? 6u : 4u; bd.entries = e;
            g_bloom.bg[st][a] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bd);
        }
    }
    ark_lf_create_bind_groups(g_bloom.out_view[0], g_bloom.out_view[2]);
}

/* cooked: 5 rows of { BloomNSize, tint.r, tint.g, tint.b } for N = 1..5. */
/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process (cooked FPostProcessSettings Bloom1..5 Size and Tint)
static void ark_bloom_write(const float *cooked) {
    if (!g_bloom.weights_cb[0][0]) return;
    ark_lf_write_from_bloom(cooked);
    for (uint32_t st = 0; st < ARK_BLOOM_STAGES; st++) {
        uint32_t m = ARK_BLOOM_STAGES - 1u - st;
        const float *row = cooked + m * 4u;
        for (uint32_t a = 0; a < 2u; a++) {
            float weights[ARK_BLOOM_SAMPLES * 4u]; memset(weights, 0, sizeof(weights));
            float offsets[16u * 4u]; memset(offsets, 0, sizeof(offsets));
            float off[ARK_BLOOM_SAMPLES], wt[ARK_BLOOM_SAMPLES];
            float axis = (float)(a ? g_bloom.h[m] : g_bloom.w[m]);
            uint32_t n = ark_bloom_kernel(axis * row[0] * 2.0f * 0.01f, off, wt);
            for (uint32_t i = 0; i < n; i++) {
                for (uint32_t c = 0; c < 3u; c++) weights[i * 4u + c] = wt[i] * (a ? row[1u + c] * 0.2f : 1.0f);
                weights[i * 4u + 3u] = wt[i];
                /* The shader reads sample pairs as .xy then .wz. */
                offsets[(i / 2u) * 4u + ((i & 1u) ? (a ? 2u : 3u) : a)] = off[i] / axis;
            }
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_bloom.weights_cb[st][a], 0, weights, sizeof(weights));
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_bloom.offsets_cb[st][a], 0, offsets, sizeof(offsets));
            g_bloom.stage_pipe[st][a] = ark_bloom_pipeline(n, (a && st) ? 1u : 0u);
        }
    }
}

/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process TFilterPS shader fullscreen draw
static void ark_bloom_pass(WGPUCommandEncoder enc, WGPUTextureView dst, WGPURenderPipeline pipe, WGPUBindGroup bg, WGPUBindGroup eye_bg, WGPUBuffer eye_vbo) {
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = dst; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rd.colorAttachmentCount = 1; rd.colorAttachments = &ca;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
    if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
    if (eye_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, eye_vbo, 0, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
}

/* Setup (half res) -> 4 downsamples -> 5 x/y gaussian stages; returns the draw count. */
/// @derived UE4 ShooterGame.exe FRCPassPostProcessWeightedSampleSum::Process (PostProcessing.cpp bloom downsample and gaussian chain)
static uint32_t ark_bloom_encode(WGPUCommandEncoder enc, WGPUBindGroup eye_bg, WGPUBuffer eye_vbo) {
    if (!g_host.bloom_setup_pipeline || !g_host.bloom_setup_bg || !g_host.downsample_pipeline || !g_bloom.bg[0][0] || !g_bloom.stage_pipe[0][0]) return 0u;
    {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ca.view = g_bloom.mip_view[0]; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rd.colorAttachmentCount = 1; rd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_host.bloom_setup_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_host.bloom_setup_bg, 0, NULL);
        if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
        if (eye_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, eye_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
    }
    for (uint32_t i = 0; i + 1u < ARK_BLOOM_STAGES; i++) {
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ca.view = g_bloom.mip_view[i + 1u]; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rd.colorAttachmentCount = 1; rd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_host.downsample_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_host.downsample_bg[i], 0, NULL);
        if (eye_bg) g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, eye_bg, 0, NULL);
        if (eye_vbo) g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, eye_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
    }
    for (uint32_t st = 0; st < ARK_BLOOM_STAGES; st++) {
        uint32_t m = ARK_BLOOM_STAGES - 1u - st;
        ark_bloom_pass(enc, g_bloom.ping_view[m], g_bloom.stage_pipe[st][0], g_bloom.bg[st][0], eye_bg, eye_vbo);
        ark_bloom_pass(enc, g_bloom.out_view[m], g_bloom.stage_pipe[st][1], g_bloom.bg[st][1], eye_bg, eye_vbo);
    }
    return ARK_BLOOM_STAGES * 3u + ark_lf_encode(enc, eye_bg, eye_vbo);
}

/* FPostProcessTonemapPS0 inputs: t0 = BloomDirtMask, t1 = scene, t2 = bloom, t3 = LUT. */
/// @derived UE4 ShooterGame.exe FRCPassPostProcessTonemap::Process (PostProcessTonemap.cpp shader inputs t0 to t3)
static void rebuild_tonemap_bg(void) {
    if (g_host.tonemap_bg) { g_api.wgpuBindGroupRelease(g_host.tonemap_bg); g_host.tonemap_bg = NULL; }
    if (g_host.tonemap_bgl && g_host.tonemap_cb0 && g_host.tonemap_cb1 && g_host.clamp_sampler && g_host.default_black_view && g_host.default_white_view && g_host.lut_3d_view) {
        WGPUBindGroupEntry te[10];
        for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; te[i] = init; }
        te[0].binding = 0;  te[0].buffer = g_host.tonemap_cb0; te[0].size = 33u * 16u;
        te[1].binding = 1;  te[1].buffer = g_host.tonemap_cb1; te[1].size = 16u;
        te[2].binding = 16; te[2].sampler = g_host.clamp_sampler;
        te[3].binding = 17; te[3].sampler = g_host.clamp_sampler;
        te[4].binding = 18; te[4].sampler = g_host.clamp_sampler;
        te[5].binding = 19; te[5].sampler = g_host.clamp_sampler;
        te[6].binding = 32; te[6].textureView = g_bloom.dirt_view ? g_bloom.dirt_view : g_host.default_black_view;
        te[7].binding = 33; te[7].textureView = g_host.gbuf_dir_view;
        te[8].binding = 34; te[8].textureView = (g_lf.out_view && g_lf.base_pipe && g_lf.flare_pipe && g_host.bloom_setup_pipeline) ? g_lf.out_view : ((g_bloom.out_view[0] && g_host.bloom_setup_pipeline) ? g_bloom.out_view[0] : g_host.default_black_view);
        te[9].binding = 35; te[9].textureView = g_host.lut_3d_view;
        WGPUBindGroupDescriptor tbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        tbgd.layout = g_host.tonemap_bgl; tbgd.entryCount = 10; tbgd.entries = te;
        g_host.tonemap_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &tbgd);
    }
}

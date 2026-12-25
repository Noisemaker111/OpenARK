/* Real cooked UE 4.5 Exponential Height Fog (`FExponentialHeightFogPS<1>`, 1584B DXBC, 41 SM5 ops)
 * transpiled directly from `Engine/GlobalShaderCache-PCD3D_SM5.bin` via `dxbc_wgsl.c`.
 * Blends physical exponential height-falloff inscattering + directional sun inscattering onto HDR
 * `gbuf_dir_view` when `WeatherGlobalOutdoorrFog` / cave `FogDensity > 0` (zero-cost skip at clear noon).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1>, FHeightFogVS */
#ifndef OPENARK_WGPU_FOG_H
#define OPENARK_WGPU_FOG_H

#include "wgpu_eye.h"
#include "wgpu_point_light.h"

static struct {
    WGPUShaderModule shader;
    WGPUBindGroupLayout bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline pipeline;
    WGPUBuffer cb0; /* 5 vec4: ExponentialFogParameters, Color, InscatteringDir, DirColor, DirStart */
    WGPUBuffer cb1; /* 40 vec4: inv_vp[0..3], cam_pos[4], InvDeviceZToWorldZ[39] */
    WGPUBindGroup bg;
    uint8_t active;
} g_fog;

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1> */
static void ark_fog_release(void) {
    ark_pt_release();
    ark_eye_release();
    if (g_fog.bg) g_api.wgpuBindGroupRelease(g_fog.bg);
    if (g_fog.cb1) g_api.wgpuBufferRelease(g_fog.cb1);
    if (g_fog.cb0) g_api.wgpuBufferRelease(g_fog.cb0);
    if (g_fog.pipeline) g_api.wgpuRenderPipelineRelease(g_fog.pipeline);
    if (g_fog.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_fog.pipe_layout);
    if (g_fog.bgl) g_api.wgpuBindGroupLayoutRelease(g_fog.bgl);
    if (g_fog.shader) g_api.wgpuShaderModuleRelease(g_fog.shader);
    memset(&g_fog, 0, sizeof(g_fog));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1> */
static void ark_fog_rebuild_bg(void) {
    ark_pt_rebuild_bg();
    ark_eye_rebuild_bg();
    if (!g_host.device || !g_fog.bgl || !g_fog.cb0 || !g_fog.cb1 || !g_ssr.hzb_view) return;
    if (g_fog.bg) { g_api.wgpuBindGroupRelease(g_fog.bg); g_fog.bg = NULL; }
    WGPUBindGroupEntry e[6];
    for (uint32_t i = 0; i < 6u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
    e[0].binding = 0;  e[0].buffer = g_fog.cb0; e[0].size = 5u * 16u;
    e[1].binding = 1;  e[1].buffer = g_fog.cb1; e[1].size = 40u * 16u;
    e[2].binding = 16; e[2].sampler = g_host.nearest_sampler;
    e[3].binding = 17; e[3].sampler = g_host.clamp_sampler;
    e[4].binding = 32; e[4].textureView = g_ssr.hzb_view;
    e[5].binding = 33; e[5].textureView = g_host.default_white_view;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_fog.bgl; bgd.entryCount = 6; bgd.entries = e;
    g_fog.bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1>, FHeightFogVS */
static void ark_fog_init(void) {
    ark_pt_init();
    if (!g_host.device || g_fog.pipeline) return;
    char root[512], path[640], err[256];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);
    uint8_t *dx = NULL; size_t dx_len = 0;
    if (ark_dxbc_find_in_global_cache(path, "FExponentialHeightFogPS<1>", &dx, &dx_len) != 0 || !dx) return;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_fog_dxbc";
    char *ps_wgsl = NULL; ArkDxbcInfo info; memset(&info, 0, sizeof(info));
    int rc = ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps_wgsl, &info, err, sizeof(err));
    free(dx);
    if (rc != 0 || !ps_wgsl) { free(ps_wgsl); return; }

    /* Minimal FHeightFogVS fullscreen triangle adapter computing per-unit-depth camera ray in UE4 Z-up. */
    static const char *fog_vs =
        "\nstruct FogVOut { @builtin(position) pos: vec4<f32>, @location(0) in0: vec4<f32>, @location(1) in1: vec4<f32>, };\n"
        "@vertex fn vs_fog_dxbc(@builtin(vertex_index) vid: u32) -> FogVOut {\n"
        "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
        "  let xy = p[vid];\n"
        "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
        "  let ivp = mat4x4<f32>(cb1[0u], cb1[1u], cb1[2u], cb1[3u]);\n"
        "  let wp = ivp * vec4<f32>(xy, 0.5, 1.0);\n"
        "  let off = (wp.xyz / wp.w) - cb1[4u].xyz;\n"
        "  let ray_ue = vec3<f32>(off.x, off.z, off.y) * cb1[5u].x;\n"
        "  return FogVOut(vec4<f32>(xy, 0.0, 1.0), vec4<f32>(uv, 0.0, 1.0), vec4<f32>(ray_ue, 1.0));\n"
        "}\n";

    size_t flen = strlen(ps_wgsl) + strlen(fog_vs) + 1u;
    char *full = (char *)malloc(flen);
    if (full) {
        memcpy(full, ps_wgsl, strlen(ps_wgsl));
        memcpy(full + strlen(ps_wgsl), fog_vs, strlen(fog_vs) + 1u);
        WGPUShaderSourceWGSL wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
        wgsl.code = sv(full);
        WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
        smd.nextInChain = &wgsl.chain;
        g_fog.shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
        free(full);
    }
    free(ps_wgsl);
    if (!g_fog.shader) return;

    fprintf(stderr, "[DXBC->WGSL] loaded FExponentialHeightFogPS<1> (%uB DXBC, %u SM5 ops)\n",
            (unsigned)dx_len, (unsigned)info.num_instrs);

    WGPUBindGroupLayoutEntry le[6];
    for (uint32_t i = 0; i < 6u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        le[i] = init; le[i].visibility = WGPUShaderStage_Fragment;
    }
    le[0].binding = 0;  le[0].buffer.type = WGPUBufferBindingType_Uniform;
    le[1].binding = 1;  le[1].buffer.type = WGPUBufferBindingType_Uniform; le[1].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    le[2].binding = 16; le[2].sampler.type = WGPUSamplerBindingType_NonFiltering;
    le[3].binding = 17; le[3].sampler.type = WGPUSamplerBindingType_Filtering;
    le[4].binding = 32; le[4].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; le[4].texture.viewDimension = WGPUTextureViewDimension_2D;
    le[5].binding = 33; le[5].texture.sampleType = WGPUTextureSampleType_Float; le[5].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bgld.entryCount = 6; bgld.entries = le;
    g_fog.bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bgld);
    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pld.bindGroupLayoutCount = 1; pld.bindGroupLayouts = &g_fog.bgl;
    g_fog.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUBufferDescriptor bd0 = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd0.size = 5u * 16u; bd0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_fog.cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd0);
    WGPUBufferDescriptor bd1 = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd1.size = 40u * 16u; bd1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_fog.cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd1);

    /* UE 4.5 Fog blend: out = FogInscatter.rgb + SceneColor.rgb * FogTransmittance (v_out0.w) */
    WGPUBlendState bl = WGPU_BLEND_STATE_INIT;
    bl.color.operation = WGPUBlendOperation_Add;
    bl.color.srcFactor = WGPUBlendFactor_One;
    bl.color.dstFactor = WGPUBlendFactor_SrcAlpha;
    bl.alpha.operation = WGPUBlendOperation_Add;
    bl.alpha.srcFactor = WGPUBlendFactor_Zero;
    bl.alpha.dstFactor = WGPUBlendFactor_One;
    WGPUColorTargetState ct = WGPU_COLOR_TARGET_STATE_INIT;
    ct.format = WGPUTextureFormat_RGBA16Float; ct.blend = &bl; ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    fs.module = g_fog.shader; fs.entryPoint = sv("fs_fog_dxbc"); fs.targetCount = 1; fs.targets = &ct;
    WGPURenderPipelineDescriptor rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rpd.layout = g_fog.pipe_layout;
    rpd.vertex.module = g_fog.shader; rpd.vertex.entryPoint = sv("vs_fog_dxbc");
    rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    rpd.multisample.count = 1; rpd.multisample.mask = 0xFFFFFFFFu;
    rpd.fragment = &fs;
    g_fog.pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rpd);
    ark_fog_rebuild_bg();
    ark_eye_init();
}

/* Uploads FExponentialHeightFogPS<1> constant buffers from cooked WeatherGlobalOutdoorrFog params.
 * @derived ShooterGame.exe FExponentialHeightFogShaderParameters::Set, WeatherGlobalOutdoorrFog */
static void ark_fog_update_cb(
    const float *inv_vp,
    float camx, float camy, float camz,
    const float *fog_cb0,
    int active
) {
    g_fog.active = (active && g_fog.pipeline && g_fog.bg) ? 1u : 0u;
    if (!g_fog.active || !g_fog.cb0 || !g_fog.cb1) return;
    float w_mid = inv_vp[11] * 0.5f + inv_vp[15];
    if (fabsf(w_mid) <= 0.0f) { g_fog.active = 0u; return; }
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_fog.cb0, 0, fog_cb0, 5u * 4u * sizeof(float));

    float cb1[40 * 4]; memset(cb1, 0, sizeof(cb1));
    memcpy(&cb1[0], inv_vp, 64u);
    cb1[4 * 4 + 0] = camx; cb1[4 * 4 + 1] = camy; cb1[4 * 4 + 2] = camz; cb1[4 * 4 + 3] = 1.0f;
    cb1[5 * 4 + 0] = w_mid; /* 1 / z_mid -> scales off to per-unit-depth camera ray */
    cb1[39 * 4 + 2] = -inv_vp[11];
    cb1[39 * 4 + 3] = -(inv_vp[11] + inv_vp[15]);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_fog.cb1, 0, cb1, sizeof(cb1));
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FExponentialHeightFogPS<1> */
static uint32_t ark_fog_encode(WGPUCommandEncoder enc) {
    uint32_t draws = ark_pt_encode(enc) + ark_eye_encode(enc);
    if (!g_fog.active || !g_fog.pipeline || !g_fog.bg || !g_host.gbuf_dir_view) return draws;
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
    WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(rp, g_fog.pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0, g_fog.bg, 0, NULL);
    g_api.wgpuRenderPassEncoderDraw(rp, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(rp);
    g_api.wgpuRenderPassEncoderRelease(rp);
    return draws + 1u;
}

#endif /* OPENARK_WGPU_FOG_H */

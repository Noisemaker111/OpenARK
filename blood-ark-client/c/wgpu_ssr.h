/* Real UE 4.5 Screen-Space Reflections Pass (Pass 2.7)
 * Transpiles Wildcard's cooked `FPostProcessScreenSpaceReflectionsPS121` (5776B DXBC, 200 SM5 ops)
 * directly from `Engine/GlobalShaderCache-PCD3D_SM5.bin` via `dxbc_wgsl.c`.
 * A minimal 2-MRT prep copy extracts per-pixel roughness (`gbuf_nrm.a`) and UE4 Reverse-Z HZB
 * (`1.0 - gbuf_depth.r`), and copies `gbuf_dir_tex` -> `hdr_sky_tex` so the cooked DXBC SSR shader
 * reflects real lit trees, cliffs, and boulders onto water and glossy wet shoreline sand.
 * Included by wgpu_shim.c after wgpu_land.h and before wgpu_env.h. */
#ifndef OPENARK_WGPU_SSR_H
#define OPENARK_WGPU_SSR_H

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121, TDeferredLightPS
 * @derived Maps/TheIslandSubMaps/C3_Near_WIP.umap Palm01Leaf_MatIns, BananaTreeLeaf_MatIns, Plant05Leaf_MatIns */
static const char *ARK_SSR_PREP_WGSL =
    "@group(0) @binding(0) var t_nrm: texture_2d<f32>;\n"
    "@group(0) @binding(1) var t_dep: texture_2d<f32>;\n"
    "@group(0) @binding(2) var t_alb: texture_2d<f32>;\n"
    "struct POut { @location(0) rough: vec4<f32>, @location(1) hzb: f32, };\n"
    "@vertex fn vs_ssr_prep(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {\n"
    "  let t = 2.0 + 1.0;\n"
    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(t, -1.0), vec2<f32>(-1.0, t));\n"
    "  return vec4<f32>(p[vid], 0.0, 1.0);\n"
    "}\n"
    "@fragment fn fs_ssr_prep(@builtin(position) pos: vec4<f32>) -> POut {\n"
    "  let px = vec2<i32>(pos.xy);\n"
    "  let r = textureLoad(t_nrm, px, 0).a;\n"
    "  let d = textureLoad(t_dep, px, 0).r;\n"
    "  let sss = sqrt(max(textureLoad(t_alb, px, 0).rgb, vec3<f32>(0.0))) * (0.25 * 0.5);\n"
    "  return POut(vec4<f32>(r, sss.x, sss.y, sss.z), 1.0 - d);\n"
    "}\n";

static struct {
    WGPUShaderModule prep_shader;
    WGPUBindGroupLayout prep_bgl;
    WGPUPipelineLayout prep_pipe_layout;
    WGPURenderPipeline prep_pipeline;
    WGPUBindGroup prep_bg;

    WGPUShaderModule ssr_shader;
    WGPUBindGroupLayout ssr_bgl;
    WGPUPipelineLayout ssr_pipe_layout;
    WGPURenderPipeline ssr_pipeline;
    WGPUBindGroup ssr_bg;
    WGPUBuffer cb0;
    WGPUBuffer cb1;

    WGPUShaderModule ibl_shader;
    WGPUBindGroupLayout ibl_bgl;
    WGPUPipelineLayout ibl_pipe_layout;
    WGPURenderPipeline ibl_pipeline;
    WGPUBindGroup ibl_bg;
    WGPUBuffer ibl_cb0;
    WGPUBuffer ibl_cb1;
    WGPUTexture sky_cube_tex;
    WGPUTextureView sky_cube_view;
    float cube_key[9];
    int cube_ready;

    WGPUTexture rough_tex, hzb_tex, brdf_tex;
    WGPUTextureView rough_view, hzb_view, brdf_view;
    uint32_t w, h;
} g_ssr;

#include "wgpu_fog.h"

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static void ark_ssr_release_bg(void) {
    if (g_ssr.ibl_bg) { g_api.wgpuBindGroupRelease(g_ssr.ibl_bg); g_ssr.ibl_bg = NULL; }
    if (g_ssr.ssr_bg) { g_api.wgpuBindGroupRelease(g_ssr.ssr_bg); g_ssr.ssr_bg = NULL; }
    if (g_ssr.prep_bg) { g_api.wgpuBindGroupRelease(g_ssr.prep_bg); g_ssr.prep_bg = NULL; }
    if (g_ssr.rough_view) { g_api.wgpuTextureViewRelease(g_ssr.rough_view); g_ssr.rough_view = NULL; }
    if (g_ssr.rough_tex) { g_api.wgpuTextureRelease(g_ssr.rough_tex); g_ssr.rough_tex = NULL; }
    if (g_ssr.hzb_view) { g_api.wgpuTextureViewRelease(g_ssr.hzb_view); g_ssr.hzb_view = NULL; }
    if (g_ssr.hzb_tex) { g_api.wgpuTextureRelease(g_ssr.hzb_tex); g_ssr.hzb_tex = NULL; }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static void ark_ssr_release(void) {
    ark_ssr_release_bg();
    if (g_ssr.brdf_view) { g_api.wgpuTextureViewRelease(g_ssr.brdf_view); g_ssr.brdf_view = NULL; }
    if (g_ssr.brdf_tex) { g_api.wgpuTextureRelease(g_ssr.brdf_tex); g_ssr.brdf_tex = NULL; }
    if (g_ssr.ssr_pipeline) { g_api.wgpuRenderPipelineRelease(g_ssr.ssr_pipeline); g_ssr.ssr_pipeline = NULL; }
    if (g_ssr.ssr_pipe_layout) { g_api.wgpuPipelineLayoutRelease(g_ssr.ssr_pipe_layout); g_ssr.ssr_pipe_layout = NULL; }
    if (g_ssr.ssr_bgl) { g_api.wgpuBindGroupLayoutRelease(g_ssr.ssr_bgl); g_ssr.ssr_bgl = NULL; }
    if (g_ssr.ssr_shader) { g_api.wgpuShaderModuleRelease(g_ssr.ssr_shader); g_ssr.ssr_shader = NULL; }
    if (g_ssr.cb0) { g_api.wgpuBufferRelease(g_ssr.cb0); g_ssr.cb0 = NULL; }
    if (g_ssr.cb1) { g_api.wgpuBufferRelease(g_ssr.cb1); g_ssr.cb1 = NULL; }
    if (g_ssr.ibl_pipeline) { g_api.wgpuRenderPipelineRelease(g_ssr.ibl_pipeline); g_ssr.ibl_pipeline = NULL; }
    if (g_ssr.ibl_pipe_layout) { g_api.wgpuPipelineLayoutRelease(g_ssr.ibl_pipe_layout); g_ssr.ibl_pipe_layout = NULL; }
    if (g_ssr.ibl_bgl) { g_api.wgpuBindGroupLayoutRelease(g_ssr.ibl_bgl); g_ssr.ibl_bgl = NULL; }
    if (g_ssr.ibl_shader) { g_api.wgpuShaderModuleRelease(g_ssr.ibl_shader); g_ssr.ibl_shader = NULL; }
    if (g_ssr.ibl_cb0) { g_api.wgpuBufferRelease(g_ssr.ibl_cb0); g_ssr.ibl_cb0 = NULL; }
    if (g_ssr.ibl_cb1) { g_api.wgpuBufferRelease(g_ssr.ibl_cb1); g_ssr.ibl_cb1 = NULL; }
    if (g_ssr.sky_cube_view) { g_api.wgpuTextureViewRelease(g_ssr.sky_cube_view); g_ssr.sky_cube_view = NULL; }
    if (g_ssr.sky_cube_tex) { g_api.wgpuTextureRelease(g_ssr.sky_cube_tex); g_ssr.sky_cube_tex = NULL; }
    g_ssr.cube_ready = 0;
    if (g_ssr.prep_pipeline) { g_api.wgpuRenderPipelineRelease(g_ssr.prep_pipeline); g_ssr.prep_pipeline = NULL; }
    if (g_ssr.prep_pipe_layout) { g_api.wgpuPipelineLayoutRelease(g_ssr.prep_pipe_layout); g_ssr.prep_pipe_layout = NULL; }
    if (g_ssr.prep_bgl) { g_api.wgpuBindGroupLayoutRelease(g_ssr.prep_bgl); g_ssr.prep_bgl = NULL; }
    if (g_ssr.prep_shader) { g_api.wgpuShaderModuleRelease(g_ssr.prep_shader); g_ssr.prep_shader = NULL; }
    ark_fog_release();
}

/* Generates UE4 PreIntegratedGF EnvBRDF LUT (32x32 RGBA8) for FPostProcessScreenSpaceReflectionsPS121 t7.
 * @derived ShooterGame.exe FSystemTextures::InitializeCommonTextures PreIntegratedGF (Karis EnvBRDFApprox) */
static void ark_ssr_create_brdf_lut(void) {
    if (g_ssr.brdf_view || !g_host.device) return;
    uint8_t px[32u * 32u * 4u];
    for (uint32_t y = 0; y < 32u; y++) {
        float r = ((float)y + 0.5f) / 32.0f;
        float r0 = r * -1.0f + 1.0f, r1 = r * -0.0275f + 0.0425f, r2 = r * -0.572f + 1.04f, r3 = r * 0.022f - 0.04f;
        for (uint32_t x = 0; x < 32u; x++) {
            float ndv = ((float)x + 0.5f) / 32.0f;
            float a004 = fminf(r0 * r0, exp2f(-9.28f * ndv)) * r0 + r1;
            float s = fmaxf(0.0f, fminf(-1.04f * a004 + r2, 1.0f));
            float b = fmaxf(0.0f, fminf(1.04f * a004 + r3, 1.0f));
            uint32_t off = (y * 32u + x) * 4u;
            px[off + 0u] = (uint8_t)(s * 255.0f + 0.5f);
            px[off + 1u] = (uint8_t)(b * 255.0f + 0.5f);
            px[off + 2u] = 0u;
            px[off + 3u] = 255u;
        }
    }
    create_gpu_texture_2d(ARK_TEX_RGBA8, 32u, 32u, px, sizeof(px), &g_ssr.brdf_tex, &g_ssr.brdf_view);
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static void ark_ssr_init(void) {
    if (!g_host.device || g_ssr.ssr_pipeline) return;
    ark_ssr_create_brdf_lut();

    /* 1. Prep pipeline (extracts gbuf_nrm.a -> rough_tex and 1 - gbuf_depth.r -> Reverse-Z hzb_tex) */
    WGPUShaderSourceWGSL pwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    pwgsl.code = sv(ARK_SSR_PREP_WGSL);
    WGPUShaderModuleDescriptor psmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    psmd.nextInChain = &pwgsl.chain;
    g_ssr.prep_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &psmd);
    if (!g_ssr.prep_shader) return;

    WGPUBindGroupLayoutEntry pe[3];
    for (uint32_t i = 0; i < 3u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        pe[i] = init; pe[i].binding = i; pe[i].visibility = WGPUShaderStage_Fragment;
        pe[i].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat;
        pe[i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    WGPUBindGroupLayoutDescriptor pbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    pbgld.entryCount = 3; pbgld.entries = pe;
    g_ssr.prep_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pbgld);
    WGPUPipelineLayoutDescriptor ppld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    ppld.bindGroupLayoutCount = 1; ppld.bindGroupLayouts = &g_ssr.prep_bgl;
    g_ssr.prep_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &ppld);

    WGPUColorTargetState pct[2] = { WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT };
    pct[0].format = WGPUTextureFormat_RGBA8Unorm; pct[0].writeMask = WGPUColorWriteMask_All;
    pct[1].format = WGPUTextureFormat_R32Float;   pct[1].writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState pfs = WGPU_FRAGMENT_STATE_INIT;
    pfs.module = g_ssr.prep_shader; pfs.entryPoint = sv("fs_ssr_prep"); pfs.targetCount = 2; pfs.targets = pct;
    WGPURenderPipelineDescriptor prpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    prpd.layout = g_ssr.prep_pipe_layout;
    prpd.vertex.module = g_ssr.prep_shader; prpd.vertex.entryPoint = sv("vs_ssr_prep");
    prpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    prpd.primitive.frontFace = WGPUFrontFace_CCW; prpd.primitive.cullMode = WGPUCullMode_None;
    prpd.multisample.count = 1; prpd.multisample.mask = 0xFFFFFFFFu;
    prpd.fragment = &pfs;
    g_ssr.prep_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &prpd);

    /* 2. Real cooked FPostProcessScreenSpaceReflectionsPS121 DXBC -> WGSL */
    char root[1024], path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(path, sizeof(path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", root);
    uint8_t *dx = NULL; size_t dx_len = 0;
    if (ark_dxbc_find_in_global_cache(path, "FPostProcessScreenSpaceReflectionsPS121", &dx, &dx_len) != 0) return;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_ssr_dxbc";
    char *ps_wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
    int rc = ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps_wgsl, &info, err, sizeof(err));
    free(dx);
    if (rc != 0 || !ps_wgsl) { fprintf(stderr, "[DXBC->WGSL] SSR121 transpile failed: %s\n", err); return; }

    static const char *ssr_vs =
        "\nstruct SsrVOut { @builtin(position) pos: vec4<f32>, @location(0) in0: vec4<f32>, };\n"
        "@vertex fn vs_ssr_dxbc(@builtin(vertex_index) vid: u32) -> SsrVOut {\n"
        "  let t = 2.0 + 1.0;\n"
        "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(t, -1.0), vec2<f32>(-1.0, t));\n"
        "  let xy = p[vid];\n"
        "  return SsrVOut(vec4<f32>(xy, 0.0, 1.0), vec4<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5, xy.x, xy.y));\n"
        "}\n";
    size_t full_len = strlen(ps_wgsl) + strlen(ssr_vs) + 1u;
    char *full_wgsl = (char *)malloc(full_len);
    if (!full_wgsl) { free(ps_wgsl); return; }
    memcpy(full_wgsl, ps_wgsl, strlen(ps_wgsl));
    memcpy(full_wgsl + strlen(ps_wgsl), ssr_vs, strlen(ssr_vs) + 1u);
    free(ps_wgsl);

    WGPUShaderSourceWGSL swgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    swgsl.code = sv(full_wgsl);
    WGPUShaderModuleDescriptor ssmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    ssmd.nextInChain = &swgsl.chain;
    g_ssr.ssr_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &ssmd);
    free(full_wgsl);
    if (!g_ssr.ssr_shader) return;
    fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessScreenSpaceReflectionsPS121 (%uB DXBC, %u SM5 ops)\n",
            (unsigned)dx_len, (unsigned)info.num_instrs);

    WGPUBindGroupLayoutEntry se[18];
    for (uint32_t i = 0; i < 18u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        se[i] = init; se[i].visibility = WGPUShaderStage_Fragment;
    }
    se[0].binding = 0; se[0].buffer.type = WGPUBufferBindingType_Uniform;
    se[1].binding = 1; se[1].buffer.type = WGPUBufferBindingType_Uniform;
    for (uint32_t i = 0; i < 8u; i++) {
        se[2u + i].binding = 16u + i;
        se[2u + i].sampler.type = (i == 4u || i == 6u) ? WGPUSamplerBindingType_NonFiltering : WGPUSamplerBindingType_Filtering;
        se[10u + i].binding = 32u + i;
        se[10u + i].texture.sampleType = (i == 4u || i == 6u) ? WGPUTextureSampleType_UnfilterableFloat : WGPUTextureSampleType_Float;
        se[10u + i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    WGPUBindGroupLayoutDescriptor sbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    sbgld.entryCount = 18; sbgld.entries = se;
    g_ssr.ssr_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sbgld);
    WGPUPipelineLayoutDescriptor spld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    spld.bindGroupLayoutCount = 1; spld.bindGroupLayouts = &g_ssr.ssr_bgl;
    g_ssr.ssr_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &spld);

    WGPUBufferDescriptor bd0 = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd0.size = 19u * 16u; bd0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_ssr.cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd0);
    WGPUBufferDescriptor bd1 = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd1.size = 48u * 16u; bd1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_ssr.cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd1);

    WGPUColorTargetState sct = WGPU_COLOR_TARGET_STATE_INIT;
    sct.format = WGPUTextureFormat_RGBA16Float; sct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState sfs = WGPU_FRAGMENT_STATE_INIT;
    sfs.module = g_ssr.ssr_shader; sfs.entryPoint = sv("fs_ssr_dxbc"); sfs.targetCount = 1; sfs.targets = &sct;
    WGPURenderPipelineDescriptor srpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    srpd.layout = g_ssr.ssr_pipe_layout;
    srpd.vertex.module = g_ssr.ssr_shader; srpd.vertex.entryPoint = sv("vs_ssr_dxbc");
    srpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    srpd.primitive.frontFace = WGPUFrontFace_CCW; srpd.primitive.cullMode = WGPUCullMode_None;
    srpd.multisample.count = 1; srpd.multisample.mask = 0xFFFFFFFFu;
    srpd.fragment = &sfs;
    g_ssr.ssr_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &srpd);

    /* 3. Real cooked UE 4.5 FReflectionApplyPS001 DXBC -> WGSL (Pass 2.75 Sky Cubemap IBL + Lagarde SpecularOcclusion) */
    uint8_t *ra_dx = NULL; size_t ra_len = 0;
    if (ark_dxbc_find_in_global_cache(path, "FReflectionApplyPS001", &ra_dx, &ra_len) == 0 && ra_dx) {
        ArkDxbcBindMap rbm; memset(&rbm, 0, sizeof(rbm)); rbm.entry_name = "fs_ra_dxbc";
        char *ra_wgsl = NULL; ArkDxbcInfo rinfo; char rerr[256] = {0};
        int rrc = ark_dxbc_to_wgsl(ra_dx, ra_len, &rbm, &ra_wgsl, &rinfo, rerr, sizeof(rerr));
        free(ra_dx);
        if (rrc == 0 && ra_wgsl) {
            size_t rlen = strlen(ra_wgsl) + strlen(ssr_vs) + 1u;
            char *rfull = (char *)malloc(rlen);
            if (rfull) {
                memcpy(rfull, ra_wgsl, strlen(ra_wgsl));
                memcpy(rfull + strlen(ra_wgsl), ssr_vs, strlen(ssr_vs) + 1u);
                WGPUShaderSourceWGSL rwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
                rwgsl.code = sv(rfull);
                WGPUShaderModuleDescriptor rsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
                rsmd.nextInChain = &rwgsl.chain;
                g_ssr.ibl_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &rsmd);
                free(rfull);
            }
            free(ra_wgsl);
        }
        if (g_ssr.ibl_shader) {
            fprintf(stderr, "[DXBC->WGSL] loaded FReflectionApplyPS001 (%uB DXBC, %u SM5 ops)\n",
                    (unsigned)ra_len, (unsigned)rinfo.num_instrs);
            WGPUBindGroupLayoutEntry ie[20];
            for (uint32_t i = 0; i < 20u; i++) {
                WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
                ie[i] = init; ie[i].visibility = WGPUShaderStage_Fragment;
            }
            ie[0].binding = 0; ie[0].buffer.type = WGPUBufferBindingType_Uniform;
            ie[1].binding = 1; ie[1].buffer.type = WGPUBufferBindingType_Uniform;
            for (uint32_t i = 0; i < 9u; i++) {
                ie[2u + i].binding = 16u + i;
                ie[2u + i].sampler.type = WGPUSamplerBindingType_Filtering;
                ie[11u + i].binding = 32u + i;
                ie[11u + i].texture.sampleType = WGPUTextureSampleType_Float;
                ie[11u + i].texture.viewDimension = (i == 6u || i == 7u) ? WGPUTextureViewDimension_Cube : WGPUTextureViewDimension_2D;
            }
            WGPUBindGroupLayoutDescriptor ibgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
            ibgld.entryCount = 20; ibgld.entries = ie;
            g_ssr.ibl_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &ibgld);
            WGPUPipelineLayoutDescriptor ipld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
            ipld.bindGroupLayoutCount = 1; ipld.bindGroupLayouts = &g_ssr.ibl_bgl;
            g_ssr.ibl_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &ipld);
            WGPUBufferDescriptor ibd0 = WGPU_BUFFER_DESCRIPTOR_INIT;
            ibd0.size = 1u * 16u; ibd0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_ssr.ibl_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd0);
            WGPUBufferDescriptor ibd1 = WGPU_BUFFER_DESCRIPTOR_INIT;
            ibd1.size = 130u * 16u; ibd1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            g_ssr.ibl_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd1);
            WGPUTextureDescriptor ctd = WGPU_TEXTURE_DESCRIPTOR_INIT;
            ctd.size = (WGPUExtent3D){ 32u, 32u, 6u }; ctd.mipLevelCount = 6u; ctd.sampleCount = 1u;
            ctd.dimension = WGPUTextureDimension_2D; ctd.format = WGPUTextureFormat_RGBA8Unorm;
            ctd.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
            g_ssr.sky_cube_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &ctd);
            if (g_ssr.sky_cube_tex) {
                WGPUTextureViewDescriptor cvd = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
                cvd.format = WGPUTextureFormat_RGBA8Unorm; cvd.dimension = WGPUTextureViewDimension_Cube;
                cvd.baseMipLevel = 0u; cvd.mipLevelCount = 6u; cvd.baseArrayLayer = 0u; cvd.arrayLayerCount = 6u;
                g_ssr.sky_cube_view = g_api.wgpuTextureCreateView(g_ssr.sky_cube_tex, &cvd);
            }
            WGPUBlendState ibl_bl = WGPU_BLEND_STATE_INIT;
            ibl_bl.color.operation = WGPUBlendOperation_Add;
            ibl_bl.color.srcFactor = WGPUBlendFactor_OneMinusDstAlpha;
            ibl_bl.color.dstFactor = WGPUBlendFactor_One;
            ibl_bl.alpha.operation = WGPUBlendOperation_Add;
            ibl_bl.alpha.srcFactor = WGPUBlendFactor_Zero;
            ibl_bl.alpha.dstFactor = WGPUBlendFactor_One;
            WGPUColorTargetState ict = WGPU_COLOR_TARGET_STATE_INIT;
            ict.format = WGPUTextureFormat_RGBA16Float; ict.blend = &ibl_bl; ict.writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState ifs = WGPU_FRAGMENT_STATE_INIT;
            ifs.module = g_ssr.ibl_shader; ifs.entryPoint = sv("fs_ra_dxbc"); ifs.targetCount = 1; ifs.targets = &ict;
            WGPURenderPipelineDescriptor irpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            irpd.layout = g_ssr.ibl_pipe_layout;
            irpd.vertex.module = g_ssr.ibl_shader; irpd.vertex.entryPoint = sv("vs_ssr_dxbc");
            irpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
            irpd.primitive.frontFace = WGPUFrontFace_CCW; irpd.primitive.cullMode = WGPUCullMode_None;
            irpd.multisample.count = 1; irpd.multisample.mask = 0xFFFFFFFFu;
            irpd.fragment = &ifs;
            g_ssr.ibl_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &irpd);
        }
    }
    ark_fog_init();
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static void ark_ssr_create_bind_group(void) {
    ark_ssr_init();
    ark_ssr_release_bg();
    if (!g_ssr.ssr_bgl || !g_ssr.prep_bgl || !g_ssr.cb0 || !g_ssr.cb1
        || !g_host.hdr_sky_view || !g_host.gbuf_depth_view || !g_host.gbuf_nrm_view
        || !g_host.gbuf_msk_view || !g_host.gbuf_alb_view || !g_ssr.brdf_view) return;

    g_ssr.w = g_host.width; g_ssr.h = g_host.height;
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ g_ssr.w, g_ssr.h, 1u };
    td.mipLevelCount = 1; td.sampleCount = 1; td.dimension = WGPUTextureDimension_2D;
    td.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    td.format = WGPUTextureFormat_RGBA8Unorm;
    g_ssr.rough_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    td.format = WGPUTextureFormat_R32Float;
    g_ssr.hzb_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (!g_ssr.rough_tex || !g_ssr.hzb_tex) return;
    g_ssr.rough_view = g_api.wgpuTextureCreateView(g_ssr.rough_tex, NULL);
    g_ssr.hzb_view = g_api.wgpuTextureCreateView(g_ssr.hzb_tex, NULL);

    WGPUBindGroupEntry pe[3] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
    pe[0].binding = 0; pe[0].textureView = g_host.gbuf_nrm_view;
    pe[1].binding = 1; pe[1].textureView = g_host.gbuf_depth_view;
    pe[2].binding = 2; pe[2].textureView = g_host.gbuf_alb_view;
    WGPUBindGroupDescriptor pbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    pbgd.layout = g_ssr.prep_bgl; pbgd.entryCount = 3; pbgd.entries = pe;
    g_ssr.prep_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &pbgd);

    WGPUBindGroupEntry se[18];
    for (uint32_t i = 0; i < 18u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; se[i] = init; }
    se[0].binding = 0; se[0].buffer = g_ssr.cb0; se[0].size = 19u * 16u;
    se[1].binding = 1; se[1].buffer = g_ssr.cb1; se[1].size = 48u * 16u;
    for (uint32_t i = 0; i < 8u; i++) {
        se[2u + i].binding = 16u + i;
        se[2u + i].sampler = (i == 4u || i == 6u) ? g_host.nearest_sampler : g_host.clamp_sampler;
    }
    se[10].binding = 32; se[10].textureView = g_host.gbuf_nrm_view;
    se[11].binding = 33; se[11].textureView = g_host.gbuf_msk_view;
    se[12].binding = 34; se[12].textureView = g_host.gbuf_alb_view;
    se[13].binding = 35; se[13].textureView = g_ssr.rough_view;
    se[14].binding = 36; se[14].textureView = g_host.gbuf_depth_view;
    se[15].binding = 37; se[15].textureView = g_host.hdr_sky_view;
    se[16].binding = 38; se[16].textureView = g_ssr.hzb_view;
    se[17].binding = 39; se[17].textureView = g_ssr.brdf_view;
    WGPUBindGroupDescriptor sbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    sbgd.layout = g_ssr.ssr_bgl; sbgd.entryCount = 18; sbgd.entries = se;
    g_ssr.ssr_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &sbgd);

    if (g_ssr.ibl_bgl && g_ssr.ibl_cb0 && g_ssr.ibl_cb1 && g_ssr.sky_cube_view && g_host.default_white_view) {
        WGPUBindGroupEntry ie[20];
        for (uint32_t i = 0; i < 20u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; ie[i] = init; }
        ie[0].binding = 0; ie[0].buffer = g_ssr.ibl_cb0; ie[0].size = 1u * 16u;
        ie[1].binding = 1; ie[1].buffer = g_ssr.ibl_cb1; ie[1].size = 130u * 16u;
        for (uint32_t i = 0; i < 9u; i++) { ie[2u + i].binding = 16u + i; ie[2u + i].sampler = g_host.clamp_sampler; }
        ie[11].binding = 32; ie[11].textureView = g_host.gbuf_nrm_view;
        ie[12].binding = 33; ie[12].textureView = g_host.gbuf_msk_view;
        ie[13].binding = 34; ie[13].textureView = g_host.gbuf_alb_view;
        ie[14].binding = 35; ie[14].textureView = g_ssr.rough_view;
        ie[15].binding = 36; ie[15].textureView = g_host.ssao_view ? g_host.ssao_view : g_host.default_white_view;
        ie[16].binding = 37; ie[16].textureView = g_ssr.brdf_view;
        ie[17].binding = 38; ie[17].textureView = g_ssr.sky_cube_view;
        ie[18].binding = 39; ie[18].textureView = g_ssr.sky_cube_view;
        ie[19].binding = 40; ie[19].textureView = g_host.default_white_view;
        WGPUBindGroupDescriptor ibgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        ibgd.layout = g_ssr.ibl_bgl; ibgd.entryCount = 20; ibgd.entries = ie;
        g_ssr.ibl_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &ibgd);
    }
    ark_fog_rebuild_bg();
}

/* Populates the 6-face, 6-mip UE4 SkyLight reflection cubemap for FReflectionApplyPS001 t6/t7
 * from Bruneton horizon/zenith/sun radiance (normalized to hdr_scale=3.0, applied via cb1[114]).
 * @derived ShooterGame.exe FSkyLightSceneProxy / FReflectionApplyPS001 */
static void ark_ssr_update_env_cube(
    float sx, float sy, float sz,
    float hr, float hg, float hb,
    float zr, float zg, float zb
) {
    if (!g_ssr.sky_cube_tex) return;
    float key[9] = { sx, sy, sz, hr, hg, hb, zr, zg, zb };
    if (g_ssr.cube_ready) {
        float diff = 0.0f;
        for (int i = 0; i < 9; i++) diff += fabsf(key[i] - g_ssr.cube_key[i]);
        if (diff < 0.01f) return;
    }
    memcpy(g_ssr.cube_key, key, sizeof(key));
    g_ssr.cube_ready = 1;
    float sl = sqrtf(sx * sx + sz * sz);
    float sdx = (sl > 0.001f) ? (sx / sl) : 1.0f, sdz = (sl > 0.001f) ? (sz / sl) : 0.0f;
    uint8_t buf[32u * 32u * 4u];
    for (uint32_t mip = 0u; mip < 6u; mip++) {
        uint32_t sz_m = 32u >> mip;
        float mg = (mip < 2u) ? 1.0f : (mip == 2u ? 0.45f : 0.0f);
        for (uint32_t face = 0u; face < 6u; face++) {
            for (uint32_t y = 0u; y < sz_m; y++) {
                float v = ((float)y + 0.5f) / (float)sz_m * 2.0f - 1.0f;
                for (uint32_t x = 0u; x < sz_m; x++) {
                    float u = ((float)x + 0.5f) / (float)sz_m * 2.0f - 1.0f;
                    float dx = 0.0f, dy = 0.0f, dz = 0.0f;
                    if (face == 0u)      { dx =  1.0f; dy = -v;   dz = -u; }
                    else if (face == 1u) { dx = -1.0f; dy = -v;   dz =  u; }
                    else if (face == 2u) { dx =  u;    dy = 1.0f; dz =  v; }
                    else if (face == 3u) { dx =  u;    dy = -1.0f;dz = -v; }
                    else if (face == 4u) { dx =  u;    dy = -v;   dz =  1.0f; }
                    else                 { dx = -u;    dy = -v;   dz = -1.0f; }
                    float invl = 1.0f / sqrtf(dx * dx + dy * dy + dz * dz);
                    dx *= invl; dy *= invl; dz *= invl;
                    float r = 0.0f, g = 0.0f, b = 0.0f;
                    if (dy >= 0.0f) {
                        float hl = sqrtf(dx * dx + dz * dz);
                        float az = (hl > 0.001f) ? fmaxf(0.0f, (dx * sdx + dz * sdz) / hl) : 0.0f;
                        float mie = 0.18f + az * az * (1.0f - dy) * 2.4f;
                        float se = sqrtf(dy);
                        float za = 0.35f + 0.65f * az;
                        r = ((hr * mie) * (1.0f - se) + zr * za * se) * mg;
                        g = ((hg * mie) * (1.0f - se) + zg * za * se) * mg;
                        b = ((hb * mie) * (1.0f - se) + zb * za * se) * mg;
                    }
                    uint32_t off = (y * sz_m + x) * 4u;
                    buf[off + 0u] = (uint8_t)(fmaxf(0.0f, fminf(r / 3.0f, 1.0f)) * 255.0f + 0.5f);
                    buf[off + 1u] = (uint8_t)(fmaxf(0.0f, fminf(g / 3.0f, 1.0f)) * 255.0f + 0.5f);
                    buf[off + 2u] = (uint8_t)(fmaxf(0.0f, fminf(b / 3.0f, 1.0f)) * 255.0f + 0.5f);
                    buf[off + 3u] = 255u;
                }
            }
            WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            dst.texture = g_ssr.sky_cube_tex; dst.mipLevel = mip;
            dst.origin = (WGPUOrigin3D){ 0u, 0u, face }; dst.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
            lay.bytesPerRow = sz_m * 4u; lay.rowsPerImage = sz_m;
            WGPUExtent3D ext = { sz_m, sz_m, 1u };
            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, buf, (size_t)(sz_m * sz_m * 4u), &lay, &ext);
        }
    }
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121, FReflectionApplyPS001 */
static void ark_ssr_update_cb(
    const float *vp, const float *inv_vp,
    float camx, float camy, float camz,
    float sx, float sy, float sz,
    float hr, float hg, float hb,
    float zr, float zg, float zb,
    float sr, float sg, float sb
) {
    (void)sr; (void)sg; (void)sb;
    if (!g_ssr.cb0 || !g_ssr.cb1 || fabsf(inv_vp[11]) < 1e-9f) return;
    ark_ssr_update_env_cube(sx, sy, sz, hr, hg, hb, zr, zg, zb);
    if (g_ssr.ibl_cb0 && g_ssr.ibl_cb1) {
        float rcb0[4] = { 0.0f, 0.0f, 1.0f, 0.0f }; /* cb0[0].z=1 (no avg-norm), cb0[0].w=0 (no DFAO bent-normal) */
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ssr.ibl_cb0, 0, rcb0, sizeof(rcb0));
        float rcb1[130 * 4]; memset(rcb1, 0, sizeof(rcb1));
        float w_mid = inv_vp[11] * 0.5f + inv_vp[15];
        if (fabsf(w_mid) > 1e-9f) {
            float iw = 1.0f / w_mid;
            for (int r = 0; r < 3; r++) {
                rcb1[28 * 4 + r] = inv_vp[0 + r] * iw;
                rcb1[29 * 4 + r] = inv_vp[4 + r] * iw;
                rcb1[30 * 4 + r] = (inv_vp[8 + r] * 0.5f + inv_vp[12 + r]) * iw - (r == 0 ? camx : (r == 1 ? camy : camz));
            }
        }
        rcb1[47 * 4 + 3] = 1.0f; /* SpecularColor scale = 1.0 */
        rcb1[114 * 4 + 0] = 3.0f; rcb1[114 * 4 + 1] = 3.0f; rcb1[114 * 4 + 2] = 3.0f; rcb1[114 * 4 + 3] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ssr.ibl_cb1, 0, rcb1, sizeof(rcb1));
    }
    float cb0[19 * 4]; memset(cb0, 0, sizeof(cb0));
    cb0[16 * 4 + 0] = (float)g_host.width * 0.5f;
    cb0[16 * 4 + 1] = -(float)g_host.height * 0.5f;
    cb0[16 * 4 + 2] = (float)g_host.width * 0.5f;
    cb0[16 * 4 + 3] = (float)g_host.height * 0.5f;
    cb0[18 * 4 + 0] = 1.0f;            /* SSRIntensity */
    cb0[18 * 4 + 1] = -2.0f / 0.34f;   /* -2 / MaxRoughness (covers Ocean 0.06 & MI_NewIsland Wetness Roughness 0.20) */
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_ssr.cb0, 0, cb0, sizeof(cb0));

    float cb1[48 * 4]; memset(cb1, 0, sizeof(cb1));
    /* cb1[0..3]: TranslatedWorldToClip (camera at origin) with UE4 Reverse-Z (z_rev = w - z_std) */
    for (int c = 0; c < 3; c++) {
        cb1[c * 4 + 0] = vp[c * 4 + 0];
        cb1[c * 4 + 1] = vp[c * 4 + 1];
        cb1[c * 4 + 2] = vp[c * 4 + 3] - vp[c * 4 + 2];
        cb1[c * 4 + 3] = vp[c * 4 + 3];
    }
    float c3x = vp[0] * camx + vp[4] * camy + vp[8]  * camz + vp[12];
    float c3y = vp[1] * camx + vp[5] * camy + vp[9]  * camz + vp[13];
    float c3z = vp[2] * camx + vp[6] * camy + vp[10] * camz + vp[14];
    float c3w = vp[3] * camx + vp[7] * camy + vp[11] * camz + vp[15];
    cb1[3 * 4 + 0] = c3x; cb1[3 * 4 + 1] = c3y; cb1[3 * 4 + 2] = c3w - c3z; cb1[3 * 4 + 3] = c3w;

    /* cb1[32..34]: ScreenToTranslatedWorld basis (exact ScreenToWorld with camera at origin) */
    float k = -inv_vp[15] / inv_vp[11];
    for (int r = 0; r < 3; r++) {
        cb1[32 * 4 + r] = inv_vp[0 + r];
        cb1[33 * 4 + r] = inv_vp[4 + r];
        cb1[34 * 4 + r] = inv_vp[12 + r] + k * inv_vp[8 + r];
    }
    cb1[39 * 4 + 2] = inv_vp[11];
    cb1[39 * 4 + 3] = -inv_vp[15];
    cb1[40 * 4 + 0] = 0.5f; cb1[40 * 4 + 1] = -0.5f; cb1[40 * 4 + 2] = 0.5f; cb1[40 * 4 + 3] = 0.5f;
    cb1[44 * 4 + 3] = 1.0f; /* ViewOrigin = (0,0,0) in TranslatedWorld */
    cb1[47 * 4 + 3] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_ssr.cb1, 0, cb1, sizeof(cb1));
}

/* Runs the lightweight 2-MRT prep copy (gbuf_nrm.a -> rough_view, 1 - gbuf_depth.r -> hzb_view)
 * right after Pass 1 (G-buffer) so BOTH Pass 2 (TDeferredLightPS t3 roughness) and Pass 2.7 (SSR121)
 * read exact per-pixel roughness & Reverse-Z depth.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPS, FPostProcessScreenSpaceReflectionsPS121 */
static uint32_t ark_ssr_prep_encode(WGPUCommandEncoder enc) {
    if (!g_ssr.prep_pipeline || !g_ssr.prep_bg || !g_ssr.rough_view || !g_ssr.hzb_view) return 0u;
    WGPURenderPassColorAttachment pca[2] = { WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT };
    pca[0].view = g_ssr.rough_view; pca[0].loadOp = WGPULoadOp_Clear; pca[0].storeOp = WGPUStoreOp_Store;
    pca[1].view = g_ssr.hzb_view;   pca[1].loadOp = WGPULoadOp_Clear; pca[1].storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor prpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    prpd.colorAttachmentCount = 2; prpd.colorAttachments = pca;
    WGPURenderPassEncoder pp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &prpd);
    g_api.wgpuRenderPassEncoderSetPipeline(pp, g_ssr.prep_pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(pp, 0, g_ssr.prep_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderDraw(pp, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(pp);
    g_api.wgpuRenderPassEncoderRelease(pp);
    return 1u;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FPostProcessScreenSpaceReflectionsPS121 */
static uint32_t ark_ssr_encode(WGPUCommandEncoder enc) {
    if (!g_ssr.ssr_pipeline || !g_ssr.ssr_bg || !g_host.gbuf_dir_tex || !g_host.hdr_sky_tex) return 0u;
    WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    src.texture = g_host.gbuf_dir_tex; src.mipLevel = 0; src.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    dst.texture = g_host.hdr_sky_tex; dst.mipLevel = 0; dst.aspect = WGPUTextureAspect_All;
    WGPUExtent3D ext = { g_host.width, g_host.height, 1u };
    g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &src, &dst, &ext);

    WGPURenderPassColorAttachment sca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    sca.view = g_host.gbuf_dir_view; sca.loadOp = WGPULoadOp_Clear; sca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    srpd.colorAttachmentCount = 1; srpd.colorAttachments = &sca;
    WGPURenderPassEncoder sp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
    g_api.wgpuRenderPassEncoderSetPipeline(sp, g_ssr.ssr_pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0, g_ssr.ssr_bg, 0, NULL);
    g_api.wgpuRenderPassEncoderDraw(sp, 3, 1, 0, 0);
    g_api.wgpuRenderPassEncoderEnd(sp);
    g_api.wgpuRenderPassEncoderRelease(sp);
    uint32_t draws = 1u;
    if (g_ssr.ibl_pipeline && g_ssr.ibl_bg) {
        WGPURenderPassColorAttachment ica = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ica.view = g_host.gbuf_dir_view; ica.loadOp = WGPULoadOp_Load; ica.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor irpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        irpd.colorAttachmentCount = 1; irpd.colorAttachments = &ica;
        WGPURenderPassEncoder ip = g_api.wgpuCommandEncoderBeginRenderPass(enc, &irpd);
        g_api.wgpuRenderPassEncoderSetPipeline(ip, g_ssr.ibl_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(ip, 0, g_ssr.ibl_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(ip, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(ip);
        g_api.wgpuRenderPassEncoderRelease(ip);
        draws++;
    }
    draws += ark_fog_encode(enc);
    return draws;
}

#endif /* OPENARK_WGPU_SSR_H */

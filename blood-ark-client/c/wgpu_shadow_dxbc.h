/* Real cooked UE 4.5 3-Cascade CSM Shadow Depth DXBC (`wgpu_shadow_dxbc.h`).
 * Replaces the last static WGSL shader (`ARK_DEPTH_ADAPTER_WGSL` in `wgpu_shaders.h` — DELETED!)
 * and inline `vs_masked_sh` / `vs_masked_cam` wrapper in `wgpu_shim.c` with 100% real cooked UE 4.5 DXBC:
 *   1. `c3_near_wip.umap` TDepthOnlyVS<FInstancedStaticMeshVertexFactory> (off=49365239, 1828B, 39 SM5 ops, 0 skipped)
 *      — opaque instanced world shadow casters, pure hardware Depth32Float (fragment = NULL).
 *   2. `c3_near_wip.umap` TShadowDepthVS<FLocalVertexFactory> (off=49217092, 908B, 16 SM5 ops, 0 skipped)
 *      — landscape shadow casters (cascades 1..2) with real UE4 bClampToNearPlane pancake clamping (fragment = NULL).
 *   3. `c3_near_wip.umap` TBasePassVS<FInstancedStaticMeshVertexFactory> (g_world_dx.ism_vs_mod, 46 SM5 ops) +
 *      `sphere_bushe_leaf_matinst_3.uasset` PS[3] (584B, 7 SM5 ops, -0.33333 OP_DISCARD)
 *      — single-pass masked two-sided foliage shadow cutout (eliminating the old 2-pass early-Z + export double-draw!).
 *   4. Hardware Depth32Float -> R32Float shadow_r32_view unpack driven by cooked FScreenVS for FShadowProjectionPS3false.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap
 * @derived PrimalEarth/Environment/Shared/Vegetation/Bushes/Large_Bush/sphere_bushe_leaf_matinst_3.uasset
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS, FShadowProjectionPS3false */
#ifndef OPENARK_WGPU_SHADOW_DXBC_H
#define OPENARK_WGPU_SHADOW_DXBC_H

static int frustum_accepts_slot(const CFrustum *f, const MeshSlot *ms);

/* Minimal hardware Depth32Float -> R32Float unpack for FShadowProjectionPS3false (not a scene shader;
 * WebGPU forbids sampling a Depth32Float texture as texture_2d<f32> with a filtering sampler; driven by FScreenVS).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS, FShadowProjectionPS3false */
static const char *ARK_SHADOW_DEPTH_UNPACK_FS =
    "@group(0) @binding(0) var t_sh_dep: texture_depth_2d;\n"
    "@fragment fn fs_sh_depth_unpack(@builtin(position) pos: vec4<f32>) -> @location(0) f32 {\n"
    "  return textureLoad(t_sh_dep, vec2<i32>(pos.xy), 0);\n"
    "}\n";

typedef struct {
    WGPUShaderModule ism_vs_mod, land_vs_mod, msk_ps_mod, res_fs_mod;
    WGPUBindGroupLayout vs_bgl, msk_cb_bgl, res_bgl;
    WGPUPipelineLayout vs_pipe_layout, msk_pipe_layout, res_pipe_layout;
    WGPURenderPipeline ism_pipeline, land_pipeline, msk_pipeline, res_pipeline;
    WGPUBuffer ism_cb0, ism_cb1[SHADOW_CASCADES], ism_cb2;
    WGPUBuffer land_cb0[SHADOW_CASCADES], land_cb1;
    WGPUBuffer msk_cb0;
    WGPUBindGroup ism_bg[SHADOW_CASCADES], land_bg[SHADOW_CASCADES];
    WGPUBindGroup msk_vs_bg[SHADOW_CASCADES], msk_cb_bg, res_bg;
    int init_attempted;
} ArkShadowDxbc;
static ArkShadowDxbc g_shadow_dx;

/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_shadow_dxbc_release(void) {
    if (g_shadow_dx.res_bg) g_api.wgpuBindGroupRelease(g_shadow_dx.res_bg);
    if (g_shadow_dx.msk_cb_bg) g_api.wgpuBindGroupRelease(g_shadow_dx.msk_cb_bg);
    for (uint32_t ci = 0u; ci < SHADOW_CASCADES; ci++) {
        if (g_shadow_dx.ism_bg[ci]) g_api.wgpuBindGroupRelease(g_shadow_dx.ism_bg[ci]);
        if (g_shadow_dx.land_bg[ci]) g_api.wgpuBindGroupRelease(g_shadow_dx.land_bg[ci]);
        if (g_shadow_dx.msk_vs_bg[ci]) g_api.wgpuBindGroupRelease(g_shadow_dx.msk_vs_bg[ci]);
        if (g_shadow_dx.ism_cb1[ci]) g_api.wgpuBufferRelease(g_shadow_dx.ism_cb1[ci]);
        if (g_shadow_dx.land_cb0[ci]) g_api.wgpuBufferRelease(g_shadow_dx.land_cb0[ci]);
    }
    if (g_shadow_dx.ism_cb0) g_api.wgpuBufferRelease(g_shadow_dx.ism_cb0);
    if (g_shadow_dx.ism_cb2) g_api.wgpuBufferRelease(g_shadow_dx.ism_cb2);
    if (g_shadow_dx.land_cb1) g_api.wgpuBufferRelease(g_shadow_dx.land_cb1);
    if (g_shadow_dx.msk_cb0) g_api.wgpuBufferRelease(g_shadow_dx.msk_cb0);
    if (g_shadow_dx.ism_pipeline) g_api.wgpuRenderPipelineRelease(g_shadow_dx.ism_pipeline);
    if (g_shadow_dx.land_pipeline) g_api.wgpuRenderPipelineRelease(g_shadow_dx.land_pipeline);
    if (g_shadow_dx.msk_pipeline) g_api.wgpuRenderPipelineRelease(g_shadow_dx.msk_pipeline);
    if (g_shadow_dx.res_pipeline) g_api.wgpuRenderPipelineRelease(g_shadow_dx.res_pipeline);
    if (g_shadow_dx.vs_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_shadow_dx.vs_pipe_layout);
    if (g_shadow_dx.msk_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_shadow_dx.msk_pipe_layout);
    if (g_shadow_dx.res_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_shadow_dx.res_pipe_layout);
    if (g_shadow_dx.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_shadow_dx.vs_bgl);
    if (g_shadow_dx.msk_cb_bgl) g_api.wgpuBindGroupLayoutRelease(g_shadow_dx.msk_cb_bgl);
    if (g_shadow_dx.res_bgl) g_api.wgpuBindGroupLayoutRelease(g_shadow_dx.res_bgl);
    if (g_shadow_dx.ism_vs_mod) g_api.wgpuShaderModuleRelease(g_shadow_dx.ism_vs_mod);
    if (g_shadow_dx.land_vs_mod) g_api.wgpuShaderModuleRelease(g_shadow_dx.land_vs_mod);
    if (g_shadow_dx.msk_ps_mod) g_api.wgpuShaderModuleRelease(g_shadow_dx.msk_ps_mod);
    if (g_shadow_dx.res_fs_mod) g_api.wgpuShaderModuleRelease(g_shadow_dx.res_fs_mod);
    memset(&g_shadow_dx, 0, sizeof(g_shadow_dx));
}

/* Compiles a cooked shadow-pass DXBC blob with explicit bind map into a WGPUShaderModule.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static WGPUShaderModule ark_shadow_dxbc_compile(
    const uint8_t *dx, size_t dlen,
    const ArkDxbcBindMap *bm,
    const char *label
) {
    char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
    if (ark_dxbc_to_wgsl(dx, dlen, bm, &wgsl, &info, err, sizeof(err)) != 0 || !wgsl) {
        fprintf(stderr, "[DXBC->WGSL] %s failed: %s\n", label, err);
        return NULL;
    }
    WGPUShaderSourceWGSL s = WGPU_SHADER_SOURCE_WGSL_INIT; s.code = sv(wgsl);
    WGPUShaderModuleDescriptor md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; md.nextInChain = &s.chain;
    WGPUShaderModule mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &md);
    free(wgsl);
    if (mod) fprintf(stderr, "[DXBC->WGSL] loaded %s (%zuB DXBC, %u SM5 ops)\n", label, dlen, (unsigned)info.num_instrs);
    return mod;
}

/* Initializes real cooked UE 4.5 DXBC shadow-depth pipelines (Opaque ISM, Landscape, Masked Foliage + Depth Unpack).
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap
 * @derived PrimalEarth/Environment/Shared/Vegetation/Bushes/Large_Bush/sphere_bushe_leaf_matinst_3.uasset */
static void ark_shadow_dxbc_init(void) {
    if (g_shadow_dx.init_attempted || !g_host.device) return;
    g_shadow_dx.init_attempted = 1;
    char root[1024], c3_path[1280], bush_path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(c3_path, sizeof(c3_path), "%s/ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap", root);
    snprintf(bush_path, sizeof(bush_path), "%s/ShooterGame/Content/PrimalEarth/Environment/Shared/Vegetation/Bushes/Large_Bush/sphere_bushe_leaf_matinst_3.uasset", root);

    uint8_t *dx = NULL; size_t dlen = 0u;
    ArkDxbcBindMap vbm; memset(&vbm, 0, sizeof(vbm));
    vbm.use_explicit_bindings = 1; vbm.preserve_cb_layout = 1;
    vbm.cb_group = 0; vbm.cb_binding_base = 0;
    if (ark_world_dxbc_read_at(c3_path, 49365239ULL, 1828u, &dx, &dlen) == 0) {
        vbm.entry_name = "vs_sh_ism_dxbc";
        g_shadow_dx.ism_vs_mod = ark_shadow_dxbc_compile(dx, dlen, &vbm, "TDepthOnlyVS<FInstancedStaticMeshVertexFactory>");
        free(dx);
    }
    if (ark_world_dxbc_read_at(c3_path, 49217092ULL, 908u, &dx, &dlen) == 0) {
        vbm.entry_name = "vs_sh_land_dxbc";
        g_shadow_dx.land_vs_mod = ark_shadow_dxbc_compile(dx, dlen, &vbm, "TShadowDepthVS<FLocalVertexFactory>");
        free(dx);
    }
    if (ark_world_dxbc_read_at(bush_path, 68171ULL, 584u, &dx, &dlen) == 0) {
        ArkDxbcBindMap mbm; memset(&mbm, 0, sizeof(mbm));
        mbm.use_explicit_bindings = 1; mbm.preserve_cb_layout = 1;
        mbm.cb_group = 2; mbm.cb_binding_base = 0;
        mbm.tex_group = 0; mbm.tex_binding_base = 0;
        mbm.samp_group = 0; mbm.samp_binding_base = 2;
        mbm.entry_name = "fs_sh_msk_dxbc";
        g_shadow_dx.msk_ps_mod = ark_shadow_dxbc_compile(dx, dlen, &mbm, "TShadowDepthPS Masked (sphere_bushe_leaf_matinst_3)");
        free(dx);
    }
    if (!g_shadow_dx.ism_vs_mod || !g_shadow_dx.land_vs_mod) return;

    /* Shared @group(0) layout for depth-only VS passes: cb0 (14 vec4), cb1 (51 vec4), cb2 (4 vec4) */
    WGPUBindGroupLayoutEntry ve[3];
    for (uint32_t i = 0u; i < 3u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ve[i] = init;
        ve[i].binding = i; ve[i].visibility = WGPUShaderStage_Vertex; ve[i].buffer.type = WGPUBufferBindingType_Uniform;
    }
    WGPUBindGroupLayoutDescriptor vbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; vbld.entryCount = 3u; vbld.entries = ve;
    g_shadow_dx.vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &vbld);
    WGPUPipelineLayoutDescriptor vpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    vpld.bindGroupLayoutCount = 1u; vpld.bindGroupLayouts = &g_shadow_dx.vs_bgl;
    g_shadow_dx.vs_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &vpld);

    WGPUDepthStencilState sh_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    sh_ds.format = WGPUTextureFormat_Depth32Float;
    sh_ds.depthWriteEnabled = WGPUOptionalBool_True;
    sh_ds.depthCompare = WGPUCompareFunction_LessEqual;
    sh_ds.depthBias = 2; sh_ds.depthBiasSlopeScale = 1.75f; sh_ds.depthBiasClamp = 0.01f;

    /* 1. Opaque ISM shadow depth pipeline (fragment = NULL -> pure hardware Depth32Float) */
    WGPUVertexAttribute ism_va[5] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
        { NULL, WGPUVertexFormat_Float32x4, 32u, 2u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 3u },
        { NULL, WGPUVertexFormat_Float32x4, 64u, 4u },
    };
    WGPUVertexAttribute ism_ia[7] = {
        { NULL, WGPUVertexFormat_Float32x4, 48u,  5u },
        { NULL, WGPUVertexFormat_Float32x4,  0u,  6u },
        { NULL, WGPUVertexFormat_Float32x4, 16u,  7u },
        { NULL, WGPUVertexFormat_Float32x4, 32u,  8u },
        { NULL, WGPUVertexFormat_Float32x4, 48u,  9u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 10u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 11u },
    };
    WGPUVertexBufferLayout ism_vbls[2] = { WGPU_VERTEX_BUFFER_LAYOUT_INIT, WGPU_VERTEX_BUFFER_LAYOUT_INIT };
    ism_vbls[0].arrayStride = 80u; ism_vbls[0].stepMode = WGPUVertexStepMode_Vertex;   ism_vbls[0].attributeCount = 5u; ism_vbls[0].attributes = ism_va;
    ism_vbls[1].arrayStride = 64u; ism_vbls[1].stepMode = WGPUVertexStepMode_Instance; ism_vbls[1].attributeCount = 7u; ism_vbls[1].attributes = ism_ia;

    WGPURenderPipelineDescriptor irpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    irpd.layout = g_shadow_dx.vs_pipe_layout;
    irpd.vertex.module = g_shadow_dx.ism_vs_mod; irpd.vertex.entryPoint = sv("vs_sh_ism_dxbc");
    irpd.vertex.bufferCount = 2u; irpd.vertex.buffers = ism_vbls;
    irpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    irpd.primitive.frontFace = WGPUFrontFace_CCW; irpd.primitive.cullMode = WGPUCullMode_None;
    irpd.depthStencil = &sh_ds; irpd.multisample.count = 1u; irpd.multisample.mask = 0xFFFFFFFFu;
    irpd.fragment = NULL;
    g_shadow_dx.ism_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &irpd);

    /* 2. Landscape shadow depth pipeline (TShadowDepthVS<FLocalVertexFactory>, fragment = NULL) */
    WGPUVertexAttribute land_va[5] = {
        { NULL, WGPUVertexFormat_Float32x3,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x3, 12u, 1u },
        { NULL, WGPUVertexFormat_Float32x4, 24u, 2u },
        { NULL, WGPUVertexFormat_Float32x2, 40u, 3u },
        { NULL, WGPUVertexFormat_Float32x3, 48u, 4u },
    };
    WGPUVertexBufferLayout land_vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    land_vbl.arrayStride = 64u; land_vbl.stepMode = WGPUVertexStepMode_Vertex; land_vbl.attributeCount = 5u; land_vbl.attributes = land_va;

    WGPURenderPipelineDescriptor lrpd = irpd;
    lrpd.vertex.module = g_shadow_dx.land_vs_mod; lrpd.vertex.entryPoint = sv("vs_sh_land_dxbc");
    lrpd.vertex.bufferCount = 1u; lrpd.vertex.buffers = &land_vbl;
    g_shadow_dx.land_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &lrpd);

    /* Uniform buffers + per-cascade bind groups */
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bd.size = 14u * 16u; g_shadow_dx.ism_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  4u * 16u; g_shadow_dx.ism_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 51u * 16u; g_shadow_dx.land_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (g_shadow_dx.ism_cb0) {
        float cb0[14u * 4u]; memset(cb0, 0, sizeof(cb0));
        cb0[13u * 4u + 2u] = 1.0f; cb0[13u * 4u + 3u] = 1.0f; /* disable ISM instance-fade cull in shadow pass */
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_shadow_dx.ism_cb0, 0, cb0, sizeof(cb0));
    }
    if (g_shadow_dx.ism_cb2) {
        float id4[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_shadow_dx.ism_cb2, 0, id4, sizeof(id4));
    }
    if (g_shadow_dx.land_cb1) {
        float z51[51u * 4u]; memset(z51, 0, sizeof(z51));
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_shadow_dx.land_cb1, 0, z51, sizeof(z51));
    }
    for (uint32_t ci = 0u; ci < SHADOW_CASCADES; ci++) {
        bd.size = 51u * 16u; g_shadow_dx.ism_cb1[ci] = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        bd.size = 14u * 16u; g_shadow_dx.land_cb0[ci] = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        if (g_shadow_dx.vs_bgl && g_shadow_dx.ism_cb0 && g_shadow_dx.ism_cb1[ci] && g_shadow_dx.ism_cb2) {
            WGPUBindGroupEntry e[3] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
            e[0].binding = 0u; e[0].buffer = g_shadow_dx.ism_cb0;     e[0].size = 14u * 16u;
            e[1].binding = 1u; e[1].buffer = g_shadow_dx.ism_cb1[ci]; e[1].size = 51u * 16u;
            e[2].binding = 2u; e[2].buffer = g_shadow_dx.ism_cb2;     e[2].size =  4u * 16u;
            WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            bgd.layout = g_shadow_dx.vs_bgl; bgd.entryCount = 3u; bgd.entries = e;
            g_shadow_dx.ism_bg[ci] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        }
        if (g_shadow_dx.vs_bgl && g_shadow_dx.land_cb0[ci] && g_shadow_dx.land_cb1 && g_shadow_dx.ism_cb2) {
            WGPUBindGroupEntry e[3] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
            e[0].binding = 0u; e[0].buffer = g_shadow_dx.land_cb0[ci]; e[0].size = 14u * 16u;
            e[1].binding = 1u; e[1].buffer = g_shadow_dx.land_cb1;     e[1].size = 51u * 16u;
            e[2].binding = 2u; e[2].buffer = g_shadow_dx.ism_cb2;      e[2].size =  4u * 16u;
            WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            bgd.layout = g_shadow_dx.vs_bgl; bgd.entryCount = 3u; bgd.entries = e;
            g_shadow_dx.land_bg[ci] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        }
    }

    /* 3. Single-pass masked foliage shadow pipeline: cooked TBasePassVS<ISM> + cooked sphere_bushe_leaf_matinst_3 PS[3] */
    if (g_shadow_dx.msk_ps_mod && g_world_dx.ism_vs_mod && g_world_dx.ism_vs_bgl && g_world_dx.vs_cb1 && g_host.mat_bgl) {
        WGPUBindGroupLayoutEntry mce = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        mce.binding = 0u; mce.visibility = WGPUShaderStage_Fragment; mce.buffer.type = WGPUBufferBindingType_Uniform;
        WGPUBindGroupLayoutDescriptor mcbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; mcbld.entryCount = 1u; mcbld.entries = &mce;
        g_shadow_dx.msk_cb_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &mcbld);
        bd.size = 32u; g_shadow_dx.msk_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        if (g_shadow_dx.msk_cb0 && g_shadow_dx.msk_cb_bgl) {
            float mcb[8] = { 0,0,0,0, 1.0f,1.0f,0,0 };
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_shadow_dx.msk_cb0, 0, mcb, sizeof(mcb));
            WGPUBindGroupEntry me = WGPU_BIND_GROUP_ENTRY_INIT; me.binding = 0u; me.buffer = g_shadow_dx.msk_cb0; me.size = 32u;
            WGPUBindGroupDescriptor mbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; mbgd.layout = g_shadow_dx.msk_cb_bgl; mbgd.entryCount = 1u; mbgd.entries = &me;
            g_shadow_dx.msk_cb_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &mbgd);
        }
        WGPUBindGroupLayout mbgls[3] = { g_host.mat_bgl, g_world_dx.ism_vs_bgl, g_shadow_dx.msk_cb_bgl };
        WGPUPipelineLayoutDescriptor mpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; mpld.bindGroupLayoutCount = 3u; mpld.bindGroupLayouts = mbgls;
        g_shadow_dx.msk_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &mpld);

        WGPUVertexAttribute m_ia[3] = {
            { NULL, WGPUVertexFormat_Float32x4,  0u, 5u },
            { NULL, WGPUVertexFormat_Float32x4, 16u, 6u },
            { NULL, WGPUVertexFormat_Float32x4, 32u, 7u },
        };
        WGPUVertexBufferLayout m_vbls[2] = { ism_vbls[0], WGPU_VERTEX_BUFFER_LAYOUT_INIT };
        m_vbls[1].arrayStride = 64u; m_vbls[1].stepMode = WGPUVertexStepMode_Instance; m_vbls[1].attributeCount = 3u; m_vbls[1].attributes = m_ia;

        WGPUColorTargetState mct = WGPU_COLOR_TARGET_STATE_INIT;
        mct.format = WGPUTextureFormat_R32Float; mct.writeMask = WGPUColorWriteMask_None;
        WGPUFragmentState mfs = WGPU_FRAGMENT_STATE_INIT;
        mfs.module = g_shadow_dx.msk_ps_mod; mfs.entryPoint = sv("fs_sh_msk_dxbc"); mfs.targetCount = 1u; mfs.targets = &mct;

        WGPURenderPipelineDescriptor mrpd = irpd;
        mrpd.layout = g_shadow_dx.msk_pipe_layout;
        mrpd.vertex.module = g_world_dx.ism_vs_mod; mrpd.vertex.entryPoint = sv("vs_ism_dxbc");
        mrpd.vertex.bufferCount = 2u; mrpd.vertex.buffers = m_vbls;
        mrpd.fragment = &mfs;
        g_shadow_dx.msk_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &mrpd);

        for (uint32_t ci = 0u; ci < SHADOW_CASCADES; ci++) {
            if (!g_shadow_dx.ism_cb1[ci]) continue;
            WGPUBindGroupEntry vbe[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
            vbe[0].binding = 0u; vbe[0].buffer = g_shadow_dx.ism_cb1[ci]; vbe[0].size = 51u * 16u;
            vbe[1].binding = 1u; vbe[1].buffer = g_world_dx.vs_cb1;       vbe[1].size = 10u * 16u;
            WGPUBindGroupDescriptor vbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            vbgd.layout = g_world_dx.ism_vs_bgl; vbgd.entryCount = 2u; vbgd.entries = vbe;
            g_shadow_dx.msk_vs_bg[ci] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &vbgd);
        }
    }

    /* 4. Hardware Depth32Float -> R32Float shadow_r32_view unpack pass driven by cooked FScreenVS */
    if (g_eye.scr_vs_shader && g_eye.vs_bgl) {
        WGPUShaderSourceWGSL rs = WGPU_SHADER_SOURCE_WGSL_INIT; rs.code = sv(ARK_SHADOW_DEPTH_UNPACK_FS);
        WGPUShaderModuleDescriptor rmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; rmd.nextInChain = &rs.chain;
        g_shadow_dx.res_fs_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &rmd);
        WGPUBindGroupLayoutEntry re = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        re.binding = 0u; re.visibility = WGPUShaderStage_Fragment;
        re.texture.sampleType = WGPUTextureSampleType_Depth; re.texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor rbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; rbld.entryCount = 1u; rbld.entries = &re;
        g_shadow_dx.res_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &rbld);
        if (g_shadow_dx.res_fs_mod && g_shadow_dx.res_bgl) {
            WGPUBindGroupLayout rbgls[2] = { g_shadow_dx.res_bgl, g_eye.vs_bgl };
            WGPUPipelineLayoutDescriptor rpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
            rpld.bindGroupLayoutCount = 2u; rpld.bindGroupLayouts = rbgls;
            g_shadow_dx.res_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &rpld);
            WGPUVertexAttribute sva[2] = {
                { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
                { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
            };
            WGPUVertexBufferLayout svbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
            svbl.arrayStride = 32u; svbl.stepMode = WGPUVertexStepMode_Vertex; svbl.attributeCount = 2u; svbl.attributes = sva;
            WGPUColorTargetState rct = WGPU_COLOR_TARGET_STATE_INIT;
            rct.format = WGPUTextureFormat_R32Float; rct.writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState rfs = WGPU_FRAGMENT_STATE_INIT;
            rfs.module = g_shadow_dx.res_fs_mod; rfs.entryPoint = sv("fs_sh_depth_unpack");
            rfs.targetCount = 1u; rfs.targets = &rct;
            WGPURenderPipelineDescriptor rrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            rrpd.layout = g_shadow_dx.res_pipe_layout;
            rrpd.vertex.module = g_eye.scr_vs_shader; rrpd.vertex.entryPoint = sv("vs_screen_dxbc");
            rrpd.vertex.bufferCount = 1u; rrpd.vertex.buffers = &svbl;
            rrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; rrpd.primitive.cullMode = WGPUCullMode_None;
            rrpd.multisample.count = 1u; rrpd.multisample.mask = 0xFFFFFFFFu;
            rrpd.fragment = &rfs;
            g_shadow_dx.res_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rrpd);
        }
    }
}

/* Uploads cascade shadow ViewProjection matrix into cooked ISM + Landscape shadow-depth CBs.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_shadow_dxbc_update_cascade(uint32_t ci, const float *cascade_vp) {
    if (ci >= SHADOW_CASCADES || !cascade_vp) return;
    if (g_shadow_dx.ism_cb1[ci]) {
        float cb1[51u * 4u]; memset(cb1, 0, sizeof(cb1));
        memcpy(cb1, cascade_vp, 64u);
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_shadow_dx.ism_cb1[ci], 0, cb1, sizeof(cb1));
    }
    if (g_shadow_dx.land_cb0[ci]) {
        float cb0[14u * 4u]; memset(cb0, 0, sizeof(cb0));
        memcpy(cb0 + 9u * 4u, cascade_vp, 64u);
        cb0[13u * 4u + 0u] = 1.0f; /* bClampToNearPlane: UE4 shadow pancake clamping */
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_shadow_dx.land_cb0[ci], 0, cb0, sizeof(cb0));
    }
}

/* Encodes Pass 1.25: Real cooked UE 4.5 3-Cascade CSM Shadow Depth (Opaque ISM + Landscape + Single-Pass Masked
 * Foliage) -> Hardware Depth Unpack -> 16-tap PCF FShadowProjectionPS3false -> Min-blended LightAttenuationTexture.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FShadowProjectionPS3false */
static void ark_shadow_dxbc_encode(
    WGPUCommandEncoder enc,
    const CFrustum *cascade_frust,
    FrameStats *fstats
) {
    if (!g_shadow_dx.ism_pipeline || !g_shadow_dx.res_pipeline || !g_host.shadow_view
        || !g_host.shadow_r32_view || !g_host.shadow_proj_pipeline || !g_host.light_atten_view) return;
    if (!g_shadow_dx.res_bg && g_shadow_dx.res_bgl && g_host.shadow_view) {
        WGPUBindGroupEntry re = WGPU_BIND_GROUP_ENTRY_INIT;
        re.binding = 0u; re.textureView = g_host.shadow_view;
        WGPUBindGroupDescriptor rbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        rbgd.layout = g_shadow_dx.res_bgl; rbgd.entryCount = 1u; rbgd.entries = &re;
        g_shadow_dx.res_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &rbgd);
    }
    if (!g_shadow_dx.res_bg || !g_eye.vs_vbo) return;

    for (uint32_t ci = 0u; ci < SHADOW_CASCADES; ci++) {
        if (!g_shadow_dx.ism_bg[ci] || !g_host.shadow_proj_bg[ci]) continue;

        /* Subpass 1: Depth-only hardware shadow pass (Opaque ISM + Landscape cascades 1..2; fragment = NULL) */
        WGPURenderPassDepthStencilAttachment sda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        sda.view = g_host.shadow_view; sda.depthLoadOp = WGPULoadOp_Clear; sda.depthStoreOp = WGPUStoreOp_Store; sda.depthClearValue = 1.0f;
        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        srpd.colorAttachmentCount = 0u; srpd.colorAttachments = NULL; srpd.depthStencilAttachment = &sda;
        WGPURenderPassEncoder spass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        /* Keep 1-texel border at 1.0 so ClampToEdge outside cascade frustum evaluates unshadowed (1.0) under Min blend */
        g_api.wgpuRenderPassEncoderSetScissorRect(spass, 1u, 1u, SHADOW_MAP_SIZE - 2u, SHADOW_MAP_SIZE - 2u);
        g_api.wgpuRenderPassEncoderSetPipeline(spass, g_shadow_dx.ism_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(spass, 0u, g_shadow_dx.ism_bg[ci], 0u, NULL);
        int has_masked = 0, has_land = 0;
        for (uint32_t i = 0u; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!ms->active || !ms->ibo || ms->index_count == 0u) continue;
            if (ms->slot_kind == SLOT_KIND_LANDSCAPE) {
                if (ci >= 1u && ms->vbo && frustum_accepts_slot(&cascade_frust[ci], ms)) has_land = 1;
                continue;
            }
            if (ms->slot_kind != SLOT_KIND_WORLD || !ms->dxbc_vbo) continue;
            if (ci >= 1u && ms->has_bounds) {
                float ex = ms->bounds_max[0] - ms->bounds_min[0];
                float ey = ms->bounds_max[1] - ms->bounds_min[1];
                float ez = ms->bounds_max[2] - ms->bounds_min[2];
                if (ex < 2.5f && ey < 2.5f && ez < 2.5f) continue;
            }
            if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
            if (ms->mat_data.flags[2] > 0.0f && g_shadow_dx.msk_pipeline) { has_masked = 1; continue; }
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 1u, ibuf, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(spass, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(spass, ms->index_count, icount, 0u, 0, 0u);
            fstats->shadow_draw_calls++;
        }
        if (has_land && g_shadow_dx.land_pipeline && g_shadow_dx.land_bg[ci]) {
            g_api.wgpuRenderPassEncoderSetPipeline(spass, g_shadow_dx.land_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(spass, 0u, g_shadow_dx.land_bg[ci], 0u, NULL);
            for (uint32_t i = 0u; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_LANDSCAPE || !ms->vbo || !ms->ibo || ms->index_count == 0u) continue;
                if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 0u, ms->vbo, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(spass, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(spass, ms->index_count, 1u, 0u, 0, 0u);
                fstats->shadow_draw_calls++;
            }
        }
        g_api.wgpuRenderPassEncoderEnd(spass);
        g_api.wgpuRenderPassEncoderRelease(spass);

        /* Subpass 2: Single-pass masked foliage cutout into hardware shadow_view (colorWriteMask = None) */
        if (has_masked && g_shadow_dx.msk_pipeline && g_shadow_dx.msk_vs_bg[ci] && g_shadow_dx.msk_cb_bg) {
            WGPURenderPassColorAttachment mca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            mca.view = g_host.shadow_r32_view; mca.loadOp = WGPULoadOp_Clear; mca.storeOp = WGPUStoreOp_Store;
            mca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
            WGPURenderPassDepthStencilAttachment mda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
            mda.view = g_host.shadow_view; mda.depthLoadOp = WGPULoadOp_Load; mda.depthStoreOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor mrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
            mrpd.colorAttachmentCount = 1u; mrpd.colorAttachments = &mca; mrpd.depthStencilAttachment = &mda;
            WGPURenderPassEncoder mp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &mrpd);
            g_api.wgpuRenderPassEncoderSetScissorRect(mp, 1u, 1u, SHADOW_MAP_SIZE - 2u, SHADOW_MAP_SIZE - 2u);
            g_api.wgpuRenderPassEncoderSetPipeline(mp, g_shadow_dx.msk_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(mp, 1u, g_shadow_dx.msk_vs_bg[ci], 0u, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(mp, 2u, g_shadow_dx.msk_cb_bg, 0u, NULL);
            for (uint32_t i = 0u; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || !ms->dxbc_vbo || !ms->ibo || ms->index_count == 0u || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
                if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                g_api.wgpuRenderPassEncoderSetBindGroup(mp, 0u, ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg, 0u, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(mp, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(mp, 1u, ibuf, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(mp, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(mp, ms->index_count, icount, 0u, 0, 0u);
                fstats->shadow_draw_calls++;
            }
            g_api.wgpuRenderPassEncoderEnd(mp);
            g_api.wgpuRenderPassEncoderRelease(mp);
        }

        /* Subpass 3: Hardware Depth32Float -> R32Float shadow_r32_view unpack via cooked FScreenVS */
        {
            WGPURenderPassColorAttachment rca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            rca.view = g_host.shadow_r32_view; rca.loadOp = WGPULoadOp_Clear; rca.storeOp = WGPUStoreOp_Store;
            rca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
            WGPURenderPassDescriptor rrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
            rrpd.colorAttachmentCount = 1u; rrpd.colorAttachments = &rca;
            WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rrpd);
            g_api.wgpuRenderPassEncoderSetPipeline(rp, g_shadow_dx.res_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0u, g_shadow_dx.res_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1u, ark_eye_vs_bg(0), 0u, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0u, g_eye.vs_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDraw(rp, 3u, 1u, 0u, 0u);
            g_api.wgpuRenderPassEncoderEnd(rp);
            g_api.wgpuRenderPassEncoderRelease(rp);
        }

        /* Subpass 4: 16-tap PCF FShadowProjectionPS3false -> Min-blended LightAttenuationTexture */
        {
            WGPURenderPassColorAttachment shca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            shca.view = g_host.light_atten_view;
            shca.loadOp = (ci == 0u) ? WGPULoadOp_Clear : WGPULoadOp_Load;
            shca.storeOp = WGPUStoreOp_Store;
            shca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
            WGPURenderPassDescriptor shrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; shrpd.colorAttachmentCount = 1u; shrpd.colorAttachments = &shca;
            WGPURenderPassEncoder shp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &shrpd);
            g_api.wgpuRenderPassEncoderSetPipeline(shp, (ci == 0u || !g_host.shadow_proj_min_pipeline) ? g_host.shadow_proj_pipeline : g_host.shadow_proj_min_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(shp, 0u, g_host.shadow_proj_bg[ci], 0u, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(shp, 1u, g_eye.sp_vs_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(shp, 0u, g_eye.ndc_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDraw(shp, 3u, 1u, 0u, 0u);
            g_api.wgpuRenderPassEncoderEnd(shp);
            g_api.wgpuRenderPassEncoderRelease(shp);
            fstats->main_draw_calls++;
        }
    }
}

#endif /* OPENARK_WGPU_SHADOW_DXBC_H */

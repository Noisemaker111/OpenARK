/* Real cooked UE 4.5 Ocean BasePass (`PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset`)
 * Replaces the hand-written `ARK_GBUF_OCEAN_WGSL` adapter with Wildcard's real cooked SM5 DXBC:
 *   - VS[4]: TBasePassVS<FLocalVertexFactory> (1612B DXBC, 33 SM5 ops, 0 skipped)
 *   - PS[0]: TBasePassPS (4980B DXBC, 133 SM5 ops, 0 skipped)
 * Writes directly into all 6 UE 4.5 G-buffer MRTs (`out0=gbuf_dir`, `out1=gbuf_nrm`, `out2=gbuf_msk`,
 * `out3=gbuf_alb`, `out4=g_ssr.rough_view`, `out5=gbuf_e_view`) with hardware `depth_view`, then
 * resolves hardware `depth_view` -> `gbuf_depth_view` & `hzb_view` for downstream DXBC passes.
 * @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset
 * @derived Engine/Content/Functions/Engine_MaterialFunctions02/ExampleContent/Textures/water_n.uasset
 * @derived Engine/Content/Functions/Engine_MaterialFunctions02/ExampleContent/Textures/LowResBlurredNoise.uasset */
#ifndef OPENARK_WGPU_OCEAN_DXBC_H
#define OPENARK_WGPU_OCEAN_DXBC_H

/* Minimal hardware depth-texture unpack to R32Float gbuf_depth & Reverse-Z hzb_view (not a scene shader;
 * driven by cooked FScreenVS from GlobalShaderCache-PCD3D_SM5.bin).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS */
static const char *ARK_HW_DEPTH_RESOLVE_FS =
    "@group(0) @binding(0) var t_hw_dep: texture_depth_2d;\n"
    "@group(0) @binding(1) var t_vm_dep: texture_depth_2d;\n"
    "struct DOut { @location(0) dep: f32, @location(1) hzb: f32, };\n"
    "@fragment fn fs_hw_depth_resolve(@builtin(position) pos: vec4<f32>) -> DOut {\n"
    "  let p = vec2<i32>(pos.xy);\n"
    "  let d = min(textureLoad(t_hw_dep, p, 0), textureLoad(t_vm_dep, p, 0));\n"
    "  return DOut(d, 1.0 - d);\n"
    "}\n";

typedef struct {
    WGPUShaderModule vs_mod, ps_mod;
    WGPUBindGroupLayout ps_bgl, vs_bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline pipeline;
    WGPUBuffer ps_cb0, ps_cb1, ps_cb2, ps_cb3;
    WGPUBuffer vs_cb0, vs_cb1;
    WGPUBindGroup ps_bg, vs_bg;
    WGPUBuffer ocean_vbo;
    uint32_t ocean_slot;
    int has_ocean_vbo;
    WGPUTexture noise_tex;
    WGPUTextureView noise_view;
    float cb3_cooked[7u * 4u];
    int cb3_loaded;

    WGPUShaderModule res_fs_mod;
    WGPUBindGroupLayout res_bgl;
    WGPUPipelineLayout res_pipe_layout;
    WGPURenderPipeline res_pipeline;
    WGPUBindGroup res_bg;
    WGPUBindGroup res_bg_vm;
    int init_attempted;
} ArkOceanDxbc;
static ArkOceanDxbc g_ocean_dx;

/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_release_targets(void) {
    if (g_ocean_dx.res_bg) { g_api.wgpuBindGroupRelease(g_ocean_dx.res_bg); g_ocean_dx.res_bg = NULL; }
    if (g_ocean_dx.res_bg_vm) { g_api.wgpuBindGroupRelease(g_ocean_dx.res_bg_vm); g_ocean_dx.res_bg_vm = NULL; }
}

/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_release(void) {
    ark_ocean_dxbc_release_targets();
    if (g_ocean_dx.ps_bg) g_api.wgpuBindGroupRelease(g_ocean_dx.ps_bg);
    if (g_ocean_dx.vs_bg) g_api.wgpuBindGroupRelease(g_ocean_dx.vs_bg);
    if (g_ocean_dx.ocean_vbo) g_api.wgpuBufferRelease(g_ocean_dx.ocean_vbo);
    if (g_ocean_dx.noise_view) g_api.wgpuTextureViewRelease(g_ocean_dx.noise_view);
    if (g_ocean_dx.noise_tex) g_api.wgpuTextureRelease(g_ocean_dx.noise_tex);
    if (g_ocean_dx.ps_cb0) g_api.wgpuBufferRelease(g_ocean_dx.ps_cb0);
    if (g_ocean_dx.ps_cb1) g_api.wgpuBufferRelease(g_ocean_dx.ps_cb1);
    if (g_ocean_dx.ps_cb2) g_api.wgpuBufferRelease(g_ocean_dx.ps_cb2);
    if (g_ocean_dx.ps_cb3) g_api.wgpuBufferRelease(g_ocean_dx.ps_cb3);
    if (g_ocean_dx.vs_cb0) g_api.wgpuBufferRelease(g_ocean_dx.vs_cb0);
    if (g_ocean_dx.vs_cb1) g_api.wgpuBufferRelease(g_ocean_dx.vs_cb1);
    if (g_ocean_dx.pipeline) g_api.wgpuRenderPipelineRelease(g_ocean_dx.pipeline);
    if (g_ocean_dx.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_ocean_dx.pipe_layout);
    if (g_ocean_dx.ps_bgl) g_api.wgpuBindGroupLayoutRelease(g_ocean_dx.ps_bgl);
    if (g_ocean_dx.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_ocean_dx.vs_bgl);
    if (g_ocean_dx.vs_mod) g_api.wgpuShaderModuleRelease(g_ocean_dx.vs_mod);
    if (g_ocean_dx.ps_mod) g_api.wgpuShaderModuleRelease(g_ocean_dx.ps_mod);
    if (g_ocean_dx.res_pipeline) g_api.wgpuRenderPipelineRelease(g_ocean_dx.res_pipeline);
    if (g_ocean_dx.res_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_ocean_dx.res_pipe_layout);
    if (g_ocean_dx.res_bgl) g_api.wgpuBindGroupLayoutRelease(g_ocean_dx.res_bgl);
    if (g_ocean_dx.res_fs_mod) g_api.wgpuShaderModuleRelease(g_ocean_dx.res_fs_mod);
    memset(&g_ocean_dx, 0, sizeof(g_ocean_dx));
}

/* Parses the exact cooked FMaterialUniformExpression default vector/scalar parameters straight out of
 * MM_CheapDistantWater.uasset into cb3[0..6] (zero hardcoded material constants).
 * @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_load_cooked_cb3(const char *path) {
    /* Fallback initialized to 0; overwritten from real cooked uasset bytes below */
    memset(g_ocean_dx.cb3_cooked, 0, sizeof(g_ocean_dx.cb3_cooked));
    FILE *fp = fopen(path, "rb");
    if (!fp) return;
    fseek(fp, 0, SEEK_END);
    long fsz = ftell(fp);
    if (fsz < 11000 || fsz > 1048576) { fclose(fp); return; }
    fseek(fp, 0, SEEK_SET);
    uint8_t *buf = (uint8_t *)malloc((size_t)fsz);
    if (!buf) { fclose(fp); return; }
    if (fread(buf, 1, (size_t)fsz, fp) != (size_t)fsz) { free(buf); fclose(fp); return; }
    fclose(fp);
    /* Read UE4 package name table to locate FMaterialUniformExpressionVector/ScalarParameter entries */
    int32_t legacy = 0, cv_cnt = 0, flen = 0, name_cnt = 0, name_off = 0;
    memcpy(&legacy, buf + 4, 4);
    size_t pos = 20u;
    if (legacy <= -2) {
        memcpy(&cv_cnt, buf + pos, 4); pos += 4u;
        pos += (size_t)(cv_cnt > 0 ? cv_cnt : 0) * (legacy == -2 ? 8u : ((legacy >= -5) ? 24u : 20u));
    }
    pos += 4u; /* total_hdr */
    memcpy(&flen, buf + pos, 4); pos += 4u;
    if (flen > 0 && flen < 256) pos += (size_t)flen;
    else if (flen < 0 && flen > -256) pos += (size_t)(-flen) * 2u;
    pos += 4u; /* pkg_flags */
    memcpy(&name_cnt, buf + pos, 4); memcpy(&name_off, buf + pos + 4u, 4);
    if (name_cnt > 0 && name_cnt < 4096 && name_off > 0 && name_off < fsz) {
        int32_t vec_id = -1, scl_id = -1;
        size_t np = (size_t)name_off;
        for (int32_t i = 0; i < name_cnt && np + 4u < (size_t)fsz; i++) {
            int32_t sl = 0; memcpy(&sl, buf + np, 4); np += 4u;
            if (sl > 0 && np + (size_t)sl <= (size_t)fsz) {
                if (strcmp((const char *)(buf + np), "FMaterialUniformExpressionVectorParameter") == 0) vec_id = i;
                if (strcmp((const char *)(buf + np), "FMaterialUniformExpressionScalarParameter") == 0) scl_id = i;
                np += (size_t)sl;
            } else if (sl < 0) {
                np += (size_t)(-sl) * 2u;
            }
        }
        /* Find first DXBC offset and read the uniform expression block immediately preceding it */
        size_t dx_off = 0u;
        for (size_t i = 1024u; i + 4u < (size_t)fsz; i++) {
            if (buf[i] == 'D' && buf[i+1] == 'X' && buf[i+2] == 'B' && buf[i+3] == 'C') { dx_off = i; break; }
        }
        if (dx_off > 2000u && vec_id >= 0 && scl_id >= 0) {
            uint32_t v_idx = 0u, s_idx = 0u;
            for (size_t p = dx_off - 2000u; p + 32u < dx_off; p++) {
                int32_t a = 0, b = 0;
                memcpy(&a, buf + p, 4); memcpy(&b, buf + p + 4u, 4);
                if (b == 0 && a == vec_id && v_idx < 4u) {
                    memcpy(&g_ocean_dx.cb3_cooked[v_idx * 4u], buf + p + 16u, 16u);
                    v_idx++; p += 31u;
                } else if (b == 0 && a == scl_id && s_idx < 12u) {
                    memcpy(&g_ocean_dx.cb3_cooked[16u + s_idx], buf + p + 16u, 4u);
                    s_idx++; p += 19u;
                }
            }
            if (v_idx == 4u && s_idx == 12u) {
                g_ocean_dx.cb3_loaded = 1;
                fprintf(stderr, "[DXBC->WGSL] MM_CheapDistantWater cooked cb3: VarB=(%.4f,%.4f,%.4f) Macro=(%.4f,%.4f,%.4f) TileA=%.1f Spec=%.2f Rough=%.2f\n",
                        g_ocean_dx.cb3_cooked[8], g_ocean_dx.cb3_cooked[9], g_ocean_dx.cb3_cooked[10],
                        g_ocean_dx.cb3_cooked[12], g_ocean_dx.cb3_cooked[13], g_ocean_dx.cb3_cooked[14],
                        g_ocean_dx.cb3_cooked[17], g_ocean_dx.cb3_cooked[23], g_ocean_dx.cb3_cooked[24]);
            }
        }
    }
    free(buf);
}

/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_rebuild_ps_bg(void) {
    if (g_ocean_dx.ps_bg) { g_api.wgpuBindGroupRelease(g_ocean_dx.ps_bg); g_ocean_dx.ps_bg = NULL; }
    if (!g_host.device || !g_ocean_dx.ps_bgl || !g_ocean_dx.ps_cb0 || !g_host.linear_sampler) return;
    WGPUTextureView wn = g_host.default_norm_view;
    if (g_ocean_dx.has_ocean_vbo && g_ocean_dx.ocean_slot < MAX_MESH_SLOTS && g_host.meshes[g_ocean_dx.ocean_slot].norm_view) {
        wn = g_host.meshes[g_ocean_dx.ocean_slot].norm_view;
    }
    WGPUTextureView noise = g_ocean_dx.noise_view ? g_ocean_dx.noise_view : g_host.default_white_view;
    if (!wn || !noise) return;
    WGPUBindGroupEntry e[7];
    for (uint32_t i = 0; i < 7u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
    e[0].binding = 0u;  e[0].buffer = g_ocean_dx.ps_cb0; e[0].size = 9u * 16u;
    e[1].binding = 1u;  e[1].buffer = g_ocean_dx.ps_cb1; e[1].size = 69u * 16u;
    e[2].binding = 2u;  e[2].buffer = g_ocean_dx.ps_cb2; e[2].size = 12u * 16u;
    e[3].binding = 3u;  e[3].buffer = g_ocean_dx.ps_cb3; e[3].size = 7u * 16u;
    e[4].binding = 16u; e[4].sampler = g_host.linear_sampler;
    e[5].binding = 32u; e[5].textureView = wn;    /* t0: water_n.uasset */
    e[6].binding = 33u; e[6].textureView = noise; /* t1: LowResBlurredNoise.uasset */
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_ocean_dx.ps_bgl; bgd.entryCount = 7u; bgd.entries = e;
    g_ocean_dx.ps_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
}

/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_create_target_bgs(void) {
    ark_ocean_dxbc_release_targets();
    if (!g_host.device || !g_ocean_dx.res_bgl || !g_host.depth_view) return;
    WGPUBindGroupEntry e[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
    e[0].binding = 0u; e[0].textureView = g_host.depth_view;
    e[1].binding = 1u; e[1].textureView = g_host.depth_view;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_ocean_dx.res_bgl; bgd.entryCount = 2u; bgd.entries = e;
    g_ocean_dx.res_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (g_host.vm_depth_view) {
        e[1].textureView = g_host.vm_depth_view;
        g_ocean_dx.res_bg_vm = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    }
}

/* Packs a MAT_OCEAN mesh upload into UE4 FLocalVertexFactory 80-byte vertices for MM_CheapDistantWater VS[4]:
 * in0=(wx,wz,wy,1) UE4 Z-up, in1=(1,0.5,0.5,0.5) TangentX=(1,0,0), in2=(0.5,1,0.5,1) Normal=(0,1,0,+1) Y-up,
 * in3=(depth_m,0,0,1), in4=(wx*0.002, wz*0.002, 0, 0).
 * @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_upload_vbo(uint32_t slot, const uint8_t *verts, size_t vlen) {
    if (!g_host.device || !verts || vlen < 64u) return;
    uint32_t mat_id0 = 0u;
    memcpy(&mat_id0, verts + 60u, 4u);
    if (mat_id0 != 1u) return; /* MAT_OCEAN == 1u */
    size_t vcnt = vlen / 64u;
    float *ov = (float *)malloc(vcnt * 20u * sizeof(float));
    if (!ov) return;
    for (size_t i = 0; i < vcnt; i++) {
        float pos[3], col[3];
        memcpy(pos, verts + i * 64u + 0u, 12u);
        memcpy(col, verts + i * 64u + 48u, 12u);
        float *d = ov + i * 20u;
        d[0] = pos[0]; d[1] = pos[2]; d[2] = pos[1]; d[3] = 1.0f;  /* UE4 Z-up world pos */
        d[4] = 1.0f;   d[5] = 0.5f;   d[6] = 0.5f;   d[7] = 0.5f;  /* packed TangentX=(1,0,0) */
        d[8] = 0.5f;   d[9] = 1.0f;   d[10] = 0.5f;  d[11] = 1.0f; /* packed Normal=(0,1,0,+1) Y-up */
        d[12] = col[0]; d[13] = 0.0f; d[14] = 0.0f;  d[15] = 1.0f;
        /* World-anchored seamless UVs: WaveTileA(20) * 0.002 = 0.04 tiles/m (25m wave period) */
        d[16] = pos[0] * 0.002f; d[17] = pos[2] * 0.002f; d[18] = 0.0f; d[19] = 0.0f;
    }
    if (g_ocean_dx.ocean_vbo) g_api.wgpuBufferRelease(g_ocean_dx.ocean_vbo);
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = (uint64_t)(vcnt * 80u); bd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    g_ocean_dx.ocean_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (g_ocean_dx.ocean_vbo) {
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.ocean_vbo, 0, ov, vcnt * 80u);
        g_ocean_dx.ocean_slot = slot;
        g_ocean_dx.has_ocean_vbo = 1;
        ark_ocean_dxbc_rebuild_ps_bg();
    }
    free(ov);
}

/* @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_init(void) {
    if (g_ocean_dx.init_attempted || !g_host.device) return;
    g_ocean_dx.init_attempted = 1;
    char root[1024], path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(path, sizeof(path), "%s/ShooterGame/Content/PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset", root);
    ark_ocean_dxbc_load_cooked_cb3(path);

    uint8_t *vdx = NULL, *pdx = NULL; size_t vlen = 0, plen = 0;
    if (ark_dxbc_find_in_uasset(path, 1, 1, 0, 500, 10000, 4, &vdx, &vlen) != 0) return;
    if (ark_dxbc_find_in_uasset(path, 0, 1, 1, 2000, 30000, 0, &pdx, &plen) != 0) { free(vdx); return; }

    ArkDxbcBindMap vbm; memset(&vbm, 0, sizeof(vbm));
    vbm.entry_name = "vs_ocean_dxbc"; vbm.preserve_cb_layout = 1;
    vbm.use_explicit_bindings = 1; vbm.cb_group = 1; vbm.tex_group = 1; vbm.samp_group = 1;
    vbm.cb_binding_base = 0; vbm.samp_binding_base = 16; vbm.tex_binding_base = 32;
    char *vwgsl = NULL, *pwgsl = NULL; ArkDxbcInfo vinfo, pinfo; char err[256] = {0};
    int vrc = ark_dxbc_to_wgsl(vdx, vlen, &vbm, &vwgsl, &vinfo, err, sizeof(err));
    free(vdx);
    if (vrc != 0 || !vwgsl) { free(pdx); fprintf(stderr, "[DXBC->WGSL] MM_CheapDistantWater VS failed: %s\n", err); return; }

    ArkDxbcBindMap pbm; memset(&pbm, 0, sizeof(pbm));
    pbm.entry_name = "fs_ocean_dxbc"; pbm.preserve_cb_layout = 1;
    int prc = ark_dxbc_to_wgsl(pdx, plen, &pbm, &pwgsl, &pinfo, err, sizeof(err));
    free(pdx);
    if (prc != 0 || !pwgsl) { free(vwgsl); fprintf(stderr, "[DXBC->WGSL] MM_CheapDistantWater PS failed: %s\n", err); return; }

    WGPUShaderSourceWGSL vs_s = WGPU_SHADER_SOURCE_WGSL_INIT; vs_s.code = sv(vwgsl);
    WGPUShaderModuleDescriptor vs_md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; vs_md.nextInChain = &vs_s.chain;
    g_ocean_dx.vs_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &vs_md);
    WGPUShaderSourceWGSL ps_s = WGPU_SHADER_SOURCE_WGSL_INIT; ps_s.code = sv(pwgsl);
    WGPUShaderModuleDescriptor ps_md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; ps_md.nextInChain = &ps_s.chain;
    g_ocean_dx.ps_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &ps_md);
    free(vwgsl); free(pwgsl);
    if (!g_ocean_dx.vs_mod || !g_ocean_dx.ps_mod) return;
    fprintf(stderr, "[DXBC->WGSL] loaded MM_CheapDistantWater VS (%uB DXBC, %u SM5 ops) + PS (%uB DXBC, %u SM5 ops)\n",
            (unsigned)vlen, (unsigned)vinfo.num_instrs, (unsigned)plen, (unsigned)pinfo.num_instrs);

    WGPUBindGroupLayoutEntry pe[7];
    for (uint32_t i = 0; i < 7u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; pe[i] = init; pe[i].visibility = WGPUShaderStage_Fragment; }
    for (uint32_t i = 0; i < 4u; i++) { pe[i].binding = i; pe[i].buffer.type = WGPUBufferBindingType_Uniform; }
    pe[4].binding = 16u; pe[4].sampler.type = WGPUSamplerBindingType_Filtering;
    pe[5].binding = 32u; pe[5].texture.sampleType = WGPUTextureSampleType_Float; pe[5].texture.viewDimension = WGPUTextureViewDimension_2D;
    pe[6].binding = 33u; pe[6].texture.sampleType = WGPUTextureSampleType_Float; pe[6].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor pbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; pbld.entryCount = 7u; pbld.entries = pe;
    g_ocean_dx.ps_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pbld);

    WGPUBindGroupLayoutEntry ve[2];
    for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ve[i] = init; ve[i].visibility = WGPUShaderStage_Vertex; ve[i].binding = i; ve[i].buffer.type = WGPUBufferBindingType_Uniform; }
    WGPUBindGroupLayoutDescriptor vbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; vbld.entryCount = 2u; vbld.entries = ve;
    g_ocean_dx.vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &vbld);
    if (!g_ocean_dx.ps_bgl || !g_ocean_dx.vs_bgl) return;

    WGPUBindGroupLayout bgls[2] = { g_ocean_dx.ps_bgl, g_ocean_dx.vs_bgl };
    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pld.bindGroupLayoutCount = 2u; pld.bindGroupLayouts = bgls;
    g_ocean_dx.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUVertexAttribute va[5] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
        { NULL, WGPUVertexFormat_Float32x4, 32u, 2u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 3u },
        { NULL, WGPUVertexFormat_Float32x4, 64u, 4u },
    };
    WGPUVertexBufferLayout vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    vbl.arrayStride = 80u; vbl.stepMode = WGPUVertexStepMode_Vertex; vbl.attributeCount = 5u; vbl.attributes = va;

    WGPUColorTargetState cts[6];
    for (uint32_t i = 0; i < 6u; i++) { WGPUColorTargetState init = WGPU_COLOR_TARGET_STATE_INIT; cts[i] = init; cts[i].writeMask = WGPUColorWriteMask_All; }
    cts[0].format = WGPUTextureFormat_RGBA16Float; /* out0: SceneColor/Emissive */
    cts[1].format = WGPUTextureFormat_RGBA8Unorm;  /* out1: GBufferA Normal */
    cts[2].format = WGPUTextureFormat_RGBA8Unorm;  /* out2: GBufferB Metallic/Specular/AO/ShadingModel */
    cts[3].format = WGPUTextureFormat_RGBA8Unorm;  /* out3: GBufferC BaseColor */
    cts[4].format = WGPUTextureFormat_RGBA8Unorm;  /* out4: GBufferD Roughness */
    cts[5].format = WGPUTextureFormat_RGBA8Unorm;  /* out5: GBufferE PrecomputedShadowFactors */

    WGPUDepthStencilState ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    ds.format = WGPUTextureFormat_Depth24Plus;
    ds.depthWriteEnabled = WGPUOptionalBool_True;
    ds.depthCompare = WGPUCompareFunction_Less;

    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    fs.module = g_ocean_dx.ps_mod; fs.entryPoint = sv("fs_ocean_dxbc"); fs.targetCount = 6u; fs.targets = cts;
    WGPURenderPipelineDescriptor rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rpd.layout = g_ocean_dx.pipe_layout;
    rpd.vertex.module = g_ocean_dx.vs_mod; rpd.vertex.entryPoint = sv("vs_ocean_dxbc");
    rpd.vertex.bufferCount = 1u; rpd.vertex.buffers = &vbl;
    rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    rpd.primitive.frontFace = WGPUFrontFace_CCW; rpd.primitive.cullMode = WGPUCullMode_None;
    rpd.depthStencil = &ds; rpd.multisample.count = 1u; rpd.multisample.mask = 0xFFFFFFFFu;
    rpd.fragment = &fs;
    g_ocean_dx.pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rpd);

    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bd.size =  9u * 16u; g_ocean_dx.ps_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 69u * 16u; g_ocean_dx.ps_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 12u * 16u; g_ocean_dx.ps_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  7u * 16u; g_ocean_dx.ps_cb3 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 51u * 16u; g_ocean_dx.vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 15u * 16u; g_ocean_dx.vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);

    if (g_ocean_dx.vs_cb0 && g_ocean_dx.vs_cb1) {
        float vcb1[15u * 4u]; memset(vcb1, 0, sizeof(vcb1));
        vcb1[0] = 1.0f; vcb1[5] = 1.0f; vcb1[10] = 1.0f; vcb1[15] = 1.0f;
        vcb1[9u * 4u + 3u] = 1.0f;
        vcb1[14u * 4u + 0u] = 1.0f; vcb1[14u * 4u + 1u] = 1.0f; vcb1[14u * 4u + 2u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.vs_cb1, 0, vcb1, sizeof(vcb1));
        WGPUBindGroupEntry vbe[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        vbe[0].binding = 0u; vbe[0].buffer = g_ocean_dx.vs_cb0; vbe[0].size = 51u * 16u;
        vbe[1].binding = 1u; vbe[1].buffer = g_ocean_dx.vs_cb1; vbe[1].size = 15u * 16u;
        WGPUBindGroupDescriptor vbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        vbgd.layout = g_ocean_dx.vs_bgl; vbgd.entryCount = 2u; vbgd.entries = vbe;
        g_ocean_dx.vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &vbgd);
    }
    if (g_ocean_dx.ps_cb0) {
        float pcb0[9u * 4u]; memset(pcb0, 0, sizeof(pcb0)); pcb0[8u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.ps_cb0, 0, pcb0, sizeof(pcb0));
    }
    if (g_ocean_dx.ps_cb2) {
        float pcb2[12u * 4u]; memset(pcb2, 0, sizeof(pcb2));
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.ps_cb2, 0, pcb2, sizeof(pcb2));
    }
    if (g_ocean_dx.ps_cb3 && g_ocean_dx.cb3_loaded) {
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.ps_cb3, 0, g_ocean_dx.cb3_cooked, sizeof(g_ocean_dx.cb3_cooked));
    }

    /* Hardware Depth24Plus -> R32Float gbuf_depth & hzb_view resolve pass driven by cooked FScreenVS */
    if (g_eye.scr_vs_shader && g_eye.vs_bgl) {
        WGPUShaderSourceWGSL rs = WGPU_SHADER_SOURCE_WGSL_INIT; rs.code = sv(ARK_HW_DEPTH_RESOLVE_FS);
        WGPUShaderModuleDescriptor rmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; rmd.nextInChain = &rs.chain;
        g_ocean_dx.res_fs_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &rmd);
        WGPUBindGroupLayoutEntry re[2] = { WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT };
        re[0].binding = 0u; re[0].visibility = WGPUShaderStage_Fragment;
        re[0].texture.sampleType = WGPUTextureSampleType_Depth; re[0].texture.viewDimension = WGPUTextureViewDimension_2D;
        re[1].binding = 1u; re[1].visibility = WGPUShaderStage_Fragment;
        re[1].texture.sampleType = WGPUTextureSampleType_Depth; re[1].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor rbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; rbld.entryCount = 2u; rbld.entries = re;
        g_ocean_dx.res_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &rbld);
        if (g_ocean_dx.res_fs_mod && g_ocean_dx.res_bgl) {
            WGPUBindGroupLayout rbgls[2] = { g_ocean_dx.res_bgl, g_eye.vs_bgl };
            WGPUPipelineLayoutDescriptor rpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
            rpld.bindGroupLayoutCount = 2u; rpld.bindGroupLayouts = rbgls;
            g_ocean_dx.res_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &rpld);
            WGPUVertexAttribute sva[2] = {
                { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
                { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
            };
            WGPUVertexBufferLayout svbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
            svbl.arrayStride = 32u; svbl.stepMode = WGPUVertexStepMode_Vertex; svbl.attributeCount = 2u; svbl.attributes = sva;
            WGPUColorTargetState rct[2] = { WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT };
            rct[0].format = WGPUTextureFormat_R32Float; rct[0].writeMask = WGPUColorWriteMask_All;
            rct[1].format = WGPUTextureFormat_R32Float; rct[1].writeMask = WGPUColorWriteMask_All;
            WGPUFragmentState rfs = WGPU_FRAGMENT_STATE_INIT;
            rfs.module = g_ocean_dx.res_fs_mod; rfs.entryPoint = sv("fs_hw_depth_resolve");
            rfs.targetCount = 2u; rfs.targets = rct;
            WGPURenderPipelineDescriptor rrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
            rrpd.layout = g_ocean_dx.res_pipe_layout;
            rrpd.vertex.module = g_eye.scr_vs_shader; rrpd.vertex.entryPoint = sv("vs_screen_dxbc");
            rrpd.vertex.bufferCount = 1u; rrpd.vertex.buffers = &svbl;
            rrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; rrpd.primitive.cullMode = WGPUCullMode_None;
            rrpd.multisample.count = 1u; rrpd.multisample.mask = 0xFFFFFFFFu;
            rrpd.fragment = &rfs;
            g_ocean_dx.res_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rrpd);
        }
    }
    ark_ocean_dxbc_rebuild_ps_bg();
    ark_ocean_dxbc_create_target_bgs();
}

/* Updates MM_CheapDistantWater VS + PS camera/time CBs (cb3 stays exact cooked uasset values).
 * @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static void ark_ocean_dxbc_update_cb(
    const float *vp,
    float camx, float camy, float camz,
    float real_time
) {
    if (!g_ocean_dx.vs_cb0 || !g_ocean_dx.ps_cb1) return;
    /* TranslatedWorldToClip for UE4 Z-up world pos shifted by PreViewTranslation=(-camx,-camz,-camy) */
    float vcb0[51u * 4u]; memset(vcb0, 0, sizeof(vcb0));
    for (int r = 0; r < 4; r++) {
        vcb0[0 * 4 + r] = vp[0 * 4 + r];
        vcb0[1 * 4 + r] = vp[2 * 4 + r];
        vcb0[2 * 4 + r] = vp[1 * 4 + r];
        vcb0[3 * 4 + r] = vp[0 * 4 + r] * camx + vp[1 * 4 + r] * camy + vp[2 * 4 + r] * camz + vp[3 * 4 + r];
    }
    vcb0[50u * 4u + 0u] = -camx; vcb0[50u * 4u + 1u] = -camz; vcb0[50u * 4u + 2u] = -camy;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.vs_cb0, 0, vcb0, sizeof(vcb0));

    float pcb1[69u * 4u]; memset(pcb1, 0, sizeof(pcb1));
    memcpy(pcb1, vcb0, 64u);
    pcb1[42u * 4u + 0u] = (float)g_host.width; pcb1[42u * 4u + 1u] = (float)g_host.height;
    pcb1[46u * 4u + 3u] = 1.0f; /* DiffuseColor scale=1 */
    pcb1[47u * 4u + 3u] = 1.0f; /* SpecularColor scale=1 */
    pcb1[48u * 4u + 3u] = 1.0f; /* Normal scale=1 */
    pcb1[49u * 4u + 1u] = 1.0f; /* Roughness scale=1 */
    pcb1[52u * 4u + 2u] = real_time;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_ocean_dx.ps_cb1, 0, pcb1, sizeof(pcb1));
}

/* Draws SLOT_KIND_OCEAN through real cooked MM_CheapDistantWater VS[4]+PS[0] into all 6 UE4 G-buffer MRTs,
 * then resolves hardware depth_view -> gbuf_depth_view & hzb_view.
 * @derived PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset */
static uint32_t ark_ocean_dxbc_encode(WGPUCommandEncoder enc, const uint8_t *cam_vis) {
    if (!g_ocean_dx.pipeline || !g_ocean_dx.vs_bg || !g_ocean_dx.has_ocean_vbo || !g_ocean_dx.ocean_vbo
        || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return 0u;
    uint32_t slot = g_ocean_dx.ocean_slot;
    if (slot >= MAX_MESH_SLOTS || !cam_vis[slot]) return 0u;
    MeshSlot *ms = &g_host.meshes[slot];
    if (!ms->active || ms->slot_kind != SLOT_KIND_OCEAN || !ms->ibo || ms->index_count == 0u) return 0u;
    if (!g_ocean_dx.ps_bg) ark_ocean_dxbc_rebuild_ps_bg();
    if (!g_ocean_dx.ps_bg) return 0u;

    WGPURenderPassColorAttachment ca[6];
    for (uint32_t i = 0; i < 6u; i++) { WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init; ca[i].loadOp = WGPULoadOp_Load; ca[i].storeOp = WGPUStoreOp_Store; }
    ca[0].view = g_host.gbuf_dir_view;
    ca[1].view = g_host.gbuf_nrm_view;
    ca[2].view = g_host.gbuf_msk_view;
    ca[3].view = g_host.gbuf_alb_view;
    ca[4].view = g_ssr.rough_view;
    ca[5].view = g_host.gbuf_e_view;
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Load; da.depthStoreOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_ocean_dx.pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, g_ocean_dx.ps_bg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_ocean_dx.vs_bg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, g_ocean_dx.ocean_vbo, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, 1u, 0u, 0, 0u);
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
    return 1u;
}

/* Resolves hardware depth_view (and vm_depth_view when has_vm != 0) -> gbuf_depth_view & hzb_view.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FScreenVS */
static uint32_t ark_ocean_dxbc_resolve_depth(WGPUCommandEncoder enc, int has_vm) {
    WGPUBindGroup rbg = (has_vm && g_ocean_dx.res_bg_vm) ? g_ocean_dx.res_bg_vm : g_ocean_dx.res_bg;
    if (!g_ocean_dx.res_pipeline || !rbg || !ark_eye_vs_bg(0) || !g_eye.vs_vbo || !g_host.gbuf_depth_view || !g_ssr.hzb_view) return 0u;
    WGPURenderPassColorAttachment rca[2] = { WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT };
    rca[0].view = g_host.gbuf_depth_view; rca[0].loadOp = WGPULoadOp_Clear; rca[0].storeOp = WGPUStoreOp_Store;
    rca[1].view = g_ssr.hzb_view;         rca[1].loadOp = WGPULoadOp_Clear; rca[1].storeOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rrpd.colorAttachmentCount = 2u; rrpd.colorAttachments = rca;
    WGPURenderPassEncoder rp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rrpd);
    g_api.wgpuRenderPassEncoderSetPipeline(rp, g_ocean_dx.res_pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(rp, 0u, rbg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(rp, 1u, ark_eye_vs_bg(0), 0u, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(rp, 0u, g_eye.vs_vbo, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDraw(rp, 3u, 1u, 0u, 0u);
    g_api.wgpuRenderPassEncoderEnd(rp);
    g_api.wgpuRenderPassEncoderRelease(rp);
    return 1u;
}

#endif /* OPENARK_WGPU_OCEAN_DXBC_H */

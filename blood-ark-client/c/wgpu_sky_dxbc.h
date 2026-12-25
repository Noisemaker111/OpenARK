/* Real cooked UE 4.5 Sky-Dome Cloud Pass (`Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset`)
 * Replaces the hand-written `ARK_SKY_CLOUDS_WGSL` adapter with Wildcard's real cooked SM5 DXBC:
 *   - VS[0]: TBasePassVS<FLocalVertexFactory> (1580B DXBC, 32 SM5 ops, 0 skipped)
 *   - PS[0]: TBasePassPS (3792B DXBC, 100 SM5 ops, 0 skipped)
 * Renders a camera-centered UE4 Z-up sky hemisphere directly into the 6-MRT UE4 G-buffer
 * (`target[0]=gbuf_dir_view` blended over Bruneton atmospheric sky, `target[1..5]` writeMask=None,
 * hardware `depth_view` CompareFunction_LessEqual) with zero hand-written WGSL shaders.
 * @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset
 * @derived Engine/Content/EngineSky/T_Sky_Clouds_M.uasset, C_Sky_Cloud_Color.uasset */
#ifndef OPENARK_WGPU_SKY_DXBC_H
#define OPENARK_WGPU_SKY_DXBC_H

typedef struct {
    WGPUShaderModule vs_mod, ps_mod;
    WGPUBindGroupLayout ps_bgl, vs_bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline pipeline;
    WGPUBuffer ps_cb0, ps_cb1, ps_cb2;
    WGPUBuffer vs_cb0, vs_cb1;
    WGPUBindGroup ps_bg, vs_bg;
    WGPUBuffer dome_vbo, dome_ibo;
    uint32_t dome_idx_count;
    float cb2_cooked[10u * 4u];
    int cb2_loaded;
    int init_attempted;
} ArkSkyDxbc;
static ArkSkyDxbc g_sky_dx;

/* Parses the cooked FMaterialUniformExpression defaults straight out of M_Sky_Panning_Clouds2.uasset
 * into cb2_cooked[0..9] (zero hardcoded material constants).
 * @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static void ark_sky_dxbc_load_cooked_cb2(const char *path) {
    memset(g_sky_dx.cb2_cooked, 0, sizeof(g_sky_dx.cb2_cooked));
    FILE *fp = fopen(path, "rb");
    if (!fp) return;
    fseek(fp, 0, SEEK_END);
    long fsz = ftell(fp);
    if (fsz < 12000 || fsz > 524288) { fclose(fp); return; }
    fseek(fp, 0, SEEK_SET);
    uint8_t *buf = (uint8_t *)malloc((size_t)fsz);
    if (!buf) { fclose(fp); return; }
    if (fread(buf, 1, (size_t)fsz, fp) != (size_t)fsz) { free(buf); fclose(fp); return; }
    fclose(fp);
    int32_t legacy = 0, cv_cnt = 0, flen = 0, name_cnt = 0, name_off = 0;
    memcpy(&legacy, buf + 4, 4);
    size_t pos = 20u;
    if (legacy <= -2) {
        memcpy(&cv_cnt, buf + pos, 4); pos += 4u;
        pos += (size_t)(cv_cnt > 0 ? cv_cnt : 0) * (legacy == -2 ? 8u : ((legacy >= -5) ? 24u : 20u));
    }
    pos += 4u;
    memcpy(&flen, buf + pos, 4); pos += 4u;
    if (flen > 0 && flen < 256) pos += (size_t)flen;
    else if (flen < 0 && flen > -256) pos += (size_t)(-flen) * 2u;
    pos += 4u;
    memcpy(&name_cnt, buf + pos, 4); memcpy(&name_off, buf + pos + 4u, 4);
    if (name_cnt > 0 && name_cnt < 4096 && name_off > 0 && name_off < fsz) {
        int32_t vec_id = -1, scl_id = -1;
        char **names = (char **)calloc((size_t)name_cnt, sizeof(char *));
        size_t np = (size_t)name_off;
        for (int32_t i = 0; i < name_cnt && np + 4u < (size_t)fsz; i++) {
            int32_t sl = 0; memcpy(&sl, buf + np, 4); np += 4u;
            if (sl > 0 && np + (size_t)sl <= (size_t)fsz) {
                if (names) names[i] = (char *)(buf + np);
                if (strcmp((const char *)(buf + np), "FMaterialUniformExpressionVectorParameter") == 0) vec_id = i;
                if (strcmp((const char *)(buf + np), "FMaterialUniformExpressionScalarParameter") == 0) scl_id = i;
                np += (size_t)sl;
            } else if (sl < 0) np += (size_t)(-sl) * 2u;
        }
        size_t dx_off = 0u;
        for (size_t i = 1024u; i + 4u < (size_t)fsz; i++) {
            if (buf[i] == 'D' && buf[i+1] == 'X' && buf[i+2] == 'B' && buf[i+3] == 'C') { dx_off = i; break; }
        }
        if (dx_off > 2000u && vec_id >= 0 && scl_id >= 0 && names) {
            uint32_t v_idx = 0u;
            for (size_t p = dx_off - 2000u; p + 32u < dx_off; p++) {
                int32_t a = 0, b = 0, pn = 0, pnn = 0;
                memcpy(&a, buf + p, 4); memcpy(&b, buf + p + 4u, 4);
                memcpy(&pn, buf + p + 8u, 4); memcpy(&pnn, buf + p + 12u, 4);
                if (b == 0 && a == vec_id && v_idx < 7u) {
                    memcpy(&g_sky_dx.cb2_cooked[v_idx * 4u], buf + p + 16u, 16u);
                    v_idx++; p += 31u;
                } else if (b == 0 && a == scl_id && pnn == 0 && pn >= 0 && pn < name_cnt && names[pn]) {
                    float val = 0.0f; memcpy(&val, buf + p + 16u, 4u);
                    const char *nm = names[pn];
                    if (strcmp(nm, "Horizon Falloff") == 0) g_sky_dx.cb2_cooked[7u * 4u + 2u] = val;
                    else if (strcmp(nm, "Sun Radius") == 0) { g_sky_dx.cb2_cooked[7u * 4u + 3u] = val; g_sky_dx.cb2_cooked[8u * 4u + 0u] = val; }
                    else if (strcmp(nm, "Cloud speed") == 0) g_sky_dx.cb2_cooked[8u * 4u + 3u] = val;
                    else if (strcmp(nm, "Cloud opacity") == 0) g_sky_dx.cb2_cooked[9u * 4u + 0u] = val;
                    else if (strcmp(nm, "NoisePower2") == 0) g_sky_dx.cb2_cooked[9u * 4u + 1u] = val;
                    else if (strcmp(nm, "NoisePower1") == 0) g_sky_dx.cb2_cooked[9u * 4u + 2u] = val;
                    p += 19u;
                }
            }
            if (v_idx == 7u) g_sky_dx.cb2_loaded = 1;
        }
        free(names);
    }
    free(buf);
}

/* @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static void ark_sky_dxbc_release(void) {
    if (g_sky_dx.ps_bg) g_api.wgpuBindGroupRelease(g_sky_dx.ps_bg);
    if (g_sky_dx.vs_bg) g_api.wgpuBindGroupRelease(g_sky_dx.vs_bg);
    if (g_sky_dx.dome_ibo) g_api.wgpuBufferRelease(g_sky_dx.dome_ibo);
    if (g_sky_dx.dome_vbo) g_api.wgpuBufferRelease(g_sky_dx.dome_vbo);
    if (g_sky_dx.ps_cb0) g_api.wgpuBufferRelease(g_sky_dx.ps_cb0);
    if (g_sky_dx.ps_cb1) g_api.wgpuBufferRelease(g_sky_dx.ps_cb1);
    if (g_sky_dx.ps_cb2) g_api.wgpuBufferRelease(g_sky_dx.ps_cb2);
    if (g_sky_dx.vs_cb0) g_api.wgpuBufferRelease(g_sky_dx.vs_cb0);
    if (g_sky_dx.vs_cb1) g_api.wgpuBufferRelease(g_sky_dx.vs_cb1);
    if (g_sky_dx.pipeline) g_api.wgpuRenderPipelineRelease(g_sky_dx.pipeline);
    if (g_sky_dx.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_sky_dx.pipe_layout);
    if (g_sky_dx.ps_bgl) g_api.wgpuBindGroupLayoutRelease(g_sky_dx.ps_bgl);
    if (g_sky_dx.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_sky_dx.vs_bgl);
    if (g_sky_dx.vs_mod) g_api.wgpuShaderModuleRelease(g_sky_dx.vs_mod);
    if (g_sky_dx.ps_mod) g_api.wgpuShaderModuleRelease(g_sky_dx.ps_mod);
    memset(&g_sky_dx, 0, sizeof(g_sky_dx));
}

/* @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static void ark_sky_dxbc_rebuild_ps_bg(void) {
    if (g_sky_dx.ps_bg) { g_api.wgpuBindGroupRelease(g_sky_dx.ps_bg); g_sky_dx.ps_bg = NULL; }
    if (!g_host.device || !g_sky_dx.ps_bgl || !g_sky_dx.ps_cb0 || !g_host.linear_sampler
        || !g_host.default_black_view) return;
    WGPUTextureView cl = g_host.sky_clouds_view ? g_host.sky_clouds_view : g_host.default_black_view;
    WGPUBindGroupEntry e[9];
    for (uint32_t i = 0; i < 9u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
    e[0].binding = 0u;  e[0].buffer = g_sky_dx.ps_cb0; e[0].size = 53u * 16u;
    e[1].binding = 1u;  e[1].buffer = g_sky_dx.ps_cb1; e[1].size = 12u * 16u;
    e[2].binding = 2u;  e[2].buffer = g_sky_dx.ps_cb2; e[2].size = 10u * 16u;
    e[3].binding = 16u; e[3].sampler = g_host.linear_sampler;
    e[4].binding = 17u; e[4].sampler = g_host.linear_sampler;
    e[5].binding = 18u; e[5].sampler = g_host.linear_sampler;
    e[6].binding = 32u; e[6].textureView = g_host.default_black_view; /* t0: T_Sky_Stars */
    e[7].binding = 33u; e[7].textureView = cl;                         /* t1: T_Sky_Clouds_M */
    e[8].binding = 34u; e[8].textureView = cl;                         /* t2: T_Sky_Clouds_M */
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_sky_dx.ps_bgl; bgd.entryCount = 9u; bgd.entries = e;
    g_sky_dx.ps_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
}

/* Builds a UE4 Z-up BP_Sky_Sphere dome (R = 2500m inside 2750m far plane) with FLocalVertexFactory
 * packed attributes (in0=pos, in1=packed tangent, in2=packed normal+sign, in3=color, in4=uv).
 * @derived Engine/Content/EngineSky/BP_Sky_Sphere.uasset */
static void ark_sky_dxbc_build_dome(void) {
    const uint32_t segs = 32u, rings = 16u;
    const float R = 2500.0f;
    const float pi = 3.14159265f;
    uint32_t vcnt = (segs + 1u) * (rings + 1u);
    uint32_t icnt = segs * rings * 6u;
    float *vb = (float *)malloc((size_t)vcnt * 20u * sizeof(float));
    uint32_t *ib = (uint32_t *)malloc((size_t)icnt * sizeof(uint32_t));
    if (!vb || !ib) { free(vb); free(ib); return; }
    uint32_t vi = 0u;
    for (uint32_t r = 0u; r <= rings; r++) {
        float tv = (float)r / (float)rings;
        /* Cover elevation from -12 deg below horizon up to zenith (+90 deg) */
        float elev = (-0.21f + tv * (0.5f * pi + 0.21f));
        float ce = cosf(elev), se = sinf(elev);
        for (uint32_t s = 0u; s <= segs; s++) {
            float tu = (float)s / (float)segs;
            float az = tu * 2.0f * pi;
            float ca = cosf(az), sa = sinf(az);
            float *v = vb + (size_t)vi * 20u;
            /* in0: UE4 Z-up local position */
            v[0] = ce * ca * R; v[1] = ce * sa * R; v[2] = se * R; v[3] = 1.0f;
            /* in1: packed tangent X */
            v[4] = (-sa) * 0.5f + 0.5f; v[5] = ca * 0.5f + 0.5f; v[6] = 0.5f; v[7] = 0.5f;
            /* in2: packed inward normal + sign (+1) */
            v[8] = (-ce * ca) * 0.5f + 0.5f; v[9] = (-ce * sa) * 0.5f + 0.5f;
            v[10] = (-se) * 0.5f + 0.5f; v[11] = 1.0f;
            /* in3: vertex color */
            v[12] = 1.0f; v[13] = 1.0f; v[14] = 1.0f; v[15] = 1.0f;
            /* in4: sky dome UV (spherical mapping matching BP_Sky_Sphere / T_Sky_Clouds_M) */
            float v_uv = 1.0f - (elev / (0.5f * pi));
            if (v_uv < 0.0f) v_uv = 0.0f;
            if (v_uv > 1.0f) v_uv = 1.0f;
            v[16] = tu; v[17] = v_uv; v[18] = tu; v[19] = v_uv;
            vi++;
        }
    }
    uint32_t ii = 0u;
    for (uint32_t r = 0u; r < rings; r++) {
        for (uint32_t s = 0u; s < segs; s++) {
            uint32_t a = r * (segs + 1u) + s;
            uint32_t b = a + 1u;
            uint32_t c = a + (segs + 1u);
            uint32_t d = c + 1u;
            ib[ii++] = a; ib[ii++] = b; ib[ii++] = c;
            ib[ii++] = b; ib[ii++] = d; ib[ii++] = c;
        }
    }
    WGPUBufferDescriptor vbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    vbd.size = (uint64_t)vcnt * 80u; vbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    g_sky_dx.dome_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
    if (g_sky_dx.dome_vbo) g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.dome_vbo, 0, vb, (size_t)vcnt * 80u);
    WGPUBufferDescriptor ibd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ibd.size = (uint64_t)icnt * 4u; ibd.usage = WGPUBufferUsage_Index | WGPUBufferUsage_CopyDst;
    g_sky_dx.dome_ibo = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd);
    if (g_sky_dx.dome_ibo) g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.dome_ibo, 0, ib, (size_t)icnt * 4u);
    g_sky_dx.dome_idx_count = icnt;
    free(vb); free(ib);
}

/* @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static void ark_sky_dxbc_init(void) {
    if (g_sky_dx.init_attempted || !g_host.device) return;
    g_sky_dx.init_attempted = 1;
    char root[1024], path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(path, sizeof(path), "%s/Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset", root);
    ark_sky_dxbc_load_cooked_cb2(path);

    uint8_t *vdx = NULL, *pdx = NULL; size_t vlen = 0, plen = 0;
    if (ark_dxbc_find_in_uasset(path, 1, 1, 0, 500, 10000, 0, &vdx, &vlen) != 0) return;
    if (ark_dxbc_find_in_uasset(path, 0, 1, 1, 2000, 20000, 0, &pdx, &plen) != 0) { free(vdx); return; }

    ArkDxbcBindMap vbm; memset(&vbm, 0, sizeof(vbm));
    vbm.entry_name = "vs_sky_dxbc"; vbm.preserve_cb_layout = 1;
    vbm.use_explicit_bindings = 1; vbm.cb_group = 1; vbm.tex_group = 1; vbm.samp_group = 1;
    vbm.cb_binding_base = 0; vbm.samp_binding_base = 16; vbm.tex_binding_base = 32;
    char *vwgsl = NULL, *pwgsl = NULL; ArkDxbcInfo vinfo, pinfo; char err[256] = {0};
    int vrc = ark_dxbc_to_wgsl(vdx, vlen, &vbm, &vwgsl, &vinfo, err, sizeof(err));
    free(vdx);
    if (vrc != 0 || !vwgsl) { free(pdx); fprintf(stderr, "[DXBC->WGSL] M_Sky_Panning_Clouds2 VS failed: %s\n", err); return; }

    ArkDxbcBindMap pbm; memset(&pbm, 0, sizeof(pbm));
    pbm.entry_name = "fs_sky_dxbc"; pbm.preserve_cb_layout = 1;
    int prc = ark_dxbc_to_wgsl(pdx, plen, &pbm, &pwgsl, &pinfo, err, sizeof(err));
    free(pdx);
    if (prc != 0 || !pwgsl) { free(vwgsl); fprintf(stderr, "[DXBC->WGSL] M_Sky_Panning_Clouds2 PS failed: %s\n", err); return; }

    WGPUShaderSourceWGSL vs_s = WGPU_SHADER_SOURCE_WGSL_INIT; vs_s.code = sv(vwgsl);
    WGPUShaderModuleDescriptor vs_md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; vs_md.nextInChain = &vs_s.chain;
    g_sky_dx.vs_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &vs_md);
    WGPUShaderSourceWGSL ps_s = WGPU_SHADER_SOURCE_WGSL_INIT; ps_s.code = sv(pwgsl);
    WGPUShaderModuleDescriptor ps_md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; ps_md.nextInChain = &ps_s.chain;
    g_sky_dx.ps_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &ps_md);
    free(vwgsl); free(pwgsl);
    if (!g_sky_dx.vs_mod || !g_sky_dx.ps_mod) return;
    fprintf(stderr, "[DXBC->WGSL] loaded M_Sky_Panning_Clouds2 VS (%uB DXBC, %u SM5 ops) + PS (%uB DXBC, %u SM5 ops)\n",
            (unsigned)vlen, (unsigned)vinfo.num_instrs, (unsigned)plen, (unsigned)pinfo.num_instrs);

    WGPUBindGroupLayoutEntry pe[9];
    for (uint32_t i = 0; i < 9u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; pe[i] = init; pe[i].visibility = WGPUShaderStage_Fragment; }
    pe[0].binding = 0u;  pe[0].buffer.type = WGPUBufferBindingType_Uniform;
    pe[1].binding = 1u;  pe[1].buffer.type = WGPUBufferBindingType_Uniform;
    pe[2].binding = 2u;  pe[2].buffer.type = WGPUBufferBindingType_Uniform;
    pe[3].binding = 16u; pe[3].sampler.type = WGPUSamplerBindingType_Filtering;
    pe[4].binding = 17u; pe[4].sampler.type = WGPUSamplerBindingType_Filtering;
    pe[5].binding = 18u; pe[5].sampler.type = WGPUSamplerBindingType_Filtering;
    pe[6].binding = 32u; pe[6].texture.sampleType = WGPUTextureSampleType_Float; pe[6].texture.viewDimension = WGPUTextureViewDimension_2D;
    pe[7].binding = 33u; pe[7].texture.sampleType = WGPUTextureSampleType_Float; pe[7].texture.viewDimension = WGPUTextureViewDimension_2D;
    pe[8].binding = 34u; pe[8].texture.sampleType = WGPUTextureSampleType_Float; pe[8].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor pbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; pbld.entryCount = 9u; pbld.entries = pe;
    g_sky_dx.ps_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pbld);

    WGPUBindGroupLayoutEntry ve[2];
    for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ve[i] = init; ve[i].visibility = WGPUShaderStage_Vertex; ve[i].binding = i; ve[i].buffer.type = WGPUBufferBindingType_Uniform; }
    WGPUBindGroupLayoutDescriptor vbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; vbld.entryCount = 2u; vbld.entries = ve;
    g_sky_dx.vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &vbld);
    if (!g_sky_dx.ps_bgl || !g_sky_dx.vs_bgl) return;

    WGPUBindGroupLayout bgls[2] = { g_sky_dx.ps_bgl, g_sky_dx.vs_bgl };
    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pld.bindGroupLayoutCount = 2u; pld.bindGroupLayouts = bgls;
    g_sky_dx.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUVertexAttribute va[5] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
        { NULL, WGPUVertexFormat_Float32x4, 32u, 2u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 3u },
        { NULL, WGPUVertexFormat_Float32x4, 64u, 4u },
    };
    WGPUVertexBufferLayout vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    vbl.arrayStride = 80u; vbl.stepMode = WGPUVertexStepMode_Vertex; vbl.attributeCount = 5u; vbl.attributes = va;

    WGPUBlendState cloud_bl = WGPU_BLEND_STATE_INIT;
    cloud_bl.color.operation = WGPUBlendOperation_Add;
    cloud_bl.color.srcFactor = WGPUBlendFactor_One;
    cloud_bl.color.dstFactor = WGPUBlendFactor_One;
    cloud_bl.alpha.operation = WGPUBlendOperation_Add;
    cloud_bl.alpha.srcFactor = WGPUBlendFactor_Zero;
    cloud_bl.alpha.dstFactor = WGPUBlendFactor_One;

    WGPUColorTargetState cts[6];
    for (uint32_t i = 0; i < 6u; i++) { WGPUColorTargetState init = WGPU_COLOR_TARGET_STATE_INIT; cts[i] = init; }
    cts[0].format = WGPUTextureFormat_RGBA16Float; cts[0].blend = &cloud_bl; cts[0].writeMask = WGPUColorWriteMask_All;
    cts[1].format = WGPUTextureFormat_RGBA8Unorm;  cts[1].writeMask = 0u;
    cts[2].format = WGPUTextureFormat_RGBA8Unorm;  cts[2].writeMask = 0u;
    cts[3].format = WGPUTextureFormat_RGBA8Unorm;  cts[3].writeMask = 0u;
    cts[4].format = WGPUTextureFormat_RGBA8Unorm;  cts[4].writeMask = 0u;
    cts[5].format = WGPUTextureFormat_RGBA8Unorm;  cts[5].writeMask = 0u;

    WGPUDepthStencilState ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    ds.format = WGPUTextureFormat_Depth24Plus;
    ds.depthWriteEnabled = WGPUOptionalBool_False;
    ds.depthCompare = WGPUCompareFunction_LessEqual;

    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    fs.module = g_sky_dx.ps_mod; fs.entryPoint = sv("fs_sky_dxbc"); fs.targetCount = 6u; fs.targets = cts;
    WGPURenderPipelineDescriptor rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rpd.layout = g_sky_dx.pipe_layout;
    rpd.vertex.module = g_sky_dx.vs_mod; rpd.vertex.entryPoint = sv("vs_sky_dxbc");
    rpd.vertex.bufferCount = 1u; rpd.vertex.buffers = &vbl;
    rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    rpd.primitive.frontFace = WGPUFrontFace_CCW; rpd.primitive.cullMode = WGPUCullMode_None;
    rpd.depthStencil = &ds; rpd.multisample.count = 1u; rpd.multisample.mask = 0xFFFFFFFFu;
    rpd.fragment = &fs;
    g_sky_dx.pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rpd);

    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bd.size = 53u * 16u; g_sky_dx.ps_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 12u * 16u; g_sky_dx.ps_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 10u * 16u; g_sky_dx.ps_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 51u * 16u; g_sky_dx.vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 15u * 16u; g_sky_dx.vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);

    if (g_sky_dx.vs_cb0 && g_sky_dx.vs_cb1) {
        float vcb1[15u * 4u]; memset(vcb1, 0, sizeof(vcb1));
        vcb1[0] = 1.0f; vcb1[5] = 1.0f; vcb1[10] = 1.0f; vcb1[15] = 1.0f;
        vcb1[9u * 4u + 3u] = 1.0f;
        vcb1[14u * 4u + 0u] = 1.0f; vcb1[14u * 4u + 1u] = 1.0f; vcb1[14u * 4u + 2u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.vs_cb1, 0, vcb1, sizeof(vcb1));
        WGPUBindGroupEntry vbe[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        vbe[0].binding = 0u; vbe[0].buffer = g_sky_dx.vs_cb0; vbe[0].size = 51u * 16u;
        vbe[1].binding = 1u; vbe[1].buffer = g_sky_dx.vs_cb1; vbe[1].size = 15u * 16u;
        WGPUBindGroupDescriptor vbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        vbgd.layout = g_sky_dx.vs_bgl; vbgd.entryCount = 2u; vbgd.entries = vbe;
        g_sky_dx.vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &vbgd);
    }
    ark_sky_dxbc_build_dome();
    ark_sky_dxbc_rebuild_ps_bg();
}

/* Updates M_Sky_Panning_Clouds2 VS + PS constant buffers from cooked C_Sky_Cloud_Color & TheIsland_LessFog_Manual.
 * @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static void ark_sky_dxbc_update_cb(
    const float *vp,
    float camx, float camy, float camz,
    float sx, float sy, float sz,
    float sun_r, float sun_g, float sun_b,
    float cloud_r, float cloud_g, float cloud_b,
    float cloud_opacity, float real_time
) {
    if (!g_sky_dx.vs_cb0 || !g_sky_dx.ps_cb0 || !g_sky_dx.ps_cb1 || !g_sky_dx.ps_cb2) return;
    /* Camera-centered UE4 Z-up -> renderer Y-up VP: col0=vp.col0, col1=vp.col2, col2=vp.col1, col3=vp*(cam,1) */
    float vcb0[51u * 4u]; memset(vcb0, 0, sizeof(vcb0));
    for (int r = 0; r < 4; r++) {
        vcb0[0 * 4 + r] = vp[0 * 4 + r];
        vcb0[1 * 4 + r] = vp[2 * 4 + r];
        vcb0[2 * 4 + r] = vp[1 * 4 + r];
        vcb0[3 * 4 + r] = vp[0 * 4 + r] * camx + vp[1 * 4 + r] * camy + vp[2 * 4 + r] * camz + vp[3 * 4 + r];
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.vs_cb0, 0, vcb0, sizeof(vcb0));

    float pcb0[53u * 4u]; memset(pcb0, 0, sizeof(pcb0));
    pcb0[48u * 4u + 3u] = 1.0f;
    pcb0[52u * 4u + 2u] = real_time;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.ps_cb0, 0, pcb0, sizeof(pcb0));

    float pcb1[12u * 4u]; memset(pcb1, 0, sizeof(pcb1));
    pcb1[8u * 4u + 3u] = 2500.0f; /* ObjectRadius = dome radius for horizon fade */
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.ps_cb1, 0, pcb1, sizeof(pcb1));

    /* Exact M_Sky_Panning_Clouds2.uasset cb2[0..9] parsed from cooked uasset + dynamic cloud/sun parameters */
    float pcb2[10u * 4u];
    memcpy(pcb2, g_sky_dx.cb2_cooked, sizeof(pcb2));
    memset(&pcb2[0], 0, 3u * 16u); /* Bruneton TAtmosphericFogPS renders Zenith/Horizon underneath */
    pcb2[3u * 4u + 0u] = -sx; pcb2[3u * 4u + 1u] = -sz; pcb2[3u * 4u + 2u] = -sy;
    pcb2[4u * 4u + 0u] = sun_r;   pcb2[4u * 4u + 1u] = sun_g;   pcb2[4u * 4u + 2u] = sun_b;
    pcb2[5u * 4u + 0u] = cloud_r; pcb2[5u * 4u + 1u] = cloud_g; pcb2[5u * 4u + 2u] = cloud_b;
    pcb2[7u * 4u + 0u] = 0.0f; pcb2[7u * 4u + 1u] = 0.0f; /* daytime stars off */
    pcb2[8u * 4u + 1u] = 0.0f; pcb2[8u * 4u + 2u] = 0.0f; /* Bruneton sun disc already rendered */
    pcb2[9u * 4u + 0u] = cloud_opacity;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_sky_dx.ps_cb2, 0, pcb2, sizeof(pcb2));
}

/* @derived Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset */
static uint32_t ark_sky_dxbc_encode(WGPUCommandEncoder enc) {
    if (!g_sky_dx.pipeline || !g_sky_dx.ps_bg || !g_sky_dx.vs_bg || !g_sky_dx.dome_vbo
        || !g_sky_dx.dome_ibo || !g_host.sky_clouds_ready || !g_host.gbuf_dir_view
        || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return 0u;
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
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_sky_dx.pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, g_sky_dx.ps_bg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_sky_dx.vs_bg, 0u, NULL);
    g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, g_sky_dx.dome_vbo, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderSetIndexBuffer(p, g_sky_dx.dome_ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
    g_api.wgpuRenderPassEncoderDrawIndexed(p, g_sky_dx.dome_idx_count, 1u, 0u, 0, 0u);
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
    return 1u;
}

#endif /* OPENARK_WGPU_SKY_DXBC_H */

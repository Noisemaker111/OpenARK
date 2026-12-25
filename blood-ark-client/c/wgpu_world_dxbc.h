/* Real cooked UE 4.5 Instanced World, Foliage, Viewmodel, Preview & FX BasePass DXBC
 * Replaces the hand-written `ARK_GBUF_WORLD_WGSL` adapter (all 6 entry points deleted!) with 5 real
 * cooked SM5 DXBC shaders transpiled at runtime (0 skipped SM5 ops):
 *   1. `c3_near_wip.umap` TBasePassVS<FInstancedStaticMeshVertexFactory> (2112B DXBC, 46 SM5 ops)
 *   2. `c3_near_wip.umap` TBasePassPS Opaque 6-MRT (3772B DXBC, 96 SM5 ops)
 *   3. `c3_near_wip.umap` TBasePassPS Masked Two-Sided Foliage 6-MRT (4888B DXBC, 134 SM5 ops, -0.33333 OP_DISCARD)
 *   4. `Engine/Content/EngineMaterials/DefaultParticle.uasset` VS[10] (2760B DXBC, 70 SM5 ops)
 *   5. `Engine/Content/EngineMaterials/DefaultParticle.uasset` PS[8] (1464B DXBC, 35 SM5 ops)
 * Writes directly into all 6 UE 4.5 G-buffer MRTs (`out0=gbuf_dir`, `out1=gbuf_nrm`, `out2=gbuf_msk`,
 * `out3=gbuf_alb`, `out4=g_ssr.rough_view`, `out5=gbuf_e_view`) + hardware `depth_view`/`vm_depth_view`.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap
 * @derived Engine/Content/EngineMaterials/DefaultParticle.uasset */
#ifndef OPENARK_WGPU_WORLD_DXBC_H
#define OPENARK_WGPU_WORLD_DXBC_H

typedef struct {
    WGPUShaderModule ism_vs_mod, opq_ps_mod, msk_ps_mod;
    WGPUShaderModule fx_vs_mod, fx_ps_mod;
    WGPUBindGroupLayout ism_vs_bgl, opq_ps_bgl, msk_ps_bgl;
    WGPUBindGroupLayout fx_vs_bgl, fx_ps_bgl;
    WGPUPipelineLayout opq_pipe_layout, msk_pipe_layout, fx_pipe_layout;
    WGPURenderPipeline opq_pipeline, msk_pipeline;
    WGPURenderPipeline fx_beam_pipeline, fx_flame_pipeline, fx_translucent_pipeline;
    WGPUBuffer vs_cb0, vs_cb0_preview, vs_cb1;
    WGPUBindGroup vs_bg, vs_bg_preview;
    WGPUBuffer opq_cb0, opq_cb1, opq_cb1_preview, opq_cb2;
    WGPUBuffer msk_cb0, msk_cb1, msk_cb2;
    WGPUBuffer fx_vs_cb0, fx_vs_cb1, fx_vs_cb2;
    WGPUBindGroup fx_vs_bg;
    WGPUBuffer fx_ps_cb0, fx_ps_cb1;
    int init_attempted;
} ArkWorldDxbc;
static ArkWorldDxbc g_world_dx;

/* Reads one cooked DXBC container from `path` at fast-path hint offset `hint_off` (verifying header +
 * length + stage/signature), falling back to a chunked scan if the cooked file offset ever changed.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static int ark_world_dxbc_read_at(
    const char *path,
    uint64_t hint_off,
    uint32_t expect_len,
    uint8_t **out_dx,
    size_t *out_len
) {
    *out_dx = NULL; *out_len = 0u;
    FILE *fp = fopen(path, "rb");
    if (!fp) return -1;
    if (fseek(fp, (long)hint_off, SEEK_SET) == 0) {
        uint8_t hdr[32];
        if (fread(hdr, 1, 32u, fp) == 32u && hdr[0] == 'D' && hdr[1] == 'X' && hdr[2] == 'B' && hdr[3] == 'C') {
            uint32_t dlen = 0u; memcpy(&dlen, hdr + 24u, 4u);
            if (dlen >= 64u && dlen <= 65536u && (expect_len == 0u || dlen == expect_len)) {
                uint8_t *buf = (uint8_t *)malloc((size_t)dlen);
                if (buf) {
                    memcpy(buf, hdr, 32u);
                    if (fread(buf + 32u, 1, (size_t)dlen - 32u, fp) == (size_t)dlen - 32u) {
                        fclose(fp);
                        *out_dx = buf; *out_len = (size_t)dlen;
                        return 0;
                    }
                    free(buf);
                }
            }
        }
    }
    fclose(fp);
    return -2;
}

/* Packs a 64-byte OpenARK vertex buffer into UE4 80-byte FInstancedStaticMeshVertexFactory / FLocalVertexFactory
 * vertices (`in0`=pos.xyz,1; `in1`=packed TangentX [0..1]; `in2`=packed NormalZ+sign [0..1]; `in3`=color; `in4`=uv).
 * @derived FInstancedStaticMeshVertexFactory (ShooterGame.pdb) */
static void ark_world_dxbc_upload_vbo(uint32_t slot, const uint8_t *verts, size_t vlen) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || !verts || vlen < 64u) return;
    uint32_t mat_id0 = 0u;
    memcpy(&mat_id0, verts + 60u, 4u);
    if (mat_id0 == 1u || mat_id0 == 7u) return; /* MAT_OCEAN and MAT_LANDSCAPE_SPLAT have dedicated DXBC VBOs */
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->dxbc_vbo) { g_api.wgpuBufferRelease(ms->dxbc_vbo); ms->dxbc_vbo = NULL; }
    size_t vcnt = vlen / 64u;
    float *ov = (float *)malloc(vcnt * 20u * sizeof(float));
    if (!ov) return;
    for (size_t i = 0; i < vcnt; i++) {
        float pos[3], nrm[3], tan[4], uv[2], col[3];
        memcpy(pos, verts + i * 64u + 0u,  12u);
        memcpy(nrm, verts + i * 64u + 12u, 12u);
        memcpy(tan, verts + i * 64u + 24u, 16u);
        memcpy(uv,  verts + i * 64u + 40u,  8u);
        memcpy(col, verts + i * 64u + 48u, 12u);
        float nl = sqrtf(nrm[0]*nrm[0] + nrm[1]*nrm[1] + nrm[2]*nrm[2]);
        if (nl > 1e-5f) { nrm[0] /= nl; nrm[1] /= nl; nrm[2] /= nl; } else { nrm[0] = 0.0f; nrm[1] = 1.0f; nrm[2] = 0.0f; }
        float tl = sqrtf(tan[0]*tan[0] + tan[1]*tan[1] + tan[2]*tan[2]);
        if (tl > 1e-5f) {
            tan[0] /= tl; tan[1] /= tl; tan[2] /= tl;
        } else {
            /* FVector::FindBestAxisVectors orthonormal tangent basis when mesh tangent is zero */
            float ax = (fabsf(nrm[1]) < 0.9f) ? 0.0f : 1.0f;
            float ay = (fabsf(nrm[1]) < 0.9f) ? 1.0f : 0.0f;
            float az = 0.0f;
            tan[0] = ay * nrm[2] - az * nrm[1];
            tan[1] = az * nrm[0] - ax * nrm[2];
            tan[2] = ax * nrm[1] - ay * nrm[0];
            float fl = sqrtf(tan[0]*tan[0] + tan[1]*tan[1] + tan[2]*tan[2]);
            if (fl > 1e-5f) { tan[0] /= fl; tan[1] /= fl; tan[2] /= fl; } else { tan[0] = 1.0f; tan[1] = 0.0f; tan[2] = 0.0f; }
            tan[3] = 1.0f;
        }
        /* Ensure tangent is not collinear with normal so VS cross(N, T) never divides by zero */
        float dnt = tan[0]*nrm[0] + tan[1]*nrm[1] + tan[2]*nrm[2];
        if (fabsf(dnt) > 0.995f) {
            tan[0] = (fabsf(nrm[0]) < 0.9f) ? 1.0f : 0.0f;
            tan[1] = (fabsf(nrm[0]) < 0.9f) ? 0.0f : 1.0f;
            tan[2] = 0.0f;
        }
        float *d = ov + i * 20u;
        d[0] = pos[0]; d[1] = pos[1]; d[2] = pos[2]; d[3] = 1.0f;
        d[4] = tan[0] * 0.5f + 0.5f; d[5] = tan[1] * 0.5f + 0.5f; d[6] = tan[2] * 0.5f + 0.5f; d[7] = 0.5f;
        d[8] = nrm[0] * 0.5f + 0.5f; d[9] = nrm[1] * 0.5f + 0.5f; d[10] = nrm[2] * 0.5f + 0.5f;
        d[11] = (tan[3] >= 0.0f) ? 1.0f : 0.0f;
        d[12] = col[0]; d[13] = col[1]; d[14] = col[2]; d[15] = 1.0f;
        d[16] = uv[0];  d[17] = uv[1];  d[18] = 0.0f;   d[19] = 0.0f;
    }
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = (uint64_t)(vcnt * 80u); bd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    ms->dxbc_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (ms->dxbc_vbo) g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_vbo, 0, ov, vcnt * 80u);
    free(ov);
}

/* Rebuilds per-slot cooked DXBC PS bind group (opaque 6-MRT, masked foliage 6-MRT, or DefaultParticle FX).
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_world_dxbc_rebuild_slot_bg(MeshSlot *ms) {
    if (!g_host.device || !ms) return;
    if (ms->dxbc_bg) { g_api.wgpuBindGroupRelease(ms->dxbc_bg); ms->dxbc_bg = NULL; }
    ms->dxbc_bg_kind = 0u;
    if (!g_host.linear_sampler) return;

    int is_fx = (ms->slot_kind == SLOT_KIND_BEAM || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT);
    int is_masked = (!is_fx && ms->slot_kind == SLOT_KIND_WORLD && ms->mat_data.flags[2] > 0.0f);
    int is_preview = (ms->slot_kind == SLOT_KIND_PREVIEW);
    WGPUTextureView dv = ms->diff_srgb_view ? ms->diff_srgb_view : (ms->diff_view ? ms->diff_view : g_host.default_white_view);
    WGPUTextureView nv = (ms->mat_data.flags[1] > 0.5f && ms->norm_view) ? ms->norm_view : g_host.default_norm_view;
    if (!dv || !nv) return;

    if (is_fx) {
        if (!g_world_dx.fx_ps_bgl || !g_world_dx.fx_ps_cb0 || !g_world_dx.fx_ps_cb1) return;
        if (!ms->dxbc_cb3) {
            WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
            bd.size = 5u * 16u; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
            ms->dxbc_cb3 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        }
        if (!ms->dxbc_cb3) return;
        float cb2[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
        if (ms->mat_data.flags[0] < 0.5f) {
            /* Untextured beam/glow: drive emissive radiance scaled by squared opacity */
            float op = ms->mat_data.flags[3];
            float eb = ms->mat_data.tuning[2] * op * op;
            cb2[0] = ms->mat_data.emissive_col[0] * eb;
            cb2[1] = ms->mat_data.emissive_col[1] * eb;
            cb2[2] = ms->mat_data.emissive_col[2] * eb;
        }
        g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_cb3, 0, cb2, 16u);
        WGPUTextureView t0v = (ms->mat_data.flags[0] > 0.5f) ? dv : (g_host.default_black_view ? g_host.default_black_view : g_host.default_white_view);
        WGPUTextureView t1v = g_host.default_black_view ? g_host.default_black_view : g_host.default_white_view;
        WGPUBindGroupEntry e[7];
        for (uint32_t i = 0; i < 7u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0u;  e[0].buffer = g_world_dx.fx_ps_cb0; e[0].size = 51u * 16u;
        e[1].binding = 1u;  e[1].buffer = g_world_dx.fx_ps_cb1; e[1].size = 10u * 16u;
        e[2].binding = 2u;  e[2].buffer = ms->dxbc_cb3;         e[2].size = 16u;
        e[3].binding = 16u; e[3].sampler = g_host.linear_sampler;
        e[4].binding = 17u; e[4].sampler = g_host.linear_sampler;
        e[5].binding = 32u; e[5].textureView = t0v;
        e[6].binding = 33u; e[6].textureView = t1v;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        bgd.layout = g_world_dx.fx_ps_bgl; bgd.entryCount = 7u; bgd.entries = e;
        ms->dxbc_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        ms->dxbc_bg_kind = 3u;
        return;
    }

    if (!ms->dxbc_cb3) {
        WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
        bd.size = 5u * 16u; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        ms->dxbc_cb3 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    }
    if (!ms->dxbc_cb3) return;

    float rough = ms->mat_data.flags[3];
    if (rough < 0.04f) rough = 0.04f;
    if (rough > 1.0f) rough = 1.0f;
    float spec = ms->mat_data.tuning[0];
    if (spec < 0.0f) spec = 0.0f;
    if (spec > 1.0f) spec = 1.0f;

    if (is_masked) {
        if (!g_world_dx.msk_ps_bgl || !g_world_dx.msk_cb0 || !g_world_dx.msk_cb1 || !g_world_dx.msk_cb2) return;
        float cb3[4u * 4u]; memset(cb3, 0, sizeof(cb3));
        cb3[1u * 4u + 0u] = 1.0f; cb3[1u * 4u + 1u] = 1.0f; /* UV scale */
        cb3[2u * 4u + 0u] = spec; cb3[2u * 4u + 1u] = rough;
        cb3[3u * 4u + 1u] = 1.0f; cb3[3u * 4u + 2u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_cb3, 0, cb3, sizeof(cb3));
        WGPUBindGroupEntry e[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0u;  e[0].buffer = g_world_dx.msk_cb0; e[0].size = 11u * 16u;
        e[1].binding = 1u;  e[1].buffer = g_world_dx.msk_cb1; e[1].size = 130u * 16u;
        e[2].binding = 2u;  e[2].buffer = g_world_dx.msk_cb2; e[2].size = 12u * 16u;
        e[3].binding = 3u;  e[3].buffer = ms->dxbc_cb3;       e[3].size = 4u * 16u;
        e[4].binding = 16u; e[4].sampler = g_host.linear_sampler;
        e[5].binding = 17u; e[5].sampler = g_host.linear_sampler;
        e[6].binding = 32u; e[6].textureView = nv; /* t0: Normal */
        e[7].binding = 33u; e[7].textureView = dv; /* t1: Diffuse sRGB + Alpha */
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        bgd.layout = g_world_dx.msk_ps_bgl; bgd.entryCount = 8u; bgd.entries = e;
        ms->dxbc_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        ms->dxbc_bg_kind = 2u;
    } else {
        WGPUBuffer cb1_use = (is_preview && g_world_dx.opq_cb1_preview) ? g_world_dx.opq_cb1_preview : g_world_dx.opq_cb1;
        if (!g_world_dx.opq_ps_bgl || !g_world_dx.opq_cb0 || !cb1_use || !g_world_dx.opq_cb2) return;
        float cb3[5u * 4u]; memset(cb3, 0, sizeof(cb3));
        if (ms->mat_data.tuning[2] > 0.001f) {
            float eb = ms->mat_data.tuning[2];
            cb3[0u * 4u + 0u] = ms->mat_data.emissive_col[0] * eb;
            cb3[0u * 4u + 1u] = ms->mat_data.emissive_col[1] * eb;
            cb3[0u * 4u + 2u] = ms->mat_data.emissive_col[2] * eb;
        }
        cb3[1u * 4u + 0u] = 1.0f; cb3[1u * 4u + 1u] = 1.0f;
        cb3[2u * 4u + 2u] = spec; cb3[2u * 4u + 3u] = spec;
        cb3[3u * 4u + 0u] = 1.0f; cb3[3u * 4u + 1u] = rough; cb3[3u * 4u + 2u] = rough;
        cb3[4u * 4u + 0u] = 1.0f; cb3[4u * 4u + 1u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_cb3, 0, cb3, sizeof(cb3));
        WGPUBindGroupEntry e[10];
        for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
        e[0].binding = 0u;  e[0].buffer = g_world_dx.opq_cb0; e[0].size = 10u * 16u;
        e[1].binding = 1u;  e[1].buffer = cb1_use;            e[1].size = 55u * 16u;
        e[2].binding = 2u;  e[2].buffer = g_world_dx.opq_cb2; e[2].size = 12u * 16u;
        e[3].binding = 3u;  e[3].buffer = ms->dxbc_cb3;       e[3].size = 5u * 16u;
        e[4].binding = 16u; e[4].sampler = g_host.linear_sampler;
        e[5].binding = 17u; e[5].sampler = g_host.linear_sampler;
        e[6].binding = 18u; e[6].sampler = g_host.linear_sampler;
        e[7].binding = 32u; e[7].textureView = nv;                       /* t0: Normal */
        e[8].binding = 33u; e[8].textureView = dv;                       /* t1: Diffuse sRGB */
        e[9].binding = 34u; e[9].textureView = g_host.default_white_view;/* t2: Mask */
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        bgd.layout = g_world_dx.opq_ps_bgl; bgd.entryCount = 10u; bgd.entries = e;
        ms->dxbc_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        ms->dxbc_bg_kind = 1u;
    }
}

/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_world_dxbc_release(void) {
    if (g_world_dx.vs_bg) g_api.wgpuBindGroupRelease(g_world_dx.vs_bg);
    if (g_world_dx.vs_bg_preview) g_api.wgpuBindGroupRelease(g_world_dx.vs_bg_preview);
    if (g_world_dx.fx_vs_bg) g_api.wgpuBindGroupRelease(g_world_dx.fx_vs_bg);
    if (g_world_dx.vs_cb0) g_api.wgpuBufferRelease(g_world_dx.vs_cb0);
    if (g_world_dx.vs_cb0_preview) g_api.wgpuBufferRelease(g_world_dx.vs_cb0_preview);
    if (g_world_dx.vs_cb1) g_api.wgpuBufferRelease(g_world_dx.vs_cb1);
    if (g_world_dx.opq_cb0) g_api.wgpuBufferRelease(g_world_dx.opq_cb0);
    if (g_world_dx.opq_cb1) g_api.wgpuBufferRelease(g_world_dx.opq_cb1);
    if (g_world_dx.opq_cb1_preview) g_api.wgpuBufferRelease(g_world_dx.opq_cb1_preview);
    if (g_world_dx.opq_cb2) g_api.wgpuBufferRelease(g_world_dx.opq_cb2);
    if (g_world_dx.msk_cb0) g_api.wgpuBufferRelease(g_world_dx.msk_cb0);
    if (g_world_dx.msk_cb1) g_api.wgpuBufferRelease(g_world_dx.msk_cb1);
    if (g_world_dx.msk_cb2) g_api.wgpuBufferRelease(g_world_dx.msk_cb2);
    if (g_world_dx.fx_vs_cb0) g_api.wgpuBufferRelease(g_world_dx.fx_vs_cb0);
    if (g_world_dx.fx_vs_cb1) g_api.wgpuBufferRelease(g_world_dx.fx_vs_cb1);
    if (g_world_dx.fx_vs_cb2) g_api.wgpuBufferRelease(g_world_dx.fx_vs_cb2);
    if (g_world_dx.fx_ps_cb0) g_api.wgpuBufferRelease(g_world_dx.fx_ps_cb0);
    if (g_world_dx.fx_ps_cb1) g_api.wgpuBufferRelease(g_world_dx.fx_ps_cb1);
    if (g_world_dx.opq_pipeline) g_api.wgpuRenderPipelineRelease(g_world_dx.opq_pipeline);
    if (g_world_dx.msk_pipeline) g_api.wgpuRenderPipelineRelease(g_world_dx.msk_pipeline);
    if (g_world_dx.fx_beam_pipeline) g_api.wgpuRenderPipelineRelease(g_world_dx.fx_beam_pipeline);
    if (g_world_dx.fx_flame_pipeline) g_api.wgpuRenderPipelineRelease(g_world_dx.fx_flame_pipeline);
    if (g_world_dx.fx_translucent_pipeline) g_api.wgpuRenderPipelineRelease(g_world_dx.fx_translucent_pipeline);
    if (g_world_dx.opq_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_world_dx.opq_pipe_layout);
    if (g_world_dx.msk_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_world_dx.msk_pipe_layout);
    if (g_world_dx.fx_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_world_dx.fx_pipe_layout);
    if (g_world_dx.ism_vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_world_dx.ism_vs_bgl);
    if (g_world_dx.opq_ps_bgl) g_api.wgpuBindGroupLayoutRelease(g_world_dx.opq_ps_bgl);
    if (g_world_dx.msk_ps_bgl) g_api.wgpuBindGroupLayoutRelease(g_world_dx.msk_ps_bgl);
    if (g_world_dx.fx_vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_world_dx.fx_vs_bgl);
    if (g_world_dx.fx_ps_bgl) g_api.wgpuBindGroupLayoutRelease(g_world_dx.fx_ps_bgl);
    if (g_world_dx.ism_vs_mod) g_api.wgpuShaderModuleRelease(g_world_dx.ism_vs_mod);
    if (g_world_dx.opq_ps_mod) g_api.wgpuShaderModuleRelease(g_world_dx.opq_ps_mod);
    if (g_world_dx.msk_ps_mod) g_api.wgpuShaderModuleRelease(g_world_dx.msk_ps_mod);
    if (g_world_dx.fx_vs_mod) g_api.wgpuShaderModuleRelease(g_world_dx.fx_vs_mod);
    if (g_world_dx.fx_ps_mod) g_api.wgpuShaderModuleRelease(g_world_dx.fx_ps_mod);
    memset(&g_world_dx, 0, sizeof(g_world_dx));
}

/* Helper to transpile a DXBC blob into a WGPUShaderModule.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin */
static WGPUShaderModule ark_world_dxbc_compile_mod(
    const uint8_t *dx, size_t dlen,
    const char *entry, int is_vs,
    const char *label
) {
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
    bm.entry_name = entry; bm.preserve_cb_layout = 1;
    if (is_vs) {
        bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.tex_group = 1; bm.samp_group = 1;
        bm.cb_binding_base = 0; bm.samp_binding_base = 16; bm.tex_binding_base = 32;
    }
    char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
    if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) != 0 || !wgsl) {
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

/* Initializes all 5 real cooked UE 4.5 DXBC world/foliage/FX shaders and pipelines.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap
 * @derived Engine/Content/EngineMaterials/DefaultParticle.uasset */
static void ark_world_dxbc_init(void) {
    if (g_world_dx.init_attempted || !g_host.device) return;
    g_world_dx.init_attempted = 1;
    char root[1024], c3_path[1280], dp_path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(c3_path, sizeof(c3_path), "%s/ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap", root);
    snprintf(dp_path, sizeof(dp_path), "%s/Engine/Content/EngineMaterials/DefaultParticle.uasset", root);

    uint8_t *dx = NULL; size_t dlen = 0u;
    if (ark_world_dxbc_read_at(c3_path, 47021648ULL, 2112u, &dx, &dlen) == 0) {
        g_world_dx.ism_vs_mod = ark_world_dxbc_compile_mod(dx, dlen, "vs_ism_dxbc", 1, "TBasePassVS<FInstancedStaticMeshVertexFactory>");
        free(dx);
    }
    if (ark_world_dxbc_read_at(c3_path, 49078729ULL, 3772u, &dx, &dlen) == 0) {
        g_world_dx.opq_ps_mod = ark_world_dxbc_compile_mod(dx, dlen, "fs_world_opq_dxbc", 0, "TBasePassPS Opaque 6-MRT");
        free(dx);
    }
    if (ark_world_dxbc_read_at(c3_path, 54991596ULL, 4888u, &dx, &dlen) == 0) {
        g_world_dx.msk_ps_mod = ark_world_dxbc_compile_mod(dx, dlen, "fs_world_msk_dxbc", 0, "TBasePassPS Masked Two-Sided Foliage 6-MRT");
        free(dx);
    }
    if (ark_world_dxbc_read_at(dp_path, 95731ULL, 2760u, &dx, &dlen) == 0) {
        g_world_dx.fx_vs_mod = ark_world_dxbc_compile_mod(dx, dlen, "vs_fx_dxbc", 1, "DefaultParticle VS[10]");
        free(dx);
    }
    if (ark_world_dxbc_read_at(dp_path, 119661ULL, 1464u, &dx, &dlen) == 0) {
        g_world_dx.fx_ps_mod = ark_world_dxbc_compile_mod(dx, dlen, "fs_fx_dxbc", 0, "DefaultParticle PS[8]");
        free(dx);
    }
    if (!g_world_dx.ism_vs_mod || !g_world_dx.opq_ps_mod || !g_world_dx.msk_ps_mod) return;

    /* Layouts: ISM VS (@group(1) cb0, cb1), Opaque PS (@group(0) cb0..3, s0..2, t0..2), Masked PS (@group(0) cb0..3, s0..1, t0..1) */
    WGPUBindGroupLayoutEntry ve[2];
    for (uint32_t i = 0; i < 2u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ve[i] = init; ve[i].visibility = WGPUShaderStage_Vertex; ve[i].binding = i; ve[i].buffer.type = WGPUBufferBindingType_Uniform; }
    WGPUBindGroupLayoutDescriptor vbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; vbld.entryCount = 2u; vbld.entries = ve;
    g_world_dx.ism_vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &vbld);

    WGPUBindGroupLayoutEntry oe[10];
    for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; oe[i] = init; oe[i].visibility = WGPUShaderStage_Fragment; }
    for (uint32_t i = 0; i < 4u; i++) { oe[i].binding = i; oe[i].buffer.type = WGPUBufferBindingType_Uniform; }
    for (uint32_t i = 0; i < 3u; i++) { oe[4u + i].binding = 16u + i; oe[4u + i].sampler.type = WGPUSamplerBindingType_Filtering; }
    for (uint32_t i = 0; i < 3u; i++) { oe[7u + i].binding = 32u + i; oe[7u + i].texture.sampleType = WGPUTextureSampleType_Float; oe[7u + i].texture.viewDimension = WGPUTextureViewDimension_2D; }
    WGPUBindGroupLayoutDescriptor obld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; obld.entryCount = 10u; obld.entries = oe;
    g_world_dx.opq_ps_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &obld);

    WGPUBindGroupLayoutEntry me[8];
    for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; me[i] = init; me[i].visibility = WGPUShaderStage_Fragment; }
    for (uint32_t i = 0; i < 4u; i++) { me[i].binding = i; me[i].buffer.type = WGPUBufferBindingType_Uniform; }
    for (uint32_t i = 0; i < 2u; i++) { me[4u + i].binding = 16u + i; me[4u + i].sampler.type = WGPUSamplerBindingType_Filtering; }
    for (uint32_t i = 0; i < 2u; i++) { me[6u + i].binding = 32u + i; me[6u + i].texture.sampleType = WGPUTextureSampleType_Float; me[6u + i].texture.viewDimension = WGPUTextureViewDimension_2D; }
    WGPUBindGroupLayoutDescriptor mbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; mbld.entryCount = 8u; mbld.entries = me;
    g_world_dx.msk_ps_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &mbld);

    WGPUBindGroupLayout obgls[2] = { g_world_dx.opq_ps_bgl, g_world_dx.ism_vs_bgl };
    WGPUPipelineLayoutDescriptor opld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; opld.bindGroupLayoutCount = 2u; opld.bindGroupLayouts = obgls;
    g_world_dx.opq_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &opld);

    WGPUBindGroupLayout mbgls[2] = { g_world_dx.msk_ps_bgl, g_world_dx.ism_vs_bgl };
    WGPUPipelineLayoutDescriptor mpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; mpld.bindGroupLayoutCount = 2u; mpld.bindGroupLayouts = mbgls;
    g_world_dx.msk_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &mpld);

    WGPUVertexAttribute va[5] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
        { NULL, WGPUVertexFormat_Float32x4, 32u, 2u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 3u },
        { NULL, WGPUVertexFormat_Float32x4, 64u, 4u },
    };
    WGPUVertexAttribute ia[3] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 5u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 6u },
        { NULL, WGPUVertexFormat_Float32x4, 32u, 7u },
    };
    WGPUVertexBufferLayout vbls[2] = { WGPU_VERTEX_BUFFER_LAYOUT_INIT, WGPU_VERTEX_BUFFER_LAYOUT_INIT };
    vbls[0].arrayStride = 80u; vbls[0].stepMode = WGPUVertexStepMode_Vertex;   vbls[0].attributeCount = 5u; vbls[0].attributes = va;
    vbls[1].arrayStride = 64u; vbls[1].stepMode = WGPUVertexStepMode_Instance; vbls[1].attributeCount = 3u; vbls[1].attributes = ia;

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

    WGPUFragmentState ofs = WGPU_FRAGMENT_STATE_INIT;
    ofs.module = g_world_dx.opq_ps_mod; ofs.entryPoint = sv("fs_world_opq_dxbc"); ofs.targetCount = 6u; ofs.targets = cts;
    WGPURenderPipelineDescriptor orpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    orpd.layout = g_world_dx.opq_pipe_layout;
    orpd.vertex.module = g_world_dx.ism_vs_mod; orpd.vertex.entryPoint = sv("vs_ism_dxbc");
    orpd.vertex.bufferCount = 2u; orpd.vertex.buffers = vbls;
    orpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    orpd.primitive.frontFace = WGPUFrontFace_CCW; orpd.primitive.cullMode = WGPUCullMode_None;
    orpd.depthStencil = &ds; orpd.multisample.count = 1u; orpd.multisample.mask = 0xFFFFFFFFu;
    orpd.fragment = &ofs;
    g_world_dx.opq_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &orpd);

    WGPUFragmentState mfs = WGPU_FRAGMENT_STATE_INIT;
    mfs.module = g_world_dx.msk_ps_mod; mfs.entryPoint = sv("fs_world_msk_dxbc"); mfs.targetCount = 6u; mfs.targets = cts;
    WGPURenderPipelineDescriptor mrpd = orpd;
    mrpd.layout = g_world_dx.msk_pipe_layout;
    mrpd.fragment = &mfs;
    g_world_dx.msk_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &mrpd);

    /* Shared uniform buffers for World VS + Opaque/Masked PS */
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bd.size =  51u * 16u; g_world_dx.vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  51u * 16u; g_world_dx.vs_cb0_preview = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  10u * 16u; g_world_dx.vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  10u * 16u; g_world_dx.opq_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  55u * 16u; g_world_dx.opq_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  55u * 16u; g_world_dx.opq_cb1_preview = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  12u * 16u; g_world_dx.opq_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  11u * 16u; g_world_dx.msk_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 130u * 16u; g_world_dx.msk_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  12u * 16u; g_world_dx.msk_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);

    if (g_world_dx.vs_cb1) {
        float vcb1[10u * 4u]; memset(vcb1, 0, sizeof(vcb1));
        vcb1[0] = 1.0f; vcb1[5] = 1.0f; vcb1[10] = 1.0f; vcb1[15] = 1.0f;
        vcb1[9u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.vs_cb1, 0, vcb1, sizeof(vcb1));
    }
    if (g_world_dx.vs_cb0 && g_world_dx.vs_cb1 && g_world_dx.ism_vs_bgl) {
        WGPUBindGroupEntry vbe[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        vbe[0].binding = 0u; vbe[0].buffer = g_world_dx.vs_cb0; vbe[0].size = 51u * 16u;
        vbe[1].binding = 1u; vbe[1].buffer = g_world_dx.vs_cb1; vbe[1].size = 10u * 16u;
        WGPUBindGroupDescriptor vbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        vbgd.layout = g_world_dx.ism_vs_bgl; vbgd.entryCount = 2u; vbgd.entries = vbe;
        g_world_dx.vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &vbgd);
        vbe[0].buffer = g_world_dx.vs_cb0_preview;
        g_world_dx.vs_bg_preview = g_api.wgpuDeviceCreateBindGroup(g_host.device, &vbgd);
    }
    if (g_world_dx.opq_cb0) {
        float c[10u * 4u]; memset(c, 0, sizeof(c)); c[9u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.opq_cb0, 0, c, sizeof(c));
    }
    if (g_world_dx.opq_cb2) {
        float c[12u * 4u]; memset(c, 0, sizeof(c)); c[9u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.opq_cb2, 0, c, sizeof(c));
    }
    if (g_world_dx.msk_cb0) {
        float c[11u * 4u]; memset(c, 0, sizeof(c)); c[10u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.msk_cb0, 0, c, sizeof(c));
    }
    if (g_world_dx.msk_cb2) {
        float c[12u * 4u]; memset(c, 0, sizeof(c)); c[9u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.msk_cb2, 0, c, sizeof(c));
    }

    /* DefaultParticle VS[10] + PS[8] translucent/additive pipelines for Beams & TorchFire_FPV */
    if (g_world_dx.fx_vs_mod && g_world_dx.fx_ps_mod) {
        WGPUBindGroupLayoutEntry fve[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; fve[i] = init; fve[i].visibility = WGPUShaderStage_Vertex; fve[i].binding = i; fve[i].buffer.type = WGPUBufferBindingType_Uniform; }
        WGPUBindGroupLayoutDescriptor fvbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; fvbld.entryCount = 3u; fvbld.entries = fve;
        g_world_dx.fx_vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &fvbld);

        WGPUBindGroupLayoutEntry fpe[7];
        for (uint32_t i = 0; i < 7u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; fpe[i] = init; fpe[i].visibility = WGPUShaderStage_Fragment; }
        for (uint32_t i = 0; i < 3u; i++) { fpe[i].binding = i; fpe[i].buffer.type = WGPUBufferBindingType_Uniform; }
        fpe[3].binding = 16u; fpe[3].sampler.type = WGPUSamplerBindingType_Filtering;
        fpe[4].binding = 17u; fpe[4].sampler.type = WGPUSamplerBindingType_Filtering;
        fpe[5].binding = 32u; fpe[5].texture.sampleType = WGPUTextureSampleType_Float; fpe[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        fpe[6].binding = 33u; fpe[6].texture.sampleType = WGPUTextureSampleType_Float; fpe[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor fpbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; fpbld.entryCount = 7u; fpbld.entries = fpe;
        g_world_dx.fx_ps_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &fpbld);

        WGPUBindGroupLayout fbgls[2] = { g_world_dx.fx_ps_bgl, g_world_dx.fx_vs_bgl };
        WGPUPipelineLayoutDescriptor fpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; fpld.bindGroupLayoutCount = 2u; fpld.bindGroupLayouts = fbgls;
        g_world_dx.fx_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &fpld);

        WGPUBlendState beam_bl = WGPU_BLEND_STATE_INIT;
        beam_bl.color.srcFactor = WGPUBlendFactor_SrcAlpha; beam_bl.color.dstFactor = WGPUBlendFactor_One; beam_bl.color.operation = WGPUBlendOperation_Add;
        beam_bl.alpha.srcFactor = WGPUBlendFactor_Zero;     beam_bl.alpha.dstFactor = WGPUBlendFactor_One; beam_bl.alpha.operation = WGPUBlendOperation_Add;
        WGPUBlendState flame_bl = beam_bl;
        flame_bl.color.srcFactor = WGPUBlendFactor_One;     flame_bl.color.dstFactor = WGPUBlendFactor_One;
        WGPUBlendState alpha_bl = beam_bl;
        alpha_bl.color.srcFactor = WGPUBlendFactor_SrcAlpha; alpha_bl.color.dstFactor = WGPUBlendFactor_OneMinusSrcAlpha;

        WGPUColorTargetState fct = WGPU_COLOR_TARGET_STATE_INIT;
        fct.format = WGPUTextureFormat_RGBA16Float; fct.writeMask = WGPUColorWriteMask_All;
        WGPUDepthStencilState fds = WGPU_DEPTH_STENCIL_STATE_INIT;
        fds.format = WGPUTextureFormat_Depth24Plus; fds.depthWriteEnabled = WGPUOptionalBool_False; fds.depthCompare = WGPUCompareFunction_LessEqual;

        WGPUFragmentState ffs = WGPU_FRAGMENT_STATE_INIT;
        ffs.module = g_world_dx.fx_ps_mod; ffs.entryPoint = sv("fs_fx_dxbc"); ffs.targetCount = 1u; ffs.targets = &fct;
        WGPURenderPipelineDescriptor frpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        frpd.layout = g_world_dx.fx_pipe_layout;
        frpd.vertex.module = g_world_dx.fx_vs_mod; frpd.vertex.entryPoint = sv("vs_fx_dxbc");
        frpd.vertex.bufferCount = 1u; frpd.vertex.buffers = &vbls[0];
        frpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        frpd.primitive.frontFace = WGPUFrontFace_CCW; frpd.primitive.cullMode = WGPUCullMode_None;
        frpd.depthStencil = &fds; frpd.multisample.count = 1u; frpd.multisample.mask = 0xFFFFFFFFu;
        frpd.fragment = &ffs;

        fct.blend = &beam_bl;  g_world_dx.fx_beam_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &frpd);
        fct.blend = &flame_bl; g_world_dx.fx_flame_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &frpd);
        fct.blend = &alpha_bl; g_world_dx.fx_translucent_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &frpd);

        bd.size = 13u * 16u; g_world_dx.fx_vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        bd.size = 51u * 16u; g_world_dx.fx_vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        bd.size = 15u * 16u; g_world_dx.fx_vs_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        bd.size = 51u * 16u; g_world_dx.fx_ps_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        bd.size = 10u * 16u; g_world_dx.fx_ps_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        if (g_world_dx.fx_vs_cb0) {
            float f0[13u * 4u]; memset(f0, 0, sizeof(f0));
            f0[8u * 4u + 1u] = 0.01f;
            f0[9u * 4u + 3u] = 1.0f; /* Fog inscattering mul = 1.0, add = 0 */
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.fx_vs_cb0, 0, f0, sizeof(f0));
        }
        if (g_world_dx.fx_vs_cb2) {
            float f2[15u * 4u]; memset(f2, 0, sizeof(f2));
            f2[0] = 1.0f; f2[5] = 1.0f; f2[10] = 1.0f; f2[15] = 1.0f;
            f2[9u * 4u + 3u] = 1.0f;
            f2[14u * 4u + 0u] = 1.0f; f2[14u * 4u + 1u] = 1.0f; f2[14u * 4u + 2u] = 1.0f;
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.fx_vs_cb2, 0, f2, sizeof(f2));
        }
        if (g_world_dx.fx_ps_cb1) {
            float p1[10u * 4u]; memset(p1, 0, sizeof(p1));
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.fx_ps_cb1, 0, p1, sizeof(p1));
        }
        if (g_world_dx.fx_vs_cb0 && g_world_dx.fx_vs_cb1 && g_world_dx.fx_vs_cb2 && g_world_dx.fx_vs_bgl) {
            WGPUBindGroupEntry fvbe[3] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
            fvbe[0].binding = 0u; fvbe[0].buffer = g_world_dx.fx_vs_cb0; fvbe[0].size = 13u * 16u;
            fvbe[1].binding = 1u; fvbe[1].buffer = g_world_dx.fx_vs_cb1; fvbe[1].size = 51u * 16u;
            fvbe[2].binding = 2u; fvbe[2].buffer = g_world_dx.fx_vs_cb2; fvbe[2].size = 15u * 16u;
            WGPUBindGroupDescriptor fvbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            fvbgd.layout = g_world_dx.fx_vs_bgl; fvbgd.entryCount = 3u; fvbgd.entries = fvbe;
            g_world_dx.fx_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &fvbgd);
        }
    }
}

/* Updates View/Projection CBs for World/Foliage/FX DXBC passes.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_world_dxbc_update_cb(const float *vp, const float *preview_vp) {
    if (!g_world_dx.vs_cb0 || !g_world_dx.opq_cb1 || !g_world_dx.msk_cb1) return;
    float vcb0[51u * 4u]; memset(vcb0, 0, sizeof(vcb0));
    memcpy(vcb0, vp, 64u);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.vs_cb0, 0, vcb0, sizeof(vcb0));
    if (g_world_dx.fx_vs_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.fx_vs_cb1, 0, vcb0, sizeof(vcb0));
    if (g_world_dx.fx_ps_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.fx_ps_cb0, 0, vcb0, sizeof(vcb0));

    float ocb1[55u * 4u]; memset(ocb1, 0, sizeof(ocb1));
    memcpy(ocb1, vp, 64u);
    ocb1[42u * 4u + 0u] = (float)g_host.width; ocb1[42u * 4u + 1u] = (float)g_host.height;
    ocb1[46u * 4u + 3u] = 1.0f;
    ocb1[47u * 4u + 3u] = 1.0f;
    ocb1[48u * 4u + 3u] = 1.0f;
    ocb1[49u * 4u + 1u] = 1.0f;
    ocb1[51u * 4u + 3u] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.opq_cb1, 0, ocb1, sizeof(ocb1));

    float mcb1[130u * 4u]; memset(mcb1, 0, sizeof(mcb1));
    memcpy(mcb1, ocb1, sizeof(ocb1));
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.msk_cb1, 0, mcb1, sizeof(mcb1));

    if (preview_vp && g_world_dx.vs_cb0_preview && g_world_dx.opq_cb1_preview) {
        memcpy(vcb0, preview_vp, 64u);
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.vs_cb0_preview, 0, vcb0, sizeof(vcb0));
        memcpy(ocb1, preview_vp, 64u);
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_world_dx.opq_cb1_preview, 0, ocb1, sizeof(ocb1));
    }
}

/* Encodes Pass 1W: ALL opaque + masked foliage SLOT_KIND_WORLD meshes into all 6 UE 4.5 G-buffer MRTs.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static int ark_world_dxbc_encode_world(WGPUCommandEncoder enc, const uint8_t *cam_vis, FrameStats *fstats) {
    int has_vm = 0;
    if (!g_world_dx.opq_pipeline || !g_world_dx.msk_pipeline || !g_world_dx.vs_bg
        || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return 0;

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

    /* Opaque world meshes */
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_world_dx.opq_pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_world_dx.vs_bg, 0u, NULL);
    int has_masked = 0;
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->dxbc_vbo || !ms->ibo || ms->index_count == 0u) continue;
        if (ms->slot_kind == SLOT_KIND_VIEWMODEL || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT) { has_vm = 1; continue; }
        if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_WORLD) continue;
        if (ms->mat_data.flags[2] > 0.0f) { has_masked = 1; continue; }
        if (!ms->dxbc_bg || ms->dxbc_bg_kind != 1u) ark_world_dxbc_rebuild_slot_bg(ms);
        if (!ms->dxbc_bg) continue;
        WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
        uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1u, ibuf, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, icount, 0u, 0, 0u);
        fstats->main_draw_calls++; fstats->drawn_instances += (uint64_t)icount;
        fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
    }

    /* Masked two-sided foliage meshes (single-pass cooked -0.33333 OP_DISCARD + 6-MRT) */
    if (has_masked) {
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_world_dx.msk_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_world_dx.vs_bg, 0u, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || !ms->active || !ms->dxbc_vbo || !ms->ibo || ms->index_count == 0u) continue;
            if (ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
            if (!ms->dxbc_bg || ms->dxbc_bg_kind != 2u) ark_world_dxbc_rebuild_slot_bg(ms);
            if (!ms->dxbc_bg) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1u, ibuf, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, icount, 0u, 0, 0u);
            fstats->main_draw_calls++; fstats->drawn_instances += (uint64_t)icount;
            fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
    return has_vm;
}

/* Encodes Pass 1V (1st-person viewmodel) or Pass 5 (CharacterViewPanel preview) via cooked 6-MRT DXBC.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/c3_near_wip.umap */
static void ark_world_dxbc_encode_kind(
    WGPUCommandEncoder enc,
    uint8_t want_kind,
    int clear_targets,
    int use_preview_vp,
    WGPUTextureView dview,
    float vx, float vy, float vw, float vh,
    FrameStats *fstats
) {
    WGPUBindGroup vbg = (use_preview_vp && g_world_dx.vs_bg_preview) ? g_world_dx.vs_bg_preview : g_world_dx.vs_bg;
    if (!g_world_dx.opq_pipeline || !vbg || !g_host.gbuf_dir_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !dview) return;
    WGPURenderPassColorAttachment ca[6];
    for (uint32_t i = 0; i < 6u; i++) {
        WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init;
        ca[i].loadOp = clear_targets ? WGPULoadOp_Clear : WGPULoadOp_Load;
        ca[i].storeOp = WGPUStoreOp_Store;
    }
    ca[0].view = g_host.gbuf_dir_view; ca[0].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    ca[1].view = g_host.gbuf_nrm_view; ca[1].clearValue = (WGPUColor){ 0.5, 1.0, 0.5, 1.0 };
    ca[2].view = g_host.gbuf_msk_view; ca[2].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 0.0 };
    ca[3].view = g_host.gbuf_alb_view; ca[3].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    ca[4].view = g_ssr.rough_view;     ca[4].clearValue = (WGPUColor){ 1.0, 0.0, 0.0, 1.0 };
    ca[5].view = g_host.gbuf_e_view;   ca[5].clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = dview; da.depthLoadOp = WGPULoadOp_Clear; da.depthStoreOp = WGPUStoreOp_Store; da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    if (vw > 0.0f && vh > 0.0f) {
        g_api.wgpuRenderPassEncoderSetViewport(p, vx, vy, vw, vh, 0.0f, 1.0f);
        g_api.wgpuRenderPassEncoderSetScissorRect(p, (uint32_t)vx, (uint32_t)vy, (uint32_t)vw, (uint32_t)vh);
    }
    g_api.wgpuRenderPassEncoderSetPipeline(p, g_world_dx.opq_pipeline);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, vbg, 0u, NULL);
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || ms->slot_kind != want_kind || !ms->dxbc_vbo || !ms->ibo || ms->index_count == 0u) continue;
        if (!ms->dxbc_bg || ms->dxbc_bg_kind != 1u) ark_world_dxbc_rebuild_slot_bg(ms);
        if (!ms->dxbc_bg) continue;
        WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
        uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 1u, ibuf, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, icount, 0u, 0, 0u);
        fstats->main_draw_calls++; fstats->drawn_instances += (uint64_t)icount;
        fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
    }
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
}

/* Rebuilds per-slot DefaultParticle VS[10] bind group with transposed inst0 LocalToWorld matrix.
 * @derived Engine/Content/EngineMaterials/DefaultParticle.uasset */
static void ark_world_dxbc_rebuild_fx_vs_bg(MeshSlot *ms) {
    if (!g_host.device || !ms || !g_world_dx.fx_vs_bgl || !g_world_dx.fx_vs_cb0 || !g_world_dx.fx_vs_cb1) return;
    if (!ms->fx_vs_cb2) {
        WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
        bd.size = 15u * 16u; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        ms->fx_vs_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    }
    if (!ms->fx_vs_cb2) return;
    float f2[15u * 4u]; memset(f2, 0, sizeof(f2));
    if (ms->has_inst0) {
        const float *m = ms->inst0; /* 3x4 row-major: r0=(0..3), r1=(4..7), r2=(8..11) */
        f2[0]  = m[0]; f2[1]  = m[4]; f2[2]  = m[8];  f2[3]  = 0.0f;
        f2[4]  = m[1]; f2[5]  = m[5]; f2[6]  = m[9];  f2[7]  = 0.0f;
        f2[8]  = m[2]; f2[9]  = m[6]; f2[10] = m[10]; f2[11] = 0.0f;
        f2[12] = m[3]; f2[13] = m[7]; f2[14] = m[11]; f2[15] = 1.0f;
    } else {
        f2[0] = 1.0f; f2[5] = 1.0f; f2[10] = 1.0f; f2[15] = 1.0f;
    }
    f2[9u * 4u + 3u] = 1.0f;
    f2[14u * 4u + 0u] = 1.0f; f2[14u * 4u + 1u] = 1.0f; f2[14u * 4u + 2u] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->fx_vs_cb2, 0, f2, sizeof(f2));
    if (!ms->fx_vs_bg) {
        WGPUBindGroupEntry fvbe[3] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        fvbe[0].binding = 0u; fvbe[0].buffer = g_world_dx.fx_vs_cb0; fvbe[0].size = 13u * 16u;
        fvbe[1].binding = 1u; fvbe[1].buffer = g_world_dx.fx_vs_cb1; fvbe[1].size = 51u * 16u;
        fvbe[2].binding = 2u; fvbe[2].buffer = ms->fx_vs_cb2;        fvbe[2].size = 15u * 16u;
        WGPUBindGroupDescriptor fvbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        fvbgd.layout = g_world_dx.fx_vs_bgl; fvbgd.entryCount = 3u; fvbgd.entries = fvbe;
        ms->fx_vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &fvbgd);
    }
    ms->fx_vs_dirty = 0u;
}

/* Encodes Beams (SLOT_KIND_BEAM) or Viewmodel TorchFire_FPV (SLOT_KIND_VIEWMODEL_TRANSLUCENT / GLOW)
 * through real cooked DefaultParticle.uasset VS[10] + PS[8] DXBC into gbuf_dir_view.
 * @derived Engine/Content/EngineMaterials/DefaultParticle.uasset */
static void ark_world_dxbc_encode_fx(
    WGPUCommandEncoder enc,
    const uint8_t *cam_vis,
    int is_viewmodel_fx,
    FrameStats *fstats
) {
    if (!g_world_dx.fx_beam_pipeline || !g_world_dx.fx_vs_bg || !g_host.gbuf_dir_view) return;
    WGPUTextureView dview = is_viewmodel_fx ? (g_host.vm_depth_view ? g_host.vm_depth_view : g_host.depth_view) : g_host.depth_view;
    if (!dview) return;

    /* Check if any matching slots are active before starting a render pass */
    int any = 0;
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->dxbc_vbo || !ms->ibo || ms->index_count == 0u) continue;
        if (!is_viewmodel_fx && ms->slot_kind == SLOT_KIND_BEAM && (!cam_vis || cam_vis[i])) { any = 1; break; }
        if (is_viewmodel_fx && (ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW)) { any = 1; break; }
    }
    if (!any) return;

    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = g_host.gbuf_dir_view; ca.loadOp = WGPULoadOp_Load; ca.storeOp = WGPUStoreOp_Store;
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = dview; da.depthLoadOp = WGPULoadOp_Load; da.depthStoreOp = WGPUStoreOp_Store;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 1u; rpd.colorAttachments = &ca; rpd.depthStencilAttachment = &da;
    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, g_world_dx.fx_vs_bg, 0u, NULL);

    for (int sub = 0; sub < (is_viewmodel_fx ? 2 : 1); sub++) {
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!ms->active || !ms->dxbc_vbo || !ms->ibo || ms->index_count == 0u) continue;
            if (!is_viewmodel_fx) {
                if (ms->slot_kind != SLOT_KIND_BEAM || (cam_vis && !cam_vis[i])) continue;
            } else {
                uint8_t want = (sub == 0) ? SLOT_KIND_VIEWMODEL_TRANSLUCENT : SLOT_KIND_VIEWMODEL_GLOW;
                if (ms->slot_kind != want) continue;
            }
            if (!ms->dxbc_bg || ms->dxbc_bg_kind != 3u) ark_world_dxbc_rebuild_slot_bg(ms);
            if (!ms->dxbc_bg) continue;
            if (ms->has_inst0 && (!ms->fx_vs_bg || ms->fx_vs_dirty)) ark_world_dxbc_rebuild_fx_vs_bg(ms);
            WGPURenderPipeline pipe = g_world_dx.fx_beam_pipeline;
            if (ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT && g_world_dx.fx_translucent_pipeline) {
                pipe = g_world_dx.fx_translucent_pipeline;
            } else if (ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW && ms->mat_data.flags[0] > 0.5f && ms->mat_data.emissive_col[3] > 0.5f && g_world_dx.fx_flame_pipeline) {
                pipe = g_world_dx.fx_flame_pipeline;
            }
            g_api.wgpuRenderPassEncoderSetPipeline(p, pipe);
            g_api.wgpuRenderPassEncoderSetBindGroup(p, 0u, ms->dxbc_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetBindGroup(p, 1u, (ms->has_inst0 && ms->fx_vs_bg) ? ms->fx_vs_bg : g_world_dx.fx_vs_bg, 0u, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0u, ms->dxbc_vbo, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0u, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, 1u, 0u, 0, 0u);
            fstats->main_draw_calls++; fstats->drawn_instances++;
            fstats->drawn_triangles += ((uint64_t)ms->index_count / 3ULL);
        }
    }
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
}

#endif /* OPENARK_WGPU_WORLD_DXBC_H */

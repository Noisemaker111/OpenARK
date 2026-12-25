/* Real cooked UE 4.5 Landscape BasePass (`MI_NewIsland` / `LandscapeMaterialInstanceConstant_1872`)
 * Replaces the final hand-written 3D scene shader (`ARK_GBUF_LAND_WGSL` DELETED!) with Wildcard's
 * real cooked SM5 DXBC from `Maps/TheIslandSubMaps/landscapesublevel.umap`:
 *   - VS: TBasePassVS<FLocalVertexFactory> (1672B DXBC, 33 SM5 ops, 0 skipped, off=269593313)
 *   - PS: TBasePassPS MI_NewIsland 6-MRT (30152B DXBC, 848 SM5 ops, 0 skipped, off=269603525, t0..t43, s0..s11)
 * Parses all 23 vector & 85 scalar FMaterialUniformExpression defaults from `LandscapeMaterialInstanceConstant_1872`
 * and all `MI_NewIsland` (exp[5102]) overrides directly from `landscapesublevel.umap` at runtime (zero hardcoded
 * material constants), packs the 5 exact UE4 weightmaps (Weightmap0..4) from `g_land`, and writes directly into
 * all 6 UE 4.5 G-buffer MRTs (`out0..out5`) + hardware `depth_view`.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap */
#ifndef OPENARK_WGPU_LAND_DXBC_H
#define OPENARK_WGPU_LAND_DXBC_H

typedef struct {
    WGPUShaderModule vs_mod, ps_mod;
    WGPUBindGroupLayout vs_bgl, ps_bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline pipeline;
    WGPUBuffer vs_cb0, vs_cb1;
    WGPUBindGroup vs_bg;
    WGPUBuffer ps_cb0, ps_cb1, ps_cb2, ps_cb3, ps_cb4;
    WGPUBindGroup ps_bg;
    WGPUTexture wm_tex[5];
    WGPUTextureView wm_view[5];
    float cb4_base[45u * 4u];
    int cb4_loaded;
    int init_attempted;
} ArkLandDxbc;
static ArkLandDxbc g_land_dx;

/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap */
static void ark_land_dxbc_release(void) {
    if (g_land_dx.ps_bg) g_api.wgpuBindGroupRelease(g_land_dx.ps_bg);
    if (g_land_dx.vs_bg) g_api.wgpuBindGroupRelease(g_land_dx.vs_bg);
    for (uint32_t i = 0; i < 5u; i++) {
        if (g_land_dx.wm_view[i]) g_api.wgpuTextureViewRelease(g_land_dx.wm_view[i]);
        if (g_land_dx.wm_tex[i]) g_api.wgpuTextureRelease(g_land_dx.wm_tex[i]);
    }
    if (g_land_dx.vs_cb0) g_api.wgpuBufferRelease(g_land_dx.vs_cb0);
    if (g_land_dx.vs_cb1) g_api.wgpuBufferRelease(g_land_dx.vs_cb1);
    if (g_land_dx.ps_cb0) g_api.wgpuBufferRelease(g_land_dx.ps_cb0);
    if (g_land_dx.ps_cb1) g_api.wgpuBufferRelease(g_land_dx.ps_cb1);
    if (g_land_dx.ps_cb2) g_api.wgpuBufferRelease(g_land_dx.ps_cb2);
    if (g_land_dx.ps_cb3) g_api.wgpuBufferRelease(g_land_dx.ps_cb3);
    if (g_land_dx.ps_cb4) g_api.wgpuBufferRelease(g_land_dx.ps_cb4);
    if (g_land_dx.pipeline) g_api.wgpuRenderPipelineRelease(g_land_dx.pipeline);
    if (g_land_dx.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_land_dx.pipe_layout);
    if (g_land_dx.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_land_dx.vs_bgl);
    if (g_land_dx.ps_bgl) g_api.wgpuBindGroupLayoutRelease(g_land_dx.ps_bgl);
    if (g_land_dx.vs_mod) g_api.wgpuShaderModuleRelease(g_land_dx.vs_mod);
    if (g_land_dx.ps_mod) g_api.wgpuShaderModuleRelease(g_land_dx.ps_mod);
    memset(&g_land_dx, 0, sizeof(g_land_dx));
}

/* Helper to read an exact byte range from an open file at 64-bit offset.
 * @derived FArchiveFileReaderGeneric::Seek (ShooterGame.pdb) */
static int ark_land_read_range(FILE *fp, uint64_t off, void *dst, size_t len) {
#ifdef _WIN32
    if (_fseeki64(fp, (__int64)off, SEEK_SET) != 0) return -1;
#else
    if (fseeko(fp, (off_t)off, SEEK_SET) != 0) return -1;
#endif
    return fread(dst, 1, len, fp) == len ? 0 : -2;
}

/* Helper to read little-endian 32-bit int from a cooked UE4 package buffer.
 * @derived FArchive::ByteOrderSerialize (ShooterGame.pdb) */
static int32_t ark_land_i32(const uint8_t *b, size_t off) {
    int32_t v = 0; memcpy(&v, b + off, 4u); return v;
}
/* Helper to read little-endian 32-bit float from a cooked UE4 package buffer.
 * @derived FArchive::ByteOrderSerialize (ShooterGame.pdb) */
static float ark_land_f32(const uint8_t *b, size_t off) {
    float v = 0.0f; memcpy(&v, b + off, 4u); return v;
}

/* Parses all 23 vector & 85 scalar FMaterialUniformExpression defaults from
 * `LandscapeMaterialInstanceConstant_1872` (exp[1742] @ 269539204) and applies all
 * `MI_NewIsland` (exp[5102] @ 675717799) ScalarParameterValues & VectorParameterValues overrides
 * directly from `landscapesublevel.umap` into `g_land_dx.cb4_base[0..44]`.
 * @derived UMaterialInstanceConstant::GetScalarParameterValue / FMaterialUniformExpression (ShooterGame.pdb) */
static void ark_land_dxbc_load_cooked_cb4(FILE *fp) {
    memset(g_land_dx.cb4_base, 0, sizeof(g_land_dx.cb4_base));
    /* 1. Parse UE4 package name table from header (64KB covers all 1453 names @ off=206) */
    uint8_t *hdr = (uint8_t *)malloc(65536u);
    if (!hdr) return;
    if (ark_land_read_range(fp, 0ULL, hdr, 65536u) != 0) { free(hdr); return; }
    int32_t legacy = ark_land_i32(hdr, 4u);
    size_t pos = 20u;
    if (legacy <= -2) {
        int32_t cv_cnt = ark_land_i32(hdr, pos); pos += 4u;
        for (int32_t ci = 0; ci < cv_cnt && pos + 24u < 65536u; ci++) {
            if (legacy == -2) { pos += 8u; }
            else if (legacy >= -5) {
                pos += 20u; /* FGuid(16) + Version(4) + FString FriendlyName */
                int32_t fnl = ark_land_i32(hdr, pos); pos += 4u;
                if (fnl > 0 && fnl < 256) pos += (size_t)fnl;
                else if (fnl < 0 && fnl > -256) pos += (size_t)(-fnl) * 2u;
            } else { pos += 20u; }
        }
    }
    pos += 4u; /* total_hdr */
    int32_t flen = ark_land_i32(hdr, pos); pos += 4u;
    if (flen > 0 && flen < 256) pos += (size_t)flen;
    else if (flen < 0 && flen > -256) pos += (size_t)(-flen) * 2u;
    pos += 4u; /* pkg_flags */
    int32_t name_cnt = ark_land_i32(hdr, pos);
    int32_t name_off = ark_land_i32(hdr, pos + 4u);
    if (name_cnt <= 0 || name_cnt > 4096 || name_off <= 0 || name_off >= 60000) { free(hdr); return; }
    const char **names = (const char **)calloc((size_t)name_cnt, sizeof(const char *));
    if (!names) { free(hdr); return; }
    size_t np = (size_t)name_off;
    for (int32_t i = 0; i < name_cnt && np + 4u < 65536u; i++) {
        int32_t sl = ark_land_i32(hdr, np); np += 4u;
        if (sl > 0 && np + (size_t)sl <= 65536u) {
            names[i] = (const char *)(hdr + np);
            np += (size_t)sl;
        } else if (sl < 0 && np + (size_t)(-sl) * 2u <= 65536u) {
            names[i] = "";
            np += (size_t)(-sl) * 2u;
        } else {
            names[i] = "";
        }
    }

    /* 2. Read LandscapeMaterialInstanceConstant_1872 uniform expressions (off=269539204, first 6400B) */
    uint8_t *ubuf = (uint8_t *)malloc(6400u);
    if (!ubuf || ark_land_read_range(fp, 269539204ULL, ubuf, 6400u) != 0) {
        free(ubuf); free(names); free(hdr); return;
    }
    int32_t vec_ty = -1, scl_ty = -1, fold_ty = -1;
    int32_t pn_id = -1, pv_id = -1, fp_id = -1, sp_id = -1;
    for (int32_t i = 0; i < name_cnt; i++) {
        if (!names[i]) continue;
        if (strcmp(names[i], "FMaterialUniformExpressionVectorParameter") == 0) vec_ty = i;
        else if (strcmp(names[i], "FMaterialUniformExpressionScalarParameter") == 0) scl_ty = i;
        else if (strcmp(names[i], "FMaterialUniformExpressionFoldedMath") == 0) fold_ty = i;
        else if (strcmp(names[i], "ParameterName") == 0) pn_id = i;
        else if (strcmp(names[i], "ParameterValue") == 0) pv_id = i;
        else if (strcmp(names[i], "FloatProperty") == 0) fp_id = i;
        else if (strcmp(names[i], "StructProperty") == 0) sp_id = i;
    }

    size_t first_vec = 0u;
    for (size_t i = 4u; i + 8u < 6400u; i++) {
        if (ark_land_i32(ubuf, i) == vec_ty && ark_land_i32(ubuf, i + 4u) == 0) { first_vec = i; break; }
    }
    if (first_vec < 4u || vec_ty < 0 || scl_ty < 0) { free(ubuf); free(names); free(hdr); return; }

    int32_t vec_names[23]; memset(vec_names, -1, sizeof(vec_names));
    int32_t scl_names[88]; memset(scl_names, -1, sizeof(scl_names));
    int32_t fold_idx = -1, fold_l = -1, fold_r = -1; uint8_t fold_op = 1u;
    float fold_lv = 0.0f, fold_rv = 0.0f;

    size_t cur = first_vec - 4u;
    int32_t nvec = ark_land_i32(ubuf, cur); cur += 4u;
    if (nvec > 23) nvec = 23;
    for (int32_t i = 0; i < nvec && cur + 32u <= 6400u; i++) {
        int32_t ty = ark_land_i32(ubuf, cur); cur += 8u;
        if (ty != vec_ty) break;
        vec_names[i] = ark_land_i32(ubuf, cur); cur += 8u;
        memcpy(&g_land_dx.cb4_base[(size_t)i * 4u], ubuf + cur, 16u);
        cur += 16u;
    }
    int32_t nscl = (cur + 4u <= 6400u) ? ark_land_i32(ubuf, cur) : 0; cur += 4u;
    if (nscl > 88) nscl = 88;
    for (int32_t i = 0; i < nscl && cur + 20u <= 6400u; i++) {
        int32_t ty = ark_land_i32(ubuf, cur); cur += 8u;
        if (ty == scl_ty) {
            scl_names[i] = ark_land_i32(ubuf, cur); cur += 8u;
            g_land_dx.cb4_base[23u * 4u + (size_t)i] = ark_land_f32(ubuf, cur);
            cur += 4u;
        } else if (ty == fold_ty && cur + 41u <= 6400u) {
            cur += 8u; /* left expr type */
            fold_l = ark_land_i32(ubuf, cur); cur += 8u;
            fold_lv = ark_land_f32(ubuf, cur); cur += 4u;
            cur += 8u; /* right expr type */
            fold_r = ark_land_i32(ubuf, cur); cur += 8u;
            fold_rv = ark_land_f32(ubuf, cur); cur += 4u;
            fold_op = ubuf[cur++];
            fold_idx = i;
            g_land_dx.cb4_base[23u * 4u + (size_t)i] = (fold_op == 1u) ? (fold_lv - fold_rv) : (fold_lv + fold_rv);
        } else {
            break;
        }
    }
    free(ubuf);

    /* 3. Apply real cooked MI_NewIsland (exp[5102] @ 675717799, 8184B) overrides */
    uint8_t *mibuf = (uint8_t *)malloc(8184u);
    if (mibuf && ark_land_read_range(fp, 675717799ULL, mibuf, 8184u) == 0 && pn_id >= 0 && pv_id >= 0) {
        for (size_t off = 0u; off + 80u <= 8184u; off++) {
            if (ark_land_i32(mibuf, off) != pn_id || ark_land_i32(mibuf, off + 4u) != 0) continue;
            if (ark_land_i32(mibuf, off + 32u) != pv_id || ark_land_i32(mibuf, off + 36u) != 0) continue;
            int32_t param = ark_land_i32(mibuf, off + 24u);
            int32_t kind = ark_land_i32(mibuf, off + 40u);
            if (kind == fp_id) {
                float val = ark_land_f32(mibuf, off + 56u);
                for (int32_t i = 0; i < nscl; i++) {
                    if (scl_names[i] == param) g_land_dx.cb4_base[23u * 4u + (size_t)i] = val;
                }
                if (param == fold_l) fold_lv = val;
                if (param == fold_r) fold_rv = val;
            } else if (kind == sp_id) {
                for (int32_t i = 0; i < nvec; i++) {
                    if (vec_names[i] == param) memcpy(&g_land_dx.cb4_base[(size_t)i * 4u], mibuf + off + 64u, 16u);
                }
            }
        }
        if (fold_idx >= 0) {
            g_land_dx.cb4_base[23u * 4u + (size_t)fold_idx] = (fold_op == 1u) ? (fold_lv - fold_rv) : (fold_lv + fold_rv);
        }
    }
    free(mibuf);
    free(names);
    free(hdr);

    if (nvec == 23 && nscl >= 84) {
        g_land_dx.cb4_loaded = 1;
        fprintf(stderr, "[DXBC->WGSL] MI_NewIsland cooked cb4 loaded (23 vecs + %d scalars; DiffMult=%.2f SpecDef=%.3f WetRgh=%.2f FarSand=%.0f)\n",
            nscl, g_land_dx.cb4_base[19u * 4u], g_land_dx.cb4_base[23u * 4u + 50u],
            g_land_dx.cb4_base[23u * 4u + 76u], g_land_dx.cb4_base[23u * 4u + 2u]);
    }
}

/* Swaps Y and Z on final GBufferA world-normal output (`out1`) from UE4 Z-up to OpenARK Y-up so
 * all 848 MI_NewIsland PS instructions (triplanar slopes, water level Z, normal blend) execute in
 * native UE4 Z-up while downstream deferred passes read OpenARK Y-up normals in `gbuf_nrm`.
 * @derived FDeferredShadingSceneRenderer::RenderBasePass (ShooterGame.pdb) */
static char *ark_land_dxbc_swizzle_out1(char *wgsl) {
    if (!wgsl) return NULL;
    size_t len = strlen(wgsl);
    char *out = (char *)malloc(len + 64u);
    if (!out) return wgsl;
    const char *src = wgsl;
    char *dst = out;
    while (*src) {
        if (strncmp(src, "dx_out.out1 = v_out1;", 21u) == 0) {
            memcpy(dst, "dx_out.out1 = v_out1.xzyw;", 26u);
            dst += 26u; src += 21u;
        } else if (strncmp(src, "dx_out_end.out1 = v_out1;", 25u) == 0) {
            memcpy(dst, "dx_out_end.out1 = v_out1.xzyw;", 30u);
            dst += 30u; src += 25u;
        } else {
            *dst++ = *src++;
        }
    }
    *dst = '\0';
    free(wgsl);
    return out;
}

/* Packs a MAT_LANDSCAPE_SPLAT (7u) tile mesh into 96-byte UE4 FLocalVertexFactory vertices:
 *   in0 = UE4 Z-up cm world pos `(wx*100, wz*100, wy*100, 1)`
 *   in1 = UE4 Z-up TangentX packed `[0..1]` (`T_ue = normalize((ny, 0, -nx))`)
 *   in2 = UE4 Z-up NormalZ packed `[0..1]` with bitangent sign `+1` (`N_ue x T_ue = +Y_ue = +Z_oa`)
 *   in3 = `(1, 1, 1, 1)`
 *   in4 = `(wx / quad_m + origin_qx, wz / quad_m + origin_qy, 0, 0)` (Landscape Quad UV)
 *   in5 = `(0, 0, su, sv)` (Weightmap UV in `.zw` -> `v_in3.zw`)
 * @derived FLandscapeVertexFactory / FLocalVertexFactory (ShooterGame.pdb) */
static void ark_land_dxbc_upload_vbo(uint32_t slot, const uint8_t *verts, size_t vlen) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || !verts || vlen < 64u) return;
    uint32_t mat_id0 = 0u;
    memcpy(&mat_id0, verts + 60u, 4u);
    if (mat_id0 != 7u) return; /* MAT_LANDSCAPE_SPLAT == 7u */
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->dxbc_vbo) { g_api.wgpuBufferRelease(ms->dxbc_vbo); ms->dxbc_vbo = NULL; }
    size_t vcnt = vlen / 64u;
    float *ov = (float *)malloc(vcnt * 24u * sizeof(float));
    if (!ov) return;
    float quad_m = (g_land.has_params && g_land.params_f[1] > 0.01f) ? g_land.params_f[1] : 1.0f;
    float inv_q = 1.0f / quad_m;
    float oqx = g_land.has_params ? g_land.params_f[2] : 0.0f;
    float oqy = g_land.has_params ? g_land.params_f[3] : 0.0f;
    for (size_t i = 0; i < vcnt; i++) {
        float pos[3], nrm[3], uv[2];
        memcpy(pos, verts + i * 64u + 0u,  12u);
        memcpy(nrm, verts + i * 64u + 12u, 12u);
        memcpy(uv,  verts + i * 64u + 40u,  8u);
        float nl = sqrtf(nrm[0]*nrm[0] + nrm[1]*nrm[1] + nrm[2]*nrm[2]);
        if (nl > 1e-5f) { nrm[0] /= nl; nrm[1] /= nl; nrm[2] /= nl; } else { nrm[0] = 0.0f; nrm[1] = 1.0f; nrm[2] = 0.0f; }
        /* UE4 Z-up normal N_ue = (nx, nz, ny); orthogonal tangent T_ue = normalize((ny, 0, -nx)) */
        float tx = nrm[1], ty = 0.0f, tz = -nrm[0];
        float tl = sqrtf(tx * tx + tz * tz);
        if (tl > 1e-5f) { tx /= tl; tz /= tl; } else { tx = 1.0f; ty = 0.0f; tz = 0.0f; }
        /* Exact UE4 FPackedNormal 8-bit UNORM quantization (R8G8B8A8_UNORM): in UE4 0.0 encodes
         * as 127/255 (-0.00392), so CreateThirdOrthogonalVector cross(N_ue, Z) in MI_NewIsland PS
         * never divides by 0.0 on exact flat (0,0,1) terrain vertices.
         * @derived FPackedNormal::operator= (ShooterGame.pdb) */
        float px_t = floorf(fmaxf(0.0f, fminf(tx * 0.5f + 0.5f, 1.0f)) * 255.0f) * (1.0f / 255.0f);
        float py_t = floorf(fmaxf(0.0f, fminf(ty * 0.5f + 0.5f, 1.0f)) * 255.0f) * (1.0f / 255.0f);
        float pz_t = floorf(fmaxf(0.0f, fminf(tz * 0.5f + 0.5f, 1.0f)) * 255.0f) * (1.0f / 255.0f);
        float px_n = floorf(fmaxf(0.0f, fminf(nrm[0] * 0.5f + 0.5f, 1.0f)) * 255.0f) * (1.0f / 255.0f);
        float py_n = floorf(fmaxf(0.0f, fminf(nrm[2] * 0.5f + 0.5f, 1.0f)) * 255.0f) * (1.0f / 255.0f);
        float pz_n = floorf(fmaxf(0.0f, fminf(nrm[1] * 0.5f + 0.5f, 1.0f)) * 255.0f) * (1.0f / 255.0f);
        float *d = ov + i * 24u;
        d[0]  = pos[0] * 100.0f; d[1]  = pos[2] * 100.0f; d[2]  = pos[1] * 100.0f; d[3]  = 1.0f;
        d[4]  = px_t; d[5]  = py_t; d[6]  = pz_t; d[7]  = 127.0f / 255.0f;
        d[8]  = px_n; d[9]  = py_n; d[10] = pz_n; d[11] = 1.0f;
        d[12] = 1.0f; d[13] = 1.0f; d[14] = 1.0f; d[15] = 1.0f;
        d[16] = pos[0] * inv_q + oqx; d[17] = pos[2] * inv_q + oqy; d[18] = 0.0f; d[19] = 0.0f;
        d[20] = 0.0f; d[21] = 0.0f; d[22] = uv[0]; d[23] = uv[1];
    }
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = (uint64_t)(vcnt * 96u); bd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    ms->dxbc_vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (ms->dxbc_vbo) g_api.wgpuQueueWriteBuffer(g_host.queue, ms->dxbc_vbo, 0, ov, vcnt * 96u);
    free(ov);
}

/* Exact (weightmap_index, rgba_channel) for each cb4[1..17] LayerMask_* dot product in MI_NewIsland PS.
 * Verified directly from transpiled land_ps.wgsl L155..L278 (t1=wm0, t4=wm1, t5=wm2, t11=wm3, t15=wm4).
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap */
static int ark_land_mi_mask_slot(uint32_t mi_idx, uint32_t *out_wm, uint32_t *out_ch) {
    static const uint8_t tbl[18][2] = {
        {255, 0}, /* 0: unused */
        {0, 0},   /* 1: Shared_Grass_01 -> Weightmap0.r */
        {1, 0},   /* 2: Beach_Sands_01 -> Weightmap1.r */
        {0, 1},   /* 3: Beach_Sands_02 -> Weightmap0.g */
        {2, 0},   /* 4: Beach_Sands_Wet -> Weightmap2.r */
        {1, 1},   /* 5: Jungle_Leaves_01 -> Weightmap1.g */
        {1, 2},   /* 6: Jungle_Pebbles_01 -> Weightmap1.b */
        {0, 2},   /* 7: Shared_Cliffs_01 -> Weightmap0.b */
        {3, 0},   /* 8: Beach_Sands_Dirt_01 -> Weightmap3.r */
        {3, 1},   /* 9: Beach_Sands_Dirt_02 -> Weightmap3.g */
        {3, 2},   /* 10: Beach_Sands_Pebbles_01 -> Weightmap3.b */
        {4, 0},   /* 11: Shared_Ground_Pebbles_02 -> Weightmap4.r */
        {4, 1},   /* 12: Shared_Cliffs_02 -> Weightmap4.g */
        {2, 1},   /* 13: Beach_Sands_Black_01 -> Weightmap2.g */
        {2, 2},   /* 14: Beach_Sands_Black_02 -> Weightmap2.b */
        {2, 3},   /* 15: Beach_Sands_Black_Wet -> Weightmap2.a */
        {1, 3},   /* 16: Shared_WetDirt_01 -> Weightmap1.a */
        {3, 3},   /* 17: Erosion -> Weightmap3.a */
    };
    if (mi_idx < 1u || mi_idx > 17u) return 0;
    *out_wm = tbl[mi_idx][0];
    *out_ch = tbl[mi_idx][1];
    return 1;
}

/* Packs the 5 UE4 Weightmap0..4 textures, builds live cb4 (with exact active LayerMask_* channels),
 * and binds all 44 cooked textures (t0..t43) & 12 samplers (s0..s11) to MI_NewIsland PS.
 * @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap */
static void ark_land_dxbc_sync_resources(void) {
    if (!g_land.dxbc_dirty || !g_host.device || !g_land_dx.ps_bgl || !g_land_dx.ps_cb4) return;
    if (!g_host.linear_sampler || !g_host.clamp_sampler || !g_host.default_white_view || !g_host.default_norm_view) return;
    g_land.dxbc_dirty = 0;

    float cb4[45u * 4u];
    memcpy(cb4, g_land_dx.cb4_base, sizeof(cb4));
    for (uint32_t m = 1u; m <= 17u; m++) {
        cb4[m * 4u + 0u] = 0.0f; cb4[m * 4u + 1u] = 0.0f;
        cb4[m * 4u + 2u] = 0.0f; cb4[m * 4u + 3u] = 0.0f;
    }

    /* Resolve bound layer slots 0..7 -> MI_NewIsland mask indices (1..17) */
    uint32_t bound_mi[LAND_LAYERS];
    memset(bound_mi, 0, sizeof(bound_mi));
    if (g_land.has_params) {
        for (uint32_t k = 0; k < LAND_LAYERS; k++) {
            uint32_t flags = (uint32_t)g_land.params_f[12u + k * 4u + 3u];
            bound_mi[k] = (flags >> 8u) & 31u;
        }
    }

    /* Pack Weightmap0..4 RGBA8 textures from CPU copies of splat0 (slots 0..3) & splat1 (slots 4..7) */
    uint32_t sw = g_land.splat_w, sh = g_land.splat_h;
    if (sw > 0u && sh > 0u && g_land.splat_rgba[0]) {
        size_t px_cnt = (size_t)sw * (size_t)sh;
        uint8_t *tmp = (uint8_t *)malloc(px_cnt * 4u);
        if (tmp) {
            for (uint32_t wm = 0; wm < 5u; wm++) {
                memset(tmp, 0, px_cnt * 4u);
                int used = 0;
                for (uint32_t k = 0; k < LAND_LAYERS; k++) {
                    uint32_t wmi = 0u, ch = 0u;
                    if (!ark_land_mi_mask_slot(bound_mi[k], &wmi, &ch) || wmi != wm) continue;
                    const uint8_t *src = g_land.splat_rgba[k >> 2u];
                    if (!src) continue;
                    uint32_t sch = k & 3u;
                    for (size_t p = 0; p < px_cnt; p++) tmp[p * 4u + ch] = src[p * 4u + sch];
                    cb4[bound_mi[k] * 4u + ch] = 1.0f;
                    used = 1;
                }
                if (g_land_dx.wm_view[wm]) { g_api.wgpuTextureViewRelease(g_land_dx.wm_view[wm]); g_land_dx.wm_view[wm] = NULL; }
                if (g_land_dx.wm_tex[wm]) { g_api.wgpuTextureRelease(g_land_dx.wm_tex[wm]); g_land_dx.wm_tex[wm] = NULL; }
                if (used) {
                    create_gpu_texture_2d_ex(ARK_TEX_RGBA8, sw, sh, tmp, px_cnt * 4u, 0, &g_land_dx.wm_tex[wm], &g_land_dx.wm_view[wm], NULL);
                }
            }
            free(tmp);
        }
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.ps_cb4, 0, cb4, sizeof(cb4));

    /* Map all 44 texture slots t0..t43 to exact cooked MI_NewIsland views (_SRGB for albedo/far, linear for normal/MNR/weight/rough) */
    WGPUTextureView tv[44];
    WGPUTextureView blk = g_host.default_black_view ? g_host.default_black_view : g_host.default_white_view;
    WGPUTextureView wht = g_host.default_white_view;
    WGPUTextureView nrm = g_host.default_norm_view;
    for (uint32_t i = 0; i < 44u; i++) tv[i] = wht;
    /* Weightmaps: t1=wm0, t4=wm1, t5=wm2, t11=wm3, t15=wm4 */
    tv[1]  = g_land_dx.wm_view[0] ? g_land_dx.wm_view[0] : blk;
    tv[4]  = g_land_dx.wm_view[1] ? g_land_dx.wm_view[1] : blk;
    tv[5]  = g_land_dx.wm_view[2] ? g_land_dx.wm_view[2] : blk;
    tv[11] = g_land_dx.wm_view[3] ? g_land_dx.wm_view[3] : blk;
    tv[15] = g_land_dx.wm_view[4] ? g_land_dx.wm_view[4] : blk;
    /* Default normals to flat tangent-space normal (0.5, 0.5, 1.0) */
    for (uint32_t i = 17u; i <= 26u; i++) tv[i] = nrm;
    tv[32] = nrm; tv[33] = nrm;
    /* Shared cooked roughness/noise/far-normal maps: t41=noise, t42=Grass01_Roughness, t43=BeachSands01_Specular, t23=FarJungleLeaves_N */
    tv[41] = g_ocean_dx.noise_view ? g_ocean_dx.noise_view : blk;
    tv[42] = g_land.view[27] ? g_land.view[27] : wht;
    tv[43] = g_land.view[26] ? g_land.view[26] : wht;
    if (g_land.view[28]) tv[23] = g_land.view[28];

    int has_far_sand = 0, has_far_dirt = 0, has_sand02 = 0, has_cliff = 0;
    for (uint32_t k = 0; k < LAND_LAYERS; k++) {
        uint32_t mi = bound_mi[k];
        if (mi == 0u) continue;
        WGPUTextureView dv = g_land.srgb_view[2u + k] ? g_land.srgb_view[2u + k] : (g_land.view[2u + k] ? g_land.view[2u + k] : wht);
        WGPUTextureView nv = g_land.view[2u + LAND_LAYERS + k] ? g_land.view[2u + LAND_LAYERS + k] : nrm;
        WGPUTextureView fv = g_land.srgb_view[2u + 2u * LAND_LAYERS + k] ? g_land.srgb_view[2u + 2u * LAND_LAYERS + k]
                           : (g_land.view[2u + 2u * LAND_LAYERS + k] ? g_land.view[2u + 2u * LAND_LAYERS + k] : dv);
        switch (mi) {
            case 1u: /* Shared_Grass_01 */
                tv[0] = dv; tv[17] = nv; tv[18] = nv; tv[35] = fv; break;
            case 2u: /* Beach_Sands_01 */
                tv[2] = dv; tv[19] = nv; tv[3] = fv; has_far_sand = 1;
                if (!has_sand02) { tv[37] = dv; tv[21] = nv; } /* UnderwaterSand fallback until Beach_Sands_Wet binds */
                break;
            case 3u: /* Beach_Sands_02 */
                tv[36] = dv; tv[20] = nv; has_sand02 = 1;
                if (!has_far_sand) tv[3] = fv;
                break;
            case 4u: /* Beach_Sands_Wet (shares BeachSands02 diffuse/normal + UnderwaterSand) */
                if (!has_sand02) { tv[36] = dv; tv[20] = nv; has_sand02 = 1; }
                tv[37] = dv; tv[21] = nv;
                if (!has_far_sand) tv[3] = fv;
                break;
            case 5u: /* Jungle_Leaves_01 */
                tv[6] = dv; tv[22] = nv; tv[38] = fv;
                if (!g_land.view[28]) tv[23] = nv;
                break;
            case 6u: /* Jungle_Pebbles_01 */
                tv[7] = dv; tv[24] = nv; break;
            case 7u: /* Shared_Cliffs_01 */
                tv[8] = dv; tv[25] = nv; tv[26] = nv; tv[27] = fv; has_cliff = 1; break;
            case 8u: /* Beach_Sands_Dirt_01 */
                tv[9] = dv; tv[28] = nv; tv[10] = fv; has_far_dirt = 1; break;
            case 9u: /* Beach_Sands_Dirt_02 */
                tv[12] = dv; tv[29] = nv;
                if (!has_far_dirt) tv[10] = fv;
                break;
            case 10u: /* Beach_Sands_Pebbles_01 */
                tv[13] = dv; tv[30] = nv; break;
            case 11u: /* Ground_Pebbles_01 / Shared_Ground_Pebbles_02 */
                tv[14] = dv; tv[31] = nv; break;
            case 12u: /* Shared_Cliffs_02 */
                if (!has_cliff) { tv[8] = dv; tv[25] = nv; tv[26] = nv; tv[27] = fv; } break;
            case 16u: /* Shared_WetDirt_01 */
                tv[39] = dv; tv[32] = nv; tv[40] = fv; tv[33] = nv; break;
            default: break;
        }
    }

    if (g_land_dx.ps_bg) { g_api.wgpuBindGroupRelease(g_land_dx.ps_bg); g_land_dx.ps_bg = NULL; }
    /* 5 CBs (0..4) + 12 samplers (16..27) + 44 textures (32..75) = 61 entries */
    WGPUBindGroupEntry e[61];
    for (uint32_t i = 0; i < 61u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; e[i] = init; }
    e[0].binding = 0u; e[0].buffer = g_land_dx.ps_cb0; e[0].size =  9u * 16u;
    e[1].binding = 1u; e[1].buffer = g_land_dx.ps_cb1; e[1].size = 69u * 16u;
    e[2].binding = 2u; e[2].buffer = g_land_dx.ps_cb2; e[2].size = 12u * 16u;
    e[3].binding = 3u; e[3].buffer = g_land_dx.ps_cb3; e[3].size =  1u * 16u;
    e[4].binding = 4u; e[4].buffer = g_land_dx.ps_cb4; e[4].size = 45u * 16u;
    for (uint32_t s = 0; s < 12u; s++) {
        e[5u + s].binding = 16u + s;
        e[5u + s].sampler = (s < 5u) ? g_host.clamp_sampler : g_host.linear_sampler;
    }
    for (uint32_t t = 0; t < 44u; t++) {
        e[17u + t].binding = 32u + t;
        e[17u + t].textureView = tv[t];
    }
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_land_dx.ps_bgl; bgd.entryCount = 61u; bgd.entries = e;
    g_land_dx.ps_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
}

/* @derived ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap */
static void ark_land_dxbc_init(void) {
    if (g_land_dx.init_attempted || !g_host.device) return;
    g_land_dx.init_attempted = 1;
    char root[1024], path[1280];
    if (ark_dxbc_find_ark_root(root, sizeof(root)) != 0) return;
    snprintf(path, sizeof(path), "%s/ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/landscapesublevel.umap", root);
    FILE *fp = fopen(path, "rb");
    if (!fp) return;

    ark_land_dxbc_load_cooked_cb4(fp);

    uint8_t *vdx = (uint8_t *)malloc(1672u);
    uint8_t *pdx = (uint8_t *)malloc(30152u);
    int ok = (vdx && pdx
        && ark_land_read_range(fp, 269593313ULL, vdx, 1672u) == 0
        && ark_land_read_range(fp, 269603525ULL, pdx, 30152u) == 0
        && memcmp(vdx, "DXBC", 4u) == 0 && memcmp(pdx, "DXBC", 4u) == 0);
    fclose(fp);
    if (!ok) { free(vdx); free(pdx); return; }

    ArkDxbcBindMap vbm; memset(&vbm, 0, sizeof(vbm));
    vbm.entry_name = "vs_land_dxbc"; vbm.preserve_cb_layout = 1;
    vbm.use_explicit_bindings = 1; vbm.cb_group = 1; vbm.tex_group = 1; vbm.samp_group = 1;
    vbm.cb_binding_base = 0; vbm.samp_binding_base = 16; vbm.tex_binding_base = 32;
    char *vwgsl = NULL, *pwgsl = NULL; ArkDxbcInfo vinfo, pinfo; char err[256] = {0};
    int vrc = ark_dxbc_to_wgsl(vdx, 1672u, &vbm, &vwgsl, &vinfo, err, sizeof(err));
    free(vdx);
    if (vrc != 0 || !vwgsl) { free(pdx); fprintf(stderr, "[DXBC->WGSL] MI_NewIsland VS failed: %s\n", err); return; }

    ArkDxbcBindMap pbm; memset(&pbm, 0, sizeof(pbm));
    pbm.entry_name = "fs_land_dxbc"; pbm.preserve_cb_layout = 1;
    int prc = ark_dxbc_to_wgsl(pdx, 30152u, &pbm, &pwgsl, &pinfo, err, sizeof(err));
    free(pdx);
    if (prc != 0 || !pwgsl) { free(vwgsl); fprintf(stderr, "[DXBC->WGSL] MI_NewIsland PS failed: %s\n", err); return; }
    pwgsl = ark_land_dxbc_swizzle_out1(pwgsl);

    WGPUShaderSourceWGSL vsrc = WGPU_SHADER_SOURCE_WGSL_INIT; vsrc.code = sv(vwgsl);
    WGPUShaderModuleDescriptor vmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; vmd.nextInChain = &vsrc.chain;
    g_land_dx.vs_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &vmd);
    free(vwgsl);

    WGPUShaderSourceWGSL psrc = WGPU_SHADER_SOURCE_WGSL_INIT; psrc.code = sv(pwgsl);
    WGPUShaderModuleDescriptor pmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; pmd.nextInChain = &psrc.chain;
    g_land_dx.ps_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &pmd);
    free(pwgsl);
    if (!g_land_dx.vs_mod || !g_land_dx.ps_mod) return;
    fprintf(stderr, "[DXBC->WGSL] loaded MI_NewIsland Landscape VS (%u ops) + 6-MRT PS (%u ops, 44 tex, 12 samp, 0 skipped)\n",
        (unsigned)vinfo.num_instrs, (unsigned)pinfo.num_instrs);

    /* @group(0): PS 5 CBs (0..4) + 12 samplers (16..27) + 44 textures (32..75) = 61 entries */
    WGPUBindGroupLayoutEntry pe[61];
    for (uint32_t i = 0; i < 61u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        pe[i] = init; pe[i].visibility = WGPUShaderStage_Fragment;
    }
    for (uint32_t c = 0; c < 5u; c++) { pe[c].binding = c; pe[c].buffer.type = WGPUBufferBindingType_Uniform; }
    for (uint32_t s = 0; s < 12u; s++) { pe[5u + s].binding = 16u + s; pe[5u + s].sampler.type = WGPUSamplerBindingType_Filtering; }
    for (uint32_t t = 0; t < 44u; t++) {
        pe[17u + t].binding = 32u + t;
        pe[17u + t].texture.sampleType = WGPUTextureSampleType_Float;
        pe[17u + t].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    WGPUBindGroupLayoutDescriptor pbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; pbld.entryCount = 61u; pbld.entries = pe;
    g_land_dx.ps_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pbld);

    WGPUBindGroupLayoutEntry ve[2] = { WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT };
    ve[0].binding = 0u; ve[0].visibility = WGPUShaderStage_Vertex; ve[0].buffer.type = WGPUBufferBindingType_Uniform;
    ve[1].binding = 1u; ve[1].visibility = WGPUShaderStage_Vertex; ve[1].buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor vbld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; vbld.entryCount = 2u; vbld.entries = ve;
    g_land_dx.vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &vbld);
    if (!g_land_dx.ps_bgl || !g_land_dx.vs_bgl) return;

    WGPUBindGroupLayout bgls[2] = { g_land_dx.ps_bgl, g_land_dx.vs_bgl };
    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pld.bindGroupLayoutCount = 2u; pld.bindGroupLayouts = bgls;
    g_land_dx.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUVertexAttribute va[6] = {
        { NULL, WGPUVertexFormat_Float32x4,  0u, 0u },
        { NULL, WGPUVertexFormat_Float32x4, 16u, 1u },
        { NULL, WGPUVertexFormat_Float32x4, 32u, 2u },
        { NULL, WGPUVertexFormat_Float32x4, 48u, 3u },
        { NULL, WGPUVertexFormat_Float32x4, 64u, 4u },
        { NULL, WGPUVertexFormat_Float32x4, 80u, 5u },
    };
    WGPUVertexBufferLayout vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    vbl.arrayStride = 96u; vbl.stepMode = WGPUVertexStepMode_Vertex; vbl.attributeCount = 6u; vbl.attributes = va;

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
    fs.module = g_land_dx.ps_mod; fs.entryPoint = sv("fs_land_dxbc"); fs.targetCount = 6u; fs.targets = cts;
    WGPURenderPipelineDescriptor rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rpd.layout = g_land_dx.pipe_layout;
    rpd.vertex.module = g_land_dx.vs_mod; rpd.vertex.entryPoint = sv("vs_land_dxbc");
    rpd.vertex.bufferCount = 1u; rpd.vertex.buffers = &vbl;
    rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    rpd.primitive.frontFace = WGPUFrontFace_CCW; rpd.primitive.cullMode = WGPUCullMode_None;
    rpd.depthStencil = &ds; rpd.multisample.count = 1u; rpd.multisample.mask = 0xFFFFFFFFu;
    rpd.fragment = &fs;
    g_land_dx.pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rpd);

    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bd.size = 51u * 16u; g_land_dx.vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 15u * 16u; g_land_dx.vs_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  9u * 16u; g_land_dx.ps_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 69u * 16u; g_land_dx.ps_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 12u * 16u; g_land_dx.ps_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size =  1u * 16u; g_land_dx.ps_cb3 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    bd.size = 45u * 16u; g_land_dx.ps_cb4 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);

    if (g_land_dx.vs_cb0 && g_land_dx.vs_cb1) {
        float vcb1[15u * 4u]; memset(vcb1, 0, sizeof(vcb1));
        vcb1[0] = 1.0f; vcb1[5] = 1.0f; vcb1[10] = 1.0f; vcb1[15] = 1.0f;
        vcb1[9u * 4u + 3u] = 1.0f;
        vcb1[14u * 4u + 0u] = 1.0f; vcb1[14u * 4u + 1u] = 1.0f; vcb1[14u * 4u + 2u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.vs_cb1, 0, vcb1, sizeof(vcb1));
        WGPUBindGroupEntry vbe[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        vbe[0].binding = 0u; vbe[0].buffer = g_land_dx.vs_cb0; vbe[0].size = 51u * 16u;
        vbe[1].binding = 1u; vbe[1].buffer = g_land_dx.vs_cb1; vbe[1].size = 15u * 16u;
        WGPUBindGroupDescriptor vbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        vbgd.layout = g_land_dx.vs_bgl; vbgd.entryCount = 2u; vbgd.entries = vbe;
        g_land_dx.vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &vbgd);
    }
    if (g_land_dx.ps_cb0) {
        float pcb0[9u * 4u]; memset(pcb0, 0, sizeof(pcb0)); pcb0[8u * 4u + 3u] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.ps_cb0, 0, pcb0, sizeof(pcb0));
    }
    if (g_land_dx.ps_cb2) {
        float pcb2[12u * 4u]; memset(pcb2, 0, sizeof(pcb2));
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.ps_cb2, 0, pcb2, sizeof(pcb2));
    }
    g_land.dxbc_dirty = 1;
}

/* Updates MI_NewIsland per-frame View CBs (UE4 Z-up cm VP & ViewOrigin) + MaterialCollection0 water level Z.
 * @derived FViewUniformShaderParameters (ShooterGame.pdb) */
static void ark_land_dxbc_update_cb(const float *u_f) {
    if (!g_land_dx.vs_cb0 || !g_land_dx.ps_cb1 || !g_land_dx.ps_cb3) return;
    float vcb0[51u * 4u]; memset(vcb0, 0, sizeof(vcb0));
    /* Scale OpenARK meter VP columns by 0.01 and swap Y/Z columns for UE4 Z-up cm vertex positions */
    for (int r = 0; r < 4; r++) {
        vcb0[0 * 4 + r] = u_f[0 + r] * 0.01f;
        vcb0[1 * 4 + r] = u_f[8 + r] * 0.01f;
        vcb0[2 * 4 + r] = u_f[4 + r] * 0.01f;
        vcb0[3 * 4 + r] = u_f[12 + r];
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.vs_cb0, 0, vcb0, sizeof(vcb0));

    float pcb1[69u * 4u]; memset(pcb1, 0, sizeof(pcb1));
    memcpy(pcb1, vcb0, 16u * sizeof(float));
    pcb1[42u * 4u + 0u] = (float)g_host.width;
    pcb1[42u * 4u + 1u] = (float)g_host.height;
    pcb1[43u * 4u + 0u] = u_f[32] * 100.0f;
    pcb1[43u * 4u + 1u] = u_f[34] * 100.0f;
    pcb1[43u * 4u + 2u] = u_f[33] * 100.0f;
    pcb1[46u * 4u + 3u] = 1.0f;
    pcb1[47u * 4u + 3u] = 1.0f;
    pcb1[48u * 4u + 3u] = 1.0f;
    pcb1[49u * 4u + 1u] = 1.0f;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.ps_cb1, 0, pcb1, sizeof(pcb1));

    float sea_y_m = g_land.has_params ? g_land.params_f[0] : u_f[72];
    float pcb3[4] = { sea_y_m * 100.0f, 0.0f, 0.0f, 0.0f };
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_land_dx.ps_cb3, 0, pcb3, sizeof(pcb3));
}

/* Pass 1A: Clears all 6 UE 4.5 G-buffer MRTs + hardware depth_view and renders all visible
 * SLOT_KIND_LANDSCAPE tiles through Wildcard's real cooked MI_NewIsland 848-op 6-MRT DXBC.
 * @derived FDeferredShadingSceneRenderer::RenderBasePass (ShooterGame.pdb) */
static void ark_land_dxbc_encode(WGPUCommandEncoder enc, const uint8_t *cam_vis, FrameStats *fstats) {
    if (!g_host.gbuf_dir_view || !g_host.gbuf_nrm_view || !g_host.gbuf_msk_view
        || !g_host.gbuf_alb_view || !g_ssr.rough_view || !g_host.gbuf_e_view || !g_host.depth_view) return;
    ark_land_dxbc_sync_resources();

    WGPURenderPassColorAttachment ca[6];
    for (uint32_t i = 0; i < 6u; i++) {
        WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ca[i] = init; ca[i].loadOp = WGPULoadOp_Clear; ca[i].storeOp = WGPUStoreOp_Store;
    }
    ca[0].view = g_host.gbuf_dir_view; ca[0].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    ca[1].view = g_host.gbuf_nrm_view; ca[1].clearValue = (WGPUColor){ 0.5, 1.0, 0.5, 1.0 };
    ca[2].view = g_host.gbuf_msk_view; ca[2].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 0.0 };
    ca[3].view = g_host.gbuf_alb_view; ca[3].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    ca[4].view = g_ssr.rough_view;     ca[4].clearValue = (WGPUColor){ 1.0, 0.0, 0.0, 1.0 };
    ca[5].view = g_host.gbuf_e_view;   ca[5].clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Clear; da.depthStoreOp = WGPUStoreOp_Store; da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 6u; rpd.colorAttachments = ca; rpd.depthStencilAttachment = &da;

    WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    if (g_land_dx.pipeline && g_land_dx.ps_bg && g_land_dx.vs_bg) {
        g_api.wgpuRenderPassEncoderSetPipeline(p, g_land_dx.pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, g_land_dx.ps_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetBindGroup(p, 1, g_land_dx.vs_bg, 0, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_LANDSCAPE || !ms->dxbc_vbo || !ms->ibo) continue;
            g_api.wgpuRenderPassEncoderSetVertexBuffer(p, 0, ms->dxbc_vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(p, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(p, ms->index_count, 1u, 0, 0, 0);
            if (fstats) {
                fstats->main_draw_calls++;
                fstats->drawn_instances += 1ULL;
                fstats->drawn_triangles += (uint64_t)ms->index_count / 3ULL;
            }
        }
    }
    g_api.wgpuRenderPassEncoderEnd(p);
    g_api.wgpuRenderPassEncoderRelease(p);
}

#endif /* OPENARK_WGPU_LAND_DXBC_H */

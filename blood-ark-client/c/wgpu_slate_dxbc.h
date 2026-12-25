/* Real cooked UE 4.5 Slate/UMG Vertex Shader (`FSlateElementVS`, 732B DXBC, 9 SM5 ops, 0 skipped).
 * Replaces both inline `slate_vs_adapter` (`vs_umg_ui`) and `vs_adapter` (`vs_umg_panel_bg`) in
 * `wgpu_shim.c` so all 4 `TSlateElementPS*` passes AND `PanelBackgroundAnimation` execute Wildcard's
 * real cooked UE 4.5 vertex & pixel DXBC on the GPU.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FSlateElementVS */
#ifndef OPENARK_WGPU_SLATE_DXBC_H
#define OPENARK_WGPU_SLATE_DXBC_H

typedef struct {
    WGPUShaderModule vs_mod;
    WGPUBindGroupLayout vs_bgl;
    WGPUBuffer vs_cb0;
    WGPUBindGroup vs_bg;
} ArkSlateDxbc;
static ArkSlateDxbc g_slate_dx;

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FSlateElementVS */
static void ark_slate_dxbc_release(void) {
    if (g_slate_dx.vs_bg) g_api.wgpuBindGroupRelease(g_slate_dx.vs_bg);
    if (g_slate_dx.vs_cb0) g_api.wgpuBufferRelease(g_slate_dx.vs_cb0);
    if (g_slate_dx.vs_bgl) g_api.wgpuBindGroupLayoutRelease(g_slate_dx.vs_bgl);
    if (g_slate_dx.vs_mod) g_api.wgpuShaderModuleRelease(g_slate_dx.vs_mod);
    memset(&g_slate_dx, 0, sizeof(g_slate_dx));
}

/* Loads & transpiles FSlateElementVS (732B DXBC, 9 SM5 ops) with Identity NDC ViewProjection cb0.
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FSlateElementVS */
static void ark_slate_dxbc_init(const char *gsc_path) {
    if (!g_host.device || !gsc_path || g_slate_dx.vs_mod) return;
    uint8_t *dx = NULL; size_t dlen = 0u;
    if (ark_dxbc_find_in_global_cache(gsc_path, "FSlateElementVS", &dx, &dlen) != 0 || !dx) return;
    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
    bm.entry_name = "vs_slate_dxbc"; bm.preserve_cb_layout = 1;
    bm.use_explicit_bindings = 1; bm.cb_group = 1; bm.cb_binding_base = 0;
    char *wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
    if (ark_dxbc_to_wgsl(dx, dlen, &bm, &wgsl, &info, err, sizeof(err)) == 0 && wgsl) {
        WGPUShaderSourceWGSL s = WGPU_SHADER_SOURCE_WGSL_INIT; s.code = sv(wgsl);
        WGPUShaderModuleDescriptor md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; md.nextInChain = &s.chain;
        g_slate_dx.vs_mod = g_api.wgpuDeviceCreateShaderModule(g_host.device, &md);
        free(wgsl);
        if (g_slate_dx.vs_mod) {
            fprintf(stderr, "[DXBC->WGSL] loaded FSlateElementVS (%zuB DXBC, %u SM5 ops)\n", dlen, (unsigned)info.num_instrs);
        }
    } else {
        fprintf(stderr, "[DXBC->WGSL] FSlateElementVS transpile failed: %s\n", err);
    }
    free(dx);
    if (!g_slate_dx.vs_mod) return;

    WGPUBindGroupLayoutEntry e = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    e.binding = 0u; e.visibility = WGPUShaderStage_Vertex; e.buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor bld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bld.entryCount = 1u; bld.entries = &e;
    g_slate_dx.vs_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bld);

    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = 64u; bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_slate_dx.vs_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (g_slate_dx.vs_bgl && g_slate_dx.vs_cb0) {
        float id4[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_slate_dx.vs_cb0, 0, id4, sizeof(id4));
        WGPUBindGroupEntry be = WGPU_BIND_GROUP_ENTRY_INIT;
        be.binding = 0u; be.buffer = g_slate_dx.vs_cb0; be.size = 64u;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        bgd.layout = g_slate_dx.vs_bgl; bgd.entryCount = 1u; bgd.entries = &be;
        g_slate_dx.vs_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    }
}

/* Packs OpenARK 48-byte UI vertices (pos_uv[4], color[4], params[4]) into UE4 FSlateElementVS 64-byte layout
 * (`in0`=TexCoords4 @0, `in1`=Pos2 @16, `in2`=MatUV2 @24, `in3`=ClipRect4 @32, `in4`=Color4 @48).
 * @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FSlateElementVS */
static uint8_t *ark_slate_dxbc_pack_verts(const uint8_t *verts, size_t vlen, uint32_t shader_kind, size_t *out_len) {
    size_t vcnt = vlen / 48u;
    *out_len = vcnt * 64u;
    if (vcnt == 0u) return NULL;
    float *dst = (float *)malloc(vcnt * 16u * sizeof(float));
    if (!dst) return NULL;
    for (size_t i = 0u; i < vcnt; i++) {
        float pu[4], col[4], par[4];
        memcpy(pu,  verts + i * 48u +  0u, 16u);
        memcpy(col, verts + i * 48u + 16u, 16u);
        memcpy(par, verts + i * 48u + 32u, 16u);
        int use_pzw = (shader_kind == 1u || par[0] > 2.5f) ? 1 : 0;
        float *d = dst + i * 16u;
        d[0] = pu[2]; d[1] = pu[3]; d[2] = use_pzw ? par[2] : 1.0f; d[3] = use_pzw ? par[3] : 1.0f;
        d[4] = pu[0]; d[5] = pu[1];
        d[6] = 0.0f;  d[7] = 0.0f;
        d[8] = 1.0f;  d[9] = 0.0f; d[10] = 0.0f; d[11] = 1.0f;
        d[12] = col[0]; d[13] = col[1]; d[14] = col[2]; d[15] = col[3];
    }
    return (uint8_t *)dst;
}

#endif /* OPENARK_WGPU_SLATE_DXBC_H */

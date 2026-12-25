/* Landscape cooked texture & splatmap storage filled by landscape_material.blood / slice_cache.blood
 * and consumed by Wildcard's real cooked MI_NewIsland 6-MRT DXBC pass (`wgpu_land_dxbc.h`).
 * @derived PrimalEarth/Environment/Landscape/MI_NewIsland (landscapesublevel.umap shader maps)
 * Included by wgpu_shim.c after create_gpu_texture_2d_srgb. */
#ifndef OPENARK_WGPU_LAND_H
#define OPENARK_WGPU_LAND_H

#define LAND_LAYERS 8u
#define LAND_TEXTURES (2u + 3u * LAND_LAYERS + 4u)
#define LAND_UNIFORM_BYTES ((12u + 6u * LAND_LAYERS) * 4u)

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
/* Texture slots: [0..1] weights, [2..9] diffuse, [10..17] normal/MNR, [18..25] far diffuse,
 * [26] BeachSands01_Specular, [27] Grass01_Roughness, [28] FarJungleLeaves_N, [29] spare. */
static struct {
    WGPUTexture tex[LAND_TEXTURES];
    WGPUTextureView view[LAND_TEXTURES];
    WGPUTextureView srgb_view[LAND_TEXTURES];
    uint8_t *splat_rgba[2];
    uint32_t splat_w;
    uint32_t splat_h;
    float params_f[60];
    int has_params;
    int dxbc_dirty;
} g_land;

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static void land_release(void) {
    for (uint32_t i = 0; i < LAND_TEXTURES; i++) {
        if (g_land.srgb_view[i]) g_api.wgpuTextureViewRelease(g_land.srgb_view[i]);
        if (g_land.view[i]) g_api.wgpuTextureViewRelease(g_land.view[i]);
        if (g_land.tex[i]) g_api.wgpuTextureRelease(g_land.tex[i]);
    }
    free(g_land.splat_rgba[0]);
    free(g_land.splat_rgba[1]);
    memset(&g_land, 0, sizeof(g_land));
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static int32_t land_set_texture(uint32_t slot, uint32_t fmt_code, uint32_t width, uint32_t height,
                                const uint8_t *pixels, size_t len, int want_srgb) {
    if (!g_host.device || slot >= LAND_TEXTURES) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    WGPUTextureView srgb_view = NULL;
    int32_t rc = create_gpu_texture_2d_ex(fmt_code, width, height, pixels, len, 1, &tex, &view, want_srgb ? &srgb_view : NULL);
    if (rc != 0) return rc;
    if (g_land.srgb_view[slot]) g_api.wgpuTextureViewRelease(g_land.srgb_view[slot]);
    if (g_land.view[slot]) g_api.wgpuTextureViewRelease(g_land.view[slot]);
    if (g_land.tex[slot]) g_api.wgpuTextureRelease(g_land.tex[slot]);
    g_land.tex[slot] = tex;
    g_land.view[slot] = view;
    g_land.srgb_view[slot] = srgb_view;
    g_land.dxbc_dirty = 1;
    return 0;
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
/* which: 0 = layer slots 0-3, 1 = layer slots 4-7. Kept on CPU to pack exact UE4 Weightmap0..4. */
int32_t ark_wgpu_set_landscape_splatmap(uint32_t which, uint32_t width, uint32_t height,
                                        const uint8_t *rgba, size_t len) {
    if (which > 1u || !rgba || width == 0u || height == 0u) return -1;
    size_t need = (size_t)width * (size_t)height * 4u;
    if (len < need) return -1;
    uint8_t *copy = (uint8_t *)malloc(need);
    if (!copy) return -2;
    memcpy(copy, rgba, need);
    free(g_land.splat_rgba[which]);
    g_land.splat_rgba[which] = copy;
    g_land.splat_w = width;
    g_land.splat_h = height;
    g_land.dxbc_dirty = 1;
    return land_set_texture(which, ARK_TEX_RGBA8, width, height, rgba, len, 0);
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
/* kind: 0 = diffuse (sRGB), 1 = normal/MNR (linear), 2 = far diffuse (sRGB),
 * 3 = shared maps (0=BeachSands01_Specular, 1=Grass01_Roughness, 2=FarJungleLeaves_N). */
int32_t ark_wgpu_set_landscape_layer(uint32_t layer, uint32_t kind, uint32_t fmt_code, uint32_t width,
                                     uint32_t height, const uint8_t *pixels, size_t len) {
    if (kind == 3u) {
        if (layer >= 4u) return -1;
        return land_set_texture(2u + 3u * LAND_LAYERS + layer, fmt_code, width, height, pixels, len, 0);
    }
    if (layer >= LAND_LAYERS || kind > 2u) return -1;
    int want_srgb = (kind == 0u || kind == 2u) ? 1 : 0;
    return land_set_texture(2u + kind * LAND_LAYERS + layer, fmt_code, width, height, pixels, len, want_srgb);
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
int32_t ark_wgpu_set_landscape_params(const uint8_t *uniform, size_t len) {
    if (!g_host.device || !uniform || len != LAND_UNIFORM_BYTES) return -1;
    memcpy(g_land.params_f, uniform, LAND_UNIFORM_BYTES);
    g_land.has_params = 1;
    g_land.dxbc_dirty = 1;
    return 0;
}

#endif /* OPENARK_WGPU_LAND_H */

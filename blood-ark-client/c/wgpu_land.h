/* Landscape @group(1): 2 weight textures, 8 layers of cooked diffuse / normal / far diffuse,
 * 2 samplers and one uniform block filled by landscape_material.blood.
 * @derived PrimalEarth/Environment/Landscape/MI_NewIsland (landscapesublevel.umap shader maps)
 * Included by wgpu_shim.c after create_gpu_texture_2d. */
#ifndef OPENARK_WGPU_LAND_H
#define OPENARK_WGPU_LAND_H

#define LAND_LAYERS 8u
#define LAND_TEXTURES (2u + 3u * LAND_LAYERS + 2u)
#define LAND_ENTRIES (LAND_TEXTURES + 3u)
#define LAND_UNIFORM_BYTES ((12u + 6u * LAND_LAYERS) * 4u)

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
/* Texture slots: [0..1] weights, then diffuse, normal and far blocks of LAND_LAYERS each. */
static struct {
    WGPUTexture tex[LAND_TEXTURES];
    WGPUTextureView view[LAND_TEXTURES];
    WGPUBuffer uni_buf;
} g_land;

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static int32_t rebuild_landscape_bg(void) {
    if (!g_host.device || !g_host.land_bgl || !g_land.uni_buf) return -1;
    if (g_host.land_bg) {
        g_api.wgpuBindGroupRelease(g_host.land_bg);
        g_host.land_bg = NULL;
    }
    WGPUBindGroupEntry e[LAND_ENTRIES];
    for (uint32_t i = 0; i < LAND_ENTRIES; i++) {
        WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT;
        e[i] = init;
        e[i].binding = i;
    }
    for (uint32_t i = 0; i < LAND_TEXTURES; i++) {
        int is_norm = i >= 2u + LAND_LAYERS && i < 2u + 2u * LAND_LAYERS;
        WGPUTextureView fallback = is_norm ? g_host.default_norm_view
                                 : (i == 1u ? g_host.default_black_view : g_host.default_white_view);
        e[i].textureView = g_land.view[i] ? g_land.view[i] : fallback;
    }
    e[LAND_TEXTURES].sampler = g_host.linear_sampler;
    e[LAND_TEXTURES + 1u].sampler = g_host.clamp_sampler;
    e[LAND_TEXTURES + 2u].buffer = g_land.uni_buf;
    e[LAND_TEXTURES + 2u].size = LAND_UNIFORM_BYTES;

    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.land_bgl;
    bgd.entryCount = LAND_ENTRIES;
    bgd.entries = e;
    g_host.land_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    return g_host.land_bg ? 0 : -2;
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static void land_create_bgl(void) {
    WGPUBindGroupLayoutEntry entries[LAND_ENTRIES];
    for (uint32_t i = 0; i < LAND_ENTRIES; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        entries[i] = init;
        entries[i].binding = i;
        entries[i].visibility = WGPUShaderStage_Fragment;
    }
    for (uint32_t i = 0; i < LAND_TEXTURES; i++) {
        entries[i].texture.sampleType = WGPUTextureSampleType_Float;
        entries[i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    entries[LAND_TEXTURES].sampler.type = WGPUSamplerBindingType_Filtering;
    entries[LAND_TEXTURES + 1u].sampler.type = WGPUSamplerBindingType_Filtering;
    entries[LAND_TEXTURES + 2u].buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bgld.entryCount = LAND_ENTRIES;
    bgld.entries = entries;
    g_host.land_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bgld);
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static int32_t land_init(void) {
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = LAND_UNIFORM_BYTES;
    bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_land.uni_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (!g_land.uni_buf) return -16;
    return rebuild_landscape_bg() != 0 ? -17 : 0;
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static void land_release(void) {
    if (g_host.land_bg) g_api.wgpuBindGroupRelease(g_host.land_bg);
    if (g_land.uni_buf) g_api.wgpuBufferRelease(g_land.uni_buf);
    for (uint32_t i = 0; i < LAND_TEXTURES; i++) {
        if (g_land.view[i]) g_api.wgpuTextureViewRelease(g_land.view[i]);
        if (g_land.tex[i]) g_api.wgpuTextureRelease(g_land.tex[i]);
    }
    memset(&g_land, 0, sizeof(g_land));
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
static int32_t land_set_texture(uint32_t slot, uint32_t fmt_code, uint32_t width, uint32_t height,
                                const uint8_t *pixels, size_t len) {
    if (!g_host.device) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d_ex(fmt_code, width, height, pixels, len, 1, &tex, &view, NULL);
    if (rc != 0) return rc;
    if (g_land.view[slot]) g_api.wgpuTextureViewRelease(g_land.view[slot]);
    if (g_land.tex[slot]) g_api.wgpuTextureRelease(g_land.tex[slot]);
    g_land.tex[slot] = tex;
    g_land.view[slot] = view;
    return rebuild_landscape_bg();
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
/* which: 0 = layer slots 0-3, 1 = layer slots 4-7. */
int32_t ark_wgpu_set_landscape_splatmap(uint32_t which, uint32_t width, uint32_t height,
                                        const uint8_t *rgba, size_t len) {
    if (which > 1u) return -1;
    return land_set_texture(which, ARK_TEX_RGBA8, width, height, rgba, len);
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
/* kind: 0 = diffuse, 1 = normal, 2 = far diffuse, 3 = shared roughness map (0=BeachSands01_Specular, 1=Grass01_Roughness). */
int32_t ark_wgpu_set_landscape_layer(uint32_t layer, uint32_t kind, uint32_t fmt_code, uint32_t width,
                                     uint32_t height, const uint8_t *pixels, size_t len) {
    if (kind == 3u) {
        if (layer >= 2u) return -1;
        return land_set_texture(2u + 3u * LAND_LAYERS + layer, fmt_code, width, height, pixels, len);
    }
    if (layer >= LAND_LAYERS || kind > 2u) return -1;
    return land_set_texture(2u + kind * LAND_LAYERS + layer, fmt_code, width, height, pixels, len);
}

/* @derived maps/theislandsubmaps/landscapesublevel.umap */
int32_t ark_wgpu_set_landscape_params(const uint8_t *uniform, size_t len) {
    if (!g_host.device || !g_land.uni_buf || len != LAND_UNIFORM_BYTES) return -1;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_land.uni_buf, 0, uniform, len);
    return 0;
}

#endif /* OPENARK_WGPU_LAND_H */

/* GPU 2D texture creation with automatic RGBA8 mipmap generation and full cooked
 * UE 4.5 BC1/BC3/BC5 hardware mipmap-chain upload (`FTexturePlatformData::Mips`).
 * Extracted from wgpu_shim.c to keep wgpu_shim.c modular and lean.
 * @derived FTexture2DResource::InitRHI (ShooterGame.pdb)
 * Included by wgpu_shim.c after rebuild_slot_mat_bg. */
#ifndef OPENARK_WGPU_TEX_H
#define OPENARK_WGPU_TEX_H

#define ARK_TEX_BC3_OPAQUE 5u

/* Computes exact byte size of one mip level for BC1/BC3/BC5 block-compressed textures.
 * @derived FTexture2DResource::InitRHI (ShooterGame.pdb) */
static size_t ark_bc_mip_bytes(uint32_t fmt_code, uint32_t mw, uint32_t mh, uint32_t *out_bpr, uint32_t *out_rows) {
    uint32_t blk_bytes = (fmt_code == ARK_TEX_BC1) ? 8u : 16u;
    uint32_t bw = (mw + 3u) / 4u;
    uint32_t bh = (mh + 3u) / 4u;
    if (bw < 1u) bw = 1u;
    if (bh < 1u) bh = 1u;
    if (out_bpr) *out_bpr = bw * blk_bytes;
    if (out_rows) *out_rows = bh;
    return (size_t)bw * (size_t)bh * (size_t)blk_bytes;
}

/* Uploads a 2D texture to WebGPU. For BC1/BC3/BC5, detects contiguous cooked UE 4.5 mip chains
 * packed by `decode_texture2d_raw_at` (mip 0 followed by mip 1..N down to 4x4) and uploads every
 * cooked mip level directly to hardware so 2048px landscape/prop textures render alias-free.
 * `allow_bc3_mips` (or `ARK_TEX_BC3_OPAQUE`) enables full BC3 mip chains for opaque DXT5 textures
 * (all 11 LB_HeightBlend landscape diffuse layers whose alpha stores height, plus opaque props)
 * while keeping alpha-masked foliage on mip 0 so DXT5 box-filtering never erodes cutout alpha.
 * @derived FTexture2DResource::InitRHI (ShooterGame.pdb) */
static int32_t create_gpu_texture_2d_ex(
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len,
    int allow_bc3_mips,
    WGPUTexture *out_tex,
    WGPUTextureView *out_view,
    WGPUTextureView *out_srgb_view
) {
    if (out_srgb_view) *out_srgb_view = NULL;
    if (!g_host.device || !pixels || width == 0 || height == 0) return -1;
    WGPUTextureFormat wfmt = WGPUTextureFormat_RGBA8Unorm;
    WGPUTextureFormat srgb_fmt = WGPUTextureFormat_Undefined;
    uint32_t bpr = 0;
    uint32_t rows = height;
    size_t expected = 0;
    int is_bc = 0;

    if (fmt_code == ARK_TEX_RGBA8) {
        wfmt = WGPUTextureFormat_RGBA8Unorm;
        srgb_fmt = WGPUTextureFormat_RGBA8UnormSrgb;
        bpr = width * 4u;
        rows = height;
        expected = (size_t)bpr * (size_t)rows;
    } else if (fmt_code == ARK_TEX_RGBA8_SRGB) {
        wfmt = WGPUTextureFormat_RGBA8UnormSrgb;
        bpr = width * 4u;
        rows = height;
        expected = (size_t)bpr * (size_t)rows;
    } else if (fmt_code == ARK_TEX_BC1) {
        if (!g_host.has_bc || (width & 3u) != 0 || (height & 3u) != 0) return -2;
        wfmt = WGPUTextureFormat_BC1RGBAUnorm;
        srgb_fmt = WGPUTextureFormat_BC1RGBAUnormSrgb;
        expected = ark_bc_mip_bytes(fmt_code, width, height, &bpr, &rows);
        is_bc = 1;
    } else if (fmt_code == ARK_TEX_BC3 || fmt_code == ARK_TEX_BC3_OPAQUE) {
        if (!g_host.has_bc || (width & 3u) != 0 || (height & 3u) != 0) return -2;
        wfmt = WGPUTextureFormat_BC3RGBAUnorm;
        srgb_fmt = WGPUTextureFormat_BC3RGBAUnormSrgb;
        if (fmt_code == ARK_TEX_BC3_OPAQUE) allow_bc3_mips = 1;
        expected = ark_bc_mip_bytes(ARK_TEX_BC3, width, height, &bpr, &rows);
        is_bc = 1;
    } else if (fmt_code == ARK_TEX_BC5) {
        if (!g_host.has_bc || (width & 3u) != 0 || (height & 3u) != 0) return -2;
        wfmt = WGPUTextureFormat_BC5RGUnorm;
        expected = ark_bc_mip_bytes(fmt_code, width, height, &bpr, &rows);
        is_bc = 1;
    } else {
        return -3;
    }
    if (len < expected) return -4;

    uint32_t mip_count = 1u;
    /* Upload full cooked BC1, BC5, and opaque BC3 mip chains; keep alpha-masked BC3 foliage at
     * mip 0 so box-filtered DXT5 mips never erode masked palm/pine alpha below 0.3333. */
    if (is_bc && (fmt_code != ARK_TEX_BC3 || allow_bc3_mips)) {
        size_t off = expected;
        uint32_t mw = width, mh = height;
        while (mip_count < 12u && (mw > 4u || mh > 4u)) {
            uint32_t nw = (mw > 4u) ? (mw >> 1u) : 4u;
            uint32_t nh = (mh > 4u) ? (mh >> 1u) : 4u;
            if ((nw & 3u) != 0u || (nh & 3u) != 0u) break;
            size_t msz = ark_bc_mip_bytes(fmt_code, nw, nh, NULL, NULL);
            if (off + msz > len) break;
            off += msz;
            mw = nw; mh = nh;
            mip_count++;
        }
    } else if (!is_bc && width >= 4u && height >= 4u) {
        uint32_t mw = width, mh = height;
        while ((mw > 1u || mh > 1u) && mip_count < 12u) {
            mw = (mw > 1u) ? (mw >> 1u) : 1u;
            mh = (mh > 1u) ? (mh >> 1u) : 1u;
            mip_count++;
        }
    }

    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ width, height, 1 };
    td.mipLevelCount = mip_count;
    td.sampleCount = 1;
    td.dimension = WGPUTextureDimension_2D;
    td.format = wfmt;
    td.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
    if (out_srgb_view && srgb_fmt != WGPUTextureFormat_Undefined) {
        td.viewFormatCount = 1u;
        td.viewFormats = &srgb_fmt;
    }
    WGPUTexture tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (!tex) return -5;
    WGPUTextureView view = g_api.wgpuTextureCreateView(tex, NULL);
    if (!view) {
        g_api.wgpuTextureRelease(tex);
        return -6;
    }
    if (out_srgb_view && srgb_fmt != WGPUTextureFormat_Undefined) {
        WGPUTextureViewDescriptor svd = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
        svd.format = srgb_fmt;
        svd.dimension = WGPUTextureViewDimension_2D;
        svd.mipLevelCount = mip_count;
        svd.arrayLayerCount = 1u;
        svd.aspect = WGPUTextureAspect_All;
        *out_srgb_view = g_api.wgpuTextureCreateView(tex, &svd);
    }

    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    dst.texture = tex;
    dst.mipLevel = 0;
    dst.origin = (WGPUOrigin3D){ 0, 0, 0 };
    dst.aspect = WGPUTextureAspect_All;

    WGPUTexelCopyBufferLayout layout = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
    layout.offset = 0;
    layout.bytesPerRow = bpr;
    layout.rowsPerImage = rows;

    WGPUExtent3D ext = { width, height, 1 };
    g_api.wgpuQueueWriteTexture(g_host.queue, &dst, pixels, expected, &layout, &ext);

    if (is_bc && mip_count > 1u) {
        size_t off = expected;
        uint32_t mw = width, mh = height;
        for (uint32_t lv = 1u; lv < mip_count; lv++) {
            uint32_t nw = (mw > 4u) ? (mw >> 1u) : 4u;
            uint32_t nh = (mh > 4u) ? (mh >> 1u) : 4u;
            uint32_t mbpr = 0u, mrows = 0u;
            size_t msz = ark_bc_mip_bytes(fmt_code, nw, nh, &mbpr, &mrows);
            WGPUTexelCopyTextureInfo mdst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            mdst.texture = tex; mdst.mipLevel = lv; mdst.origin = (WGPUOrigin3D){ 0, 0, 0 }; mdst.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyBufferLayout mlay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
            mlay.offset = 0; mlay.bytesPerRow = mbpr; mlay.rowsPerImage = mrows;
            WGPUExtent3D mext = { nw, nh, 1 };
            g_api.wgpuQueueWriteTexture(g_host.queue, &mdst, pixels + off, msz, &mlay, &mext);
            off += msz;
            mw = nw; mh = nh;
        }
    } else if (!is_bc && mip_count > 1u) {
        uint32_t pw = width, ph = height;
        const uint8_t *prev = pixels;
        uint8_t *owned_prev = NULL;
        for (uint32_t lv = 1u; lv < mip_count; lv++) {
            uint32_t nw = (pw > 1u) ? (pw >> 1u) : 1u;
            uint32_t nh = (ph > 1u) ? (ph >> 1u) : 1u;
            size_t nlen = (size_t)nw * (size_t)nh * 4u;
            uint8_t *next = (uint8_t *)malloc(nlen);
            if (!next) break;
            for (uint32_t y = 0; y < nh; y++) {
                uint32_t sy0 = y * 2u;
                uint32_t sy1 = (sy0 + 1u < ph) ? (sy0 + 1u) : sy0;
                for (uint32_t x = 0; x < nw; x++) {
                    uint32_t sx0 = x * 2u;
                    uint32_t sx1 = (sx0 + 1u < pw) ? (sx0 + 1u) : sx0;
                    const uint8_t *p00 = prev + ((size_t)sy0 * pw + sx0) * 4u;
                    const uint8_t *p10 = prev + ((size_t)sy0 * pw + sx1) * 4u;
                    const uint8_t *p01 = prev + ((size_t)sy1 * pw + sx0) * 4u;
                    const uint8_t *p11 = prev + ((size_t)sy1 * pw + sx1) * 4u;
                    uint32_t a_sum = (uint32_t)p00[3] + p10[3] + p01[3] + p11[3];
                    uint8_t *o = next + ((size_t)y * nw + x) * 4u;
                    if (a_sum > 0u) {
                        uint32_t r_w = (uint32_t)p00[0]*p00[3] + (uint32_t)p10[0]*p10[3] + (uint32_t)p01[0]*p01[3] + (uint32_t)p11[0]*p11[3];
                        uint32_t g_w = (uint32_t)p00[1]*p00[3] + (uint32_t)p10[1]*p10[3] + (uint32_t)p01[1]*p01[3] + (uint32_t)p11[1]*p11[3];
                        uint32_t b_w = (uint32_t)p00[2]*p00[3] + (uint32_t)p10[2]*p10[3] + (uint32_t)p01[2]*p01[3] + (uint32_t)p11[2]*p11[3];
                        o[0] = (uint8_t)(r_w / a_sum);
                        o[1] = (uint8_t)(g_w / a_sum);
                        o[2] = (uint8_t)(b_w / a_sum);
                    } else {
                        o[0] = (uint8_t)(((uint32_t)p00[0] + p10[0] + p01[0] + p11[0]) >> 2u);
                        o[1] = (uint8_t)(((uint32_t)p00[1] + p10[1] + p01[1] + p11[1]) >> 2u);
                        o[2] = (uint8_t)(((uint32_t)p00[2] + p10[2] + p01[2] + p11[2]) >> 2u);
                    }
                    o[3] = (uint8_t)((a_sum + 2u) >> 2u);
                }
            }
            WGPUTexelCopyTextureInfo mdst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            mdst.texture = tex; mdst.mipLevel = lv; mdst.origin = (WGPUOrigin3D){ 0, 0, 0 }; mdst.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyBufferLayout mlay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
            mlay.offset = 0; mlay.bytesPerRow = nw * 4u; mlay.rowsPerImage = nh;
            WGPUExtent3D mext = { nw, nh, 1 };
            g_api.wgpuQueueWriteTexture(g_host.queue, &mdst, next, nlen, &mlay, &mext);
            if (owned_prev) free(owned_prev);
            owned_prev = next;
            prev = next;
            pw = nw; ph = nh;
        }
        if (owned_prev) free(owned_prev);
    }

    *out_tex = tex;
    *out_view = view;
    return 0;
}

/* @derived FTexture2DResource::InitRHI (ShooterGame.pdb) */
static int32_t create_gpu_texture_2d(
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len,
    WGPUTexture *out_tex,
    WGPUTextureView *out_view
) {
    return create_gpu_texture_2d_ex(fmt_code, width, height, pixels, len, 0, out_tex, out_view, NULL);
}

/* @derived FTexture2DResource::InitRHI (ShooterGame.pdb) */
static int32_t create_gpu_texture_2d_srgb(
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len,
    WGPUTexture *out_tex,
    WGPUTextureView *out_view,
    WGPUTextureView *out_srgb_view
) {
    return create_gpu_texture_2d_ex(fmt_code, width, height, pixels, len, 0, out_tex, out_view, out_srgb_view);
}

#endif /* OPENARK_WGPU_TEX_H */

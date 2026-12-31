/* Thin dumb opaque-u64-handle wgpu-native v29 C FFI bridge for OpenARK Blood Client.
 * Zero ARK, UE4, shader, pass, CB, material, or culling logic. */
#define WGPU_SKIP_DECLARATIONS
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <webgpu/webgpu.h>
#include <webgpu/wgpu.h>

#ifdef _WIN32
#include <windows.h>
typedef HMODULE WfDynLib;
/* @derived FD3D11DynamicRHI::Init */ static WfDynLib wf_dyn_open(const char *p) { return LoadLibraryA(p); }
/* @derived FD3D11DynamicRHI::Init */ static void *wf_dyn_sym(WfDynLib l, const char *s) { return (void *)GetProcAddress(l, s); }
#else
#include <dlfcn.h>
typedef void *WfDynLib;
/* @derived FD3D11DynamicRHI::Init */ static WfDynLib wf_dyn_open(const char *p) { return dlopen(p, RTLD_NOW | RTLD_LOCAL); }
/* @derived FD3D11DynamicRHI::Init */ static void *wf_dyn_sym(WfDynLib l, const char *s) { return dlsym(l, s); }
#endif

typedef WGPUBool (*WfProcDevicePoll)(WGPUDevice, WGPUBool, WGPUSubmissionIndex const *);
#define DynLib WfDynLib
#define dyn_open wf_dyn_open
#define dyn_sym wf_dyn_sym
#define ProcDevicePoll WfProcDevicePoll
#define g_api g_wf_api
#define load_wgpu_api wf_load_wgpu_api
#include "wgpu_api.h"
#undef DynLib
#undef dyn_open
#undef dyn_sym
#undef ProcDevicePoll
#undef g_api
#undef load_wgpu_api

enum {
    WF_H_NONE = 0, WF_H_BUF = 1, WF_H_TEX = 2, WF_H_VIEW = 3, WF_H_SAMP = 4,
    WF_H_SHAD = 5, WF_H_BGL = 6, WF_H_PLAY = 7, WF_H_BG = 8, WF_H_RPIPE = 9,
    WF_H_CPIPE = 10, WF_H_ENC = 11, WF_H_RPASS = 12, WF_H_CPASS = 13, WF_H_SURF = 14,
    WF_H_RBENC = 15, WF_H_RBUNDLE = 16
};

#define WF_MAX_HANDLES 65536u
static void *g_wf_ptr[WF_MAX_HANDLES];
static uint8_t g_wf_kind[WF_MAX_HANDLES];
static uint32_t g_wf_next = 1u, g_wf_has_bc = 0u;
static WGPUInstance g_wf_inst = NULL;
static WGPUAdapter g_wf_adp = NULL;
static WGPUDevice g_wf_dev = NULL;
static WGPUQueue g_wf_queue = NULL;
static WGPUSurface g_wf_surf = NULL;
static WGPUTexture g_wf_surf_tex = NULL;
static char g_wf_adp_name[256];

static void wf_release_raw(void *p, uint8_t k);
/* @derived FD3D11DynamicRHI::Init */ static uint64_t wf_alloc_h(void *p, uint8_t k) {
    if (!p) return 0u;
    for (uint32_t n = 0u; n < WF_MAX_HANDLES - 1u; n++) {
        uint32_t i = g_wf_next++;
        if (g_wf_next >= WF_MAX_HANDLES) g_wf_next = 1u;
        if (!g_wf_ptr[i]) { g_wf_ptr[i] = p; g_wf_kind[i] = k; return (uint64_t)i; }
    }
    wf_release_raw(p, k);
    return 0u;
}
/* @derived FD3D11DynamicRHI::Init */ static void *wf_get_h(uint64_t h, uint8_t k) {
    if (h == 0u || h >= WF_MAX_HANDLES) return NULL;
    return (k == WF_H_NONE || g_wf_kind[h] == k) ? g_wf_ptr[h] : NULL;
}
/* @derived FD3D11DynamicRHI::Init */ static uint32_t wf_u32(const uint8_t *p, size_t off) { uint32_t v = 0u; memcpy(&v, p + off, 4u); return v; }
/* @derived FD3D11DynamicRHI::Init */ static uint64_t wf_u64(const uint8_t *p, size_t off) { uint64_t v = 0u; memcpy(&v, p + off, 8u); return v; }
/* @derived FD3D11DynamicRHI::Init */ static float wf_f32(const uint8_t *p, size_t off) { float v = 0.0f; memcpy(&v, p + off, 4u); return v; }

typedef struct { WGPUAdapter a; int done; } WfAdpReq;
typedef struct { WGPUDevice d; int done; } WfDevReq;
/* @derived FD3D11DynamicRHI::Init */ static void wf_on_adp(WGPURequestAdapterStatus st, WGPUAdapter a, WGPUStringView m, void *u1, void *u2) { (void)m; (void)u2; WfAdpReq *r = (WfAdpReq *)u1; if (st == WGPURequestAdapterStatus_Success) r->a = a; r->done = 1; }
/* @derived FD3D11DynamicRHI::Init */ static void wf_on_dev(WGPURequestDeviceStatus st, WGPUDevice d, WGPUStringView m, void *u1, void *u2) { (void)m; (void)u2; WfDevReq *r = (WfDevReq *)u1; if (st == WGPURequestDeviceStatus_Success) r->d = d; r->done = 1; }

int32_t wgpu_ffi_release(uint64_t h);
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_shutdown(void) {
    for (uint32_t i = 1u; i < WF_MAX_HANDLES; i++) if (g_wf_ptr[i]) wgpu_ffi_release((uint64_t)i);
    if (g_wf_surf_tex) { g_wf_api.wgpuTextureRelease(g_wf_surf_tex); g_wf_surf_tex = NULL; }
    if (g_wf_surf) { g_wf_api.wgpuSurfaceRelease(g_wf_surf); g_wf_surf = NULL; }
    if (g_wf_queue) { g_wf_api.wgpuQueueRelease(g_wf_queue); g_wf_queue = NULL; }
    if (g_wf_dev) { g_wf_api.wgpuDeviceRelease(g_wf_dev); g_wf_dev = NULL; }
    if (g_wf_adp) { g_wf_api.wgpuAdapterRelease(g_wf_adp); g_wf_adp = NULL; }
    if (g_wf_inst) { g_wf_api.wgpuInstanceRelease(g_wf_inst); g_wf_inst = NULL; }
    g_wf_has_bc = 0u; g_wf_adp_name[0] = '\0'; g_wf_next = 1u;
    return 0;
}

/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_init(void) {
    int lrc = wf_load_wgpu_api();
    if (lrc != 0) return lrc;
    wgpu_ffi_shutdown();
    WGPUInstanceExtras iext; memset(&iext, 0, sizeof(iext));
    iext.chain.sType = (WGPUSType)WGPUSType_InstanceExtras;
#ifdef _WIN32
    iext.backends = WGPUInstanceBackend_Vulkan;
#else
    iext.backends = WGPUInstanceBackend_All;
#endif
    const char *bk = getenv("WGPU_BACKEND");
    if (bk) {
        if (strcmp(bk, "dx12") == 0 || strcmp(bk, "d3d12") == 0) iext.backends = WGPUInstanceBackend_DX12;
        else if (strcmp(bk, "vulkan") == 0 || strcmp(bk, "vk") == 0) iext.backends = WGPUInstanceBackend_Vulkan;
        else if (strcmp(bk, "all") == 0) iext.backends = WGPUInstanceBackend_All;
    }
    WGPUInstanceDescriptor id = WGPU_INSTANCE_DESCRIPTOR_INIT; id.nextInChain = &iext.chain;
    if (!(g_wf_inst = g_wf_api.wgpuCreateInstance(&id))) return -2;
    WGPURequestAdapterOptions ao = WGPU_REQUEST_ADAPTER_OPTIONS_INIT; ao.powerPreference = WGPUPowerPreference_HighPerformance;
    WfAdpReq ar = { NULL, 0 };
    WGPURequestAdapterCallbackInfo acb = WGPU_REQUEST_ADAPTER_CALLBACK_INFO_INIT;
    acb.mode = WGPUCallbackMode_AllowSpontaneous; acb.callback = wf_on_adp; acb.userdata1 = &ar;
    g_wf_api.wgpuInstanceRequestAdapter(g_wf_inst, &ao, acb);
    if (!ar.a) { ao.forceFallbackAdapter = WGPU_TRUE; g_wf_api.wgpuInstanceRequestAdapter(g_wf_inst, &ao, acb); }
    if (!ar.a) return -3;
    g_wf_adp = ar.a;
    WGPUAdapterInfo ai = WGPU_ADAPTER_INFO_INIT;
    if (g_wf_api.wgpuAdapterGetInfo(g_wf_adp, &ai) == WGPUStatus_Success) {
        size_t n = ai.device.length < sizeof(g_wf_adp_name) ? ai.device.length : sizeof(g_wf_adp_name) - 1u;
        if (ai.device.data && n > 0u) memcpy(g_wf_adp_name, ai.device.data, n);
        g_wf_adp_name[n] = '\0'; g_wf_api.wgpuAdapterInfoFreeMembers(ai);
    }
    WGPUFeatureName req_feats[6]; size_t n_feats = 0u;
    g_wf_has_bc = g_wf_api.wgpuAdapterHasFeature(g_wf_adp, WGPUFeatureName_TextureCompressionBC) ? 1u : 0u;
    if (g_wf_has_bc) req_feats[n_feats++] = WGPUFeatureName_TextureCompressionBC;
    if (g_wf_api.wgpuAdapterHasFeature(g_wf_adp, WGPUFeatureName_Depth32FloatStencil8)) req_feats[n_feats++] = WGPUFeatureName_Depth32FloatStencil8;
    if (g_wf_api.wgpuAdapterHasFeature(g_wf_adp, WGPUFeatureName_RG11B10UfloatRenderable)) req_feats[n_feats++] = WGPUFeatureName_RG11B10UfloatRenderable;
    /* TrueSKY samples its RGBA32F tables with linear filtering and composites with SV_Target1. */
    if (g_wf_api.wgpuAdapterHasFeature(g_wf_adp, WGPUFeatureName_Float32Filterable)) req_feats[n_feats++] = WGPUFeatureName_Float32Filterable;
    if (g_wf_api.wgpuAdapterHasFeature(g_wf_adp, WGPUFeatureName_Float32Blendable)) req_feats[n_feats++] = WGPUFeatureName_Float32Blendable;
    if (g_wf_api.wgpuAdapterHasFeature(g_wf_adp, WGPUFeatureName_DualSourceBlending)) req_feats[n_feats++] = WGPUFeatureName_DualSourceBlending;
    WGPUDeviceDescriptor dd = WGPU_DEVICE_DESCRIPTOR_INIT;
    if (n_feats > 0u) { dd.requiredFeatureCount = n_feats; dd.requiredFeatures = req_feats; }
    WGPULimits req_lim = WGPU_LIMITS_INIT, ad_lim = WGPU_LIMITS_INIT;
    if (g_wf_api.wgpuAdapterGetLimits && g_wf_api.wgpuAdapterGetLimits(g_wf_adp, &ad_lim) == WGPUStatus_Success) {
        req_lim.maxSampledTexturesPerShaderStage = ad_lim.maxSampledTexturesPerShaderStage >= 64u ? 64u : ad_lim.maxSampledTexturesPerShaderStage;
        req_lim.maxColorAttachmentBytesPerSample = ad_lim.maxColorAttachmentBytesPerSample >= 64u ? 64u : ad_lim.maxColorAttachmentBytesPerSample;
        /* FReflectionEnvironmentCubemapArray allocates count * 6 layers (480 on TheIsland). */
        req_lim.maxTextureArrayLayers = ad_lim.maxTextureArrayLayers >= 2048u ? 2048u : ad_lim.maxTextureArrayLayers;
        /* SM5 compute allows 1024 threads per group (TrueSKY uses 8x8x8). */
        req_lim.maxComputeInvocationsPerWorkgroup = ad_lim.maxComputeInvocationsPerWorkgroup >= 1024u ? 1024u : ad_lim.maxComputeInvocationsPerWorkgroup;
        dd.requiredLimits = &req_lim;
    }
    WfDevReq dr = { NULL, 0 };
    WGPURequestDeviceCallbackInfo dcb = WGPU_REQUEST_DEVICE_CALLBACK_INFO_INIT;
    dcb.mode = WGPUCallbackMode_AllowSpontaneous; dcb.callback = wf_on_dev; dcb.userdata1 = &dr;
    g_wf_api.wgpuAdapterRequestDevice(g_wf_adp, &dd, dcb);
    if (!dr.d) return -4;
    g_wf_dev = dr.d; g_wf_queue = g_wf_api.wgpuDeviceGetQueue(g_wf_dev);
    return 0;
}

/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_adapter_name(uint8_t *out, size_t len) {
    size_t n = strlen(g_wf_adp_name);
    if (!out || len == 0u) return (uint64_t)n;
    if (n > len) n = len;
    memcpy(out, g_wf_adp_name, n);
    return (uint64_t)n;
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_poll_wait(void) { if (!g_wf_dev) return -1; g_wf_api.wgpuDevicePoll(g_wf_dev, 1u, NULL); return 0; }
/* @derived FD3D11DynamicRHI::Init */ uint32_t wgpu_ffi_has_bc(void) { return g_wf_has_bc; }

/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_attach_win32(uint64_t hinst, uint64_t hwnd) {
    if (!g_wf_inst || !g_wf_dev || !hwnd) return -1;
    if (g_wf_surf) { g_wf_api.wgpuSurfaceRelease(g_wf_surf); g_wf_surf = NULL; }
    WGPUSurfaceSourceWindowsHWND ws = WGPU_SURFACE_SOURCE_WINDOWS_HWND_INIT;
    ws.hinstance = (void *)(uintptr_t)hinst; ws.hwnd = (void *)(uintptr_t)hwnd;
    WGPUSurfaceDescriptor sd = WGPU_SURFACE_DESCRIPTOR_INIT; sd.nextInChain = &ws.chain;
    g_wf_surf = g_wf_api.wgpuInstanceCreateSurface(g_wf_inst, &sd);
    return g_wf_surf ? 0 : -2;
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_configure_surface(uint32_t w, uint32_t h) {
    if (!g_wf_surf || !g_wf_dev || !w || !h) return -1;
    WGPUSurfaceConfiguration sc = WGPU_SURFACE_CONFIGURATION_INIT;
    sc.device = g_wf_dev; sc.format = WGPUTextureFormat_BGRA8Unorm; sc.usage = WGPUTextureUsage_RenderAttachment;
    sc.width = w; sc.height = h; sc.presentMode = WGPUPresentMode_Fifo; sc.alphaMode = WGPUCompositeAlphaMode_Opaque;
    g_wf_api.wgpuSurfaceConfigure(g_wf_surf, &sc);
    return 0;
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_surface_next_view(void) {
    if (!g_wf_surf) return 0u;
    if (g_wf_surf_tex) { g_wf_api.wgpuTextureRelease(g_wf_surf_tex); g_wf_surf_tex = NULL; }
    WGPUSurfaceTexture st = WGPU_SURFACE_TEXTURE_INIT;
    g_wf_api.wgpuSurfaceGetCurrentTexture(g_wf_surf, &st);
    if (!st.texture || (st.status != WGPUSurfaceGetCurrentTextureStatus_SuccessOptimal && st.status != WGPUSurfaceGetCurrentTextureStatus_SuccessSuboptimal)) {
        if (st.texture) g_wf_api.wgpuTextureRelease(st.texture);
        return 0u;
    }
    g_wf_surf_tex = st.texture;
    return wf_alloc_h(g_wf_api.wgpuTextureCreateView(g_wf_surf_tex, NULL), WF_H_VIEW);
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_surface_present(uint64_t view_h) {
    if (view_h) wgpu_ffi_release(view_h);
    if (g_wf_surf) g_wf_api.wgpuSurfacePresent(g_wf_surf);
    if (g_wf_surf_tex) { g_wf_api.wgpuTextureRelease(g_wf_surf_tex); g_wf_surf_tex = NULL; }
    return 0;
}

/* @derived FD3D11DynamicRHI::Init */ static void wf_release_raw(void *p, uint8_t k) {
    switch (k) {
        case WF_H_BUF:   g_wf_api.wgpuBufferRelease((WGPUBuffer)p); break;
        case WF_H_TEX:   g_wf_api.wgpuTextureRelease((WGPUTexture)p); break;
        case WF_H_VIEW:  g_wf_api.wgpuTextureViewRelease((WGPUTextureView)p); break;
        case WF_H_SAMP:  g_wf_api.wgpuSamplerRelease((WGPUSampler)p); break;
        case WF_H_SHAD:  g_wf_api.wgpuShaderModuleRelease((WGPUShaderModule)p); break;
        case WF_H_BGL:   g_wf_api.wgpuBindGroupLayoutRelease((WGPUBindGroupLayout)p); break;
        case WF_H_PLAY:  g_wf_api.wgpuPipelineLayoutRelease((WGPUPipelineLayout)p); break;
        case WF_H_BG:    g_wf_api.wgpuBindGroupRelease((WGPUBindGroup)p); break;
        case WF_H_RPIPE: g_wf_api.wgpuRenderPipelineRelease((WGPURenderPipeline)p); break;
        case WF_H_CPIPE: g_wf_api.wgpuComputePipelineRelease((WGPUComputePipeline)p); break;
        case WF_H_ENC:   g_wf_api.wgpuCommandEncoderRelease((WGPUCommandEncoder)p); break;
        case WF_H_RPASS: g_wf_api.wgpuRenderPassEncoderRelease((WGPURenderPassEncoder)p); break;
        case WF_H_CPASS: g_wf_api.wgpuComputePassEncoderRelease((WGPUComputePassEncoder)p); break;
        case WF_H_SURF:  g_wf_api.wgpuSurfaceRelease((WGPUSurface)p); break;
        case WF_H_RBENC: g_wf_api.wgpuRenderBundleEncoderRelease((WGPURenderBundleEncoder)p); break;
        case WF_H_RBUNDLE: g_wf_api.wgpuRenderBundleRelease((WGPURenderBundle)p); break;
        default: break;
    }
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_release(uint64_t h) {
    if (h == 0u || h >= WF_MAX_HANDLES || !g_wf_ptr[h]) return 0;
    void *p = g_wf_ptr[h]; uint8_t k = g_wf_kind[h];
    g_wf_ptr[h] = NULL; g_wf_kind[h] = WF_H_NONE;
    wf_release_raw(p, k);
    return 0;
}

/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_buffer(uint64_t size, uint64_t usage) {
    if (!g_wf_dev) return 0u;
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT; bd.size = size; bd.usage = (WGPUBufferUsage)usage;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateBuffer(g_wf_dev, &bd), WF_H_BUF);
}
/* Every write waits in a copy of its own until the next submit, so a load that writes hundreds of megabytes before its
   first frame held all of them twice. Handing them over every 32 MB lets the same copies serve again; a frame never
   writes that much. */
static size_t g_wf_waiting = 0u;
/* @derived FD3D11DynamicRHI::Init */ static void wf_wrote(size_t len) {
    g_wf_waiting += len;
    if (g_wf_waiting < (size_t)32u * 1024u * 1024u) return;
    g_wf_waiting = 0u;
    g_wf_api.wgpuQueueSubmit(g_wf_queue, 0u, NULL);
    g_wf_api.wgpuDevicePoll(g_wf_dev, 1u, NULL);
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_write_buffer(uint64_t buf_h, uint64_t offset, const uint8_t *data, size_t len) {
    WGPUBuffer b = (WGPUBuffer)wf_get_h(buf_h, WF_H_BUF);
    if (!g_wf_queue || !b || !data || !len) return -1;
    g_wf_api.wgpuQueueWriteBuffer(g_wf_queue, b, offset, data, len);
    wf_wrote(len);
    return 0;
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_texture(uint32_t w, uint32_t h, uint32_t d, uint32_t mips, uint32_t dim, uint32_t fmt, uint64_t usage, uint32_t view_fmt) {
    if (!g_wf_dev || !w || !h) return 0u;
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ w, h, d ? d : 1u }; td.mipLevelCount = mips ? mips : 1u; td.sampleCount = 1u;
    td.dimension = (WGPUTextureDimension)dim; td.format = (WGPUTextureFormat)fmt; td.usage = (WGPUTextureUsage)usage;
    WGPUTextureFormat vf = (WGPUTextureFormat)view_fmt;
    if (view_fmt) { td.viewFormatCount = 1u; td.viewFormats = &vf; }
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateTexture(g_wf_dev, &td), WF_H_TEX);
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_write_texture(uint64_t tex_h, uint32_t mip, uint32_t ox, uint32_t oy, uint32_t oz, uint32_t w, uint32_t h, uint32_t d, uint32_t bpr, uint32_t rpi, const uint8_t *data, size_t len) {
    WGPUTexture t = (WGPUTexture)wf_get_h(tex_h, WF_H_TEX);
    if (!g_wf_queue || !t || !data || !len) return -1;
    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    dst.texture = t; dst.mipLevel = mip; dst.origin = (WGPUOrigin3D){ ox, oy, oz }; dst.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
    lay.bytesPerRow = bpr; lay.rowsPerImage = rpi;
    WGPUExtent3D ext = { w, h, d ? d : 1u };
    g_wf_api.wgpuQueueWriteTexture(g_wf_queue, &dst, data, len, &lay, &ext);
    wf_wrote(len);
    return 0;
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_view(uint64_t tex_h, uint32_t fmt, uint32_t dim, uint32_t base_mip, uint32_t mip_cnt, uint32_t base_layer, uint32_t layer_cnt, uint32_t aspect) {
    WGPUTexture t = (WGPUTexture)wf_get_h(tex_h, WF_H_TEX);
    if (!t) return 0u;
    if (!fmt && !dim && !base_mip && !mip_cnt && !base_layer && !layer_cnt)
        return wf_alloc_h(g_wf_api.wgpuTextureCreateView(t, NULL), WF_H_VIEW);
    WGPUTextureViewDescriptor vd = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
    vd.format = (WGPUTextureFormat)fmt; vd.dimension = (WGPUTextureViewDimension)dim;
    vd.baseMipLevel = base_mip; vd.mipLevelCount = mip_cnt ? mip_cnt : WGPU_MIP_LEVEL_COUNT_UNDEFINED;
    vd.baseArrayLayer = base_layer; vd.arrayLayerCount = layer_cnt ? layer_cnt : WGPU_ARRAY_LAYER_COUNT_UNDEFINED;
    vd.aspect = aspect ? (WGPUTextureAspect)aspect : WGPUTextureAspect_All;
    return wf_alloc_h(g_wf_api.wgpuTextureCreateView(t, &vd), WF_H_VIEW);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_sampler(uint32_t au, uint32_t av, uint32_t aw, uint32_t mag, uint32_t min, uint32_t mip, uint32_t max_aniso, uint32_t cmp) {
    if (!g_wf_dev) return 0u;
    WGPUSamplerDescriptor sd = WGPU_SAMPLER_DESCRIPTOR_INIT;
    sd.addressModeU = (WGPUAddressMode)au; sd.addressModeV = (WGPUAddressMode)av; sd.addressModeW = (WGPUAddressMode)aw;
    sd.magFilter = (WGPUFilterMode)mag; sd.minFilter = (WGPUFilterMode)min; sd.mipmapFilter = (WGPUMipmapFilterMode)mip;
    sd.maxAnisotropy = (uint16_t)(max_aniso ? max_aniso : 1u); sd.compare = (WGPUCompareFunction)cmp;
    sd.lodMinClamp = 0.0f; sd.lodMaxClamp = 32.0f;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateSampler(g_wf_dev, &sd), WF_H_SAMP);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_shader_wgsl(const uint8_t *code, size_t len) {
    if (!g_wf_dev || !code || !len) return 0u;
    WGPUShaderSourceWGSL src = WGPU_SHADER_SOURCE_WGSL_INIT; src.code = (WGPUStringView){ (const char *)code, len };
    WGPUShaderModuleDescriptor md = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; md.nextInChain = &src.chain;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateShaderModule(g_wf_dev, &md), WF_H_SHAD);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_bgl(const uint8_t *entries, size_t len) {
    if (!g_wf_dev) return 0u;
    size_t cnt = len / 24u; if (cnt > 96u) cnt = 96u;
    WGPUBindGroupLayoutEntry le[96];
    for (size_t i = 0u; i < cnt; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; le[i] = init;
        size_t o = i * 24u;
        le[i].binding = wf_u32(entries, o); le[i].visibility = (WGPUShaderStage)wf_u32(entries, o + 4u);
        uint32_t kind = wf_u32(entries, o + 8u), sub = wf_u32(entries, o + 12u), dim = wf_u32(entries, o + 16u), fmt = wf_u32(entries, o + 20u);
        if (kind == 1u) le[i].buffer.type = (WGPUBufferBindingType)sub;
        else if (kind == 2u) le[i].sampler.type = (WGPUSamplerBindingType)sub;
        else if (kind == 3u) { le[i].texture.sampleType = (WGPUTextureSampleType)sub; le[i].texture.viewDimension = (WGPUTextureViewDimension)dim; }
        else if (kind == 4u) { le[i].storageTexture.access = (WGPUStorageTextureAccess)sub; le[i].storageTexture.viewDimension = (WGPUTextureViewDimension)dim; le[i].storageTexture.format = (WGPUTextureFormat)fmt; }
    }
    WGPUBindGroupLayoutDescriptor d = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; d.entryCount = cnt; d.entries = le;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateBindGroupLayout(g_wf_dev, &d), WF_H_BGL);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_pipeline_layout(const uint8_t *bgls_packed, size_t len) {
    if (!g_wf_dev) return 0u;
    size_t cnt = len / 8u; if (cnt > 8u) cnt = 8u;
    WGPUBindGroupLayout ls[8];
    for (size_t i = 0u; i < cnt; i++) ls[i] = (WGPUBindGroupLayout)wf_get_h(wf_u64(bgls_packed, i * 8u), WF_H_BGL);
    WGPUPipelineLayoutDescriptor d = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; d.bindGroupLayoutCount = cnt; d.bindGroupLayouts = ls;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreatePipelineLayout(g_wf_dev, &d), WF_H_PLAY);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_bg(uint64_t bgl_h, const uint8_t *entries, size_t len) {
    WGPUBindGroupLayout bgl = (WGPUBindGroupLayout)wf_get_h(bgl_h, WF_H_BGL);
    if (!g_wf_dev || !bgl) return 0u;
    size_t cnt = len / 32u; if (cnt > 96u) cnt = 96u;
    WGPUBindGroupEntry be[96];
    for (size_t i = 0u; i < cnt; i++) {
        WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[i] = init;
        size_t o = i * 32u;
        be[i].binding = wf_u32(entries, o);
        uint32_t kind = wf_u32(entries, o + 4u); uint64_t h = wf_u64(entries, o + 8u);
        if (kind == 1u) { be[i].buffer = (WGPUBuffer)wf_get_h(h, WF_H_BUF); if (!be[i].buffer) return 0u; be[i].offset = wf_u64(entries, o + 16u); be[i].size = wf_u64(entries, o + 24u); }
        else if (kind == 2u) { be[i].sampler = (WGPUSampler)wf_get_h(h, WF_H_SAMP); if (!be[i].sampler) return 0u; }
        else if (kind == 3u) { be[i].textureView = (WGPUTextureView)wf_get_h(h, WF_H_VIEW); if (!be[i].textureView) return 0u; }
    }
    WGPUBindGroupDescriptor d = WGPU_BIND_GROUP_DESCRIPTOR_INIT; d.layout = bgl; d.entryCount = cnt; d.entries = be;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateBindGroup(g_wf_dev, &d), WF_H_BG);
}

/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_render_pipeline(uint64_t play_h, uint64_t vs_h, const uint8_t *vse, size_t vsel, uint64_t fs_h, const uint8_t *fse, size_t fsel, const uint8_t *desc, size_t dlen) {
    WGPUPipelineLayout play = (WGPUPipelineLayout)wf_get_h(play_h, WF_H_PLAY);
    WGPUShaderModule vsm = (WGPUShaderModule)wf_get_h(vs_h, WF_H_SHAD);
    if (!g_wf_dev || !play || !vsm || dlen < 48u) return 0u;
    uint32_t topo = wf_u32(desc, 0), front = wf_u32(desc, 4), cull = wf_u32(desc, 8);
    uint32_t has_d = wf_u32(desc, 12), dfmt = wf_u32(desc, 16), dwr = wf_u32(desc, 20), dcmp = wf_u32(desc, 24);
    int32_t dbias = (int32_t)wf_u32(desc, 28); float dslope = wf_f32(desc, 32);
    uint32_t n_vbl = wf_u32(desc, 36), n_tgt = wf_u32(desc, 40), has_fs = wf_u32(desc, 44);
    if (n_vbl > 8u) n_vbl = 8u;
    if (n_tgt > 8u) n_tgt = 8u;
    size_t pos = 48u;
    WGPUVertexBufferLayout vbls[8]; WGPUVertexAttribute attrs[64]; uint32_t attr_off = 0u;
    uint32_t real_vbl = 0u;
    for (uint32_t i = 0u; i < n_vbl && pos + 12u <= dlen; i++) {
        WGPUVertexBufferLayout init = WGPU_VERTEX_BUFFER_LAYOUT_INIT; vbls[i] = init;
        vbls[i].arrayStride = wf_u32(desc, pos); vbls[i].stepMode = (WGPUVertexStepMode)wf_u32(desc, pos + 4u);
        uint32_t na = wf_u32(desc, pos + 8u); pos += 12u;
        uint32_t real_na = 0u;
        vbls[i].attributes = &attrs[attr_off];
        for (uint32_t a = 0u; a < na && attr_off < 64u && pos + 12u <= dlen; a++, attr_off++, pos += 12u, real_na++) {
            attrs[attr_off].nextInChain = NULL; attrs[attr_off].format = (WGPUVertexFormat)wf_u32(desc, pos);
            attrs[attr_off].offset = wf_u32(desc, pos + 4u); attrs[attr_off].shaderLocation = wf_u32(desc, pos + 8u);
        }
        vbls[i].attributeCount = real_na;
        real_vbl++;
    }
    WGPUColorTargetState cts[8]; WGPUBlendState bls[8];
    uint32_t real_tgt = 0u;
    for (uint32_t i = 0u; i < n_tgt && pos + 36u <= dlen; i++, pos += 36u, real_tgt++) {
        WGPUColorTargetState ci = WGPU_COLOR_TARGET_STATE_INIT; cts[i] = ci;
        cts[i].format = (WGPUTextureFormat)wf_u32(desc, pos); cts[i].writeMask = (WGPUColorWriteMask)wf_u32(desc, pos + 4u);
        if (wf_u32(desc, pos + 8u)) {
            WGPUBlendState bi = WGPU_BLEND_STATE_INIT; bls[i] = bi;
            bls[i].color.operation = (WGPUBlendOperation)wf_u32(desc, pos + 12u); bls[i].color.srcFactor = (WGPUBlendFactor)wf_u32(desc, pos + 16u); bls[i].color.dstFactor = (WGPUBlendFactor)wf_u32(desc, pos + 20u);
            bls[i].alpha.operation = (WGPUBlendOperation)wf_u32(desc, pos + 24u); bls[i].alpha.srcFactor = (WGPUBlendFactor)wf_u32(desc, pos + 28u); bls[i].alpha.dstFactor = (WGPUBlendFactor)wf_u32(desc, pos + 32u);
            cts[i].blend = &bls[i];
        }
    }
    WGPUDepthStencilState ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    ds.format = (WGPUTextureFormat)dfmt; ds.depthWriteEnabled = dwr ? WGPUOptionalBool_True : WGPUOptionalBool_False;
    ds.depthCompare = (WGPUCompareFunction)dcmp; ds.depthBias = dbias; ds.depthBiasSlopeScale = dslope;
    WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT;
    if (has_fs) { fs.module = (WGPUShaderModule)wf_get_h(fs_h, WF_H_SHAD); fs.entryPoint = (WGPUStringView){ (const char *)fse, fsel }; fs.targetCount = real_tgt; fs.targets = cts; }
    WGPURenderPipelineDescriptor rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    rpd.layout = play; rpd.vertex.module = vsm; rpd.vertex.entryPoint = (WGPUStringView){ (const char *)vse, vsel };
    rpd.vertex.bufferCount = real_vbl; rpd.vertex.buffers = vbls;
    rpd.primitive.topology = (WGPUPrimitiveTopology)topo; rpd.primitive.frontFace = (WGPUFrontFace)front; rpd.primitive.cullMode = (WGPUCullMode)cull;
    if (has_d) rpd.depthStencil = &ds;
    rpd.multisample.count = 1u; rpd.multisample.mask = 0xFFFFFFFFu;
    if (has_fs) rpd.fragment = &fs;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateRenderPipeline(g_wf_dev, &rpd), WF_H_RPIPE);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_create_compute_pipeline(uint64_t play_h, uint64_t cs_h, const uint8_t *cse, size_t csel) {
    WGPUPipelineLayout play = (WGPUPipelineLayout)wf_get_h(play_h, WF_H_PLAY);
    WGPUShaderModule csm = (WGPUShaderModule)wf_get_h(cs_h, WF_H_SHAD);
    if (!g_wf_dev || !play || !csm) return 0u;
    WGPUComputePipelineDescriptor cpd = WGPU_COMPUTE_PIPELINE_DESCRIPTOR_INIT;
    cpd.layout = play; cpd.compute.module = csm; cpd.compute.entryPoint = (WGPUStringView){ (const char *)cse, csel };
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateComputePipeline(g_wf_dev, &cpd), WF_H_CPIPE);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_begin_encoder(void) {
    if (!g_wf_dev) return 0u;
    WGPUCommandEncoderDescriptor d = WGPU_COMMAND_ENCODER_DESCRIPTOR_INIT;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateCommandEncoder(g_wf_dev, &d), WF_H_ENC);
}
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_begin_render_pass(uint64_t enc_h, const uint8_t *desc, size_t dlen) {
    WGPUCommandEncoder enc = (WGPUCommandEncoder)wf_get_h(enc_h, WF_H_ENC);
    if (!enc || dlen < 8u) return 0u;
    uint32_t nc = wf_u32(desc, 0), has_d = wf_u32(desc, 4);
    if (nc > 8u) nc = 8u;
    WGPURenderPassColorAttachment ca[8]; size_t pos = 8u;
    uint32_t real_nc = 0u;
    for (uint32_t i = 0u; i < nc && pos + 32u <= dlen; i++, pos += 32u, real_nc++) {
        WGPURenderPassColorAttachment init = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca[i] = init;
        ca[i].view = (WGPUTextureView)wf_get_h(wf_u64(desc, pos), WF_H_VIEW);
        ca[i].loadOp = (WGPULoadOp)wf_u32(desc, pos + 8u); ca[i].storeOp = (WGPUStoreOp)wf_u32(desc, pos + 12u);
        ca[i].clearValue = (WGPUColor){ wf_f32(desc, pos + 16u), wf_f32(desc, pos + 20u), wf_f32(desc, pos + 24u), wf_f32(desc, pos + 28u) };
    }
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    if (has_d && pos + 20u <= dlen) {
        da.view = (WGPUTextureView)wf_get_h(wf_u64(desc, pos), WF_H_VIEW);
        da.depthLoadOp = (WGPULoadOp)wf_u32(desc, pos + 8u); da.depthStoreOp = (WGPUStoreOp)wf_u32(desc, pos + 12u);
        da.depthClearValue = wf_f32(desc, pos + 16u);
        if (has_d == 2u) {
            da.stencilLoadOp = da.depthLoadOp; da.stencilStoreOp = WGPUStoreOp_Store; da.stencilClearValue = 0u;
        }
    }
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = real_nc; rpd.colorAttachments = ca; if (has_d) rpd.depthStencilAttachment = &da;
    return wf_alloc_h(g_wf_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd), WF_H_RPASS);
}

/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_set_pipeline(uint64_t rp, uint64_t p) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); WGPURenderPipeline pl = (WGPURenderPipeline)wf_get_h(p, WF_H_RPIPE); if (r && pl) g_wf_api.wgpuRenderPassEncoderSetPipeline(r, pl); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_set_bg(uint64_t rp, uint32_t g, uint64_t bg) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); WGPUBindGroup b = (WGPUBindGroup)wf_get_h(bg, WF_H_BG); if (r && b) g_wf_api.wgpuRenderPassEncoderSetBindGroup(r, g, b, 0u, NULL); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_set_vb(uint64_t rp, uint32_t s, uint64_t buf, uint64_t off, uint64_t sz) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); WGPUBuffer b = (WGPUBuffer)wf_get_h(buf, WF_H_BUF); if (r && b) g_wf_api.wgpuRenderPassEncoderSetVertexBuffer(r, s, b, off, sz ? sz : WGPU_WHOLE_SIZE); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_set_ib(uint64_t rp, uint64_t buf, uint32_t fmt, uint64_t off, uint64_t sz) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); WGPUBuffer b = (WGPUBuffer)wf_get_h(buf, WF_H_BUF); if (r && b) g_wf_api.wgpuRenderPassEncoderSetIndexBuffer(r, b, (WGPUIndexFormat)fmt, off, sz ? sz : WGPU_WHOLE_SIZE); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_set_viewport(uint64_t rp, float x, float y, float w, float h, float zn, float zx) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); if (r) g_wf_api.wgpuRenderPassEncoderSetViewport(r, x, y, w, h, zn, zx); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_set_scissor(uint64_t rp, uint32_t x, uint32_t y, uint32_t w, uint32_t h) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); if (r) g_wf_api.wgpuRenderPassEncoderSetScissorRect(r, x, y, w, h); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_draw(uint64_t rp, uint32_t vc, uint32_t ic, uint32_t fv, uint32_t fi) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); if (r) g_wf_api.wgpuRenderPassEncoderDraw(r, vc, ic, fv, fi); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_draw_indexed(uint64_t rp, uint32_t ic, uint32_t inst, uint32_t fi, int32_t bv, uint32_t finst) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); if (r) g_wf_api.wgpuRenderPassEncoderDrawIndexed(r, ic, inst, fi, bv, finst); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_execute_bundle(uint64_t rp, uint64_t bnd) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); WGPURenderBundle b = (WGPURenderBundle)wf_get_h(bnd, WF_H_RBUNDLE); if (r && b) g_wf_api.wgpuRenderPassEncoderExecuteBundles(r, 1u, &b); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rpass_end(uint64_t rp) { WGPURenderPassEncoder r = (WGPURenderPassEncoder)wf_get_h(rp, WF_H_RPASS); if (r) { g_wf_api.wgpuRenderPassEncoderEnd(r); wgpu_ffi_release(rp); } }

/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_begin_render_bundle(const uint8_t *fmts, size_t len, uint32_t dfmt) {
    if (!g_wf_dev) return 0u;
    size_t nc = len / 4u; if (nc > 8u) nc = 8u;
    WGPUTextureFormat cf[8]; for (size_t i = 0u; i < nc; i++) cf[i] = (WGPUTextureFormat)wf_u32(fmts, i * 4u);
    WGPURenderBundleEncoderDescriptor d = WGPU_RENDER_BUNDLE_ENCODER_DESCRIPTOR_INIT;
    d.colorFormatCount = nc; d.colorFormats = nc ? cf : NULL; d.depthStencilFormat = (WGPUTextureFormat)dfmt; d.sampleCount = 1u;
    return wf_alloc_h(g_wf_api.wgpuDeviceCreateRenderBundleEncoder(g_wf_dev, &d), WF_H_RBENC);
}
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rb_set_pipeline(uint64_t rb, uint64_t p) { WGPURenderBundleEncoder e = (WGPURenderBundleEncoder)wf_get_h(rb, WF_H_RBENC); WGPURenderPipeline pl = (WGPURenderPipeline)wf_get_h(p, WF_H_RPIPE); if (e && pl) g_wf_api.wgpuRenderBundleEncoderSetPipeline(e, pl); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rb_set_bg(uint64_t rb, uint32_t g, uint64_t bg) { WGPURenderBundleEncoder e = (WGPURenderBundleEncoder)wf_get_h(rb, WF_H_RBENC); WGPUBindGroup b = (WGPUBindGroup)wf_get_h(bg, WF_H_BG); if (e && b) g_wf_api.wgpuRenderBundleEncoderSetBindGroup(e, g, b, 0u, NULL); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rb_set_vb(uint64_t rb, uint32_t s, uint64_t buf, uint64_t off, uint64_t sz) { WGPURenderBundleEncoder e = (WGPURenderBundleEncoder)wf_get_h(rb, WF_H_RBENC); WGPUBuffer b = (WGPUBuffer)wf_get_h(buf, WF_H_BUF); if (e && b) g_wf_api.wgpuRenderBundleEncoderSetVertexBuffer(e, s, b, off, sz ? sz : WGPU_WHOLE_SIZE); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rb_set_ib(uint64_t rb, uint64_t buf, uint32_t fmt, uint64_t off, uint64_t sz) { WGPURenderBundleEncoder e = (WGPURenderBundleEncoder)wf_get_h(rb, WF_H_RBENC); WGPUBuffer b = (WGPUBuffer)wf_get_h(buf, WF_H_BUF); if (e && b) g_wf_api.wgpuRenderBundleEncoderSetIndexBuffer(e, b, (WGPUIndexFormat)fmt, off, sz ? sz : WGPU_WHOLE_SIZE); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_rb_draw_indexed(uint64_t rb, uint32_t ic, uint32_t inst, uint32_t fi, int32_t bv, uint32_t finst) { WGPURenderBundleEncoder e = (WGPURenderBundleEncoder)wf_get_h(rb, WF_H_RBENC); if (e) g_wf_api.wgpuRenderBundleEncoderDrawIndexed(e, ic, inst, fi, bv, finst); }
/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_rb_finish(uint64_t rb) { WGPURenderBundleEncoder e = (WGPURenderBundleEncoder)wf_get_h(rb, WF_H_RBENC); if (!e) return 0u; WGPURenderBundleDescriptor d = WGPU_RENDER_BUNDLE_DESCRIPTOR_INIT; WGPURenderBundle b = g_wf_api.wgpuRenderBundleEncoderFinish(e, &d); wgpu_ffi_release(rb); return wf_alloc_h(b, WF_H_RBUNDLE); }

/* @derived FD3D11DynamicRHI::Init */ uint64_t wgpu_ffi_begin_compute_pass(uint64_t enc_h) { WGPUCommandEncoder enc = (WGPUCommandEncoder)wf_get_h(enc_h, WF_H_ENC); if (!enc) return 0u; WGPUComputePassDescriptor d = WGPU_COMPUTE_PASS_DESCRIPTOR_INIT; return wf_alloc_h(g_wf_api.wgpuCommandEncoderBeginComputePass(enc, &d), WF_H_CPASS); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_cpass_set_pipeline(uint64_t cp, uint64_t p) { WGPUComputePassEncoder c = (WGPUComputePassEncoder)wf_get_h(cp, WF_H_CPASS); WGPUComputePipeline pl = (WGPUComputePipeline)wf_get_h(p, WF_H_CPIPE); if (c && pl) g_wf_api.wgpuComputePassEncoderSetPipeline(c, pl); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_cpass_set_bg(uint64_t cp, uint32_t g, uint64_t bg) { WGPUComputePassEncoder c = (WGPUComputePassEncoder)wf_get_h(cp, WF_H_CPASS); WGPUBindGroup b = (WGPUBindGroup)wf_get_h(bg, WF_H_BG); if (c && b) g_wf_api.wgpuComputePassEncoderSetBindGroup(c, g, b, 0u, NULL); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_cpass_dispatch(uint64_t cp, uint32_t x, uint32_t y, uint32_t z) { WGPUComputePassEncoder c = (WGPUComputePassEncoder)wf_get_h(cp, WF_H_CPASS); if (c) g_wf_api.wgpuComputePassEncoderDispatchWorkgroups(c, x, y, z); }
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_cpass_end(uint64_t cp) { WGPUComputePassEncoder c = (WGPUComputePassEncoder)wf_get_h(cp, WF_H_CPASS); if (c) { g_wf_api.wgpuComputePassEncoderEnd(c); wgpu_ffi_release(cp); } }

/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_copy_tex_to_tex(uint64_t enc_h, uint64_t src_h, uint32_t smip, uint32_t sz, uint64_t dst_h, uint32_t dmip, uint32_t dz, uint32_t w, uint32_t h, uint32_t d) {
    WGPUCommandEncoder enc = (WGPUCommandEncoder)wf_get_h(enc_h, WF_H_ENC);
    WGPUTexture s = (WGPUTexture)wf_get_h(src_h, WF_H_TEX), t = (WGPUTexture)wf_get_h(dst_h, WF_H_TEX);
    if (!enc || !s || !t) return;
    WGPUTexelCopyTextureInfo si = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT, di = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    si.texture = s; si.mipLevel = smip; si.origin = (WGPUOrigin3D){ 0, 0, sz }; si.aspect = WGPUTextureAspect_All;
    di.texture = t; di.mipLevel = dmip; di.origin = (WGPUOrigin3D){ 0, 0, dz }; di.aspect = WGPUTextureAspect_All;
    WGPUExtent3D ext = { w, h, d ? d : 1u };
    g_wf_api.wgpuCommandEncoderCopyTextureToTexture(enc, &si, &di, &ext);
}
/* @derived FD3D11DynamicRHI::Init */ void wgpu_ffi_copy_tex_to_buf(uint64_t enc_h, uint64_t tex_h, uint64_t buf_h, uint32_t w, uint32_t h, uint32_t d, uint32_t bpr) {
    WGPUCommandEncoder enc = (WGPUCommandEncoder)wf_get_h(enc_h, WF_H_ENC);
    WGPUTexture t = (WGPUTexture)wf_get_h(tex_h, WF_H_TEX); WGPUBuffer b = (WGPUBuffer)wf_get_h(buf_h, WF_H_BUF);
    if (!enc || !t || !b) return;
    WGPUTexelCopyTextureInfo si = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    si.texture = t; si.origin = (WGPUOrigin3D){ 0, 0, 0 }; si.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferInfo di = WGPU_TEXEL_COPY_BUFFER_INFO_INIT;
    di.buffer = b; di.layout.bytesPerRow = bpr; di.layout.rowsPerImage = h;
    WGPUExtent3D ext = { w, h, d ? d : 1u };
    g_wf_api.wgpuCommandEncoderCopyTextureToBuffer(enc, &si, &di, &ext);
}
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_submit_encoder(uint64_t enc_h) {
    WGPUCommandEncoder enc = (WGPUCommandEncoder)wf_get_h(enc_h, WF_H_ENC);
    if (!g_wf_queue || !enc) return -1;
    WGPUCommandBufferDescriptor d = WGPU_COMMAND_BUFFER_DESCRIPTOR_INIT;
    WGPUCommandBuffer cb = g_wf_api.wgpuCommandEncoderFinish(enc, &d);
    wgpu_ffi_release(enc_h);
    if (!cb) return -2;
    g_wf_api.wgpuQueueSubmit(g_wf_queue, 1u, &cb);
    g_wf_waiting = 0u;
    g_wf_api.wgpuCommandBufferRelease(cb);
    return 0;
}

typedef struct { int done; WGPUMapAsyncStatus st; } WfMapSt;
/* @derived FD3D11DynamicRHI::Init */ static void wf_map_cb(WGPUMapAsyncStatus st, WGPUStringView msg, void *ud1, void *ud2) { (void)msg; (void)ud2; WfMapSt *s = (WfMapSt *)ud1; s->st = st; s->done = 1; }
/* @derived FD3D11DynamicRHI::Init */ int32_t wgpu_ffi_readback_buffer(uint64_t buf_h, uint8_t *out, size_t len) {
    WGPUBuffer b = (WGPUBuffer)wf_get_h(buf_h, WF_H_BUF);
    if (!g_wf_dev || !b || !out || !len) return -1;
    WfMapSt st = { 0, WGPUMapAsyncStatus_Success };
    WGPUBufferMapCallbackInfo cbi = WGPU_BUFFER_MAP_CALLBACK_INFO_INIT;
    cbi.mode = WGPUCallbackMode_AllowProcessEvents; cbi.callback = wf_map_cb; cbi.userdata1 = &st;
    g_wf_api.wgpuBufferMapAsync(b, WGPUMapMode_Read, 0u, len, cbi);
    while (!st.done) g_wf_api.wgpuDevicePoll(g_wf_dev, 1u, NULL);
    if (st.st != WGPUMapAsyncStatus_Success) return -2;
    const void *p = g_wf_api.wgpuBufferGetConstMappedRange(b, 0u, len);
    if (!p) { g_wf_api.wgpuBufferUnmap(b); return -3; }
    memcpy(out, p, len); g_wf_api.wgpuBufferUnmap(b);
    return 0;
}

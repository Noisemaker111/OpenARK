/* Dynamic loader for wgpu-native v29 C API (graphics + compute).
 * @derived FD3D11DynamicRHI::Init (ShooterGame.pdb) */
#ifndef OPENARK_WGPU_API_H
#define OPENARK_WGPU_API_H
#define WGPU_PROCS(X) \
    X(CreateInstance,wgpuCreateInstance) X(InstanceRequestAdapter,wgpuInstanceRequestAdapter) X(InstanceCreateSurface,wgpuInstanceCreateSurface) X(InstanceRelease,wgpuInstanceRelease) \
    X(AdapterGetInfo,wgpuAdapterGetInfo) X(AdapterInfoFreeMembers,wgpuAdapterInfoFreeMembers) X(AdapterHasFeature,wgpuAdapterHasFeature) X(AdapterGetLimits,wgpuAdapterGetLimits) X(AdapterRequestDevice,wgpuAdapterRequestDevice) X(AdapterRelease,wgpuAdapterRelease) \
    X(DeviceGetQueue,wgpuDeviceGetQueue) X(DeviceCreateShaderModule,wgpuDeviceCreateShaderModule) X(DeviceCreateBindGroupLayout,wgpuDeviceCreateBindGroupLayout) X(DeviceCreatePipelineLayout,wgpuDeviceCreatePipelineLayout) X(DeviceCreateRenderPipeline,wgpuDeviceCreateRenderPipeline) X(DeviceCreateComputePipeline,wgpuDeviceCreateComputePipeline) X(DeviceCreateBuffer,wgpuDeviceCreateBuffer) X(DeviceCreateTexture,wgpuDeviceCreateTexture) X(DeviceCreateSampler,wgpuDeviceCreateSampler) X(DeviceCreateBindGroup,wgpuDeviceCreateBindGroup) X(DeviceCreateCommandEncoder,wgpuDeviceCreateCommandEncoder) X(DeviceRelease,wgpuDeviceRelease) \
    X(QueueWriteBuffer,wgpuQueueWriteBuffer) X(QueueWriteTexture,wgpuQueueWriteTexture) X(QueueSubmit,wgpuQueueSubmit) X(QueueRelease,wgpuQueueRelease) \
    X(TextureCreateView,wgpuTextureCreateView) X(TextureRelease,wgpuTextureRelease) X(TextureViewRelease,wgpuTextureViewRelease) X(SamplerRelease,wgpuSamplerRelease) \
    X(BufferMapAsync,wgpuBufferMapAsync) X(BufferGetConstMappedRange,wgpuBufferGetConstMappedRange) X(BufferUnmap,wgpuBufferUnmap) X(BufferRelease,wgpuBufferRelease) \
    X(BindGroupLayoutRelease,wgpuBindGroupLayoutRelease) X(BindGroupRelease,wgpuBindGroupRelease) X(PipelineLayoutRelease,wgpuPipelineLayoutRelease) X(RenderPipelineRelease,wgpuRenderPipelineRelease) X(ComputePipelineRelease,wgpuComputePipelineRelease) X(ShaderModuleRelease,wgpuShaderModuleRelease) \
    X(CommandEncoderBeginRenderPass,wgpuCommandEncoderBeginRenderPass) X(CommandEncoderBeginComputePass,wgpuCommandEncoderBeginComputePass) X(CommandEncoderCopyTextureToBuffer,wgpuCommandEncoderCopyTextureToBuffer) X(CommandEncoderCopyTextureToTexture,wgpuCommandEncoderCopyTextureToTexture) X(CommandEncoderFinish,wgpuCommandEncoderFinish) X(CommandEncoderRelease,wgpuCommandEncoderRelease) X(CommandBufferRelease,wgpuCommandBufferRelease) \
    X(RenderPassEncoderSetPipeline,wgpuRenderPassEncoderSetPipeline) X(RenderPassEncoderSetBindGroup,wgpuRenderPassEncoderSetBindGroup) X(RenderPassEncoderSetVertexBuffer,wgpuRenderPassEncoderSetVertexBuffer) X(RenderPassEncoderSetIndexBuffer,wgpuRenderPassEncoderSetIndexBuffer) X(RenderPassEncoderSetViewport,wgpuRenderPassEncoderSetViewport) X(RenderPassEncoderSetScissorRect,wgpuRenderPassEncoderSetScissorRect) X(RenderPassEncoderDraw,wgpuRenderPassEncoderDraw) X(RenderPassEncoderDrawIndexed,wgpuRenderPassEncoderDrawIndexed) X(RenderPassEncoderExecuteBundles,wgpuRenderPassEncoderExecuteBundles) X(RenderPassEncoderEnd,wgpuRenderPassEncoderEnd) X(RenderPassEncoderRelease,wgpuRenderPassEncoderRelease) \
    X(DeviceCreateRenderBundleEncoder,wgpuDeviceCreateRenderBundleEncoder) X(RenderBundleEncoderSetPipeline,wgpuRenderBundleEncoderSetPipeline) X(RenderBundleEncoderSetBindGroup,wgpuRenderBundleEncoderSetBindGroup) X(RenderBundleEncoderSetVertexBuffer,wgpuRenderBundleEncoderSetVertexBuffer) X(RenderBundleEncoderSetIndexBuffer,wgpuRenderBundleEncoderSetIndexBuffer) X(RenderBundleEncoderDrawIndexed,wgpuRenderBundleEncoderDrawIndexed) X(RenderBundleEncoderFinish,wgpuRenderBundleEncoderFinish) X(RenderBundleEncoderRelease,wgpuRenderBundleEncoderRelease) X(RenderBundleRelease,wgpuRenderBundleRelease) \
    X(ComputePassEncoderSetPipeline,wgpuComputePassEncoderSetPipeline) X(ComputePassEncoderSetBindGroup,wgpuComputePassEncoderSetBindGroup) X(ComputePassEncoderDispatchWorkgroups,wgpuComputePassEncoderDispatchWorkgroups) X(ComputePassEncoderEnd,wgpuComputePassEncoderEnd) X(ComputePassEncoderRelease,wgpuComputePassEncoderRelease) \
    X(SurfaceConfigure,wgpuSurfaceConfigure) X(SurfaceGetCurrentTexture,wgpuSurfaceGetCurrentTexture) X(SurfacePresent,wgpuSurfacePresent) X(SurfaceRelease,wgpuSurfaceRelease)
/* @derived FD3D11DynamicRHI::Init (ShooterGame.pdb) */
struct WgpuApiStruct { DynLib lib;
#define DECL_PROC(T, fn) WGPUProc##T fn;
    WGPU_PROCS(DECL_PROC)
#undef DECL_PROC
    ProcDevicePoll wgpuDevicePoll;
};
typedef struct WgpuApiStruct WgpuApi;
static WgpuApi g_api;
/* @derived FD3D11DynamicRHI::Init (ShooterGame.pdb) */
static int load_wgpu_api(void) {
    if (g_api.lib) return 0;
    const char *env_path = getenv("WGPU_NATIVE_LIB"), *home_path = NULL;
    char home_buf[512];
#ifdef _WIN32
    const char *home = getenv("USERPROFILE"), *suffix = "\\.cache\\wgpu-native-win\\lib\\wgpu_native.dll";
#else
    const char *home = getenv("HOME"), *suffix = "/.cache/wgpu-native/lib/libwgpu_native.so";
#endif
    if (home && home[0]) { size_t hl = strlen(home), sl = strlen(suffix); if (hl + sl + 1 < sizeof(home_buf)) { memcpy(home_buf, home, hl); memcpy(home_buf + hl, suffix, sl + 1); home_path = home_buf; } }
    const char *cands[] = { env_path,
#ifdef _WIN32
        "wgpu_native.dll", home_path,
#else
        home_path, "./libwgpu_native.so", "libwgpu_native.so",
#endif
        NULL };
    for (size_t i = 0; i < sizeof(cands) / sizeof(cands[0]); i++) { if (cands[i] && cands[i][0]) { g_api.lib = dyn_open(cands[i]); if (g_api.lib) break; } }
    if (!g_api.lib) return -10;
#define LOAD_PROC(T, fn) g_api.fn = (WGPUProc##T)dyn_sym(g_api.lib, #fn); if (!g_api.fn) return -11;
    WGPU_PROCS(LOAD_PROC)
#undef LOAD_PROC
    g_api.wgpuDevicePoll = (ProcDevicePoll)dyn_sym(g_api.lib, "wgpuDevicePoll");
    return g_api.wgpuDevicePoll ? 0 : -12;
}
#endif

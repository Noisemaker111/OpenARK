/* Thin C11 wgpu-native v29 dynamic-load 3D shim for OpenARK Blood Client (Slice 2).
 * Dynamically loads libwgpu_native.so / wgpu_native.dll at runtime so Blood builds stay
 * hermetic across Linux and Windows without system GPU dev packages.
 * Exposes sky dome + instanced 3D world mesh pipeline with Depth24Plus, per-slot GPU
 * RGBA8 / BC1 / BC3 / BC5 diffuse + normal-map textures + sampler bind groups,
 * tangent-space normal-mapped PBR shading, headless BGRA readback, and Win32 surface hooks. */
#define WGPU_SKIP_DECLARATIONS
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>

static void ark_report_handwritten_once(uint8_t *flag, const char *subsystem, const char *reason) {
    if (*flag) return;
    *flag = 1u;
    fprintf(stderr, "[NOT-1:1][HANDWRITTEN] %s: %s\n", subsystem, reason);
}
static uint8_t g_logged_world_wgsl = 0u;
static uint8_t g_logged_land_wgsl = 0u;
static uint8_t g_logged_ocean_wgsl = 0u;
static uint8_t g_logged_beam_wgsl = 0u;
static uint8_t g_logged_flame_wgsl = 0u;
static uint8_t g_logged_fallback_glow = 0u;
#include <string.h>
#include <math.h>
#include <webgpu/webgpu.h>
#include <webgpu/wgpu.h>
#include "dxbc_wgsl.h"

#ifdef _WIN32
#include <windows.h>
typedef HMODULE DynLib;
static DynLib dyn_open(const char *p) { return LoadLibraryA(p); }
static void *dyn_sym(DynLib l, const char *s) { return (void *)GetProcAddress(l, s); }
#else
#include <dlfcn.h>
typedef void *DynLib;
static DynLib dyn_open(const char *p) { return dlopen(p, RTLD_NOW | RTLD_LOCAL); }
static void *dyn_sym(DynLib l, const char *s) { return dlsym(l, s); }
#endif

typedef WGPUBool (*ProcDevicePoll)(WGPUDevice, WGPUBool, WGPUSubmissionIndex const *);

#define MAX_MESH_SLOTS 1024u
#define LAND_LAYERS 4u
#define MAX_UMG_TEXTURES 256u
#define MAX_UMG_BATCHES 2048u
#define SHADOW_MAP_SIZE 2048u
#define FRAME_UNIFORM_BUF_SIZE 384u

#define SLOT_KIND_WORLD          0u
#define SLOT_KIND_LANDSCAPE      1u
#define SLOT_KIND_OCEAN          2u
#define SLOT_KIND_VIEWMODEL      3u
#define SLOT_KIND_BEAM           4u
#define SLOT_KIND_VIEWMODEL_GLOW 5u
#define SLOT_KIND_PREVIEW        6u

#define ARK_TEX_RGBA8 0u
#define ARK_TEX_BC1   1u
#define ARK_TEX_BC3   2u
#define ARK_TEX_BC5   3u

#define WGPU_PROCS(X) \
    X(CreateInstance, wgpuCreateInstance) \
    X(InstanceRequestAdapter, wgpuInstanceRequestAdapter) \
    X(InstanceCreateSurface, wgpuInstanceCreateSurface) \
    X(InstanceRelease, wgpuInstanceRelease) \
    X(AdapterGetInfo, wgpuAdapterGetInfo) \
    X(AdapterInfoFreeMembers, wgpuAdapterInfoFreeMembers) \
    X(AdapterHasFeature, wgpuAdapterHasFeature) \
    X(AdapterRequestDevice, wgpuAdapterRequestDevice) \
    X(AdapterRelease, wgpuAdapterRelease) \
    X(DeviceGetQueue, wgpuDeviceGetQueue) \
    X(DeviceCreateShaderModule, wgpuDeviceCreateShaderModule) \
    X(DeviceCreateBindGroupLayout, wgpuDeviceCreateBindGroupLayout) \
    X(DeviceCreatePipelineLayout, wgpuDeviceCreatePipelineLayout) \
    X(DeviceCreateRenderPipeline, wgpuDeviceCreateRenderPipeline) \
    X(DeviceCreateBuffer, wgpuDeviceCreateBuffer) \
    X(DeviceCreateTexture, wgpuDeviceCreateTexture) \
    X(DeviceCreateSampler, wgpuDeviceCreateSampler) \
    X(DeviceCreateBindGroup, wgpuDeviceCreateBindGroup) \
    X(DeviceCreateCommandEncoder, wgpuDeviceCreateCommandEncoder) \
    X(DeviceRelease, wgpuDeviceRelease) \
    X(QueueWriteBuffer, wgpuQueueWriteBuffer) \
    X(QueueWriteTexture, wgpuQueueWriteTexture) \
    X(QueueSubmit, wgpuQueueSubmit) \
    X(QueueRelease, wgpuQueueRelease) \
    X(TextureCreateView, wgpuTextureCreateView) \
    X(TextureRelease, wgpuTextureRelease) \
    X(TextureViewRelease, wgpuTextureViewRelease) \
    X(SamplerRelease, wgpuSamplerRelease) \
    X(BufferMapAsync, wgpuBufferMapAsync) \
    X(BufferGetConstMappedRange, wgpuBufferGetConstMappedRange) \
    X(BufferUnmap, wgpuBufferUnmap) \
    X(BufferRelease, wgpuBufferRelease) \
    X(BindGroupLayoutRelease, wgpuBindGroupLayoutRelease) \
    X(BindGroupRelease, wgpuBindGroupRelease) \
    X(PipelineLayoutRelease, wgpuPipelineLayoutRelease) \
    X(RenderPipelineRelease, wgpuRenderPipelineRelease) \
    X(ShaderModuleRelease, wgpuShaderModuleRelease) \
    X(CommandEncoderBeginRenderPass, wgpuCommandEncoderBeginRenderPass) \
    X(CommandEncoderCopyTextureToBuffer, wgpuCommandEncoderCopyTextureToBuffer) \
    X(CommandEncoderFinish, wgpuCommandEncoderFinish) \
    X(CommandEncoderRelease, wgpuCommandEncoderRelease) \
    X(CommandBufferRelease, wgpuCommandBufferRelease) \
    X(RenderPassEncoderSetPipeline, wgpuRenderPassEncoderSetPipeline) \
    X(RenderPassEncoderSetBindGroup, wgpuRenderPassEncoderSetBindGroup) \
    X(RenderPassEncoderSetVertexBuffer, wgpuRenderPassEncoderSetVertexBuffer) \
    X(RenderPassEncoderSetIndexBuffer, wgpuRenderPassEncoderSetIndexBuffer) \
    X(RenderPassEncoderSetViewport, wgpuRenderPassEncoderSetViewport) \
    X(RenderPassEncoderSetScissorRect, wgpuRenderPassEncoderSetScissorRect) \
    X(RenderPassEncoderDraw, wgpuRenderPassEncoderDraw) \
    X(RenderPassEncoderDrawIndexed, wgpuRenderPassEncoderDrawIndexed) \
    X(RenderPassEncoderEnd, wgpuRenderPassEncoderEnd) \
    X(RenderPassEncoderRelease, wgpuRenderPassEncoderRelease) \
    X(SurfaceConfigure, wgpuSurfaceConfigure) \
    X(SurfaceGetCurrentTexture, wgpuSurfaceGetCurrentTexture) \
    X(SurfacePresent, wgpuSurfacePresent) \
    X(SurfaceRelease, wgpuSurfaceRelease)

typedef struct {
    DynLib lib;
#define DECL_PROC(T, fn) WGPUProc##T fn;
    WGPU_PROCS(DECL_PROC)
#undef DECL_PROC
    ProcDevicePoll wgpuDevicePoll;
} WgpuApi;

static WgpuApi g_api;

static int load_wgpu_api(void) {
    if (g_api.lib) return 0;
    const char *env_path = getenv("WGPU_NATIVE_LIB");
    char home_buf[512];
    const char *home_path = NULL;
#ifdef _WIN32
    const char *home = getenv("USERPROFILE");
    const char *suffix = "\\.cache\\wgpu-native-win\\lib\\wgpu_native.dll";
#else
    const char *home = getenv("HOME");
    const char *suffix = "/.cache/wgpu-native/lib/libwgpu_native.so";
#endif
    if (home && home[0]) {
        size_t hl = strlen(home);
        size_t sl = strlen(suffix);
        if (hl + sl + 1 < sizeof(home_buf)) {
            memcpy(home_buf, home, hl);
            memcpy(home_buf + hl, suffix, sl + 1);
            home_path = home_buf;
        }
    }
    const char *candidates[] = {
        env_path,
#ifdef _WIN32
        "wgpu_native.dll",
        home_path,
#else
        home_path,
        "./libwgpu_native.so",
        "libwgpu_native.so",
#endif
        NULL
    };
    for (int i = 0; i < (int)(sizeof(candidates) / sizeof(candidates[0])); i++) {
        if (!candidates[i] || !candidates[i][0]) continue;
        g_api.lib = dyn_open(candidates[i]);
        if (g_api.lib) break;
    }
    if (!g_api.lib) return -10;
#define LOAD_PROC(T, fn) \
    g_api.fn = (WGPUProc##T)dyn_sym(g_api.lib, #fn); \
    if (!g_api.fn) return -11;
    WGPU_PROCS(LOAD_PROC)
#undef LOAD_PROC
    g_api.wgpuDevicePoll = (ProcDevicePoll)dyn_sym(g_api.lib, "wgpuDevicePoll");
    if (!g_api.wgpuDevicePoll) return -12;
    return 0;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPS, TDynamicSkyLightDiffusePS, FPostProcessTonemapPS0
 * Pure vertex/depth adapter for 2048x2048 shadow map pass (zero lighting math). */
static const char *ARK_DEPTH_ADAPTER_WGSL =
    "struct FrameData {\n"
    "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
    "};\n"
    "struct MatData { flags: vec4<f32>, tuning: vec4<f32>, emis: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> u: FrameData;\n"
    "@group(1) @binding(0) var t_diff: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_norm: texture_2d<f32>;\n"
    "@group(1) @binding(2) var s_lin: sampler;\n"
    "@group(1) @binding(3) var<uniform> mat: MatData;\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>,\n"
    "};\n"
    "struct SOut { @builtin(position) clip: vec4<f32>, @location(0) uv: vec2<f32>, };\n"
    "@vertex fn vs_depth(v: VIn) -> SOut {\n"
    "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  return SOut(u.proj_sh * vec4<f32>(wp, 1.0), v.uv);\n"
    "}\n"
    "@fragment fn fs_depth(f: SOut) { let _a = textureSample(t_diff, s_lin, f.uv).a; _ = _a; }\n";

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPS, TDynamicSkyLightDiffusePS, FPostProcessTonemapPS0
 * Pure UE 4.5 4-MRT G-buffer geometry/texture pack (zero lighting/fog/tonemapping math). */
static const char *ARK_GBUF_WORLD_WGSL =
    "struct FrameData {\n"
    "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
    "};\n"
    "struct MatData { flags: vec4<f32>, tuning: vec4<f32>, emis: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> u: FrameData;\n"
    "@group(0) @binding(1) var t_dep: texture_depth_2d;\n"
    "@group(0) @binding(2) var s_cmp: sampler_comparison;\n"
    "@group(1) @binding(0) var t_diff: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_norm: texture_2d<f32>;\n"
    "@group(1) @binding(2) var s_lin: sampler;\n"
    "@group(1) @binding(3) var<uniform> mat: MatData;\n"
    "struct GOut {\n"
    "  @location(0) rt0_nrm: vec4<f32>, @location(1) rt1_alb: vec4<f32>,\n"
    "  @location(2) rt2_msk: vec4<f32>, @location(3) rt3_dir: vec4<f32>,\n"
    "};\n"
    "struct BOut { @builtin(position) clip: vec4<f32>, @location(0) ndc: vec2<f32>, };\n"
    "@vertex fn vs_backdrop(@builtin(vertex_index) vid: u32) -> BOut {\n"
    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
    "  let xy = p[vid];\n"
    "  return BOut(vec4<f32>(xy, 1.0, 1.0), xy);\n"
    "}\n"
    "@fragment fn fs_backdrop(f: BOut) -> GOut {\n"
    "  let w = u.inv_vp * vec4<f32>(f.ndc, 1.0, 1.0);\n"
    "  let d = normalize(w.xyz / w.w - u.cam_pos.xyz);\n"
    "  let hz_t = sqrt(sqrt(clamp(d.y, 0.0, 1.0)));\n"
    "  let sky_rgb = mix(u.horizon_col.rgb * u.atmo_params.x, u.zenith_col.rgb * u.atmo_params.yzw, hz_t);\n"
    "  return GOut(vec4<f32>(0.5, 1.0, 0.5, 1.0), vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(sky_rgb, 1.0));\n"
    "}\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>,\n"
    "};\n"
    "struct VOut {\n"
    "  @builtin(position) clip: vec4<f32>, @location(0) wp: vec3<f32>, @location(1) wn: vec3<f32>,\n"
    "  @location(2) wt: vec4<f32>, @location(3) uv: vec2<f32>, @location(4) col: vec3<f32>,\n"
    "};\n"
    "@vertex fn vs_gbuf_world(v: VIn) -> VOut {\n"
    "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  let wn = normalize(vec3<f32>(dot(v.r0.xyz, v.normal), dot(v.r1.xyz, v.normal), dot(v.r2.xyz, v.normal)));\n"
    "  let wt = normalize(vec3<f32>(dot(v.r0.xyz, v.tangent.xyz), dot(v.r1.xyz, v.tangent.xyz), dot(v.r2.xyz, v.tangent.xyz)));\n"
    "  return VOut(u.vp * vec4<f32>(wp, 1.0), wp, wn, vec4<f32>(wt, v.tangent.w), v.uv, v.color * v.tint.rgb);\n"
    "}\n"
    "@fragment fn fs_gbuf_world(f: VOut) -> GOut {\n"
    "  let ds = textureSample(t_diff, s_lin, f.uv);\n"
    "  let has_d = clamp(mat.flags.x, 0.0, 1.0);\n"
    "  let has_n = clamp(mat.flags.y, 0.0, 1.0);\n"
    "  let diff_lin = mix(f.col, ds.rgb * ds.rgb * f.col, has_d);\n"
    "  let ns = textureSample(t_norm, s_lin, f.uv).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let n_base = normalize(f.wn);\n"
    "  let t_vec = normalize(f.wt.xyz);\n"
    "  let b_vec = cross(n_base, t_vec) * f.wt.w;\n"
    "  let nz = sqrt(max(1.0 - dot(ns, ns), 0.0));\n"
    "  let wn = normalize(mix(n_base, normalize(t_vec * ns.x + b_vec * ns.y + n_base * nz), has_n));\n"
    "  let em_mask = mix(1.0, ds.a, clamp(mat.emis.a, 0.0, 1.0));\n"
    "  let em = mat.emis.rgb * mat.tuning.z * em_mask * diff_lin;\n"
    "  return GOut(vec4<f32>(wn * 0.5 + vec3<f32>(0.5), mat.flags.w), vec4<f32>(diff_lin, 1.0), vec4<f32>(0.0, mat.tuning.x, 0.0, mat.tuning.w), vec4<f32>(em, 1.0));\n"
    "}\n"
    "@fragment fn fs_gbuf_beam(f: VOut) -> @location(3) vec4<f32> {\n"
    "  let ds = textureSample(t_diff, s_lin, f.uv);\n"
    "  let rgb = ds.rgb * ds.rgb * mat.emis.rgb * f.col * mat.tuning.z;\n"
    "  return vec4<f32>(rgb, clamp(ds.a * mat.flags.w, 0.0, 1.0));\n"
    "}\n";

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPS, TDynamicSkyLightDiffusePS
 * Pure UE 4.5 Landscape splatmap G-buffer pack (zero lighting/fog/tonemapping math). */
static const char *ARK_GBUF_LAND_WGSL =
    "struct FrameData {\n"
    "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
    "};\n"
    "struct LandData { p0: vec4<f32>, p1: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> u: FrameData;\n"
    "@group(0) @binding(1) var t_dep: texture_depth_2d;\n"
    "@group(0) @binding(2) var s_cmp: sampler_comparison;\n"
    "@group(1) @binding(0) var t_splat: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_d0: texture_2d<f32>;\n"
    "@group(1) @binding(2) var t_d1: texture_2d<f32>;\n"
    "@group(1) @binding(3) var t_d2: texture_2d<f32>;\n"
    "@group(1) @binding(4) var t_d3: texture_2d<f32>;\n"
    "@group(1) @binding(5) var t_n0: texture_2d<f32>;\n"
    "@group(1) @binding(6) var t_n1: texture_2d<f32>;\n"
    "@group(1) @binding(7) var t_n2: texture_2d<f32>;\n"
    "@group(1) @binding(8) var t_n3: texture_2d<f32>;\n"
    "@group(1) @binding(9) var s_rep: sampler;\n"
    "@group(1) @binding(10) var s_clp: sampler;\n"
    "@group(1) @binding(11) var<uniform> lp: LandData;\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>,\n"
    "};\n"
    "struct LOut { @builtin(position) clip: vec4<f32>, @location(0) wp: vec3<f32>, @location(1) wn: vec3<f32>, @location(2) uv: vec2<f32>, };\n"
    "struct GOut {\n"
    "  @location(0) rt0_nrm: vec4<f32>, @location(1) rt1_alb: vec4<f32>,\n"
    "  @location(2) rt2_msk: vec4<f32>, @location(3) rt3_dir: vec4<f32>,\n"
    "};\n"
    "@vertex fn vs_gbuf_land(v: VIn) -> LOut {\n"
    "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  let wn = normalize(vec3<f32>(dot(v.r0.xyz, v.normal), dot(v.r1.xyz, v.normal), dot(v.r2.xyz, v.normal)));\n"
    "  return LOut(u.vp * vec4<f32>(wp, 1.0), wp, wn, v.uv);\n"
    "}\n"
    "@fragment fn fs_gbuf_land(f: LOut) -> GOut {\n"
    "  let w = textureSample(t_splat, s_clp, f.uv);\n"
    "  let nw = w / max(w.r + w.g + w.b + w.a, 1.0);\n"
    "  let tuv = f.wp.xz * lp.p0.y;\n"
    "  let alb = textureSample(t_d0, s_rep, tuv).rgb * nw.r + textureSample(t_d1, s_rep, tuv).rgb * nw.g\n"
    "          + textureSample(t_d2, s_rep, tuv).rgb * nw.b + textureSample(t_d3, s_rep, tuv).rgb * nw.a;\n"
    "  let nxy = (textureSample(t_n0, s_rep, tuv).xy * nw.r + textureSample(t_n1, s_rep, tuv).xy * nw.g\n"
    "           + textureSample(t_n2, s_rep, tuv).xy * nw.b + textureSample(t_n3, s_rep, tuv).xy * nw.a) * 2.0 - vec2<f32>(1.0);\n"
    "  let wn = normalize(f.wn + vec3<f32>(nxy.x, 0.0, nxy.y));\n"
    "  return GOut(vec4<f32>(wn * 0.5 + vec3<f32>(0.5), 1.0), vec4<f32>(alb * alb, 1.0), vec4<f32>(0.0, 0.5, 0.0, 0.1), vec4<f32>(0.0, 0.0, 0.0, 1.0));\n"
    "}\n";

/* @derived Engine/Content/Functions/Engine_MaterialFunctions02/ExampleContent/Textures/water_n.uasset
 * Pure UE 4.5 Ocean G-buffer pack (real animated water_n normals + depth-aware water tint).
 * Real GGX sun sparkles, Fresnel, and sky irradiance run in transpiled DXBC TDeferredLightPS + TDynamicSkyLightDiffusePS. */
static const char *ARK_GBUF_OCEAN_WGSL =
    "struct FrameData {\n"
    "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
    "};\n"
    "struct MatData { flags: vec4<f32>, tuning: vec4<f32>, emis: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> u: FrameData;\n"
    "@group(0) @binding(1) var t_dep: texture_depth_2d;\n"
    "@group(0) @binding(2) var s_cmp: sampler_comparison;\n"
    "@group(1) @binding(0) var t_diff: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_norm: texture_2d<f32>;\n"
    "@group(1) @binding(2) var s_lin: sampler;\n"
    "@group(1) @binding(3) var<uniform> mat: MatData;\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>,\n"
    "};\n"
    "struct OOut { @builtin(position) clip: vec4<f32>, @location(0) wp: vec3<f32>, @location(1) depth_m: f32, };\n"
    "@vertex fn vs_gbuf_ocean(v: VIn) -> OOut {\n"
    "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  return OOut(u.vp * vec4<f32>(wp, 1.0), wp, v.color.r);\n"
    "}\n"
    "struct GOut {\n"
    "  @location(0) rt0_nrm: vec4<f32>, @location(1) rt1_alb: vec4<f32>,\n"
    "  @location(2) rt2_msk: vec4<f32>, @location(3) rt3_dir: vec4<f32>,\n"
    "};\n"
    "@fragment fn fs_gbuf_ocean(f: OOut) -> GOut {\n"
    "  let tm = u.sun_dir.w;\n"
    "  let uv1 = f.wp.xz * mat.flags.x + vec2<f32>(tm * mat.flags.z, tm * mat.flags.w);\n"
    "  let uv2 = f.wp.xz * mat.flags.y + vec2<f32>(-tm * mat.flags.w, tm * mat.flags.z);\n"
    "  let n1 = textureSample(t_norm, s_lin, uv1).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let n2 = textureSample(t_norm, s_lin, uv2).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let nxy = (n1 + n2) * mat.tuning.y;\n"
    "  let wn = normalize(vec3<f32>(nxy.x, 1.0, nxy.y));\n"
    "  let t = clamp(f.depth_m, 0.0, 1.0);\n"
    "  let alb = mix(mat.emis.rgb, u.uw_tint.rgb, t);\n"
    "  let alpha = clamp(t + mat.emis.a, 0.0, mat.tuning.z);\n"
    "  return GOut(vec4<f32>(wn * 0.5 + vec3<f32>(0.5), mat.tuning.x), vec4<f32>(alb, alpha), vec4<f32>(0.0, mat.tuning.z, 0.0, mat.tuning.w), vec4<f32>(0.0, 0.0, 0.0, alpha));\n"
    "}\n";

/* Slate/UMG UI shaders (TSlateElementPSDefault/Font/DistanceFieldFont/Border) are extracted
 * and transpiled to WGSL at runtime from Engine/GlobalShaderCache-PCD3D_SM5.bin by c/dxbc_wgsl.c. */

/* PanelBackgroundAnimation.uasset UI material shader (TSlateMaterialShaderPSDefaultfalse ps_5_0 DXBC)
 * is extracted and transpiled to WGSL at runtime by c/dxbc_wgsl.c. */

typedef struct {
    WGPUTexture tex;
    WGPUTextureView view;
    WGPUBindGroup bg;
    uint8_t active;
} UmgTexSlot;

typedef struct {
    WGPUBuffer vbo;
    WGPUBuffer ibo;
    uint64_t vbo_cap;
    uint64_t ibo_cap;
    uint32_t index_count;
    uint32_t tex_slot;
    uint32_t shader_kind;
    uint32_t clip_x;
    uint32_t clip_y;
    uint32_t clip_w;
    uint32_t clip_h;
} UmgBatch;

typedef struct {
    float flags[4];       /* has_diffuse, has_normal, alpha_cutoff, roughness */
    float tuning[4];      /* spec_strength, normal_strength, emissive_boost, pad */
    float emissive_col[4]; /* r, g, b, use_alpha_mask */
} MatUniformData;

typedef struct {
    float p0[4]; /* sea_y_m, detail_scale, macro_scale, normal_strength */
    float p1[4]; /* has_splat, 0, 0, 0 */
} LandUniformData;

typedef struct {
    uint32_t main_draw_calls;
    uint32_t shadow_draw_calls;
    uint32_t total_draw_calls;
    uint32_t visible_slots;
    uint32_t culled_slots;
    uint32_t total_active_slots;
    uint64_t drawn_instances;
    uint64_t drawn_triangles;
} FrameStats;

typedef struct {
    float nx, ny, nz, d;
} CFrustumPlane;

typedef struct {
    CFrustumPlane p[6];
} CFrustum;

typedef struct {
    WGPUBuffer vbo;
    WGPUBuffer ibo;
    WGPUBuffer inst_buf;
    WGPUTexture diff_tex;
    WGPUTextureView diff_view;
    WGPUTexture norm_tex;
    WGPUTextureView norm_view;
    WGPUBuffer mat_buf;
    WGPUBindGroup mat_bg;
    MatUniformData mat_data;
    float bounds_min[3];
    float bounds_max[3];
    uint32_t index_count;
    uint32_t instance_count;
    uint8_t active;
    uint8_t has_bounds;
    uint8_t slot_kind; /* 0=world, 1=landscape, 2=ocean, 3=viewmodel */
} MeshSlot;

typedef struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUShaderModule shadow_shader;
    WGPUShaderModule shader;
    WGPUShaderModule land_shader;
    WGPUShaderModule ocean_shader;
    WGPUShaderModule umg_shader;
    WGPUShaderModule umg_sdf_shader;
    WGPUShaderModule umg_font_shader;
    WGPUShaderModule umg_border_shader;
    WGPUShaderModule umg_panel_bg_shader;
    WGPUShaderModule def_light_shader;
    WGPUShaderModule skylight_shader;
    WGPUShaderModule tonemap_shader;
    WGPUBindGroupLayout shadow_frame_bgl;
    WGPUBindGroupLayout def_light_bgl;
    WGPUBindGroupLayout skylight_bgl;
    WGPUBindGroupLayout tonemap_bgl;
    WGPUBindGroupLayout frame_bgl;
    WGPUBindGroupLayout mat_bgl;
    WGPUBindGroupLayout land_bgl;
    WGPUBindGroupLayout umg_bgl;
    WGPUBindGroupLayout umg_panel_bg_bgl;
    WGPUPipelineLayout shadow_pipe_layout;
    WGPUPipelineLayout sky_pipe_layout;
    WGPUPipelineLayout world_pipe_layout;
    WGPUPipelineLayout land_pipe_layout;
    WGPUPipelineLayout ocean_pipe_layout;
    WGPUPipelineLayout umg_pipe_layout;
    WGPUPipelineLayout umg_panel_bg_pipe_layout;
    WGPUPipelineLayout def_light_pipe_layout;
    WGPUPipelineLayout skylight_pipe_layout;
    WGPUPipelineLayout tonemap_pipe_layout;
    WGPURenderPipeline shadow_pipeline;
    WGPURenderPipeline sky_pipeline;
    WGPURenderPipeline world_pipeline;
    WGPURenderPipeline land_pipeline;
    WGPURenderPipeline ocean_pipeline;
    WGPURenderPipeline beam_pipeline;
    WGPURenderPipeline flame_pipeline;
    WGPURenderPipeline umg_pipeline;
    WGPURenderPipeline umg_sdf_pipeline;
    WGPURenderPipeline umg_font_pipeline;
    WGPURenderPipeline umg_border_pipeline;
    WGPURenderPipeline umg_panel_bg_pipeline;
    WGPURenderPipeline def_light_pipeline;
    WGPURenderPipeline skylight_pipeline;
    WGPURenderPipeline tonemap_pipeline;
    WGPURenderPipeline tonemap_preview_pipeline;
    WGPUBuffer def_light_cb0, def_light_cb1;
    WGPUBuffer skylight_cb0, skylight_cb1;
    WGPUBuffer tonemap_cb0, tonemap_cb1;
    WGPUTexture lut_3d_tex;
    WGPUTextureView lut_3d_view;
    WGPUTexture gbuf_nrm_tex, gbuf_alb_tex, gbuf_msk_tex, gbuf_dir_tex, hdr_sky_tex;
    WGPUTextureView gbuf_nrm_view, gbuf_alb_view, gbuf_msk_view, gbuf_dir_view, hdr_sky_view;
    WGPUBindGroup def_light_bg;
    WGPUBindGroup skylight_bg;
    WGPUBindGroup tonemap_bg;
    WGPUBuffer umg_cb0_buf;
    WGPUBuffer uniform_buf;
    WGPUBuffer identity_inst_buf;
    WGPUBuffer readback_buf;
    WGPUSampler linear_sampler;
    WGPUSampler clamp_sampler;
    WGPUSampler shadow_sampler;
    WGPUTexture shadow_tex;
    WGPUTextureView shadow_view;
    WGPUBindGroup shadow_frame_bg;
    WGPUTexture default_white_tex;
    WGPUTextureView default_white_view;
    WGPUTexture default_norm_tex;
    WGPUTextureView default_norm_view;
    WGPUBuffer default_mat_buf;
    WGPUBindGroup default_mat_bg;
    /* Landscape multi-layer splatmap resources */
    WGPUTexture land_splat_tex;
    WGPUTextureView land_splat_view;
    WGPUTexture land_diff_tex[LAND_LAYERS];
    WGPUTextureView land_diff_view[LAND_LAYERS];
    WGPUTexture land_norm_tex[LAND_LAYERS];
    WGPUTextureView land_norm_view[LAND_LAYERS];
    WGPUBuffer land_uni_buf;
    WGPUBindGroup land_bg;
    LandUniformData land_data;
    /* Real cooked UE4 UMG WidgetBlueprint + UFont SDF 2D UI resources (Hub, Inventory, AND PlayerHUDNew_C) */
    UmgTexSlot umg_textures[MAX_UMG_TEXTURES];
    UmgBatch umg_batches[MAX_UMG_BATCHES];
    uint32_t umg_batch_count;
    uint32_t umg_enabled;
    /* Real cooked PanelBackgroundAnimation material shader resources (Big_Background, T_UI_PackedNoise, T_UI_HexPack) */
    WGPUTexture umg_pba_tex[3];
    WGPUTextureView umg_pba_view[3];
    WGPUBuffer umg_pba_cb0;
    WGPUBuffer umg_pba_cb1;
    WGPUBuffer umg_pba_cb2;
    WGPUBindGroup umg_pba_bg;
    uint8_t umg_pba_ready;
    uint8_t umg_pba_dxbc_loaded;
    /* Real cooked 3D Survivor CharacterViewPanel preview viewport resources */
    WGPUBuffer preview_uniform_buf;
    WGPUBindGroup preview_frame_bg;
    uint32_t preview_enabled;
    float preview_vp[4]; /* x, y, w, h in pixels */
    WGPUTexture color_tex, depth_tex;
    WGPUTextureView color_view, depth_view;
    WGPUBindGroup frame_bg;
    WGPUSurface surface;
    MeshSlot meshes[MAX_MESH_SLOTS];
    FrameStats last_stats;
    uint32_t max_slot_used;
    uint32_t width, height;
    uint64_t readback_size;
    int32_t has_bc;
    char adapter_name[256];
} HostState;

static HostState g_host;

static WGPUStringView sv(const char *s) {
    WGPUStringView out = { s, s ? strlen(s) : 0 };
    return out;
}

static uint32_t align256(uint32_t n) { return (n + 255u) & ~255u; }

typedef struct { WGPUAdapter adapter; int done; } AdapterReq;
static void on_adapter(WGPURequestAdapterStatus status, WGPUAdapter adapter, WGPUStringView msg, void *u1, void *u2) {
    (void)msg; (void)u2;
    AdapterReq *r = (AdapterReq *)u1;
    r->adapter = (status == WGPURequestAdapterStatus_Success) ? adapter : NULL;
    r->done = 1;
}

typedef struct { WGPUDevice device; int done; } DeviceReq;
static void on_device(WGPURequestDeviceStatus status, WGPUDevice device, WGPUStringView msg, void *u1, void *u2) {
    (void)msg; (void)u2;
    DeviceReq *r = (DeviceReq *)u1;
    r->device = (status == WGPURequestDeviceStatus_Success) ? device : NULL;
    r->done = 1;
}

typedef struct { int status; int done; } MapReq;
static void on_map(WGPUMapAsyncStatus status, WGPUStringView msg, void *u1, void *u2) {
    (void)msg; (void)u2;
    MapReq *r = (MapReq *)u1;
    r->status = (status == WGPUMapAsyncStatus_Success) ? 0 : -1;
    r->done = 1;
}

static void init_default_mat_data(MatUniformData *m) {
    m->flags[0] = 0.0f;  /* has_diffuse */
    m->flags[1] = 0.0f;  /* has_normal */
    m->flags[2] = 0.0f;  /* alpha_cutoff */
    m->flags[3] = 0.62f; /* roughness */
    m->tuning[0] = 0.50f; /* UE4 dielectric Specular */
    m->tuning[1] = 1.0f;  /* normal_strength */
    m->tuning[2] = 0.0f;  /* emissive_boost */
    m->tuning[3] = 0.1f;  /* MSM_DefaultLit GBufferB.w */
    m->emissive_col[0] = 1.0f;
    m->emissive_col[1] = 1.0f;
    m->emissive_col[2] = 1.0f;
    m->emissive_col[3] = 0.0f; /* 0=albedo*boost, 1=emissive_col*diff.a*boost */
}

static int32_t rebuild_slot_mat_bg(MeshSlot *ms) {
    if (!g_host.device || !g_host.mat_bgl) return -1;
    if (!ms->mat_buf) {
        WGPUBufferDescriptor mbd = WGPU_BUFFER_DESCRIPTOR_INIT;
        mbd.size = sizeof(MatUniformData);
        mbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        ms->mat_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &mbd);
        if (!ms->mat_buf) return -2;
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->mat_buf, 0, &ms->mat_data, sizeof(MatUniformData));

    if (ms->mat_bg) {
        g_api.wgpuBindGroupRelease(ms->mat_bg);
        ms->mat_bg = NULL;
    }
    WGPUBindGroupEntry entries[4] = {
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
    };
    entries[0].binding = 0;
    entries[0].textureView = ms->diff_view ? ms->diff_view : g_host.default_white_view;
    entries[1].binding = 1;
    entries[1].textureView = ms->norm_view ? ms->norm_view : g_host.default_norm_view;
    entries[2].binding = 2;
    entries[2].sampler = g_host.linear_sampler;
    entries[3].binding = 3;
    entries[3].buffer = ms->mat_buf;
    entries[3].offset = 0;
    entries[3].size = sizeof(MatUniformData);

    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.mat_bgl;
    bgd.entryCount = 4;
    bgd.entries = entries;
    ms->mat_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    return ms->mat_bg ? 0 : -3;
}

static int32_t rebuild_landscape_bg(void) {
    if (!g_host.device || !g_host.land_bgl || !g_host.land_uni_buf) return -1;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.land_uni_buf, 0, &g_host.land_data, sizeof(LandUniformData));
    if (g_host.land_bg) {
        g_api.wgpuBindGroupRelease(g_host.land_bg);
        g_host.land_bg = NULL;
    }
    WGPUBindGroupEntry e[12];
    for (uint32_t i = 0; i < 12u; i++) {
        WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT;
        e[i] = init;
        e[i].binding = i;
    }
    e[0].textureView = g_host.land_splat_view ? g_host.land_splat_view : g_host.default_white_view;
    for (uint32_t i = 0; i < LAND_LAYERS; i++) {
        e[1u + i].textureView = g_host.land_diff_view[i] ? g_host.land_diff_view[i] : g_host.default_white_view;
        e[5u + i].textureView = g_host.land_norm_view[i] ? g_host.land_norm_view[i] : g_host.default_norm_view;
    }
    e[9].sampler = g_host.linear_sampler;
    e[10].sampler = g_host.clamp_sampler;
    e[11].buffer = g_host.land_uni_buf;
    e[11].offset = 0;
    e[11].size = sizeof(LandUniformData);

    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.land_bgl;
    bgd.entryCount = 12;
    bgd.entries = e;
    g_host.land_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    return g_host.land_bg ? 0 : -2;
}

static int32_t create_gpu_texture_2d(
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len,
    WGPUTexture *out_tex,
    WGPUTextureView *out_view
) {
    if (!g_host.device || !pixels || width == 0 || height == 0) return -1;
    WGPUTextureFormat wfmt = WGPUTextureFormat_RGBA8Unorm;
    uint32_t bpr = 0;
    uint32_t rows = height;
    size_t expected = 0;

    if (fmt_code == ARK_TEX_RGBA8) {
        wfmt = WGPUTextureFormat_RGBA8Unorm;
        bpr = width * 4u;
        rows = height;
        expected = (size_t)bpr * (size_t)rows;
    } else if (fmt_code == ARK_TEX_BC1) {
        if (!g_host.has_bc || (width & 3u) != 0 || (height & 3u) != 0) return -2;
        wfmt = WGPUTextureFormat_BC1RGBAUnorm;
        bpr = ((width + 3u) / 4u) * 8u;
        rows = (height + 3u) / 4u;
        expected = (size_t)bpr * (size_t)rows;
    } else if (fmt_code == ARK_TEX_BC3) {
        if (!g_host.has_bc || (width & 3u) != 0 || (height & 3u) != 0) return -2;
        wfmt = WGPUTextureFormat_BC3RGBAUnorm;
        bpr = ((width + 3u) / 4u) * 16u;
        rows = (height + 3u) / 4u;
        expected = (size_t)bpr * (size_t)rows;
    } else if (fmt_code == ARK_TEX_BC5) {
        if (!g_host.has_bc || (width & 3u) != 0 || (height & 3u) != 0) return -2;
        wfmt = WGPUTextureFormat_BC5RGUnorm;
        bpr = ((width + 3u) / 4u) * 16u;
        rows = (height + 3u) / 4u;
        expected = (size_t)bpr * (size_t)rows;
    } else {
        return -3;
    }
    if (len < expected) return -4;

    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ width, height, 1 };
    td.mipLevelCount = 1;
    td.sampleCount = 1;
    td.dimension = WGPUTextureDimension_2D;
    td.format = wfmt;
    td.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
    WGPUTexture tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (!tex) return -5;
    WGPUTextureView view = g_api.wgpuTextureCreateView(tex, NULL);
    if (!view) {
        g_api.wgpuTextureRelease(tex);
        return -6;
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

    *out_tex = tex;
    *out_view = view;
    return 0;
}

static void release_mesh_slot(uint32_t slot) {
    if (slot >= MAX_MESH_SLOTS) return;
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->vbo) g_api.wgpuBufferRelease(ms->vbo);
    if (ms->ibo) g_api.wgpuBufferRelease(ms->ibo);
    if (ms->inst_buf) g_api.wgpuBufferRelease(ms->inst_buf);
    if (ms->mat_bg) g_api.wgpuBindGroupRelease(ms->mat_bg);
    if (ms->mat_buf) g_api.wgpuBufferRelease(ms->mat_buf);
    if (ms->diff_view) g_api.wgpuTextureViewRelease(ms->diff_view);
    if (ms->diff_tex) g_api.wgpuTextureRelease(ms->diff_tex);
    if (ms->norm_view) g_api.wgpuTextureViewRelease(ms->norm_view);
    if (ms->norm_tex) g_api.wgpuTextureRelease(ms->norm_tex);
    memset(ms, 0, sizeof(*ms));
    init_default_mat_data(&ms->mat_data);
}

static void release_render_targets(void) {
    if (g_host.tonemap_bg) { g_api.wgpuBindGroupRelease(g_host.tonemap_bg); g_host.tonemap_bg = NULL; }
    if (g_host.def_light_bg) { g_api.wgpuBindGroupRelease(g_host.def_light_bg); g_host.def_light_bg = NULL; }
    if (g_host.skylight_bg) { g_api.wgpuBindGroupRelease(g_host.skylight_bg); g_host.skylight_bg = NULL; }
    if (g_host.hdr_sky_view) { g_api.wgpuTextureViewRelease(g_host.hdr_sky_view); g_host.hdr_sky_view = NULL; }
    if (g_host.hdr_sky_tex) { g_api.wgpuTextureRelease(g_host.hdr_sky_tex); g_host.hdr_sky_tex = NULL; }
    if (g_host.gbuf_dir_view) { g_api.wgpuTextureViewRelease(g_host.gbuf_dir_view); g_host.gbuf_dir_view = NULL; }
    if (g_host.gbuf_dir_tex) { g_api.wgpuTextureRelease(g_host.gbuf_dir_tex); g_host.gbuf_dir_tex = NULL; }
    if (g_host.gbuf_msk_view) { g_api.wgpuTextureViewRelease(g_host.gbuf_msk_view); g_host.gbuf_msk_view = NULL; }
    if (g_host.gbuf_msk_tex) { g_api.wgpuTextureRelease(g_host.gbuf_msk_tex); g_host.gbuf_msk_tex = NULL; }
    if (g_host.gbuf_alb_view) { g_api.wgpuTextureViewRelease(g_host.gbuf_alb_view); g_host.gbuf_alb_view = NULL; }
    if (g_host.gbuf_alb_tex) { g_api.wgpuTextureRelease(g_host.gbuf_alb_tex); g_host.gbuf_alb_tex = NULL; }
    if (g_host.gbuf_nrm_view) { g_api.wgpuTextureViewRelease(g_host.gbuf_nrm_view); g_host.gbuf_nrm_view = NULL; }
    if (g_host.gbuf_nrm_tex) { g_api.wgpuTextureRelease(g_host.gbuf_nrm_tex); g_host.gbuf_nrm_tex = NULL; }
    if (g_host.readback_buf) { g_api.wgpuBufferRelease(g_host.readback_buf); g_host.readback_buf = NULL; }
    if (g_host.depth_view) { g_api.wgpuTextureViewRelease(g_host.depth_view); g_host.depth_view = NULL; }
    if (g_host.depth_tex) { g_api.wgpuTextureRelease(g_host.depth_tex); g_host.depth_tex = NULL; }
    if (g_host.color_view) { g_api.wgpuTextureViewRelease(g_host.color_view); g_host.color_view = NULL; }
    if (g_host.color_tex) { g_api.wgpuTextureRelease(g_host.color_tex); g_host.color_tex = NULL; }
    g_host.readback_size = 0;
}

static int32_t create_render_targets(uint32_t width, uint32_t height) {
    release_render_targets();
    g_host.width = width;
    g_host.height = height;

    WGPUTextureDescriptor ctd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    ctd.size = (WGPUExtent3D){ width, height, 1 };
    ctd.mipLevelCount = 1;
    ctd.sampleCount = 1;
    ctd.dimension = WGPUTextureDimension_2D;
    ctd.format = WGPUTextureFormat_BGRA8Unorm;
    ctd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_CopySrc;
    g_host.color_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &ctd);
    if (!g_host.color_tex) return -7;
    g_host.color_view = g_api.wgpuTextureCreateView(g_host.color_tex, NULL);

    WGPUTextureDescriptor dtd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    dtd.size = (WGPUExtent3D){ width, height, 1 };
    dtd.mipLevelCount = 1;
    dtd.sampleCount = 1;
    dtd.dimension = WGPUTextureDimension_2D;
    dtd.format = WGPUTextureFormat_Depth24Plus;
    dtd.usage = WGPUTextureUsage_RenderAttachment;
    g_host.depth_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &dtd);
    if (!g_host.depth_tex) return -8;
    g_host.depth_view = g_api.wgpuTextureCreateView(g_host.depth_tex, NULL);

    WGPUTextureDescriptor gtd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    gtd.size = (WGPUExtent3D){ width, height, 1 };
    gtd.mipLevelCount = 1;
    gtd.sampleCount = 1;
    gtd.dimension = WGPUTextureDimension_2D;
    gtd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;

    gtd.format = WGPUTextureFormat_RGBA8Unorm;
    g_host.gbuf_nrm_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    g_host.gbuf_alb_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    g_host.gbuf_msk_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    gtd.format = WGPUTextureFormat_RGBA16Float;
    g_host.gbuf_dir_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    g_host.hdr_sky_tex  = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    if (!g_host.gbuf_nrm_tex || !g_host.gbuf_alb_tex || !g_host.gbuf_msk_tex || !g_host.gbuf_dir_tex || !g_host.hdr_sky_tex) return -81;
    g_host.gbuf_nrm_view = g_api.wgpuTextureCreateView(g_host.gbuf_nrm_tex, NULL);
    g_host.gbuf_alb_view = g_api.wgpuTextureCreateView(g_host.gbuf_alb_tex, NULL);
    g_host.gbuf_msk_view = g_api.wgpuTextureCreateView(g_host.gbuf_msk_tex, NULL);
    g_host.gbuf_dir_view = g_api.wgpuTextureCreateView(g_host.gbuf_dir_tex, NULL);
    g_host.hdr_sky_view  = g_api.wgpuTextureCreateView(g_host.hdr_sky_tex, NULL);

    if (g_host.def_light_bgl && g_host.def_light_cb0 && g_host.def_light_cb1 && g_host.clamp_sampler && g_host.default_white_view) {
        WGPUBindGroupEntry de[18];
        for (uint32_t i = 0; i < 18u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; de[i] = init; }
        de[0].binding = 0; de[0].buffer = g_host.def_light_cb0; de[0].size = 48u * 16u;
        de[1].binding = 1; de[1].buffer = g_host.def_light_cb1; de[1].size = 6u * 16u;
        for (uint32_t i = 0; i < 8u; i++) { de[2u + i].binding = 16u + i; de[2u + i].sampler = g_host.clamp_sampler; }
        de[10].binding = 32; de[10].textureView = g_host.gbuf_nrm_view;
        de[11].binding = 33; de[11].textureView = g_host.gbuf_msk_view;
        de[12].binding = 34; de[12].textureView = g_host.gbuf_alb_view;
        de[13].binding = 35; de[13].textureView = g_host.default_white_view;
        de[14].binding = 36; de[14].textureView = g_host.default_white_view;
        de[15].binding = 37; de[15].textureView = g_host.default_white_view;
        de[16].binding = 38; de[16].textureView = g_host.default_white_view;
        de[17].binding = 39; de[17].textureView = g_host.default_white_view;
        WGPUBindGroupDescriptor dbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        dbgd.layout = g_host.def_light_bgl; dbgd.entryCount = 18; dbgd.entries = de;
        g_host.def_light_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &dbgd);
    }
    if (g_host.skylight_bgl && g_host.skylight_cb0 && g_host.skylight_cb1 && g_host.clamp_sampler) {
        WGPUBindGroupEntry se[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; se[i] = init; }
        se[0].binding = 0;  se[0].buffer = g_host.skylight_cb0; se[0].size = 64u;
        se[1].binding = 1;  se[1].buffer = g_host.skylight_cb1; se[1].size = 130u * 16u;
        se[2].binding = 16; se[2].sampler = g_host.clamp_sampler;
        se[3].binding = 17; se[3].sampler = g_host.clamp_sampler;
        se[4].binding = 18; se[4].sampler = g_host.clamp_sampler;
        se[5].binding = 32; se[5].textureView = g_host.gbuf_nrm_view;
        se[6].binding = 33; se[6].textureView = g_host.gbuf_msk_view;
        se[7].binding = 34; se[7].textureView = g_host.gbuf_alb_view;
        WGPUBindGroupDescriptor sbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        sbgd.layout = g_host.skylight_bgl; sbgd.entryCount = 8; sbgd.entries = se;
        g_host.skylight_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &sbgd);
    }
    if (g_host.tonemap_bgl && g_host.tonemap_cb0 && g_host.tonemap_cb1 && g_host.clamp_sampler && g_host.default_white_view && g_host.lut_3d_view) {
        WGPUBindGroupEntry te[10];
        for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; te[i] = init; }
        te[0].binding = 0;  te[0].buffer = g_host.tonemap_cb0; te[0].size = 33u * 16u;
        te[1].binding = 1;  te[1].buffer = g_host.tonemap_cb1; te[1].size = 16u;
        te[2].binding = 16; te[2].sampler = g_host.clamp_sampler;
        te[3].binding = 17; te[3].sampler = g_host.clamp_sampler;
        te[4].binding = 18; te[4].sampler = g_host.clamp_sampler;
        te[5].binding = 19; te[5].sampler = g_host.clamp_sampler;
        te[6].binding = 32; te[6].textureView = g_host.hdr_sky_view;
        te[7].binding = 33; te[7].textureView = g_host.gbuf_dir_view;
        te[8].binding = 34; te[8].textureView = g_host.default_white_view;
        te[9].binding = 35; te[9].textureView = g_host.lut_3d_view;
        WGPUBindGroupDescriptor tbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        tbgd.layout = g_host.tonemap_bgl; tbgd.entryCount = 10; tbgd.entries = te;
        g_host.tonemap_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &tbgd);
    }

    g_host.readback_size = (uint64_t)align256(width * 4u) * (uint64_t)height;
    WGPUBufferDescriptor rbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    rbd.size = g_host.readback_size;
    rbd.usage = WGPUBufferUsage_CopyDst | WGPUBufferUsage_MapRead;
    g_host.readback_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &rbd);
    return g_host.readback_buf ? 0 : -9;
}

static void configure_attached_surface(void) {
    if (!g_host.surface || !g_host.device || g_host.width == 0 || g_host.height == 0) return;
    WGPUSurfaceConfiguration cfg = WGPU_SURFACE_CONFIGURATION_INIT;
    cfg.device = g_host.device;
    cfg.format = WGPUTextureFormat_BGRA8Unorm;
    cfg.usage = WGPUTextureUsage_RenderAttachment;
    cfg.width = g_host.width;
    cfg.height = g_host.height;
    cfg.presentMode = WGPUPresentMode_Fifo;
    cfg.alphaMode = WGPUCompositeAlphaMode_Opaque;
    g_api.wgpuSurfaceConfigure(g_host.surface, &cfg);
}

int32_t ark_wgpu_has_bc(void) {
    return g_host.has_bc;
}

int32_t ark_wgpu_clear_mesh_slot(uint32_t slot) {
    if (slot >= MAX_MESH_SLOTS) return -1;
    if (!g_api.lib) return 0;
    release_mesh_slot(slot);
    return 0;
}

int32_t ark_wgpu_clear_all_meshes(void) {
    if (!g_api.lib) {
        g_host.max_slot_used = 0;
        return 0;
    }
    for (uint32_t i = 0; i < MAX_MESH_SLOTS; i++) {
        release_mesh_slot(i);
    }
    g_host.max_slot_used = 0;
    return 0;
}

int32_t ark_wgpu_shutdown(void) {
    if (!g_api.lib) { memset(&g_host, 0, sizeof(g_host)); return 0; }
    ark_wgpu_clear_all_meshes();
    if (g_host.surface) g_api.wgpuSurfaceRelease(g_host.surface);
    release_render_targets();
    for (uint32_t i = 0; i < MAX_UMG_TEXTURES; i++) {
        if (g_host.umg_textures[i].bg) g_api.wgpuBindGroupRelease(g_host.umg_textures[i].bg);
        if (g_host.umg_textures[i].view) g_api.wgpuTextureViewRelease(g_host.umg_textures[i].view);
        if (g_host.umg_textures[i].tex) g_api.wgpuTextureRelease(g_host.umg_textures[i].tex);
    }
    for (uint32_t i = 0; i < MAX_UMG_BATCHES; i++) {
        if (g_host.umg_batches[i].ibo) g_api.wgpuBufferRelease(g_host.umg_batches[i].ibo);
        if (g_host.umg_batches[i].vbo) g_api.wgpuBufferRelease(g_host.umg_batches[i].vbo);
    }
    if (g_host.umg_cb0_buf) g_api.wgpuBufferRelease(g_host.umg_cb0_buf);
    if (g_host.umg_pba_bg) g_api.wgpuBindGroupRelease(g_host.umg_pba_bg);
    if (g_host.umg_pba_cb0) g_api.wgpuBufferRelease(g_host.umg_pba_cb0);
    if (g_host.umg_pba_cb1) g_api.wgpuBufferRelease(g_host.umg_pba_cb1);
    if (g_host.umg_pba_cb2) g_api.wgpuBufferRelease(g_host.umg_pba_cb2);
    for (uint32_t i = 0; i < 3u; i++) {
        if (g_host.umg_pba_view[i]) g_api.wgpuTextureViewRelease(g_host.umg_pba_view[i]);
        if (g_host.umg_pba_tex[i]) g_api.wgpuTextureRelease(g_host.umg_pba_tex[i]);
    }
    if (g_host.land_bg) g_api.wgpuBindGroupRelease(g_host.land_bg);
    if (g_host.land_uni_buf) g_api.wgpuBufferRelease(g_host.land_uni_buf);
    if (g_host.land_splat_view) g_api.wgpuTextureViewRelease(g_host.land_splat_view);
    if (g_host.land_splat_tex) g_api.wgpuTextureRelease(g_host.land_splat_tex);
    for (uint32_t i = 0; i < LAND_LAYERS; i++) {
        if (g_host.land_diff_view[i]) g_api.wgpuTextureViewRelease(g_host.land_diff_view[i]);
        if (g_host.land_diff_tex[i]) g_api.wgpuTextureRelease(g_host.land_diff_tex[i]);
        if (g_host.land_norm_view[i]) g_api.wgpuTextureViewRelease(g_host.land_norm_view[i]);
        if (g_host.land_norm_tex[i]) g_api.wgpuTextureRelease(g_host.land_norm_tex[i]);
    }
    if (g_host.default_mat_bg) g_api.wgpuBindGroupRelease(g_host.default_mat_bg);
    if (g_host.default_mat_buf) g_api.wgpuBufferRelease(g_host.default_mat_buf);
    if (g_host.default_norm_view) g_api.wgpuTextureViewRelease(g_host.default_norm_view);
    if (g_host.default_norm_tex) g_api.wgpuTextureRelease(g_host.default_norm_tex);
    if (g_host.default_white_view) g_api.wgpuTextureViewRelease(g_host.default_white_view);
    if (g_host.default_white_tex) g_api.wgpuTextureRelease(g_host.default_white_tex);
    if (g_host.clamp_sampler) g_api.wgpuSamplerRelease(g_host.clamp_sampler);
    if (g_host.linear_sampler) g_api.wgpuSamplerRelease(g_host.linear_sampler);
    if (g_host.shadow_sampler) g_api.wgpuSamplerRelease(g_host.shadow_sampler);
    if (g_host.shadow_view) g_api.wgpuTextureViewRelease(g_host.shadow_view);
    if (g_host.shadow_tex) g_api.wgpuTextureRelease(g_host.shadow_tex);
    if (g_host.shadow_frame_bg) g_api.wgpuBindGroupRelease(g_host.shadow_frame_bg);
    if (g_host.preview_frame_bg) g_api.wgpuBindGroupRelease(g_host.preview_frame_bg);
    if (g_host.preview_uniform_buf) g_api.wgpuBufferRelease(g_host.preview_uniform_buf);
    if (g_host.frame_bg) g_api.wgpuBindGroupRelease(g_host.frame_bg);
    if (g_host.identity_inst_buf) g_api.wgpuBufferRelease(g_host.identity_inst_buf);
    if (g_host.uniform_buf) g_api.wgpuBufferRelease(g_host.uniform_buf);
    if (g_host.tonemap_preview_pipeline) g_api.wgpuRenderPipelineRelease(g_host.tonemap_preview_pipeline);
    if (g_host.tonemap_pipeline) g_api.wgpuRenderPipelineRelease(g_host.tonemap_pipeline);
    if (g_host.def_light_pipeline) g_api.wgpuRenderPipelineRelease(g_host.def_light_pipeline);
    if (g_host.skylight_pipeline) g_api.wgpuRenderPipelineRelease(g_host.skylight_pipeline);
    if (g_host.tonemap_cb1) g_api.wgpuBufferRelease(g_host.tonemap_cb1);
    if (g_host.tonemap_cb0) g_api.wgpuBufferRelease(g_host.tonemap_cb0);
    if (g_host.def_light_cb1) g_api.wgpuBufferRelease(g_host.def_light_cb1);
    if (g_host.def_light_cb0) g_api.wgpuBufferRelease(g_host.def_light_cb0);
    if (g_host.skylight_cb1) g_api.wgpuBufferRelease(g_host.skylight_cb1);
    if (g_host.skylight_cb0) g_api.wgpuBufferRelease(g_host.skylight_cb0);
    if (g_host.lut_3d_view) g_api.wgpuTextureViewRelease(g_host.lut_3d_view);
    if (g_host.lut_3d_tex) g_api.wgpuTextureRelease(g_host.lut_3d_tex);
    if (g_host.tonemap_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.tonemap_pipe_layout);
    if (g_host.def_light_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.def_light_pipe_layout);
    if (g_host.skylight_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.skylight_pipe_layout);
    if (g_host.tonemap_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.tonemap_bgl);
    if (g_host.def_light_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.def_light_bgl);
    if (g_host.skylight_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.skylight_bgl);
    if (g_host.tonemap_shader) g_api.wgpuShaderModuleRelease(g_host.tonemap_shader);
    if (g_host.def_light_shader) g_api.wgpuShaderModuleRelease(g_host.def_light_shader);
    if (g_host.skylight_shader) g_api.wgpuShaderModuleRelease(g_host.skylight_shader);
    if (g_host.umg_panel_bg_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_panel_bg_pipeline);
    if (g_host.umg_border_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_border_pipeline);
    if (g_host.umg_font_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_font_pipeline);
    if (g_host.umg_sdf_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_sdf_pipeline);
    if (g_host.umg_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_pipeline);
    if (g_host.beam_pipeline) g_api.wgpuRenderPipelineRelease(g_host.beam_pipeline);
    if (g_host.flame_pipeline) g_api.wgpuRenderPipelineRelease(g_host.flame_pipeline);
    if (g_host.ocean_pipeline) g_api.wgpuRenderPipelineRelease(g_host.ocean_pipeline);
    if (g_host.land_pipeline) g_api.wgpuRenderPipelineRelease(g_host.land_pipeline);
    if (g_host.world_pipeline) g_api.wgpuRenderPipelineRelease(g_host.world_pipeline);
    if (g_host.sky_pipeline) g_api.wgpuRenderPipelineRelease(g_host.sky_pipeline);
    if (g_host.shadow_pipeline) g_api.wgpuRenderPipelineRelease(g_host.shadow_pipeline);
    if (g_host.umg_panel_bg_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.umg_panel_bg_pipe_layout);
    if (g_host.umg_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.umg_pipe_layout);
    if (g_host.ocean_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.ocean_pipe_layout);
    if (g_host.land_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.land_pipe_layout);
    if (g_host.world_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.world_pipe_layout);
    if (g_host.sky_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.sky_pipe_layout);
    if (g_host.shadow_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.shadow_pipe_layout);
    if (g_host.umg_panel_bg_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.umg_panel_bg_bgl);
    if (g_host.umg_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.umg_bgl);
    if (g_host.land_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.land_bgl);
    if (g_host.mat_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.mat_bgl);
    if (g_host.frame_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.frame_bgl);
    if (g_host.shadow_frame_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.shadow_frame_bgl);
    if (g_host.umg_panel_bg_shader) g_api.wgpuShaderModuleRelease(g_host.umg_panel_bg_shader);
    if (g_host.umg_border_shader) g_api.wgpuShaderModuleRelease(g_host.umg_border_shader);
    if (g_host.umg_font_shader) g_api.wgpuShaderModuleRelease(g_host.umg_font_shader);
    if (g_host.umg_sdf_shader) g_api.wgpuShaderModuleRelease(g_host.umg_sdf_shader);
    if (g_host.umg_shader) g_api.wgpuShaderModuleRelease(g_host.umg_shader);
    if (g_host.ocean_shader) g_api.wgpuShaderModuleRelease(g_host.ocean_shader);
    if (g_host.land_shader) g_api.wgpuShaderModuleRelease(g_host.land_shader);
    if (g_host.shader) g_api.wgpuShaderModuleRelease(g_host.shader);
    if (g_host.shadow_shader) g_api.wgpuShaderModuleRelease(g_host.shadow_shader);
    if (g_host.queue) g_api.wgpuQueueRelease(g_host.queue);
    if (g_host.device) g_api.wgpuDeviceRelease(g_host.device);
    if (g_host.adapter) g_api.wgpuAdapterRelease(g_host.adapter);
    if (g_host.instance) g_api.wgpuInstanceRelease(g_host.instance);
    memset(&g_host, 0, sizeof(g_host));
    return 0;
}

int32_t ark_wgpu_init(uint32_t width, uint32_t height) {
    int lrc = load_wgpu_api();
    if (lrc != 0) return lrc;
    ark_wgpu_shutdown();
    if (width == 0 || height == 0) return -1;

    for (uint32_t i = 0; i < MAX_MESH_SLOTS; i++) {
        init_default_mat_data(&g_host.meshes[i].mat_data);
    }

    WGPUInstanceDescriptor idesc = WGPU_INSTANCE_DESCRIPTOR_INIT;
    g_host.instance = g_api.wgpuCreateInstance(&idesc);
    if (!g_host.instance) return -2;

    WGPURequestAdapterOptions aopt = WGPU_REQUEST_ADAPTER_OPTIONS_INIT;
    aopt.powerPreference = WGPUPowerPreference_HighPerformance;
    AdapterReq areq = { NULL, 0 };
    WGPURequestAdapterCallbackInfo acb = WGPU_REQUEST_ADAPTER_CALLBACK_INFO_INIT;
    acb.mode = WGPUCallbackMode_AllowSpontaneous;
    acb.callback = on_adapter;
    acb.userdata1 = &areq;
    g_api.wgpuInstanceRequestAdapter(g_host.instance, &aopt, acb);
    if (!areq.adapter) {
        aopt.forceFallbackAdapter = WGPU_TRUE;
        g_api.wgpuInstanceRequestAdapter(g_host.instance, &aopt, acb);
    }
    if (!areq.adapter) return -3;
    g_host.adapter = areq.adapter;

    WGPUAdapterInfo info = WGPU_ADAPTER_INFO_INIT;
    if (g_api.wgpuAdapterGetInfo(g_host.adapter, &info) == WGPUStatus_Success) {
        size_t n = info.device.length;
        if (n >= sizeof(g_host.adapter_name)) n = sizeof(g_host.adapter_name) - 1;
        if (info.device.data && n > 0) memcpy(g_host.adapter_name, info.device.data, n);
        g_host.adapter_name[n] = '\0';
        g_api.wgpuAdapterInfoFreeMembers(info);
    }

    WGPUFeatureName bc_feat = WGPUFeatureName_TextureCompressionBC;
    g_host.has_bc = g_api.wgpuAdapterHasFeature(g_host.adapter, bc_feat) ? 1 : 0;

    WGPUDeviceDescriptor ddesc = WGPU_DEVICE_DESCRIPTOR_INIT;
    ddesc.label = sv("openark_blood_device");
    if (g_host.has_bc) {
        ddesc.requiredFeatureCount = 1;
        ddesc.requiredFeatures = &bc_feat;
    }
    DeviceReq dreq = { NULL, 0 };
    WGPURequestDeviceCallbackInfo dcb = WGPU_REQUEST_DEVICE_CALLBACK_INFO_INIT;
    dcb.mode = WGPUCallbackMode_AllowSpontaneous;
    dcb.callback = on_device;
    dcb.userdata1 = &dreq;
    g_api.wgpuAdapterRequestDevice(g_host.adapter, &ddesc, dcb);
    if (!dreq.device) return -4;
    g_host.device = dreq.device;
    g_host.queue = g_api.wgpuDeviceGetQueue(g_host.device);

    WGPUShaderSourceWGSL shwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    shwgsl.code = sv(ARK_DEPTH_ADAPTER_WGSL);
    WGPUShaderModuleDescriptor shsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    shsmd.nextInChain = &shwgsl.chain;
    g_host.shadow_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &shsmd);
    if (!g_host.shadow_shader) return -50;

    WGPUShaderSourceWGSL wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    wgsl.code = sv(ARK_GBUF_WORLD_WGSL);
    WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    smd.nextInChain = &wgsl.chain;
    g_host.shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
    if (!g_host.shader) return -5;

    WGPUShaderSourceWGSL lwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    lwgsl.code = sv(ARK_GBUF_LAND_WGSL);
    WGPUShaderModuleDescriptor lsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    lsmd.nextInChain = &lwgsl.chain;
    g_host.land_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &lsmd);
    if (!g_host.land_shader) return -51;

    WGPUShaderSourceWGSL owgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    owgsl.code = sv(ARK_GBUF_OCEAN_WGSL);
    WGPUShaderModuleDescriptor osmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    osmd.nextInChain = &owgsl.chain;
    g_host.ocean_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &osmd);
    if (!g_host.ocean_shader) return -52;

    /* Transpile Wildcard's real UE 4.5 deferred TDeferredLightPS, TDynamicSkyLightDiffusePS & FPostProcessTonemapPS0 DXBC */
    g_host.def_light_shader = NULL;
    g_host.skylight_shader = NULL;
    g_host.tonemap_shader = NULL;
    {
        static const char *sky_vs =
            "@vertex fn vs_sky_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
            "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
            "  let xy = p[vid];\n"
            "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
            "  var o: DxbcIn;\n"
            "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
            "  o.in0 = vec4<f32>(uv, 0.0, 1.0);\n"
            "  return o;\n"
            "}\n";
        static const char *lit_vs =
            "@vertex fn vs_lit_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
            "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
            "  let xy = p[vid];\n"
            "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
            "  var o: DxbcIn;\n"
            "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
            "  o.in0 = vec4<f32>(uv, 0.0, 1.0);\n"
            "  o.in1 = vec4<f32>(xy.x, xy.y, 1.0, 1.0);\n"
            "  return o;\n"
            "}\n";
        static const char *tm_vs =
            "@vertex fn vs_tm_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
            "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
            "  let xy = p[vid];\n"
            "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
            "  var o: DxbcIn;\n"
            "  o.pos = vec4<f32>(xy, 0.9999, 1.0);\n"
            "  o.in0 = vec4<f32>(uv, xy);\n"
            "  o.in1 = vec4<f32>(1.0, 0.0, 0.0, 0.0);\n"
            "  o.in2 = vec4<f32>(uv, 0.0, 0.0);\n"
            "  o.in3 = vec4<f32>(uv, uv);\n"
            "  return o;\n"
            "}\n";
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char gsc_path[1280];
            snprintf(gsc_path, sizeof(gsc_path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", ark_root);
            uint8_t *dx = NULL; size_t dx_len = 0;
            if (ark_dxbc_find_in_global_cache(gsc_path, "TDeferredLightPSfalsefalsefalsefalsefalse", &dx, &dx_len) == 0) {
                ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_lit_dxbc";
                char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
                    const char *ins = strstr(ps, "struct DxbcIn {");
                    size_t tot = strlen(ps) + strlen(lit_vs) + 64u;
                    char *comb = (char *)malloc(tot);
                    if (comb && ins) {
                        size_t pre = (size_t)(ins - ps) + strlen("struct DxbcIn {");
                        memcpy(comb, ps, pre);
                        snprintf(comb + pre, tot - pre, "\n  @builtin(position) pos: vec4<f32>,%s\n%s", ps + pre, lit_vs);
                        WGPUShaderSourceWGSL lw = WGPU_SHADER_SOURCE_WGSL_INIT; lw.code = sv(comb);
                        WGPUShaderModuleDescriptor lm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; lm.nextInChain = &lw.chain;
                        g_host.def_light_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &lm);
                        if (g_host.def_light_shader) fprintf(stderr, "[DXBC->WGSL] loaded TDeferredLightPSfalsefalsefalsefalsefalse (%zuB DXBC, %u SM5 ops)\n", dx_len, info.num_instrs);
                    }
                    if (comb) free(comb);
                    free(ps);
                } else {
                    fprintf(stderr, "[DXBC->WGSL] TDeferredLightPS transpile failed: %s\n", err);
                }
                free(dx);
            }
            dx = NULL; dx_len = 0;
            if (ark_dxbc_find_in_global_cache(gsc_path, "TDynamicSkyLightDiffusePS", &dx, &dx_len) == 0) {
                ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_sky_dxbc";
                char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
                    const char *ins = strstr(ps, "struct DxbcIn {");
                    size_t tot = strlen(ps) + strlen(sky_vs) + 64u;
                    char *comb = (char *)malloc(tot);
                    if (comb && ins) {
                        size_t pre = (size_t)(ins - ps) + strlen("struct DxbcIn {");
                        memcpy(comb, ps, pre);
                        snprintf(comb + pre, tot - pre, "\n  @builtin(position) pos: vec4<f32>,%s\n%s", ps + pre, sky_vs);
                        WGPUShaderSourceWGSL sw = WGPU_SHADER_SOURCE_WGSL_INIT; sw.code = sv(comb);
                        WGPUShaderModuleDescriptor sm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; sm.nextInChain = &sw.chain;
                        g_host.skylight_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &sm);
                        if (g_host.skylight_shader) fprintf(stderr, "[DXBC->WGSL] loaded TDynamicSkyLightDiffusePS (%zuB DXBC, %u SM5 ops)\n", dx_len, info.num_instrs);
                    }
                    if (comb) free(comb);
                    free(ps);
                } else {
                    fprintf(stderr, "[DXBC->WGSL] TDynamicSkyLightDiffusePS transpile failed: %s\n", err);
                }
                free(dx);
            }
            dx = NULL; dx_len = 0;
            if (ark_dxbc_find_in_global_cache(gsc_path, "FPostProcessTonemapPS0", &dx, &dx_len) == 0) {
                ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_tm_dxbc";
                char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
                    const char *ins = strstr(ps, "struct DxbcIn {");
                    size_t tot = strlen(ps) + strlen(tm_vs) + 64u;
                    char *comb = (char *)malloc(tot);
                    if (comb && ins) {
                        size_t pre = (size_t)(ins - ps) + strlen("struct DxbcIn {");
                        memcpy(comb, ps, pre);
                        snprintf(comb + pre, tot - pre, "\n  @builtin(position) pos: vec4<f32>,%s\n%s", ps + pre, tm_vs);
                        WGPUShaderSourceWGSL tw = WGPU_SHADER_SOURCE_WGSL_INIT; tw.code = sv(comb);
                        WGPUShaderModuleDescriptor tm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; tm.nextInChain = &tw.chain;
                        g_host.tonemap_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &tm);
                        if (g_host.tonemap_shader) fprintf(stderr, "[DXBC->WGSL] loaded FPostProcessTonemapPS0 (%zuB DXBC, %u SM5 ops)\n", dx_len, info.num_instrs);
                    }
                    if (comb) free(comb);
                    free(ps);
                } else {
                    fprintf(stderr, "[DXBC->WGSL] FPostProcessTonemapPS0 transpile failed: %s\n", err);
                }
                free(dx);
            }
        }
    }

    /* Transpile Wildcard's 4 real cooked TSlateElementPS* DXBC shaders from GlobalShaderCache-PCD3D_SM5.bin */
    static const char *slate_vs_adapter =
        "struct UiVIn {\n"
        "  @location(0) pos_uv: vec4<f32>,\n"
        "  @location(1) color: vec4<f32>,\n"
        "  @location(2) params: vec4<f32>,\n"
        "};\n"
        "@vertex fn vs_umg_ui(v: UiVIn) -> DxbcIn {\n"
        "  var o: DxbcIn;\n"
        "  o.in0 = vec4<f32>(v.pos_uv.xy, 0.0, 1.0);\n"
        "  o.in1 = v.color;\n"
        "  o.in2 = vec4<f32>(v.pos_uv.zw, select(vec2<f32>(1.0, 1.0), v.params.zw, v.params.x > 2.5));\n"
        "  o.in3 = vec4<f32>(0.0, 0.0, 0.0, 0.0);\n"
        "  o.in4 = vec4<f32>(1.0, 0.0, 0.0, 1.0);\n"
        "  return o;\n"
        "}\n";
    g_host.umg_shader = NULL;
    g_host.umg_sdf_shader = NULL;
    g_host.umg_font_shader = NULL;
    g_host.umg_border_shader = NULL;
    {
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char gsc_path[1280];
            snprintf(gsc_path, sizeof(gsc_path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", ark_root);
            const char *slate_names[4] = {
                "TSlateElementPSDefaultfalsetruefalsefalse",
                "TSlateElementPSDistanceFieldFontfalsetruetruetrue",
                "TSlateElementPSFontfalsetruefalsefalse",
                "TSlateElementPSBorderfalsetruefalsefalse"
            };
            WGPUShaderModule *slate_mods[4] = {
                &g_host.umg_shader,
                &g_host.umg_sdf_shader,
                &g_host.umg_font_shader,
                &g_host.umg_border_shader
            };
            for (int si = 0; si < 4; si++) {
                uint8_t *dx = NULL; size_t dx_len = 0;
                if (ark_dxbc_find_in_global_cache(gsc_path, slate_names[si], &dx, &dx_len) == 0) {
                    ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
                    bm.entry_name = "fs_umg_ui";
                    char *ps_wgsl = NULL; ArkDxbcInfo info; char err[256] = {0};
                    if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps_wgsl, &info, err, sizeof(err)) == 0) {
                        size_t tot = strlen(ps_wgsl) + strlen(slate_vs_adapter) + 2u;
                        char *comb = (char *)malloc(tot);
                        if (comb) {
                            snprintf(comb, tot, "%s\n%s", ps_wgsl, slate_vs_adapter);
                            WGPUShaderSourceWGSL uwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
                            uwgsl.code = sv(comb);
                            WGPUShaderModuleDescriptor usmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
                            usmd.nextInChain = &uwgsl.chain;
                            *slate_mods[si] = g_api.wgpuDeviceCreateShaderModule(g_host.device, &usmd);
                            free(comb);
                            if (*slate_mods[si]) {
                                fprintf(stderr, "[DXBC->WGSL] loaded %s (%zuB DXBC, %u SM5 ops)\n",
                                    slate_names[si], dx_len, info.num_instrs);
                            }
                        }
                        free(ps_wgsl);
                    } else {
                        fprintf(stderr, "[DXBC->WGSL] %s transpile failed: %s\n", slate_names[si], err);
                    }
                    free(dx);
                }
            }
        }
    }

    /* Transpile PanelBackgroundAnimation.uasset TSlateMaterialShaderPSDefaultfalse DXBC at runtime */
    g_host.umg_panel_bg_shader = NULL;
    g_host.umg_pba_dxbc_loaded = 0u;
    {
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char pba_path[1280];
            snprintf(pba_path, sizeof(pba_path), "%s/ShooterGame/Content/PrimalEarth/UI/PanelBackgroundAnimation.uasset", ark_root);
            uint8_t *dx = NULL;
            size_t dx_len = 0;
            if (ark_dxbc_find_in_uasset(pba_path, 0, 3u, 3u, 0u, 0u, 0u, &dx, &dx_len) == 0) {
                ArkDxbcBindMap bm;
                memset(&bm, 0, sizeof(bm));
                bm.entry_name = "fs_umg_panel_bg";
                char *ps_wgsl = NULL;
                ArkDxbcInfo info;
                char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps_wgsl, &info, err, sizeof(err)) == 0) {
                    static const char *vs_adapter =
                        "struct UiVIn {\n"
                        "  @location(0) pos_uv: vec4<f32>,\n"
                        "  @location(1) color: vec4<f32>,\n"
                        "  @location(2) params: vec4<f32>,\n"
                        "};\n"
                        "@vertex fn vs_umg_panel_bg(v: UiVIn) -> DxbcIn {\n"
                        "  var o: DxbcIn;\n"
                        "  o.in0 = vec4<f32>(v.pos_uv.xy, 0.0, 1.0);\n"
                        "  o.in1 = v.color;\n"
                        "  o.in2 = vec4<f32>(v.pos_uv.zw, v.params.zw);\n"
                        "  o.in3 = vec4<f32>(0.0, 0.0, 0.0, 0.0);\n"
                        "  o.in4 = vec4<f32>(1.0, 0.0, 0.0, 1.0);\n"
                        "  return o;\n"
                        "}\n";
                    size_t tot_len = strlen(ps_wgsl) + strlen(vs_adapter) + 2u;
                    char *combined = (char *)malloc(tot_len);
                    if (combined) {
                        snprintf(combined, tot_len, "%s\n%s", ps_wgsl, vs_adapter);
                        WGPUShaderSourceWGSL pwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
                        pwgsl.code = sv(combined);
                        WGPUShaderModuleDescriptor psmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
                        psmd.nextInChain = &pwgsl.chain;
                        g_host.umg_panel_bg_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &psmd);
                        free(combined);
                        if (g_host.umg_panel_bg_shader) {
                            g_host.umg_pba_dxbc_loaded = 1u;
                            fprintf(stderr, "[DXBC->WGSL] loaded PanelBackgroundAnimation.uasset (%zuB DXBC, %u SM5 ops, cb=0x%x t=0x%x s=0x%x)\n",
                                dx_len, info.num_instrs, info.cb_mask, info.tex_mask, info.samp_mask);
                        }
                    }
                    free(ps_wgsl);
                } else {
                    fprintf(stderr, "[DXBC->WGSL] PanelBackgroundAnimation transpile failed: %s\n", err);
                }
                free(dx);
            }
        }
    }

    /* Shadow pass @group(0): uniform buffer ONLY (shadow_tex is the depth attachment!) */
    WGPUBindGroupLayoutEntry sh_frame_entry = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    sh_frame_entry.binding = 0;
    sh_frame_entry.visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    sh_frame_entry.buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor sh_frame_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    sh_frame_bgld.entryCount = 1;
    sh_frame_bgld.entries = &sh_frame_entry;
    g_host.shadow_frame_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sh_frame_bgld);

    /* Main pass @group(0): frame uniforms + 2048x2048 depth shadow map + comparison sampler */
    WGPUBindGroupLayoutEntry frame_entries[3] = {
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
    };
    frame_entries[0].binding = 0;
    frame_entries[0].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    frame_entries[0].buffer.type = WGPUBufferBindingType_Uniform;
    frame_entries[1].binding = 1;
    frame_entries[1].visibility = WGPUShaderStage_Fragment;
    frame_entries[1].texture.sampleType = WGPUTextureSampleType_Depth;
    frame_entries[1].texture.viewDimension = WGPUTextureViewDimension_2D;
    frame_entries[2].binding = 2;
    frame_entries[2].visibility = WGPUShaderStage_Fragment;
    frame_entries[2].sampler.type = WGPUSamplerBindingType_Comparison;
    WGPUBindGroupLayoutDescriptor frame_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    frame_bgld.entryCount = 3;
    frame_bgld.entries = frame_entries;
    g_host.frame_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &frame_bgld);

    /* @group(1): diffuse texture + normal texture + linear sampler + material params */
    WGPUBindGroupLayoutEntry mat_entries[4] = {
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
    };
    mat_entries[0].binding = 0;
    mat_entries[0].visibility = WGPUShaderStage_Fragment;
    mat_entries[0].texture.sampleType = WGPUTextureSampleType_Float;
    mat_entries[0].texture.viewDimension = WGPUTextureViewDimension_2D;

    mat_entries[1].binding = 1;
    mat_entries[1].visibility = WGPUShaderStage_Fragment;
    mat_entries[1].texture.sampleType = WGPUTextureSampleType_Float;
    mat_entries[1].texture.viewDimension = WGPUTextureViewDimension_2D;

    mat_entries[2].binding = 2;
    mat_entries[2].visibility = WGPUShaderStage_Fragment;
    mat_entries[2].sampler.type = WGPUSamplerBindingType_Filtering;

    mat_entries[3].binding = 3;
    mat_entries[3].visibility = WGPUShaderStage_Fragment;
    mat_entries[3].buffer.type = WGPUBufferBindingType_Uniform;

    WGPUBindGroupLayoutDescriptor mat_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    mat_bgld.entryCount = 4;
    mat_bgld.entries = mat_entries;
    g_host.mat_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &mat_bgld);

    /* Landscape splatmap @group(1): 1 splat + 4 diff + 4 norm + 2 samplers + 1 uniform */
    WGPUBindGroupLayoutEntry land_entries[12];
    for (uint32_t i = 0; i < 12u; i++) {
        WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        land_entries[i] = init;
        land_entries[i].binding = i;
        land_entries[i].visibility = WGPUShaderStage_Fragment;
    }
    for (uint32_t i = 0; i < 9u; i++) {
        land_entries[i].texture.sampleType = WGPUTextureSampleType_Float;
        land_entries[i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    land_entries[9].sampler.type = WGPUSamplerBindingType_Filtering;
    land_entries[10].sampler.type = WGPUSamplerBindingType_Filtering;
    land_entries[11].buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor land_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    land_bgld.entryCount = 12;
    land_bgld.entries = land_entries;
    g_host.land_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &land_bgld);

    /* Real cooked UMG + UFont SDF 2D UI @group(0): ui_tex + ui_samp */
    /* Real cooked TSlateElementPS* DXBC @group(0): cb0(0), s0(16), t0(32) */
    WGPUBindGroupLayoutEntry umg_entries[3] = {
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
    };
    umg_entries[0].binding = 0;
    umg_entries[0].visibility = WGPUShaderStage_Fragment;
    umg_entries[0].buffer.type = WGPUBufferBindingType_Uniform;
    umg_entries[1].binding = 16;
    umg_entries[1].visibility = WGPUShaderStage_Fragment;
    umg_entries[1].sampler.type = WGPUSamplerBindingType_Filtering;
    umg_entries[2].binding = 32;
    umg_entries[2].visibility = WGPUShaderStage_Fragment;
    umg_entries[2].texture.sampleType = WGPUTextureSampleType_Float;
    umg_entries[2].texture.viewDimension = WGPUTextureViewDimension_2D;
    WGPUBindGroupLayoutDescriptor umg_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    umg_bgld.entryCount = 3;
    umg_bgld.entries = umg_entries;
    g_host.umg_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &umg_bgld);

    /* Real cooked PanelBackgroundAnimation DXBC @group(0): cb0(0), cb1(1), cb2(2), s0..s2(16..18), t0..t2(32..34) */
    WGPUBindGroupLayoutEntry pba_entries[9] = {
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
    };
    for (uint32_t pi = 0; pi < 3u; pi++) {
        pba_entries[pi].binding = pi;
        pba_entries[pi].visibility = WGPUShaderStage_Fragment;
        pba_entries[pi].buffer.type = WGPUBufferBindingType_Uniform;
    }
    for (uint32_t pi = 0; pi < 3u; pi++) {
        pba_entries[3u + pi].binding = 16u + pi;
        pba_entries[3u + pi].visibility = WGPUShaderStage_Fragment;
        pba_entries[3u + pi].sampler.type = WGPUSamplerBindingType_Filtering;
    }
    for (uint32_t pi = 0; pi < 3u; pi++) {
        pba_entries[6u + pi].binding = 32u + pi;
        pba_entries[6u + pi].visibility = WGPUShaderStage_Fragment;
        pba_entries[6u + pi].texture.sampleType = WGPUTextureSampleType_Float;
        pba_entries[6u + pi].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    WGPUBindGroupLayoutDescriptor pba_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    pba_bgld.entryCount = 9;
    pba_bgld.entries = pba_entries;
    g_host.umg_panel_bg_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pba_bgld);

    WGPUBindGroupLayout shadow_bgls[2] = { g_host.shadow_frame_bgl, g_host.mat_bgl };
    WGPUPipelineLayoutDescriptor shadow_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    shadow_pld.bindGroupLayoutCount = 2;
    shadow_pld.bindGroupLayouts = shadow_bgls;
    g_host.shadow_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &shadow_pld);

    WGPUPipelineLayoutDescriptor sky_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    sky_pld.bindGroupLayoutCount = 1;
    sky_pld.bindGroupLayouts = &g_host.frame_bgl;
    g_host.sky_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &sky_pld);

    WGPUBindGroupLayout world_bgls[2] = { g_host.frame_bgl, g_host.mat_bgl };
    WGPUPipelineLayoutDescriptor world_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    world_pld.bindGroupLayoutCount = 2;
    world_pld.bindGroupLayouts = world_bgls;
    g_host.world_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &world_pld);

    WGPUBindGroupLayout land_bgls[2] = { g_host.frame_bgl, g_host.land_bgl };
    WGPUPipelineLayoutDescriptor land_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    land_pld.bindGroupLayoutCount = 2;
    land_pld.bindGroupLayouts = land_bgls;
    g_host.land_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &land_pld);

    WGPUBindGroupLayout ocean_bgls[2] = { g_host.frame_bgl, g_host.mat_bgl };
    WGPUPipelineLayoutDescriptor ocean_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    ocean_pld.bindGroupLayoutCount = 2;
    ocean_pld.bindGroupLayouts = ocean_bgls;
    g_host.ocean_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &ocean_pld);

    WGPUPipelineLayoutDescriptor umg_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    umg_pld.bindGroupLayoutCount = 1;
    umg_pld.bindGroupLayouts = &g_host.umg_bgl;
    g_host.umg_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &umg_pld);

    WGPUPipelineLayoutDescriptor pba_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pba_pld.bindGroupLayoutCount = 1;
    pba_pld.bindGroupLayouts = &g_host.umg_panel_bg_bgl;
    g_host.umg_panel_bg_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pba_pld);

    WGPUColorTargetState ct = WGPU_COLOR_TARGET_STATE_INIT;
    ct.format = WGPUTextureFormat_BGRA8Unorm;
    ct.writeMask = WGPUColorWriteMask_All;

    /* Shared MRT color targets for the 4-buffer UE 4.5 G-buffer */
    WGPUBlendState alpha_blend = WGPU_BLEND_STATE_INIT;
    alpha_blend.color.operation = WGPUBlendOperation_Add;
    alpha_blend.color.srcFactor = WGPUBlendFactor_SrcAlpha;
    alpha_blend.color.dstFactor = WGPUBlendFactor_OneMinusSrcAlpha;
    alpha_blend.alpha.operation = WGPUBlendOperation_Add;
    alpha_blend.alpha.srcFactor = WGPUBlendFactor_One;
    alpha_blend.alpha.dstFactor = WGPUBlendFactor_OneMinusSrcAlpha;

    WGPUBlendState add_blend = WGPU_BLEND_STATE_INIT;
    add_blend.color.operation = WGPUBlendOperation_Add;
    add_blend.color.srcFactor = WGPUBlendFactor_SrcAlpha;
    add_blend.color.dstFactor = WGPUBlendFactor_One;
    add_blend.alpha.operation = WGPUBlendOperation_Add;
    add_blend.alpha.srcFactor = WGPUBlendFactor_Zero;
    add_blend.alpha.dstFactor = WGPUBlendFactor_One;

    WGPUColorTargetState ct_alpha = WGPU_COLOR_TARGET_STATE_INIT;
    ct_alpha.format = WGPUTextureFormat_BGRA8Unorm;
    ct_alpha.blend = &alpha_blend;
    ct_alpha.writeMask = WGPUColorWriteMask_All;

    WGPUColorTargetState gbuf_cts[4] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
    };
    gbuf_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  gbuf_cts[0].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  gbuf_cts[1].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  gbuf_cts[2].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[3].format = WGPUTextureFormat_RGBA16Float; gbuf_cts[3].writeMask = WGPUColorWriteMask_All;

    WGPUColorTargetState ocean_cts[4] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
    };
    ocean_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  ocean_cts[0].writeMask = WGPUColorWriteMask_All;
    ocean_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  ocean_cts[1].blend = &alpha_blend; ocean_cts[1].writeMask = WGPUColorWriteMask_All;
    ocean_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  ocean_cts[2].writeMask = WGPUColorWriteMask_All;
    ocean_cts[3].format = WGPUTextureFormat_RGBA16Float; ocean_cts[3].blend = &alpha_blend; ocean_cts[3].writeMask = WGPUColorWriteMask_All;

    WGPUColorTargetState beam_cts[4] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
    };
    beam_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  beam_cts[0].writeMask = 0;
    beam_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  beam_cts[1].writeMask = 0;
    beam_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  beam_cts[2].writeMask = 0;
    beam_cts[3].format = WGPUTextureFormat_RGBA16Float; beam_cts[3].blend = &add_blend; beam_cts[3].writeMask = WGPUColorWriteMask_All;

    WGPUColorTargetState flame_cts[4] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
    };
    flame_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  flame_cts[0].writeMask = 0;
    flame_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  flame_cts[1].writeMask = 0;
    flame_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  flame_cts[2].writeMask = 0;
    flame_cts[3].format = WGPUTextureFormat_RGBA16Float; flame_cts[3].blend = &add_blend; flame_cts[3].writeMask = WGPUColorWriteMask_All;

    /* 1. Sky backdrop G-buffer pipeline */
    WGPUFragmentState sky_frag = WGPU_FRAGMENT_STATE_INIT;
    sky_frag.module = g_host.shader; sky_frag.entryPoint = sv("fs_backdrop");
    sky_frag.targetCount = 4; sky_frag.targets = gbuf_cts;
    WGPUDepthStencilState sky_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    sky_depth.format = WGPUTextureFormat_Depth24Plus;
    sky_depth.depthWriteEnabled = WGPUOptionalBool_False;
    sky_depth.depthCompare = WGPUCompareFunction_Always;
    WGPURenderPipelineDescriptor sky_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    sky_rpd.layout = g_host.sky_pipe_layout;
    sky_rpd.vertex.module = g_host.shader; sky_rpd.vertex.entryPoint = sv("vs_backdrop");
    sky_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    sky_rpd.primitive.frontFace = WGPUFrontFace_CCW; sky_rpd.primitive.cullMode = WGPUCullMode_None;
    sky_rpd.depthStencil = &sky_depth; sky_rpd.multisample.count = 1; sky_rpd.multisample.mask = 0xFFFFFFFFu;
    sky_rpd.fragment = &sky_frag;
    g_host.sky_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sky_rpd);
    if (!g_host.sky_pipeline) return -6;

    /* 2. Instanced 3D world G-buffer pipeline */
    WGPUVertexAttribute v_attrs[6] = {
        { NULL, WGPUVertexFormat_Float32x3, 0,  0 }, { NULL, WGPUVertexFormat_Float32x3, 12, 1 },
        { NULL, WGPUVertexFormat_Float32x4, 24, 2 }, { NULL, WGPUVertexFormat_Float32x2, 40, 3 },
        { NULL, WGPUVertexFormat_Float32x3, 48, 4 }, { NULL, WGPUVertexFormat_Uint32,    60, 5 },
    };
    WGPUVertexAttribute i_attrs[4] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  6 }, { NULL, WGPUVertexFormat_Float32x4, 16, 7 },
        { NULL, WGPUVertexFormat_Float32x4, 32, 8 }, { NULL, WGPUVertexFormat_Float32x4, 48, 9 },
    };
    WGPUVertexBufferLayout vbls[2] = { WGPU_VERTEX_BUFFER_LAYOUT_INIT, WGPU_VERTEX_BUFFER_LAYOUT_INIT };
    vbls[0].stepMode = WGPUVertexStepMode_Vertex;   vbls[0].arrayStride = 64; vbls[0].attributeCount = 6; vbls[0].attributes = v_attrs;
    vbls[1].stepMode = WGPUVertexStepMode_Instance; vbls[1].arrayStride = 64; vbls[1].attributeCount = 4; vbls[1].attributes = i_attrs;

    WGPUFragmentState world_frag = WGPU_FRAGMENT_STATE_INIT;
    world_frag.module = g_host.shader; world_frag.entryPoint = sv("fs_gbuf_world");
    world_frag.targetCount = 4; world_frag.targets = gbuf_cts;
    WGPUDepthStencilState world_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    world_depth.format = WGPUTextureFormat_Depth24Plus;
    world_depth.depthWriteEnabled = WGPUOptionalBool_True;
    world_depth.depthCompare = WGPUCompareFunction_Less;
    WGPURenderPipelineDescriptor world_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    world_rpd.layout = g_host.world_pipe_layout;
    world_rpd.vertex.module = g_host.shader; world_rpd.vertex.entryPoint = sv("vs_gbuf_world");
    world_rpd.vertex.bufferCount = 2; world_rpd.vertex.buffers = vbls;
    world_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    world_rpd.primitive.frontFace = WGPUFrontFace_CCW; world_rpd.primitive.cullMode = WGPUCullMode_None;
    world_rpd.depthStencil = &world_depth; world_rpd.multisample.count = 1; world_rpd.multisample.mask = 0xFFFFFFFFu;
    world_rpd.fragment = &world_frag;
    g_host.world_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &world_rpd);
    if (!g_host.world_pipeline) return -6;

    /* 2B. Shadow depth-only pipeline */
    WGPUFragmentState shadow_frag = WGPU_FRAGMENT_STATE_INIT;
    shadow_frag.module = g_host.shadow_shader; shadow_frag.entryPoint = sv("fs_depth");
    shadow_frag.targetCount = 0; shadow_frag.targets = NULL;
    WGPUDepthStencilState shadow_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    shadow_depth.format = WGPUTextureFormat_Depth32Float;
    shadow_depth.depthWriteEnabled = WGPUOptionalBool_True;
    shadow_depth.depthCompare = WGPUCompareFunction_LessEqual;
    shadow_depth.depthBias = 2; shadow_depth.depthBiasSlopeScale = 1.75f; shadow_depth.depthBiasClamp = 0.01f;
    WGPURenderPipelineDescriptor shadow_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    shadow_rpd.layout = g_host.shadow_pipe_layout;
    shadow_rpd.vertex.module = g_host.shadow_shader; shadow_rpd.vertex.entryPoint = sv("vs_depth");
    shadow_rpd.vertex.bufferCount = 2; shadow_rpd.vertex.buffers = vbls;
    shadow_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    shadow_rpd.primitive.frontFace = WGPUFrontFace_CCW; shadow_rpd.primitive.cullMode = WGPUCullMode_None;
    shadow_rpd.depthStencil = &shadow_depth; shadow_rpd.multisample.count = 1; shadow_rpd.multisample.mask = 0xFFFFFFFFu;
    shadow_rpd.fragment = &shadow_frag;
    g_host.shadow_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &shadow_rpd);
    if (!g_host.shadow_pipeline) return -60;

    /* 3. Landscape splatmap G-buffer pipeline */
    WGPUFragmentState land_frag = WGPU_FRAGMENT_STATE_INIT;
    land_frag.module = g_host.land_shader; land_frag.entryPoint = sv("fs_gbuf_land");
    land_frag.targetCount = 4; land_frag.targets = gbuf_cts;
    WGPURenderPipelineDescriptor land_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    land_rpd.layout = g_host.land_pipe_layout;
    land_rpd.vertex.module = g_host.land_shader; land_rpd.vertex.entryPoint = sv("vs_gbuf_land");
    land_rpd.vertex.bufferCount = 2; land_rpd.vertex.buffers = vbls;
    land_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    land_rpd.primitive.frontFace = WGPUFrontFace_CCW; land_rpd.primitive.cullMode = WGPUCullMode_None;
    land_rpd.depthStencil = &world_depth; land_rpd.multisample.count = 1; land_rpd.multisample.mask = 0xFFFFFFFFu;
    land_rpd.fragment = &land_frag;
    g_host.land_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &land_rpd);
    if (!g_host.land_pipeline) return -61;

    /* 4. Ocean G-buffer alpha-blend pipeline */
    WGPUFragmentState ocean_frag = WGPU_FRAGMENT_STATE_INIT;
    ocean_frag.module = g_host.ocean_shader; ocean_frag.entryPoint = sv("fs_gbuf_ocean");
    ocean_frag.targetCount = 4; ocean_frag.targets = ocean_cts;
    WGPUDepthStencilState ocean_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    ocean_depth.format = WGPUTextureFormat_Depth24Plus;
    ocean_depth.depthWriteEnabled = WGPUOptionalBool_False;
    ocean_depth.depthCompare = WGPUCompareFunction_Less;
    WGPURenderPipelineDescriptor ocean_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    ocean_rpd.layout = g_host.ocean_pipe_layout;
    ocean_rpd.vertex.module = g_host.ocean_shader; ocean_rpd.vertex.entryPoint = sv("vs_gbuf_ocean");
    ocean_rpd.vertex.bufferCount = 2; ocean_rpd.vertex.buffers = vbls;
    ocean_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    ocean_rpd.primitive.frontFace = WGPUFrontFace_CCW; ocean_rpd.primitive.cullMode = WGPUCullMode_None;
    ocean_rpd.depthStencil = &ocean_depth; ocean_rpd.multisample.count = 1; ocean_rpd.multisample.mask = 0xFFFFFFFFu;
    ocean_rpd.fragment = &ocean_frag;
    g_host.ocean_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ocean_rpd);
    if (!g_host.ocean_pipeline) return -62;

    /* 4B. Additive emissive beam & 4C. Alpha-blended SubUV fire flipbook pipelines */
    WGPUFragmentState beam_frag = WGPU_FRAGMENT_STATE_INIT;
    beam_frag.module = g_host.shader; beam_frag.entryPoint = sv("fs_gbuf_beam");
    beam_frag.targetCount = 4; beam_frag.targets = beam_cts;
    WGPUDepthStencilState beam_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    beam_depth.format = WGPUTextureFormat_Depth24Plus;
    beam_depth.depthWriteEnabled = WGPUOptionalBool_False;
    beam_depth.depthCompare = WGPUCompareFunction_LessEqual;
    WGPURenderPipelineDescriptor beam_rpd = world_rpd;
    beam_rpd.depthStencil = &beam_depth;
    beam_rpd.fragment = &beam_frag;
    g_host.beam_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &beam_rpd);
    if (!g_host.beam_pipeline) return -64;

    WGPUFragmentState flame_frag = beam_frag;
    flame_frag.targets = flame_cts;
    WGPURenderPipelineDescriptor flame_rpd = beam_rpd;
    flame_rpd.fragment = &flame_frag;
    g_host.flame_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &flame_rpd);
    if (!g_host.flame_pipeline) return -65;

    /* 5. Real Wildcard UE 4.5 DXBC TDynamicSkyLightDiffusePS & FPostProcessTonemapPS0 pipelines */
    if (g_host.def_light_shader) {
        WGPUBindGroupLayoutEntry de[18];
        for (uint32_t i = 0; i < 18u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; de[i] = init; de[i].visibility = WGPUShaderStage_Fragment; }
        de[0].binding = 0; de[0].buffer.type = WGPUBufferBindingType_Uniform;
        de[1].binding = 1; de[1].buffer.type = WGPUBufferBindingType_Uniform;
        for (uint32_t i = 0; i < 8u; i++) { de[2u + i].binding = 16u + i; de[2u + i].sampler.type = WGPUSamplerBindingType_Filtering; }
        for (uint32_t i = 0; i < 8u; i++) { de[10u + i].binding = 32u + i; de[10u + i].texture.sampleType = WGPUTextureSampleType_Float; de[10u + i].texture.viewDimension = WGPUTextureViewDimension_2D; }
        WGPUBindGroupLayoutDescriptor dbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; dbgld.entryCount = 18; dbgld.entries = de;
        g_host.def_light_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &dbgld);
        WGPUPipelineLayoutDescriptor dpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; dpld.bindGroupLayoutCount = 1; dpld.bindGroupLayouts = &g_host.def_light_bgl;
        g_host.def_light_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &dpld);

        WGPUBlendState dl_add = WGPU_BLEND_STATE_INIT;
        dl_add.color.operation = WGPUBlendOperation_Add; dl_add.color.srcFactor = WGPUBlendFactor_One; dl_add.color.dstFactor = WGPUBlendFactor_One;
        dl_add.alpha.operation = WGPUBlendOperation_Add; dl_add.alpha.srcFactor = WGPUBlendFactor_Zero; dl_add.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState dct = WGPU_COLOR_TARGET_STATE_INIT; dct.format = WGPUTextureFormat_RGBA16Float; dct.blend = &dl_add; dct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState df = WGPU_FRAGMENT_STATE_INIT; df.module = g_host.def_light_shader; df.entryPoint = sv("fs_lit_dxbc"); df.targetCount = 1; df.targets = &dct;
        WGPURenderPipelineDescriptor drpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        drpd.layout = g_host.def_light_pipe_layout;
        drpd.vertex.module = g_host.def_light_shader; drpd.vertex.entryPoint = sv("vs_lit_dxbc");
        drpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        drpd.primitive.frontFace = WGPUFrontFace_CCW; drpd.primitive.cullMode = WGPUCullMode_None;
        drpd.multisample.count = 1; drpd.multisample.mask = 0xFFFFFFFFu;
        drpd.fragment = &df;
        g_host.def_light_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &drpd);

        WGPUBufferDescriptor db0 = WGPU_BUFFER_DESCRIPTOR_INIT; db0.size = 48u * 16u; db0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.def_light_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &db0);
        WGPUBufferDescriptor db1 = WGPU_BUFFER_DESCRIPTOR_INIT; db1.size = 6u * 16u; db1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.def_light_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &db1);
    }
    if (g_host.skylight_shader) {
        WGPUBindGroupLayoutEntry se[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; se[i] = init; se[i].visibility = WGPUShaderStage_Fragment; }
        se[0].binding = 0;  se[0].buffer.type = WGPUBufferBindingType_Uniform;
        se[1].binding = 1;  se[1].buffer.type = WGPUBufferBindingType_Uniform;
        se[2].binding = 16; se[2].sampler.type = WGPUSamplerBindingType_Filtering;
        se[3].binding = 17; se[3].sampler.type = WGPUSamplerBindingType_Filtering;
        se[4].binding = 18; se[4].sampler.type = WGPUSamplerBindingType_Filtering;
        se[5].binding = 32; se[5].texture.sampleType = WGPUTextureSampleType_Float; se[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        se[6].binding = 33; se[6].texture.sampleType = WGPUTextureSampleType_Float; se[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        se[7].binding = 34; se[7].texture.sampleType = WGPUTextureSampleType_Float; se[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor sbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; sbgld.entryCount = 8; sbgld.entries = se;
        g_host.skylight_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sbgld);
        WGPUPipelineLayoutDescriptor spld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; spld.bindGroupLayoutCount = 1; spld.bindGroupLayouts = &g_host.skylight_bgl;
        g_host.skylight_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &spld);

        WGPUColorTargetState hct = WGPU_COLOR_TARGET_STATE_INIT; hct.format = WGPUTextureFormat_RGBA16Float; hct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState sf = WGPU_FRAGMENT_STATE_INIT; sf.module = g_host.skylight_shader; sf.entryPoint = sv("fs_sky_dxbc"); sf.targetCount = 1; sf.targets = &hct;
        WGPURenderPipelineDescriptor srpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        srpd.layout = g_host.skylight_pipe_layout;
        srpd.vertex.module = g_host.skylight_shader; srpd.vertex.entryPoint = sv("vs_sky_dxbc");
        srpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        srpd.primitive.frontFace = WGPUFrontFace_CCW; srpd.primitive.cullMode = WGPUCullMode_None;
        srpd.multisample.count = 1; srpd.multisample.mask = 0xFFFFFFFFu;
        srpd.fragment = &sf;
        g_host.skylight_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &srpd);
    }
    if (g_host.tonemap_shader) {
        WGPUBindGroupLayoutEntry te[10];
        for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; te[i] = init; te[i].visibility = WGPUShaderStage_Fragment; }
        te[0].binding = 0;  te[0].buffer.type = WGPUBufferBindingType_Uniform;
        te[1].binding = 1;  te[1].buffer.type = WGPUBufferBindingType_Uniform;
        te[2].binding = 16; te[2].sampler.type = WGPUSamplerBindingType_Filtering;
        te[3].binding = 17; te[3].sampler.type = WGPUSamplerBindingType_Filtering;
        te[4].binding = 18; te[4].sampler.type = WGPUSamplerBindingType_Filtering;
        te[5].binding = 19; te[5].sampler.type = WGPUSamplerBindingType_Filtering;
        te[6].binding = 32; te[6].texture.sampleType = WGPUTextureSampleType_Float; te[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        te[7].binding = 33; te[7].texture.sampleType = WGPUTextureSampleType_Float; te[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        te[8].binding = 34; te[8].texture.sampleType = WGPUTextureSampleType_Float; te[8].texture.viewDimension = WGPUTextureViewDimension_2D;
        te[9].binding = 35; te[9].texture.sampleType = WGPUTextureSampleType_Float; te[9].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor tbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; tbgld.entryCount = 10; tbgld.entries = te;
        g_host.tonemap_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &tbgld);
        WGPUPipelineLayoutDescriptor tpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; tpld.bindGroupLayoutCount = 1; tpld.bindGroupLayouts = &g_host.tonemap_bgl;
        g_host.tonemap_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &tpld);

        WGPUColorTargetState tct = WGPU_COLOR_TARGET_STATE_INIT; tct.format = WGPUTextureFormat_BGRA8Unorm; tct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState tf = WGPU_FRAGMENT_STATE_INIT; tf.module = g_host.tonemap_shader; tf.entryPoint = sv("fs_tm_dxbc"); tf.targetCount = 1; tf.targets = &tct;
        WGPURenderPipelineDescriptor trpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        trpd.layout = g_host.tonemap_pipe_layout;
        trpd.vertex.module = g_host.tonemap_shader; trpd.vertex.entryPoint = sv("vs_tm_dxbc");
        trpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        trpd.primitive.frontFace = WGPUFrontFace_CCW; trpd.primitive.cullMode = WGPUCullMode_None;
        trpd.multisample.count = 1; trpd.multisample.mask = 0xFFFFFFFFu;
        trpd.fragment = &tf;
        g_host.tonemap_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &trpd);

        WGPUDepthStencilState prev_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
        prev_ds.format = WGPUTextureFormat_Depth24Plus;
        prev_ds.depthWriteEnabled = WGPUOptionalBool_False;
        prev_ds.depthCompare = WGPUCompareFunction_Greater;
        trpd.depthStencil = &prev_ds;
        g_host.tonemap_preview_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &trpd);
    }

    /* 6. Real cooked UMG + UFont SDF 2D UI pipeline (48B vertex: pos_uv, color, params; alpha-blended over 3D world) */
    WGPUVertexAttribute umg_attrs[3] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  0 },
        { NULL, WGPUVertexFormat_Float32x4, 16, 1 },
        { NULL, WGPUVertexFormat_Float32x4, 32, 2 },
    };
    WGPUVertexBufferLayout umg_vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    umg_vbl.stepMode = WGPUVertexStepMode_Vertex;
    umg_vbl.arrayStride = 48;
    umg_vbl.attributeCount = 3;
    umg_vbl.attributes = umg_attrs;

    WGPUBufferDescriptor ucb0d = WGPU_BUFFER_DESCRIPTOR_INIT;
    ucb0d.size = 32u;
    ucb0d.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.umg_cb0_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ucb0d);
    if (g_host.umg_cb0_buf) {
        /* cb0[0].x = 1.0 (display gamma already applied in umg_ui.blood); cb0[1] = border UV rect */
        float ucb0_init[8] = { 1.0f, 0.0f, 0.0f, 0.0f, 0.0f, 1.0f, 0.0f, 1.0f };
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.umg_cb0_buf, 0, ucb0_init, sizeof(ucb0_init));
    }

    WGPUShaderModule s_mods[4] = { g_host.umg_shader, g_host.umg_sdf_shader, g_host.umg_font_shader, g_host.umg_border_shader };
    WGPURenderPipeline *s_pipes[4] = { &g_host.umg_pipeline, &g_host.umg_sdf_pipeline, &g_host.umg_font_pipeline, &g_host.umg_border_pipeline };
    for (int si = 0; si < 4; si++) {
        *s_pipes[si] = NULL;
        if (!s_mods[si]) continue;
        WGPUFragmentState umg_frag = WGPU_FRAGMENT_STATE_INIT;
        umg_frag.module = s_mods[si];
        umg_frag.entryPoint = sv("fs_umg_ui");
        umg_frag.targetCount = 1;
        umg_frag.targets = &ct_alpha;

        WGPURenderPipelineDescriptor umg_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        umg_rpd.layout = g_host.umg_pipe_layout;
        umg_rpd.vertex.module = s_mods[si];
        umg_rpd.vertex.entryPoint = sv("vs_umg_ui");
        umg_rpd.vertex.bufferCount = 1;
        umg_rpd.vertex.buffers = &umg_vbl;
        umg_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        umg_rpd.primitive.frontFace = WGPUFrontFace_CCW;
        umg_rpd.primitive.cullMode = WGPUCullMode_None;
        umg_rpd.depthStencil = NULL;
        umg_rpd.multisample.count = 1;
        umg_rpd.multisample.mask = 0xFFFFFFFFu;
        umg_rpd.fragment = &umg_frag;
        *s_pipes[si] = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &umg_rpd);
        if (!*s_pipes[si]) return -65 - si;
    }

    /* 6B. Real cooked PanelBackgroundAnimation UI Material Shader pipeline (from runtime DXBC->WGSL) */
    g_host.umg_panel_bg_pipeline = NULL;
    if (g_host.umg_panel_bg_shader) {
        WGPUFragmentState pba_frag = WGPU_FRAGMENT_STATE_INIT;
        pba_frag.module = g_host.umg_panel_bg_shader;
        pba_frag.entryPoint = sv("fs_umg_panel_bg");
        pba_frag.targetCount = 1;
        pba_frag.targets = &ct_alpha;

        WGPURenderPipelineDescriptor pba_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        pba_rpd.layout = g_host.umg_panel_bg_pipe_layout;
        pba_rpd.vertex.module = g_host.umg_panel_bg_shader;
        pba_rpd.vertex.entryPoint = sv("vs_umg_panel_bg");
        pba_rpd.vertex.bufferCount = 1;
        pba_rpd.vertex.buffers = &umg_vbl;
        pba_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        pba_rpd.primitive.frontFace = WGPUFrontFace_CCW;
        pba_rpd.primitive.cullMode = WGPUCullMode_None;
        pba_rpd.depthStencil = NULL;
        pba_rpd.multisample.count = 1;
        pba_rpd.multisample.mask = 0xFFFFFFFFu;
        pba_rpd.fragment = &pba_frag;
        g_host.umg_panel_bg_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &pba_rpd);
        if (!g_host.umg_panel_bg_pipeline) return -66;
    }

    WGPUBufferDescriptor ubd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ubd.size = FRAME_UNIFORM_BUF_SIZE;
    ubd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.uniform_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);
    g_host.preview_uniform_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);

    /* 2048x2048 Depth32Float Directional Shadow Map + Linear Comparison PCF Sampler */
    WGPUTextureDescriptor shtd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    shtd.size = (WGPUExtent3D){ SHADOW_MAP_SIZE, SHADOW_MAP_SIZE, 1 };
    shtd.mipLevelCount = 1;
    shtd.sampleCount = 1;
    shtd.dimension = WGPUTextureDimension_2D;
    shtd.format = WGPUTextureFormat_Depth32Float;
    shtd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    g_host.shadow_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &shtd);
    if (!g_host.shadow_tex) return -132;
    g_host.shadow_view = g_api.wgpuTextureCreateView(g_host.shadow_tex, NULL);
    if (!g_host.shadow_view) return -133;

    WGPUSamplerDescriptor shsamp = WGPU_SAMPLER_DESCRIPTOR_INIT;
    shsamp.addressModeU = WGPUAddressMode_ClampToEdge;
    shsamp.addressModeV = WGPUAddressMode_ClampToEdge;
    shsamp.addressModeW = WGPUAddressMode_ClampToEdge;
    shsamp.magFilter = WGPUFilterMode_Linear;
    shsamp.minFilter = WGPUFilterMode_Linear;
    shsamp.mipmapFilter = WGPUMipmapFilterMode_Nearest;
    shsamp.compare = WGPUCompareFunction_LessEqual;
    shsamp.maxAnisotropy = 1;
    g_host.shadow_sampler = g_api.wgpuDeviceCreateSampler(g_host.device, &shsamp);
    if (!g_host.shadow_sampler) return -134;

    WGPUBindGroupEntry sh_frame_bge = WGPU_BIND_GROUP_ENTRY_INIT;
    sh_frame_bge.binding = 0;
    sh_frame_bge.buffer = g_host.uniform_buf;
    sh_frame_bge.offset = 0;
    sh_frame_bge.size = FRAME_UNIFORM_BUF_SIZE;
    WGPUBindGroupDescriptor sh_frame_bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    sh_frame_bgd.layout = g_host.shadow_frame_bgl;
    sh_frame_bgd.entryCount = 1;
    sh_frame_bgd.entries = &sh_frame_bge;
    g_host.shadow_frame_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &sh_frame_bgd);

    WGPUBindGroupEntry frame_bges[3] = {
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
    };
    frame_bges[0].binding = 0;
    frame_bges[0].buffer = g_host.uniform_buf;
    frame_bges[0].offset = 0;
    frame_bges[0].size = FRAME_UNIFORM_BUF_SIZE;
    frame_bges[1].binding = 1;
    frame_bges[1].textureView = g_host.shadow_view;
    frame_bges[2].binding = 2;
    frame_bges[2].sampler = g_host.shadow_sampler;
    WGPUBindGroupDescriptor frame_bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    frame_bgd.layout = g_host.frame_bgl;
    frame_bgd.entryCount = 3;
    frame_bgd.entries = frame_bges;
    g_host.frame_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &frame_bgd);

    WGPUBindGroupEntry pframe_bges[3] = {
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
    };
    pframe_bges[0].binding = 0;
    pframe_bges[0].buffer = g_host.preview_uniform_buf;
    pframe_bges[0].offset = 0;
    pframe_bges[0].size = FRAME_UNIFORM_BUF_SIZE;
    pframe_bges[1].binding = 1;
    pframe_bges[1].textureView = g_host.shadow_view;
    pframe_bges[2].binding = 2;
    pframe_bges[2].sampler = g_host.shadow_sampler;
    WGPUBindGroupDescriptor pframe_bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    pframe_bgd.layout = g_host.frame_bgl;
    pframe_bgd.entryCount = 3;
    pframe_bgd.entries = pframe_bges;
    g_host.preview_frame_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &pframe_bgd);

    /* Linear repeating sampler + 1x1 default white diffuse & flat normal fallback textures */
    WGPUSamplerDescriptor samp = WGPU_SAMPLER_DESCRIPTOR_INIT;
    samp.addressModeU = WGPUAddressMode_Repeat;
    samp.addressModeV = WGPUAddressMode_Repeat;
    samp.addressModeW = WGPUAddressMode_Repeat;
    samp.magFilter = WGPUFilterMode_Linear;
    samp.minFilter = WGPUFilterMode_Linear;
    samp.mipmapFilter = WGPUMipmapFilterMode_Linear;
    samp.maxAnisotropy = 1;
    g_host.linear_sampler = g_api.wgpuDeviceCreateSampler(g_host.device, &samp);
    if (!g_host.linear_sampler) return -13;

    WGPUSamplerDescriptor csamp = WGPU_SAMPLER_DESCRIPTOR_INIT;
    csamp.addressModeU = WGPUAddressMode_ClampToEdge;
    csamp.addressModeV = WGPUAddressMode_ClampToEdge;
    csamp.addressModeW = WGPUAddressMode_ClampToEdge;
    csamp.magFilter = WGPUFilterMode_Linear;
    csamp.minFilter = WGPUFilterMode_Linear;
    csamp.mipmapFilter = WGPUMipmapFilterMode_Linear;
    csamp.maxAnisotropy = 1;
    g_host.clamp_sampler = g_api.wgpuDeviceCreateSampler(g_host.device, &csamp);
    if (!g_host.clamp_sampler) return -131;

    const uint8_t white_px[4] = { 255u, 255u, 255u, 255u };
    const uint8_t flat_n_px[4] = { 128u, 128u, 255u, 255u };
    if (create_gpu_texture_2d(ARK_TEX_RGBA8, 1, 1, white_px, 4, &g_host.default_white_tex, &g_host.default_white_view) != 0) return -14;
    if (create_gpu_texture_2d(ARK_TEX_RGBA8, 1, 1, flat_n_px, 4, &g_host.default_norm_tex, &g_host.default_norm_view) != 0) return -15;

    MatUniformData def_mat;
    init_default_mat_data(&def_mat);
    WGPUBufferDescriptor dmbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    dmbd.size = sizeof(MatUniformData);
    dmbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.default_mat_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &dmbd);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.default_mat_buf, 0, &def_mat, sizeof(MatUniformData));

    WGPUBindGroupEntry dm_entries[4] = {
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
    };
    dm_entries[0].binding = 0; dm_entries[0].textureView = g_host.default_white_view;
    dm_entries[1].binding = 1; dm_entries[1].textureView = g_host.default_norm_view;
    dm_entries[2].binding = 2; dm_entries[2].sampler = g_host.linear_sampler;
    dm_entries[3].binding = 3; dm_entries[3].buffer = g_host.default_mat_buf; dm_entries[3].offset = 0; dm_entries[3].size = sizeof(MatUniformData);
    WGPUBindGroupDescriptor dm_bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    dm_bgd.layout = g_host.mat_bgl;
    dm_bgd.entryCount = 4;
    dm_bgd.entries = dm_entries;
    g_host.default_mat_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &dm_bgd);

    /* Default landscape uniform buffer + bind group */
    g_host.land_data.p0[0] = -10.0f; /* sea_y_m */
    g_host.land_data.p0[1] = 0.18f;  /* detail_scale */
    g_host.land_data.p0[2] = 0.036f; /* macro_scale */
    g_host.land_data.p0[3] = 1.05f;  /* normal_strength */
    g_host.land_data.p1[0] = 0.0f;
    WGPUBufferDescriptor lubd = WGPU_BUFFER_DESCRIPTOR_INIT;
    lubd.size = sizeof(LandUniformData);
    lubd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.land_uni_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &lubd);
    if (!g_host.land_uni_buf) return -16;
    if (rebuild_landscape_bg() != 0) return -17;

    /* Shared identity 64B instance (identity 3x4 affine + tint=(1,1,1,1)) */
    const float ident[16] = {
        1.0f, 0.0f, 0.0f, 0.0f,
        0.0f, 1.0f, 0.0f, 0.0f,
        0.0f, 0.0f, 1.0f, 0.0f,
        1.0f, 1.0f, 1.0f, 1.0f
    };
    WGPUBufferDescriptor ibd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ibd.size = sizeof(ident);
    ibd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    g_host.identity_inst_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd);
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.identity_inst_buf, 0, ident, sizeof(ident));

    /* Create DXBC SkyLight & Tonemap uniform buffers + 16x16x16 identity 3D color-grading LUT */
    {
        WGPUBufferDescriptor cbd = WGPU_BUFFER_DESCRIPTOR_INIT;
        cbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        cbd.size = 64u;        g_host.skylight_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &cbd);
        cbd.size = 130u * 16u; g_host.skylight_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &cbd);
        cbd.size = 33u * 16u;  g_host.tonemap_cb0  = g_api.wgpuDeviceCreateBuffer(g_host.device, &cbd);
        cbd.size = 16u;        g_host.tonemap_cb1  = g_api.wgpuDeviceCreateBuffer(g_host.device, &cbd);

        uint8_t lut[16 * 16 * 16 * 4];
        for (uint32_t b = 0; b < 16u; b++) {
            for (uint32_t g = 0; g < 16u; g++) {
                for (uint32_t r = 0; r < 16u; r++) {
                    size_t idx = ((size_t)(b * 16u + g) * 16u + r) * 4u;
                    lut[idx + 0u] = (uint8_t)((r * 255u) / 15u);
                    lut[idx + 1u] = (uint8_t)((g * 255u) / 15u);
                    lut[idx + 2u] = (uint8_t)((b * 255u) / 15u);
                    lut[idx + 3u] = 255u;
                }
            }
        }
        WGPUTextureDescriptor ltd = WGPU_TEXTURE_DESCRIPTOR_INIT;
        ltd.size = (WGPUExtent3D){ 16, 16, 16 };
        ltd.mipLevelCount = 1; ltd.sampleCount = 1;
        ltd.dimension = WGPUTextureDimension_3D;
        ltd.format = WGPUTextureFormat_RGBA8Unorm;
        ltd.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
        g_host.lut_3d_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &ltd);
        if (g_host.lut_3d_tex) {
            WGPUTextureViewDescriptor lvd = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
            lvd.dimension = WGPUTextureViewDimension_3D;
            lvd.format = WGPUTextureFormat_RGBA8Unorm;
            lvd.mipLevelCount = 1; lvd.arrayLayerCount = 1;
            g_host.lut_3d_view = g_api.wgpuTextureCreateView(g_host.lut_3d_tex, &lvd);
            WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
            dst.texture = g_host.lut_3d_tex; dst.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
            lay.bytesPerRow = 16u * 4u; lay.rowsPerImage = 16u;
            WGPUExtent3D ext = { 16, 16, 16 };
            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, lut, sizeof(lut), &lay, &ext);
        }
    }

    return create_render_targets(width, height);
}

int32_t ark_wgpu_resize(uint32_t width, uint32_t height) {
    if (!g_host.device || width == 0 || height == 0) return -1;
    if (width == g_host.width && height == g_host.height) return 0;
    int32_t rc = create_render_targets(width, height);
    if (rc != 0) return rc;
    configure_attached_surface();
    return 0;
}

int32_t ark_wgpu_upload_mesh_slot(
    uint32_t slot,
    const uint8_t *verts, size_t vlen,
    const uint8_t *idxs, size_t ilen,
    uint32_t index_count
) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || !verts || !idxs || vlen == 0 || ilen == 0) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->vbo) { g_api.wgpuBufferRelease(ms->vbo); ms->vbo = NULL; }
    if (ms->ibo) { g_api.wgpuBufferRelease(ms->ibo); ms->ibo = NULL; }

    WGPUBufferDescriptor vbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    vbd.size = (uint64_t)((vlen + 3u) & ~3u);
    vbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    ms->vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
    if (!ms->vbo) return -2;
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->vbo, 0, verts, vlen);

    WGPUBufferDescriptor ibd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ibd.size = (uint64_t)((ilen + 3u) & ~3u);
    ibd.usage = WGPUBufferUsage_Index | WGPUBufferUsage_CopyDst;
    ms->ibo = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd);
    if (!ms->ibo) { g_api.wgpuBufferRelease(ms->vbo); ms->vbo = NULL; return -3; }
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->ibo, 0, idxs, ilen);

    ms->index_count = index_count;
    if (ms->instance_count == 0) ms->instance_count = 1;
    ms->active = 1;
    if (slot + 1u > g_host.max_slot_used) g_host.max_slot_used = slot + 1u;
    return 0;
}

int32_t ark_wgpu_upload_instances_mat4x3(uint32_t slot, const uint8_t *insts, size_t len, uint32_t count) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || !insts || count == 0) return -1;
    size_t need = (size_t)count * 64u;
    if (len < need) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->inst_buf) { g_api.wgpuBufferRelease(ms->inst_buf); ms->inst_buf = NULL; }
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = (uint64_t)((need + 3u) & ~3u);
    bd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    ms->inst_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (!ms->inst_buf) return -2;
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->inst_buf, 0, insts, need);
    ms->instance_count = count;
    return 0;
}

int32_t ark_wgpu_upload_instances(uint32_t slot, const uint8_t *insts, size_t len, uint32_t count) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || !insts || count == 0) return -1;
    if (len < (size_t)count * 32u) return -1;
    /* Expand legacy 32B (px, py, pz, scale, yaw, tr, tg, tb) records into 64B mat3x4+tint. */
    float *mat_buf = (float *)malloc((size_t)count * 16u * sizeof(float));
    if (!mat_buf) return -2;
    for (uint32_t i = 0; i < count; i++) {
        float src[8];
        memcpy(src, insts + (size_t)i * 32u, 32u);
        float px = src[0], py = src[1], pz = src[2], sc = src[3];
        float yaw = src[4], tr = src[5], tg = src[6], tb = src[7];
        float cy = cosf(yaw), sy = sinf(yaw);
        float *dst = mat_buf + (size_t)i * 16u;
        dst[0] = sc * cy;  dst[1] = 0.0f; dst[2] = -sc * sy; dst[3] = px;
        dst[4] = 0.0f;     dst[5] = sc;   dst[6] = 0.0f;     dst[7] = py;
        dst[8] = sc * sy;  dst[9] = 0.0f; dst[10] = sc * cy; dst[11] = pz;
        dst[12] = tr;      dst[13] = tg;  dst[14] = tb;      dst[15] = 1.0f;
    }
    int32_t rc = ark_wgpu_upload_instances_mat4x3(slot, (const uint8_t *)mat_buf, (size_t)count * 64u, count);
    free(mat_buf);
    return rc;
}

int32_t ark_wgpu_set_slot_bounds(
    uint32_t slot,
    float min_x, float min_y, float min_z,
    float max_x, float max_y, float max_z
) {
    if (slot >= MAX_MESH_SLOTS) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    ms->bounds_min[0] = min_x;
    ms->bounds_min[1] = min_y;
    ms->bounds_min[2] = min_z;
    ms->bounds_max[0] = max_x;
    ms->bounds_max[1] = max_y;
    ms->bounds_max[2] = max_z;
    ms->has_bounds = 1u;
    return 0;
}

int32_t ark_wgpu_get_frame_stats(uint8_t *out, size_t out_len) {
    if (!out || out_len < 40u) return -1;
    memcpy(out + 0,  &g_host.last_stats.main_draw_calls,    4u);
    memcpy(out + 4,  &g_host.last_stats.shadow_draw_calls,  4u);
    memcpy(out + 8,  &g_host.last_stats.total_draw_calls,   4u);
    memcpy(out + 12, &g_host.last_stats.visible_slots,      4u);
    memcpy(out + 16, &g_host.last_stats.culled_slots,       4u);
    memcpy(out + 20, &g_host.last_stats.total_active_slots, 4u);
    memcpy(out + 24, &g_host.last_stats.drawn_instances,    8u);
    memcpy(out + 32, &g_host.last_stats.drawn_triangles,    8u);
    return 0;
}

int32_t ark_wgpu_set_slot_diffuse(
    uint32_t slot,
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len
) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(fmt_code, width, height, pixels, len, &tex, &view);
    if (rc != 0) return rc;
    if (ms->diff_view) g_api.wgpuTextureViewRelease(ms->diff_view);
    if (ms->diff_tex) g_api.wgpuTextureRelease(ms->diff_tex);
    ms->diff_tex = tex;
    ms->diff_view = view;
    ms->mat_data.flags[0] = 1.0f;
    return rebuild_slot_mat_bg(ms);
}

int32_t ark_wgpu_set_slot_normal(
    uint32_t slot,
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len
) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(fmt_code, width, height, pixels, len, &tex, &view);
    if (rc != 0) return rc;
    if (ms->norm_view) g_api.wgpuTextureViewRelease(ms->norm_view);
    if (ms->norm_tex) g_api.wgpuTextureRelease(ms->norm_tex);
    ms->norm_tex = tex;
    ms->norm_view = view;
    ms->mat_data.flags[1] = 1.0f;
    return rebuild_slot_mat_bg(ms);
}

int32_t ark_wgpu_set_slot_material(
    uint32_t slot,
    float alpha_cutoff,
    float roughness,
    float spec_strength,
    float normal_strength,
    float emissive_boost
) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    ms->mat_data.flags[2] = alpha_cutoff;
    ms->mat_data.flags[3] = roughness;
    ms->mat_data.tuning[0] = spec_strength;
    ms->mat_data.tuning[1] = normal_strength;
    ms->mat_data.tuning[2] = emissive_boost;
    ms->mat_data.tuning[3] = 0.1f;
    return rebuild_slot_mat_bg(ms);
}

int32_t ark_wgpu_set_slot_emissive(
    uint32_t slot,
    float r,
    float g,
    float b,
    uint32_t use_alpha_mask
) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    ms->mat_data.emissive_col[0] = r;
    ms->mat_data.emissive_col[1] = g;
    ms->mat_data.emissive_col[2] = b;
    ms->mat_data.emissive_col[3] = use_alpha_mask ? 1.0f : 0.0f;
    return rebuild_slot_mat_bg(ms);
}

int32_t ark_wgpu_mark_slot_kind(uint32_t slot, uint32_t kind) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS) return -1;
    g_host.meshes[slot].slot_kind = (uint8_t)kind;
    if (kind == SLOT_KIND_OCEAN) {
        MeshSlot *om = &g_host.meshes[slot];
        om->mat_data.flags[0] = 0.045f; om->mat_data.flags[1] = 0.095f;
        om->mat_data.flags[2] = 0.032f; om->mat_data.flags[3] = 0.018f;
        om->mat_data.tuning[0] = 0.08f; om->mat_data.tuning[1] = 0.55f;
        om->mat_data.tuning[2] = 0.92f; om->mat_data.tuning[3] = 0.10f;
        om->mat_data.emissive_col[0] = 0.02f; om->mat_data.emissive_col[1] = 0.24f;
        om->mat_data.emissive_col[2] = 0.26f; om->mat_data.emissive_col[3] = 0.22f;
        rebuild_slot_mat_bg(om);
    }
    return 0;
}

int32_t ark_wgpu_set_landscape_splatmap(uint32_t width, uint32_t height, const uint8_t *rgba, size_t len) {
    if (!g_host.device) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    if (g_host.land_splat_view) g_api.wgpuTextureViewRelease(g_host.land_splat_view);
    if (g_host.land_splat_tex) g_api.wgpuTextureRelease(g_host.land_splat_tex);
    g_host.land_splat_tex = tex;
    g_host.land_splat_view = view;
    g_host.land_data.p1[0] = 1.0f;
    return rebuild_landscape_bg();
}

int32_t ark_wgpu_set_landscape_layer(
    uint32_t layer,
    uint32_t is_normal,
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len
) {
    if (!g_host.device || layer >= LAND_LAYERS) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(fmt_code, width, height, pixels, len, &tex, &view);
    if (rc != 0) return rc;
    if (is_normal) {
        if (g_host.land_norm_view[layer]) g_api.wgpuTextureViewRelease(g_host.land_norm_view[layer]);
        if (g_host.land_norm_tex[layer]) g_api.wgpuTextureRelease(g_host.land_norm_tex[layer]);
        g_host.land_norm_tex[layer] = tex;
        g_host.land_norm_view[layer] = view;
    } else {
        if (g_host.land_diff_view[layer]) g_api.wgpuTextureViewRelease(g_host.land_diff_view[layer]);
        if (g_host.land_diff_tex[layer]) g_api.wgpuTextureRelease(g_host.land_diff_tex[layer]);
        g_host.land_diff_tex[layer] = tex;
        g_host.land_diff_view[layer] = view;
    }
    return rebuild_landscape_bg();
}

int32_t ark_wgpu_set_landscape_params(float sea_y_m, float detail_scale, float macro_scale, float normal_strength) {
    if (!g_host.device || !g_host.land_uni_buf) return -1;
    g_host.land_data.p0[0] = sea_y_m;
    g_host.land_data.p0[1] = detail_scale;
    g_host.land_data.p0[2] = macro_scale;
    g_host.land_data.p0[3] = normal_strength;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.land_uni_buf, 0, &g_host.land_data, sizeof(LandUniformData));
    return 0;
}

static void release_umg_tex_slot(UmgTexSlot *s) {
    if (s->bg) g_api.wgpuBindGroupRelease(s->bg);
    if (s->view) g_api.wgpuTextureViewRelease(s->view);
    if (s->tex) g_api.wgpuTextureRelease(s->tex);
    memset(s, 0, sizeof(*s));
}

int32_t ark_wgpu_umg_clear_batches(void) {
    for (uint32_t i = 0; i < g_host.umg_batch_count && i < MAX_UMG_BATCHES; i++) {
        g_host.umg_batches[i].index_count = 0;
    }
    g_host.umg_batch_count = 0;
    return 0;
}

int32_t ark_wgpu_umg_clear(void) {
    if (!g_api.lib) {
        g_host.umg_batch_count = 0;
        g_host.umg_enabled = 0;
        return 0;
    }
    for (uint32_t i = 0; i < MAX_UMG_TEXTURES; i++) {
        release_umg_tex_slot(&g_host.umg_textures[i]);
    }
    ark_wgpu_umg_clear_batches();
    return 0;
}

int32_t ark_wgpu_umg_upload_tex(uint32_t slot, uint32_t width, uint32_t height, const uint8_t *rgba, size_t len, uint32_t repeat_uv) {
    if (!g_host.device || slot >= MAX_UMG_TEXTURES || !rgba || width == 0 || height == 0 || len < (size_t)width * (size_t)height * 4u) return -1;
    UmgTexSlot *s = &g_host.umg_textures[slot];
    release_umg_tex_slot(s);

    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    s->tex = tex;
    s->view = view;

    WGPUBindGroupEntry bges[3] = {
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
    };
    bges[0].binding = 0;
    bges[0].buffer = g_host.umg_cb0_buf;
    bges[0].offset = 0;
    bges[0].size = 32u;
    bges[1].binding = 16;
    bges[1].sampler = repeat_uv ? g_host.linear_sampler : g_host.clamp_sampler;
    bges[2].binding = 32;
    bges[2].textureView = s->view;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.umg_bgl;
    bgd.entryCount = 3;
    bgd.entries = bges;
    s->bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (!s->bg) {
        release_umg_tex_slot(s);
        return -3;
    }
    s->active = 1u;
    return 0;
}

int32_t ark_wgpu_umg_set_panel_bg_textures(
    uint32_t w0, uint32_t h0, const uint8_t *rgba0, size_t len0,
    uint32_t w1, uint32_t h1, const uint8_t *rgba1, size_t len1,
    uint32_t w2, uint32_t h2, const uint8_t *rgba2, size_t len2,
    float time_sec
) {
    if (!g_host.device || !g_host.umg_panel_bg_bgl) return -1;
    const uint32_t ws[3] = { w0, w1, w2 };
    const uint32_t hs[3] = { h0, h1, h2 };
    const uint8_t *ptrs[3] = { rgba0, rgba1, rgba2 };
    const size_t lens[3] = { len0, len1, len2 };

    for (uint32_t i = 0; i < 3u; i++) {
        if (!ptrs[i] || ws[i] == 0 || hs[i] == 0) return -2;
        WGPUTexture tex = NULL;
        WGPUTextureView view = NULL;
        int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, ws[i], hs[i], ptrs[i], lens[i], &tex, &view);
        if (rc != 0) return rc;
        if (g_host.umg_pba_view[i]) g_api.wgpuTextureViewRelease(g_host.umg_pba_view[i]);
        if (g_host.umg_pba_tex[i]) g_api.wgpuTextureRelease(g_host.umg_pba_tex[i]);
        g_host.umg_pba_tex[i] = tex;
        g_host.umg_pba_view[i] = view;
    }

    if (!g_host.umg_pba_cb0) {
        WGPUBufferDescriptor ubd0 = WGPU_BUFFER_DESCRIPTOR_INIT;
        ubd0.size = 48u; ubd0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.umg_pba_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd0);
        WGPUBufferDescriptor ubd1 = WGPU_BUFFER_DESCRIPTOR_INIT;
        ubd1.size = 848u; ubd1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.umg_pba_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd1);
        WGPUBufferDescriptor ubd2 = WGPU_BUFFER_DESCRIPTOR_INIT;
        ubd2.size = 96u; ubd2.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.umg_pba_cb2 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd2);
        if (!g_host.umg_pba_cb0 || !g_host.umg_pba_cb1 || !g_host.umg_pba_cb2) return -3;
    }
    float cb0_data[12] = { 0.0f };
    cb0_data[8] = 0.45454544f; /* cb0[2].x: linear -> sRGB gamma inverse */
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.umg_pba_cb0, 0, cb0_data, sizeof(cb0_data));

    float cb1_data[212] = { 0.0f };
    cb1_data[52u * 4u + 2u] = time_sec; /* cb1[52].z: UE4 View.RealTime */
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.umg_pba_cb1, 0, cb1_data, sizeof(cb1_data));

    /* cb2[0..5] exact FMaterialUniformExpressionSet constants from PanelBackgroundAnimation.uasset */
    float cb2_data[24] = {
        0.0f,  0.0f,    0.0f,  0.0f,  /* cb2[0]: selection_col */
        0.33f, 1.0f,    0.0f,  0.0f,  /* cb2[1]: uv_tiling */
        0.0f,  0.6476f, 1.0f,  0.0f,  /* cb2[2]: highlight_col */
        0.05f, 10.0f,   0.5f,  10.0f, /* cb2[3]: time_scale, radius, density, waves_amount */
        10.0f, 1.0f,    0.05f, 0.60f, /* cb2[4]: crush_exp, noise_tiling, hex_flux_speed, opacity_add */
        0.67f, 0.12f,   0.0f,  0.0f   /* cb2[5]: max_opacity, min_opacity */
    };
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.umg_pba_cb2, 0, cb2_data, sizeof(cb2_data));

    if (g_host.umg_pba_bg) {
        g_api.wgpuBindGroupRelease(g_host.umg_pba_bg);
        g_host.umg_pba_bg = NULL;
    }
    WGPUBindGroupEntry bges[9] = {
        WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
    };
    bges[0].binding = 0;  bges[0].buffer = g_host.umg_pba_cb0; bges[0].offset = 0; bges[0].size = 48u;
    bges[1].binding = 1;  bges[1].buffer = g_host.umg_pba_cb1; bges[1].offset = 0; bges[1].size = 848u;
    bges[2].binding = 2;  bges[2].buffer = g_host.umg_pba_cb2; bges[2].offset = 0; bges[2].size = 96u;
    bges[3].binding = 16; bges[3].sampler = g_host.linear_sampler;
    bges[4].binding = 17; bges[4].sampler = g_host.linear_sampler;
    bges[5].binding = 18; bges[5].sampler = g_host.linear_sampler;
    bges[6].binding = 32; bges[6].textureView = g_host.umg_pba_view[0];
    bges[7].binding = 33; bges[7].textureView = g_host.umg_pba_view[1];
    bges[8].binding = 34; bges[8].textureView = g_host.umg_pba_view[2];
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.umg_panel_bg_bgl;
    bgd.entryCount = 9;
    bgd.entries = bges;
    g_host.umg_pba_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (!g_host.umg_pba_bg) return -4;
    g_host.umg_pba_ready = 1u;
    return 0;
}

int32_t ark_wgpu_umg_add_batch_clipped(
    uint32_t tex_slot,
    uint32_t shader_kind,
    uint32_t clip_x,
    uint32_t clip_y,
    uint32_t clip_w,
    uint32_t clip_h,
    const uint8_t *verts,
    size_t vlen,
    const uint8_t *inds,
    size_t ilen,
    uint32_t icount
) {
    if (!g_host.device || tex_slot >= MAX_UMG_TEXTURES || g_host.umg_batch_count >= MAX_UMG_BATCHES) return -1;
    if (icount == 0 || !verts || !inds || vlen == 0 || ilen == 0) return 0;
    UmgBatch *b = &g_host.umg_batches[g_host.umg_batch_count];
    uint64_t vneed = (uint64_t)((vlen + 3u) & ~3u);
    uint64_t ineed = (uint64_t)((ilen + 3u) & ~3u);
    if (!b->vbo || b->vbo_cap < vneed) {
        if (b->vbo) g_api.wgpuBufferRelease(b->vbo);
        WGPUBufferDescriptor vbd = WGPU_BUFFER_DESCRIPTOR_INIT;
        vbd.size = vneed;
        vbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
        b->vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
        if (!b->vbo) { b->vbo_cap = 0; return -2; }
        b->vbo_cap = vneed;
    }
    if (!b->ibo || b->ibo_cap < ineed) {
        if (b->ibo) g_api.wgpuBufferRelease(b->ibo);
        WGPUBufferDescriptor ibd = WGPU_BUFFER_DESCRIPTOR_INIT;
        ibd.size = ineed;
        ibd.usage = WGPUBufferUsage_Index | WGPUBufferUsage_CopyDst;
        b->ibo = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd);
        if (!b->ibo) { b->ibo_cap = 0; return -3; }
        b->ibo_cap = ineed;
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, b->vbo, 0, verts, vlen);
    g_api.wgpuQueueWriteBuffer(g_host.queue, b->ibo, 0, inds, ilen);
    b->index_count = icount;
    b->tex_slot = tex_slot;
    b->shader_kind = shader_kind;
    b->clip_x = clip_x;
    b->clip_y = clip_y;
    b->clip_w = clip_w;
    b->clip_h = clip_h;
    g_host.umg_batch_count++;
    return 0;
}

int32_t ark_wgpu_umg_add_batch(uint32_t tex_slot, const uint8_t *verts, size_t vlen, const uint8_t *inds, size_t ilen, uint32_t icount) {
    return ark_wgpu_umg_add_batch_clipped(
        tex_slot, 0u, 0u, 0u, g_host.width, g_host.height, verts, vlen, inds, ilen, icount
    );
}

int32_t ark_wgpu_umg_set_enabled(uint32_t enabled) {
    g_host.umg_enabled = enabled ? 1u : 0u;
    if (!g_host.umg_enabled) g_host.preview_enabled = 0u;
    return 0;
}

/* Sets the viewport rectangle and 3D camera uniforms for UI_PreviewWidget (CharacterViewPanel_C).
 * @derived UUI_PreviewWidget (SeekFree Base_ExtraResourcesContainer_4 -> CharacterViewPanel_C) */
int32_t ark_wgpu_set_preview_viewport(
    uint32_t enabled,
    float x,
    float y,
    float w,
    float h,
    const uint8_t *uni,
    size_t ulen
) {
    g_host.preview_enabled = (enabled && w > 2.0f && h > 2.0f) ? 1u : 0u;
    g_host.preview_vp[0] = x;
    g_host.preview_vp[1] = y;
    g_host.preview_vp[2] = w;
    g_host.preview_vp[3] = h;
    if (g_host.preview_enabled && g_host.device && g_host.preview_uniform_buf && uni && ulen >= 192u) {
        uint8_t ucopy[FRAME_UNIFORM_BUF_SIZE];
        memset(ucopy, 0, sizeof(ucopy));
        size_t cpy_len = ulen > sizeof(ucopy) ? sizeof(ucopy) : ulen;
        memcpy(ucopy, uni, cpy_len);
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.preview_uniform_buf, 0, ucopy, sizeof(ucopy));
    }
    return 0;
}

static void draw_umg_ui_batches(WGPURenderPassEncoder pass, FrameStats *fstats) {
    if (!g_host.umg_pipeline || !g_host.umg_enabled || g_host.umg_batch_count == 0) return;
    uint32_t cur_pipe = 0xFFFFFFFFu;
    uint32_t cur_sx = 0xFFFFFFFFu, cur_sy = 0xFFFFFFFFu, cur_sw = 0xFFFFFFFFu, cur_sh = 0xFFFFFFFFu;
    for (uint32_t i = 0; i < g_host.umg_batch_count; i++) {
        UmgBatch *b = &g_host.umg_batches[i];
        if (b->index_count == 0 || !b->vbo || !b->ibo || b->tex_slot >= MAX_UMG_TEXTURES) continue;
        uint32_t sx = b->clip_x;
        uint32_t sy = b->clip_y;
        uint32_t sw = b->clip_w;
        uint32_t sh = b->clip_h;
        if (sw == 0 || sh == 0) {
            sx = 0; sy = 0; sw = g_host.width; sh = g_host.height;
        }
        if (sx >= g_host.width || sy >= g_host.height) continue;
        if (sx + sw > g_host.width) sw = g_host.width - sx;
        if (sy + sh > g_host.height) sh = g_host.height - sy;
        if (sw == 0 || sh == 0) continue;

        uint32_t want_pipe = 0u;
        WGPURenderPipeline p_use = g_host.umg_pipeline;
        if (b->shader_kind == 1u && g_host.umg_pba_ready && g_host.umg_panel_bg_pipeline && g_host.umg_pba_bg) {
            want_pipe = 1u; p_use = g_host.umg_panel_bg_pipeline;
        } else if (b->shader_kind == 2u && g_host.umg_sdf_pipeline) {
            want_pipe = 2u; p_use = g_host.umg_sdf_pipeline;
        } else if (b->shader_kind == 3u && g_host.umg_font_pipeline) {
            want_pipe = 3u; p_use = g_host.umg_font_pipeline;
        } else if (b->shader_kind == 4u && g_host.umg_border_pipeline) {
            want_pipe = 4u; p_use = g_host.umg_border_pipeline;
        }
        if (!p_use) continue;
        if (want_pipe != cur_pipe) {
            g_api.wgpuRenderPassEncoderSetPipeline(pass, p_use);
            cur_pipe = want_pipe;
        }
        if (sx != cur_sx || sy != cur_sy || sw != cur_sw || sh != cur_sh) {
            g_api.wgpuRenderPassEncoderSetScissorRect(pass, sx, sy, sw, sh);
            cur_sx = sx; cur_sy = sy; cur_sw = sw; cur_sh = sh;
        }
        if (want_pipe == 1u) {
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.umg_pba_bg, 0, NULL);
        } else {
            UmgTexSlot *t = &g_host.umg_textures[b->tex_slot];
            if (!t->active || !t->bg) continue;
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, t->bg, 0, NULL);
        }
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, b->vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, b->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, b->index_count, 1, 0, 0, 0);
        fstats->main_draw_calls++;
    }
    if (g_host.width > 0 && g_host.height > 0) {
        g_api.wgpuRenderPassEncoderSetScissorRect(pass, 0, 0, g_host.width, g_host.height);
    }
}

static void normalize_cplane(CFrustumPlane *pl, float nx, float ny, float nz, float d) {
    float len = sqrtf(nx * nx + ny * ny + nz * nz);
    if (len > 1e-6f) {
        float inv = 1.0f / len;
        pl->nx = nx * inv; pl->ny = ny * inv; pl->nz = nz * inv; pl->d = d * inv;
    } else {
        pl->nx = 0.0f; pl->ny = 1.0f; pl->nz = 0.0f; pl->d = 1.0f;
    }
}

static void extract_frustum_from_col_mat4(const float m[16], CFrustum *f) {
    /* Column-major m[col*4 + row]: row_r = (m[r], m[4+r], m[8+r], m[12+r]) */
    float r0x = m[0], r0y = m[4], r0z = m[8],  r0w = m[12];
    float r1x = m[1], r1y = m[5], r1z = m[9],  r1w = m[13];
    float r2x = m[2], r2y = m[6], r2z = m[10], r2w = m[14];
    float r3x = m[3], r3y = m[7], r3z = m[11], r3w = m[15];
    normalize_cplane(&f->p[0], r3x + r0x, r3y + r0y, r3z + r0z, r3w + r0w); /* Left */
    normalize_cplane(&f->p[1], r3x - r0x, r3y - r0y, r3z - r0z, r3w - r0w); /* Right */
    normalize_cplane(&f->p[2], r3x + r1x, r3y + r1y, r3z + r1z, r3w + r1w); /* Bottom */
    normalize_cplane(&f->p[3], r3x - r1x, r3y - r1y, r3z - r1z, r3w - r1w); /* Top */
    normalize_cplane(&f->p[4], r2x,       r2y,       r2z,       r2w);       /* Near [0..1] */
    normalize_cplane(&f->p[5], r3x - r2x, r3y - r2y, r3z - r2z, r3w - r2w); /* Far [0..1] */
}

static int frustum_accepts_slot(const CFrustum *f, const MeshSlot *ms) {
    if (!ms->has_bounds) return 1;
    for (int i = 0; i < 6; i++) {
        const CFrustumPlane *pl = &f->p[i];
        float px = pl->nx >= 0.0f ? ms->bounds_max[0] : ms->bounds_min[0];
        float py = pl->ny >= 0.0f ? ms->bounds_max[1] : ms->bounds_min[1];
        float pz = pl->nz >= 0.0f ? ms->bounds_max[2] : ms->bounds_min[2];
        if (pl->nx * px + pl->ny * py + pl->nz * pz + pl->d < 0.0f) {
            return 0;
        }
    }
    return 1;
}

static int32_t encode_and_submit(WGPUTextureView target_view, const uint8_t *uni, size_t ulen, int do_readback, uint32_t bpr) {
    if (!g_host.device || !g_host.frame_bg || !target_view || !uni || ulen < 192u) return -1;
    uint8_t ucopy[FRAME_UNIFORM_BUF_SIZE];
    memset(ucopy, 0, sizeof(ucopy));
    size_t cpy_len = ulen > sizeof(ucopy) ? sizeof(ucopy) : ulen;
    memcpy(ucopy, uni, cpy_len);
    if (ulen < 288u) {
        /* Backwards-compatible defaults for callers passing 192B uniforms: identity light_vp, warm daylight, shadows off */
        float def_tail[24] = {
            1.0f, 0.0f, 0.0f, 0.0f,
            0.0f, 1.0f, 0.0f, 0.0f,
            0.0f, 0.0f, 1.0f, 0.0f,
            0.0f, 0.0f, 0.0f, 1.0f,
            2.45f, 2.18f, 1.78f, 0.0f,
            14.0f, 0.85f, 1.0f, 0.78f
        };
        memcpy(ucopy + 192u, def_tail, sizeof(def_tail));
    }
    if (ulen < 384u) {
        /* Backwards-compatible defaults for callers passing <=288B uniforms: above water, caustics off, 0 firelights */
        float def_ext[24] = {
            -10000.0f, 0.0f, 0.0f, 0.0f,
            0.0f, 0.0f, 0.0f, 0.0f,
            0.0f, 0.0f, 0.0f, 0.0f,
            0.0f, 0.0f, 0.0f, 0.0f,
            0.0f, 0.0f, 0.0f, 0.0f,
            0.018f, 0.24f, 0.34f, 0.042f
        };
        memcpy(ucopy + 288u, def_ext, sizeof(def_ext));
    }
    {
        float *uf = (float *)ucopy;
        uf[68] = 0.55f; uf[69] = 0.85f; uf[70] = 1.15f; uf[71] = 1.85f;
        uf[92] = 0.008f; uf[93] = 0.055f; uf[94] = 0.14f; uf[95] = 1.0f;
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.uniform_buf, 0, ucopy, sizeof(ucopy));

    float vp_mat[16], light_vp_mat[16];
    memcpy(vp_mat, ucopy, 64u);
    memcpy(light_vp_mat, ucopy + 192u, 64u);
    CFrustum cam_frustum, shadow_frustum;
    extract_frustum_from_col_mat4(vp_mat, &cam_frustum);
    extract_frustum_from_col_mat4(light_vp_mat, &shadow_frustum);

    FrameStats fstats;
    memset(&fstats, 0, sizeof(fstats));
    uint8_t cam_vis[MAX_MESH_SLOTS];
    memset(cam_vis, 0, sizeof(cam_vis));
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
        fstats.total_active_slots++;
        if (ms->slot_kind == SLOT_KIND_VIEWMODEL || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || frustum_accepts_slot(&cam_frustum, ms)) {
            cam_vis[i] = 1u;
            fstats.visible_slots++;
        } else {
            fstats.culled_slots++;
        }
    }

    WGPUCommandEncoderDescriptor ced = WGPU_COMMAND_ENCODER_DESCRIPTOR_INIT;
    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, &ced);

    /* Pass 0: 2048x2048 Directional Sun Shadow Map Depth Pass (Shadow-frustum culled) */
    if (g_host.shadow_pipeline && g_host.shadow_view && g_host.shadow_frame_bg) {
        WGPURenderPassDepthStencilAttachment sda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        sda.view = g_host.shadow_view;
        sda.depthLoadOp = WGPULoadOp_Clear;
        sda.depthStoreOp = WGPUStoreOp_Store;
        sda.depthClearValue = 1.0f;

        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        srpd.colorAttachmentCount = 0;
        srpd.colorAttachments = NULL;
        srpd.depthStencilAttachment = &sda;

        WGPURenderPassEncoder spass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        g_api.wgpuRenderPassEncoderSetPipeline(spass, g_host.shadow_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(spass, 0, g_host.shadow_frame_bg, 0, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
            if (ms->slot_kind != SLOT_KIND_WORLD && ms->slot_kind != SLOT_KIND_LANDSCAPE) continue;
            if (!frustum_accepts_slot(&shadow_frustum, ms)) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            WGPUBindGroup mbg = (ms->slot_kind == SLOT_KIND_WORLD && ms->mat_bg) ? ms->mat_bg : g_host.default_mat_bg;
            g_api.wgpuRenderPassEncoderSetBindGroup(spass, 1, mbg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(spass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(spass, ms->index_count, icount, 0, 0, 0);
            fstats.shadow_draw_calls++;
        }
        g_api.wgpuRenderPassEncoderEnd(spass);
        g_api.wgpuRenderPassEncoderRelease(spass);
    }

    /* Pack CPU Spherical Harmonics from frame uniforms into TDynamicSkyLightDiffusePS & UE4 filmic constants into FPostProcessTonemapPS0 */
    {
        float u_f[96];
        memcpy(u_f, ucopy, sizeof(u_f));
        float sx = u_f[36], sy = u_f[37], sz = u_f[38];
        float hr = u_f[40], hg = u_f[41], hb = u_f[42];
        float zr = u_f[44], zg = u_f[45], zb = u_f[46], expo = u_f[47];
        float sunr = u_f[64], sung = u_f[65], sunb = u_f[66];
        float amb_sc = u_f[71];
        if (expo < 0.05f) expo = 1.0f;

        float dl_cb0[48 * 4]; memset(dl_cb0, 0, sizeof(dl_cb0));
        dl_cb0[46 * 4 + 3] = 1.0f;
        dl_cb0[47 * 4 + 3] = 1.0f;
        float dl_cb1[6 * 4]; memset(dl_cb1, 0, sizeof(dl_cb1));
        dl_cb1[1 * 4 + 0] = sunr * 1.65f;
        dl_cb1[1 * 4 + 1] = sung * 1.60f;
        dl_cb1[1 * 4 + 2] = sunb * 1.45f;
        dl_cb1[2 * 4 + 0] = sx;
        dl_cb1[2 * 4 + 1] = sy;
        dl_cb1[2 * 4 + 2] = sz;
        if (g_host.def_light_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.def_light_cb0, 0, dl_cb0, sizeof(dl_cb0));
        if (g_host.def_light_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.def_light_cb1, 0, dl_cb1, sizeof(dl_cb1));

        float sky_cb0[16]; memset(sky_cb0, 0, sizeof(sky_cb0));
        sky_cb0[7] = 0.28f; /* SH SkyLight diffuse scale (avoid double-counting over directional sun) */
        sky_cb0[8]  = 0.0f; sky_cb0[9]  = 0.0f; sky_cb0[10] = 0.0f;
        sky_cb0[12] = 0.0f; sky_cb0[13] = 0.0f; sky_cb0[14] = 0.0f;
        float sky_cb1[130 * 4]; memset(sky_cb1, 0, sizeof(sky_cb1));
        sky_cb1[46 * 4 + 3] = 1.0f;
        sky_cb1[114 * 4 + 0] = 1.0f; sky_cb1[114 * 4 + 1] = 1.0f; sky_cb1[114 * 4 + 2] = 1.0f; sky_cb1[114 * 4 + 3] = 1.0f;
        float base_r = (hr * 0.45f + zr * 0.55f) * (0.45f + 0.55f * amb_sc) + sunr * 0.24f;
        float base_g = (hg * 0.45f + zg * 0.55f) * (0.45f + 0.55f * amb_sc) + sung * 0.24f;
        float base_b = (hb * 0.45f + zb * 0.55f) * (0.45f + 0.55f * amb_sc) + sunb * 0.24f;
        sky_cb1[115 * 4 + 0] = sunr * 0.52f * sx;
        sky_cb1[115 * 4 + 1] = sunr * 0.52f * sy + (zr - hr) * 0.16f;
        sky_cb1[115 * 4 + 2] = sunr * 0.52f * sz;
        sky_cb1[115 * 4 + 3] = base_r;
        sky_cb1[116 * 4 + 0] = sung * 0.52f * sx;
        sky_cb1[116 * 4 + 1] = sung * 0.52f * sy + (zg - hg) * 0.16f;
        sky_cb1[116 * 4 + 2] = sung * 0.52f * sz;
        sky_cb1[116 * 4 + 3] = base_g;
        sky_cb1[117 * 4 + 0] = sunb * 0.52f * sx;
        sky_cb1[117 * 4 + 1] = sunb * 0.52f * sy + (zb - hb) * 0.16f;
        sky_cb1[117 * 4 + 2] = sunb * 0.52f * sz;
        sky_cb1[117 * 4 + 3] = base_b;
        if (g_host.skylight_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.skylight_cb0, 0, sky_cb0, sizeof(sky_cb0));
        if (g_host.skylight_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.skylight_cb1, 0, sky_cb1, sizeof(sky_cb1));

        float tm_cb0[33 * 4]; memset(tm_cb0, 0, sizeof(tm_cb0));
        tm_cb0[18 * 4 + 1] = 1.0f;
        tm_cb0[19 * 4 + 0] = 1.0f;
        tm_cb0[20 * 4 + 1] = 1.0f;
        tm_cb0[21 * 4 + 2] = 1.0f;
        tm_cb0[22 * 4 + 1] = 1.0f; tm_cb0[22 * 4 + 3] = 0.55f;
        tm_cb0[23 * 4 + 0] = 1.15f;
        tm_cb0[25 * 4 + 0] = 1.0f; tm_cb0[25 * 4 + 1] = 1.0f; tm_cb0[25 * 4 + 2] = 1.0f;
        tm_cb0[27 * 4 + 0] = 1.0f; tm_cb0[27 * 4 + 1] = 1.0f; tm_cb0[27 * 4 + 2] = 1.0f;
        tm_cb0[32 * 4 + 1] = 1.0f;
        float tm_cb1[4] = { expo, expo, expo, 1.0f };
        if (g_host.tonemap_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.tonemap_cb0, 0, tm_cb0, sizeof(tm_cb0));
        if (g_host.tonemap_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.tonemap_cb1, 0, tm_cb1, sizeof(tm_cb1));
    }

    /* Pass 1: 4-MRT UE 4.5 Deferred G-Buffer */
    WGPURenderPassColorAttachment gcas[4] = {
        WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT,
        WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT,
    };
    gcas[0].view = g_host.gbuf_nrm_view; gcas[0].loadOp = WGPULoadOp_Clear; gcas[0].storeOp = WGPUStoreOp_Store; gcas[0].clearValue = (WGPUColor){ 0.5, 1.0, 0.5, 1.0 };
    gcas[1].view = g_host.gbuf_alb_view; gcas[1].loadOp = WGPULoadOp_Clear; gcas[1].storeOp = WGPUStoreOp_Store; gcas[1].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    gcas[2].view = g_host.gbuf_msk_view; gcas[2].loadOp = WGPULoadOp_Clear; gcas[2].storeOp = WGPUStoreOp_Store; gcas[2].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 0.0 };
    gcas[3].view = g_host.gbuf_dir_view; gcas[3].loadOp = WGPULoadOp_Clear; gcas[3].storeOp = WGPUStoreOp_Store; gcas[3].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Clear; da.depthStoreOp = WGPUStoreOp_Store; da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 4; rpd.colorAttachments = gcas; rpd.depthStencilAttachment = &da;

    WGPURenderPassEncoder pass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.frame_bg, 0, NULL);

    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.sky_pipeline);
    g_api.wgpuRenderPassEncoderDraw(pass, 3, 1, 0, 0);
    fstats.main_draw_calls++;

    if (g_host.land_pipeline && g_host.land_bg) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.land_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, g_host.land_bg, 0, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_LANDSCAPE) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
            fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }

    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.world_pipeline);
    int has_viewmodel = 0;
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
        if (ms->slot_kind == SLOT_KIND_VIEWMODEL || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW) { has_viewmodel = 1; continue; }
        if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_WORLD) continue;
        WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
        uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
        WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, mbg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
        fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
        fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
    }

    if (g_host.ocean_pipeline) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.ocean_pipeline);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_OCEAN) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, mbg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
            fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }

    if (g_host.beam_pipeline) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.beam_pipeline);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_BEAM) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, mbg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
            fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }
    g_api.wgpuRenderPassEncoderEnd(pass);
    g_api.wgpuRenderPassEncoderRelease(pass);

    /* Pass 1V: First-person viewmodel & fire flipbook into G-buffer with fresh depth clear */
    if (has_viewmodel) {
        WGPURenderPassColorAttachment vcas[4] = { gcas[0], gcas[1], gcas[2], gcas[3] };
        for (int k = 0; k < 4; k++) vcas[k].loadOp = WGPULoadOp_Load;
        WGPURenderPassDepthStencilAttachment vda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        vda.view = g_host.depth_view; vda.depthLoadOp = WGPULoadOp_Clear; vda.depthStoreOp = WGPUStoreOp_Store; vda.depthClearValue = 1.0f;
        WGPURenderPassDescriptor vrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        vrpd.colorAttachmentCount = 4; vrpd.colorAttachments = vcas; vrpd.depthStencilAttachment = &vda;
        WGPURenderPassEncoder vpass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &vrpd);
        g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 0, g_host.frame_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetPipeline(vpass, g_host.world_pipeline);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!ms->active || ms->slot_kind != SLOT_KIND_VIEWMODEL || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
            g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 1, mbg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(vpass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(vpass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(vpass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(vpass, ms->index_count, icount, 0, 0, 0);
            fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
        if (g_host.beam_pipeline) {
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_VIEWMODEL_GLOW || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                WGPURenderPipeline p_use = (ms->mat_data.flags[0] > 0.5f && ms->mat_data.emissive_col[3] > 0.5f && g_host.flame_pipeline)
                    ? g_host.flame_pipeline : g_host.beam_pipeline;
                g_api.wgpuRenderPassEncoderSetPipeline(vpass, p_use);
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
                g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 1, mbg, 0, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(vpass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(vpass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(vpass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(vpass, ms->index_count, icount, 0, 0, 0);
                fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
                fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
            }
        }
        g_api.wgpuRenderPassEncoderEnd(vpass);
        g_api.wgpuRenderPassEncoderRelease(vpass);
    }

    /* Pass 1.5: Real Wildcard UE 4.5 DXBC TDeferredLightPSfalsefalsefalsefalsefalse -> additive gbuf_dir_view */
    if (g_host.def_light_pipeline && g_host.def_light_bg) {
        WGPURenderPassColorAttachment lca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        lca.view = g_host.gbuf_dir_view; lca.loadOp = WGPULoadOp_Load; lca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor lrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; lrpd.colorAttachmentCount = 1; lrpd.colorAttachments = &lca;
        WGPURenderPassEncoder lp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &lrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(lp, g_host.def_light_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(lp, 0, g_host.def_light_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(lp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(lp);
        g_api.wgpuRenderPassEncoderRelease(lp);
        fstats.main_draw_calls++;
    }

    /* Pass 2: Real Wildcard UE 4.5 DXBC TDynamicSkyLightDiffusePS -> hdr_sky_view */
    if (g_host.skylight_pipeline && g_host.skylight_bg) {
        WGPURenderPassColorAttachment sca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        sca.view = g_host.hdr_sky_view; sca.loadOp = WGPULoadOp_Clear; sca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; srpd.colorAttachmentCount = 1; srpd.colorAttachments = &sca;
        WGPURenderPassEncoder sp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        g_api.wgpuRenderPassEncoderSetPipeline(sp, g_host.skylight_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0, g_host.skylight_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(sp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(sp);
        g_api.wgpuRenderPassEncoderRelease(sp);
        fstats.main_draw_calls++;
    }

    /* Pass 3: Real Wildcard UE 4.5 DXBC FPostProcessTonemapPS0 (t0=hdr_sky, t1=gbuf_dir, t3=16^3 LUT) -> target_view */
    if (g_host.tonemap_pipeline && g_host.tonemap_bg) {
        WGPURenderPassColorAttachment tca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        tca.view = target_view; tca.loadOp = WGPULoadOp_Clear; tca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor trpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; trpd.colorAttachmentCount = 1; trpd.colorAttachments = &tca;
        WGPURenderPassEncoder tp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &trpd);
        g_api.wgpuRenderPassEncoderSetPipeline(tp, g_host.tonemap_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(tp, 0, g_host.tonemap_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(tp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(tp);
        g_api.wgpuRenderPassEncoderRelease(tp);
        fstats.main_draw_calls++;
    }

    /* Pass 4: Real Wildcard UE 4.5 DXBC Slate/UMG/PanelBackgroundAnimation UI overlay */
    {
        WGPURenderPassColorAttachment uca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        uca.view = target_view; uca.loadOp = WGPULoadOp_Load; uca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor urpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; urpd.colorAttachmentCount = 1; urpd.colorAttachments = &uca;
        WGPURenderPassEncoder up = g_api.wgpuCommandEncoderBeginRenderPass(enc, &urpd);
        draw_umg_ui_batches(up, &fstats);
        g_api.wgpuRenderPassEncoderEnd(up);
        g_api.wgpuRenderPassEncoderRelease(up);
    }

    /* Pass 5: Scissored 3D CharacterViewPanel preview through G-buffer -> DXBC SkyLight -> DXBC Tonemap */
    if (g_host.umg_enabled && g_host.preview_enabled && g_host.preview_frame_bg && g_host.world_pipeline && g_host.skylight_pipeline && g_host.tonemap_preview_pipeline) {
        float vx = g_host.preview_vp[0], vy = g_host.preview_vp[1], vw = g_host.preview_vp[2], vh = g_host.preview_vp[3];
        if (vx < 0.0f) { vw += vx; vx = 0.0f; }
        if (vy < 0.0f) { vh += vy; vy = 0.0f; }
        if (vx + vw > (float)g_host.width) vw = (float)g_host.width - vx;
        if (vy + vh > (float)g_host.height) vh = (float)g_host.height - vy;
        if (vw > 4.0f && vh > 4.0f) {
            WGPURenderPassColorAttachment pcas[4] = { gcas[0], gcas[1], gcas[2], gcas[3] };
            for (int k = 0; k < 4; k++) pcas[k].loadOp = WGPULoadOp_Clear;
            WGPURenderPassDepthStencilAttachment pda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
            pda.view = g_host.depth_view; pda.depthLoadOp = WGPULoadOp_Clear; pda.depthStoreOp = WGPUStoreOp_Store; pda.depthClearValue = 1.0f;
            WGPURenderPassDescriptor prpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
            prpd.colorAttachmentCount = 4; prpd.colorAttachments = pcas; prpd.depthStencilAttachment = &pda;
            WGPURenderPassEncoder pp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &prpd);
            g_api.wgpuRenderPassEncoderSetViewport(pp, vx, vy, vw, vh, 0.0f, 1.0f);
            g_api.wgpuRenderPassEncoderSetScissorRect(pp, (uint32_t)vx, (uint32_t)vy, (uint32_t)vw, (uint32_t)vh);
            g_api.wgpuRenderPassEncoderSetBindGroup(pp, 0, g_host.preview_frame_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetPipeline(pp, g_host.world_pipeline);
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_PREVIEW || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
                g_api.wgpuRenderPassEncoderSetBindGroup(pp, 1, mbg, 0, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(pp, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(pp, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(pp, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(pp, ms->index_count, icount, 0, 0, 0);
                fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
                fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
            }
            g_api.wgpuRenderPassEncoderEnd(pp);
            g_api.wgpuRenderPassEncoderRelease(pp);

            WGPURenderPassColorAttachment psca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            psca.view = g_host.hdr_sky_view; psca.loadOp = WGPULoadOp_Clear; psca.storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor psrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; psrpd.colorAttachmentCount = 1; psrpd.colorAttachments = &psca;
            WGPURenderPassEncoder psp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &psrpd);
            g_api.wgpuRenderPassEncoderSetPipeline(psp, g_host.skylight_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(psp, 0, g_host.skylight_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(psp, 3, 1, 0, 0);
            g_api.wgpuRenderPassEncoderEnd(psp);
            g_api.wgpuRenderPassEncoderRelease(psp);

            WGPURenderPassColorAttachment ptca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            ptca.view = target_view; ptca.loadOp = WGPULoadOp_Load; ptca.storeOp = WGPUStoreOp_Store;
            WGPURenderPassDepthStencilAttachment ptda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
            ptda.view = g_host.depth_view; ptda.depthLoadOp = WGPULoadOp_Load; ptda.depthStoreOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor ptrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; ptrpd.colorAttachmentCount = 1; ptrpd.colorAttachments = &ptca; ptrpd.depthStencilAttachment = &ptda;
            WGPURenderPassEncoder ptp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &ptrpd);
            g_api.wgpuRenderPassEncoderSetScissorRect(ptp, (uint32_t)vx, (uint32_t)vy, (uint32_t)vw, (uint32_t)vh);
            g_api.wgpuRenderPassEncoderSetPipeline(ptp, g_host.tonemap_preview_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(ptp, 0, g_host.tonemap_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(ptp, 3, 1, 0, 0);
            g_api.wgpuRenderPassEncoderEnd(ptp);
            g_api.wgpuRenderPassEncoderRelease(ptp);
        }
    }

    fstats.total_draw_calls = fstats.main_draw_calls + fstats.shadow_draw_calls;
    g_host.last_stats = fstats;

    if (do_readback) {
        WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        src.texture = g_host.color_tex;
        src.aspect = WGPUTextureAspect_All;
        WGPUTexelCopyBufferInfo dst = WGPU_TEXEL_COPY_BUFFER_INFO_INIT;
        dst.buffer = g_host.readback_buf;
        dst.layout.bytesPerRow = bpr;
        dst.layout.rowsPerImage = g_host.height;
        WGPUExtent3D ext = { g_host.width, g_host.height, 1 };
        g_api.wgpuCommandEncoderCopyTextureToBuffer(enc, &src, &dst, &ext);
    }

    WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL);
    g_api.wgpuCommandEncoderRelease(enc);
    g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd);
    g_api.wgpuCommandBufferRelease(cmd);
    return 0;
}

int32_t ark_wgpu_render_only(const uint8_t *uni, size_t ulen) {
    int32_t rc = encode_and_submit(g_host.color_view, uni, ulen, 0, 0);
    if (rc != 0) return rc;
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    return 0;
}

int32_t ark_wgpu_render_frame(const uint8_t *uni, size_t ulen, uint8_t *out_bgra, size_t out_len, uint32_t bpr) {
    if (!out_bgra || (uint64_t)out_len < g_host.readback_size) return -2;
    int32_t rc = encode_and_submit(g_host.color_view, uni, ulen, 1, bpr);
    if (rc != 0) return rc;
    MapReq mreq = { -1, 0 };
    WGPUBufferMapCallbackInfo mcb = WGPU_BUFFER_MAP_CALLBACK_INFO_INIT;
    mcb.mode = WGPUCallbackMode_AllowSpontaneous;
    mcb.callback = on_map;
    mcb.userdata1 = &mreq;
    g_api.wgpuBufferMapAsync(g_host.readback_buf, WGPUMapMode_Read, 0, (size_t)g_host.readback_size, mcb);
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    if (!mreq.done || mreq.status != 0) return -3;
    const void *mapped = g_api.wgpuBufferGetConstMappedRange(g_host.readback_buf, 0, (size_t)g_host.readback_size);
    if (!mapped) { g_api.wgpuBufferUnmap(g_host.readback_buf); return -4; }
    memcpy(out_bgra, mapped, (size_t)g_host.readback_size);
    g_api.wgpuBufferUnmap(g_host.readback_buf);
    return 0;
}

int32_t ark_wgpu_attach_window_win32(uint64_t hinstance, uint64_t hwnd) {
    if (!g_host.instance || !g_host.device || !hwnd) return -1;
    if (g_host.surface) g_api.wgpuSurfaceRelease(g_host.surface);
    WGPUSurfaceSourceWindowsHWND wsrc = WGPU_SURFACE_SOURCE_WINDOWS_HWND_INIT;
    wsrc.hinstance = (void *)(uintptr_t)hinstance;
    wsrc.hwnd = (void *)(uintptr_t)hwnd;
    WGPUSurfaceDescriptor sdesc = WGPU_SURFACE_DESCRIPTOR_INIT;
    sdesc.nextInChain = &wsrc.chain;
    g_host.surface = g_api.wgpuInstanceCreateSurface(g_host.instance, &sdesc);
    if (!g_host.surface) return -2;
    configure_attached_surface();
    return 0;
}

int32_t ark_wgpu_present_window(const uint8_t *uni, size_t ulen) {
    if (!g_host.surface) return -1;
    WGPUSurfaceTexture st = WGPU_SURFACE_TEXTURE_INIT;
    g_api.wgpuSurfaceGetCurrentTexture(g_host.surface, &st);
    if (!st.texture ||
        (st.status != WGPUSurfaceGetCurrentTextureStatus_SuccessOptimal &&
         st.status != WGPUSurfaceGetCurrentTextureStatus_SuccessSuboptimal)) {
        if (st.texture) g_api.wgpuTextureRelease(st.texture);
        configure_attached_surface();
        return 0;
    }
    WGPUTextureView view = g_api.wgpuTextureCreateView(st.texture, NULL);
    int32_t rc = encode_and_submit(view, uni, ulen, 0, 0);
    g_api.wgpuTextureViewRelease(view);
    if (rc == 0) g_api.wgpuSurfacePresent(g_host.surface);
    g_api.wgpuTextureRelease(st.texture);
    return rc;
}

uint64_t ark_wgpu_adapter_name(uint8_t *out, size_t out_len) {
    size_t n = strlen(g_host.adapter_name);
    if (!out || out_len == 0) return (uint64_t)n;
    if (n > out_len) n = out_len;
    memcpy(out, g_host.adapter_name, n);
    return (uint64_t)n;
}

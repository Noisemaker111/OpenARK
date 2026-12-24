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
#include <direct.h>
typedef HMODULE DynLib;
static DynLib dyn_open(const char *p) { return LoadLibraryA(p); }
static void *dyn_sym(DynLib l, const char *s) { return (void *)GetProcAddress(l, s); }
/* @derived FPlatformFileManager::CreateDirectoryTree (ShooterGame.pdb) */
static void ark_mkdir_p(const char *dir) {
    char tmp[1024];
    snprintf(tmp, sizeof(tmp), "%s", dir);
    for (char *p = tmp + 1; *p; p++) {
        if (*p == '/' || *p == '\\') {
            char c = *p; *p = '\0';
            _mkdir(tmp);
            *p = c;
        }
    }
    _mkdir(tmp);
}
#else
#include <dlfcn.h>
#include <sys/stat.h>
typedef void *DynLib;
static DynLib dyn_open(const char *p) { return dlopen(p, RTLD_NOW | RTLD_LOCAL); }
static void *dyn_sym(DynLib l, const char *s) { return dlsym(l, s); }
/* @derived FPlatformFileManager::CreateDirectoryTree (ShooterGame.pdb) */
static void ark_mkdir_p(const char *dir) {
    char tmp[1024];
    snprintf(tmp, sizeof(tmp), "%s", dir);
    for (char *p = tmp + 1; *p; p++) {
        if (*p == '/') {
            *p = '\0';
            mkdir(tmp, 0755);
            *p = '/';
        }
    }
    mkdir(tmp, 0755);
}
#endif

typedef WGPUBool (*ProcDevicePoll)(WGPUDevice, WGPUBool, WGPUSubmissionIndex const *);

#define MAX_MESH_SLOTS 2048u
#define LAND_LAYERS 4u
#define SHADOW_CASCADES 3u
#define MAX_UMG_TEXTURES 256u
#define MAX_UMG_BATCHES 2048u
#define SHADOW_MAP_SIZE 2048u
#define FRAME_UNIFORM_BUF_SIZE 384u

#define SLOT_KIND_WORLD          0u
#define SLOT_KIND_LANDSCAPE      1u
#define SLOT_KIND_OCEAN          2u
#define SLOT_KIND_VIEWMODEL      3u
#define SLOT_KIND_BEAM           4u
#define SLOT_KIND_VIEWMODEL_GLOW        5u
#define SLOT_KIND_PREVIEW               6u
#define SLOT_KIND_VIEWMODEL_TRANSLUCENT 7u

#define ARK_TEX_RGBA8      0u
#define ARK_TEX_BC1        1u
#define ARK_TEX_BC3        2u
#define ARK_TEX_BC5        3u
#define ARK_TEX_RGBA8_SRGB 4u

#define WGPU_PROCS(X) \
    X(CreateInstance, wgpuCreateInstance) \
    X(InstanceRequestAdapter, wgpuInstanceRequestAdapter) \
    X(InstanceCreateSurface, wgpuInstanceCreateSurface) \
    X(InstanceRelease, wgpuInstanceRelease) \
    X(AdapterGetInfo, wgpuAdapterGetInfo) \
    X(AdapterInfoFreeMembers, wgpuAdapterInfoFreeMembers) \
    X(AdapterHasFeature, wgpuAdapterHasFeature) \
    X(AdapterGetLimits, wgpuAdapterGetLimits) \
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
    X(CommandEncoderCopyTextureToTexture, wgpuCommandEncoderCopyTextureToTexture) \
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

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FShadowProjectionPS1false, TDeferredLightPS, TDynamicSkyLightDiffusePS, FPostProcessTonemapPS0
 * Pure vertex/depth adapter for 2048x2048 shadow map pass with R32Float depth export (masked cutout runs in real cooked DXBC). */
static const char *ARK_DEPTH_ADAPTER_WGSL =
    "struct FrameData {\n"
    "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
    "};\n"
    "@group(0) @binding(0) var<uniform> u: FrameData;\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>,\n"
    "};\n"
    "struct SOut { @builtin(position) clip: vec4<f32>, };\n"
    "@vertex fn vs_depth(v: VIn) -> SOut {\n"
    "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  return SOut(u.proj_sh * vec4<f32>(wp, 1.0));\n"
    "}\n"
    "@fragment fn fs_depth(f: SOut) -> @location(0) f32 { return f.clip.z; }\n";

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPS, TDynamicSkyLightDiffusePS, TAtmosphericFogPS, FPostProcessTonemapPS0
 * Pure UE 4.5 5-MRT G-buffer geometry/texture pack (masked foliage cutout runs in real cooked DXBC Early-Z pass). */
static const char *ARK_GBUF_WORLD_WGSL =
    "struct FrameData { vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>, };\n"
    "struct MatData { flags: vec4<f32>, tuning: vec4<f32>, emis: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> u: FrameData; @group(0) @binding(1) var t_dep: texture_depth_2d; @group(0) @binding(2) var s_cmp: sampler_comparison;\n"
    "@group(1) @binding(0) var t_diff: texture_2d<f32>; @group(1) @binding(1) var t_norm: texture_2d<f32>; @group(1) @binding(2) var s_lin: sampler; @group(1) @binding(3) var<uniform> mat: MatData;\n"
    "struct GOut { @location(0) rt0_nrm: vec4<f32>, @location(1) rt1_alb: vec4<f32>, @location(2) rt2_msk: vec4<f32>, @location(3) rt3_dir: vec4<f32>, @location(4) rt4_dep: f32, };\n"
    "struct BOut { @builtin(position) clip: vec4<f32>, @location(0) ndc: vec2<f32>, };\n"
    "@vertex fn vs_backdrop(@builtin(vertex_index) vid: u32) -> BOut {\n"
    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
    "  return BOut(vec4<f32>(p[vid], 1.0, 1.0), p[vid]);\n"
    "}\n"
    "@fragment fn fs_backdrop(f: BOut) -> GOut {\n"
    "  let _u = u.cam_pos.w; _ = _u;\n"
    "  return GOut(vec4<f32>(0.5, 1.0, 0.5, 1.0), vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0, 0.0, 0.0, 1.0), 1.0);\n"
    "}\n"
    "struct VIn { @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>, @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>, };\n"
    "struct VOut { @builtin(position) clip: vec4<f32>, @location(0) wp: vec3<f32>, @location(1) wn: vec3<f32>, @location(2) wt: vec4<f32>, @location(3) uv: vec2<f32>, @location(4) col: vec3<f32>, };\n"
    "@vertex fn vs_gbuf_world(v: VIn) -> VOut {\n"
    "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  let wn = normalize(vec3<f32>(dot(v.r0.xyz, v.normal), dot(v.r1.xyz, v.normal), dot(v.r2.xyz, v.normal)));\n"
    "  let wt = normalize(vec3<f32>(dot(v.r0.xyz, v.tangent.xyz), dot(v.r1.xyz, v.tangent.xyz), dot(v.r2.xyz, v.tangent.xyz)));\n"
    "  return VOut(u.vp * vec4<f32>(wp, 1.0), wp, wn, vec4<f32>(wt, v.tangent.w), v.uv, v.color * v.tint.rgb);\n"
    "}\n"
    "@fragment fn fs_gbuf_world(f: VOut, @builtin(front_facing) is_front: bool) -> GOut {\n"
    "  let ds = textureSample(t_diff, s_lin, f.uv);\n"
    "  let ds_lin = ds.rgb * ds.rgb * mix(vec3<f32>(1.0), ds.rgb, vec3<f32>(0.5 * 0.5));\n"
    "  let diff_lin = mix(f.col, ds_lin * f.col, clamp(mat.flags.x, 0.0, 1.0));\n"
    "  let ns = textureSample(t_norm, s_lin, f.uv).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let n_base = normalize(f.wn) * (f32(is_front) * 2.0 - 1.0);\n"
    "  let t_vec = normalize(f.wt.xyz); let b_vec = cross(n_base, t_vec) * f.wt.w;\n"
    "  let nz = sqrt(max(1.0 - dot(ns, ns), 0.0));\n"
    "  let wn = normalize(mix(n_base, normalize(t_vec * ns.x + b_vec * ns.y + n_base * nz), clamp(mat.flags.y, 0.0, 1.0)));\n"
    "  let em = mat.emis.rgb * mat.tuning.z * mix(1.0, ds.a, clamp(mat.emis.a, 0.0, 1.0)) * diff_lin;\n"
    "  return GOut(vec4<f32>(wn * 0.5 + vec3<f32>(0.5), mat.flags.w), vec4<f32>(diff_lin, 1.0), vec4<f32>(0.0, mat.tuning.x, 0.0, mat.tuning.w), vec4<f32>(em, 1.0), f.clip.z);\n"
    "}\n"
    "@fragment fn fs_gbuf_beam(f: VOut) -> @location(3) vec4<f32> {\n"
    "  let ds = textureSample(t_diff, s_lin, f.uv);\n"
    "  let mask = clamp(ds.a * mat.flags.w, 0.0, 1.0);\n"
    "  return vec4<f32>(ds.rgb * ds.rgb * mat.emis.rgb * f.col * mat.tuning.z, mask * mask);\n"
    "}\n"
    "@fragment fn fs_gbuf_translucent(f: VOut) -> @location(3) vec4<f32> {\n"
    "  let ds = textureSample(t_diff, s_lin, f.uv);\n"
    "  return vec4<f32>(ds.rgb * ds.rgb * mat.emis.rgb * f.col * mat.tuning.z, clamp(ds.a * mat.flags.w, 0.0, 1.0));\n"
    "}\n";

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin TDeferredLightPS, TDynamicSkyLightDiffusePS
 * Pure UE 4.5 Landscape splatmap 5-MRT G-buffer pack (zero lighting/fog/tonemapping math). */
static const char *ARK_GBUF_LAND_WGSL =
    "struct FrameData {\n"
    "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
    "};\n"
    "struct LandData { p0: vec4<f32>, p1: vec4<f32>, p2: vec4<f32>, };\n"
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
    "  @location(4) rt4_dep: f32,\n"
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
    "  let tuv_far = f.wp.xz * lp.p0.z;\n"
    "  let ob = lp.p1.x;\n"
    "  let d0 = mix(textureSample(t_d0, s_rep, tuv).rgb, textureSample(t_d0, s_rep, tuv_far).rgb, ob);\n"
    "  let d1 = mix(textureSample(t_d1, s_rep, tuv).rgb, textureSample(t_d1, s_rep, tuv_far).rgb, ob);\n"
    "  let d2 = mix(textureSample(t_d2, s_rep, tuv).rgb, textureSample(t_d2, s_rep, tuv_far).rgb, ob);\n"
    "  let d3 = mix(textureSample(t_d3, s_rep, tuv).rgb, textureSample(t_d3, s_rep, tuv_far).rgb, ob);\n"
    "  let wet_raw = clamp((lp.p0.x + lp.p1.y - f.wp.y) / max(lp.p1.y, 0.5), 0.0, 1.0);\n"
    "  let wet_w = wet_raw * wet_raw;\n"
    "  let sub_w = clamp(lp.p0.x - f.wp.y, 0.0, 1.0);\n"
    "  let land_alb = d0 * nw.r + d1 * nw.g + d2 * nw.b + d3 * nw.a;\n"
    "  let alb_srgb = mix(land_alb, mix(d0, d2, ob), max(wet_w * 0.5, sub_w));\n"
    "  let alb_lin = alb_srgb * alb_srgb * mix(vec3<f32>(1.0), alb_srgb, vec3<f32>(0.5 * 0.5)) * mix(1.0, lp.p2.x, wet_w) * mix(1.0, lp.p2.w, sub_w);\n"
    "  let n0 = textureSample(t_n0, s_rep, tuv).xy;\n"
    "  let n1 = textureSample(t_n1, s_rep, tuv).xy;\n"
    "  let n2 = textureSample(t_n2, s_rep, tuv).xy;\n"
    "  let n3 = textureSample(t_n3, s_rep, tuv).xy;\n"
    "  let nxy = mix(n0 * nw.r + n1 * nw.g + n2 * nw.b + n3 * nw.a, mix(n0, n2, ob), sub_w) * 2.0 - vec2<f32>(1.0);\n"
    "  let wn = normalize(f.wn + vec3<f32>(nxy.x, 0.0, nxy.y));\n"
    "  let rough = mix(lp.p1.z, lp.p1.w, wet_w);\n"
    "  let spec = mix(lp.p2.z, lp.p2.y, wet_w);\n"
    "  return GOut(vec4<f32>(wn * 0.5 + vec3<f32>(0.5), rough), vec4<f32>(alb_lin, 1.0), vec4<f32>(0.0, spec, 0.0, 0.1), vec4<f32>(0.0, 0.0, 0.0, 1.0), f.clip.z);\n"
    "}\n";

/* @derived Engine/Content/Functions/Engine_MaterialFunctions02/ExampleContent/Textures/water_n.uasset,
 *          PrimalEarth/Environment/water/causticsmask_2k.uasset,
 *          PrimalEarth/Environment/water/underwater_reflection_rgbm.uasset,
 *          PrimalEarth/Effects/textures/water/waterfoam.uasset,
 *          PrimalEarth/Environment/Water/bp_islandwaterplane.uasset
 * Pure UE 4.5 Ocean G-buffer pack binding real cooked water_n normals, causticsmask_2k,
 * underwater_reflection_rgbm, and waterfoam shore surf with Schlick Fresnel sky/sun reflection. */
static const char *ARK_GBUF_OCEAN_WGSL =
    "struct FrameData { vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
    "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>, };\n"
    "struct MatData { flags: vec4<f32>, tuning: vec4<f32>, emis: vec4<f32>, };\n"
    "@group(0) @binding(0) var<uniform> u: FrameData; @group(0) @binding(1) var t_dep: texture_depth_2d; @group(0) @binding(2) var s_cmp: sampler_comparison;\n"
    "@group(1) @binding(0) var t_diff: texture_2d<f32>; @group(1) @binding(1) var t_norm: texture_2d<f32>; @group(1) @binding(2) var s_lin: sampler; @group(1) @binding(3) var<uniform> mat: MatData;\n"
    "@group(2) @binding(0) var t_caust: texture_2d<f32>; @group(2) @binding(1) var t_refl: texture_2d<f32>; @group(2) @binding(2) var t_foam: texture_2d<f32>; @group(2) @binding(3) var s_wrep: sampler;\n"
    "struct VIn { @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>, @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
    "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>, };\n"
    "struct OOut { @builtin(position) clip: vec4<f32>, @location(0) wp: vec3<f32>, @location(1) depth_m: f32, @location(2) wave_n: vec3<f32>, };\n"
    "@vertex fn vs_gbuf_ocean(v: VIn) -> OOut {\n"
    "  var wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
    "  let tm = u.sun_dir.w; let amp = clamp(v.color.r * mat.tuning.x, 0.0, mat.tuning.x);\n"
    "  let p1 = (wp.x + wp.z) * mat.flags.y + tm; let p2 = (wp.z - wp.x) * mat.flags.x + tm;\n"
    "  wp.y += (sin(p1) + sin(p2) * 0.5) * amp;\n"
    "  let gx = (cos(p1) * mat.flags.y - cos(p2) * mat.flags.x * 0.5) * amp;\n"
    "  let gz = (cos(p1) * mat.flags.y + cos(p2) * mat.flags.x * 0.5) * amp;\n"
    "  return OOut(u.vp * vec4<f32>(wp, 1.0), wp, v.color.r, normalize(vec3<f32>(-gx, 1.0, -gz)));\n"
    "}\n"
    "struct GOut { @location(0) rt0_nrm: vec4<f32>, @location(1) rt1_alb: vec4<f32>, @location(2) rt2_msk: vec4<f32>, @location(3) rt3_dir: vec4<f32>, @location(4) rt4_dep: f32, };\n"
    "@fragment fn fs_gbuf_ocean(f: OOut) -> GOut {\n"
    "  let tm = u.sun_dir.w;\n"
    "  let uv1 = f.wp.xz * mat.flags.x + vec2<f32>(tm * mat.flags.z, tm * mat.flags.w);\n"
    "  let uv2 = f.wp.xz * mat.flags.y + vec2<f32>(-tm * mat.flags.w, tm * mat.flags.z);\n"
    "  let n1 = textureSample(t_norm, s_lin, uv1).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let n2 = textureSample(t_norm, s_lin, uv2).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let n3 = textureSample(t_norm, s_lin, uv1 + uv1 + uv2).xy * 2.0 - vec2<f32>(1.0);\n"
    "  let nxy = (n1 * 0.5 + n2 * 0.5 + n3 * 0.5 * 0.5) * mat.tuning.y;\n"
    "  let wn = normalize(f.wave_n + vec3<f32>(nxy.x, 0.0, nxy.y));\n"
    "  let d = clamp(f.depth_m * mat.tuning.w, 0.0, 1.0); let v_dir = normalize(u.cam_pos.xyz - f.wp);\n"
    "  let om = 1.0 - clamp(dot(wn, v_dir), 0.0, 1.0); let om2 = om * om;\n"
    "  let fres = clamp(om2 * om2 * om + mat.tuning.x * 0.5, 0.0, 1.0);\n"
    "  let r_dir = reflect(-v_dir, wn);\n"
    "  let r_uv = vec2<f32>(atan2(r_dir.z, r_dir.x) * 0.15915494 + 0.5, clamp(0.5 - r_dir.y * 0.5, 0.0, 1.0));\n"
    "  let r_raw = textureSample(t_refl, s_wrep, r_uv);\n"
    "  let sun_fwd = clamp(dot(r_dir, normalize(u.sun_dir.xyz)), 0.0, 1.0); let sun_g2 = sun_fwd * sun_fwd;\n"
    "  let sky_base = mix(u.zenith_col.rgb * 0.5, u.horizon_col.rgb, clamp(sun_fwd + clamp(r_dir.y, 0.0, 1.0) * 0.5, 0.0, 1.0));\n"
    "  let sky_r = sky_base * (0.5 + 0.5 * fres) + u.sun_color.rgb * sun_g2 * sun_g2 * 0.5;\n"
    "  let refl_lin = mix(sky_r, r_raw.rgb * r_raw.rgb * (0.5 + r_raw.a), 0.5 * 0.5) * fres * mat.emis.a;\n"
    "  let c_s = (textureSample(t_caust, s_wrep, uv1 + uv1).r + textureSample(t_caust, s_wrep, uv2 + uv2).g) * 0.5;\n"
    "  let shallow = (1.0 - d) * clamp(f.depth_m, 0.0, 1.0);\n"
    "  let edge = clamp(f.depth_m * (2.0 + 1.0), 0.0, 1.0);\n"
    "  let foam_a = clamp(textureSample(t_foam, s_wrep, uv1 + uv1 + uv2).r * clamp(1.0 - f.depth_m * (1.0 + 0.5), 0.0, 1.0) * edge, 0.0, 1.0);\n"
    "  let water_body = mix(mat.emis.rgb, u.uw_tint.rgb * (0.5 * 0.5), d) * (1.0 - fres * 0.5);\n"
    "  let alb = mix(water_body + mat.emis.rgb * c_s * shallow * 0.5, vec3<f32>(1.0), foam_a);\n"
    "  let alpha = clamp(max(d * (1.0 - 0.5 * 0.5) + fres * 0.5, foam_a), 0.5 * 0.5 * 0.5, mat.tuning.z) * edge;\n"
    "  return GOut(vec4<f32>(wn * 0.5 + vec3<f32>(0.5), mix(mat.tuning.x, mat.tuning.z, foam_a)), vec4<f32>(alb, alpha), vec4<f32>(0.0, mat.tuning.z, 0.0, 0.1), vec4<f32>(refl_lin * (1.0 - foam_a) + mat.emis.rgb * c_s * shallow * 0.5 * 0.5, alpha), f.clip.z);\n"
    "}\n";

/* @derived Engine/Content/EngineSky/T_Sky_Clouds_M.uasset,
 *          Engine/Content/EngineSky/M_Sky_Panning_Clouds2.uasset,
 *          Engine/Content/EngineSky/C_Sky_Cloud_Color.uasset
 * Pure UE 4.5 Sky-dome cloud texture adapter sampling cooked T_Sky_Clouds_M with dual-octave
 * equirectangular UVs and parameters driven by CloudUniform from TheIsland_LessFog_Manual & C_Sky_Cloud_Color. */
static const char *ARK_SKY_CLOUDS_WGSL =
    "struct CloudUniform {\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos: vec4<f32>,\n"
    "  sun_dir: vec4<f32>,\n"
    "  sun_col: vec4<f32>,\n"
    "  cloud_col: vec4<f32>,\n"
    "  cfg0: vec4<f32>,\n"
    "  cfg1: vec4<f32>,\n"
    "  cfg2: vec4<f32>,\n"
    "  shade_lo: vec4<f32>,\n"
    "  shade_hi: vec4<f32>,\n"
    "};\n"
    "@group(0) @binding(0) var<uniform> cu: CloudUniform;\n"
    "@group(0) @binding(1) var t_depth: texture_2d<f32>;\n"
    "@group(0) @binding(2) var t_cloud: texture_2d<f32>;\n"
    "@group(0) @binding(3) var s_rep: sampler;\n"
    "struct COut { @builtin(position) pos: vec4<f32>, @location(0) ndc: vec2<f32>, @location(1) uv: vec2<f32>, };\n"
    "@vertex fn vs_sky_clouds(@builtin(vertex_index) vid: u32) -> COut {\n"
    "  let three = 2.0 + 1.0;\n"
    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(three, -1.0), vec2<f32>(-1.0, three));\n"
    "  let xy = p[vid];\n"
    "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
    "  return COut(vec4<f32>(xy, 0.0, 1.0), xy, uv);\n"
    "}\n"
    "@fragment fn fs_sky_clouds(f: COut) -> @location(0) vec4<f32> {\n"
    "  let d = textureLoad(t_depth, vec2<i32>(f.pos.xy), 0).r;\n"
    "  let sky_m = clamp((d - cu.cfg0.x) * cu.cfg0.y, 0.0, 1.0);\n"
    "  let w = cu.inv_vp * vec4<f32>(f.ndc, 1.0, 1.0);\n"
    "  let ray = normalize(w.xyz / w.w - cu.cam_pos.xyz);\n"
    "  let az = atan2(ray.z, ray.x) * cu.cfg0.z + 0.5;\n"
    "  let elev = asin(clamp(ray.y, 0.0, 1.0)) * cu.cfg0.w;\n"
    "  let v_lat = clamp(1.0 - elev, cu.cfg1.z, 1.0 - cu.cfg1.z);\n"
    "  let c1 = textureSample(t_cloud, s_rep, vec2<f32>(az * 2.0 + cu.cfg2.x, v_lat)).rgb;\n"
    "  let c2 = textureSample(t_cloud, s_rep, vec2<f32>(az * (2.0 + 1.0) + cu.cfg2.y, v_lat)).rgb;\n"
    "  let raw_d = mix(c1.r, c2.g, cu.cfg2.w);\n"
    "  let dens = clamp((raw_d - cu.cfg1.x) * cu.cfg1.y, 0.0, 1.0);\n"
    "  let shaped = dens * dens * ((2.0 + 1.0) - 2.0 * dens);\n"
    "  let hf = clamp((ray.y - cu.cfg1.z) * cu.cfg1.w, 0.0, 1.0);\n"
    "  let hor_fade = hf * hf * ((2.0 + 1.0) - 2.0 * hf);\n"
    "  let alpha = shaped * hor_fade * sky_m * cu.cfg2.z;\n"
    "  let sd = normalize(cu.sun_dir.xyz);\n"
    "  let cs = clamp(dot(ray, sd), 0.0, 1.0);\n"
    "  let cs2 = cs * cs;\n"
    "  let cs8 = cs2 * cs2 * cs2 * cs2;\n"
    "  let shade_b = mix(c1.g, 1.0 - dens, 0.5);\n"
    "  let cloud_shade = mix(cu.shade_lo.rgb, cu.shade_hi.rgb, shade_b);\n"
    "  let col = cu.cloud_col.rgb * cloud_shade + cu.sun_col.rgb * cs8 * 0.5;\n"
    "  return vec4<f32>(col, alpha);\n"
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
    float p1[4]; /* macro_blend, wet_height_m (Water Line Height = 100 uu), dry_rough, wet_rough */
    float p2[4]; /* wet_darken, wet_spec, dry_spec, sub_darken */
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
    uint8_t mat_dirty;
    uint8_t diff_is_pooled;
    uint8_t norm_is_pooled;
} MeshSlot;

#define MAX_TEX_POOL 512u
typedef struct {
    WGPUTexture tex;
    WGPUTextureView view;
    uint8_t active;
} PoolTexSlot;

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
    WGPUShaderModule shadow_proj_shader;
    WGPUShaderModule atmo_fog_shader;
    WGPUShaderModule fxaa_shader;
    WGPUShaderModule bloom_setup_shader;
    WGPUShaderModule downsample_shader;
    WGPUShaderModule ssao_setup_shader;
    WGPUShaderModule ssao_shader;
    WGPUShaderModule basepass_ao_shader;
    WGPUShaderModule sky_clouds_shader;
    WGPUBindGroupLayout shadow_frame_bgl;
    WGPUBindGroupLayout def_light_bgl;
    WGPUBindGroupLayout skylight_bgl;
    WGPUBindGroupLayout tonemap_bgl;
    WGPUBindGroupLayout shadow_proj_bgl;
    WGPUBindGroupLayout atmo_fog_bgl;
    WGPUBindGroupLayout fxaa_bgl;
    WGPUBindGroupLayout bloom_setup_bgl;
    WGPUBindGroupLayout downsample_bgl;
    WGPUBindGroupLayout ssao_setup_bgl;
    WGPUBindGroupLayout ssao_bgl;
    WGPUBindGroupLayout basepass_ao_bgl;
    WGPUBindGroupLayout sky_clouds_bgl;
    WGPUBindGroupLayout ocean_extra_bgl;
    WGPUBindGroupLayout masked_cb_bgl;
    WGPUBindGroupLayout frame_bgl;
    WGPUBindGroupLayout mat_bgl;
    WGPUBindGroupLayout land_bgl;
    WGPUBindGroupLayout umg_bgl;
    WGPUBindGroupLayout umg_panel_bg_bgl;
    WGPUPipelineLayout shadow_pipe_layout;
    WGPUPipelineLayout masked_pipe_layout;
    WGPUPipelineLayout masked_shadow_pipe_layout;
    WGPUPipelineLayout sky_pipe_layout;
    WGPUPipelineLayout world_pipe_layout;
    WGPUPipelineLayout land_pipe_layout;
    WGPUPipelineLayout ocean_pipe_layout;
    WGPUPipelineLayout umg_pipe_layout;
    WGPUPipelineLayout umg_panel_bg_pipe_layout;
    WGPUPipelineLayout def_light_pipe_layout;
    WGPUPipelineLayout skylight_pipe_layout;
    WGPUPipelineLayout tonemap_pipe_layout;
    WGPUPipelineLayout shadow_proj_pipe_layout;
    WGPUPipelineLayout atmo_fog_pipe_layout;
    WGPUPipelineLayout fxaa_pipe_layout;
    WGPUPipelineLayout bloom_setup_pipe_layout;
    WGPUPipelineLayout downsample_pipe_layout;
    WGPUPipelineLayout ssao_setup_pipe_layout;
    WGPUPipelineLayout ssao_pipe_layout;
    WGPUPipelineLayout basepass_ao_pipe_layout;
    WGPUPipelineLayout sky_clouds_pipe_layout;
    WGPUShaderModule masked_dxbc_shader;
    WGPUBuffer masked_cb0_buf;
    WGPUBindGroup masked_cb_bg;
    WGPURenderPipeline shadow_pipeline;
    WGPURenderPipeline shadow_masked_earlyz_pipeline;
    WGPURenderPipeline shadow_masked_export_pipeline;
    WGPURenderPipeline sky_pipeline;
    WGPURenderPipeline world_pipeline;
    WGPURenderPipeline world_masked_earlyz_pipeline;
    WGPURenderPipeline world_masked_gbuf_pipeline;
    WGPURenderPipeline land_pipeline;
    WGPURenderPipeline ocean_pipeline;
    WGPURenderPipeline beam_pipeline;
    WGPURenderPipeline flame_pipeline;
    WGPURenderPipeline translucent_fx_pipeline;
    WGPURenderPipeline umg_pipeline;
    WGPURenderPipeline umg_sdf_pipeline;
    WGPURenderPipeline umg_font_pipeline;
    WGPURenderPipeline umg_border_pipeline;
    WGPURenderPipeline umg_panel_bg_pipeline;
    WGPURenderPipeline def_light_pipeline;
    WGPURenderPipeline skylight_pipeline;
    WGPURenderPipeline tonemap_pipeline;
    WGPURenderPipeline tonemap_preview_pipeline;
    WGPURenderPipeline shadow_proj_pipeline;
    WGPURenderPipeline shadow_proj_min_pipeline;
    WGPURenderPipeline atmo_fog_pipeline;
    WGPURenderPipeline fxaa_pipeline;
    WGPURenderPipeline bloom_setup_pipeline;
    WGPURenderPipeline downsample_pipeline;
    WGPURenderPipeline ssao_setup_pipeline;
    WGPURenderPipeline ssao_pipeline;
    WGPURenderPipeline basepass_ao_pipeline;
    WGPURenderPipeline sky_clouds_pipeline;
    WGPUBuffer def_light_cb0, def_light_cb1;
    WGPUBuffer skylight_cb0, skylight_cb1;
    WGPUBuffer preview_skylight_cb0, preview_skylight_cb1;
    WGPUBuffer tonemap_cb0, tonemap_cb1;
    WGPUBuffer shadow_proj_cb0[SHADOW_CASCADES];
    WGPUBuffer shadow_proj_cb1;
    WGPUBuffer shadow_cascade_buf[SHADOW_CASCADES];
    WGPUBindGroup shadow_cascade_bg[SHADOW_CASCADES];
    WGPUBuffer atmo_fog_cb0, atmo_fog_cb1;
    WGPUBuffer fxaa_cb0;
    WGPUBuffer bloom_setup_cb0;
    WGPUBuffer downsample_cb0[2];
    WGPUBuffer ssao_setup_cb0, ssao_setup_cb1;
    WGPUBuffer ssao_cb0, ssao_cb1;
    WGPUBuffer basepass_ao_cb0;
    WGPUBuffer sky_clouds_cb;
    WGPUTexture sky_clouds_tex;
    WGPUTextureView sky_clouds_view;
    WGPUBindGroup sky_clouds_bg;
    uint8_t sky_clouds_ready;
    float cloud_col[4];
    float cloud_params[4];
    float pp_cfg[20];
    uint8_t pp_cfg_set;
    WGPUTexture lut_3d_tex;
    WGPUTextureView lut_3d_view;
    WGPUTexture ssao_rand_tex;
    WGPUTextureView ssao_rand_view;
    WGPUTexture atmo_trans_tex, atmo_irrad_tex, atmo_inscatter_tex;
    WGPUTextureView atmo_trans_view, atmo_irrad_view, atmo_inscatter_view;
    uint8_t atmo_luts_ready;
    WGPUTexture gbuf_nrm_tex, gbuf_alb_tex, gbuf_msk_tex, gbuf_dir_tex, gbuf_depth_tex, hdr_sky_tex, light_atten_tex;
    WGPUTextureView gbuf_nrm_view, gbuf_alb_view, gbuf_msk_view, gbuf_dir_view, gbuf_depth_view, hdr_sky_view, light_atten_view;
    WGPUTexture tonemap_tex;
    WGPUTextureView tonemap_view;
    WGPUTexture bloom_tex[3];
    WGPUTextureView bloom_view[3];
    WGPUTexture ssao_setup_tex, ssao_tex;
    WGPUTextureView ssao_setup_view, ssao_view;
    WGPUBindGroup def_light_bg;
    WGPUBindGroup skylight_bg;
    WGPUBindGroup preview_skylight_bg;
    WGPUBindGroup tonemap_bg;
    WGPUBindGroup shadow_proj_bg[SHADOW_CASCADES];
    WGPUBindGroup atmo_fog_bg;
    WGPUBindGroup fxaa_bg;
    WGPUBindGroup bloom_setup_bg;
    WGPUBindGroup downsample_bg[2];
    WGPUBindGroup ssao_setup_bg;
    WGPUBindGroup ssao_bg;
    WGPUBindGroup basepass_ao_bg;
    WGPUBuffer umg_cb0_buf;
    WGPUBuffer uniform_buf;
    WGPUBuffer identity_inst_buf;
    WGPUBuffer readback_buf;
    WGPUSampler linear_sampler;
    WGPUSampler clamp_sampler;
    WGPUSampler nearest_sampler;
    WGPUSampler shadow_sampler;
    WGPUTexture shadow_tex;
    WGPUTextureView shadow_view;
    WGPUTexture shadow_r32_tex;
    WGPUTextureView shadow_r32_view;
    WGPUBindGroup shadow_frame_bg;
    WGPUTexture default_white_tex;
    WGPUTextureView default_white_view;
    WGPUTexture default_black_tex;
    WGPUTextureView default_black_view;
    WGPUTexture default_norm_tex;
    WGPUTextureView default_norm_view;
    WGPUTexture ocean_caustics_tex, ocean_refl_tex, ocean_foam_tex;
    WGPUTextureView ocean_caustics_view, ocean_refl_view, ocean_foam_view;
    WGPUBindGroup ocean_extra_bg;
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
    PoolTexSlot tex_pool[MAX_TEX_POOL];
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
    } else if (fmt_code == ARK_TEX_RGBA8_SRGB) {
        wfmt = WGPUTextureFormat_RGBA8UnormSrgb;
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
    if (ms->diff_view && !ms->diff_is_pooled) g_api.wgpuTextureViewRelease(ms->diff_view);
    if (ms->diff_tex && !ms->diff_is_pooled) g_api.wgpuTextureRelease(ms->diff_tex);
    if (ms->norm_view && !ms->norm_is_pooled) g_api.wgpuTextureViewRelease(ms->norm_view);
    if (ms->norm_tex && !ms->norm_is_pooled) g_api.wgpuTextureRelease(ms->norm_tex);
    memset(ms, 0, sizeof(*ms));
    init_default_mat_data(&ms->mat_data);
}

/* @derived FTexture2DResource::ReleaseRHI (ShooterGame.pdb) */
static void release_tex_pool(void) {
    for (uint32_t i = 0; i < MAX_TEX_POOL; i++) {
        if (g_host.tex_pool[i].view) g_api.wgpuTextureViewRelease(g_host.tex_pool[i].view);
        if (g_host.tex_pool[i].tex) g_api.wgpuTextureRelease(g_host.tex_pool[i].tex);
        memset(&g_host.tex_pool[i], 0, sizeof(PoolTexSlot));
    }
}

static void release_render_targets(void) {
    if (g_host.basepass_ao_bg) { g_api.wgpuBindGroupRelease(g_host.basepass_ao_bg); g_host.basepass_ao_bg = NULL; }
    if (g_host.sky_clouds_bg) { g_api.wgpuBindGroupRelease(g_host.sky_clouds_bg); g_host.sky_clouds_bg = NULL; }
    if (g_host.ssao_bg) { g_api.wgpuBindGroupRelease(g_host.ssao_bg); g_host.ssao_bg = NULL; }
    if (g_host.ssao_setup_bg) { g_api.wgpuBindGroupRelease(g_host.ssao_setup_bg); g_host.ssao_setup_bg = NULL; }
    for (uint32_t i = 0; i < 2u; i++) {
        if (g_host.downsample_bg[i]) { g_api.wgpuBindGroupRelease(g_host.downsample_bg[i]); g_host.downsample_bg[i] = NULL; }
    }
    if (g_host.bloom_setup_bg) { g_api.wgpuBindGroupRelease(g_host.bloom_setup_bg); g_host.bloom_setup_bg = NULL; }
    if (g_host.fxaa_bg) { g_api.wgpuBindGroupRelease(g_host.fxaa_bg); g_host.fxaa_bg = NULL; }
    if (g_host.atmo_fog_bg) { g_api.wgpuBindGroupRelease(g_host.atmo_fog_bg); g_host.atmo_fog_bg = NULL; }
    for (uint32_t i = 0; i < SHADOW_CASCADES; i++) {
        if (g_host.shadow_proj_bg[i]) { g_api.wgpuBindGroupRelease(g_host.shadow_proj_bg[i]); g_host.shadow_proj_bg[i] = NULL; }
    }
    if (g_host.tonemap_bg) { g_api.wgpuBindGroupRelease(g_host.tonemap_bg); g_host.tonemap_bg = NULL; }
    if (g_host.def_light_bg) { g_api.wgpuBindGroupRelease(g_host.def_light_bg); g_host.def_light_bg = NULL; }
    if (g_host.skylight_bg) { g_api.wgpuBindGroupRelease(g_host.skylight_bg); g_host.skylight_bg = NULL; }
    if (g_host.ssao_view) { g_api.wgpuTextureViewRelease(g_host.ssao_view); g_host.ssao_view = NULL; }
    if (g_host.ssao_tex) { g_api.wgpuTextureRelease(g_host.ssao_tex); g_host.ssao_tex = NULL; }
    if (g_host.ssao_setup_view) { g_api.wgpuTextureViewRelease(g_host.ssao_setup_view); g_host.ssao_setup_view = NULL; }
    if (g_host.ssao_setup_tex) { g_api.wgpuTextureRelease(g_host.ssao_setup_tex); g_host.ssao_setup_tex = NULL; }
    for (uint32_t i = 0; i < 3u; i++) {
        if (g_host.bloom_view[i]) { g_api.wgpuTextureViewRelease(g_host.bloom_view[i]); g_host.bloom_view[i] = NULL; }
        if (g_host.bloom_tex[i]) { g_api.wgpuTextureRelease(g_host.bloom_tex[i]); g_host.bloom_tex[i] = NULL; }
    }
    if (g_host.tonemap_view) { g_api.wgpuTextureViewRelease(g_host.tonemap_view); g_host.tonemap_view = NULL; }
    if (g_host.tonemap_tex) { g_api.wgpuTextureRelease(g_host.tonemap_tex); g_host.tonemap_tex = NULL; }
    if (g_host.light_atten_view) { g_api.wgpuTextureViewRelease(g_host.light_atten_view); g_host.light_atten_view = NULL; }
    if (g_host.light_atten_tex) { g_api.wgpuTextureRelease(g_host.light_atten_tex); g_host.light_atten_tex = NULL; }
    if (g_host.gbuf_depth_view) { g_api.wgpuTextureViewRelease(g_host.gbuf_depth_view); g_host.gbuf_depth_view = NULL; }
    if (g_host.gbuf_depth_tex) { g_api.wgpuTextureRelease(g_host.gbuf_depth_tex); g_host.gbuf_depth_tex = NULL; }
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
    g_host.light_atten_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    gtd.format = WGPUTextureFormat_R32Float;
    g_host.gbuf_depth_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    gtd.format = WGPUTextureFormat_RGBA16Float;
    g_host.gbuf_dir_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    g_host.hdr_sky_tex  = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    if (!g_host.gbuf_nrm_tex || !g_host.gbuf_alb_tex || !g_host.gbuf_msk_tex || !g_host.light_atten_tex || !g_host.gbuf_depth_tex || !g_host.gbuf_dir_tex || !g_host.hdr_sky_tex) return -81;
    g_host.gbuf_nrm_view = g_api.wgpuTextureCreateView(g_host.gbuf_nrm_tex, NULL);
    g_host.gbuf_alb_view = g_api.wgpuTextureCreateView(g_host.gbuf_alb_tex, NULL);
    g_host.gbuf_msk_view = g_api.wgpuTextureCreateView(g_host.gbuf_msk_tex, NULL);
    g_host.light_atten_view = g_api.wgpuTextureCreateView(g_host.light_atten_tex, NULL);
    g_host.gbuf_depth_view = g_api.wgpuTextureCreateView(g_host.gbuf_depth_tex, NULL);
    g_host.gbuf_dir_view = g_api.wgpuTextureCreateView(g_host.gbuf_dir_tex, NULL);
    g_host.hdr_sky_view  = g_api.wgpuTextureCreateView(g_host.hdr_sky_tex, NULL);

    gtd.format = WGPUTextureFormat_BGRA8Unorm;
    g_host.tonemap_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &gtd);
    if (!g_host.tonemap_tex) return -82;
    g_host.tonemap_view = g_api.wgpuTextureCreateView(g_host.tonemap_tex, NULL);

    uint32_t hw = (width > 1u) ? (width / 2u) : 1u;
    uint32_t hh = (height > 1u) ? (height / 2u) : 1u;
    WGPUTextureDescriptor btd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    btd.mipLevelCount = 1; btd.sampleCount = 1; btd.dimension = WGPUTextureDimension_2D;
    btd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    btd.format = WGPUTextureFormat_RGBA16Float;
    uint32_t bw = hw, bh = hh;
    for (uint32_t i = 0; i < 3u; i++) {
        btd.size = (WGPUExtent3D){ bw, bh, 1 };
        g_host.bloom_tex[i] = g_api.wgpuDeviceCreateTexture(g_host.device, &btd);
        if (!g_host.bloom_tex[i]) return -83;
        g_host.bloom_view[i] = g_api.wgpuTextureCreateView(g_host.bloom_tex[i], NULL);
        bw = (bw > 1u) ? (bw / 2u) : 1u;
        bh = (bh > 1u) ? (bh / 2u) : 1u;
    }
    btd.size = (WGPUExtent3D){ hw, hh, 1 };
    btd.format = WGPUTextureFormat_RGBA16Float;
    g_host.ssao_setup_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &btd);
    btd.format = WGPUTextureFormat_RGBA8Unorm;
    g_host.ssao_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &btd);
    if (!g_host.ssao_setup_tex || !g_host.ssao_tex) return -84;
    g_host.ssao_setup_view = g_api.wgpuTextureCreateView(g_host.ssao_setup_tex, NULL);
    g_host.ssao_view = g_api.wgpuTextureCreateView(g_host.ssao_tex, NULL);

    if (g_host.shadow_proj_bgl && g_host.shadow_proj_cb1 && g_host.clamp_sampler && g_host.nearest_sampler && g_host.shadow_r32_view) {
        for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) {
            if (!g_host.shadow_proj_cb0[ci]) continue;
            WGPUBindGroupEntry pe[8];
            for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; pe[i] = init; }
            pe[0].binding = 0;  pe[0].buffer = g_host.shadow_proj_cb0[ci]; pe[0].size = 32u * 16u;
            pe[1].binding = 1;  pe[1].buffer = g_host.shadow_proj_cb1; pe[1].size = 43u * 16u;
            pe[2].binding = 16; pe[2].sampler = g_host.clamp_sampler;
            pe[3].binding = 17; pe[3].sampler = g_host.nearest_sampler;
            pe[4].binding = 18; pe[4].sampler = g_host.nearest_sampler;
            pe[5].binding = 32; pe[5].textureView = g_host.gbuf_msk_view;
            pe[6].binding = 33; pe[6].textureView = g_host.gbuf_depth_view;
            pe[7].binding = 34; pe[7].textureView = g_host.shadow_r32_view;
            WGPUBindGroupDescriptor pbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            pbgd.layout = g_host.shadow_proj_bgl; pbgd.entryCount = 8; pbgd.entries = pe;
            g_host.shadow_proj_bg[ci] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &pbgd);
        }
    }
    if (g_host.atmo_fog_bgl && g_host.atmo_fog_cb0 && g_host.atmo_fog_cb1 && g_host.clamp_sampler && g_host.nearest_sampler && g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view && g_host.default_white_view) {
        WGPUBindGroupEntry ae[12];
        for (uint32_t i = 0; i < 12u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; ae[i] = init; }
        ae[0].binding = 0;  ae[0].buffer = g_host.atmo_fog_cb0; ae[0].size = 16u;
        ae[1].binding = 1;  ae[1].buffer = g_host.atmo_fog_cb1; ae[1].size = 110u * 16u;
        ae[2].binding = 16; ae[2].sampler = g_host.nearest_sampler;
        ae[3].binding = 17; ae[3].sampler = g_host.clamp_sampler;
        ae[4].binding = 18; ae[4].sampler = g_host.clamp_sampler;
        ae[5].binding = 19; ae[5].sampler = g_host.clamp_sampler;
        ae[6].binding = 20; ae[6].sampler = g_host.clamp_sampler;
        ae[7].binding = 32; ae[7].textureView = g_host.gbuf_depth_view;
        ae[8].binding = 33; ae[8].textureView = g_host.atmo_trans_view;
        ae[9].binding = 34; ae[9].textureView = g_host.atmo_irrad_view;
        ae[10].binding = 35; ae[10].textureView = g_host.atmo_inscatter_view;
        ae[11].binding = 36; ae[11].textureView = g_host.default_white_view;
        WGPUBindGroupDescriptor abgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        abgd.layout = g_host.atmo_fog_bgl; abgd.entryCount = 12; abgd.entries = ae;
        g_host.atmo_fog_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &abgd);
    }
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
        de[15].binding = 37; de[15].textureView = g_host.light_atten_view;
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
        if (g_host.preview_skylight_cb0 && g_host.preview_skylight_cb1) {
            if (g_host.preview_skylight_bg) { g_api.wgpuBindGroupRelease(g_host.preview_skylight_bg); g_host.preview_skylight_bg = NULL; }
            se[0].buffer = g_host.preview_skylight_cb0;
            se[1].buffer = g_host.preview_skylight_cb1;
            g_host.preview_skylight_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &sbgd);
        }
    }
    if (g_host.tonemap_bgl && g_host.tonemap_cb0 && g_host.tonemap_cb1 && g_host.clamp_sampler && g_host.default_black_view && g_host.default_white_view && g_host.lut_3d_view) {
        WGPUBindGroupEntry te[10];
        for (uint32_t i = 0; i < 10u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; te[i] = init; }
        te[0].binding = 0;  te[0].buffer = g_host.tonemap_cb0; te[0].size = 33u * 16u;
        te[1].binding = 1;  te[1].buffer = g_host.tonemap_cb1; te[1].size = 16u;
        te[2].binding = 16; te[2].sampler = g_host.clamp_sampler;
        te[3].binding = 17; te[3].sampler = g_host.clamp_sampler;
        te[4].binding = 18; te[4].sampler = g_host.clamp_sampler;
        te[5].binding = 19; te[5].sampler = g_host.clamp_sampler;
        te[6].binding = 32; te[6].textureView = g_host.gbuf_dir_view;
        te[7].binding = 33; te[7].textureView = (g_host.bloom_view[2] && g_host.bloom_setup_pipeline) ? g_host.bloom_view[2] : g_host.default_black_view;
        te[8].binding = 34; te[8].textureView = g_host.default_white_view;
        te[9].binding = 35; te[9].textureView = g_host.lut_3d_view;
        WGPUBindGroupDescriptor tbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        tbgd.layout = g_host.tonemap_bgl; tbgd.entryCount = 10; tbgd.entries = te;
        g_host.tonemap_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &tbgd);
    }
    if (g_host.fxaa_bgl && g_host.fxaa_cb0 && g_host.clamp_sampler && g_host.tonemap_view) {
        WGPUBindGroupEntry fe[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; fe[i] = init; }
        fe[0].binding = 0;  fe[0].buffer = g_host.fxaa_cb0; fe[0].size = 25u * 16u;
        fe[1].binding = 16; fe[1].sampler = g_host.clamp_sampler;
        fe[2].binding = 32; fe[2].textureView = g_host.tonemap_view;
        WGPUBindGroupDescriptor fbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        fbgd.layout = g_host.fxaa_bgl; fbgd.entryCount = 3; fbgd.entries = fe;
        g_host.fxaa_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &fbgd);
    }
    if (g_host.bloom_setup_bgl && g_host.bloom_setup_cb0 && g_host.clamp_sampler && g_host.gbuf_dir_view) {
        WGPUBindGroupEntry be[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[i] = init; }
        be[0].binding = 0;  be[0].buffer = g_host.bloom_setup_cb0; be[0].size = 19u * 16u;
        be[1].binding = 16; be[1].sampler = g_host.clamp_sampler;
        be[2].binding = 32; be[2].textureView = g_host.gbuf_dir_view;
        WGPUBindGroupDescriptor bbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        bbgd.layout = g_host.bloom_setup_bgl; bbgd.entryCount = 3; bbgd.entries = be;
        g_host.bloom_setup_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bbgd);
    }
    if (g_host.downsample_bgl && g_host.clamp_sampler) {
        for (uint32_t i = 0; i < 2u; i++) {
            if (!g_host.downsample_cb0[i] || !g_host.bloom_view[i]) continue;
            WGPUBindGroupEntry de[3];
            for (uint32_t k = 0; k < 3u; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; de[k] = init; }
            de[0].binding = 0;  de[0].buffer = g_host.downsample_cb0[i]; de[0].size = 16u;
            de[1].binding = 16; de[1].sampler = g_host.clamp_sampler;
            de[2].binding = 32; de[2].textureView = g_host.bloom_view[i];
            WGPUBindGroupDescriptor dbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            dbgd.layout = g_host.downsample_bgl; dbgd.entryCount = 3; dbgd.entries = de;
            g_host.downsample_bg[i] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &dbgd);
        }
    }
    if (g_host.ssao_setup_bgl && g_host.ssao_setup_cb0 && g_host.ssao_setup_cb1 && g_host.clamp_sampler && g_host.nearest_sampler && g_host.default_white_view) {
        WGPUBindGroupEntry sse[6];
        for (uint32_t i = 0; i < 6u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; sse[i] = init; }
        sse[0].binding = 0;  sse[0].buffer = g_host.ssao_setup_cb0; sse[0].size = 20u * 16u;
        sse[1].binding = 1;  sse[1].buffer = g_host.ssao_setup_cb1; sse[1].size = 40u * 16u;
        sse[2].binding = 16; sse[2].sampler = g_host.clamp_sampler;
        sse[3].binding = 17; sse[3].sampler = g_host.nearest_sampler;
        sse[4].binding = 32; sse[4].textureView = g_host.default_white_view;
        sse[5].binding = 33; sse[5].textureView = g_host.gbuf_depth_view;
        WGPUBindGroupDescriptor ssbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        ssbgd.layout = g_host.ssao_setup_bgl; ssbgd.entryCount = 6; ssbgd.entries = sse;
        g_host.ssao_setup_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &ssbgd);
    }
    if (g_host.ssao_bgl && g_host.ssao_cb0 && g_host.ssao_cb1 && g_host.clamp_sampler && g_host.linear_sampler && g_host.ssao_setup_view && g_host.ssao_rand_view) {
        WGPUBindGroupEntry sae[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; sae[i] = init; }
        sae[0].binding = 0;  sae[0].buffer = g_host.ssao_cb0; sae[0].size = 24u * 16u;
        sae[1].binding = 1;  sae[1].buffer = g_host.ssao_cb1; sae[1].size = 76u * 16u;
        sae[2].binding = 16; sae[2].sampler = g_host.clamp_sampler;
        sae[3].binding = 17; sae[3].sampler = g_host.clamp_sampler;
        sae[4].binding = 18; sae[4].sampler = g_host.linear_sampler;
        sae[5].binding = 32; sae[5].textureView = g_host.gbuf_nrm_view;
        sae[6].binding = 33; sae[6].textureView = g_host.ssao_setup_view;
        sae[7].binding = 34; sae[7].textureView = g_host.ssao_rand_view;
        WGPUBindGroupDescriptor sabgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        sabgd.layout = g_host.ssao_bgl; sabgd.entryCount = 8; sabgd.entries = sae;
        g_host.ssao_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &sabgd);
    }
    if (g_host.basepass_ao_bgl && g_host.basepass_ao_cb0 && g_host.clamp_sampler && g_host.ssao_view) {
        WGPUBindGroupEntry bae[5];
        for (uint32_t i = 0; i < 5u; i++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; bae[i] = init; }
        bae[0].binding = 0;  bae[0].buffer = g_host.basepass_ao_cb0; bae[0].size = 24u * 16u;
        bae[1].binding = 16; bae[1].sampler = g_host.clamp_sampler;
        bae[2].binding = 17; bae[2].sampler = g_host.clamp_sampler;
        bae[3].binding = 32; bae[3].textureView = g_host.gbuf_msk_view;
        bae[4].binding = 33; bae[4].textureView = g_host.ssao_view;
        WGPUBindGroupDescriptor babgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        babgd.layout = g_host.basepass_ao_bgl; babgd.entryCount = 5; babgd.entries = bae;
        g_host.basepass_ao_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &babgd);
    }
    if (g_host.sky_clouds_bgl && g_host.sky_clouds_cb && g_host.gbuf_depth_view && g_host.linear_sampler) {
        WGPUBindGroupEntry sce[4] = {
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
        };
        sce[0].binding = 0; sce[0].buffer = g_host.sky_clouds_cb; sce[0].size = 208u;
        sce[1].binding = 1; sce[1].textureView = g_host.gbuf_depth_view;
        sce[2].binding = 2; sce[2].textureView = g_host.sky_clouds_view ? g_host.sky_clouds_view : g_host.default_black_view;
        sce[3].binding = 3; sce[3].sampler = g_host.linear_sampler;
        WGPUBindGroupDescriptor scbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        scbgd.layout = g_host.sky_clouds_bgl; scbgd.entryCount = 4; scbgd.entries = sce;
        g_host.sky_clouds_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &scbgd);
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
    release_tex_pool();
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
    if (g_host.ocean_extra_bg) g_api.wgpuBindGroupRelease(g_host.ocean_extra_bg);
    if (g_host.ocean_foam_view) g_api.wgpuTextureViewRelease(g_host.ocean_foam_view);
    if (g_host.ocean_foam_tex) g_api.wgpuTextureRelease(g_host.ocean_foam_tex);
    if (g_host.ocean_refl_view) g_api.wgpuTextureViewRelease(g_host.ocean_refl_view);
    if (g_host.ocean_refl_tex) g_api.wgpuTextureRelease(g_host.ocean_refl_tex);
    if (g_host.ocean_caustics_view) g_api.wgpuTextureViewRelease(g_host.ocean_caustics_view);
    if (g_host.ocean_caustics_tex) g_api.wgpuTextureRelease(g_host.ocean_caustics_tex);
    if (g_host.default_mat_bg) g_api.wgpuBindGroupRelease(g_host.default_mat_bg);
    if (g_host.default_mat_buf) g_api.wgpuBufferRelease(g_host.default_mat_buf);
    if (g_host.default_norm_view) g_api.wgpuTextureViewRelease(g_host.default_norm_view);
    if (g_host.default_norm_tex) g_api.wgpuTextureRelease(g_host.default_norm_tex);
    if (g_host.default_black_view) g_api.wgpuTextureViewRelease(g_host.default_black_view);
    if (g_host.default_black_tex) g_api.wgpuTextureRelease(g_host.default_black_tex);
    if (g_host.default_white_view) g_api.wgpuTextureViewRelease(g_host.default_white_view);
    if (g_host.default_white_tex) g_api.wgpuTextureRelease(g_host.default_white_tex);
    if (g_host.nearest_sampler) g_api.wgpuSamplerRelease(g_host.nearest_sampler);
    if (g_host.clamp_sampler) g_api.wgpuSamplerRelease(g_host.clamp_sampler);
    if (g_host.linear_sampler) g_api.wgpuSamplerRelease(g_host.linear_sampler);
    if (g_host.shadow_sampler) g_api.wgpuSamplerRelease(g_host.shadow_sampler);
    if (g_host.shadow_r32_view) g_api.wgpuTextureViewRelease(g_host.shadow_r32_view);
    if (g_host.shadow_r32_tex) g_api.wgpuTextureRelease(g_host.shadow_r32_tex);
    if (g_host.shadow_view) g_api.wgpuTextureViewRelease(g_host.shadow_view);
    if (g_host.shadow_tex) g_api.wgpuTextureRelease(g_host.shadow_tex);
    if (g_host.shadow_frame_bg) g_api.wgpuBindGroupRelease(g_host.shadow_frame_bg);
    for (uint32_t i = 0; i < SHADOW_CASCADES; i++) {
        if (g_host.shadow_cascade_bg[i]) g_api.wgpuBindGroupRelease(g_host.shadow_cascade_bg[i]);
        if (g_host.shadow_cascade_buf[i]) g_api.wgpuBufferRelease(g_host.shadow_cascade_buf[i]);
    }
    if (g_host.preview_frame_bg) g_api.wgpuBindGroupRelease(g_host.preview_frame_bg);
    if (g_host.preview_uniform_buf) g_api.wgpuBufferRelease(g_host.preview_uniform_buf);
    if (g_host.frame_bg) g_api.wgpuBindGroupRelease(g_host.frame_bg);
    if (g_host.identity_inst_buf) g_api.wgpuBufferRelease(g_host.identity_inst_buf);
    if (g_host.uniform_buf) g_api.wgpuBufferRelease(g_host.uniform_buf);
    if (g_host.basepass_ao_pipeline) g_api.wgpuRenderPipelineRelease(g_host.basepass_ao_pipeline);
    if (g_host.ssao_pipeline) g_api.wgpuRenderPipelineRelease(g_host.ssao_pipeline);
    if (g_host.ssao_setup_pipeline) g_api.wgpuRenderPipelineRelease(g_host.ssao_setup_pipeline);
    if (g_host.downsample_pipeline) g_api.wgpuRenderPipelineRelease(g_host.downsample_pipeline);
    if (g_host.bloom_setup_pipeline) g_api.wgpuRenderPipelineRelease(g_host.bloom_setup_pipeline);
    if (g_host.fxaa_pipeline) g_api.wgpuRenderPipelineRelease(g_host.fxaa_pipeline);
    if (g_host.atmo_fog_pipeline) g_api.wgpuRenderPipelineRelease(g_host.atmo_fog_pipeline);
    if (g_host.shadow_proj_min_pipeline) g_api.wgpuRenderPipelineRelease(g_host.shadow_proj_min_pipeline);
    if (g_host.shadow_proj_pipeline) g_api.wgpuRenderPipelineRelease(g_host.shadow_proj_pipeline);
    if (g_host.tonemap_preview_pipeline) g_api.wgpuRenderPipelineRelease(g_host.tonemap_preview_pipeline);
    if (g_host.tonemap_pipeline) g_api.wgpuRenderPipelineRelease(g_host.tonemap_pipeline);
    if (g_host.def_light_pipeline) g_api.wgpuRenderPipelineRelease(g_host.def_light_pipeline);
    if (g_host.skylight_pipeline) g_api.wgpuRenderPipelineRelease(g_host.skylight_pipeline);
    if (g_host.basepass_ao_cb0) g_api.wgpuBufferRelease(g_host.basepass_ao_cb0);
    if (g_host.ssao_cb1) g_api.wgpuBufferRelease(g_host.ssao_cb1);
    if (g_host.ssao_cb0) g_api.wgpuBufferRelease(g_host.ssao_cb0);
    if (g_host.ssao_setup_cb1) g_api.wgpuBufferRelease(g_host.ssao_setup_cb1);
    if (g_host.ssao_setup_cb0) g_api.wgpuBufferRelease(g_host.ssao_setup_cb0);
    for (uint32_t i = 0; i < 2u; i++) if (g_host.downsample_cb0[i]) g_api.wgpuBufferRelease(g_host.downsample_cb0[i]);
    if (g_host.bloom_setup_cb0) g_api.wgpuBufferRelease(g_host.bloom_setup_cb0);
    if (g_host.fxaa_cb0) g_api.wgpuBufferRelease(g_host.fxaa_cb0);
    if (g_host.atmo_fog_cb1) g_api.wgpuBufferRelease(g_host.atmo_fog_cb1);
    if (g_host.atmo_fog_cb0) g_api.wgpuBufferRelease(g_host.atmo_fog_cb0);
    if (g_host.shadow_proj_cb1) g_api.wgpuBufferRelease(g_host.shadow_proj_cb1);
    for (uint32_t i = 0; i < SHADOW_CASCADES; i++) if (g_host.shadow_proj_cb0[i]) g_api.wgpuBufferRelease(g_host.shadow_proj_cb0[i]);
    if (g_host.tonemap_cb1) g_api.wgpuBufferRelease(g_host.tonemap_cb1);
    if (g_host.tonemap_cb0) g_api.wgpuBufferRelease(g_host.tonemap_cb0);
    if (g_host.def_light_cb1) g_api.wgpuBufferRelease(g_host.def_light_cb1);
    if (g_host.def_light_cb0) g_api.wgpuBufferRelease(g_host.def_light_cb0);
    if (g_host.skylight_cb1) g_api.wgpuBufferRelease(g_host.skylight_cb1);
    if (g_host.skylight_cb0) g_api.wgpuBufferRelease(g_host.skylight_cb0);
    if (g_host.ssao_rand_view) g_api.wgpuTextureViewRelease(g_host.ssao_rand_view);
    if (g_host.ssao_rand_tex) g_api.wgpuTextureRelease(g_host.ssao_rand_tex);
    if (g_host.atmo_inscatter_view) g_api.wgpuTextureViewRelease(g_host.atmo_inscatter_view);
    if (g_host.atmo_inscatter_tex) g_api.wgpuTextureRelease(g_host.atmo_inscatter_tex);
    if (g_host.atmo_irrad_view) g_api.wgpuTextureViewRelease(g_host.atmo_irrad_view);
    if (g_host.atmo_irrad_tex) g_api.wgpuTextureRelease(g_host.atmo_irrad_tex);
    if (g_host.atmo_trans_view) g_api.wgpuTextureViewRelease(g_host.atmo_trans_view);
    if (g_host.atmo_trans_tex) g_api.wgpuTextureRelease(g_host.atmo_trans_tex);
    if (g_host.lut_3d_view) g_api.wgpuTextureViewRelease(g_host.lut_3d_view);
    if (g_host.lut_3d_tex) g_api.wgpuTextureRelease(g_host.lut_3d_tex);
    if (g_host.basepass_ao_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.basepass_ao_pipe_layout);
    if (g_host.ssao_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.ssao_pipe_layout);
    if (g_host.ssao_setup_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.ssao_setup_pipe_layout);
    if (g_host.downsample_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.downsample_pipe_layout);
    if (g_host.bloom_setup_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.bloom_setup_pipe_layout);
    if (g_host.fxaa_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.fxaa_pipe_layout);
    if (g_host.atmo_fog_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.atmo_fog_pipe_layout);
    if (g_host.shadow_proj_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.shadow_proj_pipe_layout);
    if (g_host.tonemap_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.tonemap_pipe_layout);
    if (g_host.def_light_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.def_light_pipe_layout);
    if (g_host.skylight_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.skylight_pipe_layout);
    if (g_host.ocean_extra_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.ocean_extra_bgl);
    if (g_host.basepass_ao_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.basepass_ao_bgl);
    if (g_host.ssao_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.ssao_bgl);
    if (g_host.ssao_setup_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.ssao_setup_bgl);
    if (g_host.downsample_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.downsample_bgl);
    if (g_host.bloom_setup_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.bloom_setup_bgl);
    if (g_host.fxaa_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.fxaa_bgl);
    if (g_host.atmo_fog_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.atmo_fog_bgl);
    if (g_host.shadow_proj_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.shadow_proj_bgl);
    if (g_host.tonemap_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.tonemap_bgl);
    if (g_host.def_light_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.def_light_bgl);
    if (g_host.skylight_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.skylight_bgl);
    if (g_host.basepass_ao_shader) g_api.wgpuShaderModuleRelease(g_host.basepass_ao_shader);
    if (g_host.sky_clouds_pipeline) g_api.wgpuRenderPipelineRelease(g_host.sky_clouds_pipeline);
    if (g_host.sky_clouds_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.sky_clouds_pipe_layout);
    if (g_host.sky_clouds_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.sky_clouds_bgl);
    if (g_host.sky_clouds_shader) g_api.wgpuShaderModuleRelease(g_host.sky_clouds_shader);
    if (g_host.sky_clouds_cb) g_api.wgpuBufferRelease(g_host.sky_clouds_cb);
    if (g_host.sky_clouds_view) g_api.wgpuTextureViewRelease(g_host.sky_clouds_view);
    if (g_host.sky_clouds_tex) g_api.wgpuTextureRelease(g_host.sky_clouds_tex);
    if (g_host.ssao_shader) g_api.wgpuShaderModuleRelease(g_host.ssao_shader);
    if (g_host.ssao_setup_shader) g_api.wgpuShaderModuleRelease(g_host.ssao_setup_shader);
    if (g_host.downsample_shader) g_api.wgpuShaderModuleRelease(g_host.downsample_shader);
    if (g_host.bloom_setup_shader) g_api.wgpuShaderModuleRelease(g_host.bloom_setup_shader);
    if (g_host.fxaa_shader) g_api.wgpuShaderModuleRelease(g_host.fxaa_shader);
    if (g_host.atmo_fog_shader) g_api.wgpuShaderModuleRelease(g_host.atmo_fog_shader);
    if (g_host.shadow_proj_shader) g_api.wgpuShaderModuleRelease(g_host.shadow_proj_shader);
    if (g_host.tonemap_shader) g_api.wgpuShaderModuleRelease(g_host.tonemap_shader);
    if (g_host.def_light_shader) g_api.wgpuShaderModuleRelease(g_host.def_light_shader);
    if (g_host.skylight_shader) g_api.wgpuShaderModuleRelease(g_host.skylight_shader);
    if (g_host.umg_panel_bg_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_panel_bg_pipeline);
    if (g_host.umg_border_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_border_pipeline);
    if (g_host.umg_font_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_font_pipeline);
    if (g_host.umg_sdf_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_sdf_pipeline);
    if (g_host.umg_pipeline) g_api.wgpuRenderPipelineRelease(g_host.umg_pipeline);
    if (g_host.translucent_fx_pipeline) g_api.wgpuRenderPipelineRelease(g_host.translucent_fx_pipeline);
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

/* Rebuilds Ocean @group(2) bind group for real cooked causticsmask_2k, underwater_reflection_rgbm & waterfoam.
 * @derived PrimalEarth/Environment/water/causticsmask_2k.uasset, PrimalEarth/Environment/water/underwater_reflection_rgbm.uasset, PrimalEarth/Effects/textures/water/waterfoam.uasset */
static int32_t rebuild_ocean_extra_bg(void) {
    if (!g_host.device || !g_host.ocean_extra_bgl || !g_host.linear_sampler || !g_host.default_black_view || !g_host.default_white_view) return 0;
    if (g_host.ocean_extra_bg) { g_api.wgpuBindGroupRelease(g_host.ocean_extra_bg); g_host.ocean_extra_bg = NULL; }
    WGPUBindGroupEntry oe[4] = {
        WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
    };
    oe[0].binding = 0; oe[0].textureView = g_host.ocean_caustics_view ? g_host.ocean_caustics_view : g_host.default_black_view;
    oe[1].binding = 1; oe[1].textureView = g_host.ocean_refl_view ? g_host.ocean_refl_view : g_host.default_black_view;
    oe[2].binding = 2; oe[2].textureView = g_host.ocean_foam_view ? g_host.ocean_foam_view : g_host.default_black_view;
    oe[3].binding = 3; oe[3].sampler = g_host.linear_sampler;
    WGPUBindGroupDescriptor obgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    obgd.layout = g_host.ocean_extra_bgl; obgd.entryCount = 4; obgd.entries = oe;
    g_host.ocean_extra_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &obgd);
    return g_host.ocean_extra_bg ? 0 : -1;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmosphereTransmittancePS, FAtmosphereIrradiance1PS,
 *          FAtmosphereInscatter1PS, FAtmosphereCopyInscatter1PS
 * Disk cache path for verbatim GPU-precomputed Bruneton atmosphere LUTs (invalidated by GlobalShaderCache size). */
static int build_atmo_lut_cache_path(char *out, size_t cap, const char *gsc_path, uint64_t *out_gsc_size) {
    FILE *fp = fopen(gsc_path, "rb");
    if (!fp) return -1;
    fseek(fp, 0, SEEK_END);
    long sz = ftell(fp);
    fclose(fp);
    if (sz <= 0) return -1;
    *out_gsc_size = (uint64_t)sz;
#ifdef _WIN32
    const char *base = getenv("LOCALAPPDATA");
    if (!base || !base[0]) base = getenv("TEMP");
    if (!base || !base[0]) return -1;
    char dir[1024];
    snprintf(dir, sizeof(dir), "%s\\OpenARK\\cache", base);
    ark_mkdir_p(dir);
    snprintf(out, cap, "%s\\atmo_luts_v1.bin", dir);
#else
    const char *base = getenv("HOME");
    if (!base || !base[0]) base = "/tmp";
    char dir[1024];
    snprintf(dir, sizeof(dir), "%s/.cache/openark", base);
    ark_mkdir_p(dir);
    snprintf(out, cap, "%s/atmo_luts_v1.bin", dir);
#endif
    return 0;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmosphereTransmittancePS, FAtmosphereIrradiance1PS,
 *          FAtmosphereInscatter1PS, FAtmosphereCopyInscatter1PS
 * Reads back one RGBA16Float texture from GPU into a contiguous host buffer for verbatim LUT caching. */
static int readback_rgba16f_tex(WGPUTexture tex, uint32_t w, uint32_t h, uint32_t d, uint8_t *dst) {
    uint32_t row_bytes = w * 8u;
    uint32_t bpr = align256(row_bytes);
    uint64_t total_rb = (uint64_t)bpr * (uint64_t)h * (uint64_t)d;
    WGPUBufferDescriptor rbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    rbd.size = total_rb;
    rbd.usage = WGPUBufferUsage_CopyDst | WGPUBufferUsage_MapRead;
    WGPUBuffer rb = g_api.wgpuDeviceCreateBuffer(g_host.device, &rbd);
    if (!rb) return -1;
    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
    WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    src.texture = tex; src.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferInfo db = WGPU_TEXEL_COPY_BUFFER_INFO_INIT;
    db.buffer = rb; db.layout.bytesPerRow = bpr; db.layout.rowsPerImage = h;
    WGPUExtent3D ext = { w, h, d };
    g_api.wgpuCommandEncoderCopyTextureToBuffer(enc, &src, &db, &ext);
    WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL);
    g_api.wgpuCommandEncoderRelease(enc);
    g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd);
    g_api.wgpuCommandBufferRelease(cmd);
    MapReq mreq = { -1, 0 };
    WGPUBufferMapCallbackInfo mcb = WGPU_BUFFER_MAP_CALLBACK_INFO_INIT;
    mcb.mode = WGPUCallbackMode_AllowSpontaneous; mcb.callback = on_map; mcb.userdata1 = &mreq;
    g_api.wgpuBufferMapAsync(rb, WGPUMapMode_Read, 0, (size_t)total_rb, mcb);
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    int rc = -2;
    if (mreq.done && mreq.status == 0) {
        const uint8_t *mapped = (const uint8_t *)g_api.wgpuBufferGetConstMappedRange(rb, 0, (size_t)total_rb);
        if (mapped) {
            for (uint32_t z = 0; z < d; z++) {
                for (uint32_t y = 0; y < h; y++) {
                    memcpy(
                        dst + ((size_t)z * (size_t)h + (size_t)y) * (size_t)row_bytes,
                        mapped + ((size_t)z * (size_t)h + (size_t)y) * (size_t)bpr,
                        (size_t)row_bytes
                    );
                }
            }
            rc = 0;
        }
        g_api.wgpuBufferUnmap(rb);
    }
    g_api.wgpuBufferRelease(rb);
    return rc;
}

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FAtmosphereTransmittancePS, FAtmosphereIrradiance1PS,
 *          FAtmosphereInscatter1PS, FAtmosphereCopyInscatter1PS
 * Runs Wildcard's real UE 4.5 Bruneton precompute DXBC shaders once (and caches the verbatim
 * GPU-computed RGBA16F LUTs on disk keyed by GlobalShaderCache size for fast <5ms reloads). */
static void precompute_ue4_atmosphere_luts(const char *gsc_path) {
    if (!g_host.device || !g_host.queue || !g_host.clamp_sampler || !gsc_path) return;
    const size_t sz_trans = (size_t)256u * 64u * 8u;
    const size_t sz_irrad = (size_t)64u * 16u * 8u;
    const size_t sz_insc  = (size_t)256u * 128u * 32u * 8u;
    const size_t sz_total = 16u + sz_trans + sz_irrad + sz_insc;
    char cache_path[1280] = {0};
    uint64_t gsc_size = 0;
    int have_cache_path = (build_atmo_lut_cache_path(cache_path, sizeof(cache_path), gsc_path, &gsc_size) == 0);

    if (have_cache_path) {
        FILE *cf = fopen(cache_path, "rb");
        if (cf) {
            uint8_t hdr[16];
            if (fread(hdr, 1, 16, cf) == 16 && memcmp(hdr, "ALUT0001", 8) == 0) {
                uint64_t saved_sz = 0;
                memcpy(&saved_sz, hdr + 8, 8);
                if (saved_sz == gsc_size) {
                    uint8_t *blob = (uint8_t *)malloc(sz_trans + sz_irrad + sz_insc);
                    if (blob && fread(blob, 1, sz_trans + sz_irrad + sz_insc, cf) == sz_trans + sz_irrad + sz_insc) {
                        fclose(cf);
                        WGPUTextureDescriptor td2 = WGPU_TEXTURE_DESCRIPTOR_INIT;
                        td2.mipLevelCount = 1; td2.sampleCount = 1; td2.dimension = WGPUTextureDimension_2D;
                        td2.format = WGPUTextureFormat_RGBA16Float;
                        td2.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
                        td2.size = (WGPUExtent3D){ 256, 64, 1 };
                        g_host.atmo_trans_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
                        g_host.atmo_trans_view = g_host.atmo_trans_tex ? g_api.wgpuTextureCreateView(g_host.atmo_trans_tex, NULL) : NULL;
                        td2.size = (WGPUExtent3D){ 64, 16, 1 };
                        g_host.atmo_irrad_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
                        g_host.atmo_irrad_view = g_host.atmo_irrad_tex ? g_api.wgpuTextureCreateView(g_host.atmo_irrad_tex, NULL) : NULL;
                        WGPUTextureDescriptor td3 = WGPU_TEXTURE_DESCRIPTOR_INIT;
                        td3.size = (WGPUExtent3D){ 256, 128, 32 }; td3.mipLevelCount = 1; td3.sampleCount = 1;
                        td3.dimension = WGPUTextureDimension_3D; td3.format = WGPUTextureFormat_RGBA16Float;
                        td3.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
                        g_host.atmo_inscatter_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
                        WGPUTextureViewDescriptor tv3 = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
                        tv3.dimension = WGPUTextureViewDimension_3D; tv3.format = WGPUTextureFormat_RGBA16Float;
                        tv3.mipLevelCount = 1; tv3.arrayLayerCount = 1;
                        g_host.atmo_inscatter_view = g_host.atmo_inscatter_tex ? g_api.wgpuTextureCreateView(g_host.atmo_inscatter_tex, &tv3) : NULL;
                        if (g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view) {
                            WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
                            WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
                            dst.aspect = WGPUTextureAspect_All;
                            dst.texture = g_host.atmo_trans_tex; lay.bytesPerRow = 256u * 8u; lay.rowsPerImage = 64u;
                            WGPUExtent3D e1 = { 256, 64, 1 };
                            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, blob, sz_trans, &lay, &e1);
                            dst.texture = g_host.atmo_irrad_tex; lay.bytesPerRow = 64u * 8u; lay.rowsPerImage = 16u;
                            WGPUExtent3D e2 = { 64, 16, 1 };
                            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, blob + sz_trans, sz_irrad, &lay, &e2);
                            dst.texture = g_host.atmo_inscatter_tex; lay.bytesPerRow = 256u * 8u; lay.rowsPerImage = 128u;
                            WGPUExtent3D e3 = { 256, 128, 32 };
                            g_api.wgpuQueueWriteTexture(g_host.queue, &dst, blob + sz_trans + sz_irrad, sz_insc, &lay, &e3);
                            free(blob);
                            g_host.atmo_luts_ready = 1u;
                            return;
                        }
                    }
                    if (blob) free(blob);
                }
            }
            fclose(cf);
        }
    }
    (void)sz_total;

    static const char *pre_vs2 =
        "@vertex fn vs_pre2(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
        "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
        "  let xy = p[vid];\n"
        "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
        "  var o: DxbcIn;\n"
        "  o.in0 = vec4<f32>(uv, 0.0, 1.0);\n"
        "  o.in1 = vec4<f32>(xy, 0.0, 1.0);\n"
        "  return o;\n"
        "}\n";
    static const char *pre_vs3 =
        "@vertex fn vs_pre3(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
        "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
        "  let xy = p[vid];\n"
        "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
        "  var o: DxbcIn;\n"
        "  o.in0 = vec4<f32>(uv, 0.0, 1.0);\n"
        "  o.in1 = vec4<f32>(xy, 0.0, 1.0);\n"
        "  o.in2 = vec4<f32>(0.0, 0.0, 0.0, 0.0);\n"
        "  return o;\n"
        "}\n";
    const char *names[4] = {
        "FAtmosphereTransmittancePS",
        "FAtmosphereIrradiance1PS",
        "FAtmosphereInscatter1PS",
        "FAtmosphereCopyInscatter1PS"
    };
    WGPUShaderModule mods[4] = { NULL, NULL, NULL, NULL };
    for (int i = 0; i < 4; i++) {
        uint8_t *dx = NULL; size_t dx_len = 0;
        if (ark_dxbc_find_in_global_cache(gsc_path, names[i], &dx, &dx_len) != 0) continue;
        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_pre";
        char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
        if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
            const char *vs = (i < 2) ? pre_vs2 : pre_vs3;
            size_t tot = strlen(ps) + strlen(vs) + 8u;
            char *comb = (char *)malloc(tot);
            if (comb) {
                snprintf(comb, tot, "%s\n%s", ps, vs);
                WGPUShaderSourceWGSL sw = WGPU_SHADER_SOURCE_WGSL_INIT; sw.code = sv(comb);
                WGPUShaderModuleDescriptor sm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; sm.nextInChain = &sw.chain;
                mods[i] = g_api.wgpuDeviceCreateShaderModule(g_host.device, &sm);
                free(comb);
            }
            free(ps);
        }
        free(dx);
    }
    if (!mods[0] || !mods[1] || !mods[2] || !mods[3]) {
        for (int i = 0; i < 4; i++) if (mods[i]) g_api.wgpuShaderModuleRelease(mods[i]);
        return;
    }

    /* Create permanent atmosphere LUT textures */
    WGPUTextureDescriptor td2 = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td2.mipLevelCount = 1; td2.sampleCount = 1; td2.dimension = WGPUTextureDimension_2D;
    td2.format = WGPUTextureFormat_RGBA16Float;
    td2.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopySrc;
    td2.size = (WGPUExtent3D){ 256, 64, 1 };
    g_host.atmo_trans_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    g_host.atmo_trans_view = g_host.atmo_trans_tex ? g_api.wgpuTextureCreateView(g_host.atmo_trans_tex, NULL) : NULL;
    td2.size = (WGPUExtent3D){ 64, 16, 1 };
    g_host.atmo_irrad_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    g_host.atmo_irrad_view = g_host.atmo_irrad_tex ? g_api.wgpuTextureCreateView(g_host.atmo_irrad_tex, NULL) : NULL;

    WGPUTextureDescriptor td3 = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td3.size = (WGPUExtent3D){ 256, 128, 32 }; td3.mipLevelCount = 1; td3.sampleCount = 1;
    td3.dimension = WGPUTextureDimension_3D; td3.format = WGPUTextureFormat_RGBA16Float;
    td3.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst | WGPUTextureUsage_CopySrc;
    g_host.atmo_inscatter_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTextureViewDescriptor tv3 = WGPU_TEXTURE_VIEW_DESCRIPTOR_INIT;
    tv3.dimension = WGPUTextureViewDimension_3D; tv3.format = WGPUTextureFormat_RGBA16Float;
    tv3.mipLevelCount = 1; tv3.arrayLayerCount = 1;
    g_host.atmo_inscatter_view = g_host.atmo_inscatter_tex ? g_api.wgpuTextureCreateView(g_host.atmo_inscatter_tex, &tv3) : NULL;

    /* Scratch 3D delta_sr / delta_sm + 2D slice targets */
    WGPUTexture dsr_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTexture dsm_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td3);
    WGPUTextureView dsr_view = dsr_tex ? g_api.wgpuTextureCreateView(dsr_tex, &tv3) : NULL;
    WGPUTextureView dsm_view = dsm_tex ? g_api.wgpuTextureCreateView(dsm_tex, &tv3) : NULL;
    td2.size = (WGPUExtent3D){ 256, 128, 1 };
    WGPUTexture sl0_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    WGPUTexture sl1_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td2);
    WGPUTextureView sl0_view = sl0_tex ? g_api.wgpuTextureCreateView(sl0_tex, NULL) : NULL;
    WGPUTextureView sl1_view = sl1_tex ? g_api.wgpuTextureCreateView(sl1_tex, NULL) : NULL;

    /* Shared uniform buffers for Bruneton precompute */
    WGPUBufferDescriptor bdu = WGPU_BUFFER_DESCRIPTOR_INIT; bdu.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    bdu.size = 109u * 16u; WGPUBuffer cb_view = g_api.wgpuDeviceCreateBuffer(g_host.device, &bdu);
    bdu.size = 3u * 16u;   WGPUBuffer cb_slice = g_api.wgpuDeviceCreateBuffer(g_host.device, &bdu);
    float vbuf[109 * 4]; memset(vbuf, 0, sizeof(vbuf));
    vbuf[106 * 4 + 3] = 8.0f; /* Rayleigh scale height HR = 8.0 km */
    uint32_t alt_n = 32u; memcpy(&vbuf[108 * 4 + 0], &alt_n, 4u);
    g_api.wgpuQueueWriteBuffer(g_host.queue, cb_view, 0, vbuf, sizeof(vbuf));

    /* 1. FAtmosphereTransmittancePS (cb0=107 -> 256x64) */
    WGPUColorTargetState ct1 = WGPU_COLOR_TARGET_STATE_INIT; ct1.format = WGPUTextureFormat_RGBA16Float; ct1.writeMask = WGPUColorWriteMask_All;
    WGPUColorTargetState ct2[2] = { ct1, ct1 };
    {
        WGPUBindGroupLayoutEntry e0 = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
        e0.binding = 0; e0.visibility = WGPUShaderStage_Fragment; e0.buffer.type = WGPUBufferBindingType_Uniform;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 1; bd.entries = &e0;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayoutDescriptor pd = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pd.bindGroupLayoutCount = 1; pd.bindGroupLayouts = &bgl;
        WGPUPipelineLayout pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pd);
        WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT; fs.module = mods[0]; fs.entryPoint = sv("fs_pre"); fs.targetCount = 1; fs.targets = &ct1;
        WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        rp.layout = pl; rp.vertex.module = mods[0]; rp.vertex.entryPoint = sv("vs_pre2");
        rp.primitive.topology = WGPUPrimitiveTopology_TriangleList; rp.primitive.frontFace = WGPUFrontFace_CCW; rp.primitive.cullMode = WGPUCullMode_None;
        rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
        WGPURenderPipeline pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
        WGPUBindGroupEntry be = WGPU_BIND_GROUP_ENTRY_INIT; be.binding = 0; be.buffer = cb_view; be.size = 107u * 16u;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 1; bgd.entries = &be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.atmo_trans_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
        WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
        g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }
    /* 2. FAtmosphereIrradiance1PS (t0=trans -> 64x16) */
    {
        WGPUBindGroupLayoutEntry e[2] = { WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT };
        e[0].binding = 16; e[0].visibility = WGPUShaderStage_Fragment; e[0].sampler.type = WGPUSamplerBindingType_Filtering;
        e[1].binding = 32; e[1].visibility = WGPUShaderStage_Fragment; e[1].texture.sampleType = WGPUTextureSampleType_Float; e[1].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 2; bd.entries = e;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayoutDescriptor pd = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pd.bindGroupLayoutCount = 1; pd.bindGroupLayouts = &bgl;
        WGPUPipelineLayout pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pd);
        WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT; fs.module = mods[1]; fs.entryPoint = sv("fs_pre"); fs.targetCount = 1; fs.targets = &ct1;
        WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        rp.layout = pl; rp.vertex.module = mods[1]; rp.vertex.entryPoint = sv("vs_pre2");
        rp.primitive.topology = WGPUPrimitiveTopology_TriangleList; rp.primitive.frontFace = WGPUFrontFace_CCW; rp.primitive.cullMode = WGPUCullMode_None;
        rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
        WGPURenderPipeline pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
        WGPUBindGroupEntry be[2] = { WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT };
        be[0].binding = 16; be[0].sampler = g_host.clamp_sampler;
        be[1].binding = 32; be[1].textureView = g_host.atmo_trans_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 2; bgd.entries = be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
        WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = g_host.atmo_irrad_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
        WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
        g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
        WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
        g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }
    /* 3. FAtmosphereInscatter1PS (32 Z-slices -> dsr_tex & dsm_tex) */
    {
        WGPUBindGroupLayoutEntry e[4] = {
            WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
            WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT
        };
        e[0].binding = 0;  e[0].visibility = WGPUShaderStage_Fragment; e[0].buffer.type = WGPUBufferBindingType_Uniform;
        e[1].binding = 1;  e[1].visibility = WGPUShaderStage_Fragment; e[1].buffer.type = WGPUBufferBindingType_Uniform;
        e[2].binding = 16; e[2].visibility = WGPUShaderStage_Fragment; e[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e[3].binding = 32; e[3].visibility = WGPUShaderStage_Fragment; e[3].texture.sampleType = WGPUTextureSampleType_Float; e[3].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 4; bd.entries = e;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayoutDescriptor pd = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pd.bindGroupLayoutCount = 1; pd.bindGroupLayouts = &bgl;
        WGPUPipelineLayout pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pd);
        WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT; fs.module = mods[2]; fs.entryPoint = sv("fs_pre"); fs.targetCount = 2; fs.targets = ct2;
        WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        rp.layout = pl; rp.vertex.module = mods[2]; rp.vertex.entryPoint = sv("vs_pre3");
        rp.primitive.topology = WGPUPrimitiveTopology_TriangleList; rp.primitive.frontFace = WGPUFrontFace_CCW; rp.primitive.cullMode = WGPUCullMode_None;
        rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
        WGPURenderPipeline pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
        WGPUBindGroupEntry be[4] = {
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT
        };
        be[0].binding = 0;  be[0].buffer = cb_slice; be[0].size = 3u * 16u;
        be[1].binding = 1;  be[1].buffer = cb_view;  be[1].size = 107u * 16u;
        be[2].binding = 16; be[2].sampler = g_host.clamp_sampler;
        be[3].binding = 32; be[3].textureView = g_host.atmo_trans_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 4; bgd.entries = be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        for (uint32_t z = 0; z < 32u; z++) {
            float t = (float)z / 31.0f;
            float r = sqrtf(6360.0f * 6360.0f + t * t * (6430.0f * 6430.0f - 6360.0f * 6360.0f));
            if (z == 0u) r += 0.01f; else if (z == 31u) r -= 0.001f;
            float dmin = 6430.0f - r;
            float dmax = sqrtf(r * r - 6360.0f * 6360.0f) + sqrtf(6430.0f * 6430.0f - 6360.0f * 6360.0f);
            float dminp = r - 6360.0f;
            float dmaxp = sqrtf(r * r - 6360.0f * 6360.0f);
            float sb[12] = { 0.0f, 0.0f, 0.0f, 0.0f, dmin, dmax, dminp, dmaxp, r, 0.0f, 0.0f, 0.0f };
            int32_t zi = (int32_t)z; memcpy(&sb[9], &zi, 4u);
            g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
            WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
            WGPURenderPassColorAttachment cas[2] = { WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT };
            cas[0].view = sl0_view; cas[0].loadOp = WGPULoadOp_Clear; cas[0].storeOp = WGPUStoreOp_Store;
            cas[1].view = sl1_view; cas[1].loadOp = WGPULoadOp_Clear; cas[1].storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 2; rpd.colorAttachments = cas;
            WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
            g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
            WGPUTexelCopyTextureInfo s0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s0.texture = sl0_tex; s0.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo d0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d0.texture = dsr_tex; d0.origin = (WGPUOrigin3D){ 0, 0, z }; d0.aspect = WGPUTextureAspect_All;
            WGPUExtent3D ext = { 256, 128, 1 };
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s0, &d0, &ext);
            WGPUTexelCopyTextureInfo s1 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s1.texture = sl1_tex; s1.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo d1 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d1.texture = dsm_tex; d1.origin = (WGPUOrigin3D){ 0, 0, z }; d1.aspect = WGPUTextureAspect_All;
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s1, &d1, &ext);
            WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
            g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        }
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }
    /* 4. FAtmosphereCopyInscatter1PS (32 Z-slices -> atmo_inscatter_tex) */
    {
        WGPUBindGroupLayoutEntry e[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; e[k] = init; e[k].visibility = WGPUShaderStage_Fragment; }
        e[0].binding = 0;  e[0].buffer.type = WGPUBufferBindingType_Uniform;
        e[1].binding = 1;  e[1].buffer.type = WGPUBufferBindingType_Uniform;
        e[2].binding = 16; e[2].sampler.type = WGPUSamplerBindingType_Filtering;
        e[3].binding = 17; e[3].sampler.type = WGPUSamplerBindingType_Filtering;
        e[4].binding = 32; e[4].texture.sampleType = WGPUTextureSampleType_Float; e[4].texture.viewDimension = WGPUTextureViewDimension_3D;
        e[5].binding = 33; e[5].texture.sampleType = WGPUTextureSampleType_Float; e[5].texture.viewDimension = WGPUTextureViewDimension_3D;
        WGPUBindGroupLayoutDescriptor bd = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bd.entryCount = 6; bd.entries = e;
        WGPUBindGroupLayout bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bd);
        WGPUPipelineLayoutDescriptor pd = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; pd.bindGroupLayoutCount = 1; pd.bindGroupLayouts = &bgl;
        WGPUPipelineLayout pl = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pd);
        WGPUFragmentState fs = WGPU_FRAGMENT_STATE_INIT; fs.module = mods[3]; fs.entryPoint = sv("fs_pre"); fs.targetCount = 1; fs.targets = &ct1;
        WGPURenderPipelineDescriptor rp = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        rp.layout = pl; rp.vertex.module = mods[3]; rp.vertex.entryPoint = sv("vs_pre3");
        rp.primitive.topology = WGPUPrimitiveTopology_TriangleList; rp.primitive.frontFace = WGPUFrontFace_CCW; rp.primitive.cullMode = WGPUCullMode_None;
        rp.multisample.count = 1; rp.multisample.mask = 0xFFFFFFFFu; rp.fragment = &fs;
        WGPURenderPipeline pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &rp);
        WGPUBindGroupEntry be[6];
        for (int k = 0; k < 6; k++) { WGPUBindGroupEntry init = WGPU_BIND_GROUP_ENTRY_INIT; be[k] = init; }
        be[0].binding = 0;  be[0].buffer = cb_slice; be[0].size = 3u * 16u;
        be[1].binding = 1;  be[1].buffer = cb_view;  be[1].size = 109u * 16u;
        be[2].binding = 16; be[2].sampler = g_host.clamp_sampler;
        be[3].binding = 17; be[3].sampler = g_host.clamp_sampler;
        be[4].binding = 32; be[4].textureView = dsr_view;
        be[5].binding = 33; be[5].textureView = dsm_view;
        WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT; bgd.layout = bgl; bgd.entryCount = 6; bgd.entries = be;
        WGPUBindGroup bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
        for (uint32_t z = 0; z < 32u; z++) {
            float sb[12] = { 0.0f };
            int32_t zi = (int32_t)z; memcpy(&sb[9], &zi, 4u);
            g_api.wgpuQueueWriteBuffer(g_host.queue, cb_slice, 0, sb, sizeof(sb));
            WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
            WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT; ca.view = sl0_view; ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; rpd.colorAttachmentCount = 1; rpd.colorAttachments = &ca;
            WGPURenderPassEncoder p = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
            g_api.wgpuRenderPassEncoderSetPipeline(p, pipe); g_api.wgpuRenderPassEncoderSetBindGroup(p, 0, bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(p, 3, 1, 0, 0);
            g_api.wgpuRenderPassEncoderEnd(p); g_api.wgpuRenderPassEncoderRelease(p);
            WGPUTexelCopyTextureInfo s0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; s0.texture = sl0_tex; s0.aspect = WGPUTextureAspect_All;
            WGPUTexelCopyTextureInfo d0 = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT; d0.texture = g_host.atmo_inscatter_tex; d0.origin = (WGPUOrigin3D){ 0, 0, z }; d0.aspect = WGPUTextureAspect_All;
            WGPUExtent3D ext = { 256, 128, 1 };
            g_api.wgpuCommandEncoderCopyTextureToTexture(enc, &s0, &d0, &ext);
            WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL); g_api.wgpuCommandEncoderRelease(enc);
            g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd); g_api.wgpuCommandBufferRelease(cmd);
        }
        g_api.wgpuBindGroupRelease(bg); g_api.wgpuRenderPipelineRelease(pipe); g_api.wgpuPipelineLayoutRelease(pl); g_api.wgpuBindGroupLayoutRelease(bgl);
    }

    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    g_api.wgpuBufferRelease(cb_view); g_api.wgpuBufferRelease(cb_slice);
    if (sl0_view) g_api.wgpuTextureViewRelease(sl0_view);
    if (sl1_view) g_api.wgpuTextureViewRelease(sl1_view);
    if (sl0_tex) g_api.wgpuTextureRelease(sl0_tex);
    if (sl1_tex) g_api.wgpuTextureRelease(sl1_tex);
    if (dsr_view) g_api.wgpuTextureViewRelease(dsr_view);
    if (dsm_view) g_api.wgpuTextureViewRelease(dsm_view);
    if (dsr_tex) g_api.wgpuTextureRelease(dsr_tex);
    if (dsm_tex) g_api.wgpuTextureRelease(dsm_tex);
    for (int i = 0; i < 4; i++) g_api.wgpuShaderModuleRelease(mods[i]);
    g_host.atmo_luts_ready = (g_host.atmo_trans_view && g_host.atmo_irrad_view && g_host.atmo_inscatter_view) ? 1u : 0u;
    if (g_host.atmo_luts_ready) {
        if (have_cache_path) {
            uint8_t *blob = (uint8_t *)malloc(sz_trans + sz_irrad + sz_insc);
            if (blob) {
                if (readback_rgba16f_tex(g_host.atmo_trans_tex, 256, 64, 1, blob) == 0 &&
                    readback_rgba16f_tex(g_host.atmo_irrad_tex, 64, 16, 1, blob + sz_trans) == 0 &&
                    readback_rgba16f_tex(g_host.atmo_inscatter_tex, 256, 128, 32, blob + sz_trans + sz_irrad) == 0) {
                    FILE *wf = fopen(cache_path, "wb");
                    if (wf) {
                        uint8_t hdr[16];
                        memcpy(hdr, "ALUT0001", 8);
                        memcpy(hdr + 8, &gsc_size, 8);
                        fwrite(hdr, 1, 16, wf);
                        fwrite(blob, 1, sz_trans + sz_irrad + sz_insc, wf);
                        fclose(wf);
                    }
                }
                free(blob);
            }
        }
        fprintf(stderr, "[DXBC->WGSL] precomputed UE 4.5 Bruneton Atmosphere LUTs (256x64 Transmittance, 64x16 Irradiance, 256x128x32 Inscatter)\n");
    }
}

/* @derived FPlatformTime::Seconds (ShooterGame.pdb) */
static double prof_now_ms(void) {
#ifdef _WIN32
    static LARGE_INTEGER freq = {0};
    if (freq.QuadPart == 0) QueryPerformanceFrequency(&freq);
    LARGE_INTEGER now; QueryPerformanceCounter(&now);
    return (double)now.QuadPart * 1000.0 / (double)freq.QuadPart;
#else
    return 0.0;
#endif
}

/* @derived FD3D11DynamicRHI::Init / FDeferredShadingSceneRenderer (ShooterGame.pdb) */
int32_t ark_wgpu_init_opts(uint32_t width, uint32_t height, uint32_t init_flags) {
    const int prof = (getenv("OPENARK_PROFILE_INIT") != NULL);
    double t0 = prof ? prof_now_ms() : 0.0;
    int lrc = load_wgpu_api();
    if (lrc != 0) return lrc;
    double t1 = prof ? prof_now_ms() : 0.0;
    ark_wgpu_shutdown();
    if (width == 0 || height == 0) return -1;
    const uint32_t skip_ui = (init_flags & 1u) ? 1u : 0u;

    for (uint32_t i = 0; i < MAX_MESH_SLOTS; i++) {
        init_default_mat_data(&g_host.meshes[i].mat_data);
    }

    WGPUInstanceExtras iext;
    memset(&iext, 0, sizeof(iext));
    iext.chain.sType = (WGPUSType)WGPUSType_InstanceExtras;
#ifdef _WIN32
    /* On Windows avoid probing GL/ANGLE + dual DX12/Vulkan unless requested (saves ~200-300ms cold init!) */
    iext.backends = WGPUInstanceBackend_Vulkan;
#else
    iext.backends = WGPUInstanceBackend_All;
#endif
    {
        const char *bk_env = getenv("WGPU_BACKEND");
        if (bk_env) {
            if (strcmp(bk_env, "dx12") == 0 || strcmp(bk_env, "d3d12") == 0) iext.backends = WGPUInstanceBackend_DX12;
            else if (strcmp(bk_env, "vulkan") == 0 || strcmp(bk_env, "vk") == 0) iext.backends = WGPUInstanceBackend_Vulkan;
            else if (strcmp(bk_env, "all") == 0) iext.backends = WGPUInstanceBackend_All;
        }
    }
    WGPUInstanceDescriptor idesc = WGPU_INSTANCE_DESCRIPTOR_INIT;
    idesc.nextInChain = &iext.chain;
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
    WGPULimits req_limits = WGPU_LIMITS_INIT;
    WGPULimits ad_limits = WGPU_LIMITS_INIT;
    if (g_api.wgpuAdapterGetLimits && g_api.wgpuAdapterGetLimits(g_host.adapter, &ad_limits) == WGPUStatus_Success) {
        req_limits.maxColorAttachmentBytesPerSample = ad_limits.maxColorAttachmentBytesPerSample >= 64u ? 64u : ad_limits.maxColorAttachmentBytesPerSample;
        ddesc.requiredLimits = &req_limits;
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

    WGPUShaderSourceWGSL scwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    scwgsl.code = sv(ARK_SKY_CLOUDS_WGSL);
    WGPUShaderModuleDescriptor scsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    scsmd.nextInChain = &scwgsl.chain;
    g_host.sky_clouds_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &scsmd);

    /* Transpile Wildcard's real UE 4.5 deferred FShadowProjectionPS1false, TDeferredLightPS, TDynamicSkyLightDiffusePS, TAtmosphericFogPS & FPostProcessTonemapPS0 DXBC */
    double t2 = prof ? prof_now_ms() : 0.0;
    g_host.shadow_proj_shader = NULL;
    g_host.def_light_shader = NULL;
    g_host.skylight_shader = NULL;
    g_host.atmo_fog_shader = NULL;
    g_host.tonemap_shader = NULL;
    {
        static const char *shproj_vs =
            "@vertex fn vs_shproj_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
            "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
            "  var o: DxbcIn;\n"
            "  o.in0 = vec4<f32>(p[vid], 0.0, 1.0);\n"
            "  return o;\n"
            "}\n";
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
            "  let inv_vp = mat4x4<f32>(cb0[0u], cb0[1u], cb0[2u], cb0[3u]);\n"
            "  let w = inv_vp * vec4<f32>(xy, 1.0, 1.0);\n"
            "  let wd = normalize(w.xyz / w.w - cb0[4u].xyz);\n"
            "  var o: DxbcIn;\n"
            "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
            "  o.in0 = vec4<f32>(uv, 0.0, 1.0);\n"
            "  o.in1 = vec4<f32>(wd, 1.0);\n"
            "  return o;\n"
            "}\n";
        static const char *atmo_vs =
            "@vertex fn vs_atmo_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
            "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
            "  let xy = p[vid];\n"
            "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
            "  let inv_vp = mat4x4<f32>(cb1[0u], cb1[1u], cb1[2u], cb1[3u]);\n"
            "  let w = inv_vp * vec4<f32>(xy, 1.0, 1.0);\n"
            "  let wd = normalize(w.xyz / w.w - cb1[4u].xyz);\n"
            "  var o: DxbcIn;\n"
            "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
            "  o.in0 = vec4<f32>(uv, 0.0, 1.0);\n"
            "  o.in1 = vec4<f32>(wd.x, wd.z, wd.y, 1.0);\n"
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
            const char *sh_name = "FShadowProjectionPS3false";
            if (ark_dxbc_find_in_global_cache(gsc_path, sh_name, &dx, &dx_len) != 0) {
                sh_name = "FShadowProjectionPS1false";
                ark_dxbc_find_in_global_cache(gsc_path, sh_name, &dx, &dx_len);
            }
            if (dx && dx_len > 0u) {
                ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_shproj_dxbc";
                char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
                    size_t tot = strlen(ps) + strlen(shproj_vs) + 8u;
                    char *comb = (char *)malloc(tot);
                    if (comb) {
                        snprintf(comb, tot, "%s\n%s", ps, shproj_vs);
                        WGPUShaderSourceWGSL sw = WGPU_SHADER_SOURCE_WGSL_INIT; sw.code = sv(comb);
                        WGPUShaderModuleDescriptor sm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; sm.nextInChain = &sw.chain;
                        g_host.shadow_proj_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &sm);
                        if (g_host.shadow_proj_shader) fprintf(stderr, "[DXBC->WGSL] loaded %s (%zuB DXBC, %u SM5 ops)\n", sh_name, dx_len, info.num_instrs);
                        free(comb);
                    }
                    free(ps);
                } else {
                    fprintf(stderr, "[DXBC->WGSL] %s transpile failed: %s\n", sh_name, err);
                }
                free(dx);
            }
            dx = NULL; dx_len = 0;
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
            if (ark_dxbc_find_in_global_cache(gsc_path, "TAtmosphericFogPS<EAtmosphereRenderFlag::E_EnableAll>", &dx, &dx_len) == 0) {
                ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = "fs_atmo_dxbc";
                char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
                    const char *ins = strstr(ps, "struct DxbcIn {");
                    size_t tot = strlen(ps) + strlen(atmo_vs) + 64u;
                    char *comb = (char *)malloc(tot);
                    if (comb && ins) {
                        size_t pre = (size_t)(ins - ps) + strlen("struct DxbcIn {");
                        memcpy(comb, ps, pre);
                        snprintf(comb + pre, tot - pre, "\n  @builtin(position) pos: vec4<f32>,%s\n%s", ps + pre, atmo_vs);
                        WGPUShaderSourceWGSL aw = WGPU_SHADER_SOURCE_WGSL_INIT; aw.code = sv(comb);
                        WGPUShaderModuleDescriptor am = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; am.nextInChain = &aw.chain;
                        g_host.atmo_fog_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &am);
                        if (g_host.atmo_fog_shader) fprintf(stderr, "[DXBC->WGSL] loaded TAtmosphericFogPS<E_EnableAll> (%zuB DXBC, %u SM5 ops)\n", dx_len, info.num_instrs);
                    }
                    if (comb) free(comb);
                    free(ps);
                } else {
                    fprintf(stderr, "[DXBC->WGSL] TAtmosphericFogPS transpile failed: %s\n", err);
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
            /* Real Wildcard UE 4.5 High-preset AA, HDR Bloom & SSAO DXBC shaders from GlobalShaderCache-PCD3D_SM5.bin */
            {
                static const char *fxaa_vs =
                    "@vertex fn vs_fxaa_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
                    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
                    "  let xy = p[vid];\n"
                    "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
                    "  let h = cb0[20u].zw;\n"
                    "  var o: DxbcIn;\n"
                    "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
                    "  o.in0 = vec4<f32>(uv, 0.0, 0.0);\n"
                    "  o.in1 = vec4<f32>(uv.x - h.x, uv.y - h.y, uv.x + h.x, uv.y + h.y);\n"
                    "  return o;\n"
                    "}\n";
                static const char *bloom_setup_vs =
                    "@vertex fn vs_bloom_setup_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
                    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
                    "  let xy = p[vid];\n"
                    "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
                    "  var o: DxbcIn;\n"
                    "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
                    "  o.in0 = vec4<f32>(uv, 0.0, 0.0);\n"
                    "  o.in1 = vec4<f32>(cb0[18u].y, 0.0, 0.0, 0.0);\n"
                    "  return o;\n"
                    "}\n";
                static const char *uv_vs =
                    "@vertex fn vs_uv_dxbc(@builtin(vertex_index) vid: u32) -> DxbcIn {\n"
                    "  var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));\n"
                    "  let xy = p[vid];\n"
                    "  let uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);\n"
                    "  var o: DxbcIn;\n"
                    "  o.pos = vec4<f32>(xy, 0.0, 1.0);\n"
                    "  o.in0 = vec4<f32>(uv, xy.x, xy.y);\n"
                    "  return o;\n"
                    "}\n";
                const char *pp_names[6] = {
                    "FPostProcessAntiAliasingPS3",
                    "FPostProcessBloomSetupPS",
                    "FPostProcessDownsamplePS1",
                    "FPostProcessAmbientOcclusionSetupPSTRUEFALSE",
                    "FPostProcessAmbientOcclusionPS1000",
                    "FPostProcessBasePassAOPS",
                };
                const char *pp_entries[6] = {
                    "fs_fxaa_dxbc", "fs_bloom_setup_dxbc", "fs_downsample_dxbc",
                    "fs_ssao_setup_dxbc", "fs_ssao_dxbc", "fs_basepass_ao_dxbc",
                };
                const char *pp_vs[6] = { fxaa_vs, bloom_setup_vs, uv_vs, uv_vs, uv_vs, uv_vs };
                WGPUShaderModule *pp_dst[6] = {
                    &g_host.fxaa_shader, &g_host.bloom_setup_shader, &g_host.downsample_shader,
                    &g_host.ssao_setup_shader, &g_host.ssao_shader, &g_host.basepass_ao_shader,
                };
                for (int pi = 0; pi < 6; pi++) {
                    dx = NULL; dx_len = 0;
                    if (ark_dxbc_find_in_global_cache(gsc_path, pp_names[pi], &dx, &dx_len) == 0) {
                        ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm)); bm.entry_name = pp_entries[pi];
                        char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                        if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0) {
                            const char *ins = strstr(ps, "struct DxbcIn {");
                            size_t tot = strlen(ps) + strlen(pp_vs[pi]) + 64u;
                            char *comb = (char *)malloc(tot);
                            if (comb && ins) {
                                size_t pre = (size_t)(ins - ps) + strlen("struct DxbcIn {");
                                memcpy(comb, ps, pre);
                                snprintf(comb + pre, tot - pre, "\n  @builtin(position) pos: vec4<f32>,%s\n%s", ps + pre, pp_vs[pi]);
                                WGPUShaderSourceWGSL pw = WGPU_SHADER_SOURCE_WGSL_INIT; pw.code = sv(comb);
                                WGPUShaderModuleDescriptor pm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; pm.nextInChain = &pw.chain;
                                *pp_dst[pi] = g_api.wgpuDeviceCreateShaderModule(g_host.device, &pm);
                                if (*pp_dst[pi]) fprintf(stderr, "[DXBC->WGSL] loaded %s (%zuB DXBC, %u SM5 ops)\n", pp_names[pi], dx_len, info.num_instrs);
                            }
                            if (comb) free(comb);
                            free(ps);
                        } else {
                            fprintf(stderr, "[DXBC->WGSL] %s transpile failed: %s\n", pp_names[pi], err);
                        }
                        free(dx);
                    }
                }
            }
        }
    }

    /* Transpile Wildcard's real cooked masked foliage DXBC PS[3] (7 SM5 ops, OP_DISCARD @ 0.33333)
     * from PrimalEarth/Environment/Shared/Vegetation/Bushes/Large_Bush/sphere_bushe_leaf_matinst_3.uasset */
    g_host.masked_dxbc_shader = NULL;
    {
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char mpath[1280];
            snprintf(mpath, sizeof(mpath), "%s/ShooterGame/Content/PrimalEarth/Environment/Shared/Vegetation/Bushes/Large_Bush/sphere_bushe_leaf_matinst_3.uasset", ark_root);
            uint8_t *dx = NULL; size_t dx_len = 0;
            if (ark_dxbc_find_in_uasset(mpath, 0, 1, 1, 0, 0, 3, &dx, &dx_len) == 0) {
                ArkDxbcBindMap bm; memset(&bm, 0, sizeof(bm));
                bm.use_explicit_bindings = 1; bm.preserve_cb_layout = 1;
                bm.cb_group = 2; bm.cb_binding_base = 0;
                bm.tex_group = 1; bm.tex_binding_base = 0;
                bm.samp_group = 1; bm.samp_binding_base = 2;
                bm.entry_name = "fs_masked_dxbc";
                char *ps = NULL; ArkDxbcInfo info; char err[256] = {0};
                if (ark_dxbc_to_wgsl(dx, dx_len, &bm, &ps, &info, err, sizeof(err)) == 0 && ps) {
                    static const char *masked_vs =
                        "struct FrameData {\n"
                        "  vp: mat4x4<f32>, inv_vp: mat4x4<f32>, cam_pos: vec4<f32>, sun_dir: vec4<f32>,\n"
                        "  horizon_col: vec4<f32>, zenith_col: vec4<f32>, proj_sh: mat4x4<f32>, sun_color: vec4<f32>,\n"
                        "  atmo_params: vec4<f32>, water_params: vec4<f32>, fire_lights: array<vec4<f32>, 4>, uw_tint: vec4<f32>,\n"
                        "};\n"
                        "@group(0) @binding(0) var<uniform> u: FrameData;\n"
                        "struct VIn {\n"
                        "  @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) tangent: vec4<f32>,\n"
                        "  @location(3) uv: vec2<f32>, @location(4) color: vec3<f32>, @location(5) mat_id: u32,\n"
                        "  @location(6) r0: vec4<f32>, @location(7) r1: vec4<f32>, @location(8) r2: vec4<f32>, @location(9) tint: vec4<f32>,\n"
                        "};\n"
                        "@vertex fn vs_masked_cam(v: VIn) -> DxbcIn {\n"
                        "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
                        "  var o: DxbcIn;\n"
                        "  o.in6 = u.vp * vec4<f32>(wp, 1.0);\n"
                        "  o.in3 = vec4<f32>(v.uv, 0.0, 0.0);\n"
                        "  return o;\n"
                        "}\n"
                        "@vertex fn vs_masked_sh(v: VIn) -> DxbcIn {\n"
                        "  let wp = vec3<f32>(dot(v.r0.xyz, v.pos)+v.r0.w, dot(v.r1.xyz, v.pos)+v.r1.w, dot(v.r2.xyz, v.pos)+v.r2.w);\n"
                        "  var o: DxbcIn;\n"
                        "  o.in6 = u.proj_sh * vec4<f32>(wp, 1.0);\n"
                        "  o.in3 = vec4<f32>(v.uv, 0.0, 0.0);\n"
                        "  return o;\n"
                        "}\n";
                    size_t tot = strlen(ps) + strlen(masked_vs) + 16u;
                    char *comb = (char *)malloc(tot);
                    if (comb) {
                        snprintf(comb, tot, "%s\n%s", ps, masked_vs);
                        WGPUShaderSourceWGSL mw = WGPU_SHADER_SOURCE_WGSL_INIT; mw.code = sv(comb);
                        WGPUShaderModuleDescriptor mm = WGPU_SHADER_MODULE_DESCRIPTOR_INIT; mm.nextInChain = &mw.chain;
                        g_host.masked_dxbc_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &mm);
                        if (g_host.masked_dxbc_shader) {
                            fprintf(stderr, "[DXBC->WGSL] loaded sphere_bushe_leaf_matinst_3 masked PS (%zuB DXBC, %u SM5 ops)\n", dx_len, info.num_instrs);
                        }
                        free(comb);
                    }
                    free(ps);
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
    if (!skip_ui) {
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char gsc_path[1280];
            snprintf(gsc_path, sizeof(gsc_path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", ark_root);
            const char *slate_names[4] = {
                "TSlateElementPSDefaultfalsetruefalsefalse",
                "TSlateElementPSDistanceFieldFontfalsetruetruefalse",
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
    if (!skip_ui) {
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char pba_path[1280];
            snprintf(pba_path, sizeof(pba_path), "%s/ShooterGame/Content/PrimalEarth/UI/PanelBackgroundAnimation.uasset", ark_root);
            uint8_t *dx = NULL;
            size_t dx_len = 0;
            if (ark_dxbc_find_in_uasset(pba_path, 0, 3u, 3u, 0u, 0u, 1u, &dx, &dx_len) == 0) {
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
    double t3 = prof ? prof_now_ms() : 0.0;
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
    mat_entries[3].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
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

    WGPUBindGroupLayout shadow_bgls[1] = { g_host.shadow_frame_bgl };
    WGPUPipelineLayoutDescriptor shadow_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    shadow_pld.bindGroupLayoutCount = 1;
    shadow_pld.bindGroupLayouts = shadow_bgls;
    g_host.shadow_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &shadow_pld);

    /* Real cooked UE 4.5 masked foliage DXBC PS[3] @group(2) UV-scale uniform (cb0[1].xy = (1,1)) */
    WGPUBindGroupLayoutEntry mcbe = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    mcbe.binding = 0;
    mcbe.visibility = WGPUShaderStage_Fragment;
    mcbe.buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor mcbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    mcbgld.entryCount = 1; mcbgld.entries = &mcbe;
    g_host.masked_cb_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &mcbgld);
    WGPUBindGroupLayout masked_bgls[3] = { g_host.frame_bgl, g_host.mat_bgl, g_host.masked_cb_bgl };
    WGPUPipelineLayoutDescriptor masked_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    masked_pld.bindGroupLayoutCount = 3;
    masked_pld.bindGroupLayouts = masked_bgls;
    g_host.masked_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &masked_pld);
    WGPUBindGroupLayout masked_sh_bgls[3] = { g_host.shadow_frame_bgl, g_host.mat_bgl, g_host.masked_cb_bgl };
    WGPUPipelineLayoutDescriptor masked_sh_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    masked_sh_pld.bindGroupLayoutCount = 3;
    masked_sh_pld.bindGroupLayouts = masked_sh_bgls;
    g_host.masked_shadow_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &masked_sh_pld);
    {
        WGPUBufferDescriptor mbd = WGPU_BUFFER_DESCRIPTOR_INIT;
        mbd.size = 32u; mbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.masked_cb0_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &mbd);
        float mcb[8] = { 0.0f, 0.0f, 0.0f, 0.0f, 1.0f, 1.0f, 0.0f, 0.0f };
        if (g_host.masked_cb0_buf) {
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.masked_cb0_buf, 0, mcb, sizeof(mcb));
            WGPUBindGroupEntry mge = WGPU_BIND_GROUP_ENTRY_INIT;
            mge.binding = 0; mge.buffer = g_host.masked_cb0_buf; mge.offset = 0; mge.size = 32u;
            WGPUBindGroupDescriptor mbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
            mbgd.layout = g_host.masked_cb_bgl; mbgd.entryCount = 1; mbgd.entries = &mge;
            g_host.masked_cb_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &mbgd);
        }
    }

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

    /* Ocean @group(2): real cooked causticsmask_2k, underwater_reflection_rgbm, waterfoam + sampler */
    WGPUBindGroupLayoutEntry oe_entries[4] = {
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
    };
    for (uint32_t i = 0; i < 3u; i++) {
        oe_entries[i].binding = i;
        oe_entries[i].visibility = WGPUShaderStage_Fragment;
        oe_entries[i].texture.sampleType = WGPUTextureSampleType_Float;
        oe_entries[i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    oe_entries[3].binding = 3;
    oe_entries[3].visibility = WGPUShaderStage_Fragment;
    oe_entries[3].sampler.type = WGPUSamplerBindingType_Filtering;
    WGPUBindGroupLayoutDescriptor oe_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    oe_bgld.entryCount = 4; oe_bgld.entries = oe_entries;
    g_host.ocean_extra_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &oe_bgld);

    WGPUBindGroupLayout ocean_bgls[3] = { g_host.frame_bgl, g_host.mat_bgl, g_host.ocean_extra_bgl };
    WGPUPipelineLayoutDescriptor ocean_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    ocean_pld.bindGroupLayoutCount = 3;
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

    WGPUColorTargetState gbuf_cts[5] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT,
    };
    gbuf_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  gbuf_cts[0].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  gbuf_cts[1].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  gbuf_cts[2].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[3].format = WGPUTextureFormat_RGBA16Float; gbuf_cts[3].writeMask = WGPUColorWriteMask_All;
    gbuf_cts[4].format = WGPUTextureFormat_R32Float;    gbuf_cts[4].writeMask = WGPUColorWriteMask_All;

    WGPUColorTargetState ocean_cts[5] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT,
    };
    ocean_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  ocean_cts[0].writeMask = WGPUColorWriteMask_All;
    ocean_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  ocean_cts[1].blend = &alpha_blend; ocean_cts[1].writeMask = WGPUColorWriteMask_All;
    ocean_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  ocean_cts[2].writeMask = WGPUColorWriteMask_All;
    ocean_cts[3].format = WGPUTextureFormat_RGBA16Float; ocean_cts[3].blend = &alpha_blend; ocean_cts[3].writeMask = WGPUColorWriteMask_All;
    ocean_cts[4].format = WGPUTextureFormat_R32Float;    ocean_cts[4].writeMask = WGPUColorWriteMask_All;

    WGPUColorTargetState beam_cts[5] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT,
    };
    beam_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  beam_cts[0].writeMask = 0;
    beam_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  beam_cts[1].writeMask = 0;
    beam_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  beam_cts[2].writeMask = 0;
    beam_cts[3].format = WGPUTextureFormat_RGBA16Float; beam_cts[3].blend = &add_blend; beam_cts[3].writeMask = WGPUColorWriteMask_All;
    beam_cts[4].format = WGPUTextureFormat_R32Float;    beam_cts[4].writeMask = 0;

    WGPUColorTargetState flame_cts[5] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT,
    };
    flame_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  flame_cts[0].writeMask = 0;
    flame_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  flame_cts[1].writeMask = 0;
    flame_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  flame_cts[2].writeMask = 0;
    flame_cts[3].format = WGPUTextureFormat_RGBA16Float; flame_cts[3].blend = &add_blend; flame_cts[3].writeMask = WGPUColorWriteMask_All;
    flame_cts[4].format = WGPUTextureFormat_R32Float;    flame_cts[4].writeMask = 0;

    WGPUColorTargetState translucent_fx_cts[5] = {
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT, WGPU_COLOR_TARGET_STATE_INIT,
        WGPU_COLOR_TARGET_STATE_INIT,
    };
    translucent_fx_cts[0].format = WGPUTextureFormat_RGBA8Unorm;  translucent_fx_cts[0].writeMask = 0;
    translucent_fx_cts[1].format = WGPUTextureFormat_RGBA8Unorm;  translucent_fx_cts[1].writeMask = 0;
    translucent_fx_cts[2].format = WGPUTextureFormat_RGBA8Unorm;  translucent_fx_cts[2].writeMask = 0;
    translucent_fx_cts[3].format = WGPUTextureFormat_RGBA16Float; translucent_fx_cts[3].blend = &alpha_blend; translucent_fx_cts[3].writeMask = WGPUColorWriteMask_All;
    translucent_fx_cts[4].format = WGPUTextureFormat_R32Float;    translucent_fx_cts[4].writeMask = 0;

    /* 1. Sky backdrop G-buffer pipeline */
    WGPUFragmentState sky_frag = WGPU_FRAGMENT_STATE_INIT;
    sky_frag.module = g_host.shader; sky_frag.entryPoint = sv("fs_backdrop");
    sky_frag.targetCount = 5; sky_frag.targets = gbuf_cts;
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
    world_frag.targetCount = 5; world_frag.targets = gbuf_cts;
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

    /* 2A. Masked foliage G-buffer pipeline (Equal depth test after real cooked DXBC Early-Z pass) */
    WGPUDepthStencilState masked_gbuf_depth = world_depth;
    masked_gbuf_depth.depthWriteEnabled = WGPUOptionalBool_False;
    masked_gbuf_depth.depthCompare = WGPUCompareFunction_Equal;
    WGPURenderPipelineDescriptor wm_rpd = world_rpd;
    wm_rpd.depthStencil = &masked_gbuf_depth;
    g_host.world_masked_gbuf_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &wm_rpd);

    /* 2B. Shadow depth + R32Float depth-export pipeline */
    WGPUColorTargetState shadow_r32_ct = WGPU_COLOR_TARGET_STATE_INIT;
    shadow_r32_ct.format = WGPUTextureFormat_R32Float; shadow_r32_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState shadow_frag = WGPU_FRAGMENT_STATE_INIT;
    shadow_frag.module = g_host.shadow_shader; shadow_frag.entryPoint = sv("fs_depth");
    shadow_frag.targetCount = 1; shadow_frag.targets = &shadow_r32_ct;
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

    WGPUDepthStencilState sh_eq_depth = shadow_depth;
    sh_eq_depth.depthWriteEnabled = WGPUOptionalBool_False;
    sh_eq_depth.depthCompare = WGPUCompareFunction_Equal;
    WGPURenderPipelineDescriptor sh_eq_rpd = shadow_rpd;
    sh_eq_rpd.depthStencil = &sh_eq_depth;
    g_host.shadow_masked_export_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sh_eq_rpd);

    /* 2C. Real cooked UE 4.5 DXBC masked foliage Early-Z pipelines (sphere_bushe_leaf_matinst_3 PS[3], OP_DISCARD @ 0.33333) */
    if (g_host.masked_dxbc_shader && g_host.masked_pipe_layout) {
        WGPUColorTargetState ez_gbuf_cts[5] = { gbuf_cts[0], gbuf_cts[1], gbuf_cts[2], gbuf_cts[3], gbuf_cts[4] };
        for (int k = 0; k < 5; k++) ez_gbuf_cts[k].writeMask = 0;
        WGPUFragmentState ez_frag = WGPU_FRAGMENT_STATE_INIT;
        ez_frag.module = g_host.masked_dxbc_shader; ez_frag.entryPoint = sv("fs_masked_dxbc");
        ez_frag.targetCount = 5; ez_frag.targets = ez_gbuf_cts;
        WGPUDepthStencilState ez_depth = world_depth;
        ez_depth.depthCompare = WGPUCompareFunction_LessEqual;
        WGPURenderPipelineDescriptor ez_rpd = world_rpd;
        ez_rpd.layout = g_host.masked_pipe_layout;
        ez_rpd.vertex.module = g_host.masked_dxbc_shader; ez_rpd.vertex.entryPoint = sv("vs_masked_cam");
        ez_rpd.depthStencil = &ez_depth;
        ez_rpd.fragment = &ez_frag;
        g_host.world_masked_earlyz_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ez_rpd);

        WGPUColorTargetState ez_sh_ct = shadow_r32_ct;
        ez_sh_ct.writeMask = 0;
        WGPUFragmentState ez_sh_frag = WGPU_FRAGMENT_STATE_INIT;
        ez_sh_frag.module = g_host.masked_dxbc_shader; ez_sh_frag.entryPoint = sv("fs_masked_dxbc");
        ez_sh_frag.targetCount = 1; ez_sh_frag.targets = &ez_sh_ct;
        WGPURenderPipelineDescriptor ez_sh_rpd = shadow_rpd;
        ez_sh_rpd.layout = g_host.masked_shadow_pipe_layout;
        ez_sh_rpd.vertex.module = g_host.masked_dxbc_shader; ez_sh_rpd.vertex.entryPoint = sv("vs_masked_sh");
        ez_sh_rpd.fragment = &ez_sh_frag;
        g_host.shadow_masked_earlyz_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ez_sh_rpd);
    }

    /* 3. Landscape splatmap G-buffer pipeline */
    WGPUFragmentState land_frag = WGPU_FRAGMENT_STATE_INIT;
    land_frag.module = g_host.land_shader; land_frag.entryPoint = sv("fs_gbuf_land");
    land_frag.targetCount = 5; land_frag.targets = gbuf_cts;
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
    ocean_frag.targetCount = 5; ocean_frag.targets = ocean_cts;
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

    /* 4B. Additive emissive beam, 4C. Additive SubUV fire, & 4D. Translucent Smoke/Heat FX pipelines */
    if (!skip_ui) {
        WGPUFragmentState beam_frag = WGPU_FRAGMENT_STATE_INIT;
        beam_frag.module = g_host.shader; beam_frag.entryPoint = sv("fs_gbuf_beam");
        beam_frag.targetCount = 5; beam_frag.targets = beam_cts;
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

        WGPUFragmentState tfx_frag = beam_frag;
        tfx_frag.entryPoint = sv("fs_gbuf_translucent");
        tfx_frag.targets = translucent_fx_cts;
        WGPURenderPipelineDescriptor tfx_rpd = beam_rpd;
        tfx_rpd.fragment = &tfx_frag;
        g_host.translucent_fx_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &tfx_rpd);
        if (!g_host.translucent_fx_pipeline) return -63;
    }

    /* 5A. Real Wildcard UE 4.5 DXBC FShadowProjectionPS1false pipeline (writes R|G into LightAttenuationTexture) */
    if (g_host.shadow_proj_shader) {
        WGPUBindGroupLayoutEntry pe[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; pe[i] = init; pe[i].visibility = WGPUShaderStage_Fragment; }
        pe[0].binding = 0;  pe[0].buffer.type = WGPUBufferBindingType_Uniform;
        pe[1].binding = 1;  pe[1].buffer.type = WGPUBufferBindingType_Uniform;
        pe[2].binding = 16; pe[2].sampler.type = WGPUSamplerBindingType_Filtering;
        pe[3].binding = 17; pe[3].sampler.type = WGPUSamplerBindingType_NonFiltering;
        pe[4].binding = 18; pe[4].sampler.type = WGPUSamplerBindingType_NonFiltering;
        pe[5].binding = 32; pe[5].texture.sampleType = WGPUTextureSampleType_Float; pe[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        pe[6].binding = 33; pe[6].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; pe[6].texture.viewDimension = WGPUTextureViewDimension_2D;
        pe[7].binding = 34; pe[7].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; pe[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor pbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; pbgld.entryCount = 8; pbgld.entries = pe;
        g_host.shadow_proj_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &pbgld);
        WGPUPipelineLayoutDescriptor ppld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; ppld.bindGroupLayoutCount = 1; ppld.bindGroupLayouts = &g_host.shadow_proj_bgl;
        g_host.shadow_proj_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &ppld);

        WGPUColorTargetState pct = WGPU_COLOR_TARGET_STATE_INIT;
        pct.format = WGPUTextureFormat_RGBA8Unorm;
        pct.writeMask = WGPUColorWriteMask_Red | WGPUColorWriteMask_Green;
        WGPUFragmentState pf = WGPU_FRAGMENT_STATE_INIT; pf.module = g_host.shadow_proj_shader; pf.entryPoint = sv("fs_shproj_dxbc"); pf.targetCount = 1; pf.targets = &pct;
        WGPURenderPipelineDescriptor prpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        prpd.layout = g_host.shadow_proj_pipe_layout;
        prpd.vertex.module = g_host.shadow_proj_shader; prpd.vertex.entryPoint = sv("vs_shproj_dxbc");
        prpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        prpd.primitive.frontFace = WGPUFrontFace_CCW; prpd.primitive.cullMode = WGPUCullMode_None;
        prpd.multisample.count = 1; prpd.multisample.mask = 0xFFFFFFFFu;
        prpd.fragment = &pf;
        g_host.shadow_proj_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &prpd);

        WGPUBlendState sh_min = WGPU_BLEND_STATE_INIT;
        sh_min.color.operation = WGPUBlendOperation_Min; sh_min.color.srcFactor = WGPUBlendFactor_One; sh_min.color.dstFactor = WGPUBlendFactor_One;
        sh_min.alpha.operation = WGPUBlendOperation_Min; sh_min.alpha.srcFactor = WGPUBlendFactor_One; sh_min.alpha.dstFactor = WGPUBlendFactor_One;
        pct.blend = &sh_min;
        g_host.shadow_proj_min_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &prpd);

        WGPUBufferDescriptor pb0 = WGPU_BUFFER_DESCRIPTOR_INIT; pb0.size = 32u * 16u; pb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) {
            g_host.shadow_proj_cb0[ci] = g_api.wgpuDeviceCreateBuffer(g_host.device, &pb0);
        }
        WGPUBufferDescriptor pb1 = WGPU_BUFFER_DESCRIPTOR_INIT; pb1.size = 43u * 16u; pb1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.shadow_proj_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &pb1);
    }

    /* 5B. Real Wildcard UE 4.5 DXBC TDeferredLightPS, TDynamicSkyLightDiffusePS, TAtmosphericFogPS & FPostProcessTonemapPS0 pipelines */
    if (g_host.def_light_shader) {
        WGPUBindGroupLayoutEntry de[18];
        for (uint32_t i = 0; i < 18u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; de[i] = init; de[i].visibility = WGPUShaderStage_Fragment; }
        de[0].binding = 0; de[0].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment; de[0].buffer.type = WGPUBufferBindingType_Uniform;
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

        WGPUBlendState sky_add = WGPU_BLEND_STATE_INIT;
        sky_add.color.operation = WGPUBlendOperation_Add; sky_add.color.srcFactor = WGPUBlendFactor_One; sky_add.color.dstFactor = WGPUBlendFactor_One;
        sky_add.alpha.operation = WGPUBlendOperation_Add; sky_add.alpha.srcFactor = WGPUBlendFactor_Zero; sky_add.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState hct = WGPU_COLOR_TARGET_STATE_INIT; hct.format = WGPUTextureFormat_RGBA16Float; hct.blend = &sky_add; hct.writeMask = WGPUColorWriteMask_All;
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
    if (g_host.atmo_fog_shader) {
        WGPUBindGroupLayoutEntry ae[12];
        for (uint32_t i = 0; i < 12u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; ae[i] = init; ae[i].visibility = WGPUShaderStage_Fragment; }
        ae[0].binding = 0;  ae[0].buffer.type = WGPUBufferBindingType_Uniform;
        ae[1].binding = 1;  ae[1].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment; ae[1].buffer.type = WGPUBufferBindingType_Uniform;
        ae[2].binding = 16; ae[2].sampler.type = WGPUSamplerBindingType_NonFiltering;
        ae[3].binding = 17; ae[3].sampler.type = WGPUSamplerBindingType_Filtering;
        ae[4].binding = 18; ae[4].sampler.type = WGPUSamplerBindingType_Filtering;
        ae[5].binding = 19; ae[5].sampler.type = WGPUSamplerBindingType_Filtering;
        ae[6].binding = 20; ae[6].sampler.type = WGPUSamplerBindingType_Filtering;
        ae[7].binding = 32; ae[7].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; ae[7].texture.viewDimension = WGPUTextureViewDimension_2D;
        ae[8].binding = 33; ae[8].texture.sampleType = WGPUTextureSampleType_Float; ae[8].texture.viewDimension = WGPUTextureViewDimension_2D;
        ae[9].binding = 34; ae[9].texture.sampleType = WGPUTextureSampleType_Float; ae[9].texture.viewDimension = WGPUTextureViewDimension_2D;
        ae[10].binding = 35; ae[10].texture.sampleType = WGPUTextureSampleType_Float; ae[10].texture.viewDimension = WGPUTextureViewDimension_3D;
        ae[11].binding = 36; ae[11].texture.sampleType = WGPUTextureSampleType_Float; ae[11].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor abgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; abgld.entryCount = 12; abgld.entries = ae;
        g_host.atmo_fog_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &abgld);
        WGPUPipelineLayoutDescriptor apld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; apld.bindGroupLayoutCount = 1; apld.bindGroupLayouts = &g_host.atmo_fog_bgl;
        g_host.atmo_fog_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &apld);

        /* UE 4.5 TAtmosphericFogPS blend: out.rgb = inscatter.rgb + scene.rgb * transmittance (SrcAlpha) */
        WGPUBlendState atmo_bl = WGPU_BLEND_STATE_INIT;
        atmo_bl.color.operation = WGPUBlendOperation_Add; atmo_bl.color.srcFactor = WGPUBlendFactor_One; atmo_bl.color.dstFactor = WGPUBlendFactor_SrcAlpha;
        atmo_bl.alpha.operation = WGPUBlendOperation_Add; atmo_bl.alpha.srcFactor = WGPUBlendFactor_Zero; atmo_bl.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState act = WGPU_COLOR_TARGET_STATE_INIT; act.format = WGPUTextureFormat_RGBA16Float; act.blend = &atmo_bl; act.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState af = WGPU_FRAGMENT_STATE_INIT; af.module = g_host.atmo_fog_shader; af.entryPoint = sv("fs_atmo_dxbc"); af.targetCount = 1; af.targets = &act;
        WGPURenderPipelineDescriptor arpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        arpd.layout = g_host.atmo_fog_pipe_layout;
        arpd.vertex.module = g_host.atmo_fog_shader; arpd.vertex.entryPoint = sv("vs_atmo_dxbc");
        arpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        arpd.primitive.frontFace = WGPUFrontFace_CCW; arpd.primitive.cullMode = WGPUCullMode_None;
        arpd.multisample.count = 1; arpd.multisample.mask = 0xFFFFFFFFu;
        arpd.fragment = &af;
        g_host.atmo_fog_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &arpd);

        WGPUBufferDescriptor ab0 = WGPU_BUFFER_DESCRIPTOR_INIT; ab0.size = 16u; ab0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.atmo_fog_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab0);
        WGPUBufferDescriptor ab1 = WGPU_BUFFER_DESCRIPTOR_INIT; ab1.size = 110u * 16u; ab1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.atmo_fog_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab1);
    }
    if (g_host.sky_clouds_shader) {
        WGPUBindGroupLayoutEntry sce[4] = {
            WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
            WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT, WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        };
        sce[0].binding = 0; sce[0].visibility = WGPUShaderStage_Fragment; sce[0].buffer.type = WGPUBufferBindingType_Uniform;
        sce[1].binding = 1; sce[1].visibility = WGPUShaderStage_Fragment; sce[1].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; sce[1].texture.viewDimension = WGPUTextureViewDimension_2D;
        sce[2].binding = 2; sce[2].visibility = WGPUShaderStage_Fragment; sce[2].texture.sampleType = WGPUTextureSampleType_Float; sce[2].texture.viewDimension = WGPUTextureViewDimension_2D;
        sce[3].binding = 3; sce[3].visibility = WGPUShaderStage_Fragment; sce[3].sampler.type = WGPUSamplerBindingType_Filtering;
        WGPUBindGroupLayoutDescriptor scbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; scbgld.entryCount = 4; scbgld.entries = sce;
        g_host.sky_clouds_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &scbgld);
        WGPUPipelineLayoutDescriptor scpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; scpld.bindGroupLayoutCount = 1; scpld.bindGroupLayouts = &g_host.sky_clouds_bgl;
        g_host.sky_clouds_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &scpld);
        WGPUBlendState sc_bl = WGPU_BLEND_STATE_INIT;
        sc_bl.color.operation = WGPUBlendOperation_Add; sc_bl.color.srcFactor = WGPUBlendFactor_SrcAlpha; sc_bl.color.dstFactor = WGPUBlendFactor_OneMinusSrcAlpha;
        sc_bl.alpha.operation = WGPUBlendOperation_Add; sc_bl.alpha.srcFactor = WGPUBlendFactor_Zero; sc_bl.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState scct = WGPU_COLOR_TARGET_STATE_INIT; scct.format = WGPUTextureFormat_RGBA16Float; scct.blend = &sc_bl; scct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState scf = WGPU_FRAGMENT_STATE_INIT; scf.module = g_host.sky_clouds_shader; scf.entryPoint = sv("fs_sky_clouds"); scf.targetCount = 1; scf.targets = &scct;
        WGPURenderPipelineDescriptor scrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        scrpd.layout = g_host.sky_clouds_pipe_layout;
        scrpd.vertex.module = g_host.sky_clouds_shader; scrpd.vertex.entryPoint = sv("vs_sky_clouds");
        scrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
        scrpd.primitive.frontFace = WGPUFrontFace_CCW; scrpd.primitive.cullMode = WGPUCullMode_None;
        scrpd.multisample.count = 1; scrpd.multisample.mask = 0xFFFFFFFFu;
        scrpd.fragment = &scf;
        g_host.sky_clouds_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &scrpd);
        WGPUBufferDescriptor scbd = WGPU_BUFFER_DESCRIPTOR_INIT; scbd.size = 208u; scbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.sky_clouds_cb = g_api.wgpuDeviceCreateBuffer(g_host.device, &scbd);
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

        if (!skip_ui) {
            WGPUDepthStencilState prev_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
            prev_ds.format = WGPUTextureFormat_Depth24Plus;
            prev_ds.depthWriteEnabled = WGPUOptionalBool_False;
            prev_ds.depthCompare = WGPUCompareFunction_Greater;
            trpd.depthStencil = &prev_ds;
            g_host.tonemap_preview_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &trpd);
        }
    }

    /* 5C. Real Wildcard UE 4.5 High-preset FXAA, HDR Bloom & SSAO DXBC pipelines */
    if (g_host.fxaa_shader) {
        WGPUBindGroupLayoutEntry fe[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; fe[i] = init; fe[i].visibility = WGPUShaderStage_Fragment; }
        fe[0].binding = 0;  fe[0].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment; fe[0].buffer.type = WGPUBufferBindingType_Uniform;
        fe[1].binding = 16; fe[1].sampler.type = WGPUSamplerBindingType_Filtering;
        fe[2].binding = 32; fe[2].texture.sampleType = WGPUTextureSampleType_Float; fe[2].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor fbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; fbgld.entryCount = 3; fbgld.entries = fe;
        g_host.fxaa_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &fbgld);
        WGPUPipelineLayoutDescriptor fpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; fpld.bindGroupLayoutCount = 1; fpld.bindGroupLayouts = &g_host.fxaa_bgl;
        g_host.fxaa_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &fpld);
        WGPUColorTargetState fct = WGPU_COLOR_TARGET_STATE_INIT; fct.format = WGPUTextureFormat_BGRA8Unorm; fct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState ff = WGPU_FRAGMENT_STATE_INIT; ff.module = g_host.fxaa_shader; ff.entryPoint = sv("fs_fxaa_dxbc"); ff.targetCount = 1; ff.targets = &fct;
        WGPURenderPipelineDescriptor frpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        frpd.layout = g_host.fxaa_pipe_layout; frpd.vertex.module = g_host.fxaa_shader; frpd.vertex.entryPoint = sv("vs_fxaa_dxbc");
        frpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; frpd.primitive.frontFace = WGPUFrontFace_CCW; frpd.primitive.cullMode = WGPUCullMode_None;
        frpd.multisample.count = 1; frpd.multisample.mask = 0xFFFFFFFFu; frpd.fragment = &ff;
        g_host.fxaa_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &frpd);
        WGPUBufferDescriptor fb0 = WGPU_BUFFER_DESCRIPTOR_INIT; fb0.size = 25u * 16u; fb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.fxaa_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &fb0);
    }
    if (g_host.bloom_setup_shader) {
        WGPUBindGroupLayoutEntry be[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; be[i] = init; be[i].visibility = WGPUShaderStage_Fragment; }
        be[0].binding = 0;  be[0].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment; be[0].buffer.type = WGPUBufferBindingType_Uniform;
        be[1].binding = 16; be[1].sampler.type = WGPUSamplerBindingType_Filtering;
        be[2].binding = 32; be[2].texture.sampleType = WGPUTextureSampleType_Float; be[2].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor bbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; bbgld.entryCount = 3; bbgld.entries = be;
        g_host.bloom_setup_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bbgld);
        WGPUPipelineLayoutDescriptor bpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; bpld.bindGroupLayoutCount = 1; bpld.bindGroupLayouts = &g_host.bloom_setup_bgl;
        g_host.bloom_setup_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &bpld);
        WGPUColorTargetState bct = WGPU_COLOR_TARGET_STATE_INIT; bct.format = WGPUTextureFormat_RGBA16Float; bct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState bf = WGPU_FRAGMENT_STATE_INIT; bf.module = g_host.bloom_setup_shader; bf.entryPoint = sv("fs_bloom_setup_dxbc"); bf.targetCount = 1; bf.targets = &bct;
        WGPURenderPipelineDescriptor brpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        brpd.layout = g_host.bloom_setup_pipe_layout; brpd.vertex.module = g_host.bloom_setup_shader; brpd.vertex.entryPoint = sv("vs_bloom_setup_dxbc");
        brpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; brpd.primitive.frontFace = WGPUFrontFace_CCW; brpd.primitive.cullMode = WGPUCullMode_None;
        brpd.multisample.count = 1; brpd.multisample.mask = 0xFFFFFFFFu; brpd.fragment = &bf;
        g_host.bloom_setup_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &brpd);
        WGPUBufferDescriptor bb0 = WGPU_BUFFER_DESCRIPTOR_INIT; bb0.size = 19u * 16u; bb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.bloom_setup_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bb0);
    }
    if (g_host.downsample_shader) {
        WGPUBindGroupLayoutEntry de[3];
        for (uint32_t i = 0; i < 3u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; de[i] = init; de[i].visibility = WGPUShaderStage_Fragment; }
        de[0].binding = 0;  de[0].buffer.type = WGPUBufferBindingType_Uniform;
        de[1].binding = 16; de[1].sampler.type = WGPUSamplerBindingType_Filtering;
        de[2].binding = 32; de[2].texture.sampleType = WGPUTextureSampleType_Float; de[2].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor dbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; dbgld.entryCount = 3; dbgld.entries = de;
        g_host.downsample_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &dbgld);
        WGPUPipelineLayoutDescriptor dpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; dpld.bindGroupLayoutCount = 1; dpld.bindGroupLayouts = &g_host.downsample_bgl;
        g_host.downsample_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &dpld);
        WGPUColorTargetState dct = WGPU_COLOR_TARGET_STATE_INIT; dct.format = WGPUTextureFormat_RGBA16Float; dct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState df = WGPU_FRAGMENT_STATE_INIT; df.module = g_host.downsample_shader; df.entryPoint = sv("fs_downsample_dxbc"); df.targetCount = 1; df.targets = &dct;
        WGPURenderPipelineDescriptor drpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        drpd.layout = g_host.downsample_pipe_layout; drpd.vertex.module = g_host.downsample_shader; drpd.vertex.entryPoint = sv("vs_uv_dxbc");
        drpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; drpd.primitive.frontFace = WGPUFrontFace_CCW; drpd.primitive.cullMode = WGPUCullMode_None;
        drpd.multisample.count = 1; drpd.multisample.mask = 0xFFFFFFFFu; drpd.fragment = &df;
        g_host.downsample_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &drpd);
        WGPUBufferDescriptor db0 = WGPU_BUFFER_DESCRIPTOR_INIT; db0.size = 16u; db0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        for (uint32_t i = 0; i < 2u; i++) g_host.downsample_cb0[i] = g_api.wgpuDeviceCreateBuffer(g_host.device, &db0);
    }
    if (g_host.ssao_setup_shader) {
        WGPUBindGroupLayoutEntry sse[6];
        for (uint32_t i = 0; i < 6u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; sse[i] = init; sse[i].visibility = WGPUShaderStage_Fragment; }
        sse[0].binding = 0;  sse[0].buffer.type = WGPUBufferBindingType_Uniform;
        sse[1].binding = 1;  sse[1].buffer.type = WGPUBufferBindingType_Uniform;
        sse[2].binding = 16; sse[2].sampler.type = WGPUSamplerBindingType_Filtering;
        sse[3].binding = 17; sse[3].sampler.type = WGPUSamplerBindingType_NonFiltering;
        sse[4].binding = 32; sse[4].texture.sampleType = WGPUTextureSampleType_Float; sse[4].texture.viewDimension = WGPUTextureViewDimension_2D;
        sse[5].binding = 33; sse[5].texture.sampleType = WGPUTextureSampleType_UnfilterableFloat; sse[5].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor ssbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; ssbgld.entryCount = 6; ssbgld.entries = sse;
        g_host.ssao_setup_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &ssbgld);
        WGPUPipelineLayoutDescriptor sspld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; sspld.bindGroupLayoutCount = 1; sspld.bindGroupLayouts = &g_host.ssao_setup_bgl;
        g_host.ssao_setup_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &sspld);
        WGPUColorTargetState ssct = WGPU_COLOR_TARGET_STATE_INIT; ssct.format = WGPUTextureFormat_RGBA16Float; ssct.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState ssf = WGPU_FRAGMENT_STATE_INIT; ssf.module = g_host.ssao_setup_shader; ssf.entryPoint = sv("fs_ssao_setup_dxbc"); ssf.targetCount = 1; ssf.targets = &ssct;
        WGPURenderPipelineDescriptor ssrpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        ssrpd.layout = g_host.ssao_setup_pipe_layout; ssrpd.vertex.module = g_host.ssao_setup_shader; ssrpd.vertex.entryPoint = sv("vs_uv_dxbc");
        ssrpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; ssrpd.primitive.frontFace = WGPUFrontFace_CCW; ssrpd.primitive.cullMode = WGPUCullMode_None;
        ssrpd.multisample.count = 1; ssrpd.multisample.mask = 0xFFFFFFFFu; ssrpd.fragment = &ssf;
        g_host.ssao_setup_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ssrpd);
        WGPUBufferDescriptor sb0 = WGPU_BUFFER_DESCRIPTOR_INIT; sb0.size = 20u * 16u; sb0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_setup_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &sb0);
        WGPUBufferDescriptor sb1 = WGPU_BUFFER_DESCRIPTOR_INIT; sb1.size = 40u * 16u; sb1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_setup_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &sb1);
    }
    if (g_host.ssao_shader) {
        WGPUBindGroupLayoutEntry sae[8];
        for (uint32_t i = 0; i < 8u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; sae[i] = init; sae[i].visibility = WGPUShaderStage_Fragment; }
        sae[0].binding = 0;  sae[0].buffer.type = WGPUBufferBindingType_Uniform;
        sae[1].binding = 1;  sae[1].buffer.type = WGPUBufferBindingType_Uniform;
        for (uint32_t i = 0; i < 3u; i++) { sae[2u + i].binding = 16u + i; sae[2u + i].sampler.type = WGPUSamplerBindingType_Filtering; }
        for (uint32_t i = 0; i < 3u; i++) { sae[5u + i].binding = 32u + i; sae[5u + i].texture.sampleType = WGPUTextureSampleType_Float; sae[5u + i].texture.viewDimension = WGPUTextureViewDimension_2D; }
        WGPUBindGroupLayoutDescriptor sabgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; sabgld.entryCount = 8; sabgld.entries = sae;
        g_host.ssao_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sabgld);
        WGPUPipelineLayoutDescriptor sapld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; sapld.bindGroupLayoutCount = 1; sapld.bindGroupLayouts = &g_host.ssao_bgl;
        g_host.ssao_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &sapld);
        WGPUColorTargetState sact = WGPU_COLOR_TARGET_STATE_INIT; sact.format = WGPUTextureFormat_RGBA8Unorm; sact.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState saf = WGPU_FRAGMENT_STATE_INIT; saf.module = g_host.ssao_shader; saf.entryPoint = sv("fs_ssao_dxbc"); saf.targetCount = 1; saf.targets = &sact;
        WGPURenderPipelineDescriptor sarpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        sarpd.layout = g_host.ssao_pipe_layout; sarpd.vertex.module = g_host.ssao_shader; sarpd.vertex.entryPoint = sv("vs_uv_dxbc");
        sarpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; sarpd.primitive.frontFace = WGPUFrontFace_CCW; sarpd.primitive.cullMode = WGPUCullMode_None;
        sarpd.multisample.count = 1; sarpd.multisample.mask = 0xFFFFFFFFu; sarpd.fragment = &saf;
        g_host.ssao_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sarpd);
        WGPUBufferDescriptor ab0 = WGPU_BUFFER_DESCRIPTOR_INIT; ab0.size = 24u * 16u; ab0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab0);
        WGPUBufferDescriptor ab1 = WGPU_BUFFER_DESCRIPTOR_INIT; ab1.size = 76u * 16u; ab1.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.ssao_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &ab1);
    }
    if (g_host.basepass_ao_shader) {
        WGPUBindGroupLayoutEntry bae[5];
        for (uint32_t i = 0; i < 5u; i++) { WGPUBindGroupLayoutEntry init = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT; bae[i] = init; bae[i].visibility = WGPUShaderStage_Fragment; }
        bae[0].binding = 0;  bae[0].buffer.type = WGPUBufferBindingType_Uniform;
        bae[1].binding = 16; bae[1].sampler.type = WGPUSamplerBindingType_Filtering;
        bae[2].binding = 17; bae[2].sampler.type = WGPUSamplerBindingType_Filtering;
        bae[3].binding = 32; bae[3].texture.sampleType = WGPUTextureSampleType_Float; bae[3].texture.viewDimension = WGPUTextureViewDimension_2D;
        bae[4].binding = 33; bae[4].texture.sampleType = WGPUTextureSampleType_Float; bae[4].texture.viewDimension = WGPUTextureViewDimension_2D;
        WGPUBindGroupLayoutDescriptor babgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT; babgld.entryCount = 5; babgld.entries = bae;
        g_host.basepass_ao_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &babgld);
        WGPUPipelineLayoutDescriptor bapld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT; bapld.bindGroupLayoutCount = 1; bapld.bindGroupLayouts = &g_host.basepass_ao_bgl;
        g_host.basepass_ao_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &bapld);
        WGPUBlendState ao_mul = WGPU_BLEND_STATE_INIT;
        ao_mul.color.operation = WGPUBlendOperation_Add; ao_mul.color.srcFactor = WGPUBlendFactor_Dst; ao_mul.color.dstFactor = WGPUBlendFactor_Zero;
        ao_mul.alpha.operation = WGPUBlendOperation_Add; ao_mul.alpha.srcFactor = WGPUBlendFactor_Zero; ao_mul.alpha.dstFactor = WGPUBlendFactor_One;
        WGPUColorTargetState bact = WGPU_COLOR_TARGET_STATE_INIT; bact.format = WGPUTextureFormat_RGBA16Float; bact.blend = &ao_mul; bact.writeMask = WGPUColorWriteMask_All;
        WGPUFragmentState baf = WGPU_FRAGMENT_STATE_INIT; baf.module = g_host.basepass_ao_shader; baf.entryPoint = sv("fs_basepass_ao_dxbc"); baf.targetCount = 1; baf.targets = &bact;
        WGPURenderPipelineDescriptor barpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
        barpd.layout = g_host.basepass_ao_pipe_layout; barpd.vertex.module = g_host.basepass_ao_shader; barpd.vertex.entryPoint = sv("vs_uv_dxbc");
        barpd.primitive.topology = WGPUPrimitiveTopology_TriangleList; barpd.primitive.frontFace = WGPUFrontFace_CCW; barpd.primitive.cullMode = WGPUCullMode_None;
        barpd.multisample.count = 1; barpd.multisample.mask = 0xFFFFFFFFu; barpd.fragment = &baf;
        g_host.basepass_ao_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &barpd);
        WGPUBufferDescriptor bab0 = WGPU_BUFFER_DESCRIPTOR_INIT; bab0.size = 24u * 16u; bab0.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        g_host.basepass_ao_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &bab0);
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

    /* 2048x2048 Depth32Float Directional Shadow Map + R32Float Depth Export + Linear Comparison PCF Sampler */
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

    shtd.format = WGPUTextureFormat_R32Float;
    g_host.shadow_r32_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &shtd);
    if (!g_host.shadow_r32_tex) return -135;
    g_host.shadow_r32_view = g_api.wgpuTextureCreateView(g_host.shadow_r32_tex, NULL);
    if (!g_host.shadow_r32_view) return -136;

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
    for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) {
        g_host.shadow_cascade_buf[ci] = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);
        WGPUBindGroupEntry cbge = WGPU_BIND_GROUP_ENTRY_INIT;
        cbge.binding = 0; cbge.buffer = g_host.shadow_cascade_buf[ci]; cbge.offset = 0; cbge.size = FRAME_UNIFORM_BUF_SIZE;
        WGPUBindGroupDescriptor cbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        cbgd.layout = g_host.shadow_frame_bgl; cbgd.entryCount = 1; cbgd.entries = &cbge;
        g_host.shadow_cascade_bg[ci] = g_api.wgpuDeviceCreateBindGroup(g_host.device, &cbgd);
    }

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
    samp.maxAnisotropy = 4; /* [TextureQuality@2] r.MaxAnisotropy=4 from BaseScalability.ini */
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

    WGPUSamplerDescriptor nsamp = WGPU_SAMPLER_DESCRIPTOR_INIT;
    nsamp.addressModeU = WGPUAddressMode_ClampToEdge;
    nsamp.addressModeV = WGPUAddressMode_ClampToEdge;
    nsamp.addressModeW = WGPUAddressMode_ClampToEdge;
    nsamp.magFilter = WGPUFilterMode_Nearest;
    nsamp.minFilter = WGPUFilterMode_Nearest;
    nsamp.mipmapFilter = WGPUMipmapFilterMode_Nearest;
    nsamp.maxAnisotropy = 1;
    g_host.nearest_sampler = g_api.wgpuDeviceCreateSampler(g_host.device, &nsamp);
    if (!g_host.nearest_sampler) return -137;

    const uint8_t white_px[4] = { 255u, 255u, 255u, 255u };
    const uint8_t black_px[4] = { 0u, 0u, 0u, 0u };
    const uint8_t flat_n_px[4] = { 128u, 128u, 255u, 255u };
    if (create_gpu_texture_2d(ARK_TEX_RGBA8, 1, 1, white_px, 4, &g_host.default_white_tex, &g_host.default_white_view) != 0) return -14;
    if (create_gpu_texture_2d(ARK_TEX_RGBA8, 1, 1, black_px, 4, &g_host.default_black_tex, &g_host.default_black_view) != 0) return -141;
    if (create_gpu_texture_2d(ARK_TEX_RGBA8, 1, 1, flat_n_px, 4, &g_host.default_norm_tex, &g_host.default_norm_view) != 0) return -15;
    {
        /* 64x64 UE 4.5 SSAO random 2D rotation vectors (cos a, sin a, -sin a, cos a) for FPostProcessAmbientOcclusionPS1000 */
        uint8_t rand_px[64u * 64u * 4u];
        uint32_t rng = 0x13579BDFu;
        for (uint32_t pi = 0; pi < 64u * 64u; pi++) {
            rng = rng * 1664525u + 1013904223u;
            float ang = ((float)(rng >> 8) / 16777216.0f) * 6.2831853f;
            float ca = cosf(ang), sa = sinf(ang);
            rand_px[pi * 4u + 0u] = (uint8_t)fminf(255.0f, fmaxf(0.0f, (ca * 0.5f + 0.5f) * 255.0f + 0.5f));
            rand_px[pi * 4u + 1u] = (uint8_t)fminf(255.0f, fmaxf(0.0f, (sa * 0.5f + 0.5f) * 255.0f + 0.5f));
            rand_px[pi * 4u + 2u] = (uint8_t)fminf(255.0f, fmaxf(0.0f, (-sa * 0.5f + 0.5f) * 255.0f + 0.5f));
            rand_px[pi * 4u + 3u] = (uint8_t)fminf(255.0f, fmaxf(0.0f, (ca * 0.5f + 0.5f) * 255.0f + 0.5f));
        }
        create_gpu_texture_2d(ARK_TEX_RGBA8, 64, 64, rand_px, sizeof(rand_px), &g_host.ssao_rand_tex, &g_host.ssao_rand_view);
    }
    if (rebuild_ocean_extra_bg() != 0) return -151;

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
    g_host.land_data.p1[0] = 0.28f;
    g_host.land_data.p1[1] = 1.00f;
    g_host.land_data.p1[2] = 0.88f;
    g_host.land_data.p1[3] = 0.16f;
    g_host.land_data.p2[0] = 0.48f;
    g_host.land_data.p2[1] = 0.58f;
    g_host.land_data.p2[2] = 0.18f;
    g_host.land_data.p2[3] = 0.40f;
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
        cbd.size = 64u;        g_host.preview_skylight_cb0 = g_api.wgpuDeviceCreateBuffer(g_host.device, &cbd);
        cbd.size = 130u * 16u; g_host.preview_skylight_cb1 = g_api.wgpuDeviceCreateBuffer(g_host.device, &cbd);
        if (g_host.preview_skylight_cb0 && g_host.preview_skylight_cb1) {
            float p_cb0[16]; memset(p_cb0, 0, sizeof(p_cb0));
            p_cb0[7] = 0.62f; /* Dedicated studio SH illumination for 3D Survivor paperdoll */
            float p_cb1[130 * 4]; memset(p_cb1, 0, sizeof(p_cb1));
            p_cb1[46 * 4 + 3] = 1.0f;
            p_cb1[114 * 4 + 0] = 1.0f; p_cb1[114 * 4 + 1] = 1.0f; p_cb1[114 * 4 + 2] = 1.0f; p_cb1[114 * 4 + 3] = 1.0f;
            /* Front-right key + cool top fill so Survivor muscles/face read clearly over dark or daylight UI */
            p_cb1[115 * 4 + 0] = 0.42f; p_cb1[115 * 4 + 1] = 0.35f; p_cb1[115 * 4 + 2] = 0.62f; p_cb1[115 * 4 + 3] = 0.88f;
            p_cb1[116 * 4 + 0] = 0.38f; p_cb1[116 * 4 + 1] = 0.36f; p_cb1[116 * 4 + 2] = 0.56f; p_cb1[116 * 4 + 3] = 0.84f;
            p_cb1[117 * 4 + 0] = 0.32f; p_cb1[117 * 4 + 1] = 0.40f; p_cb1[117 * 4 + 2] = 0.52f; p_cb1[117 * 4 + 3] = 0.86f;
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.preview_skylight_cb0, 0, p_cb0, sizeof(p_cb0));
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.preview_skylight_cb1, 0, p_cb1, sizeof(p_cb1));
        }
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

    double t4 = prof ? prof_now_ms() : 0.0;
    {
        char ark_root[1024];
        if (ark_dxbc_find_ark_root(ark_root, sizeof(ark_root)) == 0) {
            char gsc_path[1280];
            snprintf(gsc_path, sizeof(gsc_path), "%s/Engine/GlobalShaderCache-PCD3D_SM5.bin", ark_root);
            precompute_ue4_atmosphere_luts(gsc_path);
        }
    }
    double t5 = prof ? prof_now_ms() : 0.0;
    int32_t rt_rc = create_render_targets(width, height);
    if (prof) {
        double t6 = prof_now_ms();
        fprintf(stderr, "[INIT_PROF] dll=%.1f dev+wgsl_base=%.1f dxbc_mods=%.1f pipes=%.1f atmo=%.1f rts=%.1f total=%.1f ms\n",
            t1 - t0, t2 - t1, t3 - t2, t4 - t3, t5 - t4, t6 - t5, t6 - t0);
    }
    return rt_rc;
}

int32_t ark_wgpu_init(uint32_t width, uint32_t height) {
    return ark_wgpu_init_opts(width, height, 0u);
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
    if (ms->diff_view && !ms->diff_is_pooled) g_api.wgpuTextureViewRelease(ms->diff_view);
    if (ms->diff_tex && !ms->diff_is_pooled) g_api.wgpuTextureRelease(ms->diff_tex);
    ms->diff_tex = tex;
    ms->diff_view = view;
    ms->diff_is_pooled = 0u;
    ms->mat_data.flags[0] = 1.0f;
    ms->mat_dirty = 1u;
    return 0;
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
    if (ms->norm_view && !ms->norm_is_pooled) g_api.wgpuTextureViewRelease(ms->norm_view);
    if (ms->norm_tex && !ms->norm_is_pooled) g_api.wgpuTextureRelease(ms->norm_tex);
    ms->norm_tex = tex;
    ms->norm_view = view;
    ms->norm_is_pooled = 0u;
    if (ms->slot_kind != SLOT_KIND_OCEAN) {
        ms->mat_data.flags[1] = 1.0f;
    }
    ms->mat_dirty = 1u;
    return 0;
}

/* @derived FTexture2DResource::InitRHI (ShooterGame.pdb) */
int32_t ark_wgpu_pool_upload_tex(
    uint32_t pool_idx,
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len
) {
    if (!g_host.device || pool_idx >= MAX_TEX_POOL) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(fmt_code, width, height, pixels, len, &tex, &view);
    if (rc != 0) return rc;
    if (g_host.tex_pool[pool_idx].view) g_api.wgpuTextureViewRelease(g_host.tex_pool[pool_idx].view);
    if (g_host.tex_pool[pool_idx].tex) g_api.wgpuTextureRelease(g_host.tex_pool[pool_idx].tex);
    g_host.tex_pool[pool_idx].tex = tex;
    g_host.tex_pool[pool_idx].view = view;
    g_host.tex_pool[pool_idx].active = 1u;
    return 0;
}

/* @derived FMaterialRenderProxy::GetMaterialWithFallback (ShooterGame.pdb) */
int32_t ark_wgpu_slot_use_pool_tex(uint32_t slot, uint32_t is_normal, uint32_t pool_idx) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || pool_idx >= MAX_TEX_POOL) return -1;
    PoolTexSlot *pt = &g_host.tex_pool[pool_idx];
    if (!pt->active || !pt->view) return -2;
    MeshSlot *ms = &g_host.meshes[slot];
    if (is_normal) {
        if (ms->norm_view && !ms->norm_is_pooled) g_api.wgpuTextureViewRelease(ms->norm_view);
        if (ms->norm_tex && !ms->norm_is_pooled) g_api.wgpuTextureRelease(ms->norm_tex);
        ms->norm_tex = pt->tex;
        ms->norm_view = pt->view;
        ms->norm_is_pooled = 1u;
        if (ms->slot_kind != SLOT_KIND_OCEAN) ms->mat_data.flags[1] = 1.0f;
    } else {
        if (ms->diff_view && !ms->diff_is_pooled) g_api.wgpuTextureViewRelease(ms->diff_view);
        if (ms->diff_tex && !ms->diff_is_pooled) g_api.wgpuTextureRelease(ms->diff_tex);
        ms->diff_tex = pt->tex;
        ms->diff_view = pt->view;
        ms->diff_is_pooled = 1u;
        ms->mat_data.flags[0] = 1.0f;
    }
    ms->mat_dirty = 1u;
    return 0;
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
    ms->mat_dirty = 1u;
    return 0;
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
    ms->mat_dirty = 1u;
    return 0;
}

int32_t ark_wgpu_mark_slot_kind(uint32_t slot, uint32_t kind) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS) return -1;
    g_host.meshes[slot].slot_kind = (uint8_t)kind;
    if (kind == SLOT_KIND_OCEAN) {
        MeshSlot *om = &g_host.meshes[slot];
        om->mat_data.flags[0] = 0.042f; om->mat_data.flags[1] = 0.088f;
        om->mat_data.flags[2] = 0.018f; om->mat_data.flags[3] = 0.012f;
        om->mat_data.tuning[0] = 0.035f; om->mat_data.tuning[1] = 0.24f;
        om->mat_data.tuning[2] = 0.96f; om->mat_data.tuning[3] = 0.30f;
        om->mat_data.emissive_col[0] = 0.008f; om->mat_data.emissive_col[1] = 0.048f;
        om->mat_data.emissive_col[2] = 0.072f; om->mat_data.emissive_col[3] = 0.62f;
        om->mat_dirty = 1u;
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
    g_host.land_data.p0[2] = detail_scale * 0.27f;
    g_host.land_data.p0[3] = normal_strength;
    g_host.land_data.p1[0] = 0.28f;
    g_host.land_data.p1[1] = 1.00f; /* Real cooked Water Line Height = 100 uu (MI_RiverRocks / TheIsland) */
    g_host.land_data.p1[2] = 0.88f;
    g_host.land_data.p1[3] = 0.16f;
    g_host.land_data.p2[0] = 0.48f;
    g_host.land_data.p2[1] = 0.58f;
    g_host.land_data.p2[2] = 0.18f;
    g_host.land_data.p2[3] = 0.40f;
    (void)macro_scale;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.land_uni_buf, 0, &g_host.land_data, sizeof(LandUniformData));
    return 0;
}

/* Binds real cooked ocean FX textures (0=causticsmask_2k, 1=underwater_reflection_rgbm, 2=waterfoam) to @group(2).
 * @derived PrimalEarth/Environment/water/causticsmask_2k.uasset, underwater_reflection_rgbm.uasset, waterfoam.uasset */
int32_t ark_wgpu_set_ocean_fx_tex(
    uint32_t kind,
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len
) {
    if (!g_host.device || kind > 2u) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(fmt_code, width, height, pixels, len, &tex, &view);
    if (rc != 0) return rc;
    if (kind == 0u) {
        if (g_host.ocean_caustics_view) g_api.wgpuTextureViewRelease(g_host.ocean_caustics_view);
        if (g_host.ocean_caustics_tex) g_api.wgpuTextureRelease(g_host.ocean_caustics_tex);
        g_host.ocean_caustics_tex = tex; g_host.ocean_caustics_view = view;
    } else if (kind == 1u) {
        if (g_host.ocean_refl_view) g_api.wgpuTextureViewRelease(g_host.ocean_refl_view);
        if (g_host.ocean_refl_tex) g_api.wgpuTextureRelease(g_host.ocean_refl_tex);
        g_host.ocean_refl_tex = tex; g_host.ocean_refl_view = view;
    } else {
        if (g_host.ocean_foam_view) g_api.wgpuTextureViewRelease(g_host.ocean_foam_view);
        if (g_host.ocean_foam_tex) g_api.wgpuTextureRelease(g_host.ocean_foam_tex);
        g_host.ocean_foam_tex = tex; g_host.ocean_foam_view = view;
    }
    return rebuild_ocean_extra_bg();
}

/* Uploads Wildcard's real cooked 256x16 ColorLookupTable (`t_colorenhance_lut.uasset`) into the 16x16x16
 * 3D LUT bound to FPostProcessTonemapPS0 and stores real cooked Global_PostProcess_Blueprint_C &
 * DayCycleManager3 lighting/tonemapper parameters parsed from theisland.umap.
 * @derived PrimalEarth/Effects/PostProcess/t_colorenhance_lut.uasset, FPostProcessTonemapPS0 */
int32_t ark_wgpu_set_post_process(
    const uint8_t *lut_rgba,
    size_t lut_len,
    uint32_t lut_w,
    uint32_t lut_h,
    const uint8_t *pp_bytes,
    size_t pp_len
) {
    if (!g_host.device || !g_host.queue) return -1;
    if (pp_bytes && pp_len >= 4u) {
        size_t n_floats = pp_len / 4u;
        if (n_floats > 20u) n_floats = 20u;
        memcpy(g_host.pp_cfg, pp_bytes, n_floats * 4u);
        g_host.pp_cfg_set = 1u;
    }
    if (lut_rgba && lut_w == 256u && lut_h == 16u && lut_len >= (size_t)256u * 16u * 4u && g_host.lut_3d_tex) {
        uint8_t lut3d[16 * 16 * 16 * 4];
        for (uint32_t b = 0; b < 16u; b++) {
            for (uint32_t g = 0; g < 16u; g++) {
                for (uint32_t r = 0; r < 16u; r++) {
                    size_t src_idx = ((size_t)g * 256u + (size_t)(b * 16u + r)) * 4u;
                    size_t dst_idx = ((size_t)(b * 16u + g) * 16u + (size_t)r) * 4u;
                    lut3d[dst_idx + 0u] = lut_rgba[src_idx + 0u];
                    lut3d[dst_idx + 1u] = lut_rgba[src_idx + 1u];
                    lut3d[dst_idx + 2u] = lut_rgba[src_idx + 2u];
                    lut3d[dst_idx + 3u] = 255u;
                }
            }
        }
        WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        dst.texture = g_host.lut_3d_tex; dst.aspect = WGPUTextureAspect_All;
        WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
        lay.bytesPerRow = 16u * 4u; lay.rowsPerImage = 16u;
        WGPUExtent3D ext = { 16, 16, 16 };
        g_api.wgpuQueueWriteTexture(g_host.queue, &dst, lut3d, sizeof(lut3d), &lay, &ext);
    }
    return 0;
}

/* Uploads Wildcard's real cooked sky cloud texture (`Engine/Content/EngineSky/T_Sky_Clouds_M.uasset`)
 * and `C_Sky_Cloud_Color.uasset` / `TheIsland_LessFog_Manual` parameters for Pass 2.6 sky clouds.
 * @derived Engine/Content/EngineSky/T_Sky_Clouds_M.uasset, Engine/Content/EngineSky/C_Sky_Cloud_Color.uasset */
int32_t ark_wgpu_set_sky_clouds(
    uint32_t fmt_code,
    uint32_t width,
    uint32_t height,
    const uint8_t *pixels,
    size_t len,
    float cloud_r,
    float cloud_g,
    float cloud_b,
    float cloudiness,
    float edge_sharp
) {
    if (!g_host.device) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(fmt_code, width, height, pixels, len, &tex, &view);
    if (rc != 0) return rc;
    if (g_host.sky_clouds_view) g_api.wgpuTextureViewRelease(g_host.sky_clouds_view);
    if (g_host.sky_clouds_tex) g_api.wgpuTextureRelease(g_host.sky_clouds_tex);
    g_host.sky_clouds_tex = tex;
    g_host.sky_clouds_view = view;
    g_host.cloud_col[0] = cloud_r; g_host.cloud_col[1] = cloud_g; g_host.cloud_col[2] = cloud_b; g_host.cloud_col[3] = 1.0f;
    g_host.cloud_params[0] = cloudiness; g_host.cloud_params[1] = edge_sharp; g_host.cloud_params[2] = 0.0f; g_host.cloud_params[3] = 0.0f;
    g_host.sky_clouds_ready = 1u;
    if (g_host.sky_clouds_bg) { g_api.wgpuBindGroupRelease(g_host.sky_clouds_bg); g_host.sky_clouds_bg = NULL; }
    if (g_host.sky_clouds_bgl && g_host.sky_clouds_cb && g_host.gbuf_depth_view && g_host.linear_sampler) {
        WGPUBindGroupEntry sce[4] = {
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
            WGPU_BIND_GROUP_ENTRY_INIT, WGPU_BIND_GROUP_ENTRY_INIT,
        };
        sce[0].binding = 0; sce[0].buffer = g_host.sky_clouds_cb; sce[0].size = 208u;
        sce[1].binding = 1; sce[1].textureView = g_host.gbuf_depth_view;
        sce[2].binding = 2; sce[2].textureView = g_host.sky_clouds_view;
        sce[3].binding = 3; sce[3].sampler = g_host.linear_sampler;
        WGPUBindGroupDescriptor scbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        scbgd.layout = g_host.sky_clouds_bgl; scbgd.entryCount = 4; scbgd.entries = sce;
        g_host.sky_clouds_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &scbgd);
    }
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
        uint32_t pba_fmt = (i == 0u) ? ARK_TEX_RGBA8_SRGB : ARK_TEX_RGBA8;
        int32_t rc = create_gpu_texture_2d(pba_fmt, ws[i], hs[i], ptrs[i], lens[i], &tex, &view);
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

/* @derived FProjectedShadowInfo::SetupWholeSceneProjection / FDirectionalLightSceneProxy::GetShadowSplitBounds (ShooterGame.pdb) */
static void build_ortho_light_vp_c(
    float cx, float cy, float cz,
    float sx, float sy, float sz,
    float radius, float depth_span,
    float out_col[16]
) {
    float sl = sqrtf(sx * sx + sy * sy + sz * sz);
    if (sl < 1e-6f) { sx = 0.4f; sy = 0.8f; sz = 0.4f; sl = sqrtf(sx * sx + sy * sy + sz * sz); }
    float fx = -sx / sl, fy = -sy / sl, fz = -sz / sl;
    float ux = 0.0f, uy = 1.0f, uz = 0.0f;
    if (fabsf(fy) > 0.96f) { ux = 0.0f; uy = 0.0f; uz = 1.0f; }
    /* right = normalize(cross(f, up)) */
    float rx = fy * uz - fz * uy, ry = fz * ux - fx * uz, rz = fx * uy - fy * ux;
    float rl = sqrtf(rx * rx + ry * ry + rz * rz);
    if (rl > 1e-6f) { rx /= rl; ry /= rl; rz /= rl; }
    /* true_up = cross(right, f) */
    float tux = ry * fz - rz * fy, tuy = rz * fx - rx * fz, tuz = rx * fy - ry * fx;
    /* Snap center to shadow map texel grid in light space to eliminate shimmer */
    float texel = (2.0f * radius) / (float)SHADOW_MAP_SIZE;
    float lr = cx * rx + cy * ry + cz * rz;
    float lu = cx * tux + cy * tuy + cz * tuz;
    float lf = cx * fx + cy * fy + cz * fz;
    lr = floorf(lr / texel) * texel;
    lu = floorf(lu / texel) * texel;
    float scx = lr * rx + lu * tux + lf * fx;
    float scy = lr * ry + lu * tuy + lf * fy;
    float scz = lr * rz + lu * tuz + lf * fz;
    float ex = scx - fx * (depth_span * 0.5f);
    float ey = scy - fy * (depth_span * 0.5f);
    float ez = scz - fz * (depth_span * 0.5f);
    float inv_r = 1.0f / radius;
    float inv_d = 1.0f / depth_span;
    /* Column-major RH WebGPU ortho (x in [-1,1], y in [-1,1], z in [0,1] along f) */
    out_col[0]  = rx * inv_r;  out_col[1]  = tux * inv_r; out_col[2]  = fx * inv_d;  out_col[3]  = 0.0f;
    out_col[4]  = ry * inv_r;  out_col[5]  = tuy * inv_r; out_col[6]  = fy * inv_d;  out_col[7]  = 0.0f;
    out_col[8]  = rz * inv_r;  out_col[9]  = tuz * inv_r; out_col[10] = fz * inv_d;  out_col[11] = 0.0f;
    out_col[12] = -(ex * rx + ey * ry + ez * rz) * inv_r;
    out_col[13] = -(ex * tux + ey * tuy + ez * tuz) * inv_r;
    out_col[14] = -(ex * fx + ey * fy + ez * fz) * inv_d;
    out_col[15] = 1.0f;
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
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.uniform_buf, 0, ucopy, sizeof(ucopy));

    float vp_mat[16], light_vp_mat[16];
    memcpy(vp_mat, ucopy, 64u);
    memcpy(light_vp_mat, ucopy + 192u, 64u);
    CFrustum cam_frustum;
    extract_frustum_from_col_mat4(vp_mat, &cam_frustum);

    FrameStats fstats;
    memset(&fstats, 0, sizeof(fstats));
    uint8_t cam_vis[MAX_MESH_SLOTS];
    memset(cam_vis, 0, sizeof(cam_vis));
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
        fstats.total_active_slots++;
        if (ms->slot_kind == SLOT_KIND_VIEWMODEL || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT || frustum_accepts_slot(&cam_frustum, ms)) {
            cam_vis[i] = 1u;
            fstats.visible_slots++;
        } else {
            fstats.culled_slots++;
        }
    }

    /* Pack UE 4.5 DXBC constant buffers: 3-cascade FShadowProjectionPS3false, TDeferredLightPS, TDynamicSkyLightDiffusePS,
     * FPostProcessAmbientOcclusion*, TAtmosphericFogPS, FPostProcessBloomSetupPS, FPostProcessDownsamplePS1,
     * FPostProcessTonemapPS0 & FPostProcessAntiAliasingPS3 */
    float cascade_vp[SHADOW_CASCADES][16];
    CFrustum cascade_frust[SHADOW_CASCADES];
    {
        float u_f[96];
        memcpy(u_f, ucopy, sizeof(u_f));
        float inv_vp[16];
        memcpy(inv_vp, &u_f[16], 64u);
        float camx = u_f[32], camy = u_f[33], camz = u_f[34];
        float sx = u_f[36], sy = u_f[37], sz = u_f[38];
        float hr = u_f[40], hg = u_f[41], hb = u_f[42], fog_dens = u_f[43];
        float zr = u_f[44], zg = u_f[45], zb = u_f[46], expo = u_f[47];
        float sunr = u_f[64], sung = u_f[65], sunb = u_f[66], sh_str = u_f[67];
        float amb_sc = u_f[71];
        if (expo < 0.05f) expo = 1.0f;

        /* Extract camera basis (right, up, fwd) and proj_x from inv_vp for CSM cascades & SSAO */
        float c_fwd[3] = { 0.0f, 0.0f, 1.0f }, c_right[3] = { 1.0f, 0.0f, 0.0f }, c_up[3] = { 0.0f, 1.0f, 0.0f };
        float proj_x = 1.0f;
        {
            float w0x = inv_vp[8] + inv_vp[12], w0y = inv_vp[9] + inv_vp[13], w0z = inv_vp[10] + inv_vp[14], w0w = inv_vp[11] + inv_vp[15];
            float wrx = inv_vp[0] + w0x, wry = inv_vp[1] + w0y, wrz = inv_vp[2] + w0z, wrw = inv_vp[3] + w0w;
            float wux = inv_vp[4] + w0x, wuy = inv_vp[5] + w0y, wuz = inv_vp[6] + w0z, wuw = inv_vp[7] + w0w;
            if (fabsf(w0w) > 1e-6f && fabsf(wrw) > 1e-6f && fabsf(wuw) > 1e-6f) {
                float p0x = w0x / w0w, p0y = w0y / w0w, p0z = w0z / w0w;
                float prx = wrx / wrw, pry = wry / wrw, prz = wrz / wrw;
                float pux = wux / wuw, puy = wuy / wuw, puz = wuz / wuw;
                float fx = p0x - camx, fy = p0y - camy, fz = p0z - camz;
                float fl = sqrtf(fx * fx + fy * fy + fz * fz);
                float rx = prx - p0x, ry = pry - p0y, rz = prz - p0z;
                float rl = sqrtf(rx * rx + ry * ry + rz * rz);
                float ux = pux - p0x, uy = puy - p0y, uz = puz - p0z;
                float ul = sqrtf(ux * ux + uy * uy + uz * uz);
                if (fl > 1e-5f) { c_fwd[0] = fx / fl; c_fwd[1] = fy / fl; c_fwd[2] = fz / fl; }
                if (rl > 1e-5f) { c_right[0] = rx / rl; c_right[1] = ry / rl; c_right[2] = rz / rl; proj_x = fl / rl; }
                if (ul > 1e-5f) { c_up[0] = ux / ul; c_up[1] = uy / ul; c_up[2] = uz / ul; }
            }
        }

        /* [ShadowQuality@2] r.Shadow.CSM.MaxCascades=3, r.ShadowQuality=3 (16-tap PCF via FShadowProjectionPS3false) */
        const float c_rad[SHADOW_CASCADES]  = { 28.0f,  95.0f, 240.0f };
        const float c_fwd_d[SHADOW_CASCADES] = { 14.0f,  52.0f, 125.0f };
        const float c_bias[SHADOW_CASCADES] = { 0.0018f, 0.0028f, 0.0044f };
        const float c_depth[SHADOW_CASCADES] = { 420.0f, 640.0f, 920.0f };
        for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) {
            build_ortho_light_vp_c(
                camx + c_fwd[0] * c_fwd_d[ci],
                camy + c_fwd[1] * c_fwd_d[ci],
                camz + c_fwd[2] * c_fwd_d[ci],
                sx, sy, sz, c_rad[ci], c_depth[ci], cascade_vp[ci]
            );
            extract_frustum_from_col_mat4(cascade_vp[ci], &cascade_frust[ci]);
            if (g_host.shadow_cascade_buf[ci]) {
                uint8_t c_uni[FRAME_UNIFORM_BUF_SIZE];
                memcpy(c_uni, ucopy, sizeof(c_uni));
                memcpy(c_uni + 192u, cascade_vp[ci], 64u);
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.shadow_cascade_buf[ci], 0, c_uni, sizeof(c_uni));
            }
        }

        /* FShadowProjectionPS3false cb0[ci]/cb1: exact ScreenToShadowMatrix from inv_vp & cascade_vp[ci] */
        if (g_host.shadow_proj_cb1 && fabsf(inv_vp[11]) > 1e-9f) {
            float sp_cb1[43 * 4]; memset(sp_cb1, 0, sizeof(sp_cb1));
            float inv_a = 1.0f / inv_vp[11];
            float k = -inv_vp[15] * inv_a;
            float bw[4][4];
            for (int r = 0; r < 4; r++) {
                bw[0][r] = inv_vp[0 + r];
                bw[1][r] = inv_vp[4 + r];
                bw[2][r] = inv_vp[12 + r] + k * inv_vp[8 + r];
                bw[3][r] = inv_a * inv_vp[8 + r];
            }
            sp_cb1[39 * 4 + 2] = inv_vp[11];
            sp_cb1[39 * 4 + 3] = -inv_vp[15];
            sp_cb1[40 * 4 + 0] = 0.5f;  sp_cb1[40 * 4 + 1] = -0.5f;
            sp_cb1[40 * 4 + 2] = 0.5f;  sp_cb1[40 * 4 + 3] =  0.5f;
            sp_cb1[42 * 4 + 2] = 1.0f / (float)g_host.width;
            sp_cb1[42 * 4 + 3] = 1.0f / (float)g_host.height;
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.shadow_proj_cb1, 0, sp_cb1, sizeof(sp_cb1));

            for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) {
                if (!g_host.shadow_proj_cb0[ci]) continue;
                float sp_cb0[32 * 4]; memset(sp_cb0, 0, sizeof(sp_cb0));
                for (int c = 0; c < 4; c++) {
                    float sx0 = cascade_vp[ci][0] * bw[c][0] + cascade_vp[ci][4] * bw[c][1] + cascade_vp[ci][8]  * bw[c][2] + cascade_vp[ci][12] * bw[c][3];
                    float sy0 = cascade_vp[ci][1] * bw[c][0] + cascade_vp[ci][5] * bw[c][1] + cascade_vp[ci][9]  * bw[c][2] + cascade_vp[ci][13] * bw[c][3];
                    float sz0 = cascade_vp[ci][2] * bw[c][0] + cascade_vp[ci][6] * bw[c][1] + cascade_vp[ci][10] * bw[c][2] + cascade_vp[ci][14] * bw[c][3];
                    float sw0 = cascade_vp[ci][3] * bw[c][0] + cascade_vp[ci][7] * bw[c][1] + cascade_vp[ci][11] * bw[c][2] + cascade_vp[ci][15] * bw[c][3];
                    sp_cb0[(27 + c) * 4 + 0] =  0.5f * sx0 + 0.5f * sw0;
                    sp_cb0[(27 + c) * 4 + 1] = -0.5f * sy0 + 0.5f * sw0;
                    sp_cb0[(27 + c) * 4 + 2] =  sz0 - (c == 3 ? c_bias[ci] : 0.0f);
                    sp_cb0[(27 + c) * 4 + 3] =  sw0;
                }
                sp_cb0[0 * 4 + 2] = 220.0f; /* ShadowTransitionScale */
                sp_cb0[1 * 4 + 0] = (float)SHADOW_MAP_SIZE;
                sp_cb0[1 * 4 + 1] = (float)SHADOW_MAP_SIZE;
                sp_cb0[1 * 4 + 2] = 1.0f / (float)SHADOW_MAP_SIZE;
                sp_cb0[1 * 4 + 3] = 1.0f / (float)SHADOW_MAP_SIZE;
                sp_cb0[26 * 4 + 1] = (sh_str > 0.05f ? sh_str : 0.85f); /* ShadowFadeFraction */
                sp_cb0[26 * 4 + 2] = 1.0f; /* ShadowSharpen */
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.shadow_proj_cb0[ci], 0, sp_cb0, sizeof(sp_cb0));
            }
        }

        /* Real UE 4.5 High SSAO constant buffers (FPostProcessAmbientOcclusionSetupPSTRUEFALSE, PS1000 & BasePassAO) */
        {
            uint32_t hw = (g_host.width > 1u) ? (g_host.width / 2u) : 1u;
            uint32_t hh = (g_host.height > 1u) ? (g_host.height / 2u) : 1u;
            if (g_host.ssao_setup_cb0 && g_host.ssao_setup_cb1) {
                float ss0[20 * 4]; memset(ss0, 0, sizeof(ss0));
                float ss1[40 * 4]; memset(ss1, 0, sizeof(ss1));
                ss0[19 * 4 + 1] = 100.0f; /* AO depth scale in meters */
                ss1[39 * 4 + 2] = inv_vp[11];
                ss1[39 * 4 + 3] = -inv_vp[15];
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.ssao_setup_cb0, 0, ss0, sizeof(ss0));
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.ssao_setup_cb1, 0, ss1, sizeof(ss1));
            }
            if (g_host.ssao_cb0 && g_host.ssao_cb1) {
                float ao0[24 * 4]; memset(ao0, 0, sizeof(ao0));
                float ao1[76 * 4]; memset(ao1, 0, sizeof(ao1));
                float aspect = (float)g_host.width / (float)(g_host.height ? g_host.height : 1u);
                ao0[0 * 4 + 2]  = 1.0f / (float)hw;
                ao0[0 * 4 + 3]  = 1.0f / (float)hh;
                ao0[16 * 4 + 0] =  0.5f * (float)hw;
                ao0[16 * 4 + 1] = -0.5f * (float)hh;
                ao0[16 * 4 + 2] =  0.5f * (float)hw;
                ao0[16 * 4 + 3] =  0.5f * (float)hh;
                ao0[19 * 4 + 0] = 95.0f;  /* FadeDistance (m) */
                ao0[19 * 4 + 1] = 100.0f; /* AO depth scale (m) */
                ao0[20 * 4 + 1] = 0.025f; /* Normal bias */
                ao0[21 * 4 + 0] = (float)hw / 64.0f;
                ao0[21 * 4 + 1] = (float)hh / 64.0f;
                ao0[21 * 4 + 2] = 0.085f; /* [PostProcessQuality@2] r.AmbientOcclusionRadiusScale=1.5 */
                ao0[21 * 4 + 3] = aspect;
                ao0[22 * 4 + 0] = 1.0f;
                ao0[22 * 4 + 2] = 0.0f;
                ao0[23 * 4 + 3] = (proj_x > 0.1f ? proj_x : 1.0f);
                /* World -> View 3x3 basis columns (cb1[8], cb1[9], cb1[10]) */
                ao1[8 * 4 + 0]  = c_right[0]; ao1[8 * 4 + 1]  = c_up[0]; ao1[8 * 4 + 2]  = c_fwd[0];
                ao1[9 * 4 + 0]  = c_right[1]; ao1[9 * 4 + 1]  = c_up[1]; ao1[9 * 4 + 2]  = c_fwd[1];
                ao1[10 * 4 + 0] = c_right[2]; ao1[10 * 4 + 1] = c_up[2]; ao1[10 * 4 + 2] = c_fwd[2];
                ao1[73 * 4 + 0] = 0.0f;
                ao1[75 * 4 + 3] = 0.12f;
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.ssao_cb0, 0, ao0, sizeof(ao0));
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.ssao_cb1, 0, ao1, sizeof(ao1));
            }
            if (g_host.basepass_ao_cb0) {
                float ba0[24 * 4]; memset(ba0, 0, sizeof(ba0));
                float ao_int = (g_host.pp_cfg_set && g_host.pp_cfg[16] > 0.05f) ? fminf(g_host.pp_cfg[16] * 0.65f, 1.0f) : 0.72f;
                ba0[23 * 4 + 2] = ao_int; /* AmbientOcclusionIntensity from Global_PostProcess_Blueprint_C */
                g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.basepass_ao_cb0, 0, ba0, sizeof(ba0));
            }
        }

        /* Read real cooked Global_PostProcess_Blueprint_C / DayCycleManager3 / TrueSkySequenceActor_0 parameters */
        float pp_sat        = g_host.pp_cfg_set ? g_host.pp_cfg[0] : 1.0f;
        float pp_contrast   = g_host.pp_cfg_set ? g_host.pp_cfg[1] : 0.0f;
        float pp_sh_r       = g_host.pp_cfg_set ? g_host.pp_cfg[2] : 1.0f;
        float pp_sh_g       = g_host.pp_cfg_set ? g_host.pp_cfg[3] : 1.0f;
        float pp_sh_b       = g_host.pp_cfg_set ? g_host.pp_cfg[4] : 1.0f;
        float pp_sh_amt     = g_host.pp_cfg_set ? g_host.pp_cfg[5] : 0.0f;
        float pp_bloom_int  = g_host.pp_cfg_set ? g_host.pp_cfg[6] : 0.35f;
        float pp_bloom_thr  = g_host.pp_cfg_set ? g_host.pp_cfg[7] : 1.0f;
        float pp_dir_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[10] > 0.05f) ? g_host.pp_cfg[10] : 3.2f;
        float pp_sky_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[11] > 0.01f) ? g_host.pp_cfg[11] : 0.25f;
        float pp_ts_bright  = (g_host.pp_cfg_set && g_host.pp_cfg[12] > 0.1f)  ? g_host.pp_cfg[12] : 1.5f;
        float pp_ts_r       = (g_host.pp_cfg_set && g_host.pp_cfg[13] > 0.05f) ? g_host.pp_cfg[13] : 1.0f;
        float pp_ts_g       = (g_host.pp_cfg_set && g_host.pp_cfg[14] > 0.05f) ? g_host.pp_cfg[14] : 1.0f;
        float pp_ts_b       = (g_host.pp_cfg_set && g_host.pp_cfg[15] > 0.05f) ? g_host.pp_cfg[15] : 1.0f;
        float pp_ibl_mult   = (g_host.pp_cfg_set && g_host.pp_cfg[17] > 0.05f) ? g_host.pp_cfg[17] : 0.5f;

        /* Real UE 4.5 High HDR Bloom & FXAA constant buffers */
        if (g_host.bloom_setup_cb0) {
            float bs0[19 * 4]; memset(bs0, 0, sizeof(bs0));
            bs0[0 * 4 + 2]  = 1.0f / (float)g_host.width;
            bs0[0 * 4 + 3]  = 1.0f / (float)g_host.height;
            bs0[18 * 4 + 0] = (pp_bloom_thr > 0.1f ? pp_bloom_thr + 0.85f : 1.40f); /* BloomThreshold */
            bs0[18 * 4 + 1] = expo;  /* EyeAdaptation exposure into vs_bloom_setup_dxbc -> in1.x */
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.bloom_setup_cb0, 0, bs0, sizeof(bs0));
        }
        {
            uint32_t sw = (g_host.width > 1u) ? (g_host.width / 2u) : 1u;
            uint32_t sh = (g_host.height > 1u) ? (g_host.height / 2u) : 1u;
            for (uint32_t di = 0; di < 2u; di++) {
                if (g_host.downsample_cb0[di]) {
                    float ds0[4] = { 0.0f, 0.0f, 1.0f / (float)sw, 1.0f / (float)sh };
                    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.downsample_cb0[di], 0, ds0, sizeof(ds0));
                }
                sw = (sw > 1u) ? (sw / 2u) : 1u;
                sh = (sh > 1u) ? (sh / 2u) : 1u;
            }
        }
        if (g_host.fxaa_cb0) {
            /* [AntiAliasingQuality@2] r.PostProcessAAQuality=3 -> FPostProcessAntiAliasingPS3 exact FXAA params */
            float fx0[25 * 4]; memset(fx0, 0, sizeof(fx0));
            float inv_w = 1.0f / (float)g_host.width;
            float inv_h = 1.0f / (float)g_host.height;
            fx0[20 * 4 + 2] = 0.5f * inv_w;
            fx0[20 * 4 + 3] = 0.5f * inv_h;
            fx0[21 * 4 + 2] = 2.0f * inv_w;
            fx0[21 * 4 + 3] = 2.0f * inv_h;
            fx0[23 * 4 + 3] = 8.0f;   /* fxaaConsoleEdgeSharpness */
            fx0[24 * 4 + 0] = 0.125f; /* fxaaConsoleEdgeThreshold */
            fx0[24 * 4 + 1] = 0.05f;  /* fxaaConsoleEdgeThresholdMin */
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.fxaa_cb0, 0, fx0, sizeof(fx0));
        }

        float dl_cb0[48 * 4]; memset(dl_cb0, 0, sizeof(dl_cb0));
        memcpy(&dl_cb0[0], inv_vp, 64u);
        dl_cb0[4 * 4 + 0] = camx; dl_cb0[4 * 4 + 1] = camy; dl_cb0[4 * 4 + 2] = camz; dl_cb0[4 * 4 + 3] = 1.0f;
        dl_cb0[46 * 4 + 3] = 1.0f;
        dl_cb0[47 * 4 + 3] = 1.0f;
        float dl_cb1[6 * 4]; memset(dl_cb1, 0, sizeof(dl_cb1));
        /* DayCycleManager3::SM4DirLightMult & GlobalTrueSkyColorMultiplier warm directional key radiance */
        float sun_scale = pp_dir_mult * 0.34f;
        dl_cb1[1 * 4 + 0] = sunr * sun_scale * pp_ts_r * 1.05f;
        dl_cb1[1 * 4 + 1] = sung * sun_scale * pp_ts_g * 1.00f;
        dl_cb1[1 * 4 + 2] = sunb * sun_scale * pp_ts_b * 0.89f;
        dl_cb1[2 * 4 + 0] = sx;
        dl_cb1[2 * 4 + 1] = sy;
        dl_cb1[2 * 4 + 2] = sz;
        uint32_t sh_en = (g_host.shadow_proj_pipeline && g_host.shadow_proj_bg[0]) ? 1u : 0u;
        memcpy(&dl_cb1[5 * 4 + 0], &sh_en, 4u);
        if (g_host.def_light_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.def_light_cb0, 0, dl_cb0, sizeof(dl_cb0));
        if (g_host.def_light_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.def_light_cb1, 0, dl_cb1, sizeof(dl_cb1));

        /* DayCycleManager3::SM4SkyLightMult & SkyIBLIntensityMultiplier cool sky ambient fill */
        float sky_cb0[16]; memset(sky_cb0, 0, sizeof(sky_cb0));
        sky_cb0[7] = fmaxf(0.14f, fminf(pp_sky_mult * 1.5f * pp_ibl_mult + 0.09f, 0.21f));
        float sky_cb1[130 * 4]; memset(sky_cb1, 0, sizeof(sky_cb1));
        sky_cb1[46 * 4 + 3] = 1.0f;
        sky_cb1[114 * 4 + 0] = 1.0f; sky_cb1[114 * 4 + 1] = 1.0f; sky_cb1[114 * 4 + 2] = 1.0f; sky_cb1[114 * 4 + 3] = 1.0f;
        float sky_gain = 0.52f + 0.32f * fminf(amb_sc, 1.2f);
        float base_r = (hr * 0.42f + zr * 0.58f) * sky_gain + sunr * 0.06f;
        float base_g = (hg * 0.42f + zg * 0.58f) * sky_gain + sung * 0.06f;
        float base_b = (hb * 0.42f + zb * 0.58f) * sky_gain + sunb * 0.08f;
        sky_cb1[115 * 4 + 0] = sunr * 0.18f * sx;
        sky_cb1[115 * 4 + 1] = sunr * 0.18f * sy + (zr - hr) * 0.22f;
        sky_cb1[115 * 4 + 2] = sunr * 0.18f * sz;
        sky_cb1[115 * 4 + 3] = base_r;
        sky_cb1[116 * 4 + 0] = sung * 0.18f * sx;
        sky_cb1[116 * 4 + 1] = sung * 0.18f * sy + (zg - hg) * 0.22f;
        sky_cb1[116 * 4 + 2] = sung * 0.18f * sz;
        sky_cb1[116 * 4 + 3] = base_g;
        sky_cb1[117 * 4 + 0] = sunb * 0.18f * sx;
        sky_cb1[117 * 4 + 1] = sunb * 0.18f * sy + (zb - hb) * 0.22f;
        sky_cb1[117 * 4 + 2] = sunb * 0.18f * sz;
        sky_cb1[117 * 4 + 3] = base_b;
        if (g_host.skylight_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.skylight_cb0, 0, sky_cb0, sizeof(sky_cb0));
        if (g_host.skylight_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.skylight_cb1, 0, sky_cb1, sizeof(sky_cb1));

        /* TAtmosphericFogPS<E_EnableAll> cb0/cb1 (UE 4.5 Z-up cm coordinates, TrueSkySequenceActor_0::Brightness) */
        if (g_host.atmo_fog_cb0 && g_host.atmo_fog_cb1) {
            float af_cb0[4] = { 1.0f, 1.0f, 1.0f, 1.0f };
            float af_cb1[110 * 4]; memset(af_cb1, 0, sizeof(af_cb1));
            memcpy(&af_cb1[0], inv_vp, 64u);
            af_cb1[4 * 4 + 0] = camx; af_cb1[4 * 4 + 1] = camy; af_cb1[4 * 4 + 2] = camz; af_cb1[4 * 4 + 3] = 1.0f;
            float near_inv = fabsf(inv_vp[15]) > 1e-6f ? inv_vp[15] : 8.333333f;
            af_cb1[39 * 4 + 2] = -(near_inv - 1e-6f) * 0.01f;
            af_cb1[39 * 4 + 3] = -near_inv * 0.01f;
            af_cb1[43 * 4 + 0] = 0.0f;
            af_cb1[43 * 4 + 1] = 0.0f;
            af_cb1[43 * 4 + 2] = (camy > 1.0f ? camy * 100.0f : 100.0f);
            af_cb1[104 * 4 + 0] = sx;
            af_cb1[104 * 4 + 1] = sz;
            af_cb1[104 * 4 + 2] = sy;
            af_cb1[104 * 4 + 3] = 1.0f;
            af_cb1[105 * 4 + 0] = (fog_dens > 0.01f ? fminf(fog_dens * 3.0f, 0.70f) : 0.48f);
            af_cb1[105 * 4 + 1] = 2.1f;
            af_cb1[105 * 4 + 2] = 0.0f;
            af_cb1[105 * 4 + 3] = -100000.0f;
            af_cb1[106 * 4 + 0] = 1.0f;
            af_cb1[106 * 4 + 1] = 1.0f;
            af_cb1[106 * 4 + 2] = 1.0f;
            af_cb1[106 * 4 + 3] = 8.0f;
            af_cb1[107 * 4 + 0] = 0.15f;
            af_cb1[107 * 4 + 1] = 0.0f;
            af_cb1[107 * 4 + 2] = 1.0f;
            uint32_t alt_n = 32u; memcpy(&af_cb1[108 * 4 + 0], &alt_n, 4u);
            float sky_rad = 4.2f + fminf(pp_ts_bright, 3.0f) * 0.95f;
            af_cb1[109 * 4 + 0] = sunr * sky_rad * 0.88f * pp_ts_r;
            af_cb1[109 * 4 + 1] = sung * sky_rad * 0.98f * pp_ts_g;
            af_cb1[109 * 4 + 2] = sunb * sky_rad * 1.18f * pp_ts_b;
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.atmo_fog_cb0, 0, af_cb0, sizeof(af_cb0));
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.atmo_fog_cb1, 0, af_cb1, sizeof(af_cb1));
        }

        if (g_host.sky_clouds_cb && g_host.sky_clouds_ready) {
            float sc_buf[52]; memset(sc_buf, 0, sizeof(sc_buf));
            memcpy(&sc_buf[0], inv_vp, 64u);
            sc_buf[16] = camx; sc_buf[17] = camy; sc_buf[18] = camz; sc_buf[19] = 1.0f;
            sc_buf[20] = sx;   sc_buf[21] = sy;   sc_buf[22] = sz;   sc_buf[23] = 0.0f;
            sc_buf[24] = dl_cb1[1 * 4 + 0] * 0.32f;
            sc_buf[25] = dl_cb1[1 * 4 + 1] * 0.32f;
            sc_buf[26] = dl_cb1[1 * 4 + 2] * 0.32f;
            sc_buf[27] = 1.0f;
            float c_boost = 0.72f + fminf(pp_ts_bright, 3.0f) * 0.22f;
            sc_buf[28] = g_host.cloud_col[0] * c_boost * pp_ts_r;
            sc_buf[29] = g_host.cloud_col[1] * c_boost * pp_ts_g;
            sc_buf[30] = g_host.cloud_col[2] * c_boost * pp_ts_b;
            sc_buf[31] = 1.0f;
            float cov = fmaxf(0.05f, fminf(g_host.cloud_params[0], 0.95f));
            float thresh = 1.0f - cov * 1.15f;
            float inv_span = 1.0f / fmaxf(1.0f - thresh, 0.18f);
            float tm = u_f[39];
            /* cfg0: depth_thresh, depth_inv_span, inv_two_pi, inv_half_pi */
            sc_buf[32] = 0.99985f; sc_buf[33] = 10000.0f; sc_buf[34] = 0.15915494f; sc_buf[35] = 0.63661977f;
            /* cfg1: cloud_thresh, cloud_inv_span, hor_fade_start, hor_fade_inv_span */
            sc_buf[36] = thresh;   sc_buf[37] = inv_span; sc_buf[38] = 0.025f;      sc_buf[39] = 6.90f;
            /* cfg2: pan_u1, pan_u2, max_alpha, layer_mix */
            sc_buf[40] = tm * 0.0012f; sc_buf[41] = -tm * 0.0008f + 0.37f; sc_buf[42] = 0.88f; sc_buf[43] = 0.34f;
            /* shade_lo & shade_hi from C_Sky_Cloud_Color / TheIsland_LessFog_Manual */
            sc_buf[44] = 0.62f; sc_buf[45] = 0.72f; sc_buf[46] = 0.88f; sc_buf[47] = 0.0f;
            sc_buf[48] = 1.06f; sc_buf[49] = 1.04f; sc_buf[50] = 1.00f; sc_buf[51] = 0.0f;
            g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.sky_clouds_cb, 0, sc_buf, sizeof(sc_buf));
        }

        /* Exact UE 4.5 FPostProcessTonemapPS0 constant buffer driven by Global_PostProcess_Blueprint_C */
        float tm_cb0[33 * 4]; memset(tm_cb0, 0, sizeof(tm_cb0));
        float sat = (pp_sat > 0.1f && pp_sat < 2.5f) ? fminf(pp_sat * 1.08f, 1.35f) : 1.08f;
        float inv_s = 1.0f - sat;
        tm_cb0[18 * 4 + 1] = 1.0f + fmaxf(0.0f, fminf(pp_contrast, 0.35f)); /* FilmContrast */
        /* ColorSaturation 3x3 matrix (Rec.709 / UE4 luma weights 0.3, 0.59, 0.11) */
        tm_cb0[19 * 4 + 0] = sat + inv_s * 0.30f; tm_cb0[19 * 4 + 1] = inv_s * 0.59f;       tm_cb0[19 * 4 + 2] = inv_s * 0.11f;
        tm_cb0[20 * 4 + 0] = inv_s * 0.30f;       tm_cb0[20 * 4 + 1] = sat + inv_s * 0.59f; tm_cb0[20 * 4 + 2] = inv_s * 0.11f;
        tm_cb0[21 * 4 + 0] = inv_s * 0.30f;       tm_cb0[21 * 4 + 1] = inv_s * 0.59f;       tm_cb0[21 * 4 + 2] = sat + inv_s * 0.11f;
        /* Filmic shoulder curve (r0 * 1.28) / (r0 + 0.40) preserving golden highlight luminance & rich shadows */
        tm_cb0[22 * 4 + 1] = 1.0f; tm_cb0[22 * 4 + 3] = 0.40f;
        tm_cb0[23 * 4 + 0] = 1.28f;
        /* FilmShadowTint + FilmShadowTintAmount (cool shadows, pure warm sunlit highlights) */
        float sh_blend = fmaxf(0.0f, fminf(pp_sh_amt, 1.0f)) * 0.38f;
        tm_cb0[24 * 4 + 0] = 0.30f * 4.5f; tm_cb0[24 * 4 + 1] = 0.59f * 4.5f; tm_cb0[24 * 4 + 2] = 0.11f * 4.5f;
        tm_cb0[25 * 4 + 0] = 1.0f;         tm_cb0[25 * 4 + 1] = 1.0f;         tm_cb0[25 * 4 + 2] = 1.0f;
        tm_cb0[26 * 4 + 0] = (pp_sh_r - 1.0f) * sh_blend;
        tm_cb0[26 * 4 + 1] = (pp_sh_g - 1.0f) * sh_blend;
        tm_cb0[26 * 4 + 2] = (pp_sh_b - 1.0f) * sh_blend;
        float bloom_int = (g_host.bloom_setup_pipeline && g_host.bloom_setup_bg)
            ? fmaxf(0.08f, fminf(pp_bloom_int * 0.09f, 0.26f)) : 1.0f;
        tm_cb0[27 * 4 + 0] = bloom_int; tm_cb0[27 * 4 + 1] = bloom_int; tm_cb0[27 * 4 + 2] = bloom_int;
        tm_cb0[32 * 4 + 1] = 1.0f;
        float tm_cb1[4] = { expo, expo, expo, 1.0f };
        if (g_host.tonemap_cb0) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.tonemap_cb0, 0, tm_cb0, sizeof(tm_cb0));
        if (g_host.tonemap_cb1) g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.tonemap_cb1, 0, tm_cb1, sizeof(tm_cb1));
    }

    /* Flush any dirty per-slot material bind groups once before encoding passes */
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (ms->active && ms->mat_dirty) {
            rebuild_slot_mat_bg(ms);
            ms->mat_dirty = 0u;
        }
    }

    WGPUCommandEncoderDescriptor ced = WGPU_COMMAND_ENCODER_DESCRIPTOR_INIT;
    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, &ced);

    /* Pass 1: 5-MRT UE 4.5 Deferred G-Buffer (rt0..rt3 + rt4 R32Float scene depth) */
    WGPURenderPassColorAttachment gcas[5] = {
        WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT,
        WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT, WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT,
        WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT,
    };
    gcas[0].view = g_host.gbuf_nrm_view;   gcas[0].loadOp = WGPULoadOp_Clear; gcas[0].storeOp = WGPUStoreOp_Store; gcas[0].clearValue = (WGPUColor){ 0.5, 1.0, 0.5, 1.0 };
    gcas[1].view = g_host.gbuf_alb_view;   gcas[1].loadOp = WGPULoadOp_Clear; gcas[1].storeOp = WGPUStoreOp_Store; gcas[1].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    gcas[2].view = g_host.gbuf_msk_view;   gcas[2].loadOp = WGPULoadOp_Clear; gcas[2].storeOp = WGPUStoreOp_Store; gcas[2].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 0.0 };
    gcas[3].view = g_host.gbuf_dir_view;   gcas[3].loadOp = WGPULoadOp_Clear; gcas[3].storeOp = WGPUStoreOp_Store; gcas[3].clearValue = (WGPUColor){ 0.0, 0.0, 0.0, 1.0 };
    gcas[4].view = g_host.gbuf_depth_view; gcas[4].loadOp = WGPULoadOp_Clear; gcas[4].storeOp = WGPUStoreOp_Store; gcas[4].clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view; da.depthLoadOp = WGPULoadOp_Clear; da.depthStoreOp = WGPUStoreOp_Store; da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 5; rpd.colorAttachments = gcas; rpd.depthStencilAttachment = &da;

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
    int has_masked_world = 0;
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
        if (ms->slot_kind == SLOT_KIND_VIEWMODEL || ms->slot_kind == SLOT_KIND_VIEWMODEL_GLOW || ms->slot_kind == SLOT_KIND_VIEWMODEL_TRANSLUCENT) { has_viewmodel = 1; continue; }
        if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_WORLD) continue;
        if (ms->mat_data.flags[2] > 0.0f && g_host.world_masked_earlyz_pipeline && g_host.world_masked_gbuf_pipeline) {
            has_masked_world = 1;
            continue;
        }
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

    /* Real UE 4.5 DDM_MaskedOnly Early-Z cutout (cooked DXBC PS[3], OP_DISCARD @ 0.33333) + Equal-depth G-buffer fill */
    if (has_masked_world && g_host.masked_cb_bg) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.world_masked_earlyz_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 2, g_host.masked_cb_bg, 0, NULL);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
        }
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.world_masked_gbuf_pipeline);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
            fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }

    if (g_host.ocean_pipeline && g_host.ocean_extra_bg) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.ocean_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 2, g_host.ocean_extra_bg, 0, NULL);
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

    /* Pass 1V: First-person viewmodel & 5-emitter TorchFire_FPV (opaque -> translucent smoke/heat -> additive core/licks/embers) */
    if (has_viewmodel) {
        WGPURenderPassColorAttachment vcas[5] = { gcas[0], gcas[1], gcas[2], gcas[3], gcas[4] };
        for (int k = 0; k < 5; k++) vcas[k].loadOp = WGPULoadOp_Load;
        WGPURenderPassDepthStencilAttachment vda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        vda.view = g_host.depth_view; vda.depthLoadOp = WGPULoadOp_Clear; vda.depthStoreOp = WGPUStoreOp_Store; vda.depthClearValue = 1.0f;
        WGPURenderPassDescriptor vrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        vrpd.colorAttachmentCount = 5; vrpd.colorAttachments = vcas; vrpd.depthStencilAttachment = &vda;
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
        g_api.wgpuRenderPassEncoderEnd(vpass);
        g_api.wgpuRenderPassEncoderRelease(vpass);
    }

    /* Pass 1.25: Real Wildcard UE 4.5 High 3-Cascade CSM (Depth+R32Float -> 16-tap PCF FShadowProjectionPS3false -> Min-blended LightAttenuationTexture) */
    if (g_host.shadow_pipeline && g_host.shadow_view && g_host.shadow_r32_view && g_host.shadow_proj_pipeline && g_host.light_atten_view) {
        for (uint32_t ci = 0; ci < SHADOW_CASCADES; ci++) {
            if (!g_host.shadow_cascade_bg[ci] || !g_host.shadow_proj_bg[ci]) continue;
            WGPURenderPassColorAttachment sca0 = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            sca0.view = g_host.shadow_r32_view; sca0.loadOp = WGPULoadOp_Clear; sca0.storeOp = WGPUStoreOp_Store;
            sca0.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
            WGPURenderPassDepthStencilAttachment sda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
            sda.view = g_host.shadow_view; sda.depthLoadOp = WGPULoadOp_Clear; sda.depthStoreOp = WGPUStoreOp_Store; sda.depthClearValue = 1.0f;
            WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
            srpd.colorAttachmentCount = 1; srpd.colorAttachments = &sca0; srpd.depthStencilAttachment = &sda;
            WGPURenderPassEncoder spass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
            /* Keep 1-texel border at 1.0 so ClampToEdge outside cascade frustum evaluates unshadowed (1.0) under Min blend */
            g_api.wgpuRenderPassEncoderSetScissorRect(spass, 1u, 1u, SHADOW_MAP_SIZE - 2u, SHADOW_MAP_SIZE - 2u);
            g_api.wgpuRenderPassEncoderSetPipeline(spass, g_host.shadow_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(spass, 0, g_host.shadow_cascade_bg[ci], 0, NULL);
            int has_masked_shadow = 0;
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                if (ms->slot_kind != SLOT_KIND_WORLD && ms->slot_kind != SLOT_KIND_LANDSCAPE) continue;
                /* Near cascade 0 (28m) never needs landscape self-shadow; far cascades skip tiny ground clutter */
                if (ci == 0u && ms->slot_kind == SLOT_KIND_LANDSCAPE) continue;
                if (ci >= 1u && ms->has_bounds && ms->slot_kind == SLOT_KIND_WORLD) {
                    float ex = ms->bounds_max[0] - ms->bounds_min[0];
                    float ey = ms->bounds_max[1] - ms->bounds_min[1];
                    float ez = ms->bounds_max[2] - ms->bounds_min[2];
                    if (ex < 2.5f && ey < 2.5f && ez < 2.5f) continue;
                }
                if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                if (ms->slot_kind == SLOT_KIND_WORLD && ms->mat_data.flags[2] > 0.0f && g_host.shadow_masked_earlyz_pipeline && g_host.shadow_masked_export_pipeline) {
                    if (ci < 2u) has_masked_shadow = 1;
                    continue;
                }
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(spass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(spass, ms->index_count, icount, 0, 0, 0);
                fstats.shadow_draw_calls++;
            }
            if (has_masked_shadow && g_host.masked_cb_bg) {
                g_api.wgpuRenderPassEncoderSetPipeline(spass, g_host.shadow_masked_earlyz_pipeline);
                g_api.wgpuRenderPassEncoderSetBindGroup(spass, 0, g_host.shadow_cascade_bg[ci], 0, NULL);
                g_api.wgpuRenderPassEncoderSetBindGroup(spass, 2, g_host.masked_cb_bg, 0, NULL);
                for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                    MeshSlot *ms = &g_host.meshes[i];
                    if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0 || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
                    if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                    WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                    uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                    g_api.wgpuRenderPassEncoderSetBindGroup(spass, 1, ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg, 0, NULL);
                    g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                    g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                    g_api.wgpuRenderPassEncoderSetIndexBuffer(spass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                    g_api.wgpuRenderPassEncoderDrawIndexed(spass, ms->index_count, icount, 0, 0, 0);
                }
                g_api.wgpuRenderPassEncoderSetPipeline(spass, g_host.shadow_masked_export_pipeline);
                g_api.wgpuRenderPassEncoderSetBindGroup(spass, 0, g_host.shadow_cascade_bg[ci], 0, NULL);
                for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                    MeshSlot *ms = &g_host.meshes[i];
                    if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0 || ms->slot_kind != SLOT_KIND_WORLD || ms->mat_data.flags[2] <= 0.0f) continue;
                    if (!frustum_accepts_slot(&cascade_frust[ci], ms)) continue;
                    WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                    uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                    g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                    g_api.wgpuRenderPassEncoderSetVertexBuffer(spass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                    g_api.wgpuRenderPassEncoderSetIndexBuffer(spass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                    g_api.wgpuRenderPassEncoderDrawIndexed(spass, ms->index_count, icount, 0, 0, 0);
                    fstats.shadow_draw_calls++;
                }
            }
            g_api.wgpuRenderPassEncoderEnd(spass);
            g_api.wgpuRenderPassEncoderRelease(spass);

            WGPURenderPassColorAttachment shca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            shca.view = g_host.light_atten_view;
            shca.loadOp = (ci == 0u) ? WGPULoadOp_Clear : WGPULoadOp_Load;
            shca.storeOp = WGPUStoreOp_Store;
            shca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
            WGPURenderPassDescriptor shrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; shrpd.colorAttachmentCount = 1; shrpd.colorAttachments = &shca;
            WGPURenderPassEncoder shp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &shrpd);
            g_api.wgpuRenderPassEncoderSetPipeline(shp, (ci == 0u || !g_host.shadow_proj_min_pipeline) ? g_host.shadow_proj_pipeline : g_host.shadow_proj_min_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(shp, 0, g_host.shadow_proj_bg[ci], 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(shp, 3, 1, 0, 0);
            g_api.wgpuRenderPassEncoderEnd(shp);
            g_api.wgpuRenderPassEncoderRelease(shp);
            fstats.main_draw_calls++;
        }
    }

    /* Pass 1.5: Real Wildcard UE 4.5 DXBC TDynamicSkyLightDiffusePS -> additive gbuf_dir_view */
    if (g_host.skylight_pipeline && g_host.skylight_bg) {
        WGPURenderPassColorAttachment sca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        sca.view = g_host.gbuf_dir_view; sca.loadOp = WGPULoadOp_Load; sca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor srpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; srpd.colorAttachmentCount = 1; srpd.colorAttachments = &sca;
        WGPURenderPassEncoder sp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &srpd);
        g_api.wgpuRenderPassEncoderSetPipeline(sp, g_host.skylight_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(sp, 0, g_host.skylight_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(sp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(sp);
        g_api.wgpuRenderPassEncoderRelease(sp);
        fstats.main_draw_calls++;
    }

    /* Pass 1.6: Real Wildcard UE 4.5 High SSAO (Setup 8 ops -> PS1000 768 ops -> BasePassAO 11 ops multiply onto SkyLight) */
    if (g_host.ssao_setup_pipeline && g_host.ssao_setup_bg && g_host.ssao_pipeline && g_host.ssao_bg && g_host.basepass_ao_pipeline && g_host.basepass_ao_bg) {
        WGPURenderPassColorAttachment ssca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        ssca.view = g_host.ssao_setup_view; ssca.loadOp = WGPULoadOp_Clear; ssca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor ssrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; ssrpd.colorAttachmentCount = 1; ssrpd.colorAttachments = &ssca;
        WGPURenderPassEncoder ssp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &ssrpd);
        g_api.wgpuRenderPassEncoderSetPipeline(ssp, g_host.ssao_setup_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(ssp, 0, g_host.ssao_setup_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(ssp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(ssp); g_api.wgpuRenderPassEncoderRelease(ssp);

        WGPURenderPassColorAttachment saca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        saca.view = g_host.ssao_view; saca.loadOp = WGPULoadOp_Clear; saca.storeOp = WGPUStoreOp_Store;
        saca.clearValue = (WGPUColor){ 1.0, 1.0, 1.0, 1.0 };
        WGPURenderPassDescriptor sarpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; sarpd.colorAttachmentCount = 1; sarpd.colorAttachments = &saca;
        WGPURenderPassEncoder sap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &sarpd);
        g_api.wgpuRenderPassEncoderSetPipeline(sap, g_host.ssao_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(sap, 0, g_host.ssao_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(sap, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(sap); g_api.wgpuRenderPassEncoderRelease(sap);

        WGPURenderPassColorAttachment baca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        baca.view = g_host.gbuf_dir_view; baca.loadOp = WGPULoadOp_Load; baca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor barpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; barpd.colorAttachmentCount = 1; barpd.colorAttachments = &baca;
        WGPURenderPassEncoder bap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &barpd);
        g_api.wgpuRenderPassEncoderSetPipeline(bap, g_host.basepass_ao_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(bap, 0, g_host.basepass_ao_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(bap, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(bap); g_api.wgpuRenderPassEncoderRelease(bap);
        fstats.main_draw_calls += 3u;
    }

    /* Pass 2: Real Wildcard UE 4.5 DXBC TDeferredLightPSfalsefalsefalsefalsefalse (with t5=3-cascade LightAttenuation) -> additive gbuf_dir_view */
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

    /* Pass 2.5: Real Wildcard UE 4.5 DXBC TAtmosphericFogPS<E_EnableAll> (540 SM5 ops) -> (One, SrcAlpha) onto gbuf_dir_view */
    if (g_host.atmo_fog_pipeline && g_host.atmo_fog_bg && g_host.atmo_luts_ready) {
        WGPURenderPassColorAttachment aca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        aca.view = g_host.gbuf_dir_view; aca.loadOp = WGPULoadOp_Load; aca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor arpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; arpd.colorAttachmentCount = 1; arpd.colorAttachments = &aca;
        WGPURenderPassEncoder ap = g_api.wgpuCommandEncoderBeginRenderPass(enc, &arpd);
        g_api.wgpuRenderPassEncoderSetPipeline(ap, g_host.atmo_fog_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(ap, 0, g_host.atmo_fog_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(ap, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(ap);
        g_api.wgpuRenderPassEncoderRelease(ap);
        fstats.main_draw_calls++;
    }

    /* Pass 2.6: Real cooked UE 4.5 Sky Cloud Dome (T_Sky_Clouds_M + C_Sky_Cloud_Color + TheIsland_LessFog_Manual) on sky pixels */
    if (g_host.sky_clouds_pipeline && g_host.sky_clouds_bg && g_host.sky_clouds_ready) {
        WGPURenderPassColorAttachment cca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        cca.view = g_host.gbuf_dir_view; cca.loadOp = WGPULoadOp_Load; cca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor crpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; crpd.colorAttachmentCount = 1; crpd.colorAttachments = &cca;
        WGPURenderPassEncoder cp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &crpd);
        g_api.wgpuRenderPassEncoderSetPipeline(cp, g_host.sky_clouds_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(cp, 0, g_host.sky_clouds_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(cp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(cp);
        g_api.wgpuRenderPassEncoderRelease(cp);
        fstats.main_draw_calls++;
    }

    /* Pass 2.75: Viewmodel Translucency (TorchFire_FPV Smoke/Heat + Additive Fire/Licks/Embers) AFTER sky & lighting,
     * exactly matching UE 4.5 RenderTranslucency order so translucent smoke dims bright sky cleanly behind additive fire! */
    if (has_viewmodel && (g_host.translucent_fx_pipeline || g_host.flame_pipeline || g_host.beam_pipeline)) {
        WGPURenderPassColorAttachment fcas[5] = { gcas[0], gcas[1], gcas[2], gcas[3], gcas[4] };
        for (int k = 0; k < 5; k++) fcas[k].loadOp = WGPULoadOp_Load;
        WGPURenderPassDepthStencilAttachment fda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        fda.view = g_host.depth_view; fda.depthLoadOp = WGPULoadOp_Load; fda.depthStoreOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor frpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        frpd.colorAttachmentCount = 5; frpd.colorAttachments = fcas; frpd.depthStencilAttachment = &fda;
        WGPURenderPassEncoder fpass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &frpd);
        g_api.wgpuRenderPassEncoderSetBindGroup(fpass, 0, g_host.frame_bg, 0, NULL);
        if (g_host.translucent_fx_pipeline) {
            g_api.wgpuRenderPassEncoderSetPipeline(fpass, g_host.translucent_fx_pipeline);
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_VIEWMODEL_TRANSLUCENT || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
                g_api.wgpuRenderPassEncoderSetBindGroup(fpass, 1, mbg, 0, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(fpass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(fpass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(fpass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(fpass, ms->index_count, icount, 0, 0, 0);
                fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
                fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
            }
        }
        if (g_host.beam_pipeline) {
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_VIEWMODEL_GLOW || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                WGPURenderPipeline p_use = (ms->mat_data.flags[0] > 0.5f && ms->mat_data.emissive_col[3] > 0.5f && g_host.flame_pipeline)
                    ? g_host.flame_pipeline : g_host.beam_pipeline;
                g_api.wgpuRenderPassEncoderSetPipeline(fpass, p_use);
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
                g_api.wgpuRenderPassEncoderSetBindGroup(fpass, 1, mbg, 0, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(fpass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(fpass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(fpass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(fpass, ms->index_count, icount, 0, 0, 0);
                fstats.main_draw_calls++; fstats.drawn_instances += (uint64_t)icount;
                fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
            }
        }
        g_api.wgpuRenderPassEncoderEnd(fpass);
        g_api.wgpuRenderPassEncoderRelease(fpass);
    }

    /* Pass 2.9: Real Wildcard UE 4.5 High HDR Bloom (FPostProcessBloomSetupPS -> 2x FPostProcessDownsamplePS1) */
    if (g_host.bloom_setup_pipeline && g_host.bloom_setup_bg && g_host.bloom_view[0]) {
        WGPURenderPassColorAttachment bca0 = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        bca0.view = g_host.bloom_view[0]; bca0.loadOp = WGPULoadOp_Clear; bca0.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor brpd0 = WGPU_RENDER_PASS_DESCRIPTOR_INIT; brpd0.colorAttachmentCount = 1; brpd0.colorAttachments = &bca0;
        WGPURenderPassEncoder bp0 = g_api.wgpuCommandEncoderBeginRenderPass(enc, &brpd0);
        g_api.wgpuRenderPassEncoderSetPipeline(bp0, g_host.bloom_setup_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(bp0, 0, g_host.bloom_setup_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(bp0, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(bp0); g_api.wgpuRenderPassEncoderRelease(bp0);
        fstats.main_draw_calls++;

        if (g_host.downsample_pipeline) {
            for (uint32_t di = 0; di < 2u; di++) {
                if (!g_host.downsample_bg[di] || !g_host.bloom_view[di + 1u]) continue;
                WGPURenderPassColorAttachment dca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
                dca.view = g_host.bloom_view[di + 1u]; dca.loadOp = WGPULoadOp_Clear; dca.storeOp = WGPUStoreOp_Store;
                WGPURenderPassDescriptor drpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; drpd.colorAttachmentCount = 1; drpd.colorAttachments = &dca;
                WGPURenderPassEncoder dp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &drpd);
                g_api.wgpuRenderPassEncoderSetPipeline(dp, g_host.downsample_pipeline);
                g_api.wgpuRenderPassEncoderSetBindGroup(dp, 0, g_host.downsample_bg[di], 0, NULL);
                g_api.wgpuRenderPassEncoderDraw(dp, 3, 1, 0, 0);
                g_api.wgpuRenderPassEncoderEnd(dp); g_api.wgpuRenderPassEncoderRelease(dp);
                fstats.main_draw_calls++;
            }
        }
    }

    /* Pass 3: Real Wildcard UE 4.5 DXBC FPostProcessTonemapPS0 (t0=gbuf_dir, t1=HDR bloom, t3=16^3 LUT) -> tonemap_view (sRGB + luma.a) */
    int use_fxaa = (g_host.fxaa_pipeline && g_host.fxaa_bg && g_host.tonemap_view) ? 1 : 0;
    if (g_host.tonemap_pipeline && g_host.tonemap_bg) {
        WGPURenderPassColorAttachment tca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        tca.view = use_fxaa ? g_host.tonemap_view : target_view;
        tca.loadOp = WGPULoadOp_Clear; tca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor trpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; trpd.colorAttachmentCount = 1; trpd.colorAttachments = &tca;
        WGPURenderPassEncoder tp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &trpd);
        g_api.wgpuRenderPassEncoderSetPipeline(tp, g_host.tonemap_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(tp, 0, g_host.tonemap_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(tp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(tp);
        g_api.wgpuRenderPassEncoderRelease(tp);
        fstats.main_draw_calls++;
    }

    /* Pass 3.5: Real Wildcard UE 4.5 High Anti-Aliasing (FPostProcessAntiAliasingPS3, 49 ops, [AntiAliasingQuality@2]) -> target_view */
    if (use_fxaa) {
        WGPURenderPassColorAttachment fca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        fca.view = target_view; fca.loadOp = WGPULoadOp_Clear; fca.storeOp = WGPUStoreOp_Store;
        WGPURenderPassDescriptor frpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; frpd.colorAttachmentCount = 1; frpd.colorAttachments = &fca;
        WGPURenderPassEncoder fp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &frpd);
        g_api.wgpuRenderPassEncoderSetPipeline(fp, g_host.fxaa_pipeline);
        g_api.wgpuRenderPassEncoderSetBindGroup(fp, 0, g_host.fxaa_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderDraw(fp, 3, 1, 0, 0);
        g_api.wgpuRenderPassEncoderEnd(fp);
        g_api.wgpuRenderPassEncoderRelease(fp);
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

    /* Pass 5: Scissored 3D CharacterViewPanel preview through 5-MRT G-buffer -> DXBC SkyLight -> DXBC Tonemap */
    if (g_host.umg_enabled && g_host.preview_enabled && g_host.preview_frame_bg && g_host.world_pipeline && g_host.skylight_pipeline && g_host.tonemap_preview_pipeline) {
        float vx = g_host.preview_vp[0], vy = g_host.preview_vp[1], vw = g_host.preview_vp[2], vh = g_host.preview_vp[3];
        if (vx < 0.0f) { vw += vx; vx = 0.0f; }
        if (vy < 0.0f) { vh += vy; vy = 0.0f; }
        if (vx + vw > (float)g_host.width) vw = (float)g_host.width - vx;
        if (vy + vh > (float)g_host.height) vh = (float)g_host.height - vy;
        if (vw > 4.0f && vh > 4.0f) {
            WGPURenderPassColorAttachment pcas[5] = { gcas[0], gcas[1], gcas[2], gcas[3], gcas[4] };
            for (int k = 0; k < 5; k++) pcas[k].loadOp = WGPULoadOp_Clear;
            WGPURenderPassDepthStencilAttachment pda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
            pda.view = g_host.depth_view; pda.depthLoadOp = WGPULoadOp_Clear; pda.depthStoreOp = WGPUStoreOp_Store; pda.depthClearValue = 1.0f;
            WGPURenderPassDescriptor prpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
            prpd.colorAttachmentCount = 5; prpd.colorAttachments = pcas; prpd.depthStencilAttachment = &pda;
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
            psca.view = g_host.gbuf_dir_view; psca.loadOp = WGPULoadOp_Load; psca.storeOp = WGPUStoreOp_Store;
            WGPURenderPassDescriptor psrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT; psrpd.colorAttachmentCount = 1; psrpd.colorAttachments = &psca;
            WGPURenderPassEncoder psp = g_api.wgpuCommandEncoderBeginRenderPass(enc, &psrpd);
            g_api.wgpuRenderPassEncoderSetPipeline(psp, g_host.skylight_pipeline);
            g_api.wgpuRenderPassEncoderSetBindGroup(psp, 0, g_host.preview_skylight_bg ? g_host.preview_skylight_bg : g_host.skylight_bg, 0, NULL);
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

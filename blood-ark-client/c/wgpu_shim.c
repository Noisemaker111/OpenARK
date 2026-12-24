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

/* Shadow depth pass WGSL (2048x2048 directional PCF shadow map with foliage alpha cutout). */
static const char *ARK_SHADOW_WGSL =
    "struct Uniforms {\n"
    "  vp: mat4x4<f32>,\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos: vec4<f32>,\n"
    "  sun_dir: vec4<f32>,\n"
    "  sky_horizon: vec4<f32>,\n"
    "  sky_zenith: vec4<f32>,\n"
    "  light_vp: mat4x4<f32>,\n"
    "  sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>,\n"
    "  water_params: vec4<f32>,\n"
    "  fire_lights: array<vec4<f32>, 4>,\n"
    "  underwater_tint: vec4<f32>,\n"
    "};\n"
    "struct MaterialParams {\n"
    "  flags: vec4<f32>,\n"
    "  tuning: vec4<f32>,\n"
    "  emissive_col: vec4<f32>,\n"
    "};\n"
    "@group(0) @binding(0) var<uniform> u: Uniforms;\n"
    "@group(1) @binding(0) var t_diffuse: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_normal: texture_2d<f32>;\n"
    "@group(1) @binding(2) var s_linear: sampler;\n"
    "@group(1) @binding(3) var<uniform> mat: MaterialParams;\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>,\n"
    "  @location(4) color: vec3<f32>,\n"
    "  @location(5) mat_id: u32,\n"
    "  @location(6) inst_row0: vec4<f32>,\n"
    "  @location(7) inst_row1: vec4<f32>,\n"
    "  @location(8) inst_row2: vec4<f32>,\n"
    "  @location(9) inst_tint: vec4<f32>,\n"
    "};\n"
    "struct SOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) uv: vec2<f32>,\n"
    "};\n"
    "@vertex fn vs_shadow(v: VIn) -> SOut {\n"
    "  let wp = vec3<f32>(\n"
    "    dot(v.inst_row0.xyz, v.pos) + v.inst_row0.w,\n"
    "    dot(v.inst_row1.xyz, v.pos) + v.inst_row1.w,\n"
    "    dot(v.inst_row2.xyz, v.pos) + v.inst_row2.w\n"
    "  );\n"
    "  var o: SOut;\n"
    "  o.clip = u.light_vp * vec4<f32>(wp, 1.0);\n"
    "  o.uv = v.uv;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_shadow(f: SOut) {\n"
    "  let a = textureSample(t_diffuse, s_linear, f.uv).a;\n"
    "  if (mat.flags.z > 0.0 && a < mat.flags.z) {\n"
    "    discard;\n"
    "  }\n"
    "}\n";

/* Unified WGSL shader:
 * - @group(0): frame uniforms + 2048x2048 directional shadow map + comparison sampler
 * - @group(1): per-mesh-slot material (t_diffuse, t_normal, s_linear, MaterialParams)
 * - vs_sky / fs_sky: Rayleigh/Mie atmospheric sky dome, limb-darkened sun disc, rotated seamless clouds
 * - vs_world / fs_world: hardware-instanced 3D PBR-lit meshes with 9-tap PCF directional sun shadows,
 *   BC1/BC3/BC5 diffuse + tangent-space normal maps, GGX specular, hemisphere GI, aerial fog, ACES. */
static const char *ARK_WGSL =
    "struct Uniforms {\n"
    "  vp: mat4x4<f32>,\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos: vec4<f32>,\n"
    "  sun_dir: vec4<f32>,\n"
    "  sky_horizon: vec4<f32>,\n"
    "  sky_zenith: vec4<f32>,\n"
    "  light_vp: mat4x4<f32>,\n"
    "  sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>,\n"
    "  water_params: vec4<f32>,\n"
    "  fire_lights: array<vec4<f32>, 4>,\n"
    "  underwater_tint: vec4<f32>,\n"
    "};\n"
    "struct MaterialParams {\n"
    "  flags: vec4<f32>,\n"       /* x=has_diffuse, y=has_normal, z=alpha_cutoff, w=roughness */
    "  tuning: vec4<f32>,\n"      /* x=spec_strength, y=normal_strength, z=emissive_boost, w=unused */
    "  emissive_col: vec4<f32>,\n" /* rgb=emissive tint, a=use_alpha_mask (>0.5 samples diff_tex.a) */
    "};\n"
    "@group(0) @binding(0) var<uniform> u: Uniforms;\n"
    "@group(0) @binding(1) var t_shadow: texture_depth_2d;\n"
    "@group(0) @binding(2) var s_shadow: sampler_comparison;\n"
    "@group(1) @binding(0) var t_diffuse: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_normal: texture_2d<f32>;\n"
    "@group(1) @binding(2) var s_linear: sampler;\n"
    "@group(1) @binding(3) var<uniform> mat: MaterialParams;\n"
    "\n"
    "fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {\n"
    "  let a = x * (2.51 * x + 0.03);\n"
    "  let b = x * (2.43 * x + 0.59) + 0.14;\n"
    "  return clamp(a / b, vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "}\n"
    "fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {\n"
    "  return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2));\n"
    "}\n"
    "fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {\n"
    "  return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));\n"
    "}\n"
    "fn hash21(p: vec2<f32>) -> f32 {\n"
    "  var p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);\n"
    "  p3 = p3 + vec3<f32>(dot(p3, p3.yzx + vec3<f32>(33.33, 33.33, 33.33)));\n"
    "  return fract((p3.x + p3.y) * p3.z);\n"
    "}\n"
    "fn vnoise(p: vec2<f32>) -> f32 {\n"
    "  let i = floor(p);\n"
    "  let f = p - i;\n"
    "  let s = f * f * (vec2<f32>(3.0, 3.0) - f * 2.0);\n"
    "  let a = hash21(i);\n"
    "  let b = hash21(i + vec2<f32>(1.0, 0.0));\n"
    "  let c = hash21(i + vec2<f32>(0.0, 1.0));\n"
    "  let d = hash21(i + vec2<f32>(1.0, 1.0));\n"
    "  return mix(mix(a, b, s.x), mix(c, d, s.x), s.y);\n"
    "}\n"
    "fn fbm_rot(p_in: vec2<f32>) -> f32 {\n"
    "  var v = 0.0;\n"
    "  var amp = 0.5;\n"
    "  var q = p_in;\n"
    "  let rot = mat2x2<f32>(0.80, 0.60, -0.60, 0.80);\n"
    "  for (var i = 0; i < 5; i = i + 1) {\n"
    "    v = v + amp * vnoise(q);\n"
    "    q = (rot * q) * 2.04 + vec2<f32>(13.7, 29.3);\n"
    "    amp = amp * 0.5;\n"
    "  }\n"
    "  return v;\n"
    "}\n"
    "fn eval_sky_scatter(dir: vec3<f32>) -> vec3<f32> {\n"
    "  let d = normalize(dir);\n"
    "  let elev = clamp(d.y, 0.0, 1.0);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sun_elev = clamp(sun.y, -0.25, 1.0);\n"
    "  let golden = smoothstep(-0.04, 0.10, sun_elev) * (1.0 - smoothstep(0.28, 0.68, sun_elev));\n"
    "  let ray_t = pow(elev, 0.38);\n"
    "  let horiz_band = exp(-elev * 6.8);\n"
    "  let mid_sky = mix(u.sky_horizon.rgb, vec3<f32>(0.18, 0.42, 0.78), 0.58);\n"
    "  var sky = mix(mix(u.sky_horizon.rgb, mid_sky, smoothstep(0.0, 0.24, elev)), u.sky_zenith.rgb, ray_t) * u.atmo_params.z;\n"
    "  let cos_t = dot(d, sun);\n"
    "  let sdot = max(cos_t, 0.0);\n"
    "  let g = 0.82;\n"
    "  let hg = (1.0 - g * g) / (12.56637 * pow(max(1.0 + g * g - 2.0 * g * cos_t, 0.002), 1.5));\n"
    "  let mie_col = mix(vec3<f32>(1.0, 0.88, 0.68), vec3<f32>(1.0, 0.58, 0.20), golden);\n"
    "  let mie = (hg * 0.22 + pow(sdot, 12.0) * 0.24 + pow(sdot, 96.0) * 0.90) * u.atmo_params.y * (0.35 + 0.65 * horiz_band);\n"
    "  sky = sky + mie_col * mie;\n"
    "  let sunset_glow = vec3<f32>(1.0, 0.48, 0.14) * horiz_band * (0.12 + 0.88 * pow(sdot, 2.5)) * golden * 0.48;\n"
    "  sky = sky + sunset_glow;\n"
    "  return sky;\n"
    "}\n"
    "fn eval_caustics(world_pos: vec3<f32>, n_up: f32) -> f32 {\n"
    "  let sub_depth = u.water_params.x - world_pos.y;\n"
    "  if (sub_depth <= 0.01 || u.water_params.z <= 0.001) { return 0.0; }\n"
    "  let up_w = clamp(n_up * 0.72 + 0.28, 0.0, 1.0);\n"
    "  if (up_w <= 0.02) { return 0.0; }\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let refr_xz = world_pos.xz - sun.xz * (sub_depth / max(sun.y, 0.34));\n"
    "  let t = u.sun_dir.w;\n"
    "  let p1 = refr_xz * 0.44 + vec2<f32>(t * 0.42, -t * 0.28);\n"
    "  let p2 = (mat2x2<f32>(0.80, -0.60, 0.60, 0.80) * refr_xz) * 0.68 + vec2<f32>(-t * 0.34, t * 0.46);\n"
    "  let w1 = vnoise(p1 * 1.15) * 1.95;\n"
    "  let w2 = vnoise(p2 * 1.05) * 1.95;\n"
    "  let c1 = abs(sin(p1.x + w1) * cos(p1.y - w2));\n"
    "  let c2 = abs(sin(p2.x - w2) * cos(p2.y + w1));\n"
    "  let net = clamp(1.0 - min(c1, c2), 0.0, 1.0);\n"
    "  let ridge = pow(net, 3.6) * 1.65 + pow(net, 9.0) * 1.25;\n"
    "  let uw_boost = mix(1.0, 1.75, clamp(u.water_params.y, 0.0, 1.0));\n"
    "  let d_rate = mix(0.11, 0.038, clamp(u.water_params.y, 0.0, 1.0));\n"
    "  let depth_att = smoothstep(0.01, 0.35, sub_depth) * exp(-sub_depth * d_rate);\n"
    "  return ridge * depth_att * pow(up_w, 1.20) * u.water_params.z * uw_boost;\n"
    "}\n"
    "fn eval_firelights(world_pos: vec3<f32>, n: vec3<f32>, to_eye: vec3<f32>, rough: f32) -> vec3<f32> {\n"
    "  let cnt = i32(u.water_params.w + 0.5);\n"
    "  if (cnt <= 0) { return vec3<f32>(0.0); }\n"
    "  var acc = vec3<f32>(0.0);\n"
    "  let t = u.sun_dir.w;\n"
    "  for (var i = 0; i < 4; i = i + 1) {\n"
    "    if (i >= cnt) { break; }\n"
    "    let fl = u.fire_lights[i];\n"
    "    let mag = abs(fl.w);\n"
    "    if (mag <= 0.001) { continue; }\n"
    "    let to_l = fl.xyz - world_pos;\n"
    "    let d2 = dot(to_l, to_l);\n"
    "    if (d2 > 1296.0) { continue; }\n"
    "    let d = sqrt(max(d2, 0.04));\n"
    "    let ldir = to_l / d;\n"
    "    let win = clamp(1.0 - d / 36.0, 0.0, 1.0);\n"
    "    let att = (win * win) / (1.0 + d2 * 0.042);\n"
    "    let is_tek = fl.w < 0.0;\n"
    "    let flick = select(0.88 + 0.12 * sin(t * 9.2 + fl.x * 1.7 + fl.z * 2.3) * cos(t * 5.7 + fl.y), 0.94 + 0.06 * sin(t * 4.2 + fl.x * 0.8), is_tek);\n"
    "    let ndl = max(dot(n, ldir), 0.0);\n"
    "    let wrap = max((dot(n, ldir) + 0.42) / 1.42, 0.0);\n"
    "    let hv = normalize(ldir + to_eye);\n"
    "    let sp = pow(max(dot(n, hv), 0.0), mix(48.0, 6.0, clamp(rough, 0.0, 1.0))) * select(0.34, 0.52, is_tek);\n"
    "    let base_lcol = select(vec3<f32>(1.00, 0.429, 0.156), vec3<f32>(0.08, 0.80, 1.38), is_tek);\n"
    "    let fcol = base_lcol * (mag * select(0.55, 1.15, is_tek) * flick * att);\n"
    "    acc = acc + fcol * (ndl * 0.85 + wrap * 0.28 + sp);\n"
    "  }\n"
    "  return acc;\n"
    "}\n"
    "fn eval_sky_dome(dir: vec3<f32>) -> vec3<f32> {\n"
    "  let d = normalize(dir);\n"
    "  var sky = eval_sky_scatter(d);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sdot = max(dot(d, sun), 0.0);\n"
    "  let above_h = smoothstep(-0.015, 0.015, d.y);\n"
    "  let aureole = pow(sdot, 180.0) * 2.2 * u.atmo_params.y;\n"
    "  let disk = smoothstep(0.99885, 0.99945, sdot) * 7.5;\n"
    "  let sun_tint = max(u.sun_color.rgb * 0.48, vec3<f32>(0.28, 0.24, 0.18));\n"
    "  sky = sky + sun_tint * (aureole + disk) * above_h;\n"
    "  if (d.y > 0.02) {\n"
    "    let drift = vec2<f32>(u.sun_dir.w * 0.008, -u.sun_dir.w * 0.004);\n"
    "    let uv = d.xz / (d.y + 0.24) * 1.10 + vec2<f32>(0.42, -0.31) + drift;\n"
    "    let n1 = fbm_rot(uv);\n"
    "    let n2 = fbm_rot(uv * 2.1 + vec2<f32>(n1 * 0.9, -n1 * 0.7));\n"
    "    let cl = smoothstep(0.56, 0.84, n1 * 0.65 + n2 * 0.35);\n"
    "    let fade = smoothstep(0.03, 0.20, d.y) * (1.0 - smoothstep(0.84, 0.99, d.y) * 0.35);\n"
    "    let cl_base = mix(u.sky_zenith.rgb * 1.2 + vec3<f32>(0.32, 0.30, 0.34), u.sky_horizon.rgb * 0.95, 0.45);\n"
    "    let cl_lit = cl_base + sun_tint * (0.22 + 0.95 * pow(sdot, 4.0));\n"
    "    sky = mix(sky, cl_lit, cl * fade * 0.38);\n"
    "  }\n"
    "  if (u.water_params.y > 0.001) {\n"
    "    let uw_deep = u.underwater_tint.rgb * vec3<f32>(0.42, 0.48, 0.62);\n"
    "    let uw_mid = u.underwater_tint.rgb * vec3<f32>(0.96, 1.18, 1.24);\n"
    "    let uw_up = vec3<f32>(0.10, 0.64, 0.74) + sun_tint * (0.48 * pow(sdot, 4.0));\n"
    "    let ray_u = atan2(d.x, d.z) * 7.5 + u.sun_dir.w * 0.28;\n"
    "    let ray_n = fbm_rot(vec2<f32>(ray_u * 0.32, d.y * 1.6 - u.sun_dir.w * 0.08));\n"
    "    let shafts = pow(0.5 + 0.5 * sin(ray_u + ray_n * 3.8), 2.4) * smoothstep(-0.18, 0.48, d.y) * (0.28 + 0.72 * pow(sdot, 2.2));\n"
    "    var uw_bg = mix(uw_deep, uw_mid, smoothstep(-0.52, 0.12, d.y));\n"
    "    uw_bg = mix(uw_bg, uw_up, smoothstep(0.12, 0.78, d.y)) + vec3<f32>(0.24, 0.82, 0.88) * shafts * 0.68;\n"
    "    sky = mix(sky, uw_bg, clamp(u.water_params.y, 0.0, 1.0));\n"
    "  }\n"
    "  return sky;\n"
    "}\n"
    "fn eval_shadow(world_pos: vec3<f32>, world_normal: vec3<f32>, ndl: f32) -> f32 {\n"
    "  let n_off = world_normal * (0.055 + 0.095 * (1.0 - ndl));\n"
    "  let ls = u.light_vp * vec4<f32>(world_pos + n_off, 1.0);\n"
    "  let ndc = ls.xyz / max(abs(ls.w), 0.0001);\n"
    "  let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);\n"
    "  let edge_x = smoothstep(0.0, 0.05, uv.x) * (1.0 - smoothstep(0.95, 1.0, uv.x));\n"
    "  let edge_y = smoothstep(0.0, 0.05, uv.y) * (1.0 - smoothstep(0.95, 1.0, uv.y));\n"
    "  let in_z = select(0.0, 1.0, ndc.z >= 0.0 && ndc.z <= 1.0);\n"
    "  let mask = edge_x * edge_y * in_z;\n"
    "  let bias = 0.00055 + 0.00145 * (1.0 - ndl);\n"
    "  let z_ref = clamp(ndc.z - bias, 0.0, 1.0);\n"
    "  let tx = 1.0 / 2048.0;\n"
    "  let c00 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(-tx, -tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c10 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(0.0, -tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c20 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>( tx, -tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c01 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(-tx, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c11 = textureSampleCompare(t_shadow, s_shadow, clamp(uv,                        vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c21 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>( tx, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c02 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(-tx,  tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c12 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(0.0,  tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c22 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>( tx,  tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let pcf = (c00 + c20 + c02 + c22 + (c10 + c01 + c21 + c12) * 2.0 + c11 * 4.0) / 16.0;\n"
    "  return mix(1.0, pcf, mask * u.sun_color.a);\n"
    "}\n"
    "\n"
    "struct SkyOut {\n"
    "  @builtin(position) pos: vec4<f32>,\n"
    "  @location(0) ndc: vec2<f32>,\n"
    "};\n"
    "@vertex fn vs_sky(@builtin(vertex_index) vi: u32) -> SkyOut {\n"
    "  var pts = array<vec2<f32>, 3>(\n"
    "    vec2<f32>(-1.0, -1.0),\n"
    "    vec2<f32>( 3.0, -1.0),\n"
    "    vec2<f32>(-1.0,  3.0)\n"
    "  );\n"
    "  var o: SkyOut;\n"
    "  o.ndc = pts[vi];\n"
    "  o.pos = vec4<f32>(o.ndc, 0.9999, 1.0);\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_sky(f: SkyOut) -> @location(0) vec4<f32> {\n"
    "  let p_far = u.inv_vp * vec4<f32>(f.ndc, 1.0, 1.0);\n"
    "  let w_far = p_far.xyz / p_far.w;\n"
    "  let dir = normalize(w_far - u.cam_pos.xyz);\n"
    "  let hdr = eval_sky_dome(dir) * u.sky_zenith.a;\n"
    "  return vec4<f32>(linear_to_srgb(tonemap_aces(hdr)), 1.0);\n"
    "}\n"
    "\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>,\n"
    "  @location(4) color: vec3<f32>,\n"
    "  @location(5) mat_id: u32,\n"
    "  @location(6) inst_row0: vec4<f32>,\n"
    "  @location(7) inst_row1: vec4<f32>,\n"
    "  @location(8) inst_row2: vec4<f32>,\n"
    "  @location(9) inst_tint: vec4<f32>,\n"
    "};\n"
    "struct VOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) world_pos: vec3<f32>,\n"
    "  @location(1) world_normal: vec3<f32>,\n"
    "  @location(2) world_tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>,\n"
    "  @location(4) color: vec3<f32>,\n"
    "  @location(5) @interpolate(flat) mat_id: u32,\n"
    "};\n"
    "@vertex fn vs_world(v: VIn) -> VOut {\n"
    "  let r0 = v.inst_row0.xyz;\n"
    "  let r1 = v.inst_row1.xyz;\n"
    "  let r2 = v.inst_row2.xyz;\n"
    "  let wp = vec3<f32>(\n"
    "    dot(r0, v.pos) + v.inst_row0.w,\n"
    "    dot(r1, v.pos) + v.inst_row1.w,\n"
    "    dot(r2, v.pos) + v.inst_row2.w\n"
    "  );\n"
    "  let c0 = cross(r1, r2);\n"
    "  let c1 = cross(r2, r0);\n"
    "  let c2 = cross(r0, r1);\n"
    "  let det_sign = select(-1.0, 1.0, dot(r0, c0) >= 0.0);\n"
    "  let rn_raw = vec3<f32>(dot(c0, v.normal), dot(c1, v.normal), dot(c2, v.normal)) * det_sign;\n"
    "  let rn_len = length(rn_raw);\n"
    "  let rn = select(vec3<f32>(0.0, 1.0, 0.0), rn_raw / rn_len, rn_len > 1e-6);\n"
    "  let rt_raw = vec3<f32>(dot(r0, v.tangent.xyz), dot(r1, v.tangent.xyz), dot(r2, v.tangent.xyz));\n"
    "  let rt_len = length(rt_raw);\n"
    "  let rt = select(vec3<f32>(1.0, 0.0, 0.0), rt_raw / rt_len, rt_len > 1e-6);\n"
    "  var o: VOut;\n"
    "  o.clip = u.vp * vec4<f32>(wp, 1.0);\n"
    "  o.world_pos = wp;\n"
    "  o.world_normal = rn;\n"
    "  o.world_tangent = vec4<f32>(rt, v.tangent.w * det_sign);\n"
    "  o.uv = v.uv;\n"
    "  o.color = v.color * v.inst_tint.rgb;\n"
    "  o.mat_id = v.mat_id;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_world(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let diff_tex = textureSample(t_diffuse, s_linear, f.uv);\n"
    "  let norm_tex = textureSample(t_normal, s_linear, f.uv);\n"
    "  let n_geom = normalize(f.world_normal);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let ndl_geom = max(dot(n_geom, sun), 0.0);\n"
    "  let sh = eval_shadow(f.world_pos, n_geom, ndl_geom);\n"
    "  if (mat.flags.z > 0.0 && diff_tex.a < mat.flags.z) {\n"
    "    discard;\n"
    "  }\n"
    "  var n = n_geom;\n"
    "  let to_eye = normalize(u.cam_pos.xyz - f.world_pos);\n"
    "  if (dot(n, to_eye) < -0.22) { n = -n; }\n"
    "  let sun_col = u.sun_color.rgb;\n"
    "  var albedo = srgb_to_linear(f.color);\n"
    "  var rough = mat.flags.w;\n"
    "  var spec_str = mat.tuning.x;\n"
    "  var emissive = vec3<f32>(0.0);\n"
    "\n"
    "  if (mat.flags.x > 0.5 || f.mat_id == 6u) {\n"
    "    if (mat.flags.x > 0.5) {\n"
    "      albedo = srgb_to_linear(diff_tex.rgb) * albedo;\n"
    "    }\n"
    "    if (mat.flags.y > 0.5) {\n"
    "      let n_xy = (norm_tex.xy * 2.0 - vec2<f32>(1.0, 1.0)) * mat.tuning.y;\n"
    "      let n_z = sqrt(max(1.0 - dot(n_xy, n_xy), 0.0001));\n"
    "      let t_raw = f.world_tangent.xyz;\n"
    "      let t_ortho = t_raw - n * dot(t_raw, n);\n"
    "      let t_len = length(t_ortho);\n"
    "      if (t_len > 0.001) {\n"
    "        let T = t_ortho / t_len;\n"
    "        let B = cross(n, T) * f.world_tangent.w;\n"
    "        n = normalize(T * n_xy.x + B * n_xy.y + n * n_z);\n"
    "      }\n"
    "    }\n"
    "    if (mat.tuning.z > 0.0) {\n"
    "      if (mat.emissive_col.a > 0.5) {\n"
    "        emissive = mat.emissive_col.rgb * diff_tex.a * mat.tuning.z;\n"
    "      } else {\n"
    "        emissive = albedo * mat.emissive_col.rgb * mat.tuning.z;\n"
    "      }\n"
    "    }\n"
    "  } else if (f.mat_id == 0u) {\n"
    "    let n1 = fbm_rot(f.world_pos.xz * 0.14);\n"
    "    let n2 = vnoise(f.world_pos.xz * 0.85);\n"
    "    let detail = 0.84 + 0.24 * n1 + 0.08 * n2;\n"
    "    let slope = 1.0 - clamp(n.y, 0.0, 1.0);\n"
    "    let rock_blend = smoothstep(0.22, 0.45, slope);\n"
    "    let rock_col = vec3<f32>(0.15, 0.145, 0.13) * (0.78 + 0.44 * n1);\n"
    "    albedo = mix(albedo * detail, rock_col, rock_blend);\n"
    "    if (f.world_pos.y < 1.35) {\n"
    "      let wet = 1.0 - smoothstep(-0.2, 1.35, f.world_pos.y);\n"
    "      albedo = albedo * mix(1.0, 0.58, wet);\n"
    "      rough = mix(0.82, 0.22, wet);\n"
    "      spec_str = mix(0.15, 0.65, wet);\n"
    "    } else {\n"
    "      rough = 0.84;\n"
    "      spec_str = 0.12;\n"
    "    }\n"
    "  } else if (f.mat_id == 1u) {\n"
    "    let w1 = vnoise(f.world_pos.xz * 0.45 + vec2<f32>(u.sun_dir.w * 0.6, 0.0));\n"
    "    let w2 = vnoise(f.world_pos.xz * 1.15 - vec2<f32>(0.0, u.sun_dir.w * 0.4));\n"
    "    let wx = (w1 - 0.5) * 0.14 + (w2 - 0.5) * 0.08;\n"
    "    let wz = (w2 - 0.5) * 0.14 - (w1 - 0.5) * 0.08;\n"
    "    n = normalize(vec3<f32>(wx, 1.0, wz));\n"
    "    let refl = reflect(-to_eye, n);\n"
    "    let fres = 0.04 + 0.96 * pow(1.0 - max(dot(n, to_eye), 0.0), 4.0);\n"
    "    let sky_r = eval_sky_scatter(vec3<f32>(refl.x, abs(refl.y) + 0.04, refl.z));\n"
    "    let foam = smoothstep(0.68, 0.88, w1 * 0.6 + w2 * 0.4) * 0.14;\n"
    "    let deep = mix(f.color, vec3<f32>(0.02, 0.13, 0.24), clamp(length(f.world_pos.xz) / 145.0, 0.0, 0.85));\n"
    "    albedo = mix(deep + vec3<f32>(foam), sky_r * 0.72, fres * 0.68);\n"
    "    rough = 0.12;\n"
    "    spec_str = 1.25;\n"
    "  } else if (f.mat_id == 2u) {\n"
    "    let panel = abs(fract(f.world_pos.y * 0.22) - 0.5);\n"
    "    let seam = smoothstep(0.44, 0.49, panel);\n"
    "    let grain = 0.88 + 0.22 * vnoise(f.world_pos.xz * 0.7 + vec2<f32>(f.world_pos.y * 0.4, 0.0));\n"
    "    albedo = albedo * grain * (1.0 - seam * 0.25);\n"
    "    let glow_band = smoothstep(0.46, 0.495, panel) * smoothstep(8.0, 22.0, f.world_pos.y);\n"
    "    emissive = vec3<f32>(0.12, 0.95, 1.35) * glow_band * 1.15;\n"
    "    rough = 0.34;\n"
    "    spec_str = 0.85;\n"
    "  } else if (f.mat_id == 3u) {\n"
    "    let pulse = 0.85 + 0.15 * sin(f.world_pos.y * 0.35 + u.sun_dir.w * 2.0);\n"
    "    emissive = f.color * 2.8 * pulse;\n"
    "    albedo = f.color;\n"
    "    rough = 0.15;\n"
    "    spec_str = 0.9;\n"
    "  } else if (f.mat_id == 4u) {\n"
    "    let scale_n = vnoise(f.world_pos.xz * 2.2 + vec2<f32>(f.world_pos.y * 2.2, 0.0));\n"
    "    albedo = albedo * (0.85 + 0.28 * scale_n);\n"
    "    rough = 0.55;\n"
    "    spec_str = 0.35;\n"
    "  } else {\n"
    "    let wood_n = vnoise(f.world_pos.xz * 1.6 + vec2<f32>(f.world_pos.y * 0.9, 0.0));\n"
    "    albedo = albedo * (0.84 + 0.30 * wood_n);\n"
    "    rough = 0.76;\n"
    "    spec_str = 0.18;\n"
    "  }\n"
    "\n"
    "  let ndl = max(dot(n, sun), 0.0);\n"
    "  let fill_dir = normalize(vec3<f32>(-sun.x, 0.42, -sun.z));\n"
    "  let ndl_fill = max(dot(n, fill_dir), 0.0);\n"
    "  let hemi = n.y * 0.5 + 0.5;\n"
    "  let sky_amb = mix(vec3<f32>(0.10, 0.09, 0.08), u.sky_horizon.rgb * 0.55 + u.sky_zenith.rgb * 0.45, hemi) * u.atmo_params.w;\n"
    "  let fill_light = (u.sky_horizon.rgb * 0.38 + vec3<f32>(0.10, 0.14, 0.22)) * ndl_fill * 0.36 * u.atmo_params.w;\n"
    "  let half_v = normalize(sun + to_eye);\n"
    "  let a2 = max(rough * rough * rough * rough, 0.002);\n"
    "  let ndh = max(dot(n, half_v), 0.0);\n"
    "  let denom = ndh * ndh * (a2 - 1.0) + 1.0;\n"
    "  let ggx = min(a2 / (3.14159265 * denom * denom), 24.0);\n"
    "  let fres = 0.04 + 0.96 * pow(1.0 - max(dot(to_eye, half_v), 0.0), 5.0);\n"
    "  let spec = ggx * fres * ndl * spec_str * 0.58 * sh;\n"
    "  let rim = pow(1.0 - max(dot(n, to_eye), 0.0), 3.0) * max(n.y * 0.5 + 0.5, 0.0) * 0.18 * (0.35 + 0.65 * sh);\n"
    "  let caust = eval_caustics(f.world_pos, n.y) * (0.35 + 0.65 * sh);\n"
    "  let fire_add = eval_firelights(f.world_pos, n, to_eye, rough);\n"
    "  let uw_rim = pow(1.0 - max(dot(n, to_eye), 0.0), 2.4) * (0.35 + 0.65 * max(n.y, 0.0)) * clamp(u.water_params.y, 0.0, 1.0);\n"
    "  let uw_bounce = mix(vec3<f32>(0.0), vec3<f32>(0.08, 0.24, 0.30) * (0.45 + 0.55 * hemi), clamp(u.water_params.y, 0.0, 1.0));\n"
    "  var hdr = albedo * (sky_amb + fill_light + uw_bounce + sun_col * (ndl * sh) + fire_add) + sun_col * spec + u.sky_horizon.rgb * rim + vec3<f32>(0.24, 0.86, 0.94) * uw_rim * 0.42 + emissive + albedo * vec3<f32>(0.55, 0.96, 1.00) * caust;\n"
    "\n"
    "  let dist = length(f.world_pos - u.cam_pos.xyz);\n"
    "  let view_dir = normalize(f.world_pos - u.cam_pos.xyz);\n"
    "  if (u.water_params.y > 0.001) {\n"
    "    let uw = clamp(u.water_params.y, 0.0, 1.0);\n"
    "    let absorb = vec3<f32>(exp(-dist * 0.048), exp(-dist * 0.014), exp(-dist * 0.007));\n"
    "    let uw_hdr = hdr * mix(vec3<f32>(1.0), absorb, uw);\n"
    "    let uw_fog = 1.0 - exp(-dist * max(u.underwater_tint.w, 0.018));\n"
    "    let uw_sdot = max(dot(view_dir, sun), 0.0);\n"
    "    let uw_grad = mix(u.underwater_tint.rgb * vec3<f32>(0.55, 0.62, 0.78), u.underwater_tint.rgb * vec3<f32>(1.05, 1.32, 1.36), smoothstep(-0.45, 0.35, view_dir.y));\n"
    "    let uw_shaft = pow(0.5 + 0.5 * sin(atan2(view_dir.x, view_dir.z) * 7.5 + u.sun_dir.w * 0.28), 2.4) * smoothstep(-0.20, 0.40, view_dir.y);\n"
    "    let uw_col = uw_grad * (0.92 + 0.32 * max(sun.y, 0.15)) + vec3<f32>(0.18, 0.72, 0.80) * (0.28 * pow(uw_sdot, 3.0) + 0.22 * uw_shaft);\n"
    "    hdr = mix(hdr, mix(uw_hdr, uw_col, clamp(uw_fog, 0.0, 0.92)), uw) * u.sky_zenith.a;\n"
    "  } else {\n"
    "    let fog_d = clamp((dist - 16.0) / max(u.cam_pos.w * 0.72, 1.0), 0.0, 1.0);\n"
    "    let alt_h = max(f.world_pos.y - u.water_params.x, 0.0);\n"
    "    let aerial_h = mix(0.68, 1.08, exp(-alt_h * 0.014));\n"
    "    let fog_amt = clamp((1.0 - exp(-fog_d * fog_d * (1.8 + u.sky_horizon.a * 2.6))) * (0.45 + 0.55 * u.sky_horizon.a) * aerial_h, 0.0, 0.88);\n"
    "    let fog_col = eval_sky_scatter(vec3<f32>(view_dir.x, max(view_dir.y, 0.02), view_dir.z));\n"
    "    hdr = mix(hdr, fog_col, fog_amt) * u.sky_zenith.a;\n"
    "  }\n"
    "  return vec4<f32>(linear_to_srgb(tonemap_aces(hdr)), 1.0);\n"
    "}\n"
    "@fragment fn fs_beam(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let n = normalize(f.world_normal);\n"
    "  let dist = length(f.world_pos - u.cam_pos.xyz);\n"
    "  let to_eye = normalize(u.cam_pos.xyz - f.world_pos);\n"
    "  let ndv = abs(dot(n, to_eye));\n"
    "  let boost = max(mat.tuning.z, 0.6);\n"
    "  var beam_rgb = vec3<f32>(0.0);\n"
    "  var alpha = 0.0;\n"
    "  if (mat.flags.x > 0.5 && mat.emissive_col.a > 0.5) {\n"
    "    /* Real cooked UE4 SubUV fire flipbook sprite (fire_64_2048_01.uasset from TorchFire_FPV) */\n"
    "    let tx = textureSample(t_diffuse, s_linear, f.uv);\n"
    "    let src_l = srgb_to_linear(tx.rgb);\n"
    "    let lum = dot(src_l, vec3<f32>(0.299, 0.587, 0.114));\n"
    "    let mask = max(tx.a, clamp(lum * 2.4, 0.0, 1.0));\n"
    "    let edge_fade = smoothstep(0.06, 0.34, mask);\n"
    "    let hot = clamp(lum * 1.45, 0.0, 1.0);\n"
    "    let fire_col = mix(vec3<f32>(1.00, 0.24, 0.02), vec3<f32>(1.00, 0.90, 0.32), hot);\n"
    "    let raw_rgb = mix(src_l, fire_col, 0.55) * mat.emissive_col.rgb * f.color * boost;\n"
    "    beam_rgb = linear_to_srgb(tonemap_aces(raw_rgb));\n"
    "    alpha = clamp(edge_fade * mask * mat.flags.w, 0.0, 1.0);\n"
    "  } else if (mat.tuning.x > 0.5) {\n"
    "    /* Multi-layer volumetric ARK Supply Drop / Obelisk skybeam with smooth radial Fresnel & vertical fade */\n"
    "    let falloff_exp = mat.tuning.x;\n"
    "    let radial = pow(clamp(ndv, 0.0, 1.0), falloff_exp);\n"
    "    let v_h = clamp(f.uv.y, 0.0, 1.0);\n"
    "    var v_env = smoothstep(0.0, 0.055, v_h) * (1.0 - smoothstep(0.54, 1.0, v_h) * 0.58);\n"
    "    if (mat.tuning.y > 0.5) {\n"
    "      /* Floating supply crate halo envelope: soft fade at both bottom and top */\n"
    "      let s_env = sin(v_h * 3.14159265);\n"
    "      v_env = s_env * s_env;\n"
    "    }\n"
    "    let t = u.sun_dir.w;\n"
    "    let wisp_n = vnoise(vec2<f32>(f.uv.x * 12.0 + t * 0.12, f.world_pos.y * 0.085 - t * 1.15));\n"
    "    let streak = 0.5 + 0.5 * sin(f.uv.x * 37.699 + f.world_pos.y * 0.06 - t * 1.8);\n"
    "    let shimmer = 0.72 + 0.22 * wisp_n + 0.14 * streak;\n"
    "    let raw_rgb = f.color * boost * shimmer * (0.34 + 0.86 * radial);\n"
    "    beam_rgb = raw_rgb / (vec3<f32>(1.0) + raw_rgb * 0.48);\n"
    "    alpha = clamp(radial * v_env * mat.flags.w * (0.82 + 0.28 * wisp_n), 0.0, 0.68);\n"
    "  } else {\n"
    "    /* Held first-person torch flame glow */\n"
    "    let core = pow(clamp(ndv, 0.0, 1.0), 1.65);\n"
    "    let shimmer = 0.82 + 0.16 * sin(f.world_pos.y * 0.25 - u.sun_dir.w * 3.2) + 0.08 * sin(f.world_pos.y * 0.55 + u.sun_dir.w * 5.0);\n"
    "    let raw_rgb = f.color * boost * shimmer * (0.40 + 0.85 * core);\n"
    "    beam_rgb = raw_rgb / (vec3<f32>(1.0) + raw_rgb * 0.35);\n"
    "    alpha = clamp(core * mat.flags.w, 0.0, 0.88);\n"
    "  }\n"
    "  if (u.water_params.y > 0.001) {\n"
    "    let uw_att = exp(-dist * max(u.underwater_tint.w * 1.4, 0.032));\n"
    "    let uw_vis = mix(1.0, uw_att, clamp(u.water_params.y, 0.0, 1.0));\n"
    "    beam_rgb = beam_rgb * uw_vis;\n"
    "    alpha = alpha * uw_vis;\n"
    "    if (alpha < 0.002) { discard; }\n"
    "  }\n"
    "  return vec4<f32>(beam_rgb, alpha);\n"
    "}\n";

/* Multi-layer real cooked ARK Landscape splatmap shader with 2048x2048 directional PCF shadows:
 * Samples real decoded landscapesublevel.umap RGBA8 splatmap (R=Sand, G=Grass, B=Dirt/Leaves, A=Cliff)
 * and blends 4 real cooked ARK diffuse + BC5 normal-map texture pairs with dual-scale UVs and wet shoreline. */
static const char *ARK_LANDSCAPE_WGSL =
    "struct Uniforms {\n"
    "  vp: mat4x4<f32>,\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos: vec4<f32>,\n"
    "  sun_dir: vec4<f32>,\n"
    "  sky_horizon: vec4<f32>,\n"
    "  sky_zenith: vec4<f32>,\n"
    "  light_vp: mat4x4<f32>,\n"
    "  sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>,\n"
    "  water_params: vec4<f32>,\n"
    "  fire_lights: array<vec4<f32>, 4>,\n"
    "  underwater_tint: vec4<f32>,\n"
    "};\n"
    "struct LandParams {\n"
    "  p0: vec4<f32>,\n" /* x=sea_y_m, y=detail_scale, z=macro_scale, w=normal_strength */
    "  p1: vec4<f32>,\n" /* x=has_splat, y=unused, z=unused, w=unused */
    "};\n"
    "@group(0) @binding(0) var<uniform> u: Uniforms;\n"
    "@group(0) @binding(1) var t_shadow: texture_depth_2d;\n"
    "@group(0) @binding(2) var s_shadow: sampler_comparison;\n"
    "@group(1) @binding(0) var t_splat: texture_2d<f32>;\n"
    "@group(1) @binding(1) var t_diff0: texture_2d<f32>;\n"
    "@group(1) @binding(2) var t_diff1: texture_2d<f32>;\n"
    "@group(1) @binding(3) var t_diff2: texture_2d<f32>;\n"
    "@group(1) @binding(4) var t_diff3: texture_2d<f32>;\n"
    "@group(1) @binding(5) var t_norm0: texture_2d<f32>;\n"
    "@group(1) @binding(6) var t_norm1: texture_2d<f32>;\n"
    "@group(1) @binding(7) var t_norm2: texture_2d<f32>;\n"
    "@group(1) @binding(8) var t_norm3: texture_2d<f32>;\n"
    "@group(1) @binding(9) var s_repeat: sampler;\n"
    "@group(1) @binding(10) var s_clamp: sampler;\n"
    "@group(1) @binding(11) var<uniform> lp: LandParams;\n"
    "\n"
    "fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {\n"
    "  let a = x * (2.51 * x + 0.03);\n"
    "  let b = x * (2.43 * x + 0.59) + 0.14;\n"
    "  return clamp(a / b, vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "}\n"
    "fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {\n"
    "  return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2));\n"
    "}\n"
    "fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {\n"
    "  return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));\n"
    "}\n"
    "fn hash21(p: vec2<f32>) -> f32 {\n"
    "  let h = dot(p, vec2<f32>(127.1, 311.7));\n"
    "  return fract(sin(h) * 43758.5453123);\n"
    "}\n"
    "fn vnoise(p: vec2<f32>) -> f32 {\n"
    "  let i = floor(p); let f = fract(p);\n"
    "  let s = f * f * (3.0 - 2.0 * f);\n"
    "  return mix(mix(hash21(i), hash21(i + vec2<f32>(1.0, 0.0)), s.x),\n"
    "             mix(hash21(i + vec2<f32>(0.0, 1.0)), hash21(i + vec2<f32>(1.0, 1.0)), s.x), s.y);\n"
    "}\n"
    "fn eval_sky_scatter(dir: vec3<f32>) -> vec3<f32> {\n"
    "  let d = normalize(dir);\n"
    "  let elev = clamp(d.y, 0.0, 1.0);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sun_elev = clamp(sun.y, -0.25, 1.0);\n"
    "  let golden = smoothstep(-0.04, 0.10, sun_elev) * (1.0 - smoothstep(0.28, 0.68, sun_elev));\n"
    "  let horiz_band = exp(-elev * 6.8);\n"
    "  let mid_sky = mix(u.sky_horizon.rgb, vec3<f32>(0.18, 0.42, 0.78), 0.58);\n"
    "  var sky = mix(mix(u.sky_horizon.rgb, mid_sky, smoothstep(0.0, 0.24, elev)), u.sky_zenith.rgb, pow(elev, 0.38)) * u.atmo_params.z;\n"
    "  let cos_t = dot(d, sun);\n"
    "  let sdot = max(cos_t, 0.0);\n"
    "  let g = 0.82;\n"
    "  let hg = (1.0 - g * g) / (12.56637 * pow(max(1.0 + g * g - 2.0 * g * cos_t, 0.002), 1.5));\n"
    "  let mie_col = mix(vec3<f32>(1.0, 0.88, 0.68), vec3<f32>(1.0, 0.58, 0.20), golden);\n"
    "  let mie = (hg * 0.22 + pow(sdot, 12.0) * 0.24 + pow(sdot, 96.0) * 0.90) * u.atmo_params.y * (0.35 + 0.65 * horiz_band);\n"
    "  sky = sky + mie_col * mie + vec3<f32>(1.0, 0.48, 0.14) * horiz_band * (0.12 + 0.88 * pow(sdot, 2.5)) * golden * 0.48;\n"
    "  return sky;\n"
    "}\n"
    "fn eval_shadow(world_pos: vec3<f32>, world_normal: vec3<f32>, ndl: f32) -> f32 {\n"
    "  let n_off = world_normal * (0.32 + 0.24 * (1.0 - ndl));\n"
    "  let ls = u.light_vp * vec4<f32>(world_pos + n_off, 1.0);\n"
    "  let ndc = ls.xyz / max(abs(ls.w), 0.0001);\n"
    "  let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);\n"
    "  let edge_x = smoothstep(0.0, 0.05, uv.x) * (1.0 - smoothstep(0.95, 1.0, uv.x));\n"
    "  let edge_y = smoothstep(0.0, 0.05, uv.y) * (1.0 - smoothstep(0.95, 1.0, uv.y));\n"
    "  let in_z = select(0.0, 1.0, ndc.z >= 0.0 && ndc.z <= 1.0);\n"
    "  let mask = edge_x * edge_y * in_z;\n"
    "  let bias = 0.0018 + 0.0024 * (1.0 - ndl);\n"
    "  let z_ref = clamp(ndc.z - bias, 0.0, 1.0);\n"
    "  let tx = 1.0 / 2048.0;\n"
    "  let c00 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(-tx, -tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c10 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(0.0, -tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c20 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>( tx, -tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c01 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(-tx, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c11 = textureSampleCompare(t_shadow, s_shadow, clamp(uv,                        vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c21 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>( tx, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c02 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(-tx,  tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c12 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>(0.0,  tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let c22 = textureSampleCompare(t_shadow, s_shadow, clamp(uv + vec2<f32>( tx,  tx), vec2<f32>(0.0), vec2<f32>(1.0)), z_ref);\n"
    "  let pcf = (c00 + c20 + c02 + c22 + (c10 + c01 + c21 + c12) * 2.0 + c11 * 4.0) / 16.0;\n"
    "  return mix(1.0, pcf, mask * u.sun_color.a);\n"
    "}\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>,\n"
    "  @location(4) color: vec3<f32>,\n"
    "  @location(5) mat_id: u32,\n"
    "  @location(6) inst_row0: vec4<f32>,\n"
    "  @location(7) inst_row1: vec4<f32>,\n"
    "  @location(8) inst_row2: vec4<f32>,\n"
    "  @location(9) inst_tint: vec4<f32>,\n"
    "};\n"
    "struct VOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) world_pos: vec3<f32>,\n"
    "  @location(1) world_normal: vec3<f32>,\n"
    "  @location(2) world_tangent: vec4<f32>,\n"
    "  @location(3) splat_uv: vec2<f32>,\n"
    "};\n"
    "@vertex fn vs_land(v: VIn) -> VOut {\n"
    "  let wp = vec3<f32>(\n"
    "    dot(v.inst_row0.xyz, v.pos) + v.inst_row0.w,\n"
    "    dot(v.inst_row1.xyz, v.pos) + v.inst_row1.w,\n"
    "    dot(v.inst_row2.xyz, v.pos) + v.inst_row2.w\n"
    "  );\n"
    "  var o: VOut;\n"
    "  o.clip = u.vp * vec4<f32>(wp, 1.0);\n"
    "  o.world_pos = wp;\n"
    "  o.world_normal = normalize(v.normal);\n"
    "  o.world_tangent = v.tangent;\n"
    "  o.splat_uv = v.uv;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_land(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let sp_raw = textureSample(t_splat, s_clamp, f.splat_uv);\n"
    "  let sp_sum = max(sp_raw.r + sp_raw.g + sp_raw.b + sp_raw.a, 0.0001);\n"
    "  var w = sp_raw / sp_sum;\n"
    "  let n_geom = normalize(f.world_normal);\n"
    "  let slope = 1.0 - clamp(n_geom.y, 0.0, 1.0);\n"
    "  let cliff_boost = smoothstep(0.24, 0.52, slope);\n"
    "  w = mix(w, vec4<f32>(0.0, 0.0, 0.0, 1.0), cliff_boost * 0.80);\n"
    "  let dist = length(f.world_pos - u.cam_pos.xyz);\n"
    "  let uv_hi = f.world_pos.xz * lp.p0.y;\n"
    "  let uv_lo = f.world_pos.xz * lp.p0.z + vec2<f32>(0.37, 0.61);\n"
    "  let macro_mix = clamp(0.22 + smoothstep(25.0, 120.0, dist) * 0.48, 0.22, 0.70);\n"
    "\n"
    "  let d0 = mix(textureSample(t_diff0, s_repeat, uv_hi).rgb, textureSample(t_diff0, s_repeat, uv_lo).rgb, macro_mix);\n"
    "  let d1 = mix(textureSample(t_diff1, s_repeat, uv_hi).rgb, textureSample(t_diff1, s_repeat, uv_lo).rgb, macro_mix);\n"
    "  let d2 = mix(textureSample(t_diff2, s_repeat, uv_hi).rgb, textureSample(t_diff2, s_repeat, uv_lo).rgb, macro_mix);\n"
    "  let d3 = mix(textureSample(t_diff3, s_repeat, uv_hi * 0.75).rgb, textureSample(t_diff3, s_repeat, uv_lo * 0.75).rgb, macro_mix);\n"
    "  let diff_srgb = d0 * w.r + d1 * w.g + d2 * w.b + d3 * w.a;\n"
    "  var albedo = srgb_to_linear(diff_srgb);\n"
    "  let macro_var = 0.90 + 0.18 * vnoise(f.world_pos.xz * 0.045);\n"
    "  albedo = albedo * macro_var;\n"
    "\n"
    "  let n0 = textureSample(t_norm0, s_repeat, uv_hi).xy * 2.0 - vec2<f32>(1.0, 1.0);\n"
    "  let n1 = textureSample(t_norm1, s_repeat, uv_hi).xy * 2.0 - vec2<f32>(1.0, 1.0);\n"
    "  let n2 = textureSample(t_norm2, s_repeat, uv_hi).xy * 2.0 - vec2<f32>(1.0, 1.0);\n"
    "  let n3 = textureSample(t_norm3, s_repeat, uv_hi * 0.75).xy * 2.0 - vec2<f32>(1.0, 1.0);\n"
    "  let n_xy = (n0 * w.r + n1 * w.g + n2 * w.b + n3 * w.a) * lp.p0.w;\n"
    "  let n_z = sqrt(max(1.0 - dot(n_xy, n_xy), 0.0001));\n"
    "  let t_ortho = f.world_tangent.xyz - n_geom * dot(f.world_tangent.xyz, n_geom);\n"
    "  var n = n_geom;\n"
    "  if (length(t_ortho) > 0.001) {\n"
    "    let T = normalize(t_ortho);\n"
    "    let B = cross(n_geom, T) * f.world_tangent.w;\n"
    "    n = normalize(T * n_xy.x + B * n_xy.y + n_geom * n_z);\n"
    "  }\n"
    "\n"
    "  var rough = 0.86 * w.r + 0.88 * w.g + 0.84 * w.b + 0.78 * w.a;\n"
    "  var spec_str = 0.16 * w.r + 0.12 * w.g + 0.15 * w.b + 0.24 * w.a;\n"
    "  let above_sea = f.world_pos.y - lp.p0.x;\n"
    "  if (above_sea < 1.55) {\n"
    "    let wet_dark = 1.0 - smoothstep(-0.35, 1.55, above_sea);\n"
    "    let shore_sheen = smoothstep(-0.85, 0.02, above_sea) * (1.0 - smoothstep(0.02, 1.55, above_sea));\n"
    "    albedo = albedo * mix(1.0, 0.62, wet_dark);\n"
    "    rough = mix(rough, 0.22, shore_sheen);\n"
    "    spec_str = mix(spec_str, 0.62, shore_sheen);\n"
    "  }\n"
    "\n"
    "  let to_eye = normalize(u.cam_pos.xyz - f.world_pos);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sun_col = u.sun_color.rgb;\n"
    "  let ndl_geom = max(dot(n_geom, sun), 0.0);\n"
    "  let sh = eval_shadow(f.world_pos, n_geom, ndl_geom);\n"
    "  let ndl = max(dot(n, sun), 0.0);\n"
    "  let fill_dir = normalize(vec3<f32>(-sun.x, 0.42, -sun.z));\n"
    "  let ndl_fill = max(dot(n, fill_dir), 0.0);\n"
    "  let hemi = n.y * 0.5 + 0.5;\n"
    "  let sky_amb = mix(vec3<f32>(0.10, 0.09, 0.08), u.sky_horizon.rgb * 0.55 + u.sky_zenith.rgb * 0.45, hemi) * u.atmo_params.w;\n"
    "  let fill_light = (u.sky_horizon.rgb * 0.38 + vec3<f32>(0.10, 0.14, 0.22)) * ndl_fill * 0.36 * u.atmo_params.w;\n"
    "  let half_v = normalize(sun + to_eye);\n"
    "  let a2 = max(rough * rough * rough * rough, 0.002);\n"
    "  let ndh = max(dot(n, half_v), 0.0);\n"
    "  let denom = ndh * ndh * (a2 - 1.0) + 1.0;\n"
    "  let ggx = a2 / (3.14159265 * denom * denom);\n"
    "  let fres = 0.04 + 0.96 * pow(1.0 - max(dot(to_eye, half_v), 0.0), 5.0);\n"
    "  let spec = ggx * fres * ndl * spec_str * 0.55 * sh;\n"
    "  var fire_add = vec3<f32>(0.0);\n"
    "  let fcnt = i32(u.water_params.w + 0.5);\n"
    "  if (fcnt > 0) {\n"
    "    let t_fl = u.sun_dir.w;\n"
    "    for (var fi = 0; fi < 4; fi = fi + 1) {\n"
    "      if (fi >= fcnt) { break; }\n"
    "      let fl = u.fire_lights[fi];\n"
    "      let mag = abs(fl.w);\n"
    "      if (mag <= 0.001) { continue; }\n"
    "      let to_l = fl.xyz - f.world_pos;\n"
    "      let d2 = dot(to_l, to_l);\n"
    "      if (d2 > 1024.0) { continue; }\n"
    "      let d = sqrt(max(d2, 0.04));\n"
    "      let win = clamp(1.0 - d / 32.0, 0.0, 1.0);\n"
    "      let att = (win * win) / (1.0 + d2 * 0.070);\n"
    "      let is_tek = fl.w < 0.0;\n"
    "      let flick = select(0.88 + 0.12 * sin(t_fl * 9.2 + fl.x * 1.7 + fl.z * 2.3) * cos(t_fl * 5.7 + fl.y), 0.94 + 0.06 * sin(t_fl * 4.2 + fl.x * 0.8), is_tek);\n"
    "      let lndl = max(dot(n, to_l / d), 0.0);\n"
    "      let lcol = select(vec3<f32>(1.00, 0.48, 0.13), vec3<f32>(0.08, 0.80, 1.38), is_tek);\n"
    "      fire_add = fire_add + lcol * (mag * flick * att * (lndl * 0.90 + 0.24));\n"
    "    }\n"
    "  }\n"
    "  var caust = 0.0;\n"
    "  let sub_d = lp.p0.x - f.world_pos.y;\n"
    "  if (sub_d > 0.01 && u.water_params.z > 0.001) {\n"
    "    let refr_xz = f.world_pos.xz - sun.xz * (sub_d / max(sun.y, 0.34));\n"
    "    let t_c = u.sun_dir.w;\n"
    "    let cp1 = refr_xz * 0.44 + vec2<f32>(t_c * 0.42, -t_c * 0.28);\n"
    "    let cp2 = (mat2x2<f32>(0.80, -0.60, 0.60, 0.80) * refr_xz) * 0.68 + vec2<f32>(-t_c * 0.34, t_c * 0.46);\n"
    "    let cw1 = vnoise(cp1 * 1.15) * 1.95;\n"
    "    let cw2 = vnoise(cp2 * 1.05) * 1.95;\n"
    "    let cc1 = abs(sin(cp1.x + cw1) * cos(cp1.y - cw2));\n"
    "    let cc2 = abs(sin(cp2.x - cw2) * cos(cp2.y + cw1));\n"
    "    let net = clamp(1.0 - min(cc1, cc2), 0.0, 1.0);\n"
    "    let ridge = pow(net, 3.8) * 1.18 + pow(net, 9.0) * 0.72;\n"
    "    let uw_b = mix(1.0, 1.42, clamp(u.water_params.y, 0.0, 1.0));\n"
    "    let d_rate = mix(0.10, 0.040, clamp(u.water_params.y, 0.0, 1.0));\n"
    "    caust = ridge * smoothstep(0.01, 0.35, sub_d) * exp(-sub_d * d_rate) * clamp(n.y, 0.0, 1.0) * u.water_params.z * uw_b * (0.55 + 0.45 * sh);\n"
    "  }\n"
    "  var hdr = albedo * (sky_amb + fill_light + sun_col * (ndl * sh) + fire_add) + sun_col * spec + (albedo * 0.75 + vec3<f32>(0.08, 0.18, 0.20)) * vec3<f32>(0.56, 0.96, 1.00) * caust;\n"
    "\n"
    "  let view_dir = normalize(f.world_pos - u.cam_pos.xyz);\n"
    "  if (u.water_params.y > 0.001) {\n"
    "    let uw = clamp(u.water_params.y, 0.0, 1.0);\n"
    "    let absorb = vec3<f32>(exp(-dist * 0.048), exp(-dist * 0.014), exp(-dist * 0.007));\n"
    "    let uw_hdr = hdr * mix(vec3<f32>(1.0), absorb, uw);\n"
    "    let uw_fog = 1.0 - exp(-dist * max(u.underwater_tint.w, 0.018));\n"
    "    let uw_sdot = max(dot(view_dir, sun), 0.0);\n"
    "    let uw_grad = mix(u.underwater_tint.rgb * vec3<f32>(0.55, 0.62, 0.78), u.underwater_tint.rgb * vec3<f32>(1.05, 1.32, 1.36), smoothstep(-0.45, 0.35, view_dir.y));\n"
    "    let uw_shaft = pow(0.5 + 0.5 * sin(atan2(view_dir.x, view_dir.z) * 7.5 + u.sun_dir.w * 0.28), 2.4) * smoothstep(-0.20, 0.40, view_dir.y);\n"
    "    let uw_col = uw_grad * (0.92 + 0.32 * max(sun.y, 0.15)) + vec3<f32>(0.18, 0.72, 0.80) * (0.28 * pow(uw_sdot, 3.0) + 0.22 * uw_shaft);\n"
    "    hdr = mix(hdr, mix(uw_hdr, uw_col, clamp(uw_fog, 0.0, 0.92)), uw) * u.sky_zenith.a;\n"
    "  } else {\n"
    "    let fog_d = clamp((dist - 16.0) / max(u.cam_pos.w * 0.72, 1.0), 0.0, 1.0);\n"
    "    let alt_h = max(f.world_pos.y - lp.p0.x, 0.0);\n"
    "    let aerial_h = mix(0.68, 1.08, exp(-alt_h * 0.014));\n"
    "    let fog_amt = clamp((1.0 - exp(-fog_d * fog_d * (1.8 + u.sky_horizon.a * 2.6))) * (0.45 + 0.55 * u.sky_horizon.a) * aerial_h, 0.0, 0.88);\n"
    "    let fog_col = eval_sky_scatter(vec3<f32>(view_dir.x, max(view_dir.y, 0.02), view_dir.z));\n"
    "    hdr = mix(hdr, fog_col, fog_amt) * u.sky_zenith.a;\n"
    "  }\n"
    "  return vec4<f32>(linear_to_srgb(tonemap_aces(hdr)), 1.0);\n"
    "}\n";

/* Alpha-blended tropical ARK Ocean shader:
 * Animated multi-octave wave normal ripples, Schlick Fresnel Rayleigh/Mie sky reflection, sun glint,
 * real decoded seabed depth tint (turquoise shallows -> deep blue), and animated surf foam. */
static const char *ARK_OCEAN_WGSL =
    "struct Uniforms {\n"
    "  vp: mat4x4<f32>,\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos: vec4<f32>,\n"
    "  sun_dir: vec4<f32>,\n"
    "  sky_horizon: vec4<f32>,\n"
    "  sky_zenith: vec4<f32>,\n"
    "  light_vp: mat4x4<f32>,\n"
    "  sun_color: vec4<f32>,\n"
    "  atmo_params: vec4<f32>,\n"
    "  water_params: vec4<f32>,\n"
    "  fire_lights: array<vec4<f32>, 4>,\n"
    "  underwater_tint: vec4<f32>,\n"
    "};\n"
    "@group(0) @binding(0) var<uniform> u: Uniforms;\n"
    "fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {\n"
    "  let a = x * (2.51 * x + 0.03);\n"
    "  let b = x * (2.43 * x + 0.59) + 0.14;\n"
    "  return clamp(a / b, vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "}\n"
    "fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {\n"
    "  return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));\n"
    "}\n"
    "fn eval_sky_scatter(dir: vec3<f32>) -> vec3<f32> {\n"
    "  let d = normalize(dir);\n"
    "  let elev = clamp(d.y, 0.0, 1.0);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sun_elev = clamp(sun.y, -0.25, 1.0);\n"
    "  let golden = smoothstep(-0.04, 0.10, sun_elev) * (1.0 - smoothstep(0.28, 0.68, sun_elev));\n"
    "  let horiz_band = exp(-elev * 6.8);\n"
    "  let mid_sky = mix(u.sky_horizon.rgb, vec3<f32>(0.18, 0.42, 0.78), 0.58);\n"
    "  var sky = mix(mix(u.sky_horizon.rgb, mid_sky, smoothstep(0.0, 0.24, elev)), u.sky_zenith.rgb, pow(elev, 0.38)) * u.atmo_params.z;\n"
    "  let cos_t = dot(d, sun);\n"
    "  let sdot = max(cos_t, 0.0);\n"
    "  let g = 0.82;\n"
    "  let hg = (1.0 - g * g) / (12.56637 * pow(max(1.0 + g * g - 2.0 * g * cos_t, 0.002), 1.5));\n"
    "  let mie_col = mix(vec3<f32>(1.0, 0.88, 0.68), vec3<f32>(1.0, 0.58, 0.20), golden);\n"
    "  let mie = (hg * 0.22 + pow(sdot, 12.0) * 0.24 + pow(sdot, 96.0) * 1.15) * u.atmo_params.y * (0.35 + 0.65 * horiz_band);\n"
    "  sky = sky + mie_col * mie + vec3<f32>(1.0, 0.48, 0.14) * horiz_band * (0.12 + 0.88 * pow(sdot, 2.5)) * golden * 0.48;\n"
    "  return sky;\n"
    "}\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>,\n"
    "  @location(4) color: vec3<f32>,\n"
    "  @location(5) mat_id: u32,\n"
    "  @location(6) inst_row0: vec4<f32>,\n"
    "  @location(7) inst_row1: vec4<f32>,\n"
    "  @location(8) inst_row2: vec4<f32>,\n"
    "  @location(9) inst_tint: vec4<f32>,\n"
    "};\n"
    "struct VOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) world_pos: vec3<f32>,\n"
    "  @location(1) depth_m: f32,\n"
    "};\n"
    "@vertex fn vs_ocean(v: VIn) -> VOut {\n"
    "  let wp = vec3<f32>(\n"
    "    dot(v.inst_row0.xyz, v.pos) + v.inst_row0.w,\n"
    "    dot(v.inst_row1.xyz, v.pos) + v.inst_row1.w,\n"
    "    dot(v.inst_row2.xyz, v.pos) + v.inst_row2.w\n"
    "  );\n"
    "  var o: VOut;\n"
    "  o.clip = u.vp * vec4<f32>(wp, 1.0);\n"
    "  o.world_pos = wp;\n"
    "  o.depth_m = v.color.r;\n"
    "  return o;\n"
    "}\n"
    "fn ocean_hash21(p: vec2<f32>) -> f32 {\n"
    "  var p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);\n"
    "  p3 = p3 + vec3<f32>(dot(p3, p3.yzx + vec3<f32>(33.33, 33.33, 33.33)));\n"
    "  return fract((p3.x + p3.y) * p3.z);\n"
    "}\n"
    "fn ocean_vnoise_grad(p: vec2<f32>) -> vec3<f32> {\n"
    "  let i = floor(p);\n"
    "  let f = p - i;\n"
    "  let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);\n"
    "  let du = 30.0 * f * f * (f * (f - 2.0) + 1.0);\n"
    "  let a = ocean_hash21(i);\n"
    "  let b = ocean_hash21(i + vec2<f32>(1.0, 0.0));\n"
    "  let c = ocean_hash21(i + vec2<f32>(0.0, 1.0));\n"
    "  let d = ocean_hash21(i + vec2<f32>(1.0, 1.0));\n"
    "  let val = a + (b - a) * u.x + (c - a) * u.y + (a - b - c + d) * u.x * u.y;\n"
    "  let gx = du.x * ((b - a) + (a - b - c + d) * u.y);\n"
    "  let gy = du.y * ((c - a) + (a - b - c + d) * u.x);\n"
    "  return vec3<f32>(val, gx, gy);\n"
    "}\n"
    "fn nyq_att(freq: f32, span: f32) -> f32 {\n"
    "  let r = freq * span * 0.65;\n"
    "  let r2 = r * r;\n"
    "  return 1.0 / (1.0 + r2 * r2);\n"
    "}\n"
    "@fragment fn fs_ocean(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let depth = f.depth_m;\n"
    "  if (depth <= 0.005) { discard; }\n"
    "  let t = u.sun_dir.w;\n"
    "  let dist = length(f.world_pos - u.cam_pos.xyz);\n"
    "  let p = f.world_pos.xz;\n"
    "  let px_span = clamp(max(length(dpdx(p)), length(dpdy(p))), 0.025, 32.0);\n"
    "  let rot1 = mat2x2<f32>(0.80, 0.60, -0.60, 0.80);\n"
    "  let rot2 = mat2x2<f32>(0.54, -0.84, 0.84, 0.54);\n"
    "  let g0 = ocean_vnoise_grad(p * 0.075 + vec2<f32>(t * 0.18, -t * 0.14));\n"
    "  let g1 = ocean_vnoise_grad((rot1 * p) * 0.19 + vec2<f32>(-t * 0.32, t * 0.24));\n"
    "  let g2 = ocean_vnoise_grad((rot2 * p) * 0.48 + vec2<f32>(t * 0.52, t * 0.36));\n"
    "  let g3 = ocean_vnoise_grad(p * 1.18 + vec2<f32>(-t * 0.78, -t * 0.64));\n"
    "  let g4 = ocean_vnoise_grad((rot1 * p) * 2.65 + vec2<f32>(t * 1.10, -t * 0.92));\n"
    "  let w0 = nyq_att(0.075, px_span) * (1.0 - smoothstep(260.0, 920.0, dist));\n"
    "  let w1 = nyq_att(0.19,  px_span) * (1.0 - smoothstep(140.0, 520.0, dist));\n"
    "  let w2 = nyq_att(0.48,  px_span) * (1.0 - smoothstep(65.0,  240.0, dist));\n"
    "  let w3 = nyq_att(1.18,  px_span) * (1.0 - smoothstep(26.0,  110.0, dist));\n"
    "  let w4 = nyq_att(2.65,  px_span) * (1.0 - smoothstep(10.0,   48.0, dist));\n"
    "  let grad = g0.yz * (0.042 * w0)\n"
    "           + (transpose(rot1) * g1.yz) * (0.034 * w1)\n"
    "           + (transpose(rot2) * g2.yz) * (0.026 * w2)\n"
    "           + g3.yz * (0.018 * w3)\n"
    "           + (transpose(rot1) * g4.yz) * (0.011 * w4);\n"
    "  let n = normalize(vec3<f32>(-grad.x, 1.0, -grad.y));\n"
    "\n"
    "  let to_eye = normalize(u.cam_pos.xyz - f.world_pos);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sun_col = u.sun_color.rgb;\n"
    "  if (u.water_params.y > 0.5 && u.cam_pos.y < f.world_pos.y) {\n"
    "    let n_down = normalize(vec3<f32>(grad.x * 2.8, -1.0, grad.y * 2.8));\n"
    "    let ndv_u = max(dot(n_down, to_eye), 0.0);\n"
    "    let ripple_shimmer = clamp(g1.x * 0.55 + g2.x * 0.45, 0.0, 1.0);\n"
    "    let snell = smoothstep(0.32, 0.62, ndv_u + (ripple_shimmer - 0.5) * 0.18);\n"
    "    let refr_dir = normalize(vec3<f32>(-to_eye.x * 0.72 + grad.x * 2.2, max(-to_eye.y, 0.18), -to_eye.z * 0.72 + grad.y * 2.2));\n"
    "    let sky_up = eval_sky_scatter(refr_dir) * 1.45 + vec3<f32>(0.22, 0.78, 0.86) * (0.35 + 0.55 * ripple_shimmer);\n"
    "    let sun_glint = sun_col * (0.65 * pow(max(dot(refr_dir, sun), 0.0), 10.0) + 1.35 * pow(max(dot(refr_dir, sun), 0.0), 48.0));\n"
    "    let tir_col = u.underwater_tint.rgb * (0.58 + 0.78 * ripple_shimmer) + vec3<f32>(0.18, 0.72, 0.80) * pow(ripple_shimmer, 3.0) * 0.48;\n"
    "    var uw_surf = mix(tir_col, sky_up + sun_glint, snell);\n"
    "    let uw_fog = 1.0 - exp(-dist * max(u.underwater_tint.w * 0.82, 0.015));\n"
    "    let uw_far = u.underwater_tint.rgb * vec3<f32>(0.92, 1.24, 1.32);\n"
    "    uw_surf = mix(uw_surf, uw_far, clamp(uw_fog, 0.0, 0.90)) * u.sky_zenith.a;\n"
    "    return vec4<f32>(linear_to_srgb(tonemap_aces(uw_surf)), mix(0.84, 0.60, snell));\n"
    "  }\n"
    "  let ndv = max(dot(n, to_eye), 0.0);\n"
    "  let fres = 0.03 + 0.97 * pow(1.0 - ndv, 4.5);\n"
    "  let refl_dir = reflect(-to_eye, n);\n"
    "  let sky_refl = eval_sky_scatter(vec3<f32>(refl_dir.x, max(refl_dir.y, 0.03), refl_dir.z));\n"
    "\n"
    "  let shallow_col = vec3<f32>(0.07, 0.42, 0.42);\n"
    "  let mid_col     = vec3<f32>(0.02, 0.21, 0.32);\n"
    "  let deep_col    = vec3<f32>(0.008, 0.065, 0.17);\n"
    "  let t_mid = smoothstep(0.15, 1.6, depth);\n"
    "  let t_deep = smoothstep(1.5, 9.0, depth);\n"
    "  var water_col = mix(shallow_col, mid_col, t_mid);\n"
    "  water_col = mix(water_col, deep_col, t_deep);\n"
    "\n"
    "  let crest = clamp(g0.x * 0.55 + g1.x * 0.35 + g2.x * 0.25, 0.0, 1.2);\n"
    "  let sss = (0.25 + 0.75 * pow(max(dot(to_eye, -sun), 0.0), 2.5)) * (1.0 - t_deep) * (0.14 + 0.14 * crest);\n"
    "  water_col = water_col + vec3<f32>(0.05, 0.44, 0.40) * sss;\n"
    "\n"
    "  let shore_band = (1.0 - smoothstep(0.02, 0.46, depth)) * smoothstep(0.004, 0.09, depth);\n"
    "  let surf_rip = 0.5 + 0.5 * sin(depth * 6.8 - t * 2.1 + g1.x * 4.4 + g2.x * 2.6);\n"
    "  let foam = shore_band * (0.28 + 0.48 * smoothstep(0.28, 0.86, surf_rip));\n"
    "  let wc_fade = 1.0 - smoothstep(35.0, 120.0, dist);\n"
    "  let whitecap = smoothstep(0.84, 1.06, crest) * 0.08 * wc_fade;\n"
    "\n"
    "  let half_v = normalize(sun + to_eye);\n"
    "  let ndl = max(dot(n, sun), 0.0);\n"
    "  let ndh = max(dot(n, half_v), 0.0);\n"
    "  let a2 = mix(0.011, 0.068, smoothstep(45.0, 420.0, dist));\n"
    "  let denom = ndh * ndh * (a2 - 1.0) + 1.0;\n"
    "  let ggx = a2 / (3.14159265 * denom * denom);\n"
    "  let spec = ggx * fres * ndl * 1.02;\n"
    "\n"
    "  let sun_luma = max(0.28, (sun_col.r + sun_col.g + sun_col.b) * 0.16);\n"
    "  var hdr = mix(water_col * (0.40 * u.atmo_params.w + 0.80 * ndl * sun_luma), sky_refl * 0.88, clamp(fres * 0.80, 0.10, 0.84));\n"
    "  hdr = hdr + sun_col * spec + mix(vec3<f32>(0.88, 0.92, 0.96), sun_col * 0.45, 0.35) * (foam * 0.82 + whitecap);\n"
    "\n"
    "  let fog_d = clamp((dist - 16.0) / max(u.cam_pos.w * 0.72, 1.0), 0.0, 1.0);\n"
    "  let fog_amt = clamp((1.0 - exp(-fog_d * fog_d * (1.8 + u.sky_horizon.a * 2.6))) * (0.45 + 0.55 * u.sky_horizon.a), 0.0, 0.88);\n"
    "  let view_dir = normalize(f.world_pos - u.cam_pos.xyz);\n"
    "  let fog_col = eval_sky_scatter(vec3<f32>(view_dir.x, max(view_dir.y, 0.02), view_dir.z));\n"
    "  hdr = mix(hdr, fog_col, fog_amt) * u.sky_zenith.a;\n"
    "\n"
    "  let shore_fade = smoothstep(0.0, 0.24, depth);\n"
    "  let alpha = clamp(smoothstep(0.0, 0.38, depth) * 0.82 + fres * 0.34 * shore_fade + foam * 0.62, 0.0, 0.96);\n"
    "  return vec4<f32>(linear_to_srgb(tonemap_aces(hdr)), alpha);\n"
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
    WGPUBindGroupLayout shadow_frame_bgl;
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
    m->tuning[0] = 0.35f; /* spec_strength */
    m->tuning[1] = 1.0f;  /* normal_strength */
    m->tuning[2] = 0.0f;  /* emissive_boost */
    m->tuning[3] = 0.0f;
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
    shwgsl.code = sv(ARK_SHADOW_WGSL);
    WGPUShaderModuleDescriptor shsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    shsmd.nextInChain = &shwgsl.chain;
    g_host.shadow_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &shsmd);
    if (!g_host.shadow_shader) return -50;

    WGPUShaderSourceWGSL wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    wgsl.code = sv(ARK_WGSL);
    WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    smd.nextInChain = &wgsl.chain;
    g_host.shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
    if (!g_host.shader) return -5;

    WGPUShaderSourceWGSL lwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    lwgsl.code = sv(ARK_LANDSCAPE_WGSL);
    WGPUShaderModuleDescriptor lsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    lsmd.nextInChain = &lwgsl.chain;
    g_host.land_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &lsmd);
    if (!g_host.land_shader) return -51;

    WGPUShaderSourceWGSL owgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    owgsl.code = sv(ARK_OCEAN_WGSL);
    WGPUShaderModuleDescriptor osmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    osmd.nextInChain = &owgsl.chain;
    g_host.ocean_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &osmd);
    if (!g_host.ocean_shader) return -52;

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

    WGPUPipelineLayoutDescriptor ocean_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    ocean_pld.bindGroupLayoutCount = 1;
    ocean_pld.bindGroupLayouts = &g_host.frame_bgl;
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

    /* 1. Sky dome pipeline */
    WGPUFragmentState sky_frag = WGPU_FRAGMENT_STATE_INIT;
    sky_frag.module = g_host.shader;
    sky_frag.entryPoint = sv("fs_sky");
    sky_frag.targetCount = 1;
    sky_frag.targets = &ct;

    WGPUDepthStencilState sky_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    sky_depth.format = WGPUTextureFormat_Depth24Plus;
    sky_depth.depthWriteEnabled = WGPUOptionalBool_False;
    sky_depth.depthCompare = WGPUCompareFunction_Always;

    WGPURenderPipelineDescriptor sky_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    sky_rpd.layout = g_host.sky_pipe_layout;
    sky_rpd.vertex.module = g_host.shader;
    sky_rpd.vertex.entryPoint = sv("vs_sky");
    sky_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    sky_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    sky_rpd.primitive.cullMode = WGPUCullMode_None;
    sky_rpd.depthStencil = &sky_depth;
    sky_rpd.multisample.count = 1;
    sky_rpd.multisample.mask = 0xFFFFFFFFu;
    sky_rpd.fragment = &sky_frag;
    g_host.sky_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sky_rpd);
    if (!g_host.sky_pipeline) return -6;

    /* 2. Instanced 3D world pipeline (vertex stride 64B + full 4x3 affine instance stride 64B) */
    WGPUVertexAttribute v_attrs[6] = {
        { NULL, WGPUVertexFormat_Float32x3, 0,  0 }, /* pos */
        { NULL, WGPUVertexFormat_Float32x3, 12, 1 }, /* normal */
        { NULL, WGPUVertexFormat_Float32x4, 24, 2 }, /* tangent xyz + sign */
        { NULL, WGPUVertexFormat_Float32x2, 40, 3 }, /* uv */
        { NULL, WGPUVertexFormat_Float32x3, 48, 4 }, /* color */
        { NULL, WGPUVertexFormat_Uint32,    60, 5 }, /* mat_id */
    };
    WGPUVertexAttribute i_attrs[4] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  6 }, /* inst_row0 */
        { NULL, WGPUVertexFormat_Float32x4, 16, 7 }, /* inst_row1 */
        { NULL, WGPUVertexFormat_Float32x4, 32, 8 }, /* inst_row2 */
        { NULL, WGPUVertexFormat_Float32x4, 48, 9 }, /* inst_tint */
    };
    WGPUVertexBufferLayout vbls[2] = {
        WGPU_VERTEX_BUFFER_LAYOUT_INIT,
        WGPU_VERTEX_BUFFER_LAYOUT_INIT,
    };
    vbls[0].stepMode = WGPUVertexStepMode_Vertex;
    vbls[0].arrayStride = 64;
    vbls[0].attributeCount = 6;
    vbls[0].attributes = v_attrs;
    vbls[1].stepMode = WGPUVertexStepMode_Instance;
    vbls[1].arrayStride = 64;
    vbls[1].attributeCount = 4;
    vbls[1].attributes = i_attrs;

    WGPUFragmentState world_frag = WGPU_FRAGMENT_STATE_INIT;
    world_frag.module = g_host.shader;
    world_frag.entryPoint = sv("fs_world");
    world_frag.targetCount = 1;
    world_frag.targets = &ct;

    WGPUDepthStencilState world_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    world_depth.format = WGPUTextureFormat_Depth24Plus;
    world_depth.depthWriteEnabled = WGPUOptionalBool_True;
    world_depth.depthCompare = WGPUCompareFunction_Less;

    WGPURenderPipelineDescriptor world_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    world_rpd.layout = g_host.world_pipe_layout;
    world_rpd.vertex.module = g_host.shader;
    world_rpd.vertex.entryPoint = sv("vs_world");
    world_rpd.vertex.bufferCount = 2;
    world_rpd.vertex.buffers = vbls;
    world_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    world_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    world_rpd.primitive.cullMode = WGPUCullMode_None;
    world_rpd.depthStencil = &world_depth;
    world_rpd.multisample.count = 1;
    world_rpd.multisample.mask = 0xFFFFFFFFu;
    world_rpd.fragment = &world_frag;
    g_host.world_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &world_rpd);
    if (!g_host.world_pipeline) return -6;

    /* 2B. Directional 2048x2048 Shadow Map Depth-Only Pipeline (with foliage alpha cutout) */
    WGPUFragmentState shadow_frag = WGPU_FRAGMENT_STATE_INIT;
    shadow_frag.module = g_host.shadow_shader;
    shadow_frag.entryPoint = sv("fs_shadow");
    shadow_frag.targetCount = 0;
    shadow_frag.targets = NULL;

    WGPUDepthStencilState shadow_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    shadow_depth.format = WGPUTextureFormat_Depth32Float;
    shadow_depth.depthWriteEnabled = WGPUOptionalBool_True;
    shadow_depth.depthCompare = WGPUCompareFunction_LessEqual;
    shadow_depth.depthBias = 2;
    shadow_depth.depthBiasSlopeScale = 1.75f;
    shadow_depth.depthBiasClamp = 0.01f;

    WGPURenderPipelineDescriptor shadow_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    shadow_rpd.layout = g_host.shadow_pipe_layout;
    shadow_rpd.vertex.module = g_host.shadow_shader;
    shadow_rpd.vertex.entryPoint = sv("vs_shadow");
    shadow_rpd.vertex.bufferCount = 2;
    shadow_rpd.vertex.buffers = vbls;
    shadow_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    shadow_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    shadow_rpd.primitive.cullMode = WGPUCullMode_None;
    shadow_rpd.depthStencil = &shadow_depth;
    shadow_rpd.multisample.count = 1;
    shadow_rpd.multisample.mask = 0xFFFFFFFFu;
    shadow_rpd.fragment = &shadow_frag;
    g_host.shadow_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &shadow_rpd);
    if (!g_host.shadow_pipeline) return -60;
    ark_report_handwritten_once(&g_logged_world_wgsl, "wgpu_world_shader",
        "hand-written WGSL vs_world/fs_world PBR, GGX, PCF shadow, fog, and tonemap_aces (not compiled UE4 DXBC)");

    /* 3. Multi-layer splatmap Landscape pipeline (same 64B vertex + 32B instance layout) */
    WGPUFragmentState land_frag = WGPU_FRAGMENT_STATE_INIT;
    land_frag.module = g_host.land_shader;
    land_frag.entryPoint = sv("fs_land");
    land_frag.targetCount = 1;
    land_frag.targets = &ct;

    WGPURenderPipelineDescriptor land_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    land_rpd.layout = g_host.land_pipe_layout;
    land_rpd.vertex.module = g_host.land_shader;
    land_rpd.vertex.entryPoint = sv("vs_land");
    land_rpd.vertex.bufferCount = 2;
    land_rpd.vertex.buffers = vbls;
    land_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    land_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    land_rpd.primitive.cullMode = WGPUCullMode_None;
    land_rpd.depthStencil = &world_depth;
    land_rpd.multisample.count = 1;
    land_rpd.multisample.mask = 0xFFFFFFFFu;
    land_rpd.fragment = &land_frag;
    g_host.land_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &land_rpd);
    if (!g_host.land_pipeline) return -61;
    ark_report_handwritten_once(&g_logged_land_wgsl, "wgpu_landscape_shader",
        "hand-written WGSL fs_land terrain splat blending, detail noise, wet shoreline, caustics, and fog (not compiled UE4 DXBC)");

    /* Shared SrcAlpha/OneMinusSrcAlpha blend state for Ocean & 2D HUD */
    WGPUBlendState alpha_blend = WGPU_BLEND_STATE_INIT;
    alpha_blend.color.operation = WGPUBlendOperation_Add;
    alpha_blend.color.srcFactor = WGPUBlendFactor_SrcAlpha;
    alpha_blend.color.dstFactor = WGPUBlendFactor_OneMinusSrcAlpha;
    alpha_blend.alpha.operation = WGPUBlendOperation_Add;
    alpha_blend.alpha.srcFactor = WGPUBlendFactor_One;
    alpha_blend.alpha.dstFactor = WGPUBlendFactor_OneMinusSrcAlpha;

    WGPUColorTargetState ct_alpha = WGPU_COLOR_TARGET_STATE_INIT;
    ct_alpha.format = WGPUTextureFormat_BGRA8Unorm;
    ct_alpha.blend = &alpha_blend;
    ct_alpha.writeMask = WGPUColorWriteMask_All;

    /* 4. Alpha-blended Ocean pipeline (depth test Less, depth write False) */
    WGPUFragmentState ocean_frag = WGPU_FRAGMENT_STATE_INIT;
    ocean_frag.module = g_host.ocean_shader;
    ocean_frag.entryPoint = sv("fs_ocean");
    ocean_frag.targetCount = 1;
    ocean_frag.targets = &ct_alpha;

    WGPUDepthStencilState ocean_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    ocean_depth.format = WGPUTextureFormat_Depth24Plus;
    ocean_depth.depthWriteEnabled = WGPUOptionalBool_False;
    ocean_depth.depthCompare = WGPUCompareFunction_Less;

    WGPURenderPipelineDescriptor ocean_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    ocean_rpd.layout = g_host.ocean_pipe_layout;
    ocean_rpd.vertex.module = g_host.ocean_shader;
    ocean_rpd.vertex.entryPoint = sv("vs_ocean");
    ocean_rpd.vertex.bufferCount = 2;
    ocean_rpd.vertex.buffers = vbls;
    ocean_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    ocean_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    ocean_rpd.primitive.cullMode = WGPUCullMode_None;
    ocean_rpd.depthStencil = &ocean_depth;
    ocean_rpd.multisample.count = 1;
    ocean_rpd.multisample.mask = 0xFFFFFFFFu;
    ocean_rpd.fragment = &ocean_frag;
    g_host.ocean_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ocean_rpd);
    if (!g_host.ocean_pipeline) return -62;
    ark_report_handwritten_once(&g_logged_ocean_wgsl, "wgpu_ocean_shader",
        "hand-written WGSL ARK_OCEAN_WGSL wave normals, Fresnel sky reflection, and surf foam (not compiled UE4 DXBC)");

    /* 4B. Additive emissive Obelisk beam pipeline (depth test LessEqual, depth write False) */
    WGPUBlendState add_blend = WGPU_BLEND_STATE_INIT;
    add_blend.color.operation = WGPUBlendOperation_Add;
    add_blend.color.srcFactor = WGPUBlendFactor_SrcAlpha;
    add_blend.color.dstFactor = WGPUBlendFactor_One;
    add_blend.alpha.operation = WGPUBlendOperation_Add;
    add_blend.alpha.srcFactor = WGPUBlendFactor_Zero;
    add_blend.alpha.dstFactor = WGPUBlendFactor_One;

    WGPUColorTargetState ct_add = WGPU_COLOR_TARGET_STATE_INIT;
    ct_add.format = WGPUTextureFormat_BGRA8Unorm;
    ct_add.blend = &add_blend;
    ct_add.writeMask = WGPUColorWriteMask_All;

    WGPUFragmentState beam_frag = WGPU_FRAGMENT_STATE_INIT;
    beam_frag.module = g_host.shader;
    beam_frag.entryPoint = sv("fs_beam");
    beam_frag.targetCount = 1;
    beam_frag.targets = &ct_add;

    WGPUDepthStencilState beam_depth = WGPU_DEPTH_STENCIL_STATE_INIT;
    beam_depth.format = WGPUTextureFormat_Depth24Plus;
    beam_depth.depthWriteEnabled = WGPUOptionalBool_False;
    beam_depth.depthCompare = WGPUCompareFunction_LessEqual;

    WGPURenderPipelineDescriptor beam_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    beam_rpd.layout = g_host.world_pipe_layout;
    beam_rpd.vertex.module = g_host.shader;
    beam_rpd.vertex.entryPoint = sv("vs_world");
    beam_rpd.vertex.bufferCount = 2;
    beam_rpd.vertex.buffers = vbls;
    beam_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    beam_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    beam_rpd.primitive.cullMode = WGPUCullMode_None;
    beam_rpd.depthStencil = &beam_depth;
    beam_rpd.multisample.count = 1;
    beam_rpd.multisample.mask = 0xFFFFFFFFu;
    beam_rpd.fragment = &beam_frag;
    g_host.beam_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &beam_rpd);
    if (!g_host.beam_pipeline) return -64;
    ark_report_handwritten_once(&g_logged_beam_wgsl, "wgpu_beam_shader",
        "hand-written WGSL fs_beam obelisk/supply-drop shimmer (not compiled UE4 DXBC)");

    /* 4C. Alpha-blended real cooked SubUV fire flipbook pipeline (keeps golden-orange flame crisp against bright blue sky) */
    WGPUFragmentState flame_frag = beam_frag;
    flame_frag.targets = &ct_alpha;
    WGPURenderPipelineDescriptor flame_rpd = beam_rpd;
    flame_rpd.fragment = &flame_frag;
    g_host.flame_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &flame_rpd);
    if (!g_host.flame_pipeline) return -65;
    ark_report_handwritten_once(&g_logged_flame_wgsl, "wgpu_flame_shader",
        "hand-written WGSL alpha-blended tint/tonemap around real cooked fire_64_2048_01.uasset (not compiled fire_SubUVMat DXBC)");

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
        umg_rpd.depthStencil = &sky_depth;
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
        pba_rpd.depthStencil = &sky_depth;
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

    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = target_view;
    ca.loadOp = WGPULoadOp_Clear;
    ca.storeOp = WGPUStoreOp_Store;
    ca.clearValue = (WGPUColor){ 0.35, 0.58, 0.86, 1.0 };

    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view;
    da.depthLoadOp = WGPULoadOp_Clear;
    da.depthStoreOp = WGPUStoreOp_Store;
    da.depthClearValue = 1.0f;

    WGPURenderPassDescriptor rpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rpd.colorAttachmentCount = 1;
    rpd.colorAttachments = &ca;
    rpd.depthStencilAttachment = &da;

    WGPURenderPassEncoder pass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rpd);
    g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.frame_bg, 0, NULL);

    /* Pass 1: Rayleigh/Mie Atmospheric Sky Dome */
    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.sky_pipeline);
    g_api.wgpuRenderPassEncoderDraw(pass, 3, 1, 0, 0);
    fstats.main_draw_calls++;

    /* Pass 2: Multi-layer splatmap Landscape terrain tiles (camera-frustum culled) */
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
            fstats.main_draw_calls++;
            fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }

    /* Pass 3: Opaque & alpha-cutout instanced 3D world props + animated dinos (camera-frustum culled) */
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
        fstats.main_draw_calls++;
        fstats.drawn_instances += (uint64_t)icount;
        fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
    }

    /* Pass 4: Alpha-blended animated ocean water at sea level */
    if (g_host.ocean_pipeline) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.ocean_pipeline);
        for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
            MeshSlot *ms = &g_host.meshes[i];
            if (!cam_vis[i] || ms->slot_kind != SLOT_KIND_OCEAN) continue;
            WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
            uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
            fstats.main_draw_calls++;
            fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }

    /* Pass 4B: Additive emissive Obelisk energy beams (depth-tested, no depth write) */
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
            fstats.main_draw_calls++;
            fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
    }

    if (!has_viewmodel) {
        draw_umg_ui_batches(pass, &fstats);
    }

    g_api.wgpuRenderPassEncoderEnd(pass);
    g_api.wgpuRenderPassEncoderRelease(pass);

    /* Pass 5 + 6: First-person held cooked weapon viewmodel (fresh depth clear so it never clips world geometry) + additive torch flame + 2D HUD */
    if (has_viewmodel) {
        WGPURenderPassColorAttachment vca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
        vca.view = target_view;
        vca.loadOp = WGPULoadOp_Load;
        vca.storeOp = WGPUStoreOp_Store;

        WGPURenderPassDepthStencilAttachment vda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
        vda.view = g_host.depth_view;
        vda.depthLoadOp = WGPULoadOp_Clear;
        vda.depthStoreOp = WGPUStoreOp_Store;
        vda.depthClearValue = 1.0f;

        WGPURenderPassDescriptor vrpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
        vrpd.colorAttachmentCount = 1;
        vrpd.colorAttachments = &vca;
        vrpd.depthStencilAttachment = &vda;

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
            fstats.main_draw_calls++;
            fstats.drawn_instances += (uint64_t)icount;
            fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
        }
        if (g_host.beam_pipeline) {
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_VIEWMODEL_GLOW || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                WGPURenderPipeline p_use = (ms->mat_data.flags[0] > 0.5f && ms->mat_data.emissive_col[3] > 0.5f && g_host.flame_pipeline)
                    ? g_host.flame_pipeline
                    : g_host.beam_pipeline;
                if (p_use == g_host.beam_pipeline && ms->mat_data.tuning[0] <= 0.5f) {
                    ark_report_handwritten_once(&g_logged_fallback_glow, "wgpu_fallback_torch_glow",
                        "SLOT_KIND_VIEWMODEL_GLOW fell back to procedural fs_beam glow without flipbook texture");
                }
                g_api.wgpuRenderPassEncoderSetPipeline(vpass, p_use);
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
                g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 1, mbg, 0, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(vpass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(vpass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(vpass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(vpass, ms->index_count, icount, 0, 0, 0);
                fstats.main_draw_calls++;
                fstats.drawn_instances += (uint64_t)icount;
                fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
            }
        }
        draw_umg_ui_batches(vpass, &fstats);
        g_api.wgpuRenderPassEncoderEnd(vpass);
        g_api.wgpuRenderPassEncoderRelease(vpass);
    }

    /* Pass 7: Scissored 3D CharacterViewPanel UI_PreviewWidget pass (renders cooked Survivor on top of hex panel) */
    if (g_host.umg_enabled && g_host.preview_enabled && g_host.preview_frame_bg && g_host.world_pipeline) {
        float vx = g_host.preview_vp[0];
        float vy = g_host.preview_vp[1];
        float vw = g_host.preview_vp[2];
        float vh = g_host.preview_vp[3];
        if (vx < 0.0f) { vw += vx; vx = 0.0f; }
        if (vy < 0.0f) { vh += vy; vy = 0.0f; }
        if (vx + vw > (float)g_host.width) vw = (float)g_host.width - vx;
        if (vy + vh > (float)g_host.height) vh = (float)g_host.height - vy;
        if (vw > 4.0f && vh > 4.0f) {
            WGPURenderPassColorAttachment pca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
            pca.view = target_view;
            pca.loadOp = WGPULoadOp_Load;
            pca.storeOp = WGPUStoreOp_Store;

            WGPURenderPassDepthStencilAttachment pda = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
            pda.view = g_host.depth_view;
            pda.depthLoadOp = WGPULoadOp_Clear;
            pda.depthStoreOp = WGPUStoreOp_Store;
            pda.depthClearValue = 1.0f;

            WGPURenderPassDescriptor prpd = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
            prpd.colorAttachmentCount = 1;
            prpd.colorAttachments = &pca;
            prpd.depthStencilAttachment = &pda;

            WGPURenderPassEncoder ppass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &prpd);
            g_api.wgpuRenderPassEncoderSetViewport(ppass, vx, vy, vw, vh, 0.0f, 1.0f);
            g_api.wgpuRenderPassEncoderSetScissorRect(ppass, (uint32_t)vx, (uint32_t)vy, (uint32_t)vw, (uint32_t)vh);
            g_api.wgpuRenderPassEncoderSetBindGroup(ppass, 0, g_host.preview_frame_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetPipeline(ppass, g_host.world_pipeline);
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_PREVIEW || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
                WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
                uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
                WGPUBindGroup mbg = ms->mat_bg ? ms->mat_bg : g_host.default_mat_bg;
                g_api.wgpuRenderPassEncoderSetBindGroup(ppass, 1, mbg, 0, NULL);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(ppass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetVertexBuffer(ppass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderSetIndexBuffer(ppass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
                g_api.wgpuRenderPassEncoderDrawIndexed(ppass, ms->index_count, icount, 0, 0, 0);
                fstats.main_draw_calls++;
                fstats.drawn_instances += (uint64_t)icount;
                fstats.drawn_triangles += ((uint64_t)ms->index_count / 3ULL) * (uint64_t)icount;
            }
            g_api.wgpuRenderPassEncoderEnd(ppass);
            g_api.wgpuRenderPassEncoderRelease(ppass);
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

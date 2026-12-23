/* Thin C11 wgpu-native v29 dynamic-load 3D shim for OpenARK Blood Client (Slice 2).
 * Dynamically loads libwgpu_native.so / wgpu_native.dll at runtime so Blood builds stay
 * hermetic across Linux and Windows without system GPU dev packages.
 * Exposes sky dome + instanced 3D world mesh pipeline with Depth24Plus, per-slot GPU
 * RGBA8 / BC1 / BC3 / BC5 diffuse + normal-map textures + sampler bind groups,
 * tangent-space normal-mapped PBR shading, headless BGRA readback, and Win32 surface hooks. */
#define WGPU_SKIP_DECLARATIONS
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <webgpu/webgpu.h>
#include <webgpu/wgpu.h>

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
#define HUD_ICON_SLOTS 6u
#define HOTBAR_SLOTS 8u
#define SHADOW_MAP_SIZE 2048u
#define FRAME_UNIFORM_BUF_SIZE 384u

#define SLOT_KIND_WORLD          0u
#define SLOT_KIND_LANDSCAPE      1u
#define SLOT_KIND_OCEAN          2u
#define SLOT_KIND_VIEWMODEL      3u
#define SLOT_KIND_BEAM           4u
#define SLOT_KIND_VIEWMODEL_GLOW 5u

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
    "    let base_lcol = select(vec3<f32>(1.00, 0.46, 0.11), vec3<f32>(0.08, 0.80, 1.38), is_tek);\n"
    "    let fcol = base_lcol * (mag * select(1.45, 1.55, is_tek) * flick * att);\n"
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
    "  if (mat.tuning.x > 0.5) {\n"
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

/* 2D Screen-space HUD overlay shader for the 6 real cooked ARK status icons (bottom-right),
 * 8-slot semi-transparent ARK bottom hotbar (bottom-center), and cooked TheIsland Minimap (top-left). */
static const char *ARK_HUD_WGSL =
    "struct HudParams {\n"
    "  rect_ndc: vec4<f32>,\n"   /* x0, y0, x1, y1 in NDC */
    "  style: vec4<f32>,\n"      /* x=fill/opacity, y=is_weight_or_active, z=mode(0=stat,1=hotbar,2=minimap), w=slot_num(1..8) */
    "  tint: vec4<f32>,\n"       /* rgb=filled icon or accent tint, a=opacity */
    "  pins0: vec4<f32>,\n"      /* x=player_u, y=player_v, z=player_yaw, w=obelisk_u */
    "  pins1: vec4<f32>,\n"      /* x=obelisk_v, y=drop_u, z=drop_v, w=unused */
    "};\n"
    "@group(0) @binding(0) var t_icon: texture_2d<f32>;\n"
    "@group(0) @binding(1) var s_clamp: sampler;\n"
    "@group(0) @binding(2) var<uniform> hp: HudParams;\n"
    "struct HOut {\n"
    "  @builtin(position) pos: vec4<f32>,\n"
    "  @location(0) uv: vec2<f32>,\n"
    "};\n"
    "fn sdf_seg(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {\n"
    "  let pa = p - a;\n"
    "  let ba = b - a;\n"
    "  let h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);\n"
    "  return length(pa - ba * h);\n"
    "}\n"
    "fn sdf_hotbar_digit(p: vec2<f32>, d: u32) -> f32 {\n"
    "  var m = 10.0;\n"
    "  if (d == 1u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.54, 0.14), vec2<f32>(0.54, 0.86)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.34, 0.28), vec2<f32>(0.54, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.32, 0.86), vec2<f32>(0.76, 0.86)));\n"
    "  } else if (d == 2u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.24, 0.24), vec2<f32>(0.42, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.42, 0.14), vec2<f32>(0.68, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.68, 0.14), vec2<f32>(0.78, 0.28)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.78, 0.28), vec2<f32>(0.74, 0.44)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.74, 0.44), vec2<f32>(0.22, 0.86)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.22, 0.86), vec2<f32>(0.80, 0.86)));\n"
    "  } else if (d == 3u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.24, 0.18), vec2<f32>(0.68, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.68, 0.14), vec2<f32>(0.78, 0.30)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.78, 0.30), vec2<f32>(0.60, 0.48)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.40, 0.48), vec2<f32>(0.64, 0.48)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.64, 0.48), vec2<f32>(0.78, 0.68)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.78, 0.68), vec2<f32>(0.66, 0.86)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.66, 0.86), vec2<f32>(0.24, 0.82)));\n"
    "  } else if (d == 4u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.66, 0.14), vec2<f32>(0.66, 0.86)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.66, 0.14), vec2<f32>(0.20, 0.60)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.20, 0.60), vec2<f32>(0.82, 0.60)));\n"
    "  } else if (d == 5u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.76, 0.14), vec2<f32>(0.26, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.26, 0.14), vec2<f32>(0.24, 0.46)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.24, 0.46), vec2<f32>(0.64, 0.46)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.64, 0.46), vec2<f32>(0.78, 0.64)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.78, 0.64), vec2<f32>(0.64, 0.86)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.64, 0.86), vec2<f32>(0.24, 0.84)));\n"
    "  } else if (d == 6u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.72, 0.16), vec2<f32>(0.38, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.38, 0.14), vec2<f32>(0.22, 0.44)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.22, 0.44), vec2<f32>(0.24, 0.78)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.24, 0.78), vec2<f32>(0.62, 0.86)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.62, 0.86), vec2<f32>(0.78, 0.68)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.78, 0.68), vec2<f32>(0.64, 0.48)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.64, 0.48), vec2<f32>(0.24, 0.48)));\n"
    "  } else if (d == 7u) {\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.22, 0.14), vec2<f32>(0.78, 0.14)));\n"
    "    m = min(m, sdf_seg(p, vec2<f32>(0.78, 0.14), vec2<f32>(0.42, 0.86)));\n"
    "  } else if (d == 8u) {\n"
    "    m = min(m, abs(length((p - vec2<f32>(0.50, 0.31)) * vec2<f32>(1.15, 1.40)) - 0.25));\n"
    "    m = min(m, abs(length((p - vec2<f32>(0.50, 0.68)) * vec2<f32>(1.05, 1.35)) - 0.28));\n"
    "  }\n"
    "  return m;\n"
    "}\n"
    "fn sdf_tri_arrow(p: vec2<f32>) -> f32 {\n"
    "  /* Smooth directional chevron centered around origin pointing +Y */\n"
    "  let d_left  = sdf_seg(p, vec2<f32>(0.0, 0.044), vec2<f32>(-0.028, -0.030));\n"
    "  let d_right = sdf_seg(p, vec2<f32>(0.0, 0.044), vec2<f32>( 0.028, -0.030));\n"
    "  let d_notch_l = sdf_seg(p, vec2<f32>(-0.028, -0.030), vec2<f32>(0.0, -0.012));\n"
    "  let d_notch_r = sdf_seg(p, vec2<f32>( 0.028, -0.030), vec2<f32>(0.0, -0.012));\n"
    "  let edge = min(min(d_left, d_right), min(d_notch_l, d_notch_r));\n"
    "  let inside = p.y < 0.044 && abs(p.x) < (0.044 - p.y) * 0.38 && p.y > (-0.012 - abs(p.x) * 0.64);\n"
    "  return select(edge, -edge, inside);\n"
    "}\n"
    "@vertex fn vs_hud(@builtin(vertex_index) vi: u32) -> HOut {\n"
    "  var corners = array<vec2<f32>, 6>(\n"
    "    vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 1.0), vec2<f32>(1.0, 0.0),\n"
    "    vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 0.0)\n"
    "  );\n"
    "  let c = corners[vi];\n"
    "  let nx = mix(hp.rect_ndc.x, hp.rect_ndc.z, c.x);\n"
    "  let ny = mix(hp.rect_ndc.y, hp.rect_ndc.w, 1.0 - c.y);\n"
    "  var o: HOut;\n"
    "  o.pos = vec4<f32>(nx, ny, 0.0, 1.0);\n"
    "  o.uv = c;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_hud(f: HOut) -> @location(0) vec4<f32> {\n"
    "  if (hp.style.z > 2.5) {\n"
    "    let ov = textureSample(t_icon, s_clamp, f.uv);\n"
    "    if (ov.a <= 0.004) { discard; }\n"
    "    return vec4<f32>(ov.rgb, ov.a * hp.tint.a);\n"
    "  }\n"
    "  let p = (f.uv - vec2<f32>(0.5, 0.5)) * 2.0;\n"
    "  let is_minimap = hp.style.z > 1.5;\n"
    "  if (is_minimap) {\n"
    "    let qm = max(abs(p) - vec2<f32>(0.88, 0.88), vec2<f32>(0.0, 0.0));\n"
    "    let sdfm = length(qm) - 0.10;\n"
    "    if (sdfm > 0.015) { discard; }\n"
    "    let aa = 1.0 - smoothstep(-0.015, 0.015, sdfm);\n"
    "    let rim = smoothstep(-0.065, -0.012, sdfm) * aa;\n"
    "    var col = vec3<f32>(0.025, 0.062, 0.095);\n"
    "    var alpha = 0.84 * aa;\n"
    "    let muv = (f.uv - vec2<f32>(0.045, 0.045)) / 0.91;\n"
    "    let in_map = muv.x >= 0.0 && muv.x <= 1.0 && muv.y >= 0.0 && muv.y <= 1.0;\n"
    "    let mtex = textureSample(t_icon, s_clamp, clamp(muv, vec2<f32>(0.0), vec2<f32>(1.0)));\n"
    "    if (in_map) {\n"
    "      let vig = 1.0 - 0.16 * dot(muv - vec2<f32>(0.5, 0.5), muv - vec2<f32>(0.5, 0.5));\n"
    "      col = mtex.rgb * vig;\n"
    "      alpha = hp.tint.a * aa;\n"
    "      let gx = abs(fract(muv.x * 10.0) - 0.5);\n"
    "      let gy = abs(fract(muv.y * 10.0) - 0.5);\n"
    "      let grid = select(0.0, 0.14, gx > 0.486 || gy > 0.486);\n"
    "      col = mix(col, vec3<f32>(0.42, 0.78, 0.90), grid);\n"
    "\n"
    "      /* Green Obelisk anti-aliased diamond pin */\n"
    "      let dob = muv - vec2<f32>(hp.pins0.w, hp.pins1.x);\n"
    "      let ob_d = abs(dob.x) + abs(dob.y);\n"
    "      if (ob_d < 0.052) {\n"
    "        let ob_a = 1.0 - smoothstep(0.040, 0.048, ob_d);\n"
    "        let ob_in = 1.0 - smoothstep(0.027, 0.034, ob_d);\n"
    "        let ob_c = mix(vec3<f32>(0.02, 0.14, 0.09), vec3<f32>(0.18, 1.00, 0.56), ob_in);\n"
    "        col = mix(col, ob_c, ob_a);\n"
    "        alpha = max(alpha, ob_a * 0.98 * aa);\n"
    "      }\n"
    "\n"
    "      /* Supply Drop anti-aliased gold beacon ring pin */\n"
    "      let ddr = muv - vec2<f32>(hp.pins1.y, hp.pins1.z);\n"
    "      let dr_l = length(ddr);\n"
    "      if (dr_l < 0.044) {\n"
    "        let dr_a = 1.0 - smoothstep(0.034, 0.041, dr_l);\n"
    "        let ring_m = smoothstep(0.017, 0.022, dr_l) * (1.0 - smoothstep(0.029, 0.035, dr_l));\n"
    "        let core_m = 1.0 - smoothstep(0.010, 0.015, dr_l);\n"
    "        let dr_c = mix(vec3<f32>(0.16, 0.10, 0.02), vec3<f32>(1.00, 0.86, 0.28), max(ring_m, core_m));\n"
    "        col = mix(col, dr_c, dr_a);\n"
    "        alpha = max(alpha, dr_a * 0.98 * aa);\n"
    "      }\n"
    "\n"
    "      /* Live anti-aliased SDF player directional chevron */\n"
    "      let dp = muv - vec2<f32>(hp.pins0.x, hp.pins0.y);\n"
    "      let cy = cos(hp.pins0.z);\n"
    "      let sy = sin(hp.pins0.z);\n"
    "      let lx =  dp.x * cy + dp.y * sy;\n"
    "      let ly = -dp.x * sy + dp.y * cy;\n"
    "      let ad = sdf_tri_arrow(vec2<f32>(lx, ly));\n"
    "      if (ad < 0.012) {\n"
    "        let a_out = 1.0 - smoothstep(0.005, 0.011, ad);\n"
    "        let a_in  = 1.0 - smoothstep(-0.003, 0.002, ad);\n"
    "        let ac = mix(vec3<f32>(0.02, 0.08, 0.15), vec3<f32>(0.90, 0.99, 1.00), a_in);\n"
    "        col = mix(col, ac, a_out);\n"
    "        alpha = max(alpha, a_out * 0.99 * aa);\n"
    "      }\n"
    "    }\n"
    "    let inner_rim = smoothstep(-0.088, -0.068, sdfm) * (1.0 - smoothstep(-0.056, -0.044, sdfm)) * aa;\n"
    "    col = mix(col, vec3<f32>(0.48, 0.88, 0.99), rim * 0.88 + inner_rim * 0.32);\n"
    "    alpha = max(alpha, rim * 0.95);\n"
    "    return vec4<f32>(col, alpha);\n"
    "  }\n"
    "  let is_hotbar = hp.style.z > 0.5;\n"
    "  let box_ext = select(vec2<f32>(0.72, 0.72), vec2<f32>(0.83, 0.83), is_hotbar);\n"
    "  let box_rad = select(0.24, 0.14, is_hotbar);\n"
    "  let q = max(abs(p) - box_ext, vec2<f32>(0.0, 0.0));\n"
    "  let sdf = length(q) - box_rad;\n"
    "  if (sdf > 0.02) { discard; }\n"
    "  let edge_aa = 1.0 - smoothstep(-0.02, 0.02, sdf);\n"
    "\n"
    "  if (is_hotbar) {\n"
    "    let is_active = hp.style.y > 0.5;\n"
    "    let rim_w = select(-0.075, -0.105, is_active);\n"
    "    let rim = smoothstep(rim_w, -0.015, sdf) * edge_aa;\n"
    "    var col = select(vec3<f32>(0.018, 0.056, 0.092), vec3<f32>(0.045, 0.165, 0.235), is_active);\n"
    "    var alpha = select(0.62, 0.78, is_active) * edge_aa;\n"
    "    let inner_glow = (1.0 - smoothstep(0.0, 0.38, f.uv.y)) * select(0.11, 0.30, is_active);\n"
    "    col = col + vec3<f32>(0.22, 0.66, 0.80) * inner_glow;\n"
    "    let rim_col = select(vec3<f32>(0.40, 0.82, 0.94), vec3<f32>(0.72, 0.98, 1.00), is_active);\n"
    "    col = mix(col, rim_col, rim * select(0.62, 0.96, is_active));\n"
    "    alpha = max(alpha, rim * select(0.74, 0.98, is_active));\n"
    "    if (is_active && f.uv.y > 0.90 && f.uv.x > 0.10 && f.uv.x < 0.90) {\n"
    "      col = mix(col, vec3<f32>(0.72, 0.98, 1.0), 0.84);\n"
    "      alpha = max(alpha, 0.96 * edge_aa);\n"
    "    }\n"
    "\n"
    "    let inner_uv = (f.uv - vec2<f32>(0.10, 0.10)) / 0.80;\n"
    "    let in_box = inner_uv.x >= 0.0 && inner_uv.x <= 1.0 && inner_uv.y >= 0.0 && inner_uv.y <= 1.0;\n"
    "    let ic = textureSample(t_icon, s_clamp, clamp(inner_uv, vec2<f32>(0.0), vec2<f32>(1.0)));\n"
    "    if (in_box && ic.a > 0.025) {\n"
    "      let boost = select(1.04, 1.18, is_active);\n"
    "      let ic_a = clamp(pow(ic.a, 0.82) * hp.tint.a, 0.0, 1.0);\n"
    "      col = mix(col, clamp(ic.rgb * boost, vec3<f32>(0.0), vec3<f32>(1.0)), ic_a);\n"
    "      alpha = max(alpha, ic_a * edge_aa);\n"
    "    }\n"
    "\n"
    "    /* Crisp anti-aliased SDF vector slot digit (1..8) with subtle dark backing */\n"
    "    let duv = (f.uv - vec2<f32>(0.07, 0.06)) / vec2<f32>(0.21, 0.27);\n"
    "    if (duv.x >= -0.15 && duv.x <= 1.15 && duv.y >= -0.15 && duv.y <= 1.15) {\n"
    "      let dnum = u32(hp.style.w + 0.5);\n"
    "      let dd = sdf_hotbar_digit(duv, dnum);\n"
    "      let dd_sh = sdf_hotbar_digit(duv - vec2<f32>(0.07, 0.07), dnum);\n"
    "      let sh_a = (1.0 - smoothstep(0.08, 0.22, dd_sh)) * 0.72;\n"
    "      col = mix(col, vec3<f32>(0.01, 0.03, 0.05), sh_a);\n"
    "      let fg_a = 1.0 - smoothstep(0.07, 0.145, dd);\n"
    "      let dcol = select(vec3<f32>(0.82, 0.96, 1.00), vec3<f32>(1.0, 1.0, 1.0), is_active);\n"
    "      col = mix(col, dcol, fg_a * 0.96);\n"
    "      alpha = max(alpha, max(sh_a, fg_a * 0.98) * edge_aa);\n"
    "    }\n"
    "    return vec4<f32>(col, alpha);\n"
    "  }\n"
    "\n"
    "  /* Bottom-right ARK survival status gauge badge: crisp translucent upper silhouette + luminous cyan filled lower gauge */\n"
    "  let fill = clamp(hp.style.x, 0.0, 1.0);\n"
    "  let rim = smoothstep(-0.085, -0.02, sdf) * edge_aa;\n"
    "  var col = vec3<f32>(0.016, 0.050, 0.084);\n"
    "  var alpha = 0.62 * edge_aa;\n"
    "  let bg_y = 1.0 - f.uv.y;\n"
    "  let bg_fill = 1.0 - smoothstep(fill - 0.03, fill + 0.03, bg_y);\n"
    "  col = col + hp.tint.rgb * (bg_fill * 0.15);\n"
    "  let meniscus = exp(-abs(bg_y - fill) * 34.0) * select(0.45, 0.0, fill > 0.97 || fill < 0.03);\n"
    "  col = col + hp.tint.rgb * meniscus * 0.42;\n"
    "  col = mix(col, mix(vec3<f32>(0.36, 0.78, 0.92), hp.tint.rgb, 0.45), rim * 0.78);\n"
    "  alpha = max(alpha, rim * 0.84);\n"
    "\n"
    "  let inner_uv = (f.uv - vec2<f32>(0.13, 0.13)) / 0.74;\n"
    "  let in_box = inner_uv.x >= 0.0 && inner_uv.x <= 1.0 && inner_uv.y >= 0.0 && inner_uv.y <= 1.0;\n"
    "  let ic = textureSample(t_icon, s_clamp, clamp(inner_uv, vec2<f32>(0.0), vec2<f32>(1.0)));\n"
    "  if (in_box && ic.a > 0.03) {\n"
    "    let y_from_bot = 1.0 - inner_uv.y;\n"
    "    let is_filled = 1.0 - smoothstep(fill - 0.025, fill + 0.025, y_from_bot);\n"
    "    let filled_rgb = clamp(ic.rgb * hp.tint.rgb * 1.12, vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "    let empty_rgb = ic.rgb * vec3<f32>(0.30, 0.54, 0.66);\n"
    "    let ic_rgb = mix(empty_rgb, filled_rgb, is_filled);\n"
    "    let ic_a = ic.a * mix(0.56, 0.98, is_filled) * hp.tint.a;\n"
    "    col = mix(col, ic_rgb, ic_a);\n"
    "    alpha = max(alpha, ic_a * edge_aa);\n"
    "  }\n"
    "  return vec4<f32>(col, alpha);\n"
    "}\n";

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
    float rect_ndc[4]; /* x0, y0, x1, y1 */
    float style[4];    /* fill, is_weight_or_active, mode(0=stat,1=hotbar,2=minimap), slot_num */
    float tint[4];     /* r, g, b, a */
    float pins0[4];    /* player_u, player_v, player_yaw, obelisk_u */
    float pins1[4];    /* obelisk_v, drop_u, drop_v, pad */
} HudUniformData;

typedef struct {
    WGPUTexture tex;
    WGPUTextureView view;
    WGPUBuffer uni_buf;
    WGPUBindGroup bg;
    uint8_t active;
} HudIconSlot;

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
    WGPUShaderModule hud_shader;
    WGPUBindGroupLayout shadow_frame_bgl;
    WGPUBindGroupLayout frame_bgl;
    WGPUBindGroupLayout mat_bgl;
    WGPUBindGroupLayout land_bgl;
    WGPUBindGroupLayout hud_bgl;
    WGPUPipelineLayout shadow_pipe_layout;
    WGPUPipelineLayout sky_pipe_layout;
    WGPUPipelineLayout world_pipe_layout;
    WGPUPipelineLayout land_pipe_layout;
    WGPUPipelineLayout ocean_pipe_layout;
    WGPUPipelineLayout hud_pipe_layout;
    WGPURenderPipeline shadow_pipeline;
    WGPURenderPipeline sky_pipeline;
    WGPURenderPipeline world_pipeline;
    WGPURenderPipeline land_pipeline;
    WGPURenderPipeline ocean_pipeline;
    WGPURenderPipeline beam_pipeline;
    WGPURenderPipeline hud_pipeline;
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
    /* 2D real cooked ARK HUD icon, bottom hotbar, & TheIsland minimap resources */
    HudIconSlot hud_icons[HUD_ICON_SLOTS];
    float hud_values[HUD_ICON_SLOTS];
    uint32_t hud_enabled;
    HudIconSlot hotbar_icons[HOTBAR_SLOTS];
    uint32_t hotbar_active_slot;
    uint32_t hotbar_enabled;
    HudIconSlot minimap_slot;
    uint32_t minimap_enabled;
    float minimap_pins[7]; /* player_u, player_v, player_yaw, obelisk_u, obelisk_v, drop_u, drop_v */
    HudIconSlot inv_overlay_slot;
    uint32_t inv_overlay_enabled;
    HudIconSlot boss_bar_slot;
    uint32_t boss_bar_enabled;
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

static int32_t rebuild_hud_icon_bg(HudIconSlot *hs) {
    if (!g_host.device || !g_host.hud_bgl || !hs) return -1;
    if (!hs->uni_buf) {
        WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
        bd.size = sizeof(HudUniformData);
        bd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        hs->uni_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
        if (!hs->uni_buf) return -2;
    }
    if (hs->bg) {
        g_api.wgpuBindGroupRelease(hs->bg);
        hs->bg = NULL;
    }
    WGPUBindGroupEntry e[3] = {
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
        WGPU_BIND_GROUP_ENTRY_INIT,
    };
    e[0].binding = 0;
    e[0].textureView = hs->view ? hs->view : g_host.default_white_view;
    e[1].binding = 1;
    e[1].sampler = g_host.clamp_sampler;
    e[2].binding = 2;
    e[2].buffer = hs->uni_buf;
    e[2].offset = 0;
    e[2].size = sizeof(HudUniformData);

    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.hud_bgl;
    bgd.entryCount = 3;
    bgd.entries = e;
    hs->bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    return hs->bg ? 0 : -3;
}

static int32_t rebuild_hud_slot_bg(uint32_t idx) {
    if (idx >= HUD_ICON_SLOTS) return -1;
    return rebuild_hud_icon_bg(&g_host.hud_icons[idx]);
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
    for (uint32_t i = 0; i < HUD_ICON_SLOTS; i++) {
        if (g_host.hud_icons[i].bg) g_api.wgpuBindGroupRelease(g_host.hud_icons[i].bg);
        if (g_host.hud_icons[i].uni_buf) g_api.wgpuBufferRelease(g_host.hud_icons[i].uni_buf);
        if (g_host.hud_icons[i].view) g_api.wgpuTextureViewRelease(g_host.hud_icons[i].view);
        if (g_host.hud_icons[i].tex) g_api.wgpuTextureRelease(g_host.hud_icons[i].tex);
    }
    for (uint32_t i = 0; i < HOTBAR_SLOTS; i++) {
        if (g_host.hotbar_icons[i].bg) g_api.wgpuBindGroupRelease(g_host.hotbar_icons[i].bg);
        if (g_host.hotbar_icons[i].uni_buf) g_api.wgpuBufferRelease(g_host.hotbar_icons[i].uni_buf);
        if (g_host.hotbar_icons[i].view) g_api.wgpuTextureViewRelease(g_host.hotbar_icons[i].view);
        if (g_host.hotbar_icons[i].tex) g_api.wgpuTextureRelease(g_host.hotbar_icons[i].tex);
    }
    if (g_host.minimap_slot.bg) g_api.wgpuBindGroupRelease(g_host.minimap_slot.bg);
    if (g_host.minimap_slot.uni_buf) g_api.wgpuBufferRelease(g_host.minimap_slot.uni_buf);
    if (g_host.minimap_slot.view) g_api.wgpuTextureViewRelease(g_host.minimap_slot.view);
    if (g_host.minimap_slot.tex) g_api.wgpuTextureRelease(g_host.minimap_slot.tex);
    if (g_host.inv_overlay_slot.bg) g_api.wgpuBindGroupRelease(g_host.inv_overlay_slot.bg);
    if (g_host.inv_overlay_slot.uni_buf) g_api.wgpuBufferRelease(g_host.inv_overlay_slot.uni_buf);
    if (g_host.inv_overlay_slot.view) g_api.wgpuTextureViewRelease(g_host.inv_overlay_slot.view);
    if (g_host.inv_overlay_slot.tex) g_api.wgpuTextureRelease(g_host.inv_overlay_slot.tex);
    if (g_host.boss_bar_slot.bg) g_api.wgpuBindGroupRelease(g_host.boss_bar_slot.bg);
    if (g_host.boss_bar_slot.uni_buf) g_api.wgpuBufferRelease(g_host.boss_bar_slot.uni_buf);
    if (g_host.boss_bar_slot.view) g_api.wgpuTextureViewRelease(g_host.boss_bar_slot.view);
    if (g_host.boss_bar_slot.tex) g_api.wgpuTextureRelease(g_host.boss_bar_slot.tex);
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
    if (g_host.frame_bg) g_api.wgpuBindGroupRelease(g_host.frame_bg);
    if (g_host.identity_inst_buf) g_api.wgpuBufferRelease(g_host.identity_inst_buf);
    if (g_host.uniform_buf) g_api.wgpuBufferRelease(g_host.uniform_buf);
    if (g_host.hud_pipeline) g_api.wgpuRenderPipelineRelease(g_host.hud_pipeline);
    if (g_host.beam_pipeline) g_api.wgpuRenderPipelineRelease(g_host.beam_pipeline);
    if (g_host.ocean_pipeline) g_api.wgpuRenderPipelineRelease(g_host.ocean_pipeline);
    if (g_host.land_pipeline) g_api.wgpuRenderPipelineRelease(g_host.land_pipeline);
    if (g_host.world_pipeline) g_api.wgpuRenderPipelineRelease(g_host.world_pipeline);
    if (g_host.sky_pipeline) g_api.wgpuRenderPipelineRelease(g_host.sky_pipeline);
    if (g_host.shadow_pipeline) g_api.wgpuRenderPipelineRelease(g_host.shadow_pipeline);
    if (g_host.hud_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.hud_pipe_layout);
    if (g_host.ocean_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.ocean_pipe_layout);
    if (g_host.land_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.land_pipe_layout);
    if (g_host.world_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.world_pipe_layout);
    if (g_host.sky_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.sky_pipe_layout);
    if (g_host.shadow_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.shadow_pipe_layout);
    if (g_host.hud_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.hud_bgl);
    if (g_host.land_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.land_bgl);
    if (g_host.mat_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.mat_bgl);
    if (g_host.frame_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.frame_bgl);
    if (g_host.shadow_frame_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.shadow_frame_bgl);
    if (g_host.hud_shader) g_api.wgpuShaderModuleRelease(g_host.hud_shader);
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

    WGPUShaderSourceWGSL hwgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    hwgsl.code = sv(ARK_HUD_WGSL);
    WGPUShaderModuleDescriptor hsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    hsmd.nextInChain = &hwgsl.chain;
    g_host.hud_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &hsmd);
    if (!g_host.hud_shader) return -53;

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

    /* 2D HUD icon @group(0): icon tex + clamp sampler + HudParams uniform */
    WGPUBindGroupLayoutEntry hud_entries[3] = {
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
        WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT,
    };
    hud_entries[0].binding = 0;
    hud_entries[0].visibility = WGPUShaderStage_Fragment;
    hud_entries[0].texture.sampleType = WGPUTextureSampleType_Float;
    hud_entries[0].texture.viewDimension = WGPUTextureViewDimension_2D;
    hud_entries[1].binding = 1;
    hud_entries[1].visibility = WGPUShaderStage_Fragment;
    hud_entries[1].sampler.type = WGPUSamplerBindingType_Filtering;
    hud_entries[2].binding = 2;
    hud_entries[2].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    hud_entries[2].buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor hud_bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    hud_bgld.entryCount = 3;
    hud_bgld.entries = hud_entries;
    g_host.hud_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &hud_bgld);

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

    WGPUPipelineLayoutDescriptor hud_pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    hud_pld.bindGroupLayoutCount = 1;
    hud_pld.bindGroupLayouts = &g_host.hud_bgl;
    g_host.hud_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &hud_pld);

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

    /* 5. Alpha-blended 2D HUD pipeline (always passes depth, no depth write) */
    WGPUFragmentState hud_frag = WGPU_FRAGMENT_STATE_INIT;
    hud_frag.module = g_host.hud_shader;
    hud_frag.entryPoint = sv("fs_hud");
    hud_frag.targetCount = 1;
    hud_frag.targets = &ct_alpha;

    WGPURenderPipelineDescriptor hud_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    hud_rpd.layout = g_host.hud_pipe_layout;
    hud_rpd.vertex.module = g_host.hud_shader;
    hud_rpd.vertex.entryPoint = sv("vs_hud");
    hud_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    hud_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    hud_rpd.primitive.cullMode = WGPUCullMode_None;
    hud_rpd.depthStencil = &sky_depth;
    hud_rpd.multisample.count = 1;
    hud_rpd.multisample.mask = 0xFFFFFFFFu;
    hud_rpd.fragment = &hud_frag;
    g_host.hud_pipeline = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &hud_rpd);
    if (!g_host.hud_pipeline) return -63;

    WGPUBufferDescriptor ubd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ubd.size = FRAME_UNIFORM_BUF_SIZE;
    ubd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.uniform_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);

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

    /* Default HUD status levels (disabled until ark_wgpu_set_hud_values enables it) */
    g_host.hud_values[0] = 0.92f;
    g_host.hud_values[1] = 0.80f;
    g_host.hud_values[2] = 0.85f;
    g_host.hud_values[3] = 0.88f;
    g_host.hud_values[4] = 0.36f;
    g_host.hud_values[5] = 0.96f;
    g_host.hud_enabled = 0u;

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

int32_t ark_wgpu_set_hud_icon(uint32_t idx, uint32_t width, uint32_t height, const uint8_t *rgba, size_t len) {
    if (!g_host.device || idx >= HUD_ICON_SLOTS) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    HudIconSlot *hs = &g_host.hud_icons[idx];
    if (hs->view) g_api.wgpuTextureViewRelease(hs->view);
    if (hs->tex) g_api.wgpuTextureRelease(hs->tex);
    hs->tex = tex;
    hs->view = view;
    hs->active = 1u;
    return rebuild_hud_slot_bg(idx);
}

int32_t ark_wgpu_set_hud_values(float health, float stamina, float food, float water, float weight, uint32_t enabled) {
    g_host.hud_values[0] = health;
    g_host.hud_values[1] = stamina;
    g_host.hud_values[2] = food;
    g_host.hud_values[3] = water;
    g_host.hud_values[4] = weight;
    g_host.hud_enabled = enabled ? 1u : 0u;
    return 0;
}

int32_t ark_wgpu_set_hud_oxygen(float oxygen) {
    g_host.hud_values[5] = oxygen;
    return 0;
}

int32_t ark_wgpu_set_hotbar_icon(uint32_t idx, uint32_t width, uint32_t height, const uint8_t *rgba, size_t len) {
    if (!g_host.device || idx >= HOTBAR_SLOTS) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    HudIconSlot *hs = &g_host.hotbar_icons[idx];
    if (hs->view) g_api.wgpuTextureViewRelease(hs->view);
    if (hs->tex) g_api.wgpuTextureRelease(hs->tex);
    hs->tex = tex;
    hs->view = view;
    hs->active = 1u;
    return rebuild_hud_icon_bg(hs);
}

int32_t ark_wgpu_set_hotbar_state(uint32_t active_slot, uint32_t enabled) {
    g_host.hotbar_active_slot = active_slot;
    g_host.hotbar_enabled = enabled ? 1u : 0u;
    return 0;
}

int32_t ark_wgpu_set_minimap_texture(uint32_t width, uint32_t height, const uint8_t *rgba, size_t len) {
    if (!g_host.device) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    HudIconSlot *ms = &g_host.minimap_slot;
    if (ms->view) g_api.wgpuTextureViewRelease(ms->view);
    if (ms->tex) g_api.wgpuTextureRelease(ms->tex);
    ms->tex = tex;
    ms->view = view;
    ms->active = 1u;
    return rebuild_hud_icon_bg(ms);
}

int32_t ark_wgpu_set_minimap_state(
    uint32_t enabled,
    float player_u, float player_v, float player_yaw,
    float obelisk_u, float obelisk_v,
    float drop_u, float drop_v
) {
    g_host.minimap_enabled = enabled ? 1u : 0u;
    g_host.minimap_pins[0] = player_u;
    g_host.minimap_pins[1] = player_v;
    g_host.minimap_pins[2] = player_yaw;
    g_host.minimap_pins[3] = obelisk_u;
    g_host.minimap_pins[4] = obelisk_v;
    g_host.minimap_pins[5] = drop_u;
    g_host.minimap_pins[6] = drop_v;
    return 0;
}

int32_t ark_wgpu_set_inventory_overlay(uint32_t width, uint32_t height, const uint8_t *rgba, size_t len) {
    if (!g_host.device) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    HudIconSlot *is = &g_host.inv_overlay_slot;
    if (is->view) g_api.wgpuTextureViewRelease(is->view);
    if (is->tex) g_api.wgpuTextureRelease(is->tex);
    is->tex = tex;
    is->view = view;
    is->active = 1u;
    return rebuild_hud_icon_bg(is);
}

int32_t ark_wgpu_set_inventory_enabled(uint32_t enabled) {
    g_host.inv_overlay_enabled = enabled ? 1u : 0u;
    return 0;
}

int32_t ark_wgpu_set_boss_bar_overlay(uint32_t width, uint32_t height, const uint8_t *rgba, size_t len) {
    if (!g_host.device) return -1;
    WGPUTexture tex = NULL;
    WGPUTextureView view = NULL;
    int32_t rc = create_gpu_texture_2d(ARK_TEX_RGBA8, width, height, rgba, len, &tex, &view);
    if (rc != 0) return rc;
    HudIconSlot *bs = &g_host.boss_bar_slot;
    if (bs->view) g_api.wgpuTextureViewRelease(bs->view);
    if (bs->tex) g_api.wgpuTextureRelease(bs->tex);
    bs->tex = tex;
    bs->view = view;
    bs->active = 1u;
    return rebuild_hud_icon_bg(bs);
}

int32_t ark_wgpu_set_boss_bar_enabled(uint32_t enabled) {
    g_host.boss_bar_enabled = enabled ? 1u : 0u;
    return 0;
}

static void update_hud_uniforms(void) {
    if (!g_host.device || g_host.width == 0 || g_host.height == 0) return;
    float w = (float)g_host.width;
    float h = (float)g_host.height;

    if (g_host.hud_enabled) {
        float icon_px = h * 0.042f;
        if (icon_px < 34.0f) icon_px = 34.0f;
        if (icon_px > 54.0f) icon_px = 54.0f;
        float gap_px = icon_px * 0.20f;
        float margin_x = 24.0f;
        float margin_y = 24.0f;

        /* Display order top-to-bottom: Health(0), Stamina(1), Oxygen(5), Food(2), Water(3), Weight(4) */
        const uint32_t display_order[HUD_ICON_SLOTS] = { 0u, 1u, 5u, 2u, 3u, 4u };
        uint32_t active_order[HUD_ICON_SLOTS];
        uint32_t active_n = 0u;
        for (uint32_t k = 0; k < HUD_ICON_SLOTS; k++) {
            uint32_t idx = display_order[k];
            if (g_host.hud_icons[idx].active && g_host.hud_icons[idx].uni_buf) {
                active_order[active_n++] = idx;
            }
        }

        for (uint32_t pos = 0; pos < active_n; pos++) {
            uint32_t i = active_order[pos];
            HudIconSlot *hs = &g_host.hud_icons[i];
            float row_from_bot = (float)(active_n - 1u - pos);
            float px1 = w - margin_x;
            float px0 = px1 - icon_px;
            float py_bot = h - margin_y - row_from_bot * (icon_px + gap_px);
            float py_top = py_bot - icon_px;

            HudUniformData hu;
            memset(&hu, 0, sizeof(hu));
            hu.rect_ndc[0] = (px0 / w) * 2.0f - 1.0f;
            hu.rect_ndc[1] = 1.0f - (py_bot / h) * 2.0f;
            hu.rect_ndc[2] = (px1 / w) * 2.0f - 1.0f;
            hu.rect_ndc[3] = 1.0f - (py_top / h) * 2.0f;
            float val = g_host.hud_values[i];
            if (val < 0.0f) val = 0.0f;
            if (val > 1.0f) val = 1.0f;
            hu.style[0] = val;
            hu.style[1] = (i == 4u) ? 1.0f : 0.0f;
            hu.style[2] = 0.0f; /* status icon mode */
            /* Authentic ARK icy-cyan fill tint (or warm coral warning when low / heavy) */
            if (i == 4u && val > 0.80f) {
                hu.tint[0] = 0.98f; hu.tint[1] = 0.72f; hu.tint[2] = 0.26f; hu.tint[3] = 1.0f;
            } else if (i != 4u && val < 0.25f) {
                hu.tint[0] = 0.98f; hu.tint[1] = 0.36f; hu.tint[2] = 0.26f; hu.tint[3] = 1.0f;
            } else if (i == 5u) {
                hu.tint[0] = 0.46f; hu.tint[1] = 0.92f; hu.tint[2] = 1.00f; hu.tint[3] = 1.0f;
            } else {
                hu.tint[0] = 0.68f; hu.tint[1] = 0.94f; hu.tint[2] = 1.00f; hu.tint[3] = 1.0f;
            }
            g_api.wgpuQueueWriteBuffer(g_host.queue, hs->uni_buf, 0, &hu, sizeof(HudUniformData));
        }
    }

    if (g_host.hotbar_enabled) {
        float slot_px = h * 0.056f;
        if (slot_px < 44.0f) slot_px = 44.0f;
        if (slot_px > 66.0f) slot_px = 66.0f;
        float gap_px = 7.0f;
        float margin_y = 20.0f;
        float total_w = (float)HOTBAR_SLOTS * slot_px + (float)(HOTBAR_SLOTS - 1u) * gap_px;
        float start_x = (w - total_w) * 0.5f;
        float py_bot = h - margin_y;
        float py_top = py_bot - slot_px;

        for (uint32_t i = 0; i < HOTBAR_SLOTS; i++) {
            HudIconSlot *hs = &g_host.hotbar_icons[i];
            if (!hs->active || !hs->uni_buf) continue;
            float px0 = start_x + (float)i * (slot_px + gap_px);
            float px1 = px0 + slot_px;
            HudUniformData hu;
            memset(&hu, 0, sizeof(hu));
            hu.rect_ndc[0] = (px0 / w) * 2.0f - 1.0f;
            hu.rect_ndc[1] = 1.0f - (py_bot / h) * 2.0f;
            hu.rect_ndc[2] = (px1 / w) * 2.0f - 1.0f;
            hu.rect_ndc[3] = 1.0f - (py_top / h) * 2.0f;
            hu.style[0] = 1.0f;
            hu.style[1] = (i == g_host.hotbar_active_slot) ? 1.0f : 0.0f;
            hu.style[2] = 1.0f; /* hotbar slot mode */
            hu.style[3] = (float)(i + 1u);
            hu.tint[0] = 1.0f; hu.tint[1] = 1.0f; hu.tint[2] = 1.0f; hu.tint[3] = 0.96f;
            g_api.wgpuQueueWriteBuffer(g_host.queue, hs->uni_buf, 0, &hu, sizeof(HudUniformData));
        }
    }

    if (g_host.minimap_enabled && g_host.minimap_slot.active && g_host.minimap_slot.uni_buf) {
        float map_px = h * 0.215f;
        if (map_px < 160.0f) map_px = 160.0f;
        if (map_px > 260.0f) map_px = 260.0f;
        float margin = 22.0f;
        float px0 = margin;
        float px1 = margin + map_px;
        float py_top = margin;
        float py_bot = margin + map_px;
        HudUniformData hu;
        memset(&hu, 0, sizeof(hu));
        hu.rect_ndc[0] = (px0 / w) * 2.0f - 1.0f;
        hu.rect_ndc[1] = 1.0f - (py_bot / h) * 2.0f;
        hu.rect_ndc[2] = (px1 / w) * 2.0f - 1.0f;
        hu.rect_ndc[3] = 1.0f - (py_top / h) * 2.0f;
        hu.style[0] = 1.0f;
        hu.style[1] = 0.0f;
        hu.style[2] = 2.0f; /* minimap mode */
        hu.style[3] = 0.0f;
        hu.tint[0] = 1.0f; hu.tint[1] = 1.0f; hu.tint[2] = 1.0f; hu.tint[3] = 0.86f;
        hu.pins0[0] = g_host.minimap_pins[0];
        hu.pins0[1] = g_host.minimap_pins[1];
        hu.pins0[2] = g_host.minimap_pins[2];
        hu.pins0[3] = g_host.minimap_pins[3];
        hu.pins1[0] = g_host.minimap_pins[4];
        hu.pins1[1] = g_host.minimap_pins[5];
        hu.pins1[2] = g_host.minimap_pins[6];
        hu.pins1[3] = 0.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.minimap_slot.uni_buf, 0, &hu, sizeof(HudUniformData));
    }

    if (g_host.inv_overlay_enabled && g_host.inv_overlay_slot.active && g_host.inv_overlay_slot.uni_buf) {
        HudUniformData hu;
        memset(&hu, 0, sizeof(hu));
        /* Centered 88% x 80% translucent ARK Survivor Inventory & Crafting UI overlay (leaves live 3D Island & hotbar visible!) */
        hu.rect_ndc[0] = -0.88f;
        hu.rect_ndc[1] = -0.74f;
        hu.rect_ndc[2] =  0.88f;
        hu.rect_ndc[3] =  0.86f;
        hu.style[0] = 1.0f;
        hu.style[1] = 0.0f;
        hu.style[2] = 3.0f; /* inventory RGBA8 overlay mode */
        hu.style[3] = 0.0f;
        hu.tint[0] = 1.0f; hu.tint[1] = 1.0f; hu.tint[2] = 1.0f; hu.tint[3] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.inv_overlay_slot.uni_buf, 0, &hu, sizeof(HudUniformData));
    }

    if (g_host.boss_bar_enabled && g_host.boss_bar_slot.active && g_host.boss_bar_slot.uni_buf) {
        HudUniformData hu;
        memset(&hu, 0, sizeof(hu));
        /* Top-center ARK Boss Health Bar banner (768x96 aspect, crisp and clear of minimap) */
        float bar_w = w * 0.38f;
        if (bar_w < 460.0f) bar_w = 460.0f;
        if (bar_w > 780.0f) bar_w = 780.0f;
        float bar_h = bar_w * (96.0f / 768.0f);
        float px0 = (w - bar_w) * 0.5f;
        float px1 = px0 + bar_w;
        float py_top = 20.0f;
        float py_bot = py_top + bar_h;
        hu.rect_ndc[0] = (px0 / w) * 2.0f - 1.0f;
        hu.rect_ndc[1] = 1.0f - (py_bot / h) * 2.0f;
        hu.rect_ndc[2] = (px1 / w) * 2.0f - 1.0f;
        hu.rect_ndc[3] = 1.0f - (py_top / h) * 2.0f;
        hu.style[0] = 1.0f;
        hu.style[1] = 0.0f;
        hu.style[2] = 3.0f; /* full RGBA8 overlay mode */
        hu.style[3] = 0.0f;
        hu.tint[0] = 1.0f; hu.tint[1] = 1.0f; hu.tint[2] = 1.0f; hu.tint[3] = 1.0f;
        g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.boss_bar_slot.uni_buf, 0, &hu, sizeof(HudUniformData));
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
    update_hud_uniforms();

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

    if (!has_viewmodel && g_host.hud_pipeline && (g_host.hud_enabled || g_host.hotbar_enabled || g_host.minimap_enabled || g_host.inv_overlay_enabled || g_host.boss_bar_enabled)) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.hud_pipeline);
        if (g_host.hud_enabled) {
            for (uint32_t i = 0; i < HUD_ICON_SLOTS; i++) {
                HudIconSlot *hs = &g_host.hud_icons[i];
                if (!hs->active || !hs->bg) continue;
                g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, hs->bg, 0, NULL);
                g_api.wgpuRenderPassEncoderDraw(pass, 6, 1, 0, 0);
                fstats.main_draw_calls++;
            }
        }
        if (g_host.hotbar_enabled) {
            for (uint32_t i = 0; i < HOTBAR_SLOTS; i++) {
                HudIconSlot *hs = &g_host.hotbar_icons[i];
                if (!hs->active || !hs->bg) continue;
                g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, hs->bg, 0, NULL);
                g_api.wgpuRenderPassEncoderDraw(pass, 6, 1, 0, 0);
                fstats.main_draw_calls++;
            }
        }
        if (g_host.minimap_enabled && g_host.minimap_slot.active && g_host.minimap_slot.bg) {
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.minimap_slot.bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(pass, 6, 1, 0, 0);
            fstats.main_draw_calls++;
        }
        if (g_host.boss_bar_enabled && g_host.boss_bar_slot.active && g_host.boss_bar_slot.bg) {
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.boss_bar_slot.bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(pass, 6, 1, 0, 0);
            fstats.main_draw_calls++;
        }
        if (g_host.inv_overlay_enabled && g_host.inv_overlay_slot.active && g_host.inv_overlay_slot.bg) {
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.inv_overlay_slot.bg, 0, NULL);
            g_api.wgpuRenderPassEncoderDraw(pass, 6, 1, 0, 0);
            fstats.main_draw_calls++;
        }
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
            g_api.wgpuRenderPassEncoderSetPipeline(vpass, g_host.beam_pipeline);
            for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
                MeshSlot *ms = &g_host.meshes[i];
                if (!ms->active || ms->slot_kind != SLOT_KIND_VIEWMODEL_GLOW || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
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
        if (g_host.hud_pipeline && (g_host.hud_enabled || g_host.hotbar_enabled || g_host.minimap_enabled || g_host.inv_overlay_enabled || g_host.boss_bar_enabled)) {
            g_api.wgpuRenderPassEncoderSetPipeline(vpass, g_host.hud_pipeline);
            if (g_host.hud_enabled) {
                for (uint32_t i = 0; i < HUD_ICON_SLOTS; i++) {
                    HudIconSlot *hs = &g_host.hud_icons[i];
                    if (!hs->active || !hs->bg) continue;
                    g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 0, hs->bg, 0, NULL);
                    g_api.wgpuRenderPassEncoderDraw(vpass, 6, 1, 0, 0);
                    fstats.main_draw_calls++;
                }
            }
            if (g_host.hotbar_enabled) {
                for (uint32_t i = 0; i < HOTBAR_SLOTS; i++) {
                    HudIconSlot *hs = &g_host.hotbar_icons[i];
                    if (!hs->active || !hs->bg) continue;
                    g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 0, hs->bg, 0, NULL);
                    g_api.wgpuRenderPassEncoderDraw(vpass, 6, 1, 0, 0);
                    fstats.main_draw_calls++;
                }
            }
            if (g_host.minimap_enabled && g_host.minimap_slot.active && g_host.minimap_slot.bg) {
                g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 0, g_host.minimap_slot.bg, 0, NULL);
                g_api.wgpuRenderPassEncoderDraw(vpass, 6, 1, 0, 0);
                fstats.main_draw_calls++;
            }
            if (g_host.boss_bar_enabled && g_host.boss_bar_slot.active && g_host.boss_bar_slot.bg) {
                g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 0, g_host.boss_bar_slot.bg, 0, NULL);
                g_api.wgpuRenderPassEncoderDraw(vpass, 6, 1, 0, 0);
                fstats.main_draw_calls++;
            }
            if (g_host.inv_overlay_enabled && g_host.inv_overlay_slot.active && g_host.inv_overlay_slot.bg) {
                g_api.wgpuRenderPassEncoderSetBindGroup(vpass, 0, g_host.inv_overlay_slot.bg, 0, NULL);
                g_api.wgpuRenderPassEncoderDraw(vpass, 6, 1, 0, 0);
                fstats.main_draw_calls++;
            }
        }
        g_api.wgpuRenderPassEncoderEnd(vpass);
        g_api.wgpuRenderPassEncoderRelease(vpass);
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

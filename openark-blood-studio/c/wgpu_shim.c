/* Thin C11 wgpu-native v29 dynamic-load shim for OpenARK Blood Mod Studio 3D Viewport.
 * Dynamically loads libwgpu_native.so / wgpu_native.dll (no system -dev packages needed),
 * exposing 4 render pipelines in one pass:
 *   1. Atmospheric Southern Islet coastal sky dome (fullscreen triangle, inv_vp ray)
 *   2. Textured PBR skeletal/static meshes with mipmaps, alpha-coverage preservation,
 *      ARK 6-region creature colorization, BC5 tangent-space normal maps, and _l surface maps
 *   3. Depth-buffered PBR-lite 3D opaque geometry (studio pedestal rim, obsidian monolith blades)
 *   4. Depth-tested additive 3D FX (carved Stage 1-5 ground rune, light pillars, halo, ribbons, sparks)
 * Supports headless 1080p BGRA readback, zero-readback GPU throughput benchmarking,
 * and Xlib/Win32 desktop window surface presentation hooks. */
#define WGPU_SKIP_DECLARATIONS
#include <math.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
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

#define MAX_TEX_SLOTS 128
#define MAX_UI_TEXTURES 128
#define MAX_UI_BATCHES 1024
#define SHADOW_MAP_SIZE 2048u
#define STUDIO_UNIFORM_SIZE 336u

#define WGPU_PROCS(X) \
    X(CreateInstance, wgpuCreateInstance) \
    X(InstanceRequestAdapter, wgpuInstanceRequestAdapter) \
    X(InstanceCreateSurface, wgpuInstanceCreateSurface) \
    X(InstanceRelease, wgpuInstanceRelease) \
    X(AdapterGetInfo, wgpuAdapterGetInfo) \
    X(AdapterInfoFreeMembers, wgpuAdapterInfoFreeMembers) \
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
    X(ShaderModuleRelease, wgpuShaderModuleRelease) \
    X(BindGroupLayoutRelease, wgpuBindGroupLayoutRelease) \
    X(PipelineLayoutRelease, wgpuPipelineLayoutRelease) \
    X(BindGroupRelease, wgpuBindGroupRelease) \
    X(RenderPipelineRelease, wgpuRenderPipelineRelease) \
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
#ifndef _WIN32
    char home_buf[512];
    const char *home = getenv("HOME");
    const char *home_path = NULL;
    if (home && home[0]) {
        size_t hl = strlen(home);
        const char *suffix = "/.cache/wgpu-native/lib/libwgpu_native.so";
        if (hl + strlen(suffix) + 1 < sizeof(home_buf)) {
            memcpy(home_buf, home, hl);
            memcpy(home_buf + hl, suffix, strlen(suffix) + 1);
            home_path = home_buf;
        }
    }
#endif
    const char *candidates[] = {
        env_path,
#ifdef _WIN32
        "./wgpu_native.dll",
        "wgpu_native.dll",
#else
        home_path,
        "/srv/t3/.cache/wgpu-native/lib/libwgpu_native.so",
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

static const char *STUDIO_WGSL =
    "struct StudioUniforms {\n"
    "  view_proj: mat4x4<f32>,\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos_time: vec4<f32>,\n"
    "  sun_dir_int: vec4<f32>,\n"
    "  sun_color_exp: vec4<f32>,\n"
    "  point_pos_rad: vec4<f32>,\n"
    "  point_col_int: vec4<f32>,\n"
    "  dodo_shadow: vec4<f32>,\n"
    "  rune_params: vec4<f32>,\n"
    "  sky_zenith: vec4<f32>,\n"
    "  light_vp: mat4x4<f32>,\n"
    "  shadow_params: vec4<f32>,\n"
    "};\n"
    "@group(0) @binding(0) var<uniform> u: StudioUniforms;\n"
    "@group(0) @binding(1) var shadow_map: texture_depth_2d;\n"
    "@group(0) @binding(2) var shadow_samp: sampler_comparison;\n"
    "\n"
    "struct TexMatUniform {\n"
    "  c0: vec4<f32>,\n"
    "  c1: vec4<f32>,\n"
    "  c2: vec4<f32>,\n"
    "  c3: vec4<f32>,\n"
    "  c4: vec4<f32>,\n"
    "  c5: vec4<f32>,\n"
    "  flags: vec4<f32>,\n"
    "  params: vec4<f32>,\n"
    "  tint: vec4<f32>,\n"
    "  emissive: vec4<f32>,\n"
    "};\n"
    "@group(1) @binding(0) var<uniform> tm: TexMatUniform;\n"
    "@group(1) @binding(1) var tex_diff: texture_2d<f32>;\n"
    "@group(1) @binding(2) var tex_mask: texture_2d<f32>;\n"
    "@group(1) @binding(3) var tex_nrm: texture_2d<f32>;\n"
    "@group(1) @binding(4) var tex_surf: texture_2d<f32>;\n"
    "@group(1) @binding(5) var tex_samp: sampler;\n"
    "\n"
    "struct VIn {\n"
    "  @location(0) pos_rough: vec4<f32>,\n"
    "  @location(1) nrm_metal: vec4<f32>,\n"
    "  @location(2) color: vec4<f32>,\n"
    "  @location(3) emissive_tag: vec4<f32>,\n"
    "};\n"
    "struct VOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) world_pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) color: vec4<f32>,\n"
    "  @location(3) emissive_tag: vec4<f32>,\n"
    "  @location(4) rough_metal: vec2<f32>,\n"
    "};\n"
    "struct TexVIn {\n"
    "  @location(0) pos_u: vec4<f32>,\n"
    "  @location(1) nrm_v: vec4<f32>,\n"
    "  @location(2) tangent: vec4<f32>,\n"
    "  @location(3) color: vec4<f32>,\n"
    "};\n"
    "struct TexVOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) world_pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) tangent: vec4<f32>,\n"
    "  @location(3) uv: vec2<f32>,\n"
    "  @location(4) color: vec4<f32>,\n"
    "};\n"
    "struct SkyOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) ndc: vec2<f32>,\n"
    "};\n"
    "struct ShadowTexVOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) uv: vec2<f32>,\n"
    "};\n"
    "\n"
    "fn hash2(p: vec2<f32>) -> f32 {\n"
    "  return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453123);\n"
    "}\n"
    "fn vnoise(p: vec2<f32>) -> f32 {\n"
    "  let i = floor(p);\n"
    "  let f = fract(p);\n"
    "  let s = f * f * (3.0 - 2.0 * f);\n"
    "  return mix(\n"
    "    mix(hash2(i), hash2(i + vec2<f32>(1.0, 0.0)), s.x),\n"
    "    mix(hash2(i + vec2<f32>(0.0, 1.0)), hash2(i + vec2<f32>(1.0, 1.0)), s.x),\n"
    "    s.y\n"
    "  );\n"
    "}\n"
    "fn fbm(p: vec2<f32>) -> f32 {\n"
    "  var v = 0.0;\n"
    "  var a = 0.5;\n"
    "  var q = p;\n"
    "  for (var i = 0; i < 4; i = i + 1) {\n"
    "    v = v + a * vnoise(q);\n"
    "    q = q * 2.04 + vec2<f32>(11.3, 5.7);\n"
    "    a = a * 0.5;\n"
    "  }\n"
    "  return v;\n"
    "}\n"
    "fn aces_tonemap(x: vec3<f32>) -> vec3<f32> {\n"
    "  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "}\n"
    "fn to_srgb(c: vec3<f32>) -> vec3<f32> {\n"
    "  let lo = c * 12.92;\n"
    "  let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);\n"
    "  return select(hi, lo, c <= vec3<f32>(0.0031308));\n"
    "}\n"
    "fn ark_colorize(diffuse: vec3<f32>, mask: vec4<f32>, has_alpha_region: bool) -> vec3<f32> {\n"
    "  let r = mask.r;\n"
    "  let gr = mask.g;\n"
    "  let b = mask.b;\n"
    "  let w0 = clamp(r - gr - b, 0.0, 1.0);\n"
    "  let w1 = clamp(gr - r - b, 0.0, 1.0);\n"
    "  let w2 = clamp(b - r - gr, 0.0, 1.0);\n"
    "  let w3 = clamp(min(gr, r) - b, 0.0, 1.0);\n"
    "  let w4 = clamp(min(b, gr) - r, 0.0, 1.0);\n"
    "  var w5 = clamp(min(b, r) - gr, 0.0, 1.0);\n"
    "  if (has_alpha_region) {\n"
    "    let rgb_sum = clamp(r + gr + b, 0.0, 1.0);\n"
    "    w5 = max(w5, mask.a * (1.0 - rgb_sum));\n"
    "  }\n"
    "  let wsum = w0 + w1 + w2 + w3 + w4 + w5;\n"
    "  let claimed = clamp(wsum, 0.0, 1.0);\n"
    "  if (claimed < 0.001) { return diffuse; }\n"
    "  let inv_w = 1.0 / max(wsum, 1.0);\n"
    "  let paint = (w0 * tm.c0.rgb * tm.c0.a + w1 * tm.c1.rgb * tm.c1.a + w2 * tm.c2.rgb * tm.c2.a\n"
    "             + w3 * tm.c3.rgb * tm.c3.a + w4 * tm.c4.rgb * tm.c4.a + w5 * tm.c5.rgb * tm.c5.a) * inv_w;\n"
    "  let lit = paint * diffuse;\n"
    "  let avg = (lit.r + lit.g + lit.b) / 3.0;\n"
    "  let boosted = clamp((lit - vec3<f32>(avg)) * 1.2 + vec3<f32>(avg), vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "  return diffuse * (1.0 - claimed) + boosted * claimed;\n"
    "}\n"
    "fn sample_directional_shadow(world_pos: vec3<f32>, N: vec3<f32>, ndl: f32) -> f32 {\n"
    "  let strength = u.shadow_params.x;\n"
    "  if (strength <= 0.001) { return 1.0; }\n"
    "  let n_off = 0.004 + (1.0 - ndl) * 0.016;\n"
    "  let lp = u.light_vp * vec4<f32>(world_pos + N * n_off, 1.0);\n"
    "  let ndc = lp.xyz / max(lp.w, 1e-5);\n"
    "  let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);\n"
    "  let z = ndc.z;\n"
    "  if (uv.x <= 0.001 || uv.x >= 0.999 || uv.y <= 0.001 || uv.y >= 0.999 || z <= 0.0 || z >= 1.0) {\n"
    "    return 1.0;\n"
    "  }\n"
    "  let bias = u.shadow_params.y + (1.0 - ndl) * 0.00095;\n"
    "  let ref_z = clamp(z - bias, 0.0, 1.0);\n"
    "  let step_uv = u.shadow_params.z * max(u.shadow_params.w, 0.5);\n"
    "  var acc = 0.0;\n"
    "  for (var iy = 0; iy < 4; iy = iy + 1) {\n"
    "    let oy = (f32(iy) - 1.5) * step_uv;\n"
    "    for (var ix = 0; ix < 4; ix = ix + 1) {\n"
    "      let ox = (f32(ix) - 1.5) * step_uv;\n"
    "      acc = acc + textureSampleCompareLevel(shadow_map, shadow_samp, uv + vec2<f32>(ox, oy), ref_z);\n"
    "    }\n"
    "  }\n"
    "  let pcf = acc * (1.0 / 16.0);\n"
    "  let edge_x = min(uv.x, 1.0 - uv.x);\n"
    "  let edge_y = min(uv.y, 1.0 - uv.y);\n"
    "  let fade = smoothstep(0.0, 0.045, min(edge_x, edge_y));\n"
    "  return mix(1.0, pcf, strength * fade);\n"
    "}\n"
    "fn eval_studio_pbr(albedo: vec3<f32>, N: vec3<f32>, world_pos: vec3<f32>, spec_in: f32, rough_in: f32, metal: f32, em: vec3<f32>) -> vec3<f32> {\n"
    "  let to_eye = normalize(u.cam_pos_time.xyz - world_pos);\n"
    "  let sun_dir = normalize(u.sun_dir_int.xyz);\n"
    "  let ndl = max(dot(N, sun_dir), 0.0);\n"
    "  let sh = sample_directional_shadow(world_pos, N, ndl);\n"
    "  let sky_f = N.y * 0.5 + 0.5;\n"
    "  let ambient = mix(vec3<f32>(0.14, 0.11, 0.075), vec3<f32>(0.24, 0.38, 0.62), sky_f) * 0.68;\n"
    "  let H = normalize(sun_dir + to_eye);\n"
    "  let a = rough_in * rough_in;\n"
    "  let a2 = max(a * a, 0.002);\n"
    "  let ndh = max(dot(N, H), 0.0);\n"
    "  let denom = ndh * ndh * (a2 - 1.0) + 1.0;\n"
    "  let D = a2 / max(3.14159265 * denom * denom, 1e-5);\n"
    "  let f0 = mix(vec3<f32>(0.04), albedo, metal);\n"
    "  let F = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - max(dot(to_eye, H), 0.0), 5.0);\n"
    "  let kD = (vec3<f32>(1.0) - F) * (1.0 - metal);\n"
    "  let sun_col = u.sun_color_exp.rgb * u.sun_dir_int.w;\n"
    "  let fill_dir = normalize(vec3<f32>(-sun_dir.x * 0.85, 0.42, -sun_dir.z * 0.85));\n"
    "  let fill_ndl = max(dot(N, fill_dir), 0.0);\n"
    "  let fill_col = vec3<f32>(0.42, 0.58, 0.86) * 0.28;\n"
    "  var col = (kD * albedo * (ambient + fill_col * fill_ndl + sun_col * ndl * sh)) + sun_col * F * (D * ndl * spec_in * 0.65 * sh);\n"
    "  let pl_vec = u.point_pos_rad.xyz - world_pos;\n"
    "  let pl_dist = length(pl_vec);\n"
    "  let pl_rad = max(u.point_pos_rad.w, 0.5);\n"
    "  if (pl_dist < pl_rad && u.point_col_int.w > 0.001) {\n"
    "    let L = pl_vec / max(pl_dist, 0.001);\n"
    "    let att = pow(clamp(1.0 - pl_dist / pl_rad, 0.0, 1.0), 2.0) / (1.0 + 0.22 * pl_dist * pl_dist);\n"
    "    let p_ndl = max(dot(N, L), 0.0) * 0.85 + 0.15;\n"
    "    let pH = normalize(L + to_eye);\n"
    "    let p_spec = pow(max(dot(N, pH), 0.0), mix(48.0, 8.0, rough_in)) * spec_in * 0.45;\n"
    "    col = col + u.point_col_int.rgb * u.point_col_int.w * att * (albedo * p_ndl * 1.35 + vec3<f32>(p_spec));\n"
    "  }\n"
    "  let rim = pow(1.0 - max(dot(N, to_eye), 0.0), 3.0) * max(N.y * 0.5 + 0.5, 0.12);\n"
    "  col = col + vec3<f32>(0.42, 0.66, 0.92) * rim * 0.15 + em;\n"
    "  let dist = length(u.cam_pos_time.xyz - world_pos);\n"
    "  let fog = 1.0 - exp(-max(dist - 18.0, 0.0) * 0.022);\n"
    "  col = mix(col, vec3<f32>(0.36, 0.56, 0.78), clamp(fog, 0.0, 0.52));\n"
    "  return col;\n"
    "}\n"
    "\n"
    "@vertex fn vs_shadow_tex_opaque(v: TexVIn) -> @builtin(position) vec4<f32> {\n"
    "  return u.light_vp * vec4<f32>(v.pos_u.xyz, 1.0);\n"
    "}\n"
    "@vertex fn vs_shadow_tex(v: TexVIn) -> ShadowTexVOut {\n"
    "  var o: ShadowTexVOut;\n"
    "  o.clip = u.light_vp * vec4<f32>(v.pos_u.xyz, 1.0);\n"
    "  o.uv = vec2<f32>(v.pos_u.w, v.nrm_v.w);\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_shadow_masked(in: ShadowTexVOut) {\n"
    "  let diff_s = textureSample(tex_diff, tex_samp, in.uv);\n"
    "  if (tm.flags.w > 0.5 && diff_s.a < 0.333) { discard; }\n"
    "}\n"
    "@vertex fn vs_shadow_opaque(v: VIn) -> @builtin(position) vec4<f32> {\n"
    "  return u.light_vp * vec4<f32>(v.pos_rough.xyz, 1.0);\n"
    "}\n"
    "\n"
    "@vertex fn vs_sky(@builtin(vertex_index) vid: u32) -> SkyOut {\n"
    "  var pos = array<vec2<f32>, 3>(\n"
    "    vec2<f32>(-1.0, -3.0),\n"
    "    vec2<f32>(-1.0,  1.0),\n"
    "    vec2<f32>( 3.0,  1.0)\n"
    "  );\n"
    "  var o: SkyOut;\n"
    "  o.clip = vec4<f32>(pos[vid], 0.9999, 1.0);\n"
    "  o.ndc = pos[vid];\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {\n"
    "  let pf = u.inv_vp * vec4<f32>(in.ndc, 1.0, 1.0);\n"
    "  let dir = normalize(pf.xyz / pf.w - u.cam_pos_time.xyz);\n"
    "  let elev = dir.y + 0.06;\n"
    "  let up = clamp(elev, 0.0, 1.0);\n"
    "  let zenith = u.sky_zenith.rgb;\n"
    "  let horizon = vec3<f32>(0.38, 0.62, 0.86);\n"
    "  var sky_col = mix(horizon, zenith, pow(up, 0.52));\n"
    "  if (elev > 0.002) {\n"
    "    let cuv = dir.xz / (elev + 0.14) * 1.65 + vec2<f32>(u.cam_pos_time.w * 0.01, 0.0);\n"
    "    let cl = smoothstep(0.44, 0.76, fbm(cuv));\n"
    "    let sdot_c = max(dot(dir, normalize(u.sun_dir_int.xyz)), 0.0);\n"
    "    let ccol = mix(vec3<f32>(0.76, 0.84, 0.94), vec3<f32>(1.28, 1.20, 1.05), pow(sdot_c, 1.5));\n"
    "    sky_col = mix(sky_col, ccol, cl * smoothstep(0.005, 0.10, elev) * 0.82);\n"
    "  }\n"
    "  let ocean_shallow = vec3<f32>(0.06, 0.34, 0.42);\n"
    "  let ocean_deep = vec3<f32>(0.015, 0.12, 0.24);\n"
    "  let sea_col = mix(horizon * 0.80, mix(ocean_shallow, ocean_deep, clamp(-elev * 5.0, 0.0, 1.0)), clamp(-elev * 8.0, 0.0, 1.0));\n"
    "  var col = mix(sea_col, sky_col, smoothstep(-0.012, 0.018, elev));\n"
    "  let sdot = max(dot(dir, normalize(u.sun_dir_int.xyz)), 0.0);\n"
    "  col = col + u.sun_color_exp.rgb * (pow(sdot, 16.0) * 0.22 + pow(sdot, 220.0) * 2.2);\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(col * u.sun_color_exp.w)), 1.0);\n"
    "}\n"
    "\n"
    "@vertex fn vs_tex(v: TexVIn) -> TexVOut {\n"
    "  var o: TexVOut;\n"
    "  o.clip = u.view_proj * vec4<f32>(v.pos_u.xyz, 1.0);\n"
    "  o.world_pos = v.pos_u.xyz;\n"
    "  o.normal = v.nrm_v.xyz;\n"
    "  o.tangent = v.tangent;\n"
    "  o.uv = vec2<f32>(v.pos_u.w, v.nrm_v.w);\n"
    "  o.color = v.color;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_tex(in: TexVOut) -> @location(0) vec4<f32> {\n"
    "  let diff_s = textureSample(tex_diff, tex_samp, in.uv);\n"
    "  if (tm.flags.w > 0.5 && diff_s.a < 0.333) { discard; }\n"
    "  var albedo = diff_s.rgb;\n"
    "  if (tm.flags.x > 0.5) {\n"
    "    let mask_s = textureSample(tex_mask, tex_samp, in.uv);\n"
    "    albedo = ark_colorize(albedo, mask_s, tm.flags.x > 1.5);\n"
    "  }\n"
    "  albedo = albedo * tm.tint.rgb * in.color.rgb;\n"
    "  let to_eye = normalize(u.cam_pos_time.xyz - in.world_pos);\n"
    "  var N = normalize(in.normal);\n"
    "  if (dot(N, to_eye) < -0.15) { N = -N; }\n"
    "  if (tm.flags.y > 0.5) {\n"
    "    let ns = textureSample(tex_nrm, tex_samp, in.uv).rgb;\n"
    "    let xy = ns.xy * 2.0 - vec2<f32>(1.0);\n"
    "    let nz = sqrt(max(1.0 - dot(xy, xy), 0.0));\n"
    "    let T = normalize(in.tangent.xyz - N * dot(in.tangent.xyz, N));\n"
    "    let B = cross(N, T) * in.tangent.w;\n"
    "    N = normalize(T * xy.x + B * xy.y + N * nz);\n"
    "  }\n"
    "  var spec = tm.params.x;\n"
    "  var rough = tm.params.y;\n"
    "  if (tm.flags.z > 0.5) {\n"
    "    let s = textureSample(tex_surf, tex_samp, in.uv);\n"
    "    spec = s.r * 0.60;\n"
    "    rough = clamp(s.b, 0.34, 0.94);\n"
    "  }\n"
    "  var em = vec3<f32>(0.0);\n"
    "  if (tm.emissive.w > 0.5) {\n"
    "    let em_mask = smoothstep(0.03, 0.55, diff_s.a);\n"
    "    if (em_mask > 0.005) {\n"
    "      var em_base = tm.emissive.rgb;\n"
    "      if (tm.emissive.w > 1.5) {\n"
    "        em_base = em_base * max(albedo, vec3<f32>(0.18));\n"
    "      }\n"
    "      albedo = albedo * (1.0 - em_mask * 0.82);\n"
    "      em = em + em_base * em_mask;\n"
    "    }\n"
    "  }\n"
    "  if (tm.params.w > 0.5) {\n"
    "    // Real beach sand ground disc: subtle carved rune scorch & real shadow-map grounded turntable\n"
    "    let xz = in.world_pos.xz;\n"
    "    let r = length(xz);\n"
    "    let scorch = exp(-pow(r / max(u.rune_params.x * 0.92, 0.5), 2.0) * 1.45) * u.dodo_shadow.w;\n"
    "    albedo = albedo * (1.0 - scorch * 0.45);\n"
    "    if (u.shadow_params.x <= 0.001) {\n"
    "      let sd = length(xz - u.dodo_shadow.xy);\n"
    "      let hop = max(u.dodo_shadow.z, 0.0);\n"
    "      let srad = 0.72 + hop * 0.35;\n"
    "      let sstr = 0.65 / (1.0 + hop * 1.6);\n"
    "      let csh = smoothstep(srad, 0.08, sd) * sstr;\n"
    "      albedo = albedo * (1.0 - csh);\n"
    "    }\n"
    "    let glow_bleed = exp(-pow(r / max(u.rune_params.x * 1.02, 0.5), 2.0) * 1.35) * u.point_col_int.w * 0.05;\n"
    "    em = u.point_col_int.rgb * glow_bleed;\n"
    "  }\n"
    "  let col = eval_studio_pbr(albedo, N, in.world_pos, spec, rough, tm.params.z, em);\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(col * u.sun_color_exp.w)), 1.0);\n"
    "}\n"
    "@fragment fn fs_tex_translucent(in: TexVOut) -> @location(0) vec4<f32> {\n"
    "  let diff_s = textureSample(tex_diff, tex_samp, in.uv);\n"
    "  var albedo = diff_s.rgb;\n"
    "  if (tm.flags.x > 0.5) {\n"
    "    let mask_s = textureSample(tex_mask, tex_samp, in.uv);\n"
    "    albedo = ark_colorize(albedo, mask_s, tm.flags.x > 1.5);\n"
    "  }\n"
    "  albedo = albedo * tm.tint.rgb * in.color.rgb;\n"
    "  let to_eye = normalize(u.cam_pos_time.xyz - in.world_pos);\n"
    "  var N = normalize(in.normal);\n"
    "  if (dot(N, to_eye) < 0.0) { N = -N; }\n"
    "  if (tm.flags.y > 0.5) {\n"
    "    let ns = textureSample(tex_nrm, tex_samp, in.uv).rgb;\n"
    "    let xy = ns.xy * 2.0 - vec2<f32>(1.0);\n"
    "    let nz = sqrt(max(1.0 - dot(xy, xy), 0.0));\n"
    "    let T = normalize(in.tangent.xyz - N * dot(in.tangent.xyz, N));\n"
    "    let B = cross(N, T) * in.tangent.w;\n"
    "    N = normalize(T * xy.x + B * xy.y + N * nz);\n"
    "  }\n"
    "  var spec = max(tm.params.x, 0.65);\n"
    "  var rough = min(tm.params.y, 0.16);\n"
    "  if (tm.flags.z > 0.5) {\n"
    "    let s = textureSample(tex_surf, tex_samp, in.uv);\n"
    "    spec = max(s.r * 0.75, 0.45);\n"
    "    rough = clamp(s.b, 0.06, 0.45);\n"
    "  }\n"
    "  var em = vec3<f32>(0.0);\n"
    "  if (tm.emissive.w > 0.5) {\n"
    "    em = tm.emissive.rgb * max(diff_s.a, 0.35);\n"
    "  }\n"
    "  let ndv = max(dot(N, to_eye), 0.0);\n"
    "  let fresnel = pow(1.0 - ndv, 3.0);\n"
    "  let refl_dir = reflect(-to_eye, N);\n"
    "  let sky_refl = mix(vec3<f32>(0.24, 0.46, 0.68), vec3<f32>(0.90, 0.97, 1.0), clamp(refl_dir.y * 0.5 + 0.5, 0.0, 1.0));\n"
    "  let sun_dir = normalize(u.sun_dir_int.xyz);\n"
    "  let sun_glint = pow(max(dot(refl_dir, sun_dir), 0.0), 64.0) * u.sun_color_exp.rgb * 1.45;\n"
    "  let pbr = eval_studio_pbr(albedo, N, in.world_pos, spec, rough, tm.params.z, em);\n"
    "  let col = mix(pbr, sky_refl * (0.75 + 0.45 * (1.0 - rough)), 0.32 + fresnel * 0.52) + sun_glint;\n"
    "  let tex_a = select(diff_s.a, 1.0, diff_s.a > 0.98);\n"
    "  let base_a = clamp(tm.tint.a * tex_a, 0.10, 0.88);\n"
    "  let eff_a = clamp(base_a + fresnel * (1.0 - base_a) * 0.58 + length(sun_glint) * 0.18, 0.12, 0.92);\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(col * u.sun_color_exp.w)), eff_a);\n"
    "}\n"
    "@fragment fn fs_tex_additive(in: TexVOut) -> @location(0) vec4<f32> {\n"
    "  let diff_s = textureSample(tex_diff, tex_samp, in.uv);\n"
    "  var albedo = diff_s.rgb * tm.tint.rgb * in.color.rgb;\n"
    "  let to_eye = normalize(u.cam_pos_time.xyz - in.world_pos);\n"
    "  var N = normalize(in.normal);\n"
    "  if (dot(N, to_eye) < 0.0) { N = -N; }\n"
    "  let fresnel = 0.35 + 0.65 * pow(1.0 - max(dot(N, to_eye), 0.0), 2.2);\n"
    "  var glow = albedo;\n"
    "  if (tm.emissive.w > 0.5) {\n"
    "    glow = glow + tm.emissive.rgb;\n"
    "  }\n"
    "  let base_a = clamp(tm.tint.a * max(diff_s.a, 0.25) * fresnel, 0.08, 0.95);\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(glow * u.sun_color_exp.w)), base_a);\n"
    "}\n"
    "\n"
    "@vertex fn vs_main(v: VIn) -> VOut {\n"
    "  var o: VOut;\n"
    "  o.clip = u.view_proj * vec4<f32>(v.pos_rough.xyz, 1.0);\n"
    "  o.world_pos = v.pos_rough.xyz;\n"
    "  o.normal = v.nrm_metal.xyz;\n"
    "  o.color = v.color;\n"
    "  o.emissive_tag = v.emissive_tag;\n"
    "  o.rough_metal = vec2<f32>(v.pos_rough.w, v.nrm_metal.w);\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_opaque(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let to_eye = normalize(u.cam_pos_time.xyz - f.world_pos);\n"
    "  var N = normalize(f.normal);\n"
    "  if (dot(N, to_eye) < -0.1) { N = -N; }\n"
    "  let rough = clamp(f.rough_metal.x, 0.08, 0.98);\n"
    "  let metal = clamp(f.rough_metal.y, 0.0, 1.0);\n"
    "  let col = eval_studio_pbr(f.color.rgb, N, f.world_pos, 0.35, rough, metal, f.emissive_tag.rgb);\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(col * u.sun_color_exp.w)), 1.0);\n"
    "}\n"
    "\n"
    "@fragment fn fs_fx(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let a = clamp(f.color.a, 0.0, 1.0);\n"
    "  if (a < 0.004) { discard; }\n"
    "  let c = aces_tonemap(f.color.rgb + f.emissive_tag.rgb * 0.45);\n"
    "  return vec4<f32>(c, a);\n"
    "}\n";

static const char *HUD_WGSL =
    "@group(0) @binding(0) var hud_tex: texture_2d<f32>;\n"
    "@group(0) @binding(1) var hud_samp: sampler;\n"
    "struct HudVIn {\n"
    "  @location(0) pos_uv: vec4<f32>,\n"
    "  @location(1) color: vec4<f32>,\n"
    "};\n"
    "struct HudVOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) uv: vec2<f32>,\n"
    "  @location(1) color: vec4<f32>,\n"
    "};\n"
    "@vertex fn vs_hud(v: HudVIn) -> HudVOut {\n"
    "  var o: HudVOut;\n"
    "  o.clip = vec4<f32>(v.pos_uv.xy, 0.0, 1.0);\n"
    "  o.uv = v.pos_uv.zw;\n"
    "  o.color = v.color;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_hud(in: HudVOut) -> @location(0) vec4<f32> {\n"
    "  let t = textureSample(hud_tex, hud_samp, in.uv);\n"
    "  let a = t.a * in.color.a;\n"
    "  if (a < 0.004) { discard; }\n"
    "  return vec4<f32>(t.rgb * in.color.rgb, a);\n"
    "}\n";

/* @derived FSlateElementPS / TC_DistanceFieldFont (PrimalEarth/UI/Fonts/OpenSansRegular30-EM34.uasset) */
static const char *UI_WGSL =
    "@group(0) @binding(0) var ui_tex: texture_2d<f32>;\n"
    "@group(0) @binding(1) var ui_samp: sampler;\n"
    "struct UiVIn {\n"
    "  @location(0) pos_uv: vec4<f32>,\n"
    "  @location(1) color: vec4<f32>,\n"
    "  @location(2) params: vec4<f32>,\n"
    "};\n"
    "struct UiVOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) uv: vec2<f32>,\n"
    "  @location(1) color: vec4<f32>,\n"
    "  @location(2) params: vec4<f32>,\n"
    "};\n"
    "@vertex fn vs_ui(v: UiVIn) -> UiVOut {\n"
    "  var o: UiVOut;\n"
    "  o.clip = vec4<f32>(v.pos_uv.xy, 0.0, 1.0);\n"
    "  o.uv = v.pos_uv.zw;\n"
    "  o.color = v.color;\n"
    "  o.params = v.params;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_ui(in: UiVOut) -> @location(0) vec4<f32> {\n"
    "  let t = textureSample(ui_tex, ui_samp, in.uv);\n"
    "  let mode = in.params.x;\n"
    "  if (mode > 1.5) {\n"
    "    let a = t.r * in.color.a;\n"
    "    if (a < 0.004) { discard; }\n"
    "    return vec4<f32>(in.color.rgb, a);\n"
    "  }\n"
    "  if (mode > 0.5) {\n"
    "    let d = t.r;\n"
    "    let edge = clamp(in.params.y, 0.25, 0.75);\n"
    "    let fw = fwidth(d);\n"
    "    let w = clamp(fw * 0.85, 0.015, 0.22);\n"
    "    let cov = smoothstep(edge - w, edge + w, d);\n"
    "    let a = cov * in.color.a;\n"
    "    if (a < 0.004) { discard; }\n"
    "    return vec4<f32>(in.color.rgb, a);\n"
    "  }\n"
    "  let a = t.a * in.color.a;\n"
    "  if (a < 0.004) { discard; }\n"
    "  return vec4<f32>(t.rgb * in.color.rgb, a);\n"
    "}\n";

typedef struct {
    WGPUTexture tex;
    WGPUTextureView view;
    WGPUBindGroup bg;
    int active;
} UiTexSlot;

typedef struct {
    WGPUBuffer vbo, ibo;
    uint64_t vbo_cap, ibo_cap;
    uint32_t index_count;
    uint32_t tex_slot;
} UiBatch;

typedef struct {
    WGPUBuffer vbo, ibo;
    uint64_t vbo_cap, ibo_cap;
    uint32_t index_count;
    WGPUBuffer mat_buf;
    WGPUTexture tex_diff, tex_mask, tex_nrm, tex_surf;
    WGPUTextureView view_diff, view_mask, view_nrm, view_surf;
    WGPUBindGroup mat_bg;
    uint32_t blend_mode;
    int active;
} TexturedSlot;

typedef struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUShaderModule shader;
    WGPUBindGroupLayout bgl;
    WGPUBindGroupLayout shadow_bgl;
    WGPUBindGroupLayout tex_bgl;
    WGPUPipelineLayout pipe_layout;
    WGPUPipelineLayout tex_pipe_layout;
    WGPUPipelineLayout shadow_pipe_layout;
    WGPUPipelineLayout shadow_tex_pipe_layout;
    WGPURenderPipeline shadow_tex_pipe;
    WGPURenderPipeline shadow_tex_masked_pipe;
    WGPURenderPipeline shadow_opaque_pipe;
    WGPURenderPipeline sky_pipe;
    WGPURenderPipeline tex_pipe;
    WGPURenderPipeline tex_trans_pipe;
    WGPURenderPipeline tex_add_pipe;
    WGPURenderPipeline opaque_pipe;
    WGPURenderPipeline fx_pipe;
    WGPUShaderModule hud_shader;
    WGPUBindGroupLayout hud_bgl;
    WGPUPipelineLayout hud_pipe_layout;
    WGPURenderPipeline hud_pipe;
    WGPUSampler hud_samp;
    WGPUTexture hud_tex;
    WGPUTextureView hud_view;
    WGPUBindGroup hud_bg;
    WGPUBuffer hud_vbo, hud_ibo;
    uint64_t hud_vbo_cap, hud_ibo_cap;
    uint32_t hud_index_count;
    WGPUShaderModule ui_shader;
    WGPUBindGroupLayout ui_bgl;
    WGPUPipelineLayout ui_pipe_layout;
    WGPURenderPipeline ui_pipe;
    WGPUSampler ui_samp_clamp;
    WGPUSampler ui_samp_repeat;
    UiTexSlot ui_textures[MAX_UI_TEXTURES];
    UiBatch ui_batches[MAX_UI_BATCHES];
    uint32_t ui_batch_count;
    WGPUSampler lin_samp;
    WGPUSampler shadow_samp;
    WGPUBuffer uniform_buf;
    WGPUBuffer opaque_vbo, opaque_ibo;
    uint64_t opaque_vbo_cap, opaque_ibo_cap;
    uint32_t opaque_index_count;
    WGPUBuffer fx_vbo, fx_ibo;
    uint64_t fx_vbo_cap, fx_ibo_cap;
    uint32_t fx_index_count;
    TexturedSlot tex_slots[MAX_TEX_SLOTS];
    WGPUBuffer readback_buf;
    WGPUTexture color_tex, depth_tex, shadow_tex;
    WGPUTextureView color_view, depth_view, shadow_view;
    WGPUBindGroup bind_group;
    WGPUBindGroup shadow_bg;
    WGPUSurface surface;
    uint32_t width, height;
    uint64_t readback_size;
    char adapter_name[256];
} StudioHost;

static StudioHost g_host;

static WGPUStringView sv(const char *s) { return (WGPUStringView){ s, s ? strlen(s) : 0 }; }
static uint32_t align256(uint32_t v) { return (v + 255u) & ~255u; }

typedef struct { WGPUAdapter adapter; int done; } AdapterReq;
static void on_adapter(WGPURequestAdapterStatus st, WGPUAdapter ad, WGPUStringView m, void *u1, void *u2) {
    (void)m; (void)u2;
    AdapterReq *r = (AdapterReq *)u1;
    if (st == WGPURequestAdapterStatus_Success) r->adapter = ad;
    r->done = 1;
}
typedef struct { WGPUDevice device; int done; } DeviceReq;
static void on_device(WGPURequestDeviceStatus st, WGPUDevice dev, WGPUStringView m, void *u1, void *u2) {
    (void)m; (void)u2;
    DeviceReq *r = (DeviceReq *)u1;
    if (st == WGPURequestDeviceStatus_Success) r->device = dev;
    r->done = 1;
}
typedef struct { int status; int done; } MapReq;
static void on_map(WGPUMapAsyncStatus st, WGPUStringView m, void *u1, void *u2) {
    (void)m; (void)u2;
    MapReq *r = (MapReq *)u1;
    r->status = (st == WGPUMapAsyncStatus_Success) ? 0 : -1;
    r->done = 1;
}

static void release_tex_slot(TexturedSlot *s) {
    if (s->mat_bg) g_api.wgpuBindGroupRelease(s->mat_bg);
    if (s->view_diff) g_api.wgpuTextureViewRelease(s->view_diff);
    if (s->view_mask) g_api.wgpuTextureViewRelease(s->view_mask);
    if (s->view_nrm) g_api.wgpuTextureViewRelease(s->view_nrm);
    if (s->view_surf) g_api.wgpuTextureViewRelease(s->view_surf);
    if (s->tex_diff) g_api.wgpuTextureRelease(s->tex_diff);
    if (s->tex_mask) g_api.wgpuTextureRelease(s->tex_mask);
    if (s->tex_nrm) g_api.wgpuTextureRelease(s->tex_nrm);
    if (s->tex_surf) g_api.wgpuTextureRelease(s->tex_surf);
    if (s->mat_buf) g_api.wgpuBufferRelease(s->mat_buf);
    if (s->ibo) g_api.wgpuBufferRelease(s->ibo);
    if (s->vbo) g_api.wgpuBufferRelease(s->vbo);
    memset(s, 0, sizeof(*s));
}

int32_t studio_wgpu_clear_textured(void) {
    if (!g_api.lib) return 0;
    for (int i = 0; i < MAX_TEX_SLOTS; i++) {
        release_tex_slot(&g_host.tex_slots[i]);
    }
    return 0;
}

static void release_ui_tex_slot(UiTexSlot *s) {
    if (s->bg) g_api.wgpuBindGroupRelease(s->bg);
    if (s->view) g_api.wgpuTextureViewRelease(s->view);
    if (s->tex) g_api.wgpuTextureRelease(s->tex);
    memset(s, 0, sizeof(*s));
}

int32_t studio_wgpu_ui_clear(void) {
    if (!g_api.lib) return 0;
    for (int i = 0; i < MAX_UI_TEXTURES; i++) {
        release_ui_tex_slot(&g_host.ui_textures[i]);
    }
    for (uint32_t i = 0; i < g_host.ui_batch_count && i < MAX_UI_BATCHES; i++) {
        g_host.ui_batches[i].index_count = 0;
    }
    g_host.ui_batch_count = 0;
    return 0;
}

int32_t studio_wgpu_shutdown(void) {
    if (!g_api.lib) { memset(&g_host, 0, sizeof(g_host)); return 0; }
    for (int i = 0; i < MAX_TEX_SLOTS; i++) {
        release_tex_slot(&g_host.tex_slots[i]);
    }
    for (int i = 0; i < MAX_UI_TEXTURES; i++) {
        release_ui_tex_slot(&g_host.ui_textures[i]);
    }
    for (int i = 0; i < MAX_UI_BATCHES; i++) {
        if (g_host.ui_batches[i].ibo) g_api.wgpuBufferRelease(g_host.ui_batches[i].ibo);
        if (g_host.ui_batches[i].vbo) g_api.wgpuBufferRelease(g_host.ui_batches[i].vbo);
    }
    if (g_host.ui_samp_repeat) g_api.wgpuSamplerRelease(g_host.ui_samp_repeat);
    if (g_host.ui_samp_clamp) g_api.wgpuSamplerRelease(g_host.ui_samp_clamp);
    if (g_host.ui_pipe) g_api.wgpuRenderPipelineRelease(g_host.ui_pipe);
    if (g_host.ui_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.ui_pipe_layout);
    if (g_host.ui_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.ui_bgl);
    if (g_host.ui_shader) g_api.wgpuShaderModuleRelease(g_host.ui_shader);
    if (g_host.surface) g_api.wgpuSurfaceRelease(g_host.surface);
    if (g_host.readback_buf) g_api.wgpuBufferRelease(g_host.readback_buf);
    if (g_host.shadow_view) g_api.wgpuTextureViewRelease(g_host.shadow_view);
    if (g_host.shadow_tex) g_api.wgpuTextureRelease(g_host.shadow_tex);
    if (g_host.depth_view) g_api.wgpuTextureViewRelease(g_host.depth_view);
    if (g_host.depth_tex) g_api.wgpuTextureRelease(g_host.depth_tex);
    if (g_host.color_view) g_api.wgpuTextureViewRelease(g_host.color_view);
    if (g_host.color_tex) g_api.wgpuTextureRelease(g_host.color_tex);
    if (g_host.shadow_bg) g_api.wgpuBindGroupRelease(g_host.shadow_bg);
    if (g_host.bind_group) g_api.wgpuBindGroupRelease(g_host.bind_group);
    if (g_host.hud_ibo) g_api.wgpuBufferRelease(g_host.hud_ibo);
    if (g_host.hud_vbo) g_api.wgpuBufferRelease(g_host.hud_vbo);
    if (g_host.hud_bg) g_api.wgpuBindGroupRelease(g_host.hud_bg);
    if (g_host.hud_view) g_api.wgpuTextureViewRelease(g_host.hud_view);
    if (g_host.hud_tex) g_api.wgpuTextureRelease(g_host.hud_tex);
    if (g_host.hud_samp) g_api.wgpuSamplerRelease(g_host.hud_samp);
    if (g_host.hud_pipe) g_api.wgpuRenderPipelineRelease(g_host.hud_pipe);
    if (g_host.hud_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.hud_pipe_layout);
    if (g_host.hud_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.hud_bgl);
    if (g_host.hud_shader) g_api.wgpuShaderModuleRelease(g_host.hud_shader);
    if (g_host.fx_ibo) g_api.wgpuBufferRelease(g_host.fx_ibo);
    if (g_host.fx_vbo) g_api.wgpuBufferRelease(g_host.fx_vbo);
    if (g_host.opaque_ibo) g_api.wgpuBufferRelease(g_host.opaque_ibo);
    if (g_host.opaque_vbo) g_api.wgpuBufferRelease(g_host.opaque_vbo);
    if (g_host.uniform_buf) g_api.wgpuBufferRelease(g_host.uniform_buf);
    if (g_host.shadow_samp) g_api.wgpuSamplerRelease(g_host.shadow_samp);
    if (g_host.lin_samp) g_api.wgpuSamplerRelease(g_host.lin_samp);
    if (g_host.fx_pipe) g_api.wgpuRenderPipelineRelease(g_host.fx_pipe);
    if (g_host.opaque_pipe) g_api.wgpuRenderPipelineRelease(g_host.opaque_pipe);
    if (g_host.tex_add_pipe) g_api.wgpuRenderPipelineRelease(g_host.tex_add_pipe);
    if (g_host.tex_trans_pipe) g_api.wgpuRenderPipelineRelease(g_host.tex_trans_pipe);
    if (g_host.tex_pipe) g_api.wgpuRenderPipelineRelease(g_host.tex_pipe);
    if (g_host.sky_pipe) g_api.wgpuRenderPipelineRelease(g_host.sky_pipe);
    if (g_host.shadow_opaque_pipe) g_api.wgpuRenderPipelineRelease(g_host.shadow_opaque_pipe);
    if (g_host.shadow_tex_masked_pipe) g_api.wgpuRenderPipelineRelease(g_host.shadow_tex_masked_pipe);
    if (g_host.shadow_tex_pipe) g_api.wgpuRenderPipelineRelease(g_host.shadow_tex_pipe);
    if (g_host.shadow_tex_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.shadow_tex_pipe_layout);
    if (g_host.shadow_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.shadow_pipe_layout);
    if (g_host.tex_pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.tex_pipe_layout);
    if (g_host.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.pipe_layout);
    if (g_host.tex_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.tex_bgl);
    if (g_host.shadow_bgl) g_api.wgpuBindGroupLayoutRelease(g_host.shadow_bgl);
    if (g_host.bgl) g_api.wgpuBindGroupLayoutRelease(g_host.bgl);
    if (g_host.shader) g_api.wgpuShaderModuleRelease(g_host.shader);
    if (g_host.queue) g_api.wgpuQueueRelease(g_host.queue);
    if (g_host.device) g_api.wgpuDeviceRelease(g_host.device);
    if (g_host.adapter) g_api.wgpuAdapterRelease(g_host.adapter);
    if (g_host.instance) g_api.wgpuInstanceRelease(g_host.instance);
    memset(&g_host, 0, sizeof(g_host));
    return 0;
}

static uint32_t mip_count_for(uint32_t w, uint32_t h) {
    uint32_t m = 1;
    while (w > 1 || h > 1) {
        if (w > 1) w >>= 1;
        if (h > 1) h >>= 1;
        m++;
    }
    return m;
}

static WGPUTexture upload_rgba_with_mips(
    uint32_t w, uint32_t h, const uint8_t *rgba, size_t len,
    int is_srgb, int alpha_cutout
) {
    static const uint8_t fallback_px[4] = { 255, 255, 255, 255 };
    if (!rgba || w == 0 || h == 0 || len < (size_t)w * (size_t)h * 4u) {
        w = 1; h = 1; rgba = fallback_px; len = 4;
    }
    uint32_t mips = mip_count_for(w, h);
    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ w, h, 1 };
    td.mipLevelCount = mips;
    td.sampleCount = 1;
    td.dimension = WGPUTextureDimension_2D;
    td.format = is_srgb ? WGPUTextureFormat_RGBA8UnormSrgb : WGPUTextureFormat_RGBA8Unorm;
    td.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
    WGPUTexture tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (!tex) return NULL;

    float srgb_lut[256];
    for (int i = 0; i < 256; i++) {
        float x = (float)i / 255.0f;
        srgb_lut[i] = is_srgb ? powf(x, 2.2f) : x;
    }

    float target_cov = 0.0f;
    if (alpha_cutout && w > 1 && h > 1) {
        size_t total = (size_t)w * (size_t)h;
        size_t solid = 0;
        for (size_t i = 0; i < total; i++) {
            if (rgba[i * 4 + 3] >= 85) solid++;
        }
        target_cov = (float)solid / (float)total;
        if (target_cov < 0.01f) target_cov = 0.01f;
    }

    uint32_t cw = w, ch = h;
    uint8_t *cur = (uint8_t *)malloc((size_t)w * (size_t)h * 4u);
    if (!cur) return tex;
    memcpy(cur, rgba, (size_t)w * (size_t)h * 4u);

    for (uint32_t lvl = 0; lvl < mips; lvl++) {
        WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        dst.texture = tex;
        dst.mipLevel = lvl;
        dst.aspect = WGPUTextureAspect_All;
        WGPUTexelCopyBufferLayout layout = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
        layout.bytesPerRow = cw * 4u;
        layout.rowsPerImage = ch;
        WGPUExtent3D ext = { cw, ch, 1 };
        g_api.wgpuQueueWriteTexture(g_host.queue, &dst, cur, (size_t)cw * (size_t)ch * 4u, &layout, &ext);

        if (lvl + 1 >= mips) break;
        uint32_t nw = cw > 1 ? cw >> 1 : 1;
        uint32_t nh = ch > 1 ? ch >> 1 : 1;
        uint8_t *nxt = (uint8_t *)malloc((size_t)nw * (size_t)nh * 4u);
        if (!nxt) break;
        for (uint32_t y = 0; y < nh; y++) {
            for (uint32_t x = 0; x < nw; x++) {
                float r = 0.0f, g = 0.0f, b = 0.0f, a = 0.0f, wsum = 0.0f;
                for (uint32_t dy = 0; dy < 2; dy++) {
                    for (uint32_t dx = 0; dx < 2; dx++) {
                        uint32_t sx = x * 2 + dx; if (sx >= cw) sx = cw - 1;
                        uint32_t sy = y * 2 + dy; if (sy >= ch) sy = ch - 1;
                        size_t idx = ((size_t)sy * cw + sx) * 4u;
                        float pa = (float)cur[idx + 3] / 255.0f;
                        float wt = alpha_cutout ? (pa > 0.001f ? pa : 0.001f) : 1.0f;
                        r += srgb_lut[cur[idx]] * wt;
                        g += srgb_lut[cur[idx + 1]] * wt;
                        b += srgb_lut[cur[idx + 2]] * wt;
                        a += pa;
                        wsum += wt;
                    }
                }
                float inv = 1.0f / (wsum > 1e-5f ? wsum : 1e-5f);
                float cr = r * inv, cg = g * inv, cb = b * inv;
                if (is_srgb) {
                    cr = sqrtf(cr > 0.0f ? cr : 0.0f);
                    cg = sqrtf(cg > 0.0f ? cg : 0.0f);
                    cb = sqrtf(cb > 0.0f ? cb : 0.0f);
                }
                size_t o = ((size_t)y * nw + x) * 4u;
                int ir = (int)(cr * 255.0f + 0.5f); if (ir < 0) ir = 0; if (ir > 255) ir = 255;
                int ig = (int)(cg * 255.0f + 0.5f); if (ig < 0) ig = 0; if (ig > 255) ig = 255;
                int ib = (int)(cb * 255.0f + 0.5f); if (ib < 0) ib = 0; if (ib > 255) ib = 255;
                int ia = (int)(a * 0.25f * 255.0f + 0.5f); if (ia < 0) ia = 0; if (ia > 255) ia = 255;
                nxt[o] = (uint8_t)ir;
                nxt[o + 1] = (uint8_t)ig;
                nxt[o + 2] = (uint8_t)ib;
                nxt[o + 3] = (uint8_t)ia;
            }
        }
        if (alpha_cutout && target_cov > 0.0f) {
            float scale = 1.0f;
            size_t total = (size_t)nw * (size_t)nh;
            for (int it = 0; it < 4; it++) {
                size_t solid = 0;
                for (size_t i = 0; i < total; i++) {
                    if ((float)nxt[i * 4 + 3] * scale >= 85.0f) solid++;
                }
                float cov = (float)solid / (float)total;
                if (cov >= target_cov * 0.96f || scale >= 2.1f) break;
                scale *= 1.18f;
            }
            if (scale > 1.01f) {
                for (size_t i = 0; i < total; i++) {
                    int va = (int)((float)nxt[i * 4 + 3] * scale);
                    if (va > 255) va = 255;
                    nxt[i * 4 + 3] = (uint8_t)va;
                }
            }
        }
        free(cur);
        cur = nxt;
        cw = nw;
        ch = nh;
    }
    free(cur);
    return tex;
}

int32_t studio_wgpu_init(uint32_t width, uint32_t height) {
    int lrc = load_wgpu_api();
    if (lrc != 0) return lrc;
    studio_wgpu_shutdown();
    if (width == 0 || height == 0) return -1;
    g_host.width = width;
    g_host.height = height;

    WGPUInstanceDescriptor idesc = WGPU_INSTANCE_DESCRIPTOR_INIT;
    g_host.instance = g_api.wgpuCreateInstance(&idesc);
    if (!g_host.instance) return -2;

    WGPURequestAdapterOptions aopt = WGPU_REQUEST_ADAPTER_OPTIONS_INIT;
    aopt.powerPreference = WGPUPowerPreference_HighPerformance;
    AdapterReq areq = { NULL, 0 };
    WGPURequestAdapterCallbackInfo acb = WGPU_REQUEST_ADAPTER_CALLBACK_INFO_INIT;
    acb.mode = WGPUCallbackMode_AllowSpontaneous; acb.callback = on_adapter; acb.userdata1 = &areq;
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

    WGPUDeviceDescriptor ddesc = WGPU_DEVICE_DESCRIPTOR_INIT;
    ddesc.label = sv("openark_blood_studio_device");
    DeviceReq dreq = { NULL, 0 };
    WGPURequestDeviceCallbackInfo dcb = WGPU_REQUEST_DEVICE_CALLBACK_INFO_INIT;
    dcb.mode = WGPUCallbackMode_AllowSpontaneous; dcb.callback = on_device; dcb.userdata1 = &dreq;
    g_api.wgpuAdapterRequestDevice(g_host.adapter, &ddesc, dcb);
    if (!dreq.device) return -4;
    g_host.device = dreq.device;
    g_host.queue = g_api.wgpuDeviceGetQueue(g_host.device);

    WGPUShaderSourceWGSL wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    wgsl.code = sv(STUDIO_WGSL);
    WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    smd.nextInChain = &wgsl.chain;
    g_host.shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
    if (!g_host.shader) return -5;

    WGPUBindGroupLayoutEntry main_entries[3];
    for (int i = 0; i < 3; i++) main_entries[i] = (WGPUBindGroupLayoutEntry)WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    main_entries[0].binding = 0;
    main_entries[0].visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    main_entries[0].buffer.type = WGPUBufferBindingType_Uniform;
    main_entries[1].binding = 1;
    main_entries[1].visibility = WGPUShaderStage_Fragment;
    main_entries[1].texture.sampleType = WGPUTextureSampleType_Depth;
    main_entries[1].texture.viewDimension = WGPUTextureViewDimension_2D;
    main_entries[2].binding = 2;
    main_entries[2].visibility = WGPUShaderStage_Fragment;
    main_entries[2].sampler.type = WGPUSamplerBindingType_Comparison;
    WGPUBindGroupLayoutDescriptor bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bgld.entryCount = 3; bgld.entries = main_entries;
    g_host.bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bgld);

    WGPUBindGroupLayoutEntry sh_entry = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    sh_entry.binding = 0;
    sh_entry.visibility = WGPUShaderStage_Vertex;
    sh_entry.buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor sbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    sbgld.entryCount = 1; sbgld.entries = &sh_entry;
    g_host.shadow_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &sbgld);

    WGPUBindGroupLayoutEntry t_entries[6];
    for (int i = 0; i < 6; i++) t_entries[i] = (WGPUBindGroupLayoutEntry)WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    t_entries[0].binding = 0;
    t_entries[0].visibility = WGPUShaderStage_Fragment;
    t_entries[0].buffer.type = WGPUBufferBindingType_Uniform;
    for (int i = 1; i <= 4; i++) {
        t_entries[i].binding = (uint32_t)i;
        t_entries[i].visibility = WGPUShaderStage_Fragment;
        t_entries[i].texture.sampleType = WGPUTextureSampleType_Float;
        t_entries[i].texture.viewDimension = WGPUTextureViewDimension_2D;
    }
    t_entries[5].binding = 5;
    t_entries[5].visibility = WGPUShaderStage_Fragment;
    t_entries[5].sampler.type = WGPUSamplerBindingType_Filtering;
    WGPUBindGroupLayoutDescriptor tbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    tbgld.entryCount = 6; tbgld.entries = t_entries;
    g_host.tex_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &tbgld);

    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pld.bindGroupLayoutCount = 1; pld.bindGroupLayouts = &g_host.bgl;
    g_host.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUBindGroupLayout tex_bgls[2] = { g_host.bgl, g_host.tex_bgl };
    WGPUPipelineLayoutDescriptor tpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    tpld.bindGroupLayoutCount = 2; tpld.bindGroupLayouts = tex_bgls;
    g_host.tex_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &tpld);

    WGPUPipelineLayoutDescriptor spld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    spld.bindGroupLayoutCount = 1; spld.bindGroupLayouts = &g_host.shadow_bgl;
    g_host.shadow_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &spld);

    WGPUBindGroupLayout sh_tex_bgls[2] = { g_host.shadow_bgl, g_host.tex_bgl };
    WGPUPipelineLayoutDescriptor stpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    stpld.bindGroupLayoutCount = 2; stpld.bindGroupLayouts = sh_tex_bgls;
    g_host.shadow_tex_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &stpld);

    WGPUSamplerDescriptor sdesc = WGPU_SAMPLER_DESCRIPTOR_INIT;
    sdesc.addressModeU = WGPUAddressMode_Repeat;
    sdesc.addressModeV = WGPUAddressMode_Repeat;
    sdesc.addressModeW = WGPUAddressMode_Repeat;
    sdesc.magFilter = WGPUFilterMode_Linear;
    sdesc.minFilter = WGPUFilterMode_Linear;
    sdesc.mipmapFilter = WGPUMipmapFilterMode_Linear;
    sdesc.lodMinClamp = 0.0f;
    sdesc.lodMaxClamp = 32.0f;
    sdesc.maxAnisotropy = 8;
    g_host.lin_samp = g_api.wgpuDeviceCreateSampler(g_host.device, &sdesc);
    if (!g_host.lin_samp) return -13;

    WGPUSamplerDescriptor sh_sdesc = WGPU_SAMPLER_DESCRIPTOR_INIT;
    sh_sdesc.addressModeU = WGPUAddressMode_ClampToEdge;
    sh_sdesc.addressModeV = WGPUAddressMode_ClampToEdge;
    sh_sdesc.addressModeW = WGPUAddressMode_ClampToEdge;
    sh_sdesc.magFilter = WGPUFilterMode_Linear;
    sh_sdesc.minFilter = WGPUFilterMode_Linear;
    sh_sdesc.mipmapFilter = WGPUMipmapFilterMode_Nearest;
    sh_sdesc.compare = WGPUCompareFunction_LessEqual;
    g_host.shadow_samp = g_api.wgpuDeviceCreateSampler(g_host.device, &sh_sdesc);
    if (!g_host.shadow_samp) return -17;

    WGPUVertexAttribute attrs[4] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  0 },
        { NULL, WGPUVertexFormat_Float32x4, 16, 1 },
        { NULL, WGPUVertexFormat_Float32x4, 32, 2 },
        { NULL, WGPUVertexFormat_Float32x4, 48, 3 }
    };
    WGPUVertexBufferLayout vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    vbl.stepMode = WGPUVertexStepMode_Vertex;
    vbl.arrayStride = 64;
    vbl.attributeCount = 4;
    vbl.attributes = attrs;

    /* 0. Directional 2048x2048 shadow map pipelines (opaque textured, masked cutout, opaque 3D) */
    WGPUDepthStencilState sh_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    sh_ds.format = WGPUTextureFormat_Depth32Float;
    sh_ds.depthWriteEnabled = WGPUOptionalBool_True;
    sh_ds.depthCompare = WGPUCompareFunction_Less;
    sh_ds.depthBias = 2;
    sh_ds.depthBiasSlopeScale = 1.75f;
    sh_ds.depthBiasClamp = 0.02f;

    WGPURenderPipelineDescriptor sht_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    sht_rpd.layout = g_host.shadow_pipe_layout;
    sht_rpd.vertex.module = g_host.shader; sht_rpd.vertex.entryPoint = sv("vs_shadow_tex_opaque");
    sht_rpd.vertex.bufferCount = 1; sht_rpd.vertex.buffers = &vbl;
    sht_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    sht_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    sht_rpd.primitive.cullMode = WGPUCullMode_None;
    sht_rpd.depthStencil = &sh_ds;
    sht_rpd.multisample.count = 1; sht_rpd.multisample.mask = 0xFFFFFFFFu;
    sht_rpd.fragment = NULL;
    g_host.shadow_tex_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sht_rpd);
    if (!g_host.shadow_tex_pipe) return -18;

    WGPUFragmentState shm_frag = WGPU_FRAGMENT_STATE_INIT;
    shm_frag.module = g_host.shader; shm_frag.entryPoint = sv("fs_shadow_masked");
    shm_frag.targetCount = 0; shm_frag.targets = NULL;
    WGPURenderPipelineDescriptor shm_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    shm_rpd.layout = g_host.shadow_tex_pipe_layout;
    shm_rpd.vertex.module = g_host.shader; shm_rpd.vertex.entryPoint = sv("vs_shadow_tex");
    shm_rpd.vertex.bufferCount = 1; shm_rpd.vertex.buffers = &vbl;
    shm_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    shm_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    shm_rpd.primitive.cullMode = WGPUCullMode_None;
    shm_rpd.depthStencil = &sh_ds;
    shm_rpd.multisample.count = 1; shm_rpd.multisample.mask = 0xFFFFFFFFu;
    shm_rpd.fragment = &shm_frag;
    g_host.shadow_tex_masked_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &shm_rpd);
    if (!g_host.shadow_tex_masked_pipe) return -19;

    WGPURenderPipelineDescriptor sho_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    sho_rpd.layout = g_host.shadow_pipe_layout;
    sho_rpd.vertex.module = g_host.shader; sho_rpd.vertex.entryPoint = sv("vs_shadow_opaque");
    sho_rpd.vertex.bufferCount = 1; sho_rpd.vertex.buffers = &vbl;
    sho_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    sho_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    sho_rpd.primitive.cullMode = WGPUCullMode_None;
    sho_rpd.depthStencil = &sh_ds;
    sho_rpd.multisample.count = 1; sho_rpd.multisample.mask = 0xFFFFFFFFu;
    sho_rpd.fragment = NULL;
    g_host.shadow_opaque_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sho_rpd);
    if (!g_host.shadow_opaque_pipe) return -20;

    /* 1. Sky dome pipeline */
    WGPUColorTargetState sky_ct = WGPU_COLOR_TARGET_STATE_INIT;
    sky_ct.format = WGPUTextureFormat_BGRA8Unorm;
    sky_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState sky_frag = WGPU_FRAGMENT_STATE_INIT;
    sky_frag.module = g_host.shader; sky_frag.entryPoint = sv("fs_sky");
    sky_frag.targetCount = 1; sky_frag.targets = &sky_ct;
    WGPUDepthStencilState sky_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    sky_ds.format = WGPUTextureFormat_Depth24Plus;
    sky_ds.depthWriteEnabled = WGPUOptionalBool_False;
    sky_ds.depthCompare = WGPUCompareFunction_Always;
    WGPURenderPipelineDescriptor sky_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    sky_rpd.layout = g_host.pipe_layout;
    sky_rpd.vertex.module = g_host.shader; sky_rpd.vertex.entryPoint = sv("vs_sky");
    sky_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    sky_rpd.primitive.cullMode = WGPUCullMode_None;
    sky_rpd.depthStencil = &sky_ds;
    sky_rpd.multisample.count = 1; sky_rpd.multisample.mask = 0xFFFFFFFFu;
    sky_rpd.fragment = &sky_frag;
    g_host.sky_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &sky_rpd);
    if (!g_host.sky_pipe) return -6;

    /* 2. Textured PBR pipeline (real cooked ARK Dodo skeletal mesh + beach sand) */
    WGPUColorTargetState tex_ct = WGPU_COLOR_TARGET_STATE_INIT;
    tex_ct.format = WGPUTextureFormat_BGRA8Unorm;
    tex_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState tex_frag = WGPU_FRAGMENT_STATE_INIT;
    tex_frag.module = g_host.shader; tex_frag.entryPoint = sv("fs_tex");
    tex_frag.targetCount = 1; tex_frag.targets = &tex_ct;
    WGPUDepthStencilState tex_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    tex_ds.format = WGPUTextureFormat_Depth24Plus;
    tex_ds.depthWriteEnabled = WGPUOptionalBool_True;
    tex_ds.depthCompare = WGPUCompareFunction_Less;
    WGPURenderPipelineDescriptor tex_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    tex_rpd.layout = g_host.tex_pipe_layout;
    tex_rpd.vertex.module = g_host.shader; tex_rpd.vertex.entryPoint = sv("vs_tex");
    tex_rpd.vertex.bufferCount = 1; tex_rpd.vertex.buffers = &vbl;
    tex_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    tex_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    tex_rpd.primitive.cullMode = WGPUCullMode_None;
    tex_rpd.depthStencil = &tex_ds;
    tex_rpd.multisample.count = 1; tex_rpd.multisample.mask = 0xFFFFFFFFu;
    tex_rpd.fragment = &tex_frag;
    g_host.tex_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &tex_rpd);
    if (!g_host.tex_pipe) return -14;

    /* 2b. Translucent textured PBR pipeline (depth-tested, depth-write-off, alpha blend) */
    WGPUBlendState trans_blend = {
        { WGPUBlendOperation_Add, WGPUBlendFactor_SrcAlpha, WGPUBlendFactor_OneMinusSrcAlpha },
        { WGPUBlendOperation_Add, WGPUBlendFactor_One, WGPUBlendFactor_OneMinusSrcAlpha }
    };
    WGPUColorTargetState trans_ct = WGPU_COLOR_TARGET_STATE_INIT;
    trans_ct.format = WGPUTextureFormat_BGRA8Unorm;
    trans_ct.blend = &trans_blend;
    trans_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState trans_frag = WGPU_FRAGMENT_STATE_INIT;
    trans_frag.module = g_host.shader; trans_frag.entryPoint = sv("fs_tex_translucent");
    trans_frag.targetCount = 1; trans_frag.targets = &trans_ct;
    WGPUDepthStencilState trans_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    trans_ds.format = WGPUTextureFormat_Depth24Plus;
    trans_ds.depthWriteEnabled = WGPUOptionalBool_False;
    trans_ds.depthCompare = WGPUCompareFunction_Less;
    WGPURenderPipelineDescriptor trans_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    trans_rpd.layout = g_host.tex_pipe_layout;
    trans_rpd.vertex.module = g_host.shader; trans_rpd.vertex.entryPoint = sv("vs_tex");
    trans_rpd.vertex.bufferCount = 1; trans_rpd.vertex.buffers = &vbl;
    trans_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    trans_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    trans_rpd.primitive.cullMode = WGPUCullMode_None;
    trans_rpd.depthStencil = &trans_ds;
    trans_rpd.multisample.count = 1; trans_rpd.multisample.mask = 0xFFFFFFFFu;
    trans_rpd.fragment = &trans_frag;
    g_host.tex_trans_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &trans_rpd);
    if (!g_host.tex_trans_pipe) return -15;

    /* 2c. Additive textured energy/hologram pipeline (depth-tested, depth-write-off, additive blend) */
    WGPUBlendState tadd_blend = {
        { WGPUBlendOperation_Add, WGPUBlendFactor_SrcAlpha, WGPUBlendFactor_One },
        { WGPUBlendOperation_Add, WGPUBlendFactor_One, WGPUBlendFactor_One }
    };
    WGPUColorTargetState tadd_ct = WGPU_COLOR_TARGET_STATE_INIT;
    tadd_ct.format = WGPUTextureFormat_BGRA8Unorm;
    tadd_ct.blend = &tadd_blend;
    tadd_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState tadd_frag = WGPU_FRAGMENT_STATE_INIT;
    tadd_frag.module = g_host.shader; tadd_frag.entryPoint = sv("fs_tex_additive");
    tadd_frag.targetCount = 1; tadd_frag.targets = &tadd_ct;
    WGPUDepthStencilState tadd_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    tadd_ds.format = WGPUTextureFormat_Depth24Plus;
    tadd_ds.depthWriteEnabled = WGPUOptionalBool_False;
    tadd_ds.depthCompare = WGPUCompareFunction_LessEqual;
    WGPURenderPipelineDescriptor tadd_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    tadd_rpd.layout = g_host.tex_pipe_layout;
    tadd_rpd.vertex.module = g_host.shader; tadd_rpd.vertex.entryPoint = sv("vs_tex");
    tadd_rpd.vertex.bufferCount = 1; tadd_rpd.vertex.buffers = &vbl;
    tadd_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    tadd_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    tadd_rpd.primitive.cullMode = WGPUCullMode_None;
    tadd_rpd.depthStencil = &tadd_ds;
    tadd_rpd.multisample.count = 1; tadd_rpd.multisample.mask = 0xFFFFFFFFu;
    tadd_rpd.fragment = &tadd_frag;
    g_host.tex_add_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &tadd_rpd);
    if (!g_host.tex_add_pipe) return -16;

    /* 3. Opaque lit 3D geometry pipeline (pedestal basalt rim + Stage 5 obsidian monoliths) */
    WGPUColorTargetState op_ct = WGPU_COLOR_TARGET_STATE_INIT;
    op_ct.format = WGPUTextureFormat_BGRA8Unorm;
    op_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState op_frag = WGPU_FRAGMENT_STATE_INIT;
    op_frag.module = g_host.shader; op_frag.entryPoint = sv("fs_opaque");
    op_frag.targetCount = 1; op_frag.targets = &op_ct;
    WGPUDepthStencilState op_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    op_ds.format = WGPUTextureFormat_Depth24Plus;
    op_ds.depthWriteEnabled = WGPUOptionalBool_True;
    op_ds.depthCompare = WGPUCompareFunction_Less;
    WGPURenderPipelineDescriptor op_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    op_rpd.layout = g_host.pipe_layout;
    op_rpd.vertex.module = g_host.shader; op_rpd.vertex.entryPoint = sv("vs_main");
    op_rpd.vertex.bufferCount = 1; op_rpd.vertex.buffers = &vbl;
    op_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    op_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    op_rpd.primitive.cullMode = WGPUCullMode_None;
    op_rpd.depthStencil = &op_ds;
    op_rpd.multisample.count = 1; op_rpd.multisample.mask = 0xFFFFFFFFu;
    op_rpd.fragment = &op_frag;
    g_host.opaque_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &op_rpd);
    if (!g_host.opaque_pipe) return -7;

    /* 4. Additive glowing 3D FX pipeline */
    WGPUBlendState add_blend = {
        { WGPUBlendOperation_Add, WGPUBlendFactor_SrcAlpha, WGPUBlendFactor_One },
        { WGPUBlendOperation_Add, WGPUBlendFactor_One, WGPUBlendFactor_One }
    };
    WGPUColorTargetState fx_ct = WGPU_COLOR_TARGET_STATE_INIT;
    fx_ct.format = WGPUTextureFormat_BGRA8Unorm;
    fx_ct.blend = &add_blend;
    fx_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState fx_frag = WGPU_FRAGMENT_STATE_INIT;
    fx_frag.module = g_host.shader; fx_frag.entryPoint = sv("fs_fx");
    fx_frag.targetCount = 1; fx_frag.targets = &fx_ct;
    WGPUDepthStencilState fx_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    fx_ds.format = WGPUTextureFormat_Depth24Plus;
    fx_ds.depthWriteEnabled = WGPUOptionalBool_False;
    fx_ds.depthCompare = WGPUCompareFunction_LessEqual;
    WGPURenderPipelineDescriptor fx_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    fx_rpd.layout = g_host.pipe_layout;
    fx_rpd.vertex.module = g_host.shader; fx_rpd.vertex.entryPoint = sv("vs_main");
    fx_rpd.vertex.bufferCount = 1; fx_rpd.vertex.buffers = &vbl;
    fx_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    fx_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    fx_rpd.primitive.cullMode = WGPUCullMode_None;
    fx_rpd.depthStencil = &fx_ds;
    fx_rpd.multisample.count = 1; fx_rpd.multisample.mask = 0xFFFFFFFFu;
    fx_rpd.fragment = &fx_frag;
    g_host.fx_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &fx_rpd);
    if (!g_host.fx_pipe) return -8;

    /* 5. Screen-space 2D GPU HUD strip pipeline (alpha-blended quads + crisp font atlas) */
    WGPUShaderSourceWGSL hud_wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    hud_wgsl.code = sv(HUD_WGSL);
    WGPUShaderModuleDescriptor hsmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    hsmd.nextInChain = &hud_wgsl.chain;
    g_host.hud_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &hsmd);
    if (!g_host.hud_shader) return -23;

    WGPUBindGroupLayoutEntry hud_entries[2];
    for (int i = 0; i < 2; i++) hud_entries[i] = (WGPUBindGroupLayoutEntry)WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    hud_entries[0].binding = 0;
    hud_entries[0].visibility = WGPUShaderStage_Fragment;
    hud_entries[0].texture.sampleType = WGPUTextureSampleType_Float;
    hud_entries[0].texture.viewDimension = WGPUTextureViewDimension_2D;
    hud_entries[1].binding = 1;
    hud_entries[1].visibility = WGPUShaderStage_Fragment;
    hud_entries[1].sampler.type = WGPUSamplerBindingType_Filtering;
    WGPUBindGroupLayoutDescriptor hbgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    hbgld.entryCount = 2; hbgld.entries = hud_entries;
    g_host.hud_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &hbgld);

    WGPUPipelineLayoutDescriptor hpld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    hpld.bindGroupLayoutCount = 1; hpld.bindGroupLayouts = &g_host.hud_bgl;
    g_host.hud_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &hpld);

    WGPUSamplerDescriptor hsdesc = WGPU_SAMPLER_DESCRIPTOR_INIT;
    hsdesc.addressModeU = WGPUAddressMode_ClampToEdge;
    hsdesc.addressModeV = WGPUAddressMode_ClampToEdge;
    hsdesc.addressModeW = WGPUAddressMode_ClampToEdge;
    hsdesc.magFilter = WGPUFilterMode_Nearest;
    hsdesc.minFilter = WGPUFilterMode_Nearest;
    hsdesc.mipmapFilter = WGPUMipmapFilterMode_Nearest;
    g_host.hud_samp = g_api.wgpuDeviceCreateSampler(g_host.device, &hsdesc);
    if (!g_host.hud_samp) return -24;

    WGPUVertexAttribute hud_attrs[2] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  0 },
        { NULL, WGPUVertexFormat_Float32x4, 16, 1 }
    };
    WGPUVertexBufferLayout hud_vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    hud_vbl.stepMode = WGPUVertexStepMode_Vertex;
    hud_vbl.arrayStride = 32;
    hud_vbl.attributeCount = 2;
    hud_vbl.attributes = hud_attrs;

    WGPUBlendState hud_blend = {
        { WGPUBlendOperation_Add, WGPUBlendFactor_SrcAlpha, WGPUBlendFactor_OneMinusSrcAlpha },
        { WGPUBlendOperation_Add, WGPUBlendFactor_One, WGPUBlendFactor_OneMinusSrcAlpha }
    };
    WGPUColorTargetState hud_ct = WGPU_COLOR_TARGET_STATE_INIT;
    hud_ct.format = WGPUTextureFormat_BGRA8Unorm;
    hud_ct.blend = &hud_blend;
    hud_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState hud_frag = WGPU_FRAGMENT_STATE_INIT;
    hud_frag.module = g_host.hud_shader; hud_frag.entryPoint = sv("fs_hud");
    hud_frag.targetCount = 1; hud_frag.targets = &hud_ct;
    WGPUDepthStencilState hud_ds = WGPU_DEPTH_STENCIL_STATE_INIT;
    hud_ds.format = WGPUTextureFormat_Depth24Plus;
    hud_ds.depthWriteEnabled = WGPUOptionalBool_False;
    hud_ds.depthCompare = WGPUCompareFunction_Always;
    WGPURenderPipelineDescriptor hud_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    hud_rpd.layout = g_host.hud_pipe_layout;
    hud_rpd.vertex.module = g_host.hud_shader; hud_rpd.vertex.entryPoint = sv("vs_hud");
    hud_rpd.vertex.bufferCount = 1; hud_rpd.vertex.buffers = &hud_vbl;
    hud_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    hud_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    hud_rpd.primitive.cullMode = WGPUCullMode_None;
    hud_rpd.depthStencil = &hud_ds;
    hud_rpd.multisample.count = 1; hud_rpd.multisample.mask = 0xFFFFFFFFu;
    hud_rpd.fragment = &hud_frag;
    g_host.hud_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &hud_rpd);
    if (!g_host.hud_pipe) return -25;

    static const uint8_t hud_white_px[4] = { 255, 255, 255, 255 };
    WGPUTextureDescriptor htd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    htd.size = (WGPUExtent3D){ 1, 1, 1 }; htd.mipLevelCount = 1; htd.sampleCount = 1;
    htd.dimension = WGPUTextureDimension_2D; htd.format = WGPUTextureFormat_RGBA8Unorm;
    htd.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
    g_host.hud_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &htd);
    if (g_host.hud_tex) {
        WGPUTexelCopyTextureInfo hdst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        hdst.texture = g_host.hud_tex; hdst.aspect = WGPUTextureAspect_All;
        WGPUTexelCopyBufferLayout hlay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
        hlay.bytesPerRow = 4; hlay.rowsPerImage = 1;
        WGPUExtent3D hext = { 1, 1, 1 };
        g_api.wgpuQueueWriteTexture(g_host.queue, &hdst, hud_white_px, 4, &hlay, &hext);
        g_host.hud_view = g_api.wgpuTextureCreateView(g_host.hud_tex, NULL);
        WGPUBindGroupEntry hbges[2];
        for (int i = 0; i < 2; i++) hbges[i] = (WGPUBindGroupEntry)WGPU_BIND_GROUP_ENTRY_INIT;
        hbges[0].binding = 0; hbges[0].textureView = g_host.hud_view;
        hbges[1].binding = 1; hbges[1].sampler = g_host.hud_samp;
        WGPUBindGroupDescriptor hbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
        hbgd.layout = g_host.hud_bgl; hbgd.entryCount = 2; hbgd.entries = hbges;
        g_host.hud_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &hbgd);
    }

    /* 6. Cooked UE4 UMG / Slate 2D UI pipeline (linear-filtered UTexture2D + SDF/G8 UFont atlases) */
    WGPUShaderSourceWGSL ui_wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    ui_wgsl.code = sv(UI_WGSL);
    WGPUShaderModuleDescriptor usmd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    usmd.nextInChain = &ui_wgsl.chain;
    g_host.ui_shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &usmd);
    if (!g_host.ui_shader) return -26;

    WGPUBindGroupLayoutEntry ui_entries[2];
    for (int i = 0; i < 2; i++) ui_entries[i] = (WGPUBindGroupLayoutEntry)WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    ui_entries[0].binding = 0;
    ui_entries[0].visibility = WGPUShaderStage_Fragment;
    ui_entries[0].texture.sampleType = WGPUTextureSampleType_Float;
    ui_entries[0].texture.viewDimension = WGPUTextureViewDimension_2D;
    ui_entries[1].binding = 1;
    ui_entries[1].visibility = WGPUShaderStage_Fragment;
    ui_entries[1].sampler.type = WGPUSamplerBindingType_Filtering;
    WGPUBindGroupLayoutDescriptor ubgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    ubgld.entryCount = 2; ubgld.entries = ui_entries;
    g_host.ui_bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &ubgld);

    WGPUPipelineLayoutDescriptor upld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    upld.bindGroupLayoutCount = 1; upld.bindGroupLayouts = &g_host.ui_bgl;
    g_host.ui_pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &upld);

    WGPUSamplerDescriptor usdesc = WGPU_SAMPLER_DESCRIPTOR_INIT;
    usdesc.addressModeU = WGPUAddressMode_ClampToEdge;
    usdesc.addressModeV = WGPUAddressMode_ClampToEdge;
    usdesc.addressModeW = WGPUAddressMode_ClampToEdge;
    usdesc.magFilter = WGPUFilterMode_Linear;
    usdesc.minFilter = WGPUFilterMode_Linear;
    usdesc.mipmapFilter = WGPUMipmapFilterMode_Linear;
    g_host.ui_samp_clamp = g_api.wgpuDeviceCreateSampler(g_host.device, &usdesc);
    usdesc.addressModeU = WGPUAddressMode_Repeat;
    usdesc.addressModeV = WGPUAddressMode_Repeat;
    g_host.ui_samp_repeat = g_api.wgpuDeviceCreateSampler(g_host.device, &usdesc);
    if (!g_host.ui_samp_clamp || !g_host.ui_samp_repeat) return -27;

    WGPUVertexAttribute ui_attrs[3] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  0 },
        { NULL, WGPUVertexFormat_Float32x4, 16, 1 },
        { NULL, WGPUVertexFormat_Float32x4, 32, 2 }
    };
    WGPUVertexBufferLayout ui_vbl = WGPU_VERTEX_BUFFER_LAYOUT_INIT;
    ui_vbl.stepMode = WGPUVertexStepMode_Vertex;
    ui_vbl.arrayStride = 48;
    ui_vbl.attributeCount = 3;
    ui_vbl.attributes = ui_attrs;

    WGPUBlendState ui_blend = {
        { WGPUBlendOperation_Add, WGPUBlendFactor_SrcAlpha, WGPUBlendFactor_OneMinusSrcAlpha },
        { WGPUBlendOperation_Add, WGPUBlendFactor_One, WGPUBlendFactor_OneMinusSrcAlpha }
    };
    WGPUColorTargetState ui_ct = WGPU_COLOR_TARGET_STATE_INIT;
    ui_ct.format = WGPUTextureFormat_BGRA8Unorm;
    ui_ct.blend = &ui_blend;
    ui_ct.writeMask = WGPUColorWriteMask_All;
    WGPUFragmentState ui_frag = WGPU_FRAGMENT_STATE_INIT;
    ui_frag.module = g_host.ui_shader; ui_frag.entryPoint = sv("fs_ui");
    ui_frag.targetCount = 1; ui_frag.targets = &ui_ct;
    WGPURenderPipelineDescriptor ui_rpd = WGPU_RENDER_PIPELINE_DESCRIPTOR_INIT;
    ui_rpd.layout = g_host.ui_pipe_layout;
    ui_rpd.vertex.module = g_host.ui_shader; ui_rpd.vertex.entryPoint = sv("vs_ui");
    ui_rpd.vertex.bufferCount = 1; ui_rpd.vertex.buffers = &ui_vbl;
    ui_rpd.primitive.topology = WGPUPrimitiveTopology_TriangleList;
    ui_rpd.primitive.frontFace = WGPUFrontFace_CCW;
    ui_rpd.primitive.cullMode = WGPUCullMode_None;
    ui_rpd.depthStencil = NULL;
    ui_rpd.multisample.count = 1; ui_rpd.multisample.mask = 0xFFFFFFFFu;
    ui_rpd.fragment = &ui_frag;
    g_host.ui_pipe = g_api.wgpuDeviceCreateRenderPipeline(g_host.device, &ui_rpd);
    if (!g_host.ui_pipe) return -28;

    WGPUBufferDescriptor ubd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ubd.size = STUDIO_UNIFORM_SIZE;
    ubd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.uniform_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);

    WGPUTextureDescriptor std_desc = WGPU_TEXTURE_DESCRIPTOR_INIT;
    std_desc.size = (WGPUExtent3D){ SHADOW_MAP_SIZE, SHADOW_MAP_SIZE, 1 };
    std_desc.mipLevelCount = 1; std_desc.sampleCount = 1;
    std_desc.dimension = WGPUTextureDimension_2D;
    std_desc.format = WGPUTextureFormat_Depth32Float;
    std_desc.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_TextureBinding;
    g_host.shadow_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &std_desc);
    if (!g_host.shadow_tex) return -21;
    g_host.shadow_view = g_api.wgpuTextureCreateView(g_host.shadow_tex, NULL);

    WGPUBindGroupEntry main_bges[3];
    for (int i = 0; i < 3; i++) main_bges[i] = (WGPUBindGroupEntry)WGPU_BIND_GROUP_ENTRY_INIT;
    main_bges[0].binding = 0; main_bges[0].buffer = g_host.uniform_buf; main_bges[0].size = STUDIO_UNIFORM_SIZE;
    main_bges[1].binding = 1; main_bges[1].textureView = g_host.shadow_view;
    main_bges[2].binding = 2; main_bges[2].sampler = g_host.shadow_samp;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.bgl; bgd.entryCount = 3; bgd.entries = main_bges;
    g_host.bind_group = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (!g_host.bind_group) return -9;

    WGPUBindGroupEntry sh_bge = WGPU_BIND_GROUP_ENTRY_INIT;
    sh_bge.binding = 0; sh_bge.buffer = g_host.uniform_buf; sh_bge.size = STUDIO_UNIFORM_SIZE;
    WGPUBindGroupDescriptor sbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    sbgd.layout = g_host.shadow_bgl; sbgd.entryCount = 1; sbgd.entries = &sh_bge;
    g_host.shadow_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &sbgd);
    if (!g_host.shadow_bg) return -22;

    WGPUTextureDescriptor ctd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    ctd.size = (WGPUExtent3D){ width, height, 1 }; ctd.mipLevelCount = 1; ctd.sampleCount = 1;
    ctd.dimension = WGPUTextureDimension_2D; ctd.format = WGPUTextureFormat_BGRA8Unorm;
    ctd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_CopySrc;
    g_host.color_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &ctd);
    g_host.color_view = g_api.wgpuTextureCreateView(g_host.color_tex, NULL);

    WGPUTextureDescriptor dtd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    dtd.size = (WGPUExtent3D){ width, height, 1 }; dtd.mipLevelCount = 1; dtd.sampleCount = 1;
    dtd.dimension = WGPUTextureDimension_2D; dtd.format = WGPUTextureFormat_Depth24Plus;
    dtd.usage = WGPUTextureUsage_RenderAttachment;
    g_host.depth_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &dtd);
    g_host.depth_view = g_api.wgpuTextureCreateView(g_host.depth_tex, NULL);

    g_host.readback_size = (uint64_t)align256(width * 4u) * (uint64_t)height;
    WGPUBufferDescriptor rbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    rbd.size = g_host.readback_size;
    rbd.usage = WGPUBufferUsage_CopyDst | WGPUBufferUsage_MapRead;
    g_host.readback_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &rbd);
    return 0;
}

static int32_t upload_mesh_buffers(
    WGPUBuffer *vbo, uint64_t *vcap,
    WGPUBuffer *ibo, uint64_t *icap,
    uint32_t *icount_out,
    const uint8_t *verts, size_t vlen,
    const uint8_t *inds, size_t ilen,
    uint32_t icount
) {
    if (!g_host.device) return -1;
    if (icount == 0 || vlen == 0 || ilen == 0) {
        *icount_out = 0;
        return 0;
    }
    if (!verts || !inds) return -1;
    uint64_t need_v = ((uint64_t)vlen + 3u) & ~3u;
    uint64_t need_i = ((uint64_t)ilen + 3u) & ~3u;
    if (!*vbo || need_v > *vcap) {
        if (*vbo) g_api.wgpuBufferRelease(*vbo);
        uint64_t alloc_v = need_v < 65536u ? 65536u : need_v * 2u;
        WGPUBufferDescriptor vbd = WGPU_BUFFER_DESCRIPTOR_INIT;
        vbd.size = alloc_v;
        vbd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
        *vbo = g_api.wgpuDeviceCreateBuffer(g_host.device, &vbd);
        *vcap = alloc_v;
    }
    if (!*ibo || need_i > *icap) {
        if (*ibo) g_api.wgpuBufferRelease(*ibo);
        uint64_t alloc_i = need_i < 32768u ? 32768u : need_i * 2u;
        WGPUBufferDescriptor ibd = WGPU_BUFFER_DESCRIPTOR_INIT;
        ibd.size = alloc_i;
        ibd.usage = WGPUBufferUsage_Index | WGPUBufferUsage_CopyDst;
        *ibo = g_api.wgpuDeviceCreateBuffer(g_host.device, &ibd);
        *icap = alloc_i;
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, *vbo, 0, verts, vlen);
    g_api.wgpuQueueWriteBuffer(g_host.queue, *ibo, 0, inds, ilen);
    *icount_out = icount;
    return 0;
}

int32_t studio_wgpu_upload_textured_material(
    uint32_t slot,
    const uint8_t *mat_uni, size_t mat_len,
    uint32_t diff_w, uint32_t diff_h, const uint8_t *diff_rgba, size_t diff_len,
    uint32_t mask_w, uint32_t mask_h, const uint8_t *mask_rgba, size_t mask_len,
    uint32_t nrm_w, uint32_t nrm_h, const uint8_t *nrm_rgba, size_t nrm_len,
    uint32_t surf_w, uint32_t surf_h, const uint8_t *surf_rgba, size_t surf_len,
    uint32_t blend_mode
) {
    if (!g_host.device || slot >= MAX_TEX_SLOTS || !mat_uni || mat_len < 160) return -1;
    TexturedSlot *s = &g_host.tex_slots[slot];
    if (s->mat_bg) { g_api.wgpuBindGroupRelease(s->mat_bg); s->mat_bg = NULL; }
    if (s->view_diff) { g_api.wgpuTextureViewRelease(s->view_diff); s->view_diff = NULL; }
    if (s->view_mask) { g_api.wgpuTextureViewRelease(s->view_mask); s->view_mask = NULL; }
    if (s->view_nrm) { g_api.wgpuTextureViewRelease(s->view_nrm); s->view_nrm = NULL; }
    if (s->view_surf) { g_api.wgpuTextureViewRelease(s->view_surf); s->view_surf = NULL; }
    if (s->tex_diff) { g_api.wgpuTextureRelease(s->tex_diff); s->tex_diff = NULL; }
    if (s->tex_mask) { g_api.wgpuTextureRelease(s->tex_mask); s->tex_mask = NULL; }
    if (s->tex_nrm) { g_api.wgpuTextureRelease(s->tex_nrm); s->tex_nrm = NULL; }
    if (s->tex_surf) { g_api.wgpuTextureRelease(s->tex_surf); s->tex_surf = NULL; }

    if (!s->mat_buf) {
        WGPUBufferDescriptor mbd = WGPU_BUFFER_DESCRIPTOR_INIT;
        mbd.size = 160;
        mbd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
        s->mat_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &mbd);
    }
    g_api.wgpuQueueWriteBuffer(g_host.queue, s->mat_buf, 0, mat_uni, 160);

    static const uint8_t flat_nrm[4] = { 128, 128, 255, 255 };
    s->tex_diff = upload_rgba_with_mips(diff_w, diff_h, diff_rgba, diff_len, 1, blend_mode == 1u);
    s->tex_mask = upload_rgba_with_mips(mask_w, mask_h, mask_rgba, mask_len, 0, 0);
    s->tex_nrm  = upload_rgba_with_mips(
        nrm_w > 0 ? nrm_w : 1, nrm_h > 0 ? nrm_h : 1,
        (nrm_rgba && nrm_len >= 4) ? nrm_rgba : flat_nrm,
        (nrm_rgba && nrm_len >= 4) ? nrm_len : 4, 0, 0
    );
    s->tex_surf = upload_rgba_with_mips(surf_w, surf_h, surf_rgba, surf_len, 0, 0);
    if (!s->tex_diff || !s->tex_mask || !s->tex_nrm || !s->tex_surf) return -2;

    s->view_diff = g_api.wgpuTextureCreateView(s->tex_diff, NULL);
    s->view_mask = g_api.wgpuTextureCreateView(s->tex_mask, NULL);
    s->view_nrm  = g_api.wgpuTextureCreateView(s->tex_nrm, NULL);
    s->view_surf = g_api.wgpuTextureCreateView(s->tex_surf, NULL);

    WGPUBindGroupEntry ents[6];
    for (int i = 0; i < 6; i++) ents[i] = (WGPUBindGroupEntry)WGPU_BIND_GROUP_ENTRY_INIT;
    ents[0].binding = 0; ents[0].buffer = s->mat_buf; ents[0].size = 160;
    ents[1].binding = 1; ents[1].textureView = s->view_diff;
    ents[2].binding = 2; ents[2].textureView = s->view_mask;
    ents[3].binding = 3; ents[3].textureView = s->view_nrm;
    ents[4].binding = 4; ents[4].textureView = s->view_surf;
    ents[5].binding = 5; ents[5].sampler = g_host.lin_samp;

    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.tex_bgl;
    bgd.entryCount = 6;
    bgd.entries = ents;
    s->mat_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (!s->mat_bg) return -3;
    s->blend_mode = blend_mode;
    s->active = 1;
    return 0;
}

int32_t studio_wgpu_update_material_uniform(uint32_t slot, const uint8_t *mat_uni, size_t mat_len) {
    if (!g_host.device || !g_host.queue || slot >= MAX_TEX_SLOTS || !mat_uni || mat_len < 160) return -1;
    TexturedSlot *s = &g_host.tex_slots[slot];
    if (!s->active || !s->mat_buf) return -2;
    g_api.wgpuQueueWriteBuffer(g_host.queue, s->mat_buf, 0, mat_uni, 160);
    return 0;
}

int32_t studio_wgpu_upload_textured_mesh(
    uint32_t slot,
    const uint8_t *verts, size_t vlen,
    const uint8_t *inds, size_t ilen,
    uint32_t icount
) {
    if (!g_host.device || slot >= MAX_TEX_SLOTS) return -1;
    TexturedSlot *s = &g_host.tex_slots[slot];
    return upload_mesh_buffers(
        &s->vbo, &s->vbo_cap,
        &s->ibo, &s->ibo_cap,
        &s->index_count,
        verts, vlen, inds, ilen, icount
    );
}

int32_t studio_wgpu_upload_opaque(const uint8_t *verts, size_t vlen, const uint8_t *inds, size_t ilen, uint32_t icount) {
    return upload_mesh_buffers(
        &g_host.opaque_vbo, &g_host.opaque_vbo_cap,
        &g_host.opaque_ibo, &g_host.opaque_ibo_cap,
        &g_host.opaque_index_count,
        verts, vlen, inds, ilen, icount
    );
}

int32_t studio_wgpu_upload_fx(const uint8_t *verts, size_t vlen, const uint8_t *inds, size_t ilen, uint32_t icount) {
    return upload_mesh_buffers(
        &g_host.fx_vbo, &g_host.fx_vbo_cap,
        &g_host.fx_ibo, &g_host.fx_ibo_cap,
        &g_host.fx_index_count,
        verts, vlen, inds, ilen, icount
    );
}

int32_t studio_wgpu_upload_hud_atlas(uint32_t w, uint32_t h, const uint8_t *rgba, size_t len) {
    if (!g_host.device || !rgba || w == 0 || h == 0 || len < (size_t)w * (size_t)h * 4u) return -1;
    if (g_host.hud_bg) { g_api.wgpuBindGroupRelease(g_host.hud_bg); g_host.hud_bg = NULL; }
    if (g_host.hud_view) { g_api.wgpuTextureViewRelease(g_host.hud_view); g_host.hud_view = NULL; }
    if (g_host.hud_tex) { g_api.wgpuTextureRelease(g_host.hud_tex); g_host.hud_tex = NULL; }

    WGPUTextureDescriptor htd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    htd.size = (WGPUExtent3D){ w, h, 1 }; htd.mipLevelCount = 1; htd.sampleCount = 1;
    htd.dimension = WGPUTextureDimension_2D; htd.format = WGPUTextureFormat_RGBA8Unorm;
    htd.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
    g_host.hud_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &htd);
    if (!g_host.hud_tex) return -2;

    WGPUTexelCopyTextureInfo hdst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    hdst.texture = g_host.hud_tex; hdst.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferLayout hlay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
    hlay.bytesPerRow = w * 4u; hlay.rowsPerImage = h;
    WGPUExtent3D hext = { w, h, 1 };
    g_api.wgpuQueueWriteTexture(g_host.queue, &hdst, rgba, (size_t)w * (size_t)h * 4u, &hlay, &hext);

    g_host.hud_view = g_api.wgpuTextureCreateView(g_host.hud_tex, NULL);
    WGPUBindGroupEntry hbges[2];
    for (int i = 0; i < 2; i++) hbges[i] = (WGPUBindGroupEntry)WGPU_BIND_GROUP_ENTRY_INIT;
    hbges[0].binding = 0; hbges[0].textureView = g_host.hud_view;
    hbges[1].binding = 1; hbges[1].sampler = g_host.hud_samp;
    WGPUBindGroupDescriptor hbgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    hbgd.layout = g_host.hud_bgl; hbgd.entryCount = 2; hbgd.entries = hbges;
    g_host.hud_bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &hbgd);
    return g_host.hud_bg ? 0 : -3;
}

int32_t studio_wgpu_upload_hud(const uint8_t *verts, size_t vlen, const uint8_t *inds, size_t ilen, uint32_t icount) {
    return upload_mesh_buffers(
        &g_host.hud_vbo, &g_host.hud_vbo_cap,
        &g_host.hud_ibo, &g_host.hud_ibo_cap,
        &g_host.hud_index_count,
        verts, vlen, inds, ilen, icount
    );
}

int32_t studio_wgpu_ui_upload_tex(uint32_t slot, uint32_t w, uint32_t h, const uint8_t *rgba, size_t len, uint32_t repeat_uv) {
    if (!g_host.device || slot >= MAX_UI_TEXTURES || !rgba || w == 0 || h == 0 || len < (size_t)w * (size_t)h * 4u) return -1;
    UiTexSlot *s = &g_host.ui_textures[slot];
    release_ui_tex_slot(s);

    WGPUTextureDescriptor td = WGPU_TEXTURE_DESCRIPTOR_INIT;
    td.size = (WGPUExtent3D){ w, h, 1 }; td.mipLevelCount = 1; td.sampleCount = 1;
    td.dimension = WGPUTextureDimension_2D; td.format = WGPUTextureFormat_RGBA8Unorm;
    td.usage = WGPUTextureUsage_TextureBinding | WGPUTextureUsage_CopyDst;
    s->tex = g_api.wgpuDeviceCreateTexture(g_host.device, &td);
    if (!s->tex) return -2;

    WGPUTexelCopyTextureInfo dst = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    dst.texture = s->tex; dst.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferLayout lay = WGPU_TEXEL_COPY_BUFFER_LAYOUT_INIT;
    lay.bytesPerRow = w * 4u; lay.rowsPerImage = h;
    WGPUExtent3D ext = { w, h, 1 };
    g_api.wgpuQueueWriteTexture(g_host.queue, &dst, rgba, (size_t)w * (size_t)h * 4u, &lay, &ext);

    s->view = g_api.wgpuTextureCreateView(s->tex, NULL);
    WGPUBindGroupEntry bges[2];
    for (int i = 0; i < 2; i++) bges[i] = (WGPUBindGroupEntry)WGPU_BIND_GROUP_ENTRY_INIT;
    bges[0].binding = 0; bges[0].textureView = s->view;
    bges[1].binding = 1; bges[1].sampler = repeat_uv ? g_host.ui_samp_repeat : g_host.ui_samp_clamp;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.ui_bgl; bgd.entryCount = 2; bgd.entries = bges;
    s->bg = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (!s->bg) return -3;
    s->active = 1;
    return 0;
}

int32_t studio_wgpu_ui_add_batch(uint32_t tex_slot, const uint8_t *verts, size_t vlen, const uint8_t *inds, size_t ilen, uint32_t icount) {
    if (!g_host.device || tex_slot >= MAX_UI_TEXTURES || g_host.ui_batch_count >= MAX_UI_BATCHES) return -1;
    if (icount == 0) return 0;
    UiBatch *b = &g_host.ui_batches[g_host.ui_batch_count];
    int32_t rc = upload_mesh_buffers(
        &b->vbo, &b->vbo_cap,
        &b->ibo, &b->ibo_cap,
        &b->index_count,
        verts, vlen, inds, ilen, icount
    );
    if (rc != 0) return rc;
    b->tex_slot = tex_slot;
    g_host.ui_batch_count++;
    return 0;
}

int32_t studio_wgpu_ui_render_frame(float bg_r, float bg_g, float bg_b, float bg_a, uint8_t *out_bgra, size_t out_len, uint32_t bpr) {
    if (!g_host.device || !g_host.ui_pipe || !g_host.color_view || !out_bgra || (uint64_t)out_len < g_host.readback_size) return -1;
    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = g_host.color_view; ca.depthSlice = WGPU_DEPTH_SLICE_UNDEFINED;
    ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    ca.clearValue = (WGPUColor){ (double)bg_r, (double)bg_g, (double)bg_b, (double)bg_a };
    WGPURenderPassDescriptor rp = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rp.colorAttachmentCount = 1; rp.colorAttachments = &ca; rp.depthStencilAttachment = NULL;

    WGPURenderPassEncoder pass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rp);
    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.ui_pipe);
    for (uint32_t i = 0; i < g_host.ui_batch_count; i++) {
        UiBatch *b = &g_host.ui_batches[i];
        if (b->index_count == 0 || !b->vbo || !b->ibo || b->tex_slot >= MAX_UI_TEXTURES) continue;
        UiTexSlot *t = &g_host.ui_textures[b->tex_slot];
        if (!t->active || !t->bg) continue;
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, t->bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, b->vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, b->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, b->index_count, 1, 0, 0, 0);
    }
    g_api.wgpuRenderPassEncoderEnd(pass);
    g_api.wgpuRenderPassEncoderRelease(pass);

    WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
    src.texture = g_host.color_tex; src.aspect = WGPUTextureAspect_All;
    WGPUTexelCopyBufferInfo dst = WGPU_TEXEL_COPY_BUFFER_INFO_INIT;
    dst.buffer = g_host.readback_buf;
    dst.layout.bytesPerRow = bpr;
    dst.layout.rowsPerImage = g_host.height;
    WGPUExtent3D ext = { g_host.width, g_host.height, 1 };
    g_api.wgpuCommandEncoderCopyTextureToBuffer(enc, &src, &dst, &ext);

    WGPUCommandBuffer cmd = g_api.wgpuCommandEncoderFinish(enc, NULL);
    g_api.wgpuCommandEncoderRelease(enc);
    g_api.wgpuQueueSubmit(g_host.queue, 1, &cmd);
    g_api.wgpuCommandBufferRelease(cmd);

    MapReq mreq = { -1, 0 };
    WGPUBufferMapCallbackInfo mcb = WGPU_BUFFER_MAP_CALLBACK_INFO_INIT;
    mcb.mode = WGPUCallbackMode_AllowSpontaneous; mcb.callback = on_map; mcb.userdata1 = &mreq;
    g_api.wgpuBufferMapAsync(g_host.readback_buf, WGPUMapMode_Read, 0, (size_t)g_host.readback_size, mcb);
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    if (!mreq.done || mreq.status != 0) return -3;
    const void *mapped = g_api.wgpuBufferGetConstMappedRange(g_host.readback_buf, 0, (size_t)g_host.readback_size);
    if (!mapped) { g_api.wgpuBufferUnmap(g_host.readback_buf); return -4; }
    memcpy(out_bgra, mapped, (size_t)g_host.readback_size);
    g_api.wgpuBufferUnmap(g_host.readback_buf);
    return 0;
}

static int32_t encode_and_submit(WGPUTextureView view, const uint8_t *uni, size_t ulen, int do_readback, uint32_t bpr) {
    if (!g_host.device || !g_host.bind_group || !g_host.shadow_bg || ulen < STUDIO_UNIFORM_SIZE) return -1;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.uniform_buf, 0, uni, STUDIO_UNIFORM_SIZE);

    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);

    /* 0. Directional 2048x2048 Shadow Map Pass (depth-only from sun light_vp; skip slot 0 ground disc) */
    WGPURenderPassDepthStencilAttachment sh_da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    sh_da.view = g_host.shadow_view;
    sh_da.depthLoadOp = WGPULoadOp_Clear;
    sh_da.depthStoreOp = WGPUStoreOp_Store;
    sh_da.depthClearValue = 1.0f;
    WGPURenderPassDescriptor sh_rp = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    sh_rp.colorAttachmentCount = 0;
    sh_rp.colorAttachments = NULL;
    sh_rp.depthStencilAttachment = &sh_da;
    WGPURenderPassEncoder sh_pass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &sh_rp);
    int bound_sh_opaque_tex = 0;
    for (int i = 1; i < MAX_TEX_SLOTS; i++) {
        TexturedSlot *s = &g_host.tex_slots[i];
        if (s->active && s->blend_mode == 0u && s->index_count > 0 && s->vbo && s->ibo) {
            if (!bound_sh_opaque_tex) {
                g_api.wgpuRenderPassEncoderSetPipeline(sh_pass, g_host.shadow_tex_pipe);
                g_api.wgpuRenderPassEncoderSetBindGroup(sh_pass, 0, g_host.shadow_bg, 0, NULL);
                bound_sh_opaque_tex = 1;
            }
            g_api.wgpuRenderPassEncoderSetVertexBuffer(sh_pass, 0, s->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(sh_pass, s->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(sh_pass, s->index_count, 1, 0, 0, 0);
        }
    }
    int bound_sh_masked = 0;
    for (int i = 1; i < MAX_TEX_SLOTS; i++) {
        TexturedSlot *s = &g_host.tex_slots[i];
        if (s->active && s->blend_mode == 1u && s->mat_bg && s->index_count > 0 && s->vbo && s->ibo) {
            if (!bound_sh_masked) {
                g_api.wgpuRenderPassEncoderSetPipeline(sh_pass, g_host.shadow_tex_masked_pipe);
                g_api.wgpuRenderPassEncoderSetBindGroup(sh_pass, 0, g_host.shadow_bg, 0, NULL);
                bound_sh_masked = 1;
            }
            g_api.wgpuRenderPassEncoderSetBindGroup(sh_pass, 1, s->mat_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(sh_pass, 0, s->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(sh_pass, s->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(sh_pass, s->index_count, 1, 0, 0, 0);
        }
    }
    if (g_host.opaque_index_count > 0 && g_host.opaque_vbo && g_host.opaque_ibo) {
        g_api.wgpuRenderPassEncoderSetPipeline(sh_pass, g_host.shadow_opaque_pipe);
        g_api.wgpuRenderPassEncoderSetBindGroup(sh_pass, 0, g_host.shadow_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(sh_pass, 0, g_host.opaque_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(sh_pass, g_host.opaque_ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(sh_pass, g_host.opaque_index_count, 1, 0, 0, 0);
    }
    g_api.wgpuRenderPassEncoderEnd(sh_pass);
    g_api.wgpuRenderPassEncoderRelease(sh_pass);

    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = view; ca.depthSlice = WGPU_DEPTH_SLICE_UNDEFINED;
    ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    ca.clearValue = (WGPUColor){ 0.12, 0.24, 0.42, 1.0 };

    WGPURenderPassDepthStencilAttachment da = WGPU_RENDER_PASS_DEPTH_STENCIL_ATTACHMENT_INIT;
    da.view = g_host.depth_view;
    da.depthLoadOp = WGPULoadOp_Clear;
    da.depthStoreOp = WGPUStoreOp_Store;
    da.depthClearValue = 1.0f;

    WGPURenderPassDescriptor rp = WGPU_RENDER_PASS_DESCRIPTOR_INIT;
    rp.colorAttachmentCount = 1; rp.colorAttachments = &ca; rp.depthStencilAttachment = &da;

    WGPURenderPassEncoder pass = g_api.wgpuCommandEncoderBeginRenderPass(enc, &rp);

    /* 1. Sky dome */
    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.sky_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
    g_api.wgpuRenderPassEncoderDraw(pass, 3, 1, 0, 0);

    /* 2. Opaque & Masked textured PBR meshes (depth write ON) */
    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.tex_pipe);
    g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
    for (int i = 0; i < MAX_TEX_SLOTS; i++) {
        TexturedSlot *s = &g_host.tex_slots[i];
        if (s->active && s->blend_mode <= 1u && s->mat_bg && s->index_count > 0 && s->vbo && s->ibo) {
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, s->mat_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, s->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, s->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, s->index_count, 1, 0, 0, 0);
        }
    }

    /* 3. Opaque lit 3D meshes (pedestal rim + obsidian monolith blades) */
    if (g_host.opaque_index_count > 0 && g_host.opaque_vbo && g_host.opaque_ibo) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.opaque_pipe);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, g_host.opaque_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, g_host.opaque_ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, g_host.opaque_index_count, 1, 0, 0, 0);
    }

    /* 4. Translucent textured meshes (sorted after opaque, depth-tested, depth-write OFF, alpha blend) */
    int has_trans = 0;
    for (int i = 0; i < MAX_TEX_SLOTS; i++) {
        TexturedSlot *s = &g_host.tex_slots[i];
        if (s->active && s->blend_mode == 2u && s->mat_bg && s->index_count > 0 && s->vbo && s->ibo) {
            if (!has_trans) {
                g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.tex_trans_pipe);
                g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
                has_trans = 1;
            }
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, s->mat_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, s->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, s->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, s->index_count, 1, 0, 0, 0);
        }
    }

    /* 5. Additive textured meshes (Tek energy shields, holograms; depth-tested, depth-write OFF, additive) */
    int has_tadd = 0;
    for (int i = 0; i < MAX_TEX_SLOTS; i++) {
        TexturedSlot *s = &g_host.tex_slots[i];
        if (s->active && s->blend_mode == 3u && s->mat_bg && s->index_count > 0 && s->vbo && s->ibo) {
            if (!has_tadd) {
                g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.tex_add_pipe);
                g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
                has_tadd = 1;
            }
            g_api.wgpuRenderPassEncoderSetBindGroup(pass, 1, s->mat_bg, 0, NULL);
            g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, s->vbo, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, s->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
            g_api.wgpuRenderPassEncoderDrawIndexed(pass, s->index_count, 1, 0, 0, 0);
        }
    }

    /* 6. Additive glowing 3D rune / pillars / energy ribbons / timeline sparks */
    if (g_host.fx_index_count > 0 && g_host.fx_vbo && g_host.fx_ibo) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.fx_pipe);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, g_host.fx_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, g_host.fx_ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, g_host.fx_index_count, 1, 0, 0, 0);
    }

    /* 7. Screen-space 2D GPU Studio HUD strip (active only when hud_index_count > 0) */
    if (g_host.hud_index_count > 0 && g_host.hud_vbo && g_host.hud_ibo && g_host.hud_bg) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.hud_pipe);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.hud_bg, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, g_host.hud_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, g_host.hud_ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, g_host.hud_index_count, 1, 0, 0, 0);
    }

    g_api.wgpuRenderPassEncoderEnd(pass);
    g_api.wgpuRenderPassEncoderRelease(pass);

    if (do_readback) {
        WGPUTexelCopyTextureInfo src = WGPU_TEXEL_COPY_TEXTURE_INFO_INIT;
        src.texture = g_host.color_tex; src.aspect = WGPUTextureAspect_All;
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

int32_t studio_wgpu_render_only(const uint8_t *uni, size_t ulen) {
    int32_t rc = encode_and_submit(g_host.color_view, uni, ulen, 0, 0);
    if (rc != 0) return rc;
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    return 0;
}

int32_t studio_wgpu_render_frame(const uint8_t *uni, size_t ulen, uint8_t *out_bgra, size_t out_len, uint32_t bpr) {
    if (!out_bgra || (uint64_t)out_len < g_host.readback_size) return -2;
    int32_t rc = encode_and_submit(g_host.color_view, uni, ulen, 1, bpr);
    if (rc != 0) return rc;
    MapReq mreq = { -1, 0 };
    WGPUBufferMapCallbackInfo mcb = WGPU_BUFFER_MAP_CALLBACK_INFO_INIT;
    mcb.mode = WGPUCallbackMode_AllowSpontaneous; mcb.callback = on_map; mcb.userdata1 = &mreq;
    g_api.wgpuBufferMapAsync(g_host.readback_buf, WGPUMapMode_Read, 0, (size_t)g_host.readback_size, mcb);
    g_api.wgpuDevicePoll(g_host.device, WGPU_TRUE, NULL);
    if (!mreq.done || mreq.status != 0) return -3;
    const void *mapped = g_api.wgpuBufferGetConstMappedRange(g_host.readback_buf, 0, (size_t)g_host.readback_size);
    if (!mapped) { g_api.wgpuBufferUnmap(g_host.readback_buf); return -4; }
    memcpy(out_bgra, mapped, (size_t)g_host.readback_size);
    g_api.wgpuBufferUnmap(g_host.readback_buf);
    return 0;
}

int32_t studio_wgpu_attach_window_xlib(uint64_t display_ptr, uint64_t window_id) {
    if (!g_host.instance || !g_host.device || !display_ptr || !window_id) return -1;
    if (g_host.surface) g_api.wgpuSurfaceRelease(g_host.surface);
    WGPUSurfaceSourceXlibWindow xsrc = WGPU_SURFACE_SOURCE_XLIB_WINDOW_INIT;
    xsrc.display = (void *)(uintptr_t)display_ptr; xsrc.window = window_id;
    WGPUSurfaceDescriptor sdesc = WGPU_SURFACE_DESCRIPTOR_INIT;
    sdesc.nextInChain = &xsrc.chain;
    g_host.surface = g_api.wgpuInstanceCreateSurface(g_host.instance, &sdesc);
    if (!g_host.surface) return -2;
    WGPUSurfaceConfiguration cfg = WGPU_SURFACE_CONFIGURATION_INIT;
    cfg.device = g_host.device; cfg.format = WGPUTextureFormat_BGRA8Unorm;
    cfg.usage = WGPUTextureUsage_RenderAttachment; cfg.width = g_host.width; cfg.height = g_host.height;
    cfg.presentMode = WGPUPresentMode_Fifo; cfg.alphaMode = WGPUCompositeAlphaMode_Opaque;
    g_api.wgpuSurfaceConfigure(g_host.surface, &cfg);
    return 0;
}

int32_t studio_wgpu_attach_window_win32(uint64_t hinstance, uint64_t hwnd) {
    if (!g_host.instance || !g_host.device || !hwnd) return -1;
    if (g_host.surface) g_api.wgpuSurfaceRelease(g_host.surface);
    WGPUSurfaceSourceWindowsHWND wsrc = WGPU_SURFACE_SOURCE_WINDOWS_HWND_INIT;
    wsrc.hinstance = (void *)(uintptr_t)hinstance; wsrc.hwnd = (void *)(uintptr_t)hwnd;
    WGPUSurfaceDescriptor sdesc = WGPU_SURFACE_DESCRIPTOR_INIT;
    sdesc.nextInChain = &wsrc.chain;
    g_host.surface = g_api.wgpuInstanceCreateSurface(g_host.instance, &sdesc);
    if (!g_host.surface) return -2;
    WGPUSurfaceConfiguration cfg = WGPU_SURFACE_CONFIGURATION_INIT;
    cfg.device = g_host.device; cfg.format = WGPUTextureFormat_BGRA8Unorm;
    cfg.usage = WGPUTextureUsage_RenderAttachment; cfg.width = g_host.width; cfg.height = g_host.height;
    cfg.presentMode = WGPUPresentMode_Fifo; cfg.alphaMode = WGPUCompositeAlphaMode_Opaque;
    g_api.wgpuSurfaceConfigure(g_host.surface, &cfg);
    return 0;
}

int32_t studio_wgpu_present_window(const uint8_t *uni, size_t ulen) {
    if (!g_host.surface) return -1;
    WGPUSurfaceTexture st = WGPU_SURFACE_TEXTURE_INIT;
    g_api.wgpuSurfaceGetCurrentTexture(g_host.surface, &st);
    if (!st.texture) return -2;
    WGPUTextureView view = g_api.wgpuTextureCreateView(st.texture, NULL);
    int32_t rc = encode_and_submit(view, uni, ulen, 0, 0);
    g_api.wgpuTextureViewRelease(view);
    if (rc == 0) g_api.wgpuSurfacePresent(g_host.surface);
    g_api.wgpuTextureRelease(st.texture);
    return rc;
}

int32_t studio_wgpu_resize(uint32_t width, uint32_t height) {
    if (!g_host.device || width == 0 || height == 0) return -1;
    if (width == g_host.width && height == g_host.height) return 0;
    g_host.width = width;
    g_host.height = height;

    if (g_host.color_view) { g_api.wgpuTextureViewRelease(g_host.color_view); g_host.color_view = NULL; }
    if (g_host.color_tex) { g_api.wgpuTextureRelease(g_host.color_tex); g_host.color_tex = NULL; }
    if (g_host.depth_view) { g_api.wgpuTextureViewRelease(g_host.depth_view); g_host.depth_view = NULL; }
    if (g_host.depth_tex) { g_api.wgpuTextureRelease(g_host.depth_tex); g_host.depth_tex = NULL; }
    if (g_host.readback_buf) { g_api.wgpuBufferRelease(g_host.readback_buf); g_host.readback_buf = NULL; }

    WGPUTextureDescriptor ctd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    ctd.size = (WGPUExtent3D){ width, height, 1 }; ctd.mipLevelCount = 1; ctd.sampleCount = 1;
    ctd.dimension = WGPUTextureDimension_2D; ctd.format = WGPUTextureFormat_BGRA8Unorm;
    ctd.usage = WGPUTextureUsage_RenderAttachment | WGPUTextureUsage_CopySrc;
    g_host.color_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &ctd);
    g_host.color_view = g_api.wgpuTextureCreateView(g_host.color_tex, NULL);

    WGPUTextureDescriptor dtd = WGPU_TEXTURE_DESCRIPTOR_INIT;
    dtd.size = (WGPUExtent3D){ width, height, 1 }; dtd.mipLevelCount = 1; dtd.sampleCount = 1;
    dtd.dimension = WGPUTextureDimension_2D; dtd.format = WGPUTextureFormat_Depth24Plus;
    dtd.usage = WGPUTextureUsage_RenderAttachment;
    g_host.depth_tex = g_api.wgpuDeviceCreateTexture(g_host.device, &dtd);
    g_host.depth_view = g_api.wgpuTextureCreateView(g_host.depth_tex, NULL);

    g_host.readback_size = (uint64_t)align256(width * 4u) * (uint64_t)height;
    WGPUBufferDescriptor rbd = WGPU_BUFFER_DESCRIPTOR_INIT;
    rbd.size = g_host.readback_size;
    rbd.usage = WGPUBufferUsage_CopyDst | WGPUBufferUsage_MapRead;
    g_host.readback_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &rbd);

    if (g_host.surface) {
        WGPUSurfaceConfiguration cfg = WGPU_SURFACE_CONFIGURATION_INIT;
        cfg.device = g_host.device; cfg.format = WGPUTextureFormat_BGRA8Unorm;
        cfg.usage = WGPUTextureUsage_RenderAttachment; cfg.width = g_host.width; cfg.height = g_host.height;
        cfg.presentMode = WGPUPresentMode_Fifo; cfg.alphaMode = WGPUCompositeAlphaMode_Opaque;
        g_api.wgpuSurfaceConfigure(g_host.surface, &cfg);
    }
    return 0;
}

uint64_t studio_wgpu_adapter_name(uint8_t *out, size_t out_len) {
    size_t n = strlen(g_host.adapter_name);
    if (!out || out_len == 0) return (uint64_t)n;
    if (n > out_len) n = out_len;
    memcpy(out, g_host.adapter_name, n);
    return (uint64_t)n;
}

/* Thin C11 wgpu-native v29 dynamic-load shim for OpenARK Blood Mod Studio 3D Viewport.
 * Dynamically loads libwgpu_native.so / wgpu_native.dll (no system -dev packages needed),
 * exposing 3 render pipelines in one pass:
 *   1. Atmospheric coastal-twilight sky dome (fullscreen triangle, inv_vp ray)
 *   2. Depth-buffered PBR-lite lit 3D opaque geometry (Dodo, pedestal + grid, monolith blades)
 *   3. Depth-tested additive 3D FX (carved Stage 1-5 ground rune, light pillars, halo, ribbons, sparks)
 * Supports headless 1080p BGRA readback, zero-readback GPU throughput benchmarking,
 * and Xlib/Win32 desktop window surface presentation hooks. */
#define WGPU_SKIP_DECLARATIONS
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
    X(DeviceCreateBindGroup, wgpuDeviceCreateBindGroup) \
    X(DeviceCreateCommandEncoder, wgpuDeviceCreateCommandEncoder) \
    X(DeviceRelease, wgpuDeviceRelease) \
    X(QueueWriteBuffer, wgpuQueueWriteBuffer) \
    X(QueueSubmit, wgpuQueueSubmit) \
    X(QueueRelease, wgpuQueueRelease) \
    X(TextureCreateView, wgpuTextureCreateView) \
    X(TextureRelease, wgpuTextureRelease) \
    X(TextureViewRelease, wgpuTextureViewRelease) \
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
    "};\n"
    "@group(0) @binding(0) var<uniform> u: StudioUniforms;\n"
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
    "struct SkyOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) ndc: vec2<f32>,\n"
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
    "  let elev = dir.y + 0.12;\n"
    "  let up = clamp(elev, 0.0, 1.0);\n"
    "  let zenith = u.sky_zenith.rgb;\n"
    "  let horizon = vec3<f32>(0.11, 0.13, 0.22);\n"
    "  let warm_glow = vec3<f32>(0.42, 0.20, 0.08);\n"
    "  var col = mix(horizon, zenith, pow(up, 0.62));\n"
    "  let band = exp(-abs(elev) * 11.0);\n"
    "  col = col + warm_glow * band * 0.55;\n"
    "  let deep = vec3<f32>(0.014, 0.022, 0.044);\n"
    "  let sea_col = mix(horizon * 0.62, deep, clamp(-elev * 4.0, 0.0, 1.0));\n"
    "  let sea_t = smoothstep(-0.025, 0.035, elev);\n"
    "  var sky_col = col;\n"
    "  if (elev > 0.002) {\n"
    "    let cuv = dir.xz / (elev + 0.16) * 1.45 + vec2<f32>(u.cam_pos_time.w * 0.015, 0.0);\n"
    "    let cl = smoothstep(0.45, 0.78, fbm(cuv));\n"
    "    let sdot_c = max(dot(dir, normalize(u.sun_dir_int.xyz)), 0.0);\n"
    "    let ccol = mix(vec3<f32>(0.10, 0.13, 0.22), vec3<f32>(0.78, 0.46, 0.22), pow(sdot_c, 1.6));\n"
    "    sky_col = mix(sky_col, ccol, cl * smoothstep(0.005, 0.12, elev) * 0.65);\n"
    "  }\n"
    "  col = mix(sea_col, sky_col, sea_t);\n"
    "  let sdot = max(dot(dir, normalize(u.sun_dir_int.xyz)), 0.0);\n"
    "  col = col + u.sun_color_exp.rgb * (pow(sdot, 14.0) * 0.18 + pow(sdot, 180.0) * 1.1);\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(col * u.sun_color_exp.w)), 1.0);\n"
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
    "\n"
    "@fragment fn fs_opaque(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let to_eye = normalize(u.cam_pos_time.xyz - f.world_pos);\n"
    "  var N = normalize(f.normal);\n"
    "  if (dot(N, to_eye) < -0.1) { N = -N; }\n"
    "  var albedo = f.color.rgb;\n"
    "  var rough = clamp(f.rough_metal.x, 0.06, 0.98);\n"
    "  let metal = clamp(f.rough_metal.y, 0.0, 1.0);\n"
    "  var em = f.emissive_tag.rgb;\n"
    "  if (f.emissive_tag.w > 0.5) {\n"
    "    // Studio pedestal volcanic-sand micro-detail + concentric & Cartesian grid + Dodo contact shadow\n"
    "    let xz = f.world_pos.xz;\n"
    "    let r = length(xz);\n"
    "    let grain = fbm(xz * 3.8);\n"
    "    let fine = vnoise(xz * 22.0);\n"
    "    albedo = albedo * (0.84 + 0.24 * grain + 0.08 * fine);\n"
    "    // Subtle architectural studio grid lines\n"
    "    let gx = abs(fract(xz.x + 0.5) - 0.5);\n"
    "    let gz = abs(fract(xz.y + 0.5) - 0.5);\n"
    "    let gline = 1.0 - smoothstep(0.008, 0.022, min(gx, gz));\n"
    "    let ring_r = abs(fract(r * 0.5) - 0.5);\n"
    "    let rline = 1.0 - smoothstep(0.006, 0.018, ring_r);\n"
    "    let grid_mask = clamp(max(gline * 0.45, rline * 0.55), 0.0, 1.0) * smoothstep(5.4, 2.0, r);\n"
    "    albedo = mix(albedo, vec3<f32>(0.09, 0.11, 0.15), grid_mask * 0.55);\n"
    "    // Carved dark scorch ring beneath the rune\n"
    "    let scorch = exp(-pow(r / max(u.rune_params.x * 0.92, 0.5), 2.0) * 1.45) * u.dodo_shadow.w;\n"
    "    albedo = albedo * (1.0 - scorch * 0.68);\n"
    "    // Soft contact shadow directly under the Dodo (shrinks & fades as Dodo hops)\n"
    "    let sd = length(xz - u.dodo_shadow.xy);\n"
    "    let hop = max(u.dodo_shadow.z, 0.0);\n"
    "    let srad = 0.62 + hop * 0.35;\n"
    "    let sstr = 0.72 / (1.0 + hop * 1.6);\n"
    "    let csh = smoothstep(srad, 0.08, sd) * sstr;\n"
    "    albedo = albedo * (1.0 - csh);\n"
    "    // Subtle warm molten glow bleeding into sand right under rune rings\n"
    "    let glow_bleed = exp(-pow(r / max(u.rune_params.x * 1.02, 0.5), 2.0) * 1.35) * u.point_col_int.w * 0.045;\n"
    "    em = em + u.point_col_int.rgb * glow_bleed;\n"
    "  }\n"
    "  // Key directional sunlight + GGX-style specular\n"
    "  let sun_dir = normalize(u.sun_dir_int.xyz);\n"
    "  let ndl = max(dot(N, sun_dir), 0.0);\n"
    "  let sky_f = N.y * 0.5 + 0.5;\n"
    "  let ambient = mix(vec3<f32>(0.045, 0.038, 0.036), vec3<f32>(0.10, 0.14, 0.24), sky_f) * 0.85;\n"
    "  let H = normalize(sun_dir + to_eye);\n"
    "  let shininess = mix(96.0, 6.0, rough * rough);\n"
    "  let spec_k = pow(max(dot(N, H), 0.0), shininess) * (0.16 + 0.65 * (1.0 - rough));\n"
    "  let f0 = mix(vec3<f32>(0.04), albedo, metal);\n"
    "  let sun_col = u.sun_color_exp.rgb * u.sun_dir_int.w;\n"
    "  var col = albedo * (1.0 - metal * 0.72) * (ambient + sun_col * ndl) + sun_col * f0 * spec_k * ndl * 1.8;\n"
    "  // Dynamic golden/Tek rune point light illuminating Dodo belly, wings, and monoliths\n"
    "  let pl_vec = u.point_pos_rad.xyz - f.world_pos;\n"
    "  let pl_dist = length(pl_vec);\n"
    "  let pl_rad = max(u.point_pos_rad.w, 0.5);\n"
    "  if (pl_dist < pl_rad && u.point_col_int.w > 0.001) {\n"
    "    let L = pl_vec / max(pl_dist, 0.001);\n"
    "    let att = pow(clamp(1.0 - pl_dist / pl_rad, 0.0, 1.0), 2.0) / (1.0 + 0.24 * pl_dist * pl_dist);\n"
    "    let p_ndl = max(dot(N, L), 0.0) * 0.88 + 0.12;\n"
    "    let pH = normalize(L + to_eye);\n"
    "    let p_spec = pow(max(dot(N, pH), 0.0), mix(48.0, 8.0, rough)) * (1.0 - rough * 0.7) * 0.42;\n"
    "    col = col + u.point_col_int.rgb * u.point_col_int.w * att * (albedo * p_ndl * 1.05 + vec3<f32>(p_spec * 0.35));\n"
    "  }\n"
    "  // Cool twilight Fresnel rim light for crisp 3D figure separation\n"
    "  let rim = pow(1.0 - max(dot(N, to_eye), 0.0), 3.2) * max(N.y * 0.5 + 0.5, 0.15);\n"
    "  col = col + vec3<f32>(0.24, 0.38, 0.68) * rim * 0.22 + em;\n"
    "  // Subtle atmospheric distance fade at outer edges\n"
    "  let dist = length(u.cam_pos_time.xyz - f.world_pos);\n"
    "  let fog = 1.0 - exp(-max(dist - 12.0, 0.0) * 0.035);\n"
    "  col = mix(col, vec3<f32>(0.08, 0.09, 0.15), clamp(fog, 0.0, 0.65));\n"
    "  return vec4<f32>(to_srgb(aces_tonemap(col * u.sun_color_exp.w)), 1.0);\n"
    "}\n"
    "\n"
    "@fragment fn fs_fx(f: VOut) -> @location(0) vec4<f32> {\n"
    "  let a = clamp(f.color.a, 0.0, 1.0);\n"
    "  if (a < 0.004) { discard; }\n"
    "  let c = aces_tonemap(f.color.rgb + f.emissive_tag.rgb * 0.45);\n"
    "  return vec4<f32>(c, a);\n"
    "}\n";

typedef struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUShaderModule shader;
    WGPUBindGroupLayout bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline sky_pipe;
    WGPURenderPipeline opaque_pipe;
    WGPURenderPipeline fx_pipe;
    WGPUBuffer uniform_buf;
    WGPUBuffer opaque_vbo, opaque_ibo;
    uint64_t opaque_vbo_cap, opaque_ibo_cap;
    uint32_t opaque_index_count;
    WGPUBuffer fx_vbo, fx_ibo;
    uint64_t fx_vbo_cap, fx_ibo_cap;
    uint32_t fx_index_count;
    WGPUBuffer readback_buf;
    WGPUTexture color_tex, depth_tex;
    WGPUTextureView color_view, depth_view;
    WGPUBindGroup bind_group;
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

int32_t studio_wgpu_shutdown(void) {
    if (!g_api.lib) { memset(&g_host, 0, sizeof(g_host)); return 0; }
    if (g_host.surface) g_api.wgpuSurfaceRelease(g_host.surface);
    if (g_host.readback_buf) g_api.wgpuBufferRelease(g_host.readback_buf);
    if (g_host.depth_view) g_api.wgpuTextureViewRelease(g_host.depth_view);
    if (g_host.depth_tex) g_api.wgpuTextureRelease(g_host.depth_tex);
    if (g_host.color_view) g_api.wgpuTextureViewRelease(g_host.color_view);
    if (g_host.color_tex) g_api.wgpuTextureRelease(g_host.color_tex);
    if (g_host.bind_group) g_api.wgpuBindGroupRelease(g_host.bind_group);
    if (g_host.fx_ibo) g_api.wgpuBufferRelease(g_host.fx_ibo);
    if (g_host.fx_vbo) g_api.wgpuBufferRelease(g_host.fx_vbo);
    if (g_host.opaque_ibo) g_api.wgpuBufferRelease(g_host.opaque_ibo);
    if (g_host.opaque_vbo) g_api.wgpuBufferRelease(g_host.opaque_vbo);
    if (g_host.uniform_buf) g_api.wgpuBufferRelease(g_host.uniform_buf);
    if (g_host.fx_pipe) g_api.wgpuRenderPipelineRelease(g_host.fx_pipe);
    if (g_host.opaque_pipe) g_api.wgpuRenderPipelineRelease(g_host.opaque_pipe);
    if (g_host.sky_pipe) g_api.wgpuRenderPipelineRelease(g_host.sky_pipe);
    if (g_host.pipe_layout) g_api.wgpuPipelineLayoutRelease(g_host.pipe_layout);
    if (g_host.bgl) g_api.wgpuBindGroupLayoutRelease(g_host.bgl);
    if (g_host.shader) g_api.wgpuShaderModuleRelease(g_host.shader);
    if (g_host.queue) g_api.wgpuQueueRelease(g_host.queue);
    if (g_host.device) g_api.wgpuDeviceRelease(g_host.device);
    if (g_host.adapter) g_api.wgpuAdapterRelease(g_host.adapter);
    if (g_host.instance) g_api.wgpuInstanceRelease(g_host.instance);
    memset(&g_host, 0, sizeof(g_host));
    return 0;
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

    WGPUBindGroupLayoutEntry bgle = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    bgle.binding = 0;
    bgle.visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    bgle.buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bgld.entryCount = 1; bgld.entries = &bgle;
    g_host.bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bgld);

    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pld.bindGroupLayoutCount = 1; pld.bindGroupLayouts = &g_host.bgl;
    g_host.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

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

    /* 1. Sky dome pipeline (no vertex buffers, depth read-only / always pass) */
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

    /* 2. Opaque lit 3D geometry pipeline */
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

    /* 3. Additive glowing 3D FX pipeline (depth test ON, depth write OFF) */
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

    WGPUBufferDescriptor ubd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ubd.size = 256;
    ubd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.uniform_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);

    WGPUBindGroupEntry bge = WGPU_BIND_GROUP_ENTRY_INIT;
    bge.binding = 0; bge.buffer = g_host.uniform_buf; bge.size = 256;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.bgl; bgd.entryCount = 1; bgd.entries = &bge;
    g_host.bind_group = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);
    if (!g_host.bind_group) return -9;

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

static int32_t encode_and_submit(WGPUTextureView view, const uint8_t *uni, size_t ulen, int do_readback, uint32_t bpr) {
    if (!g_host.device || !g_host.bind_group || ulen < 256) return -1;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.uniform_buf, 0, uni, 256);

    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, NULL);
    WGPURenderPassColorAttachment ca = WGPU_RENDER_PASS_COLOR_ATTACHMENT_INIT;
    ca.view = view; ca.depthSlice = WGPU_DEPTH_SLICE_UNDEFINED;
    ca.loadOp = WGPULoadOp_Clear; ca.storeOp = WGPUStoreOp_Store;
    ca.clearValue = (WGPUColor){ 0.04, 0.05, 0.09, 1.0 };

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

    /* 2. Opaque lit 3D meshes */
    if (g_host.opaque_index_count > 0 && g_host.opaque_vbo && g_host.opaque_ibo) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.opaque_pipe);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, g_host.opaque_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, g_host.opaque_ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, g_host.opaque_index_count, 1, 0, 0, 0);
    }

    /* 3. Additive glowing 3D rune / pillars / energy ribbons / sparks */
    if (g_host.fx_index_count > 0 && g_host.fx_vbo && g_host.fx_ibo) {
        g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.fx_pipe);
        g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, g_host.fx_vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, g_host.fx_ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, g_host.fx_index_count, 1, 0, 0, 0);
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

uint64_t studio_wgpu_adapter_name(uint8_t *out, size_t out_len) {
    size_t n = strlen(g_host.adapter_name);
    if (!out || out_len == 0) return (uint64_t)n;
    if (n > out_len) n = out_len;
    memcpy(out, g_host.adapter_name, n);
    return (uint64_t)n;
}

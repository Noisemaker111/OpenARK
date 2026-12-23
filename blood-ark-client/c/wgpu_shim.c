/* Thin C11 wgpu-native v29 dynamic-load 3D shim for OpenARK Blood Client.
 * Dynamically loads libwgpu_native.so / wgpu_native.dll at runtime so Blood builds stay
 * hermetic across Linux and Windows without system GPU dev packages.
 * Exposes sky dome + instanced 3D world mesh pipeline with Depth24Plus, headless BGRA
 * readback, and Win32 surface attach hooks. */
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

#define MAX_MESH_SLOTS 256u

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

/* Unified WGSL shader:
 * - vs_sky / fs_sky: atmospheric tropical ARK sky dome with sun disk, Mie halo, and cloud bands
 * - vs_world / fs_world: hardware-instanced 3D PBR-lit meshes (landscape, ocean, decoded UE4
 *   StaticMesh obelisk/ruins, instanced SoA dinosaurs, foliage, and beach base structures),
 *   directional sun + hemisphere GI + GGX specular + distance aerial fog + ACES tonemap. */
static const char *ARK_WGSL =
    "struct Uniforms {\n"
    "  vp: mat4x4<f32>,\n"
    "  inv_vp: mat4x4<f32>,\n"
    "  cam_pos: vec4<f32>,\n"
    "  sun_dir: vec4<f32>,\n"
    "  sky_horizon: vec4<f32>,\n"
    "  sky_zenith: vec4<f32>,\n"
    "};\n"
    "@group(0) @binding(0) var<uniform> u: Uniforms;\n"
    "\n"
    "fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {\n"
    "  let a = x * (2.51 * x + 0.03);\n"
    "  let b = x * (2.43 * x + 0.59) + 0.14;\n"
    "  return clamp(a / b, vec3<f32>(0.0), vec3<f32>(1.0));\n"
    "}\n"
    "fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {\n"
    "  return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));\n"
    "}\n"
    "fn hash21(p: vec2<f32>) -> f32 {\n"
    "  let h = dot(p, vec2<f32>(127.1, 311.7));\n"
    "  return fract(sin(h) * 43758.5453123);\n"
    "}\n"
    "fn vnoise(p: vec2<f32>) -> f32 {\n"
    "  let i = floor(p);\n"
    "  let f = fract(p);\n"
    "  let s = f * f * (3.0 - 2.0 * f);\n"
    "  let a = hash21(i);\n"
    "  let b = hash21(i + vec2<f32>(1.0, 0.0));\n"
    "  let c = hash21(i + vec2<f32>(0.0, 1.0));\n"
    "  let d = hash21(i + vec2<f32>(1.0, 1.0));\n"
    "  return mix(mix(a, b, s.x), mix(c, d, s.x), s.y);\n"
    "}\n"
    "fn fbm(p: vec2<f32>) -> f32 {\n"
    "  var v = 0.0;\n"
    "  var amp = 0.5;\n"
    "  var q = p;\n"
    "  for (var i = 0; i < 4; i = i + 1) {\n"
    "    v = v + amp * vnoise(q);\n"
    "    q = q * 2.03 + vec2<f32>(17.1, 31.7);\n"
    "    amp = amp * 0.5;\n"
    "  }\n"
    "  return v;\n"
    "}\n"
    "fn eval_sky(dir: vec3<f32>) -> vec3<f32> {\n"
    "  let d = normalize(dir);\n"
    "  let elev = clamp(d.y, 0.0, 1.0);\n"
    "  let t = pow(elev, 0.55);\n"
    "  var sky = mix(u.sky_horizon.rgb, u.sky_zenith.rgb, t);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sdot = max(dot(d, sun), 0.0);\n"
    "  let mie = pow(sdot, 12.0) * 0.45 + pow(sdot, 160.0) * 1.4;\n"
    "  let disk = smoothstep(0.9988, 0.9995, sdot) * 4.0;\n"
    "  sky = sky + vec3<f32>(1.0, 0.86, 0.62) * (mie + disk);\n"
    "  if (d.y > 0.03) {\n"
    "    let uv = d.xz / (d.y + 0.18) * 1.35 + vec2<f32>(0.3, -0.2);\n"
    "    let cl = smoothstep(0.50, 0.78, fbm(uv));\n"
    "    let fade = smoothstep(0.03, 0.22, d.y);\n"
    "    let cl_col = mix(vec3<f32>(0.92, 0.94, 0.98), vec3<f32>(1.0, 0.92, 0.80), pow(sdot, 3.0));\n"
    "    sky = mix(sky, cl_col * 1.15, cl * fade * 0.52);\n"
    "  }\n"
    "  return sky;\n"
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
    "  let hdr = eval_sky(dir) * u.sky_zenith.a;\n"
    "  return vec4<f32>(linear_to_srgb(tonemap_aces(hdr)), 1.0);\n"
    "}\n"
    "\n"
    "struct VIn {\n"
    "  @location(0) pos: vec3<f32>,\n"
    "  @location(1) normal: vec3<f32>,\n"
    "  @location(2) uv: vec2<f32>,\n"
    "  @location(3) color: vec3<f32>,\n"
    "  @location(4) mat_id: u32,\n"
    "  @location(5) inst_pos_scale: vec4<f32>,\n"
    "  @location(6) inst_yaw_tint: vec4<f32>,\n"
    "};\n"
    "struct VOut {\n"
    "  @builtin(position) clip: vec4<f32>,\n"
    "  @location(0) world_pos: vec3<f32>,\n"
    "  @location(1) world_normal: vec3<f32>,\n"
    "  @location(2) uv: vec2<f32>,\n"
    "  @location(3) color: vec3<f32>,\n"
    "  @location(4) @interpolate(flat) mat_id: u32,\n"
    "};\n"
    "@vertex fn vs_world(v: VIn) -> VOut {\n"
    "  let cy = cos(v.inst_yaw_tint.x);\n"
    "  let sy = sin(v.inst_yaw_tint.x);\n"
    "  let sc = v.inst_pos_scale.w;\n"
    "  let lp = v.pos * sc;\n"
    "  let rp = vec3<f32>(lp.x * cy - lp.z * sy, lp.y, lp.x * sy + lp.z * cy);\n"
    "  let wp = rp + v.inst_pos_scale.xyz;\n"
    "  let rn = vec3<f32>(v.normal.x * cy - v.normal.z * sy, v.normal.y, v.normal.x * sy + v.normal.z * cy);\n"
    "  var o: VOut;\n"
    "  o.clip = u.vp * vec4<f32>(wp, 1.0);\n"
    "  o.world_pos = wp;\n"
    "  o.world_normal = normalize(rn);\n"
    "  o.uv = v.uv;\n"
    "  o.color = v.color * v.inst_yaw_tint.yzw;\n"
    "  o.mat_id = v.mat_id;\n"
    "  return o;\n"
    "}\n"
    "@fragment fn fs_world(f: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {\n"
    "  var n = normalize(f.world_normal);\n"
    "  if (!ff) { n = -n; }\n"
    "  let to_eye = normalize(u.cam_pos.xyz - f.world_pos);\n"
    "  let sun = normalize(u.sun_dir.xyz);\n"
    "  let sun_col = vec3<f32>(2.15, 1.85, 1.40);\n"
    "  var albedo = pow(clamp(f.color, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.1));\n"
    "  var rough = 0.72;\n"
    "  var spec_str = 0.25;\n"
    "  var emissive = vec3<f32>(0.0);\n"
    "\n"
    "  if (f.mat_id == 0u) {\n"
    "    let n1 = fbm(f.world_pos.xz * 0.14);\n"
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
    "    let sky_r = eval_sky(vec3<f32>(refl.x, abs(refl.y) + 0.04, refl.z));\n"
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
    "  let hemi = n.y * 0.5 + 0.5;\n"
    "  let amb = mix(vec3<f32>(0.07, 0.08, 0.07), vec3<f32>(0.26, 0.40, 0.68), hemi) * 0.65;\n"
    "  let half_v = normalize(sun + to_eye);\n"
    "  let a2 = max(rough * rough * rough * rough, 0.002);\n"
    "  let ndh = max(dot(n, half_v), 0.0);\n"
    "  let denom = ndh * ndh * (a2 - 1.0) + 1.0;\n"
    "  let ggx = a2 / (3.14159265 * denom * denom);\n"
    "  let fres = 0.04 + 0.96 * pow(1.0 - max(dot(to_eye, half_v), 0.0), 5.0);\n"
    "  let spec = ggx * fres * ndl * spec_str * 0.55;\n"
    "  let rim = pow(1.0 - max(dot(n, to_eye), 0.0), 3.0) * max(n.y * 0.5 + 0.5, 0.0) * 0.14;\n"
    "  var hdr = albedo * (amb + sun_col * ndl) + sun_col * spec + u.sky_horizon.rgb * rim + emissive;\n"
    "\n"
    "  let dist = length(f.world_pos - u.cam_pos.xyz);\n"
    "  let fog_t = clamp((dist - u.cam_pos.w * 0.22) / max(u.cam_pos.w * 0.78, 1.0), 0.0, 1.0);\n"
    "  let fog_amt = fog_t * fog_t * u.sky_horizon.a;\n"
    "  let view_dir = normalize(f.world_pos - u.cam_pos.xyz);\n"
    "  let fog_col = eval_sky(vec3<f32>(view_dir.x, max(view_dir.y, 0.04), view_dir.z));\n"
    "  hdr = mix(hdr, fog_col, fog_amt) * u.sky_zenith.a;\n"
    "  return vec4<f32>(linear_to_srgb(tonemap_aces(hdr)), 1.0);\n"
    "}\n";

typedef struct {
    WGPUBuffer vbo;
    WGPUBuffer ibo;
    WGPUBuffer inst_buf;
    uint32_t index_count;
    uint32_t instance_count;
    uint8_t active;
} MeshSlot;

typedef struct {
    WGPUInstance instance;
    WGPUAdapter adapter;
    WGPUDevice device;
    WGPUQueue queue;
    WGPUShaderModule shader;
    WGPUBindGroupLayout bgl;
    WGPUPipelineLayout pipe_layout;
    WGPURenderPipeline sky_pipeline;
    WGPURenderPipeline world_pipeline;
    WGPUBuffer uniform_buf;
    WGPUBuffer identity_inst_buf;
    WGPUBuffer readback_buf;
    WGPUTexture color_tex, depth_tex;
    WGPUTextureView color_view, depth_view;
    WGPUBindGroup bind_group;
    WGPUSurface surface;
    MeshSlot meshes[MAX_MESH_SLOTS];
    uint32_t max_slot_used;
    uint32_t width, height;
    uint64_t readback_size;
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

static void release_mesh_slot(uint32_t slot) {
    if (slot >= MAX_MESH_SLOTS) return;
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->vbo) g_api.wgpuBufferRelease(ms->vbo);
    if (ms->ibo) g_api.wgpuBufferRelease(ms->ibo);
    if (ms->inst_buf) g_api.wgpuBufferRelease(ms->inst_buf);
    memset(ms, 0, sizeof(*ms));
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
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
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
    if (g_host.bind_group) g_api.wgpuBindGroupRelease(g_host.bind_group);
    if (g_host.identity_inst_buf) g_api.wgpuBufferRelease(g_host.identity_inst_buf);
    if (g_host.uniform_buf) g_api.wgpuBufferRelease(g_host.uniform_buf);
    if (g_host.world_pipeline) g_api.wgpuRenderPipelineRelease(g_host.world_pipeline);
    if (g_host.sky_pipeline) g_api.wgpuRenderPipelineRelease(g_host.sky_pipeline);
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

int32_t ark_wgpu_init(uint32_t width, uint32_t height) {
    int lrc = load_wgpu_api();
    if (lrc != 0) return lrc;
    ark_wgpu_shutdown();
    if (width == 0 || height == 0) return -1;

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

    WGPUDeviceDescriptor ddesc = WGPU_DEVICE_DESCRIPTOR_INIT;
    ddesc.label = sv("openark_blood_device");
    DeviceReq dreq = { NULL, 0 };
    WGPURequestDeviceCallbackInfo dcb = WGPU_REQUEST_DEVICE_CALLBACK_INFO_INIT;
    dcb.mode = WGPUCallbackMode_AllowSpontaneous;
    dcb.callback = on_device;
    dcb.userdata1 = &dreq;
    g_api.wgpuAdapterRequestDevice(g_host.adapter, &ddesc, dcb);
    if (!dreq.device) return -4;
    g_host.device = dreq.device;
    g_host.queue = g_api.wgpuDeviceGetQueue(g_host.device);

    WGPUShaderSourceWGSL wgsl = WGPU_SHADER_SOURCE_WGSL_INIT;
    wgsl.code = sv(ARK_WGSL);
    WGPUShaderModuleDescriptor smd = WGPU_SHADER_MODULE_DESCRIPTOR_INIT;
    smd.nextInChain = &wgsl.chain;
    g_host.shader = g_api.wgpuDeviceCreateShaderModule(g_host.device, &smd);
    if (!g_host.shader) return -5;

    WGPUBindGroupLayoutEntry bgle = WGPU_BIND_GROUP_LAYOUT_ENTRY_INIT;
    bgle.binding = 0;
    bgle.visibility = WGPUShaderStage_Vertex | WGPUShaderStage_Fragment;
    bgle.buffer.type = WGPUBufferBindingType_Uniform;
    WGPUBindGroupLayoutDescriptor bgld = WGPU_BIND_GROUP_LAYOUT_DESCRIPTOR_INIT;
    bgld.entryCount = 1;
    bgld.entries = &bgle;
    g_host.bgl = g_api.wgpuDeviceCreateBindGroupLayout(g_host.device, &bgld);

    WGPUPipelineLayoutDescriptor pld = WGPU_PIPELINE_LAYOUT_DESCRIPTOR_INIT;
    pld.bindGroupLayoutCount = 1;
    pld.bindGroupLayouts = &g_host.bgl;
    g_host.pipe_layout = g_api.wgpuDeviceCreatePipelineLayout(g_host.device, &pld);

    WGPUColorTargetState ct = WGPU_COLOR_TARGET_STATE_INIT;
    ct.format = WGPUTextureFormat_BGRA8Unorm;
    ct.writeMask = WGPUColorWriteMask_All;

    /* 1. Sky dome pipeline (depth test always, no depth write) */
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
    sky_rpd.layout = g_host.pipe_layout;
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

    /* 2. Instanced 3D world pipeline (vertex stride 48B + instance stride 32B) */
    WGPUVertexAttribute v_attrs[5] = {
        { NULL, WGPUVertexFormat_Float32x3, 0,  0 },
        { NULL, WGPUVertexFormat_Float32x3, 12, 1 },
        { NULL, WGPUVertexFormat_Float32x2, 24, 2 },
        { NULL, WGPUVertexFormat_Float32x3, 32, 3 },
        { NULL, WGPUVertexFormat_Uint32,    44, 4 },
    };
    WGPUVertexAttribute i_attrs[2] = {
        { NULL, WGPUVertexFormat_Float32x4, 0,  5 },
        { NULL, WGPUVertexFormat_Float32x4, 16, 6 },
    };
    WGPUVertexBufferLayout vbls[2] = {
        WGPU_VERTEX_BUFFER_LAYOUT_INIT,
        WGPU_VERTEX_BUFFER_LAYOUT_INIT,
    };
    vbls[0].stepMode = WGPUVertexStepMode_Vertex;
    vbls[0].arrayStride = 48;
    vbls[0].attributeCount = 5;
    vbls[0].attributes = v_attrs;
    vbls[1].stepMode = WGPUVertexStepMode_Instance;
    vbls[1].arrayStride = 32;
    vbls[1].attributeCount = 2;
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
    world_rpd.layout = g_host.pipe_layout;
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

    WGPUBufferDescriptor ubd = WGPU_BUFFER_DESCRIPTOR_INIT;
    ubd.size = 256;
    ubd.usage = WGPUBufferUsage_Uniform | WGPUBufferUsage_CopyDst;
    g_host.uniform_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &ubd);

    WGPUBindGroupEntry bge = WGPU_BIND_GROUP_ENTRY_INIT;
    bge.binding = 0;
    bge.buffer = g_host.uniform_buf;
    bge.offset = 0;
    bge.size = 256;
    WGPUBindGroupDescriptor bgd = WGPU_BIND_GROUP_DESCRIPTOR_INIT;
    bgd.layout = g_host.bgl;
    bgd.entryCount = 1;
    bgd.entries = &bge;
    g_host.bind_group = g_api.wgpuDeviceCreateBindGroup(g_host.device, &bgd);

    /* Shared identity instance (pos=0, scale=1, yaw=0, tint=(1,1,1)) */
    const float ident[8] = { 0.0f, 0.0f, 0.0f, 1.0f, 0.0f, 1.0f, 1.0f, 1.0f };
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

int32_t ark_wgpu_upload_instances(uint32_t slot, const uint8_t *insts, size_t len, uint32_t count) {
    if (!g_host.device || slot >= MAX_MESH_SLOTS || !insts || len == 0 || count == 0) return -1;
    MeshSlot *ms = &g_host.meshes[slot];
    if (ms->inst_buf) { g_api.wgpuBufferRelease(ms->inst_buf); ms->inst_buf = NULL; }
    WGPUBufferDescriptor bd = WGPU_BUFFER_DESCRIPTOR_INIT;
    bd.size = (uint64_t)((len + 3u) & ~3u);
    bd.usage = WGPUBufferUsage_Vertex | WGPUBufferUsage_CopyDst;
    ms->inst_buf = g_api.wgpuDeviceCreateBuffer(g_host.device, &bd);
    if (!ms->inst_buf) return -2;
    g_api.wgpuQueueWriteBuffer(g_host.queue, ms->inst_buf, 0, insts, len);
    ms->instance_count = count;
    return 0;
}

static int32_t encode_and_submit(WGPUTextureView target_view, const uint8_t *uni, size_t ulen, int do_readback, uint32_t bpr) {
    if (!g_host.device || !g_host.bind_group || !target_view || !uni || ulen < 192u) return -1;
    g_api.wgpuQueueWriteBuffer(g_host.queue, g_host.uniform_buf, 0, uni, ulen > 256u ? 256u : ulen);

    WGPUCommandEncoderDescriptor ced = WGPU_COMMAND_ENCODER_DESCRIPTOR_INIT;
    WGPUCommandEncoder enc = g_api.wgpuDeviceCreateCommandEncoder(g_host.device, &ced);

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
    g_api.wgpuRenderPassEncoderSetBindGroup(pass, 0, g_host.bind_group, 0, NULL);

    /* Pass 1: Atmospheric sky dome */
    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.sky_pipeline);
    g_api.wgpuRenderPassEncoderDraw(pass, 3, 1, 0, 0);

    /* Pass 2: All active 3D world + instanced SoA meshes */
    g_api.wgpuRenderPassEncoderSetPipeline(pass, g_host.world_pipeline);
    for (uint32_t i = 0; i < g_host.max_slot_used && i < MAX_MESH_SLOTS; i++) {
        MeshSlot *ms = &g_host.meshes[i];
        if (!ms->active || !ms->vbo || !ms->ibo || ms->index_count == 0) continue;
        WGPUBuffer ibuf = ms->inst_buf ? ms->inst_buf : g_host.identity_inst_buf;
        uint32_t icount = ms->inst_buf ? ms->instance_count : 1u;
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 0, ms->vbo, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetVertexBuffer(pass, 1, ibuf, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderSetIndexBuffer(pass, ms->ibo, WGPUIndexFormat_Uint32, 0, WGPU_WHOLE_SIZE);
        g_api.wgpuRenderPassEncoderDrawIndexed(pass, ms->index_count, icount, 0, 0, 0);
    }

    g_api.wgpuRenderPassEncoderEnd(pass);
    g_api.wgpuRenderPassEncoderRelease(pass);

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

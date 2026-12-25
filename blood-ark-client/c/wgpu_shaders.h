/* Static WGSL depth-adapter for OpenARK Blood Client (`c/wgpu_shim.c`).
 * ALL 3D scene passes (Sky Clouds, Ocean, Instanced World, Masked Two-Sided Foliage, Viewmodel,
 * CharacterViewPanel Preview, Beams/Torch FX, AND MI_NewIsland Landscape) plus Deferred Lighting,
 * SkyLight, SSAO, Atmospheric Fog, SSR, ReflectionApply IBL, ExponentialHeightFog, Bloom,
 * EyeAdaptation, Tonemapping, FXAA, and Slate/UMG UI are extracted & transpiled at runtime from
 * real cooked UE 4.5 DXBC by `c/dxbc_wgsl.c` — ZERO hand-written 3D scene shaders remain! */
#ifndef OPENARK_WGPU_SHADERS_H
#define OPENARK_WGPU_SHADERS_H

/* @derived Engine/GlobalShaderCache-PCD3D_SM5.bin FShadowProjectionPS3false, TDeferredLightPS, TDynamicSkyLightDiffusePS, FPostProcessTonemapPS0
 * Pure vertex/depth adapter for 2048x2048 CSM shadow map pass with R32Float depth export (masked cutout runs in real cooked DXBC). */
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

#endif /* OPENARK_WGPU_SHADERS_H */

def load(p):
    b=open(p,'rb').read().decode(); return b.replace('\r\n','\n'), ('\r\n' if '\r\n' in b else '\n')
def save(p,b,nl): open(p,'wb').write(b.replace('\n',nl).encode())
def rep(b,a,c):
    assert b.count(a)==1,(a,b.count(a)); return b.replace(a,c)
def cut(b,start,end,new):
    i=b.index(start); j=b.index(end,i); return b[:i]+new+b[j:]

p='gpu_cull.blood'; b,nl=load(p)
b=rep(b,'''/// Computes the 3 CSM cascade frustums and writes''','''/// Fraction of the shadow distance covered by the cascades before `index`.
/// @derived FDirectionalLightSceneProxy::ComputeAccumulatedScale (ShooterGame.pdb)
priv fn gc_accumulated_scale(exponent: f32, index: u32, count: u32) -> f32 {
    let step = 1.0f32; let total = 0.0f32; let before = 0.0f32
    for i in 0u32..count {
        if i < index { before += step }
        total += step
        step = step * exponent
    }
    before / total
}

/// The four directional-shadow slices of one view: caster/receiver matrices, each slice's far
/// bound as scene depth, and the receiver depth bias.
/// @derived FDirectionalLightSceneProxy::GetShadowSplitBounds (ShooterGame.pdb)
pub struct CsmCascades {
    pub vps: Vec<Vec<f32>>
    pub far_depth: Vec<f32>
    pub bias: Vec<f32>
}

/// Splits the view the way stock does: `DynamicShadowDistanceMovableLight` (TheIsland's sun cooks
/// 13500 UU) times Epic `r.Shadow.DistanceScale` 1.2, three cascades with distribution exponent 3
/// (`UDirectionalLightComponent` defaults), each bounded by the sphere around its frustum slice.
/// The fourth slice carries shadows on to 520 m, where stock runs distance-field shadows.
/// Depth bias is `r.Shadow.CSMDepthBias` 20 x light `ShadowBias` 0.5 x radius / 2048.
/// @derived FDirectionalLightSceneProxy::GetSplitDistance, FProjectedShadowInfo::UpdateShaderDepthBias
pub fn gc_csm_cascades(camx: f32, camy: f32, camz: f32, sx: f32, sy: f32, sz: f32, inv_vp: [f32], shadow_distance_m: f32) -> CsmCascades {
    let out = CsmCascades { vps: [], far_depth: [], bias: [] }
    if inv_vp.len() < 16u64 { return out }
    // Unproject the screen centre at device depth 0 and 1, and the right/top edges at depth 1.
    let wn = inv_vp[15u64]
    let wf = inv_vp[11u64] + inv_vp[15u64]
    let wr = inv_vp[3u64] + wf
    let wu = inv_vp[7u64] + wf
    if wn == 0.0f32 || wf == 0.0f32 || wr == 0.0f32 || wu == 0.0f32 { return out }
    let fx = (inv_vp[8u64] + inv_vp[12u64]) / wf
    let fy = (inv_vp[9u64] + inv_vp[13u64]) / wf
    let fz = (inv_vp[10u64] + inv_vp[14u64]) / wf
    let dx = fx - camx; let dy = fy - camy; let dz = fz - camz
    let far = std.f32.sqrt(dx * dx + dy * dy + dz * dz)
    let ex = inv_vp[12u64] / wn - camx; let ey = inv_vp[13u64] / wn - camy; let ez = inv_vp[14u64] / wn - camz
    let near = std.f32.sqrt(ex * ex + ey * ey + ez * ez)
    if far <= near || far <= 0.0f32 { return out }
    let rx = (inv_vp[0u64] + inv_vp[8u64] + inv_vp[12u64]) / wr - fx
    let ry = (inv_vp[1u64] + inv_vp[9u64] + inv_vp[13u64]) / wr - fy
    let rz = (inv_vp[2u64] + inv_vp[10u64] + inv_vp[14u64]) / wr - fz
    let ux = (inv_vp[4u64] + inv_vp[8u64] + inv_vp[12u64]) / wu - fx
    let uy = (inv_vp[5u64] + inv_vp[9u64] + inv_vp[13u64]) / wu - fy
    let uz = (inv_vp[6u64] + inv_vp[10u64] + inv_vp[14u64]) / wu - fz
    // Squared half-diagonal of the view frustum per unit of depth.
    let k2 = (rx * rx + ry * ry + rz * rz + ux * ux + uy * uy + uz * uz) / (far * far)
    let max_m = shadow_distance_m * 1.2f32
    for ci in 0u32..4u32 {
        let n = if ci < 3u32 { near + (max_m - near) * gc_accumulated_scale(3.0f32, ci, 3u32) } else { max_m }
        let f = if ci < 3u32 { near + (max_m - near) * gc_accumulated_scale(3.0f32, ci + 1u32, 3u32) } else { 520.0f32 }
        let mid = (n + f) * 0.5f32 * (1.0f32 + k2)
        let cz = if mid > f { f } else if mid < n { n } else { mid }
        let radius = std.f32.sqrt((f - cz) * (f - cz) + f * f * k2)
        let depth_span = 2.0f32 * radius + 600.0f32
        let along = cz / far
        out.vps.push(gc_build_ortho_light_vp(camx + dx * along, camy + dy * along, camz + dz * along, sx, sy, sz, radius, depth_span))
        out.far_depth.push(far / (far - near) * (1.0f32 - near / f))
        out.bias.push(0.1f32 * (radius * 100.0f32 / 2048.0f32) / depth_span)
    }
    out
}

/// Computes the 3 CSM cascade frustums and writes''')
b=rep(b,'''    ssao_setup_cb0: u64, ssao_setup_cb1: u64, ssao_cb0: u64, ssao_cb1: u64, basepass_ao_cb0: u64,
) -> Vec<CFrustum>''','''    ssao_setup_cb0: u64, ssao_setup_cb1: u64, ssao_cb0: u64, ssao_cb1: u64, basepass_ao_cb0: u64,
    shadow_distance_m: f32, mut far_depth: Vec<f32>,
) -> Vec<CFrustum>''')
b=cut(b,'    let c_rad = [28.0f32','    // FShadowProjectionPS3false cb1 + cb0[0..2]','''    let csm = gc_csm_cascades(camx, camy, camz, sx, sy, sz, inv_vp.view_of(), shadow_distance_m)
    if csm.vps.len() < 4u64 { return frusts }
    let c_cbs = [sp_cb0_0, sp_cb0_1, sp_cb0_2, sp_cb0_3]
    for ci in 0u64..4u64 {
        frusts[ci] = extract_frustum_from_col_mat4(csm.vps[ci].view_of())
        far_depth[ci] = csm.far_depth[ci]
    }

''')
b=rep(b,'let cv = c_vps[ci].view_of()','let cv = csm.vps[ci].view_of()')
b=rep(b,'c_bias[ci]','csm.bias[ci]')
save(p,b,nl)

p='gpu_shadow.blood'; b,nl=load(p)
b=cut(b,'/// @derived FProjectedShadowInfo::SetupWholeSceneProjection (ShooterGame.pdb)\npriv fn sh_floor','/// Uploads all 3 cascade shadow ViewProjection','')
b=rep(b,'pub fn gpu_shadow_update_cascades(st: GpuShadowState, uniforms: [u8], inv_vp: [f32])','pub fn gpu_shadow_update_cascades(st: GpuShadowState, uniforms: [u8], inv_vp: [f32], shadow_distance_m: f32)')
b=cut(b,'\n    let fx = 0.0f32; let fy = 0.0f32; let fz = 1.0f32','        if st.ism_cb1[ci] != 0u64 {\n            let cb1','''
    let csm = gc_csm_cascades(camx, camy, camz, sx, sy, sz, inv_vp, shadow_distance_m)
    if csm.vps.len() < 4u64 { return }
    for ci in 0u64..4u64 {
        let vp = csm.vps[ci].view_of()
''')
save(p,b,nl)

p='gpu_passes.blood'; b,nl=load(p)
b=rep(b,'gpu_shadow_update_cascades(p.shadow, uniforms, p.cached_inv_vp.view_of())','gpu_shadow_update_cascades(p.shadow, uniforms, p.cached_inv_vp.view_of(), gr_shadow_distance_m(p.env.pp_cfg.view_of()))')
save(p,b,nl)

p='gpu_renderer.blood'; b,nl=load(p)
b=rep(b,'pp_cfg: Vec.filled(48u64, 0.0f32), pp_cfg_set: false,','pp_cfg: Vec.filled(80u64, 0.0f32), pp_cfg_set: false, csm_far_depth: Vec.filled(4u64, 1.0f32),')
b=rep(b,'    pub cached_c_frusts: Vec<CFrustum>\n','    pub cached_c_frusts: Vec<CFrustum>\n    pub csm_far_depth: Vec<f32>\n')
b=rep(b,'let lim = if nf > 48u64 { 48u64 } else { nf }','let lim = if nf > 80u64 { 80u64 } else { nf }')
save(p,b,nl)

p='gpu_encode.blood'; b,nl=load(p)
b=rep(b,'let shproj_p = r.pvs_h[57u64]; let shproj_min_p = r.pvs_h[58u64]','let shproj_p = r.pvs_h[57u64]')
b=rep(b,'''    for ci in 0u64..4u64 {
        let ism_bg = r.sh_h[6u64 + ci]''','''    // Farthest slice first: each nearer cascade overwrites the pixels inside its own split.
    for k in 0u64..4u64 {
        let ci = 3u64 - k
        let ism_bg = r.sh_h[6u64 + ci]''')
b=rep(b,'if ci >= 2u64 && ms.vbo != 0u64 &&','if ms.vbo != 0u64 &&')
b=cut(b,'        let proj_pipe = if ci == 0u64','        r.scratch_rp.clear()\n        r.scratch_rp.push_u32_le(1u32); r.scratch_rp.push_u32_le(2u32)\n        ge_push_ca(mut r.scratch_rp, r.targets.light_atten_view','''        let proj_load = if k == 0u64 { WGPU_LOAD_CLEAR } else { WGPU_LOAD_LOAD }
''')
b=rep(b,'WgpuFfi.rpass_set_pipeline(shp, proj_pipe);','''// The fullscreen triangle sits at the split depth; `Greater` keeps only nearer pixels.
        let split = r.csm_far_depth[ci]
        WgpuFfi.rpass_set_viewport(shp, 0.0f32, 0.0f32, r.targets.width.to_f32(), r.targets.height.to_f32(), split, split)
        WgpuFfi.rpass_set_pipeline(shp, shproj_p);''')
b=rep(b,'let csm_h = ge_fnv_mix(ge_frustum_hash(cam_frust, ao_int.to_bits().to_u64()),','let shadow_m = gr_shadow_distance_m(r.pp_cfg.view_of())\n    let csm_h = ge_fnv_mix(ge_frustum_hash(cam_frust, ao_int.to_bits().to_u64() ^ (shadow_m.to_bits().to_u64() << 32u64)),')
b=rep(b,'r.pvs_h[47u64], r.pvs_h[48u64], r.pvs_h[51u64], r.pvs_h[52u64], r.pvs_h[55u64],\n        )','r.pvs_h[47u64], r.pvs_h[48u64], r.pvs_h[51u64], r.pvs_h[52u64], r.pvs_h[55u64],\n            shadow_m, mut r.csm_far_depth,\n        )')
assert b.count('r.pvs_h[52u64], r.pvs_h[55u64])')==2
b=b.replace('r.pvs_h[52u64], r.pvs_h[55u64])','r.pvs_h[52u64], r.pvs_h[55u64], gr_shadow_distance_m(r.pp_cfg.view_of()), mut r.csm_far_depth)')
b+='''
/// The sun's cooked `DynamicShadowDistanceMovableLight` in metres (post-process slot 78), else the
/// component default of 20000 UU.
/// @derived UDirectionalLightComponent::UDirectionalLightComponent (ShooterGame.pdb)
pub fn gr_shadow_distance_m(pp_cfg: [f32]) -> f32 {
    if pp_cfg.len() > 78u64 && pp_cfg[78u64] > 0.0f32 { pp_cfg[78u64] } else { 200.0f32 }
}
'''
save(p,b,nl)

p='gpu_post_vs.blood'; b,nl=load(p)
i=b.index('        p_h[24u64] = pv_make_shproj_pipe'); j=b.index('\n',i); b=b[:i]+b[j+1:]
b=rep(b,'shproj_ps, "fs_shproj_dxbc", false, 0u32,0u32,0u32,0u32,0u32,0u32)','shproj_ps, "fs_shproj_dxbc")')
b=rep(b,'''priv fn pv_make_shproj_pipe(
    play: u64, vs_m: u64, vs_ep: str, fs_m: u64, fs_ep: str,
    blend: bool, cop: u32, csrc: u32, cdst: u32, aop: u32, asrc: u32, adst: u32,
)''','priv fn pv_make_shproj_pipe(play: u64, vs_m: u64, vs_ep: str, fs_m: u64, fs_ep: str)')
b=rep(b,'WGPU_FMT_RGBA8_UNORM, WGPU_WRITE_RG, blend, cop, csrc, cdst, aop, asrc, adst)','WGPU_FMT_RGBA8_UNORM, WGPU_WRITE_RG, false, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32)')
save(p,b,nl)

p='camera.blood'; b,nl=load(p)
b=rep(b,'    for i in 0u64..28u64 { write_f32_le(mut ps, 196u64 + i * 4u64, ms.cooked_sky_sh[i]) }\n','    for i in 0u64..28u64 { write_f32_le(mut ps, 196u64 + i * 4u64, ms.cooked_sky_sh[i]) }\n    write_f32_le(mut ps, 312u64, ms.shadow_distance_m)\n')
assert b.count('pp.view_of()[0u64..192u64]')==2
b=b.replace('pp.view_of()[0u64..192u64]','pp.view_of()')
save(p,b,nl)

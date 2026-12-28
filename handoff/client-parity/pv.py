import sys
def edit(p, pairs):
    b=open(p,'rb').read().decode(); nl='\r\n' if '\r\n' in b else '\n'; b=b.replace('\r\n','\n')
    for a,c in pairs:
        assert b.count(a)==1,(p,a); b=b.replace(a,c)
    open(p,'wb').write(b.replace('\n',nl).encode())

def load(p):
    s = open(p,'rb').read().decode()
    return s.replace('\r\n','\n'), ('\r\n' if '\r\n' in s else '\n')
def save(p, s, nl):
    open(p,'wb').write(s.replace('\n',nl).encode())

edit('renderer.blood',[("    fn set_preview_viewport(enabled: u32, x: f32, y: f32, w: f32, h: f32, uniforms: [u8]) -> i32\n",
"    fn set_preview_viewport(enabled: u32, x: f32, y: f32, w: f32, h: f32, uniforms: [u8]) -> i32\n    fn set_preview_lighting(lights: [u8]) -> i32\n")])

s,nl = load('gpu_renderer.blood')
def rep(old,new):
    global s
    assert s.count(old)==1, old
    s = s.replace(old,new)
rep("    pub prev_skylight_cb1: u64\n","    pub prev_skylight_cb1: u64\n    pub prev_light_cb0: u64\n    pub prev_light_cb1: u64\n")
rep("prev_skylight_cb0: 0u64, prev_skylight_cb1: 0u64,","prev_skylight_cb0: 0u64, prev_skylight_cb1: 0u64, prev_light_cb0: 0u64, prev_light_cb1: 0u64,")
a=s.index('    let pc0 = Vec.filled(16u64, 0.0f32); pc0[7u64] = 0.62f32')
b=s.index('    r.tonemap_cb0 = WgpuFfi.create_buffer',a)
s=s[:a]+'    r.prev_light_cb0 = WgpuFfi.create_buffer(48u64 * 16u64, cu); r.prev_light_cb1 = WgpuFfi.create_buffer(6u64 * 16u64, cu)\n'+s[b:]
# light bind group for the preview world: the world's layout, no shadow mask
old='        r.targets.def_light_bg = WgpuFfi.create_bg(dl_bgl, g.view_of())\n'
start=s.index('        let g = std.bytes.Bytes.with_capacity(576u64)\n        wgpu_bg_push_buf(mut g, 0u32, dl_cb0')
block=s[start:s.index(old)+len(old)]
prev=(block.replace('let g =','let pg =').replace('mut g,','mut pg,').replace('dl_cb0, 0u64','r.prev_light_cb0, 0u64')
      .replace('dl_cb1, 0u64','r.prev_light_cb1, 0u64').replace('r.targets.light_atten_view','r.def_wht_view')
      .replace('r.targets.def_light_bg','r.targets.preview_light_bg').replace('g.view_of()','pg.view_of()'))
rep(old,old+prev)
old='                for i in 0u64..16u64 { r.preview_vp_mat[i] = std.f32.from_bits(std.bytes.load_u32_le(uniforms, i * 4u64)) }\n'
if old not in s:
    old='            for i in 0u64..16u64 { r.preview_vp_mat[i] = std.f32.from_bits(std.bytes.load_u32_le(uniforms, i * 4u64)) }\n'
i=s.index(old.strip())
i=s.rfind('\n',0,i)+1
j=s.index('\n',i)+1
line=s[i:j]; ind=line[:len(line)-len(line.lstrip())]
extra='''// TDeferredLightPS rebuilds positions from the preview camera, not the world's.
if uniforms.len() >= 140u64 {
    let inv = gp_mat4_inv(r.preview_vp_mat.view_of())
    let cam = Vec.filled(20u64, 1.0f32)
    for i in 0u64..16u64 { cam[i] = inv[i] }
    for i in 0u64..3u64 { cam[16u64 + i] = std.f32.from_bits(std.bytes.load_u32_le(uniforms, 128u64 + i * 4u64)) }
    let _ = wgpu_write_f32s(r.prev_light_cb0, cam.view_of())
}
'''
s=s[:j]+''.join(ind+l+'\n' for l in extra.splitlines())+s[j:]
rep('    fn set_preview_viewport(enabled: u32','''    fn set_preview_lighting(lights: [u8]) -> i32 {
        state.with { mut r =>
            if !r.initialized || lights.len() < 148u64 { return -1i32 }
            let f = Vec.filled(37u64, 0.0f32)
            for i in 0u64..37u64 { f[i] = std.f32.from_bits(std.bytes.load_u32_le(lights, i * 4u64)) }
            let light = Vec.filled(24u64, 0.0f32)
            for i in 0u64..3u64 { light[4u64 + i] = f[i]; light[8u64 + i] = f[3u64 + i] }
            let _ = wgpu_write_f32s(r.prev_light_cb1, light.view_of())
            let base = Vec.filled(48u64 * 4u64, 0.0f32)
            base[187u64] = 1.0f32; base[191u64] = 1.0f32
            let _ = wgpu_write_f32s(r.prev_light_cb0, base.view_of())
            let sky0 = Vec.filled(16u64, 0.0f32); sky0[7u64] = 1.0f32
            let _ = wgpu_write_f32s(r.prev_skylight_cb0, sky0.view_of())
            let sky1 = Vec.filled(130u64 * 4u64, 0.0f32)
            sky1[187u64] = 1.0f32
            for i in 0u64..3u64 { sky1[456u64 + i] = f[6u64 + i] }
            sky1[459u64] = 1.0f32
            for i in 0u64..28u64 { sky1[460u64 + i] = f[9u64 + i] }
            let _ = wgpu_write_f32s(r.prev_skylight_cb1, sky1.view_of())
            0i32
        }
    }
    fn set_preview_viewport(enabled: u32''')
save('gpu_renderer.blood',s,nl)

edit('gpu_targets.blood',[("    pub preview_skylight_bg: u64\n","    pub preview_skylight_bg: u64\n    pub preview_light_bg: u64\n"),
("preview_skylight_bg: 0u64,","preview_skylight_bg: 0u64, preview_light_bg: 0u64,"),
("t.preview_skylight_bg = gt_rel(t.preview_skylight_bg)","t.preview_skylight_bg = gt_rel(t.preview_skylight_bg); t.preview_light_bg = gt_rel(t.preview_light_bg)")])
edit('gpu_encode.blood',[("            let psl_bg = if r.targets.preview_skylight_bg != 0u64 { r.targets.preview_skylight_bg } else { r.targets.skylight_bg }\n            let eye_pv = gr_eye_vs_bg(r, false)\n            let _ = ge_fs_pass(enc, mut r.scratch_rp, r.targets.gbuf_dir_view, WGPU_LOAD_LOAD, r.pvs_h[44u64], psl_bg, eye_pv, vbo)\n",
"            let eye_pv = gr_eye_vs_bg(r, false)\n            let _ = ge_fs_pass(enc, mut r.scratch_rp, r.targets.gbuf_dir_view, WGPU_LOAD_LOAD, r.pvs_h[44u64], r.targets.preview_skylight_bg, eye_pv, vbo)\n            let _ = ge_fs_pass(enc, mut r.scratch_rp, r.targets.gbuf_dir_view, WGPU_LOAD_LOAD, r.pvs_h[64u64], r.targets.preview_light_bg, r.pvs_h[29u64], vbo)\n")])

s,nl=load('gpu_post_vs.blood')
a=s.index('        let tve = std.bytes.of_str("vs_tm_dxbc"); let tfe = std.bytes.of_str("fs_tm_dxbc")\n        p_h[39u64]')
b=s.index('\n    }\n',a)
s=s[:a]+'''        // The preview world's scene colour is composited with gamma only: no tonemapper, no exposure.
        let gamma_ps = wgpu_create_shader_str("@group(0) @binding(33) var t_scene: texture_2d<f32>;\\n@fragment fn fs_preview_gamma(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {\\n  let c = textureLoad(t_scene, vec2<i32>(pos.xy), 0).rgb;\\n  return vec4<f32>(pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2)), 1.0);\\n}\\n")
        let tve = std.bytes.of_str("vs_tm_dxbc"); let tfe = std.bytes.of_str("fs_preview_gamma")
        p_h[39u64] = WgpuFfi.create_render_pipeline(pl, st.vs_shader, tve.view_of(), gamma_ps, tfe.view_of(), pd.view_of())'''+s[b:]
save('gpu_post_vs.blood',s,nl)

edit('inventory_ui.blood',[
("    let scale = 0.01f32\n    let head_slot = base_slot\n","    // UI_PreviewWidget MeshScale 1.065 over UE centimetres.\n    let scale = 0.01f32 * 1.065f32\n    let head_slot = base_slot\n    upload_preview_scene_lighting(content_root)\n"),
("    // CharacterViewPanel_C::UI_PreviewWidget decoded FOV = 30 deg (~0.5236 rad), framing full standing survivor\n    let dist = 4.05f32\n",
 "    // UI_PreviewWidget: FOV 30, CameraDistance 80 x DefaultZoomMultiplier 5 around CameraPivotOffset z 100 cm.\n    let dist = 4.0f32\n"),
("    let eye = math.Vec3.new(sy * dist, 1.02f32, cy * dist)\n    let target = math.Vec3.new(0.0f32, 0.94f32, 0.0f32)\n",
 "    let eye = math.Vec3.new(sy * dist, 1.0f32, cy * dist)\n    let target = math.Vec3.new(0.0f32, 1.0f32, 0.0f32)\n"),
])

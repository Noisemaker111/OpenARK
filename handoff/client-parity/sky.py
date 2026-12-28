def edit(p, pairs):
    b=open(p,'rb').read().decode(); nl='\r\n' if '\r\n' in b else '\n'; b=b.replace('\r\n','\n')
    for a,c in pairs:
        assert b.count(a)==1,(p,a,b.count(a)); b=b.replace(a,c)
    open(p,'wb').write(b.replace('\n',nl).encode())

p='gpu_post_vs.blood'; t=open(p,'rb').read()
i=t.index(b'if skylight_ps != 0u64')
old=b'; wgpu_bgl_push_buf(mut b, 1u32, WGPU_STAGE_FRAGMENT)'
j=t.index(old,i); assert j-i<300
open(p,'wb').write(t[:j]+t[j+len(old):])
edit('gpu_renderer.blood',[
('    pub skylight_cb0: u64\n',''),
('    pub prev_skylight_cb0: u64\n',''),
('skylight_cb0: 0u64, skylight_cb1: 0u64,','skylight_cb1: 0u64,'),
('prev_skylight_cb0: 0u64, prev_skylight_cb1: 0u64,','prev_skylight_cb1: 0u64,'),
('r.skylight_cb0 != 0u64 && r.skylight_cb1 != 0u64','r.skylight_cb1 != 0u64'),
('wgpu_bg_push_buf(mut g, 0u32, r.skylight_cb0, 0u64, 64u64); wgpu_bg_push_buf(mut g, 1u32, r.skylight_cb1, 0u64, 130u64 * 16u64)','wgpu_bg_push_buf(mut g, 0u32, r.skylight_cb1, 0u64, 130u64 * 16u64)'),
('r.prev_skylight_cb0 != 0u64 && r.prev_skylight_cb1 != 0u64','r.prev_skylight_cb1 != 0u64'),
('wgpu_bg_push_buf(mut pg, 0u32, r.prev_skylight_cb0, 0u64, 64u64); wgpu_bg_push_buf(mut pg, 1u32, r.prev_skylight_cb1, 0u64, 130u64 * 16u64)','wgpu_bg_push_buf(mut pg, 0u32, r.prev_skylight_cb1, 0u64, 130u64 * 16u64)'),
('r.skylight_cb0 = WgpuFfi.create_buffer(64u64, cu); r.skylight_cb1','r.skylight_cb1'),
('r.prev_skylight_cb0 = WgpuFfi.create_buffer(64u64, cu); r.prev_skylight_cb1','r.prev_skylight_cb1'),
('            let sky0 = Vec.filled(16u64, 0.0f32); sky0[7u64] = 1.0f32\n            let _ = wgpu_write_f32s(r.prev_skylight_cb0, sky0.view_of())\n',''),
('b.push_u64_le(r.skylight_cb0); b.push_u64_le(r.skylight_cb1);','b.push_u64_le(0u64); b.push_u64_le(r.skylight_cb1);'),
])
edit('gpu_env.blood',[
('    let skylight_cb0 = std.bytes.load_u64_le(eb, 64u64)\n',''),
('    let pp_ibl_mult = if ps && st.pp_cfg[17u64] > 0.05f32 { st.pp_cfg[17u64] } else { 0.47f32 }\n','    let sky_light = if ps && st.pp_cfg[17u64] > 0.0f32 { st.pp_cfg[17u64] } else { 1.0f32 }\n'),
('''    let sky_cb0 = Vec.filled(16u64, 0.0f32)
    sky_cb0[7u64] = env_clamp(pp_ibl_mult, 0.30f32, 0.65f32)
''',''),
('    for c in 0u64..4u64 { sky_cb1[456u64 + c] = 1.0f32 }\n','''    // Row 114 `SkyLightColor`: white times the day cycle's `SkyLightComponent0.Intensity`.
    for c in 0u64..3u64 { sky_cb1[456u64 + c] = sky_light }
    sky_cb1[459u64] = 1.0f32
'''),
('    if skylight_cb0 != 0u64 { let _ = wgpu_write_f32s(skylight_cb0, sky_cb0.view_of()) }\n',''),
('tr[7u64] = sky_cb0[7u64]; tr[8u64] = pp_ibl_mult','tr[7u64] = sky_light; tr[8u64] = sky_light'),
])
edit('camera.blood',[('write_f32_le(mut ps, 68u64, ms.sky_ibl_mult)','write_f32_le(mut ps, 68u64, ms.skylight_intensity)')])

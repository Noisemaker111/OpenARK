def edit(p, pairs):
    b=open(p,'rb').read().decode(); nl='\r\n' if '\r\n' in b else '\n'; b=b.replace('\r\n','\n')
    for a,c in pairs:
        assert b.count(a)==1,(p,a,b.count(a)); b=b.replace(a,c)
    open(p,'wb').write(b.replace('\n',nl).encode())
edit('camera.blood',[('    for i in 0u64..28u64 { write_f32_le(mut ps, 196u64 + i * 4u64, ms.cooked_sky_sh[i]) }\n','    for i in 0u64..28u64 { write_f32_le(mut ps, 196u64 + i * 4u64, ms.cooked_sky_sh[i]) }\n    write_f32_le(mut ps, 308u64, ms.skylight_intensity)\n')])
edit('gpu_env.blood',[('    for c in 0u64..4u64 { sky_cb1[456u64 + c] = 1.0f32 }\n','''    // Row 114 `SkyLightColor`: white times the day cycle's `SkyLightComponent0.Intensity`.
    let sky_light = if ps && st.pp_cfg.len() >= 78u64 && st.pp_cfg[77u64] > 0.0f32 { st.pp_cfg[77u64] } else { 1.0f32 }
    for c in 0u64..3u64 { sky_cb1[456u64 + c] = sky_light }
    sky_cb1[459u64] = 1.0f32
''')])

def edit(p, pairs):
    b=open(p,'rb').read().decode(); nl='\r\n' if '\r\n' in b else '\n'; b=b.replace('\r\n','\n')
    for a,c in pairs:
        assert b.count(a)==1,(p,a); b=b.replace(a,c)
    open(p,'wb').write(b.replace('\n',nl).encode())
edit('blood-ark-client/slice_cmd.blood',[
("""    env_fx.apply_underwater_extinction(uw_ext, cam.position.y)
    let uni_buf = Vec.filled(UNIFORM_BYTES, 0u8)
""","""    if live_remote_snap.is_none() && cfg.connect_str.is_empty() && cfg.show_hud && cfg.weapon_name.is_empty() && !survivor_is_falling(slice, cam) {
        upload_unarmed_viewmodel(2040u32, 2041u32, dirs.content_root, cam, cfg.anim_time, cfg.max_tex)
    }
    env_fx.apply_underwater_extinction(uw_ext, cam.position.y)
    let uni_buf = Vec.filled(UNIFORM_BYTES, 0u8)
"""),
("""            slice.world_scale, job.width, job.height, 2750.0f32,
        )
        let sky = SkyParams""","""            slice.world_scale, job.width, job.height, 2750.0f32,
        )
        if job.show_hud { write_line("eye_above_ground_m=${cam.position.y - slice.sample_y_m(cam.position.x, cam.position.z)} above_sea_m=${cam.position.y - slice.sea_y_m}") }
        if job.show_hud && !survivor_is_falling(slice, cam) {
            upload_unarmed_viewmodel(2040u32, 2041u32, dirs.content_root, cam, 0.0f32, job.max_tex)
        } else {
            let _ = ArkWgpuHost.clear_mesh_slot(2040u32)
            let _ = ArkWgpuHost.clear_mesh_slot(2041u32)
        }
        let sky = SkyParams"""),
("""// ============================================================================
// Single-Process Multi-Scene Batch Renderer (`slice-batch`)""","""/// An eye metres above both the ground and the sea belongs to a falling survivor (`MOVE_Falling`),
/// whose speed blends the arms out of view. A standing eye is about 1.6 m up.
/// @derived UCharacterMovementComponent::PhysFalling (ShooterGame.pdb)
priv fn survivor_is_falling(slice: LoadedWorldSlice, cam: Camera) -> bool {
    cam.position.y > slice.sea_y_m && cam.position.y - slice.sample_y_m(cam.position.x, cam.position.z) > 4.0f32
}

// ============================================================================
// Single-Process Multi-Scene Batch Renderer (`slice-batch`)"""),
])

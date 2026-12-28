exec(open(__file__.replace('wire2','wire')).read().split("edit('day_cycle.blood'")[0])
edit('post_volumes.blood',[('''    match try pkg.resolve_name(std.bytes.load_i32_le(d, at), std.bytes.load_i32_le(d, at + 4u64)) {
        .Ok(n) => n
        .Err(_) => ""
    }
''','''    if (try pkg.resolve_name(std.bytes.load_i32_le(d, at), std.bytes.load_i32_le(d, at + 4u64))) is .Ok(n) { return n }
    ""
''')])
edit('slice_cmd.blood',[('    let gpu_passes = upload_ark_post_process_and_clouds(map_sky, dirs.content_root, cfg.max_tex)\n','    let gpu_passes = upload_ark_post_process_and_clouds(map_sky, dirs.content_root, cfg.max_tex)\n    let post_volumes = load_post_volumes(dirs.seekfree_root)\n    update_post_process_at(mut gpu_passes, map_sky, post_volumes.view_of(), dirs.content_root, math.Vec3.new(cfg.ue_x, cfg.ue_y, cfg.ue_z + cfg.eye_offset_z))\n')])

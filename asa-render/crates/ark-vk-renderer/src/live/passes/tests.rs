use super::*;

#[test]
fn draw_state_cache_skips_redundant_consecutive_state() {
    let mut cache = DrawStateCache::new();
    // First binds always miss (must set).
    assert!(cache.should_set_pipeline(PIPE_MESH_OPAQUE));
    assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 42, false));
    assert!(cache.should_set_material(PIPE_MESH_OPAQUE, 7));
    assert_eq!(cache.state_changes_saved(), 0);

    // Consecutive identical draws skip all three binds -> 3 saved.
    assert!(!cache.should_set_pipeline(PIPE_MESH_OPAQUE));
    assert!(!cache.should_set_mesh(PIPE_MESH_OPAQUE, 42, false));
    assert!(!cache.should_set_material(PIPE_MESH_OPAQUE, 7));
    assert_eq!(cache.state_changes_saved(), 3);

    // Same mesh, different material: only the material bind is needed.
    assert!(!cache.should_set_mesh(PIPE_MESH_OPAQUE, 42, false));
    assert!(cache.should_set_material(PIPE_MESH_OPAQUE, 9));
    assert_eq!(cache.state_changes_saved(), 4);

    // New mesh misses mesh bind; skinned-mesh key space never collides with static.
    assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 43, false));
    assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 43, true));
    assert_eq!(cache.state_changes_saved(), 4);
}

#[test]
fn draw_state_cache_pipeline_switch_invalidates_mesh_and_material() {
    let mut cache = DrawStateCache::new();
    assert!(cache.should_set_pipeline(PIPE_TERRAIN));
    assert!(cache.should_set_mesh(PIPE_TERRAIN, 5, false));
    assert!(cache.should_set_material(PIPE_TERRAIN, 5));

    // Same keys under a different pipeline must rebind (different layouts/pipelines).
    assert!(cache.should_set_pipeline(PIPE_MESH_OPAQUE));
    assert!(cache.should_set_mesh(PIPE_MESH_OPAQUE, 5, false));
    assert!(cache.should_set_material(PIPE_MESH_OPAQUE, 5));
    assert_eq!(cache.state_changes_saved(), 0);
}

#[test]
fn draw_state_cache_reset_forces_rebind_but_keeps_counter() {
    let mut cache = DrawStateCache::new();
    assert!(cache.should_set_pipeline(PIPE_MESH_SKINNED));
    assert!(cache.should_set_mesh(PIPE_MESH_SKINNED, 11, true));
    assert!(!cache.should_set_mesh(PIPE_MESH_SKINNED, 11, true));
    assert_eq!(cache.state_changes_saved(), 1);

    // Instance-slot switch: reset() forces rebinds, counter preserved.
    cache.reset();
    assert!(cache.should_set_pipeline(PIPE_MESH_SKINNED));
    assert!(cache.should_set_mesh(PIPE_MESH_SKINNED, 11, true));
    assert_eq!(cache.state_changes_saved(), 1);
    assert_eq!(
        cache,
        DrawStateCache {
            last_pipeline_id: Some(PIPE_MESH_SKINNED),
            last_mesh_key: Some((PIPE_MESH_SKINNED, 11, true)),
            last_material_bg_key: None,
            state_changes_saved: 1,
        }
    );
}

const FAR_VP: Mat4Fixture = [
    [1.0, 0.0, 0.0, 9.0],
    [0.0, 2.0, 0.0, 8.0],
    [0.0, 0.0, 3.0, 7.0],
    [0.0, 0.0, 0.0, 1.0],
];
type Mat4Fixture = [[f32; 4]; 4];
const FAR_SUN: [f32; 3] = [0.0, 0.0, 1.0];
const FAR_CAM: [f64; 3] = [100.0, 200.0, 300.0];

#[test]
fn far_shadow_cache_first_frame_always_renders() {
    let mut cache = FarShadowCache::new();
    assert!(!cache.valid);
    assert_eq!(cache.should_skip(0, FAR_SUN, FAR_CAM, 77), None);
    assert_eq!(cache.should_skip(5, FAR_SUN, FAR_CAM, 77), None);
    assert_eq!(cache.skips(), 0);
}

#[test]
fn far_shadow_cache_steady_next_frame_skips_then_refreshes() {
    let mut cache = FarShadowCache::new();
    cache.record_rendered(10, FAR_SUN, FAR_CAM, 77, FAR_VP);
    assert!(cache.valid);
    // Immediate next frame, steady sun/camera/draws: skip with the exact cached VP.
    assert_eq!(cache.should_skip(11, FAR_SUN, FAR_CAM, 77), Some(FAR_VP));
    assert_eq!(cache.skips(), 1);
    // Same frame again and two frames after the render: both must refresh
    // (`frame - last_frame >= 2` enforces the half-rate cadence).
    assert_eq!(cache.should_skip(10, FAR_SUN, FAR_CAM, 77), None);
    assert_eq!(cache.should_skip(12, FAR_SUN, FAR_CAM, 77), None);
    assert_eq!(cache.skips(), 1);
}

#[test]
fn far_shadow_cache_motion_sun_or_draw_change_forces_refresh() {
    let mut cache = FarShadowCache::new();
    cache.record_rendered(10, FAR_SUN, FAR_CAM, 77, FAR_VP);
    // Camera moved 201 cm (> 2 m) since the cached render.
    assert_eq!(cache.should_skip(11, FAR_SUN, [301.0, 200.0, 300.0], 77), None);
    // Camera moved exactly 200 cm: still skippable (limit is strict `>`).
    assert_eq!(cache.should_skip(11, FAR_SUN, [300.0, 200.0, 300.0], 77), Some(FAR_VP));
    // Sun rotated well past the dot-product threshold (dot ~0.995 < 0.999995).
    let rotated_sun = [0.1, 0.0, 0.994_987_44];
    assert_eq!(cache.should_skip(11, rotated_sun, FAR_CAM, 77), None);
    // Shadow draw signature changed.
    assert_eq!(cache.should_skip(11, FAR_SUN, FAR_CAM, 78), None);
}

#[test]
fn far_shadow_cache_nonfinite_fails_closed_and_invalidate_forces_refresh() {
    let mut cache = FarShadowCache::new();
    cache.record_rendered(10, FAR_SUN, FAR_CAM, 77, FAR_VP);
    assert_eq!(cache.should_skip(11, [f32::NAN, 0.0, 1.0], FAR_CAM, 77), None);
    assert_eq!(cache.should_skip(11, FAR_SUN, [f64::INFINITY, 200.0, 300.0], 77), None);
    assert_eq!(cache.should_skip(11, [f32::INFINITY, 0.0, 1.0], FAR_CAM, 77), None);
    // A poisoned cached render must never be reused either.
    cache.record_rendered(20, [f32::NAN, 0.0, 1.0], FAR_CAM, 77, FAR_VP);
    assert_eq!(cache.should_skip(21, [f32::NAN, 0.0, 1.0], FAR_CAM, 77), None);
    // Invalidate (scene reset / replay frame 0) forces a clean render.
    cache.record_rendered(30, FAR_SUN, FAR_CAM, 77, FAR_VP);
    assert_eq!(cache.should_skip(31, FAR_SUN, FAR_CAM, 77), Some(FAR_VP));
    cache.invalidate();
    assert!(!cache.valid);
    assert_eq!(cache.should_skip(31, FAR_SUN, FAR_CAM, 77), None);
    cache.record_rendered(31, FAR_SUN, FAR_CAM, 77, FAR_VP);
    assert_eq!(cache.should_skip(32, FAR_SUN, FAR_CAM, 77), Some(FAR_VP));
}

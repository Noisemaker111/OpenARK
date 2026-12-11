//! Skeletal & first-person hand bone matrix evaluation (`LeaderPoseComponent` + `RefBasesInvMatrix`)
//! and per-frame GPU-skinned draw submission.

use ark_simd::frustum::FrustumPlanes6;
use ark_ue_bridge::extract::{SKEL_FLAG_ONLY_OWNER_SEE, SKEL_FLAG_OWNER_NO_SEE};
use ark_ue_bridge::host_abi::CameraSnapshot;
use ark_ue_bridge::live_mesh::{
    read_leader_pose_binding, read_leader_pose_bones, read_object_name, read_override_materials,
};
use ark_ue_bridge::{MemoryReader, RawProcessMemory, TransformPod};
use ark_vk_renderer::live::{LiveBoneMatrix, LiveSkinnedDraw, LiveSkinnedInstance};

use super::cache_tex::build_instance_shading;
use super::{
    contains_camera, transform_rows, world_aabb, Affine, LiveState, SHADOW_CASCADE_DIST_SQ,
    SKELETAL_KEY_BIT, SKEL_SKIN_MAX_DIST_SQ, STATIC_MIN_PROJ_RATIO_SQ,
};

impl LiveState {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_skeletal_draws(
        &mut self,
        mem: &RawProcessMemory,
        exe_base: u64,
        camera: CameraSnapshot,
        frustum: &FrustumPlanes6,
        sun_frustum: &FrustumPlanes6,
        skinned_instances: &mut Vec<LiveSkinnedInstance>,
        skinned_draws: &mut Vec<LiveSkinnedDraw>,
        bone_matrices: &mut Vec<LiveBoneMatrix>,
        near_skel_diags: &mut Vec<String>,
    ) -> (u32, u32, u32) {
        let mut skeletal_input_count = 0u32;
        let mut skeletal_drawn = 0u32;
        let mut behind_shadow_drawn = 0u32;

        for i in 0..self.skeletal.len() {
            let pod = self.skeletal[i];
            if !self.logged_profile {
                let dx = pod.transform.translation_xyz[0] - camera.origin[0];
                let dy = pod.transform.translation_xyz[1] - camera.origin[1];
                let dz = pod.transform.translation_xyz[2] - camera.origin[2];
                let d_cm = (dx * dx + dy * dy + dz * dz).sqrt();
                if d_cm < 400.0 {
                    let mname = read_object_name(mem, exe_base, pod.skinned_asset_ptr)
                        .unwrap_or_else(|| "?".into());
                    let has_meta = self
                        .skeletal_meshes
                        .get(&pod.skinned_asset_ptr)
                        .is_some_and(|m| m.is_some());
                    let extra = if (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0 {
                        let leader_idx = mem.read_i32(pod.component_ptr + 0x738).unwrap_or(-1);
                        let a0 = mem
                            .read_tarray_header(pod.component_ptr + 0x7A0)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        let a1 = mem
                            .read_tarray_header(pod.component_ptr + 0x7B0)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        let ed = mem.read_i32(pod.component_ptr + 0x804).unwrap_or(-1);
                        let rd = mem.read_i32(pod.component_ptr + 0x808).unwrap_or(-1);
                        let t1040 = mem
                            .read_tarray_header(pod.component_ptr + 0x1040)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        let bc0 = mem
                            .read_tarray_header(pod.component_ptr + 0x0BC0)
                            .map(|h| h.num)
                            .unwrap_or(0);
                        format!(" [leader={leader_idx} a0={a0} a1={a1} ed={ed} rd={rd} t1040={t1040} bc0={bc0}]")
                    } else {
                        String::new()
                    };
                    near_skel_diags.push(format!(
                        "{mname} vis={} hid={} dist={:.0}cm ownerNoSee={} onlyOwner={} bones={} cached={}{extra}",
                        pod.visible,
                        pod.hidden_in_game,
                        d_cm,
                        (pod._pad & SKEL_FLAG_OWNER_NO_SEE) != 0,
                        (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0,
                        pod.bone_count,
                        has_meta,
                    ));
                }
            }
            if pod.visible == 0 || pod.hidden_in_game != 0 {
                continue;
            }
            skeletal_input_count = skeletal_input_count.saturating_add(1);
            let owner_no_see = (pod._pad & SKEL_FLAG_OWNER_NO_SEE) != 0;
            let only_owner_see = (pod._pad & SKEL_FLAG_ONLY_OWNER_SEE) != 0;

            let Some(Some(skel_meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };
            let rows = transform_rows(pod.transform, camera.origin);
            let (wc, we, radius) = world_aabb(rows, skel_meta.meta.center, skel_meta.meta.extent);
            let dist_sq = wc[0] * wc[0] + wc[1] * wc[1] + wc[2] * wc[2];

            // Skip player's own 3P body/head enclosing the first-person camera (`bOwnerNoSee`).
            if owner_no_see && dist_sq < 250.0 * 250.0 {
                continue;
            }
            // Allow 1P arms (`only_owner_see` OR precomputed `FPV`/`Arms`/`1P`/`Hands` mesh name) near camera!
            let is_fpv_arms = only_owner_see || skel_meta.is_fpv_arms;
            let near_bound = radius + 50.0;
            // Stage 3.1: the camera-inside-bounds skip exists only for the local
            // player's own body (`bOwnerNoSee`). A wild dino standing next to the
            // camera (e.g. the shoreline Ankylosaurus) has an AABB that easily
            // contains the camera point and was wrongly skipped entirely.
            if should_skip_enclosing_skeletal(
                is_fpv_arms,
                owner_no_see,
                dist_sq,
                near_bound,
                contains_camera(rows, skel_meta.meta.center, skel_meta.meta.extent),
            ) {
                continue;
            }
            let in_cam = is_fpv_arms
                || frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            let in_sun = !is_fpv_arms
                && dist_sq <= SHADOW_CASCADE_DIST_SQ
                && radius >= 60.0
                && sun_frustum.intersects_aabb_ce(wc[0], wc[1], wc[2], we[0], we[1], we[2]);
            if !in_cam && !in_sun {
                continue;
            }
            if in_cam
                && !is_fpv_arms
                && dist_sq > 250_000.0
                && radius * radius < dist_sq * STATIC_MIN_PROJ_RATIO_SQ
            {
                continue;
            }

            let override_mat0 = match self.skel_override_mat0.get(&pod.component_ptr) {
                Some(&m) => m,
                None => {
                    let m = read_override_materials(mem, pod.component_ptr)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    self.skel_override_mat0.insert(pod.component_ptr, m);
                    if m != 0 {
                        self.ensure_material(mem, exe_base, m);
                    }
                    m
                }
            };

            let Some(Some(skel_meta)) = self.skeletal_meshes.get(&pod.skinned_asset_ptr) else {
                continue;
            };

            let bone_base = bone_matrices.len() as u32;
            let bone_count = if skel_meta.has_skin_weights
                && !skel_meta.inv_bind_matrices.is_empty()
                && (is_fpv_arms || dist_sq <= SKEL_SKIN_MAX_DIST_SQ)
            {
                if pod.bone_buffer_ptr != 0 && pod.bone_count > 0 {
                    append_skin_bone_palette(
                        mem,
                        pod.bone_buffer_ptr,
                        pod.bone_count as usize,
                        &skel_meta.inv_bind_matrices,
                        &mut self.raw_bone_scratch,
                        bone_matrices,
                    )
                } else {
                    let cached_binding = self
                        .leader_pose_cache
                        .entry(pod.component_ptr)
                        .or_insert_with(|| {
                            read_leader_pose_binding(mem, exe_base, pod.component_ptr)
                        });
                    if let Some((leader_ptr, bone_map)) = cached_binding.as_ref() {
                        if let Some(leader_pod) = self.skeletal.iter().find(|s| {
                            s.component_ptr == *leader_ptr
                                && s.bone_buffer_ptr != 0
                                && s.bone_count > 0
                        }) {
                            append_skin_bone_palette_remapped(
                                mem,
                                leader_pod.bone_buffer_ptr,
                                leader_pod.bone_count as usize,
                                bone_map,
                                &skel_meta.inv_bind_matrices,
                                &mut self.raw_bone_scratch,
                                bone_matrices,
                            )
                        } else if let Some((leader_buf, leader_cnt, fresh_map)) =
                            read_leader_pose_bones(mem, exe_base, pod.component_ptr)
                        {
                            append_skin_bone_palette_remapped(
                                mem,
                                leader_buf,
                                leader_cnt as usize,
                                &fresh_map,
                                &skel_meta.inv_bind_matrices,
                                &mut self.raw_bone_scratch,
                                bone_matrices,
                            )
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                }
            } else {
                0
            };

            let mesh_key = pod.skinned_asset_ptr | SKELETAL_KEY_BIT;
            let cast_shadow = !is_fpv_arms && dist_sq <= SHADOW_CASCADE_DIST_SQ;
            let shadow_only = !in_cam;

            let mut emitted_any = false;
            for sec in &skel_meta.meta.near_sections {
                let mat_ptr = if sec.material_index == 0 && override_mat0 != 0 {
                    override_mat0
                } else {
                    skel_meta
                        .meta
                        .material_ptrs
                        .get(sec.material_index as usize)
                        .copied()
                        .unwrap_or(0)
                };
                let mat_info = self.materials.get(&mat_ptr);
                if mat_info.is_some_and(|m| m.skip_material) {
                    continue;
                }
                let (inst, alpha_masked, two_sided, tex_key) =
                    build_instance_shading(rows, &skel_meta.meta, mat_info, false);
                let inst_idx = skinned_instances.len() as u32;
                skinned_instances.push(LiveSkinnedInstance {
                    rows: inst.rows,
                    tint: inst.tint,
                    material_params: inst.material_params,
                    bone_base,
                    bone_count,
                    _pad: [0; 2],
                });
                skinned_draws.push(LiveSkinnedDraw {
                    mesh_key,
                    texture_key: tex_key,
                    indices: sec.first_index..(sec.first_index + sec.num_triangles * 3),
                    instances: inst_idx..(inst_idx + 1),
                    alpha_masked,
                    two_sided,
                    cast_shadow,
                    shadow_only,
                });
                emitted_any = true;
            }
            if emitted_any {
                if shadow_only {
                    behind_shadow_drawn += 1;
                } else {
                    skeletal_drawn += 1;
                }
            }
        }

        (skeletal_input_count, skeletal_drawn, behind_shadow_drawn)
    }
}

/// Reads live LWC `FTransform` bones from a `LeaderPoseComponent` (`+0x738`) and maps them through
/// `LeaderBoneMap` (`+0x830`) to compute `skin[b] = LeaderComponentSpace[map[b]] * RefBasesInvMatrix[b]`
/// (animates `AShooterCharacter::Mesh1P` 1P hands and attached armor/clothing!).
pub fn append_skin_bone_palette_remapped(
    reader: &impl MemoryReader,
    leader_bone_buffer_ptr: u64,
    leader_bone_count: usize,
    leader_bone_map: &[i32],
    inv_bind_matrices: &[Affine],
    scratch: &mut Vec<u8>,
    out_bones: &mut Vec<LiveBoneMatrix>,
) -> u32 {
    let lcount = leader_bone_count.min(1024);
    let fcount = inv_bind_matrices.len().min(512);
    if lcount == 0 || fcount == 0 {
        return 0;
    }
    let byte_len = lcount * 96;
    scratch.resize(byte_len, 0);
    if !reader.read_bytes(leader_bone_buffer_ptr, scratch) {
        return 0;
    }
    out_bones.reserve(fcount);
    for b in 0..fcount {
        let mapped = if !leader_bone_map.is_empty() {
            leader_bone_map.get(b).copied().unwrap_or(-1)
        } else {
            b as i32
        };
        if mapped < 0 || (mapped as usize) >= lcount {
            out_bones.push(LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            });
            continue;
        }
        let base = (mapped as usize) * 96;
        let f64_at = |off: usize| -> f64 {
            f64::from_le_bytes(scratch[base + off..base + off + 8].try_into().unwrap())
        };
        let bone_tr = TransformPod {
            rotation_xyzw: [f64_at(0), f64_at(8), f64_at(16), f64_at(24)],
            translation_xyz: [f64_at(32), f64_at(40), f64_at(48)],
            scale_xyz: [f64_at(64), f64_at(72), f64_at(80)],
        };
        let comp = transform_rows(bone_tr, [0.0, 0.0, 0.0]);
        let skin = mul_affine(comp, inv_bind_matrices[b]);
        if skin.iter().flatten().all(|v| v.is_finite()) {
            out_bones.push(LiveBoneMatrix {
                row0: skin[0],
                row1: skin[1],
                row2: skin[2],
            });
        } else {
            out_bones.push(LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            });
        }
    }
    fcount as u32
}

/// Reads live LWC `FTransform` component-space bones (`96 B` each) and computes
/// `skin[b] = ComponentSpace[b] * RefBasesInvMatrix[b]` into `out_bones`.
pub fn append_skin_bone_palette(
    reader: &impl MemoryReader,
    bone_buffer_ptr: u64,
    bone_count: usize,
    inv_bind_matrices: &[Affine],
    scratch: &mut Vec<u8>,
    out_bones: &mut Vec<LiveBoneMatrix>,
) -> u32 {
    let count = bone_count.min(inv_bind_matrices.len()).min(512);
    if count == 0 {
        return 0;
    }
    let byte_len = count * 96;
    scratch.resize(byte_len, 0);
    if !reader.read_bytes(bone_buffer_ptr, scratch) {
        return 0;
    }
    out_bones.reserve(count);
    for b in 0..count {
        let base = b * 96;
        let f64_at = |off: usize| -> f64 {
            f64::from_le_bytes(scratch[base + off..base + off + 8].try_into().unwrap())
        };
        let bone_tr = TransformPod {
            rotation_xyzw: [f64_at(0), f64_at(8), f64_at(16), f64_at(24)],
            translation_xyz: [f64_at(32), f64_at(40), f64_at(48)],
            scale_xyz: [f64_at(64), f64_at(72), f64_at(80)],
        };
        let comp = transform_rows(bone_tr, [0.0, 0.0, 0.0]);
        let skin = mul_affine(comp, inv_bind_matrices[b]);
        if skin.iter().flatten().all(|v| v.is_finite()) {
            out_bones.push(LiveBoneMatrix {
                row0: skin[0],
                row1: skin[1],
                row2: skin[2],
            });
        } else {
            out_bones.push(LiveBoneMatrix {
                row0: [1.0, 0.0, 0.0, 0.0],
                row1: [0.0, 1.0, 0.0, 0.0],
                row2: [0.0, 0.0, 1.0, 0.0],
            });
        }
    }
    count as u32
}

/// Camera-inside-bounds skip predicate: only the local player's own body
/// (`bOwnerNoSee`, never 1P arms) may be skipped for enclosing the camera.
/// Wild dinos near the camera must always draw (Stage 3.1 shoreline Ankylosaurus).
#[inline]
pub(super) fn should_skip_enclosing_skeletal(
    is_fpv_arms: bool,
    owner_no_see: bool,
    dist_sq: f32,
    near_bound_cm: f32,
    contains_cam: bool,
) -> bool {
    !is_fpv_arms && owner_no_see && dist_sq <= near_bound_cm * near_bound_cm && contains_cam
}

#[inline]
pub fn mul_affine(a: Affine, b: Affine) -> Affine {
    std::array::from_fn(|r| {
        [
            a[r][0] * b[0][0] + a[r][1] * b[1][0] + a[r][2] * b[2][0],
            a[r][0] * b[0][1] + a[r][1] * b[1][1] + a[r][2] * b[2][1],
            a[r][0] * b[0][2] + a[r][1] * b[1][2] + a[r][2] * b[2][2],
            a[r][0] * b[0][3] + a[r][1] * b[1][3] + a[r][2] * b[2][3] + a[r][3],
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::should_skip_enclosing_skeletal;

    #[test]
    fn enclosing_skip_applies_only_to_owner_body_not_wild_dinos() {
        // Shoreline Ankylosaurus ~2 m from camera: center distance 200 cm inside the
        // radius+50 bound (370 cm) and the camera inside its AABB — must NOT skip.
        assert!(!should_skip_enclosing_skeletal(
            false,
            false,
            200.0 * 200.0,
            370.0,
            true
        ));
        // Local player's own 3P body enclosing the camera still skips.
        assert!(should_skip_enclosing_skeletal(
            false,
            true,
            200.0 * 200.0,
            370.0,
            true
        ));
        // 1P arms never skip; distant dinos never skip.
        assert!(!should_skip_enclosing_skeletal(
            true,
            true,
            100.0 * 100.0,
            370.0,
            true
        ));
        assert!(!should_skip_enclosing_skeletal(
            false,
            false,
            5_000.0 * 5_000.0,
            370.0,
            true
        ));
    }
}

//! Survivor & creature skeleton representation, FK evaluation, analytical 2-bone arm IK
//! with soft reach clamping & elbow pole targeting, forearm twist distribution, and
//! anatomical bone mapping for BOTH real ARK survivor rigs:
//! - Third-person (`human_male_tpv.uasset`, 92 bones: `Lft_Arm_Clav000_JNT_SKL`, ...)
//! - First-person (`human_male_fpv.uasset`, 76 bones: `l_shoulder`, `l_arm`, `l_elbow`, ...)

use crate::math::{Quat, Transform, Vec3};

#[derive(Clone, Debug)]
pub struct BoneInfo {
    pub name: String,
    pub parent: i32,
}

/// Complete skeleton metadata extracted from UE4 `FReferenceSkeleton` (offline or live in-game).
#[derive(Clone, Debug)]
pub struct Skeleton {
    pub bones: Vec<BoneInfo>,
    pub ref_pose: Vec<Transform>,
}

impl Skeleton {
    pub fn find_bone(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name.eq_ignore_ascii_case(name))
    }

    pub fn find_any(&self, candidates: &[&str]) -> Option<usize> {
        for c in candidates {
            if let Some(i) = self.find_bone(c) {
                return Some(i);
            }
        }
        None
    }

    pub fn fill_space_bases(&self, local: &[Transform], out_cs: &mut Vec<Transform>) {
        out_cs.resize(self.bones.len(), Transform::IDENTITY);
        for i in 0..self.bones.len() {
            let l = local.get(i).copied().unwrap_or(Transform::IDENTITY);
            let p = self.bones[i].parent;
            if p >= 0 && (p as usize) < i {
                out_cs[i] = out_cs[p as usize].mul(l);
            } else {
                out_cs[i] = l;
            }
        }
    }

    /// Computes reference component-space transforms.
    pub fn ref_space_bases(&self) -> Vec<Transform> {
        let mut cs = Vec::with_capacity(self.bones.len());
        self.fill_space_bases(&self.ref_pose, &mut cs);
        cs
    }
}

/// One articulated arm (clavicle -> upper arm -> forearm -> hand -> twist bones -> 5 fingers).
#[derive(Clone, Debug, Default)]
pub struct ArmRig {
    pub clavicle: Option<usize>,
    pub upper: Option<usize>,
    pub upper_twist: Option<usize>,
    pub lower: Option<usize>,
    pub lower_twist: Vec<usize>,
    pub hand: Option<usize>,
    /// Five fingers `[Thumb, Index, Middle, Ring, Little]`, each up to 4 phalanx bone indices.
    pub fingers: [Vec<usize>; 5],
    /// Rest component-space palm forward direction (wrist -> middle knuckle).
    pub rest_palm_fwd: Vec3,
    /// Rest component-space palm inward/down normal (out of the palm face).
    pub rest_palm_normal: Vec3,
    /// Rest upper-arm & forearm bone lengths in cm / UU.
    pub upper_len: f32,
    pub lower_len: f32,
    pub is_left: bool,
}

impl ArmRig {
    pub fn is_valid(&self) -> bool {
        self.upper.is_some() && self.lower.is_some() && self.hand.is_some()
    }
}

/// Kind of survivor skeleton detected automatically from bone names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RigKind {
    ThirdPerson,
    FirstPerson,
}

/// Resolved survivor bone indices (works identically for male/female TPV and FPV arms!).
#[derive(Clone, Debug)]
pub struct SurvivorRig {
    pub kind: RigKind,
    pub pelvis: Option<usize>,
    pub spine: Vec<usize>,
    pub chest: Option<usize>,
    pub neck: Vec<usize>,
    pub head: Option<usize>,
    pub left: ArmRig,
    pub right: ArmRig,
    pub left_hip: Option<usize>,
    pub right_hip: Option<usize>,
    pub left_knee: Option<usize>,
    pub right_knee: Option<usize>,
}

fn measure_arm(_skel: &Skeleton, ref_cs: &[Transform], arm: &mut ArmRig) {
    let (Some(u), Some(l), Some(h)) = (arm.upper, arm.lower, arm.hand) else {
        return;
    };
    let pu = ref_cs[u].translation();
    let pl = ref_cs[l].translation();
    let ph = ref_cs[h].translation();
    arm.upper_len = (pl - pu).len().max(1.0);
    arm.lower_len = (ph - pl).len().max(1.0);

    // Derive palm basis directly from the actual skeleton's index/middle/little knuckles!
    let idx_k = arm.fingers[1].first().copied().map(|i| ref_cs[i].translation());
    let mid_k = arm.fingers[2].first().copied().map(|i| ref_cs[i].translation());
    let lit_k = arm.fingers[4].first().copied().map(|i| ref_cs[i].translation());
    let fwd = match mid_k.or(idx_k) {
        Some(k) => (k - ph).normalized_or(Vec3::Y),
        None => (ph - pl).normalized_or(Vec3::Y),
    };
    let palm_norm = match (idx_k, lit_k) {
        (Some(ix), Some(lt)) => {
            // Component space is (+X left, +Y forward, +Z up), mirrored against the usual handedness: the
            // left palm faces along (little -> index) x fwd, the side the thumb and relaxed fingers lie on.
            let side = (ix - lt).normalized_or(Vec3::Y);
            let n = if arm.is_left { side.cross(fwd) } else { fwd.cross(side) };
            n.normalized_or(if arm.is_left { -Vec3::X } else { Vec3::X })
        }
        _ => if arm.is_left { -Vec3::X } else { Vec3::X },
    };
    arm.rest_palm_fwd = fwd;
    arm.rest_palm_normal = palm_norm;
}

impl SurvivorRig {
    /// Detects TPV vs FPV survivor rig from `skel`'s bone names and measures exact rest geometry.
    pub fn from_skeleton(skel: &Skeleton) -> Option<Self> {
        let ref_cs = skel.ref_space_bases();
        let is_fpv = skel.find_bone("l_elbow").is_some() && skel.find_bone("r_elbow").is_some();
        if is_fpv {
            let mut left = ArmRig {
                is_left: true,
                clavicle: skel.find_bone("l_shoulder"),
                upper: skel.find_bone("l_arm"),
                upper_twist: skel.find_bone("l_armTwist"),
                lower: skel.find_bone("l_elbow"),
                lower_twist: ["l_forearmTwist1", "l_forearmTwist2"]
                    .iter()
                    .filter_map(|n| skel.find_bone(n))
                    .collect(),
                hand: skel.find_any(&["l_wrist2", "l_wrist1"]),
                fingers: [
                    ["l_fingerA2", "l_fingerA3", "l_fingerA4"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["l_fingerB1", "l_fingerB2", "l_fingerB3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["l_fingerC1", "l_fingerC2", "l_fingerC3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["l_fingerD1", "l_fingerD2", "l_fingerD3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["l_fingerE1", "l_fingerE2", "l_fingerE3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                ],
                ..Default::default()
            };
            let mut right = ArmRig {
                is_left: false,
                clavicle: skel.find_bone("r_shoulder"),
                upper: skel.find_bone("r_arm"),
                upper_twist: skel.find_bone("r_armTwist"),
                lower: skel.find_bone("r_elbow"),
                lower_twist: ["r_forearmTwist1", "r_forearmTwist2"]
                    .iter()
                    .filter_map(|n| skel.find_bone(n))
                    .collect(),
                hand: skel.find_any(&["r_wrist2", "r_wrist1"]),
                fingers: [
                    ["r_fingerA2", "r_fingerA3", "r_fingerA4"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["r_fingerB1", "r_fingerB2", "r_fingerB3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["r_fingerC1", "r_fingerC2", "r_fingerC3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["r_fingerD1", "r_fingerD2", "r_fingerD3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                    ["r_fingerE1", "r_fingerE2", "r_fingerE3"].iter().filter_map(|n| skel.find_bone(n)).collect(),
                ],
                ..Default::default()
            };
            measure_arm(skel, &ref_cs, &mut left);
            measure_arm(skel, &ref_cs, &mut right);
            if !left.is_valid() || !right.is_valid() {
                return None;
            }
            return Some(Self {
                kind: RigKind::FirstPerson,
                pelvis: None,
                spine: Vec::new(),
                chest: None,
                neck: Vec::new(),
                head: None,
                left,
                right,
                left_hip: None,
                right_hip: None,
                left_knee: None,
                right_knee: None,
            });
        }

        // Third-person ARK survivor (`human_male_tpv.uasset` / `human_female_tpv.uasset`)
        let mut left = ArmRig {
            is_left: true,
            clavicle: skel.find_bone("Lft_Arm_Clav000_JNT_SKL"),
            upper: skel.find_bone("Lft_Arm_001Tear000_JNT_SKL"),
            upper_twist: skel.find_bone("Lft_Arm_001Tear003_JNT_SKL"),
            lower: skel.find_bone("Lft_Arm_002Tear000_JNT_SKL"),
            lower_twist: skel.find_bone("Lft_Arm_002Tear003_JNT_SKL").into_iter().collect(),
            hand: skel.find_bone("Lft_Arm_002Tear006_JNT_SKL"),
            fingers: [
                ["Lft_Thumb_000_JNT_SKL", "Lft_Thumb_001_JNT_SKL", "Lft_Thumb_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Lft_IndexFinger_000_JNT_SKL", "Lft_IndexFinger_001_JNT_SKL", "Lft_IndexFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Lft_MiddleFinger_000_JNT_SKL", "Lft_MiddleFinger_001_JNT_SKL", "Lft_MiddleFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Lft_RingFinger_000_JNT_SKL", "Lft_RingFinger_001_JNT_SKL", "Lft_RingFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Lft_LittleFinger_000_JNT_SKL", "Lft_LittleFinger_001_JNT_SKL", "Lft_LittleFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
            ],
            ..Default::default()
        };
        let mut right = ArmRig {
            is_left: false,
            clavicle: skel.find_bone("Rht_Arm_Clav000_JNT_SKL"),
            upper: skel.find_bone("Rht_Arm_001Tear000_JNT_SKL"),
            upper_twist: skel.find_bone("Rht_Arm_001Tear003_JNT_SKL"),
            lower: skel.find_bone("Rht_Arm_002Tear000_JNT_SKL"),
            lower_twist: skel.find_bone("Rht_Arm_002Tear003_JNT_SKL").into_iter().collect(),
            hand: skel.find_bone("Rht_Arm_002Tear006_JNT_SKL"),
            fingers: [
                ["Rht_Thumb_000_JNT_SKL", "Rht_Thumb_001_JNT_SKL", "Rht_Thumb_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Rht_IndexFinger_000_JNT_SKL", "Rht_IndexFinger_001_JNT_SKL", "Rht_IndexFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Rht_MiddleFinger_000_JNT_SKL", "Rht_MiddleFinger_001_JNT_SKL", "Rht_MiddleFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Rht_RingFinger_000_JNT_SKL", "Rht_RingFinger_001_JNT_SKL", "Rht_RingFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
                ["Rht_LittleFinger_000_JNT_SKL", "Rht_LittleFinger_001_JNT_SKL", "Rht_LittleFinger_002_JNT_SKL"]
                    .iter().filter_map(|n| skel.find_bone(n)).collect(),
            ],
            ..Default::default()
        };
        measure_arm(skel, &ref_cs, &mut left);
        measure_arm(skel, &ref_cs, &mut right);
        if !left.is_valid() || !right.is_valid() {
            return None;
        }
        Some(Self {
            kind: RigKind::ThirdPerson,
            pelvis: skel.find_bone("Cnt_Pelvis_000_JNT_SKL"),
            spine: ["Cnt_Spine_001_JNT_SKL", "Cnt_Spine_002_JNT_SKL", "Cnt_Spine_003_JNT_SKL"]
                .iter().filter_map(|n| skel.find_bone(n)).collect(),
            chest: skel.find_bone("Cnt_Chest_000_JNT_SKL"),
            neck: ["Cnt_Neck_Joint000_JNT_SKL", "Cnt_Neck_Joint001_JNT_SKL"]
                .iter().filter_map(|n| skel.find_bone(n)).collect(),
            head: skel.find_bone("Cnt_Head_JNT_SKL"),
            left,
            right,
            left_hip: skel.find_bone("Lft_Leg_001Tear000_JNT_SKL"),
            right_hip: skel.find_bone("Rht_Leg_001Tear000_JNT_SKL"),
            left_knee: skel.find_bone("Lft_Leg_002Tear000_JNT_SKL"),
            right_knee: skel.find_bone("Rht_Leg_002Tear000_JNT_SKL"),
        })
    }
}

/// Applies a component-space delta rotation `delta_cs` around bone `idx`'s pivot,
/// writing back cleanly into `local[idx]` and updating `cs` via `fill_space_bases` when needed.
pub fn apply_cs_rotation(
    skel: &Skeleton,
    local: &mut [Transform],
    cs: &mut Vec<Transform>,
    idx: usize,
    delta_cs: Quat,
    weight: f32,
) {
    let w = weight.clamp(0.0, 1.0);
    if w <= 1e-4 {
        return;
    }
    let p = skel.bones[idx].parent;
    let parent_q = if p >= 0 { cs[p as usize].quat() } else { Quat::IDENTITY };
    let cur_cs = cs[idx].quat();
    let target_cs = Quat::IDENTITY.slerp(delta_cs, w).mul(cur_cs).normalized();
    let new_local = parent_q.conj().mul(target_cs).normalized();
    local[idx].set_quat(new_local);
    skel.fill_space_bases(local, cs);
}

/// Exact analytical 2-bone arm IK solver with soft max-reach compression (prevents robotic knee/elbow pops!),
/// clavicle subtle auto-shrug toward high/forward targets, smooth elbow pole orientation, wrist palm-frame
/// orientation, and anatomical finger curl/splay.
#[derive(Clone, Copy, Debug)]
pub struct ArmIkTarget {
    /// Target wrist position in component space (`+X` left, `+Y` forward, `+Z` up).
    pub wrist_pos: Vec3,
    /// Elbow pole hint in component space (where the elbow points).
    pub elbow_pole: Vec3,
    /// Desired direction the fingers point (unit vector in CS).
    pub palm_fwd: Vec3,
    /// Desired direction out of the palm face (unit vector in CS).
    pub palm_normal: Vec3,
    /// Per-finger curl angles in radians `[Thumb, Index, Middle, Ring, Little]`.
    pub finger_curl: [f32; 5],
    /// Per-finger splay spread radians (`+` fans fingers apart).
    pub finger_splay: f32,
    /// Blend weight (`0.0` = pure underlying UE4 animation, `1.0` = full cast pose).
    pub weight: f32,
    /// Shoulder/clavicle lift boost (`0.0..=1.0`).
    pub clav_follow: f32,
    /// Most the wrist may roll either way from the rest forearm, radians.
    pub max_roll: f32,
    /// Most the wrist may bend off the line of the forearm, radians.
    pub max_bend: f32,
}

/// The roll a casting wrist keeps to; a hand holding or turning something goes further.
pub const CAST_ROLL: f32 = 0.908;
pub const CAST_BEND: f32 = 0.419;

pub fn solve_arm_ik(
    skel: &Skeleton,
    arm: &ArmRig,
    local: &mut [Transform],
    cs: &mut Vec<Transform>,
    target: &ArmIkTarget,
    ref_cs: &[Transform],
) {
    let w = target.weight.clamp(0.0, 1.0);
    if w <= 1e-4 {
        return;
    }
    let (Some(u_idx), Some(l_idx), Some(h_idx)) = (arm.upper, arm.lower, arm.hand) else {
        return;
    };

    // 1. Subtle clavicle follow toward high/forward hand targets so casts never look pinned!
    if let Some(c_idx) = arm.clavicle {
        let clav_pos = cs[c_idx].translation();
        let rest_sh = ref_cs[u_idx].translation();
        let rest_dir = (rest_sh - clav_pos).normalized_or(if arm.is_left { Vec3::X } else { -Vec3::X });
        let reach_dir = (target.wrist_pos - clav_pos).normalized_or(rest_dir);
        let full_q = Quat::from_to(rest_dir, reach_dir);
        // Clamp clavicle follow gently (~22% of shoulder direction, anatomically natural).
        let clav_q = Quat::IDENTITY.slerp(full_q, 0.22 * target.clav_follow * w);
        apply_cs_rotation(skel, local, cs, c_idx, clav_q, 1.0);
    }

    // 2. Law of cosines with soft extension cap (never snaps rigid straight at 100% reach!).
    let sh_pos = cs[u_idx].translation();
    let el_cur = cs[l_idx].translation();
    let l1 = arm.upper_len;
    let l2 = arm.lower_len;
    let max_reach = (l1 + l2) * 0.965;
    let min_reach = (l1 - l2).abs() + 8.0;

    let to_target = target.wrist_pos - sh_pos;
    let raw_d = to_target.len();
    let dir = to_target.normalized_or(Vec3::Y);
    // Soft knee compression near full reach (smooth asymptotic shoulder-wrist ease).
    let d = if raw_d > max_reach * 0.88 {
        let excess = (raw_d - max_reach * 0.88) / (max_reach * 0.5);
        let soft = max_reach * 0.88 + (max_reach * 0.12) * excess.tanh();
        soft.clamp(min_reach, max_reach)
    } else {
        raw_d.clamp(min_reach, max_reach)
    };

    let cos_angle = ((l1 * l1 + d * d - l2 * l2) / (2.0 * l1 * d)).clamp(-0.999, 0.999);
    let sin_angle = (1.0 - cos_angle * cos_angle).max(0.0).sqrt();

    // Build elbow bend plane from `dir` and `elbow_pole`.
    let pole_vec = target.elbow_pole - sh_pos;
    let mut bend_dir = pole_vec - dir * pole_vec.dot(dir);
    if bend_dir.len_sq() < 1e-4 {
        bend_dir = Vec3::new(if arm.is_left { 0.8 } else { -0.8 }, -0.2, -0.6);
        bend_dir = bend_dir - dir * bend_dir.dot(dir);
    }
    bend_dir = bend_dir.normalized_or(-Vec3::Z);

    let desired_elbow = sh_pos + dir * (l1 * cos_angle) + bend_dir * (l1 * sin_angle);
    let desired_wrist = sh_pos + dir * d;

    // 3. Aim upper arm bone -> desired elbow, twisting around upper axis to keep elbow in plane.
    let cur_u_vec = (el_cur - sh_pos).normalized_or(Vec3::Z);
    let new_u_vec = (desired_elbow - sh_pos).normalized_or(Vec3::Z);
    let u_delta = Quat::from_to(cur_u_vec, new_u_vec);
    apply_cs_rotation(skel, local, cs, u_idx, u_delta, w);

    // Twist upper arm slightly so forearm plane aligns smoothly with pole vector.
    let el_after_u = cs[l_idx].translation();
    let wr_after_u = cs[h_idx].translation();
    let cur_l_vec = (wr_after_u - el_after_u).normalized_or(Vec3::Y);
    let new_l_vec = (desired_wrist - el_after_u).normalized_or(Vec3::Y);
    let l_delta = Quat::from_to(cur_l_vec, new_l_vec);
    apply_cs_rotation(skel, local, cs, l_idx, l_delta, w);

    // 4. Orient hand/wrist cleanly to desired `(palm_fwd, palm_normal)` frame!
    // Always keep basis strictly right-handed (det = +1) for BOTH hands: Y = Z x X = pn x pf.
    let ref_h_q = ref_cs[h_idx].quat();
    let forearm_dir = (cs[h_idx].translation() - cs[l_idx].translation()).normalized_or(Vec3::Y);
    let raw_pf = target.palm_fwd.normalized_or(forearm_dir);
    // Wrist bend clamp (`max_bend`) — prevents swan-neck kinks!
    let max_wrist_rad = target.max_bend;
    let pf = {
        let d = forearm_dir.dot(raw_pf).clamp(-1.0, 1.0);
        let ang = d.acos();
        if ang > max_wrist_rad {
            Quat::IDENTITY.slerp(Quat::from_to(forearm_dir, raw_pf), max_wrist_rad / ang).rotate(forearm_dir)
        } else {
            raw_pf
        }
    }
    .normalized_or(forearm_dir);
    let pn_raw = target.palm_normal - pf * target.palm_normal.dot(pf);
    let pn = pn_raw.normalized_or(arm.rest_palm_normal);
    let ps = pn.cross(pf).normalized_or(Vec3::Z);

    let r_pf = arm.rest_palm_fwd.normalized_or(Vec3::Y);
    let r_pn = (arm.rest_palm_normal - r_pf * arm.rest_palm_normal.dot(r_pf)).normalized_or(Vec3::X);
    let r_ps = r_pn.cross(r_pf).normalized_or(Vec3::Z);

    let cur_basis = Quat::from_basis(r_pf, r_ps, r_pn);
    let dst_basis = Quat::from_basis(pf, ps, pn);
    let hand_delta_from_ref = dst_basis.mul(cur_basis.conj()).normalized();
    let desired_hand_cs = hand_delta_from_ref.mul(ref_h_q).normalized();

    // Compute wrist twist in COMPONENT space (same space as `forearm_dir`!) relative to the
    // forearm's rest-aligned orientation — fixes the local-vs-CS axis mismatch that candy-wrapped wrists!
    let forearm_delta = cs[l_idx].quat().mul(ref_cs[l_idx].quat().conj()).normalized();
    let neutral_hand_cs = forearm_delta.mul(ref_h_q).normalized();
    let raw_rel_cs = desired_hand_cs.mul(neutral_hand_cs.conj()).normalized();
    let qv = Vec3::new(raw_rel_cs.x, raw_rel_cs.y, raw_rel_cs.z);
    let proj = forearm_dir * qv.dot(forearm_dir);
    let twist_unclamped = Quat::new(proj.x, proj.y, proj.z, raw_rel_cs.w).normalized();
    let twist_half = twist_unclamped.w.clamp(-1.0, 1.0).acos();
    // Clamp axial roll (`max_roll`) to prevent candy-wrapper skin collapses!
    let max_twist_half = target.max_roll * 0.5;
    let clamped_twist = if twist_half > max_twist_half {
        Quat::IDENTITY.slerp(twist_unclamped, max_twist_half / twist_half)
    } else {
        twist_unclamped
    };
    let swing_cs = raw_rel_cs.mul(twist_unclamped.conj()).normalized();
    let safe_hand_cs = clamped_twist.mul(swing_cs).mul(neutral_hand_cs).normalized();

    // Distribute 62% of axial twist smoothly along forearm twist bones first, then apply remaining hand orient!
    if !arm.lower_twist.is_empty() {
        let n_tw = arm.lower_twist.len() as f32;
        for (ti, &tb) in arm.lower_twist.iter().enumerate() {
            let frac = (ti + 1) as f32 / (n_tw + 1.0) * 0.62 * w;
            apply_cs_rotation(skel, local, cs, tb, Quat::IDENTITY.slerp(clamped_twist, frac), 1.0);
        }
    }
    let blended_hand_cs = cs[h_idx].quat().slerp(safe_hand_cs, w);
    let wrist_delta = blended_hand_cs.mul(cs[h_idx].quat().conj());
    apply_cs_rotation(skel, local, cs, h_idx, wrist_delta, 1.0);

    // 5. Anatomical finger curl & splay across all 5 fingers (computed directly from each finger's rest axis!).
    // The palm as the wrist really ended up: a clamped wrist stops short of the one asked for.
    let palm_norm_cur = cs[h_idx].quat().mul(ref_h_q.conj()).rotate(arm.rest_palm_normal).normalized_or(Vec3::X);
    for (fi, chain) in arm.fingers.iter().enumerate() {
        let curl = target.finger_curl[fi];
        let splay_factor = match fi {
            0 => -0.65,
            1 => -0.42,
            2 => -0.05,
            3 => 0.30,
            _ => 0.65,
        };
        for (pi, &bi) in chain.iter().enumerate() {
            if let Some(&child_i) = chain.get(pi + 1) {
                let b_pos = cs[bi].translation();
                let c_pos = cs[child_i].translation();
                let f_dir = (c_pos - b_pos).normalized_or(pf);
                // Curl axis lies in palm plane perpendicular to finger direction -> bends straight toward palm!
                let curl_axis = f_dir.cross(palm_norm_cur).normalized_or(Vec3::Y);
                let sign = if fi == 0 { 0.75 } else { 1.0 };
                let phal_scale = match pi { 0 => 0.72, 1 => 1.0, _ => 0.85 };
                let q_curl = Quat::from_axis_angle(curl_axis, curl * phal_scale * sign * w);
                let q_splay = if pi == 0 {
                    Quat::from_axis_angle(palm_norm_cur, target.finger_splay * splay_factor * w)
                } else {
                    Quat::IDENTITY
                };
                apply_cs_rotation(skel, local, cs, bi, q_splay.mul(q_curl), 1.0);
            } else {
                // Tip bone inherits proportional curl for soft natural curvature.
                let q_curl = Quat::from_axis_angle(
                    pf.cross(palm_norm_cur).normalized_or(Vec3::Y),
                    curl * 0.55 * w,
                );
                apply_cs_rotation(skel, local, cs, bi, q_curl, 1.0);
            }
        }
    }
}

/// Applies upper-body spine twist, lean, nod, AND athletic knee/hip bend when crouching
/// so feet stay grounded and every cast silhouette reads unmistakably in 3rd person!
#[allow(clippy::too_many_arguments)]
pub fn apply_body_attitude(
    skel: &Skeleton,
    rig: &SurvivorRig,
    local: &mut [Transform],
    cs: &mut Vec<Transform>,
    pelvis_drop_cm: f32,
    lean_fwd_rad: f32,
    twist_yaw_rad: f32,
    side_tilt_rad: f32,
    head_pitch_rad: f32,
    head_yaw_rad: f32,
    weight: f32,
) {
    let w = weight.clamp(0.0, 1.0);
    if rig.kind != RigKind::ThirdPerson || w <= 1e-4 {
        return;
    }
    let drop = (pelvis_drop_cm * w).clamp(-4.0, 32.0);
    if let Some(p_idx) = rig.pelvis {
        if drop.abs() > 0.05 {
            // Compute athletic hip+knee bend first and cap pelvis drop to the matching geometric
            // thigh+shin vertical drop so boots remain planted on z=0 (no sunken ankles!).
            let (hip_ang, knee_ang, geom_drop) = if drop > 1.0 {
                let crouch_ang = (drop / 26.0).clamp(0.0, 1.0) * 0.78;
                let ha = crouch_ang * 0.94;
                let ka = crouch_ang * 1.48;
                let net_shin = (ka - ha).abs();
                let gd = 44.0 * (1.0 - ha.cos()) + 42.0 * (1.0 - net_shin.cos());
                (crouch_ang, ka, gd.min(drop))
            } else {
                (0.0, 0.0, drop)
            };
            let mut t = local[p_idx].translation();
            let p_parent = skel.bones[p_idx].parent;
            let pq = if p_parent >= 0 { cs[p_parent as usize].quat() } else { Quat::IDENTITY };
            let delta_local = pq.conj().rotate(Vec3::new(0.0, 0.0, -geom_drop));
            t = t + delta_local;
            local[p_idx].set_translation(t);
            skel.fill_space_bases(local, cs);
            if hip_ang > 0.01 {
                if let Some(lh) = rig.left_hip {
                    apply_cs_rotation(skel, local, cs, lh, Quat::from_axis_angle(Vec3::X, hip_ang * 0.94), 1.0);
                }
                if let Some(rh) = rig.right_hip {
                    apply_cs_rotation(skel, local, cs, rh, Quat::from_axis_angle(Vec3::X, hip_ang * 0.76), 1.0);
                }
                if let Some(lk) = rig.left_knee {
                    apply_cs_rotation(skel, local, cs, lk, Quat::from_axis_angle(Vec3::X, -knee_ang), 1.0);
                }
                if let Some(rk) = rig.right_knee {
                    apply_cs_rotation(skel, local, cs, rk, Quat::from_axis_angle(Vec3::X, -knee_ang * 0.85), 1.0);
                }
            }
        }
    }
    let n_spine = rig.spine.len().max(1) as f32;
    let total_pitch = lean_fwd_rad * w;
    let total_yaw = twist_yaw_rad * w;
    let total_roll = side_tilt_rad * w;
    for &sb in &rig.spine {
        let q = Quat::from_euler_xyz(-total_pitch / n_spine, total_roll / n_spine, total_yaw / n_spine);
        apply_cs_rotation(skel, local, cs, sb, q, 1.0);
    }
    if let Some(ch) = rig.chest {
        let q = Quat::from_euler_xyz(-total_pitch * 0.25, total_roll * 0.20, total_yaw * 0.28);
        apply_cs_rotation(skel, local, cs, ch, q, 1.0);
    }
    // Slight head counter-stabilization so eyes stay locked forward onto the rune/dino!
    let counter_pitch = -total_pitch * 0.55 + head_pitch_rad * w;
    let counter_yaw = -total_yaw * 0.45 + head_yaw_rad * w;
    if let Some(nb) = rig.neck.first().copied() {
        let q = Quat::from_euler_xyz(-counter_pitch * 0.4, -total_roll * 0.35, counter_yaw * 0.4);
        apply_cs_rotation(skel, local, cs, nb, q, 1.0);
    }
    if let Some(hb) = rig.head {
        let q = Quat::from_euler_xyz(-counter_pitch * 0.6, -total_roll * 0.45, counter_yaw * 0.6);
        apply_cs_rotation(skel, local, cs, hb, q, 1.0);
    }
}

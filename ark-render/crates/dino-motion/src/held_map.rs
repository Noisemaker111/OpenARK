//! The paper map held in both hands: how it comes up when opened and goes down when closed, where the
//! sheet is in front of the eye, and how the survivor's arms hold it by its two sides, thumbs on the
//! paper and fingers behind it. The sheet itself is drawn by whoever asks [`Sheet`] where it is.

use crate::math::{Quat, Transform, Vec3, smoothstep};
use crate::skeleton::{ArmRig, RigKind, Skeleton, SurvivorRig, apply_cs_rotation, solve_arm_ik};
use crate::spell_book::{hand, rig};

/// Half the widest sheet two arms can hold, and how far off a smaller one is held, centimetres.
const HALF_WIDTH_CM: f32 = 22.5;
const ARMS_LENGTH_CM: f32 = 30.0;
/// The top leans away from the reader, as a sheet held low is read.
const LEAN: f32 = 0.13;
/// How far below its place the sheet starts, and how flat it lies there.
const DROP_CM: f32 = 40.0;
const FLAT: f32 = 1.05;
/// The hands go down for the sheet over this much of the way, and bring it up over the rest.
const REACH: f32 = 0.22;
/// The raise is a spring: quick, and it settles after going a touch too far.
const STIFFNESS: f32 = 15.0;
const DAMPING: f32 = 0.80;
/// The paper bends back against the air it moves through.
const DRAG_CM: f32 = 0.34;
const MOST_BOW_CM: f32 = 3.6;
/// Where up its side each hand holds the sheet: -1 its foot, 1 its head.
const GRIP: f32 = -0.60;

/// How far up the map is: 0 put away, 1 held up to be read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Raise {
    pub at: f32,
    speed: f32,
    bow: f32,
}

impl Raise {
    /// Moves on by `dt` seconds towards being open or put away. A map closed half way up turns round
    /// where it is.
    pub fn step(&mut self, open: bool, dt: f32) {
        let to = if open { 1.0 } else { 0.0 };
        // In steps short enough for the spring at any frame rate.
        let n = (dt / 0.004).ceil().clamp(1.0, 64.0);
        let h = dt.min(0.25) / n;
        for _ in 0..n as usize {
            self.speed += ((to - self.at) * STIFFNESS * STIFFNESS - 2.0 * DAMPING * STIFFNESS * self.speed) * h;
            self.at += self.speed * h;
            self.bow += (self.speed * DRAG_CM - self.bow) * (18.0 * h).min(1.0);
        }
        // At rest it is still, so its lettering does not crawl; low enough, it is away.
        if open && (1.0 - self.at).abs() < 0.0015 && self.speed.abs() < 0.03 && self.bow.abs() < 0.02 {
            *self = Self { at: 1.0, speed: 0.0, bow: 0.0 };
        } else if !open && self.at < 0.02 {
            *self = Self::default();
        }
    }

    pub fn away(&self) -> bool {
        self.at <= 0.0
    }

    /// Held still, ready to be read.
    pub fn settled(&self) -> bool {
        self.at == 1.0 && self.speed == 0.0
    }

    /// How much the arms leave what they were doing for the sheet.
    pub fn grasp(&self) -> f32 {
        smoothstep((self.at / REACH).clamp(0.0, 1.0))
    }
}

/// The view the sheet is held up to: half its width and height as tangents, and the part of it the
/// sheet fills when held still, -1..1 from left to right and from foot to head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub tan: [f32; 2],
    pub center: [f32; 2],
    pub half: [f32; 2],
}

/// Where the sheet is, in camera centimetres (forward, right, up).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheet {
    pub center: [f32; 3],
    pub half: [f32; 2],
    /// The head tipped away from the eye, radians.
    pub lean: f32,
    /// How far the middle hangs back behind the two held sides.
    pub bow: f32,
}

impl Sheet {
    pub fn at(raise: &Raise, view: Frame) -> Self {
        // As big in the view as it is drawn, whatever the field of view.
        let wide = (view.half[0] * view.tan[0]).max(0.05);
        let away = (HALF_WIDTH_CM / wide).min(ARMS_LENGTH_CM);
        let half = [wide * away, view.half[1] * view.tan[1] * away];
        let left = 1.0 - ((raise.at - REACH) / (1.0 - REACH)).max(0.0);
        Self {
            center: [away - 3.0 * left.max(0.0), view.center[0] * view.tan[0] * away, view.center[1] * view.tan[1] * away - DROP_CM * left],
            half,
            lean: LEAN + FLAT * left.max(0.0),
            bow: raise.bow.clamp(-1.0, 1.0) * MOST_BOW_CM,
        }
    }

    fn up(&self) -> [f32; 3] {
        [self.lean.sin(), 0.0, self.lean.cos()]
    }

    /// Out of the paper, towards the reader.
    fn out(&self) -> [f32; 3] {
        [-self.lean.cos(), 0.0, self.lean.sin()]
    }

    /// A place on the sheet (-1..1 to the right, -1..1 up), `off` centimetres in front of it.
    pub fn point(&self, [x, y]: [f32; 2], off: f32) -> [f32; 3] {
        let (up, out) = (self.up(), self.out());
        let off = off - self.bow * (1.0 - x * x);
        core::array::from_fn(|i| self.center[i] + if i == 1 { x * self.half[0] } else { 0.0 } + up[i] * y * self.half[1] + out[i] * off)
    }

    /// The four corners as the reader sees them (top left, top right, bottom right, bottom left), of
    /// the flat sheet and of the sheet set back by its whole bow.
    pub fn corners(&self) -> [[[f32; 3]; 4]; 2] {
        let flat = Self { bow: 0.0, ..*self };
        [0.0, -self.bow].map(|off| [[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]].map(|c| flat.point(c, off)))
    }
}

/// Where the eye is in the arms' own space, which stock moves about under it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eye {
    pub at: Vec3,
    pub turn: Quat,
}

impl Eye {
    /// Dead ahead of the arms, where the rig was built to be seen from.
    pub const AHEAD: Self = Self { at: Vec3::ZERO, turn: Quat::IDENTITY };

    pub fn to_arms(self, view: [f32; 3]) -> Vec3 {
        self.at + self.turn.rotate(rig(view))
    }

    /// Part of the way from here to `to`.
    pub fn toward(self, to: Self, k: f32) -> Self {
        Self { at: self.at.lerp(to.at, k), turn: self.turn.slerp(to.turn, k) }
    }
}

/// A thumb lying on the paper: its joints from the root to past the tip, in the arms' space.
pub type Thumb = [Vec3; 4];
/// How thick a thumb is at each of its joints.
pub const THUMB_CM: [f32; 4] = [1.25, 1.05, 0.95, 0.75];

/// Poses `local`, already animated by stock, to hold `sheet`. Whatever was in the
/// hands goes out of sight below, and is put away while they hold the sheet. Gives where the thumbs are (left, right), or `None` for a rig without first-person arms.
pub fn pose(skel: &Skeleton, arms: &SurvivorRig, ref_cs: &[Transform], local: &mut [Transform], sheet: &Sheet, grasp: f32, eye: Eye) -> Option<[Thumb; 2]> {
    if arms.kind != RigKind::FirstPerson || grasp <= 1e-3 {
        return None;
    }
    let mut cs = Vec::new();
    skel.fill_space_bases(local, &mut cs);
    let point = |x: f32, y: f32, off: f32| eye.to_arms(sheet.point([x, y], off));
    let dir = |d: [f32; 3]| eye.turn.rotate(rig(d));
    let (up, out) = (sheet.up(), sheet.out());
    let thumbs = [(&arms.left, -1.0f32), (&arms.right, 1.0)].map(|(arm, side)| {
        // The side of the sheet lies in the crook of the thumb: palm to its edge, fingers past it and
        // folded in behind, so the forearm is not turned over.
        let back = out.map(|v| -v);
        let fingers: [f32; 3] = core::array::from_fn(|i| back[i] + 0.35 * up[i] + if i == 1 { -0.12 * side } else { 0.0 });
        let palm = [0.0, -side, 0.0];
        let cm = |x: f32| x / sheet.half[0];
        let mut target = hand(point(side * (1.0 + cm(1.7)), GRIP, -3.3), dir(fingers), dir(palm), side < 0.0, 0.30, grasp);
        target.elbow_pole = eye.to_arms([2.0, side * 36.0, -44.0]);
        target.finger_splay = 0.10;
        target.finger_curl[0] = 0.0;
        solve_arm_ik(skel, arm, local, &mut cs, &target, ref_cs);
        skel.fill_space_bases(local, &mut cs);
        // The thumb comes round the edge and lies on the front.
        let y = |cm_up: f32| GRIP + cm_up / sheet.half[1];
        let joints = press_thumb(skel, arm, local, &mut cs, [point(side * (1.0 + cm(1.7)), y(4.0), 1.7), point(side * (1.0 - cm(2.3)), y(6.9), 0.7)], grasp);
        // The flesh lies a little under the line of the bones.
        joints.map(|j| j - dir(up) * 0.3)
    });
    let shown = (1.0 - smoothstep(((grasp - 0.6) / 0.4).clamp(0.0, 1.0))).max(1e-3);
    for (bone, _) in own_bones(skel).iter().enumerate().filter(|(_, own)| !**own) {
        for s in &mut local[bone].scale[..3] {
            *s *= shown;
        }
    }
    Some(thumbs)
}

/// Which bones are the survivor's own arms and what those hang from. A weapon's mesh carries the
/// same bones (`human_male_fpv`) and its own beside them.
fn own_bones(skel: &Skeleton) -> Vec<bool> {
    const ARM: [&str; 6] = ["shoulder", "arm", "elbow", "wrist", "finger", "forearm"];
    let mut own: Vec<bool> = skel
        .bones
        .iter()
        .map(|b| b.name.get(..2).is_some_and(|side| side.eq_ignore_ascii_case("l_") || side.eq_ignore_ascii_case("r_")) && ARM.iter().any(|part| b.name[2..].get(..part.len()).is_some_and(|n| n.eq_ignore_ascii_case(part))))
        .collect();
    // Parents come before their children.
    for i in (0..own.len()).rev() {
        if own[i] && skel.bones[i].parent >= 0 {
            own[skel.bones[i].parent as usize] = true;
        }
    }
    own
}

/// Turns the thumb's joints one after another: its middle to the first place, its tip to the second.
fn press_thumb(skel: &Skeleton, arm: &ArmRig, local: &mut [Transform], cs: &mut Vec<Transform>, to: [Vec3; 2], weight: f32) -> Thumb {
    let chain = &arm.fingers[0];
    let at = |cs: &Vec<Transform>, i: usize| chain.get(i).map_or(Vec3::ZERO, |&b| cs[b].translation());
    for (joint, target) in [(0, to[0]), (1, to[1]), (2, to[1])] {
        let Some(&bone) = chain.get(joint) else { continue };
        // The last joint has no next one here: its bone runs on as its own next does.
        let from = at(cs, joint);
        let next = match chain.get(joint + 1) {
            Some(_) => at(cs, joint + 1),
            None => tip(skel, cs, bone),
        };
        let turn = Quat::from_to(next - from, target - from);
        apply_cs_rotation(skel, local, cs, bone, turn, weight);
    }
    let last = chain.last().map_or(Vec3::ZERO, |&b| tip(skel, cs, b));
    [at(cs, 0), at(cs, 1), at(cs, 2), last]
}

/// The end of the finger whose last joint is `bone`: the rig's bones stop short of it.
fn tip(skel: &Skeleton, cs: &[Transform], bone: usize) -> Vec3 {
    const FLESH_CM: f32 = 2.3;
    let mut last = bone;
    while let Some(next) = skel.bones.iter().position(|b| b.parent == last as i32) {
        last = next;
    }
    let (from, to) = (cs[bone].translation(), cs[last].translation());
    to + (to - from).normalized_or(Vec3::ZERO) * FLESH_CM
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::BoneInfo;

    /// The open map on a 1920x1080 screen at ARK's 90 degrees.
    const VIEW: Frame = Frame { tan: [1.0, 0.5625], center: [0.0, 0.007], half: [0.757, 0.852] };
    /// The small one held up while walking.
    const GLANCE: Frame = Frame { half: [0.307, 0.546], ..VIEW };

    /// Stock's first-person arms with a gun's bones under the right wrist.
    fn armed() -> (Skeleton, SurvivorRig) {
        let json = include_str!("../../../tools/mod/spell-book/art/arms.json");
        let (mut bones, mut ref_pose) = (Vec::new(), Vec::new());
        let one = Vec3::new(1.0, 1.0, 1.0);
        for line in json.split("{\"name\":\"").skip(1) {
            let field = |key: &str| line.split(&format!("\"{key}\":")).nth(1).unwrap();
            let list = |key: &str| field(key)[1..].split(']').next().unwrap().split(',').map(|v| v.trim().parse::<f32>().unwrap()).collect::<Vec<_>>();
            let (q, p) = (list("rot"), list("pos"));
            bones.push(BoneInfo { name: line.split('"').next().unwrap().into(), parent: field("parent").split(',').next().unwrap().trim().parse().unwrap() });
            ref_pose.push(Transform::new(Quat::from_arr([q[0], q[1], q[2], q[3]]), Vec3::new(p[0], p[1], p[2]), one));
        }
        let wrist = bones.iter().position(|b| b.name == "r_wrist1").unwrap() as i32;
        bones.push(BoneInfo { name: "Rifle_Root".into(), parent: wrist });
        ref_pose.push(Transform::new(Quat::IDENTITY, Vec3::new(-6.0, 0.0, 0.0), one));
        let skel = Skeleton { bones, ref_pose };
        let rig = SurvivorRig::from_skeleton(&skel).unwrap();
        (skel, rig)
    }

    fn after(open: bool, from: Raise, seconds: f32, fps: f32) -> Raise {
        let mut r = from;
        for _ in 0..(seconds * fps).round() as usize {
            r.step(open, 1.0 / fps);
        }
        r
    }

    fn posed(view: Frame, raise: &Raise, eye: Eye) -> (Skeleton, Vec<Transform>, Vec<Transform>, [Thumb; 2]) {
        let (skel, rig) = armed();
        let mut local = skel.ref_pose.clone();
        let thumbs = pose(&skel, &rig, &skel.ref_space_bases(), &mut local, &Sheet::at(raise, view), raise.grasp(), eye).unwrap();
        let mut cs = Vec::new();
        skel.fill_space_bases(&local, &mut cs);
        (skel, local, cs, thumbs)
    }

    #[test]
    fn it_is_up_at_once_at_any_frame_rate_and_then_holds_still() {
        for fps in [25.0, 60.0, 144.0] {
            assert!(after(true, Raise::default(), 0.24, fps).at > 0.85, "{fps}");
            let still = after(true, Raise::default(), 0.8, fps);
            assert!(still.settled(), "{fps} {still:?}");
            assert_eq!(after(true, still, 1.0, fps), still);
            assert!(after(false, still, 0.6, fps).away(), "{fps}");
        }
        // One late frame does not throw it off.
        let mut late = Raise::default();
        late.step(true, 1.5);
        assert!((0.0..1.3).contains(&late.at));
    }

    #[test]
    fn closing_half_way_up_turns_round_without_a_jump() {
        let half = after(true, Raise::default(), 0.1, 120.0);
        assert!((0.1..0.9).contains(&half.at));
        let next = after(false, half, 1.0 / 120.0, 120.0);
        assert!((next.at - half.at).abs() < 0.06, "{} {}", half.at, next.at);
        assert!(after(false, half, 0.8, 120.0).away());
    }

    #[test]
    fn it_rises_from_below_the_view_to_where_it_was_drawn() {
        let screen = |[f, r, u]: [f32; 3]| [960.0 + r / f * 960.0, 540.0 - u / f * 960.0];
        for view in [VIEW, GLANCE] {
            let low = Sheet::at(&Raise { at: REACH, ..Default::default() }, view).corners()[0].map(screen);
            assert!(low.iter().all(|c| c[1] > 1080.0), "{low:?}");
            let up = Sheet::at(&Raise { at: 1.0, ..Default::default() }, view).corners()[0].map(screen);
            for (c, [x, y]) in up.iter().zip([[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]]) {
                let flat = [960.0 + (view.center[0] + x * view.half[0]) * 960.0, 540.0 - (view.center[1] + y * view.half[1]) * 540.0];
                assert!((c[0] - flat[0]).abs() < 60.0 && (c[1] - flat[1]).abs() < 45.0, "{c:?} {flat:?}");
                assert!((0.0..=1080.0).contains(&c[1]));
            }
        }
    }

    /// Both hands are in the picture on their own side, thumbs over the paper and no finger is.
    #[test]
    fn two_hands_hold_it_by_its_sides() {
        for view in [VIEW, GLANCE] {
            let still = Raise { at: 1.0, ..Default::default() };
            let sheet = Sheet::at(&still, view);
            let (skel, _, cs, thumbs) = posed(view, &still, Eye::AHEAD);
            // On the sheet: across it from -1 to 1, and centimetres in front of it.
            let on_sheet = |p: Vec3| {
                let d = [p.y - sheet.center[0], -p.x - sheet.center[1], p.z - sheet.center[2]];
                (d[1] / sheet.half[0], (0..3).map(|i| d[i] * sheet.out()[i]).sum::<f32>())
            };
            for (thumb, side) in thumbs.iter().zip([-1.0, 1.0]) {
                let (x, off) = on_sheet(thumb[3]);
                assert!(x * side < 1.0 && x * side > 1.0 - 4.5 / sheet.half[0], "the tip is on the margin: {x}");
                assert!((0.0..2.5).contains(&off), "{off}");
                assert!(thumb.iter().all(|p| p.x.abs() < p.y), "out of the picture: {thumb:?}");
            }
            for (i, b) in skel.bones.iter().enumerate() {
                let finger = ["fingerB", "fingerC", "fingerD", "fingerE"].iter().any(|f| b.name.contains(f));
                let (x, off) = on_sheet(cs[i].translation());
                assert!(!finger || x.abs() > 1.0 || off < 0.0, "{} lies across the map: {x} {off}", b.name);
                if b.name.ends_with("wrist1") {
                    let side = if b.name.starts_with("l_") { -1.0 } else { 1.0 };
                    assert!(x * side > 1.0, "{} is behind the map: {x}", b.name);
                }
            }
        }
    }

    #[test]
    fn what_was_in_the_hands_goes_and_the_arms_do_not() {
        let (skel, local, ..) = posed(VIEW, &Raise { at: 1.0, ..Default::default() }, Eye::AHEAD);
        for (b, t) in skel.bones.iter().zip(&local) {
            let gone = t.scale[0] < 0.01;
            assert_eq!(gone, b.name == "Rifle_Root" || b.name == "camera", "{}", b.name);
        }
        // Before the hands move nothing is changed.
        let (skel, rig) = armed();
        let mut local = skel.ref_pose.clone();
        let sheet = Sheet::at(&Raise::default(), VIEW);
        assert!(pose(&skel, &rig, &skel.ref_space_bases(), &mut local, &sheet, 0.0, Eye::AHEAD).is_none());
        assert_eq!(local, skel.ref_pose);
    }

    /// Weapons stand the arms at different places before the eye; the hands still meet the sheet.
    #[test]
    fn the_hands_follow_the_eye() {
        let eye = Eye { at: Vec3::new(1.5, -3.0, 2.0), turn: Quat::from_axis_angle(Vec3::Z, 0.06) };
        let still = Raise { at: 1.0, ..Default::default() };
        let (.., thumbs) = posed(VIEW, &still, eye);
        let (.., plain) = posed(VIEW, &still, Eye::AHEAD);
        for (a, b) in thumbs.iter().zip(&plain) {
            let expected = eye.at + eye.turn.rotate(b[3]);
            assert!((a[3] - expected).len() < 1.6, "{:?} {expected:?}", a[3]);
        }
    }
}

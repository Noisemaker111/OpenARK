//! The held Dino Book in first person, on the cooked book mesh (stock's arm bones with the book under
//! the right wrist). Taking it in hand wakes it: it rises, opens and stays open in both hands, facing
//! the reader, and every act (turning a page, learning, storing and placing a dino) starts and ends
//! there. The book is moved, its cover and pages are turned on their bones, and both arms are solved to
//! hold it. [`page_corners`] says where the two open pages are, so their text can be drawn on them.

use crate::math::{Quat, Transform, Vec3, smoothstep};
use crate::skeleton::{ArmIkTarget, ArmRig, Skeleton, SurvivorRig, solve_arm_ik};

/// The book's size and hinge in `books.py`, before the cooker's scale.
const HINGE_Y: f32 = 9.0;
/// How far the cover turns from shut to fully open (`books.py` `pose`).
const OPEN_TURN: f32 = core::f32::consts::PI * 0.985;
/// The cooker's scale for the held book (`cook.ts` `HELD.scale`).
const HELD_SCALE: f32 = 0.66;
/// How long the book takes to wake once it is in hand.
pub const WAKE_S: f32 = 1.1;

/// What the holder is doing. `t` runs 0..1 over the act; `elapsed_s` drives page turns and breathing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BookAct {
    /// Held open: `held_s` since it was taken in hand (it wakes over the first [`WAKE_S`]), `turn`
    /// 0..1 through a page turn, 1 when the page lies flat.
    Read { held_s: f32, turn: f32 },
    /// Reading a dino into the book: open, pages turning, for as long as it takes.
    Learn { progress: f32, elapsed_s: f32 },
    /// Learned: the book claps shut and lifts.
    Finish { t: f32 },
    /// Taking a dino back: the open book is offered to it and snaps shut on it.
    Store { t: f32 },
    /// Releasing a dino: drawn in, thrown open towards the aim while the free hand casts it out.
    Place { t: f32 },
}

/// Where the book is and what the hands do, in camera centimetres (forward, right, up).
#[derive(Clone, Copy, Debug)]
struct Frame {
    /// The spine when open, the middle of the book when shut.
    at: [f32; 3],
    /// Turn about the upright, degrees; negative shows the spine.
    turn: f32,
    /// Top tilted away from the eye, degrees, so an open page faces up at the reader.
    lean: f32,
    open: f32,
    /// How much of this pose replaces stock's animation.
    weight: f32,
    /// The free left hand: 0 away, 1 under the open book or casting.
    left: f32,
    /// 0 the left hand supports the book, 1 it is flung out, palm to the target.
    cast: f32,
    flip: f32,
    /// 1 the left hand is raised beside the open pages, palm in, drawing from them.
    channel: f32,
    /// 1 the left hand is clapped on the shut cover, holding in what was taken.
    clasp: f32,
    /// -1..1, the fingers working while the hand draws.
    wave: f32,
}

/// The free hand raised beside the pages, drawing from them.
const CHANNEL_PALM: [f32; 3] = [30.0, -19.0, 1.0];
/// Where the drawing and the clapped-down palms come out once the arm has reached for them.
const CHANNEL_LIGHT: [f32; 3] = [30.0, -14.0, 3.5];
const CLASP_LIGHT: [f32; 3] = [27.0, -3.0, -6.0];
/// The free hand flung out, camera (forward, right, up) cm.
const CAST_PALM: [f32; 3] = [31.0, -14.0, 2.0];

/// Where an act's magic shows, in camera centimetres (forward, right, up).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BookLight {
    /// The spread of pages, and how far open the book is.
    pub pages: [f32; 3],
    pub open: f32,
    /// The free hand's palm, and how much it is working the book (drawing from it or sealing it shut)
    /// or flung out to cast.
    pub palm: [f32; 3],
    pub channel: f32,
    pub cast: f32,
    /// 0..1 through the burst as the book claps shut on what it took.
    pub snap: Option<f32>,
}

pub fn book_light(act: BookAct) -> BookLight {
    let f = frame(act);
    let span = |from: f32, to: f32, t: f32| (from..to).contains(&t).then(|| (t - from) / (to - from));
    let snap = match act {
        BookAct::Finish { t } => span(0.0, 0.5, t),
        BookAct::Store { t } => span(0.62, 0.95, t),
        BookAct::Read { .. } | BookAct::Learn { .. } | BookAct::Place { .. } => None,
    };
    let all = (f.channel + f.clasp + f.cast).max(1e-3);
    let palm = core::array::from_fn(|i| (CHANNEL_LIGHT[i] * f.channel + CLASP_LIGHT[i] * f.clasp + CAST_PALM[i] * f.cast) / all);
    let channel = f.channel.max(f.clasp) * f.weight;
    BookLight { pages: f.at, open: f.open * f.weight, palm, channel, cast: f.cast * f.weight, snap }
}

const SHUT: Frame = Frame { at: [28.0, 11.0, -8.0], turn: -18.0, lean: 12.0, open: 0.0, weight: 0.0, left: 0.0, cast: 0.0, flip: 0.0, channel: 0.0, clasp: 0.0, wave: 0.0 };
/// Held open to be read: the spine centred ahead, the pages tipped back a little.
const READ: Frame = Frame { at: [24.0, 0.0, -2.5], turn: 0.0, lean: 20.0, open: 1.0, weight: 1.0, left: 1.0, cast: 0.0, flip: 0.0, channel: 0.0, clasp: 0.0, wave: 0.0 };
/// Reading a dino in: the same, with the free hand raised beside the pages.
const DRAWING: Frame = Frame { at: [30.0, 2.0, -3.0], lean: 34.0, channel: 1.0, ..READ };

fn mix(a: Frame, b: Frame, k: f32) -> Frame {
    let k = smoothstep(k.clamp(0.0, 1.0));
    let l = |x: f32, y: f32| x + (y - x) * k;
    Frame {
        at: core::array::from_fn(|i| l(a.at[i], b.at[i])),
        turn: l(a.turn, b.turn),
        lean: l(a.lean, b.lean),
        open: l(a.open, b.open),
        weight: l(a.weight, b.weight),
        left: l(a.left, b.left),
        cast: l(a.cast, b.cast),
        flip: l(a.flip, b.flip),
        channel: l(a.channel, b.channel),
        clasp: l(a.clasp, b.clasp),
        wave: l(a.wave, b.wave),
    }
}

/// The frame at `t` along `keys` of (time, frame).
fn along(keys: &[(f32, Frame)], t: f32) -> Frame {
    let next = keys.iter().position(|k| k.0 >= t).unwrap_or(keys.len() - 1);
    if next == 0 {
        return keys[0].1;
    }
    let (from, a) = keys[next - 1];
    let (to, b) = keys[next];
    mix(a, b, (t - from) / (to - from).max(1e-4))
}

fn frame(act: BookAct) -> Frame {
    match act {
        BookAct::Read { held_s, turn } => {
            // Out of the hotbar shut, raised, then the cover swings over and the leaves riffle.
            let raised = Frame { at: [25.0, 6.0, -5.0], turn: -12.0, lean: 14.0, open: 0.0, weight: 1.0, left: 1.0, ..SHUT };
            let wide = Frame { at: [23.0, 0.0, -1.5], lean: 14.0, ..READ };
            let mut f = along(&[(0.0, SHUT), (0.3, raised), (0.72, wide), (WAKE_S, READ)], held_s);
            f.flip = if turn < 1.0 {
                turn
            } else if (0.5..WAKE_S).contains(&held_s) {
                ((held_s - 0.5) * 3.3).fract()
            } else {
                0.0
            };
            f
        }
        BookAct::Learn { progress, elapsed_s } => {
            // The hand is up beside the pages in the first 0.45 s, whatever the dino's level.
            let mut f = mix(READ, DRAWING, elapsed_s / 0.45);
            let breath = (elapsed_s * 2.2).sin();
            f.at[2] += 0.5 * breath * f.weight + 2.0 * progress.clamp(0.0, 1.0);
            f.flip = (elapsed_s * 1.7).fract();
            f.wave = (elapsed_s * 5.0).sin();
            f
        }
        BookAct::Finish { t } => {
            // The covers clap shut and the free hand slaps down on them.
            let clapped = Frame { open: 0.0, channel: 0.0, clasp: 1.0, ..DRAWING };
            along(
                &[
                    (0.0, DRAWING),
                    (0.16, Frame { at: [28.0, 4.0, -4.0], lean: 20.0, ..clapped }),
                    (0.5, Frame { at: [29.0, 3.0, -1.5], lean: 6.0, turn: -8.0, ..clapped }),
                    (1.0, READ),
                ],
                t,
            )
        }
        BookAct::Store { t } => {
            let offer = Frame { at: [29.0, 3.0, -3.0], lean: 20.0, ..DRAWING };
            let reach = Frame { at: [31.0, 3.0, -1.0], lean: 10.0, wave: 1.0, ..DRAWING };
            let clapped = Frame { open: 0.0, channel: 0.0, clasp: 1.0, ..reach };
            along(
                &[
                    (0.0, READ),
                    (0.22, offer),
                    (0.55, reach),
                    (0.62, clapped),
                    (0.74, Frame { at: [27.0, 4.0, -4.0], lean: 18.0, wave: 0.0, ..clapped }),
                    (1.0, READ),
                ],
                t,
            )
        }
        BookAct::Place { t } => {
            let drawn = Frame { at: [28.0, 7.0, -3.0], turn: 10.0, lean: 24.0, weight: 1.0, left: 1.0, clasp: 1.0, ..SHUT };
            let thrown = Frame { at: [33.0, 10.0, -3.0], turn: -24.0, lean: 14.0, open: 1.0, weight: 1.0, left: 1.0, cast: 1.0, ..SHUT };
            along(
                &[
                    (0.0, READ),
                    (0.18, drawn),
                    (0.36, thrown),
                    (0.66, Frame { at: [34.0, 10.0, -2.0], flip: 1.0, ..thrown }),
                    (0.82, Frame { open: 0.0, left: 0.8, cast: 0.5, ..thrown }),
                    (1.0, READ),
                ],
                t,
            )
        }
    }
}

struct Book {
    root: usize,
    cover: usize,
    page_a: usize,
    page_b: usize,
    spine: usize,
    /// The cooker's scale, read back from where it put the hinge.
    scale: f32,
}

fn find_book(skel: &Skeleton) -> Option<Book> {
    let cover = skel.find_bone("book_cover")?;
    Some(Book {
        root: skel.find_bone("d_compass_root_jnt")?,
        cover,
        page_a: skel.find_bone("book_page_a")?,
        page_b: skel.find_bone("book_page_b")?,
        spine: skel.find_bone("book_spine")?,
        scale: -skel.ref_pose[cover].translation().y / HINGE_Y,
    })
}

/// Camera (forward, right, up) to the rig's component space, which looks down +Y with right at -X.
pub(crate) fn rig(view: [f32; 3]) -> Vec3 {
    Vec3::new(-view[1], view[0], view[2])
}

/// The book's turn in component space. Its own axes are X away from the holder, Y right, Z up.
fn book_turn(f: &Frame) -> Quat {
    Quat::from_axis_angle(Vec3::Z, (90.0 + f.turn).to_radians()).mul(Quat::from_axis_angle(Vec3::Y, f.lean.to_radians()))
}

/// Wrist target that puts the palm on `grip` with the fingers along `fingers`.
pub(crate) fn hand(grip: Vec3, fingers: Vec3, palm: Vec3, left: bool, curl: f32, weight: f32) -> ArmIkTarget {
    let fingers = fingers.normalized_or(Vec3::Z);
    let palm = palm.normalized_or(Vec3::Y);
    let side = if left { 1.0 } else { -1.0 };
    ArmIkTarget {
        wrist_pos: grip - fingers * 6.5 - palm * 1.5,
        elbow_pole: Vec3::new(side * 34.0, 2.0, -46.0),
        palm_fwd: fingers,
        palm_normal: palm,
        finger_curl: [curl * 0.4, curl, curl * 1.05, curl * 1.1, curl * 1.15],
        finger_splay: 0.08 + 0.22 * (1.0 - curl).max(0.0),
        weight,
        clav_follow: 0.5,
        // Turning a book over in the hands takes the whole of a forearm's turn.
        max_roll: 2.1,
        // And a flat palm held up to the world is bent well back from the arm.
        max_bend: 1.2,
    }
}

/// The two open pages in camera centimetres (forward, right, up), each as the reader sees its
/// corners: top left, top right, bottom right, bottom left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pages {
    pub left: [[f32; 3]; 4],
    pub right: [[f32; 3]; 4],
    /// 0..1 how far the book is open.
    pub open: f32,
    /// 0..1 through a page turn, 1 when both pages lie flat.
    pub turn: f32,
}

/// Where the open pages are during `act`; `None` while the book is shut or still in stock's hand.
pub fn page_corners(act: BookAct) -> Option<Pages> {
    let f = frame(act);
    if f.weight < 0.98 || f.open < 0.6 {
        return None;
    }
    // The paper in `books.py`: from the spine at y -9 to y 8.55, and 23.4 cm tall.
    const SPINE_Y: f32 = -8.9;
    const EDGE_Y: f32 = 8.5;
    const TOP: f32 = 11.6;
    let turn = book_turn(&f);
    let root = rig(f.at) - turn.rotate(Vec3::new(0.0, -HINGE_Y * HELD_SCALE * f.open, 0.0));
    let view = |p: Vec3| {
        let c = root + turn.rotate(p * HELD_SCALE);
        [c.y, -c.x, c.z]
    };
    // The left page rides the cover round the hinge.
    let hinge = Vec3::new(0.0, -HINGE_Y, 0.0);
    let swing = Quat::from_axis_angle(Vec3::Z, -f.open * f.weight * OPEN_TURN);
    let lid = |y: f32, z: f32| view(swing.rotate(Vec3::new(0.4, y, z) - hinge) + hinge);
    let back = |y: f32, z: f32| view(Vec3::new(-0.4, y, z));
    let flip = match act {
        BookAct::Read { turn, .. } => turn.clamp(0.0, 1.0),
        _ => 1.0,
    };
    Some(Pages {
        left: [lid(EDGE_Y, TOP), lid(SPINE_Y, TOP), lid(SPINE_Y, -TOP), lid(EDGE_Y, -TOP)],
        right: [back(SPINE_Y, TOP), back(EDGE_Y, TOP), back(EDGE_Y, -TOP), back(SPINE_Y, -TOP)],
        open: f.open,
        turn: flip,
    })
}

fn solve(skel: &Skeleton, arm: &ArmRig, local: &mut [Transform], cs: &mut Vec<Transform>, target: &ArmIkTarget, ref_cs: &[Transform]) {
    solve_arm_ik(skel, arm, local, cs, target, ref_cs);
    skel.fill_space_bases(local, cs);
}

/// Poses `local` (the book mesh's atoms, already animated by stock) for `act`. False when the mesh is
/// not a held book or the act leaves it alone.
pub fn pose_held_book(skel: &Skeleton, arms: &SurvivorRig, ref_cs: &[Transform], local: &mut [Transform], act: BookAct) -> bool {
    let Some(book) = find_book(skel) else { return false };
    let f = frame(act);
    if f.weight <= 1e-3 {
        return false;
    }
    let mut cs = Vec::new();
    skel.fill_space_bases(local, &mut cs);
    let held = cs[book.root];
    // Where the book goes: from stock's place in the hand to this frame's.
    let turn = book_turn(&f);
    // Open, the frame places the spine; shut, the middle of the book.
    let middle = rig(f.at) - turn.rotate(Vec3::new(0.0, -HINGE_Y * book.scale * f.open, 0.0));
    let at = held.translation().lerp(middle, f.weight);
    let turned = held.quat().slerp(turn, f.weight);
    let point = |p: [f32; 3]| at + turned.rotate(Vec3::new(p[0], p[1], p[2]) * book.scale);
    let dir = |d: [f32; 3]| turned.rotate(Vec3::new(d[0], d[1], d[2]));

    // The right hand holds the outer edge: fingers standing up round it, where the reader sees them.
    let right = hand(point([8.0, 17.4, -9.0]), dir([0.15, 0.1, 1.0]), dir([-0.25, -1.0, 0.0]), false, 0.55 - 0.5 * f.open, f.weight);
    solve(skel, &arms.right, local, &mut cs, &right, ref_cs);

    if f.left > 1e-3 {
        // Under the open cover, mirrored, unless the act calls it elsewhere.
        let support = point([10.0, -(2.0 * HINGE_Y + 7.0) * f.open + 4.0 * (1.0 - f.open), -10.5]);
        let mut grip = support;
        let mut fingers = dir([0.1, 0.35, 1.0]);
        let mut palm = dir([-1.0, 0.15, 0.1]);
        let mut curl = 0.3;
        let mut to = |k: f32, at: Vec3, along: Vec3, face: Vec3, bend: f32| {
            grip = grip.lerp(at, k);
            fingers = fingers.lerp(along, k);
            palm = palm.lerp(face, k);
            curl += (bend - curl) * k;
        };
        // Raised beside the pages, palm in, the fingers working.
        to(f.channel, rig([CHANNEL_PALM[0], CHANNEL_PALM[1], CHANNEL_PALM[2] + 1.2 * f.wave]), rig([0.35, 0.1, 1.0]), rig([0.2, 1.0, 0.05]), 0.1 + 0.1 * f.wave);
        // Flat on the front cover, pressing it shut.
        to(f.clasp, point([-4.5, -5.0, -9.5]), dir([0.05, 1.0, 0.05]), dir([1.0, 0.0, 0.15]), 0.12);
        // Flung out palm-first to cast.
        to(f.cast, rig(CAST_PALM), rig([0.2, 0.15, 1.0]), rig([1.0, 0.1, -0.15]), -0.28);
        let left = hand(grip, fingers, palm, true, curl, f.left * f.weight);
        solve(skel, &arms.left, local, &mut cs, &left, ref_cs);
    }

    // The book hangs off the right wrist: express where it goes under the wrist as solved.
    let parent = skel.bones[book.root].parent.max(0) as usize;
    let wrist = cs[parent];
    let back = wrist.quat().conj();
    local[book.root].set_translation(back.rotate(at - wrist.translation()));
    local[book.root].set_quat(back.mul(turned).normalized());

    let open = f.open * f.weight;
    let turns = [
        (book.cover, open),
        (book.page_a, open * (f.flip * 1.4).clamp(0.0, 1.0)),
        (book.page_b, open * (f.flip * 1.4 - 0.4).clamp(0.0, 1.0)),
        (book.spine, -open * 0.5),
    ];
    for (bone, amount) in turns {
        local[bone].set_quat(Quat::from_axis_angle(Vec3::Z, -amount * OPEN_TURN));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::BoneInfo;

    /// The cooked rig: stock's arm bones plus the book under the right wrist, as `cook.ts` builds it.
    fn rig_and_skeleton() -> (Skeleton, SurvivorRig) {
        let json = include_str!("../../../../tools/mod/spell-book/art/arms.json");
        let mut bones = Vec::new();
        let mut ref_pose = Vec::new();
        for line in json.split("{\"name\":\"").skip(1) {
            let field = |key: &str| line.split(&format!("\"{key}\":")).nth(1).unwrap();
            let list = |key: &str| field(key)[1..].split(']').next().unwrap().split(',').map(|v| v.trim().parse::<f32>().unwrap()).collect::<Vec<_>>();
            let parent = field("parent").split(',').next().unwrap().trim().parse::<i32>().unwrap();
            let (q, p) = (list("rot"), list("pos"));
            bones.push(BoneInfo { name: line.split('"').next().unwrap().into(), parent });
            ref_pose.push(Transform::new(Quat::from_arr([q[0], q[1], q[2], q[3]]), Vec3::new(p[0], p[1], p[2]), Vec3::new(1.0, 1.0, 1.0)));
        }
        let wrist = bones.iter().position(|b| b.name == "r_wrist1").unwrap() as i32;
        let root = bones.len() as i32;
        let one = Vec3::new(1.0, 1.0, 1.0);
        bones.push(BoneInfo { name: "d_compass_root_jnt".into(), parent: wrist });
        ref_pose.push(Transform::new(Quat::IDENTITY, Vec3::new(-6.0, 0.0, 0.0), one));
        for name in ["book_cover", "book_page_a", "book_page_b", "book_spine"] {
            bones.push(BoneInfo { name: name.into(), parent: root });
            ref_pose.push(Transform::new(Quat::IDENTITY, Vec3::new(0.0, -HINGE_Y * 0.66, 0.0), one));
        }
        let skel = Skeleton { bones, ref_pose };
        let rig = SurvivorRig::from_skeleton(&skel).unwrap();
        (skel, rig)
    }

    #[test]
    fn learning_opens_the_book_in_front_of_the_reader_with_a_hand_on_each_side() {
        let (skel, rig) = rig_and_skeleton();
        let mut local = skel.ref_pose.clone();
        let act = BookAct::Learn { progress: 0.0, elapsed_s: 2.0 };
        assert!(pose_held_book(&skel, &rig, &skel.ref_space_bases(), &mut local, act));
        let mut cs = Vec::new();
        skel.fill_space_bases(&local, &mut cs);
        let at = |name: &str| cs[skel.find_bone(name).unwrap()].translation();
        // The spine sits centred ahead of the eye.
        let spine = at("book_spine");
        assert!(spine.x.abs() < 3.0 && spine.y > 24.0 && spine.z < -1.0, "{spine:?}");
        // Right hand on the right half (-X), left hand on the left.
        assert!(at("r_wrist1").x < spine.x - 3.0 && at("l_wrist1").x > spine.x + 3.0, "{:?} {:?}", at("r_wrist1"), at("l_wrist1"));
        assert!(at("r_wrist1").y > 12.0 && at("l_wrist1").y > 12.0);
        // The cover has swung most of the way over.
        let cover = local[skel.find_bone("book_cover").unwrap()].quat();
        assert!(cover.w.abs() < 0.1, "{cover:?}");
    }

    #[test]
    fn waking_starts_on_stocks_pose_and_every_act_ends_open_in_the_hands() {
        let (skel, rig) = rig_and_skeleton();
        let mut local = skel.ref_pose.clone();
        assert!(!pose_held_book(&skel, &rig, &skel.ref_space_bases(), &mut local, BookAct::Read { held_s: 0.0, turn: 1.0 }));
        let reading = page_corners(BookAct::Read { held_s: WAKE_S, turn: 1.0 }).unwrap();
        for act in [BookAct::Store { t: 0.0 }, BookAct::Store { t: 1.0 }, BookAct::Place { t: 1.0 }, BookAct::Finish { t: 1.0 }, BookAct::Learn { progress: 0.0, elapsed_s: 0.0 }] {
            assert_eq!(page_corners(act), Some(reading), "{act:?}");
        }
        assert!(page_corners(BookAct::Read { held_s: 0.2, turn: 1.0 }).is_none(), "shut pages show nothing");
    }

    /// Both pages lie whole inside a 16:9 view at ARK's 90 degrees, big enough to read, and facing
    /// the reader at a slight angle.
    #[test]
    fn the_open_pages_fill_the_readers_view() {
        let p = page_corners(BookAct::Read { held_s: 5.0, turn: 1.0 }).unwrap();
        // On a 1920x1080 screen.
        let screen = |[f, r, u]: [f32; 3]| [960.0 + r / f * 960.0, 540.0 - u / f * 960.0];
        for (page, side) in [(p.left, -1.0_f32), (p.right, 1.0)] {
            let [tl, tr, br, bl] = page.map(screen);
            for [x, y] in [tl, tr, br, bl] {
                assert!((0.0..=1920.0).contains(&x) && (0.0..=1080.0).contains(&y), "{x},{y}");
            }
            assert!(tl[0] < tr[0] && bl[0] < br[0] && tl[1] < bl[1] && ((tl[0] + tr[0]) * 0.5 - 960.0) * side > 0.0);
            assert!(tr[0] - tl[0] > 360.0 && bl[1] - tl[1] > 500.0, "{} x {}", tr[0] - tl[0], bl[1] - tl[1]);
            // Rows of text stay level.
            assert!((tl[1] - tr[1]).abs() < 12.0 && (bl[1] - br[1]).abs() < 12.0, "{tl:?} {tr:?} {bl:?} {br:?}");
        }
    }

    #[test]
    fn the_magic_follows_the_act() {
        let learn = book_light(BookAct::Learn { progress: 0.5, elapsed_s: 2.0 });
        assert!(learn.open > 0.9 && learn.channel > 0.9 && learn.cast < 0.01 && learn.snap.is_none(), "{learn:?}");
        assert!(book_light(BookAct::Place { t: 0.5 }).cast > 0.9);
        assert!(book_light(BookAct::Store { t: 0.7 }).snap.is_some());
        assert!(book_light(BookAct::Finish { t: 0.2 }).snap.is_some());
    }

    /// Both hands stay in the picture through every beat of learning, storing and placing.
    #[test]
    fn both_hands_are_seen_acting_at_every_beat() {
        let (skel, rig) = rig_and_skeleton();
        let learn = |elapsed_s| BookAct::Learn { progress: 0.5, elapsed_s };
        let acts = [learn(0.6), learn(2.0), learn(3.3), BookAct::Read { held_s: 0.5, turn: 1.0 }, BookAct::Read { held_s: 3.0, turn: 1.0 }]
            .into_iter()
            .chain([0.2, 0.4].map(|t| BookAct::Finish { t }))
            .chain([0.22, 0.55, 0.65, 0.7].map(|t| BookAct::Store { t }))
            .chain([0.18, 0.36, 0.5, 0.66].map(|t| BookAct::Place { t }));
        let mut bad = Vec::new();
        for act in acts {
            let mut local = skel.ref_pose.clone();
            pose_held_book(&skel, &rig, &skel.ref_space_bases(), &mut local, act);
            let mut cs = Vec::new();
            skel.fill_space_bases(&local, &mut cs);
            for side in ["l_", "r_"] {
                let seen = skel.bones.iter().enumerate().filter(|(_, b)| b.name.starts_with(side) && b.name.contains("finger")).filter(|(i, _)| {
                    let p = cs[*i].translation();
                    // The rig looks down +Y; a 90 degree view at 16:9, less a margin at the edge.
                    p.y > 8.0 && p.x.abs() < 0.92 * p.y && p.z.abs() < 0.92 * 0.5625 * p.y
                });
                let seen = seen.count();
                if seen < 8 {
                    bad.push(format!("{act:?} {side}hand shows {seen} finger joints"));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn the_palm_is_the_side_the_thumb_is_on() {
        let (skel, rig) = rig_and_skeleton();
        let pose = skel.ref_space_bases();
        for (side, arm) in [("l", &rig.left), ("r", &rig.right)] {
            let at = |n: &str| pose[skel.find_bone(&format!("{side}_{n}")).unwrap()].translation();
            for tip in ["fingerA5", "fingerC5"] {
                assert!((at(tip) - at("wrist1")).dot(arm.rest_palm_normal) > 0.0, "{side} {tip}");
            }
        }
    }

    #[test]
    fn no_finger_lies_across_the_pages_the_reader_sees() {
        let (skel, rig) = rig_and_skeleton();
        let acts = [
            BookAct::Read { held_s: 3.0, turn: 1.0 },
            BookAct::Learn { progress: 0.5, elapsed_s: 2.0 },
            BookAct::Store { t: 0.22 },
            BookAct::Store { t: 0.55 },
            BookAct::Place { t: 0.36 },
            BookAct::Place { t: 0.66 },
        ];
        let mut bad = Vec::new();
        for act in acts {
            let mut local = skel.ref_pose.clone();
            pose_held_book(&skel, &rig, &skel.ref_space_bases(), &mut local, act);
            let mut cs = Vec::new();
            skel.fill_space_bases(&local, &mut cs);
            let book = cs[skel.find_bone("d_compass_root_jnt").unwrap()];
            let scale = 0.66;
            for (i, bone) in skel.bones.iter().enumerate() {
                if !bone.name.contains("finger") {
                    continue;
                }
                // A chain's last joint stands for its fingertip too, which the flesh reaches past it.
                let at = cs[i].translation();
                let tip = if skel.bones.iter().any(|b| b.parent == i as i32) { at } else { at + (at - cs[bone.parent as usize].translation()) };
                for at in [at, tip] {
                let p = book.quat().conj().rotate(at - book.translation()) * (1.0 / scale);
                // Open, the spread runs from the cover's edge left of the spine to the pages' edge right of it;
                // a thumb may curl 4 cm over an edge.
                let across = p.y > -27.0 + 4.0 && p.y < 9.0 - 4.0;
                let up = p.z > -12.0 + 4.0 && p.z < 12.0 - 4.0;
                if across && up && p.x < 6.0 {
                    bad.push(format!("{act:?} {} at {:.1},{:.1},{:.1}", bone.name, p.x, p.y, p.z));
                }
                }
            }
        }
        assert!(bad.is_empty(), "{} finger joints across the page:\n{}", bad.len(), bad.join("\n"));
    }
}

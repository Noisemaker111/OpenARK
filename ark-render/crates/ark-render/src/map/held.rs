//! The map in the survivor's hands. When it opens, the bone hook has stock's own first-person arms
//! take hold of the sheet and bring it up; everything the map draws is laid on that sheet where it
//! then is, and the cursor is read back through it. The arms are those of the weapon mesh stock
//! moves them by, so sleeves and gloves come along. In third person, or with no arms in view, the
//! sheet comes up by itself.

use super::ui::MapUiState;
use crate::game::field::{
    AActor_bHidden, AActor_bHidden_MASK, AShooterCharacter_CurrentWeapon, AShooterCharacter_Mesh1P, AShooterWeapon_Mesh1P, UPrimitiveComponent_bOwnerNoSee,
    UPrimitiveComponent_bOwnerNoSee_MASK, USceneComponent_ComponentToWorld,
};
use crate::hud::canvas::CanvasCtx;
use crate::hud::widgets::read_camera_pov;
use crate::map::settings::MapSettings;
use crate::spell_book::{held_mesh, world_fx::play_spatial_sound};
use crate::ue::{player_character, player_location};
use ::ark_ui::paper_map::held::{Corners, Held, ThumbOnScreen};
use ark_contracts::spell_book::SoundSettings;
use core::ffi::c_void;
use dino_motion::held_map::{Eye, Frame, Raise, Sheet, THUMB_CM, Thumb, pose};
use dino_motion::math::{Quat, Transform, Vec3};
use dino_motion::skeleton::{Skeleton, SurvivorRig};
use game_toolkit::ptr::GamePtr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// What stock plays when its own map is taken out and put away.
const SOUND_UP: &str = "/Game/PrimalEarth/Sound/SFX/Items/Map/Map_Equip_Cue.Map_Equip_Cue";
const SOUND_DOWN: &str = "/Game/PrimalEarth/Sound/SFX/Items/Map/Map_Unequip_Cue.Map_Unequip_Cue";
/// Stock moves the arms about the eye as the survivor walks; the sheet goes along with most of it.
const FOLLOW_S: f32 = 0.35;
/// Arms further from the eye than this are not the ones it sees.
const ARMS_NEAR_CM: f32 = 60.0;
/// A pose older than this is no longer on screen.
const POSE_LASTS: Duration = Duration::from_millis(120);

/// What the bone hook gives the arms, and what they did.
#[derive(Clone, Copy)]
struct Hold {
    sheet: Sheet,
    grasp: f32,
    eye: Eye,
    posed: Option<Posed>,
}

#[derive(Clone, Copy)]
struct Posed {
    at: Instant,
    sheet: Sheet,
    eye: Eye,
    thumbs: [Thumb; 2],
}

/// The mesh the arms follow while they hold the map, for the bone hook's one-load test.
static ARMS: AtomicUsize = AtomicUsize::new(0);
static HOLD: Mutex<Option<Hold>> = Mutex::new(None);

fn hold() -> std::sync::MutexGuard<'static, Option<Hold>> {
    HOLD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the bone hook has the map's arms in `component`.
#[inline]
pub fn holds(component: *mut c_void) -> bool {
    let arms = ARMS.load(Ordering::Relaxed);
    arms != 0 && component.addr() == arms
}

/// The bone hook, for the mesh [`holds`] named: puts the hands on the sheet.
pub fn pose_arms(skel: &Skeleton, rig: &SurvivorRig, ref_cs: &[Transform], local: &mut [Transform]) -> bool {
    let mut slot = hold();
    let Some(h) = slot.as_mut() else { return false };
    let thumbs = pose(skel, rig, ref_cs, local, &h.sheet, h.grasp, h.eye);
    h.posed = thumbs.map(|thumbs| Posed { at: Instant::now(), sheet: h.sheet, eye: h.eye, thumbs });
    thumbs.is_some()
}

fn put_down() {
    ARMS.store(0, Ordering::Relaxed);
    *hold() = None;
}

/// The camera: where it is and its forward, right and up.
struct Camera {
    at: [f32; 3],
    axes: [[f32; 3]; 3],
}

impl Camera {
    fn read(pc: *mut c_void) -> Option<Self> {
        let (at, pitch, yaw) = unsafe { read_camera_pov(pc) }?;
        let ((sp, cp), (sy, cy)) = (pitch.to_radians().sin_cos(), yaw.to_radians().sin_cos());
        Some(Self { at, axes: [[cp * cy, cp * sy, sp], [-sy, cy, 0.0], [-sp * cy, -sp * sy, cp]] })
    }

    fn world_of(&self, view: [f32; 3]) -> [f32; 3] {
        core::array::from_fn(|i| self.at[i] + (0..3).map(|a| self.axes[a][i] * view[a]).sum::<f32>())
    }
}

/// `ComponentToWorld`: rotation, translation, scale.
#[derive(Clone, Copy)]
struct Placed([[f32; 4]; 3]);

impl Placed {
    fn world_of(&self, p: Vec3) -> [f32; 3] {
        let [q, t, s] = self.0;
        let turned = Quat::from_arr(q).rotate(Vec3::new(p.x * s[0], p.y * s[1], p.z * s[2]));
        [turned.x + t[0], turned.y + t[1], turned.z + t[2]]
    }

    /// Where `camera` is among the arms.
    fn eye(&self, camera: &Camera) -> Eye {
        let [q, t, _] = self.0;
        let back = Quat::from_arr(q).conj();
        let [ahead, right, up] = camera.axes.map(|a| back.rotate(Vec3::from_arr(a)));
        Eye { at: back.rotate(Vec3::new(camera.at[0] - t[0], camera.at[1] - t[1], camera.at[2] - t[2])), turn: Quat::from_basis(-right, ahead, up) }
    }
}

fn object_at(base: GamePtr<u8>, offset: usize) -> Option<GamePtr<u8>> {
    GamePtr::new(base.read_at::<usize>(offset)?)
}

/// The mesh that moves the arms the player sees; `None` when no arms are in view or they hold a
/// Dino Book.
fn arms_in_view(pc: *mut c_void) -> Option<(usize, Placed)> {
    if held_mesh::current_act().is_some() {
        return None;
    }
    let ch = GamePtr::<u8>::from_ptr(player_character(pc)?.ptr().cast())?;
    let arms = object_at(ch, AShooterCharacter_Mesh1P)?;
    // Stock shows the arms to their owner in first person only.
    let unseen = arms.read_at::<u32>(UPrimitiveComponent_bOwnerNoSee)? & UPrimitiveComponent_bOwnerNoSee_MASK != 0;
    if unseen || ch.read_at::<u32>(AActor_bHidden)? & AActor_bHidden_MASK != 0 {
        return None;
    }
    let leader = object_at(object_at(ch, AShooterCharacter_CurrentWeapon)?, AShooterWeapon_Mesh1P)?;
    Some((leader.addr(), Placed(leader.read_at(USceneComponent_ComponentToWorld)?)))
}

/// A world point on screen; `None` behind the eye.
fn on_screen(m: &[[f32; 4]; 4], clip: [f32; 2], p: [f32; 3]) -> Option<[f32; 2]> {
    let at = |c: usize| p[0] * m[0][c] + p[1] * m[1][c] + p[2] * m[2][c] + m[3][c];
    let w = at(3);
    (w > 1.0).then(|| [(at(0) / w * 0.5 + 0.5) * clip[0], (0.5 - at(1) / w * 0.5) * clip[1]])
}

/// The held map from one frame to the next.
#[derive(Default)]
pub struct HeldMap {
    raise: Raise,
    open: bool,
    eye: Option<Eye>,
    /// Where the mouse is on screen; the map's own cursor is where that falls on the sheet.
    pub pointer: [f32; 2],
    /// The sheet as last drawn.
    pub seen: Option<Held>,
}

impl HeldMap {
    /// Brings the sheet up or down by one frame and says where it is on screen: `None` when it is
    /// away, or while the game gives no view to stand it in.
    pub fn step(&mut self, ctx: &CanvasCtx, pc: *mut c_void, ui: &MapUiState, cfg: &MapSettings, dt: f32) -> Option<Held> {
        if ui.full_open != self.open {
            self.open = ui.full_open;
            if self.open {
                crate::dino_motion::hook::install();
            }
            if let Some(at) = player_location(pc) {
                let cue = if self.open { SOUND_UP } else { SOUND_DOWN };
                play_spatial_sound(pc, at, cue, &SoundSettings::default(), 1.0, 1.0);
            }
        }
        self.raise.step(self.open, dt);
        self.seen = if self.raise.away() { None } else { self.place(ctx, pc, ui.sheet_rect([ctx.clip_x, ctx.clip_y], cfg), dt) };
        if self.seen.is_none() {
            put_down();
            self.eye = None;
        }
        self.seen.clone()
    }

    fn place(&mut self, ctx: &CanvasCtx, pc: *mut c_void, flat: [f32; 4], dt: f32) -> Option<Held> {
        let clip = [ctx.clip_x, ctx.clip_y];
        let vp = ctx.view_projection_matrix()?;
        let camera = Camera::read(pc)?;
        let corner = on_screen(&vp, clip, camera.world_of([100.0, 100.0, 100.0]))?;
        let tan = [0.5 * clip[0] / (corner[0] - 0.5 * clip[0]), 0.5 * clip[1] / (0.5 * clip[1] - corner[1])];
        if !tan.iter().all(|t| (0.05..20.0).contains(t)) {
            return None;
        }
        let [x, y, w, h] = flat;
        let view = Frame { tan, center: [(x + w * 0.5) / clip[0] * 2.0 - 1.0, 1.0 - (y + h * 0.5) / clip[1] * 2.0], half: [w / clip[0], h / clip[1]] };
        let sheet = Sheet::at(&self.raise, view);

        // What the arms did this frame is what is on screen; the new sheet is for their next.
        let arms = arms_in_view(pc).map(|(mesh, placed)| (mesh, placed, placed.eye(&camera))).filter(|(.., eye)| eye.at.len() < ARMS_NEAR_CM);
        let mut posed = None;
        if let Some((mesh, placed, eye)) = arms {
            let eye = self.eye.map_or(eye, |last| last.toward(eye, 1.0 - (-dt / FOLLOW_S).exp()));
            self.eye = Some(eye);
            let last = (ARMS.swap(mesh, Ordering::Relaxed) == mesh).then(|| hold().and_then(|h| h.posed)).flatten();
            posed = last.filter(|p| p.at.elapsed() < POSE_LASTS).map(|p| (p, placed));
            *hold() = Some(Hold { sheet, grasp: self.raise.grasp(), eye, posed: last });
        } else {
            put_down();
            self.eye = None;
        }

        let project = |p: [f32; 3]| on_screen(&vp, clip, p);
        let all = |corners: [[f32; 3]; 4], world: &dyn Fn([f32; 3]) -> [f32; 3]| -> Option<Corners> {
            let mut out = [[0.0; 2]; 4];
            for (to, from) in out.iter_mut().zip(corners) {
                *to = project(world(from))?;
            }
            Some(out)
        };
        let Some((held, placed)) = posed else {
            let [front, back] = sheet.corners();
            let world = |p| camera.world_of(p);
            return Held::new(clip, flat, all(front, &world)?, (sheet.bow != 0.0).then(|| all(back, &world)).flatten(), Vec::new());
        };
        let [front, back] = held.sheet.corners();
        let world = |p| placed.world_of(held.eye.to_arms(p));
        let across = on_screen(&vp, clip, camera.world_of([100.0, 1.0, 0.0]))?[0] - 0.5 * clip[0];
        let thumbs = held.thumbs.iter().filter_map(|thumb| {
            let mut out: ThumbOnScreen = [[0.0; 3]; 4];
            for ((to, joint), cm) in out.iter_mut().zip(thumb).zip(THUMB_CM) {
                let at = placed.world_of(*joint);
                let [x, y] = project(at)?;
                let ahead: f32 = (0..3).map(|i| (at[i] - camera.at[i]) * camera.axes[0][i]).sum();
                *to = [x, y, cm * across * 100.0 / ahead.max(1.0)];
            }
            Some(out)
        });
        Held::new(clip, flat, all(front, &world)?, (held.sheet.bow != 0.0).then(|| all(back, &world)).flatten(), thumbs.collect())
    }

    /// A point on screen as the open map sees it.
    pub fn to_map(&self, ui: &MapUiState, [x, y]: [f32; 2]) -> [f32; 2] {
        match &self.seen {
            Some(held) if ui.full_open && !ui.glance_mode => held.to_paper(x, y),
            _ => [x, y],
        }
    }

    /// Lets go of the arms at once: the world is gone or this client is being replaced.
    pub fn drop_it(&mut self) {
        *self = Self { pointer: self.pointer, ..Self::default() };
        put_down();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wherever stock stands the arms, a point before the camera is the same point in the world.
    #[test]
    fn the_arms_and_the_camera_agree_on_where_the_sheet_is() {
        let ((sp, cp), (sy, cy)) = ((-0.3f32).sin_cos(), 2.1f32.sin_cos());
        let camera = Camera { at: [1000.0, -2000.0, 300.0], axes: [[cp * cy, cp * sy, sp], [-sy, cy, 0.0], [-sp * cy, -sp * sy, cp]] };
        let q = Quat::from_axis_angle(Vec3::new(0.2, -0.4, 0.8), 1.3);
        let arms = Placed([[q.x, q.y, q.z, q.w], [1003.0, -1996.0, 298.0, 0.0], [1.0, 1.0, 1.0, 0.0]]);
        let eye = arms.eye(&camera);
        for p in [[30.0, 0.0, 0.0], [28.0, 21.0, -8.0], [31.0, -4.0, 12.0]] {
            let (a, b) = (camera.world_of(p), arms.world_of(eye.to_arms(p)));
            assert!((0..3).all(|i| (a[i] - b[i]).abs() < 0.01), "{a:?} {b:?}");
        }
    }

    #[test]
    fn idle_the_bone_hook_finds_no_arms_of_ours() {
        put_down();
        assert!(!holds(core::ptr::null_mut()));
        assert!(!holds(core::ptr::without_provenance_mut(0x7000_0000)));
    }
}

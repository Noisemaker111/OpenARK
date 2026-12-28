//! The ground runes: deferred decals on the real terrain, a cut-stone layer and a light layer for the
//! seal ring and for the species' sigil (`tools/mod/spell-book/art/runes.ts` cooks them).
//!
//! The HUD frame says which seals there should be; this spawns, moves, recolours and destroys the
//! decal components to match.

use super::world_fx::find_or_load_object;
use crate::game::field::UDecalComponent_SortOrder;
use crate::ue::{sym, wide};
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use game_toolkit::ptr::{DefaultUserAddr, GamePtr, Validity};
use std::collections::HashMap;

const SYM_SPAWN_DECAL: &str = "?SpawnDecalAtLocation@UGameplayStatics@@SAPEAVUDecalComponent@@PEAVUObject@@PEAVUMaterialInterface@@VFVector@@2VFRotator@@M@Z";
const SYM_CREATE_MID: &str = "?CreateDynamicMaterialInstance@UDecalComponent@@UEAAPEAVUMaterialInstanceDynamic@@XZ";
const SYM_SET_SCALAR: &str = "?SetScalarParameterValue@UMaterialInstanceDynamic@@QEAAXVFName@@M@Z";
const SYM_SET_VECTOR: &str = "?SetVectorParameterValue@UMaterialInstanceDynamic@@QEAAXVFName@@UFLinearColor@@@Z";
const SYM_DESTROY: &str = "?DestroyComponent@USceneComponent@@UEAAXXZ";
const SYM_MOVE: &str = "?SetWorldLocationAndRotation@USceneComponent@@QEAAXVFVector@@VFRotator@@_N@Z";
const SYM_FNAME_NEW: &str = "??0FName@@QEAA@PEB_WHW4EFindName@@@Z";

const RINGS: [&str; 8] = ["Learning", "Stage1", "Stage2", "Stage3", "Stage4", "Stage5", "Impact", "Pool"];
/// The `Seal::ring` of the cracks a landing leaves.
pub const IMPACT: u8 = 6;
/// The `Seal::ring` of the light a cast throws over the ground around it: light only, nothing cut.
pub const POOL: u8 = 7;
pub const SIGILS: u8 = 12;
/// The sigil's decal is this much of the ring's width.
const SIGIL_FILL: f32 = 0.34;
/// How far above and below the aimed point the seal is projected, so it follows slopes and steps.
const DEPTH_UU: f32 = 90.0;
/// The light's strength at `Seal::light` 1.
const LIGHT: f32 = 4.0;

/// One seal as this frame wants it.
#[derive(Clone, Copy, Debug)]
pub struct Seal {
    /// What it belongs to; a seal keeps its decals while its key, ring, sigil and size hold.
    pub key: (u8, u64),
    /// 0 for a dino still being learned, else the growth stage, or [`IMPACT`] or [`POOL`].
    pub ring: u8,
    pub sigil: Option<u8>,
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    /// The turn of the seal on the ground.
    pub yaw_deg: f32,
    pub radius_uu: f32,
    /// Linear RGB of the light.
    pub color: [f32; 3],
    pub light: f32,
    /// How much of the cut stone shows, for fading a seal in and out.
    pub cut: f32,
}

/// One decal component and its material instance.
struct Layer {
    component: usize,
    instance: usize,
    lit: bool,
}

struct Spawned {
    shape: (u8, Option<u8>, u32),
    layers: Vec<Layer>,
}

#[derive(Default)]
pub struct Seals {
    /// The controller the decals were spawned for: another one means another world, whose components are gone.
    owner: usize,
    live: HashMap<(u8, u64), Spawned>,
}

/// Pitch, yaw, roll projecting down `normal`, turned `yaw_deg` on the surface.
fn rotation(normal: [f32; 3], yaw_deg: f32) -> [f32; 3] {
    let len = normal.iter().map(|v| v * v).sum::<f32>().sqrt();
    let n = if len.is_finite() && len > 1e-4 { normal.map(|v| v / len) } else { [0.0, 0.0, 1.0] };
    let flat = (n[0] * n[0] + n[1] * n[1]).sqrt();
    let yaw = if flat > 0.01 { (-n[1]).atan2(-n[0]).to_degrees() } else { yaw_deg };
    let pitch = (-n[2]).clamp(-1.0, 1.0).asin().to_degrees();
    [pitch, yaw, yaw_deg - yaw]
}

fn name(text: &str) -> Option<u64> {
    type New = unsafe extern "system" fn(*mut u64, *const u16, i32, i32) -> *mut u64;
    let new = sym(SYM_FNAME_NEW).and_then(GameFn::<New>::from_addr)?;
    let mut out = 0u64;
    // FNAME_Add: the material's parameter is already in the table, so this finds it.
    unsafe { (new.as_fn())(&mut out, wide(text).as_ptr(), 0, 1) };
    Some(out)
}

fn spawn(world: *mut c_void, material: &str, seal: &Seal, radius: f32, order: i32, lit: bool) -> Option<Layer> {
    type Spawn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const [f32; 3], *const [f32; 3], *const [f32; 3], f32) -> *mut c_void;
    type Create = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
    let spawn = sym(SYM_SPAWN_DECAL).and_then(GameFn::<Spawn>::from_addr)?;
    let create = sym(SYM_CREATE_MID).and_then(GameFn::<Create>::from_addr)?;
    let asset = find_or_load_object(core::ptr::null_mut(), &format!("/Game/Mods/OpenARKSpellBook/{material}.{material}"));
    if asset.is_null() {
        crate::log(&format!("spellbook: {material} did not load"));
        return None;
    }
    let size = [DEPTH_UU, radius, radius];
    let turn = rotation(seal.normal, seal.yaw_deg);
    let component = unsafe { (spawn.as_fn())(world, asset, &size, &seal.pos, &turn, 0.0) };
    if !DefaultUserAddr::is_valid(component as usize) {
        return None;
    }
    // Making the instance re-registers the decal, which is when the renderer reads the order.
    GamePtr::<u8>::from_ptr(component.cast())?.write_at(UDecalComponent_SortOrder, order);
    let instance = unsafe { (create.as_fn())(component) };
    Some(Layer { component: component as usize, instance: instance as usize, lit })
}

fn destroy(spawned: &Spawned) {
    type Destroy = unsafe extern "system" fn(*mut c_void);
    let Some(destroy) = sym(SYM_DESTROY).and_then(GameFn::<Destroy>::from_addr) else { return };
    for layer in &spawned.layers {
        unsafe { (destroy.as_fn())(core::ptr::with_exposed_provenance_mut(layer.component)) };
    }
}

fn paint(spawned: &Spawned, seal: &Seal) {
    type Move = unsafe extern "system" fn(*mut c_void, *const [f32; 3], *const [f32; 3], bool);
    type Scalar = unsafe extern "system" fn(*mut c_void, u64, f32);
    type Vector = unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4]);
    let (Some(shift), Some(scalar), Some(vector), Some(intensity), Some(color), Some(opacity)) = (
        sym(SYM_MOVE).and_then(GameFn::<Move>::from_addr),
        sym(SYM_SET_SCALAR).and_then(GameFn::<Scalar>::from_addr),
        sym(SYM_SET_VECTOR).and_then(GameFn::<Vector>::from_addr),
        name("Intensity"),
        name("Color"),
        name("Opacity"),
    ) else {
        return;
    };
    let turn = rotation(seal.normal, seal.yaw_deg);
    for layer in &spawned.layers {
        let component = core::ptr::with_exposed_provenance_mut::<c_void>(layer.component);
        let instance = core::ptr::with_exposed_provenance_mut::<c_void>(layer.instance);
        unsafe { (shift.as_fn())(component, &seal.pos, &turn, false) };
        if !DefaultUserAddr::is_valid(layer.instance) {
            continue;
        }
        if layer.lit {
            let tint = [seal.color[0], seal.color[1], seal.color[2], 1.0];
            unsafe {
                (vector.as_fn())(instance, color, &tint);
                (scalar.as_fn())(instance, intensity, LIGHT * seal.light.max(0.0));
            }
        } else {
            unsafe { (scalar.as_fn())(instance, opacity, seal.cut.clamp(0.0, 1.0)) };
        }
    }
}

impl Seals {
    /// Makes the world's decals match `wanted`.
    pub fn sync(&mut self, pc: *mut c_void, wanted: &[Seal]) {
        if self.owner != pc as usize {
            self.live.clear();
            self.owner = pc as usize;
        }
        self.live.retain(|key, spawned| {
            let keep = wanted.iter().any(|s| s.key == *key);
            if !keep {
                destroy(spawned);
            }
            keep
        });
        for seal in wanted {
            let shape = (seal.ring.min(POOL), seal.sigil.map(|s| s % SIGILS), seal.radius_uu.round() as u32);
            if self.live.get(&seal.key).is_some_and(|s| s.shape != shape)
                && let Some(old) = self.live.remove(&seal.key)
            {
                destroy(&old);
            }
            let spawned = self.live.entry(seal.key).or_insert_with(|| {
                let ring = RINGS[usize::from(shape.0)];
                let mut parts = vec![(ring.to_string(), seal.radius_uu)];
                if let Some(sigil) = shape.1 {
                    parts.push((format!("Sigil{sigil:02}"), seal.radius_uu * SIGIL_FILL));
                }
                let layers = parts
                    .iter()
                    .flat_map(|(part, radius)| {
                        [
                            (shape.0 != POOL).then(|| spawn(pc, &format!("MIC_RuneCut_{part}"), seal, *radius, 0, false)).flatten(),
                            spawn(pc, &format!("MIC_RuneLight_{part}"), seal, *radius, 1, true),
                        ]
                    })
                    .flatten()
                    .collect();
                Spawned { shape, layers }
            });
            paint(spawned, seal);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_ground_projects_straight_down_with_the_seal_turned() {
        let [pitch, yaw, roll] = rotation([0.0, 0.0, 1.0], 30.0);
        assert!((pitch + 90.0).abs() < 0.01 && (yaw - 30.0).abs() < 0.01 && roll.abs() < 0.01);
        let [pitch, yaw, _] = rotation([0.6, 0.0, 0.8], 30.0);
        assert!((pitch + 53.13).abs() < 0.1 && (yaw.abs() - 180.0).abs() < 0.01);
    }
}

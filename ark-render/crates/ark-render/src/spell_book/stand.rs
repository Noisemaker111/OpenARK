//! The shown dino standing on the left page: ARK's own preview of its model, as its inventory shows
//! one. A dino out in the world is shown as it is; one carried in the book has no body to copy, so its
//! species' model is shown, painted in the dino's colours as `RefreshColorization` paints a living one.

use crate::hud::inspect::Preview3DHost;
use super::seals::{SYM_SET_VECTOR, name};
use crate::game::field::{APrimalDinoCharacter_ColorSetIntensityMultipliers, APrimalDinoCharacter_ColorizationIntensity};
use crate::ue::sym;
use ::ark_ui::draw_cmd::TextureRef;
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;
use std::time::Instant;

/// What stands for one dino.
struct Model {
    id: u64,
    mesh: usize,
    /// The species' default object, when the model still has to be painted as this dino.
    unpainted: Option<usize>,
}

#[derive(Default)]
pub struct Stand {
    host: Preview3DHost,
    of: Option<Model>,
    ticked: Option<Instant>,
}

impl Stand {
    /// The picture of dino `id`, of class `path` and with these colour IDs; `None` while this client
    /// has no model for it.
    pub fn picture(&mut self, pc: *mut c_void, id: u64, path: &str, colors: [u8; 6]) -> Option<TextureRef> {
        if self.of.as_ref().is_none_or(|m| m.id != id) {
            // A mesh that is not there yet is looked for again on the next frame.
            self.of = model_of(pc, id, path);
            // Two carried dinos of a species share its mesh, and the last one's paint is on the copy.
            self.host.copy_again();
        }
        let model = self.of.as_mut()?;
        let world = crate::pings::world_of(pc)?;
        let now = Instant::now();
        let dt = self.ticked.replace(now).map_or(1.0 / 60.0, |then| now.duration_since(then).as_secs_f32());
        let native_res = self.host.portrait(world, GamePtr::new(model.mesh)?, dt);
        if let Some(species) = model.unpainted.and_then(GamePtr::new)
            && let Some(copy) = self.host.copy()
        {
            model.unpainted = None;
            if paint(copy, species, colors).is_none() {
                crate::log("spellbook: a carried dino's model kept its species' colours");
            }
        }
        (native_res != 0).then_some(TextureRef::InspectRenderTarget { native_res })
    }

    /// Lets the preview go while no page shows it.
    pub fn rest(&mut self) {
        if self.of.take().is_some() {
            self.host.cleanup();
            self.ticked = None;
        }
    }
}

/// The dino itself when this client has it, else its class's default object.
fn model_of(pc: *mut c_void, id: u64, path: &str) -> Option<Model> {
    let live = crate::pings::dino_actor(pc, id, &mut None, [0.0; 3]);
    let species = if live.is_none() { GamePtr::<c_void>::from_ptr(crate::map::species_icon::default_object(path)?) } else { None };
    let of = live.and_then(|p| GamePtr::<c_void>::from_ptr(p)).or(species)?;
    let mesh = of.read_at::<usize>(crate::game::field::ACharacter_Mesh)?;
    GamePtr::<c_void>::new(mesh).map(|_| Model { id, mesh, unpainted: species.map(GamePtr::addr) })
}

/// ARK's colour for a colour ID, linear, as `UPrimalGameData` lists it.
pub fn color_of(id: u8) -> Option<[f32; 4]> {
    type Lookup = unsafe extern "system" fn(*mut c_void, *mut [f32; 4], i32) -> *mut [f32; 4];
    let lookup = sym("?GetColorForDefinition@UPrimalGameData@@QEAA?AUFLinearColor@@H@Z").and_then(GameFn::<Lookup>::from_addr)?;
    let data = crate::shrink_gate::primal_game_data()?;
    let index = i32::from(id).checked_sub(1).filter(|i| *i >= 0)?;
    let mut out = [0.0f32; 4];
    // SAFETY: a member function of the live game data, returning its struct through `out`.
    unsafe { (lookup.as_fn())(data.as_mut_ptr().cast(), &mut out, index) };
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Paints a preview's copy of a species' mesh in one dino's colours: `Color0` to `Color5` on each
/// material, at the strengths the species gives its regions.
fn paint(copy: GamePtr<c_void>, species: GamePtr<c_void>, colors: [u8; 6]) -> Option<()> {
    type Count = unsafe extern "system" fn(*const c_void) -> i32;
    type Create = unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void;
    type Vector = unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4]);
    let count = sym("?GetNumMaterials@USkinnedMeshComponent@@UEBAHXZ").and_then(GameFn::<Count>::from_addr)?;
    let create = sym("?CreateAndSetMaterialInstanceDynamic@UPrimitiveComponent@@UEAAPEAVUMaterialInstanceDynamic@@H@Z").and_then(GameFn::<Create>::from_addr)?;
    let vector = sym(SYM_SET_VECTOR).and_then(GameFn::<Vector>::from_addr)?;
    let whole = species.read_at::<f32>(APrimalDinoCharacter_ColorizationIntensity)?;
    let regions = species.read_at::<[f32; 6]>(APrimalDinoCharacter_ColorSetIntensityMultipliers)?;
    let mut inks = Vec::new();
    for (region, id) in colors.into_iter().enumerate().filter(|(_, id)| *id != 0) {
        inks.push((name(&format!("Color{region}"))?, color_of(id)?.map(|v| v * whole * regions[region])));
    }
    // SAFETY: `copy` is the preview's own skinned mesh component, on the game thread.
    let materials = unsafe { (count.as_fn())(copy.as_ptr()) };
    for i in 0..materials.clamp(0, 32) {
        let material = unsafe { (create.as_fn())(copy.as_mut_ptr(), i) };
        let Some(material) = GamePtr::<c_void>::from_ptr(material) else { continue };
        for (parameter, ink) in &inks {
            unsafe { (vector.as_fn())(material.as_mut_ptr(), *parameter, ink) };
        }
    }
    Some(())
}

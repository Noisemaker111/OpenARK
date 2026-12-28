//! The shown dino standing on the left page: ARK's own preview of its model, as its inventory shows
//! one. A dino out in the world is shown as it is, in its own colours; one carried in the book has no
//! body to copy, so its species' model is shown.

use crate::hud::inspect::Preview3DHost;
use ::ark_ui::draw_cmd::TextureRef;
use core::ffi::c_void;
use game_toolkit::ptr::GamePtr;
use std::time::Instant;

#[derive(Default)]
pub struct Stand {
    host: Preview3DHost,
    /// The dino the model was chosen for, and its mesh component.
    of: Option<(u64, usize)>,
    ticked: Option<Instant>,
}

impl Stand {
    /// The picture of dino `id`, of class `path`; `None` while this client has no model for it.
    pub fn picture(&mut self, pc: *mut c_void, id: u64, path: &str) -> Option<TextureRef> {
        if self.of.is_none_or(|(of, _)| of != id) {
            // A mesh that is not there yet is looked for again on the next frame.
            self.of = mesh_of(pc, id, path).map(|mesh| (id, mesh));
        }
        let (_, mesh) = self.of?;
        let world = crate::pings::world_of(pc)?;
        let now = Instant::now();
        let dt = self.ticked.replace(now).map_or(1.0 / 60.0, |then| now.duration_since(then).as_secs_f32());
        let native_res = self.host.portrait(world, GamePtr::new(mesh)?, dt);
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

/// The mesh of the dino itself when this client has it, else of its class's default object.
fn mesh_of(pc: *mut c_void, id: u64, path: &str) -> Option<usize> {
    let mut found = None;
    let actor = crate::pings::dino_actor(pc, id, &mut found, [0.0; 3]).or_else(|| crate::map::species_icon::default_object(path))?;
    // SAFETY: a live dino or a dino class's default object.
    let mesh: *mut c_void = unsafe { crate::ue::read(actor, crate::game::field::ACharacter_Mesh) };
    GamePtr::<c_void>::from_ptr(mesh).map(|m| m.as_ptr() as usize)
}

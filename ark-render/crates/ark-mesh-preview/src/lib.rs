//! The game's real creatures, drawn without ARK. `Dino::load` reads a species Blueprint from the
//! local install (mesh, idle animation, materials, saddle, size); `Dino::render` poses it and
//! returns a transparent RGBA picture. Works for any species, modded ones included.

pub mod anim;
pub mod content;
pub mod material;
pub mod math;
pub mod mesh;
pub mod package;
pub mod render;
pub mod species;
pub mod texture;
pub mod ui;

pub use content::Content;
pub use render::View;
pub use species::{Dino, DinoSpec};
pub use ui_raster::Image;

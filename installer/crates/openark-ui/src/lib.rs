//! The OpenARK app's screens (Anomaly Rune, pure Rust, no OS calls).
//! The Windows host in `installer/src/gui` fills a [`model::UiModel`] and runs
//! its [`model::Action`]s; `examples/render.rs` draws every screen to PNG.
#![forbid(unsafe_code)]

pub mod content;
mod deck;
pub mod maps;
pub mod model;
mod showcase;
pub mod scenes;
pub mod theme;
pub mod view;
mod widgets;

pub use rune;

use std::sync::Arc;

/// Decode a PNG/JPEG; `None` if it is not one.
pub fn decode(bytes: Vec<u8>) -> Option<rune::Image> {
    static CACHE: std::sync::OnceLock<rune::ImageCache> = std::sync::OnceLock::new();
    let image = CACHE.get_or_init(|| rune::ImageCache::new(Arc::new(|| {}))).load(bytes);
    image.wait().is_ok().then_some(image)
}

/// An app description with OpenARK's fonts, ready for the caller to add to.
pub fn spec() -> rune::AppSpec<model::UiModel> {
    rune::AppSpec {
        min_size: Some(view::MIN_SIZE),
        fonts: theme::FONTS,
        families: (theme::SANS, "monospace"),
        scenes: scenes::SCENES,
        ..rune::AppSpec::without_init("OpenARK", view::DEFAULT_SIZE, view::view)
    }
}

/// The model with the pictures that ship inside the app.
pub fn new_model() -> model::UiModel {
    let mut m = model::UiModel { hosting: content::hosting(), ..Default::default() };
    for (key, bytes) in content::BUILTIN_ART {
        if let Some(image) = decode(bytes.to_vec()) {
            m.art.0.insert((*key).to_string(), image);
        }
    }
    m
}

#[cfg(test)]
mod tests;

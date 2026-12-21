//! The radial wheels' pure layer: layout and drawing (`draw`), tap-or-hold timing and slice
//! picking (`hold`), the fixed orders (`order`), slice icons (`icons`) and which stock tame
//! commands make the wheel (`tame`). The payload's `wheel` module reads the game and calls these.

pub mod draw;
pub mod hold;
pub mod icons;
pub mod order;
pub mod tame;

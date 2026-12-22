//! The radial wheels' pure layer: layout and drawing (`draw`), tap-or-hold timing and slice
//! picking (`hold`), the fixed orders (`order`), slice icons (`icons`) and which stock tame
//! commands make the wheel (`tame`). The payload's `wheel` module reads the game and calls these.

pub mod draw;
pub mod gate;
pub mod hold;
pub mod icons;
pub mod input;
#[cfg(test)]
mod input_matrix_tests;
pub mod order;
#[cfg(test)]
mod parity_tests;
pub mod reequip;
pub mod tame;

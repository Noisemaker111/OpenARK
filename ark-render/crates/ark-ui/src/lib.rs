//! OpenARK's in-game UI as pure Rust. Everything here builds a `DrawList` from plain data: no game
//! memory, no `unsafe`, so it compiles and tests in seconds on its own. The payload
//! (`ark-render`) reads the game, calls these, and submits the lowered list to `FCanvas`.
//!
//! - `draw_cmd`: the `DrawList` every HUD, map, wheel and mod UI draws into.
//! - `dump`: one HUD frame's submitted lists as JSON (a bench script's `ui-dump`), which
//!   `openark mod ui --dump` renders to PNG.
//! - `lower`: what the game submits (and the preview rasterizes) for a `DrawList`.
//! - `color`, `geom`, `tex`, `widgets`: ARK colours, triangle builders, the cooked UI texture
//!   catalog and the ARK-native panel/button/header helpers.
//! - `wheel`: the radial wheels.
//! - `paper_map`: the map as an old sheet of ARK's note paper: paper, ink, and a mark per resource.
//! - `reload_card`: the "what changed" card a reload shows (tools/reload.ts writes what it says).
//! - `preview` (feature `preview`): renders a `DrawList` to a PNG with ARK's own textures, and the
//!   scene list `openark mod ui` renders. A new mod's UI adds its scene there.

// Geometry builders and DrawList methods mirror UE's long FCanvas parameter lists.
#![allow(clippy::too_many_arguments)]

pub mod color;
pub mod coords_card;
pub mod day_badge;
pub mod draw_cmd;
pub mod dump;
pub mod geom;
pub mod lower;
#[cfg(feature = "preview")]
pub mod preview;
pub mod paper_map;
pub mod reload_card;
pub mod settings_math;
pub mod settings_viz;
pub mod spell_book;
pub mod tame_card;
pub mod tame_data;
pub mod tex;
pub mod wheel;
pub mod widgets;

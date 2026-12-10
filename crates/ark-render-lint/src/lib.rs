#![forbid(unsafe_code)]

//! Deterministic UE 5.8.3 -> Vulkan Render Parity Linter (`ark-render-lint`).
//!
//! Replaces subjective pixel-heatmap squinting with compiler-style diagnostics (`E001`–`E008`,
//! `W001`–`W006`) grounded in reverse-engineered `ArkAscended.exe` (UE `5.8.3`, ARK `98.15`,
//! `TS=0x8B49AECB`) live scene offsets and structured per-capture audit telemetry.

pub mod audit;
pub mod fixtures;
pub mod report;
pub mod rules;
pub mod ue5_scene_truth;

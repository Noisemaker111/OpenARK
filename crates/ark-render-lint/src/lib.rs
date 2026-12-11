#![forbid(unsafe_code)]

//! Deterministic UE 5.8.3 -> Vulkan Render Parity Linter (`ark-render-lint`).
//!
//! Compiler-style diagnostics (`E001`–`E010`, `W001`–`W006`) grounded in reverse-engineered
//! `ArkAscended.exe` (UE `5.8.3`, ARK `98.15`, `TS=0x8B49AECB`) live scene offsets, strict
//! typed audit evidence (`EvidenceStatus`), and deterministic whole-frame + 8x8 tile pixel
//! differential checks (`E010`).

pub mod audit;
pub mod fixtures;
pub mod pixel_diff;
pub mod report;
pub mod rules;
pub mod ue5_scene_truth;

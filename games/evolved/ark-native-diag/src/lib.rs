//! Offline verification and structured logging oracle suite for the 1:1 native Rust ASE
//! dedicated server rewrite (Stage 88.11):
//!
//! - [`thunk_census`]: walks cooked `.uasset`/`.umap` Blueprint bytecode via `ark-package`,
//!   extracts native C++ `/Script/*` function calls across math/final/virtual/context/delegate
//!   opcodes, ranks them by static call-site and package count, emits JSON/text reports, and
//!   generates compiling Rust thunk-registry stub scaffolding for `ark-bpvm`.
//! - [`net_diff`]: compact binary/JSONL packet-trace format and sub-10 ms bit-level network diff
//!   oracle reporting exact first divergent sequence, channel, bunch flags, bit offset, hex
//!   context, and covering `FRepLayout` property name.
//! - [`move_diff`]: compact binary/JSONL tick-trace format and sub-10 ms movement/physics diff
//!   oracle with per-field tolerances reporting exact first divergent tick, actor, field, delta,
//!   preceding input, and aggregate RMSE/max-drift stats.
//! - [`boot_diag`]: canonical `ark-server-diag.jsonl` event schema, emitter, and one-screen
//!   summary analyzer with pass/fail verdicts.

pub mod boot_diag;
pub mod json;
pub mod move_diff;
pub mod net_diff;
pub mod thunk_census;

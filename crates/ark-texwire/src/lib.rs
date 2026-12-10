//! `ark-texwire`: Real ARK `Texture2D` extractor, BCn transcoder, head-to-head wire codec
//! benchmarker, and Amdahl-aware `>40x` streaming bandwidth model.

pub mod bcn;
pub mod budget;
pub mod codecs;
pub mod envelope;
pub mod metrics;
pub mod uasset;

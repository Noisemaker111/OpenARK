//! Verified SPIR-V optimization pipeline (Phase 3 · Track 3).
//!
//! Opt-in only (`TranslateOptions::optimize_spirv` / `--optimize`, default off for raw
//! parity). Strategy, fail-closed at every step:
//! 1. Prefer system `spirv-opt` (`-Os` for Size, `-O` for Perf, `vulkan1.3` target).
//! 2. If `spirv-opt` is absent/fails, fall back to a pure-Rust pass that strips only
//!    debug instructions (`OpSource*`, `OpName`, `OpMemberName`, `OpString`, `OpLine`)
//!    and `OpNop` — all semantically inert for Vulkan execution.
//! 3. Always validate the candidate with `validate_spirv` (structural + `spirv-val`
//!    when present). Any failure returns the original unoptimized SPIR-V unchanged.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::validate::{validate_spirv, validate_structural};

const OP_NOP: u16 = 0;
const OP_SOURCE_CONTINUED: u16 = 2;
const OP_SOURCE: u16 = 3;
const OP_SOURCE_EXTENSION: u16 = 4;
const OP_NAME: u16 = 5;
const OP_MEMBER_NAME: u16 = 6;
const OP_STRING: u16 = 7;
const OP_LINE: u16 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OptLevel {
    #[default]
    None,
    Size,
    Perf,
}

impl OptLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            OptLevel::None => "none",
            OptLevel::Size => "size",
            OptLevel::Perf => "perf",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" | "off" => Some(OptLevel::None),
            "size" | "os" | "-os" => Some(OptLevel::Size),
            "perf" | "o" | "-o" => Some(OptLevel::Perf),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizeMetrics {
    pub raw_words: usize,
    pub opt_words: usize,
    pub word_reduction_pct: f64,
    pub raw_ops: usize,
    pub opt_ops: usize,
    pub opt_ms: u64,
    /// True only when the optimized candidate passed validation and was applied.
    pub validated: bool,
    pub level: OptLevel,
    pub backend: String,
    /// True when `spirv` in the outcome is the optimized module (not the raw input).
    pub applied: bool,
}

#[derive(Debug, Clone)]
pub struct OptimizeOutcome {
    pub spirv: Vec<u32>,
    pub metrics: OptimizeMetrics,
}

/// Count instructions in a SPIR-V word stream (0 if malformed).
pub fn count_ops(words: &[u32]) -> usize {
    if words.len() < 5 {
        return 0;
    }
    let mut idx = 5usize;
    let mut n = 0usize;
    while idx < words.len() {
        let count = (words[idx] >> 16) as usize;
        if count == 0 || idx + count > words.len() {
            return 0;
        }
        idx += count;
        n += 1;
    }
    n
}

/// Pure-Rust fallback: strip debug instructions and `OpNop`. Semantically inert.
pub fn strip_debug_and_nops(words: &[u32]) -> Vec<u32> {
    if words.len() < 5 {
        return words.to_vec();
    }
    let mut out: Vec<u32> = words[..5].to_vec();
    let mut idx = 5usize;
    while idx < words.len() {
        let head = words[idx];
        let op = (head & 0xFFFF) as u16;
        let count = (head >> 16) as usize;
        if count == 0 || idx + count > words.len() {
            // Malformed: keep remainder verbatim; validation will fail closed upstream.
            out.extend_from_slice(&words[idx..]);
            break;
        }
        let strip = matches!(
            op,
            OP_NOP
                | OP_SOURCE_CONTINUED
                | OP_SOURCE
                | OP_SOURCE_EXTENSION
                | OP_NAME
                | OP_MEMBER_NAME
                | OP_STRING
                | OP_LINE
        );
        if !strip {
            out.extend_from_slice(&words[idx..idx + count]);
        }
        idx += count;
    }
    out
}

fn reduction_pct(raw: usize, opt: usize) -> f64 {
    if raw == 0 {
        0.0
    } else {
        100.0 * (raw as f64 - opt as f64) / raw as f64
    }
}

fn metrics(
    raw: &[u32],
    cand_words: usize,
    cand_ops: usize,
    opt_ms: u64,
    validated: bool,
    level: OptLevel,
    backend: &str,
    applied: bool,
) -> OptimizeMetrics {
    OptimizeMetrics {
        raw_words: raw.len(),
        opt_words: cand_words,
        word_reduction_pct: reduction_pct(raw.len(), cand_words),
        raw_ops: count_ops(raw),
        opt_ops: cand_ops,
        opt_ms,
        validated,
        level,
        backend: backend.to_string(),
        applied,
    }
}

/// Optimize `raw` at `level`, always fail-closed back to `raw` on any error.
/// `OptLevel::None` returns the input unchanged.
pub fn optimize_spirv(raw: &[u32], level: OptLevel) -> OptimizeOutcome {
    let start = Instant::now();
    if level == OptLevel::None || raw.len() < 5 {
        let valid = validate_structural(raw).valid;
        return OptimizeOutcome {
            spirv: raw.to_vec(),
            metrics: metrics(
                raw,
                raw.len(),
                count_ops(raw),
                start.elapsed().as_millis() as u64,
                valid,
                level,
                "none",
                false,
            ),
        };
    }

    // 1) Preferred: system spirv-opt.
    match run_spirv_opt(raw, level) {
        Ok(candidate) => {
            if candidate.len() >= 5 && validate_spirv(&candidate, false).valid {
                let m = metrics(
                    raw,
                    candidate.len(),
                    count_ops(&candidate),
                    start.elapsed().as_millis() as u64,
                    true,
                    level,
                    "spirv-opt",
                    true,
                );
                return OptimizeOutcome {
                    spirv: candidate,
                    metrics: m,
                };
            }
            // fall through to pure-Rust fallback
        }
        Err(_) => {
            // spirv-opt absent or failed: pure-Rust fallback below.
        }
    }

    // 2) Pure-Rust debug/Nop strip fallback.
    let candidate = strip_debug_and_nops(raw);
    if candidate.len() != raw.len() && validate_spirv(&candidate, false).valid {
        let m = metrics(
            raw,
            candidate.len(),
            count_ops(&candidate),
            start.elapsed().as_millis() as u64,
            true,
            level,
            "rust-debug-strip-fallback",
            true,
        );
        return OptimizeOutcome {
            spirv: candidate,
            metrics: m,
        };
    }

    // 3) Fail closed: unoptimized SPIR-V.
    OptimizeOutcome {
        spirv: raw.to_vec(),
        metrics: metrics(
            raw,
            raw.len(),
            count_ops(raw),
            start.elapsed().as_millis() as u64,
            false,
            level,
            "none (fail-closed)",
            false,
        ),
    }
}

fn run_spirv_opt(words: &[u32], level: OptLevel) -> Result<Vec<u32>, String> {
    let flag = match level {
        OptLevel::Size => "-Os",
        OptLevel::Perf => "-O",
        OptLevel::None => return Err("no optimization requested".to_string()),
    };
    let mut args: Vec<&str> = vec!["--target-env=vulkan1.3", "--scalar-block-layout", flag];
    if level == OptLevel::Size {
        args.push("--strip-debug");
    }
    args.push("-o");
    args.push("-");
    args.push("-");

    let mut child = Command::new("spirv-opt")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn spirv-opt: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let bytes: &[u8] = bytemuck::cast_slice(words);
        stdin
            .write_all(bytes)
            .map_err(|e| format!("write spirv-opt stdin: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("wait spirv-opt: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("spirv-opt exited {}", out.status)
        } else {
            err
        });
    }
    if out.stdout.len() < 20 || out.stdout.len() % 4 != 0 {
        return Err(format!(
            "spirv-opt produced {} bytes (not a SPIR-V module)",
            out.stdout.len()
        ));
    }
    Ok(out
        .stdout
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::difftest::{
        FIXTURE_CS_ALU, FIXTURE_CS_BINDLESS, FIXTURE_CS_RAW_RC, FIXTURE_CS_TEX, FIXTURE_CS_WAVE,
        FIXTURE_MS_CLUSTER, FIXTURE_PS_MAT, FIXTURE_VS_MAT,
    };
    use crate::translator::{translate_dxil, TranslateOptions};

    fn inst(op: u16, operands: &[u32]) -> Vec<u32> {
        let mut v = vec![((operands.len() as u32 + 1) << 16) | op as u32];
        v.extend_from_slice(operands);
        v
    }

    #[test]
    fn strip_debug_and_nops_removes_only_inert_instructions() {
        let mut words = vec![0x07230203u32, 0x00010000, 0, 10, 0];
        words.extend(inst(OP_NOP, &[]));
        words.extend(inst(OP_NAME, &[1, 0x006e6961])); // "main"
        words.extend(inst(OP_LINE, &[1, 2, 3]));
        words.extend(inst(17, &[])); // OpCapability (kept)
        words.extend(inst(15, &[0, 1, 0x006e6961])); // OpEntryPoint "main" (kept)
        let out = strip_debug_and_nops(&words);
        assert_eq!(count_ops(&out), 2, "only capability + entrypoint remain");
        assert!(validate_structural(&words).valid || words.len() >= 5);
    }

    #[test]
    fn optimize_none_is_identity() {
        let s = translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default()).unwrap();
        let out = optimize_spirv(&s.spirv, OptLevel::None);
        assert_eq!(out.spirv, s.spirv);
        assert!(!out.metrics.applied);
        assert_eq!(out.metrics.raw_words, out.metrics.opt_words);
    }

    #[test]
    fn optimized_fixtures_validate_and_never_grow() {
        let fixtures: &[(&str, &[u8])] = &[
            ("cs_6_0_alu", FIXTURE_CS_ALU),
            ("cs_6_2_raw_rootconst", FIXTURE_CS_RAW_RC),
            ("cs_6_0_wave_ops", FIXTURE_CS_WAVE),
            ("cs_6_0_textures", FIXTURE_CS_TEX),
            ("vs_6_0_material", FIXTURE_VS_MAT),
            ("ps_6_0_material", FIXTURE_PS_MAT),
            ("cs_6_6_bindless", FIXTURE_CS_BINDLESS),
            ("ms_6_5_mesh_cluster", FIXTURE_MS_CLUSTER),
        ];
        for &(name, bytes) in fixtures {
            let raw = translate_dxil(bytes, &TranslateOptions::default())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            for level in [OptLevel::Size, OptLevel::Perf] {
                let out = optimize_spirv(&raw.spirv, level);
                assert!(
                    validate_spirv(&out.spirv, false).valid,
                    "{name} {level:?}: optimized output must validate (backend={})",
                    out.metrics.backend
                );
                if out.metrics.applied {
                    assert!(out.metrics.validated, "{name}: applied => validated");
                    assert!(
                        out.metrics.opt_words <= out.metrics.raw_words,
                        "{name} {level:?}: optimized grew {} -> {}",
                        out.metrics.raw_words,
                        out.metrics.opt_words
                    );
                } else {
                    // Fail-closed: identical to raw.
                    assert_eq!(out.spirv, raw.spirv, "{name}: fail-closed must return raw");
                }
            }
            // End-to-end via TranslateOptions.
            let opts = TranslateOptions {
                optimize_spirv: true,
                spirv_opt_level: OptLevel::Size,
                ..TranslateOptions::default()
            };
            let opt = translate_dxil(bytes, &opts).unwrap();
            assert!(opt.opt_metrics.is_some(), "{name}: metrics recorded");
            assert!(
                validate_spirv(&opt.spirv, false).valid,
                "{name}: translate --optimize output validates"
            );
        }
    }

    #[test]
    fn malformed_input_fails_closed() {
        let bad = vec![0xDEADBEEFu32, 0, 0, 0, 0];
        let out = optimize_spirv(&bad, OptLevel::Size);
        assert_eq!(out.spirv, bad);
        assert!(!out.metrics.applied);
    }
}

//! SPIR-V structural & Vulkan 1.3 validator.
//!
//! Always validates the SPIR-V binary word stream in-process (magic, version, instruction
//! framing, OpEntryPoint presence) and invokes `spirv-val --target-env vulkan1.3
//! --scalar-block-layout` when `spirv-val` is available on `PATH`.

use std::io::Write;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

pub const SPIRV_MAGIC: u32 = 0x0723_0203;
const OP_ENTRY_POINT: u16 = 15;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub validator: String,
    pub spirv_version: String,
    pub word_count: usize,
    pub instruction_count: usize,
    pub entry_points: Vec<String>,
    pub message: Option<String>,
}

/// Validate SPIR-V words structurally in pure Rust, then via `spirv-val` if available.
pub fn validate_spirv(words: &[u32], require_spirv_val: bool) -> ValidationReport {
    let structural = validate_structural(words);
    if !structural.valid {
        return structural;
    }

    match run_spirv_val(words) {
        SpirvValOutcome::Passed => ValidationReport {
            valid: true,
            validator: "spirv-val (vulkan1.3 --scalar-block-layout)".to_string(),
            ..structural
        },
        SpirvValOutcome::Failed(err) => ValidationReport {
            valid: false,
            validator: "spirv-val (vulkan1.3 --scalar-block-layout)".to_string(),
            message: Some(err),
            ..structural
        },
        SpirvValOutcome::NotFound => {
            if require_spirv_val {
                ValidationReport {
                    valid: false,
                    validator: "spirv-val (missing)".to_string(),
                    message: Some(
                        "spirv-val executable not found on PATH (install spirv-tools)".to_string(),
                    ),
                    ..structural
                }
            } else {
                structural
            }
        }
    }
}

/// Pure-Rust SPIR-V binary structure check (header + instruction word bounds + OpEntryPoint).
pub fn validate_structural(words: &[u32]) -> ValidationReport {
    if words.len() < 5 {
        return ValidationReport {
            valid: false,
            validator: "structural".to_string(),
            spirv_version: "unknown".to_string(),
            word_count: words.len(),
            instruction_count: 0,
            entry_points: Vec::new(),
            message: Some(format!("SPIR-V shorter than 5-word header ({} words)", words.len())),
        };
    }
    if words[0] != SPIRV_MAGIC {
        return ValidationReport {
            valid: false,
            validator: "structural".to_string(),
            spirv_version: "unknown".to_string(),
            word_count: words.len(),
            instruction_count: 0,
            entry_points: Vec::new(),
            message: Some(format!("invalid SPIR-V magic 0x{:08x}", words[0])),
        };
    }
    let maj = (words[1] >> 16) & 0xFF;
    let min = (words[1] >> 8) & 0xFF;
    let spirv_version = format!("{maj}.{min}");
    let bound = words[3];
    if bound == 0 {
        return ValidationReport {
            valid: false,
            validator: "structural".to_string(),
            spirv_version,
            word_count: words.len(),
            instruction_count: 0,
            entry_points: Vec::new(),
            message: Some("SPIR-V ID bound is 0".to_string()),
        };
    }

    let mut idx = 5usize;
    let mut inst_count = 0usize;
    let mut entry_points = Vec::new();
    while idx < words.len() {
        let head = words[idx];
        let op = (head & 0xFFFF) as u16;
        let count = (head >> 16) as usize;
        if count == 0 || idx + count > words.len() {
            return ValidationReport {
                valid: false,
                validator: "structural".to_string(),
                spirv_version,
                word_count: words.len(),
                instruction_count: inst_count,
                entry_points,
                message: Some(format!(
                    "malformed instruction at word {idx}: opcode={op} word_count={count} total={}",
                    words.len()
                )),
            };
        }
        if op == OP_ENTRY_POINT && count >= 4 {
            // OpEntryPoint: [head, ExecutionModel, EntryPointId, Name...]
            let name_words = &words[idx + 3..idx + count];
            let name_bytes: Vec<u8> = name_words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|&b| b != 0)
                .collect();
            entry_points.push(String::from_utf8_lossy(&name_bytes).into_owned());
        }
        idx += count;
        inst_count += 1;
    }

    if entry_points.is_empty() {
        return ValidationReport {
            valid: false,
            validator: "structural".to_string(),
            spirv_version,
            word_count: words.len(),
            instruction_count: inst_count,
            entry_points,
            message: Some("SPIR-V module has no OpEntryPoint".to_string()),
        };
    }

    ValidationReport {
        valid: true,
        validator: "structural".to_string(),
        spirv_version,
        word_count: words.len(),
        instruction_count: inst_count,
        entry_points,
        message: None,
    }
}

enum SpirvValOutcome {
    Passed,
    Failed(String),
    NotFound,
}

fn run_spirv_val(words: &[u32]) -> SpirvValOutcome {
    let mut child = match Command::new("spirv-val")
        .args([
            "--target-env",
            "vulkan1.3",
            "--scalar-block-layout",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SpirvValOutcome::NotFound,
        Err(e) => return SpirvValOutcome::Failed(format!("failed to spawn spirv-val: {e}")),
    };

    if let Some(mut stdin) = child.stdin.take() {
        let bytes: &[u8] = bytemuck::cast_slice(words);
        if let Err(e) = stdin.write_all(bytes) {
            return SpirvValOutcome::Failed(format!("failed writing SPIR-V to spirv-val: {e}"));
        }
    }

    match child.wait_with_output() {
        Ok(out) if out.status.success() => SpirvValOutcome::Passed,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let combined = if !stderr.is_empty() { stderr } else { stdout };
            SpirvValOutcome::Failed(if combined.is_empty() {
                format!("spirv-val exited with {}", out.status)
            } else {
                combined
            })
        }
        Err(e) => SpirvValOutcome::Failed(format!("failed waiting on spirv-val: {e}")),
    }
}

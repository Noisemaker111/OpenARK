//! SDK-dump verification (`verify-offsets`) for the tables in `super`.

use super::{
    primary_checkout_sdk_path, ALL_CLASS_LAYOUTS, ALL_NON_REFLECTED_FIELDS, ALL_REFLECTED_FIELDS,
    BUILD_CHECKOUT_SDK_PATH, CLIENT_EXE_SIZE, CLIENT_EXE_TIMESTAMP, DEFAULT_SDK_REL_PATH, UE_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Minimal deserialization schema for `target/asatool-index/sdk-client.json`.
#[derive(Debug, Deserialize)]
struct SdkDumpFile {
    target: String,
    exe_timestamp: String,
    exe_size: String,
    ue_version: String,
    types: Vec<SdkTypeEntry>,
}

#[derive(Debug, Deserialize)]
struct SdkTypeEntry {
    name: String,
    kind: String,
    #[serde(default)]
    super_name: Option<String>,
    #[serde(rename = "super", default)]
    super_raw: Option<String>,
    size: usize,
    align: usize,
    #[serde(default)]
    fields: Vec<SdkFieldEntry>,
}

impl SdkTypeEntry {
    fn parent(&self) -> Option<&str> {
        let s = self.super_raw.as_deref().or(self.super_name.as_deref())?;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

#[derive(Debug, Deserialize)]
struct SdkFieldEntry {
    name: String,
    #[serde(rename = "type")]
    prop_type: String,
    #[serde(default)]
    sub: String,
    off: usize,
    size: usize,
    #[serde(default = "default_neg_one")]
    bit: i32,
}

fn default_neg_one() -> i32 {
    -1
}

/// Single discrepancy found while verifying `ue5_scene_truth` against `sdk-client.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetMismatch {
    pub symbol: String,
    pub expected: String,
    pub actual: String,
}

/// Full offline verification report for `ue5_scene_truth` against `sdk-client.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkVerificationReport {
    pub sdk_path: String,
    pub target: String,
    pub ue_version: String,
    pub exe_timestamp: String,
    pub exe_size: String,
    pub classes_checked: usize,
    pub classes_passed: usize,
    pub fields_checked: usize,
    pub fields_passed: usize,
    pub non_reflected_documented: usize,
    pub mismatches: Vec<OffsetMismatch>,
}

impl SdkVerificationReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty()
            && self.classes_passed == self.classes_checked
            && self.fields_passed == self.fields_checked
    }
}

/// Resolves `sdk-client.json` from an explicit path, `ASA_SDK_CLIENT_PATH`, current repo
/// `target/asatool-index/sdk-client.json`, the checkout this crate was built from, or the
/// primary OpenARK checkout (read-only lookup from worktrees).
#[must_use]
pub fn discover_sdk_client_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let Ok(env_path) = std::env::var("ASA_SDK_CLIENT_PATH") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates = [
        Some(PathBuf::from(DEFAULT_SDK_REL_PATH)),
        Some(PathBuf::from("../../target/asatool-index/sdk-client.json")),
        Some(PathBuf::from(BUILD_CHECKOUT_SDK_PATH)),
        primary_checkout_sdk_path(),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Verifies every constant in `ALL_CLASS_LAYOUTS` and `ALL_REFLECTED_FIELDS` against an
/// `sdk-client.json` dump file.
pub fn verify_against_sdk_file(path: &Path) -> Result<SdkVerificationReport, String> {
    let raw =
        std::fs::read_to_string(path).map_err(|e| format!("failed to read SDK dump `{}`: {e}", path.display()))?;
    verify_against_sdk_json(&raw, &path.display().to_string())
}

/// Verifies every constant in `ALL_CLASS_LAYOUTS` and `ALL_REFLECTED_FIELDS` against an
/// in-memory `sdk-client.json` JSON string.
pub fn verify_against_sdk_json(json_text: &str, sdk_label: &str) -> Result<SdkVerificationReport, String> {
    let dump: SdkDumpFile =
        serde_json::from_str(json_text).map_err(|e| format!("failed to parse SDK JSON `{sdk_label}`: {e}"))?;

    let mut by_name: HashMap<&str, &SdkTypeEntry> = HashMap::with_capacity(dump.types.len());
    for ty in &dump.types {
        by_name.insert(ty.name.as_str(), ty);
    }

    let mut mismatches = Vec::new();
    let mut classes_passed = 0usize;
    let mut fields_passed = 0usize;

    if dump.ue_version != UE_VERSION {
        mismatches.push(OffsetMismatch {
            symbol: "META::ue_version".to_string(),
            expected: UE_VERSION.to_string(),
            actual: dump.ue_version.clone(),
        });
    }
    if dump.exe_timestamp != CLIENT_EXE_TIMESTAMP {
        mismatches.push(OffsetMismatch {
            symbol: "META::exe_timestamp".to_string(),
            expected: CLIENT_EXE_TIMESTAMP.to_string(),
            actual: dump.exe_timestamp.clone(),
        });
    }
    if dump.exe_size != CLIENT_EXE_SIZE {
        mismatches.push(OffsetMismatch {
            symbol: "META::exe_size".to_string(),
            expected: CLIENT_EXE_SIZE.to_string(),
            actual: dump.exe_size.clone(),
        });
    }

    for spec in ALL_CLASS_LAYOUTS {
        let Some(actual) = by_name.get(spec.name) else {
            mismatches.push(OffsetMismatch {
                symbol: format!("{} {}", spec.kind, spec.name),
                expected: format!("size=0x{:X} align={}", spec.size, spec.align),
                actual: "MISSING".to_string(),
            });
            continue;
        };
        let mut ok = true;
        if actual.kind != spec.kind {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::kind", spec.name),
                expected: spec.kind.to_string(),
                actual: actual.kind.clone(),
            });
        }
        if actual.parent() != spec.super_name {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::super", spec.name),
                expected: format!("{:?}", spec.super_name),
                actual: format!("{:?}", actual.parent()),
            });
        }
        if actual.size != spec.size {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::size", spec.name),
                expected: format!("0x{:X} ({})", spec.size, spec.size),
                actual: format!("0x{:X} ({})", actual.size, actual.size),
            });
        }
        if actual.align != spec.align {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::align", spec.name),
                expected: spec.align.to_string(),
                actual: actual.align.to_string(),
            });
        }
        if ok {
            classes_passed += 1;
        }
    }

    for spec in ALL_REFLECTED_FIELDS {
        let found = find_field_in_hierarchy(&by_name, spec.class_name, spec.field_name);
        let Some(actual) = found else {
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{}", spec.class_name, spec.field_name),
                expected: format!("+0x{:04X} sz={} {}", spec.offset, spec.size, spec.prop_type),
                actual: "MISSING".to_string(),
            });
            continue;
        };

        let mut ok = true;
        if actual.off != spec.offset {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (offset)", spec.class_name, spec.field_name),
                expected: format!("+0x{:04X}", spec.offset),
                actual: format!("+0x{:04X}", actual.off),
            });
        }
        if actual.size != spec.size {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (size)", spec.class_name, spec.field_name),
                expected: format!("{}B", spec.size),
                actual: format!("{}B", actual.size),
            });
        }
        if actual.prop_type != spec.prop_type {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (type)", spec.class_name, spec.field_name),
                expected: spec.prop_type.to_string(),
                actual: actual.prop_type.clone(),
            });
        }
        if let Some(expected_sub) = spec.sub_type {
            if actual.sub != expected_sub {
                ok = false;
                mismatches.push(OffsetMismatch {
                    symbol: format!("{}::{} (sub_type)", spec.class_name, spec.field_name),
                    expected: expected_sub.to_string(),
                    actual: actual.sub.clone(),
                });
            }
        }
        let expected_bit = spec.bool_storage.expected_sdk_bit();
        if actual.bit != expected_bit {
            ok = false;
            mismatches.push(OffsetMismatch {
                symbol: format!("{}::{} (bitmask)", spec.class_name, spec.field_name),
                expected: format!("{expected_bit} (0x{:02X})", expected_bit.max(0)),
                actual: format!("{} (0x{:02X})", actual.bit, actual.bit.max(0)),
            });
        }
        if ok {
            fields_passed += 1;
        }
    }

    Ok(SdkVerificationReport {
        sdk_path: sdk_label.to_string(),
        target: dump.target,
        ue_version: dump.ue_version,
        exe_timestamp: dump.exe_timestamp,
        exe_size: dump.exe_size,
        classes_checked: ALL_CLASS_LAYOUTS.len(),
        classes_passed,
        fields_checked: ALL_REFLECTED_FIELDS.len(),
        fields_passed,
        non_reflected_documented: ALL_NON_REFLECTED_FIELDS.len(),
        mismatches,
    })
}

fn find_field_in_hierarchy<'a>(
    by_name: &HashMap<&'a str, &'a SdkTypeEntry>,
    start_class: &str,
    field_name: &str,
) -> Option<&'a SdkFieldEntry> {
    let mut current = Some(start_class);
    let mut hops = 0usize;
    while let Some(name) = current {
        if hops > 32 {
            break;
        }
        hops += 1;
        let ty = by_name.get(name)?;
        if let Some(field) = ty.fields.iter().find(|f| f.name == field_name) {
            return Some(field);
        }
        current = ty.parent();
    }
    None
}

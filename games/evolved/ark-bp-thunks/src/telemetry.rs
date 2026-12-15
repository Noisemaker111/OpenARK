//! Structured missing-thunk telemetry compatible with `ark-native-diag`'s `boot_diag` schema
//! (`ark-server-diag/v1`), plus static census coverage calculation.

use ark_native_diag::boot_diag::{
    DiagEvent, DiagPayload, Severity, UnhandledEvent, UnhandledKind, encode_jsonl,
};
use ark_native_diag::thunk_census::CensusReport;
use std::collections::{BTreeMap, BTreeSet};

/// Aggregated telemetry record for one unimplemented native thunk encountered at runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingThunkRecord {
    pub symbol: String,
    pub class_hint: Option<String>,
    pub func_name: String,
    pub count: u64,
    pub sample_callers: Vec<String>,
    pub sample_packages: Vec<String>,
}

#[derive(Default)]
struct MissingAccum {
    class_hint: Option<String>,
    func_name: String,
    count: u64,
    callers: BTreeSet<String>,
    packages: BTreeSet<String>,
}

/// Tracks unimplemented native thunks during Blueprint execution and exports `boot_diag`-compatible
/// `UnhandledEvent` (`kind = "thunk"`) telemetry.
#[derive(Default)]
pub struct MissingThunkTracker {
    entries: BTreeMap<String, MissingAccum>,
    total_calls: u64,
}

impl MissingThunkTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total_calls(&self) -> u64 {
        self.total_calls
    }

    pub fn unique_count(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_calls = 0;
    }

    /// Records one missing native thunk call along with optional caller script and package context.
    pub fn record(
        &mut self,
        class_hint: Option<&str>,
        func_name: &str,
        caller_script: Option<&str>,
        package: Option<&str>,
    ) {
        self.total_calls += 1;
        let symbol = match class_hint {
            Some(cls) if !cls.is_empty() => format!("{cls}:{func_name}"),
            _ => func_name.to_string(),
        };
        let key = symbol.to_ascii_lowercase();
        let acc = self.entries.entry(key).or_insert_with(|| MissingAccum {
            class_hint: class_hint.filter(|s| !s.is_empty()).map(str::to_string),
            func_name: func_name.to_string(),
            count: 0,
            callers: BTreeSet::new(),
            packages: BTreeSet::new(),
        });
        acc.count += 1;
        if let Some(caller) = caller_script
            && !caller.is_empty()
            && acc.callers.len() < 8
        {
            acc.callers.insert(caller.to_string());
        }
        if let Some(pkg) = package
            && !pkg.is_empty()
            && acc.packages.len() < 8
        {
            acc.packages.insert(pkg.to_string());
        }
    }

    /// Merges another tracker's counts and samples into `self`.
    pub fn merge(&mut self, other: &MissingThunkTracker) {
        self.total_calls += other.total_calls;
        for (k, v) in &other.entries {
            let acc = self.entries.entry(k.clone()).or_insert_with(|| MissingAccum {
                class_hint: v.class_hint.clone(),
                func_name: v.func_name.clone(),
                count: 0,
                callers: BTreeSet::new(),
                packages: BTreeSet::new(),
            });
            acc.count += v.count;
            for c in &v.callers {
                if acc.callers.len() < 8 {
                    acc.callers.insert(c.clone());
                }
            }
            for p in &v.packages {
                if acc.packages.len() < 8 {
                    acc.packages.insert(p.clone());
                }
            }
        }
    }

    /// Returns missing thunks sorted by descending call count, then symbol name.
    pub fn ranked(&self) -> Vec<MissingThunkRecord> {
        let mut out: Vec<MissingThunkRecord> = self
            .entries
            .values()
            .map(|acc| {
                let symbol = match &acc.class_hint {
                    Some(c) => format!("{c}:{}", acc.func_name),
                    None => acc.func_name.clone(),
                };
                MissingThunkRecord {
                    symbol,
                    class_hint: acc.class_hint.clone(),
                    func_name: acc.func_name.clone(),
                    count: acc.count,
                    sample_callers: acc.callers.iter().cloned().collect(),
                    sample_packages: acc.packages.iter().cloned().collect(),
                }
            })
            .collect();
        out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.symbol.cmp(&b.symbol)));
        out
    }

    /// Converts all recorded missing thunks into canonical `ark-native-diag` `boot_diag` events
    /// (`event = "unhandled"`, `kind = "thunk"`, `schema = "ark-server-diag/v1"`).
    pub fn to_diag_events(&self, ts_ms: u64, severity: Severity) -> Vec<DiagEvent> {
        self.ranked()
            .into_iter()
            .map(|rec| {
                let context = if rec.sample_callers.is_empty() {
                    None
                } else {
                    Some(format!("missing_thunk callers={}", rec.sample_callers.join(",")))
                };
                DiagEvent {
                    ts_ms,
                    payload: DiagPayload::Unhandled(UnhandledEvent {
                        kind: UnhandledKind::Thunk,
                        symbol: rec.symbol,
                        count: rec.count,
                        package: rec.sample_packages.first().cloned(),
                        context,
                        severity,
                    }),
                }
            })
            .collect()
    }

    /// Encodes all recorded missing thunks as `ark-server-diag/v1` JSONL lines.
    pub fn to_diag_jsonl(&self, ts_ms: u64, severity: Severity) -> String {
        encode_jsonl(&self.to_diag_events(ts_ms, severity))
    }
}

/// Static call-site coverage summary comparing `ark-bpvm` builtins alone vs `ArkNativeHost`.
#[derive(Clone, Debug, Default)]
pub struct CensusCoverage {
    pub total_call_sites: u64,
    pub total_unique_thunks: usize,
    pub builtin_call_sites: u64,
    pub builtin_unique_thunks: usize,
    pub covered_call_sites: u64,
    pub covered_unique_thunks: usize,
    pub top_uncovered: Vec<(String, u64)>,
}

impl CensusCoverage {
    pub fn builtin_percent(&self) -> f64 {
        if self.total_call_sites == 0 {
            100.0
        } else {
            (self.builtin_call_sites as f64) * 100.0 / (self.total_call_sites as f64)
        }
    }

    pub fn covered_percent(&self) -> f64 {
        if self.total_call_sites == 0 {
            100.0
        } else {
            (self.covered_call_sites as f64) * 100.0 / (self.total_call_sites as f64)
        }
    }
}

/// Computes static call-site coverage of a [`CensusReport`] against `ark-bpvm` builtins and
/// `ark-bp-thunks` native handlers.
pub fn evaluate_census_coverage(report: &CensusReport, top_uncovered_limit: usize) -> CensusCoverage {
    let mut cov = CensusCoverage {
        total_call_sites: report.total_native_calls,
        total_unique_thunks: report.thunks.len(),
        ..CensusCoverage::default()
    };

    for entry in &report.thunks {
        let cls_hint = (!entry.class_name.is_empty()).then_some(entry.class_name.as_str());
        let is_builtin = ark_bpvm::natives::has_builtin(cls_hint, &entry.function_name);
        if is_builtin {
            cov.builtin_call_sites += entry.call_sites;
            cov.builtin_unique_thunks += 1;
        }
        if is_builtin || crate::has_native_thunk(cls_hint, &entry.function_name) {
            cov.covered_call_sites += entry.call_sites;
            cov.covered_unique_thunks += 1;
        } else if cov.top_uncovered.len() < top_uncovered_limit {
            cov.top_uncovered.push((entry.full_path.clone(), entry.call_sites));
        }
    }

    cov
}

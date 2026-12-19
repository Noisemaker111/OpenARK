//! Blueprint native thunk census (`thunk-census`): walks cooked `.uasset`/`.umap` packages via
//! `ark-package`, extracts every native C++ `/Script/*` function call across math, final, virtual,
//! context, and delegate opcodes, ranks them by static call-site and package count, emits JSON and
//! text reports, and generates compiling Rust thunk-registry stub scaffolding for `ark-bpvm`.

use crate::json::{JsonObj, push_escaped};
use ark_package::fields::{self, Field, PropertyExtra, VER_SCRIPT_LOADED};
use ark_package::script::{Arg, Expr};
use ark_package::{Export, Package, PackageIndex};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

const EX_LOCAL_VARIABLE: u8 = 0x00;
const EX_INSTANCE_VARIABLE: u8 = 0x01;
const EX_META_CAST: u8 = 0x13;
const EX_END_FUNCTION_PARMS: u8 = 0x16;
const EX_SELF: u8 = 0x17;
const EX_CONTEXT: u8 = 0x19;
const EX_CONTEXT_FAIL_SILENT: u8 = 0x1a;
const EX_VIRTUAL_FUNCTION: u8 = 0x1b;
const EX_FINAL_FUNCTION: u8 = 0x1c;
const EX_OBJECT_CONST: u8 = 0x20;
const EX_DYNAMIC_CAST: u8 = 0x2e;
const EX_LOCAL_OUT_VARIABLE: u8 = 0x48;
const EX_INTERFACE_CONTEXT: u8 = 0x51;
const EX_OBJ_TO_INTERFACE_CAST: u8 = 0x52;
const EX_CROSS_INTERFACE_CAST: u8 = 0x54;
const EX_CALL_MULTICAST_DELEGATE: u8 = 0x63;

/// Per-opcode call breakdown for a native `/Script/*` thunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallBreakdown {
    pub math: u64,
    pub final_call: u64,
    pub virtual_call: u64,
    pub context: u64,
    pub delegate: u64,
}

/// Ranked census entry for one native `/Script/*` function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThunkEntry {
    pub full_path: String,
    pub script_module: String,
    pub class_name: String,
    pub function_name: String,
    pub call_sites: u64,
    pub package_count: u64,
    pub breakdown: CallBreakdown,
    pub min_arity: usize,
    pub max_arity: usize,
    pub sample_packages: Vec<String>,
}

/// Virtual call whose receiver class could not be bound statically to a `/Script/*` import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedVirtual {
    pub function_name: String,
    pub call_sites: u64,
    pub package_count: u64,
    pub context_calls: u64,
}

/// Aggregate result of scanning one or more cooked `.uasset`/`.umap` files or directories.
#[derive(Clone, Debug)]
pub struct CensusReport {
    pub packages_scanned: u64,
    pub packages_parsed: u64,
    pub packages_failed: u64,
    pub scripts_decoded: u64,
    pub total_tokens: u64,
    pub total_native_calls: u64,
    pub unresolved_virtual_calls: u64,
    pub elapsed_ms: f64,
    pub thunks: Vec<ThunkEntry>,
    pub unresolved_virtuals: Vec<UnresolvedVirtual>,
    pub by_module: Vec<(String, u64)>,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NativeTarget {
    script_module: String,
    class_name: String,
    function_name: String,
}

impl NativeTarget {
    fn full_path(&self) -> String {
        if self.class_name.is_empty() {
            format!("{}:{}", self.script_module, self.function_name)
        } else {
            format!("{}.{}:{}", self.script_module, self.class_name, self.function_name)
        }
    }

    fn is_math_library(&self) -> bool {
        let lower = self.class_name.to_ascii_lowercase();
        lower.contains("mathlibrary") || lower.contains("kismetmath")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NativeClass {
    script_module: String,
    class_name: String,
}

#[derive(Default)]
struct ThunkAccum {
    script_module: String,
    class_name: String,
    function_name: String,
    call_sites: u64,
    packages: BTreeSet<String>,
    breakdown: CallBreakdown,
    min_arity: usize,
    max_arity: usize,
}

#[derive(Default)]
struct UnresolvedAccum {
    call_sites: u64,
    packages: BTreeSet<String>,
    context_calls: u64,
}

/// Mutable accumulator so callers can scan packages incrementally from files or in-memory bytes.
#[derive(Default)]
pub struct CensusBuilder {
    packages_scanned: u64,
    packages_parsed: u64,
    packages_failed: u64,
    scripts_decoded: u64,
    total_tokens: u64,
    total_native_calls: u64,
    unresolved_virtual_calls: u64,
    thunks: BTreeMap<String, ThunkAccum>,
    unresolved: BTreeMap<String, UnresolvedAccum>,
    failures: Vec<String>,
    module_filter: Option<String>,
}

impl CensusBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Restricts recorded native calls to modules starting with `prefix` (e.g. `/Script/ShooterGame`).
    pub fn with_module_filter(mut self, prefix: Option<String>) -> Self {
        self.module_filter = prefix;
        self
    }

    /// Scans a single in-memory cooked package labeled by `pkg_label`.
    pub fn scan_bytes(&mut self, pkg_label: &str, bytes: &[u8]) {
        let pkg = match Package::read(bytes) {
            Ok(p) => p,
            Err(e) => {
                self.packages_scanned += 1;
                self.packages_failed += 1;
                if self.failures.len() < 32 {
                    self.failures.push(format!("{pkg_label}: {e}"));
                }
                return;
            }
        };
        self.scan_package(pkg_label, &pkg, bytes);
    }

    /// Count a package already decoded by the loader, preserving the same census.
    pub fn scan_package(&mut self, pkg_label: &str, pkg: &Package, bytes: &[u8]) {
        self.packages_scanned += 1;
        if pkg.summary.file_version_ue4 < VER_SCRIPT_LOADED || pkg.summary.file_version_licensee_ue4 < 0 {
            self.packages_parsed += 1;
            return;
        }
        self.packages_parsed += 1;
        let index = PackageCallIndex::build(pkg, bytes);

        for (exp_idx, export) in pkg.exports.iter().enumerate() {
            let Some(layout) = pkg.layout(export) else {
                continue;
            };
            let Ok(body) = pkg.read_body_of_export(bytes, export) else {
                continue;
            };
            let Ok(field) = fields::read_field(body.native, layout) else {
                continue;
            };
            let Some(script) = field.script() else {
                continue;
            };
            if script.exprs.is_empty() {
                continue;
            }
            self.scripts_decoded += 1;
            let self_native = index.enclosing_native_class(pkg, (exp_idx + 1) as PackageIndex);
            let mut walk_ctx = WalkCtx {
                pkg,
                index: &index,
                pkg_label,
                self_native: self_native.as_ref(),
                builder: self,
            };
            for expr in &script.exprs {
                walk_ctx.visit(expr, None);
            }
        }
    }

    /// Scans a file or recursively walks a directory of `.uasset` and `.umap` packages.
    pub fn scan_path(&mut self, path: &Path) -> Result<(), String> {
        let mut files = Vec::new();
        collect_package_files(path, &mut files)?;
        for file in files {
            let label = file.to_string_lossy().into_owned();
            match std::fs::read(&file) {
                Ok(bytes) => self.scan_bytes(&label, &bytes),
                Err(e) => {
                    self.packages_scanned += 1;
                    self.packages_failed += 1;
                    if self.failures.len() < 32 {
                        self.failures.push(format!("{label}: read failed: {e}"));
                    }
                }
            }
        }
        Ok(())
    }

    /// Finalizes the ranked [`CensusReport`] with elapsed milliseconds measured from `started`.
    pub fn finish(self, started: Instant) -> CensusReport {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let mut by_module_map: BTreeMap<String, u64> = BTreeMap::new();
        let mut thunks: Vec<ThunkEntry> = self
            .thunks
            .into_iter()
            .map(|(full_path, acc)| {
                *by_module_map.entry(acc.script_module.clone()).or_default() += acc.call_sites;
                let sample_packages: Vec<String> = acc.packages.iter().take(5).cloned().collect();
                ThunkEntry {
                    full_path,
                    script_module: acc.script_module,
                    class_name: acc.class_name,
                    function_name: acc.function_name,
                    call_sites: acc.call_sites,
                    package_count: acc.packages.len() as u64,
                    breakdown: acc.breakdown,
                    min_arity: if acc.min_arity == usize::MAX { 0 } else { acc.min_arity },
                    max_arity: acc.max_arity,
                    sample_packages,
                }
            })
            .collect();

        thunks.sort_by(|a, b| {
            b.call_sites
                .cmp(&a.call_sites)
                .then_with(|| b.package_count.cmp(&a.package_count))
                .then_with(|| a.full_path.cmp(&b.full_path))
        });

        let mut unresolved_virtuals: Vec<UnresolvedVirtual> = self
            .unresolved
            .into_iter()
            .map(|(function_name, acc)| UnresolvedVirtual {
                function_name,
                call_sites: acc.call_sites,
                package_count: acc.packages.len() as u64,
                context_calls: acc.context_calls,
            })
            .collect();
        unresolved_virtuals.sort_by(|a, b| {
            b.call_sites
                .cmp(&a.call_sites)
                .then_with(|| b.package_count.cmp(&a.package_count))
                .then_with(|| a.function_name.cmp(&b.function_name))
        });

        let mut by_module: Vec<(String, u64)> = by_module_map.into_iter().collect();
        by_module.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        CensusReport {
            packages_scanned: self.packages_scanned,
            packages_parsed: self.packages_parsed,
            packages_failed: self.packages_failed,
            scripts_decoded: self.scripts_decoded,
            total_tokens: self.total_tokens,
            total_native_calls: self.total_native_calls,
            unresolved_virtual_calls: self.unresolved_virtual_calls,
            elapsed_ms,
            thunks,
            unresolved_virtuals,
            by_module,
            failures: self.failures,
        }
    }

    fn record_native(
        &mut self,
        target: NativeTarget,
        pkg_label: &str,
        arity: usize,
        delta: CallBreakdown,
    ) {
        if let Some(prefix) = &self.module_filter
            && !target.script_module.starts_with(prefix.as_str())
        {
            return;
        }
        let full_path = target.full_path();
        self.total_native_calls += 1;
        let entry = self.thunks.entry(full_path).or_insert_with(|| ThunkAccum {
            script_module: target.script_module,
            class_name: target.class_name,
            function_name: target.function_name,
            call_sites: 0,
            packages: BTreeSet::new(),
            breakdown: CallBreakdown::default(),
            min_arity: usize::MAX,
            max_arity: 0,
        });
        entry.call_sites += 1;
        entry.packages.insert(pkg_label.to_string());
        entry.breakdown.math += delta.math;
        entry.breakdown.final_call += delta.final_call;
        entry.breakdown.virtual_call += delta.virtual_call;
        entry.breakdown.context += delta.context;
        entry.breakdown.delegate += delta.delegate;
        entry.min_arity = entry.min_arity.min(arity);
        entry.max_arity = entry.max_arity.max(arity);
    }

    fn record_unresolved_virtual(&mut self, fn_name: &str, pkg_label: &str, in_context: bool) {
        self.unresolved_virtual_calls += 1;
        let entry = self.unresolved.entry(fn_name.to_string()).or_default();
        entry.call_sites += 1;
        entry.packages.insert(pkg_label.to_string());
        if in_context {
            entry.context_calls += 1;
        }
    }
}

/// Convenience helper: scans `paths` and returns the finalized [`CensusReport`].
pub fn run_census(paths: &[PathBuf], module_filter: Option<String>) -> Result<CensusReport, String> {
    let started = Instant::now();
    let mut builder = CensusBuilder::new().with_module_filter(module_filter);
    for p in paths {
        builder.scan_path(p)?;
    }
    Ok(builder.finish(started))
}

fn collect_package_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    if path.is_dir() {
        let rd = std::fs::read_dir(path).map_err(|e| format!("read_dir {}: {e}", path.display()))?;
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for entry in entries {
            if entry.is_dir() {
                collect_package_files(&entry, out)?;
            } else if is_package_file(&entry) {
                out.push(entry);
            }
        }
    } else if is_package_file(path) {
        out.push(path.to_path_buf());
    }
    Ok(())
}

fn is_package_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("uasset") || ext.eq_ignore_ascii_case("umap"))
}

/// Small extension trait for reading an export's body directly from `Package`.
trait PackageBodyExt {
    fn read_body_of_export<'a>(&self, bytes: &'a [u8], export: &Export) -> Result<ark_package::props::Body<'a>, String>;
}

impl PackageBodyExt for Package {
    fn read_body_of_export<'a>(&self, bytes: &'a [u8], export: &Export) -> Result<ark_package::props::Body<'a>, String> {
        let start = usize::try_from(export.serial_offset).map_err(|_| "negative serial_offset")?;
        let size = usize::try_from(export.serial_size).map_err(|_| "negative serial_size")?;
        let end = start.checked_add(size).ok_or("export offset overflow")?;
        let slice = bytes.get(start..end).ok_or("export range out of bounds")?;
        self.read_body(slice, export.class, export.object_flags)
    }
}

/// Precomputed per-package symbol indices for fast native `/Script/*` resolution during AST walks.
struct PackageCallIndex {
    /// Lowercased function name -> list of native `/Script/*` function imports in this package.
    native_fn_by_name: HashMap<String, Vec<NativeTarget>>,
    /// Export 1-based index of an ObjectProperty/ClassProperty/InterfaceProperty -> native class.
    prop_native_class: HashMap<PackageIndex, NativeClass>,
}

impl PackageCallIndex {
    fn build(pkg: &Package, bytes: &[u8]) -> Self {
        let mut native_fn_by_name: HashMap<String, Vec<NativeTarget>> = HashMap::new();
        for i in 0..pkg.imports.len() {
            let idx = -((i + 1) as PackageIndex);
            let imp = &pkg.imports[i];
            let cls = pkg.name(imp.class_name);
            if cls.eq_ignore_ascii_case("Function")
                && let Some(target) = resolve_native_import_target(pkg, idx)
            {
                let key = target.function_name.to_ascii_lowercase();
                let list = native_fn_by_name.entry(key).or_default();
                if !list.contains(&target) {
                    list.push(target);
                }
            }
        }

        let mut prop_native_class = HashMap::new();
        for (i, export) in pkg.exports.iter().enumerate() {
            let Some(fields::Layout::Property(extra_kind)) = pkg.layout(export) else {
                continue;
            };
            if !matches!(extra_kind, fields::Extra::Object | fields::Extra::Class) {
                continue;
            }
            let Ok(body) = pkg.read_body_of_export(bytes, export) else {
                continue;
            };
            let Ok(Field::Property { extra, .. }) = fields::read_field(body.native, fields::Layout::Property(extra_kind)) else {
                continue;
            };
            let target_idx = match extra {
                PropertyExtra::Object(o) => o,
                PropertyExtra::Class(c, meta) => {
                    if meta != 0 {
                        meta
                    } else {
                        c
                    }
                }
                _ => 0,
            };
            if let Some(nc) = resolve_native_class(pkg, target_idx) {
                prop_native_class.insert((i + 1) as PackageIndex, nc);
            }
        }

        Self { native_fn_by_name, prop_native_class }
    }

    fn enclosing_native_class(&self, pkg: &Package, export_idx: PackageIndex) -> Option<NativeClass> {
        let mut cur = export_idx;
        let mut guard = 0;
        while cur > 0 && guard < 32 {
            guard += 1;
            let exp = pkg.exports.get((cur - 1) as usize)?;
            if exp.super_index < 0
                && let Some(nc) = resolve_native_class(pkg, exp.super_index)
            {
                return Some(nc);
            }
            if exp.super_index > 0 {
                cur = exp.super_index;
                continue;
            }
            cur = exp.outer;
        }
        None
    }
}

/// Resolves an import index (`< 0`) pointing to a `/Script/*` function or delegate.
fn resolve_native_import_target(pkg: &Package, idx: PackageIndex) -> Option<NativeTarget> {
    if idx >= 0 {
        return None;
    }
    let mut chain = Vec::new();
    let mut cur = idx;
    let mut guard = 0;
    while cur < 0 && guard < 32 {
        guard += 1;
        let imp = pkg.imports.get((-i64::from(cur) - 1) as usize)?;
        chain.push(pkg.name(imp.object_name));
        cur = imp.outer;
    }
    if cur != 0 || chain.is_empty() {
        return None;
    }
    chain.reverse();
    let root = chain.first()?;
    if !root.starts_with("/Script/") {
        return None;
    }
    match chain.len() {
        1 => None,
        2 => Some(NativeTarget {
            script_module: chain[0].clone(),
            class_name: String::new(),
            function_name: chain[1].clone(),
        }),
        _ => {
            let function_name = chain.pop().unwrap_or_default();
            let script_module = chain.remove(0);
            let class_name = chain.join(".");
            Some(NativeTarget { script_module, class_name, function_name })
        }
    }
}

/// Resolves an import (`< 0`) or export (`> 0`) to a native `/Script/*` class if it is one.
fn resolve_native_class(pkg: &Package, idx: PackageIndex) -> Option<NativeClass> {
    if idx < 0 {
        let mut chain = Vec::new();
        let mut cur = idx;
        let mut guard = 0;
        while cur < 0 && guard < 32 {
            guard += 1;
            let imp = pkg.imports.get((-i64::from(cur) - 1) as usize)?;
            chain.push(pkg.name(imp.object_name));
            cur = imp.outer;
        }
        if cur != 0 || chain.len() < 2 {
            return None;
        }
        chain.reverse();
        if !chain[0].starts_with("/Script/") {
            return None;
        }
        let script_module = chain.remove(0);
        let class_name = chain.join(".");
        Some(NativeClass { script_module, class_name })
    } else if idx > 0 {
        let exp = pkg.exports.get((idx - 1) as usize)?;
        if exp.super_index < 0 {
            resolve_native_class(pkg, exp.super_index)
        } else {
            None
        }
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum ContextState<'a> {
    Known(&'a NativeClass),
    Unknown,
}

struct WalkCtx<'a> {
    pkg: &'a Package,
    index: &'a PackageCallIndex,
    pkg_label: &'a str,
    self_native: Option<&'a NativeClass>,
    builder: &'a mut CensusBuilder,
}

impl<'a> WalkCtx<'a> {
    fn visit(&mut self, expr: &Expr, ctx: Option<ContextState<'_>>) {
        self.builder.total_tokens += 1;
        match expr.token {
            EX_FINAL_FUNCTION => {
                if let [Arg::Obj(fn_idx), Arg::Exprs(params)] = expr.args.as_slice() {
                    let arity = count_call_arity(params);
                    if let Some(target) = resolve_native_import_target(self.pkg, *fn_idx) {
                        let is_math = target.is_math_library();
                        self.builder.record_native(
                            target,
                            self.pkg_label,
                            arity,
                            CallBreakdown {
                                math: u64::from(is_math),
                                final_call: u64::from(!is_math),
                                virtual_call: 0,
                                context: u64::from(ctx.is_some()),
                                delegate: 0,
                            },
                        );
                    }
                    for p in params {
                        self.visit(p, None);
                    }
                    return;
                }
            }
            EX_VIRTUAL_FUNCTION => {
                if let [Arg::Name(name_ref), Arg::Exprs(params)] = expr.args.as_slice() {
                    let fn_name = self.pkg.name(*name_ref);
                    let arity = count_call_arity(params);
                    if let Some(target) = self.resolve_virtual(&fn_name, ctx) {
                        let is_math = target.is_math_library();
                        self.builder.record_native(
                            target,
                            self.pkg_label,
                            arity,
                            CallBreakdown {
                                math: u64::from(is_math),
                                final_call: 0,
                                virtual_call: 1,
                                context: u64::from(ctx.is_some()),
                                delegate: 0,
                            },
                        );
                    } else {
                        self.builder.record_unresolved_virtual(&fn_name, self.pkg_label, ctx.is_some());
                    }
                    for p in params {
                        self.visit(p, None);
                    }
                    return;
                }
            }
            EX_CONTEXT | EX_CONTEXT_FAIL_SILENT => {
                if let [Arg::Expr(obj_expr), _, _, _, Arg::Expr(call_expr)] = expr.args.as_slice() {
                    self.visit(obj_expr, None);
                    let inferred = self.infer_receiver_class(obj_expr);
                    let next_ctx = match &inferred {
                        Some(nc) => ContextState::Known(nc),
                        None => ContextState::Unknown,
                    };
                    self.visit(call_expr, Some(next_ctx));
                    return;
                }
            }
            EX_INTERFACE_CONTEXT => {
                if let [Arg::Expr(inner)] = expr.args.as_slice() {
                    self.visit(inner, Some(ContextState::Unknown));
                    return;
                }
            }
            EX_CALL_MULTICAST_DELEGATE => {
                if let [Arg::Obj(delegate_idx), Arg::Exprs(params)] = expr.args.as_slice() {
                    let arity = count_call_arity(params);
                    if let Some(target) = resolve_native_import_target(self.pkg, *delegate_idx) {
                        self.builder.record_native(
                            target,
                            self.pkg_label,
                            arity,
                            CallBreakdown {
                                math: 0,
                                final_call: 0,
                                virtual_call: 0,
                                context: u64::from(ctx.is_some()),
                                delegate: 1,
                            },
                        );
                    }
                    for p in params {
                        self.visit(p, None);
                    }
                    return;
                }
            }
            _ => {}
        }

        for arg in &expr.args {
            match arg {
                Arg::Expr(sub) => self.visit(sub, None),
                Arg::Exprs(list) => {
                    for sub in list {
                        self.visit(sub, None);
                    }
                }
                _ => {}
            }
        }
    }

    fn infer_receiver_class(&self, obj_expr: &Expr) -> Option<NativeClass> {
        match obj_expr.token {
            EX_SELF => self.self_native.cloned(),
            EX_OBJECT_CONST => {
                if let [Arg::Obj(idx)] = obj_expr.args.as_slice() {
                    if let Some(nc) = resolve_native_class(self.pkg, *idx) {
                        return Some(nc);
                    }
                    if *idx < 0
                        && let Some(imp) = self.pkg.imports.get((-i64::from(*idx) - 1) as usize)
                    {
                        let pkg_name = self.pkg.name(imp.class_package);
                        let cls_name = self.pkg.name(imp.class_name);
                        if pkg_name.starts_with("/Script/") {
                            return Some(NativeClass { script_module: pkg_name, class_name: cls_name });
                        }
                    }
                }
                None
            }
            EX_DYNAMIC_CAST | EX_META_CAST | EX_OBJ_TO_INTERFACE_CAST | EX_CROSS_INTERFACE_CAST => {
                if let [Arg::Obj(cls_idx), _] = obj_expr.args.as_slice() {
                    resolve_native_class(self.pkg, *cls_idx)
                } else {
                    None
                }
            }
            EX_LOCAL_VARIABLE | EX_INSTANCE_VARIABLE | EX_LOCAL_OUT_VARIABLE => {
                if let [Arg::Obj(prop_idx)] = obj_expr.args.as_slice() {
                    if let Some(nc) = self.index.prop_native_class.get(prop_idx) {
                        return Some(nc.clone());
                    }
                    if *prop_idx < 0
                        && let Some(imp) = self.pkg.imports.get((-i64::from(*prop_idx) - 1) as usize)
                    {
                        return resolve_native_class(self.pkg, imp.outer);
                    }
                }
                None
            }
            EX_CONTEXT | EX_CONTEXT_FAIL_SILENT => {
                if let [_, _, Arg::Obj(rval_prop), _, _] = obj_expr.args.as_slice()
                    && let Some(nc) = self.index.prop_native_class.get(rval_prop)
                {
                    return Some(nc.clone());
                }
                None
            }
            _ => None,
        }
    }

    fn resolve_virtual(&self, fn_name: &str, ctx: Option<ContextState<'_>>) -> Option<NativeTarget> {
        let key = fn_name.to_ascii_lowercase();
        let candidates = self.index.native_fn_by_name.get(&key);

        if let Some(ContextState::Known(nc)) = ctx {
            if let Some(list) = candidates
                && let Some(exact) = list.iter().find(|t| t.class_name.eq_ignore_ascii_case(&nc.class_name))
            {
                return Some(exact.clone());
            }
            return Some(NativeTarget {
                script_module: nc.script_module.clone(),
                class_name: nc.class_name.clone(),
                function_name: fn_name.to_string(),
            });
        }

        if let Some(list) = candidates {
            if list.len() == 1 {
                return Some(list[0].clone());
            }
            if let Some(sn) = self.self_native
                && let Some(exact) = list.iter().find(|t| t.class_name.eq_ignore_ascii_case(&sn.class_name))
            {
                return Some(exact.clone());
            }
        }

        None
    }
}

fn count_call_arity(params: &[Expr]) -> usize {
    params.iter().take_while(|e| e.token != EX_END_FUNCTION_PARMS).count()
}

impl CensusReport {
    /// Emits a structured JSON report.
    pub fn to_json(&self) -> String {
        let mut modules_json = String::from("[");
        for (i, (module, calls)) in self.by_module.iter().enumerate() {
            if i > 0 {
                modules_json.push(',');
            }
            let mut m = JsonObj::new();
            m.str("module", module).u64("call_sites", *calls);
            modules_json.push_str(&m.finish());
        }
        modules_json.push(']');

        let mut thunks_json = String::from("[");
        for (i, t) in self.thunks.iter().enumerate() {
            if i > 0 {
                thunks_json.push(',');
            }
            let mut bd = JsonObj::new();
            bd.u64("math", t.breakdown.math)
                .u64("final", t.breakdown.final_call)
                .u64("virtual", t.breakdown.virtual_call)
                .u64("context", t.breakdown.context)
                .u64("delegate", t.breakdown.delegate);
            let mut samples = String::from("[");
            for (j, p) in t.sample_packages.iter().enumerate() {
                if j > 0 {
                    samples.push(',');
                }
                push_escaped(&mut samples, p);
            }
            samples.push(']');
            let mut obj = JsonObj::new();
            obj.u64("rank", (i + 1) as u64)
                .str("full_path", &t.full_path)
                .str("script_module", &t.script_module)
                .str("class_name", &t.class_name)
                .str("function_name", &t.function_name)
                .u64("call_sites", t.call_sites)
                .u64("package_count", t.package_count)
                .u64("min_arity", t.min_arity as u64)
                .u64("max_arity", t.max_arity as u64)
                .raw("breakdown", &bd.finish())
                .raw("sample_packages", &samples);
            thunks_json.push_str(&obj.finish());
        }
        thunks_json.push(']');

        let mut unresolved_json = String::from("[");
        for (i, u) in self.unresolved_virtuals.iter().enumerate() {
            if i > 0 {
                unresolved_json.push(',');
            }
            let mut obj = JsonObj::new();
            obj.str("function_name", &u.function_name)
                .u64("call_sites", u.call_sites)
                .u64("package_count", u.package_count)
                .u64("context_calls", u.context_calls);
            unresolved_json.push_str(&obj.finish());
        }
        unresolved_json.push(']');

        let mut root = JsonObj::new();
        root.str("schema", "ark-thunk-census/v1")
            .u64("packages_scanned", self.packages_scanned)
            .u64("packages_parsed", self.packages_parsed)
            .u64("packages_failed", self.packages_failed)
            .u64("scripts_decoded", self.scripts_decoded)
            .u64("total_tokens", self.total_tokens)
            .u64("total_native_calls", self.total_native_calls)
            .u64("unique_native_functions", self.thunks.len() as u64)
            .u64("unresolved_virtual_calls", self.unresolved_virtual_calls)
            .f64("elapsed_ms", (self.elapsed_ms * 1000.0).round() / 1000.0)
            .raw("by_module", &modules_json)
            .raw("thunks", &thunks_json)
            .raw("unresolved_virtuals", &unresolved_json);
        root.finish()
    }

    /// Emits a human-readable ranked census table.
    pub fn to_text(&self, top_n: usize) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "thunk-census: {} packages ({} parsed, {} failed), {} scripts, {} tokens, {} native /Script/* calls ({} unique), {} unresolved virtuals in {:.2} ms",
            self.packages_scanned,
            self.packages_parsed,
            self.packages_failed,
            self.scripts_decoded,
            self.total_tokens,
            self.total_native_calls,
            self.thunks.len(),
            self.unresolved_virtual_calls,
            self.elapsed_ms,
        );
        if !self.by_module.is_empty() {
            let mods: Vec<String> = self.by_module.iter().map(|(m, c)| format!("{m}={c}")).collect();
            let _ = writeln!(out, "modules: {}", mods.join(", "));
        }
        if !self.thunks.is_empty() {
            let _ = writeln!(
                out,
                "{:>4}  {:>7}  {:>5}  {:>19}  {:>5}  NATIVE FUNCTION",
                "RANK", "CALLS", "PKGS", "M/F/V/C/D", "ARITY"
            );
            for (idx, t) in self.thunks.iter().take(top_n).enumerate() {
                let bd = format!(
                    "{}/{}/{}/{}/{}",
                    t.breakdown.math,
                    t.breakdown.final_call,
                    t.breakdown.virtual_call,
                    t.breakdown.context,
                    t.breakdown.delegate
                );
                let arity = if t.min_arity == t.max_arity {
                    format!("{}", t.min_arity)
                } else {
                    format!("{}..{}", t.min_arity, t.max_arity)
                };
                let _ = writeln!(
                    out,
                    "{:>4}  {:>7}  {:>5}  {:>19}  {:>5}  {}",
                    idx + 1,
                    t.call_sites,
                    t.package_count,
                    bd,
                    arity,
                    t.full_path
                );
            }
        }
        if !self.unresolved_virtuals.is_empty() {
            let _ = writeln!(out, "unresolved virtuals (top {}):", self.unresolved_virtuals.len().min(10));
            for u in self.unresolved_virtuals.iter().take(10) {
                let _ = writeln!(
                    out,
                    "  {}  calls={} pkgs={} context={}",
                    u.function_name, u.call_sites, u.package_count, u.context_calls
                );
            }
        }
        out
    }

    /// Generates self-contained, warning-free, compiling Rust thunk-registry stub scaffolding for
    /// `ark-bpvm` covering the top `top_n` native `/Script/*` functions (or all when `top_n == 0`).
    pub fn generate_rust_stubs(&self, top_n: usize) -> String {
        let limit = if top_n == 0 { self.thunks.len() } else { top_n.min(self.thunks.len()) };
        let selected = &self.thunks[..limit];

        let mut out = String::new();
        let _ = writeln!(out, "//! Auto-generated native thunk-registry stub scaffolding for `ark-bpvm`.");
        let _ = writeln!(
            out,
            "//! Generated by `arkdiag thunk-census` ({} packages, {} native calls, {} stubs).",
            self.packages_parsed,
            self.total_native_calls,
            selected.len()
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "use std::collections::BTreeMap;");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Placeholder Blueprint VM value carried across native thunk boundaries.");
        let _ = writeln!(out, "#[derive(Clone, Debug, PartialEq)]");
        let _ = writeln!(out, "pub enum ThunkValue {{");
        let _ = writeln!(out, "    Void,");
        let _ = writeln!(out, "    Bool(bool),");
        let _ = writeln!(out, "    Int(i64),");
        let _ = writeln!(out, "    Float(f64),");
        let _ = writeln!(out, "    Text(String),");
        let _ = writeln!(out, "    Object(u64),");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Error returned by an unimplemented or mismatched native thunk stub.");
        let _ = writeln!(out, "#[derive(Clone, Debug, PartialEq, Eq)]");
        let _ = writeln!(out, "pub enum ThunkError {{");
        let _ = writeln!(out, "    Unimplemented {{ path: &'static str, arity: usize }},");
        let _ = writeln!(out, "    ArityMismatch {{ path: &'static str, expected_min: usize, expected_max: usize, got: usize }},");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Implementation status of a native thunk in the `ark-bpvm` registry.");
        let _ = writeln!(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]");
        let _ = writeln!(out, "pub enum ThunkStatus {{");
        let _ = writeln!(out, "    Stub,");
        let _ = writeln!(out, "    Implemented,");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Signature of a native thunk handler registered with `ark-bpvm`.");
        let _ = writeln!(out, "pub type ThunkFn = fn(u64, &[ThunkValue]) -> Result<ThunkValue, ThunkError>;");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Static metadata for one native `/Script/*` thunk ranked by census frequency.");
        let _ = writeln!(out, "#[derive(Clone, Copy, Debug)]");
        let _ = writeln!(out, "pub struct ThunkSpec {{");
        let _ = writeln!(out, "    pub full_path: &'static str,");
        let _ = writeln!(out, "    pub script_module: &'static str,");
        let _ = writeln!(out, "    pub class_name: &'static str,");
        let _ = writeln!(out, "    pub function_name: &'static str,");
        let _ = writeln!(out, "    pub static_call_sites: u64,");
        let _ = writeln!(out, "    pub package_count: u64,");
        let _ = writeln!(out, "    pub min_arity: usize,");
        let _ = writeln!(out, "    pub max_arity: usize,");
        let _ = writeln!(out, "    pub status: ThunkStatus,");
        let _ = writeln!(out, "    pub handler: ThunkFn,");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);

        let mut used_names: BTreeSet<String> = BTreeSet::new();
        let mut fn_names: Vec<String> = Vec::with_capacity(selected.len());
        for entry in selected {
            let base = format!("thunk_{}_{}", sanitize_ident(&entry.class_name), sanitize_ident(&entry.function_name));
            let mut ident = base.clone();
            let mut suffix = 2usize;
            while !used_names.insert(ident.clone()) {
                ident = format!("{base}_{suffix}");
                suffix += 1;
            }
            fn_names.push(ident);
        }

        for (entry, ident) in selected.iter().zip(&fn_names) {
            let _ = writeln!(
                out,
                "/// Stub for `{}` (calls: {}, packages: {}, arity: {}..={}).",
                entry.full_path, entry.call_sites, entry.package_count, entry.min_arity, entry.max_arity
            );
            let _ = writeln!(out, "pub fn {ident}(_receiver: u64, args: &[ThunkValue]) -> Result<ThunkValue, ThunkError> {{");
            if entry.min_arity == 0 {
                let _ = writeln!(out, "    if args.len() > {} {{", entry.max_arity);
            } else {
                let _ = writeln!(
                    out,
                    "    if args.len() < {} || args.len() > {} {{",
                    entry.min_arity, entry.max_arity
                );
            }
            let _ = writeln!(
                out,
                "        return Err(ThunkError::ArityMismatch {{ path: {:?}, expected_min: {}, expected_max: {}, got: args.len() }});",
                entry.full_path, entry.min_arity, entry.max_arity
            );
            let _ = writeln!(out, "    }}");
            let _ = writeln!(
                out,
                "    Err(ThunkError::Unimplemented {{ path: {:?}, arity: args.len() }})",
                entry.full_path
            );
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
        }

        let _ = writeln!(out, "/// Ranked table of native `/Script/*` thunks emitted by `thunk-census`.");
        let _ = writeln!(out, "pub const NATIVE_THUNKS: &[ThunkSpec] = &[");
        for (entry, ident) in selected.iter().zip(&fn_names) {
            let _ = writeln!(out, "    ThunkSpec {{");
            let _ = writeln!(out, "        full_path: {:?},", entry.full_path);
            let _ = writeln!(out, "        script_module: {:?},", entry.script_module);
            let _ = writeln!(out, "        class_name: {:?},", entry.class_name);
            let _ = writeln!(out, "        function_name: {:?},", entry.function_name);
            let _ = writeln!(out, "        static_call_sites: {},", entry.call_sites);
            let _ = writeln!(out, "        package_count: {},", entry.package_count);
            let _ = writeln!(out, "        min_arity: {},", entry.min_arity);
            let _ = writeln!(out, "        max_arity: {},", entry.max_arity);
            let _ = writeln!(out, "        status: ThunkStatus::Stub,");
            let _ = writeln!(out, "        handler: {ident},");
            let _ = writeln!(out, "    }},");
        }
        let _ = writeln!(out, "];");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Looks up a generated thunk spec by canonical `/Script/<Mod>.<Class>:<Func>` path.");
        let _ = writeln!(out, "pub fn lookup_thunk(full_path: &str) -> Option<&'static ThunkSpec> {{");
        let _ = writeln!(out, "    NATIVE_THUNKS.iter().find(|spec| spec.full_path == full_path)");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
        let _ = writeln!(out, "/// Builds a default thunk dispatch map pre-populated with all generated stubs.");
        let _ = writeln!(out, "pub fn build_default_registry() -> BTreeMap<&'static str, ThunkFn> {{");
        let _ = writeln!(out, "    let mut map = BTreeMap::new();");
        let _ = writeln!(out, "    for spec in NATIVE_THUNKS {{");
        let _ = writeln!(out, "        map.insert(spec.full_path, spec.handler);");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "    map");
        let _ = writeln!(out, "}}");
        out
    }
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "anon".to_string()
    } else if trimmed.as_bytes()[0].is_ascii_digit() {
        format!("fn_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_ident_handles_special_chars_and_leading_digits() {
        assert_eq!(sanitize_ident("KismetMathLibrary"), "kismetmathlibrary");
        assert_eq!(sanitize_ident("K2_GetActorLocation"), "k2_getactorlocation");
        assert_eq!(sanitize_ident("2DVector::Add+Sub"), "fn_2dvector_add_sub");
        assert_eq!(sanitize_ident("___"), "anon");
    }
}

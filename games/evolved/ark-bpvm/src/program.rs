//! Compiled UE 4.5 Blueprint function representation with exact in-memory byte offsets and
//! resolved package symbol references.

use ark_package::script::{Arg, Expr, Script};
use ark_package::{Package, PackageIndex};
use std::collections::HashMap;
use ue_archive::NameRef;

/// `EPropertyFlags` bits used by UE 4.5 function parameter & local variable binding.
pub const CPF_PARM: u64 = 0x0000_0000_0000_0080;
pub const CPF_OUT_PARM: u64 = 0x0000_0000_0000_0100;
pub const CPF_RETURN_PARM: u64 = 0x0000_0000_0000_0400;
pub const CPF_REFERENCE_PARM: u64 = 0x0000_0000_0800_0000;

/// Resolved reference to a UE4 `UObject*` operand inside bytecode (`PackageIndex`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolRef {
    pub package_index: PackageIndex,
    /// Short object name (e.g. `"Add_IntInt"`, `"BaseTemperature"`, `"KismetMathLibrary"`).
    pub name: String,
    /// Owning outer's short name when present (e.g. `"KismetMathLibrary"` for `Add_IntInt`).
    pub owner: Option<String>,
    /// Class name of the referenced symbol (e.g. `"Class"`, `"Function"`, `"FloatProperty"`).
    pub class_name: String,
    /// Full package-qualified object path (e.g. `"/Script/Engine.Default__KismetMathLibrary"`).
    pub full_path: String,
    /// True when the symbol denotes a `UClass` (as opposed to an instance or property).
    pub is_class: bool,
}

impl SymbolRef {
    pub fn null() -> Self {
        Self::default()
    }

    pub fn named(name: impl Into<String>) -> Self {
        let name = name.into();
        Self { package_index: 0, full_path: name.clone(), name, owner: None, class_name: String::new(), is_class: false }
    }

    pub fn with_owner(name: impl Into<String>, owner: impl Into<String>) -> Self {
        let name = name.into();
        let owner = owner.into();
        let full_path = format!("{owner}.{name}");
        Self { package_index: 0, name, owner: Some(owner), class_name: String::new(), full_path, is_class: false }
    }

    pub fn class_ref(name: impl Into<String>) -> Self {
        let name = name.into();
        Self { package_index: 0, full_path: name.clone(), name, owner: None, class_name: "Class".into(), is_class: true }
    }

    pub fn is_null(&self) -> bool {
        self.name.is_empty() || self.name.eq_ignore_ascii_case("None")
    }
}

/// Resolved argument of a [`CompiledExpr`].
#[derive(Clone, Debug, PartialEq)]
pub enum CompiledArg {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    Sym(SymbolRef),
    Name(String),
    Str(String),
    Words(Vec<u32>),
    Expr(Box<CompiledExpr>),
    Exprs(Vec<CompiledExpr>),
}

/// One bytecode expression node with its exact UE 4.5 in-memory byte offset and resolved symbols.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledExpr {
    pub token: u8,
    /// Exact byte offset in UE 4.5's in-memory `UStruct::Script` buffer.
    pub mem_offset: u32,
    pub args: Vec<CompiledArg>,
}

/// One parameter or local property declared on a `UFunction`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamDesc {
    pub name: String,
    pub prop_class: String,
    pub flags: u64,
    pub array_dim: i32,
}

impl ParamDesc {
    pub fn is_parm(&self) -> bool {
        self.flags & CPF_PARM != 0
    }

    pub fn is_out(&self) -> bool {
        self.flags & CPF_OUT_PARM != 0
    }

    pub fn is_return(&self) -> bool {
        self.flags & CPF_RETURN_PARM != 0
    }

    pub fn is_ref(&self) -> bool {
        self.flags & CPF_REFERENCE_PARM != 0
    }
}

/// A compiled UE 4.5 Blueprint function ready for fast interpretation.
#[derive(Clone, Debug)]
pub struct CompiledFunction {
    pub name: String,
    pub owner_class: String,
    pub function_flags: u32,
    pub params: Vec<ParamDesc>,
    pub locals: Vec<ParamDesc>,
    pub memory_size: u32,
    pub stmts: Vec<CompiledExpr>,
    /// Maps exact UE 4.5 in-memory byte offset -> index into `stmts`.
    pub offset_to_stmt: HashMap<u32, usize>,
}

impl CompiledFunction {
    /// Compiles an `ark_package::script::Script` using `pkg` for symbol & name resolution.
    pub fn from_package_script(
        name: impl Into<String>,
        owner_class: impl Into<String>,
        function_flags: u32,
        params: Vec<ParamDesc>,
        locals: Vec<ParamDesc>,
        script: &Script,
        pkg: &Package,
    ) -> Self {
        Self::compile_with(
            name,
            owner_class,
            function_flags,
            params,
            locals,
            script,
            &|idx| resolve_package_symbol(pkg, idx),
            &|nr| pkg.name(nr),
        )
    }

    /// Compiles an `ark_package::script::Script` with custom symbol/name resolvers (great for unit tests).
    #[allow(clippy::too_many_arguments)]
    pub fn compile_with(
        name: impl Into<String>,
        owner_class: impl Into<String>,
        function_flags: u32,
        params: Vec<ParamDesc>,
        locals: Vec<ParamDesc>,
        script: &Script,
        resolve_sym: &dyn Fn(PackageIndex) -> SymbolRef,
        resolve_name: &dyn Fn(NameRef) -> String,
    ) -> Self {
        let mut mem: u32 = 0;
        let mut stmts = Vec::with_capacity(script.exprs.len());
        let mut offset_to_stmt = HashMap::with_capacity(script.exprs.len() + 1);
        for (i, expr) in script.exprs.iter().enumerate() {
            offset_to_stmt.insert(mem, i);
            let compiled = compile_expr(expr, &mut mem, resolve_sym, resolve_name);
            stmts.push(compiled);
        }
        let memory_size = u32::try_from(script.memory_size).unwrap_or(mem).max(mem);
        // Reaching memory_size ends the script cleanly.
        offset_to_stmt.entry(memory_size).or_insert(stmts.len());
        Self {
            name: name.into(),
            owner_class: owner_class.into(),
            function_flags,
            params,
            locals,
            memory_size,
            stmts,
            offset_to_stmt,
        }
    }

    /// Returns the statement index corresponding to an in-memory byte offset in `UStruct::Script`.
    pub fn stmt_at_offset(&self, offset: u32) -> Option<usize> {
        if let Some(&idx) = self.offset_to_stmt.get(&offset) {
            return Some(idx);
        }
        if offset >= self.memory_size {
            return Some(self.stmts.len());
        }
        None
    }
}

/// Computes the exact UE 4.5 in-memory byte size of an `ark_package::script::Expr` while compiling it.
fn compile_expr(
    expr: &Expr,
    mem: &mut u32,
    resolve_sym: &dyn Fn(PackageIndex) -> SymbolRef,
    resolve_name: &dyn Fn(NameRef) -> String,
) -> CompiledExpr {
    let start = *mem;
    *mem += 1; // 1-byte opcode token
    let mut args = Vec::with_capacity(expr.args.len());
    for arg in &expr.args {
        let compiled = match arg {
            Arg::U8(v) => {
                *mem += 1;
                CompiledArg::U8(*v)
            }
            Arg::U16(v) => {
                *mem += 2;
                CompiledArg::U16(*v)
            }
            Arg::U32(v) => {
                *mem += 4;
                CompiledArg::U32(*v)
            }
            Arg::U64(v) => {
                *mem += 8;
                CompiledArg::U64(*v)
            }
            Arg::Obj(idx) => {
                // Pointer in memory (8 bytes), 4-byte PackageIndex on disk.
                *mem += 8;
                CompiledArg::Sym(resolve_sym(*idx))
            }
            Arg::Name(nr) => {
                // FName in memory (12 bytes), 8 bytes on disk.
                *mem += 12;
                CompiledArg::Name(resolve_name(*nr))
            }
            Arg::CStr(bytes) => {
                *mem += bytes.len() as u32;
                let s: String = bytes.iter().take_while(|&&c| c != 0).map(|&c| char::from(c)).collect();
                CompiledArg::Str(s)
            }
            Arg::WStr(units) => {
                *mem += (2 * units.len()) as u32;
                let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                CompiledArg::Str(String::from_utf16_lossy(&units[..end]))
            }
            Arg::Words(words) => {
                *mem += (4 * words.len()) as u32;
                CompiledArg::Words(words.clone())
            }
            Arg::Expr(sub) => CompiledArg::Expr(Box::new(compile_expr(sub, mem, resolve_sym, resolve_name))),
            Arg::Exprs(list) => {
                let items = list.iter().map(|e| compile_expr(e, mem, resolve_sym, resolve_name)).collect();
                CompiledArg::Exprs(items)
            }
        };
        args.push(compiled);
    }
    CompiledExpr { token: expr.token, mem_offset: start, args }
}

/// Resolves a `PackageIndex` from a cooked `ark_package::Package` into a [`SymbolRef`].
pub fn resolve_package_symbol(pkg: &Package, idx: PackageIndex) -> SymbolRef {
    if idx == 0 {
        return SymbolRef::null();
    }
    let full_path = build_full_path(pkg, idx);
    if idx < 0 {
        let Some(imp) = pkg.imports.get((-idx - 1) as usize) else {
            return SymbolRef::null();
        };
        let name = pkg.name(imp.object_name);
        let class_name = pkg.name(imp.class_name);
        let owner = outer_short_name(pkg, imp.outer);
        let is_class = class_name.eq_ignore_ascii_case("Class")
            || class_name.eq_ignore_ascii_case("BlueprintGeneratedClass")
            || class_name.eq_ignore_ascii_case("AnimBlueprintGeneratedClass")
            || class_name.eq_ignore_ascii_case("WidgetBlueprintGeneratedClass");
        SymbolRef { package_index: idx, name, owner, class_name, full_path, is_class }
    } else {
        let Some(exp) = pkg.exports.get((idx - 1) as usize) else {
            return SymbolRef::null();
        };
        let name = pkg.name(exp.object_name);
        let class_name = pkg.class_of(exp);
        let owner = outer_short_name(pkg, exp.outer);
        let is_class = exp.class == 0
            || class_name.eq_ignore_ascii_case("Class")
            || class_name.eq_ignore_ascii_case("BlueprintGeneratedClass")
            || class_name.eq_ignore_ascii_case("AnimBlueprintGeneratedClass")
            || class_name.eq_ignore_ascii_case("WidgetBlueprintGeneratedClass");
        SymbolRef { package_index: idx, name, owner, class_name, full_path, is_class }
    }
}

fn outer_short_name(pkg: &Package, outer: PackageIndex) -> Option<String> {
    if outer < 0 {
        pkg.imports.get((-outer - 1) as usize).map(|x| pkg.name(x.object_name))
    } else if outer > 0 {
        pkg.exports.get((outer - 1) as usize).map(|x| pkg.name(x.object_name))
    } else {
        None
    }
}

fn build_full_path(pkg: &Package, mut idx: PackageIndex) -> String {
    let mut parts = Vec::new();
    let mut depth = 0;
    while idx != 0 && depth < 32 {
        depth += 1;
        if idx < 0 {
            let Some(imp) = pkg.imports.get((-idx - 1) as usize) else { break };
            parts.push(pkg.name(imp.object_name));
            idx = imp.outer;
        } else {
            let Some(exp) = pkg.exports.get((idx - 1) as usize) else { break };
            parts.push(pkg.name(exp.object_name));
            idx = exp.outer;
        }
    }
    parts.reverse();
    parts.join(".")
}

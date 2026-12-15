//! Loads real cooked `.uasset` / `.umap` packages decoded by `ark-package` directly into
//! [`MemoryHost`] (Blueprint classes, CDO defaults, structs, functions, parameters, locals,
//! and compiled Kismet bytecode).

use crate::host::{ClassDef, MemoryHost, StructFieldDef};
use crate::program::{CPF_PARM, CompiledFunction, ParamDesc, resolve_package_symbol};
use crate::value::Value;
use ark_package::fields::{Field, Layout};
use ark_package::props::RF_CLASS_DEFAULT_OBJECT;
use ark_package::{Package, PackageIndex};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

/// Summary of Blueprint artifacts extracted from one cooked package.
#[derive(Clone, Debug, Default)]
pub struct LoadedPackage {
    pub classes: Vec<String>,
    pub functions: Vec<(String, String)>,
    pub structs: Vec<String>,
}

/// Loads all Blueprint classes, CDO default values, script structs, and functions from raw `.uasset`/`.umap` bytes.
pub fn load_package_bytes(bytes: &[u8], host: &mut MemoryHost) -> Result<LoadedPackage, String> {
    let pkg = Package::read(bytes)?;
    load_package(&pkg, bytes, host)
}

/// Loads all Blueprint classes, CDO default values, script structs, and functions from a parsed [`Package`].
pub fn load_package(pkg: &Package, bytes: &[u8], host: &mut MemoryHost) -> Result<LoadedPackage, String> {
    // First pass: decode all field exports (Properties, Functions, ScriptStructs, Classes) by 1-based export index.
    let mut fields: HashMap<PackageIndex, (String, String, Field)> = HashMap::new();
    for (i, e) in pkg.exports.iter().enumerate() {
        let Some(layout) = pkg.layout(e) else { continue };
        let Ok((body, _)) = pkg.check_body(bytes, e) else { continue };
        let Ok((field, _)) = pkg.check_field(body.native, layout) else { continue };
        let idx = (i as i32) + 1;
        fields.insert(idx, (pkg.name(e.object_name), pkg.class_of(e), field));
    }

    let mut summary = LoadedPackage::default();

    // Register all ScriptStructs / UserDefinedStructs so `EX_StructConst` knows their field order.
    for (i, e) in pkg.exports.iter().enumerate() {
        let idx = (i as i32) + 1;
        let Some((name, _, Field::ScriptStruct { st, .. })) = fields.get(&idx) else { continue };
        let defs = collect_struct_fields(st.children, &fields);
        host.register_struct(name.clone(), defs);
        summary.structs.push(name.clone());
        let _ = e;
    }

    // Collect CDO tagged properties keyed by export index.
    let mut cdo_defaults: HashMap<PackageIndex, BTreeMap<String, Value>> = HashMap::new();
    for (i, e) in pkg.exports.iter().enumerate() {
        if e.object_flags & RF_CLASS_DEFAULT_OBJECT == 0 {
            continue;
        }
        let Ok((body, _)) = pkg.check_body(bytes, e) else { continue };
        let mut map = BTreeMap::new();
        if let Some(props) = &body.props {
            for p in &props.props {
                map.insert(pkg.name(p.name), Value::from_package_prop(pkg, p.tag, &p.value));
            }
        }
        cdo_defaults.insert((i as i32) + 1, map);
    }

    // Compile all Blueprint functions and attach them to their owning class.
    let mut funcs_by_owner: HashMap<PackageIndex, HashMap<String, Rc<CompiledFunction>>> = HashMap::new();
    for (i, e) in pkg.exports.iter().enumerate() {
        let idx = (i as i32) + 1;
        let Some((fn_name, _, Field::Function { st, flags, .. })) = fields.get(&idx) else { continue };
        let owner_name = resolve_package_symbol(pkg, e.outer).name;
        let (params, locals) = collect_function_props(st.children, &fields);
        let compiled = CompiledFunction::from_package_script(fn_name.clone(), owner_name.clone(), *flags, params, locals, &st.script, pkg);
        summary.functions.push((owner_name, fn_name.clone()));
        funcs_by_owner.entry(e.outer).or_default().insert(fn_name.to_ascii_lowercase(), Rc::new(compiled));
    }

    // Register Blueprint classes with their inheritance, interfaces, CDO defaults, and functions.
    for (i, e) in pkg.exports.iter().enumerate() {
        let idx = (i as i32) + 1;
        if pkg.layout(e) != Some(Layout::Class) {
            continue;
        }
        let Some((cls_name, _, Field::Class(cls))) = fields.get(&idx) else { continue };
        let super_class = if cls.st.super_struct != 0 {
            let s = resolve_package_symbol(pkg, cls.st.super_struct).name;
            (!s.is_empty()).then_some(s)
        } else {
            None
        };
        let interfaces = cls
            .interfaces
            .iter()
            .map(|iface| resolve_package_symbol(pkg, iface.class).name)
            .filter(|n| !n.is_empty())
            .collect();
        let defaults = cdo_defaults.remove(&cls.default_object).unwrap_or_default();
        let mut functions = funcs_by_owner.remove(&idx).unwrap_or_default();
        // Also ensure func_map aliases point to the compiled function.
        for (alias_ref, fn_idx) in &cls.func_map {
            let alias = pkg.name(*alias_ref).to_ascii_lowercase();
            if !functions.contains_key(&alias)
                && let Some((fn_name, _, _)) = fields.get(fn_idx)
                && let Some(existing) = functions.get(&fn_name.to_ascii_lowercase()).cloned()
            {
                functions.insert(alias, existing);
            }
        }
        host.register_class(ClassDef { name: cls_name.clone(), super_class, interfaces, defaults, functions });
        summary.classes.push(cls_name.clone());
    }

    // Any standalone functions whose owner wasn't a Class export in this package still get registered.
    for (owner_idx, fn_map) in funcs_by_owner {
        let owner_name = resolve_package_symbol(pkg, owner_idx).name;
        if owner_name.is_empty() {
            continue;
        }
        for (_, f) in fn_map {
            host.add_blueprint_function(&owner_name, (*f).clone());
        }
    }

    Ok(summary)
}

fn collect_struct_fields(mut cur: PackageIndex, fields: &HashMap<PackageIndex, (String, String, Field)>) -> Vec<StructFieldDef> {
    let mut out = Vec::new();
    let mut guard = 0;
    while cur > 0 && guard < 1024 {
        guard += 1;
        let Some((name, prop_class, Field::Property { next, .. })) = fields.get(&cur) else { break };
        out.push(StructFieldDef { name: name.clone(), is_array: prop_class.eq_ignore_ascii_case("ArrayProperty") });
        cur = *next;
    }
    out
}

fn collect_function_props(
    mut cur: PackageIndex,
    fields: &HashMap<PackageIndex, (String, String, Field)>,
) -> (Vec<ParamDesc>, Vec<ParamDesc>) {
    let mut params = Vec::new();
    let mut locals = Vec::new();
    let mut guard = 0;
    while cur > 0 && guard < 1024 {
        guard += 1;
        let Some((name, prop_class, Field::Property { next, array_dim, flags, .. })) = fields.get(&cur) else { break };
        let desc = ParamDesc { name: name.clone(), prop_class: prop_class.clone(), flags: *flags, array_dim: *array_dim };
        if desc.flags & CPF_PARM != 0 {
            params.push(desc);
        } else {
            locals.push(desc);
        }
        cur = *next;
    }
    (params, locals)
}

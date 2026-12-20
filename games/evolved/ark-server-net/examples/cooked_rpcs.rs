//! Inspect cooked function flags and parameter order independently of the
//! recorded class indices. Never infer a signature from an RPC name.
use ark_package::Package;
use ark_server_net::dino_rpc_ranges::DINO_RPC_FIELDS;
use ark_server_net::inherited_rpc::BLUEPRINT_RPC_FIELDS;
use ark_server_net::replayout::{PropType, RepLayout, RpcFunctionDef};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

fn package_file(roots: &[PathBuf], package: &str) -> Result<Option<PathBuf>, String> {
    let rel = package.strip_prefix("/Game/").ok_or("invalid package")?;
    if rel.split('/').any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) {
        return Err(format!("invalid package path {package}"));
    }
    for root in roots {
        let mut files = vec![root.join(rel).with_extension("uasset")];
        if rel.starts_with("Maps/") {
            files.push(root.join(rel).with_extension("umap"));
        }
        if let Some((folder, suffix)) = rel.strip_prefix("Mods/").and_then(|s| s.split_once('/'))
            && root.join("Mods").is_dir()
        {
            for entry in fs::read_dir(root.join("Mods")).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let file = entry.path().join(suffix).with_extension("uasset");
                if !file.is_file() {
                    continue;
                }
                let info = fs::read(entry.path().join("mod.info")).map_err(|e| e.to_string())?;
                if ue_archive::Reader::new(&info).string()?.to_string_lossy() == folder {
                    files.push(file);
                }
            }
        }
        let mut matches = files.into_iter().filter(|p| p.is_file());
        if let Some(file) = matches.next() {
            if matches.next().is_some() {
                return Err(format!("ambiguous cooked package {package}"));
            }
            return Ok(Some(file));
        }
    }
    Ok(None)
}

fn resolve_param(roots: &[PathBuf], pkg: &Package, ty: &mut PropType) -> Result<(), String> {
    if let PropType::DynamicArray(inner) = ty {
        return resolve_param(roots, pkg, inner);
    }
    let PropType::Struct { name, fields } = ty else { return Ok(()) };
    if !fields.is_empty() {
        return Err(format!("unverified inline struct {name}"));
    }
    let mut imports = pkg.imports.iter().filter(|i| {
        pkg.name(i.class_name) == "UserDefinedStruct" && pkg.name(i.object_name) == *name
    });
    let Some(import) = imports.next() else { return Ok(()) };
    if imports.next().is_some() || import.outer >= 0 {
        return Err(format!("ambiguous struct import {name}"));
    }
    let outer = pkg.imports.get(import.outer.unsigned_abs() as usize - 1).ok_or("invalid outer")?;
    if pkg.name(outer.class_name) != "Package" || outer.outer != 0 {
        return Err(format!("invalid package for {name}"));
    }
    if let Some(file) = package_file(roots, &pkg.name(outer.object_name))? {
        let bytes = fs::read(file).map_err(|e| e.to_string())?;
        *ty = ark_server_net::replayout::cooked_scalar_struct(&Package::read(&bytes)?, &bytes, name)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_import_never_becomes_a_zero_bit_array_element() {
        let incomplete = PropType::Struct { name: "Unknown".into(), fields: vec![] };
        assert!(param_type(&PropType::DynamicArray(Box::new(incomplete))).is_err());
        assert!(package_file(&[], "/Game/Mods/../Outside").is_err());
    }
}

fn read_class(roots: &[PathBuf], file: &Path, name: &str) -> Result<Vec<RpcFunctionDef>, String> {
    let bytes = fs::read(file).map_err(|e| e.to_string())?;
    let pkg = Package::read(&bytes)?;
    let mut matching = pkg
        .exports
        .iter()
        .enumerate()
        .filter(|(_, e)| pkg.name(e.object_name) == name &&
            matches!(pkg.class_of(e).as_str(), "BlueprintGeneratedClass" | "LevelScriptBlueprintGeneratedClass"));
    let (i, _) = matching.next().ok_or("class absent")?;
    if matching.next().is_some() {
        return Err("ambiguous class".into());
    }
    let (_, mut cache) = RepLayout::from_package_class(&pkg, &bytes, (i + 1) as i32)?;
    for f in &mut cache.functions {
        for (param, ty) in &mut f.params {
            if matches!(ty, PropType::Str) && !pkg.exports.iter().any(|e| {
                e.outer > 0 && pkg.class_of(e) == "StrProperty" && pkg.name(e.object_name) == *param &&
                pkg.exports.get((e.outer - 1) as usize).is_some_and(|outer| {
                    outer.outer == (i + 1) as i32 && pkg.name(outer.object_name) == f.name
                })
            }) {
                return Err(format!("unverified string {}.{param}", f.name));
            }
            resolve_param(roots, &pkg, ty)?;
        }
    }
    Ok(cache.functions)
}

fn param_type(ty: &PropType) -> Result<String, String> {
    match ty {
        PropType::Bool | PropType::Float | PropType::Vector | PropType::Name | PropType::Object | PropType::Int32 | PropType::Str => {
            Ok(format!("PropType::{ty:?}"))
        }
        PropType::DynamicArray(inner) => Ok(format!("PropType::DynamicArray(Box::new({}))", param_type(inner)?)),
        PropType::Struct { name, fields } if !fields.is_empty() => {
            let members = fields.iter().map(|(key, value)| Ok(format!("({key:?}.into(), {})", param_type(value)?)))
                .collect::<Result<Vec<_>, String>>()?.join(", ");
            Ok(format!("PropType::Struct {{ name: {name:?}.into(), fields: vec![{members}] }}"))
        }
        _ => Err(format!("unverified parameter {ty:?}")),
    }
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|s| s == "--inspect").is_some() {
        let file = args.next().ok_or("expected package file")?;
        let class = args.next().ok_or("expected generated class name")?;
        if args.next().is_some() {
            return Err("expected --inspect <package> <class>".into());
        }
        for f in read_class(&[], Path::new(&file), &class)? {
            println!("{}\t{:#010x}\t{:?}", f.name, f.flags, f.params);
        }
        return Ok(());
    }
    let write = args.next_if(|s| s == "--write").is_some();
    let roots: Vec<_> = args.map(PathBuf::from).collect();
    if roots.is_empty() || roots.iter().any(|p| !p.is_dir()) {
        return Err("expected [--write] <Content directory> [supplement ...]".into());
    }
    let mut expected: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for &(_, _, owner, name) in DINO_RPC_FIELDS.iter().chain(BLUEPRINT_RPC_FIELDS) {
        expected.entry(owner).or_default().insert(name);
    }
    let dest = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cooked_rpc_signatures.rs");
    let old = fs::read_to_string(&dest).unwrap_or_default().replace("\r\n", "\n");
    let mut source = String::from(
        "// Generated by the cooked_rpcs example. No function bodies.\nuse crate::replayout::{PropType, RpcFunctionDef};\n\npub fn definition(owner: &str, name: &str) -> Option<RpcFunctionDef> {\n    let (flags, params) = match (owner, name) {\n",
    );
    let mut missing = 0;
    let mut count = 0;
    for (owner, names) in expected {
        let (package, class) = owner.rsplit_once('.').ok_or("missing class")?;
        let Some(file) = package_file(&roots, package)? else {
            if old.contains(owner) {
                return Err(format!("refusing to lose {owner}"));
            }
            eprintln!("Missing {owner} ({} methods)", names.len());
            missing += names.len();
            continue;
        };
        let functions = read_class(&roots, &file, class)?;
        for name in names {
            let mut matched = functions.iter().filter(|f| f.name == name);
            let f = matched
                .next()
                .ok_or_else(|| format!("{owner}.{name} absent from cooked class"))?;
            if matched.next().is_some() {
                return Err(format!("duplicate {owner}.{name}"));
            }
            let params = f
                .params
                .iter()
                .map(|(key, ty)| Ok(format!("({key:?}.into(), {})", param_type(ty)?)))
                .collect::<Result<Vec<_>, String>>();
            let params = match params {
                Ok(values) => values.join(", "),
                Err(reason) => {
                    if old.contains(&format!("({owner:?}, {name:?})")) {
                        return Err(format!("refusing to lose {owner}.{name}"));
                    }
                    eprintln!("Skipping {owner}.{name}: {reason}");
                    missing += 1;
                    continue;
                }
            };
            source.push_str(&format!(
                "        ({owner:?}, {name:?}) => ({:#010x}, vec![{params}]),\n",
                f.flags
            ));
            count += 1;
        }
    }
    source.push_str(
        "        _ => return None,\n    };\n    Some(RpcFunctionDef { name: name.into(), flags, params })\n}\n",
    );
    if count == 0 {
        return Err("no cooked methods resolved".into());
    }
    if source != old {
        if !write {
            return Err("cooked RPC declarations changed".into());
        }
        fs::write(dest, source).map_err(|e| e.to_string())?;
    }
    eprintln!("{count} signatures verified, {missing} unverified");
    if missing > 0 {
        std::process::exit(2);
    }
    Ok(())
}

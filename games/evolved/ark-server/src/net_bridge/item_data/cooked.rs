//! Cooked FCustomItemData uses package-local names and object indices, unlike a save.
use super::{CustomItemData, CustomItemFields, Guid, NetName, NetworkGuid, NetworkRuntime};
use crate::item_cdo::{class_stem, package_disk_candidates, parent_stem_and_vpath};
use ark_package::Package;
use ark_package::props::{Props, RF_CLASS_DEFAULT_OBJECT, Value};
use ue_archive::NameRef;

impl NetworkRuntime {
    pub(super) fn cooked_item_fields(&mut self, class: &str) -> CustomItemFields {
        let Some((explicit, leaf)) = super::super::parse_blueprint_ref(class) else {
            return Default::default();
        };
        let Some(path) = explicit.or_else(|| self.class_vpaths.get(&class_stem(leaf)).map(String::as_str)) else {
            return Default::default();
        };
        inherited(self, path.to_owned(), Self::read_item_definition)
    }

    fn read_item_definition(&mut self, path: &str) -> Option<Definition> {
        let rel = path.strip_prefix("/Game/")?;
        if rel.contains(['\\', ':']) || rel.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return None;
        }
        let roots = &self.item_cdos;
        let bytes = package_disk_candidates(&roots.content_roots, &roots.mod_roots, path)
            .into_iter()
            .find_map(|file| std::fs::read(file).ok())?;
        let pkg = Package::read(&bytes).ok()?;
        let name = format!("Default__{}_C", rel.rsplit('/').next()?);
        let cdo = pkg.exports.iter().find(|e| {
            e.object_flags & RF_CLASS_DEFAULT_OBJECT != 0 && pkg.name(e.object_name).eq_ignore_ascii_case(&name)
        })?;
        let data = pkg.export_data(&bytes, cdo).ok()?;
        let props = pkg.read_body(data, cdo.class, cdo.object_flags).ok()?.props?;
        let Some(p) = crate::item_cdo::find_prop(&pkg, &props, "CustomItemDatas") else {
            let (_, parent) = parent_stem_and_vpath(&pkg);
            return Some(Definition::Parent(parent?.trim_end_matches(".uasset").to_owned()));
        };
        let records = decode(&pkg, &p.value, |idx| {
            if idx == 0 {
                return Some(NetworkGuid::INVALID);
            }
            let object = pkg.path_of(idx, path);
            if !object.starts_with('/') || !object.contains('.') {
                return None;
            }
            let object = self.rewrite_numeric_mod_path(&object);
            Some(self.udp.net.guid_cache.register_static_path(&object, Guid::ZERO))
        });
        if records.is_none() {
            eprintln!("invalid cooked CustomItemDatas in {path}");
        }
        Some(Definition::Set(records?))
    }
}

pub(super) enum Definition {
    Parent(String),
    Set(Vec<CustomItemData>),
}

// Cache shared ancestors and misses too. A broken chain cannot supply defaults.
pub(super) fn inherited(
    runtime: &mut NetworkRuntime,
    mut path: String,
    mut read: impl FnMut(&mut NetworkRuntime, &str) -> Option<Definition>,
) -> CustomItemFields {
    let mut visited = Vec::new();
    let result = loop {
        if let Some(fields) = runtime.saved_item_fields.defaults.get(&path) {
            break fields.clone();
        }
        if visited.contains(&path) || visited.len() == 16 {
            break CustomItemFields::default();
        }
        let definition = read(runtime, &path);
        visited.push(path);
        match definition {
            Some(Definition::Set(records)) => {
                break CustomItemFields {
                    records,
                    ..Default::default()
                };
            }
            Some(Definition::Parent(parent)) => path = parent,
            None => break CustomItemFields::default(),
        }
    };
    for path in visited {
        runtime.saved_item_fields.defaults.insert(path, result.clone());
    }
    result
}

fn array<T>(v: &Value, read: impl FnMut(&Value) -> Option<T>) -> Option<Vec<T>> {
    let Value::Array(values) = v else { return None };
    values.iter().map(read).collect()
}

fn decode(
    pkg: &Package,
    value: &Value,
    mut reference: impl FnMut(i32) -> Option<NetworkGuid>,
) -> Option<Vec<CustomItemData>> {
    let name = |n: NameRef| {
        Some(NetName::Dynamic {
            name: pkg.names.get(n.index as usize)?.to_string_lossy(),
            number: n.instance,
        })
    };
    let mut object = |v: &Value| match v {
        Value::Object(idx) => reference(*idx),
        _ => None,
    };
    array(value, |item| {
        let Value::Struct(Props { props, .. }) = item else {
            return None;
        };
        let mut record = CustomItemData::default();
        for p in props {
            match (pkg.name(p.name).to_ascii_lowercase().as_str(), &p.value) {
                ("customdataname", Value::Name(n)) => {
                    if !pkg.is_none(*n) {
                        record.name = Some(name(*n)?);
                    }
                }
                ("customdatastrings", v) => {
                    record.strings = array(v, |s| match s {
                        Value::Str(s) => Some(s.to_string_lossy()),
                        _ => None,
                    })?
                }
                ("customdatafloats", v) => {
                    record.floats = array(v, |f| match f {
                        Value::F32(bits) => Some(f32::from_bits(*bits)),
                        _ => None,
                    })?
                }
                ("customdataobjects", v) => record.objects = array(v, &mut object)?,
                ("customdataclasses", v) => record.classes = array(v, &mut object)?,
                ("customdatanames", v) => {
                    record.names = array(v, |n| match n {
                        Value::Name(n) => name(*n),
                        _ => None,
                    })?
                }
                ("customdatadoubles", Value::Struct(wrapper)) => {
                    if let Some(doubles) = crate::item_cdo::find_prop(pkg, wrapper, "Doubles") {
                        record.doubles = array(&doubles.value, |d| match d {
                            Value::F64(bits) => Some(f64::from_bits(*bits)),
                            _ => None,
                        })?;
                    }
                }
                // CustomDataBytes is absent from ASE's network operator.
                ("customdatabytes", _) => {}
                _ => return None,
            }
        }
        Some(record)
    })
}

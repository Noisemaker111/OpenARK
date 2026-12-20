//! Use the recording's own inherited field numbers and maximum index. A
//! shorter fallback table can turn a valid request into another valid RPC.
//! Overlay only the weapon family for which we verify the argument layouts.
use crate::gen_layouts::{find_gen_class, prop_type_from_gen};
use crate::replayout::{ClassNetCache, RpcFunctionDef};
use ark_contracts::net_layout::{ClassCache, Dump, Layout};
use std::collections::{HashMap, HashSet};

const BASE: &str = "/Script/ShooterGame.ShooterWeapon";

fn definition(owner: &str, name: &str, layout: &Layout) -> Option<RpcFunctionDef> {
    let class = find_gen_class(owner)?;
    if class.class_path != owner {
        return None;
    }
    let rpc = class.rpcs.iter().find(|r| r.name == name)?;
    if layout.parents.len() != rpc.params.len() || layout.cmds.len() != rpc.params.len() {
        return None;
    }
    let mut params = Vec::new();
    for (i, ((p, cmd), known)) in layout.parents.iter().zip(&layout.cmds).zip(rpc.params).enumerate() {
        if p.array_index != 0
            || p.cmd_start as usize != i
            || p.cmd_end as usize != i + 1
            || cmd.parent as usize != i
            || cmd.property_class != known.prop_class
            || cmd.detail != known.detail
            || !known.sub_fields.is_empty()
        {
            return None;
        }
        match (cmd.property_class.as_str(), cmd.detail.as_str()) {
            ("BoolProperty" | "IntProperty" | "UInt32Property" | "FloatProperty" | "ObjectProperty", "-")
            | ("StructProperty", "Vector" | "Vector_NetQuantizeNormal") => (),
            _ => return None,
        }
        params.push((p.property.clone(), prop_type_from_gen(&cmd.property_class, &cmd.detail)));
    }
    Some(RpcFunctionDef {
        name: name.to_string(),
        flags: rpc.flags,
        params,
    })
}

pub(super) fn caches(dump: &Dump) -> Result<HashMap<String, ClassNetCache>, String> {
    let mut classes = HashMap::new();
    let mut layouts = HashMap::new();
    for c in &dump.classes {
        if classes.insert(c.class.as_str(), c).is_some() {
            return Err("duplicate recorded class".into());
        }
    }
    for l in dump.layouts.iter().filter(|l| l.function) {
        if layouts.insert(l.owner.as_str(), l).is_some() {
            return Err("duplicate recorded function".into());
        }
    }
    let mut output = HashMap::new();
    for leaf in &dump.classes {
        let mut chain: Vec<&ClassCache> = Vec::new();
        let mut class = leaf;
        loop {
            if chain.iter().any(|a| a.class == class.class) {
                return Err("recorded class cycle".into());
            }
            chain.push(class);
            let Some(parent) = classes.get(class.super_class.as_str()) else {
                break;
            };
            class = parent;
        }
        if !chain.iter().any(|c| c.class == BASE) {
            continue;
        }
        let short = leaf.class.rsplit('.').next().unwrap();
        if dump
            .classes
            .iter()
            .filter(|c| c.class.rsplit('.').next() == Some(short))
            .count()
            != 1
        {
            return Err(format!("ambiguous recorded class {short}"));
        }
        let mut entries = Vec::new();
        let mut names = HashSet::new();
        let mut next = 0i32;
        for c in chain.into_iter().rev() {
            if c.fields_base != next || c.field_count < 0 || c.field_count as usize != c.fields.len() {
                return Err(format!("incomplete recorded parent of {}", c.class));
            }
            for f in &c.fields {
                if f.index != next {
                    return Err(format!("non-contiguous recorded fields in {}", c.class));
                }
                next += 1;
                if !f.rpc {
                    continue;
                }
                if !names.insert(&f.name) {
                    return Err(format!("duplicate recorded RPC {}", f.name));
                }
                if let Some(l) = layouts.get(format!("{}.{}", c.class, f.name).as_str())
                    && let Some(def) = definition(&c.class, &f.name, l)
                {
                    entries.push((f.index as u32, def));
                }
            }
        }
        output.insert(
            short.to_owned(),
            ClassNetCache::with_stock_indices(short, leaf.fields_base as u32, next as u32, entries),
        );
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::net_layout::parse;

    fn example() -> Dump {
        parse(&format!(
            "N\t{BASE}\t0\t2\t-\nF\t0\tR\tServerStartReload\nF\t1\tR\tServerStartFire\n\
             N\t/Game/Test.Test_C\t2\t1\t{BASE}\nF\t2\tP\tExtra\n\
             L\t{BASE}.ServerStartFire\tfunction\t0\t0\nL\t{BASE}.ServerStartReload\tfunction\t0\t0\n"
        ))
        .unwrap()
    }

    #[test]
    fn use_recorded_inherited_indices_and_leaf_maximum() {
        let mut d = example();
        let cache = caches(&d).unwrap().remove("Test_C").unwrap();
        assert_eq!(cache.max_field_index(), 3);
        assert_eq!(cache.index_of("ServerStartFire"), Some(1));
        assert_eq!(cache.index_of("ServerStartReload"), Some(0));
        d.classes[0].fields.swap(0, 1);
        assert!(caches(&d).is_err());
    }

    #[test]
    fn reject_unsupported_parameters_and_broken_or_ambiguous_chains() {
        let mut d = example();
        d.layouts[0].parents.push(Default::default());
        assert!(caches(&d).unwrap()["Test_C"].get_by_index(1).is_none());
        d.classes[1].fields_base = 3;
        assert!(caches(&d).is_err());
        let mut d = example();
        d.classes[0].super_class = d.classes[1].class.clone();
        assert!(caches(&d).is_err());
        let mut d = example();
        let mut other = d.classes[1].clone();
        other.class = "/Game/Other.Test_C".into();
        d.classes.push(other);
        assert!(caches(&d).is_err());
    }
}

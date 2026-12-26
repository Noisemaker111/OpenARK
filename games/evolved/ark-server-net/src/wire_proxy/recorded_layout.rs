//! What the real server's own net driver had for every class it replicated in the recorded session: which number each property and
//! call goes by, and what each holds. The built-in tables know the classes the game's own code declares; a Blueprint or a mod adds
//! to those, and then every number after the first added one is another.
use super::{DecoderState, ResolvedClass, component_class_for_instance, gen_net_cache_for, resolve_class, short_class_name};
use crate::gen_layouts::prop_type_from_gen;
use crate::replayout::{ClassNetCache, LifetimeCondition, PropType, RepLayout, RpcFunctionDef};
use ark_contracts::net_layout::{ClassCache, Cmd, Dump, Layout};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const LIST: u8 = 0;
const END: u8 = 1;

/// The type of the value that starts at `at`, and where the next one starts.
fn value(cmds: &[Cmd], at: usize) -> Option<(PropType, usize)> {
    let cmd = cmds.get(at)?;
    if cmd.kind != LIST {
        return Some((prop_type_from_gen(&cmd.property_class, &cmd.detail), at + 1));
    }
    let end = cmd.end_cmd as usize;
    if end <= at + 1 || cmds.get(end - 1)?.kind != END { return None }
    let inner = values(cmds, at + 1, end - 1)?;
    Some((PropType::DynamicArray(Box::new(one(inner)?)), end))
}

fn values(cmds: &[Cmd], mut at: usize, end: usize) -> Option<Vec<PropType>> {
    let mut all = Vec::new();
    while at < end {
        let (ty, next) = value(cmds, at)?;
        all.push(ty);
        at = next;
    }
    (at == end).then_some(all)
}

/// Several values side by side are a struct's members. The recording does not say what they are called.
fn one(mut of: Vec<PropType>) -> Option<PropType> {
    match of.len() {
        0 => None,
        1 => of.pop(),
        _ => Some(PropType::Struct { name: "members".into(), fields: of.into_iter().enumerate().map(|(k, ty)| (k.to_string(), ty)).collect() }),
    }
}

fn properties(name: &str, layout: &Layout, known: Option<&RepLayout>) -> Option<RepLayout> {
    let mut b = RepLayout::builder(name);
    for p in &layout.parents {
        let (mut at, end) = (p.cmd_start as usize, p.cmd_end as usize);
        let whole = value(&layout.cmds, at)?.1 == end;
        let mut member = 0;
        while at < end {
            let (ty, next) = value(&layout.cmds, at)?;
            let handle = layout.cmds[at].relative_handle;
            // The built-in tables have names for a struct's members.
            let called = known.and_then(|k| k.properties.iter().find(|q| q.handle == handle)).filter(|q| q.name.starts_with(p.property.as_str()));
            let own = if whole { p.property.clone() } else { format!("{}_{member}", p.property) };
            b.add_with_handle(handle, called.map_or(own, |q| q.name.clone()), p.array_index.cast_unsigned(), ty, LifetimeCondition::from_ue4(p.condition as _), None);
            at = next;
            member += 1;
        }
    }
    Some(b.build())
}

fn call(name: &str, layout: &Layout) -> Option<RpcFunctionDef> {
    let params = layout.parents.iter().map(|p| Some((p.property.clone(), one(values(&layout.cmds, p.cmd_start as usize, p.cmd_end as usize)?)?))).collect::<Option<_>>()?;
    Some(RpcFunctionDef { name: name.into(), flags: 0, params })
}

/// Every value a call carries, in order.
fn flat(def: &RpcFunctionDef) -> Vec<&PropType> {
    fn add<'a>(ty: &'a PropType, all: &mut Vec<&'a PropType>) {
        match ty {
            PropType::Struct { fields, .. } => fields.iter().for_each(|(_, ty)| add(ty, all)),
            _ => all.push(ty),
        }
    }
    let mut all = Vec::new();
    def.params.iter().for_each(|(_, ty)| add(ty, &mut all));
    all
}

fn calls(name: &str, chain: &[&ClassCache], functions: &HashMap<&str, &Layout>, known: &[Option<&ClassNetCache>]) -> Option<ClassNetCache> {
    let (mut entries, mut next) = (Vec::new(), 0);
    for c in chain.iter().rev() {
        if c.fields_base != next || c.field_count as usize != c.fields.len() { return None }
        for f in &c.fields {
            if f.index != next { return None }
            next += 1;
            if !f.rpc { continue }
            let known = known.iter().flatten().find_map(|k| k.functions.iter().find(|d| d.name == f.name).cloned());
            let recorded = functions.get(format!("{}.{}", c.class, f.name).as_str()).and_then(|l| call(&f.name, l));
            // The built-in tables have names for a struct's members, but the recording has the last word on what they are.
            let def = match (known, recorded) {
                (Some(k), Some(r)) if flat(&k) != flat(&r) => Some(RpcFunctionDef { flags: k.flags, ..r }),
                (known, recorded) => known.or(recorded),
            };
            if let Some(def) = def {
                entries.push((f.index.cast_unsigned(), def));
            }
        }
    }
    Some(ClassNetCache::with_stock_indices(name, chain[0].fields_base.cast_unsigned(), next.cast_unsigned(), entries))
}

pub(super) fn seed(state: &mut DecoderState, dump: &Dump) {
    let classes: HashMap<&str, &ClassCache> = dump.classes.iter().map(|c| (c.class.as_str(), c)).collect();
    let layouts: HashMap<&str, &Layout> = dump.layouts.iter().filter(|l| !l.function).map(|l| (l.owner.as_str(), l)).collect();
    let functions: HashMap<&str, &Layout> = dump.layouts.iter().filter(|l| l.function).map(|l| (l.owner.as_str(), l)).collect();
    // The decoder calls a class by the last word of its path; where two share it, neither can be told.
    let mut paths: HashMap<String, HashSet<&str>> = HashMap::new();
    for path in classes.keys().chain(layouts.keys()) { paths.entry(short_class_name(path)).or_default().insert(path); }
    let mut found: HashMap<&str, ResolvedClass> = HashMap::new();
    for (name, of) in &paths {
        let [path] = of.iter().copied().collect::<Vec<_>>()[..] else { continue };
        let known = resolve_class(&mut state.class_cache, name);
        let generated = gen_net_cache_for(name);
        let mut chain = Vec::new();
        let mut at = classes.get(path);
        while let Some(c) = at.filter(|c| !chain.iter().any(|d: &&ClassCache| d.class == c.class)) {
            chain.push(*c);
            at = classes.get(c.super_class.as_str());
        }
        let layout = layouts.get(path).and_then(|l| properties(name, l, known.0.as_ref())).or_else(|| known.0.clone());
        let calls = (!chain.is_empty()).then(|| calls(name, &chain, &functions, &[known.1.as_ref(), generated.as_ref()])).flatten().or_else(|| known.1.clone());
        found.insert(path, Arc::new((layout, calls)));
    }
    // A component goes by its own name on the wire, and the recording says what class each was.
    let mut parts: HashMap<&str, HashSet<&str>> = HashMap::new();
    for g in &dump.guids {
        // What the map itself holds goes by its path in every session, and its class is never said.
        if g.path.contains(".PersistentLevel.") { state.placed.insert(g.path.to_ascii_lowercase(), short_class_name(&g.class)); }
        if let Some((_, last)) = g.path.rsplit_once('.') { parts.entry(last).or_default().insert(&g.class); }
    }
    for (part, of) in parts {
        let [class] = of.into_iter().collect::<Vec<_>>()[..] else { continue };
        if component_class_for_instance(part).is_none() && !paths.contains_key(part) && let Some(it) = found.get(class) {
            state.class_cache.insert(part.into(), it.clone());
        }
    }
    for (path, it) in found { state.class_cache.insert(short_class_name(path), it); }
}

//! Snapshot the producer's saved overrides before join. No recorded reply
//! enters the server. The comparator independently checks both wire paths.
use ark_package::item_cdo::{
    class_stem,
    timing::{Timing, TimingCache},
};
use ark_server::{
    BootedServer,
    gameplay_world::RestoredPlayerState,
    net_bridge::{NetworkRuntime, combine_item_id, split_item_id},
};
use ark_world::{ObjectId, World};
use std::collections::{BTreeMap, HashMap};
use ue_archive::tagged::Tag;

fn virtual_path(net: &NetworkRuntime, class: &str) -> Option<String> {
    let path = net.class_vpaths.get(&class_stem(class))?;
    if let Some((id, rest)) = path.strip_prefix("/Game/Mods/").and_then(|s| s.split_once('/'))
        && let Some(folder) = net.mod_folder_by_id.get(id)
    {
        return Some(format!("/Game/Mods/{folder}/{rest}.{class}"));
    }
    Some(format!("{path}.{class}"))
}

fn package(net: &NetworkRuntime, path: &str) -> Option<Vec<u8>> {
    let rel = path.strip_prefix("/Game/")?;
    let files = if rel.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("Mods/")) {
        let tail = &rel[5..];
        let (folder, rest) = tail.split_once('/')?;
        let mut ids = net
            .mod_folder_by_id
            .iter()
            .filter(|(_, f)| f.eq_ignore_ascii_case(folder));
        let (id, _) = ids.next()?;
        if ids.next().is_some() {
            return None;
        }
        net.item_cdos
            .mod_roots
            .iter()
            .filter(|r| r.file_name().and_then(|s| s.to_str()) == Some(id))
            .map(|r| r.join(rest))
            .collect::<Vec<_>>()
    } else {
        net.item_cdos.content_roots.iter().map(|r| r.join(rel)).collect()
    };
    let mut candidates = files
        .into_iter()
        .map(|f| f.with_extension("uasset"))
        .filter(|p| p.is_file());
    let file = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    std::fs::read(file).ok()
}

#[derive(Default)]
struct Saved {
    timing: Timing,
    creation: Option<f64>,
    next: Option<f64>,
    last: Option<f64>,
}

fn saved(world: &World, id: ObjectId) -> Option<Saved> {
    let mut out = Saved::default();
    for p in world.objects().properties_of(id)? {
        let name = world.names().resolve(p.name).to_ascii_lowercase();
        let value = world.objects().property_bytes(p);
        let ty = world.names().resolve(p.ty);
        let duplicate = match name.as_str() {
            "creationtime" | "nextspoilingtime" | "lastspoilingtime" => {
                if !ty.eq_ignore_ascii_case("DoubleProperty") {
                    return None;
                }
                let time = f64::from_le_bytes(value.try_into().ok()?);
                if !time.is_finite() {
                    return None;
                }
                match name.as_str() {
                    "creationtime" => out.creation.replace(time),
                    "nextspoilingtime" => out.next.replace(time),
                    _ => out.last.replace(time),
                }
                .is_some()
            }
            "spoilingtime" => {
                if !ty.eq_ignore_ascii_case("FloatProperty") {
                    return None;
                }
                let time = f32::from_le_bytes(value.try_into().ok()?);
                if !time.is_finite() {
                    return None;
                }
                out.timing.spoiling.replace(time).is_some()
            }
            "busescreationtime" | "busebpgetitemnetinfo" | "biscustomrecipe" => {
                if !ty.eq_ignore_ascii_case("BoolProperty") || !value.is_empty() {
                    return None;
                }
                let Tag::Bool(b @ 0..=1) = p.tag else { return None };
                match name.as_str() {
                    "busescreationtime" => &mut out.timing.uses_creation,
                    "busebpgetitemnetinfo" => &mut out.timing.bp_get,
                    _ => &mut out.timing.custom_recipe,
                }
                .replace(b != 0)
                .is_some()
            }
            _ => continue,
        };
        if p.index != 0 || duplicate {
            return None;
        }
    }
    Some(out)
}

fn token<T: ToString>(n: Option<T>) -> String {
    n.map_or_else(|| "-".into(), |v| v.to_string())
}

fn flags(t: Timing) -> String {
    format!(
        "{},{},{},{}",
        token(t.uses_creation),
        token(t.spoiling),
        token(t.bp_get),
        token(t.custom_recipe)
    )
}

pub fn report(server: &BootedServer, player: &RestoredPlayerState) {
    let Some(net) = server.network.as_ref() else { return };
    let world = &server.world;
    let mut ids = BTreeMap::new();
    for (id, class) in player
        .items
        .iter()
        .map(|(it, ..)| (it.id, &it.class_name))
        .chain(player.equipped.iter().map(|(it, ..)| (it.id, &it.class_name)))
        .chain(player.saved_engram_items.iter().map(|it| (it.id, &it.class)))
    {
        ids.insert(id, class);
    }
    // Recipes have no item_world_ids entry. Require a unique saved ItemID
    // even when two objects with that ID would have the same short class.
    let mut objects = HashMap::new();
    for obj in world.objects().iter_ids() {
        if let Some((a, b)) = world.objects().get_item_net_id(obj, world.names()) {
            let id = combine_item_id(a, b);
            if ids.contains_key(&id) {
                objects.entry(id).and_modify(|v| *v = None).or_insert(Some(obj));
            }
        }
    }
    let mut cache = TimingCache::default();
    for (id, class) in ids {
        let (a, b) = split_item_id(id);
        let instance = objects.get(&id).copied().flatten().and_then(|obj| {
            let name = world.names().resolve(world.objects().class_of(obj)?);
            if !name.eq_ignore_ascii_case(class) {
                return None;
            }
            saved(world, obj)
        });
        let Some(s) = instance else {
            println!("item-time {a} {b}\tunknown\t{class}");
            continue;
        };
        let path = virtual_path(net, class).unwrap_or_else(|| class.to_owned());
        let chain = match cache.chain(&path, |p| package(net, p)) {
            Ok(layers) => layers
                .into_iter()
                .map(|l| format!("{}|{}", l.path, flags(l.own)))
                .collect::<Vec<_>>()
                .join("\t"),
            Err(unresolved) => format!("unknown|{unresolved}"),
        };
        println!(
            "item-time {a} {b}\t{path}\t{}\t{}\t{}\t{}\t{chain}",
            token(s.creation),
            token(s.next),
            token(s.last),
            flags(s.timing)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ue_archive::tagged::Property;

    #[test]
    fn saved_timing_distinguishes_omitted_explicit_and_malformed_overrides() {
        let mut world = World::new();
        let id = world.spawn_actor("Item_C", [0.0; 6]);
        assert_eq!(saved(&world, id).unwrap().timing, Timing::default());
        for (enabled, duration) in [(true, 5.5), (false, 0.0)] {
            let name = world.names_mut().intern("bUsesCreationTime");
            let ty = world.names_mut().intern("BoolProperty");
            assert!(world.objects_mut().set_property(
                id,
                Property {
                    name,
                    ty,
                    size: 0,
                    index: 0,
                    tag: Tag::Bool(u8::from(enabled)),
                    value: vec![]
                }
            ));
            assert!(world.set_prop_f32(id, "SpoilingTime", duration));
            let t = saved(&world, id).unwrap().timing;
            assert_eq!(t.uses_creation, Some(enabled));
            assert_eq!(t.spoiling, Some(duration));
        }
        assert!(world.set_prop_f32(id, "SpoilingTime", f32::NAN));
        assert!(saved(&world, id).is_none());
    }
}

//! Harvested foliage visibility (`InstancedFoliageActor` -> `HierarchicalInstancedStaticMeshComponent`).
//!
//! Stock UE 4.5 / ASE persists harvested rocks, trees, and bushes in `.ark` saves inside each
//! sublevel's `InstancedFoliageActor` custom `extra` bytes (`AInstancedFoliageActor::Serialize`,
//! `0x142b1bd00`):
//!   - `u32 num_entries`
//!   - for each entry: `u32 has_data`; when non-zero, `FString foliage_type_name` followed by
//!     `UHierarchicalInstancedStaticMeshComponent::Serialize(Ar)` (tagged properties including
//!     `InstancesVisibility: ArrayProperty<UInt32Property>`, where bit `i` = `1` visible / `0` harvested).
//!
//! Cooked sublevel `.umap` files map each `UFoliageType` name to its stably-named
//! `HierarchicalInstancedStaticMeshComponent_<N>` export via `AInstancedFoliageActor`'s
//! parallel `FoliageTypes` and `InstancedStaticMeshComponent` object-ref arrays (and each
//! component's `FoliageType` property). Joining the two lets the server open the stably-named
//! `InstancedFoliageActor` level actor and replicate `InstancesVisibility` on each harvested
//! component — identical to Stock C++.

use ark_package::Package;
use ark_package::level::read_package_header as read_umap_header;
use ark_package::props::{Value as PkgValue};
use ark_world::World;
use ark_world::store::ObjectId;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use ue_archive::{ArkStr, NameRef, Reader, tagged};

/// Cooked sublevel `.umap` binding for one `InstancedFoliageActor` export.
#[derive(Clone, Debug)]
pub struct UmapFoliageActorBinding {
    /// Virtual package path without `.umap`, e.g. `"/Game/Maps/TheIslandSubMaps/E4_Near_WIP"`.
    pub package_vpath: String,
    /// Map leaf name, e.g. `"E4_Near_WIP"`.
    pub sublevel_name: String,
    /// Cooked `.umap` 16-byte package GUID (used for static NetGUID registration).
    pub package_guid: [u8; 16],
    /// Level actor export name, e.g. `"InstancedFoliageActor_0"`.
    pub actor_name: String,
    /// One foliage type can back several distinct `HierarchicalInstancedStaticMeshComponent_<N>` name.
    pub type_to_component: HashMap<String, BTreeSet<String>>,
    /// World-space centroid `[x, y, z]` of foliage instances in this sublevel (when known).
    pub centroid: Option<[f32; 3]>,
}

/// One harvested component's `InstancesVisibility` bitmask decoded from a `.ark` save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedFoliageComponentVisibility {
    /// `UFoliageType` name recorded in `AInstancedFoliageActor::extra` (e.g. `"UnderWater_Rock_05_settings"`).
    pub foliage_type_name: String,
    /// Replicated `InstancesVisibility` words (`bit i = 1` visible, `0` harvested).
    pub instances_visibility: Vec<u32>,
}

/// All saved harvested foliage visibility data for one `InstancedFoliageActor` in a `.ark` save.
#[derive(Clone, Debug)]
pub struct SavedFoliageActorVisibility {
    pub object_id: ObjectId,
    /// Actor leaf name (e.g. `"InstancedFoliageActor_0"`).
    pub actor_name: String,
    /// Sublevel name extracted from the object's outer chain or `data_file_index` (e.g. `"E4_Near_WIP"`).
    pub sublevel_name: String,
    /// Harvested components with their `InstancesVisibility` bitmask arrays.
    pub components: Vec<SavedFoliageComponentVisibility>,
}

/// Resolved replication-ready foliage visibility record joining `.ark` save + cooked `.umap`.
#[derive(Clone, Debug)]
pub struct ResolvedFoliageVisibilityActor {
    /// Full static UE 4.5 object path, e.g.
    /// `"/Game/Maps/TheIslandSubMaps/E4_Near_WIP.E4_Near_WIP:PersistentLevel.InstancedFoliageActor_0"`.
    pub static_actor_path: String,
    pub package_guid: [u8; 16],
    pub sublevel_name: String,
    pub actor_name: String,
    pub centroid: Option<[f32; 3]>,
    /// `(component_export_name, instances_visibility_words)` for every component that matched.
    pub components: Vec<(String, Vec<u32>)>,
}

/// Extracts `InstancedFoliageActor` `UFoliageType -> HierarchicalInstancedStaticMeshComponent`
/// bindings from one cooked `.umap` package.
pub fn extract_umap_foliage_bindings(
    pkg: &Package,
    pkg_bytes: &[u8],
    package_vpath: &str,
    centroid: Option<[f32; 3]>,
) -> Vec<UmapFoliageActorBinding> {
    extract_bindings(pkg, package_vpath, centroid, |exp| {
        pkg.export_data(pkg_bytes, exp).ok().map(Cow::Borrowed)
    })
}

// The server cook can omit an entire sublevel. Its client cook still contains
// the stable actor/type table. Read only the package header and relevant exports,
// never the full terrain, texture or mesh payloads.
fn seekfree_bindings(path: &std::path::Path, vpath: &str) -> Option<Vec<UmapFoliageActorBinding>> {
    let mut file = std::fs::File::open(path).ok()?;
    let (pkg, end, size) = read_umap_header(&mut file)?;
    Some(extract_bindings(&pkg,vpath,None,|exp| {
        let offset = u64::try_from(exp.serial_offset).ok()?;
        let len = usize::try_from(exp.serial_size).ok()?;
        if offset < end as u64 || len > 4 * 1024 * 1024 || offset.checked_add(len as u64)? > size {
            return None;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut bytes = vec![0;len];
        file.read_exact(&mut bytes).ok()?;
        Some(Cow::Owned(bytes))
    }))
}

/// Stock's AInstancedFoliageActor constructor enables replication even when
/// the cooked level has no instanced mesh components. Read the save's level
/// catalogue and register those exports without inventing any component state.
pub(crate) fn extend_empty_level_foliage(
    content: &std::path::Path,
    map: &str,
    world: &World,
    actors: &mut Vec<ResolvedFoliageVisibilityActor>,
) {
    let seekfree = content.with_file_name("SeekFreeContent");
    let prefixes = crate::physics_bridge::map_content_prefixes(map);
    let mut roots = Vec::new();
    for root in [content, &seekfree] {
        for prefix in &prefixes {
            let Some(rel) = prefix.strip_prefix("/Game/") else { continue };
            if rel.starts_with('/') || !rel.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'/')) {
                continue;
            }
            let dir = root.join(rel);
            if dir.is_dir() {
                roots.push((dir, prefix));
            }
        }
    }
    let mut seen: HashSet<_> = actors.iter().map(|a| a.static_actor_path.to_ascii_lowercase()).collect();
    let mut levels = HashSet::new();
    for name in &world.envelope().data_files {
        let level = name.to_string_lossy();
        if !level.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || level.is_empty() || !levels.insert(level.to_ascii_lowercase())
        {
            continue;
        }
        let umap = format!("{level}.umap");
        let Some((package, prefix)) = roots.iter().find_map(|(dir, prefix)| {
            let mut file = std::fs::File::open(dir.join(&umap)).ok()?;
            let (package, _, _) = read_umap_header(&mut file)?;
            Some((package, *prefix))
        }) else { continue };
        for (index, exp) in package.exports.iter().enumerate() {
            let outer = exp.outer.checked_sub(1).and_then(|n| usize::try_from(n).ok())
                .and_then(|n| package.exports.get(n));
            if package.class_of(exp) != "InstancedFoliageActor"
                || !outer.is_some_and(|e| package.name(e.object_name) == "PersistentLevel")
            {
                continue;
            }
            let export_id = index as i32 + 1;
            // The native actor creates a scene root even when it has no foliage.
            // Any other owned export leaves component state to the saved-mask path.
            if package.exports.iter().any(|child| {
                child.outer == export_id && package.class_of(child) != "SceneComponent"
            }) {
                continue;
            }
            let actor_name = package.name(exp.object_name);
            let static_actor_path = format!("{prefix}{level}.{level}:PersistentLevel.{actor_name}");
            if seen.insert(static_actor_path.to_ascii_lowercase()) {
                actors.push(ResolvedFoliageVisibilityActor {
                    static_actor_path,
                    package_guid: package.summary.guid,
                    sublevel_name: level.clone(),
                    actor_name,
                    centroid: None,
                    components: Vec::new(),
                });
            }
        }
    }
}

pub fn fill_missing_bindings(
    content: &std::path::Path, map: &str, saved: &[SavedFoliageActorVisibility],
    bindings: &mut Vec<UmapFoliageActorBinding>,
) {
    let Some(parent) = content.parent() else { return };
    let root = parent.join("SeekFreeContent");
    if !root.is_dir() { return; }
    let mut seen: HashSet<_> = bindings.iter().map(|b| b.sublevel_name.to_ascii_lowercase()).collect();
    let prefixes = crate::physics_bridge::map_content_prefixes(map);
    for actor in saved {
        let level = &actor.sublevel_name;
        if level.is_empty() || !level.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || !seen.insert(level.to_ascii_lowercase()) { continue; }
        for prefix in &prefixes {
            let Some(rel) = prefix.strip_prefix("/Game/") else { continue };
            if !rel.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'_'|b'/')) || rel.starts_with('/') { continue; }
            let path = root.join(rel).join(format!("{level}.umap"));
            if let Some(found) = seekfree_bindings(&path,&format!("{prefix}{level}"))
                && !found.is_empty() {
                bindings.extend(found);
                break;
            }
        }
    }
}

fn extract_bindings<'a>(
    pkg: &Package, package_vpath: &str, centroid: Option<[f32;3]>,
    mut data_for: impl FnMut(&ark_package::Export) -> Option<Cow<'a,[u8]>>,
) -> Vec<UmapFoliageActorBinding> {
    let sublevel_name = package_vpath
        .rsplit('/')
        .next()
        .unwrap_or(package_vpath)
        .trim_end_matches(".umap")
        .to_string();
    let vpath_clean = package_vpath.trim_end_matches(".umap").to_string();
    let mut out = Vec::new();

    for (idx, exp) in pkg.exports.iter().enumerate() {
        if pkg.class_of(exp) != "InstancedFoliageActor" {
            continue;
        }
        let actor_export_id = (idx as i32) + 1;
        let actor_name = pkg.name(exp.object_name);
        let mut type_to_component: HashMap<String, BTreeSet<String>> = HashMap::new();

        if let Some(data) = data_for(exp)
            && let Ok(body) = pkg.read_body(&data, exp.class, exp.object_flags)
        {
            // Cooked `AInstancedFoliageActor::Serialize` (`0x142b1c977`, `!IsSaveGame()`)
            // writes `FoliageMeshes` (`TMap<UFoliageType*, TUniqueObj<FFoliageMeshInfo>>`) in
            // `body.native` as: `u32 count`, followed by `count` pairs of
            // `(i32 foliage_type_ref, i32 component_ref)` (8 bytes each).
            if body.native.len() >= 4 {
                let count = u32::from_le_bytes([
                    body.native[0],
                    body.native[1],
                    body.native[2],
                    body.native[3],
                ]) as usize;
                let expected = 4usize.saturating_add(count.saturating_mul(8));
                if count <= 4096 && body.native.len() >= expected {
                    for i in 0..count {
                        let off = 4 + i * 8;
                        let ft_ref = i32::from_le_bytes([
                            body.native[off],
                            body.native[off + 1],
                            body.native[off + 2],
                            body.native[off + 3],
                        ]);
                        let comp_ref = i32::from_le_bytes([
                            body.native[off + 4],
                            body.native[off + 5],
                            body.native[off + 6],
                            body.native[off + 7],
                        ]);
                        if let (Some(ft_name), Some(comp_name)) = (
                            resolve_pkg_obj_name(pkg, ft_ref),
                            resolve_pkg_obj_name(pkg, comp_ref),
                        ) {
                            type_to_component.entry(ft_name.to_ascii_lowercase()).or_default().insert(comp_name);
                        }
                    }
                }
            }
            if let Some(props) = &body.props {
                let foliage_types = read_obj_ref_array(pkg, props, "FoliageTypes");
                let components = read_obj_ref_array(pkg, props, "InstancedStaticMeshComponent");
                for (ft_ref, comp_ref) in foliage_types.iter().zip(components.iter()) {
                    if let (Some(ft_name), Some(comp_name)) =
                        (resolve_pkg_obj_name(pkg, *ft_ref), resolve_pkg_obj_name(pkg, *comp_ref))
                    {
                        type_to_component
                            .entry(ft_name.to_ascii_lowercase())
                            .or_default().insert(comp_name);
                    }
                }
            }
        }

        // Secondary pass: any HISM/ISM component whose outer is this InstancedFoliageActor
        // and whose tagged `FoliageType` property points at a UFoliageType.
        for comp_exp in &pkg.exports {
            if comp_exp.outer != actor_export_id {
                continue;
            }
            let cls = pkg.class_of(comp_exp);
            if cls != "HierarchicalInstancedStaticMeshComponent"
                && cls != "InstancedStaticMeshComponent"
                && cls != "FoliageInstancedStaticMeshComponent"
            {
                continue;
            }
            if let Some(data) = data_for(comp_exp)
                && let Ok(body) = pkg.read_body(&data, comp_exp.class, comp_exp.object_flags)
                && let Some(props) = &body.props
            {
                for p in &props.props {
                    if pkg.name(p.name) == "FoliageType"
                        && let PkgValue::Object(ft_ref) = p.value
                        && let Some(ft_name) = resolve_pkg_obj_name(pkg, ft_ref)
                    {
                        type_to_component
                            .entry(ft_name.to_ascii_lowercase())
                            .or_default().insert(pkg.name(comp_exp.object_name));
                    }
                }
            }
        }

        if !type_to_component.is_empty() {
            out.push(UmapFoliageActorBinding {
                package_vpath: vpath_clean.clone(),
                sublevel_name: sublevel_name.clone(),
                package_guid: pkg.summary.guid,
                actor_name,
                type_to_component,
                centroid,
            });
        }
    }
    out
}

fn read_obj_ref_array(
    pkg: &Package,
    props: &ark_package::props::Props,
    prop_name: &str,
) -> Vec<i32> {
    let Some(p) = props.props.iter().find(|p| pkg.name(p.name) == prop_name) else {
        return Vec::new();
    };
    let PkgValue::Array(items) = &p.value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| match *v {
            PkgValue::Object(obj_ref) => Some(obj_ref),
            _ => None,
        })
        .collect()
}

fn resolve_pkg_obj_name(pkg: &Package, obj_ref: i32) -> Option<String> {
    if obj_ref > 0 {
        pkg.exports
            .get((obj_ref - 1) as usize)
            .map(|e| pkg.name(e.object_name))
    } else if obj_ref < 0 {
        pkg.imports
            .get((-obj_ref - 1) as usize)
            .map(|im| pkg.name(im.object_name))
    } else {
        None
    }
}

/// Decodes every `InstancedFoliageActor`'s saved `InstancesVisibility` bitmasks from `world`.
pub fn parse_saved_foliage_visibility(world: &World) -> Vec<SavedFoliageActorVisibility> {
    let names = world.names();
    let data_files = &world.envelope().data_files;
    let mut out = Vec::new();

    for id in world.objects().iter_ids() {
        let Some(cls_nr) = world.objects().class_of(id) else {
            continue;
        };
        if !names.eq_base_ignore_ascii_case(cls_nr, "InstancedFoliageActor") {
            continue;
        }
        let Some(extra) = world.objects().extra_of(id) else {
            continue;
        };
        if extra.len() < 4 {
            continue;
        }
        let name_refs = world.objects().names_of(id).unwrap_or(&[]);
        let actor_name = name_refs
            .first()
            .map(|nr| names.resolve(*nr))
            .unwrap_or_else(|| "InstancedFoliageActor_0".to_string());
        let sublevel_name = resolve_sublevel_name(world, id, name_refs, data_files);
        let components = parse_foliage_extra_bytes(extra, names);
        if !components.is_empty() {
            out.push(SavedFoliageActorVisibility {
                object_id: id,
                actor_name,
                sublevel_name,
                components,
            });
        }
    }
    out
}

fn resolve_sublevel_name(
    world: &World,
    id: ObjectId,
    name_refs: &[NameRef],
    data_files: &[ArkStr],
) -> String {
    let names = world.names();
    // Typical outer chain in .ark saves: ["InstancedFoliageActor_0", "PersistentLevel", "E4_Near_WIP"].
    for nr in name_refs.iter().skip(1) {
        let s = names.resolve(*nr);
        if s != "PersistentLevel" && !s.is_empty() {
            return s;
        }
    }
    if let Some(dfi) = world.objects().data_file_index_of(id)
        && dfi >= 0
        && let Some(df) = data_files.get(dfi as usize)
    {
        return df.to_string_lossy();
    }
    String::new()
}

/// Parses `AInstancedFoliageActor::Serialize` save-game `extra` bytes:
///   `u32 num_entries`, then `num_entries` records of:
///   `u32 has_data`; when non-zero: `FString foliage_type_name` + tagged properties of
///   `UHierarchicalInstancedStaticMeshComponent` (terminated by `None` + optional 4-byte tail).
pub fn parse_foliage_extra_bytes(
    extra: &[u8],
    names: &ark_world::NameTable,
) -> Vec<SavedFoliageComponentVisibility> {
    let mut r = Reader::new(extra);
    // `UObject::Serialize` writes a trailing `u32` (bHasGuid = 0) right after the actor's
    // own `None` property terminator before `AInstancedFoliageActor::Serialize`'s `num_entries`.
    if r.remaining() < 8 {
        return Vec::new();
    }
    let Ok(leading_zero) = r.u32() else {
        return Vec::new();
    };
    let num_entries = if leading_zero == 0 {
        let Ok(n) = r.u32() else {
            return Vec::new();
        };
        n
    } else {
        leading_zero
    };
    let num_entries = (num_entries as usize).min(4096);
    let mut out = Vec::with_capacity(num_entries.min(64));

    let ark_names = names.entries();
    let text = |n: NameRef| {
        usize::try_from(n.index - 1)
            .ok()
            .and_then(|i| ark_names.get(i))
    };
    let is_none = |n: NameRef| names.is_none(n);

    for _ in 0..num_entries {
        if r.remaining() < 4 {
            break;
        }
        let Ok(has_data) = r.u32() else {
            break;
        };
        if has_data == 0 {
            continue;
        }
        let Ok(ft_str) = r.string() else {
            break;
        };
        let foliage_type_name = ft_str.to_string_lossy();
        let Ok((props, _)) = tagged::read(&mut r, text, is_none) else {
            break;
        };
        // `UObject::Serialize` on each subobject also writes a trailing `u32(0)` after `None`.
        if r.remaining() >= 4 {
            let _ = r.u32();
        }
        if let Some(vis_prop) = props
            .iter()
            .find(|p| names.eq_base_ignore_ascii_case(p.name, "InstancesVisibility"))
            && let Some(words) = decode_u32_array(&vis_prop.value)
        {
            out.push(SavedFoliageComponentVisibility {
                foliage_type_name,
                instances_visibility: words,
            });
        }
    }
    out
}

fn decode_u32_array(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.len() < 4 {
        return None;
    }
    let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if bytes.len() < 4 + count.saturating_mul(4) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * 4;
        out.push(u32::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
        ]));
    }
    Some(out)
}

/// Joins parsed `.ark` harvested foliage visibility with cooked `.umap` `InstancedFoliageActor`
/// bindings into ready-to-replicate actors.
pub fn resolve_foliage_visibility_actors(
    saved: &[SavedFoliageActorVisibility],
    umap_bindings: &[UmapFoliageActorBinding],
) -> Vec<ResolvedFoliageVisibilityActor> {
    let mut by_key: HashMap<(String, String), Option<&UmapFoliageActorBinding>> = HashMap::new();
    let mut by_sublevel: HashMap<String, Option<&UmapFoliageActorBinding>> = HashMap::new();
    for b in umap_bindings {
        let sub_lo = b.sublevel_name.to_ascii_lowercase();
        let act_lo = b.actor_name.to_ascii_lowercase();
        // A save may omit the actor suffix. Never pick the first actor of a
        // multi-actor level, or the last export for a duplicate exact key.
        by_key.entry((sub_lo.clone(), act_lo)).and_modify(|v| *v = None).or_insert(Some(b));
        by_sublevel.entry(sub_lo).and_modify(|v| *v = None).or_insert(Some(b));
    }

    let mut out = Vec::new();
    for s in saved {
        let sub_lo = s.sublevel_name.to_ascii_lowercase();
        let act_lo = s.actor_name.to_ascii_lowercase();
        let Some(binding) = by_key
            .get(&(sub_lo.clone(), act_lo))
            .or_else(|| by_sublevel.get(&sub_lo))
            .copied().flatten()
        else {
            continue;
        };

        let mut matched: Vec<(String, Vec<u32>)> = Vec::new();
        let mut by_type: HashMap<String, Vec<&[u32]>> = HashMap::new();
        for comp in &s.components {
            by_type.entry(comp.foliage_type_name.to_ascii_lowercase()).or_default()
                .push(&comp.instances_visibility);
        }
        for comp in &s.components {
            let key = comp.foliage_type_name.to_ascii_lowercase();
            let Some(saved) = by_type.remove(&key) else { continue };
            let Some(names) = binding.type_to_component.get(&key) else { continue };
            // Save rows identify a type, not an export. Repeated types admit
            // exactly one result only when every assignment gives the same mask.
            if saved.len() != names.len() || saved.iter().any(|mask| *mask != saved[0]) {
                eprintln!("foliage: unresolved type {key} on {} ({} saved, {} exports)",
                    binding.sublevel_name, saved.len(), names.len());
                continue;
            }
            matched.extend(names.iter().map(|name| (name.clone(), saved[0].to_vec())));
        }
        if matched.is_empty() {
            continue;
        }

        let static_actor_path = format!(
            "{}.{}:PersistentLevel.{}",
            binding.package_vpath, binding.sublevel_name, binding.actor_name
        );
        out.push(ResolvedFoliageVisibilityActor {
            static_actor_path,
            package_guid: binding.package_guid,
            sublevel_name: binding.sublevel_name.clone(),
            actor_name: binding.actor_name.clone(),
            centroid: binding.centroid,
            components: matched,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_server_net::bitstream::{Guid, Vec3};
    use ark_server_net::netguid::NetworkGuid;
    use ark_server_net::replayout::{PropValue, RepLayout};
    use ark_server_net::server::{ClientSession, DedicatedNetServer};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::Path;

    #[test]
    fn foliage_binding_never_guesses_between_actors_in_one_level() {
        let binding = |name: &str| UmapFoliageActorBinding {
            package_vpath: "/Game/Maps/North".into(), sublevel_name: "North".into(),
            package_guid: [1;16], actor_name: name.into(), centroid: None,
            type_to_component: HashMap::from([("pine".into(),BTreeSet::from(["Mesh_1".into()]))]),
        };
        let save = [SavedFoliageActorVisibility {
            object_id: ObjectId::NONE, actor_name: "Trees".into(), sublevel_name: "North".into(),
            components: vec![SavedFoliageComponentVisibility {
                foliage_type_name: "Pine".into(), instances_visibility: vec![u32::MAX],
            }],
        }];
        assert!(resolve_foliage_visibility_actors(&save,&[binding("A"),binding("B")]).is_empty());
        assert!(resolve_foliage_visibility_actors(&save,&[binding("Trees"),binding("Trees")]).is_empty());
        let matched = resolve_foliage_visibility_actors(&save,&[binding("A"),binding("Trees")]);
        assert_eq!(matched.len(),1);
        assert_eq!(matched[0].actor_name,"Trees");
        assert_eq!(matched[0].components[0].1,vec![u32::MAX]);
        let mut trees = binding("Trees");
        trees.type_to_component.get_mut("pine").unwrap().insert("Mesh_2".into());
        let mut duplicate = save;
        duplicate[0].components.push(duplicate[0].components[0].clone());
        let bindings = [trees];
        let paired = resolve_foliage_visibility_actors(&duplicate,&bindings);
        assert_eq!(paired[0].components.len(),2);
        duplicate[0].components[1].instances_visibility[0] = 0;
        assert!(resolve_foliage_visibility_actors(&duplicate,&bindings).is_empty());
    }

    #[test]
    fn stably_named_foliage_actor_and_hism_visibility_replicate_on_wire() {
        let mut srv = DedicatedNetServer::new(Default::default());
        srv.register_stock_ark_classes();
        srv.layouts.insert(
            "InstancedFoliageActor".to_string(),
            RepLayout::builder("InstancedFoliageActor").build(),
        );
        let cid = 1u32;
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 51001);
        srv.clients.insert(cid, ClientSession::new(cid, addr, 0xABCD));
        let guid = srv
            .spawn_stably_named_actor(
                "InstancedFoliageActor",
                "/Game/Maps/TheIslandSubMaps/D4_Far_WIP.D4_Far_WIP:PersistentLevel.InstancedFoliageActor_0",
                Guid([1, 2, 3, 4]),
                Vec3::ZERO,
            )
            .expect("spawn stably-named InstancedFoliageActor");
        assert!(!guid.is_dynamic(), "InstancedFoliageActor must have static (odd) NetGUID");
        let sub_guid = srv
            .attach_subobject(
                guid,
                "HierarchicalInstancedStaticMeshComponent",
                NetworkGuid::INVALID,
                "HierarchicalInstancedStaticMeshComponent_154",
                true,
            )
            .expect("attach HISM subobject");
        assert!(!sub_guid.is_dynamic(), "HISM component must have static (odd) NetGUID");
        assert!(srv.set_subobject_property(
            guid,
            sub_guid,
            "InstancesVisibility",
            PropValue::Array(vec![
                PropValue::UInt32(3221225391),
                PropValue::UInt32(4286578687),
                PropValue::UInt32(4294967294),
                PropValue::UInt32(u32::MAX),
                PropValue::UInt32(u32::MAX),
            ]),
        ));
        let exports = srv
            .replicate_actor_for_client(cid, guid, 1.0)
            .expect("replicate stably-named foliage actor");
        assert!(
            exports.contains(&guid) && exports.contains(&sub_guid),
            "wire bunch must export both InstancedFoliageActor ({guid:?}) and HISM subobject ({sub_guid:?}); got {exports:?}"
        );
        assert_eq!(
            srv.guid_cache.full_path(sub_guid).as_deref(),
            Some("/Game/Maps/TheIslandSubMaps/D4_Far_WIP.D4_Far_WIP.PersistentLevel.InstancedFoliageActor_0.HierarchicalInstancedStaticMeshComponent_154")
        );
    }

    #[test]
    #[ignore = "requires OPENARK_CONTENT_DIR and OPENARK_FIXTURE_SAVE"]
    fn compare_saved_and_cooked_foliage_bindings() {
        let root = std::path::PathBuf::from(std::env::var_os("OPENARK_CONTENT_DIR").unwrap());
        let save = std::fs::read(std::env::var_os("OPENARK_FIXTURE_SAVE").unwrap()).unwrap();
        let (world, _) = World::load_save_bytes(&save).unwrap();
        let saved = parse_saved_foliage_visibility(&world);
        let level = saved.iter().find(|s| s.sublevel_name.eq_ignore_ascii_case("E4_Near_WIP")).unwrap();
        let package = "/Game/Maps/TheIslandSubMaps/E4_Near_WIP";
        for folder in [root.clone(),root.parent().unwrap().join("SeekFreeContent")] {
            let bindings = seekfree_bindings(&folder.join("Maps/TheIslandSubMaps/E4_Near_WIP.umap"),package).unwrap();
            let resolved = resolve_foliage_visibility_actors(std::slice::from_ref(level),&bindings);
            assert_eq!(resolved.len(),1);
            let names: BTreeSet<_> = resolved[0].components.iter().map(|(n,_)| n.as_str()).collect();
            assert_eq!(names.len(),level.components.len());
            assert!(names.contains("HierarchicalInstancedStaticMeshComponent_310"));
            assert!(names.contains("HierarchicalInstancedStaticMeshComponent_311"));
        }
    }

    #[test]
    #[ignore = "requires OPENARK_CONTENT_DIR and OPENARK_FIXTURE_SAVE"]
    fn missing_sublevel_resolves_from_client_export_table() {
        let root = std::path::PathBuf::from(std::env::var_os("OPENARK_CONTENT_DIR").unwrap());
        let save = std::fs::read(std::env::var_os("OPENARK_FIXTURE_SAVE").unwrap()).unwrap();
        let (world, _) = World::load_save_bytes(&save).unwrap();
        let saved: Vec<_> = parse_saved_foliage_visibility(&world).into_iter()
            .filter(|s| s.sublevel_name.eq_ignore_ascii_case("D3_Far_WIP")).collect();
        assert!(!saved.is_empty());
        let mut bindings = Vec::new();
        fill_missing_bindings(&root, "TheIsland", &saved, &mut bindings);
        assert_eq!(bindings.len(),1);
        let matched = resolve_foliage_visibility_actors(&saved, &bindings);
        assert_eq!(matched.len(),1);
        assert!(!matched[0].components.is_empty());
        eprintln!("D3 foliage: {} matched of {} saved",matched[0].components.len(),saved[0].components.len());
        fill_missing_bindings(&root, "TheIsland", &saved, &mut bindings);
        assert_eq!(bindings.len(),1);
    }

    #[test]
    fn real_save_and_d4_far_umap_parse_harvested_foliage_visibility() {
        let save_path = Path::new("../../../ark-render/target/parity-1to1/TheIsland.ark");
        let umap_path = Path::new("../../../ark-render/target/parity-1to1/D4_Far_WIP.umap");
        if !save_path.is_file() || !umap_path.is_file() {
            return;
        }
        let raw_save = std::fs::read(save_path).expect("read TheIsland.ark");
        let (world, _) = World::load_save_bytes(&raw_save).expect("load TheIsland.ark");
        let saved = parse_saved_foliage_visibility(&world);
        assert!(
            saved.len() >= 50,
            "expected >=50 saved InstancedFoliageActor sublevels, got {}",
            saved.len()
        );

        let umap_bytes = std::fs::read(umap_path).expect("read D4_Far_WIP.umap");
        let pkg = Package::read(&umap_bytes).expect("parse D4_Far_WIP.umap");
        let bindings = extract_umap_foliage_bindings(
            &pkg,
            &umap_bytes,
            "/Game/Maps/TheIslandSubMaps/D4_Far_WIP",
            None,
        );
        assert_eq!(bindings.len(), 1);
        assert!(bindings[0].type_to_component.len() >= 15);

        let resolved = resolve_foliage_visibility_actors(&saved, &bindings);
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved[0].static_actor_path,
            "/Game/Maps/TheIslandSubMaps/D4_Far_WIP.D4_Far_WIP:PersistentLevel.InstancedFoliageActor_0"
        );
        let comp_154 = resolved[0]
            .components
            .iter()
            .find(|(n, _)| n == "HierarchicalInstancedStaticMeshComponent_154")
            .expect("HISM_154 resolved from D4_Far_WIP");
        assert_eq!(comp_154.1[0], 3221225391);
        assert_eq!(comp_154.1[1], 4286578687);
        assert_eq!(comp_154.1[2], 4294967294);
    }
}

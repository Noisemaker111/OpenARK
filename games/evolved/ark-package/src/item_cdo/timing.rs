//! Inventory evidence requires a complete, unambiguous class chain. The gameplay
//! cache can fall back to a stem or a partial chain, neither proves a negative.
use super::{Package, PkgValue, RF_CLASS_DEFAULT_OBJECT, Tag, pkg_obj_name};
use std::collections::HashMap;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Timing {
    pub uses_creation: Option<bool>,
    pub spoiling: Option<f32>,
    // The server can invoke BPGetItemNetInfo before reading either flag.
    // A custom recipe also invokes a virtual method before the client guard.
    pub bp_get: Option<bool>,
    pub custom_recipe: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct TimingLayer {
    pub path: String,
    pub own: Timing,
}

fn layer(bytes: &[u8], class: &str) -> Option<(Timing, String)> {
    let pkg = Package::read(bytes).ok()?;
    let mut classes = pkg.exports.iter().enumerate().filter(|(_, e)| {
        pkg.name(e.object_name).eq_ignore_ascii_case(class)
            && pkg_obj_name(&pkg, e.class).is_some_and(|n| n.eq_ignore_ascii_case("BlueprintGeneratedClass"))
    });
    let (index, export) = classes.next()?;
    let mut defaults = pkg
        .exports
        .iter()
        .filter(|e| e.object_flags & RF_CLASS_DEFAULT_OBJECT != 0 && e.class == index as i32 + 1);
    let cdo = defaults.next()?;
    if classes.next().is_some()
        || defaults.next().is_some()
        || !pkg
            .name(cdo.object_name)
            .eq_ignore_ascii_case(&format!("Default__{class}"))
    {
        return None;
    }
    let import = |i: i32| pkg.imports.get(usize::try_from(i.checked_neg()?.checked_sub(1)?).ok()?);
    let parent = import(export.super_index)?;
    let outer = import(parent.outer)?;
    if outer.outer != 0 || !pkg.name(outer.class_name).eq_ignore_ascii_case("Package") {
        return None;
    }
    let path = format!("{}.{}", pkg.name(outer.object_name), pkg.name(parent.object_name));
    let data = pkg.export_data(bytes, cdo).ok()?;
    let props = pkg.read_body(data, cdo.class, cdo.object_flags).ok()?.props?;
    let mut own = Timing::default();
    for p in props.props {
        let field = match pkg.name(p.name).to_ascii_lowercase().as_str() {
            "busescreationtime" => &mut own.uses_creation,
            "busebpgetitemnetinfo" => &mut own.bp_get,
            "biscustomrecipe" => &mut own.custom_recipe,
            // Delta-omitted instance timestamps are zero only at the native
            // default. A cooked timestamp requires its own provenance.
            "creationtime" | "nextspoilingtime" | "lastspoilingtime" => return None,
            "spoilingtime" => {
                let PkgValue::F32(bits) = p.value else { return None };
                let value = f32::from_bits(bits);
                if p.index != 0 || !value.is_finite() || own.spoiling.replace(value).is_some() {
                    return None;
                }
                continue;
            }
            _ => continue,
        };
        let Tag::Bool(b @ 0..=1) = p.tag else { return None };
        if p.index != 0 || field.replace(b != 0).is_some() {
            return None;
        }
    }
    Some((own, path))
}

#[derive(Default)]
pub struct TimingCache {
    layers: HashMap<String, Option<(Timing, String)>>,
}

impl TimingCache {
    /// Leaf first, including the verified native root. Keep each explicit false
    /// and zero distinguishable from an inherited value for offline rechecks.
    pub fn chain(
        &mut self,
        leaf: &str,
        mut read: impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Vec<TimingLayer>, String> {
        let mut chain = Vec::<TimingLayer>::new();
        let mut path = leaf.to_owned();
        loop {
            // StaticAllocateObject zeroes the instance (server 141fd1b20,
            // client 142359880). UPrimalItem constructors 1407a4cb0/1408acaa0
            // leave these members untouched. Never assume this for an unknown base.
            if path.eq_ignore_ascii_case("/Script/ShooterGame.PrimalItem") {
                chain.push(TimingLayer {
                    path,
                    own: Timing {
                        uses_creation: Some(false),
                        spoiling: Some(0.0),
                        bp_get: Some(false),
                        custom_recipe: Some(false),
                    },
                });
                return Ok(chain);
            }
            let Some((package, class)) = path.split_once('.') else {
                return Err(path);
            };
            if !package.starts_with("/Game/")
                || class.contains(['|', '\t', '\r', '\n'])
                || chain.len() >= 64
                || chain.iter().any(|l| l.path.eq_ignore_ascii_case(&path))
                || package[6..]
                    .split('/')
                    .any(|s| s.is_empty() || s.contains([':', '|', '\\', '\t', '\r', '\n']))
            {
                return Err(path);
            }
            let Some((own, parent)) = self
                .layers
                .entry(path.to_ascii_lowercase())
                .or_insert_with(|| layer(&read(package)?, class))
            else {
                return Err(path);
            };
            chain.push(TimingLayer { path, own: *own });
            path = parent.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_exact_mod_parent_and_native_head() {
        let leaf = "/Game/A.A_C";
        let parent = "/Game/Mods/Example/Base.Base_C";
        let mut cache = TimingCache::default();
        let child = Timing {
            uses_creation: Some(false),
            spoiling: Some(0.0),
            ..Timing::default()
        };
        cache.layers.insert(leaf.to_lowercase(), Some((child, parent.into())));
        let missing = cache.chain(leaf, |p| {
            assert_eq!(p, "/Game/Mods/Example/Base");
            None
        });
        assert_eq!(missing.unwrap_err(), parent);
        for root in [leaf, "/Script/ShooterGame.Other", "/Script/ShooterGame.PrimalItem"] {
            let base = Timing {
                uses_creation: Some(true),
                spoiling: Some(90.0),
                ..Timing::default()
            };
            cache.layers.insert(parent.to_lowercase(), Some((base, root.into())));
            let chain = cache.chain(leaf, |_| panic!("unexpected fallback"));
            if root.ends_with(".PrimalItem") {
                let layers = chain.unwrap();
                assert_eq!(layers[0].own, child);
                assert_eq!(layers[1].own, base);
                assert_eq!(layers[2].own.spoiling, Some(0.0));
            } else {
                assert_eq!(chain.unwrap_err(), root);
            }
        }
    }
}

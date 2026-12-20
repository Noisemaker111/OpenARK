//! Recorded subclasses of a registered ancestor. Property replication
//! still uses the actor's own RepLayout.
use crate::replayout::ClassNetCache;
use crate::inherited_rpc_ranges::INHERITED_RPC_RANGES;
pub use crate::inherited_rpc_ranges::BLUEPRINT_RPC_FIELDS;
use std::collections::HashMap;

/// Return the wire cache and handler owner. Match the whole package
/// so a replacement mod with a reused class name cannot take this route.
pub fn binding(path: &str) -> Option<(&'static str, &'static str)> {
    let (package, leaf) = path.rsplit_once('.')?;
    let leaf = leaf.strip_prefix("Default__").unwrap_or(leaf);
    INHERITED_RPC_RANGES.iter().find_map(|&(key, parent, _, _)| {
        let (pkg, class) = key.rsplit_once('.')?;
        let cache = if pkg.starts_with("/Script/") { class } else { key };
        (class.eq_ignore_ascii_case(leaf) && package.eq_ignore_ascii_case(pkg)).then_some((cache, parent))
    })
}

pub fn register(tables: &mut HashMap<String, ClassNetCache>) {
    for &(key, parent, base, end) in INHERITED_RPC_RANGES {
        let native = &tables[parent];
        assert!(native.max_field_index() <= base && base <= end, "invalid inherited range for {key}");
        let mut entries: Vec<_> = native.functions.iter()
            .map(|f| (native.index_of(&f.name).expect("registered ancestor RPC"), f.clone()))
            .collect();
        for &(leaf, index, owner, name) in BLUEPRINT_RPC_FIELDS {
            if leaf == key && let Some(def) = crate::cooked_rpc_signatures::definition(owner, name) {
                assert!(index >= native.max_field_index() && index < end && native.index_of(name).is_none());
                entries.push((index, def));
            }
        }
        let (cache, _) = binding(key).expect("generated class path");
        tables.insert(cache.into(), ClassNetCache::with_stock_indices(cache, base, end, entries));
    }
}

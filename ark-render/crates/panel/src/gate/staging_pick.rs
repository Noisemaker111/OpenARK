//! Which resident staging testmap a mod is verified on, started on demand when none runs.
use super::stage::resolve_stage_testmap_name;
use crate::config::Config;
use crate::testmap;

/// Finds a running resident staging testmap (preferring `stage-theisland`, then any target map's
/// `stage-<map>`, then any running `stage-*` testmap initialized from a cluster save).
pub(crate) fn find_running_staging_testmap(
    c: &Config,
    target_maps: &[String],
) -> Result<(testmap::TestMapEntry, String), String> {
    let mut candidates: Vec<&str> = Vec::new();
    if target_maps.iter().any(|m| m == "TheIsland") {
        candidates.push("TheIsland");
    }
    for m in target_maps {
        if !candidates.contains(&m.as_str()) {
            candidates.push(m.as_str());
        }
    }
    if !candidates.contains(&"TheIsland") {
        candidates.push("TheIsland");
    }

    for map in candidates {
        let tm_name = resolve_stage_testmap_name(&c.ark_dir, map, None);
        if let Some(tm) = testmap::find(&c.ark_dir, &tm_name)
            && tm.is_running()
            && tm.source_save_map.as_deref() == Some(map)
        {
            return Ok((tm, map.to_string()));
        }
    }

    let reg = testmap::load_registry(&c.ark_dir);
    for tm in reg.maps.values() {
        if tm.name.starts_with("stage-")
            && tm.is_running()
            && let Some(src_map) = tm.source_save_map.clone()
        {
            return Ok((tm.clone(), src_map));
        }
    }

    let hint_map = target_maps.first().map(String::as_str).unwrap_or("TheIsland");
    Err(format!(
        "no resident staging testmap (e.g. stage-theisland) is running. Start it with: ark staging up --map {hint_map}"
    ))
}

/// The resident staging testmap, started on demand (`ark staging up`, a copy of TheIsland's
/// save) when none runs: adding a mod on the website must never stop at "start staging first"
/// (Jon, Dec 14 2026: mod 2016338122 was refused with exactly that).
pub(crate) fn staging_testmap_or_start(
    c: &Config,
    target_maps: &[String],
) -> Result<(testmap::TestMapEntry, String), String> {
    if let Ok(found) = find_running_staging_testmap(c, target_maps) {
        return Ok(found);
    }
    let map = staging_map_to_start(target_maps);
    println!("[stage] no staging copy is running; starting stage-{} from {map}'s save", map.to_lowercase());
    testmap::cmd_staging(c, &["up", "--map", map]).map_err(|e| format!("could not start the staging copy of {map}: {e}"))?;
    find_running_staging_testmap(c, target_maps)
}

/// Which map's staging copy to start: TheIsland (the resident one every gate uses) unless the
/// targets name only other maps, then the first target.
fn staging_map_to_start(target_maps: &[String]) -> &str {
    if target_maps.is_empty() || target_maps.iter().any(|m| m == "TheIsland") {
        "TheIsland"
    } else {
        &target_maps[0]
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn staging_starts_theisland_unless_only_other_maps_are_targeted() {
        let v = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(super::staging_map_to_start(&v(&[])), "TheIsland");
        assert_eq!(super::staging_map_to_start(&v(&["Ragnarok", "TheIsland"])), "TheIsland");
        assert_eq!(super::staging_map_to_start(&v(&["Extinction", "Gen2"])), "Extinction");
    }
}

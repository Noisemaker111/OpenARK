//! Predictive lookahead prefetch planner for the HTTP origin (`GET /v1/prefetch-plan`).
//!
//! Built once at origin startup from the read-only `OriginIndex` (`O(files)` time, `~8 B/file`):
//! - **Companion groups:** files sharing one directory + exact stem (`T_Rex.uasset` + `T_Rex.ubulk`,
//!   `B2_Near.umap` + `B2_Near.ubulk`) are fetched together; `T_Rex_N` never pairs with `T_Rex`.
//! - **Spatial XYGrid tiles:** every sublevel `.umap` with an inferred world `(x, y)` is bucketed
//!   per map; a query position + velocity is extrapolated `horizon_ms` ahead and the nearest
//!   tiles (plus their companions) are ranked by distance to the predicted point.
//! - **Byte budget:** the plan never exceeds `budget_bytes`; the last item is clipped to its
//!   leading blocks (`partial: true`) so clients get sequential headers first.

use std::collections::HashMap;

use serde::Serialize;

use crate::origin::{map_group_from_path, OriginFileMeta, ORIGIN_BLOCK_SIZE};

/// Default spatial search radius around the predicted point (`1.5` ARK grid cells).
pub const DEFAULT_RADIUS_CM: i64 = 300_000;
pub const DEFAULT_HORIZON_MS: u32 = 4_000;
pub const DEFAULT_MAX_ITEMS: usize = 32;
pub const DEFAULT_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
/// Hard caps so a single plan request stays bounded in CPU and response size.
pub const MAX_ITEMS_CAP: usize = 256;
pub const MAX_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;

const NO_GROUP: u32 = u32::MAX;

/// Immutable adjacency index over the origin catalog.
pub struct PrefetchIndex {
    /// `group_of[file_id]` -> index into `groups` (or `NO_GROUP` for singleton files).
    group_of: Vec<u32>,
    groups: Vec<Vec<u32>>,
    /// Map key -> `(file_id, x_cm, y_cm)` for every gridded sublevel tile.
    tiles: HashMap<String, Vec<(u32, i32, i32)>>,
    /// Map key of each gridded tile (`file_id` -> map key) for anchor-based queries.
    tile_map: HashMap<u32, String>,
}

/// Query parameters accepted by `/v1/prefetch-plan`.
#[derive(Clone, Debug, Default)]
pub struct PrefetchQuery {
    /// Anchor asset currently being opened (`ShooterGame/...`, any casing).
    pub path: Option<String>,
    /// Map key or alias (`TheIsland`, `Gen2`, `Aberration_P`); inferred from the anchor if absent.
    pub map: Option<String>,
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// Velocity in cm/s.
    pub vx: i32,
    pub vy: i32,
    pub horizon_ms: Option<u32>,
    pub radius_cm: Option<i64>,
    pub max_items: Option<usize>,
    pub budget_bytes: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PrefetchItem {
    pub path: String,
    pub file_id: u32,
    pub size: u64,
    /// `companion` | `spatial` | `spatial-companion`
    pub reason: &'static str,
    /// 0 = fetch first.
    pub priority: u32,
    pub first_block: u32,
    pub last_block: u32,
    /// True when the byte budget clipped this item to its leading blocks.
    pub partial: bool,
    /// Distance from the predicted point (spatial items only).
    pub distance_cm: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PrefetchPlan {
    pub anchor: Option<String>,
    pub map: Option<String>,
    pub origin_xy: Option<(i32, i32)>,
    pub predicted_xy: Option<(i32, i32)>,
    pub items: Vec<PrefetchItem>,
    pub total_bytes: u64,
    pub budget_bytes: u64,
    pub truncated: bool,
}

fn stem_key(lower_path: &str) -> &str {
    let leaf_start = lower_path.rfind('/').map_or(0, |i| i + 1);
    match lower_path[leaf_start..].rfind('.') {
        Some(dot) => &lower_path[..leaf_start + dot],
        None => lower_path,
    }
}

impl PrefetchIndex {
    pub fn build(files: &[OriginFileMeta]) -> Self {
        let mut by_stem: HashMap<&str, Vec<u32>> = HashMap::with_capacity(files.len());
        let mut tiles: HashMap<String, Vec<(u32, i32, i32)>> = HashMap::new();
        let mut tile_map: HashMap<u32, String> = HashMap::new();
        for f in files {
            by_stem.entry(stem_key(&f.lower_path)).or_default().push(f.file_id);
            if let (Some((x, y)), Some(map)) = (f.world_xy, map_group_from_path(&f.lower_path)) {
                tiles.entry(map.clone()).or_default().push((f.file_id, x, y));
                tile_map.insert(f.file_id, map);
            }
        }
        let mut group_of = vec![NO_GROUP; files.len()];
        let mut groups: Vec<Vec<u32>> = Vec::new();
        let mut multi: Vec<Vec<u32>> = by_stem.into_values().filter(|g| g.len() > 1).collect();
        multi.sort_unstable_by_key(|g| g[0]);
        for mut g in multi {
            g.sort_unstable();
            let gid = groups.len() as u32;
            for &fid in &g {
                if let Some(slot) = group_of.get_mut(fid as usize) {
                    *slot = gid;
                }
            }
            groups.push(g);
        }
        for list in tiles.values_mut() {
            list.sort_unstable_by_key(|t| t.0);
        }
        Self { group_of, groups, tiles, tile_map }
    }

    /// Other members of `file_id`'s companion group (same dir + stem), ascending `file_id`.
    pub fn companions(&self, file_id: u32) -> impl Iterator<Item = u32> + '_ {
        let gid = self.group_of.get(file_id as usize).copied().unwrap_or(NO_GROUP);
        let members: &[u32] = if gid == NO_GROUP { &[] } else { &self.groups[gid as usize] };
        members.iter().copied().filter(move |&f| f != file_id)
    }

    pub fn companion_group_count(&self) -> usize {
        self.groups.len()
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.values().map(Vec::len).sum()
    }

    pub fn tiled_maps(&self) -> usize {
        self.tiles.len()
    }

    /// Builds a bounded, prioritized prefetch plan. Pure: no I/O.
    pub fn plan(
        &self,
        files: &[OriginFileMeta],
        by_lower: &HashMap<String, u32>,
        q: &PrefetchQuery,
    ) -> PrefetchPlan {
        let max_items = q.max_items.unwrap_or(DEFAULT_MAX_ITEMS).clamp(1, MAX_ITEMS_CAP);
        let budget = q.budget_bytes.unwrap_or(DEFAULT_BUDGET_BYTES).clamp(ORIGIN_BLOCK_SIZE as u64, MAX_BUDGET_BYTES);
        let horizon_ms = q.horizon_ms.unwrap_or(DEFAULT_HORIZON_MS).min(60_000);
        let radius = q.radius_cm.unwrap_or(DEFAULT_RADIUS_CM).clamp(1, 10_000_000);

        let anchor_id = q.path.as_deref().and_then(|p| {
            let norm = crate::normalize_virtual_path(p, None)?;
            by_lower.get(&norm).copied()
        });
        let anchor_meta = anchor_id.and_then(|id| files.get(id as usize));

        let map = q
            .map
            .as_deref()
            .and_then(|m| crate::maps::canonical_map_key(m).map(str::to_string).or_else(|| {
                let t = m.trim().to_ascii_lowercase();
                self.tiles.contains_key(&t).then_some(t)
            }))
            .or_else(|| anchor_id.and_then(|id| self.tile_map.get(&id).cloned()))
            .or_else(|| {
                anchor_meta.and_then(|m| match crate::maps::classify_virtual_path(&m.lower_path) {
                    crate::maps::VirtualAssetBucket::Map(k) => Some(k.to_string()),
                    _ => None,
                })
            });

        let origin_xy = match (q.x, q.y) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => anchor_meta.and_then(|m| m.world_xy),
        };
        let predicted_xy = origin_xy.map(|(x, y)| {
            let dx = (q.vx as i64) * (horizon_ms as i64) / 1000;
            let dy = (q.vy as i64) * (horizon_ms as i64) / 1000;
            (
                (x as i64 + dx).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                (y as i64 + dy).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            )
        });

        let mut plan = PrefetchPlan {
            anchor: anchor_meta.map(|m| m.rel_path.clone()),
            map: map.clone(),
            origin_xy,
            predicted_xy,
            items: Vec::new(),
            total_bytes: 0,
            budget_bytes: budget,
            truncated: false,
        };
        let mut seen: Vec<u32> = Vec::with_capacity(max_items + 1);
        if let Some(a) = anchor_id {
            seen.push(a);
        }

        let mut push = |plan: &mut PrefetchPlan, fid: u32, reason: &'static str, dist: Option<i64>| -> bool {
            if seen.contains(&fid) {
                return true;
            }
            if plan.items.len() >= max_items || plan.total_bytes >= budget {
                plan.truncated = true;
                return false;
            }
            let Some(m) = files.get(fid as usize) else { return true };
            seen.push(fid);
            let total_blocks = m.size.div_ceil(ORIGIN_BLOCK_SIZE as u64).max(1);
            let remaining = budget - plan.total_bytes;
            let (last_block, bytes, partial) = if m.size <= remaining {
                (total_blocks - 1, m.size, false)
            } else {
                let blocks = (remaining / ORIGIN_BLOCK_SIZE as u64).max(1);
                (blocks - 1, blocks * ORIGIN_BLOCK_SIZE as u64, true)
            };
            plan.total_bytes += bytes;
            plan.items.push(PrefetchItem {
                path: m.rel_path.clone(),
                file_id: fid,
                size: m.size,
                reason,
                priority: plan.items.len() as u32,
                first_block: 0,
                last_block: last_block as u32,
                partial,
                distance_cm: dist,
            });
            if partial {
                plan.truncated = true;
            }
            true
        };

        // 1) Companions of the anchor asset (`.uasset` <-> `.ubulk`) load in the same breath.
        if let Some(a) = anchor_id {
            for c in self.companions(a) {
                if !push(&mut plan, c, "companion", None) {
                    return plan;
                }
            }
        }

        // 2) Spatial lookahead: nearest gridded tiles around the predicted point.
        if let (Some(map_key), Some((px, py))) = (map.as_deref(), predicted_xy) {
            if let Some(tiles) = self.tiles.get(map_key) {
                let (ox, oy) = origin_xy.unwrap_or((px, py));
                let mut ranked: Vec<(i64, u32)> = tiles
                    .iter()
                    .filter_map(|&(fid, x, y)| {
                        let dp = dist(px, py, x, y);
                        let d0 = dist(ox, oy, x, y);
                        (dp <= radius || d0 <= radius).then_some((dp, fid))
                    })
                    .collect();
                ranked.sort_unstable();
                for (d, fid) in ranked {
                    if !push(&mut plan, fid, "spatial", Some(d)) {
                        return plan;
                    }
                    for c in self.companions(fid) {
                        if !push(&mut plan, c, "spatial-companion", Some(d)) {
                            return plan;
                        }
                    }
                }
            }
        }
        plan
    }
}

fn dist(ax: i32, ay: i32, bx: i32, by: i32) -> i64 {
    let dx = (ax as i64 - bx as i64) as f64;
    let dy = (ay as i64 - by as i64) as f64;
    (dx * dx + dy * dy).sqrt() as i64
}

/// Parses a `/v1/prefetch-plan?...` query string (already percent-decoded per value).
pub fn parse_prefetch_query(qs: &str) -> PrefetchQuery {
    let mut q = PrefetchQuery::default();
    for pair in qs.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = crate::http_serve::percent_decode(&v.replace('+', " "));
        match k {
            "path" => q.path = Some(v),
            "map" => q.map = Some(v),
            "x" => q.x = v.parse().ok(),
            "y" => q.y = v.parse().ok(),
            "vx" => q.vx = v.parse().unwrap_or(0),
            "vy" => q.vy = v.parse().unwrap_or(0),
            "horizon_ms" => q.horizon_ms = v.parse().ok(),
            "radius_cm" => q.radius_cm = v.parse().ok(),
            "max" | "max_items" => q.max_items = v.parse().ok(),
            "budget_mb" => q.budget_bytes = v.parse::<u64>().ok().map(|mb| mb * 1024 * 1024),
            "budget_bytes" => q.budget_bytes = v.parse().ok(),
            _ => {}
        }
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin::infer_world_xy;

    fn meta(id: u32, rel: &str, size: u64) -> OriginFileMeta {
        let lower = rel.to_ascii_lowercase();
        OriginFileMeta {
            file_id: id,
            rel_path: rel.to_string(),
            world_xy: infer_world_xy(&lower),
            lower_path: lower,
            size,
            mtime_ticks: 0,
        }
    }

    fn catalog() -> (Vec<OriginFileMeta>, HashMap<String, u32>) {
        let mut rels: Vec<(String, u64)> = Vec::new();
        for col in ['A', 'B', 'C', 'D'] {
            for row in 1..=4 {
                rels.push((format!("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/{col}{row}_Near.umap"), 3 * 1024 * 1024));
            }
        }
        rels.push(("ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/B2_Near.ubulk".into(), 512 * 1024));
        rels.push(("ShooterGame/Content/PrimalEarth/Dinos/Rex/T_Rex.uasset".into(), 40_000));
        rels.push(("ShooterGame/Content/PrimalEarth/Dinos/Rex/T_Rex.ubulk".into(), 900_000));
        rels.push(("ShooterGame/Content/PrimalEarth/Dinos/Rex/T_Rex_N.uasset".into(), 30_000));
        rels.push(("ShooterGame/Content/Mods/Ragnarok/Ragnarok_G5_Near.umap".into(), 1_000_000));
        rels.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        let files: Vec<_> = rels.iter().enumerate().map(|(i, (p, s))| meta(i as u32, p, *s)).collect();
        let by_lower = files.iter().map(|f| (f.lower_path.clone(), f.file_id)).collect();
        (files, by_lower)
    }

    #[test]
    fn companions_pair_uasset_with_ubulk_only_on_exact_stem() {
        let (files, by_lower) = catalog();
        let idx = PrefetchIndex::build(&files);
        let rex = by_lower["shootergame/content/primalearth/dinos/rex/t_rex.uasset"];
        let bulk = by_lower["shootergame/content/primalearth/dinos/rex/t_rex.ubulk"];
        let normal = by_lower["shootergame/content/primalearth/dinos/rex/t_rex_n.uasset"];
        assert_eq!(idx.companions(rex).collect::<Vec<_>>(), vec![bulk]);
        assert_eq!(idx.companions(bulk).collect::<Vec<_>>(), vec![rex]);
        assert_eq!(idx.companions(normal).count(), 0, "T_Rex_N must not pair with T_Rex");
        assert_eq!(idx.companion_group_count(), 2); // Rex pair + B2_Near umap/ubulk
        assert_eq!(idx.tile_count(), 17); // 16 TheIsland tiles + 1 Ragnarok tile
        assert_eq!(idx.tiled_maps(), 2);
    }

    #[test]
    fn anchor_plan_lists_companion_first_then_nearest_tiles_with_velocity_lookahead() {
        let (files, by_lower) = catalog();
        let idx = PrefetchIndex::build(&files);
        // Standing on A1 tile, flying +x (east) at 50 m/s for the default 4 s horizon = +20,000 cm.
        let plan = idx.plan(
            &files,
            &by_lower,
            &PrefetchQuery {
                path: Some(r"..\..\..\ShooterGame\SeekFreeContent\Maps\TheIslandSubMaps\A1_Near.umap".into()),
                vx: 5_000,
                budget_bytes: Some(1 << 30),
                ..Default::default()
            },
        );
        assert_eq!(plan.map.as_deref(), Some("theisland"));
        assert_eq!(plan.origin_xy, Some((-300_000, -300_000)));
        assert_eq!(plan.predicted_xy, Some((-280_000, -300_000)));
        assert!(plan.items.iter().all(|i| !i.path.ends_with("A1_Near.umap")), "anchor excluded");
        let first = &plan.items[0];
        assert_eq!(first.reason, "spatial");
        assert!(first.path.ends_with("A2_Near.umap") || first.path.ends_with("B1_Near.umap"));
        // B2 tile is followed immediately by its .ubulk companion.
        let b2 = plan.items.iter().position(|i| i.path.ends_with("B2_Near.umap")).unwrap();
        assert_eq!(plan.items[b2 + 1].reason, "spatial-companion");
        assert!(plan.items[b2 + 1].path.ends_with("B2_Near.ubulk"));
        // Never crosses maps: no Ragnarok tile in a TheIsland plan.
        assert!(plan.items.iter().all(|i| !i.path.contains("Ragnarok")));
        // Priorities are dense and ordered.
        for (n, it) in plan.items.iter().enumerate() {
            assert_eq!(it.priority as usize, n);
        }
    }

    #[test]
    fn velocity_moves_the_ranking_toward_the_predicted_tile() {
        let (files, by_lower) = catalog();
        let idx = PrefetchIndex::build(&files);
        let q = |vx: i32, vy: i32| PrefetchQuery {
            map: Some("TheIsland".into()),
            x: Some(-100_000),
            y: Some(-100_000), // B2
            vx,
            vy,
            horizon_ms: Some(4_000),
            radius_cm: Some(250_000),
            ..Default::default()
        };
        // 500 m/s for 4 s = one full 200,000 cm grid cell ahead.
        let east = idx.plan(&files, &by_lower, &q(50_000, 0));
        let south = idx.plan(&files, &by_lower, &q(0, 50_000));
        assert!(east.items[0].path.ends_with("C2_Near.umap"), "{:?}", east.items[0]);
        assert!(south.items[0].path.ends_with("B3_Near.umap"), "{:?}", south.items[0]);
    }

    #[test]
    fn budget_and_item_caps_clip_the_plan_and_mark_partial() {
        let (files, by_lower) = catalog();
        let idx = PrefetchIndex::build(&files);
        let plan = idx.plan(
            &files,
            &by_lower,
            &PrefetchQuery {
                map: Some("island".into()),
                x: Some(-300_000),
                y: Some(-300_000),
                budget_bytes: Some(4 * 1024 * 1024),
                ..Default::default()
            },
        );
        assert!(plan.truncated);
        assert!(plan.total_bytes <= 4 * 1024 * 1024);
        let last = plan.items.last().unwrap();
        assert!(last.partial);
        assert_eq!(last.first_block, 0);
        assert!(last.last_block < 47);

        let capped = idx.plan(
            &files,
            &by_lower,
            &PrefetchQuery {
                map: Some("TheIsland".into()),
                x: Some(0),
                y: Some(0),
                radius_cm: Some(10_000_000),
                max_items: Some(3),
                budget_bytes: Some(1 << 30),
                ..Default::default()
            },
        );
        assert_eq!(capped.items.len(), 3);
        assert!(capped.truncated);
    }

    #[test]
    fn query_string_parser_decodes_values_and_ignores_unknown_keys() {
        let q = parse_prefetch_query(
            "path=ShooterGame%2FContent%2FX.uasset&map=Gen2&x=-5&y=7&vx=100&vy=-200&horizon_ms=1500&max=9&budget_mb=2&junk=1",
        );
        assert_eq!(q.path.as_deref(), Some("ShooterGame/Content/X.uasset"));
        assert_eq!(q.map.as_deref(), Some("Gen2"));
        assert_eq!((q.x, q.y, q.vx, q.vy), (Some(-5), Some(7), 100, -200));
        assert_eq!(q.horizon_ms, Some(1500));
        assert_eq!(q.max_items, Some(9));
        assert_eq!(q.budget_bytes, Some(2 * 1024 * 1024));
    }
}

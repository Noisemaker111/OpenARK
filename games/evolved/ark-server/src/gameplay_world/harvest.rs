use super::*;

/// Sea level Z (cm) used by dry-ground `E` pickup gating (`ppos[2] > WATER_LEVEL_Z + 10.0`).
pub const WATER_LEVEL_Z: f32 = WATER_SURFACE_Z_CM;

/// Minimum submersion depth (cm) below `WATER_SURFACE_Z_CM` for water dinos at wake.
pub const WATER_MIN_DEPTH_CM: f32 = 80.0;

/// The hard-clamped water habitat every aquatic dino upgrades to at wake.
pub fn water_habitat() -> DinoHabitat {
    DinoHabitat::Water {
        surface_z: WATER_SURFACE_Z_CM,
        min_depth_cm: WATER_MIN_DEPTH_CM,
    }
}

/// Upgrades a legacy `Aquatic` habitat to the hard-clamped `Water` habitat; all
/// other habitats pass through unchanged.
pub fn upgrade_aquatic_habitat(habitat: DinoHabitat) -> DinoHabitat {
    if matches!(habitat, DinoHabitat::Aquatic) {
        water_habitat()
    } else {
        habitat
    }
}

/// What a cooked `.umap` instanced-mesh node can be harvested for, classified from
/// its mesh path at boot (Stage 150-A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarvestNodeKind {
    Tree,
    Rock,
    OreRock,
    Bush,
}

/// Classifies one cooked instanced mesh path into a harvestable node kind, or
/// `None` for purely decorative meshes (grass tufts, debris, non-harvest props).
pub fn classify_harvest_mesh(mesh_path: &str) -> Option<HarvestNodeKind> {
    match crate::cdo_compiler::harvest_mesh_word_kind(mesh_path) {
        crate::cdo_compiler::HarvestMeshKind::OreRock => Some(HarvestNodeKind::OreRock),
        crate::cdo_compiler::HarvestMeshKind::Rock => Some(HarvestNodeKind::Rock),
        crate::cdo_compiler::HarvestMeshKind::Tree => Some(HarvestNodeKind::Tree),
        crate::cdo_compiler::HarvestMeshKind::Bush => Some(HarvestNodeKind::Bush),
        crate::cdo_compiler::HarvestMeshKind::None => None,
    }
}

/// Harvestable swing damage a tool deals to a foliage node per swing (fists = 1.0x).
/// Cooked `WeaponTemplate` CDO values are used by `GameplayWorld` when content is mounted;
/// this free function preserves the exact class-stem fallback table for headless callers.
pub fn harvest_tool_efficiency(equipped_class: Option<&str>) -> f32 {
    crate::cdo_compiler::fallback_harvest_tool_efficiency(equipped_class)
}

/// One harvestable cooked `.umap` foliage/rock instance with depleting health.
#[derive(Clone, Debug)]
pub struct HarvestNode {
    pub mesh_path: String,
    pub pos: [f32; 3],
    pub kind: HarvestNodeKind,
    pub health: f32,
    pub max_health: f32,
    /// World time (s) at which a depleted node respawns; `0.0` while alive.
    pub respawn_at: f64,
}

impl HarvestNode {
    fn new(mesh_path: String, pos: [f32; 3], kind: HarvestNodeKind) -> Self {
        let max_health = match kind {
            HarvestNodeKind::Tree => 100.0,
            HarvestNodeKind::Rock | HarvestNodeKind::OreRock => 150.0,
            HarvestNodeKind::Bush => 45.0,
        };
        Self {
            mesh_path,
            pos,
            kind,
            health: max_health,
            max_health,
            respawn_at: 0.0,
        }
    }

    /// Restores a depleted node whose respawn time has passed; returns whether it did.
    fn refresh(&mut self, now: f64) -> bool {
        if self.respawn_at > 0.0 && now >= self.respawn_at {
            self.health = self.max_health;
            self.respawn_at = 0.0;
            true
        } else {
            false
        }
    }
}

/// Seconds a depleted harvest node stays bare before respawning (stock ~15 min).
pub const HARVEST_NODE_RESPAWN_SECS: f64 = 900.0;

/// Compact spatial index over every harvestable cooked `.umap` instance: coarse
/// 500 cm grid buckets keep radius queries O(bucket) even with 100k+ instances.
#[derive(Clone, Debug)]
pub struct FoliageHarvestIndex {
    pub nodes: Vec<HarvestNode>,
    grid: HashMap<(i32, i32, i32), Vec<usize>>,
    cell_cm: f32,
}

impl Default for FoliageHarvestIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl FoliageHarvestIndex {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            grid: HashMap::new(),
            cell_cm: 500.0,
        }
    }

    /// Builds the index from cooked `(mesh_path, world_pos)` instances, keeping only
    /// harvestable kinds (see [`classify_harvest_mesh`]).
    ///
    /// Deduplicates `classify_harvest_mesh` per unique mesh path: a full map carries
    /// ~500k foliage instances across ~150 unique meshes, so memoizing avoids ~30s of
    /// redundant tokenization during boot.
    pub fn from_instances(instances: impl IntoIterator<Item = (String, [f32; 3])>) -> Self {
        let mut index = Self::new();
        let mut kind_cache: HashMap<String, _> = HashMap::new();
        for (mesh_path, pos) in instances {
            let kind = if let Some(&cached) = kind_cache.get(&mesh_path) {
                cached
            } else {
                let classified = classify_harvest_mesh(&mesh_path);
                kind_cache.insert(mesh_path.clone(), classified);
                classified
            };
            if let Some(kind) = kind {
                let idx = index.nodes.len();
                index.nodes.push(HarvestNode::new(mesh_path, pos, kind));
                index.grid.entry(index.cell_of(pos)).or_default().push(idx);
            }
        }
        index
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    fn cell_of(&self, pos: [f32; 3]) -> (i32, i32, i32) {
        (
            (pos[0] / self.cell_cm).floor() as i32,
            (pos[1] / self.cell_cm).floor() as i32,
            (pos[2] / self.cell_cm).floor() as i32,
        )
    }

    /// Inserts one instance if its mesh classifies as harvestable; returns whether kept.
    pub fn insert_instance(&mut self, mesh_path: &str, pos: [f32; 3]) -> bool {
        let Some(kind) = classify_harvest_mesh(mesh_path) else {
            return false;
        };
        let idx = self.nodes.len();
        self.nodes.push(HarvestNode::new(mesh_path.to_string(), pos, kind));
        self.grid.entry(self.cell_of(pos)).or_default().push(idx);
        true
    }

    /// Nearest alive node within cylinder reach of `pos` at world time `now`: horizontal
    /// distance `<= radius_cm` and `|dz| <= radius_cm.max(600.0)` (giant jungle trees have
    /// 150-250 cm trunks with pivots 250-450 cm below/above the player capsule). Depleted
    /// nodes whose respawn time passed are restored lazily here.
    pub fn nearest_alive(&mut self, pos: [f32; 3], radius_cm: f32, now: f64) -> Option<usize> {
        let vertical_reach = radius_cm.max(600.0);
        let lo = self.cell_of([
            pos[0] - radius_cm,
            pos[1] - radius_cm,
            pos[2] - vertical_reach,
        ]);
        let hi = self.cell_of([
            pos[0] + radius_cm,
            pos[1] + radius_cm,
            pos[2] + vertical_reach,
        ]);
        let r2 = radius_cm * radius_cm;
        let mut best: Option<(f32, usize)> = None;
        for cx in lo.0..=hi.0 {
            for cy in lo.1..=hi.1 {
                for cz in lo.2..=hi.2 {
                    let Some(bucket) = self.grid.get(&(cx, cy, cz)) else {
                        continue;
                    };
                    for &idx in bucket {
                        let node = &mut self.nodes[idx];
                        node.refresh(now);
                        if node.health <= 0.0 {
                            continue;
                        }
                        let dx = node.pos[0] - pos[0];
                        let dy = node.pos[1] - pos[1];
                        let dz = node.pos[2] - pos[2];
                        if dz.abs() > vertical_reach {
                            continue;
                        }
                        let horiz_d2 = dx * dx + dy * dy;
                        if horiz_d2 <= r2 && best.is_none_or(|(bd2, _)| horiz_d2 < bd2) {
                            best = Some((horiz_d2, idx));
                        }
                    }
                }
            }
        }
        best.map(|(_, idx)| idx)
    }

    /// Diagnostic helper: nearest harvest node within `max_horiz_cm` horizontally of `pos`,
    /// ignoring Z reach and health. Returns `(node, horizontal_distance_cm, |dz|_cm)`.
    pub fn nearest_any_diag(
        &self,
        pos: [f32; 3],
        max_horiz_cm: f32,
    ) -> Option<(&HarvestNode, f32, f32)> {
        let max2 = max_horiz_cm * max_horiz_cm;
        let mut best: Option<(f32, usize)> = None;
        for (idx, node) in self.nodes.iter().enumerate() {
            let dx = node.pos[0] - pos[0];
            let dy = node.pos[1] - pos[1];
            let horiz_d2 = dx * dx + dy * dy;
            if horiz_d2 <= max2 && best.is_none_or(|(bd2, _)| horiz_d2 < bd2) {
                best = Some((horiz_d2, idx));
            }
        }
        best.map(|(hz2, idx)| {
            let node = &self.nodes[idx];
            (node, hz2.sqrt(), (node.pos[2] - pos[2]).abs())
        })
    }

    /// Applies swing damage to one node; at zero health it depletes and schedules its
    /// respawn. Returns remaining health.
    pub fn apply_harvest_damage(&mut self, idx: usize, damage: f32, now: f64) -> f32 {
        let Some(node) = self.nodes.get_mut(idx) else {
            return 0.0;
        };
        node.refresh(now);
        node.health = (node.health - damage).max(0.0);
        if node.health <= 0.0 && node.respawn_at <= 0.0 {
            node.respawn_at = now + HARVEST_NODE_RESPAWN_SECS;
        }
        node.health
    }

    /// Restores every node whose respawn time passed; returns how many revived.
    pub fn refresh_respawned(&mut self, now: f64) -> usize {
        let mut revived = 0usize;
        for node in &mut self.nodes {
            if node.refresh(now) {
                revived += 1;
            }
        }
        revived
    }
}

/// Fallback harvest yields per node kind — used only when no cooked harvest
/// component CDO resolves (unit tests / unmounted content). Quantities are
/// per-swing base amounts before tool efficiency and server multipliers.
pub(super) fn harvest_table_yields(kind: HarvestNodeKind, pos: [f32; 3]) -> Vec<(String, f32)> {
    let owned = |pairs: &[(&str, f32)]| -> Vec<(String, f32)> {
        pairs.iter().map(|(c, q)| (c.to_string(), *q)).collect()
    };
    match kind {
        HarvestNodeKind::Tree => owned(&[
            ("PrimalItemResource_Wood_C", 3.0),
            ("PrimalItemResource_Thatch_C", 4.0),
        ]),
        HarvestNodeKind::Rock => owned(&[
            ("PrimalItemResource_Stone_C", 2.0),
            ("PrimalItemResource_Flint_C", 1.0),
        ]),
        HarvestNodeKind::OreRock => owned(&[
            ("PrimalItemResource_Stone_C", 2.0),
            ("PrimalItemResource_Metal_C", 1.0),
            ("PrimalItemResource_Crystal_C", 1.0),
            ("PrimalItemResource_Obsidian_C", 1.0),
        ]),
        HarvestNodeKind::Bush => {
            const BERRIES: &[&str] = &[
                "PrimalItemConsumable_NarcoBerry_C",
                "PrimalItemConsumable_AmarBerry_C",
                "PrimalItemConsumable_TintoBerry_C",
                "PrimalItemConsumable_MejoBerry_C",
                "PrimalItemConsumable_AzulBerry_C",
                "PrimalItemConsumable_StimBerry_C",
            ];
            let h = (pos[0].to_bits()
                ^ pos[1].to_bits().rotate_left(7)
                ^ pos[2].to_bits().rotate_left(13)) as usize;
            vec![
                ("PrimalItemResource_Fibers_C".to_string(), 3.0),
                (BERRIES[h % BERRIES.len()].to_string(), 2.0),
            ]
        }
    }
}

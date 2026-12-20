use super::*;

impl GameplayWorld {
    /// Unlocks an engram class for `connection_id`, validating level requirement and
    /// engram-point cost, deducting points, and recording the unlock for immediate
    /// `EngramItemBlueprints` replication + `.arkprofile` persistence (Stage 149-D).
    pub fn unlock_engram(&mut self, connection_id: u32, engram_class: &str) -> bool {
        // Stage 150-A: cooked engram CDO wins (real level gate + EP cost); the
        // Note engram stays exactly Level 1 / 3 EP, and unmounted content falls
        // back to the stock defaults in `engram_points_cost` /
        // `engram_level_requirement`.
        let is_note = matches!(
            engram_leaf_stem(engram_class).to_ascii_lowercase().as_str(),
            "engramentry_note" | "note" | "primalitem_startingnote"
        );
        let facts = self.world_cdos.engram_entry(engram_class);
        let (cost, required_level) = if is_note {
            (3, 1)
        } else if let Some(f) = &facts {
            (
                f.required_engram_points.max(0),
                f.required_character_level.max(1),
            )
        } else {
            (
                engram_points_cost(engram_class),
                engram_level_requirement(engram_class),
            )
        };
        let Some(p) = self.players.get_mut(&connection_id) else {
            return false;
        };
        if p.unlocked_engrams
            .iter()
            .any(|e| e.eq_ignore_ascii_case(engram_class))
        {
            return false;
        }
        if p.status.character_level() < required_level {
            return false;
        }
        if p.engram_points_remaining < cost {
            return false;
        }
        p.engram_points_remaining -= cost;
        p.unlocked_engrams.push(engram_class.to_string());
        true
    }

    /// Resolves a craft recipe (Stage 150-A): cooked `ItemCdoCache` crafting
    /// requirements first (any cooked ARK item works in inventory/stations),
    /// then the built-in fallback table for unmounted-content tests.
    fn resolve_craft_recipe(&mut self, target_class: &str) -> Option<OwnedRecipe> {
        if let Some(facts) = self.item_cdos.item_cdo_facts(target_class) {
            let ingredients: Vec<(String, u32)> = facts
                .crafting_requirements
                .iter()
                .filter_map(|r| {
                    let cls = &r.resource_item_type.as_ref()?.1;
                    let qty = r.base_resource_requirement;
                    (qty > 0.0).then(|| (cls.clone(), qty.round().max(1.0) as u32))
                })
                .collect();
            if !ingredients.is_empty() {
                return Some(OwnedRecipe {
                    output_class: facts.class_name.clone(),
                    output_qty: 1,
                    ingredients,
                });
            }
        }
        builtin_survival_recipe(target_class).map(|r| OwnedRecipe {
            output_class: r.output_class.to_string(),
            output_qty: r.output_qty,
            ingredients: r
                .ingredients
                .iter()
                .map(|(c, q)| (c.to_string(), *q))
                .collect(),
        })
    }

    /// Crafts a survival item (by recipe class name or blueprint item ID), consuming real
    /// ingredients from `player.inventory` and adding the crafted output item.
    /// Crafts `target_class` inside an arbitrary `Inventory` (e.g. a remote crafting station
    /// such as Smithy, Mortar & Pestle, Fabricator, or Campfire) and awards crafting XP to
    /// `connection_id`.
    pub fn craft_item_in_inventory(
        &mut self,
        connection_id: u32,
        inv: &mut Inventory,
        target_class: &str,
    ) -> Option<CraftOutcome> {
        let recipe = self.resolve_craft_recipe(target_class)?;
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let new_id = self.alloc_item_id();
        let crafted_item = self.make_item(new_id, &recipe.output_class, recipe.output_qty);

        for (req_cls, req_qty) in &recipe.ingredients {
            let have: u32 = inv
                .items
                .iter()
                .filter(|it| it.class_name.eq_ignore_ascii_case(req_cls))
                .map(|it| it.quantity)
                .sum();
            if have < *req_qty {
                return None;
            }
        }

        let mut consumed_updates = Vec::new();
        let mut removed_item_ids = Vec::new();
        for (req_cls, req_qty) in &recipe.ingredients {
            let mut need = *req_qty;
            let mut idx = 0usize;
            while idx < inv.items.len() && need > 0 {
                if inv.items[idx].class_name.eq_ignore_ascii_case(req_cls) {
                    let take = inv.items[idx].quantity.min(need);
                    inv.items[idx].quantity -= take;
                    need -= take;
                    if inv.items[idx].quantity == 0 {
                        let rem = inv.items.remove(idx);
                        removed_item_ids.push(rem.id);
                        continue;
                    } else {
                        consumed_updates.push((inv.items[idx].id, inv.items[idx].quantity));
                    }
                }
                idx += 1;
            }
        }

        let _ = inv.add_item(crafted_item.clone(), global_spoil);
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.status.experience_points += 2.0 * self.rules.xp_multiplier;
        }
        Some(CraftOutcome {
            crafted_item,
            consumed_updates,
            removed_item_ids,
        })
    }

    pub fn craft_item_by_class(
        &mut self,
        connection_id: u32,
        target_class: &str,
    ) -> Option<CraftOutcome> {
        let recipe = self.resolve_craft_recipe(target_class)?;
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let new_id = self.alloc_item_id();
        let crafted_item = self.make_item(new_id, &recipe.output_class, recipe.output_qty);

        let p = self.players.get_mut(&connection_id)?;
        // Verify all required ingredients are present before mutating.
        for (req_cls, req_qty) in &recipe.ingredients {
            let have: u32 = p
                .inventory
                .items
                .iter()
                .filter(|it| it.class_name.eq_ignore_ascii_case(req_cls))
                .map(|it| it.quantity)
                .sum();
            if have < *req_qty {
                return None;
            }
        }

        let mut consumed_updates = Vec::new();
        let mut removed_item_ids = Vec::new();
        for (req_cls, req_qty) in &recipe.ingredients {
            let mut need = *req_qty;
            let mut idx = 0usize;
            while idx < p.inventory.items.len() && need > 0 {
                if p.inventory.items[idx].class_name.eq_ignore_ascii_case(req_cls) {
                    let take = p.inventory.items[idx].quantity.min(need);
                    p.inventory.items[idx].quantity -= take;
                    need -= take;
                    if p.inventory.items[idx].quantity == 0 {
                        let rem = p.inventory.items.remove(idx);
                        removed_item_ids.push(rem.id);
                        continue;
                    } else {
                        consumed_updates.push((p.inventory.items[idx].id, p.inventory.items[idx].quantity));
                    }
                }
                idx += 1;
            }
        }

        let _ = p.inventory.add_item(crafted_item.clone(), global_spoil);
        p.status.experience_points += 2.0 * self.rules.xp_multiplier;
        Some(CraftOutcome {
            crafted_item,
            consumed_updates,
            removed_item_ids,
        })
    }

    /// Executes an authoritative melee swing or harvest action in front of `connection_id`:
    /// hits the nearest living wild dino within 420 cm (applying `ark_gameplay::combat::resolve_damage`,
    /// updating dino health, triggering flee/aggro, and granting meat/hide on kill), or harvests the
    /// nearest cooked foliage node in cylinder reach (550 cm horizontal / 600 cm vertical) scaled by
    /// tool efficiency and `harvest_amount_multiplier`.
    pub fn perform_melee_or_harvest(
        &mut self,
        world: &mut World,
        connection_id: u32,
    ) -> MeleeHarvestOutcome {
        let Some((ppos, pawn_id, melee_mult, stamina_idx)) = self.players.get(&connection_id).map(|p| {
            let l = p.movement.location;
            (
                [l.x, l.y, l.z],
                p.world_pawn_id,
                p.status.current_values[Stat::MeleeDamageMultiplier.index()].max(1.0),
                Stat::Stamina.index(),
            )
        }) else {
            return MeleeHarvestOutcome::NoEffect;
        };

        // Drain a small stamina cost per swing.
        if let Some(p) = self.players.get_mut(&connection_id) {
            p.status.current_values[stamina_idx] =
                (p.status.current_values[stamina_idx] - 3.0).max(0.0);
        }

        // 1. Check for any living wild dino within 420 cm melee reach.
        let mut nearest_dino: Option<(f32, ObjectId)> = None;
        for id in world.objects().query_radius(ppos, 420.0) {
            if !world.objects().is_active(id) || !self.dino_stubs.contains_key(&id) {
                continue;
            }
            let Some(dloc) = world.objects().location_of(id) else {
                continue;
            };
            let dx = dloc[0] - ppos[0];
            let dy = dloc[1] - ppos[1];
            let dz = dloc[2] - ppos[2];
            let d2 = dx * dx + dy * dy + dz * dz;
            if nearest_dino.is_none_or(|(bd2, _)| d2 < bd2) {
                nearest_dino = Some((d2, id));
            }
        }

        if let Some((_, dino_id)) = nearest_dino {
            if !self.statuses.contains_key(&dino_id) {
                let cls = world
                    .objects()
                    .class_of(dino_id)
                    .map(|c| world.names().resolve(c))
                    .unwrap_or_default();
                let defaults = self.world_cdos.species_status_defaults(&cls);
                let status = CharacterStatus::new(
                    defaults,
                    [0u8; STAT_COUNT],
                    false,
                    &self.rules.stat_multipliers,
                );
                self.statuses.insert(dino_id, status);
            }
            let status = self.statuses.get_mut(&dino_id).expect("dino status inserted");
            let dmg_in = DamageInput {
                base_damage: 20.0 * melee_mult,
                damage_type: DamageTypeConfig::default(),
                ..DamageInput::default()
            };
            let world_time = world.clock().world_time_seconds();
            let res = apply_damage_to_status(status, &dmg_in, &ArmorConfig::default(), world_time);
            let new_health = status.current_values[0].max(0.0);
            let killed = new_health <= 0.0;

            // Trigger aggro/flee reaction in `DinoAIController` when awake.
            if let Some(ai) = self.active_dinos.get_mut(&dino_id) {
                ai.perception.notify_damage(
                    world_time,
                    AiActorId(dino_id.index as u64),
                    AiActorId(pawn_id.index as u64),
                    TargetingTeam::Tribe(connection_id),
                    AiVec3::new(ppos[0], ppos[1], ppos[2]),
                    res.final_damage,
                );
            }

            let mut loot_added = Vec::new();
            if killed {
                world.destroy(dino_id);
                let meat_id = self.alloc_item_id();
                let hide_id = self.alloc_item_id();
                let mult = self.rules.harvest_amount_multiplier.max(1.0);
                let meat = self.make_item(
                    meat_id,
                    "PrimalItemConsumable_RawMeat_C",
                    (3.0 * mult).round().max(1.0) as u32,
                );
                let hide = self.make_item(
                    hide_id,
                    "PrimalItemResource_Hide_C",
                    (4.0 * mult).round().max(1.0) as u32,
                );
                let global_spoil = self.rules.global_spoiling_time_multiplier;
                if let Some(p) = self.players.get_mut(&connection_id) {
                    let _ = p.inventory.add_item(meat.clone(), global_spoil);
                    let _ = p.inventory.add_item(hide.clone(), global_spoil);
                    p.status.experience_points += 15.0 * self.rules.xp_multiplier;
                }
                loot_added.push(meat);
                loot_added.push(hide);
            }

            return MeleeHarvestOutcome::HitDino {
                dino_id,
                damage_dealt: res.final_damage,
                new_health,
                killed,
                loot_added,
            };
        }

        // 2. No dino hit -> target-driven foliage harvest (Stage 150-A): the
        // nearest alive cooked node in reach yields its kind's resources scaled
        // by tool efficiency + `harvest_amount_multiplier`, depletes health, and
        // grants real harvest XP. Air swings with a loaded index do nothing.
        self.harvest_nearby_foliage(world, connection_id, ppos, true)
    }

    /// Resolves cooked `UseItemAddCharacterStatusValues` deltas for a consumable class.
    /// Returns `None` when no content CDO resolves or the array is all-zero/non-finite.
    pub fn resolve_consumable_deltas(&self, class_name: &str) -> Option<[f32; 12]> {
        let deltas = self.cdos.resolve_item(class_name)?.consumable_status_deltas;
        deltas
            .iter()
            .any(|v| v.is_finite() && *v != 0.0)
            .then_some(deltas)
    }

    /// Harvest yields for one node: cooked harvest-component CDO entries when a
    /// component resolves (Stage 150-A), else the per-kind fallback table.
    fn harvest_yields(&mut self, node: &HarvestNode) -> Vec<(String, f32)> {
        let candidates: &[&str] = match node.kind {
            HarvestNodeKind::Tree => &[
                "WoodHarvestComponent_C",
                "WoodHarvestComponentSnow_C",
                "WoodHarvestComponent_DenseWood_C",
                "WoodHarvestComponent_ExtraWood_C",
                "WoodHarvestComponent_LessWood_C",
                "WoodHarvestComponent_RedWood_C",
                "WoodHarvestComponent_Swamp_C",
                "PrimalHarvestingComponent_Tree_C",
                "PrimalHarvestingComponent_Wood_C",
            ],
            HarvestNodeKind::Rock => &[
                "StoneHarvestComponent_C",
                "RockHarvestComponent_C",
                "StoneHarvestComponentRich_C",
                "StoneHarvestComponent_LowHealth_C",
                "PrimalHarvestingComponent_Rock_C",
                "PrimalHarvestingComponent_Stone_C",
            ],
            HarvestNodeKind::OreRock => &[
                "MetalHarvestComponent_C",
                "MetalHarvestComponent_Rich_C",
                "CrystalHarvestComponent_C",
                "ObsidianHarvestComponent_C",
                "MountainObsidianHarvestComponent_C",
                "RockHarvestComponent_Crystal_C",
                "PrimalHarvestingComponent_MetalRock_C",
                "PrimalHarvestingComponent_Crystal_C",
            ],
            HarvestNodeKind::Bush => &[
                // Keep PrimalEarth's Island berry+fiber component first; never let Aberration's
                // `Harvest_NonPoisonousPlant_C` hijack standard Island bushes with Aberration mushrooms.
                "SeedHarvestComponent_C",
                "SeedHarvestComponentPlusWood_C",
                "SeedHarvestComponentX_C",
                "SeedHarvestComponentSnow_C",
                "SeedHarvestComponent_Swamp_C",
                "SeedHarvestComponentMountain_C",
                "PrimalHarvestingComponent_Bush_C",
                "PrimalHarvestingComponent_BerryBush_C",
            ],
        };
        for cand in candidates {
            if let Some(facts) = self.cdos.resolve_foliage(cand) {
                // Collect weighted entries from the cooked `UPrimalHarvestingComponent`.
                // Stock `GiveHarvestResources` uses `UVictoryCore::GetWeightedRandomIndex`
                // rather than dumping all 18 entries of `SeedHarvestComponent_C` on every swing.
                let weighted: Vec<(String, f32, f32)> = facts
                    .harvest_resource_entries
                    .iter()
                    .filter(|e| e.b_give_to_inventory)
                    .filter_map(|e| {
                        let weight = if e.resource_weight.is_finite() && e.resource_weight > 0.0 {
                            e.resource_weight
                        } else {
                            1.0
                        };
                        let qty = e.resource_quantity_multiplier.max(0.0);
                        (qty.is_finite() && qty > 0.0).then(|| {
                            e.resource_item.as_ref().map(|(_, cls)| {
                                // Seeds in `SeedHarvestComponent_C` have much lower effective
                                // drop probability than berries/fiber in stock UE4.
                                let eff_weight = if crate::cdo_compiler::stem_has_token(cls, "seed") {
                                    (weight * 0.12).max(0.01)
                                } else {
                                    weight
                                };
                                let eff_qty = if crate::cdo_compiler::stem_has_token(cls, "seed") {
                                    (qty * 0.25).max(0.35)
                                } else {
                                    qty * weight.clamp(0.25, 2.0)
                                };
                                (self.remap_item_class(cls), eff_weight, eff_qty)
                            })
                        })?
                    })
                    .collect();
                if !weighted.is_empty() {
                    // Stock `UPrimalHarvestingComponent::GiveHarvestResources` uses
                    // `UVictoryCore::GetWeightedRandomIndex` with per-roll variance —
                    // never dumping every entry in the component with identical `(n)x` counts.
                    let total_w: f32 = weighted.iter().map(|(_, w, _)| *w).sum();
                    let rolls = if matches!(node.kind, HarvestNodeKind::Bush) { 3 } else { 2 };
                    let mut picked: Vec<(String, f32)> = Vec::with_capacity(rolls);
                    for _ in 0..rolls {
                        let mut target = self.rng.next_f32() * total_w;
                        let mut chosen = &weighted[0];
                        for entry in &weighted {
                            if target <= entry.1 {
                                chosen = entry;
                                break;
                            }
                            target -= entry.1;
                        }
                        let jitter = 0.45 + self.rng.next_f32() * 0.85;
                        let amt = (chosen.2 * jitter).max(0.2);
                        if let Some(existing) = picked.iter_mut().find(|(c, _)| *c == chosen.0) {
                            existing.1 += amt;
                        } else {
                            picked.push((chosen.0.clone(), amt));
                        }
                    }
                    return picked;
                }
            }
        }
        harvest_table_yields(node.kind, node.pos)
            .into_iter()
            .map(|(cls, qty)| (self.remap_item_class(&cls), qty))
            .collect()
    }

    /// Shared foliage harvest core for melee swings and `E` gathers: hits the
    /// nearest alive node in cylinder reach (550 cm horizontal / 600 cm vertical; `E`
    /// gathers retry up to 850 cm), depletes its health, and grants items + harvest XP +
    /// carried weight. Melee on an empty index (no cooked `.umap` mounted, synthetic tests)
    /// keeps its documented one-item pebble fallback; `E` on dry grounded terrain with no
    /// node in reach performs a stock-like beach/ground pickup (stone or Amarberry + fiber).
    fn harvest_nearby_foliage(
        &mut self,
        world: &World,
        connection_id: u32,
        ppos: [f32; 3],
        is_melee: bool,
    ) -> MeleeHarvestOutcome {
        let now = world.clock().world_time_seconds();
        let equipped_class = self
            .players
            .get(&connection_id)
            .and_then(|p| {
                p.equipped_item_id
                    .and_then(|id| p.inventory.items.iter().find(|it| it.id == id))
                    .map(|it| it.class_name.clone())
            });
        let tool_eff = match equipped_class.as_deref().filter(|c| !c.trim().is_empty()) {
            Some(class) => self.cdos.compile_item_or_fallback(class).harvest_efficiency(),
            None => 1.0,
        };
        let mult = self.rules.harvest_amount_multiplier.max(1.0);

        let mut found_node: Option<usize> = None;
        if !self.foliage.is_empty() {
            found_node = self.foliage.nearest_alive(ppos, 550.0, now);
            if found_node.is_none() && !is_melee {
                found_node = self.foliage.nearest_alive(ppos, 850.0, now);
            }
        }

        let yields: Vec<(String, f32)> = if let Some(idx) = found_node {
            let node = self.foliage.nodes[idx].clone();
            let yields = self.harvest_yields(&node);
            self.foliage
                .apply_harvest_damage(idx, 34.0 * tool_eff, now);
            yields
        } else if is_melee && self.foliage.is_empty() {
            vec![("PrimalItemResource_Stone_C".to_string(), 2.0)]
        } else {
            let diag = match self.foliage.nearest_any_diag(ppos, 5_000.0) {
                Some((node, horiz, dz)) => format!(
                    "horiz={horiz:.1}cm |dz|={dz:.1}cm kind={:?} mesh={}",
                    node.kind, node.mesh_path
                ),
                None => "none within 5000cm".to_string(),
            };
            eprintln!(
                "harvest-diag: no foliage node in reach cid={connection_id} melee={is_melee} pos=({:.1},{:.1},{:.1}) nodes={} nearest: {diag}",
                ppos[0], ppos[1], ppos[2], self.foliage.len()
            );
            let grounded_dry = self.players.get(&connection_id).is_some_and(|p| {
                p.movement.current_floor.is_walkable_floor()
                    && ppos[2] > WATER_LEVEL_Z + 10.0
            });
            if !is_melee && grounded_dry {
                let h = ppos[0].to_bits()
                    ^ ppos[1].to_bits().rotate_left(7)
                    ^ ppos[2].to_bits().rotate_left(13)
                    ^ (now.to_bits() as u32).rotate_left(3)
                    ^ connection_id;
                let primary = if (h >> 1).is_multiple_of(2) {
                    "PrimalItemResource_Stone_C"
                } else {
                    "PrimalItemConsumable_Berry_Amarberry_C"
                };
                let primary_qty = 1.0 + (h % 2) as f32;
                let fiber_qty = 1.0 + ((h >> 2) % 2) as f32;
                vec![
                    (primary.to_string(), primary_qty),
                    ("PrimalItemResource_Fibers_C".to_string(), fiber_qty),
                ]
            } else {
                return MeleeHarvestOutcome::NoEffect;
            }
        };

        let mut harvested = Vec::new();
        for (cls, base_qty) in &yields {
            let qty = (base_qty * tool_eff * mult).round().max(1.0) as u32;
            let id = self.alloc_item_id();
            harvested.push(self.make_item(id, cls, qty));
        }
        let global_spoil = self.rules.global_spoiling_time_multiplier;
        let rules = self.rules.clone();
        let mut items_added = Vec::new();
        if let Some(p) = self.players.get_mut(&connection_id) {
            for item in &harvested {
                let before: HashMap<u64, u32> = p
                    .inventory
                    .items
                    .iter()
                    .map(|stack| (stack.id, stack.quantity))
                    .collect();
                let _ = p.inventory.add_item(item.clone(), global_spoil);
                for stack in &p.inventory.items {
                    if stack.class_name != item.class_name {
                        continue;
                    }
                    if before.get(&stack.id) == Some(&stack.quantity) {
                        continue;
                    }
                    items_added.push(stack.clone());
                }
            }
            // Real harvest XP through the stock ramp (level-up availability is
            // derived from `experience_points` by the status component and
            // replicated via `sync_player_status` in `runtime.rs`).
            let ramp =
                XpRamp::stock_player(p.status.character_level().max(1) as usize);
            let _ = p
                .status
                .add_experience_scaled(1.0, XpType::Harvest, &rules, 1.0, &ramp);
        }
        MeleeHarvestOutcome::Harvested { items_added }
    }

    /// `ShooterCharacter::ServerCheckDrinkingWater`: refills Water to max when the player is
    /// in/near water (`z <= WATER_SURFACE_Z_CM + 120.0`) and `water / max_water <= 0.97`;
    /// otherwise, on dry land, routes the `E` press to foliage gathering (bush/pebble node in
    /// reach) so human `E` gathering works with fists equipped.
    pub fn check_drinking_water(&mut self, world: &World, connection_id: u32) -> DrinkingWaterOutcome {
        let Some((z, cur_water, max_water)) = self.players.get(&connection_id).map(|p| {
            let idx = Stat::Water.index();
            (
                p.movement.location.z,
                p.status.current_values[idx],
                p.status.max_values[idx],
            )
        }) else {
            return DrinkingWaterOutcome::NoEffect;
        };
        if z <= WATER_SURFACE_Z_CM + 120.0 {
            if max_water > 0.0 && cur_water / max_water <= 0.97 {
                if let Some(p) = self.players.get_mut(&connection_id) {
                    let idx = Stat::Water.index();
                    p.status.current_values[idx] = max_water;
                }
                return DrinkingWaterOutcome::Refilled { water: max_water };
            }
            return DrinkingWaterOutcome::NoEffect;
        }
        match self.gather_foliage(world, connection_id) {
            MeleeHarvestOutcome::Harvested { items_added } => {
                DrinkingWaterOutcome::Harvested { items_added }
            }
            _ => DrinkingWaterOutcome::NoEffect,
        }
    }

    /// `E` ground/bush gather: harvests a nearby foliage node (550 cm, retried to
    /// 850 cm) without the melee dino-hit preference, else performs a stock-like
    /// dry-ground pickup when the player is grounded above water.
    pub fn gather_foliage(
        &mut self,
        world: &World,
        connection_id: u32,
    ) -> MeleeHarvestOutcome {
        let Some(ppos) = self.players.get(&connection_id).map(|p| {
            let l = p.movement.location;
            [l.x, l.y, l.z]
        }) else {
            return MeleeHarvestOutcome::NoEffect;
        };
        if let Some(p) = self.players.get_mut(&connection_id) {
            let idx = Stat::Stamina.index();
            p.status.current_values[idx] = (p.status.current_values[idx] - 3.0).max(0.0);
        }
        self.harvest_nearby_foliage(world, connection_id, ppos, false)
    }

}

use super::*;

impl LiveDispatchers {
    /// Stage 150-B: the single unified live-subsystem tick. Steps, every call:
    /// turret acquisition/fire against `live_targets` (real targeting/range/
    /// warning/ammo rules in [`Turret::tick`]), combat reloads/projectiles/
    /// combatant status-torper-buff ticks, breeding/incubation/baby/cryo
    /// (self-cadenced inside `tick_breeding`), and crafting queues. At a 1 Hz
    /// cadence (or immediately when `structures.grid_dirty`): electrical +
    /// water BFS re-solve (generator fuel drain, powered consumers incl.
    /// turrets/fridges, irrigation + greenhouse bonus) and container spoilage
    /// (fridge 100x time when powered, bin 10x, dino 4x, player 1x — via the
    /// inventory presets, gated on `container_active` for fridges).
    ///
    /// Every generated event is both queued on `self.outbound` (tag 0, or the
    /// owning connection for player-inventory deltas) for
    /// [`emit_queued_client_events`] and returned for callers/tests — callers
    /// must emit through exactly one of those two paths, never both.
    pub fn tick_all_subsystems(
        &mut self,
        world: &mut World,
        dt_secs: f32,
        world_time_secs: f64,
        live_targets: &[TurretTarget],
    ) -> Vec<OutboundClientEvent> {
        let dt = if dt_secs.is_finite() && dt_secs > 0.0 { dt_secs } else { 0.0 };
        let now = world_time_secs;
        // Other tick systems use elapsed server time, bed deadlines are in saved world time.
        self.structures.bed_world_time = world.clock().world_time_seconds();
        let mut out: Vec<OutboundClientEvent> = Vec::new();

        // --- 1 Hz slow cadence (power/water solve + spoilage + decay). ---
        self.structures.power_accum_secs += dt;
        self.inventory.spoilage_accum_secs += dt;
        let slow = self.structures.grid_dirty || self.structures.power_accum_secs >= SLOW_TICK_SECS;
        let slow_dt = if slow {
            let s = self.structures.power_accum_secs.max(dt).max(SLOW_TICK_SECS);
            self.structures.power_accum_secs = 0.0;
            self.inventory.spoilage_accum_secs = 0.0;
            s
        } else {
            0.0
        };
        if slow {
            for e in self.solve_power_water_grids(world, slow_dt) {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Inventory(e));
            }
            let _ = self.combat.tick_decay(now);
        }

        // --- Crafting queues (every call) + spoilage (1 Hz), per inventory. ---
        let crafting_speed = self.inventory.crafting_speed_display;
        let player_conns: Vec<u32> = self.inventories.keys().copied().collect();
        for conn in player_conns {
            let evs = {
                let Some(inv) = self.inventories.get_mut(&conn) else { continue };
                let before = inv_snapshot(inv);
                if slow {
                    inv.tick_spoilage(slow_dt, 1.0);
                }
                let (completed, _xp) = inv.tick_crafting(dt, crafting_speed);
                let mut evs = inv_diff_events(&before, inv);
                if completed > 0 {
                    evs.push(InventoryClientEvent::CraftQueueUpdated {
                        entries: inv.inv.craft_queue.len(),
                    });
                    evs.push(InventoryClientEvent::CraftCompleted { instant: false });
                }
                evs
            };
            for e in evs {
                push_tick_event(&mut out, self, conn, OutboundClientEvent::Inventory(e));
            }
        }
        let container_keys: Vec<ObjectId> = self.container_inventories.keys().copied().collect();
        for key in container_keys {
            let evs = {
                let Some(inv) = self.container_inventories.get_mut(&key) else { continue };
                let before = inv_snapshot(inv);
                if slow {
                    inv.tick_spoilage(slow_dt, 1.0);
                }
                let (completed, _xp) = inv.tick_crafting(dt, crafting_speed);
                let mut evs = inv_diff_events(&before, inv);
                if completed > 0 {
                    evs.push(InventoryClientEvent::CraftQueueUpdated {
                        entries: inv.inv.craft_queue.len(),
                    });
                    evs.push(InventoryClientEvent::CraftCompleted { instant: false });
                }
                evs
            };
            for e in evs {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Inventory(e));
            }
        }

        // --- Turrets (every call): fire decisions first, side effects after. ---
        struct Shot {
            structure_id: StructureId,
            target: Option<u64>,
            ammo_spent: i32,
        }
        let mut shots: Vec<Shot> = Vec::new();
        let mut warnings: Vec<(StructureId, Option<u64>, f32)> = Vec::new();
        for (sid, turret) in self.structures.turrets.iter_mut() {
            let was_warning = turret.warning_remaining > 0.0;
            match turret.tick(dt, live_targets) {
                FireDecision::Fired { ammo_spent } => shots.push(Shot {
                    structure_id: *sid,
                    target: turret.current_target,
                    ammo_spent,
                }),
                FireDecision::Warning { remaining_secs } if !was_warning => {
                    warnings.push((*sid, turret.current_target, remaining_secs));
                }
                _ => {}
            }
        }
        for (sid, target_id, remaining) in warnings {
            let ev = crate::rpc_structures::StructureClientEvent::TurretWarning {
                structure_id: sid,
                target_id,
                remaining_secs: remaining,
            };
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Structure(ev));
        }
        for shot in shots {
            let sid_u64 = u64::from(shot.structure_id);
            let damage = TURRET_DAMAGE_PER_AMMO * shot.ammo_spent.max(1) as f32;
            let target = shot.target.unwrap_or(0);
            // Mirror the spent ammo out of a linked turret container inventory
            // when one was hydrated (bullets for auto/heavy, element for tek).
            let ammo_evs = self.drain_turret_container_ammo(world, shot.structure_id, shot.ammo_spent);
            for e in ammo_evs {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Inventory(e));
            }
            let evs = self.combat.apply_turret_hit(sid_u64, target, damage, shot.ammo_spent, now);
            for e in evs {
                push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
            }
        }

        // --- Breeding / incubation / babies / cryopods (self-cadenced 1 Hz). ---
        for e in self.dinos.tick_breeding(dt, now) {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::DinoCluster(e));
        }

        // --- Combat: reloads, projectiles, torpor/buff/status ticks. ---
        for e in self.combat.tick_reloads(now) {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
        }
        for e in self.combat.tick_projectiles(dt, now) {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
        }
        let combatant_events = self.combat.tick_combatants(dt, now);
        // Stock death (`DeathHarvestingFadeOut` -> `DropInventoryDeposit`):
        // the whole inventory (incl. equipped) leaves the survivor for the
        // death cache at the moment of death — it must neither stay usable
        // after respawn nor duplicate into the bag at flush time. Move every
        // stack into the combatant's typed drop list (the flush spawns the
        // bag actors from it) and clear the live inventory now.
        let mut death_transfers: Vec<OutboundClientEvent> = Vec::new();
        for e in &combatant_events {
            if let crate::rpc_combat::CombatClientEvent::Died { player, .. } = e
                && *player < DINO_COMBATANT_ID_OFFSET
                && let Ok(conn) = u32::try_from(*player)
            {
                let mut drops: Vec<ark_gameplay::combat_full::DroppedItem> = Vec::new();
                if let Some(inv) = self.inventories.get_mut(&conn) {
                    let before = inv_snapshot(inv);
                    for it in inv.inv.items.iter().chain(inv.inv.equipped.iter()) {
                        drops.push(ark_gameplay::combat_full::DroppedItem {
                            class_name: it.class_name.clone(),
                            quantity: it.quantity,
                            durability: it.durability,
                        });
                    }
                    let gone_ids: Vec<u64> = inv
                        .inv
                        .items
                        .iter()
                        .chain(inv.inv.equipped.iter())
                        .map(|it| it.id)
                        .collect();
                    inv.inv.items.clear();
                    inv.inv.equipped.clear();
                    for slot in inv.hotbar.iter_mut() {
                        *slot = None;
                    }
                    for slot in inv.armor.iter_mut() {
                        *slot = None;
                    }
                    inv.weapon = None;
                    inv.shield = None;
                    for id in &gone_ids {
                        self.item_world_ids.remove(id);
                    }
                    for ev in inv_diff_events(&before, inv) {
                        death_transfers.push(OutboundClientEvent::Inventory(ev));
                    }
                }
                if let Some(state) = self.combat.players.get_mut(player) {
                    state.combatant.dropped_items = drops;
                }
            }
        }
        for e in combatant_events {
            push_tick_event(&mut out, self, 0, OutboundClientEvent::Combat(e));
        }
        for e in death_transfers {
            push_tick_event(&mut out, self, 0, e);
        }

        self.events_emitted += out.len() as u64;
        out
    }

    /// Drains `ammo_spent` rounds from the container inventory linked to a
    /// turret structure (outer == turret object, or the container keyed by the
    /// turret object itself); a no-op when no linked container was hydrated
    /// (the turret's own `ammo` count, already decremented by `Turret::tick`,
    /// is then the authoritative round count).
    fn drain_turret_container_ammo(&mut self, world: &World, turret_sid: StructureId, ammo_spent: i32) -> Vec<InventoryClientEvent> {
        if ammo_spent <= 0 {
            return Vec::new();
        }
        let Some(turret_oid) = self.structure_world_ids.get(&turret_sid).copied() else {
            return Vec::new();
        };
        let is_tek = self
            .structures
            .turrets
            .get(&turret_sid)
            .is_some_and(|t| t.kind == TurretKind::Tek);
        let key = self
            .container_inventories
            .keys()
            .copied()
            .find(|k| *k == turret_oid || world.objects().outer_of(*k) == Some(turret_oid));
        let Some(key) = key else { return Vec::new() };
        let Some(inv) = self.container_inventories.get_mut(&key) else {
            return Vec::new();
        };
        let needle = if is_tek { "element" } else { "bullet" };
        let before = inv_snapshot(inv);
        let classes: Vec<String> = inv
            .inv
            .items
            .iter()
            .filter(|i| crate::cdo_compiler::name_has_token(&i.class_name, needle))
            .map(|i| i.class_name.clone())
            .collect();
        for cls in classes {
            inv.inv.remove_item_quantity(&cls, ammo_spent as u32);
        }
        inv_diff_events(&before, inv)
    }

    pub(super) fn grid_facts(&self) -> Vec<(StructureId, crate::cdo_compiler::CompiledStructureCdo, ark_gameplay::Vec3, Vec<StructureId>)> {
        // Snapshot structure facts first (borrows end before mutation writes).
        let cdos = crate::cdo_compiler::CdoRegistry::from_registered();
        self
            .structure_world
            .structures
            .iter()
            .map(|(id, s)| {
                (
                    *id,
                    cdos.compile_structure_or_fallback(&s.class_name),
                    s.location,
                    s.linked_structures.clone(),
                )
            })
            .collect()
    }

    pub(super) fn solve_electricity(&mut self, world: &World, slow_dt: f32, facts: &[(StructureId, crate::cdo_compiler::CompiledStructureCdo, ark_gameplay::Vec3, Vec<StructureId>)]) {
        // ---- Electrical ----
        let turret_ids: HashSet<StructureId> = self.structures.turrets.keys().copied().collect();
        let mut net = PowerNetwork::default();
        let mut gen_ids: HashSet<StructureId> = HashSet::new();
        for (sid, sfacts, loc, _) in facts {
            let name = &sfacts.class_name;
            let kind = match sfacts.kind {
                crate::cdo_compiler::StructureClassKind::ElectricalGenerator => {
                    let gk = if crate::cdo_compiler::name_has_token(name, "wind") {
                        GeneratorKind::Wind
                    } else if crate::cdo_compiler::name_has_token(name, "tek") {
                        GeneratorKind::Tek
                    } else {
                        GeneratorKind::Gasoline
                    };
                    gen_ids.insert(*sid);
                    PowerNodeKind::Generator(gk)
                }
                crate::cdo_compiler::StructureClassKind::ElectricalCable => PowerNodeKind::Cable,
                crate::cdo_compiler::StructureClassKind::ElectricalOutlet => PowerNodeKind::Outlet,
                _ if turret_ids.contains(sid)
                    || sfacts.requires_power
                    || crate::cdo_compiler::name_has_any_token(
                        name,
                        &["refrigerator", "fridge", "fabricator", "transmitter", "tekshield"],
                    ) =>
                {
                    PowerNodeKind::Consumer
                }
                _ => continue,
            };
            let mut node = PowerNode::new(kind, *loc);
            node.active = self.structures.activated.get(sid).copied().unwrap_or(false);
            if let PowerNodeKind::Generator(gk) = kind {
                let old = self.structures.power_network.nodes.get(sid);
                match gk {
                    GeneratorKind::Gasoline => {
                        let (fuel, linked) = self.linked_container_qty(world, *sid, "PrimalItemResource_Gasoline_C");
                        let previous = self.structures.generator_fuel_stacks.remove(sid);
                        if linked {
                            // RefreshFuelState checks item quantity even when the switch
                            // is off. Apply inventory deltas without resetting burn progress.
                            self.structures.generator_fuel_stacks.insert(*sid, fuel);
                            node.gasoline = match (old, previous) {
                                (Some(old), Some(prev)) => (old.gasoline + (i64::from(fuel) - i64::from(prev)) as f32).clamp(0.0, fuel as f32),
                                _ => fuel as f32,
                            };
                        } else {
                            let has_fuel = self.structure_world_ids.get(sid)
                                .and_then(|&oid| world.objects().get_bool(oid, world.names(), "bHasFuel"));
                            // Preserve the legacy standalone model only if the save
                            // provides neither an inventory nor an explicit dry state.
                            node.gasoline = if has_fuel == Some(false) || previous.is_some() {
                                0.0
                            } else {
                                old.map_or(1.0, |n| n.gasoline)
                            };
                        }
                    }
                    GeneratorKind::Tek => {
                        let (qty, linked) = self.linked_container_qty(world, *sid, "PrimalItemResource_Element_C");
                        node.tek_elements = qty;
                        if linked { self.structures.generator_fuel_stacks.insert(*sid, qty); }
                    }
                    GeneratorKind::Wind => {}
                }
            }
            net.nodes.insert(*sid, node);
        }
        let link_r2 = ark_gameplay::structures_full::OUTLET_RADIUS_CM.powi(2);
        let conductor_ids: Vec<StructureId> = net
            .nodes
            .iter()
            .filter(|(_, n)| matches!(n.kind, PowerNodeKind::Generator(_) | PowerNodeKind::Cable | PowerNodeKind::Outlet))
            .map(|(id, _)| *id)
            .collect();
        for a in &conductor_ids {
            for b in &conductor_ids {
                if a < b {
                    let (la, lb) = (net.nodes[a].location, net.nodes[b].location);
                    if la.dist_sq(lb) <= link_r2 {
                        net.link(*a, *b);
                    }
                }
            }
        }
        net.tick_fuel(slow_dt);
        let powered = net.refresh_power();
        self.structures.powered_structures = powered.clone();
        self.structures.power_network = net;
        self.inventory.power_active = powered.iter().any(|id| gen_ids.contains(id));
        for (sid, turret) in self.structures.turrets.iter_mut() {
            if matches!(turret.kind, TurretKind::Auto | TurretKind::Heavy) {
                turret.powered = powered.contains(sid);
            }
        }

        // Fridge containers preserve only while their structure is powered.
        let sid_by_oid: HashMap<ObjectId, StructureId> = self.structure_world_ids.iter().map(|(s, o)| (*o, *s)).collect();
        let fridge_keys: Vec<ObjectId> = self
            .container_inventories
            .keys()
            .copied()
            .filter(|k| {
                let soid = world.objects().outer_of(*k).unwrap_or(*k);
                sid_by_oid
                    .get(&soid)
                    .and_then(|sid| self.structure_world.structures.get(sid))
                    .is_some_and(|s| {
                        crate::cdo_compiler::name_has_any_token(&s.class_name, &["refrigerator", "fridge"])
                    })
            })
            .collect();
        for key in fridge_keys {
            let soid = world.objects().outer_of(key).unwrap_or(key);
            if let (Some(sid), Some(inv)) = (sid_by_oid.get(&soid).copied(), self.container_inventories.get_mut(&key)) {
                inv.inv.container_active = powered.contains(&sid);
            }
        }

        self.structures.generator_fuel_stacks.retain(|sid, _| gen_ids.contains(sid));
    }

    /// Rebuilds the electrical + water graphs from the live `StructureWorld`,
    /// drains generator fuel for `slow_dt`, re-solves both BFS propagates, and
    /// writes the results back (turret `powered`, fridge `container_active`,
    /// station `power_active`, crop growth). Linkage is distance-based
    /// (2500 cm electrical snap radius, 700 cm water snap) plus explicit
    /// `linked_structures` for water.
    fn solve_power_water_grids(&mut self, world: &mut World, slow_dt: f32) -> Vec<InventoryClientEvent> {
        let facts = self.grid_facts();
        self.solve_electricity(world, slow_dt, &facts);
        // ---- Water ----
        let greenhouse_locs: Vec<ark_gameplay::Vec3> = facts
            .iter()
            .filter(|(_, sfacts, _, _)| crate::cdo_compiler::name_has_token(&sfacts.class_name, "greenhouse"))
            .map(|(_, _, loc, _)| *loc)
            .collect();
        let mut wnet = WaterNetwork::default();
        for (sid, sfacts, loc, links) in &facts {
            let name = &sfacts.class_name;
            let kind = if crate::cdo_compiler::name_has_any_token(name, &["reservoir", "watertank"]) {
                WaterNodeKind::Reservoir
            } else if crate::cdo_compiler::name_has_token(name, "intake") {
                WaterNodeKind::Intake
            } else if crate::cdo_compiler::name_has_any_token(name, &["crop", "cropt"]) {
                WaterNodeKind::CropPlot
            } else if crate::cdo_compiler::name_has_any_token(name, &["tap", "sprinkler"]) {
                WaterNodeKind::Tap
            } else if crate::cdo_compiler::name_has_any_token(name, &["waterpipe", "pipe"]) {
                WaterNodeKind::Pipe
            } else {
                continue;
            };
            let mut node = WaterNode::new(kind, *loc);
            if let Some(old) = self.structures.water_network.nodes.get(sid) {
                node.stored_water = old.stored_water;
                node.growth = old.growth;
                node.fertilizer_secs = old.fertilizer_secs;
                node.planted_seed = old.planted_seed.clone();
                node.crop_phase = old.crop_phase;
                node.crop_phase_cache = old.crop_phase_cache;
                node.crop_fruit_cache = old.crop_fruit_cache;
                node.water_amount = old.water_amount;
                node.fertilizer_amount = old.fertilizer_amount;
                node.fertilizer_effectiveness = old.fertilizer_effectiveness;
                node.num_greenhouse = old.num_greenhouse;
                node.fruit_count = old.fruit_count;
            } else if kind == WaterNodeKind::Reservoir {
                node.stored_water = 100.0;
            }
            node.inside_greenhouse = crate::cdo_compiler::name_has_token(name, "greenhouse")
                || greenhouse_locs.iter().any(|g| g.dist_sq(*loc) <= GREENHOUSE_RADIUS_CM.powi(2));
            let _ = links;
            wnet.nodes.insert(*sid, node);
        }
        let wids: Vec<StructureId> = wnet.nodes.keys().copied().collect();
        let wr2 = WATER_LINK_RADIUS_CM.powi(2);
        let explicit: Vec<(StructureId, StructureId)> = facts
            .iter()
            .flat_map(|(id, _, _, links)| links.iter().filter(|l| wnet.nodes.contains_key(*l)).map(move |l| (*id, *l)))
            .collect();
        for a in &wids {
            for b in &wids {
                if a < b && wnet.nodes[a].location.dist_sq(wnet.nodes[b].location) <= wr2 {
                    wnet.link(*a, *b);
                }
            }
        }
        for (a, b) in explicit {
            wnet.link(a, b);
        }
        wnet.refresh_water();
        let crop_inv_events = self.tick_crops_live(world, slow_dt, &facts, &greenhouse_locs, &mut wnet);
        self.structures.watered_structures = wnet
            .nodes
            .iter()
            .filter(|(_, n)| n.irrigated)
            .map(|(id, _)| *id)
            .collect();
        self.structures.water_network = wnet;
        self.structures.grid_dirty = false;
        crop_inv_events
    }

    /// Stock crop-plot solve (`RefreshCrop` + `AreCropRequirementsMet`):
    /// syncs each plot's node from its container inventory + saved props
    /// (first solve only), refills water when irrigated, plants a seed when
    /// requirements are met (consuming one seed item), ticks
    /// [`WaterNetwork::tick_crops_stock`], applies fruit spawns + fertilizer
    /// drain to the container, and writes plot state back to world props.
    /// Returns inventory deltas for containers mutated by fruit/seed/
    /// fertilizer changes. Rain/water-volume gains and per-plot-class tick
    /// params beyond the shared C++ defaults are not modelled.
    fn tick_crops_live(
        &mut self,
        world: &mut World,
        slow_dt: f32,
        facts: &[(StructureId, crate::cdo_compiler::CompiledStructureCdo, ark_gameplay::Vec3, Vec<StructureId>)],
        greenhouse_locs: &[ark_gameplay::Vec3],
        wnet: &mut WaterNetwork,
    ) -> Vec<InventoryClientEvent> {
        let cdos = crate::cdo_compiler::CdoRegistry::from_registered();
        let crop_sids: Vec<StructureId> = wnet
            .nodes
            .iter()
            .filter(|(_, n)| n.kind == WaterNodeKind::CropPlot)
            .map(|(id, _)| *id)
            .collect();
        if crop_sids.is_empty() {
            return Vec::new();
        }
        let sfacts_by_sid: HashMap<StructureId, crate::cdo_compiler::CompiledStructureCdo> = facts
            .iter()
            .map(|(id, f, _, _)| (*id, f.clone()))
            .collect();

        let mut snapshots: HashMap<ObjectId, HashMap<u64, (String, u32)>> = HashMap::new();
        let snapshot_container = |snapshots: &mut HashMap<ObjectId, HashMap<u64, (String, u32)>>,
                                      containers: &HashMap<ObjectId, FullInventory>,
                                      key: ObjectId| {
            if let std::collections::hash_map::Entry::Vacant(e) = snapshots.entry(key)
                && let Some(inv) = containers.get(&key)
            {
                e.insert(inv_snapshot(inv));
            }
        };

        // Container key per plot sid (outer == plot object, or the plot itself).
        let container_key_for = |live: &Self, world: &World, sid: StructureId| -> Option<ObjectId> {
            let oid = live.structure_world_ids.get(&sid).copied()?;
            live.container_inventories
                .keys()
                .copied()
                .find(|k| *k == oid || world.objects().outer_of(*k) == Some(oid))
        };

        let is_fertilizer = |class: &str| -> bool {
            crate::cdo_compiler::name_has_any_token(
                class,
                &["fertilizer", "fertiliser", "compost", "dung", "feces"],
            )
        };
        let is_seed_name = |class: &str| crate::cdo_compiler::name_has_token(class, "seed");

        // --- Sync nodes from containers / saved props; plant when met. ---
        let mut fert_before: HashMap<StructureId, f32> = HashMap::new();
        for sid in &crop_sids {
            let sfacts = sfacts_by_sid.get(sid);
            let max_water = sfacts
                .and_then(|f| f.crop_max_water_amount)
                .filter(|v| *v > 0.0)
                .unwrap_or(500.0);
            let gain_rate = sfacts
                .and_then(|f| f.crop_gain_water_rate)
                .filter(|v| *v > 0.0)
                .unwrap_or(0.1);
            let max_greenhouse = sfacts
                .and_then(|f| f.crop_max_greenhouse_structures)
                .filter(|v| *v > 0)
                .unwrap_or(20);
            let Some(node) = wnet.nodes.get_mut(sid) else { continue };
            let loc = node.location;
            node.num_greenhouse =
                (greenhouse_locs.iter().filter(|g| g.dist_sq(loc) <= GREENHOUSE_RADIUS_CM.powi(2)).count() as u32)
                    .min(max_greenhouse.max(0) as u32);
            node.inside_greenhouse = node.num_greenhouse > 0;
            // Water refill while irrigated (stock: GainWaterRate * dt17, capped).
            if node.irrigated {
                node.water_amount = (node.water_amount + gain_rate * slow_dt * 1.67).min(max_water);
            }
            // First-solve hydration from saved props (old node had no crop state).
            let first_solve = node.planted_seed.is_none()
                && node.crop_phase == 0
                && node.crop_phase_cache == 0.0
                && node.water_amount == 0.0
                && node.fertilizer_amount == 0.0;
            let oid_opt = self.structure_world_ids.get(sid).copied();
            if first_solve
                && let Some(oid) = oid_opt
            {
                if let Some(w) = world.objects().get_f32(oid, world.names(), "WaterAmount") {
                    node.water_amount = w.clamp(0.0, max_water);
                }
                if let Some(p) = indexed_u8(world, oid, "CurrentCropPhase", 0) {
                    node.crop_phase = p;
                }
                if let Some(c) = world.objects().get_f32(oid, world.names(), "CropPhaseFertilizerCache") {
                    node.crop_phase_cache = c;
                }
                if let Some(c) = world.objects().get_f32(oid, world.names(), "CropFruitFertilizerCache") {
                    node.crop_fruit_cache = c;
                }
                if let Some(fa) = world.objects().get_i32(oid, world.names(), "FertilizerAmount") {
                    node.fertilizer_amount = fa.max(0) as f32;
                }
                if let Some(cls) = planted_crop_class(world, oid) {
                    node.planted_seed = Some(cls);
                }
                if let Some(ng) = indexed_u8(world, oid, "NumGreenHouseStructures", 0) {
                    node.num_greenhouse = u32::from(ng).min(max_greenhouse.max(0) as u32);
                }
                node.growth = node.crop_phase as f32 / 3.0;
            }
            // Container-driven sync: fertilizer pool + effectiveness, fruit
            // count, and seed planting. Snapshot before any mutation.
            let key = container_key_for(self, world, *sid);
            if let Some(key) = key {
                snapshot_container(&mut snapshots, &self.container_inventories, key);
                let inv = self.container_inventories.get_mut(&key).expect("container present");
                // Fertilizer: seed the pool from item durability when empty.
                let mut fert_total = 0.0f32;
                let mut effectiveness = 1.0f32;
                for item in &inv.inv.items {
                    if is_fertilizer(&item.class_name) {
                        fert_total += if item.durability > 0.0 { item.durability } else { item.quantity as f32 };
                        if effectiveness == 1.0
                            && let Some(m) = cdos
                                .compile_item_or_fallback(&item.class_name)
                                .fertilizer_effectiveness_multiplier
                                .filter(|v| *v > 0.0)
                        {
                            effectiveness = m;
                        }
                    }
                }
                if node.fertilizer_amount <= 0.0 && fert_total > 0.0 {
                    node.fertilizer_amount = fert_total;
                }
                node.fertilizer_effectiveness = effectiveness;
                // Fruit count reflects items actually in the plot.
                if node.planted_seed.is_some()
                    && let Some(seed_params) = crop_seed_params(&cdos, &crate::cdo_compiler::name_has_token, node.planted_seed.as_deref().unwrap_or(""))
                    && !seed_params.fruit_items.is_empty()
                {
                    let fruits: HashSet<String> = seed_params.fruit_items.iter().map(|(c, _)| c.clone()).collect();
                    node.fruit_count = inv
                        .inv
                        .items
                        .iter()
                        .filter(|i| fruits.contains(&i.class_name))
                        .map(|i| i.quantity)
                        .sum();
                }
                // Planting: AreCropRequirementsMet (water > 0, fertilized,
                // seeded) — consume one seed item.
                if node.planted_seed.is_none()
                    && node.water_amount > 0.0
                    && node.fertilizer_amount > 0.0
                {
                    let seed_class = inv
                        .inv
                        .items
                        .iter()
                        .find(|i| {
                            is_seed_name(&i.class_name)
                                || cdos
                                    .compile_item_or_fallback(&i.class_name)
                                    .crop_phase_thresholds
                                    .is_some()
                        })
                        .map(|i| i.class_name.clone());
                    if let Some(seed_class) = seed_class {
                        inv.inv.remove_item_quantity(&seed_class, 1);
                        node.planted_seed = Some(seed_class);
                        node.crop_phase = 0;
                        node.crop_phase_cache = 0.0;
                        node.crop_fruit_cache = 0.0;
                        node.fruit_count = 0;
                    }
                }
            }
            fert_before.insert(*sid, node.fertilizer_amount);
        }

        // --- Stock tick. ---
        let mut params = CropPlotTickParams::default();
        if let Some(f) = crop_sids.iter().find_map(|sid| sfacts_by_sid.get(sid)) {
            if let Some(v) = f.crop_max_water_amount.filter(|v| *v > 0.0) { params.max_water_amount = v; }
            if let Some(v) = f.crop_fertilizer_consumption_rate_multiplier.filter(|v| *v >= 0.0) {
                params.fertilizer_consumption_rate_multiplier = v;
            }
            if let Some(v) = f.crop_max_greenhouse_structures.filter(|v| *v > 0) { params.max_greenhouse_structures = v; }
            if let Some(v) = f.crop_max_greenhouse_growth_multiplier.filter(|v| *v > 0.0) {
                params.max_greenhouse_growth_multiplier = v;
            }
            if let Some(v) = f.crop_max_fruits_multiplier.filter(|v| *v > 0.0) { params.crop_max_fruits_multiplier = v; }
            if let Some(v) = f.crop_gain_water_rate.filter(|v| *v > 0.0) { params.gain_water_rate = v; }
        }
        params.crop_growth_speed_multiplier = if self.structures.crop_growth_speed_multiplier > 0.0 {
            self.structures.crop_growth_speed_multiplier
        } else {
            1.0
        };
        params.crop_decay_speed_multiplier = if self.structures.crop_decay_speed_multiplier > 0.0 {
            self.structures.crop_decay_speed_multiplier
        } else {
            1.0
        };
        let mut fruit_rng = ark_gameplay::DeterministicRng::new(0xC20F_5EED ^ (slow_dt.to_bits() as u64));
        let events = wnet.tick_crops_stock(
            slow_dt,
            &params,
            &|seed: &str| crop_seed_params(&cdos, &crate::cdo_compiler::name_has_token, seed),
            &mut |items: &[(String, f32)]| {
                if items.is_empty() {
                    return None;
                }
                let total: f32 = items.iter().map(|(_, w)| w.max(0.0)).sum();
                if total <= 0.0 {
                    return items.first().map(|(c, _)| c.clone());
                }
                let mut roll = fruit_rng.next_f32() * total;
                for (cls, w) in items {
                    roll -= w.max(0.0);
                    if roll <= 0.0 {
                        return Some(cls.clone());
                    }
                }
                items.last().map(|(c, _)| c.clone())
            },
        );

        // --- Apply events: fruit into containers, fertilizer drain sync. ---
        for ev in &events {
            if let CropEvent::FruitSpawned { structure_id, item } = ev
                && let Some(key) = container_key_for(self, world, *structure_id)
            {
                snapshot_container(&mut snapshots, &self.container_inventories, key);
                if let Some(inv) = self.container_inventories.get_mut(&key) {
                    let mut fruit = PrimalItem::resource(0, item.clone(), 1, 100, 0.5);
                    fruit.max_stack = 100;
                    inv.inv.add_item(fruit, 1.0);
                }
            }
        }
        for sid in &crop_sids {
            let Some(node) = wnet.nodes.get(sid) else { continue };
            let drained = (fert_before.get(sid).copied().unwrap_or(0.0) - node.fertilizer_amount).max(0.0);
            if drained <= 0.0 {
                continue;
            }
            if let Some(key) = container_key_for(self, world, *sid) {
                snapshot_container(&mut snapshots, &self.container_inventories, key);
                if let Some(inv) = self.container_inventories.get_mut(&key) {
                    let mut left = drained;
                    let mut idx = 0;
                    while idx < inv.inv.items.len() && left > 0.0 {
                        if is_fertilizer(&inv.inv.items[idx].class_name) {
                            let avail = if inv.inv.items[idx].durability > 0.0 {
                                inv.inv.items[idx].durability
                            } else {
                                inv.inv.items[idx].quantity as f32
                            };
                            let take = avail.min(left);
                            left -= take;
                            if inv.inv.items[idx].durability > 0.0 {
                                inv.inv.items[idx].durability -= take;
                                if inv.inv.items[idx].durability <= 0.0 {
                                    inv.inv.items.remove(idx);
                                    continue;
                                }
                            } else {
                                inv.inv.items[idx].quantity = inv.inv.items[idx].quantity.saturating_sub(take.ceil() as u32);
                                if inv.inv.items[idx].quantity == 0 {
                                    inv.inv.items.remove(idx);
                                    continue;
                                }
                            }
                        }
                        idx += 1;
                    }
                }
            }
        }

        // --- Write back plot state to world props. ---
        for sid in &crop_sids {
            let Some(oid) = self.structure_world_ids.get(sid).copied() else { continue };
            let Some(node) = wnet.nodes.get(sid) else { continue };
            set_f32(world, oid, "WaterAmount", node.water_amount);
            set_u8(world, oid, "CurrentCropPhase", node.crop_phase);
            set_bool(world, oid, "bIsWatered", node.water_amount > 0.0);
            set_bool(world, oid, "bIsSeeded", node.planted_seed.is_some());
            set_bool(world, oid, "bIsFertilized", node.fertilizer_amount > 0.0);
            set_i32(world, oid, "FertilizerAmount", node.fertilizer_amount.round() as i32);
            set_f32(world, oid, "CropPhaseFertilizerCache", node.crop_phase_cache);
            set_f32(world, oid, "CropFruitFertilizerCache", node.crop_fruit_cache);
            set_u8(world, oid, "NumGreenHouseStructures", node.num_greenhouse.min(u8::MAX as u32) as u8);
        }

        // --- Inventory deltas for mutated containers. ---
        let mut out_events = Vec::new();
        for (key, before) in &snapshots {
            if let Some(inv) = self.container_inventories.get(key) {
                out_events.extend(inv_diff_events(before, inv));
            }
        }
        out_events
    }

    fn linked_container_qty(&self, world: &World, sid: StructureId, template: &str) -> (u32, bool) {
        let Some(&owner) = self.structure_world_ids.get(&sid) else { return (0, false) };
        let explicit = world.objects().get_obj_ref(owner, world.names(), "MyInventoryComponent");
        let inv = if explicit.is_some() {
            // An unresolved saved inventory must not supply a synthetic tank.
            crate::net_bridge::find_actor_inventory_subobject(world, owner)
                .and_then(|(id, _, _)| self.container_inventories.get(&id))
        } else {
            let mut candidates = self.container_inventories.iter()
                .filter(|(id, _)| **id == owner || world.objects().outer_of(**id) == Some(owner));
            let Some((_, inv)) = candidates.next() else { return (0, false) };
            if candidates.next().is_some() { return (0, true); }
            Some(inv)
        };
        // BaseFuelBurner_GasOnly names the exact gasoline template. A
        // blueprint, engram or similarly named resource cannot supply fuel.
        let Some(inv) = inv else { return (0, true) };
        let qty = inv.inv.items.iter()
            .filter(|i| !i.is_blueprint && !i.is_engram && i.class_name.eq_ignore_ascii_case(template))
            .fold(0u32, |total, item| total.saturating_add(item.quantity));
        (qty, true)
    }
}

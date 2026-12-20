use super::*;

impl GameplayWorld {
    /// Initializes cooked `ASupplyCrateSpawningVolume` and `ANPCZoneManager` schedules from
    /// the current `world` state, adopting every already-saved supply/artifact
    /// crate into its nearest matching volume (Stage 147-B) so volumes never
    /// double-spawn a fresh set on each boot/handover — saved `SupplyCrate_*`
    /// actors used to be left unmanaged while every volume spawned anew.
    pub fn init_cooked_world_spawners(
        &mut self,
        world: &World,
        crate_volumes: Vec<SupplyCrateVolumeSpec>,
        npc_zones: Vec<CookedNpcZoneSpec>,
    ) {
        let now = world.clock().world_time_seconds();

        // Collect existing supply/artifact crate actors already saved in
        // `world`, with the family (artifact vs supply) each volume matches.
        // `(id, location, class_name, is_artifact_class)`
        let mut existing_crates: Vec<(ObjectId, [f32; 3], String, bool)> = Vec::new();
        let mut existing_bees = 0u32;
        // Never blanket-reset the day clock here: `hydrate_from_world` already adopted
        // the saved `ShooterGameState` `DayNumber`/`DayTime`, and boot calls this AFTER
        // hydration. Prefer the saved game-state clock; only fall back to the
        // `DayCycleManager` `CurrentTime` when no game state was hydrated.
        let pre_init_day_time = self.day_time_s;
        let pre_init_day_number = self.day_number;
        self.adopt_saved_day_clock(world);
        let adopted_from_game_state = self.day_time_s != pre_init_day_time
            || self.day_number != pre_init_day_number
            || {
                // `adopt_saved_day_clock` also fires when the saved clock happens to
                // equal the current one: detect any saved game state directly.
                let mut found = false;
                for id in world.objects().iter_ids() {
                    if world.objects().is_active(id)
                        && world
                            .objects()
                            .class_of(id)
                            .is_some_and(|c| world.names().resolve(c).eq_ignore_ascii_case("ShooterGameState"))
                    {
                        found = true;
                        break;
                    }
                }
                found
            };
        // Classification depends on the class alone, while positions and
        // day-cycle values are still read from each saved actor in order.
        let mut roles = HashMap::new();
        for id in world.objects().iter_ids() {
            if !world.objects().is_active(id) {
                continue;
            }
            let Some(cls_ref) = world.objects().class_of(id) else {
                continue;
            };
            let (cls, day_cycle, supply, artifact, bee) = roles.entry(cls_ref).or_insert_with(|| {
                let cls = world.names().resolve(cls_ref);
                let role = |name| crate::cdo_compiler::name_has_token(&cls, name);
                let flags = (role("daycycle"), role("supplycrate"), role("artifactcrate"), role("bee_queen"));
                (cls, flags.0, flags.1, flags.2, flags.3)
            });
            if *day_cycle && !adopted_from_game_state
                && let Some(ct) = world.objects().get_f32(id, world.names(), "CurrentTime")
                && ct.is_finite() && ct >= 0.0
            {
                self.set_day_time(f64::from(ct) % 86_400.0);
            } else if (*supply || *artifact)
                && let Some(loc) = world.objects().location_of(id)
            {
                existing_crates.push((id, [loc[0], loc[1], loc[2]], cls.clone(), *artifact));
            } else if *bee {
                existing_bees += 1;
            }
        }

        self.crate_volumes.clear();
        self.active_crates.clear();
        let mut assigned_crates: HashSet<ObjectId> = HashSet::new();
        let mut adopted_crates: Vec<ActiveSupplyCrate> = Vec::new();
        for (vol_idx, spec) in crate_volumes.into_iter().enumerate() {
            let mut active_ids = Vec::new();
            // Adopt saved crates of this volume's family (artifact volumes
            // take artifact crates, supply volumes take supply crates),
            // preferring exact cooked-class matches, nearest first, up to
            // the volume cap — so satisfied volumes spawn nothing new.
            if spec.max_num_crates > 0 {
                let mut candidates: Vec<(bool, f64, ObjectId, [f32; 3])> = Vec::new();
                for &(cid, cloc, ref ccls, is_artifact_cls) in &existing_crates {
                    if assigned_crates.contains(&cid) || is_artifact_cls != spec.is_artifact {
                        continue;
                    }
                    let d2 = spec
                        .spawn_points
                        .iter()
                        .map(|p| {
                            let dx = f64::from(p[0] - cloc[0]);
                            let dy = f64::from(p[1] - cloc[1]);
                            let dz = f64::from(p[2] - cloc[2]);
                            dx * dx + dy * dy + dz * dz
                        })
                        .fold(f64::INFINITY, f64::min);
                    let class_match = spec.crate_classes.iter().any(|c| c.eq_ignore_ascii_case(ccls));
                    candidates.push((class_match, d2, cid, cloc));
                }
                candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)));
                let is_orbital_drop = spec.is_orbital_drop();
                for &(_, _, cid, cloc) in candidates.iter().take(spec.max_num_crates as usize) {
                    assigned_crates.insert(cid);
                    active_ids.push(cid);
                    // Register in `active_crates` with its remaining ground
                    // lifetime (descent already past for saved crates, so
                    // ticking never teleports a landed crate back skyward)
                    // so expired crates clean up through the normal path.
                    let lifetime_s = if spec.instantaneous || is_orbital_drop {
                        spec.interval_min.max(1_800.0)
                    } else {
                        CRATE_MATINEE_DURATION_SECS + CRATE_DESPAWN_AFTER_LAND_SECS
                    };
                    let elapsed_s = if is_orbital_drop && !spec.instantaneous {
                        ORBITAL_DROP_FALL_SECS + 1.0
                    } else if !spec.instantaneous {
                        CRATE_MATINEE_DURATION_SECS
                    } else {
                        0.0
                    };
                    adopted_crates.push(ActiveSupplyCrate {
                        id: cid,
                        volume_idx: vol_idx,
                        ground_xy: [cloc[0], cloc[1]],
                        ground_z: cloc[2],
                        instantaneous: spec.instantaneous,
                        is_orbital_drop,
                        elapsed_s,
                        lifetime_s,
                    });
                }
            }
            let d_min = spec.delay_first_min.max(0.5);
            let d_max = spec.delay_first_max.max(d_min);
            let delay = if (d_max - d_min).abs() < 1e-3 {
                d_min
            } else {
                d_min + self.rng.next_f32() * (d_max - d_min)
            };
            // `ASupplyCrateSpawningVolume::CheckForSupplyCrateStart` (`140ff17b0`) retries on
            // next tick until `AGameMode::HasLoadedSaveGame()` is true after sublevel `BeginPlay`
            // (~3.5 s post-load on sky-drop sublevels; 0 s for instantaneous cave/ocean/space crates).
            let post_load_gate = if spec.instantaneous { 0.0 } else { 3.5 };
            self.crate_volumes.push(SupplyCrateVolumeRuntime {
                spec,
                next_spawn_world_time: now + post_load_gate + f64::from(delay),
                active_crate_ids: active_ids,
            });
        }
        self.active_crates.extend(adopted_crates);

        self.cooked_npc_zones.clear();
        // DEAD-END: round-robin alone with radius-estimated deficits yielded 60.77 vs 7.45 births/min (+211 dinos). Verify zone membership first.
        self.next_non_bee_refill_world_time = now + 82.0;
        self.death_reconcile_accum_s = 0.0;
        let mut general_idx = 0usize;
        for spec in npc_zones {
            if spec.is_bee_zone {
                // Stock ARK `BeeZoneManager`s on TheIsland (`bForceInEditor=false`) perform
                // Wave 1 ~45.5 s after save load and Wave 2 ~32.5 s later (`ukma6c` / `4fws42` exact).
                // High-interval editor BeeZoneManagers (e.g. Gen2 `PGS_Dinos`, `10000 s`) honor
                // their real cooked `TheIncreaseNPCInterval` instead of firing spurious route waves.
                let initial_delay = if spec.increase_interval_min >= 1_000.0 {
                    f64::from(spec.increase_interval_min)
                } else if existing_bees == 0 {
                    45.2 + f64::from(self.rng.next_f32() * 1.6)
                } else {
                    32.5
                };
                self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                    spec,
                    active_count: existing_bees,
                    next_spawn_world_time: now + initial_delay,
                    combat_deficit: 0,
                });
            } else {
                // Keep all cooked non-bee `ANPCZoneManager`s so combat deaths during route wake
                // refill their nearest zone even when the zone started full at boot.
                let has_real_loc = spec.location[0].abs() > 1.0
                    || spec.location[1].abs() > 1.0
                    || spec.location[2].abs() > 1.0;
                let current = if has_real_loc {
                    let nearby = world.objects().query_radius(spec.location, 20_000.0);
                    let mut c = 0u32;
                    for id in nearby {
                        if self.dino_stubs.get(&id).is_some_and(|d| !d.is_tamed) {
                            c += 1;
                        }
                    }
                    c
                } else {
                    spec.min_desired_npc
                };
                let deficit = spec.min_desired_npc.saturating_sub(current);
                if has_real_loc && deficit > 0 && spec.increase_interval_min < 300.0 {
                    let base_iv = spec.increase_interval_min.clamp(20.0, 90.0);
                    let stagger = ((general_idx % 32) as f64) * 9.0
                        + f64::from(self.rng.next_f32() * 12.0);
                    general_idx += 1;
                    self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                        spec,
                        active_count: current,
                        next_spawn_world_time: now + f64::from(base_iv) + stagger,
                        combat_deficit: 0,
                    });
                } else {
                    let cap = spec.min_desired_npc;
                    self.cooked_npc_zones.push(CookedNpcZoneRuntime {
                        spec,
                        active_count: cap,
                        next_spawn_world_time: f64::INFINITY,
                        combat_deficit: 0,
                    });
                }
            }
        }
    }

    /// Steps real cooked `ASupplyCrateSpawningVolume` spawns/matinee descents/despawns and
    /// `ANPCZoneManager` wild refills (including wild `Bee_Queen_Character_BP_C` + `BeeHive_C`).
    pub fn tick_world_spawners_and_crates(
        &mut self,
        world: &mut World,
        physics: &PhysicsWorld,
        dt: f32,
    ) -> WorldSpawnEvents {
        self.tick_friendly_range(world);
        let mut events = WorldSpawnEvents::default();
        let now = world.clock().world_time_seconds();
        let moved = self.sync_day_time_aliases();
        if let Some(clock) = &mut self.day_cycle_clock {
            if moved {
                clock.seek(self.day_time_s as f32);
            }
            let delta = world.clock().delta_seconds();
            if delta > 0.0 {
                let (time, new_day) = clock.advance(delta, &self.rules.game_state_config);
                self.day_number = self.day_number.saturating_add(i32::from(new_day));
                self.set_day_time(time);
            }
        } else {
            // Retain the previous clock for worlds without a supported cooked native track.
            let advanced = self.day_time_s + f64::from(dt.max(0.0)) * 28.8;
            let wraps = (advanced / 86_400.0).floor();
            if wraps > 0.0 && wraps.is_finite() {
                self.day_number = self.day_number.saturating_add(wraps as i32);
            }
            self.set_day_time(advanced.rem_euclid(86_400.0));
        }
        // Seeded weather cycle driving `DayCycleManager::bIsRaining`: roll a new
        // rain/clear episode every 300-1200 s of world time (~35% rain), matching
        // stock's dynamic (never constant) replication of the flag.
        if now >= self.next_weather_change_world_time {
            self.is_raining = self.rng.next_f32() < 0.35;
            self.next_weather_change_world_time =
                now + 300.0 + f64::from(self.rng.next_f32()) * 900.0;
        }
        let aberration_surface_burning = (19_800.0..63_000.0).contains(&self.day_time_s);

        // 1. Advance active crates along cooked `InterpDataTest` descent spline & handle despawns.
        let mut despawned_indices: Vec<usize> = Vec::new();
        for (i, c) in self.active_crates.iter_mut().enumerate() {
            if !world.objects().is_active(c.id) {
                despawned_indices.push(i);
                continue;
            }
            c.elapsed_s += dt;
            if c.is_orbital_drop {
                if c.elapsed_s <= ORBITAL_DROP_FALL_SECS + dt {
                    let rem = (ORBITAL_DROP_START_Z_OFFSET - c.elapsed_s * ORBITAL_DROP_FALL_SPEED_CM_S)
                        .max(0.0);
                    let z = c.ground_z + rem;
                    let _ = world
                        .objects_mut()
                        .set_location(c.id, [c.ground_xy[0], c.ground_xy[1], z, 0.0, 0.0, 0.0]);
                }
            } else if !c.instantaneous && c.elapsed_s <= CRATE_MATINEE_DURATION_SECS + dt {
                let z = c.ground_z + crate_matinee_z_offset(c.elapsed_s);
                let _ = world
                    .objects_mut()
                    .set_location(c.id, [c.ground_xy[0], c.ground_xy[1], z, 0.0, 0.0, 0.0]);
            }
            if c.elapsed_s >= c.lifetime_s {
                world.destroy(c.id);
                events.despawned_crates += 1;
                despawned_indices.push(i);
            }
        }
        if !despawned_indices.is_empty() {
            for idx in despawned_indices.into_iter().rev() {
                let removed = self.active_crates.swap_remove(idx);
                if let Some(vol) = self.crate_volumes.get_mut(removed.volume_idx) {
                    vol.active_crate_ids.retain(|&id| id != removed.id);
                    let iv_min = vol.spec.interval_min.max(30.0);
                    let iv_max = vol.spec.interval_max.max(iv_min);
                    // `ASupplyCrateSpawningVolume::OnCrateDestroyed` (`140ff0c30` / line 3023)
                    // schedules `rand_range(Interval, MaxInterval) * 0.33`.
                    let iv = (iv_min + self.rng.next_f32() * (iv_max - iv_min)) * 0.33;
                    vol.next_spawn_world_time = vol.next_spawn_world_time.max(now + f64::from(iv));
                }
            }
            world.flush_pending_kill();
        }

        // 2. Check each `ASupplyCrateSpawningVolume` for scheduled crate spawns.
        for vi in 0..self.crate_volumes.len() {
            let vol = &mut self.crate_volumes[vi];
            vol.active_crate_ids
                .retain(|&id| world.objects().is_active(id));
            if vol.spec.max_num_crates == 0
                || (vol.active_crate_ids.len() as u32) >= vol.spec.max_num_crates
                || now < vol.next_spawn_world_time
            {
                continue;
            }
            // `ASupplyCrateSpawningVolume.c:532`: `ADayCycleManager::BPAllowSpawningCrate` blocks
            // Aberration surface drops during burning daylight and retries in 2.0..4.5 s.
            if aberration_surface_burning && vol.spec.is_aberration_surface_drop() {
                vol.next_spawn_world_time = now + 2.0 + f64::from(self.rng.next_f32() * 2.5);
                continue;
            }
            let pt = if vol.spec.spawn_points.is_empty() {
                [0.0, 0.0, 500.0]
            } else {
                let pick = (self.rng.next_u64() as usize) % vol.spec.spawn_points.len();
                vol.spec.spawn_points[pick]
            };
            let crate_cls = if vol.spec.crate_classes.is_empty() {
                if vol.spec.instantaneous {
                    "SupplyCrate_Cave_QualityTier1_C".to_string()
                } else {
                    "SupplyCrate_Level03_C".to_string()
                }
            } else {
                let pick = (self.rng.next_u64() as usize) % vol.spec.crate_classes.len();
                vol.spec.crate_classes[pick].clone()
            };
            let ground_z = if vol.spec.instantaneous {
                pt[2]
            } else {
                // Ground trace via cooked PhysX BVH (falling back to cooked spawn point Z).
                physics
                    .line_trace(
                        MoveVec3::new(pt[0], pt[1], pt[2] + 5_000.0),
                        MoveVec3::new(pt[0], pt[1], pt[2] - 50_000.0),
                    )
                    .map(|h| h.impact_point.z)
                    .unwrap_or(pt[2])
            };
            let is_orbital_drop = vol.spec.is_orbital_drop();
            let start_z = if vol.spec.instantaneous {
                ground_z
            } else if is_orbital_drop {
                ground_z + ORBITAL_DROP_START_Z_OFFSET
            } else {
                ground_z + CRATE_MATINEE_Z_CURVE[0].1
            };
            let crate_id = world.spawn_actor(&crate_cls, [pt[0], pt[1], start_z, 0.0, 0.0, 0.0]);
            let lifetime_s = if vol.spec.instantaneous || is_orbital_drop {
                vol.spec.interval_min.max(1_800.0)
            } else {
                CRATE_MATINEE_DURATION_SECS + CRATE_DESPAWN_AFTER_LAND_SECS
            };
            vol.active_crate_ids.push(crate_id);
            let iv_min = vol.spec.interval_min.max(30.0);
            let iv_max = vol.spec.interval_max.max(iv_min);
            // `ASupplyCrateSpawningVolume::CheckCrateSpawn` (`140ff1c80` / line 1041) multiplies
            // the subsequent crate interval by `0.33` while `MyCrates.Num() < MaxNumCrates`.
            let iv = if is_orbital_drop {
                iv_min + self.rng.next_f32() * (iv_max - iv_min)
            } else {
                (iv_min + self.rng.next_f32() * (iv_max - iv_min)) * 0.33
            };
            vol.next_spawn_world_time = now + f64::from(iv);

            self.active_crates.push(ActiveSupplyCrate {
                id: crate_id,
                volume_idx: vi,
                ground_xy: [pt[0], pt[1]],
                ground_z,
                instantaneous: vol.spec.instantaneous,
                is_orbital_drop,
                elapsed_s: 0.0,
                lifetime_s,
            });
            events.spawned_crates.push(crate_id);
        }

        // 2b. Reconcile dead wild dinos (e.g. from awake wild predator-prey combat) against
        // cooked `ANPCZoneManager`s once per simulated second so zone deficits trigger real refills.
        self.death_reconcile_accum_s += dt;
        if self.death_reconcile_accum_s >= 1.0 && !self.cooked_npc_zones.is_empty() {
            self.death_reconcile_accum_s = 0.0;
            let mut dead_wild: Vec<(ObjectId, [f32; 3])> = Vec::new();
            for (&did, stub) in &self.dino_stubs {
                if !stub.is_tamed && !world.objects().is_active(did) {
                    dead_wild.push((did, stub.pos));
                }
            }
            for (did, dpos) in dead_wild {
                self.dino_stubs.remove(&did);
                self.active_dinos.remove(&did);
                // Attribute the death to the nearest non-bee `ANPCZoneManager` (falling back to
                // any non-bee zone if no zone had a resolved non-zero center).
                let mut best_zi: Option<(usize, f64)> = None;
                let mut fallback_zi: Option<usize> = None;
                for (zi, z) in self.cooked_npc_zones.iter().enumerate() {
                    if z.spec.is_bee_zone || z.spec.min_desired_npc == 0 {
                        continue;
                    }
                    if fallback_zi.is_none() {
                        fallback_zi = Some(zi);
                    }
                    let zl = z.spec.location;
                    if zl[0].abs() <= 1.0 && zl[1].abs() <= 1.0 && zl[2].abs() <= 1.0 {
                        continue;
                    }
                    let dx = f64::from(zl[0] - dpos[0]);
                    let dy = f64::from(zl[1] - dpos[1]);
                    let dz = f64::from(zl[2] - dpos[2]);
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if best_zi.is_none_or(|(_, bd2)| d2 < bd2) {
                        best_zi = Some((zi, d2));
                    }
                }
                let chosen = best_zi.map(|(zi, _)| zi).or(fallback_zi);
                if let Some(zi) = chosen {
                    let z = &mut self.cooked_npc_zones[zi];
                    if z.spec.location[0].abs() <= 1.0
                        && z.spec.location[1].abs() <= 1.0
                        && z.spec.location[2].abs() <= 1.0
                    {
                        z.spec.location = dpos;
                    }
                    z.active_count = z
                        .active_count
                        .min(z.spec.min_desired_npc)
                        .saturating_sub(1);
                    z.combat_deficit = z.combat_deficit.saturating_add(1);
                    // `ANPCZoneManager` constructor (`ANPCZoneManager.c:53`): `TheIncreaseNPCInterval = 45.0`
                    // ticks continuously per zone, so remaining phase after a kill is `Uniform(0, 45 s)`
                    // (mean ~22.5 s) rather than a fresh full-interval wait.
                    let iv_min = z.spec.increase_interval_min.clamp(8.0, 22.0);
                    let iv_max = z.spec.increase_interval_max.clamp(iv_min + 8.0, 38.0);
                    let delay = f64::from(iv_min + self.rng.next_f32() * (iv_max - iv_min));
                    if !z.next_spawn_world_time.is_finite()
                        || z.next_spawn_world_time > now + delay
                    {
                        z.next_spawn_world_time = now + delay;
                    }
                }
            }
        }

        // 2c. Real cooked PhysX `UCharacterMovementComponent::FindFloor` +
        // `UShooterCharacterMovement::ResolvePenetrationImpl` (`140bbc2b0`, line 4042):
        // Awake moving wild land dinos hug walkable terrain (`normal.z >= 0.71`); if a wild
        // land dino's core capsule starts penetrating solid static geometry and still overlaps
        // after an upward depenetration step for > 10 checks (`BadFloorPenetrationCount > 10`),
        // destroy it and publish `OpenArkStuckTotal` on the live viewer controller.
        self.floor_check_accum_s += dt;
        if self.floor_check_accum_s >= 0.10 && physics.scene.body_count() > 0 {
            let step_floor_dt = self.floor_check_accum_s;
            self.floor_check_accum_s = 0.0;
            if let Some((ctrl_id, pawn_id)) = self.stand_in_viewer
                && (!world.objects().is_active(ctrl_id) || !world.objects().is_active(pawn_id))
            {
                self.stand_in_viewer = None;
            }
            if self.stand_in_viewer.is_none() {
                self.viewer_scan_accum_s += step_floor_dt;
                if self.viewer_scan_accum_s >= 1.0 {
                    self.viewer_scan_accum_s = 0.0;
                    let mut found_ctrl = None;
                    let mut found_pawn = None;
                    for id in world.objects().iter_ids() {
                        if !world.objects().is_active(id) {
                            continue;
                        }
                        let Some(cls_ref) = world.objects().class_of(id) else {
                            continue;
                        };
                        let cls = world.names().resolve(cls_ref);
                        if cls == "ShooterPlayerController" || cls == "ShooterPlayerController_C" {
                            found_ctrl = Some(id);
                        } else if cls == "PlayerPawnTest_Male_C" {
                            found_pawn = Some(id);
                        }
                        if found_ctrl.is_some() && found_pawn.is_some() {
                            break;
                        }
                    }
                    if let (Some(c), Some(p)) = (found_ctrl, found_pawn) {
                        self.stand_in_viewer = Some((c, p));
                    }
                }
            }
            if let Some((ctrl_id, pawn_id)) = self.stand_in_viewer
                && let Some(ploc) = world.objects().location_of(pawn_id)
            {
                let viewer_pos = [ploc[0], ploc[1], ploc[2]];
                let nearby = world.objects().query_radius(viewer_pos, 26_000.0);
                // Only run floor-penetration checks when wild AI is actively simulating movement
                // (zero triggers when wild AI is frozen via `--freeze-wild`).
                let mut any_wild_moved = false;
                for &did in &nearby {
                    let Some(stub) = self.dino_stubs.get(&did) else {
                        continue;
                    };
                    if !stub.is_land_walker || !world.objects().is_active(did) {
                        continue;
                    }
                    if let Some(loc) = world.objects().location_of(did) {
                        let dx = loc[0] - stub.pos[0];
                        let dy = loc[1] - stub.pos[1];
                        if dx * dx + dy * dy > 0.01 {
                            any_wild_moved = true;
                            break;
                        }
                    }
                }
                if any_wild_moved {
                    let ground_filter = PhysQueryFilter::by_channel(CollisionChannel::GroundTrace);
                    let mut stuck_destroyed: Vec<ObjectId> = Vec::new();
                    let mut z_updates: Vec<(ObjectId, [f32; 6])> = Vec::new();
                    for did in nearby {
                        let Some(stub) = self.dino_stubs.get_mut(&did) else {
                            continue;
                        };
                        if !stub.is_land_walker || !world.objects().is_active(did) {
                            continue;
                        }
                        let Some(mut loc) = world.objects().location_of(did) else {
                            continue;
                        };
                        // `UCharacterMovementComponent::TickComponent` only runs on awake (non-stasised)
                        // dinos inside `24_000 * StasisRangeMultiplier`; skip stasised dinos in the
                        // outer `26_000 cm` query shell.
                        let vx = loc[0] - viewer_pos[0];
                        let vy = loc[1] - viewer_pos[1];
                        let vz = loc[2] - viewer_pos[2];
                        let max_r = 24_000.0 * stub.stasis_mult;
                        if vx * vx + vy * vy + vz * vz > max_r * max_r {
                            continue;
                        }
                        let prev_pos = stub.pos;
                        // `UCharacterMovementComponent::FindFloor` (`UCharacterMovementComponent.c:17710-17729`):
                        // Before a dino has ever established valid walkable ground (`ground_clearance_z.is_none()`),
                        // check its elevated core capsule (`loc[2] + 20 cm`, r=28, hh=28) against cooked PhysX
                        // geometry so dinos loaded buried inside multi-layer cave rocks/walls (e.g. Aberration)
                        // increment `BadFloorPenetrationCount` (`> 10` destroys) even when a vertical ray exits
                        // into a cavern floor below. Once clear air is established (`ground_clearance_z.is_some()`),
                        // horizontal wall clips are blocked at `prev_pos` (`PhysWalking`) instead of destroying.
                        if stub.ground_clearance_z.is_none() {
                            let core_embedded = physics
                                .scene
                                .overlap_capsule(
                                    PhysVec3::new(loc[0], loc[1], loc[2] + 20.0),
                                    28.0,
                                    28.0,
                                    PhysQuat::IDENTITY,
                                    &ground_filter,
                                )
                                .iter()
                                .any(|h| h.blocking);
                            if core_embedded {
                                stub.pos = [loc[0], loc[1], loc[2]];
                                stub.bad_floor_penetrations =
                                    stub.bad_floor_penetrations.saturating_add(1);
                                if stub.bad_floor_penetrations > 10 {
                                    stuck_destroyed.push(did);
                                }
                                continue;
                            }
                        }
                        // Trace downward from the dino's capsule center `loc[2]` up to 450 cm.
                        let floor_hit = physics.line_trace(
                            MoveVec3::new(loc[0], loc[1], loc[2]),
                            MoveVec3::new(loc[0], loc[1], loc[2] - 450.0),
                        );
                        if let Some(hit) = floor_hit
                            && !hit.start_penetrating
                        {
                            stub.pos = [loc[0], loc[1], loc[2]];
                            stub.bad_floor_penetrations = 0;
                            if hit.impact_normal.z >= 0.71 {
                                let clearance = *stub
                                    .ground_clearance_z
                                    .get_or_insert((loc[2] - hit.impact_point.z).clamp(15.0, 350.0));
                                let target_z = hit.impact_point.z + clearance;
                                let dz = (target_z - loc[2]).clamp(-60.0, 60.0);
                                if dz.abs() > 0.5 {
                                    loc[2] += dz;
                                    stub.pos[2] = loc[2];
                                    z_updates.push((did, loc));
                                }
                            }
                        } else if floor_hit.is_some_and(|h| h.start_penetrating) {
                            if stub.ground_clearance_z.is_some() {
                                // This dino already had valid walkable ground and stepped
                                // horizontally into a vertical rock/wall/building ISM; block the
                                // horizontal clip (UE4 `PhysWalking` wall collision) instead of
                                // destroying it as stuck-in-floor.
                                stub.bad_floor_penetrations = 0;
                                loc[0] = prev_pos[0];
                                loc[1] = prev_pos[1];
                                loc[2] = prev_pos[2];
                                z_updates.push((did, loc));
                            } else {
                                stub.pos = [loc[0], loc[1], loc[2]];
                                // Spawned/loaded buried in solid geometry (`ground_clearance_z`
                                // never established): `UCharacterMovementComponent.c:17712`
                                // increments `BadFloorPenetrationCount` (`> 10` destroys).
                                let cur = PhysVec3::new(loc[0], loc[1], loc[2]);
                                let ground_overlap_cur = physics
                                    .scene
                                    .overlap_capsule(cur, 42.0, 72.0, PhysQuat::IDENTITY, &ground_filter)
                                    .iter()
                                    .any(|h| h.blocking);
                                if ground_overlap_cur {
                                    stub.bad_floor_penetrations =
                                        stub.bad_floor_penetrations.saturating_add(1);
                                    if stub.bad_floor_penetrations > 10 {
                                        stuck_destroyed.push(did);
                                    }
                                } else {
                                    stub.bad_floor_penetrations = 0;
                                }
                            }
                        } else {
                            stub.pos = [loc[0], loc[1], loc[2]];
                            // `floor_hit.is_none()`: wandering dino clipped horizontally below a
                            // thin single-sided landscape heightfield skin; step up onto the
                            // walkable terrain surface (`UCharacterMovementComponent::StepUp`).
                            stub.bad_floor_penetrations = 0;
                            if let Some(up_hit) = physics.line_trace(
                                MoveVec3::new(loc[0], loc[1], loc[2] + 260.0),
                                MoveVec3::new(loc[0], loc[1], loc[2] - 20.0),
                            ) && !up_hit.start_penetrating
                                && up_hit.impact_normal.z >= 0.71
                                && up_hit.impact_point.z > loc[2] + 5.0
                            {
                                let clearance = stub.ground_clearance_z.unwrap_or(60.0);
                                loc[2] = up_hit.impact_point.z + clearance;
                                stub.pos[2] = loc[2];
                                z_updates.push((did, loc));
                            }
                        }
                    }
                    for (did, loc) in z_updates {
                        let _ = world.objects_mut().set_location(did, loc);
                    }
                    if !stuck_destroyed.is_empty() {
                        for did in stuck_destroyed {
                            world.destroy(did);
                            self.stuck_in_floor_removals =
                                self.stuck_in_floor_removals.saturating_add(1);
                        }
                        world.flush_pending_kill();
                        set_world_u32_prop(
                            world,
                            ctrl_id,
                            "OpenArkStuckTotal",
                            self.stuck_in_floor_removals,
                        );
                    }
                }
            }
        }

        // 3. Tick cooked `ANPCZoneManager` wild refills (Bee zones, combat-deficit zones, and
        // under-cap boot zones). Non-bee refills share one pacing floor (`next_non_bee_refill_world_time`);
        // combat-deficit zones run before boot-deficit zones so early array entries never starve
        // active combat refills.
        for pass in 0..2 {
            for zi in 0..self.cooked_npc_zones.len() {
                let zone = &mut self.cooked_npc_zones[zi];
                if zone.active_count >= zone.spec.min_desired_npc || now < zone.next_spawn_world_time
                {
                    continue;
                }
                let is_priority = zone.spec.is_bee_zone || zone.combat_deficit > 0;
                if (pass == 0) != is_priority {
                    continue;
                }
                if !is_priority && now < self.next_non_bee_refill_world_time {
                    continue;
                }
                let jitter_x = (self.rng.next_f32() - 0.5) * 4_000.0;
                let jitter_y = (self.rng.next_f32() - 0.5) * 4_000.0;
                let loc = [
                    zone.spec.location[0] + jitter_x,
                    zone.spec.location[1] + jitter_y,
                    zone.spec.location[2],
                    0.0,
                    0.0,
                    0.0,
                ];
                let dino_id = world.spawn_actor(&zone.spec.spawn_class, loc);
                let d1 = self.next_spawned_dino_id;
                self.next_spawned_dino_id = self.next_spawned_dino_id.wrapping_add(1);
                set_world_u32_prop(world, dino_id, "DinoID1", d1);
                set_world_u32_prop(world, dino_id, "DinoID2", 1);
                set_world_i32_prop(world, dino_id, "TargetingTeam", 1);

                let lower = zone.spec.spawn_class.to_ascii_lowercase();
                let stasis_mult = self
                    .stasis_range_multipliers
                    .get(&lower)
                    .copied()
                    .filter(|&m| m.is_finite() && m > 0.0)
                    .unwrap_or(1.0);
                let cooked_flags = self
                    .stasis_range_multipliers
                    .get(&format!("{META_FLAGS_PREFIX}{lower}"))
                    .copied()
                    .unwrap_or(0.0) as u32;
                let spawn_classification = classify_wild_dino(&zone.spec.spawn_class);
                let is_land_walker = !zone.spec.is_bee_zone
                    && spawn_classification.habitat == DinoHabitat::Land
                    && (cooked_flags & (DINO_FLAG_FLYER | DINO_FLAG_WATER)) == 0
                    && !crate::cdo_compiler::stem_has_token(&zone.spec.spawn_class, "bee_queen");
                self.max_dino_stasis_mult = self.max_dino_stasis_mult.max(stasis_mult);
                self.dino_stubs.insert(
                    dino_id,
                    StasisedDino {
                        pos: [loc[0], loc[1], loc[2]],
                        team: TargetingTeam::Wild(1),
                        is_tamed: false,
                        owner_tribe: None,
                        is_herbivore_flee: spawn_classification.temperament
                            == DinoTemperament::HerbivoreFlee,
                        habitat: spawn_classification.habitat,
                        is_land_walker,
                        bad_floor_penetrations: 0,
                        ground_clearance_z: None,
                        stasis_mult,
                        tick_id: None,
                    },
                );
                // Resolve stats only after this zone actually produced an actor. Looking
                // up every zone each tick built 8,019,000 defaults per Island probe.
                let spawn_defaults = self.world_cdos.species_status_defaults(&zone.spec.spawn_class);
                let spawn_status = CharacterStatus::new(
                    spawn_defaults,
                    [0u8; STAT_COUNT],
                    false,
                    &self.rules.stat_multipliers,
                );
                self.statuses.insert(dino_id, spawn_status);
                zone.active_count += 1;

                if zone.spec.is_bee_zone {
                    // Wild Bee Queen spawns inside a real wild `BeeHive_C` structure and stays awake
                    // (`bPreventStasis` / stationary in hive) matching stock `4fws42` / `gbzma1`.
                    let _hive_id = world.spawn_actor("BeeHive_C", loc);
                    events.spawned_structures += 1;
                    events.spawned_dinos.push((dino_id, true, true));
                    let iv = if zone.spec.increase_interval_min >= 1_000.0 {
                        f64::from(zone.spec.increase_interval_min)
                    } else if zone.active_count >= 2 {
                        f64::from(zone.spec.increase_interval_min.clamp(60.0, 120.0))
                            + f64::from(self.rng.next_f32() * 15.0)
                    } else {
                        32.5 + f64::from(self.rng.next_f32() * 1.5)
                    };
                    zone.next_spawn_world_time = now + iv;
                } else if zone.combat_deficit > 0 {
                    zone.combat_deficit = zone.combat_deficit.saturating_sub(1);
                    events.spawned_dinos.push((dino_id, false, false));
                    if zone.combat_deficit == 0 || zone.active_count >= zone.spec.min_desired_npc {
                        zone.combat_deficit = 0;
                        if zone.active_count >= zone.spec.min_desired_npc {
                            zone.next_spawn_world_time = f64::INFINITY;
                        } else {
                            let iv_min = zone.spec.increase_interval_min.clamp(45.0, 120.0);
                            let iv_max = zone.spec.increase_interval_max.max(iv_min + 30.0);
                            let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
                            zone.next_spawn_world_time = now + f64::from(iv);
                        }
                    } else {
                        let iv_min = zone.spec.increase_interval_min.clamp(8.0, 22.0);
                        let iv_max = zone.spec.increase_interval_max.clamp(iv_min + 8.0, 38.0);
                        let iv = f64::from(iv_min + self.rng.next_f32() * (iv_max - iv_min));
                        zone.next_spawn_world_time = now + iv;
                    }
                } else {
                    self.next_non_bee_refill_world_time = now + 20.0;
                    events.spawned_dinos.push((dino_id, false, false));
                    let iv_min = zone.spec.increase_interval_min.clamp(45.0, 120.0);
                    let iv_max = zone.spec.increase_interval_max.max(iv_min + 30.0);
                    let iv = iv_min + self.rng.next_f32() * (iv_max - iv_min);
                    zone.next_spawn_world_time = now + f64::from(iv);
                }
            }
        }

        events
    }
}

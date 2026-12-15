//! Real 30 Hz UE 4.5 / ARK dedicated server simulation loop, live network/RCON/RPC dispatch,
//! graceful `.ark` v9 save export, and structured `ark-server-diag/v1` summary finalization.

use ark_ai::dino_ai::{DinoAttackEvent, UnstasisCaster};
use ark_ai::perception::PerceivableActor;
use ark_handover::now_unix_ms;
use ark_handover::parity_probe::{
    ProbeConfig, StandInRouteWalker, StartRow, end_row_json, player_row_json,
};
use ark_movement::server_move::{ClientAdjustment, ReconcileOutcome};
use ark_native_diag::boot_diag::{
    PhaseStatus, SaveDiffEvent, Severity, TickSummaryEvent, UnhandledKind, VerdictStatus,
};
use ark_server_net::bitstream::{NetName, Rotator as NetRotator, Vec3 as NetVec3};
use ark_server_net::netguid::NetworkGuid;
use ark_server_net::replayout::PropValue;
use ark_server_net::server::{PostJoinPlayerConfig, ServerEvent};
use ark_world::store::{ObjectId, ObjectKind};
use ark_world::{TickGroup, TickHandler, TickId, TimerHandle, World};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::boot::BootedServer;
use crate::cli::LaunchConfig;
use crate::diag::{sample_os_memory, summarize_ticks};
use crate::gameplay_world::{GameplayWorld, tick_tags, timer_ids};
use crate::net_bridge::PendingRpc;
use crate::physics_bridge::PhysicsWorld;
use crate::smoke_client::{SmokeReport, run_smoke_client};

/// Final runtime summary returned when the server shuts down cleanly.
#[derive(Clone, Debug)]
pub struct RunSummary {
    pub map_name: String,
    pub cold_boot_ms: f64,
    pub steady_rss_mib: f64,
    pub tick_summary: TickSummaryEvent,
    pub players_joined_total: u64,
    pub rpcs_processed_total: u64,
    pub rcon_commands_total: u64,
    pub save_exported_bytes: Option<usize>,
    pub save_export_byte_identical: Option<bool>,
    pub smoke_report: Option<SmokeReport>,
    pub standby_aborted: bool,
    pub standby_swap_ms: Option<f64>,
    pub parity_samples: usize,
    pub parity_near_moving_dino_s: u64,
    pub bp_boot_calls_ok: u64,
    pub bp_tick_calls_ok: u64,
    pub bp_static_missing_thunks: usize,
    pub bp_runtime_missing_thunks: usize,
    pub navmesh_tiles_loaded: usize,
    pub navmesh_tiles_indexed: usize,
    pub verdict: VerdictStatus,
}

struct ServerTickHandler<'a> {
    gameplay: &'a mut GameplayWorld,
    physics: &'a PhysicsWorld,
    casters: Vec<UnstasisCaster>,
    perceivable: Vec<PerceivableActor>,
    attacks_out: Vec<DinoAttackEvent>,
    fired_bp_timers: Vec<u64>,
}

impl TickHandler for ServerTickHandler<'_> {
    fn on_tick(
        &mut self,
        world: &mut World,
        group: TickGroup,
        _tick_id: TickId,
        target: ObjectId,
        tag: u32,
        delta_seconds: f32,
    ) {
        match (group, tag) {
            (TickGroup::PrePhysics, tick_tags::DINO_AI) => {
                self.gameplay.tick_dino(
                    world,
                    self.physics,
                    target,
                    delta_seconds,
                    &self.casters,
                    &self.perceivable,
                    &mut self.attacks_out,
                );
            }
            (TickGroup::PostPhysics, tick_tags::CHARACTER_STATUS) => {
                self.gameplay.tick_player_status(world, target, delta_seconds);
            }
            _ => {}
        }
    }

    fn on_timer(
        &mut self,
        world: &mut World,
        _handle: TimerHandle,
        _owner: Option<ObjectId>,
        callback_id: u64,
    ) {
        match callback_id {
            timer_ids::SPOILAGE_PASS
            | timer_ids::STRUCTURE_DECAY_PASS
            | timer_ids::SPAWNER_REPLENISH
            | timer_ids::AUTO_SAVE => {
                self.gameplay.handle_timer(world, callback_id);
            }
            other => {
                self.fired_bp_timers.push(other);
            }
        }
    }
}

/// Live Stage-105 World-Parity Probe state driven directly inside `ark-server`'s 30 Hz loop.
struct LiveParityDriver {
    out_path: PathBuf,
    run_id: String,
    walker: StandInRouteWalker,
    tick_hz: u32,
    empty_ticks: u64,
    total_ticks: u64,
    route_secs: u32,
    freeze_wild: bool,
    player_spawned: bool,
    lines: Vec<String>,
    sample_t: u32,
    sec_tick_ms: f64,
    sec_frames: u32,
    samples_emitted: usize,
    near_moving_dino_s: u64,
    route_near_awake_sum: u64,
    route_near_speed_sum: f64,
    route_sample_count: u64,
    started_at: Instant,
}

impl LiveParityDriver {
    fn new(
        world: &World,
        gameplay: &GameplayWorld,
        launch: &LaunchConfig,
        out_path: PathBuf,
        tick_hz: u32,
        save_bytes_hint: usize,
    ) -> Self {
        let run_id = format!("ark-server-{}", launch.map_name);
        let tick_hz = tick_hz.max(1);
        let empty_secs = launch.parity_empty_secs;
        let route_secs = launch.parity_route_secs;
        let seed = launch.parity_seed;
        let freeze_wild = launch.freeze_wild;
        let wild_spots = count_wild_dino_spots(world);
        let probe_cfg = ProbeConfig {
            run_id: run_id.clone(),
            empty_secs,
            route_secs,
            seed,
            waypoints: 8,
            tick_hz,
            start_world: launch.parity_start_world,
            explicit_route: launch.parity_waypoints.clone(),
            stasis_range_multipliers: gameplay.stasis_range_multipliers.clone(),
            freeze_wild,
            include_extended_metrics: true,
            save_bytes_hint,
        };
        let walker = StandInRouteWalker::new(world, probe_cfg);
        let start = StartRow {
            run: run_id.clone(),
            unix_ms: now_unix_ms(),
            mask_before: Some("0".into()),
            mask: Some("0".into()),
            idle_before: 0,
            idle_ok: true,
            idle: Some(0),
            empty_secs,
            route_secs,
            seed,
            tick_stasis_ok: true,
            wild_spots,
            waypoints: walker.waypoints().to_vec(),
            world_time: Some(world.clock().world_time_seconds()),
            start_world: launch.parity_start_world,
            tick_before: Some(tick_hz),
            tick: Some(tick_hz),
        };
        let empty_ticks = u64::from(empty_secs) * u64::from(tick_hz);
        let total_ticks = u64::from(empty_secs + route_secs) * u64::from(tick_hz);
        Self {
            out_path,
            run_id,
            walker,
            tick_hz,
            empty_ticks,
            total_ticks,
            route_secs,
            freeze_wild,
            player_spawned: false,
            lines: vec![start.to_json()],
            sample_t: 0,
            sec_tick_ms: 0.0,
            sec_frames: 0,
            samples_emitted: 0,
            near_moving_dino_s: 0,
            route_near_awake_sum: 0,
            route_near_speed_sum: 0.0,
            route_sample_count: 0,
            started_at: Instant::now(),
        }
    }
}

fn count_wild_dino_spots(world: &World) -> u32 {
    let mut n = 0u32;
    for id in world.objects().iter_ids() {
        if !world.objects().is_active(id)
            || world.objects().kind_of(id) != Some(ObjectKind::Dino)
            || world.objects().location_of(id).is_none()
        {
            continue;
        }
        let team = world
            .objects()
            .get_i32(id, world.names(), "TargetingTeam")
            .unwrap_or(0);
        // Match stock `livemods/src/parity_probe/runtime.rs::tamed`: strictly `TargetingTeam >= 50_000`.
        if team < 50_000 {
            n += 1;
        }
    }
    n
}

impl BootedServer {
    /// Runs the real UE 4.5 server tick loop until `--max-ticks` is reached, `stop_flag` is set,
    /// `--parity-out` finishes, or RCON `DoExit` is received. Performs graceful `.ark` v9 save
    /// export and writes structured `ark-server-diag/v1` telemetry.
    pub fn run(mut self, external_stop: Option<Arc<AtomicBool>>) -> Result<RunSummary, String> {
        let target_hz = self.launch.tick_hz.max(1.0);
        let dt_secs = 1.0 / target_hz;
        let dt_f32 = dt_secs as f32;
        let frame_budget = Duration::from_secs_f64(dt_secs);

        // If parked in `--standby-dir` and aborted by the coordinator, exit cleanly without
        // ever touching live sockets.
        if self.standby_aborted || self.network.is_none() {
            let mem = self.diag.record_rss(
                "standby_abort",
                Some(self.world.memory_breakdown().total_mib()),
                Some(self.world.objects().len() as u64),
            );
            let tick_summary = summarize_ticks(
                &[],
                target_hz,
                self.world.objects().len() as u64,
                self.world.timers().len() as u64,
            );
            self.diag.record_tick_summary(tick_summary.clone());
            self.diag.flush_unhandled(32);
            self.diag.record_verdict(
                VerdictStatus::Pass,
                0,
                Some("standby aborted cleanly before binding live ports".into()),
            );
            if let Some(ref diag_path) = self.launch.diag_out {
                self.diag.write_to_file(diag_path)?;
            }
            return Ok(RunSummary {
                map_name: self.launch.map_name.clone(),
                cold_boot_ms: self.cold_boot_ms,
                steady_rss_mib: mem.rss_mib,
                tick_summary,
                players_joined_total: 0,
                rpcs_processed_total: 0,
                rcon_commands_total: 0,
                save_exported_bytes: None,
                save_export_byte_identical: None,
                smoke_report: None,
                standby_aborted: true,
                standby_swap_ms: None,
                parity_samples: 0,
                parity_near_moving_dino_s: 0,
                bp_boot_calls_ok: self.gameplay.bp_boot_calls_ok,
                bp_tick_calls_ok: self.gameplay.bp_tick_calls_ok,
                bp_static_missing_thunks: self.bp_static_missing_thunks,
                bp_runtime_missing_thunks: self.gameplay.bp_host.missing_thunks().unique_count(),
                navmesh_tiles_loaded: self.physics.navmesh_tiles_loaded,
                navmesh_tiles_indexed: self.physics.navmesh_tiles_indexed,
                verdict: VerdictStatus::Pass,
            });
        }

        // Attach `--net-trace` and `--no-steam-auth` before the first UDP poll.
        if let Some(ref mut net) = self.network {
            net.set_no_steam_auth(self.launch.no_steam_auth || self.launch.no_battleye);
            if let Some(ref trace_path) = self.launch.net_trace {
                net.attach_net_trace(trace_path)?;
            }
        }

        // Synchronize world clock & cooked spawners up to `--parity-start-world` before emitting
        // the parity `StartRow` so both engines start at the exact same simulated world time.
        if self.launch.parity_out.is_some()
            && let Some(target_wt) = self.launch.parity_start_world
            && target_wt > self.world.clock().world_time_seconds()
        {
            let max_warmup_ticks = (target_hz.round().max(1.0) as u64).saturating_mul(600);
            for _ in 0..max_warmup_ticks {
                if self.world.clock().world_time_seconds() >= target_wt {
                    break;
                }
                let _ = self.world.tick(dt_f32);
                let _ = self.gameplay.tick_world_spawners_and_crates(
                    &mut self.world,
                    &self.physics,
                    dt_f32,
                );
            }
        }

        // Initialize Stage-105 World-Parity Probe driver when `--parity-out` is configured.
        let mut parity_driver = self.launch.parity_out.clone().map(|out_path| {
            LiveParityDriver::new(
                &self.world,
                &self.gameplay,
                &self.launch,
                out_path,
                target_hz.round().max(1.0) as u32,
                self.source_save_bytes_len,
            )
        });
        let effective_max_ticks = match (self.launch.max_ticks, &parity_driver) {
            (Some(m), _) => Some(m),
            (None, Some(p)) => Some(p.total_ticks),
            (None, None) => None,
        };

        // If `--smoke-client` is enabled, spawn the real loopback UDP + A2S + RCON client now
        // while the server tick loop is about to drive the bound sockets!
        let smoke_handle = if self.launch.smoke_client {
            let net = self.network.as_ref().expect("live network bound");
            let game_addr = net.bound.game_udp;
            let query_addr = net.bound.query_udp;
            let rcon_addr = net.bound.rcon_tcp;
            let rcon_pw = self.effective_rcon_password.clone();
            let server_pw = self.effective_server_password.clone();
            let expected_map = self.launch.map_name.clone();
            let active_mods: Vec<u64> = self
                .mod_runtime
                .vfs
                .mounted_mods()
                .iter()
                .map(|m| m.mod_id)
                .collect();
            Some(std::thread::spawn(move || {
                run_smoke_client(
                    game_addr,
                    query_addr,
                    rcon_addr,
                    &rcon_pw,
                    server_pw.as_deref(),
                    &expected_map,
                    &active_mods,
                )
            }))
        } else {
            None
        };

        let loop_started = Instant::now();
        let mut tick_latencies_ms: Vec<f64> =
            Vec::with_capacity(effective_max_ticks.unwrap_or(300).min(100_000) as usize);
        let mut players_joined_total = 0u64;
        let mut rpcs_processed_total = 0u64;
        let mut rcon_commands_total = 0u64;
        let mut stop_requested = false;
        let mut tick_num = 0u64;

        while !stop_requested {
            if let Some(max) = effective_max_ticks
                && tick_num >= max
            {
                break;
            }
            if let Some(ref flag) = external_stop
                && flag.load(Ordering::Relaxed)
            {
                break;
            }

            let tick_start = Instant::now();
            let sim_now = loop_started.elapsed().as_secs_f64();

            // 1. Poll live UDP game socket, process control handshakes/RPCs, run replication.
            let net_events = self
                .network
                .as_mut()
                .expect("live network bound")
                .poll_and_tick(dt_secs, sim_now)?;
            for ev in net_events {
                match ev {
                    ServerEvent::PlayerJoined {
                        connection_id,
                        steam_id,
                        player_name,
                        ..
                    } => {
                        players_joined_total += 1;
                        self.on_player_joined(connection_id, steam_id, player_name)?;
                    }
                    ServerEvent::PlayerDisconnected { connection_id, .. } => {
                        self.on_player_disconnected(connection_id);
                    }
                    ServerEvent::RpcReceived { .. } => {
                        rpcs_processed_total += 1;
                    }
                }
            }

            // 2. Process decoded gameplay RPCs (`ServerMove`, `ServerChatMessage`, `ServerRequestRespawn`).
            let pending_rpcs = self
                .network
                .as_ref()
                .expect("live network bound")
                .drain_rpcs();
            for rpc in pending_rpcs {
                self.dispatch_pending_rpc(rpc, sim_now)?;
            }

            // 3. Process queued RCON commands against live authoritative state.
            let mut rcon_batch = Vec::new();
            if let Some(ref net) = self.network {
                while let Ok(req) = net.rcon_rx.try_recv() {
                    rcon_batch.push(req);
                }
            }
            for req in rcon_batch {
                rcon_commands_total += 1;
                let (reply, should_exit) = self.execute_rcon_command(&req.command);
                let _ = req.reply_tx.send(reply);
                if should_exit {
                    stop_requested = true;
                }
            }

            // 4. Step simulation: either Stage-105 live WorldParityProbe or standard UE 4.5 tick groups.
            let mut fired_bp_timers: Vec<u64> = Vec::new();
            if let Some(ref mut parity) = parity_driver {
                if tick_num == parity.empty_ticks && parity.route_secs > 0 && !parity.player_spawned {
                    let caster = parity.walker.spawn_stand_in(&mut self.world);
                    parity.lines.push(player_row_json(
                        &parity.run_id,
                        caster.is_some_and(|c| c.is_valid()),
                        caster.map(|c| c.controller_id),
                        caster.map(|c| c.pawn_id),
                    ));
                    parity.player_spawned = true;
                }
                let route_elapsed = (tick_num >= parity.empty_ticks && parity.route_secs > 0)
                    .then(|| (tick_num - parity.empty_ticks) as f32 * dt_f32);
                let step_ms = parity
                    .walker
                    .step_frame(&mut self.world, dt_f32, route_elapsed);
                let spawn_ev = self.gameplay.tick_world_spawners_and_crates(
                    &mut self.world,
                    &self.physics,
                    dt_f32,
                );
                for (did, prevent_stasis, stationary) in spawn_ev.spawned_dinos {
                    parity
                        .walker
                        .register_dino(&self.world, did, prevent_stasis, stationary);
                }
                for cid in spawn_ev.spawned_crates {
                    parity.walker.register_crate(cid);
                }
                if spawn_ev.spawned_structures > 0 {
                    parity
                        .walker
                        .adjust_structures(spawn_ev.spawned_structures as i32);
                }
                parity.sec_tick_ms += step_ms;
                parity.sec_frames += 1;

                // Tick Blueprint singletons + flush deferred pending-kill at end of tick.
                self.gameplay.tick_bp_singletons_live(
                    &mut self.world,
                    &mut self.physics,
                    &mut self.mod_runtime,
                    dt_f32,
                    &[],
                );

                if parity.sec_frames >= parity.tick_hz {
                    let phase = if tick_num < parity.empty_ticks {
                        "empty"
                    } else {
                        "route"
                    };
                    let mean_ms = parity.sec_tick_ms / f64::from(parity.sec_frames);
                    let row = parity.walker.sample(
                        &self.world,
                        parity.sample_t,
                        phase,
                        u64::from(parity.sec_frames),
                        1.0,
                        mean_ms,
                    );
                    if phase == "route" {
                        parity.near_moving_dino_s += u64::from(row.near.moving);
                        parity.route_near_awake_sum += u64::from(row.near.awake);
                        parity.route_near_speed_sum += row.near.speed_sum;
                        parity.route_sample_count += 1;
                    }
                    parity.lines.push(row.to_extended_json());
                    parity.samples_emitted += 1;
                    parity.sample_t += 1;
                    parity.sec_tick_ms = 0.0;
                    parity.sec_frames = 0;
                }
            } else {
                // Reconcile spatial dino stasis/unstasis bubble (`WILD_AI_WAKE`), then advance
                // UE 4.5 World tick groups + FTimerManager (`WorldClock` -> PrePhysics -> Timers -> PostPhysics).
                let casters = self.gameplay.build_unstasis_casters();
                if tick_num == 0 || tick_num.is_multiple_of(15) || !casters.is_empty() {
                    self.gameplay.update_stasis_bubble(&mut self.world, &casters);
                }
                let perceivable = self.gameplay.build_perceivable_actors();
                let mut handler = ServerTickHandler {
                    gameplay: &mut self.gameplay,
                    physics: &self.physics,
                    casters,
                    perceivable,
                    attacks_out: Vec::new(),
                    fired_bp_timers: Vec::new(),
                };
                let _report = self.world.tick_with(dt_f32, &mut handler);
                let attacks_emitted = handler.attacks_out.len() as u64;
                fired_bp_timers = handler.fired_bp_timers;
                self.gameplay.dino_attacks_emitted += attacks_emitted;
                let _ = self.gameplay.tick_world_spawners_and_crates(
                    &mut self.world,
                    &self.physics,
                    dt_f32,
                );

                // 5. Tick Blueprint world singletons + fired BP timers + end-of-tick `flush_pending_kill()`.
                self.gameplay.tick_bp_singletons_live(
                    &mut self.world,
                    &mut self.physics,
                    &mut self.mod_runtime,
                    dt_f32,
                    &fired_bp_timers,
                );
            }
            let _ = fired_bp_timers;

            self.sync_live_state_to_net();

            if self.gameplay.save_requested {
                self.gameplay.save_requested = false;
                if let Some(ref out_path) = self.launch.save_out {
                    let bytes = self.world.export_save_bytes();
                    let _ = write_file_atomic(out_path, &bytes);
                }
            }

            let elapsed_ms = tick_start.elapsed().as_secs_f64() * 1_000.0;
            tick_latencies_ms.push(elapsed_ms);
            tick_num += 1;

            if tick_num == 1 || tick_num.is_multiple_of(150) {
                let phase = format!("tick_{tick_num}");
                self.diag.record_rss(
                    &phase,
                    Some(self.world.memory_breakdown().total_mib()),
                    Some(self.world.objects().len() as u64),
                );
            }

            if !self.launch.no_sleep {
                let spent = tick_start.elapsed();
                if spent < frame_budget {
                    std::thread::sleep(frame_budget - spent);
                }
            }
        }

        // Finalize Stage-105 World-Parity Probe JSONL if active.
        let mut parity_samples = 0usize;
        let mut parity_near_moving_dino_s = 0u64;
        if let Some(mut parity) = parity_driver {
            parity.walker.despawn_stand_in(&mut self.world);
            parity
                .lines
                .push(end_row_json(&parity.run_id, parity.sample_t, "done"));
            let mut jsonl = parity.lines.join("\n");
            jsonl.push('\n');
            write_file_atomic(&parity.out_path, jsonl.as_bytes())?;
            parity_samples = parity.samples_emitted;
            parity_near_moving_dino_s = parity.near_moving_dino_s;
            let mean_near_awake = if parity.route_sample_count == 0 {
                0.0
            } else {
                parity.route_near_awake_sum as f64 / parity.route_sample_count as f64
            };
            let mean_near_speed = if parity.near_moving_dino_s == 0 {
                0.0
            } else {
                parity.route_near_speed_sum / parity.near_moving_dino_s as f64
            };
            self.diag.record_phase(
                "parity_probe",
                PhaseStatus::Ok,
                parity.started_at.elapsed().as_secs_f64() * 1_000.0,
                Some(format!(
                    "path={} samples={} near_moving_dino_s={} route_mean_near_awake={:.1} route_mean_near_speed={:.1} freeze_wild={}",
                    parity.out_path.display(),
                    parity_samples,
                    parity_near_moving_dino_s,
                    mean_near_awake,
                    mean_near_speed,
                    parity.freeze_wild,
                )),
                Some(self.world.memory_breakdown().total_mib()),
                Some(self.world.objects().len() as u64),
            );
        }

        // Wait for `--smoke-client` if spawned and record its verification phase.
        let mut smoke_report = None;
        if let Some(handle) = smoke_handle {
            let t_smoke = Instant::now();
            let res = handle
                .join()
                .map_err(|_| "smoke client thread panicked".to_string())?;
            match res {
                Ok(rep) => {
                    let detail = format!(
                        "udp_handshake=ok welcome_map='{}' mods_rx={} replicated_bunches={} server_move_ack={} a2s_info=ok a2s_players={} a2s_rules={} rcon_list=ok rcon_save=ok",
                        rep.welcome_map,
                        rep.mod_infos_received,
                        rep.replicated_actor_bunches,
                        rep.server_move_ack_received,
                        rep.a2s_player_count,
                        rep.a2s_rules_count,
                    );
                    self.diag.record_phase(
                        "smoke_client",
                        PhaseStatus::Ok,
                        t_smoke.elapsed().as_secs_f64() * 1_000.0,
                        Some(detail),
                        None,
                        None,
                    );
                    smoke_report = Some(rep);
                }
                Err(e) => {
                    self.diag.record_phase(
                        "smoke_client",
                        PhaseStatus::Fail,
                        t_smoke.elapsed().as_secs_f64() * 1_000.0,
                        Some(e.clone()),
                        None,
                        None,
                    );
                    if let Some(ref mut net) = self.network {
                        net.shutdown();
                    }
                    self.diag.flush_unhandled(32);
                    self.diag
                        .record_verdict(VerdictStatus::Fail, 1, Some(format!("smoke client failed: {e}")));
                    if let Some(ref diag_path) = self.launch.diag_out {
                        let _ = self.diag.write_to_file(diag_path);
                    }
                    return Err(format!("smoke client failed: {e}"));
                }
            }
        }

        // Sample true steady-state OS RSS at the end of the simulation loop (before shutdown export).
        let steady_mem = self.diag.record_rss(
            "steady",
            Some(self.world.memory_breakdown().total_mib()),
            Some(self.world.objects().len() as u64),
        );

        // Graceful shutdown: stop background sockets, export `.ark` v9 save, verify clean parse/round-trip.
        if let Some(ref mut net) = self.network {
            net.shutdown();
        }

        let (save_exported_bytes, save_export_byte_identical) = if let Some(ref save_out) = self.launch.save_out {
            let t_save = Instant::now();
            let exported = self.world.export_save_bytes();
            write_file_atomic(save_out, &exported)?;
            // Re-parse the exported `.ark` v9 file once and verify byte-identical serialization.
            let verify_t0 = Instant::now();
            let parsed = ark_save::read(&exported)
                .map_err(|e| format!("re-parse exported save {}: {e}", save_out.display()))?;
            let obj_count = parsed.objects.len();
            let re_written = ark_save::write(&parsed);
            drop(parsed);
            let sd = if exported == re_written {
                SaveDiffEvent {
                    save_path: save_out.display().to_string(),
                    bytes_checked: exported.len() as u64,
                    byte_identical: true,
                    objects_checked: obj_count as u64,
                    diff_count: 0,
                    first_diff_offset: None,
                    duration_ms: verify_t0.elapsed().as_secs_f64() * 1_000.0,
                    detail: None,
                }
            } else {
                SaveDiffEvent::from_save_bytes(
                    save_out.display().to_string(),
                    &exported,
                    &re_written,
                )?
            };
            let identical = sd.byte_identical && sd.diff_count == 0;
            self.diag.record_phase(
                "save_export",
                if identical { PhaseStatus::Ok } else { PhaseStatus::Fail },
                t_save.elapsed().as_secs_f64() * 1_000.0,
                Some(format!(
                    "path={} bytes={} objs={} reparse_byte_identical={identical}",
                    save_out.display(),
                    exported.len(),
                    obj_count,
                )),
                Some(self.world.memory_breakdown().total_mib()),
                Some(self.world.objects().len() as u64),
            );
            self.diag.record_save_diff(sd);
            (Some(exported.len()), Some(identical))
        } else {
            (None, None)
        };

        // Drain any runtime `missing_thunk` telemetry collected during Blueprint tick execution.
        let runtime_missing_records = self.gameplay.bp_host.missing_thunks().ranked();
        let bp_runtime_missing_thunks = runtime_missing_records.len();
        for rec in runtime_missing_records {
            let ctx = if rec.sample_callers.is_empty() {
                Some("runtime:missing_thunk".into())
            } else {
                Some(format!("missing_thunk callers={}", rec.sample_callers.join(",")))
            };
            self.diag.record_unhandled(
                UnhandledKind::Thunk,
                rec.symbol,
                rec.count,
                rec.sample_packages.first().cloned(),
                ctx,
                Severity::Warn,
            );
        }

        let tick_summary = summarize_ticks(
            &tick_latencies_ms,
            target_hz,
            self.world.objects().len() as u64,
            self.world.timers().len() as u64,
        );
        self.diag.record_tick_summary(tick_summary.clone());
        self.diag.flush_unhandled(32);

        let verdict = if self.diag.checks_failed > 0 {
            VerdictStatus::Fail
        } else {
            VerdictStatus::Pass
        };
        let exit_code = if verdict == VerdictStatus::Fail { 1 } else { 0 };
        self.diag.record_verdict(
            verdict,
            exit_code,
            Some(format!(
                "boot={:.1}ms steady_rss={:.1}MiB ticks={} mean={:.3}ms p99={:.3}ms bp_boot_ok={} bp_tick_ok={} missing_static={} nav_tiles={}",
                self.cold_boot_ms,
                steady_mem.rss_mib,
                tick_summary.ticks,
                tick_summary.mean_ms,
                tick_summary.p99_ms,
                self.gameplay.bp_boot_calls_ok,
                self.gameplay.bp_tick_calls_ok,
                self.bp_static_missing_thunks,
                self.physics.navmesh_tiles_loaded,
            )),
        );

        if let Some(ref diag_path) = self.launch.diag_out {
            self.diag.write_to_file(diag_path)?;
        }

        let _ = sample_os_memory();
        Ok(RunSummary {
            map_name: self.launch.map_name.clone(),
            cold_boot_ms: self.cold_boot_ms,
            steady_rss_mib: steady_mem.rss_mib,
            tick_summary,
            players_joined_total,
            rpcs_processed_total,
            rcon_commands_total,
            save_exported_bytes,
            save_export_byte_identical,
            smoke_report,
            standby_aborted: false,
            standby_swap_ms: self.standby_swap_ms,
            parity_samples,
            parity_near_moving_dino_s,
            bp_boot_calls_ok: self.gameplay.bp_boot_calls_ok,
            bp_tick_calls_ok: self.gameplay.bp_tick_calls_ok,
            bp_static_missing_thunks: self.bp_static_missing_thunks,
            bp_runtime_missing_thunks,
            navmesh_tiles_loaded: self.physics.navmesh_tiles_loaded,
            navmesh_tiles_indexed: self.physics.navmesh_tiles_indexed,
            verdict,
        })
    }

    /// Resolves a grounded beach/terrain spawn position using cooked `APlayerStart`s (when
    /// present), curated `TheIsland` South/West beach coordinates, and live land-walker wild dino
    /// locations, tracing straight down onto `PhysicsWorld`'s cooked heightfield/collision BVH.
    pub fn resolve_grounded_spawn_point(&self) -> [f32; 3] {
        use ark_movement::collision::CollisionQuery;
        use ark_movement::math::Vec3 as MoveVec3;

        const HUMAN_SPAWN_Z_OFFSET: f32 = 98.0; // capsule half_height (96 cm) + 2 cm clearance
        const ISLAND_WATER_Z: f32 = -14_150.0;

        if self.physics.scene.body_count() == 0 {
            return [0.0, 0.0, HUMAN_SPAWN_Z_OFFSET];
        }

        let is_island = self.launch.map_name.eq_ignore_ascii_case("theisland");
        let mut candidates: Vec<[f32; 2]> = Vec::new();
        // 1. Cooked `PlayerStart`s from map `.umap`s (on `TheIsland`, prefer South Beach
        // `Y > 160_000` ahead of northern mountain starts like Winter's Mouth).
        if is_island {
            for ps in &self.player_starts {
                if ps[1] > 160_000.0 {
                    candidates.push([ps[0], ps[1]]);
                }
            }
        } else {
            for ps in &self.player_starts {
                candidates.push([ps[0], ps[1]]);
            }
        }
        // 2. Prefer South Beach / South Zone 1-2 coastal land-walker wild dinos from the loaded
        // `.ark` save (`Y > 180_000` -> Lat 72.5..85.0) so we spawn on sunny South Beach right next
        // to live wild dinos!
        if is_island {
            let mut south_dino_xy: Vec<[f32; 2]> = self
                .gameplay
                .dino_stubs
                .values()
                .filter(|d| {
                    d.is_land_walker
                        && !d.is_tamed
                        && d.pos[1] > 180_000.0
                        && d.pos[2] > ISLAND_WATER_Z
                        && d.pos[2] < -11_000.0
                })
                .take(24)
                .map(|d| [d.pos[0], d.pos[1]])
                .collect();
            candidates.append(&mut south_dino_xy);
            // Curated `TheIsland` South Zone 1 / South Zone 2 sandy beach coordinates.
            for xy in [
                [-40_000.0, 225_000.0],
                [-20_000.0, 230_000.0],
                [15_000.0, 228_000.0],
                [45_000.0, 220_000.0],
                [-80_000.0, 215_000.0],
                [-120_000.0, 215_000.0],
                [80_000.0, 220_000.0],
            ] {
                candidates.push(xy);
            }
            for ps in &self.player_starts {
                if ps[1] <= 160_000.0 {
                    candidates.push([ps[0], ps[1]]);
                }
            }
        }
        // 3. Any other coastal land-walker wild dino as fallback.
        let mut dino_xy: Vec<[f32; 2]> = self
            .gameplay
            .dino_stubs
            .values()
            .filter(|d| d.is_land_walker && !d.is_tamed && d.pos[2] > ISLAND_WATER_Z && d.pos[2] < -11_500.0)
            .take(24)
            .map(|d| [d.pos[0], d.pos[1]])
            .collect();
        candidates.append(&mut dino_xy);

        // Pass 1: Prefer a flat, dry beach spot (`normal.z >= 0.85`, coastal elevation).
        let mut fallback_walkable: Option<[f32; 3]> = None;
        for [x, y] in candidates {
            let Some(hit) = self.physics.line_trace(
                MoveVec3::new(x, y, 50_000.0),
                MoveVec3::new(x, y, -20_000.0),
            ) else {
                continue;
            };
            if hit.start_penetrating || hit.impact_normal.z < 0.71 {
                continue;
            }
            let z = hit.impact_point.z;
            if is_island && z <= ISLAND_WATER_Z {
                continue;
            }
            let spawn = [x, y, z + HUMAN_SPAWN_Z_OFFSET];
            if fallback_walkable.is_none() {
                fallback_walkable = Some(spawn);
            }
            let is_beach = !is_island || (z > ISLAND_WATER_Z + 100.0 && z < -10_000.0);
            if is_beach && hit.impact_normal.z >= 0.85 {
                return spawn;
            }
        }

        fallback_walkable.unwrap_or([0.0, 0.0, HUMAN_SPAWN_Z_OFFSET])
    }

    fn on_player_joined(
        &mut self,
        connection_id: u32,
        steam_id: u64,
        player_name: String,
    ) -> Result<(), String> {
        let spawn_pos = self.resolve_grounded_spawn_point();
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        let profile = self.gameplay.profiles.get(&steam_id.to_string());
        let player_id = profile
            .and_then(|p| p.player_data_id())
            .map(|id| id as i32)
            .filter(|&id| id != 0)
            .unwrap_or(connection_id as i32);
        let targeting_team = profile
            .and_then(|p| p.tribe_id())
            .filter(|&t| t != 0)
            .unwrap_or_else(|| 50_000 + connection_id as i32);
        let tribe_name = profile
            .and_then(|p| p.tribe_id())
            .and_then(|tid| self.gameplay.tribes.tribes.get(&tid))
            .map(|t| t.name.clone())
            .unwrap_or_default();

        let guids = net.spawn_stock_post_join_player(&PostJoinPlayerConfig {
            connection_id,
            steam_id,
            player_id,
            player_name: player_name.clone(),
            tribe_name,
            targeting_team,
            spawn_location: NetVec3::new(spawn_pos[0], spawn_pos[1], spawn_pos[2]),
            spawn_rotation: NetRotator::ZERO,
            max_health: 100.0,
            current_health: 100.0,
            max_inventory_weight: 200.0,
            base_character_level: 1,
            include_unique_id: true,
        })?;
        net.player_guids.insert(connection_id, guids);

        self.gameplay.spawn_player_for_connection(
            &mut self.world,
            connection_id,
            steam_id,
            player_name,
            guids.player_controller,
            guids.character,
            spawn_pos,
        );
        net.sync_nearby_world_actors(&self.world, &self.gameplay);
        net.sync_a2s(self.world.clock().world_time_seconds());
        Ok(())
    }

    fn on_player_disconnected(&mut self, connection_id: u32) {
        if let Some(ref mut net) = self.network {
            if let Some(guids) = net.player_guids.remove(&connection_id) {
                net.udp.net.actors.remove(&guids.character);
                net.udp.net.actors.remove(&guids.player_state);
                net.udp.net.actors.remove(&guids.player_controller);
            } else if let Some(player) = self.gameplay.players.get(&connection_id) {
                net.udp.net.actors.remove(&player.net_pawn_guid);
                net.udp.net.actors.remove(&player.net_controller_guid);
            }
            self.gameplay
                .despawn_player_for_connection(&mut self.world, connection_id);
            net.sync_a2s(self.world.clock().world_time_seconds());
        }
    }

    fn dispatch_pending_rpc(&mut self, rpc: PendingRpc, sim_now: f64) -> Result<(), String> {
        let respawn_pos_if_needed = matches!(rpc, PendingRpc::ServerRequestRespawn { .. })
            .then(|| self.resolve_grounded_spawn_point());
        let Some(ref mut net) = self.network else {
            return Ok(());
        };
        match rpc {
            PendingRpc::ServerMove {
                connection_id,
                actor_guid,
                input,
            } => {
                if let Some(outcome) = self.gameplay.handle_server_move(
                    &mut self.world,
                    &self.physics,
                    connection_id,
                    input,
                    sim_now,
                ) {
                    let stock_guids = net.player_guids.get(&connection_id).copied();
                    match outcome {
                        ReconcileOutcome::Accepted {
                            adjustment: ClientAdjustment::AckGoodMove { timestamp },
                            ..
                        }
                        | ReconcileOutcome::Corrected {
                            adjustment: ClientAdjustment::AckGoodMove { timestamp },
                            ..
                        }
                        | ReconcileOutcome::Rejected {
                            adjustment: Some(ClientAdjustment::AckGoodMove { timestamp }),
                            ..
                        } => {
                            if let Some(g) = stock_guids {
                                let _ = net.udp.net.send_subobject_client_rpc(
                                    connection_id,
                                    g.character,
                                    g.movement_component,
                                    "ClientAckGoodMove",
                                    &[PropValue::Float(timestamp)],
                                );
                            } else {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    actor_guid,
                                    "ClientAckGoodMove",
                                    &[PropValue::Float(timestamp)],
                                );
                            }
                        }
                        ReconcileOutcome::Corrected {
                            adjustment:
                                ClientAdjustment::VeryShortAdjustPosition {
                                    timestamp,
                                    new_loc,
                                    server_movement_mode,
                                    ..
                                },
                            ..
                        }
                        | ReconcileOutcome::Rejected {
                            adjustment:
                                Some(ClientAdjustment::VeryShortAdjustPosition {
                                    timestamp,
                                    new_loc,
                                    server_movement_mode,
                                    ..
                                }),
                            ..
                        } => {
                            if let Some(g) = stock_guids {
                                let _ = net.udp.net.send_subobject_client_rpc(
                                    connection_id,
                                    g.character,
                                    g.movement_component,
                                    "ClientVeryShortAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Object(NetworkGuid::INVALID),
                                        PropValue::Name(NetName::Hardcoded(0)),
                                        PropValue::Bool(false),
                                        PropValue::Bool(false),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            } else {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    actor_guid,
                                    "ClientAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Vector(NetVec3::ZERO),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            }
                        }
                        ReconcileOutcome::Corrected {
                            adjustment:
                                ClientAdjustment::AdjustPosition {
                                    timestamp,
                                    new_loc,
                                    new_vel,
                                    server_movement_mode,
                                    ..
                                },
                            ..
                        }
                        | ReconcileOutcome::Rejected {
                            adjustment:
                                Some(ClientAdjustment::AdjustPosition {
                                    timestamp,
                                    new_loc,
                                    new_vel,
                                    server_movement_mode,
                                    ..
                                }),
                            ..
                        } => {
                            if let Some(g) = stock_guids {
                                let _ = net.udp.net.send_subobject_client_rpc(
                                    connection_id,
                                    g.character,
                                    g.movement_component,
                                    "ClientAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Vector(NetVec3::new(new_vel.x, new_vel.y, new_vel.z)),
                                        PropValue::Object(NetworkGuid::INVALID),
                                        PropValue::Name(NetName::Hardcoded(0)),
                                        PropValue::Bool(false),
                                        PropValue::Bool(false),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            } else {
                                let _ = net.udp.net.send_client_rpc(
                                    connection_id,
                                    actor_guid,
                                    "ClientAdjustPosition",
                                    &[
                                        PropValue::Float(timestamp),
                                        PropValue::Vector(NetVec3::new(new_loc.x, new_loc.y, new_loc.z)),
                                        PropValue::Vector(NetVec3::new(new_vel.x, new_vel.y, new_vel.z)),
                                        PropValue::Byte(server_movement_mode),
                                    ],
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            PendingRpc::ServerChat {
                connection_id,
                message,
                send_mode,
            } => {
                let (sender, steam_id, team_id) = self
                    .gameplay
                    .players
                    .get(&connection_id)
                    .map(|p| (p.player_name.clone(), p.steam_id, 50_000 + p.connection_id as i32))
                    .unwrap_or_else(|| (format!("Conn_{connection_id}"), 0, 50_000));
                net.udp.net.chat_log.push(format!("{sender}: {message}"));
                let now_world = self.world.clock().world_time_seconds();
                let targets: Vec<(u32, ark_server_net::netguid::NetworkGuid)> = net
                    .player_guids
                    .iter()
                    .map(|(&cid, g)| (cid, g.player_controller))
                    .collect();
                for (cid, pc_guid) in targets {
                    let _ = net.udp.net.send_client_chat_message(
                        cid,
                        pc_guid,
                        &sender,
                        &sender,
                        "",
                        connection_id,
                        &message,
                        team_id,
                        now_world,
                        send_mode,
                        &steam_id.to_string(),
                    );
                }
            }
            PendingRpc::ServerRequestRespawn { connection_id } => {
                let respawn_pos = respawn_pos_if_needed.unwrap_or([0.0, 0.0, 98.0]);
                if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                    p.movement.location =
                        ark_movement::math::Vec3::new(respawn_pos[0], respawn_pos[1], respawn_pos[2]);
                    p.movement.velocity = ark_movement::math::Vec3::ZERO;
                    p.status.set_all_stats_to_max();
                    net.sync_player_status(connection_id, &p.status);
                    if let Some(g) = net.player_guids.get(&connection_id).copied() {
                        let _ = net.udp.net.send_subobject_client_rpc(
                            connection_id,
                            g.character,
                            g.movement_component,
                            "ClientAdjustPosition",
                            &[
                                PropValue::Float(sim_now as f32),
                                PropValue::Vector(NetVec3::new(
                                    respawn_pos[0],
                                    respawn_pos[1],
                                    respawn_pos[2],
                                )),
                                PropValue::Vector(NetVec3::ZERO),
                                PropValue::Object(NetworkGuid::INVALID),
                                PropValue::Name(NetName::Hardcoded(0)),
                                PropValue::Bool(false),
                                PropValue::Bool(false),
                                PropValue::Byte(1),
                            ],
                        );
                    }
                }
            }
            PendingRpc::ServerRequestActorItems {
                connection_id,
                inventory_guid,
                inventory_items,
                ..
            } => {
                if let Some(g) = net.player_guids.get(&connection_id).copied() {
                    let inv = if inventory_guid.is_valid() {
                        inventory_guid
                    } else {
                        g.inventory_component
                    };
                    let _ = net.udp.net.send_client_rpc(
                        connection_id,
                        g.player_controller,
                        "ClientFinishedReceivingActorItems",
                        &[PropValue::Object(inv), PropValue::Bool(!inventory_items)],
                    );
                }
            }
            PendingRpc::ServerEquipPawnItem { .. } | PendingRpc::ServerCraftItem { .. } => {}
            PendingRpc::ServerRequestLevelUp {
                connection_id,
                stat_index,
                ..
            } => {
                if let Some(p) = self.gameplay.players.get_mut(&connection_id)
                    && let Some(&stat) = ark_gameplay::status::Stat::ALL.get(stat_index as usize)
                {
                    let ramp = ark_gameplay::status::XpRamp::stock_player(105);
                    if p.status
                        .apply_level_up(stat, &ramp, &self.gameplay.rules.stat_multipliers)
                    {
                        net.sync_player_status(connection_id, &p.status);
                    }
                }
            }
            PendingRpc::ServerMultiUse { connection_id, .. } => {
                if let Some(p) = self.gameplay.players.get_mut(&connection_id) {
                    // Spend a small stamina pulse on interact/harvest and replicate updated status.
                    let stamina_idx = ark_gameplay::status::Stat::Stamina.index();
                    p.status.current_values[stamina_idx] =
                        (p.status.current_values[stamina_idx] - 2.0).max(0.0);
                    net.sync_player_status(connection_id, &p.status);
                }
            }
        }
        Ok(())
    }

    fn execute_rcon_command(&mut self, cmd: &str) -> (String, bool) {
        let trimmed = cmd.trim();
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "saveworld" => {
                // Export snapshot without blocking the real-time tick loop on disk fsync.
                if let Some(ref out_path) = self.launch.save_out {
                    let bytes = self.world.export_save_bytes();
                    let dest = out_path.clone();
                    let _ = std::thread::spawn(move || {
                        let _ = write_file_atomic(&dest, &bytes);
                    });
                }
                ("World Saved".into(), false)
            }
            "doexit" => ("Exiting...".into(), true),
            "serverstatus" => {
                let mem = sample_os_memory();
                let s = format!(
                    "map={} steam_id={} players={} objects={} dinos={} awake_dinos={} structs={} bp_boot_ok={} nav_tiles={} rss={:.1}MiB",
                    self.launch.map_name,
                    self.steam_id,
                    self.gameplay.players.len(),
                    self.world.objects().len(),
                    self.gameplay.dino_stubs.len(),
                    self.gameplay.active_dinos.len(),
                    self.gameplay.structures.len(),
                    self.gameplay.bp_boot_calls_ok,
                    self.physics.navmesh_tiles_loaded,
                    mem.rss_mib,
                );
                (s, false)
            }
            _ => {
                let reply = self
                    .network
                    .as_mut()
                    .map(|net| net.udp.net.handle_rcon_command(trimmed))
                    .unwrap_or_else(|| "Server not bound".into());
                (reply, false)
            }
        }
    }

    fn sync_live_state_to_net(&mut self) {
        let Some(ref mut net) = self.network else {
            return;
        };
        let world_time = self.world.clock().world_time_seconds();
        net.update_game_state(world_time);
        for p in self.gameplay.players.values() {
            let loc = p.movement.location;
            let vel = p.movement.velocity;
            let rot = p.movement.rotation;
            let net_loc = NetVec3::new(loc.x, loc.y, loc.z);
            net.sync_actor_transform(
                p.net_pawn_guid,
                [loc.x, loc.y, loc.z],
                [vel.x, vel.y, vel.z],
                [rot.pitch, rot.yaw, rot.roll],
            );
            if let Some(guids) = net.player_guids.get(&p.connection_id).copied() {
                net.udp.net.set_actor_property(
                    guids.player_controller,
                    "CurrentPlayerCharacterLocation",
                    PropValue::Vector(net_loc),
                );
            }
            if let Some(c) = net.udp.net.clients.get_mut(&p.connection_id) {
                c.viewer.location = net_loc;
            }
            net.sync_player_status(p.connection_id, &p.status);
        }
        net.sync_nearby_world_actors(&self.world, &self.gameplay);
        net.sync_a2s(world_time);
    }
}

fn write_file_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("ark.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))
}

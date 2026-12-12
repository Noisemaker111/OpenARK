//! Compile-time registry of 130+ ARK telemetry and benchmark metrics across all 7 pillars and 6 human outcomes.
use serde::{Deserialize, Serialize};
use std::fmt;

/// The 7 benchmark and telemetry pillars defined in `docs/BENCHMARK_MASTER_PLAN.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pillar {
    ServerSim,
    Capacity,
    MemoryStorage,
    NetworkCombat,
    ClientGpuCpu,
    PlayerJourney,
    OpsReliability,
}

impl Pillar {
    pub const ALL: &'static [Pillar] = &[
        Pillar::ServerSim,
        Pillar::Capacity,
        Pillar::MemoryStorage,
        Pillar::NetworkCombat,
        Pillar::ClientGpuCpu,
        Pillar::PlayerJourney,
        Pillar::OpsReliability,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ServerSim => "server_sim",
            Self::Capacity => "capacity",
            Self::MemoryStorage => "memory_storage",
            Self::NetworkCombat => "network_combat",
            Self::ClientGpuCpu => "client_gpu_cpu",
            Self::PlayerJourney => "player_journey",
            Self::OpsReliability => "ops_reliability",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ServerSim => "Server Simulation & Engine Internals",
            Self::Capacity => "Server Capacity & Load-Scaling",
            Self::MemoryStorage => "Server Memory, Storage & Day-30 Aging",
            Self::NetworkCombat => "Networking, Combat & Hitreg",
            Self::ClientGpuCpu => "Client Full-Stack GPU, CPU & Pacing",
            Self::PlayerJourney => "Player Journey & UX Friction",
            Self::OpsReliability => "Operations, Reliability & Velocity",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "server_sim" | "serversim" | "sim" | "server" => Some(Self::ServerSim),
            "capacity" | "scale" | "scaling" => Some(Self::Capacity),
            "memory_storage" | "memory" | "storage" | "aging" => Some(Self::MemoryStorage),
            "network_combat" | "network" | "net" | "combat" | "hitreg" => Some(Self::NetworkCombat),
            "client_gpu_cpu" | "client" | "gpu" | "pacing" => Some(Self::ClientGpuCpu),
            "player_journey" | "journey" | "ux" => Some(Self::PlayerJourney),
            "ops_reliability" | "ops" | "reliability" => Some(Self::OpsReliability),
            _ => None,
        }
    }
}

impl fmt::Display for Pillar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The 6 concrete outcomes players and server owners care about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanOutcome {
    PlayerCapacity,
    HostingEconomics,
    ClientSmoothness,
    CombatFairness,
    Day30Longevity,
    TimeToFun,
}

impl HumanOutcome {
    pub const ALL: &'static [HumanOutcome] = &[
        HumanOutcome::PlayerCapacity,
        HumanOutcome::HostingEconomics,
        HumanOutcome::ClientSmoothness,
        HumanOutcome::CombatFairness,
        HumanOutcome::Day30Longevity,
        HumanOutcome::TimeToFun,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlayerCapacity => "player_capacity",
            Self::HostingEconomics => "hosting_economics",
            Self::ClientSmoothness => "client_smoothness",
            Self::CombatFairness => "combat_fairness",
            Self::Day30Longevity => "day30_longevity",
            Self::TimeToFun => "time_to_fun",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::PlayerCapacity => "Server Player Capacity",
            Self::HostingEconomics => "Hosting Economics",
            Self::ClientSmoothness => "Client Smoothness & Visual Stutter",
            Self::CombatFairness => "Combat & Netcode Fairness",
            Self::Day30Longevity => "Day-30 Longevity",
            Self::TimeToFun => "Time-to-Fun & Uptime",
        }
    }

    pub const fn question(self) -> &'static str {
        match self {
            Self::PlayerCapacity => "How many players before the map lags?",
            Self::HostingEconomics => "What does a real cluster cost to run?",
            Self::ClientSmoothness => "Does my game feel buttery or hitch constantly?",
            Self::CombatFairness => "Do my shots actually land where I aim?",
            Self::Day30Longevity => "Does it stay fast after a month of megabases and breeding?",
            Self::TimeToFun => "How fast do I get in and stay playing?",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "player_capacity" | "capacity" => Some(Self::PlayerCapacity),
            "hosting_economics" | "economics" | "cost" | "hosting" => Some(Self::HostingEconomics),
            "client_smoothness" | "smoothness" | "fps" | "stutter" => Some(Self::ClientSmoothness),
            "combat_fairness" | "combat" | "fairness" | "hitreg" => Some(Self::CombatFairness),
            "day30_longevity" | "day30" | "longevity" | "soak" => Some(Self::Day30Longevity),
            "time_to_fun" | "timetofun" | "uptime" | "ux" => Some(Self::TimeToFun),
            _ => None,
        }
    }
}

impl fmt::Display for HumanOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Optimization direction for comparisons and regression gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    HigherBetter,
    LowerBetter,
    TargetParity,
}

/// Measurement unit for formatting and chart axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Ms,
    Us,
    Seconds,
    Hz,
    Fps,
    Count,
    Percent,
    Mb,
    BytesPerSec,
    KbPerSec,
    Mbps,
    Cm,
    Mcycles,
    Ipc,
    Ratio,
    Watts,
    Celsius,
    Mhz,
    DollarsPerPlayerMonth,
    PerSec,
    PerMin,
    PerHour,
    SimRatio,
    UsPerMin,
    CrashesPer100PlayerHours,
}

impl Unit {
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Ms => "ms",
            Self::Us => "us",
            Self::Seconds => "s",
            Self::Hz => "Hz",
            Self::Fps => "FPS",
            Self::Count => "",
            Self::Percent => "%",
            Self::Mb => "MB",
            Self::BytesPerSec => "B/s",
            Self::KbPerSec => "KB/s",
            Self::Mbps => "Mbps",
            Self::Cm => "cm",
            Self::Mcycles => "Mcyc",
            Self::Ipc => "IPC",
            Self::Ratio => "x",
            Self::Watts => "W",
            Self::Celsius => "C",
            Self::Mhz => "MHz",
            Self::DollarsPerPlayerMonth => "$/player/mo",
            Self::PerSec => "/s",
            Self::PerMin => "/min",
            Self::PerHour => "MB/hr",
            Self::SimRatio => "s/s",
            Self::UsPerMin => "us/min",
            Self::CrashesPer100PlayerHours => "/100p-hr",
        }
    }
}

/// Static metadata describing a single metric in the compiler-checked catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MetricMeta {
    pub id: MetricId,
    pub key: &'static str,
    pub label: &'static str,
    pub pillar: Pillar,
    pub outcome: HumanOutcome,
    pub direction: Direction,
    pub unit: Unit,
    pub why_it_matters: &'static str,
}

/// One line per metric: `Variant => ("key", "label", Pillar, Outcome, Direction, Unit, "why")`.
macro_rules! metric_catalog {
    ($( $variant:ident => ($key:literal, $label:literal, $pillar:ident, $outcome:ident, $dir:ident, $unit:ident, $why:literal) ),* $(,)?) => {
        /// Canonical compiler-checked metric identifier across all 7 pillars and 6 outcomes.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum MetricId {
            $( #[serde(rename = $key)] $variant, )*
        }
        impl MetricId {
            pub const ALL: &'static [MetricId] = &[$(MetricId::$variant,)*];
            pub const fn key(self) -> &'static str { match self { $(MetricId::$variant => $key,)* } }
            pub const fn meta(self) -> MetricMeta {
                match self {
                    $(MetricId::$variant => MetricMeta { id: MetricId::$variant, key: $key, label: $label, pillar: Pillar::$pillar, outcome: HumanOutcome::$outcome, direction: Direction::$dir, unit: Unit::$unit, why_it_matters: $why },)*
                }
            }
            pub fn from_key(key: &str) -> Option<Self> { match key { $($key => Some(MetricId::$variant),)* _ => None } }
        }
    };
}

#[rustfmt::skip]
metric_catalog! {

    // =========================================================================
    // Pillar 1 — Server Simulation & Engine Internals (34 metrics)
    // =========================================================================
    ServerTickTargetHz => ("server_tick_target_hz", "Server Target Tick Rate", ServerSim, PlayerCapacity, HigherBetter, Hz, "Configured simulation frequency ceiling for the map."),
    ServerTickAchievedHz => ("server_tick_achieved_hz", "Server Achieved Tick Rate", ServerSim, PlayerCapacity, HigherBetter, Hz, "Actual simulation ticks/second delivered under load; drops mean server lag."),
    ServerTickMeanMs => ("server_tick_mean_ms", "Server Tick Mean", ServerSim, PlayerCapacity, LowerBetter, Ms, "Average wall time per simulation tick on the game thread."),
    ServerTickP50Ms => ("server_tick_p50_ms", "Server Tick p50", ServerSim, PlayerCapacity, LowerBetter, Ms, "Typical server tick duration during normal play."),
    ServerTickP95Ms => ("server_tick_p95_ms", "Server Tick p95", ServerSim, PlayerCapacity, LowerBetter, Ms, "Upper-tail tick cost that reveals periodic spikes before players feel rubber-banding."),
    ServerTickP99Ms => ("server_tick_p99_ms", "Server Tick p99", ServerSim, PlayerCapacity, LowerBetter, Ms, "Gating metric for player capacity cliffs; p99 above tick budget means visible lag."),
    ServerTickP999Ms => ("server_tick_p999_ms", "Server Tick p99.9", ServerSim, PlayerCapacity, LowerBetter, Ms, "Extreme 1-in-1000 tick spikes from GC, stasis bursts, or AI storms."),
    ServerTickMaxMs => ("server_tick_max_ms", "Server Tick Max", ServerSim, PlayerCapacity, LowerBetter, Ms, "Worst single tick freeze observed in the window."),
    ServerTicksOver8Ms => ("server_ticks_over_8_ms", "Ticks Over 8.33 ms (120 Hz Budget)", ServerSim, PlayerCapacity, LowerBetter, Count, "Ticks missing the 120 Hz esports-grade simulation budget."),
    ServerTicksOver16Ms => ("server_ticks_over_16_ms", "Ticks Over 16.67 ms (60 Hz Budget)", ServerSim, PlayerCapacity, LowerBetter, Count, "Ticks missing the 60 Hz smooth-PvP simulation budget."),
    ServerTicksOver33Ms => ("server_ticks_over_33_ms", "Ticks Over 33.33 ms (30 Hz Floor)", ServerSim, PlayerCapacity, LowerBetter, Count, "Ticks missing the 30 Hz official server floor."),
    ServerHitchesOver50Ms => ("server_hitches_over_50_ms", "Server Hitches >50 ms", ServerSim, CombatFairness, LowerBetter, Count, "Noticeable server pauses that disrupt movement and projectile timing."),
    ServerHitchesOver100Ms => ("server_hitches_over_100_ms", "Server Hitches >100 ms", ServerSim, CombatFairness, LowerBetter, Count, "Severe server stalls causing rubber-banding and missed shots."),
    ServerHitchesOver250Ms => ("server_hitches_over_250_ms", "Server Hitches >250 ms", ServerSim, Day30Longevity, LowerBetter, Count, "Quarter-second world freezes usually caused by GC, saves, or mass unstasis."),
    ServerHitchesOver500Ms => ("server_hitches_over_500_ms", "Server Freezes >500 ms", ServerSim, Day30Longevity, LowerBetter, Count, "Half-second server lockups that risk flyer dismounts and raid deaths."),
    ServerWorldClockRate => ("server_world_clock_rate", "World Clock Rate", ServerSim, CombatFairness, TargetParity, SimRatio, "Simulated world seconds per wall second; 1.00 s/s means zero time dilation."),
    ServerDayClockRate => ("server_day_clock_rate", "Game Day Clock Parity", ServerSim, CombatFairness, TargetParity, SimRatio, "Verifies day/night and breeding/spoil timers match real time without drift."),
    ServerPhasePrePhysicsMs => ("server_phase_pre_physics_ms", "Tick Phase: PrePhysics", ServerSim, PlayerCapacity, LowerBetter, Ms, "Actor AI, movement, and blueprint tick work before physics."),
    ServerPhaseDuringPhysicsMs => ("server_phase_during_physics_ms", "Tick Phase: DuringPhysics", ServerSim, PlayerCapacity, LowerBetter, Ms, "PhysX simulation and parallel physics tick work."),
    ServerPhasePostPhysicsMs => ("server_phase_post_physics_ms", "Tick Phase: PostPhysics", ServerSim, PlayerCapacity, LowerBetter, Ms, "Post-physics state resolution, skeletal updates, and attachment sync."),
    ServerPhasePostUpdateWorkMs => ("server_phase_post_update_work_ms", "Tick Phase: PostUpdateWork", ServerSim, PlayerCapacity, LowerBetter, Ms, "End-of-tick cleanup and deferred state updates."),
    ServerPhaseNetTickFlushMs => ("server_phase_net_tick_flush_ms", "Tick Phase: NetTickFlush", ServerSim, PlayerCapacity, LowerBetter, Ms, "Replication serialization and UDP packet flush across all connected players."),
    ServerPhaseGcPauseMs => ("server_phase_gc_pause_ms", "Garbage Collection Pause", ServerSim, Day30Longevity, LowerBetter, Ms, "Stop-the-world UObject GC freeze that grows with structures and uptime."),
    ServerPhysxBroadphaseMs => ("server_physx_broadphase_ms", "PhysX Broadphase Time", ServerSim, Day30Longevity, LowerBetter, Ms, "Spatial acceleration cost that climbs with structure and dino density."),
    ServerPhysxNarrowphaseMs => ("server_physx_narrowphase_ms", "PhysX Narrowphase Time", ServerSim, PlayerCapacity, LowerBetter, Ms, "Exact collision contact generation cost during raids and crowded barns."),
    ServerPhysxFindFloorPerSec => ("server_physx_find_floor_per_sec", "PhysX FindFloor Sweeps/s", ServerSim, PlayerCapacity, LowerBetter, PerSec, "Ground sweep frequency from walking characters and dinos."),
    ServerUObjectCount => ("server_uobject_count", "Live UObject Count", ServerSim, Day30Longevity, LowerBetter, Count, "Total GUObjectArray entries; runaway growth signals object leaks and longer GC pauses."),
    ServerTotalActors => ("server_total_actors", "Total World Actors", ServerSim, Day30Longevity, LowerBetter, Count, "All actors across loaded levels (structures, dinos, players, items)."),
    ServerActiveWildDinos => ("server_active_wild_dinos", "Wild Dinos Count", ServerSim, Day30Longevity, TargetParity, Count, "Wild ecosystem population; confirms healthy spawns without runaway overflow."),
    ServerActiveTames => ("server_active_tames", "Tamed Dinos Count", ServerSim, Day30Longevity, TargetParity, Count, "Tamed creature population driving AI, stasis, and breeding load."),
    ServerStructureCount => ("server_structure_count", "World Structure Count", ServerSim, Day30Longevity, TargetParity, Count, "Total placed building pieces driving memory, replication, and save size."),
    ServerOpenBedCount => ("server_open_bed_count", "Open Beds & Bags Count", ServerSim, Day30Longevity, TargetParity, Count, "Registered beds in AL_BEDS tracked in O(1) for instant map respawn."),
    ServerPmuInstructionsPerTick => ("server_pmu_instructions_per_tick", "Game Thread Instructions/Tick", ServerSim, HostingEconomics, LowerBetter, Count, "Hardware-retired CPU instructions per tick; direct measure of real work removed."),
    ServerPmuCyclesPerTick => ("server_pmu_cycles_per_tick", "Game Thread Cycles/Tick", ServerSim, HostingEconomics, LowerBetter, Count, "CPU clock cycles consumed per tick independent of wall-clock noise."),
    ServerPmuIpc => ("server_pmu_ipc", "Game Thread IPC", ServerSim, HostingEconomics, HigherBetter, Ipc, "Instructions per cycle; low IPC exposes pointer-chasing and cache-miss stalls."),
    ServerPmuLlcMissPct => ("server_pmu_llc_miss_pct", "Last-Level Cache Miss Rate", ServerSim, HostingEconomics, LowerBetter, Percent, "Memory-bound stall rate on large actor arrays."),
    ServerCpuPct => ("server_cpu_pct", "Server Process CPU %", ServerSim, HostingEconomics, LowerBetter, Percent, "Total CPU utilization across game, physics, and worker threads."),
    ServerCtxSwitchesPerSec => ("server_ctx_switches_per_sec", "Context Switches/s", ServerSim, HostingEconomics, LowerBetter, PerSec, "Scheduler and futex contention rate on shared hosts."),
    ServerTelemetryCostUsPerMin => ("server_telemetry_cost_us_per_min", "Telemetry Self-Overhead", ServerSim, HostingEconomics, LowerBetter, UsPerMin, "Proves continuous server telemetry stays well under 0.1% of game-thread time."),

    // =========================================================================
    // Pillar 2 — Server Capacity & Load-Scaling Curves (16 metrics)
    // =========================================================================
    CapacityOnlinePlayers => ("capacity_online_players", "Online Players", Capacity, PlayerCapacity, HigherBetter, Count, "Concurrent connected players currently active on the map."),
    CapacityMaxPlayers30Hz => ("capacity_max_players_30hz", "Max Players @ 30 Hz", Capacity, PlayerCapacity, HigherBetter, Count, "Highest concurrent player count holding official 30 Hz floor (p99 <= 33.3 ms)."),
    CapacityMaxPlayers60Hz => ("capacity_max_players_60hz", "Max Players @ 60 Hz", Capacity, PlayerCapacity, HigherBetter, Count, "Highest concurrent player count holding smooth 60 Hz PvP (p99 <= 16.7 ms)."),
    CapacityMaxPlayers120Hz => ("capacity_max_players_120hz", "Max Players @ 120 Hz", Capacity, PlayerCapacity, HigherBetter, Count, "Highest concurrent player count holding esports-grade 120 Hz (p99 <= 8.33 ms)."),
    CapacityPlayersPerVcpu => ("capacity_players_per_vcpu", "Players per vCPU Core", Capacity, HostingEconomics, HigherBetter, Count, "Compute density showing how many players one rented core supports."),
    CapacityMapsPer64GbHost => ("capacity_maps_per_64gb_host", "Maps per 64 GB Host", Capacity, HostingEconomics, HigherBetter, Count, "Cluster packing density on a standard 64 GB bare-metal or VPS node."),
    CapacityDollarsPerPlayerMonth => ("capacity_dollars_per_player_month", "Hosting Cost per Player/Month", Capacity, HostingEconomics, LowerBetter, DollarsPerPlayerMonth, "Real dollar cost per concurrent slot on production hardware."),
    CapacityMarginalGtUsPerPlayer => ("capacity_marginal_gt_us_per_player", "Marginal Game-Thread Cost/Player", Capacity, PlayerCapacity, LowerBetter, Us, "Additional microseconds per tick added by each extra player."),
    CapacityMarginalRamMbPerPlayer => ("capacity_marginal_ram_mb_per_player", "Marginal RAM per Player", Capacity, HostingEconomics, LowerBetter, Mb, "Extra server memory consumed per additional connected player."),
    CapacityMarginalNetKbpsPerPlayer => ("capacity_marginal_net_kbps_per_player", "Marginal Bandwidth per Player", Capacity, HostingEconomics, LowerBetter, KbPerSec, "Additional outbound network bandwidth required per player."),
    CapacityMarginalPacketsPerPlayer => ("capacity_marginal_packets_per_player", "Marginal Packets/s per Player", Capacity, PlayerCapacity, LowerBetter, PerSec, "Packet rate scaling per player; exposes O(N^2) replication fan-out."),
    CapacityDensitySpreadTickMs => ("capacity_density_spread_tick_ms", "Spread 100-Player Tick Time", Capacity, PlayerCapacity, LowerBetter, Ms, "Tick cost when players explore across the map, stressing unstasis and paging."),
    CapacityDensityClusteredTickMs => ("capacity_density_clustered_tick_ms", "Clustered Raid Zone Tick Time", Capacity, PlayerCapacity, LowerBetter, Ms, "Tick cost when 100 players stack in a single 200 m PvP raid zone."),
    CapacityStructureScaleTickMs => ("capacity_structure_scale_tick_ms", "100k-Structure Tick Time", Capacity, Day30Longevity, LowerBetter, Ms, "Server tick degradation on mature servers with massive megabases."),
    CapacityTameScaleTickMs => ("capacity_tame_scale_tick_ms", "2,000-Tame Tick Time", Capacity, Day30Longevity, LowerBetter, Ms, "Tick cost under large-tribe breeding barns and crowded tame pens."),
    CapacityTurretRaidTickMs => ("capacity_turret_raid_tick_ms", "500-Turret Raid Tick Time", Capacity, PlayerCapacity, LowerBetter, Ms, "Worst-case PvP raid tick cost with turrets firing, rockets, and explosions."),

    // =========================================================================
    // Pillar 3 — Server Memory, Storage & Day-30 Aging (21 metrics)
    // =========================================================================
    ServerRssMb => ("server_rss_mb", "Server Resident RAM (RSS)", MemoryStorage, HostingEconomics, LowerBetter, Mb, "Physical memory held by the map process; dictates host capacity."),
    ServerPssMb => ("server_pss_mb", "Server Proportional RAM (PSS)", MemoryStorage, HostingEconomics, LowerBetter, Mb, "True share of physical RAM accounting for shared libraries across maps."),
    ServerPrivateDirtyMb => ("server_private_dirty_mb", "Server Private Dirty RAM", MemoryStorage, HostingEconomics, LowerBetter, Mb, "Unshareable heap/world pages that cannot be deduplicated across cluster maps."),
    ServerSharedCleanMb => ("server_shared_clean_mb", "Server Shared Clean RAM", MemoryStorage, HostingEconomics, HigherBetter, Mb, "Read-only pages shared across multiple map instances on the same host."),
    ServerSwapMb => ("server_swap_mb", "Server Swapped RAM", MemoryStorage, HostingEconomics, LowerBetter, Mb, "Cold pages pushed to swap/zswap; excessive active swap hurts latency."),
    ServerPeakRssMb => ("server_peak_rss_mb", "Peak RSS (Boot/Save/GC)", MemoryStorage, HostingEconomics, LowerBetter, Mb, "High-water memory mark that triggers OOM kills if host headroom is tight."),
    ServerJemallocFragmentationRatio => ("server_jemalloc_fragmentation_ratio", "Allocator Fragmentation Ratio", MemoryStorage, Day30Longevity, LowerBetter, Ratio, "Resident-to-active heap ratio; climbs over multi-day uptime if memory fragments."),
    ServerZswapStoredMb => ("server_zswap_stored_mb", "zswap Stored Pages", MemoryStorage, HostingEconomics, TargetParity, Mb, "Uncompressed cold pages offloaded into kernel zswap."),
    ServerZswapPoolMb => ("server_zswap_pool_mb", "zswap Compressed Pool", MemoryStorage, HostingEconomics, LowerBetter, Mb, "Actual RAM consumed by zswap compressed pool on the host."),
    ServerZswapCompressionRatio => ("server_zswap_compression_ratio", "zswap Compression Ratio", MemoryStorage, HostingEconomics, HigherBetter, Ratio, "How much RAM zswap saves on cold UE4 world data."),
    ServerZswapPageInsPerSec => ("server_zswap_page_ins_per_sec", "zswap Page-Ins/s", MemoryStorage, Day30Longevity, LowerBetter, PerSec, "Decompression faults during active play; spikes indicate working set overflow."),
    ServerMajorFaultsPerSec => ("server_major_faults_per_sec", "Major Page Faults/s", MemoryStorage, Day30Longevity, LowerBetter, PerSec, "Blocking disk/swap page faults that directly stall the game thread."),
    ServerMinorFaultsPerSec => ("server_minor_faults_per_sec", "Minor Page Faults/s", MemoryStorage, HostingEconomics, LowerBetter, PerSec, "Soft page faults from allocations and fork Copy-on-Write churn."),
    ServerThreadsCount => ("server_threads_count", "Server Thread Count", MemoryStorage, HostingEconomics, LowerBetter, Count, "OS threads spawned by the server; detects thread leaks."),
    ServerSaveSizeMb => ("server_save_size_mb", "World Save Size (.ark)", MemoryStorage, Day30Longevity, LowerBetter, Mb, "On-disk `.ark` world save footprint driving boot and autosave times."),
    ServerAutosaveFreezeMs => ("server_autosave_freeze_ms", "Autosave Game-Thread Freeze", MemoryStorage, Day30Longevity, LowerBetter, Ms, "Pause felt by players when autosave fires; fork-save keeps this near 10 ms."),
    ServerAutosaveWallMs => ("server_autosave_wall_ms", "Autosave Background Wall Time", MemoryStorage, Day30Longevity, LowerBetter, Ms, "Total time for forked child process to serialize, fsync, and atomically swap `.ark`."),
    ServerAutosaveForkCowMb => ("server_autosave_fork_cow_mb", "Autosave Fork CoW RAM Spike", MemoryStorage, HostingEconomics, LowerBetter, Mb, "Extra dirty pages duplicated while background autosave child runs."),
    ServerDiskReadBps => ("server_disk_read_bps", "Server Disk Read Throughput", MemoryStorage, HostingEconomics, LowerBetter, BytesPerSec, "Storage read pressure during boot, map streaming, and mod loading."),
    ServerDiskWriteBps => ("server_disk_write_bps", "Server Disk Write Throughput", MemoryStorage, HostingEconomics, LowerBetter, BytesPerSec, "Storage write load from autosaves, logs, and analytics."),
    ServerSoakRssSlopeMbPerHour => ("server_soak_rss_slope_mb_per_hour", "24h Soak Memory Leak Slope", MemoryStorage, Day30Longevity, LowerBetter, PerHour, "Rate of RSS growth over continuous uptime; should sit near 0 MB/hr."),

    // =========================================================================
    // Pillar 4 — Networking, Combat & Hitreg (23 metrics)
    // =========================================================================
    NetOutboundMbps => ("net_outbound_mbps", "Server Outbound Bandwidth", NetworkCombat, HostingEconomics, LowerBetter, Mbps, "Total server egress bandwidth across all players."),
    NetInboundMbps => ("net_inbound_mbps", "Server Inbound Bandwidth", NetworkCombat, HostingEconomics, LowerBetter, Mbps, "Total client input/RPC ingress bandwidth."),
    NetKbpsPerPlayer => ("net_kbps_per_player", "Bandwidth per Player", NetworkCombat, CombatFairness, LowerBetter, KbPerSec, "Per-player replication budget; exceeding connection caps causes rubber-banding."),
    NetPacketsOutPerSec => ("net_packets_out_per_sec", "Outbound Packets/s", NetworkCombat, PlayerCapacity, LowerBetter, PerSec, "UDP sendto syscall rate across the cluster."),
    NetPacketsInPerSec => ("net_packets_in_per_sec", "Inbound Packets/s", NetworkCombat, PlayerCapacity, LowerBetter, PerSec, "UDP recvfrom rate from connected players."),
    NetSaturatedConnsPct => ("net_saturated_conns_pct", "Saturated Connections %", NetworkCombat, CombatFairness, LowerBetter, Percent, "Share of connections hitting bandwidth cap and dropping entity updates."),
    NetOpenChannelsPerPlayer => ("net_open_channels_per_player", "Open Actor Channels/Player", NetworkCombat, PlayerCapacity, LowerBetter, Count, "Active replicated UActorChannels per player in dense bases."),
    NetFlushMs => ("net_flush_ms", "NetDriver Flush Time", NetworkCombat, PlayerCapacity, LowerBetter, Ms, "CPU time spent packing and flushing network bunches per tick."),
    NetSyncHzNear => ("net_sync_hz_near", "Entity Sync Rate (<50 m)", NetworkCombat, CombatFairness, HigherBetter, Hz, "How smoothly nearby dinos and enemies update during close-range combat."),
    NetSyncHzMid => ("net_sync_hz_mid", "Entity Sync Rate (50-150 m)", NetworkCombat, CombatFairness, HigherBetter, Hz, "Update rate at bow, crossbow, and sniper engagement distances."),
    NetSyncHzFar => ("net_sync_hz_far", "Entity Sync Rate (>150 m)", NetworkCombat, CombatFairness, HigherBetter, Hz, "Long-range flyer and scout update cadence."),
    NetRubberbandCount => ("net_rubberband_count", "Rubber-Banding Corrections", NetworkCombat, CombatFairness, LowerBetter, Count, "Server movement snapbacks felt by players under latency or lag."),
    NetRubberbandMeanCm => ("net_rubberband_mean_cm", "Rubber-Banding Distance", NetworkCombat, CombatFairness, LowerBetter, Cm, "Average snapback distance when movement desyncs."),
    CombatHitboxLagCm => ("combat_hitbox_lag_cm", "Hitbox Bone Lag (cm)", NetworkCombat, CombatFairness, LowerBetter, Cm, "Gap between where a creature's head appears on screen vs server collision."),
    CombatHitregSettleMs => ("combat_hitreg_settle_ms", "Hitreg Settle Latency", NetworkCombat, CombatFairness, LowerBetter, Ms, "Delay from arrow claim to damage confirmation; target is 0 ms for single shots."),
    CombatShotsJudged => ("combat_shots_judged", "Hitreg Shots Judged", NetworkCombat, CombatFairness, HigherBetter, Count, "Total projectile hit claims processed by the server hit judge."),
    CombatClientAssistedHits => ("combat_client_assisted_hits", "Client-Assisted Hits Applied", NetworkCombat, CombatFairness, HigherBetter, Count, "Valid shots that stock ARK would have missed as ghost hits, rescued cleanly."),
    CombatInstantSettlePct => ("combat_instant_settle_pct", "Instant 0 ms Settle Rate", NetworkCombat, CombatFairness, HigherBetter, Percent, "Percentage of hit claims settled immediately without waiting for multi-arrow expiry."),
    CombatBrokenArrowFallbacks => ("combat_broken_arrow_fallbacks", "Broken-Arrow Damage Fallbacks", NetworkCombat, CombatFairness, TargetParity, Count, "Hits rescued via ApplyPointDamage when an arrow broke on impact before claim replay."),
    CombatGhostShotPct => ("combat_ghost_shot_pct", "Ghost Shot / Dropped Hit Rate", NetworkCombat, CombatFairness, LowerBetter, Percent, "Percentage of on-target player shots that deal zero damage."),
    CombatReloadLockResyncs => ("combat_reload_lock_resyncs", "Reload-Lock Resyncs Sent", NetworkCombat, CombatFairness, TargetParity, Count, "Automatic ClientSetClipAmmo fixes preventing phantom-empty gun/bow lockups."),
    CombatNetrateSyncedTargets => ("combat_netrate_synced_targets", "High-Rate Synced Combat Targets", NetworkCombat, CombatFairness, TargetParity, Count, "Nearby creatures boosted to full combat replication & animated hitboxes."),
    CombatNetrateTickMs => ("combat_netrate_tick_ms", "Netrate Pass Cost", NetworkCombat, PlayerCapacity, LowerBetter, Ms, "Game-thread time spent maintaining nearby combat sync and animated hitboxes."),

    // =========================================================================
    // Pillar 5 — Client Full-Stack: Real GPU + CPU + VRAM + Pacing (34 metrics)
    // =========================================================================
    ClientAvgFps => ("client_avg_fps", "Client Average FPS", ClientGpuCpu, ClientSmoothness, HigherBetter, Fps, "Headline frame rate across the benchmark scene."),
    ClientMedianFps => ("client_median_fps", "Client Median FPS", ClientGpuCpu, ClientSmoothness, HigherBetter, Fps, "Typical sustained frame rate unaffected by short bursts."),
    ClientOnePctLowFps => ("client_one_pct_low_fps", "Client 1% Low FPS", ClientGpuCpu, ClientSmoothness, HigherBetter, Fps, "Average FPS of the slowest 1% frames; directly matches perceived smoothness."),
    ClientPointOnePctLowFps => ("client_point_one_pct_low_fps", "Client 0.1% Low FPS", ClientGpuCpu, ClientSmoothness, HigherBetter, Fps, "Average FPS of the slowest 0.1% frames; exposes severe fly-in and shader stutters."),
    ClientFrameTimeP50Ms => ("client_frame_time_p50_ms", "Client Frame Time p50", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Median frame pacing interval."),
    ClientFrameTimeP95Ms => ("client_frame_time_p95_ms", "Client Frame Time p95", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Upper-tail frame duration during camera turns and dense scenes."),
    ClientFrameTimeP99Ms => ("client_frame_time_p99_ms", "Client Frame Time p99", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "99th percentile frame time corresponding to 1% low responsiveness."),
    ClientFrameTimeP999Ms => ("client_frame_time_p999_ms", "Client Frame Time p99.9", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Extreme frame-time spike threshold during streaming and combat."),
    ClientFrameTimeMaxMs => ("client_frame_time_max_ms", "Client Max Frame Hitch", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Single worst visual freeze during the run."),
    ClientFrameJitterMs => ("client_frame_jitter_ms", "Client Frame Jitter", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Mean frame-to-frame delta; high jitter feels choppy even at high Avg FPS."),
    ClientStutterFramesPerMin => ("client_stutter_frames_per_min", "Stutter Frames/min (>2x Median)", ClientGpuCpu, ClientSmoothness, LowerBetter, PerMin, "Frequency of perceptible frame-pacing stutters per minute of play."),
    ClientMicroHitches33Ms => ("client_micro_hitches_33ms", "Micro-Hitches (>33 ms)", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Frames dropping below 30 FPS equivalent."),
    ClientMacroHitches100Ms => ("client_macro_hitches_100ms", "Macro-Hitches (>100 ms)", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Hard visual pauses lasting over a tenth of a second."),
    ClientFreezes500Ms => ("client_freezes_500ms", "Client Freezes (>500 ms)", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Half-second screen lockups during megabase render or shader compiles."),
    ClientFlyInHitchMs => ("client_fly_in_hitch_ms", "Megabase Fly-In Hitch", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Worst hitch when flying into a 20k-piece base at 300% speed."),
    ClientGameThreadMs => ("client_game_thread_ms", "Client Game Thread", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Client CPU game-thread time per frame."),
    ClientGameThreadMcycles => ("client_game_thread_mcycles", "Client Game Thread Mcycles", ClientGpuCpu, ClientSmoothness, LowerBetter, Mcycles, "Clock-invariant CPU work on the client game thread."),
    ClientRenderThreadMs => ("client_render_thread_ms", "Client Render Thread", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Visibility culling, shadow setup, and draw submission time."),
    ClientRenderThreadMcycles => ("client_render_thread_mcycles", "Client Render Thread Mcycles", ClientGpuCpu, ClientSmoothness, LowerBetter, Mcycles, "Clock-invariant CPU work on the client render thread."),
    ClientRhiThreadMs => ("client_rhi_thread_ms", "Client RHI Thread", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Graphics driver command-list submission cost (D3D11 vs Vulkan)."),
    ClientGpuFrameMs => ("client_gpu_frame_ms", "Client GPU Frame Time", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Actual GPU hardware execution time per frame."),
    ClientGpuBoundPct => ("client_gpu_bound_pct", "GPU-Bound Frames %", ClientGpuCpu, ClientSmoothness, TargetParity, Percent, "Share of frames bottlenecked by GPU rather than CPU game/render threads."),
    ClientInputLatencyMs => ("client_input_latency_ms", "Input-to-Photon Latency", ClientGpuCpu, CombatFairness, LowerBetter, Ms, "End-to-end mouse click to screen response latency."),
    ClientDrawCalls => ("client_draw_calls", "Draw Calls/Frame", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Total API draw calls; reduced sharply by megabase chunk merging."),
    ClientInstancedMergeRatio => ("client_instanced_merge_ratio", "Base Chunk Merge Ratio", ClientGpuCpu, ClientSmoothness, HigherBetter, Ratio, "Raw structure count divided by merged draw batches."),
    ClientTriangles => ("client_triangles", "Triangles/Frame", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Geometry submitted to the GPU each frame."),
    ClientOcclusionQueries => ("client_occlusion_queries", "Occlusion Queries/Frame", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Per-primitive GPU visibility queries that stall D3D11 around huge bases."),
    ClientShadowPassMs => ("client_shadow_pass_ms", "Shadow Pass Time", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Time spent rendering directional and point-light shadow maps."),
    ClientPsoStallCount => ("client_pso_stall_count", "Shader/PSO Compile Stalls", ClientGpuCpu, ClientSmoothness, LowerBetter, Count, "Number of mid-frame pipeline compilation hitches."),
    ClientPsoStallMs => ("client_pso_stall_ms", "Total Shader/PSO Stall Time", ClientGpuCpu, ClientSmoothness, LowerBetter, Ms, "Cumulative frame-freeze time lost to shader compilation."),
    ClientVramUsedMb => ("client_vram_used_mb", "Dedicated VRAM Used", ClientGpuCpu, ClientSmoothness, LowerBetter, Mb, "GPU memory footprint; exceeding budget triggers PCIe thrashing."),
    ClientVramSpillMb => ("client_vram_spill_mb", "Shared System VRAM Spill", ClientGpuCpu, ClientSmoothness, LowerBetter, Mb, "Overflow into system RAM that collapses 1% lows on 8 GB GPUs."),
    ClientGpuUtilPct => ("client_gpu_util_pct", "GPU Utilization", ClientGpuCpu, ClientSmoothness, HigherBetter, Percent, "Shows whether the GPU is well-fed instead of starved by CPU/driver overhead."),
    ClientGpuPowerW => ("client_gpu_power_w", "GPU Power Draw", ClientGpuCpu, ClientSmoothness, LowerBetter, Watts, "Board power draw during gameplay."),
    ClientFpsPerWatt => ("client_fps_per_watt", "GPU Efficiency (FPS/W)", ClientGpuCpu, ClientSmoothness, HigherBetter, Ratio, "Frames delivered per watt of GPU power."),
    ClientGpuTempC => ("client_gpu_temp_c", "GPU Temperature", ClientGpuCpu, ClientSmoothness, LowerBetter, Celsius, "Thermal headroom during sustained play."),
    ClientWorkingSetMb => ("client_working_set_mb", "Client Process RAM", ClientGpuCpu, Day30Longevity, LowerBetter, Mb, "Client working set memory footprint."),
    ClientDiskReadMbps => ("client_disk_read_mbps", "Client Asset Read Rate", ClientGpuCpu, TimeToFun, LowerBetter, Mbps, "Disk I/O demand during map loads and streaming."),

    // =========================================================================
    // Pillar 6 — Player Journey & UX Friction (12 metrics)
    // =========================================================================
    JourneyLaunchToMenuS => ("journey_launch_to_menu_s", "Cold Launch to Main Menu", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Wait time from clicking Play to an interactive main menu."),
    JourneyMenuFreezeMs => ("journey_menu_freeze_ms", "Main Menu Freeze", PlayerJourney, TimeToFun, LowerBetter, Ms, "Worst UI lockup after the main menu appears."),
    JourneyBrowserDiscoveryS => ("journey_browser_discovery_s", "Server Browser Discovery Time", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Seconds until target servers appear in the in-game browser."),
    JourneyBrowserUdpLossPct => ("journey_browser_udp_loss_pct", "Browser Router-Flood Loss %", PlayerJourney, TimeToFun, LowerBetter, Percent, "Packet loss triggered by stock ARK's server browser query storm."),
    JourneyBrowserWorstFrameMs => ("journey_browser_worst_frame_ms", "Server Browser Scroll Worst Frame", PlayerJourney, TimeToFun, LowerBetter, Ms, "UI stutter when scrolling thousands of servers."),
    JourneyModSyncS => ("journey_mod_sync_s", "Missing Mod Auto-Sync Time", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Time to download and mount missing Workshop mods without restarting."),
    JourneyJoinToBodyS => ("journey_join_to_body_s", "Click Join to In-Body", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Total connect, map load, replication, and spawn time."),
    JourneyClusterTransferS => ("journey_cluster_transfer_s", "Cross-Map Cluster Transfer", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Time to travel between cluster maps at an obelisk or transmitter."),
    JourneyBedRespawnS => ("journey_bed_respawn_s", "Death to Bed Respawn", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Downtime between dying and waking up at a tribe bed."),
    JourneyBedFastTravelS => ("journey_bed_fast_travel_s", "Bed Fast-Travel Time", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Seconds to fast-travel between beds across the map."),
    JourneyCrashRejoinS => ("journey_crash_rejoin_s", "Crash to Back-in-Body Rejoin", PlayerJourney, TimeToFun, LowerBetter, Seconds, "Proves 0-second stale-session lockout after an unexpected client crash."),
    JourneyAltTabRecoveryMs => ("journey_alt_tab_recovery_ms", "Alt-Tab Recovery Time", PlayerJourney, TimeToFun, LowerBetter, Ms, "Delay and stability when switching windows out of and back into ARK."),

    // =========================================================================
    // Pillar 7 — Operations, Reliability & Velocity (9 metrics)
    // =========================================================================
    OpsClusterRolloutS => ("ops_cluster_rollout_s", "6-Map Live Patch Rollout", OpsReliability, TimeToFun, LowerBetter, Seconds, "End-to-end time to stage and hot-swap a server fix across all maps."),
    OpsHotSwapPauseMs => ("ops_hot_swap_pause_ms", "In-Process Hot-Swap Pause", OpsReliability, TimeToFun, LowerBetter, Ms, "Brief tick pause while swapping libarkfix/liblivemods with 0 player disconnects."),
    OpsClientDllReloadS => ("ops_client_dll_reload_s", "Live Client DLL Reload Time", OpsReliability, TimeToFun, LowerBetter, Seconds, "Seconds for connected players to receive and activate a signed client patch."),
    OpsClientReloadHitchMs => ("ops_client_reload_hitch_ms", "Client Hot-Reload Frame Hitch", OpsReliability, ClientSmoothness, LowerBetter, Ms, "Worst frame hitch while swapping ark_payload.dll in-game."),
    OpsLiveModMountS => ("ops_live_mod_mount_s", "Live Mod Mount Time (0 Restarts)", OpsReliability, TimeToFun, LowerBetter, Seconds, "Seconds to add a Workshop mod to a live map without kicking players."),
    OpsAutoRollbackS => ("ops_auto_rollback_s", "Automatic Rollback Time", OpsReliability, TimeToFun, LowerBetter, Seconds, "Recovery speed if a canary or crash check fails during rollout."),
    OpsProofLoopS => ("ops_proof_loop_s", "Edit-to-Live-Proof Wall Time", OpsReliability, TimeToFun, LowerBetter, Seconds, "Engineering feedback loop duration from code edit to proven live result."),
    OpsCrashesPer100PlayerHours => ("ops_crashes_per_100_player_hours", "Crash Rate (/100 Player-Hours)", OpsReliability, Day30Longevity, LowerBetter, CrashesPer100PlayerHours, "Real stability seen by players across extended sessions."),
    OpsUptimePct => ("ops_uptime_pct", "Cluster Uptime %", OpsReliability, TimeToFun, HigherBetter, Percent, "Percentage of time all cluster maps stay reachable and playable."),
}

impl fmt::Display for MetricId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

/// Returns metadata for every metric in the compile-time catalog.
pub fn all_meta() -> Vec<MetricMeta> {
    MetricId::ALL.iter().map(|id| id.meta()).collect()
}

/// Returns metadata for every metric belonging to `pillar`.
pub fn by_pillar(pillar: Pillar) -> Vec<MetricMeta> {
    MetricId::ALL
        .iter()
        .map(|id| id.meta())
        .filter(|m| m.pillar == pillar)
        .collect()
}

/// Returns metadata for every metric mapped to `outcome`.
pub fn by_outcome(outcome: HumanOutcome) -> Vec<MetricMeta> {
    MetricId::ALL
        .iter()
        .map(|id| id.meta())
        .filter(|m| m.outcome == outcome)
        .collect()
}

#[cfg(test)]
mod catalog_tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_count_uniqueness_and_roundtrip() {
        assert_eq!(MetricId::ALL.len(), 158);
        let mut keys = HashSet::new();
        for &id in MetricId::ALL {
            let meta = id.meta();
            assert_eq!(meta.id, id);
            assert_eq!(meta.key, id.key());
            assert!(keys.insert(meta.key), "duplicate key {}", meta.key);
            assert_eq!(MetricId::from_key(meta.key), Some(id), "roundtrip {}", meta.key);
            assert_eq!(MetricId::from_key(id.key()), Some(id));
        }
        assert_eq!(keys.len(), MetricId::ALL.len());
    }
}

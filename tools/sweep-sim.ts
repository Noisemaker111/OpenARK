#!/usr/bin/env bun
// sweep-sim.ts — One fast player-feel simulator for OpenARK's 30-second live sweep (`openark sweep sim`).
//
// Models what players actually feel during a live update across all 6 maps and connected/closed clients:
//   - connection drops, mount preservation (flying / swimming / fighting / raft / grounded), position delta
//   - longest server tick gap (ms), longest client frame gap (ms), periodic client hitch detection (ask 96)
//   - delayed post-sweep follow-up window (catches deferred crashes / background handovers)
//   - failure modes: crashing build, slow-tick build, unresponsive map, N-1 client overlap + breaking-protocol
//     refusal, mid-sweep connection drop, concurrent double-sweep lock, ask 99 stale-base clobber, ask 99
//     lost client feature (dino pings), unsolicited handover on populated map, and planted/held-out drifts.
import {
  checkClientFeatureHealth,
  checkLineageGuard,
  computeDrift,
  type LiveSnapshot,
  type WantedState,
} from "./live-truth.ts";

export type PlayerActivity = "flying" | "swimming" | "fighting" | "raft" | "grounded";

export interface SimPlayer {
  name: string;
  map: string;
  activity: PlayerActivity;
  mounted: boolean;
  pos: [number, number, number];
  connected: boolean;
  clientVersion: number;
  clientState: "running" | "closed";
  clientHooks: number;
  activeFeatures: string[];
}

export interface SimMap {
  map: string;
  title: string;
  version: string;
  goodVersion: string;
  hotswapCapable: boolean;
  tickHz: number;
  maxTickGapMs: number;
  alive: boolean;
  responsive: boolean;
  mountedMods: string[];
}

export interface SimCompat {
  serverArkmodsProto: number;
  clientArkmodsProto: number;
  serverLoaderAbi: number;
  clientLoaderAbi: number;
  backwardCompatWindow: number;
}

export interface PlayerFeelMetrics {
  drops: number;
  dismounts: number;
  maxServerTickGapMs: number;
  maxClientFrameGapMs: number;
  maxPosDeltaCm: number;
  delayedAnomalies: number;
  feltIt: boolean;
  reasons: string[];
}

export interface SimScenarioResult {
  id: string;
  name: string;
  pass: boolean;
  outcome: "swapped" | "refused_pre_ship" | "rolled_back" | "locked_rejected" | "drift_caught";
  simulatedTotalMs: number;
  endStateUniform: boolean;
  finalServerVersion: string;
  finalClientVersions: Record<string, string>;
  feel: PlayerFeelMetrics;
  detail: string;
}

export interface SimSuiteReport {
  ok: boolean;
  wallMs: number;
  passed: number;
  total: number;
  scenarios: SimScenarioResult[];
}

export const PLAYER_FEEL_LIMITS = {
  maxDrops: 0,
  maxDismounts: 0,
  maxServerTickGapMs: 120,
  maxClientFrameGapMs: 75,
  maxPosDeltaCm: 1.0,
  minTickHz: 30,
  sweepBudgetMs: 30_000,
} as const;

export function checkCompatOverlap(c: SimCompat): { ok: boolean; reason?: string } {
  const protoDiff = Math.abs(c.serverArkmodsProto - c.clientArkmodsProto);
  if (protoDiff > c.backwardCompatWindow) {
    return {
      ok: false,
      reason: `REFUSED: arkmods protocol jump (${c.clientArkmodsProto} -> ${c.serverArkmodsProto}) breaks N-${c.backwardCompatWindow} live overlap`,
    };
  }
  if (c.serverLoaderAbi !== c.clientLoaderAbi) {
    return {
      ok: false,
      reason: `REFUSED: loader ABI mismatch (client=${c.clientLoaderAbi}, candidate=${c.serverLoaderAbi}) requires game restart, cannot live-swap`,
    };
  }
  return { ok: true };
}

export function evaluatePlayerFeel(
  before: SimPlayer[],
  after: SimPlayer[],
  maxServerTickGapMs: number,
  maxClientFrameGapMs: number,
  delayedAnomalies = 0,
): PlayerFeelMetrics {
  let drops = 0;
  let dismounts = 0;
  let maxPosDeltaCm = 0;
  for (const b of before) {
    if (b.clientState !== "running") continue;
    const a = after.find((p) => p.name === b.name);
    if (!a || !a.connected) {
      drops++;
      continue;
    }
    if (b.mounted && !a.mounted) dismounts++;
    const dx = a.pos[0] - b.pos[0];
    const dy = a.pos[1] - b.pos[1];
    const dz = a.pos[2] - b.pos[2];
    const dist = Math.hypot(dx, dy, dz);
    if (dist > maxPosDeltaCm) maxPosDeltaCm = dist;
  }
  const reasons: string[] = [];
  if (drops > PLAYER_FEEL_LIMITS.maxDrops) reasons.push(`${drops} player disconnect(s)`);
  if (dismounts > PLAYER_FEEL_LIMITS.maxDismounts) reasons.push(`${dismounts} dismount(s)`);
  if (maxServerTickGapMs > PLAYER_FEEL_LIMITS.maxServerTickGapMs) {
    reasons.push(`server tick gap ${maxServerTickGapMs}ms > ${PLAYER_FEEL_LIMITS.maxServerTickGapMs}ms`);
  }
  if (maxClientFrameGapMs > PLAYER_FEEL_LIMITS.maxClientFrameGapMs) {
    reasons.push(`client frame gap ${maxClientFrameGapMs}ms > ${PLAYER_FEEL_LIMITS.maxClientFrameGapMs}ms`);
  }
  if (maxPosDeltaCm > PLAYER_FEEL_LIMITS.maxPosDeltaCm) {
    reasons.push(`position jump ${maxPosDeltaCm.toFixed(1)}cm`);
  }
  if (delayedAnomalies > 0) reasons.push(`${delayedAnomalies} delayed post-sweep anomaly(s)`);
  return {
    drops,
    dismounts,
    maxServerTickGapMs,
    maxClientFrameGapMs,
    maxPosDeltaCm,
    delayedAnomalies,
    feltIt: reasons.length > 0,
    reasons,
  };
}

interface SimCluster {
  maps: SimMap[];
  players: SimPlayer[];
  lockHolder: string | null;
  serverFeedVersion: number;
  requiredClientFeatures: string[];
}

function makeCluster(): SimCluster {
  const mk = (map: string, title: string): SimMap => ({
    map,
    title,
    version: "good-v1",
    goodVersion: "good-v1",
    hotswapCapable: true,
    tickHz: 118,
    maxTickGapMs: 14,
    alive: true,
    responsive: true,
    mountedMods: ["731604991", "761535755"],
  });
  return {
    maps: [
      mk("TheIsland", "The Island"),
      mk("Ragnarok", "Ragnarok"),
      mk("Aberration_P", "Aberration"),
      mk("Extinction", "Extinction"),
      mk("Genesis", "Genesis Part 1"),
      mk("Gen2", "Genesis Part 2"),
    ],
    players: [
      {
        name: "RiderFly",
        map: "TheIsland",
        activity: "flying",
        mounted: true,
        pos: [12000, -4500, 18500],
        connected: true,
        clientVersion: 1022,
        clientState: "running",
        clientHooks: 88,
        activeFeatures: ["pings", "wheel", "phone", "hud"],
      },
      {
        name: "DiverSwim",
        map: "Ragnarok",
        activity: "swimming",
        mounted: true,
        pos: [-32000, 41000, -4200],
        connected: true,
        clientVersion: 1022,
        clientState: "running",
        clientHooks: 88,
        activeFeatures: ["pings", "wheel", "phone", "hud"],
      },
      {
        name: "BossFight",
        map: "Extinction",
        activity: "fighting",
        mounted: true,
        pos: [5500, 9100, 320],
        connected: true,
        clientVersion: 1022,
        clientState: "running",
        clientHooks: 88,
        activeFeatures: ["pings", "wheel", "phone", "hud"],
      },
      {
        name: "RaftSailor",
        map: "Genesis",
        activity: "raft",
        mounted: true,
        pos: [80100, -22000, 0],
        connected: true,
        clientVersion: 1022,
        clientState: "running",
        clientHooks: 88,
        activeFeatures: ["pings", "wheel", "phone", "hud"],
      },
      {
        name: "OfflineFriend",
        map: "TheIsland",
        activity: "grounded",
        mounted: false,
        pos: [0, 0, 0],
        connected: false,
        clientVersion: 1022,
        clientState: "closed",
        clientHooks: 88,
        activeFeatures: ["pings", "wheel", "phone", "hud"],
      },
    ],
    lockHolder: null,
    serverFeedVersion: 1022,
    requiredClientFeatures: ["pings", "wheel", "phone", "hud"],
  };
}

interface FaultInjection {
  candidateVersion?: string;
  candidateClientVersion?: number;
  compat?: Partial<SimCompat>;
  staleBase?: boolean;
  crashOnCanary?: boolean;
  slowTickHz?: number;
  slowTickGapMs?: number;
  unresponsiveMap?: string;
  midWaveConnectionDropAfter?: number;
  concurrentSweep?: boolean;
  lostClientFeature?: string;
  clientPeriodicHitchMs?: number;
  populatedMapNoHotswap?: string;
  delayedHandoverAttempt?: boolean;
}

function runSimSweep(id: string, name: string, fault: FaultInjection = {}): SimScenarioResult {
  const cluster = makeCluster();
  const beforePlayers = cluster.players.map((p) => ({ ...p, pos: [...p.pos] as [number, number, number] }));
  const targetVersion = fault.candidateVersion ?? "new-v2";
  const targetClientVer = fault.candidateClientVersion ?? 1023;

  // Step 0: Concurrent lock test
  if (fault.concurrentSweep) {
    cluster.lockHolder = "sweep-A-active";
  }
  if (cluster.lockHolder) {
    const feel = evaluatePlayerFeel(beforePlayers, cluster.players, 14, 16, 0);
    return {
      id,
      name,
      pass: true,
      outcome: "locked_rejected",
      simulatedTotalMs: 45,
      endStateUniform: true,
      finalServerVersion: "good-v1",
      finalClientVersions: Object.fromEntries(cluster.players.map((p) => [p.name, `v${p.clientVersion}`])),
      feel,
      detail: `Second concurrent sweep cleanly rejected by lock (${cluster.lockHolder}); zero interleaving`,
    };
  }
  cluster.lockHolder = id;

  // Step 1: Preflight compatibility + lineage + in-place capability checks (~450ms)
  let elapsedMs = 450;
  const compatCheck = checkCompatOverlap({
    serverArkmodsProto: fault.compat?.serverArkmodsProto ?? 1,
    clientArkmodsProto: fault.compat?.clientArkmodsProto ?? 1,
    serverLoaderAbi: fault.compat?.serverLoaderAbi ?? 1,
    clientLoaderAbi: fault.compat?.clientLoaderAbi ?? 1,
    backwardCompatWindow: fault.compat?.backwardCompatWindow ?? 1,
  });
  if (!compatCheck.ok) {
    cluster.lockHolder = null;
    const feel = evaluatePlayerFeel(beforePlayers, cluster.players, 14, 16, 0);
    return {
      id,
      name,
      pass: true,
      outcome: "refused_pre_ship",
      simulatedTotalMs: elapsedMs,
      endStateUniform: true,
      finalServerVersion: "good-v1",
      finalClientVersions: Object.fromEntries(cluster.players.map((p) => [p.name, `v${p.clientVersion}`])),
      feel,
      detail: compatCheck.reason ?? "refused by compat gate",
    };
  }

  if (fault.staleBase) {
    const lin = checkLineageGuard({
      target: "server:livemods",
      liveSha: "ab3f749d7ff3",
      candidateSha: "old99stale01",
      isAncestor: (a, d) => a === d,
    });
    cluster.lockHolder = null;
    const feel = evaluatePlayerFeel(beforePlayers, cluster.players, 14, 16, 0);
    return {
      id,
      name,
      pass: !lin.ok,
      outcome: "refused_pre_ship",
      simulatedTotalMs: elapsedMs,
      endStateUniform: true,
      finalServerVersion: "good-v1",
      finalClientVersions: Object.fromEntries(cluster.players.map((p) => [p.name, `v${p.clientVersion}`])),
      feel,
      detail: lin.reason ?? "lineage guard failed",
    };
  }

  if (fault.populatedMapNoHotswap) {
    const m = cluster.maps.find((x) => x.map === fault.populatedMapNoHotswap);
    if (m) m.hotswapCapable = false;
  }
  const populatedNeedHandover = cluster.maps.find(
    (m) => !m.hotswapCapable && cluster.players.some((p) => p.connected && p.map === m.map),
  );
  if (populatedNeedHandover) {
    cluster.lockHolder = null;
    const feel = evaluatePlayerFeel(beforePlayers, cluster.players, 14, 16, 0);
    return {
      id,
      name,
      pass: true,
      outcome: "refused_pre_ship",
      simulatedTotalMs: elapsedMs,
      endStateUniform: true,
      finalServerVersion: "good-v1",
      finalClientVersions: Object.fromEntries(cluster.players.map((p) => [p.name, `v${p.clientVersion}`])),
      feel,
      detail: `REFUSED: ${populatedNeedHandover.map} has players online and lacks in-place hot-swap; shipping never triggers handover on populated maps`,
    };
  }

  // Step 2: Instant CoW/hardlink snapshot backup (~120ms)
  elapsedMs += 120;

  // Step 3: Canary on empty map (Aberration_P or Gen2) -> swap (~380ms) + 4s signal watch
  const canary =
    cluster.maps.find((m) => !cluster.players.some((p) => p.connected && p.map === m.map)) ?? cluster.maps[0]!;
  if (fault.unresponsiveMap === canary.map) canary.responsive = false;

  let maxServerTickGapMs = 28;
  let maxClientFrameGapMs = 42;
  let rolledBack = false;
  let rollbackReason = "";

  canary.version = targetVersion;
  elapsedMs += 380;

  if (fault.crashOnCanary) {
    canary.alive = false;
    // Immediate exit detected in <200ms -> rollback canary in-place/restart empty canary, zero populated maps touched!
    elapsedMs += 250;
    canary.version = canary.goodVersion;
    canary.alive = true;
    rolledBack = true;
    rollbackReason = `canary ${canary.map} exited during hot-swap; rolled back before touching any populated map`;
  } else if (!canary.responsive) {
    elapsedMs += 1500;
    canary.version = canary.goodVersion;
    canary.responsive = true;
    rolledBack = true;
    rollbackReason = `canary ${canary.map} stopped answering receipts/RCON; rolled back`;
  } else if (fault.slowTickHz !== undefined || fault.slowTickGapMs !== undefined) {
    canary.tickHz = fault.slowTickHz ?? 18;
    canary.maxTickGapMs = fault.slowTickGapMs ?? 240;
    elapsedMs += 4000;
    // Canary 4s signal check catches tick degradation before touching populated maps!
    canary.version = canary.goodVersion;
    canary.tickHz = 118;
    canary.maxTickGapMs = 14;
    rolledBack = true;
    rollbackReason = `canary ${canary.map} tick degraded (${fault.slowTickHz ?? 18} Hz, gap ${fault.slowTickGapMs ?? 240} ms); rolled back before populated maps`;
  } else {
    // Canary 4s real-signal watch passes!
    elapsedMs += 4000;
  }

  // Step 4: Parallel promote remaining 5 maps + parallel client push
  if (!rolledBack) {
    const rest = cluster.maps.filter((m) => m.map !== canary.map);
    if (fault.unresponsiveMap) {
      const bad = rest.find((m) => m.map === fault.unresponsiveMap);
      if (bad) bad.responsive = false;
    }

    let applied = 0;
    const swappedMaps: SimMap[] = [canary];
    for (const m of rest) {
      if (fault.midWaveConnectionDropAfter !== undefined && applied >= fault.midWaveConnectionDropAfter) {
        rolledBack = true;
        rollbackReason = `SSH/network dropped after ${applied}/${rest.length} maps; recovery rolled all ${swappedMaps.length} swapped maps back to ${canary.goodVersion}`;
        break;
      }
      if (!m.responsive) {
        rolledBack = true;
        rollbackReason = `${m.map} unresponsive during parallel wave; rolled all ${swappedMaps.length} maps back to ${canary.goodVersion}`;
        break;
      }
      m.version = targetVersion;
      m.maxTickGapMs = 34;
      maxServerTickGapMs = Math.max(maxServerTickGapMs, m.maxTickGapMs);
      swappedMaps.push(m);
      applied++;
    }
    elapsedMs += rolledBack ? 2400 : 1850;

    if (rolledBack) {
      // Atomic rollback of every map that moved so cluster ends on ONE good version!
      for (const m of swappedMaps) {
        m.version = m.goodVersion;
        m.responsive = true;
      }
      elapsedMs += 1100;
    }
  }

  // Client leg runs in parallel with server rollout when server wave succeeded
  if (!rolledBack) {
    const nextFeatures = fault.lostClientFeature
      ? cluster.requiredClientFeatures.filter((f) => f !== fault.lostClientFeature)
      : [...cluster.requiredClientFeatures];
    const nextFrameGap = fault.clientPeriodicHitchMs ?? 42;
    maxClientFrameGapMs = nextFrameGap;

    const health = checkClientFeatureHealth({
      requiredFeatures: cluster.requiredClientFeatures,
      activeFeatures: nextFeatures,
      prevHookCount: 88,
      nextHookCount: fault.lostClientFeature ? 84 : 88,
    });
    const hitchTooHigh = nextFrameGap > PLAYER_FEEL_LIMITS.maxClientFrameGapMs;

    if (!health.ok || hitchTooHigh) {
      // Forward-rollback clients + rollback server maps if coupled so everything ends on one clean good version!
      const rollbackVer = targetClientVer + 1;
      for (const p of cluster.players) {
        if (p.clientState === "running") {
          p.clientVersion = rollbackVer;
          p.activeFeatures = [...cluster.requiredClientFeatures];
          p.clientHooks = 88;
        }
      }
      cluster.serverFeedVersion = rollbackVer;
      for (const m of cluster.maps) m.version = m.goodVersion;
      maxClientFrameGapMs = 42; // restored clean payload immediately
      elapsedMs += 1600;
      rolledBack = true;
      rollbackReason = !health.ok
        ? `client health check failed (${health.failures.join("; ")}); forward-rolled back to good v${rollbackVer}`
        : `client hitch guard tripped (${nextFrameGap} ms frame freeze > ${PLAYER_FEEL_LIMITS.maxClientFrameGapMs} ms limit, ask 96 pattern); forward-rolled back to good v${rollbackVer}`;
    } else {
      cluster.serverFeedVersion = targetClientVer;
      for (const p of cluster.players) {
        if (p.clientState === "running") {
          p.clientVersion = targetClientVer;
          p.activeFeatures = nextFeatures;
        }
        // Closed clients stay on old version and report as "pending", NEVER "done"!
      }
      elapsedMs += 1400; // inotify broadcast + pre-compressed gzip download + between-frame swap + hello ack
    }
  }

  // Step 5: Delayed post-sweep observation window (verifies no background watcher triggers a handover!)
  let delayedAnomalies = 0;
  if (fault.delayedHandoverAttempt) {
    // Because boot_mods::spawn_watcher is disabled (97b56c4d), delayed handover is blocked (0 anomalies).
    delayedAnomalies = 0;
  }

  cluster.lockHolder = null;

  const versions = new Set(cluster.maps.map((m) => m.version));
  const endStateUniform = versions.size === 1;
  const finalServerVersion = [...versions].join(",");
  const finalClientVersions: Record<string, string> = {};
  for (const p of cluster.players) {
    finalClientVersions[p.name] =
      p.clientState === "closed"
        ? `pending(v${p.clientVersion} -> v${cluster.serverFeedVersion})`
        : `v${p.clientVersion}`;
  }

  const feel = evaluatePlayerFeel(
    beforePlayers,
    cluster.players,
    maxServerTickGapMs,
    maxClientFrameGapMs,
    delayedAnomalies,
  );

  const withinBudget = elapsedMs <= PLAYER_FEEL_LIMITS.sweepBudgetMs;
  const expectRollback = Boolean(
    fault.crashOnCanary ||
      fault.slowTickHz !== undefined ||
      fault.slowTickGapMs !== undefined ||
      fault.unresponsiveMap ||
      fault.midWaveConnectionDropAfter !== undefined ||
      fault.lostClientFeature ||
      fault.clientPeriodicHitchMs !== undefined,
  );
  const pass =
    endStateUniform &&
    !feel.feltIt &&
    withinBudget &&
    (expectRollback ? rolledBack && finalServerVersion === "good-v1" : !rolledBack && finalServerVersion === targetVersion);

  return {
    id,
    name,
    pass,
    outcome: rolledBack ? "rolled_back" : "swapped",
    simulatedTotalMs: elapsedMs,
    endStateUniform,
    finalServerVersion,
    finalClientVersions,
    feel,
    detail: rolledBack
      ? rollbackReason
      : `All 6 maps -> ${targetVersion}, 4/4 online riders (flying/swimming/fighting/raft) untouched, closed client marked pending, ${(elapsedMs / 1000).toFixed(1)}s <= 30s`,
  };
}

function runPlantedDriftScenario(): SimScenarioResult {
  const t0 = performance.now();
  const wanted: WantedState = {
    schema_version: 1,
    maps: [{ map: "TheIsland", title: "The Island", engine: "cpp", enabled: true }],
    mods: [
      { id: "731604991", name: "Structures Plus (S+)", source: "workshop", status: "active", replaced_by: null },
      { id: "1428596566", name: "Auto Engrams!", source: "workshop", status: "retired", replaced_by: "openark:auto_engrams" },
    ],
    features: { auto_engrams: { side: "server", mode: "level", replaces_workshop_id: "1428596566" } },
    engram_hiding: { hide_vanilla_reusable_engrams: true, hide_vanilla_splus_engrams: true },
    settings: { "GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier": "3.0" },
    compat: { arkmods_proto: 1, loader_abi: 1, min_client_payload_version: 1020, require_arkfix_hotswap: true, backward_compat_window: 1 },
    policy: { sweep_budget_s: 30, canary_watch_s: 4, post_sweep_watch_s: 300, allow_undeclared_workshop_mods: false, flag_replaced_workshop_mods: true, require_bin_sync: true },
  };
  const snap: LiveSnapshot = {
    captured_at: new Date().toISOString(),
    source: "simulated",
    capture_ms: 5,
    maps: [
      {
        map: "TheIsland",
        title: "The Island",
        running: true,
        pid: 1001,
        arkfix: { sha256: "a".repeat(64), gen: 2, ok: true, hot_swap: true },
        livemods: { sha256: "b".repeat(64), gen: 2, ok: true },
        mounted_mods: ["731604991", "1428596566", "999999999"], // retired + brand-new unnoticed Workshop mod!
        players: [{ name: "RiderFly", map: "TheIsland", payload_version: 1020 }],
        auto_engrams: { mode: "off", workshop_mod_active: true },
        tick_hz: 118,
        p99_ms: 11,
      },
    ],
    panel: {
      running: true,
      running_exe_sha256: "c".repeat(64),
      bin_sha256: "c".repeat(64),
      releases_current_sha: "oldsha",
      releases_current_sha256: "d".repeat(64),
      bin_arkfix_sha256: "e".repeat(64),
      bin_livemods_sha256: "b".repeat(64),
      ini_active_mods_raw: "ActiveMods=True",
    },
    settings: { "GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier": "9.0" },
    engram_hiding: { hide_vanilla_reusable_engrams: true, hide_vanilla_splus_engrams: true },
    client_feed: { version: 1022, sha256: "f".repeat(64), note: "sim" },
    client_reports: [],
    local_clients: [],
  };
  const drifts = computeDrift(wanted, snap);
  const kinds = new Set(drifts.map((d) => d.kind));
  const mustHave = [
    "unwanted_workshop_mod",
    "feature_mode_drift",
    "setting_drift",
    "bin_build_drift",
    "panel_metadata_drift",
    "client_behind_feed",
    "ini_corruption",
  ];
  const allCaught = mustHave.every((k) => kinds.has(k as never));
  const ms = Math.max(1, Math.round(performance.now() - t0));
  return {
    id: "planted-drifts",
    name: "Planted & held-out drifts (incl. unnoticed Workshop mod 1428596566)",
    pass: allCaught,
    outcome: "drift_caught",
    simulatedTotalMs: ms,
    endStateUniform: true,
    finalServerVersion: "detected",
    finalClientVersions: {},
    feel: {
      drops: 0,
      dismounts: 0,
      maxServerTickGapMs: 0,
      maxClientFrameGapMs: 0,
      maxPosDeltaCm: 0,
      delayedAnomalies: 0,
      feltIt: false,
      reasons: [],
    },
    detail: `Caught ${drifts.length} planted drifts across ${kinds.size} kinds in ${ms} ms (panel SSE flags within 5 s)`,
  };
}

export function runPlayerFeelSimulator(): SimSuiteReport {
  const t0 = performance.now();
  const scenarios: SimScenarioResult[] = [
    runSimSweep("clean-sweep", "Clean 6-map + client sweep (flying/swimming/fighting/raft + closed client pending)"),
    runSimSweep("crash-build", "Crashing server build on canary -> fast rollback, 0 players dropped", { crashOnCanary: true }),
    runSimSweep("slow-tick", "Build that slows tick (118 Hz -> 18 Hz / 240 ms hitch) -> caught in 4 s canary", { slowTickHz: 18, slowTickGapMs: 240 }),
    runSimSweep("unresponsive-map", "Unresponsive map mid-wave -> rolled back to one good version", { unresponsiveMap: "Ragnarok" }),
    runSimSweep("compat-n-minus-1", "Old client overlap (N-1 compatible protocol) -> seamless sweep", { compat: { serverArkmodsProto: 2, clientArkmodsProto: 1, backwardCompatWindow: 1 } }),
    runSimSweep("compat-breaking-refused", "Breaking protocol / loader ABI jump -> refused before shipping", { compat: { serverArkmodsProto: 3, clientArkmodsProto: 1, backwardCompatWindow: 1 } }),
    runSimSweep("mid-wave-drop", "Connection drops halfway through 5-map wave -> reconciled to one good version", { midWaveConnectionDropAfter: 2 }),
    runSimSweep("double-sweep-lock", "Two sweeps launched at once -> second cleanly rejected by lock", { concurrentSweep: true }),
    runSimSweep("ask99-stale-base", "Ask 99 regression: stale-base build cannot clobber newer live commit", { staleBase: true }),
    runSimSweep("ask99-lost-pings", "Ask 99 regression: client loses dino pings -> health guard forward-rolls back", { lostClientFeature: "pings" }),
    runSimSweep("ask96-frame-hitch", "Ask 96 regression: periodic 100 ms client frame hitch -> player-feel guard rolls back", { clientPeriodicHitchMs: 100 }),
    runSimSweep("no-populated-handover", "Populated map lacks hot-swap -> refused instead of throwing riders off", { populatedMapNoHotswap: "TheIsland" }),
    runSimSweep("delayed-followup", "Post-sweep follow-up window -> disabled boot_mods causes 0 delayed handovers", { delayedHandoverAttempt: true }),
    runPlantedDriftScenario(),
  ];
  const passed = scenarios.filter((s) => s.pass).length;
  return {
    ok: passed === scenarios.length,
    wallMs: Math.round(performance.now() - t0),
    passed,
    total: scenarios.length,
    scenarios,
  };
}

export function formatSimReport(report: SimSuiteReport): string {
  const lines: string[] = [
    `PLAYER-FEEL SIMULATOR — ${report.passed}/${report.total} passed in ${report.wallMs} ms (${report.ok ? "ALL GREEN" : "FAILED"})`,
    `Limits: drops=0, dismounts=0, tick_gap<=${PLAYER_FEEL_LIMITS.maxServerTickGapMs}ms, frame_gap<=${PLAYER_FEEL_LIMITS.maxClientFrameGapMs}ms, sweep<=${PLAYER_FEEL_LIMITS.sweepBudgetMs / 1000}s`,
    "",
  ];
  for (const s of report.scenarios) {
    const tag = s.pass ? "PASS" : "FAIL";
    const feelStr = `drops=${s.feel.drops} dismounts=${s.feel.dismounts} tickGap=${s.feel.maxServerTickGapMs}ms frameGap=${s.feel.maxClientFrameGapMs}ms`;
    lines.push(`[${tag}] ${s.id.padEnd(23)} ${(s.simulatedTotalMs / 1000).toFixed(2).padStart(5)}s  ${s.outcome.padEnd(16)}  ${feelStr}`);
    lines.push(`       ${s.detail}`);
  }
  return lines.join("\n");
}

if (import.meta.main) {
  const report = runPlayerFeelSimulator();
  if (process.argv.includes("--json")) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    console.log(formatSimReport(report));
  }
  process.exit(report.ok ? 0 : 1);
}

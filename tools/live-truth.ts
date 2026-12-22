#!/usr/bin/env bun
// openark live: one truth about what is actually running everywhere (servers, panel, mods,
// features, settings, clients) compared against the single declared wanted state (cluster/wanted.json).
//
//   bun tools/openark.ts live                  full live view + drift report
//   bun tools/openark.ts live --brief          compact <=14-line current summary for agents
//   bun tools/openark.ts live --json           structured machine-readable snapshot + drifts
//   bun tools/openark.ts live diff             only drift items (exit 1 if any drift exists)
//   bun tools/openark.ts live check            strict gate: exit 1 on any error/warn drift
//   bun tools/openark.ts live watch [--interval <s>]   poll & flag drift within seconds
//   bun tools/openark.ts live gaps             list change kinds that cannot swap live yet
//
// "Live" is ONLY ever a fact read back from the running server/panel/client — never from prose
// ledgers, handoff notes, or stale local target/*.json files.
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { DEFAULT_URL, TOKEN_FILE, readToken } from "./server-mcp.ts";
import { primaryCheckoutRoot } from "./gate/real-use.ts";
import { shQuote, sshRun } from "../ark-render/tools/lib/ssh.ts";

// ---------- schemas (pure, tested in tools/live-truth.test.ts) ----------

export interface WantedMap {
  map: string;
  title: string;
  engine: "cpp" | "rust";
  enabled: boolean;
}

export interface WantedMod {
  id: string;
  name: string;
  source: "workshop" | "openark";
  status: "active" | "replacing" | "retired";
  replaced_by: string | null;
  note?: string;
}

export interface WantedFeature {
  side: "server" | "client" | "both";
  mode: string;
  include_tek?: boolean;
  replaces_workshop_id?: string;
  note?: string;
}

export interface WantedCompat {
  arkmods_proto: number;
  loader_abi: number;
  min_client_payload_version: number;
  require_arkfix_hotswap: boolean;
  backward_compat_window: number;
}

export interface WantedPolicy {
  sweep_budget_s: number;
  canary_watch_s: number;
  post_sweep_watch_s: number;
  allow_undeclared_workshop_mods: boolean;
  flag_replaced_workshop_mods: boolean;
  require_bin_sync: boolean;
}

export interface WantedState {
  schema_version: number;
  description?: string;
  maps: WantedMap[];
  mods: WantedMod[];
  features: Record<string, WantedFeature>;
  engram_hiding?: {
    hide_vanilla_reusable_engrams?: boolean;
    hide_vanilla_splus_engrams?: boolean;
  };
  settings: Record<string, string>;
  compat: WantedCompat;
  policy: WantedPolicy;
}

export interface LivePlayer {
  name: string;
  map: string;
  payload_version: number | null;
  payload_sha256?: string | null;
  status?: string | null;
  client_dir?: string | null;
}

export interface LiveMapState {
  map: string;
  title: string;
  running: boolean;
  pid: number | null;
  arkfix: { sha256: string | null; gen: number | null; ok: boolean; hot_swap: boolean; swap_ms?: number | null; git_sha?: string | null };
  livemods: { sha256: string | null; gen: number | null; ok: boolean; git_sha?: string | null };
  disk_arkfix_sha256?: string | null;
  disk_livemods_sha256?: string | null;
  good_arkfix_sha256?: string | null;
  good_livemods_sha256?: string | null;
  pending_change?: boolean;
  last_rollback?: boolean;
  crash_breaker?: boolean;
  mounted_mods: string[];
  cmdline_mods?: string[] | null;
  players: LivePlayer[];
  auto_engrams?: {
    mode: string;
    include_tek?: boolean;
    workshop_mod_active?: boolean;
    catalog_entries?: number;
  } | null;
  tick_hz?: number | null;
  p99_ms?: number | null;
}

export interface LivePanelState {
  running: boolean;
  running_exe_sha256: string | null;
  bin_sha256: string | null;
  releases_current_sha: string | null;
  releases_current_sha256: string | null;
  bin_arkfix_sha256: string | null;
  bin_livemods_sha256: string | null;
  staging_arkfix_sha256?: string | null;
  staging_livemods_sha256?: string | null;
  ini_active_mods_raw?: string | null;
}

export interface LiveClientFeed {
  version: number | null;
  sha256: string | null;
  note: string | null;
  built_at?: number | null;
}

export interface LiveClientReport {
  machine: string;
  player: string;
  payload_version: number;
  payload_sha256?: string | null;
  event?: string;
  updated_at?: string;
  online_map?: string | null;
}

export interface LocalClientState {
  label: string;
  running: boolean;
  active_version: number | null;
  active_sha256: string | null;
  highest_version: number | null;
  stream_version: string | null;
  pending_version: number | null;
  note: string | null;
}

export interface LocalLedgersState {
  reload_server_sha?: string | null;
  reload_client_sha?: string | null;
  train_server_sha?: string | null;
  origin_main_sha?: string | null;
}

export interface LiveSnapshot {
  captured_at: string;
  source: "panel-api" | "vps-probe" | "simulated";
  capture_ms: number;
  maps: LiveMapState[];
  panel: LivePanelState;
  settings: Record<string, string>;
  engram_hiding?: {
    hide_vanilla_reusable_engrams?: boolean;
    hide_vanilla_splus_engrams?: boolean;
  };
  client_feed: LiveClientFeed;
  site_version?: { tag?: string; payload_code?: number | null } | null;
  client_reports: LiveClientReport[];
  local_clients: LocalClientState[];
  local_ledgers?: LocalLedgersState;
  recent_swaps?: Array<{ ts: string; map: string; actor: string; mode: string; duration_ms: number; ok: boolean; to_livemods?: string | null; to_arkfix?: string | null }>;
}

export type DriftSeverity = "error" | "warn" | "info";
export type DriftKind =
  | "map_offline"
  | "undeclared_map"
  | "unwanted_workshop_mod"
  | "replaced_workshop_mod"
  | "missing_mod"
  | "cmdline_mod_skew"
  | "setting_drift"
  | "engram_hiding_drift"
  | "feature_mode_drift"
  | "map_build_skew"
  | "bin_build_drift"
  | "panel_metadata_drift"
  | "ini_corruption"
  | "rollback_or_breaker"
  | "client_behind_feed"
  | "client_ahead_of_feed"
  | "client_pending_launch"
  | "client_status_stale"
  | "staging_stale"
  | "ledger_stale";

export interface DriftItem {
  kind: DriftKind;
  severity: DriftSeverity;
  scope: string;
  summary: string;
  wanted?: string;
  actual?: string;
}

// ---------- pure normalization & public-safety checks ----------

const PUBLIC_LEAK_PATTERNS: Array<{ name: string; re: RegExp }> = [
  { name: "ipv4", re: /\b(?:\d{1,3}\.){3}\d{1,3}\b/ },
  { name: "email", re: /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/ },
  { name: "steamid64", re: /\b7656119\d{10}\b/ },
  { name: "domain", re: /\b[a-z0-9-]+\.noisemakerjon\.com\b/i },
  { name: "secret-key", re: /"(?:owner_password|friend_password|token|api_key|secret|private_key|password)"\s*:/i },
];

/** Ensures `cluster/wanted.json` stays safe for the public repo (no IPs, domains, emails, keys, or SteamIDs). */
export function validateWantedPublicSafety(rawJson: string): string[] {
  const issues: string[] = [];
  for (const p of PUBLIC_LEAK_PATTERNS) {
    const m = p.re.exec(rawJson);
    if (m) issues.push(`public-leak (${p.name}): matched '${m[0]}' in cluster/wanted.json`);
  }
  return issues;
}

/** Normalizes ARK INI setting values so `"3"` == `"3.0"`, `"True"` == `"true"`, `"1.00"` == `"1"` (zero false alarms). */
export function normalizeSettingValue(v: string | number | boolean | null | undefined): string {
  if (v === null || v === undefined) return "";
  const s = String(v).trim();
  const low = s.toLowerCase();
  if (low === "true" || low === "false") return low;
  if (/^[+-]?\d+(?:\.\d+)?$/.test(s)) {
    const n = Number(s);
    if (Number.isFinite(n)) return String(n);
  }
  return s;
}

const shortSha = (s: string | null | undefined) => (s ? s.slice(0, 12) : "-");

/** Compares declared `wanted` state against actual running `live` snapshot. Pure, deterministic, zero false alarms on clean state. */
export function computeDrift(wanted: WantedState, live: LiveSnapshot): DriftItem[] {
  const drifts: DriftItem[] = [];
  const wantedMaps = new Map(wanted.maps.filter((m) => m.enabled).map((m) => [m.map, m]));
  const liveMaps = new Map(live.maps.map((m) => [m.map, m]));

  // 1. Maps online / missing / undeclared
  for (const [mapId, wm] of wantedMaps) {
    const lm = liveMaps.get(mapId);
    if (!lm || !lm.running) {
      drifts.push({
        kind: "map_offline",
        severity: "error",
        scope: mapId,
        summary: `${wm.title} (${mapId}) is not running`,
        wanted: "running",
        actual: lm ? "stopped" : "missing",
      });
    }
  }
  for (const [mapId, lm] of liveMaps) {
    if (!wantedMaps.has(mapId) && lm.running) {
      drifts.push({
        kind: "undeclared_map",
        severity: "warn",
        scope: mapId,
        summary: `Running map ${mapId} is not declared in cluster/wanted.json`,
        wanted: "not declared",
        actual: "running",
      });
    }
  }

  // 2. Workshop & OpenARK mods per map (catches unnoticed Workshop mods AND replaced Workshop mods)
  const wantedModsById = new Map(wanted.mods.map((m) => [m.id, m]));
  const activeWantedModIds = wanted.mods.filter((m) => m.status === "active" || m.status === "replacing").map((m) => m.id);
  const replacedModIds = new Map(
    wanted.mods.filter((m) => m.replaced_by && m.status !== "active").map((m) => [m.id, m]),
  );
  // Also catch any feature whose `replaces_workshop_id` is still active when the feature is NOT off.
  const featureReplacements = new Map<string, { feature: string; mode: string }>();
  for (const [fname, feat] of Object.entries(wanted.features)) {
    if (feat.replaces_workshop_id) featureReplacements.set(feat.replaces_workshop_id, { feature: fname, mode: feat.mode });
  }

  const runningMaps = live.maps.filter((m) => m.running);
  for (const lm of runningMaps) {
    const mounted = new Set(lm.mounted_mods);
    if (!wanted.policy.allow_undeclared_workshop_mods) {
      for (const id of lm.mounted_mods) {
        const declared = wantedModsById.get(id);
        if (!declared) {
          drifts.push({
            kind: "unwanted_workshop_mod",
            severity: "error",
            scope: lm.map,
            summary: `Unnoticed Workshop mod ${id} is mounted on ${lm.map} but not declared in cluster/wanted.json`,
            wanted: "not mounted",
            actual: id,
          });
        } else if (declared.status === "retired") {
          drifts.push({
            kind: "unwanted_workshop_mod",
            severity: "error",
            scope: lm.map,
            summary: `Retired Workshop mod ${id} (${declared.name}) is still mounted on ${lm.map}`,
            wanted: declared.replaced_by ? `replaced by ${declared.replaced_by}` : "removed",
            actual: id,
          });
        }
      }
    }
    if (wanted.policy.flag_replaced_workshop_mods) {
      for (const [id, wm] of replacedModIds) {
        if (mounted.has(id) && wm.status === "replacing") {
          const fr = featureReplacements.get(id);
          // Only flag as error if the OpenARK replacement feature is already supposed to be on;
          // if the feature is still `off` during migration, flag as warn so operators see the Workshop mod!
          const sev: DriftSeverity = fr && fr.mode !== "off" ? "error" : "warn";
          drifts.push({
            kind: "replaced_workshop_mod",
            severity: sev,
            scope: lm.map,
            summary: `Workshop mod ${id} (${wm.name}) is running on ${lm.map} and marked for replacement by ${wm.replaced_by}`,
            wanted: `${wm.replaced_by} (${fr?.mode ?? "on"})`,
            actual: `workshop:${id}`,
          });
        }
      }
    }
    for (const id of activeWantedModIds) {
      if (!mounted.has(id)) {
        const name = wantedModsById.get(id)?.name ?? id;
        drifts.push({
          kind: "missing_mod",
          severity: "error",
          scope: lm.map,
          summary: `Declared mod ${id} (${name}) is missing from running ${lm.map}`,
          wanted: id,
          actual: "not mounted",
        });
      }
    }
    if (lm.cmdline_mods && lm.cmdline_mods.length > 0) {
      const bootSet = new Set(lm.cmdline_mods);
      const extraMounted = lm.mounted_mods.filter((id) => !bootSet.has(id));
      const extraBoot = lm.cmdline_mods.filter((id) => !mounted.has(id));
      if (extraMounted.length || extraBoot.length) {
        drifts.push({
          kind: "cmdline_mod_skew",
          severity: "info",
          scope: lm.map,
          summary: `${lm.map} boot cmdline mods differ from live mounted mods (+${extraMounted.length} live, -${extraBoot.length} boot)`,
          wanted: lm.mounted_mods.join(","),
          actual: lm.cmdline_mods.join(","),
        });
      }
    }
  }

  // 3. Map-to-map build skew (arkfix & livemods must agree across all running maps)
  const arkfixShas = [...new Set(runningMaps.map((m) => shortSha(m.arkfix.sha256)).filter((s) => s !== "-"))];
  const livemodsShas = [...new Set(runningMaps.map((m) => shortSha(m.livemods.sha256)).filter((s) => s !== "-"))];
  if (arkfixShas.length > 1) {
    drifts.push({
      kind: "map_build_skew",
      severity: "error",
      scope: "cluster",
      summary: `Running maps disagree on libarkfix.so: ${arkfixShas.join(" vs ")}`,
      wanted: "one version across all maps",
      actual: arkfixShas.join(", "),
    });
  }
  if (livemodsShas.length > 1) {
    drifts.push({
      kind: "map_build_skew",
      severity: "error",
      scope: "cluster",
      summary: `Running maps disagree on liblivemods.so: ${livemodsShas.join(" vs ")}`,
      wanted: "one version across all maps",
      actual: livemodsShas.join(", "),
    });
  }

  // 4. `/srv/ark/bin/*.so` restart-drift check
  if (wanted.policy.require_bin_sync) {
    const liveArkfix = arkfixShas[0];
    const liveLivemods = livemodsShas[0];
    const binArkfix = shortSha(live.panel.bin_arkfix_sha256);
    const binLivemods = shortSha(live.panel.bin_livemods_sha256);
    if (liveArkfix && binArkfix !== "-" && binArkfix !== liveArkfix) {
      drifts.push({
        kind: "bin_build_drift",
        severity: "warn",
        scope: "/srv/ark/bin",
        summary: `/srv/ark/bin/libarkfix.so (${binArkfix}) disagrees with running maps (${liveArkfix}); a cold restart would revert`,
        wanted: liveArkfix,
        actual: binArkfix,
      });
    }
    if (liveLivemods && binLivemods !== "-" && binLivemods !== liveLivemods) {
      drifts.push({
        kind: "bin_build_drift",
        severity: "warn",
        scope: "/srv/ark/bin",
        summary: `/srv/ark/bin/liblivemods.so (${binLivemods}) disagrees with running maps (${liveLivemods}); a cold restart would revert`,
        wanted: liveLivemods,
        actual: binLivemods,
      });
    }
  }

  // 5. Panel running exe vs `/srv/ark/bin/ark` and `/srv/ark/releases/current.json`
  const runPanel = shortSha(live.panel.running_exe_sha256);
  const binPanel = shortSha(live.panel.bin_sha256);
  const recPanel = shortSha(live.panel.releases_current_sha256);
  if (!live.panel.running) {
    drifts.push({ kind: "panel_metadata_drift", severity: "error", scope: "panel", summary: "ark-panel service is not running" });
  } else {
    if (runPanel !== "-" && binPanel !== "-" && runPanel !== binPanel) {
      drifts.push({
        kind: "panel_metadata_drift",
        severity: "warn",
        scope: "panel",
        summary: `Running ark-panel exe (${runPanel}) differs from /srv/ark/bin/ark (${binPanel})`,
        wanted: binPanel,
        actual: runPanel,
      });
    }
    if (runPanel !== "-" && recPanel !== "-" && runPanel !== recPanel) {
      drifts.push({
        kind: "panel_metadata_drift",
        severity: "warn",
        scope: "panel",
        summary: `/srv/ark/releases/current.json claims panel ${live.panel.releases_current_sha ?? "?"} (${recPanel}) but running panel is ${runPanel}`,
        wanted: runPanel,
        actual: `${live.panel.releases_current_sha ?? "?"} (${recPanel})`,
      });
    }
  }

  // 6. Rollback / circuit-breaker flags on maps
  for (const lm of runningMaps) {
    if (lm.crash_breaker) {
      drifts.push({
        kind: "rollback_or_breaker",
        severity: "error",
        scope: lm.map,
        summary: `${lm.map} has crash circuit-breaker tripped`,
      });
    }
  }

  // 7. INI corruption check (e.g. GameUserSettings.ini `ActiveMods=True`)
  if (live.panel.ini_active_mods_raw) {
    const rawVal = live.panel.ini_active_mods_raw.replace(/^ActiveMods=/i, "").trim();
    if (rawVal && !/^\d+(?:,\d+)*$/.test(rawVal)) {
      drifts.push({
        kind: "ini_corruption",
        severity: "warn",
        scope: "GameUserSettings.ini",
        summary: `GameUserSettings.ini has bogus ActiveMods=${rawVal} (expected comma-separated numeric mod IDs or omitted)`,
        wanted: activeWantedModIds.join(","),
        actual: rawVal,
      });
    }
  }

  // 8. Features / modes (auto_engrams, etc.)
  const wantAutoEngrams = wanted.features.auto_engrams;
  if (wantAutoEngrams) {
    for (const lm of runningMaps) {
      if (!lm.auto_engrams) continue;
      if (lm.auto_engrams.mode !== wantAutoEngrams.mode) {
        drifts.push({
          kind: "feature_mode_drift",
          severity: "error",
          scope: lm.map,
          summary: `${lm.map} auto_engrams mode is '${lm.auto_engrams.mode}', wanted '${wantAutoEngrams.mode}'`,
          wanted: wantAutoEngrams.mode,
          actual: lm.auto_engrams.mode,
        });
      }
      if (
        wantAutoEngrams.include_tek !== undefined &&
        lm.auto_engrams.include_tek !== undefined &&
        lm.auto_engrams.include_tek !== wantAutoEngrams.include_tek
      ) {
        drifts.push({
          kind: "feature_mode_drift",
          severity: "warn",
          scope: lm.map,
          summary: `${lm.map} auto_engrams include_tek is ${lm.auto_engrams.include_tek}, wanted ${wantAutoEngrams.include_tek}`,
          wanted: String(wantAutoEngrams.include_tek),
          actual: String(lm.auto_engrams.include_tek),
        });
      }
    }
  }

  // 9. Settings drift (normalized comparison for zero false alarms!)
  const allSettingKeys = new Set([...Object.keys(wanted.settings), ...Object.keys(live.settings)]);
  for (const key of [...allSettingKeys].sort()) {
    const w = wanted.settings[key];
    const a = live.settings[key];
    if (w === undefined && a !== undefined) {
      drifts.push({
        kind: "setting_drift",
        severity: "warn",
        scope: "settings",
        summary: `Live setting ${key}=${a} is not declared in cluster/wanted.json`,
        wanted: "(default / unset)",
        actual: a,
      });
    } else if (w !== undefined && a === undefined) {
      drifts.push({
        kind: "setting_drift",
        severity: "error",
        scope: "settings",
        summary: `Declared setting ${key}=${w} is missing from live cluster settings`,
        wanted: w,
        actual: "(unset)",
      });
    } else if (normalizeSettingValue(w) !== normalizeSettingValue(a)) {
      drifts.push({
        kind: "setting_drift",
        severity: "error",
        scope: "settings",
        summary: `Setting ${key} is ${a} live, wanted ${w}`,
        wanted: w,
        actual: a,
      });
    }
  }

  if (wanted.engram_hiding && live.engram_hiding) {
    for (const k of ["hide_vanilla_reusable_engrams", "hide_vanilla_splus_engrams"] as const) {
      if (wanted.engram_hiding[k] !== undefined && live.engram_hiding[k] !== undefined && wanted.engram_hiding[k] !== live.engram_hiding[k]) {
        drifts.push({
          kind: "engram_hiding_drift",
          severity: "warn",
          scope: "settings",
          summary: `${k} is ${live.engram_hiding[k]} live, wanted ${wanted.engram_hiding[k]}`,
          wanted: String(wanted.engram_hiding[k]),
          actual: String(live.engram_hiding[k]),
        });
      }
    }
  }

  // 10. Client versions (connected players, local clients, and panel client-status staleness)
  const feedVer = live.client_feed.version ?? 0;
  for (const lm of runningMaps) {
    for (const p of lm.players) {
      if (p.payload_version !== null && feedVer > 0) {
        if (p.payload_version < feedVer) {
          drifts.push({
            kind: "client_behind_feed",
            severity: "warn",
            scope: `client:${p.name}`,
            summary: `Connected client ${p.name} on ${lm.map} runs payload v${p.payload_version}, behind server feed v${feedVer}`,
            wanted: `v${feedVer}`,
            actual: `v${p.payload_version}`,
          });
        } else if (p.payload_version > feedVer) {
          drifts.push({
            kind: "client_ahead_of_feed",
            severity: "warn",
            scope: `client:${p.name}`,
            summary: `Connected client ${p.name} on ${lm.map} runs payload v${p.payload_version}, ahead of server feed v${feedVer} (anti-downgrade floor blocks <= v${p.payload_version})`,
            wanted: `v${feedVer}`,
            actual: `v${p.payload_version}`,
          });
        }
      }
    }
  }
  for (const lc of live.local_clients) {
    if (!lc.running && lc.pending_version && lc.active_version && lc.pending_version > lc.active_version) {
      drifts.push({
        kind: "client_pending_launch",
        severity: "info",
        scope: `local:${lc.label}`,
        summary: `Closed client ${lc.label} has v${lc.pending_version} staged (last ran v${lc.active_version}); pending next launch`,
        wanted: `v${lc.pending_version}`,
        actual: `pending (closed)`,
      });
    } else if (!lc.running && feedVer > 0 && lc.active_version !== null && lc.active_version < feedVer) {
      drifts.push({
        kind: "client_pending_launch",
        severity: "info",
        scope: `local:${lc.label}`,
        summary: `Closed client ${lc.label} last ran v${lc.active_version} (feed is v${feedVer}); pending next launch`,
        wanted: `v${feedVer}`,
        actual: `pending (closed, v${lc.active_version})`,
      });
    }
  }
  for (const rep of live.client_reports) {
    if (feedVer > 0 && rep.payload_version > 0 && rep.payload_version < Math.min(feedVer, wanted.compat.min_client_payload_version)) {
      drifts.push({
        kind: "client_status_stale",
        severity: "info",
        scope: `client-status:${rep.machine || rep.player}`,
        summary: `/srv/ark/client-status/${rep.machine || rep.player}.json is stale at v${rep.payload_version} (${rep.updated_at ?? "unknown"})`,
        wanted: `>= v${wanted.compat.min_client_payload_version}`,
        actual: `v${rep.payload_version}`,
      });
    }
  }

  return drifts;
}

// ---------- anti-clobber lineage guard & client feature regression guard ----------

export interface LineageCheckInput {
  target: string;
  liveSha: string | null;
  candidateSha: string;
  isAncestor: (ancestor: string, descendant: string) => boolean;
  allowRollback?: boolean;
}

export interface LineageCheckResult {
  ok: boolean;
  reason: string;
}

/**
 * Prevents a stale branch or older build from silently overwriting newer live changes
 * (e.g., Dec 22 ask 99 built on an older base almost clobbering asks 31 and 94).
 * Refuses whenever `liveSha` is not an ancestor of `candidateSha`, unless `allowRollback` is set.
 */
export function checkLineageGuard(input: LineageCheckInput): LineageCheckResult {
  const { target, liveSha, candidateSha, isAncestor, allowRollback } = input;
  if (!liveSha) return { ok: true, reason: `${target}: no prior live git sha recorded; proceeding` };
  const liveShort = liveSha.slice(0, 10);
  const candShort = candidateSha.slice(0, 10);
  if (liveSha === candidateSha || candidateSha.startsWith(liveSha) || liveSha.startsWith(candidateSha)) {
    return { ok: true, reason: `${target}: candidate ${candShort} matches live ${liveShort}` };
  }
  if (isAncestor(liveSha, candidateSha)) {
    return { ok: true, reason: `${target}: candidate ${candShort} is a clean descendant of live ${liveShort}` };
  }
  if (allowRollback) {
    return { ok: true, reason: `${target}: explicit --allow-rollback from live ${liveShort} to ${candShort}` };
  }
  return {
    ok: false,
    reason: `REFUSED (${target}): candidate ${candShort} does NOT contain live ${liveShort} (stale or diverged base — would silently revert live changes!). Rebase onto ${liveShort} first, or pass --allow-rollback.`,
  };
}

export interface ClientFeatureCheckInput {
  requiredFeatures: string[];
  activeFeatures: string[];
  prevHookCount?: number | null;
  nextHookCount?: number | null;
  hookFailures?: string[];
}

/**
 * Catches silent client feature regressions during a sweep (e.g., Dec 22 ask 99 client went live
 * with every build/hook check green while dino pings stopped working).
 */
export function checkClientFeatureHealth(input: ClientFeatureCheckInput): { ok: boolean; failures: string[] } {
  const failures: string[] = [];
  const active = new Set(input.activeFeatures.map((f) => f.toLowerCase()));
  for (const req of input.requiredFeatures) {
    if (!active.has(req.toLowerCase())) {
      failures.push(`required client feature '${req}' is not active/registered after swap`);
    }
  }
  if (
    typeof input.prevHookCount === "number" &&
    typeof input.nextHookCount === "number" &&
    input.prevHookCount > 0 &&
    input.nextHookCount < input.prevHookCount
  ) {
    failures.push(`client hook count dropped from ${input.prevHookCount} to ${input.nextHookCount} (possible feature regression)`);
  }
  for (const hf of input.hookFailures ?? []) {
    failures.push(`hook/symbol failure: ${hf}`);
  }
  return { ok: failures.length === 0, failures };
}

/** Extracts a git SHA token from a deploy actor/note like `ask94:a633afe34`, `land a7dc7f33a6`, or `dev 05e99fbc`. */
export function extractGitShaFromNote(note: string | null | undefined): string | null {
  if (!note) return null;
  const m = /(?:^|[\s:/])([0-9a-f]{7,40})(?:$|[\s),;])/i.exec(note);
  return m ? m[1]!.toLowerCase() : null;
}

// ---------- live-swap capability report ----------

export interface SwapGap {
  rank: number;
  kind: string;
  live_swap: "yes" | "partial" | "no";
  typical_s: string;
  reason: string;
  what_it_takes: string;
}

export const SWAP_CAPABILITIES: SwapGap[] = [
  {
    rank: 1,
    kind: "Client loader (d3d11.dll) & startup-only hooks",
    live_swap: "no",
    typical_s: "restart",
    reason: "Windows holds d3d11.dll mapped for DXGI/D3D11 vtables; startup-only hooks skip on hot-swap.",
    what_it_takes: "Keep d3d11.dll a frozen ABI shim, convert remaining startup-only hooks to runtime-detachable in ark-render, and stage d3d11.dll as pending-next-launch.",
  },
  {
    rank: 2,
    kind: "Workshop mod removal / cooked .uasset unload",
    live_swap: "partial",
    typical_s: "25-45 s (handover)",
    reason: "UE4 EngramBlueprintEntries and loaded UObject package graphs cannot safely free all objects in place.",
    what_it_takes: "Disable immediately via mod_disable, then run seamless background handover (`ark handover`) so players migrate with zero progress loss.",
  },
  {
    rank: 3,
    kind: "OpenARK.exe installer binary",
    live_swap: "no",
    typical_s: "next launch",
    reason: "Running Windows exe cannot overwrite itself in place and is built on GitHub Actions.",
    what_it_takes: "Keep gameplay/UI changes in ark_payload.dll (payload-only sweeps); stage OpenARK.exe updates for next launcher open.",
  },
  {
    rank: 4,
    kind: "New custom cooked .uasset mod content",
    live_swap: "partial",
    typical_s: "15-30 s",
    reason: "Requires cooking and distributing new .uasset files to both server and clients before live mount.",
    what_it_takes: "Pre-cook at test time, upload content-addressed delta to ark-stream CDN, then trigger live mount across maps.",
  },
  {
    rank: 5,
    kind: "Server libraries (libarkfix.so, liblivemods.so)",
    live_swap: "yes",
    typical_s: "10-16 s",
    reason: "Supported: pre-built + warm stage + 4 s canary + parallel 5-map swap + /srv/ark/bin sync.",
    what_it_takes: "Done.",
  },
  {
    rank: 6,
    kind: "Client payload (ark_payload.dll)",
    live_swap: "yes",
    typical_s: "4-8 s",
    reason: "Supported: signed .dll.gz pushed to panel feed -> livemods inotify push -> between-frames swap -> report back.",
    what_it_takes: "Done.",
  },
  {
    rank: 7,
    kind: "Server panel (ark + web UI)",
    live_swap: "yes",
    typical_s: "2-3 s",
    reason: "Supported: atomic swap of /srv/ark/bin/ark + systemctl restart ark-panel (maps untouched) + releases/current.json sync.",
    what_it_takes: "Done.",
  },
  {
    rank: 8,
    kind: "Server settings & feature modes",
    live_swap: "yes",
    typical_s: "1-2 s",
    reason: "Supported: atomic panel.json + live-settings.kv update, picked up by livemods in < 500 ms.",
    what_it_takes: "Done.",
  },
  {
    rank: 9,
    kind: "Workshop mod add (existing mod)",
    live_swap: "yes",
    typical_s: "4-8 s",
    reason: "Supported: cooperative loading fiber (S+ 3.85 s / 110 ms freeze).",
    what_it_takes: "Done.",
  },
];

// ---------- formatting (human & agent brief) ----------

export function formatBrief(wanted: WantedState, live: LiveSnapshot, drifts: DriftItem[]): string {
  const running = live.maps.filter((m) => m.running);
  const arkfixSet = [...new Set(running.map((m) => shortSha(m.arkfix.sha256)))];
  const lmSet = [...new Set(running.map((m) => shortSha(m.livemods.sha256)))];
  const allPlayers = running.flatMap((m) => m.players.map((p) => `${p.name}@${m.map}(v${p.payload_version ?? "?"})`));
  const modNames = new Map(wanted.mods.map((m) => [m.id, m.name]));
  const unionMods = [...new Set(running.flatMap((m) => m.mounted_mods))];
  const modsSummary = unionMods.map((id) => `${modNames.get(id) ?? "UNKNOWN"}(${id})`).join(", ");
  const aeModes = [...new Set(running.map((m) => m.auto_engrams?.mode).filter(Boolean))];
  const errs = drifts.filter((d) => d.severity === "error");
  const warns = drifts.filter((d) => d.severity === "warn");

  const lines = [
    `LIVE TRUTH (${live.captured_at}, ${live.source} ${live.capture_ms}ms) — ${running.length}/${wanted.maps.filter((m) => m.enabled).length} maps up`,
    `  server libs : arkfix=${arkfixSet.join("|") || "-"} (bin=${shortSha(live.panel.bin_arkfix_sha256)})  livemods=${lmSet.join("|") || "-"} (bin=${shortSha(live.panel.bin_livemods_sha256)})`,
    `  panel       : exe=${shortSha(live.panel.running_exe_sha256)}  recorded=${live.panel.releases_current_sha ?? "-"}(${shortSha(live.panel.releases_current_sha256)})`,
    `  clients     : feed=v${live.client_feed.version ?? "?"}(${shortSha(live.client_feed.sha256)})  online=[${allPlayers.join(", ") || "none"}]`,
    `  mods (${unionMods.length})    : ${modsSummary || "none"}`,
    `  features    : auto_engrams=${aeModes.join("|") || "?"} (wanted=${wanted.features.auto_engrams?.mode ?? "?"})  settings=${Object.keys(live.settings).length} live / ${Object.keys(wanted.settings).length} wanted`,
    `  drift       : ${errs.length} error(s), ${warns.length} warn(s), ${drifts.length - errs.length - warns.length} info`,
  ];
  for (const d of [...errs, ...warns].slice(0, 6)) {
    lines.push(`    [${d.severity.toUpperCase()} ${d.kind}] ${d.scope}: ${d.summary}`);
  }
  if (errs.length + warns.length > 6) {
    lines.push(`    ... +${errs.length + warns.length - 6} more (run: bun tools/openark.ts live diff)`);
  }
  return lines.join("\n");
}

export function formatFull(wanted: WantedState, live: LiveSnapshot, drifts: DriftItem[]): string {
  const out: string[] = [formatBrief(wanted, live, drifts), "", "Maps:"];
  for (const m of live.maps) {
    const hz = m.tick_hz ? `${m.tick_hz.toFixed(0)}Hz` : "-";
    const p99 = m.p99_ms ? `p99=${m.p99_ms.toFixed(1)}ms` : "";
    const ae = m.auto_engrams ? `auto_engrams=${m.auto_engrams.mode}${m.auto_engrams.workshop_mod_active ? "(ws!)" : ""}` : "";
    const pl = m.players.length ? m.players.map((p) => `${p.name}:v${p.payload_version ?? "?"}`).join(",") : "0 on";
    out.push(
      `  ${m.map.padEnd(13)} ${(m.running ? "UP" : "DOWN").padEnd(4)} arkfix=${shortSha(m.arkfix.sha256)}(g${m.arkfix.gen ?? "?"}) livemods=${shortSha(m.livemods.sha256)}(g${m.livemods.gen ?? "?"}) mods=${m.mounted_mods.length} ${hz} ${p99} ${ae} [${pl}]`.trimEnd(),
    );
  }
  if (live.local_clients.length) {
    out.push("", "Local clients:");
    for (const lc of live.local_clients) {
      const st = lc.running ? "RUNNING" : lc.pending_version ? `PENDING(v${lc.pending_version})` : "CLOSED";
      out.push(`  ${lc.label.padEnd(8)} ${st.padEnd(16)} active=v${lc.active_version ?? "?"}(${shortSha(lc.active_sha256)}) highest=v${lc.highest_version ?? "?"} stream=${lc.stream_version ?? "-"} note=${lc.note ?? "-"}`);
    }
  }
  if (drifts.length) {
    out.push("", `Drift (${drifts.length}):`);
    for (const d of drifts) {
      const detail = d.wanted || d.actual ? ` (wanted=${d.wanted ?? "-"} actual=${d.actual ?? "-"})` : "";
      out.push(`  [${d.severity.toUpperCase()}] ${d.kind} (${d.scope}): ${d.summary}${detail}`);
    }
  } else {
    out.push("", "Drift: NONE (live matches cluster/wanted.json)");
  }
  return out.join("\n");
}

// ---------- live data collection (panel HTTPS first, VPS probe fallback, local client) ----------

const repoRoot = resolve(import.meta.dir, "..");
export const WANTED_PATH = join(repoRoot, "cluster", "wanted.json");

export function loadWanted(path = WANTED_PATH): WantedState {
  const raw = readFileSync(path, "utf8");
  return JSON.parse(raw) as WantedState;
}

function readJsonSafe<T>(p: string): T | null {
  try {
    return existsSync(p) ? (JSON.parse(readFileSync(p, "utf8")) as T) : null;
  } catch {
    return null;
  }
}

function runningArkPaths(): string[] {
  if (process.platform !== "win32") return [];
  const p = Bun.spawnSync(
    ["powershell", "-NoProfile", "-Command", "Get-Process ShooterGame -ErrorAction SilentlyContinue | ForEach-Object { $_.Path }"],
    { stdout: "pipe", stderr: "pipe" },
  );
  return p.stdout
    .toString()
    .split(/\r?\n/)
    .map((s) => s.trim().toLowerCase())
    .filter((s) => s.endsWith(".exe"));
}

export function inspectLocalClients(): LocalClientState[] {
  if (process.platform !== "win32") return [];
  const running = runningArkPaths();
  const tinyFolder =
    readJsonSafe<string>(join(process.env.LOCALAPPDATA ?? "", "OpenARK", "tiny-folder.json")) ??
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK (Stream)";
  const tinyWin64 = join(tinyFolder, "ShooterGame", "Binaries", "Win64");
  if (!existsSync(tinyWin64)) return [];
  const pdir = join(tinyWin64, "ark-payload");
  const st = readJsonSafe<{ active_version?: number; highest_version?: number }>(join(pdir, "state.json"));
  const stream = readJsonSafe<{ version?: string }>(join(tinyWin64, "ark-stream.json"));
  let manifests: Array<{ version: number; sha256?: string; note?: string }> = [];
  if (existsSync(pdir)) {
    for (const f of readdirSync(pdir)) {
      if (!/^payload-v\d+\.manifest\.json$/.test(f)) continue;
      const m = readJsonSafe<{ version?: number; sha256?: string; note?: string }>(join(pdir, f));
      if (m && typeof m.version === "number") manifests.push({ version: m.version, sha256: m.sha256, note: m.note });
    }
  }
  manifests.sort((a, b) => b.version - a.version);
  const activeVer = st?.active_version ?? null;
  const activeM = manifests.find((m) => m.version === activeVer);
  const newestM = manifests[0];
  const isRunning = running.some((p) => p.includes(tinyWin64.toLowerCase()));
  return [
    {
      label: "tiny",
      running: isRunning,
      active_version: activeVer,
      active_sha256: activeM?.sha256 ?? null,
      highest_version: st?.highest_version ?? null,
      stream_version: stream?.version ?? null,
      pending_version: !isRunning && newestM && activeVer && newestM.version > activeVer ? newestM.version : null,
      note: activeM?.note ?? null,
    },
  ];
}

export function inspectLocalLedgers(): LocalLedgersState {
  const mainRoot = primaryCheckoutRoot(repoRoot);
  const reloadSt = readJsonSafe<{ server?: { sha?: string }; client?: { sha?: string } }>(join(mainRoot, "target", "reload-state.json"));
  let trainServerSha: string | null = null;
  const trainPath = join(mainRoot, "target", "train.jsonl");
  if (existsSync(trainPath)) {
    for (const line of readFileSync(trainPath, "utf8").split("\n").filter(Boolean)) {
      try {
        const ev = JSON.parse(line) as { event?: string; step?: string; ok?: boolean; sha?: string };
        if (ev.event === "step" && ev.step === "server" && ev.ok && ev.sha) trainServerSha = ev.sha;
      } catch {}
    }
  }
  const head = Bun.spawnSync(["git", "rev-parse", "origin/main"], { cwd: repoRoot, stdout: "pipe", stderr: "pipe" });
  return {
    reload_server_sha: reloadSt?.server?.sha ?? null,
    reload_client_sha: reloadSt?.client?.sha ?? null,
    train_server_sha: trainServerSha,
    origin_main_sha: head.exitCode === 0 ? head.stdout.toString().trim() : null,
  };
}

/** Fast HTTPS fetch from the panel's `/api/live-truth` endpoint (available once Slice 2's panel is deployed). */
async function tryPanelLiveTruthApi(): Promise<Partial<LiveSnapshot> | null> {
  try {
    const url = (process.env.OPENARK_SERVER_URL || DEFAULT_URL).replace(/\/+$/, "");
    const token = readToken();
    const res = await fetch(`${url}/api/live-truth`, {
      headers: { Authorization: `Bearer ${token}`, "X-Ark-Actor": "openark live" },
      signal: AbortSignal.timeout(4000),
    });
    if (!res.ok) return null;
    return (await res.json()) as Partial<LiveSnapshot>;
  } catch {
    return null;
  }
}

const VPS_LIVE_PROBE_SCRIPT = String.raw`
const fs = require("node:fs");
const crypto = require("node:crypto");
const cp = require("node:child_process");
const jread = p => { try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; } };
const sha = p => { try { return crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex"); } catch { return null; } };
const panelCfg = jread("/srv/ark/panel.json") || {};
const mapList = Array.isArray(panelCfg.maps) && panelCfg.maps.length ? panelCfg.maps : ["TheIsland","Ragnarok","Aberration_P","Extinction","Genesis","Gen2"];
const titles = { TheIsland:"The Island", Ragnarok:"Ragnarok", Aberration_P:"Aberration", Extinction:"Extinction", Genesis:"Genesis Part 1", Gen2:"Genesis Part 2" };
let panelPid = null;
try { panelPid = Number(cp.execSync("systemctl show -p MainPID --value ark-panel", {encoding:"utf8"}).trim()) || null; } catch {}
const relCur = jread("/srv/ark/releases/current.json");
const payloadLatest = jread("/srv/ark/client/payload-latest.json");
let iniActiveMods = null;
try {
  const gus = fs.readFileSync("/srv/ark/server/ShooterGame/Saved/Config/LinuxServer/GameUserSettings.ini", "utf8");
  const m = /^ActiveMods=.*$/m.exec(gus);
  if (m) iniActiveMods = m[0].trim();
} catch {}
const clientReports = [];
try {
  for (const f of fs.readdirSync("/srv/ark/client-status")) {
    if (!f.endsWith(".json")) continue;
    const d = jread("/srv/ark/client-status/" + f);
    if (d) clientReports.push(d);
  }
} catch {}
let swapTail = [];
try {
  swapTail = fs.readFileSync("/srv/ark/gate/swap-log.jsonl", "utf8").trim().split("\n").slice(-10).map(l => { try { return JSON.parse(l); } catch { return null; } }).filter(Boolean);
} catch {}
const maps = mapList.map(m => {
  const d = "/srv/ark/maps/" + m;
  const pid = Number((() => { try { return fs.readFileSync(d + "/child.pid", "utf8").trim(); } catch { return ""; } })()) || null;
  const running = Boolean(pid && fs.existsSync("/proc/" + pid));
  const af = jread(d + "/arkfix-loaded.json") || {};
  const lm = jread(d + "/livemods-loaded.json") || {};
  const mods = jread(d + "/live-mods.json") || {};
  const ae = jread(d + "/auto-engrams.json");
  const tel = jread(d + "/telemetry-latest.json");
  let cmdMods = null;
  try {
    if (running) {
      const cmd = fs.readFileSync("/proc/" + pid + "/cmdline", "utf8").replace(/\0/g, " ");
      const mm = cmd.match(/GameModIds=([^\s?]+)/);
      if (mm) cmdMods = mm[1].split(",").filter(Boolean);
    }
  } catch {}
  return {
    map: m,
    title: titles[m] || m,
    running,
    pid,
    arkfix: { sha256: af.sha256 || null, gen: af.gen ?? null, ok: Boolean(af.ok), hot_swap: Boolean(af.hot_swap), swap_ms: af.swap_ms ?? null },
    livemods: { sha256: lm.sha256 || null, gen: lm.gen ?? null, ok: Boolean(lm.ok) },
    disk_arkfix_sha256: sha(d + "/libarkfix.so"),
    disk_livemods_sha256: sha(d + "/liblivemods.so"),
    good_arkfix_sha256: sha("/srv/ark/gate/good/" + m + "/libarkfix.so"),
    good_livemods_sha256: sha("/srv/ark/gate/good/" + m + "/liblivemods.so"),
    pending_change: fs.existsSync(d + "/pending-change.json"),
    crash_breaker: fs.existsSync("/srv/ark/gate/blocked/breaker-" + m + ".json"),
    mounted_mods: Array.isArray(mods.mods) ? mods.mods.map(String) : [],
    cmdline_mods: cmdMods,
    players: Array.isArray(mods.players) ? mods.players.map(p => ({
      name: String(p.name || ""),
      map: m,
      payload_version: typeof p.payload_version === "number" ? p.payload_version : null,
      payload_sha256: p.payload_sha256 || null,
      status: p.status || null,
      client_dir: p.client_dir || null,
    })) : [],
    auto_engrams: ae ? {
      mode: String(ae.mode || "off"),
      include_tek: Boolean(ae.include_tek),
      workshop_mod_active: Boolean(ae.workshop_mod_active),
      catalog_entries: typeof ae.catalog_entries === "number" ? ae.catalog_entries : undefined,
    } : null,
    tick_hz: tel?.tick?.tick_hz ?? null,
    p99_ms: tel?.tick?.p99_ms ?? null,
  };
});
console.log(JSON.stringify({
  maps,
  panel: {
    running: Boolean(panelPid && fs.existsSync("/proc/" + panelPid)),
    running_exe_sha256: panelPid ? sha("/proc/" + panelPid + "/exe") : null,
    bin_sha256: sha("/srv/ark/bin/ark"),
    releases_current_sha: relCur?.sha || null,
    releases_current_sha256: relCur?.sha256 || null,
    bin_arkfix_sha256: sha("/srv/ark/bin/libarkfix.so"),
    bin_livemods_sha256: sha("/srv/ark/bin/liblivemods.so"),
    staging_arkfix_sha256: sha("/srv/ark/gate/staging/libarkfix.so"),
    staging_livemods_sha256: sha("/srv/ark/gate/staging/liblivemods.so"),
    ini_active_mods_raw: iniActiveMods,
  },
  settings: panelCfg.settings || {},
  engram_hiding: {
    hide_vanilla_reusable_engrams: panelCfg.hide_vanilla_reusable_engrams,
    hide_vanilla_splus_engrams: panelCfg.hide_vanilla_splus_engrams,
  },
  client_feed: {
    version: payloadLatest?.version ?? null,
    sha256: payloadLatest?.sha256 ?? null,
    note: payloadLatest?.note ?? null,
    built_at: payloadLatest?.built_at ?? null,
  },
  client_reports: clientReports,
  recent_swaps: swapTail,
}));
`;

export async function collectLiveSnapshot(opts: { includeLocal?: boolean; skipApi?: boolean } = {}): Promise<LiveSnapshot> {
  const t0 = performance.now();
  const includeLocal = opts.includeLocal ?? true;
  let source: LiveSnapshot["source"] = "panel-api";
  let remote: Partial<LiveSnapshot> | null = opts.skipApi ? null : await tryPanelLiveTruthApi();
  if (!remote) {
    source = "vps-probe";
    const r = await sshRun(`node -e ${shQuote(VPS_LIVE_PROBE_SCRIPT)}`, { capture: true });
    if (r.status !== 0) {
      throw new Error(`live probe failed (status ${r.status}): ${String(r.stderr || r.stdout).trim()}`);
    }
    remote = JSON.parse(String(r.stdout)) as Partial<LiveSnapshot>;
  }
  const local_clients = includeLocal ? inspectLocalClients() : [];
  const local_ledgers = includeLocal ? inspectLocalLedgers() : undefined;
  return {
    captured_at: new Date().toISOString(),
    source,
    capture_ms: Math.round(performance.now() - t0),
    maps: remote.maps ?? [],
    panel: remote.panel ?? {
      running: false,
      running_exe_sha256: null,
      bin_sha256: null,
      releases_current_sha: null,
      releases_current_sha256: null,
      bin_arkfix_sha256: null,
      bin_livemods_sha256: null,
    },
    settings: remote.settings ?? {},
    engram_hiding: remote.engram_hiding,
    client_feed: remote.client_feed ?? { version: null, sha256: null, note: null },
    site_version: remote.site_version ?? null,
    client_reports: remote.client_reports ?? [],
    local_clients,
    local_ledgers,
    recent_swaps: remote.recent_swaps ?? [],
  };
}

/** Writes a cached brief to `<repo>/target/live-brief.txt` so worktree/session startup can surface it in <10 ms. */
export function writeBriefCache(text: string, root = repoRoot): string {
  const dir = join(root, "target");
  mkdirSync(dir, { recursive: true });
  const file = join(dir, "live-brief.txt");
  writeFileSync(file, `${text}\n`, "utf8");
  return file;
}

/** Reads a cached brief if fresher than `maxAgeMs` (default 30 s). */
export function readFreshBriefCache(maxAgeMs = 30_000, root = repoRoot): string | null {
  const file = join(root, "target", "live-brief.txt");
  if (!existsSync(file)) return null;
  try {
    const st = statSync(file);
    if (Date.now() - st.mtimeMs <= maxAgeMs) return readFileSync(file, "utf8").trim();
  } catch {}
  return null;
}

// ---------- CLI ----------

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--help") || args.includes("-h")) {
    console.log(`usage: openark live [diff|check|watch|gaps] [--brief] [--json] [--interval <s>] [--no-local] [--cached]
  (no subcommand)   full live truth across all 6 maps, panel, mods, settings, features & clients
  --brief           compact <=14-line live summary for agents (also refreshes target/live-brief.txt)
  --cached          use target/live-brief.txt if <=30 s old (instant agent startup)
  diff              print only drift items; exit 1 when any error/warn drift exists
  check             strict CI/pre-flight check: exit 1 if any error/warn drift or wanted.json leak
  watch             poll every --interval s (default 5) and announce drift changes immediately
  gaps              show what can and cannot swap live yet (biggest gaps first)`);
    return;
  }

  const json = args.includes("--json");
  const brief = args.includes("--brief");
  const cached = args.includes("--cached");
  const noLocal = args.includes("--no-local");
  const sub = args.find((a) => !a.startsWith("-")) ?? "";

  if (sub === "gaps") {
    if (json) {
      console.log(JSON.stringify(SWAP_CAPABILITIES, null, 2));
      return;
    }
    console.log("Live-swap capability matrix (biggest gaps first):");
    for (const g of SWAP_CAPABILITIES) {
      console.log(`  [${g.live_swap.toUpperCase().padEnd(7)}] ${g.kind} (${g.typical_s})`);
      console.log(`            why: ${g.reason}`);
      if (g.live_swap !== "yes") console.log(`            fix: ${g.what_it_takes}`);
    }
    return;
  }

  if (brief && cached) {
    const hit = readFreshBriefCache();
    if (hit) {
      console.log(hit);
      return;
    }
  }

  const rawWanted = readFileSync(WANTED_PATH, "utf8");
  const leaks = validateWantedPublicSafety(rawWanted);
  if (leaks.length) {
    console.error("REFUSED: cluster/wanted.json failed public-safety check:\n  " + leaks.join("\n  "));
    process.exit(1);
  }
  const wanted = JSON.parse(rawWanted) as WantedState;

  if (sub === "watch") {
    const idx = args.indexOf("--interval");
    const intervalS = Math.max(2, Number(idx >= 0 ? args[idx + 1] : 5) || 5);
    let prevSig = "";
    console.log(`[live watch] polling every ${intervalS}s against cluster/wanted.json (Ctrl-C to stop)`);
    for (;;) {
      const t0 = performance.now();
      const live = await collectLiveSnapshot({ includeLocal: !noLocal });
      const drifts = computeDrift(wanted, live);
      const sig = JSON.stringify(drifts.map((d) => `${d.severity}:${d.kind}:${d.scope}:${d.actual ?? ""}`));
      if (sig !== prevSig) {
        prevSig = sig;
        const ms = Math.round(performance.now() - t0);
        console.log(`\n[${live.captured_at}] drift changed (${drifts.length} item(s), detected in ${ms} ms):`);
        console.log(formatBrief(wanted, live, drifts));
      }
      await new Promise((r) => setTimeout(r, intervalS * 1000));
    }
  }

  const live = await collectLiveSnapshot({ includeLocal: !noLocal });
  const drifts = computeDrift(wanted, live);
  const briefText = formatBrief(wanted, live, drifts);
  try {
    writeBriefCache(briefText);
  } catch {}

  if (json) {
    console.log(JSON.stringify({ wanted_schema: wanted.schema_version, live, drifts }, null, 2));
  } else if (brief) {
    console.log(briefText);
  } else if (sub === "diff" || sub === "check") {
    if (!drifts.length) console.log(`OK: zero drift (${live.maps.length} maps, ${live.capture_ms}ms via ${live.source})`);
    else {
      for (const d of drifts) {
        const detail = d.wanted || d.actual ? ` (wanted=${d.wanted ?? "-"} actual=${d.actual ?? "-"})` : "";
        console.log(`[${d.severity.toUpperCase()}] ${d.kind} (${d.scope}): ${d.summary}${detail}`);
      }
    }
  } else {
    console.log(formatFull(wanted, live, drifts));
  }

  if ((sub === "diff" || sub === "check") && drifts.some((d) => d.severity === "error" || d.severity === "warn")) {
    process.exit(1);
  }
}

if (import.meta.main) {
  main().catch((e) => {
    console.error(`openark live failed: ${(e as Error).message}`);
    process.exit(1);
  });
}

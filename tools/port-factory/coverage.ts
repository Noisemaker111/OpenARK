#!/usr/bin/env bun
// `tools/port-factory/coverage.ts` — Stage 88.7 live play-coverage runner & ARK C++ census.
//
// Measures which stock Linux server functions actually execute during:
//   1) boot -> ready (`boot`)
//   2) idle + active parity route with stand-in pawn waking wild dinos (`route`)
//   3) world operations: SaveWorld + ForceUpdateDynamicConfig + DestroyWildDinos + respawn ticks (`play`)
// Cross-references the executed Linux functions against `ShooterGameServer.pdb` (~25k ARK C++ functions)
// and writes `coverage-census.json` (used directly by `tools/port-factory/plan.ts`).
//
// Usage:
//   bun tools/port-factory/coverage.ts [--map TheIsland] [--empty 15] [--route 90] [--respawn 20]
//                                      [--out <coverage-census.json>] [--keep]
//   bun tools/port-factory/coverage.ts analyze --boot <boot.txt> --play <play.txt> [--route-txt <route.txt>]
//                                      --exe-tables <exe.json> [--out <coverage-census.json>]
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import {
  exeTables,
  parseCoverage,
  parseFuncList,
  type CoverageHeader,
} from "../../ark-render/tools/vps/coverage.ts";
import { buildServerLibs } from "../../ark-render/tools/vps/live.ts";
import { loadSyms, lookup } from "../../ark-render/tools/vps/profile-classify.ts";
import {
  assignModules,
  moduleLabel,
  moduleOf,
  SERVER_MODULES,
} from "../../ark-render/tools/vps/server-modules.ts";
import { PROGRESS_LINE, requestText, upWithMask } from "../parity/run.ts";
import { loadServerIndices, type WinIndexData } from "./pdb-index.ts";

const ROOT = resolve(import.meta.dir, "../..");
const OUT_DIR = resolve(ROOT, "target/port-factory");

/** Native-server modules that constitute ARK's own C++ game code (excluding reflection-gen, client-ui, UE4 engine, thirdparty). */
export const ARK_GAME_MODULES = new Set([
  "game-dino",
  "game-character",
  "game-items",
  "game-structures",
  "game-buffs",
  "game-world",
  "game-weapons",
  "rpc-impl",
  "game-other",
  "saves",
]);

/** Modules excluded from the native server rewrite (generated glue or client-only code). */
export const EXCLUDED_MODULES = new Set(["reflection-gen", "client-ui"]);

export interface CoverageModuleStats {
  id: string;
  label: string;
  category: "ark-game" | "engine" | "excluded" | "thirdparty";
  linux_total: number;
  linux_kb: number;
  linux_named: number;
  boot_hit: number;
  route_added: number;
  play_ops_added: number;
  total_hit: number;
  total_hit_kb: number;
  hit_pct: number;
  pdb_total?: number;
  pdb_kb?: number;
  pdb_matched_executed?: number;
}

export interface ExecutedFunctionRecord {
  linux_addr: number;
  linux_size: number;
  name?: string;
  module: string;
  phase: "boot" | "route" | "play_ops";
  first_hit_ms: number;
}

export interface CoverageCensus {
  schema_version: 1;
  measured_at: string;
  map: string;
  scenario: {
    empty_secs: number;
    route_secs: number;
    respawn_secs: number;
    rcon_ops: string[];
    route_rows?: number;
    near_moving_dino_s?: number;
  };
  headers: {
    boot: CoverageHeader | null;
    route: CoverageHeader | null;
    play: CoverageHeader | null;
  };
  totals: {
    linux_exe_funcs: number;
    linux_exe_kb: number;
    linux_named_funcs: number;
    boot_hit: number;
    route_hit: number;
    play_hit: number;
    boot_to_play_delta: number;
    ark_game_linux_total: number;
    ark_game_linux_boot: number;
    ark_game_linux_route: number;
    ark_game_linux_play: number;
    ark_game_linux_play_pct: number;
    ark_game_pdb_total: number;
    ark_game_pdb_executed_named: number;
    ark_game_pdb_estimated_executed: number;
    engine_server_linux_total: number;
    engine_server_linux_play: number;
    excluded_linux_total: number;
    excluded_linux_play: number;
  };
  modules: CoverageModuleStats[];
  /** Demangled names of all executed named functions (consumed by `tools/port-factory/plan.ts`). */
  executed_named_functions: string[];
  /** Per-phase counts of newly hit named ARK C++ functions (top samples). */
  play_delta_samples: {
    route_named: string[];
    play_ops_named: string[];
  };
  /** Full list of executed Linux functions (hex addr, size, phase, module, optional name). */
  executed_linux_funcs: ExecutedFunctionRecord[];
}

export function moduleCategory(id: string): CoverageModuleStats["category"] {
  if (EXCLUDED_MODULES.has(id)) return "excluded";
  if (ARK_GAME_MODULES.has(id)) return "ark-game";
  if (id === "thirdparty") return "thirdparty";
  return "engine";
}

/** Classify a Windows PDB function into one of `SERVER_MODULES` (matching `openark vps coverage pdb`). */
export function classifyPdbFunc(pretty: string, mangled = ""): string {
  const hit = moduleOf(pretty) ?? (mangled ? moduleOf(mangled) : undefined);
  if (hit) return hit.id;
  if (/^(APrimal|UPrimal|FPrimal|AShooter|UShooter|FShooter|ANPCZone|ADayCycle|ABiome|ATribe|FTribe|UVictoryCore|AMission|AExplosive|ABuff|UDino)/.test(pretty)) {
    return "game-other";
  }
  if (/^(physx::|Px[A-Z]|Sq::|Gu::|Sc::|Bp::|Dy::|Cm::)/.test(pretty)) return "physics";
  return "ue4-other";
}

/** Build a complete `CoverageCensus` from Linux exe tables, boot/route/play `coverage.txt`, and optional Windows `WinIndexData`. */
export function buildCoverageCensus(input: {
  map: string;
  exeTables: { funcs: string; map: string; nm: string };
  bootText: string;
  routeText: string;
  playText: string;
  scenario: CoverageCensus["scenario"];
  winIndex?: WinIndexData;
}): CoverageCensus {
  const funcs = parseFuncList(input.exeTables.funcs);
  const syms = loadSyms(input.exeTables.map, input.exeTables.nm);
  const names = funcs.map((f) => {
    const s = lookup(syms, f.start);
    return s && s.start === f.start ? s.name : undefined;
  });
  const mods = assignModules(
    funcs.map((f) => f.start),
    names,
  );

  const boot = parseCoverage(input.bootText);
  const route = parseCoverage(input.routeText);
  const play = parseCoverage(input.playText);

  // Merge cumulative hits (monotonically increasing, but union defensively in case of order quirks)
  const bootHits = boot.hits;
  const routeHits = new Map<number, number>(bootHits);
  for (const [a, ms] of route.hits) if (!routeHits.has(a)) routeHits.set(a, ms);
  const playHits = new Map<number, number>(routeHits);
  for (const [a, ms] of play.hits) if (!playHits.has(a)) playHits.set(a, ms);

  const rowMap = new Map<string, CoverageModuleStats>();
  const executedNamed = new Set<string>();
  const routeNamedDelta: string[] = [];
  const playOpsNamedDelta: string[] = [];
  const executedLinux: ExecutedFunctionRecord[] = [];

  for (let i = 0; i < funcs.length; i++) {
    const f = funcs[i]!;
    const modId = mods[i]!;
    const name = names[i];
    let row = rowMap.get(modId);
    if (!row) {
      row = {
        id: modId,
        label: moduleLabel(modId),
        category: moduleCategory(modId),
        linux_total: 0,
        linux_kb: 0,
        linux_named: 0,
        boot_hit: 0,
        route_added: 0,
        play_ops_added: 0,
        total_hit: 0,
        total_hit_kb: 0,
        hit_pct: 0,
      };
      rowMap.set(modId, row);
    }
    row.linux_total += 1;
    row.linux_kb += f.size / 1024;
    if (name) row.linux_named += 1;

    const hitMs = playHits.get(f.start);
    if (hitMs !== undefined) {
      const inBoot = bootHits.has(f.start);
      const inRoute = routeHits.has(f.start);
      const phase: ExecutedFunctionRecord["phase"] = inBoot ? "boot" : inRoute ? "route" : "play_ops";
      if (inBoot) row.boot_hit += 1;
      else if (inRoute) row.route_added += 1;
      else row.play_ops_added += 1;
      row.total_hit += 1;
      row.total_hit_kb += f.size / 1024;
      if (name) {
        executedNamed.add(name);
        if (phase === "route" && routeNamedDelta.length < 100) routeNamedDelta.push(name);
        if (phase === "play_ops" && playOpsNamedDelta.length < 100) playOpsNamedDelta.push(name);
      }
      executedLinux.push({
        linux_addr: f.start,
        linux_size: f.size,
        ...(name ? { name } : {}),
        module: modId,
        phase,
        first_hit_ms: hitMs,
      });
    }
  }

  // Optional Windows PDB cross-reference (exact count of ARK C++ functions in ShooterGameServer.pdb)
  let arkGamePdbTotal = 0;
  let arkGamePdbMatched = 0;
  if (input.winIndex) {
    const pdbCounts = new Map<string, { total: number; kb: number; matched: number }>();
    for (const f of input.winIndex.funcs) {
      const modId = classifyPdbFunc(f.pretty, f.mangled);
      const cur = pdbCounts.get(modId) ?? { total: 0, kb: 0, matched: 0 };
      cur.total += 1;
      cur.kb += f.size / 1024;
      if (executedNamed.has(f.pretty)) cur.matched += 1;
      pdbCounts.set(modId, cur);
    }
    for (const [modId, stats] of pdbCounts) {
      let row = rowMap.get(modId);
      if (!row) {
        row = {
          id: modId,
          label: moduleLabel(modId),
          category: moduleCategory(modId),
          linux_total: 0,
          linux_kb: 0,
          linux_named: 0,
          boot_hit: 0,
          route_added: 0,
          play_ops_added: 0,
          total_hit: 0,
          total_hit_kb: 0,
          hit_pct: 0,
        };
        rowMap.set(modId, row);
      }
      row.pdb_total = stats.total;
      row.pdb_kb = Math.round(stats.kb * 10) / 10;
      row.pdb_matched_executed = stats.matched;
      if (ARK_GAME_MODULES.has(modId)) {
        arkGamePdbTotal += stats.total;
        arkGamePdbMatched += stats.matched;
      }
    }
  }

  const modules = [...rowMap.values()]
    .map((r) => ({
      ...r,
      linux_kb: Math.round(r.linux_kb * 10) / 10,
      total_hit_kb: Math.round(r.total_hit_kb * 10) / 10,
      hit_pct: r.linux_total > 0 ? Math.round((r.total_hit / r.linux_total) * 1000) / 10 : 0,
    }))
    .sort((a, b) => b.total_hit - a.total_hit || b.linux_total - a.linux_total);

  const sumBy = (pred: (m: CoverageModuleStats) => boolean) =>
    modules.filter(pred).reduce(
      (a, m) => ({
        total: a.total + m.linux_total,
        boot: a.boot + m.boot_hit,
        route: a.route + m.boot_hit + m.route_added,
        play: a.play + m.total_hit,
      }),
      { total: 0, boot: 0, route: 0, play: 0 },
    );

  const ark = sumBy((m) => m.category === "ark-game");
  const eng = sumBy((m) => m.category === "engine");
  const exc = sumBy((m) => m.category === "excluded");

  const arkPlayPct = ark.total > 0 ? Math.round((ark.play / ark.total) * 1000) / 10 : 0;
  // Estimate of executed PDB ARK functions applying the measured Linux ARK hit rate to the PDB ARK denominator
  const arkPdbEstimated = arkGamePdbTotal > 0 ? Math.round((arkGamePdbTotal * arkPlayPct) / 100) : ark.play;

  return {
    schema_version: 1,
    measured_at: new Date().toISOString(),
    map: input.map,
    scenario: input.scenario,
    headers: { boot: boot.header, route: route.header, play: play.header },
    totals: {
      linux_exe_funcs: funcs.length,
      linux_exe_kb: Math.round(funcs.reduce((s, f) => s + f.size, 0) / 102.4) / 10,
      linux_named_funcs: names.filter(Boolean).length,
      boot_hit: bootHits.size,
      route_hit: routeHits.size,
      play_hit: playHits.size,
      boot_to_play_delta: playHits.size - bootHits.size,
      ark_game_linux_total: ark.total,
      ark_game_linux_boot: ark.boot,
      ark_game_linux_route: ark.route,
      ark_game_linux_play: ark.play,
      ark_game_linux_play_pct: arkPlayPct,
      ark_game_pdb_total: arkGamePdbTotal,
      ark_game_pdb_executed_named: arkGamePdbMatched,
      ark_game_pdb_estimated_executed: arkPdbEstimated,
      engine_server_linux_total: eng.total,
      engine_server_linux_play: eng.play,
      excluded_linux_total: exc.total,
      excluded_linux_play: exc.play,
    },
    modules,
    executed_named_functions: [...executedNamed].sort(),
    play_delta_samples: {
      route_named: routeNamedDelta,
      play_ops_named: playOpsNamedDelta,
    },
    executed_linux_funcs: executedLinux,
  };
}

export function formatCensusSummary(c: CoverageCensus): string {
  const t = c.totals;
  const lines = [
    `Play-Coverage Census (${c.map}, ${c.measured_at}):`,
    `  Linux exe: ${t.linux_exe_funcs.toLocaleString()} functions (${(t.linux_exe_kb / 1024).toFixed(1)} MB), ${t.linux_named_funcs.toLocaleString()} named`,
    `  Executed:  boot ${t.boot_hit.toLocaleString()} -> route ${t.route_hit.toLocaleString()} (+${(t.route_hit - t.boot_hit).toLocaleString()}) -> full play ${t.play_hit.toLocaleString()} (+${t.boot_to_play_delta.toLocaleString()} after boot)`,
    `  ARK C++ game modules (Linux): ${t.ark_game_linux_play.toLocaleString()} / ${t.ark_game_linux_total.toLocaleString()} (${t.ark_game_linux_play_pct}%) [boot ${t.ark_game_linux_boot.toLocaleString()}, route ${t.ark_game_linux_route.toLocaleString()}, play ${t.ark_game_linux_play.toLocaleString()}]`,
    ...(t.ark_game_pdb_total > 0
      ? [
          `  ARK C++ game modules (Win PDB): ${t.ark_game_pdb_total.toLocaleString()} total, ${t.ark_game_pdb_executed_named.toLocaleString()} exact named hits, ~${t.ark_game_pdb_estimated_executed.toLocaleString()} estimated executed (${t.ark_game_linux_play_pct}%)`,
        ]
      : []),
    `  Server UE4 engine modules:    ${t.engine_server_linux_play.toLocaleString()} / ${t.engine_server_linux_total.toLocaleString()}`,
    `  Excluded (reflection/client): ${t.excluded_linux_play.toLocaleString()} / ${t.excluded_linux_total.toLocaleString()}`,
    `  ${"module".padEnd(16)} ${"cat".padEnd(10)} ${"total".padStart(7)} ${"boot".padStart(7)} ${"+route".padStart(7)} ${"+ops".padStart(6)} ${"play".padStart(7)} ${"%".padStart(6)}  ${"pdb".padStart(7)}`,
  ];
  for (const m of c.modules) {
    lines.push(
      `  ${m.id.padEnd(16)} ${m.category.padEnd(10)} ${String(m.linux_total).padStart(7)} ${String(m.boot_hit).padStart(7)} ${("+" + m.route_added).padStart(7)} ${("+" + m.play_ops_added).padStart(6)} ${String(m.total_hit).padStart(7)} ${(m.hit_pct.toFixed(1) + "%").padStart(6)}  ${String(m.pdb_total ?? "-").padStart(7)}`,
    );
  }
  return lines.join("\n");
}

async function ssh(cmd: string, show?: RegExp): Promise<string> {
  let partial = "";
  const onOutput = show
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) if (show.test(l)) console.log(`  ${l.trim()}`);
      }
    : undefined;
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput });
  const out = String(r.stdout);
  if (r.status !== 0) {
    throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  }
  return out;
}

function readCoverageScript(name: string): string {
  const s = `/srv/ark/testmaps/${name}/state`;
  return `rm -f ${s}/coverage.txt; touch ${s}/coverage.req
timeout 120 tail -n +1 -F ${s}/coverage.txt 2>/dev/null | grep -q -m1 '^coverage ' || { echo NOCOVERAGE; exit 1; }
cat ${s}/coverage.txt`;
}

function flag(args: string[], k: string, dflt: string): string {
  const i = args.indexOf(k);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

/** Parse parity.jsonl route rows to verify dinos actually woke up and moved during coverage. */
export function summarizeParityJsonl(jsonl: string): { rows: number; nearMovingDinoS: number } {
  let rows = 0;
  let nearMovingDinoS = 0;
  for (const line of jsonl.split(/\r?\n/)) {
    if (!line.trim().startsWith("{")) continue;
    try {
      const obj = JSON.parse(line) as { kind?: string; phase?: string; near_moving?: number };
      if (obj.kind === "sample" && obj.phase === "route") {
        rows += 1;
        nearMovingDinoS += Number(obj.near_moving ?? 0);
      }
    } catch {}
  }
  return { rows, nearMovingDinoS };
}

async function runLive(args: string[]): Promise<void> {
  const map = flag(args, "--map", "TheIsland");
  const emptySecs = Number(flag(args, "--empty", "15"));
  const routeSecs = Number(flag(args, "--route", "90"));
  const respawnSecs = Number(flag(args, "--respawn", "20"));
  const seed = Number(flag(args, "--seed", "1"));
  const outPath = resolve(flag(args, "--out", resolve(OUT_DIR, "coverage-census.json")));
  const keep = args.includes("--keep");

  const id = Date.now().toString(36).slice(-6);
  const name = `pf-cov-${id}`;
  mkdirSync(dirname(outPath), { recursive: true });
  mkdirSync(OUT_DIR, { recursive: true });

  console.log(`port-factory coverage (${map}): building/locating arkfix + livemods...`);
  const build = await buildServerLibs();
  console.log(`  built ${build.compiled}: arkfix ${build.hashes.arkfix!.slice(0, 12)}, livemods ${build.hashes.livemods!.slice(0, 12)}`);

  const rconOps = ["ListPlayers", "ForceUpdateDynamicConfig", "SaveWorld", "DestroyWildDinos"];
  try {
    await ssh(
      `echo ${name} > /tmp/arkfix-coverage.arm && ${upWithMask(
        name,
        `--owner port-factory-cov --map ${map} --from-save ${map} --arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`,
        "0",
      )}`,
      PROGRESS_LINE,
    );
    await ssh(`ark wait ${name} ready; rc=$?; rm -f /tmp/arkfix-coverage.arm; exit $rc`, PROGRESS_LINE);

    // 1. Boot snapshot
    const bootText = await ssh(readCoverageScript(name));
    console.log(`  [boot] ${bootText.split("\n")[0]}`);

    // 2. Active play route (idle + stand-in pawn waking & moving wild dinos across 8 waypoints;
    //    omitting start_world/waypoints lets parity_probe pick seeded wild dinos itself without failing on early peek)
    const s = `/srv/ark/testmaps/${name}/state`;
    const req = requestText(`pf-cov-${id}`, { mask: 0n, idle: 1 }, { empty: emptySecs, route: routeSecs, seed });
    console.log(`  [route] running ${emptySecs}s empty + ${routeSecs}s active dino route...`);
    await ssh(`rm -f ${s}/parity.jsonl; printf %s ${shQuote(req)} > ${s}/.parity.req && mv ${s}/.parity.req ${s}/parity.req
timeout ${emptySecs + routeSecs + 240} tail -n +1 -F ${s}/parity.jsonl 2>/dev/null | grep -q -m1 '"kind":"end"' || { echo NOEND; exit 1; }`);
    const parityLog = await ssh(`cat ${s}/parity.jsonl`);
    const routeStats = summarizeParityJsonl(parityLog);
    const routeText = await ssh(readCoverageScript(name));
    console.log(`  [route] ${routeText.split("\n")[0]} (route_rows=${routeStats.rows}, near_moving_dino_s=${routeStats.nearMovingDinoS})`);

    // 3. World operations: config reload, full world save, wild dino wipe + repopulation spawning
    console.log(`  [play-ops] running RCON ops (${rconOps.join(", ")}) + ${respawnSecs}s respawn window...`);
    for (const op of rconOps) {
      const res = await ssh(`ark run ${name} ${shQuote(op)} || true`);
      console.log(`    rcon ${op}: ${res.trim().split("\n").pop() ?? "(ok)"}`);
    }
    // Wait for repopulation ticks using a short second parity probe empty window (event-driven, no shell sleep!)
    const repopReq = requestText(`pf-repop-${id}`, { mask: 0n, idle: 0 }, { empty: respawnSecs, route: 5, seed: seed + 1 });
    await ssh(`rm -f ${s}/parity.jsonl; printf %s ${shQuote(repopReq)} > ${s}/.parity.req && mv ${s}/.parity.req ${s}/parity.req
timeout ${respawnSecs + 120} tail -n +1 -F ${s}/parity.jsonl 2>/dev/null | grep -q -m1 '"kind":"end"' || true`);
    const playText = await ssh(readCoverageScript(name));
    console.log(`  [play] ${playText.split("\n")[0]}`);

    // Save raw dumps in target/port-factory/ for offline re-analysis
    writeFileSync(resolve(OUT_DIR, `cov-${id}-boot.txt`), bootText);
    writeFileSync(resolve(OUT_DIR, `cov-${id}-route.txt`), routeText);
    writeFileSync(resolve(OUT_DIR, `cov-${id}-play.txt`), playText);

    const tables = await exeTables();
    let winIndex: WinIndexData | undefined;
    try {
      winIndex = loadServerIndices(ROOT).win;
    } catch (e) {
      console.warn(`  note: skipping Windows PDB cross-reference (${e instanceof Error ? e.message : e})`);
    }
    const census = buildCoverageCensus({
      map,
      exeTables: tables,
      bootText,
      routeText,
      playText,
      scenario: {
        empty_secs: emptySecs,
        route_secs: routeSecs,
        respawn_secs: respawnSecs,
        rcon_ops: rconOps,
        route_rows: routeStats.rows,
        near_moving_dino_s: routeStats.nearMovingDinoS,
      },
      winIndex,
    });
    writeFileSync(outPath, JSON.stringify(census, null, 2));
    writeFileSync(resolve(OUT_DIR, "coverage-census.json"), JSON.stringify(census, null, 2));
    console.log(formatCensusSummary(census));
    console.log(`\nSaved census -> ${outPath}`);
  } finally {
    await ssh(`rm -f /tmp/arkfix-coverage.arm`).catch(() => undefined);
    if (!keep) {
      await ssh(`ark testmap down ${name} --purge`).catch((e) => console.error(`testmap down: ${e}`));
    }
  }
}

async function runAnalyze(args: string[]): Promise<void> {
  const bootPath = flag(args, "--boot", "");
  const routePath = flag(args, "--route-txt", bootPath);
  const playPath = flag(args, "--play", bootPath);
  const exePath = flag(args, "--exe-tables", "");
  const outPath = resolve(flag(args, "--out", resolve(OUT_DIR, "coverage-census.json")));
  if (!bootPath || !exePath) {
    throw new Error("usage: coverage.ts analyze --boot <boot.txt> --play <play.txt> --exe-tables <exe.json> [--route-txt <route.txt>] [--out <file>]");
  }
  const tables = JSON.parse(readFileSync(exePath, "utf8")) as { funcs: string; map: string; nm: string };
  let winIndex: WinIndexData | undefined;
  try {
    winIndex = loadServerIndices(ROOT).win;
  } catch {}
  const census = buildCoverageCensus({
    map: flag(args, "--map", "TheIsland"),
    exeTables: tables,
    bootText: readFileSync(bootPath, "utf8"),
    routeText: readFileSync(routePath, "utf8"),
    playText: readFileSync(playPath, "utf8"),
    scenario: { empty_secs: 0, route_secs: 0, respawn_secs: 0, rcon_ops: [] },
    winIndex,
  });
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, JSON.stringify(census, null, 2));
  console.log(formatCensusSummary(census));
  console.log(`\nSaved census -> ${outPath}`);
}

export async function main(args: string[]): Promise<void> {
  if (args[0] === "analyze") {
    await runAnalyze(args.slice(1));
  } else if (args[0] === "show") {
    const file = args[1];
    if (!file || !existsSync(file)) throw new Error(`coverage-census file not found: ${file}`);
    console.log(formatCensusSummary(JSON.parse(readFileSync(file, "utf8")) as CoverageCensus));
  } else {
    await runLive(args);
  }
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

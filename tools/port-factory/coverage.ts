// `bun tools/port-factory/coverage.ts`: boot + PDB coverage census for the Stage 88.7 100x Batched Porting Factory,
// read from kept coverage dumps. Nothing here starts the game.
//
//   census [--handoff-dir <dir>] [--boot-dump <coverage.txt>] [--play-dump <coverage.txt>]
//          [--exe-json <exe-*.json>] [--out <coverage-census.json>] [--json]
import { flagValue } from "../openark-shared.ts";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { loadSyms, lookup } from "../../ark-render/tools/vps/profile-classify.ts";
import { assignModules, moduleLabel, moduleOf, SERVER_MODULES } from "../../ark-render/tools/vps/server-modules.ts";
import { cleanSymbolName, ensureServerIndices, loadLinuxMap, loadWinIndex } from "./winidx.ts";

const REPO = fileURLToPath(new URL("../../", import.meta.url));

export interface CoverageHeader { funcs: number; bytes: number; patched: number; hit: number; hit_bytes: number; now_ms: number; load_world_ms: number; first_tick_ms: number }

/** `coverage.txt` (ark-server-abi coverage::format_report): header and `start size ms` lines. */
export function parseCoverage(text: string): { header: CoverageHeader | null; hits: Map<number, number> } {
  const h = /^coverage funcs=(\d+) bytes=(\d+) patched=(\d+) hit=(\d+) hit_bytes=(\d+) now_ms=(\d+) load_world_ms=(\d+) first_tick_ms=(\d+)/m.exec(text);
  const header = h ? { funcs: +h[1]!, bytes: +h[2]!, patched: +h[3]!, hit: +h[4]!, hit_bytes: +h[5]!, now_ms: +h[6]!, load_world_ms: +h[7]!, first_tick_ms: +h[8]! } : null;
  const hits = new Map<number, number>();
  for (const x of text.matchAll(/^([0-9a-f]+) ([0-9a-f]+) (\d+)$/gm)) hits.set(parseInt(x[1]!, 16), Number(x[3]));
  return { header, hits };
}

/** `start size` hex lines: every function in the exe (the .eh_frame_hdr table). */
export function parseFuncList(text: string): { start: number; size: number }[] {
  return [...text.matchAll(/^([0-9a-f]+) ([0-9a-f]+)$/gm)].map((x) => ({ start: parseInt(x[1]!, 16), size: parseInt(x[2]!, 16) }));
}

export const ARK_GAME_MODULES = new Set([
  "game-character",
  "game-world",
  "game-items",
  "game-structures",
  "game-dino",
  "game-weapons",
  "game-buffs",
  "game-other",
  "rpc-impl",
  "saves",
]);

export const EXCLUDED_MODULES = new Set(["reflection-gen", "client-ui"]);

export interface PdbModuleLine {
  id: string;
  funcs: number;
  kb: number;
  label: string;
  category: "ark_game" | "engine_server" | "reflection_gen" | "client_ui" | "thirdparty";
}

export interface ServerPdbModuleBreakdown {
  id: string;
  label: string;
  category: "ark_game" | "engine_server" | "reflection_gen" | "client_ui" | "thirdparty";
  win_funcs: number;
  win_code_bytes: number;
  linux_mapped: number;
  boot_hit?: number;
  play_hit?: number;
}

export interface LinuxElfBootSummary {
  source: string;
  total_funcs: number;
  total_bytes: number;
  patched_funcs: number;
  boot_hit_funcs: number;
  boot_hit_bytes: number;
  boot_hit_pct: number;
  boot_bytes_pct: number;
  load_world_ms: number;
  first_tick_ms: number;
  play_status: "measured" | "boot_only_awaiting_offbox_host";
  play_hit_funcs: number | null;
  play_hit_bytes: number | null;
  play_delta_funcs: number | null;
}

export interface CoverageCensus {
  schema_version: 1;
  generated_at: string;
  host_policy: {
    dev_box_forbidden: true;
    testmaps_spawned_on_dev_box: 0;
    live_play_host: string | null;
  };
  linux_elf: LinuxElfBootSummary | null;
  client_pdb_reference: {
    source: string | null;
    total_funcs: number;
    total_kb: number;
    ark_game_funcs: number;
    ark_game_kb: number;
    engine_server_funcs: number;
    engine_server_kb: number;
    reflection_gen_funcs: number;
    client_ui_funcs: number;
    thirdparty_funcs: number;
    modules: PdbModuleLine[];
  };
  server_pdb_winidx: {
    source: string;
    linux_map_source: string | null;
    total_unique_funcs: number;
    total_code_bytes: number;
    linux_mapped_funcs: number;
    portable_server_funcs: number;
    ark_game_funcs: number;
    ark_game_code_bytes: number;
    ark_game_linux_mapped: number;
    engine_server_funcs: number;
    reflection_gen_funcs: number;
    client_ui_funcs: number;
    thirdparty_funcs: number;
    modules: ServerPdbModuleBreakdown[];
  };
  linux_elf_module_distribution: {
    source: string | null;
    total_funcs: number;
    named_funcs: number;
    ark_game_funcs: number;
    engine_server_funcs: number;
    reflection_gen_funcs: number;
    client_ui_funcs: number;
    thirdparty_funcs: number;
    modules: { id: string; funcs: number; kb: number; named: number; boot_hit?: number; play_hit?: number }[];
  };
  ark_porting_scope: {
    client_pdb_ark_funcs: number;
    server_pdb_unique_ark_funcs: number;
    server_pdb_portable_total: number;
    linux_elf_ark_funcs: number;
    linux_elf_boot_hit_ratio: number | null;
    measured_boot_ark_elf_funcs: number | null;
    measured_play_ark_elf_funcs: number | null;
    measured_play_ark_delta_funcs: number | null;
    measured_boot_portable_elf_funcs: number | null;
    measured_play_portable_elf_funcs: number | null;
    estimated_boot_ark_funcs_low: number | null;
    estimated_boot_ark_funcs_high: number | null;
    notes: string[];
  };
}

/** Categorize a `server-modules.ts` module ID into a high-level porting bucket. */
export function categorizeModule(id: string): "ark_game" | "engine_server" | "reflection_gen" | "client_ui" | "thirdparty" {
  if (id === "reflection-gen") return "reflection_gen";
  if (id === "client-ui") return "client_ui";
  if (id === "thirdparty") return "thirdparty";
  if (ARK_GAME_MODULES.has(id)) return "ark_game";
  return "engine_server";
}

/** Parse `pdb-modules.txt` lines emitted by `openark vps coverage pdb`. */
export function parsePdbModulesTxt(text: string): PdbModuleLine[] {
  const out: PdbModuleLine[] = [];
  for (const line of text.split(/\r?\n/)) {
    const m = /^\s+([a-z0-9-]+)\s+(\d+)\s+(\d+)\s+KiB\s+(.+)$/.exec(line);
    if (!m) continue;
    const id = m[1]!;
    const funcs = Number(m[2]);
    const kb = Number(m[3]);
    const label = m[4]!.replace(/\s+\[[^\]]*\]\s*$/, "").trim();
    out.push({ id, funcs, kb, label, category: categorizeModule(id) });
  }
  return out;
}

/** Parse boot coverage header from either a full `coverage.txt`, `run1.log`, or `design.txt`. */
export function parseBootCoverageEvidence(opts: {
  bootDumpText?: string;
  playDumpText?: string;
  runLogText?: string;
  designTxt?: string;
  sourceLabel?: string;
}): { summary: LinuxElfBootSummary | null; bootHits: Map<number, number>; playHits: Map<number, number> } {
  let bootHeader: CoverageHeader | null = null;
  let bootHits = new Map<number, number>();
  let playHeader: CoverageHeader | null = null;
  let playHits = new Map<number, number>();
  let source = opts.sourceLabel ?? "unknown";

  if (opts.bootDumpText) {
    const parsed = parseCoverage(opts.bootDumpText);
    bootHeader = parsed.header;
    bootHits = parsed.hits;
  }
  if (opts.playDumpText) {
    const parsed = parseCoverage(opts.playDumpText);
    playHeader = parsed.header;
    playHits = parsed.hits;
  }
  if (!bootHeader && opts.runLogText) {
    const m = /coverage funcs=(\d+) bytes=(\d+) patched=(\d+) hit=(\d+) hit_bytes=(\d+) now_ms=(\d+) load_world_ms=(\d+) first_tick_ms=(\d+)/.exec(opts.runLogText);
    if (m) {
      bootHeader = {
        funcs: Number(m[1]),
        bytes: Number(m[2]),
        patched: Number(m[3]),
        hit: Number(m[4]),
        hit_bytes: Number(m[5]),
        now_ms: Number(m[6]),
        load_world_ms: Number(m[7]),
        first_tick_ms: Number(m[8]),
      };
    }
  }
  if (!bootHeader && opts.designTxt) {
    const m1 = /Linux exe:\s*([\d,]+)\s+functions,\s*([\d.]+)\s+MB/i.exec(opts.designTxt);
    const m2 = /Boot to first tick[^0-9]*([\d,]+)\s+of them\s*\(([\d.]+)\s+MB\)/i.exec(opts.designTxt);
    if (m1 && m2) {
      const funcs = Number(m1[1]!.replace(/,/g, ""));
      const bytes = Math.round(Number(m1[2]) * 1024 * 1024);
      const hit = Number(m2[1]!.replace(/,/g, ""));
      const hit_bytes = Math.round(Number(m2[2]) * 1024 * 1024);
      bootHeader = { funcs, bytes, patched: funcs, hit, hit_bytes, now_ms: 0, load_world_ms: 0, first_tick_ms: 0 };
    }
  }
  if (!bootHeader) return { summary: null, bootHits, playHits };

  const bootPct = bootHeader.funcs > 0 ? Number(((bootHeader.hit / bootHeader.funcs) * 100).toFixed(2)) : 0;
  const bytesPct = bootHeader.bytes > 0 ? Number(((bootHeader.hit_bytes / bootHeader.bytes) * 100).toFixed(2)) : 0;
  const summary: LinuxElfBootSummary = {
    source,
    total_funcs: bootHeader.funcs,
    total_bytes: bootHeader.bytes,
    patched_funcs: bootHeader.patched,
    boot_hit_funcs: bootHeader.hit,
    boot_hit_bytes: bootHeader.hit_bytes,
    boot_hit_pct: bootPct,
    boot_bytes_pct: bytesPct,
    load_world_ms: bootHeader.load_world_ms,
    first_tick_ms: bootHeader.first_tick_ms,
    play_status: playHeader ? "measured" : "boot_only_awaiting_offbox_host",
    play_hit_funcs: playHeader ? playHeader.hit : null,
    play_hit_bytes: playHeader ? playHeader.hit_bytes : null,
    play_delta_funcs: playHeader ? playHeader.hit - bootHeader.hit : null,
  };
  return { summary, bootHits, playHits };
}

/** Find cached `exe-*.json` and `run1.log` produced by prior server-coverage runs (read-only). */
function findExistingCoverageArtifacts(handoffDir?: string): {
  pdbModulesPath?: string;
  designPath?: string;
  runLogPath?: string;
  exeJsonPath?: string;
} {
  const home = process.env.USERPROFILE ?? process.env.HOME ?? "";
  const defaultHandoff = handoffDir ?? path.join(home, ".handoffs", "OpenARK", "2026-12-14-server-native");
  const pdbModulesPath = path.join(defaultHandoff, "pdb-modules.txt");
  const designPath = path.join(defaultHandoff, "design.txt");

  let runLogPath: string | undefined;
  let exeJsonPath: string | undefined;
  const worktreesRoot = home ? path.join(home, ".t3", "worktrees", "OpenARK") : "";
  const searchDirs = [path.join(REPO, "target", "server-coverage")];
  if (worktreesRoot && existsSync(worktreesRoot)) {
    for (const wt of readdirSync(worktreesRoot)) {
      const p = path.join(worktreesRoot, wt, "target", "server-coverage");
      if (existsSync(p)) searchDirs.push(p);
    }
  }
  for (const dir of searchDirs) {
    if (!existsSync(dir)) continue;
    for (const f of readdirSync(dir)) {
      const full = path.join(dir, f);
      if (!exeJsonPath && f.startsWith("exe-") && f.endsWith(".json")) exeJsonPath = full;
      if (!runLogPath && f === "run1.log") runLogPath = full;
    }
  }
  return {
    ...(existsSync(pdbModulesPath) ? { pdbModulesPath } : {}),
    ...(existsSync(designPath) ? { designPath } : {}),
    ...(runLogPath ? { runLogPath } : {}),
    ...(exeJsonPath ? { exeJsonPath } : {}),
  };
}

/** Classify a Windows PDB function name into a `server-modules.ts` module ID. */
export function classifyWinFuncModule(pretty: string, mangled: string): string {
  const m = moduleOf(pretty) ?? moduleOf(mangled);
  if (m) return m.id;
  // ARK-specific class prefixes that `server-modules.ts` didn't explicitly enumerate
  if (/^(?:A|U|F|I|E|T)(?:Primal|Shooter|Dino|Tek|Tribe|Engram|SupplyCrate|Hexagon|Mission|Biome|ExplorerNote|Buff_)/.test(pretty)) {
    return "game-other";
  }
  if (/^(?:PhysX|physx|Px|Np|Gu|Sq|Sc|Bp|Dy|Cm)/.test(pretty)) return "physics";
  if (/^(?:std::|__|_Crt|_RTC|operator |`scalar|`vector|`eh |`vbase|`dynamic |~|type_info|__scrt|__acrt|__vcrt)/.test(pretty)) {
    return "core";
  }
  if (/^(?:curl_|SSL_|EVP_|CRYPTO_|ASN1_|BIO_|X509_|BN_|SHA|MD5|inflate|deflate|z_|opus_|celt_|silk_|icu_|png_|Imf|Iex|Vivox|vivox|EOS_|Steam)/.test(pretty)) {
    return "thirdparty";
  }
  return "ue4-other";
}

/** Build the complete `CoverageCensus` from local PDB indices + existing boot/play coverage data. */
export function buildCoverageCensus(opts: {
  handoffDir?: string;
  bootDumpPath?: string;
  playDumpPath?: string;
  exeJsonPath?: string;
  winidxPath?: string;
  linuxMapPath?: string;
  livePlayHost?: string | null;
} = {}): CoverageCensus {
  const artifacts = findExistingCoverageArtifacts(opts.handoffDir);
  const bootDumpText = opts.bootDumpPath && existsSync(opts.bootDumpPath) ? readFileSync(opts.bootDumpPath, "utf8") : undefined;
  const playDumpText = opts.playDumpPath && existsSync(opts.playDumpPath) ? readFileSync(opts.playDumpPath, "utf8") : undefined;
  const runLogText = artifacts.runLogPath ? readFileSync(artifacts.runLogPath, "utf8") : undefined;
  const designTxt = artifacts.designPath ? readFileSync(artifacts.designPath, "utf8") : undefined;

  const bootSource = opts.bootDumpPath ?? artifacts.runLogPath ?? artifacts.designPath ?? "none";
  const { summary: linuxElf, bootHits, playHits } = parseBootCoverageEvidence({
    bootDumpText,
    playDumpText,
    runLogText,
    designTxt,
    sourceLabel: bootSource,
  });

  // 1. Parse client PDB reference (`pdb-modules.txt`)
  const pdbModules = artifacts.pdbModulesPath ? parsePdbModulesTxt(readFileSync(artifacts.pdbModulesPath, "utf8")) : [];
  let clientTotalFuncs = 0;
  let clientTotalKb = 0;
  let clientArkFuncs = 0;
  let clientArkKb = 0;
  let clientEngineFuncs = 0;
  let clientEngineKb = 0;
  let clientReflFuncs = 0;
  let clientUiFuncs = 0;
  let clientTpFuncs = 0;
  for (const row of pdbModules) {
    clientTotalFuncs += row.funcs;
    clientTotalKb += row.kb;
    if (row.category === "ark_game") {
      clientArkFuncs += row.funcs;
      clientArkKb += row.kb;
    } else if (row.category === "engine_server") {
      clientEngineFuncs += row.funcs;
      clientEngineKb += row.kb;
    } else if (row.category === "reflection_gen") {
      clientReflFuncs += row.funcs;
    } else if (row.category === "client_ui") {
      clientUiFuncs += row.funcs;
    } else {
      clientTpFuncs += row.funcs;
    }
  }

  // 2. Measure real `ShooterGameServer.pdb` (`.winidx`) + `ShooterGameServer.map`
  const indices = opts.winidxPath
    ? { winidx: opts.winidxPath, linuxMap: opts.linuxMapPath }
    : ensureServerIndices(REPO);
  const winidx = loadWinIndex(indices.winidx);
  const linuxMap = indices.linuxMap && existsSync(indices.linuxMap) ? loadLinuxMap(indices.linuxMap) : undefined;

  const srvModMap = new Map<string, ServerPdbModuleBreakdown>();
  let srvTotalBytes = 0;
  let srvLinuxMapped = 0;
  let srvArkFuncs = 0;
  let srvArkBytes = 0;
  let srvArkLinuxMapped = 0;
  let srvEngineFuncs = 0;
  let srvReflFuncs = 0;
  let srvUiFuncs = 0;
  let srvTpFuncs = 0;

  for (const fn of winidx.funcs) {
    const modId = classifyWinFuncModule(fn.pretty, fn.mangled);
    const cat = categorizeModule(modId);
    const clean = cleanSymbolName(fn.pretty);
    const lm = linuxMap?.byCleanName.get(clean);
    const mapped = lm !== undefined;
    srvTotalBytes += fn.size;
    if (mapped) srvLinuxMapped++;

    let row = srvModMap.get(modId);
    if (!row) {
      row = {
        id: modId,
        label: moduleLabel(modId),
        category: cat,
        win_funcs: 0,
        win_code_bytes: 0,
        linux_mapped: 0,
        ...(bootHits.size > 0 ? { boot_hit: 0 } : {}),
        ...(playHits.size > 0 ? { play_hit: 0 } : {}),
      };
      srvModMap.set(modId, row);
    }
    row.win_funcs += 1;
    row.win_code_bytes += fn.size;
    if (mapped) {
      row.linux_mapped += 1;
      if (lm && bootHits.has(lm.addr) && row.boot_hit !== undefined) row.boot_hit += 1;
      if (lm && playHits.has(lm.addr) && row.play_hit !== undefined) row.play_hit += 1;
    }

    if (cat === "ark_game") {
      srvArkFuncs += 1;
      srvArkBytes += fn.size;
      if (mapped) srvArkLinuxMapped += 1;
    } else if (cat === "engine_server") {
      srvEngineFuncs += 1;
    } else if (cat === "reflection_gen") {
      srvReflFuncs += 1;
    } else if (cat === "client_ui") {
      srvUiFuncs += 1;
    } else {
      srvTpFuncs += 1;
    }
  }
  const srvModules = [...srvModMap.values()].sort((a, b) => b.win_funcs - a.win_funcs);

  // 3. Linux ELF module distribution (if `exe-*.json` is present)
  const exePath = opts.exeJsonPath ?? artifacts.exeJsonPath;
  let elfTotal = 0;
  let elfNamed = 0;
  let elfArk = 0;
  let elfEngine = 0;
  let elfRefl = 0;
  let elfUi = 0;
  let elfTp = 0;
  const elfModules: { id: string; funcs: number; kb: number; named: number; boot_hit?: number; play_hit?: number }[] = [];

  if (exePath && existsSync(exePath)) {
    const raw = JSON.parse(readFileSync(exePath, "utf8")) as { funcs: string; map: string; nm: string };
    const funcs = parseFuncList(raw.funcs);
    const syms = loadSyms(raw.map, raw.nm);
    const names = funcs.map((f) => {
      const s = lookup(syms, f.start);
      return s && s.start === f.start ? s.name : undefined;
    });
    const assigned = assignModules(funcs.map((f) => f.start), names);
    const byMod = new Map<string, { id: string; funcs: number; kb: number; named: number; boot_hit?: number; play_hit?: number }>();
    for (let i = 0; i < funcs.length; i++) {
      const f = funcs[i]!;
      const id = assigned[i]!;
      const hasName = names[i] !== undefined;
      elfTotal += 1;
      if (hasName) elfNamed += 1;
      const cat = categorizeModule(id);
      if (cat === "ark_game") elfArk += 1;
      else if (cat === "engine_server") elfEngine += 1;
      else if (cat === "reflection_gen") elfRefl += 1;
      else if (cat === "client_ui") elfUi += 1;
      else elfTp += 1;

      let row = byMod.get(id);
      if (!row) {
        row = {
          id,
          funcs: 0,
          kb: 0,
          named: 0,
          ...(bootHits.size > 0 ? { boot_hit: 0 } : {}),
          ...(playHits.size > 0 ? { play_hit: 0 } : {}),
        };
        byMod.set(id, row);
      }
      row.funcs += 1;
      row.kb += f.size / 1024;
      if (hasName) row.named += 1;
      if (bootHits.has(f.start) && row.boot_hit !== undefined) row.boot_hit += 1;
      if (playHits.has(f.start) && row.play_hit !== undefined) row.play_hit += 1;
    }
    for (const r of [...byMod.values()].sort((a, b) => b.funcs - a.funcs)) {
      elfModules.push({ ...r, kb: Math.round(r.kb) });
    }
  }

  let measuredBootArk = 0;
  let measuredPlayArk = 0;
  let measuredBootPortable = 0;
  let measuredPlayPortable = 0;
  for (const r of elfModules) {
    const cat = categorizeModule(r.id);
    if (cat === "ark_game") {
      measuredBootArk += r.boot_hit ?? 0;
      measuredPlayArk += r.play_hit ?? 0;
    }
    if (cat === "ark_game" || cat === "engine_server") {
      measuredBootPortable += r.boot_hit ?? 0;
      measuredPlayPortable += r.play_hit ?? 0;
    }
  }
  const hasBootHits = bootHits.size > 0 && elfTotal > 0;
  const hasPlayHits = playHits.size > 0 && elfTotal > 0;

  const bootRatio = linuxElf && linuxElf.total_funcs > 0 ? linuxElf.boot_hit_funcs / linuxElf.total_funcs : null;
  // Conservative low/high bounds on boot-executed ARK functions before live off-box play dump arrives:
  // low: applying overall boot ratio to server PDB unique ARK functions;
  // high: applying overall boot ratio to client PDB / Linux ELF ARK function pool.
  const estLow = bootRatio !== null ? Math.round(srvArkFuncs * bootRatio) : null;
  const estHigh = bootRatio !== null ? Math.round(Math.max(clientArkFuncs, elfArk) * bootRatio) : null;

  const notes: string[] = [
    `Boot coverage measured on stock TheIsland: ${linuxElf ? `${linuxElf.boot_hit_funcs.toLocaleString()} / ${linuxElf.total_funcs.toLocaleString()} ELF funcs (${linuxElf.boot_hit_pct}%)` : "not found"}.`,
    `ShooterGameServer.pdb .winidx holds ${winidx.funcs.length.toLocaleString()} unique code-bearing functions (${srvArkFuncs.toLocaleString()} ARK game, ${srvEngineFuncs.toLocaleString()} engine server, ${srvReflFuncs.toLocaleString()} reflection-gen, ${srvUiFuncs.toLocaleString()} client-ui, ${srvTpFuncs.toLocaleString()} thirdparty).`,
    linuxElf?.play_status === "measured"
      ? `Play coverage measured on ${opts.livePlayHost ?? "off-box host"}: ${linuxElf.play_hit_funcs?.toLocaleString()} total ELF funcs (+${linuxElf.play_delta_funcs?.toLocaleString()} after boot)` +
        (hasPlayHits ? `; ARK game executed=${measuredPlayArk.toLocaleString()} (boot=${measuredBootArk.toLocaleString()}, +${measuredPlayArk - measuredBootArk} play), portable server=${measuredPlayPortable.toLocaleString()}.` : ".")
      : "Live play coverage (idle + moving dinos + combat/spawns/saves) is pending an off-box host with /srv/ark/server; the live game host was NOT touched (0 testmaps spawned).",
  ];

  return {
    schema_version: 1,
    generated_at: new Date().toISOString(),
    host_policy: {
      dev_box_forbidden: true,
      testmaps_spawned_on_dev_box: 0,
      live_play_host: opts.livePlayHost ?? null,
    },
    linux_elf: linuxElf,
    client_pdb_reference: {
      source: artifacts.pdbModulesPath ?? null,
      total_funcs: clientTotalFuncs,
      total_kb: clientTotalKb,
      ark_game_funcs: clientArkFuncs,
      ark_game_kb: clientArkKb,
      engine_server_funcs: clientEngineFuncs,
      engine_server_kb: clientEngineKb,
      reflection_gen_funcs: clientReflFuncs,
      client_ui_funcs: clientUiFuncs,
      thirdparty_funcs: clientTpFuncs,
      modules: pdbModules,
    },
    server_pdb_winidx: {
      source: winidx.path,
      linux_map_source: linuxMap?.path ?? null,
      total_unique_funcs: winidx.funcs.length,
      total_code_bytes: srvTotalBytes,
      linux_mapped_funcs: srvLinuxMapped,
      portable_server_funcs: srvArkFuncs + srvEngineFuncs,
      ark_game_funcs: srvArkFuncs,
      ark_game_code_bytes: srvArkBytes,
      ark_game_linux_mapped: srvArkLinuxMapped,
      engine_server_funcs: srvEngineFuncs,
      reflection_gen_funcs: srvReflFuncs,
      client_ui_funcs: srvUiFuncs,
      thirdparty_funcs: srvTpFuncs,
      modules: srvModules,
    },
    linux_elf_module_distribution: {
      source: exePath ?? null,
      total_funcs: elfTotal,
      named_funcs: elfNamed,
      ark_game_funcs: elfArk,
      engine_server_funcs: elfEngine,
      reflection_gen_funcs: elfRefl,
      client_ui_funcs: elfUi,
      thirdparty_funcs: elfTp,
      modules: elfModules,
    },
    ark_porting_scope: {
      client_pdb_ark_funcs: clientArkFuncs,
      server_pdb_unique_ark_funcs: srvArkFuncs,
      server_pdb_portable_total: srvArkFuncs + srvEngineFuncs,
      linux_elf_ark_funcs: elfArk,
      linux_elf_boot_hit_ratio: bootRatio !== null ? Number(bootRatio.toFixed(4)) : null,
      measured_boot_ark_elf_funcs: hasBootHits ? measuredBootArk : null,
      measured_play_ark_elf_funcs: hasPlayHits ? measuredPlayArk : null,
      measured_play_ark_delta_funcs: hasBootHits && hasPlayHits ? measuredPlayArk - measuredBootArk : null,
      measured_boot_portable_elf_funcs: hasBootHits ? measuredBootPortable : null,
      measured_play_portable_elf_funcs: hasPlayHits ? measuredPlayPortable : null,
      estimated_boot_ark_funcs_low: estLow,
      estimated_boot_ark_funcs_high: estHigh,
      notes,
    },
  };
}

function printCensusSummary(c: CoverageCensus): void {
  console.log("Stage 88.7 Coverage Census");
  if (c.linux_elf) {
    const e = c.linux_elf;
    const playStr =
      e.play_status === "measured" && e.play_hit_funcs !== null
        ? `measured: ${e.play_hit_funcs.toLocaleString()} total (+${(e.play_delta_funcs ?? 0).toLocaleString()} after boot, ${((e.play_hit_bytes ?? 0) / 1048576).toFixed(1)} MB)`
        : e.play_status;
    console.log(
      `  Linux ELF boot coverage: ${e.boot_hit_funcs.toLocaleString()} / ${e.total_funcs.toLocaleString()} funcs (${e.boot_hit_pct}%), ` +
      `${(e.boot_hit_bytes / 1048576).toFixed(1)} / ${(e.total_bytes / 1048576).toFixed(1)} MB (${e.boot_bytes_pct}%) | play: ${playStr}`,
    );
  }
  const a = c.ark_porting_scope;
  if (a.measured_play_ark_elf_funcs !== null) {
    console.log(
      `  Measured ARK game executed (Linux ELF): boot=${(a.measured_boot_ark_elf_funcs ?? 0).toLocaleString()}, ` +
      `play=${a.measured_play_ark_elf_funcs.toLocaleString()} (+${(a.measured_play_ark_delta_funcs ?? 0).toLocaleString()} after boot) ` +
      `/ ${a.linux_elf_ark_funcs.toLocaleString()} ARK ELF funcs | portable server play=${(a.measured_play_portable_elf_funcs ?? 0).toLocaleString()}`,
    );
  }
  const s = c.server_pdb_winidx;
  console.log(
    `  ShooterGameServer.pdb (.winidx): ${s.total_unique_funcs.toLocaleString()} unique funcs (${(s.total_code_bytes / 1048576).toFixed(1)} MB), ` +
    `${s.linux_mapped_funcs.toLocaleString()} Linux-mapped`,
  );
  console.log(
    `    portable server: ${s.portable_server_funcs.toLocaleString()} (ARK game: ${s.ark_game_funcs.toLocaleString()} [${s.ark_game_linux_mapped.toLocaleString()} Linux-mapped], ` +
    `engine server: ${s.engine_server_funcs.toLocaleString()})`,
  );
  console.log(
    `    stripped: reflection-gen ${s.reflection_gen_funcs.toLocaleString()}, client-ui ${s.client_ui_funcs.toLocaleString()}, thirdparty ${s.thirdparty_funcs.toLocaleString()}`,
  );
  if (c.client_pdb_reference.total_funcs > 0) {
    const r = c.client_pdb_reference;
    console.log(
      `  Client PDB reference (pdb-modules.txt): ${r.total_funcs.toLocaleString()} funcs, ARK game ${r.ark_game_funcs.toLocaleString()}, ` +
      `engine server ${r.engine_server_funcs.toLocaleString()}, reflection-gen ${r.reflection_gen_funcs.toLocaleString()}, client-ui ${r.client_ui_funcs.toLocaleString()}`,
    );
  }
  if (c.linux_elf_module_distribution.total_funcs > 0) {
    const d = c.linux_elf_module_distribution;
    console.log(
      `  Linux ELF module split: ${d.total_funcs.toLocaleString()} total (${d.named_funcs.toLocaleString()} named), ` +
      `ARK game ${d.ark_game_funcs.toLocaleString()}, engine server ${d.engine_server_funcs.toLocaleString()}, ` +
      `reflection-gen ${d.reflection_gen_funcs.toLocaleString()}, client-ui ${d.client_ui_funcs.toLocaleString()}`,
    );
  }
  console.log(`  Top ShooterGameServer.pdb subsystems (by function count):`);
  for (const m of s.modules.slice(0, 12)) {
    const covCols =
      m.play_hit !== undefined
        ? `  boot=${String(m.boot_hit ?? 0).padStart(4)} play=${String(m.play_hit).padStart(4)}`
        : "";
    console.log(
      `    ${m.id.padEnd(16)} ${String(m.win_funcs).padStart(6)} fn  ${String(Math.round(m.win_code_bytes / 1024)).padStart(6)} KiB  ` +
      `linux=${String(m.linux_mapped).padStart(5)}${covCols}  [${m.category}]`,
    );
  }
}

export function cmdCoverage(args: string[]): number {
  const sub = args[0] && !args[0].startsWith("--") ? args[0] : "census";
  if (sub === "help" || args.includes("--help") || args.includes("-h")) {
    console.log(
      [
        "usage:",
        "  bun tools/port-factory/coverage.ts census [--handoff-dir <dir>] [--boot-dump <file>] [--play-dump <file>] [--out <file>] [--json]",
      ].join("\n"),
    );
    return 0;
  }
  if (sub !== "census") {
    console.error(`unknown subcommand "${sub}" (expected census)`);
    return 2;
  }

  const rest = args[0] === "census" ? args.slice(1) : args;
  const outPath = flagValue(rest, "--out") ?? path.join(REPO, "target", "port-factory", "coverage-census.json");
  const census = buildCoverageCensus({
    handoffDir: flagValue(rest, "--handoff-dir"),
    bootDumpPath: flagValue(rest, "--boot-dump"),
    playDumpPath: flagValue(rest, "--play-dump"),
    exeJsonPath: flagValue(rest, "--exe-json"),
  });
  mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });
  writeFileSync(path.resolve(outPath), JSON.stringify(census, null, 2) + "\n");
  if (rest.includes("--json")) {
    console.log(JSON.stringify(census, null, 2));
  } else {
    printCensusSummary(census);
    console.log(`  wrote ${path.resolve(outPath)}`);
  }
  return 0;
}

if (import.meta.main) {
  process.exit(cmdCoverage(process.argv.slice(2)));
}

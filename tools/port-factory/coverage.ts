// `bun tools/port-factory/coverage.ts`: Live play-coverage runner (off-box/Cloud-box only; never build-box)
// and offline boot + PDB coverage census analyzer for the Stage 88.7 100x Batched Porting Factory.
//
// Subcommands:
//   census [--handoff-dir <dir>] [--boot-dump <coverage.txt>] [--play-dump <coverage.txt>]
//          [--exe-json <exe-*.json>] [--out <coverage-census.json>] [--json]
//   run    --host <ssh-host> [--server-dir /srv/ark/server] [--map TheIsland]
//          [--empty 30] [--route 120] [--seed 1] [--scenarios idle,moving,combat,spawns,saves]
//          [--out <coverage-census.json>] [--dry-run]
//
// Safety: `build-box` / `203.0.113.11` is explicitly forbidden for testmap spawning here so Jon's live
// game host takes zero load until an off-box host (e.g., Cloud-box) has `/srv/ark/server`.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { SSH_OPTS, sshCommandArgs } from "../../ark-render/tools/lib/ssh.ts";
import { parseCoverage, parseFuncList, type CoverageHeader } from "../../ark-render/tools/vps/coverage.ts";
import { COMPUTE_NEED, computeCommand, offBoxBuildScript } from "../../ark-render/tools/vps/offbox.ts";
import { workspaceManifestScript } from "../../ark-render/tools/vps/manifest.ts";
import { liveBuildScript } from "../../ark-render/tools/vps/live.ts";
import { loadSyms, lookup } from "../../ark-render/tools/vps/profile-classify.ts";
import { assignModules, moduleLabel, moduleOf, SERVER_MODULES } from "../../ark-render/tools/vps/server-modules.ts";
import { cleanSymbolName, ensureServerIndices, loadLinuxMap, loadWinIndex } from "./winidx.ts";

const REPO = fileURLToPath(new URL("../../", import.meta.url));

/** Default dedicated off-box host for live play coverage (keeps Jon's live build-box cool). */
export const DEFAULT_COVERAGE_HOST = "game-server";

/** Live production game hosts that port-factory must NEVER spawn testmaps on. */
export const FORBIDDEN_COVERAGE_HOSTS = [
  "203.0.113.11",
  "build-box",
  "ark-vps",
  "vps",
  "localhost",
  "127.0.0.1",
] as const;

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

/** Reject `build-box` / live VPS hosts so coverage runs never spawn testmaps on Jon's live host. */
export function assertSafeCoverageHost(host: string): void {
  const normalized = host.trim().toLowerCase();
  if (!normalized) {
    throw new Error("coverage run requires --host <offbox-ssh-host> (build-box / 203.0.113.11 is forbidden)");
  }
  const hostPart = normalized.includes("@") ? normalized.split("@").pop()! : normalized;
  const bare = hostPart.split(":")[0]!;
  for (const forbidden of FORBIDDEN_COVERAGE_HOSTS) {
    if (bare === forbidden || bare.includes("203.0.113.11") || bare === "build-box") {
      throw new Error(`refused to spawn coverage testmap on forbidden host "${host}" (build-box is off-limits; use an off-box host like Cloud-box with /srv/ark/server)`);
    }
  }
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
      : "Live play coverage (idle + moving dinos + combat/spawns/saves) is pending an off-box host (e.g. Cloud-box) with /srv/ark/server; build-box was NOT touched (0 testmaps spawned).",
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

export interface RemoteCoveragePlan {
  host: string;
  sshKey?: string;
  serverDir: string;
  map: string;
  emptySecs: number;
  routeSecs: number;
  seed: number;
  scenarios: string[];
  arkfixSo?: string;
  livemodsSo?: string;
  preflightCmd: string;
  runScript: string;
}

/** Build the safe off-box SSH plan for capturing live boot + play INT3 coverage on Cloud-box/remote host. */
export function buildRemoteCoveragePlan(opts: {
  host: string;
  sshKey?: string;
  serverDir?: string;
  map?: string;
  emptySecs?: number;
  routeSecs?: number;
  seed?: number;
  scenarios?: string[];
  arkfixSo?: string;
  livemodsSo?: string;
}): RemoteCoveragePlan {
  assertSafeCoverageHost(opts.host);
  const serverDir = opts.serverDir ?? "/srv/ark/server";
  const map = opts.map ?? "TheIsland";
  const emptySecs = opts.emptySecs ?? 30;
  const routeSecs = opts.routeSecs ?? 120;
  const seed = opts.seed ?? 1;
  const scenarios = opts.scenarios ?? ["idle", "moving", "combat", "spawns", "saves"];
  const bin = `${serverDir}/ShooterGame/Binaries/Linux/ShooterGameServer`;
  const preflightCmd = `test -x "${bin}" && echo "SERVER_OK" || { echo "MISSING_SERVER ${bin}"; exit 12; }`;
  const rconCmds: string[] = ["ListPlayers", "SetTimeOfDay 12:00"];
  if (scenarios.includes("combat")) rconCmds.push("DestroyWildDinos");
  if (scenarios.includes("spawns")) rconCmds.push("ForcePoop", "GetGameLog");
  if (scenarios.includes("saves")) rconCmds.push("SaveWorld");

  const rconDriverScript = [
    `python3 - "/srv/ark/testmaps/$NAME/url.txt" ${rconCmds.map((c) => `"${c}"`).join(" ")} << 'RCON_PY' || true`,
    `import re, socket, struct, sys, time`,
    `url = open(sys.argv[1]).read()`,
    `port = int(re.search(r"RCONPort=(\\d+)", url).group(1))`,
    `pw = re.search(r"ServerAdminPassword=([^?\\s]+)", url).group(1)`,
    `def sp(s, i, t, b): d = b.encode() + b"\\x00\\x00"; s.sendall(struct.pack("<iii", len(d)+8, i, t) + d)`,
    `def rp(s):`,
    `    h = b""`,
    `    while len(h) < 12: h += s.recv(12 - len(h))`,
    `    sz, i, t = struct.unpack("<iii", h); d = b""`,
    `    while len(d) < sz - 8: d += s.recv(sz - 8 - len(d))`,
    `    return d[:-2].decode("utf-8", "replace")`,
    `s = socket.create_connection(("127.0.0.1", port), timeout=15)`,
    `sp(s, 1, 3, pw); rp(s)`,
    `for idx, cmd in enumerate(sys.argv[2:], 2): sp(s, idx, 2, cmd); rp(s); time.sleep(2)`,
    `s.close()`,
    `RCON_PY`,
  ];

  const libFlags = [
    opts.arkfixSo ? `--arkfix "${opts.arkfixSo}"` : "",
    opts.livemodsSo ? `--livemods "${opts.livemodsSo}"` : "",
  ]
    .filter(Boolean)
    .join(" ");

  const runScript = [
    "set -eu",
    `NAME="cov-pf-$(date +%s | tail -c 6)"`,
    `STATE="/srv/ark/testmaps/$NAME/state"`,
    `trap 'rm -f /tmp/arkfix-coverage.arm; ark testmap down "$NAME" --purge 2>/dev/null || true' EXIT`,
    `echo "$NAME" > /tmp/arkfix-coverage.arm`,
    `ark testmap up "$NAME" --owner port-factory-coverage --map "${map}" --from-save "${map}" --arkfix-mask 0 ${libFlags}`.trim(),
    `ark wait "$NAME" ready`,
    `rm -f /tmp/arkfix-coverage.arm`,
    `rm -f "$STATE/coverage.txt" && touch "$STATE/coverage.req"`,
    `timeout 120 tail -n +1 -F "$STATE/coverage.txt" 2>/dev/null | grep -q -m1 '^coverage '`,
    `cp "$STATE/coverage.txt" "/tmp/$NAME-boot.txt"`,
    // Exercise moving dinos via parity stand-in pawn/controller when `moving` is enabled
    ...(scenarios.includes("moving")
      ? [
          `rm -f "$STATE/parity.jsonl"`,
          `printf 'run cov-%s\\nmask 0x0\\nidle 1\\nempty_secs %d\\nroute_secs %d\\nseed %d\\n' "$NAME" ${Math.max(5, Math.min(30, emptySecs))} ${Math.max(15, Math.min(120, routeSecs))} ${seed} > "$STATE/.parity.req" && mv "$STATE/.parity.req" "$STATE/parity.req"`,
          `timeout ${Math.max(90, emptySecs + routeSecs + 120)} tail -n +1 -F "$STATE/parity.jsonl" 2>/dev/null | grep -q -m1 '"kind":"end"' || true`,
        ]
      : [`sleep ${Math.max(5, Math.min(60, emptySecs))}`]),
    ...rconDriverScript,
    `sleep 5`,
    `rm -f "$STATE/coverage.txt" && touch "$STATE/coverage.req"`,
    `timeout 120 tail -n +1 -F "$STATE/coverage.txt" 2>/dev/null | grep -q -m1 '^coverage '`,
    `cp "$STATE/coverage.txt" "/tmp/$NAME-play.txt"`,
    `echo "COV_BOOT=/tmp/$NAME-boot.txt"`,
    `echo "COV_PLAY=/tmp/$NAME-play.txt"`,
  ].join("\n");

  return {
    host: opts.host,
    ...(opts.sshKey ? { sshKey: opts.sshKey } : {}),
    serverDir,
    map,
    emptySecs,
    routeSecs,
    seed,
    scenarios,
    ...(opts.arkfixSo ? { arkfixSo: opts.arkfixSo } : {}),
    ...(opts.livemodsSo ? { livemodsSo: opts.livemodsSo } : {}),
    preflightCmd,
    runScript,
  };
}

function flagValue(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i >= 0 && args[i + 1] && !args[i + 1]!.startsWith("--") ? args[i + 1] : undefined;
}

function defaultSshKey(): string | undefined {
  const home = process.env.USERPROFILE ?? process.env.HOME ?? "";
  const k = home ? path.join(home, ".ssh", "vps") : "";
  return k && existsSync(k) ? k : undefined;
}

/** Build `libarkfix.so` + `liblivemods.so` on Linux compute (Boat) without touching build-box. */
function buildLibsOffboxForCoverage(): { arkfixLocal: string; livemodsLocal: string } {
  const cmd = computeCommand();
  if (!cmd) throw new Error("compute CLI not found on PATH");
  const built = liveBuildScript("all", true);
  const req = {
    ...built.request,
    packages: ["arkfix", "livemods"],
    artifacts: ["libarkfix.so", "liblivemods.so"],
  };
  const outRel = `target/port-factory/offbox-libs-${process.pid}`;
  const script = offBoxBuildScript(req, outRel, workspaceManifestScript(req.members));
  const b64 = Buffer.from(script, "utf8").toString("base64");
  const res = spawnSync(cmd[0]!, [...cmd.slice(1), "--need", COMPUTE_NEED, "--out", `${outRel}/**`, "bash", "-c", `echo ${b64} | base64 -d | bash`], {
    cwd: REPO,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  const arkfixLocal = path.join(REPO, outRel, "target", "release", "libarkfix.so");
  const livemodsLocal = path.join(REPO, outRel, "target", "release", "liblivemods.so");
  if (res.status !== 0 || !existsSync(arkfixLocal) || !existsSync(livemodsLocal)) {
    throw new Error(`compute build of arkfix+livemods failed (exit ${res.status}):\n${(res.stdout + res.stderr).slice(-2000)}`);
  }
  return { arkfixLocal, livemodsLocal };
}

function runRemoteCoverage(args: string[]): number {
  const host = flagValue(args, "--host") ?? process.env.ARK_COVERAGE_HOST ?? DEFAULT_COVERAGE_HOST;
  const sshKey = flagValue(args, "--ssh-key") ?? defaultSshKey();
  const serverDir = flagValue(args, "--server-dir") ?? "/srv/ark/server";
  const map = flagValue(args, "--map") ?? "TheIsland";
  const emptySecs = Number(flagValue(args, "--empty") ?? "30");
  const routeSecs = Number(flagValue(args, "--route") ?? "120");
  const seed = Number(flagValue(args, "--seed") ?? "1");
  const scenarios = (flagValue(args, "--scenarios") ?? "idle,moving,combat,spawns,saves").split(",").filter(Boolean);
  let arkfixSo = flagValue(args, "--arkfix");
  let livemodsSo = flagValue(args, "--livemods");
  const buildLibs = args.includes("--build-libs");
  const dryRun = args.includes("--dry-run");
  const outPath = flagValue(args, "--out") ?? path.join(REPO, "target", "port-factory", "coverage-census.json");

  const sshKeyArgs = sshKey ? ["-i", sshKey] : [];
  if (buildLibs && !dryRun) {
    assertSafeCoverageHost(host);
    console.log("  building libarkfix.so + liblivemods.so off-box via compute (Linux)...");
    const { arkfixLocal, livemodsLocal } = buildLibsOffboxForCoverage();
    const remoteDir = `/tmp/pf-cov-libs-${Date.now().toString(36)}`;
    spawnSync("ssh", [...SSH_OPTS, ...sshKeyArgs, host, ...sshCommandArgs(`mkdir -p "${remoteDir}"`)], { encoding: "utf8" });
    const scp = spawnSync("scp", [...SSH_OPTS, ...sshKeyArgs, arkfixLocal, livemodsLocal, `${host}:${remoteDir}/`], { encoding: "utf8" });
    if (scp.status !== 0) {
      console.error(`scp libs to ${host} failed:\n${scp.stderr}`);
      return 1;
    }
    spawnSync("ssh", [...SSH_OPTS, ...sshKeyArgs, host, ...sshCommandArgs(`chmod 755 "${remoteDir}/libarkfix.so" "${remoteDir}/liblivemods.so"`)], { encoding: "utf8" });
    arkfixSo = `${remoteDir}/libarkfix.so`;
    livemodsSo = `${remoteDir}/liblivemods.so`;
    console.log(`  uploaded fresh libraries to ${host}:${remoteDir}`);
  }

  const plan = buildRemoteCoveragePlan({ host, sshKey, serverDir, map, emptySecs, routeSecs, seed, scenarios, arkfixSo, livemodsSo });
  if (dryRun) {
    console.log(JSON.stringify(plan, null, 2));
    return 0;
  }

  // Preflight: ensure off-box host actually has ShooterGameServer installed before touching anything.
  const pre = spawnSync("ssh", [...SSH_OPTS, ...sshKeyArgs, host, ...sshCommandArgs(plan.preflightCmd)], {
    encoding: "utf8",
  });
  if (pre.status !== 0) {
    console.error(`off-box coverage preflight failed on ${plan.host} (exit ${pre.status}):\n${(pre.stdout + pre.stderr).trim()}`);
    return 1;
  }
  const exec = spawnSync("ssh", [...SSH_OPTS, ...sshKeyArgs, host, ...sshCommandArgs("bash -s")], {
    input: plan.runScript,
    encoding: "utf8",
  });
  if (exec.status !== 0) {
    console.error(`off-box coverage run failed on ${plan.host} (exit ${exec.status}):\n${(exec.stdout + exec.stderr).trim()}`);
    return 1;
  }
  const bootRemote = /COV_BOOT=(\S+)/.exec(exec.stdout)?.[1];
  const playRemote = /COV_PLAY=(\S+)/.exec(exec.stdout)?.[1];
  if (!bootRemote || !playRemote) {
    console.error("off-box coverage completed without emitting COV_BOOT / COV_PLAY paths");
    return 1;
  }
  const outDir = path.dirname(path.resolve(outPath));
  mkdirSync(outDir, { recursive: true });
  const bootLocal = path.join(outDir, "live-boot-coverage.txt");
  const playLocal = path.join(outDir, "live-play-coverage.txt");
  const pullBoot = spawnSync("ssh", [...SSH_OPTS, ...sshKeyArgs, host, ...sshCommandArgs(`cat "${bootRemote}"`)], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  const pullPlay = spawnSync("ssh", [...SSH_OPTS, ...sshKeyArgs, host, ...sshCommandArgs(`cat "${playRemote}"`)], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  writeFileSync(bootLocal, pullBoot.stdout);
  writeFileSync(playLocal, pullPlay.stdout);

  const census = buildCoverageCensus({ bootDumpPath: bootLocal, playDumpPath: playLocal, livePlayHost: plan.host });
  writeFileSync(path.resolve(outPath), JSON.stringify(census, null, 2) + "\n");
  printCensusSummary(census);
  console.log(`  wrote live play coverage census -> ${path.resolve(outPath)}`);
  return 0;
}

function printCensusSummary(c: CoverageCensus): void {
  console.log("Stage 88.7 Coverage Census (build-box testmaps spawned: 0)");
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
        "  bun tools/port-factory/coverage.ts run --host <offbox-ssh-host> [--server-dir /srv/ark/server] [--map TheIsland] [--dry-run] [--out <file>]",
      ].join("\n"),
    );
    return 0;
  }
  if (sub === "run") return runRemoteCoverage(args.slice(1));
  if (sub !== "census") {
    console.error(`unknown subcommand "${sub}" (expected census or run)`);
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

// grind.test.ts — Offline unit tests for ASE 6-cell performance matrix runner, Layer-1/3 extreme-regime covering set, unified GrindRecord schema, diff math, gap scoring, and CLI.

import { afterAll, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { loadOptRegistryFromSource } from "./parity-oracle.ts";
import {
  ALL_CELLS,
  AB_ARM_ORDER,
  CELL_TARGETS,
  abPatchedEnv,
  buildAseAbPlan,
  evaluateAbFramesDir,
  formatAseAbPlan,
  LAYER2_CONSERVATION_TRAPS,
  LAYER3_ORACLE_GATES,
  REPO_ROOT,
  appendLedgerRecords,
  buildAseClientTierPlan,
  buildAseRegimeCoveringSet,
  buildAseServerTierPlan,
  buildMatrixReport,
  collectSeedRecords,
  computeRecordDiff,
  evaluateCellGaps,
  formatMatrixReport,
  formatRegimeCoveringSet,
  loadAseWorldAtlas,
  loadLedger,
  parseGrindArgs,
  validateGrindRecord,
  validateSaveDirName,
  validateWorldAtlas,
  type AseWorldAtlas,
  type GrindRecord,
} from "./grind";

const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "ase-grind-test-"));

afterAll(() => {
  rmSync(tmpRoot, { recursive: true, force: true });
});

function makeClientRec(overrides: Partial<GrindRecord> = {}): GrindRecord {
  return {
    ts: "2026-12-08T21:00:00.000Z",
    commit: "9df5a1e",
    side: "client",
    tier: "load",
    tag: "d3d11-vis-oracle",
    source: "bench/vis-oracle/tames-behind.json",
    gpu: { ms: 7.5, vramMb: 3400, vramBudgetMb: 7100, spillMb: 0 },
    ram: { wsMb: 3200, privMb: 3000, peakWsMb: 3500 },
    cpu: { pct: 18.0, cores: 2.2, gtMs: 8.82, rtMs: 3.46, rhiMs: 2.1 },
    fps: { mean: 107.4, p50Ms: 9.0, p95Ms: 11.2, low1Pct: 76.7, maxMs: 16.0, hitches25: 0, stalls: null },
    latency: {
      frameP50Ms: 9.0,
      streamP50Us: 368,
      streamP95Us: 8610,
      streamMbS: 12.4,
      wanRttMs: 22.0,
      saveWorldMs: null,
      rconMs: null,
    },
    ...overrides,
  };
}

function makeServerRec(overrides: Partial<GrindRecord> = {}): GrindRecord {
  return {
    ts: "2026-12-08T19:00:00.000Z",
    commit: "018806c",
    side: "server",
    tier: "idle",
    tag: "wave9-theisland-idle",
    source: "bench/theisland/idle-wave9.json",
    gpu: { ms: null, vramMb: null, vramBudgetMb: null, spillMb: null },
    ram: { wsMb: 1410.4, privMb: 1342.4, peakWsMb: 1410.4 },
    cpu: { pct: 2.9, cores: 0.029, gtMs: 0.6, rtMs: null, rhiMs: null },
    fps: { mean: 30.0, p50Ms: 33.33, p95Ms: 33.5, low1Pct: null, maxMs: 35.0, hitches25: null, stalls: 0 },
    latency: {
      frameP50Ms: 33.33,
      streamP50Us: null,
      streamP95Us: null,
      streamMbS: null,
      wanRttMs: null,
      saveWorldMs: 15.0,
      rconMs: 1.5,
    },
    ...overrides,
  };
}

describe("ASE GrindRecord schema validation & ledger I/O", () => {
  test("validates well-formed client and server records matching ASA schema", () => {
    expect(validateGrindRecord(makeClientRec()).ok).toBe(true);
    expect(validateGrindRecord(makeServerRec()).ok).toBe(true);
  });

  test("rejects malformed records (bad side, tier, NaN, missing section)", () => {
    expect(validateGrindRecord(null).ok).toBe(false);
    expect(validateGrindRecord({ ...makeClientRec(), side: "gpu" }).ok).toBe(false);
    expect(validateGrindRecord({ ...makeClientRec(), tier: "ultra" }).ok).toBe(false);
    const nanRec = makeServerRec();
    nanRec.ram.wsMb = Number.NaN;
    expect(validateGrindRecord(nanRec).ok).toBe(false);
    const missingRam = { ...makeServerRec() } as Record<string, unknown>;
    delete missingRam.ram;
    expect(validateGrindRecord(missingRam).ok).toBe(false);
  });

  test("appendLedgerRecords deduplicates idempotently across path slash variants", () => {
    const ledger = path.join(tmpRoot, "dedup.jsonl");
    const r1 = makeServerRec({ source: "bench\\theisland\\idle.json" });
    const r2 = makeServerRec({ source: "bench/theisland/idle.json" });
    const first = appendLedgerRecords(ledger, [r1], { dedup: true });
    expect(first).toEqual({ added: 1, skipped: 0, total: 1 });
    const second = appendLedgerRecords(ledger, [r2], { dedup: true });
    expect(second).toEqual({ added: 0, skipped: 1, total: 1 });
    expect(loadLedger(ledger).length).toBe(1);
  });

  test("loadLedger skips corrupt JSON lines gracefully", () => {
    const ledger = path.join(tmpRoot, "corrupt.jsonl");
    writeFileSync(
      ledger,
      `${JSON.stringify(makeServerRec())}\n{broken json\n{"side":"invalid"}\n`,
      "utf8",
    );
    const loaded = loadLedger(ledger);
    expect(loaded.length).toBe(1);
    expect(loaded[0].tag).toBe("wave9-theisland-idle");
  });
});

describe("diff math, gap evaluation & pending cells", () => {
  test("computes signed client & server metric deltas and improvement flags", () => {
    const cBefore = makeClientRec({ fps: { ...makeClientRec().fps, mean: 84.9 }, cpu: { ...makeClientRec().cpu, gtMs: 11.14 } });
    const cAfter = makeClientRec({ fps: { ...makeClientRec().fps, mean: 107.4 }, cpu: { ...makeClientRec().cpu, gtMs: 8.82 } });
    const cDiff = computeRecordDiff(cBefore, cAfter);
    const fpsD = cDiff.find((d) => d.key === "fps")!;
    const gtD = cDiff.find((d) => d.key === "gtMs")!;
    expect(fpsD.diff).toBe(22.5);
    expect(fpsD.improved).toBe(true);
    expect(gtD.diff).toBe(-2.32);
    expect(gtD.improved).toBe(true);

    const sBefore = makeServerRec({ ram: { wsMb: 5871, privMb: 5871, peakWsMb: 5871 }, cpu: { pct: 72, cores: 0.72, gtMs: null, rtMs: null, rhiMs: null } });
    const sAfter = makeServerRec();
    const sDiff = computeRecordDiff(sBefore, sAfter);
    expect(sDiff.find((d) => d.key === "wsMb")!.improved).toBe(true);
    expect(sDiff.find((d) => d.key === "cpuPct")!.improved).toBe(true);
  });

  test("ranks worst measured cell by gap score and keeps unmeasured cells honestly pending", () => {
    const heavyGap = makeClientRec({
      tier: "heavy",
      tag: "tames-facing",
      fps: { mean: 28.7, p50Ms: 28.01, p95Ms: null, low1Pct: null, maxMs: null, hitches25: null, stalls: null },
    });
    const idleServerPass = makeServerRec();
    const report = buildMatrixReport([heavyGap, idleServerPass], path.join(tmpRoot, "m.jsonl"));

    expect(ALL_CELLS.length).toBe(6);
    expect(report.measuredCells).toBe(2);
    expect(report.pendingCells).toEqual(["client:idle", "client:load", "server:load", "server:heavy"]);
    expect(report.priorityCell).toBe("client:heavy");
    expect(report.cells.find((c) => c.key === "server:idle")!.status).toBe("pass");
    expect(report.cells.find((c) => c.key === "client:idle")!.status).toBe("pending");

    const text = formatMatrixReport(report, { diff: true });
    expect(text).toContain("ASE 6-Cell Performance Matrix (2/6 measured");
    expect(text).toContain("PENDING");
    expect(text).toContain("client:heavy");
  });

  test("evaluateCellGaps catches RAM, CPU, FPS, and stall regressions", () => {
    const bad = makeServerRec({
      ram: { wsMb: 4096, privMb: 4000, peakWsMb: 4096 },
      cpu: { pct: 25, cores: 0.25, gtMs: null, rtMs: null, rhiMs: null },
      fps: { mean: 22.0, p50Ms: 45.4, p95Ms: 60.0, low1Pct: null, maxMs: 80.0, hitches25: null, stalls: 2 },
    });
    const gaps = evaluateCellGaps(bad, CELL_TARGETS["server:idle"]);
    const names = gaps.map((g) => g.metric);
    expect(names).toContain("ram_mb");
    expect(names).toContain("cpu_pct");
    expect(names).toContain("fps");
    expect(names).toContain("stalls");
  });
});

describe("real ASE seed collector & tier command builders", () => {
  test("collectSeedRecords ingests real measured ASE docs with client:idle honestly pending", () => {
    const records = collectSeedRecords();
    expect(records.length).toBeGreaterThanOrEqual(10);
    for (const r of records) {
      expect(validateGrindRecord(r).ok).toBe(true);
    }
    const report = buildMatrixReport(records);
    expect(report.measuredCells).toBe(5);
    expect(report.pendingCells).toEqual(["client:idle"]);
    expect(report.priorityCell).toBe("client:heavy");
  });

  test("validates isolated save folders and rejects live map save directories", () => {
    expect(validateSaveDirName("ArkBench").ok).toBe(true);
    expect(validateSaveDirName("TheIsland").ok).toBe(false);
    expect(validateSaveDirName("Gen2").ok).toBe(false);
    expect(validateSaveDirName("../escape").ok).toBe(false);
  });

  test("builds deterministic ASE server & client dry-run plans", () => {
    const sIdle = buildAseServerTierPlan({ tier: "idle" });
    const sHeavy = buildAseServerTierPlan({ tier: "heavy" });
    expect(sIdle.map).toBe("TheIsland");
    expect(sIdle.fakePlayers).toBe(0);
    expect(sHeavy.map).toBe("Gen2");
    expect(sHeavy.fakePlayers).toBe(30);

    const cLoad = buildAseClientTierPlan({ tier: "load", renderer: "d3d11", arkstreamUrl: "127.0.0.1:7779" });
    expect(cLoad.command).toContain("--arkstream");
    expect(cLoad.command).toContain("127.0.0.1:7779");
  });

  test("parseGrindArgs parses subcommands and rejects invalid flags", () => {
    const r = parseGrindArgs(["report", "--diff", "--json"]);
    expect(r.command).toBe("report");
    expect(r.diff).toBe(true);
    expect(r.json).toBe(true);

    const c = parseGrindArgs(["client", "--tier", "heavy", "--renderer", "vulkan", "--dry-run"]);
    expect(c.command).toBe("client");
    expect(c.tier).toBe("heavy");
    expect(c.renderer).toBe("vulkan");
    expect(c.dryRun).toBe(true);

    expect(() => parseGrindArgs(["bogus"])).toThrow();
    expect(() => parseGrindArgs(["client", "--tier", "nope"])).toThrow();
  });
});

describe("CLI end-to-end offline & dry-run verification", () => {
  test("bun tools/grind.ts report --diff --json returns valid 6-cell matrix", () => {
    const tmpLedger = path.join(tmpRoot, "cli-ledger.jsonl");
    appendLedgerRecords(tmpLedger, collectSeedRecords(), { dedup: true });
    const res = Bun.spawnSync(["bun", "tools/grind.ts", "report", "--diff", "--json", "--ledger", tmpLedger], {
      cwd: REPO_ROOT,
    });
    expect(res.exitCode).toBe(0);
    const parsed = JSON.parse(res.stdout.toString());
    expect(parsed.measuredCells).toBe(5);
    expect(parsed.pendingCells).toEqual(["client:idle"]);
    expect(parsed.cells.length).toBe(6);
  });

  test("bun tools/grind.ts server & client --tier all --dry-run succeed without launching ARK", () => {
    const s = Bun.spawnSync(["bun", "tools/grind.ts", "server", "--tier", "all", "--dry-run"], {
      cwd: REPO_ROOT,
    });
    expect(s.exitCode).toBe(0);
    expect(JSON.parse(s.stdout.toString()).tiers.length).toBe(3);

    const c = Bun.spawnSync(["bun", "tools/grind.ts", "client", "--tier", "all", "--dry-run"], {
      cwd: REPO_ROOT,
    });
    expect(c.exitCode).toBe(0);
    expect(JSON.parse(c.stdout.toString()).tiers.length).toBe(3);
  });

  test("validates ASE world atlas schema, fallback mode, and builds data-driven extreme-regime covering set", () => {
    expect(validateWorldAtlas(null).ok).toBe(false);
    expect(validateWorldAtlas({ schema: 99, game: "ASE", summary: {}, maps: [] }).ok).toBe(false);
    expect(validateWorldAtlas({ schema: 1, game: "ASA", summary: {}, maps: [] }).ok).toBe(false);

    const syntheticAtlas: AseWorldAtlas = {
      schema: 1,
      game: "ASE",
      ark_root: "C:/Steam/ARK",
      elapsed_ms: 8.5,
      summary: {
        maps_total: 4,
        maps_installed: 3,
        maps_uninstalled_declared: 1,
        maps_dir_umaps: 420,
        dlc_mods_umaps: 0,
        utility_umaps: 2,
        workshop_mod_umaps: 0,
        total_official_umaps: 418,
        world_settings_overrides: 4,
        regimes_covered: 5,
      },
      world_settings_overrides: [],
      maps: [
        {
          map_name: "CustomSpaceRing",
          installed: true,
          source_dir: "Maps/CustomSpaceRing",
          root_umap: "ShooterGame/Content/Maps/CustomSpaceRing/CustomSpaceRing.umap",
          world_settings_override: null,
          submap_count: 120,
          detected_grids: ["XYGrid", "Near", "Far", "Space"],
          grid_counts: { xy_grid_cells: 40, near: 40, far: 40, space: 12, foliage: 5, sky_lighting: 4 },
          regimes: ["zero_g_space", "clouds_sky", "dense_foliage_base"],
          regime_evidence: {
            zero_g_space: ["Backdrop_Ship", "Space_Ring_A1"],
            clouds_sky: ["A1_Far"],
            dense_foliage_base: ["A1_Near_Foliage"],
          },
        },
        {
          map_name: "CustomRadCavern",
          installed: true,
          source_dir: "Maps/CustomRadCavern",
          root_umap: null,
          world_settings_override: null,
          submap_count: 80,
          detected_grids: ["XYGrid", "Underworld", "Cave"],
          grid_counts: { xy_grid_cells: 25, underworld: 18, cave: 10, foliage: 20 },
          regimes: ["underground_rad_cave", "dense_foliage_base"],
          regime_evidence: {
            underground_rad_cave: ["Rad_Trench_Near", "BioLum_Cave"],
            dense_foliage_base: ["Foliage_Canopy_Far"],
          },
        },
        {
          map_name: "CustomAbyssTrench",
          installed: true,
          source_dir: "Maps/CustomAbyssTrench",
          root_umap: null,
          world_settings_override: null,
          submap_count: 90,
          detected_grids: ["XYGrid", "Ocean", "Underworld"],
          grid_counts: { xy_grid_cells: 20, ocean: 25, underworld: 6 },
          regimes: ["deep_ocean", "underground_rad_cave"],
          regime_evidence: {
            deep_ocean: ["Depths_A1", "Ocean_Abyss_Near"],
          },
        },
        {
          map_name: "UninstalledMap",
          installed: false,
          source_dir: "",
          root_umap: null,
          world_settings_override: null,
          submap_count: 0,
          detected_grids: [],
          grid_counts: {},
          regimes: ["zero_g_space"],
        },
      ],
    };

    expect(validateWorldAtlas(syntheticAtlas).ok).toBe(true);
    const atlasFile = path.join(tmpRoot, "synthetic-ase-world-atlas.json");
    writeFileSync(atlasFile, JSON.stringify(syntheticAtlas), "utf8");

    const loaded = loadAseWorldAtlas(atlasFile);
    expect(loaded.source).toBe("atlas");
    expect(loaded.warning).toBeNull();

    const plan = buildAseRegimeCoveringSet(loaded.atlas, {
      atlasSource: loaded.source,
      atlasPath: loaded.atlasPath,
    });
    expect(plan.regimesCount).toBe(5);
    expect(plan.probes.find((p) => p.regime === "zero_g_space")?.recommendedMap).toBe("CustomSpaceRing");
    expect(plan.probes.find((p) => p.regime === "underground_rad_cave")?.recommendedMap).toBe("CustomRadCavern");
    expect(plan.probes.find((p) => p.regime === "deep_ocean")?.recommendedMap).toBe("CustomAbyssTrench");
    expect(plan.probes.find((p) => p.regime === "dense_foliage_base")?.recommendedMap).toBe("CustomRadCavern");
    for (const p of plan.probes) {
      expect(p.installedMaps).not.toContain("UninstalledMap");
      expect(p.layer2Traps).toEqual(LAYER2_CONSERVATION_TRAPS);
      expect(p.layer3OracleGates).toEqual(LAYER3_ORACLE_GATES);
    }

    const text = formatRegimeCoveringSet(plan);
    expect(text).toContain("ASE Extreme-Regime Covering Set");
    expect(text).toContain("CustomSpaceRing");
    expect(text).toContain("ASSET_FALLBACK_BOUND");

    // Missing atlas file degrades cleanly to fallback schema.
    const fallback = loadAseWorldAtlas(path.join(tmpRoot, "missing-atlas.json"));
    expect(fallback.source).toBe("fallback_schema");
    expect(fallback.warning).toContain("pdbscan.exe atlas");
    const fbPlan = buildAseRegimeCoveringSet(fallback.atlas, {
      atlasSource: fallback.source,
      atlasPath: fallback.atlasPath,
      warning: fallback.warning,
    });
    expect(fbPlan.regimesCount).toBe(5);

    // CLI argument parsing & end-to-end execution.
    const parsed = parseGrindArgs(["regimes", "--atlas", atlasFile, "--dry-run", "--json"]);
    expect(parsed.command).toBe("regimes");
    expect(parsed.dryRun).toBe(true);
    expect(parsed.json).toBe(true);

    const cliRes = Bun.spawnSync(
      ["bun", "tools/grind.ts", "regimes", "--atlas", atlasFile, "--dry-run", "--json"],
      { cwd: REPO_ROOT },
    );
    expect(cliRes.exitCode).toBe(0);
    const cliJson = JSON.parse(cliRes.stdout.toString());
    expect(cliJson.event).toBe("ase_grind_regimes_dry_run");
    expect(cliJson.regimesCount).toBe(5);
  });
});

describe("Layer 3+4 stock-vs-patched A/B (`grind.ts --ab`)", () => {
  // Same shape as the real Steam atlas: three maps cover all 8 extreme regimes.
  const abAtlas: AseWorldAtlas = {
    schema: 1,
    game: "ASE",
    ark_root: "C:/ARK",
    elapsed_ms: 12,
    summary: {
      maps_total: 4,
      maps_installed: 3,
      maps_uninstalled_declared: 1,
      maps_dir_umaps: 900,
      dlc_mods_umaps: 204,
      utility_umaps: 0,
      workshop_mod_umaps: 0,
      total_official_umaps: 1104,
      world_settings_overrides: 13,
      regimes_covered: 8,
    },
    world_settings_overrides: [],
    maps: [
      {
        map_name: "Gen2",
        installed: true,
        source_dir: "Mods/Gen2",
        root_umap: null,
        world_settings_override: null,
        submap_count: 300,
        detected_grids: ["Space", "Boss", "XYGrid"],
        grid_counts: { space: 20, boss: 10, foliage: 30, sky_lighting: 9 },
        regimes: ["zero_g_space", "clouds_sky", "dense_foliage_base", "urban_megastructure", "boss_arena_instance"],
        regime_evidence: { zero_g_space: ["Space_Asteroids_0_Geo"], dense_foliage_base: ["A10_Near_Eden_2"] },
      },
      {
        map_name: "Aquatica",
        installed: true,
        source_dir: "Mods/Aquatica",
        root_umap: null,
        world_settings_override: null,
        submap_count: 120,
        detected_grids: ["Underworld", "Cave", "Ocean"],
        grid_counts: { underworld: 40, cave: 20, ocean: 5 },
        regimes: ["underground_rad_cave", "deep_ocean"],
        regime_evidence: { underground_rad_cave: ["AQ_Abyss_Foliage_Far"] },
      },
      {
        map_name: "Ragnarok",
        installed: true,
        source_dir: "Mods/Ragnarok",
        root_umap: null,
        world_settings_override: null,
        submap_count: 200,
        detected_grids: ["Ocean", "XYGrid"],
        grid_counts: { ocean: 60, foliage: 10 },
        regimes: ["deep_ocean", "extreme_heat_volcanic"],
        regime_evidence: { deep_ocean: ["Ragnarok_A1_Underwater"], extreme_heat_volcanic: ["Ragnarok_A3_Volcano_Far"] },
      },
      {
        map_name: "Valguero",
        installed: false,
        source_dir: "",
        root_umap: null,
        world_settings_override: null,
        submap_count: 0,
        detected_grids: [],
        grid_counts: {},
        regimes: ["zero_g_space"],
      },
    ],
  };
  const abAtlasFile = path.join(tmpRoot, "ab-ase-world-atlas.json");
  writeFileSync(abAtlasFile, JSON.stringify(abAtlas), "utf8");

  test("parses --ab flags in flag-first and subcommand forms", () => {
    const p = parseGrindArgs(["--ab", "--regimes", "--bisect", "--dry-run", "--json"]);
    expect(p.command).toBe("ab");
    expect([p.regimes, p.bisect, p.dryRun, p.json]).toEqual([true, true, true, true]);
    const q = parseGrindArgs(["ab", "--map", "Ragnarok", "--frames", "caps"]);
    expect(q.command).toBe("ab");
    expect(q.map).toBe("Ragnarok");
    expect(q.framesDir).toBe(path.resolve("caps"));
    expect(q.regimes).toBe(false);
    expect(() => parseGrindArgs(["--ab", "--frames"])).toThrow("missing value");
  });

  test("--regimes plans the minimal 3-map covering set with stock/patched arms from the real OPT_REGISTRY", async () => {
    const plan = await buildAseAbPlan({ regimes: true, bisect: true, atlasPath: abAtlasFile });
    expect(plan.coveringMaps.sort()).toEqual(["Aquatica", "Gen2", "Ragnarok"]);
    expect(plan.regimesCovered).toBe(8);
    expect(plan.probes.flatMap((p) => p.regimes).sort()).toHaveLength(8);
    const registry = loadOptRegistryFromSource();
    expect(plan.optRegistry.count).toBe(registry.length);
    expect(plan.stockEnv).toEqual({ ARK_ALL_OPTS: "0" });
    // The patched arm leaves every opt-in (Tier2OptIn) opt off, whatever the registry holds today.
    const optIn = registry.filter((e) => e.tier === "Tier2OptIn").map((e) => e.id).sort();
    expect(optIn).toEqual(expect.arrayContaining(["buildfix", "chat", "dino_collision", "graphics", "hitreg", "wheel"]));
    expect(plan.patchedEnv.ARK_OPT_DISABLE?.split(",").sort()).toEqual(optIn);
    for (const probe of plan.probes) {
      expect(probe.arms.map((a) => a.name)).toEqual([...AB_ARM_ORDER]);
      expect(probe.arms[0].overrideFile).toContain("ARK_ALL_OPTS=0\n");
      expect(probe.arms[1].overrideFile).toContain("ARK_OPT_DISABLE=");
      expect(probe.arms[1].captures).toEqual(["patchedB.bmp", "patchedB10.bmp"]);
    }
    // Bisection only flips HotToggle Tier0/Tier1 opts, in <= ceil(log2 N) hot-swaps, and self-checks every culprit.
    expect(plan.bisect.candidates).not.toContain("hooks.root");
    expect(plan.bisect.candidates).not.toContain("loadfix");
    expect(plan.bisect.candidates).not.toContain("hitreg");
    expect(plan.bisect.maxSteps).toBe(Math.ceil(Math.log2(plan.bisect.candidates.length)));
    expect(plan.bisect.selfCheck).toEqual({
      candidates: plan.bisect.candidates.length,
      isolated: plan.bisect.candidates.length,
      maxStepsUsed: plan.bisect.maxSteps,
      misses: [],
    });
    const text = formatAseAbPlan(plan);
    expect(text).toContain("3 maps, 8 regimes");
    expect(text).toContain(`self-check: ${plan.bisect.candidates.length}/${plan.bisect.candidates.length} culprits isolated`);
  });

  test("without --regimes probes one map; Tier2OptIn opts are excluded from the patched arm", async () => {
    const plan = await buildAseAbPlan({ regimes: false, bisect: false, map: "Ragnarok" });
    expect(plan.coveringMaps).toEqual(["Ragnarok"]);
    expect(plan.atlasSource).toBe("not_used");
    expect(plan.bisect.selfCheck).toBeNull();
    expect(abPatchedEnv([])).toEqual({ ARK_ALL_OPTS: "1" });
  });

  test("CLI: `--ab --regimes --bisect --dry-run --json` emits the plan; live runs refuse with exit 2", () => {
    const res = Bun.spawnSync(
      ["bun", "tools/grind.ts", "--ab", "--regimes", "--bisect", "--dry-run", "--json", "--atlas", abAtlasFile],
      { cwd: REPO_ROOT },
    );
    expect(res.exitCode).toBe(0);
    const json = JSON.parse(res.stdout.toString());
    expect(json.event).toBe("ase_grind_ab_dry_run");
    expect(json.coveringMaps.sort()).toEqual(["Aquatica", "Gen2", "Ragnarok"]);
    expect(json.bisect.selfCheck.misses).toEqual([]);

    const live = Bun.spawnSync(["bun", "tools/grind.ts", "--ab", "--atlas", abAtlasFile], { cwd: REPO_ROOT });
    expect(live.exitCode).toBe(2);
    expect(live.stderr.toString()).toContain("bench/run.ts");
  });

  test("--frames judges a captured A/B/A2 set: healthy passes, frozen water fails, missing evidence fails", () => {
    const [w, h] = [64, 48];
    const frame = (phase: number, still = false) => {
      const px = new Uint8Array(w * h * 4);
      for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
          const i = (y * w + x) * 4;
          const water = x < 32 && !still ? Math.round(100 * Math.sin((x + y) * 0.6 + phase)) : 0;
          px[i] = 30 + (x % 40);
          px[i + 1] = 90 + water;
          px[i + 2] = 140 + (y % 30);
          px[i + 3] = 255;
        }
      }
      return px;
    };
    const bmp = (rgba: Uint8Array) => {
      const stride = Math.ceil((w * 3) / 4) * 4;
      const out = new Uint8Array(54 + stride * h);
      const v = new DataView(out.buffer);
      out[0] = 0x42;
      out[1] = 0x4d;
      v.setUint32(10, 54, true);
      v.setUint32(14, 40, true);
      v.setInt32(18, w, true);
      v.setInt32(22, h, true);
      v.setUint16(28, 24, true);
      for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
          const s = (y * w + x) * 4;
          const d = 54 + (h - 1 - y) * stride + x * 3;
          out[d] = rgba[s + 2];
          out[d + 1] = rgba[s + 1];
          out[d + 2] = rgba[s];
        }
      }
      return out;
    };
    const writeSet = (dir: string, patchedFrozen: boolean, diag: string | null) => {
      const set: Record<string, Uint8Array> = {
        stockBaseline: frame(0),
        stockA: frame(0),
        stockA10: frame(1.2),
        patchedB: frame(0),
        patchedB10: patchedFrozen ? frame(0) : frame(1.2),
        stockA2: frame(0),
      };
      for (const [name, px] of Object.entries(set)) writeFileSync(path.join(dir, `${name}.bmp`), bmp(px));
      if (diag !== null) writeFileSync(path.join(dir, "ark-render-diag.jsonl"), diag);
    };

    const healthy = mkdtempSync(path.join(tmpRoot, "ab-healthy-"));
    writeSet(healthy, false, '{"t_ms":1,"tid":1,"kind":"hitch","msg":"ok"}\n');
    const ok = evaluateAbFramesDir(healthy);
    expect(ok.missing).toEqual([]);
    expect(ok.result.verdict.failures).toEqual([]);
    expect(ok.result.verdict.pass).toBe(true);

    const frozen = mkdtempSync(path.join(tmpRoot, "ab-frozen-"));
    writeSet(frozen, true, "");
    const bad = evaluateAbFramesDir(frozen);
    expect(bad.result.verdict.pass).toBe(false);
    expect(bad.result.verdict.failures.some((f) => f.startsWith("motion-parity"))).toBe(true);
    const cli = Bun.spawnSync(["bun", "tools/grind.ts", "--ab", "--frames", frozen, "--json"], { cwd: REPO_ROOT });
    expect(cli.exitCode).toBe(1);

    const noDiag = mkdtempSync(path.join(tmpRoot, "ab-nodiag-"));
    writeSet(noDiag, false, null);
    const miss = evaluateAbFramesDir(noDiag);
    expect(miss.missing).toEqual(["ark-render-diag.jsonl"]);
    expect(miss.result.verdict.pass).toBe(false);
  });
});

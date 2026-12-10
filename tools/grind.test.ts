// grind.test.ts — Offline unit tests for ASE 6-cell performance matrix runner, unified GrindRecord schema, diff math, gap scoring, and CLI.

import { afterAll, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  ALL_CELLS,
  CELL_TARGETS,
  REPO_ROOT,
  appendLedgerRecords,
  buildAseClientTierPlan,
  buildAseServerTierPlan,
  buildMatrixReport,
  collectSeedRecords,
  computeRecordDiff,
  evaluateCellGaps,
  formatMatrixReport,
  loadLedger,
  parseGrindArgs,
  validateGrindRecord,
  validateSaveDirName,
  type GrindRecord,
} from "./grind";

const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "ase-grind-test-"));

afterAll(() => {
  rmSync(tmpRoot, { recursive: true, force: true });
});

function makeClientRec(overrides: Partial<GrindRecord> = {}): GrindRecord {
  return {
    ts: "2026-12-08T21:00:00.000Z",
    commit: "7be1083",
    side: "client",
    tier: "load",
    tag: "d3d11-vis-oracle",
    source: "docs/VISIBILITY_ARCHITECTURE.md",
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
    commit: "91f35e8",
    side: "server",
    tier: "idle",
    tag: "wave9-theisland-idle",
    source: "docs/PERF.md#theisland-idle-wave9",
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
    const r1 = makeServerRec({ source: "docs\\PERF.md#theisland" });
    const r2 = makeServerRec({ source: "docs/PERF.md#theisland" });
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
    const records = collectSeedRecords({ repoRoot: REPO_ROOT });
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
    appendLedgerRecords(tmpLedger, collectSeedRecords({ repoRoot: REPO_ROOT }), { dedup: true });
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
});

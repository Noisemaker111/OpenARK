// parity-gate.test.ts — Stage 2 · Agent 2.2 offline proof (ZERO GPU / ZERO cargo):
//   - Regional table parsing + worst-region ranking on the exact Track 9
//     `island-rYESx4` fixture (markdown, JSON array/keyed, key=value forms).
//   - Hard NORTH_STAR.md budget gate (3.2ms/3.6GB ok; 16.5ms & 6.2GB FAIL).
//   - ark-render-lint E001–E010 parsing (clean PASS vs failing codes).
//   - Atomic --out JSON scorecard write + --dry-run CLI mode (no native spawn).

import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import path from "node:path";
import {
  buildLintCheckArgs,
  buildReplayPairArgs,
  buildScorecard,
  discoverParityAuditPath,
  evaluateGpuBudget,
  formatScorecard,
  PARITY_AUDIT_FILENAME,
  parseCliArgs,
  parseLintReport,
  parseRegionalParity,
  rankWorstRegions,
  resolveParityAuditPath,
  runParityGate,
  TRACK9_REGIONS_TEXT,
  writeScorecardAtomic,
} from "./parity-gate";

const GATE_TS = path.join(import.meta.dir, "parity-gate.ts");
const tmpDirs: string[] = [];

function tmpDir(): string {
  const d = mkdtempSync(path.join(os.tmpdir(), "parity-gate-test-"));
  tmpDirs.push(d);
  return d;
}

afterEach(() => {
  for (const d of tmpDirs.splice(0)) {
    try { rmSync(d, { recursive: true, force: true }); } catch { /* best effort */ }
  }
});

const fixtureRegions = () => parseRegionalParity(TRACK9_REGIONS_TEXT);

const cleanLint = () =>
  parseLintReport(
    JSON.stringify({
      capture_id: "clean",
      error_count: 0,
      warning_count: 1,
      diagnostics: [{ code: "W003", severity: "warning", title: "mild mip cap" }],
      pillar_summary: [{ pillar: "VisualPixelDiff", errors: 0, warnings: 0, status: "PASS" }],
    }),
    "clean-lint.json",
  );

describe("regional parity parsing (Track 9 island-rYESx4 fixture)", () => {
  test("parses the exact markdown table: 8 regions with exact Track 9 values", () => {
    const regions = fixtureRegions();
    expect(regions).toHaveLength(8);
    expect(regions.map((r) => r.region)).toEqual([
      "all", "sky_clouds", "obelisk", "hands_1p", "rocks_L", "beach_shadow", "water", "trees_R",
    ]);
    const trees = regions.find((r) => r.region === "trees_R");
    expect(trees).toMatchObject({
      score: 0.429,
      ssim: 0.258,
      delta_e: 22.8,
      hf_ratio: 1.77,
      edge_corr: 0.323,
      contrast: 1.05,
      d_luma: 2.7,
      diagnosis: "COLOR_OR_LIGHTING_MISMATCH",
    });
    const water = regions.find((r) => r.region === "water");
    expect(water?.score).toBe(0.44);
    expect(water?.diagnosis).toBe("MISALIGNED_OR_MISSING_GEO");
    const all = regions.find((r) => r.region === "all");
    expect(all?.score).toBe(0.541);
    expect(all?.ssim).toBe(0.411);
  });

  test("parses JSON array and keyed-map forms to the same regions", () => {
    const arr = parseRegionalParity(
      JSON.stringify([
        { region: "trees_R", score: 42.9, ssim: 0.258, deltaE: 22.8, HFx: "1.77x", edge_corr: 0.323, contrast: 1.05, dLuma: 2.7, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" },
        { name: "water", pct: 0.44, SSIM: 0.224, delta_e: 16.2, hf: 1.61, edge: 0.133, contrast_x: 1.06, d_luma: -1.6, diag: "MISALIGNED_OR_MISSING_GEO" },
      ]),
    );
    expect(arr).toHaveLength(2);
    expect(arr[0]).toMatchObject({ region: "trees_R", score: 0.429, delta_e: 22.8, hf_ratio: 1.77, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });
    expect(arr[1]).toMatchObject({ region: "water", score: 0.44, ssim: 0.224 });

    const keyed = parseRegionalParity(
      JSON.stringify({ regions: { trees_R: { score: "42.9%", ssim: 0.258 }, water: { score: 0.44 } } }),
    );
    expect(keyed.map((r) => r.region)).toEqual(["trees_R", "water"]);
    expect(keyed[0].score).toBe(0.429);
  });

  test("parses the exact ark_vk_replay JSON shape (score_100, contrast_ratio, luma_delta) instead of null scores", () => {
    // Exact field names emitted by `ark_vk_replay` (crates/ark-vk-renderer parity.rs).
    const regions = parseRegionalParity(
      JSON.stringify({
        regions: [
          { name: "all", score_100: 54.1, ssim: 0.411, delta_e: 18.4, hf_ratio: 1.53, edge_corr: 0.392, contrast_ratio: 1.02, luma_delta: 0.2, diagnosis: "STRUCTURAL_DRIFT" },
          { name: "trees_R", score_100: 42.9, ssim: 0.258, delta_e: 22.8, hf_ratio: 1.77, edge_corr: 0.323, contrast_ratio: 1.05, luma_delta: 2.7, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" },
        ],
      }),
    );
    expect(regions).toHaveLength(2);
    expect(regions[0]).toMatchObject({ region: "all", score: 0.541, contrast: 1.02, d_luma: 0.2 });
    expect(regions[1]).toMatchObject({ region: "trees_R", score: 0.429, ssim: 0.258, delta_e: 22.8, hf_ratio: 1.77, edge_corr: 0.323, contrast: 1.05, d_luma: 2.7, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });

    // Keyed map with score_100, plus score / score_pct aliases, all normalize to [0, 1].
    const keyed = parseRegionalParity(
      JSON.stringify({ regions: { water: { score_100: 44.0 }, sky_clouds: { score_pct: 73.1 }, obelisk: { score: 0.608 } } }),
    );
    expect(keyed.map((r) => [r.region, r.score])).toEqual([
      ["water", 0.44],
      ["sky_clouds", 0.731],
      ["obelisk", 0.608],
    ]);

    // key=value text form carries score_100 through the same parser.
    const kv = parseRegionalParity("trees_R score_100=42.9 ssim=0.258 diagnosis=COLOR_OR_LIGHTING_MISMATCH\n");
    expect(kv[0]).toMatchObject({ region: "trees_R", score: 0.429, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });
  });

  test("buildReplayPairArgs passes the native PNG as --ref (ark_vk_replay rejects a bare --pair)", () => {
    expect(buildReplayPairArgs("native.png", "vulkan.png")).toEqual(["--ref", "native.png", "--pair", "vulkan.png"]);
    expect(buildReplayPairArgs("C:/run/renderer-off.png", "C:/run/renderer-cutover-on.png")).toEqual([
      "--ref", "C:/run/renderer-off.png", "--pair", "C:/run/renderer-cutover-on.png",
    ]);
  });

  test("parses key=value lines and noise-prefixed plaintext stdout", () => {
    const kv = parseRegionalParity(
      "ark_vk_replay warmup done\ntrees_R score=42.9% ssim=0.258 delta_e=22.8 hf_ratio=1.77 edge_corr=0.323 contrast=1.05 d_luma=+2.7 diagnosis=COLOR_OR_LIGHTING_MISMATCH\n",
    );
    expect(kv).toHaveLength(1);
    expect(kv[0]).toMatchObject({ region: "trees_R", score: 0.429, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });
  });

  test("throws on garbage input instead of silently returning an empty table", () => {
    expect(() => parseRegionalParity("no regions here at all")).toThrow(/no regional parity rows/);
    expect(() => parseRegionalParity("")).toThrow(/no regional parity rows/);
  });
});

describe("worst-region ranking", () => {
  test("ranks Track 9 worst-3 exactly: trees_R, water, beach_shadow (all excluded)", () => {
    const worst = rankWorstRegions(fixtureRegions(), 3);
    expect(worst.map((r) => r.region)).toEqual(["trees_R", "water", "beach_shadow"]);
    expect(worst.map((r) => r.rank)).toEqual([1, 2, 3]);
    expect(worst[0]).toMatchObject({ score: 0.429, diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });
    expect(worst[1]).toMatchObject({ score: 0.44, diagnosis: "MISALIGNED_OR_MISSING_GEO" });
    expect(worst.map((r) => r.region)).not.toContain("all");
  });

  test("breaks score ties on higher delta_e, then region name (deterministic)", () => {
    const tie = [
      { region: "obelisk" as const, score: 0.5, ssim: null, delta_e: 10, hf_ratio: null, edge_corr: null, contrast: null, d_luma: null, diagnosis: "" },
      { region: "water" as const, score: 0.5, ssim: null, delta_e: 30, hf_ratio: null, edge_corr: null, contrast: null, d_luma: null, diagnosis: "" },
      { region: "hands_1p" as const, score: 0.5, ssim: null, delta_e: 30, hf_ratio: null, edge_corr: null, contrast: null, d_luma: null, diagnosis: "" },
    ];
    expect(rankWorstRegions(tie, 3).map((r) => r.region)).toEqual(["hands_1p", "water", "obelisk"]);
  });
});

describe("hard NORTH_STAR.md GPU budget gate", () => {
  test("gpu_ms=3.2 / vram_gb=3.6 passes; fps derived as GPU ceiling", () => {
    const v = evaluateGpuBudget({ gpu_ms: 3.2, vram_gb: 3.6 });
    expect(v.ok).toBe(true);
    expect(v.failures).toEqual([]);
    expect(v.trajectory).toBe("on_track");
    expect(v.fps).toBe(312.5);
    expect(v.fps_source).toBe("derived_gpu_ceiling");
    expect(v.limits).toEqual({ gpu_ms: 5.0, vram_gb: 3.7, fps: 200 });
  });

  test("gpu_ms=16.5 FAILS — disqualified from 200+ FPS, off trajectory", () => {
    const v = evaluateGpuBudget({ gpu_ms: 16.5, vram_gb: 2.7 });
    expect(v.ok).toBe(false);
    expect(v.trajectory).toBe("off_track");
    expect(v.failures.join(" ")).toContain("16.5");
    expect(v.failures.join(" ")).toMatch(/DISQUALIFIED from 200\+ FPS/);
  });

  test("vram_gb=6.2 FAILS the 3.7 GiB cap", () => {
    const v = evaluateGpuBudget({ gpu_ms: 3.2, vram_gb: 6.2 });
    expect(v.ok).toBe(false);
    expect(v.failures.join(" ")).toContain("vram_gb=6.2");
    expect(v.failures.join(" ")).toContain("3.7");
  });

  test("boundary gpu_ms=5.0 / vram_gb=3.7 passes; missing metrics fail closed", () => {
    expect(evaluateGpuBudget({ gpu_ms: 5.0, vram_gb: 3.7 }).ok).toBe(true);
    const missing = evaluateGpuBudget({});
    expect(missing.ok).toBe(false);
    expect(missing.trajectory).toBe("unknown");
    expect(missing.failures.join(" ")).toMatch(/gpu_ms missing/);
    expect(missing.failures.join(" ")).toMatch(/vram_gb missing/);
    // Reported fps under the floor + over-budget GPU stays off trajectory.
    const slow = evaluateGpuBudget({ gpu_ms: 16.5, vram_gb: 2.0, fps: 55 });
    expect(slow.ok).toBe(false);
    expect(slow.fps_source).toBe("reported");
  });
});

describe("ark-render-lint E001–E010 parsing", () => {
  test("clean LintResult JSON parses ok with no failing codes", () => {
    const lint = cleanLint();
    expect(lint.ok).toBe(true);
    expect(lint.error_count).toBe(0);
    expect(lint.failing_codes).toEqual([]);
    expect(lint.by_code.E010.status).toBe("PASS");
    expect(lint.pillars[0]).toMatchObject({ pillar: "VisualPixelDiff", status: "PASS" });
  });

  test("failing diagnostics map to failing_codes and ok=false", () => {
    const lint = parseLintReport(
      JSON.stringify({
        error_count: 2,
        warning_count: 0,
        diagnostics: [
          { code: "E001", severity: "error", title: "Nanite" },
          { code: "E010", severity: "error", title: "Visual Pixel Diff" },
        ],
        pillar_summary: [],
      }),
      "dirty.json",
    );
    expect(lint.ok).toBe(false);
    expect(lint.failing_codes).toEqual(["E001", "E010"]);
    expect(lint.by_code.E010.status).toBe("FAIL");
    expect(lint.by_code.E002.status).toBe("PASS");
  });
});

describe("scorecard assembly + atomic --out write", () => {
  test("buildScorecard emits schema_version 1 with budget_ok, parity_summary, worst_regions, lint_status", () => {
    const card = buildScorecard({ regions: fixtureRegions(), budget: { gpu_ms: 3.2, vram_gb: 3.6 }, lint: cleanLint() });
    expect(card.schema_version).toBe(1);
    expect(card.budget_ok).toBe(true);
    expect(card.ok).toBe(true);
    expect(card.failures).toEqual([]);
    expect(card.parity_summary.region_count).toBe(8);
    expect(card.parity_summary.missing_regions).toEqual([]);
    expect(card.parity_summary.all_score).toBe(0.541);
    expect(card.parity_summary.worst_region).toBe("trees_R");
    expect(card.worst_regions).toHaveLength(3);
    expect(card.lint_status?.ok).toBe(true);
    expect(formatScorecard(card)).toContain("#1 trees_R 42.9% COLOR_OR_LIGHTING_MISMATCH");
  });

  test("missing regions / missing lint fail closed (ok=false, budget_ok independent)", () => {
    const partial = fixtureRegions().filter((r) => r.region !== "trees_R");
    const card = buildScorecard({ regions: partial, budget: { gpu_ms: 3.2, vram_gb: 3.6 }, lint: null });
    expect(card.ok).toBe(false);
    expect(card.budget_ok).toBe(true);
    expect(card.parity_summary.missing_regions).toEqual(["trees_R"]);
    expect(card.failures.join(" ")).toMatch(/missing regional parity rows: trees_R/);
    expect(card.failures.join(" ")).toMatch(/lint status missing/);
  });

  test("writeScorecardAtomic creates nested dirs, overwrites, leaves no tmp residue", () => {
    const dir = tmpDir();
    const out = path.join(dir, "nested", "deep", "scorecard.json");
    const card = buildScorecard({ regions: fixtureRegions(), budget: { gpu_ms: 3.2, vram_gb: 3.6 }, lint: cleanLint() });
    writeScorecardAtomic(out, card);
    const parsed = JSON.parse(readFileSync(out, "utf8")) as { schema_version: number; worst_regions: Array<{ region: string }> };
    expect(parsed.schema_version).toBe(1);
    expect(parsed.worst_regions[0].region).toBe("trees_R");

    writeScorecardAtomic(out, { ...card, ok: false });
    const again = JSON.parse(readFileSync(out, "utf8")) as { ok: boolean };
    expect(again.ok).toBe(false);
    const leftovers = readdirSync(path.dirname(out)).filter((f) => f.includes(".tmp"));
    expect(leftovers).toEqual([]);
  });
});

describe("--dry-run CLI mode (zero native spawn)", () => {
  test("parseCliArgs handles --pair/--dry-run/--out/--gpu-ms and rejects unknowns", () => {
    const opts = parseCliArgs(["--pair", "native.png", "vulkan.png", "--dry-run", "--out", "card.json", "--gpu-ms", "3.2"]);
    expect(opts).toMatchObject({ nativePng: "native.png", vulkanPng: "vulkan.png", dryRun: true, outPath: "card.json", gpuMs: 3.2 });
    expect(() => parseCliArgs(["--bogus"])).toThrow(/unknown flag/);
    expect(() => parseCliArgs(["--gpu-ms", "fast"])).toThrow(/requires a number/);
    expect(() => parseCliArgs(["--pair", "only-one.png"])).toThrow();
  });

  test("runParityGate dry-run uses the Track 9 fixture, writes --out, honors --gpu-ms 16.5 FAIL", async () => {
    const dir = tmpDir();
    const out = path.join(dir, "dry-scorecard.json");
    const card = await runParityGate({ dryRun: true, outPath: out, gpuMs: 16.5, vramGb: 3.6 });
    expect(card.budget_ok).toBe(false);
    expect(card.ok).toBe(false);
    expect(card.parity_summary.worst_region).toBe("trees_R");
    expect(card.meta.dry_run).toBe(true);
    expect(existsSync(out)).toBe(true);
    const onDisk = JSON.parse(readFileSync(out, "utf8")) as { budget_ok: boolean };
    expect(onDisk.budget_ok).toBe(false);
  });

  test("runParityGate with injected runners + --regions-file never touches a GPU", async () => {
    const dir = tmpDir();
    const regionsFile = path.join(dir, "replay.txt");
    const { writeFileSync } = await import("node:fs");
    writeFileSync(regionsFile, TRACK9_REGIONS_TEXT, "utf8");
    const card = await runParityGate(
      { regionsFile, gpuMs: 3.2, vramGb: 3.6 },
      {
        runLint: async () => cleanLint(),
        runReplay: async () => { throw new Error("replay must not run in regions-file mode"); },
      },
    );
    expect(card.ok).toBe(true);
    expect(card.worst_regions.map((r) => r.region)).toEqual(["trees_R", "water", "beach_shadow"]);
  });

  test("CLI subprocess: --dry-run --out exits 0 and writes a valid scorecard", () => {
    const dir = tmpDir();
    const out = path.join(dir, "cli-scorecard.json");
    const proc = Bun.spawnSync([process.execPath, GATE_TS, "--dry-run", "--out", out], {
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(proc.exitCode).toBe(0);
    expect(existsSync(out)).toBe(true);
    const parsed = JSON.parse(readFileSync(out, "utf8")) as {
      schema_version: number;
      budget_ok: boolean;
      worst_regions: Array<{ region: string; diagnosis: string }>;
    };
    expect(parsed.schema_version).toBe(1);
    expect(parsed.budget_ok).toBe(true);
    expect(parsed.worst_regions[0]).toMatchObject({ region: "trees_R", diagnosis: "COLOR_OR_LIGHTING_MISMATCH" });
    const stdout = new TextDecoder().decode(proc.stdout);
    expect(stdout).toContain("#1 trees_R 42.9% COLOR_OR_LIGHTING_MISMATCH");
  });
});

// Stage 3B · 3B.4: --native/--vulkan aliases + --audit forwarding/auto-discovery.
describe("--native/--vulkan aliases and --audit forwarding (Stage 3B.4)", () => {
  test("parseCliArgs: --native/--vulkan (space and = forms) equal --pair; --native-png/--vulkan-png still work", () => {
    const pair = parseCliArgs(["--pair", "native.png", "vulkan.png"]);
    const spaced = parseCliArgs(["--native", "native.png", "--vulkan", "vulkan.png"]);
    const equals = parseCliArgs(["--native=native.png", "--vulkan=vulkan.png"]);
    const longForms = parseCliArgs(["--native-png", "native.png", "--vulkan-png=vulkan.png"]);
    for (const opts of [spaced, equals, longForms]) {
      expect({ nativePng: opts.nativePng, vulkanPng: opts.vulkanPng }).toEqual({
        nativePng: pair.nativePng,
        vulkanPng: pair.vulkanPng,
      });
    }
    expect(() => parseCliArgs(["--vulkan"])).toThrow(/--vulkan requires a value/);
    expect(() => parseCliArgs(["--native"])).toThrow(/--native requires a value/);
  });

  test("parseCliArgs: --audit (space and = forms) records the explicit audit path", () => {
    expect(parseCliArgs(["--audit", "audit.json"]).audit).toBe("audit.json");
    expect(parseCliArgs(["--audit=audit.json"]).audit).toBe("audit.json");
    expect(() => parseCliArgs(["--audit"])).toThrow(/--audit requires a value/);
  });

  test("discover/resolve: sibling parity-audit.json beside --vulkan is found; explicit --audit wins; absent stays undefined", () => {
    const dir = tmpDir();
    const vulkanPng = path.join(dir, "vulkan.png");
    expect(PARITY_AUDIT_FILENAME).toBe("parity-audit.json");
    expect(discoverParityAuditPath(vulkanPng)).toBeUndefined();
    expect(discoverParityAuditPath(undefined)).toBeUndefined();
    const auditPath = path.join(dir, PARITY_AUDIT_FILENAME);
    writeFileSync(auditPath, "{}", "utf8");
    expect(discoverParityAuditPath(vulkanPng)).toBe(auditPath);
    expect(resolveParityAuditPath({ vulkanPng })).toBe(auditPath);
    expect(resolveParityAuditPath({ vulkanPng, audit: "explicit.json" })).toBe("explicit.json");
    expect(resolveParityAuditPath({})).toBeUndefined();
  });

  test("buildLintCheckArgs forwards the audit as the positional after `check` (all lint pillars), with strict/PNG/--out", () => {
    expect(
      buildLintCheckArgs({ audit: "parity-audit.json", nativePng: "n.png", vulkanPng: "v.png", outPath: "out.json" }),
    ).toEqual(["check", "parity-audit.json", "--strict", "--native-png", "n.png", "--vulkan-png", "v.png", "--json", "--out", "out.json"]);
    expect(buildLintCheckArgs({ outPath: "out.json" })).toEqual(["check", "--strict", "--json", "--out", "out.json"]);
    expect(buildLintCheckArgs({ strict: false, outPath: "out.json" })).toEqual(["check", "--json", "--out", "out.json"]);
  });

  test("runParityGate forwards explicit --audit to the lint runner and records it in meta", async () => {
    const dir = tmpDir();
    const regionsFile = path.join(dir, "replay.txt");
    writeFileSync(regionsFile, TRACK9_REGIONS_TEXT, "utf8");
    let seenAudit: string | undefined;
    const card = await runParityGate(
      { regionsFile, audit: "explicit-audit.json", gpuMs: 3.2, vramGb: 3.6 },
      {
        runLint: async (opts) => {
          seenAudit = opts.audit;
          return cleanLint();
        },
      },
    );
    expect(seenAudit).toBe("explicit-audit.json");
    expect(card.meta.audit).toBe("explicit-audit.json");
    expect(card.meta.audit_source).toBe("cli_flag");
    expect(card.ok).toBe(true);
  });

  test("runParityGate auto-discovers sibling parity-audit.json beside --vulkan and forwards it (explicit still wins)", async () => {
    const dir = tmpDir();
    const regionsFile = path.join(dir, "replay.txt");
    writeFileSync(regionsFile, TRACK9_REGIONS_TEXT, "utf8");
    const vulkanPng = path.join(dir, "vulkan.png");
    const discovered = path.join(dir, PARITY_AUDIT_FILENAME);
    writeFileSync(discovered, "{}", "utf8");

    let seenAudit: string | undefined;
    const card = await runParityGate(
      { regionsFile, nativePng: path.join(dir, "native.png"), vulkanPng, gpuMs: 3.2, vramGb: 3.6 },
      {
        runLint: async (opts) => {
          seenAudit = opts.audit;
          return cleanLint();
        },
      },
    );
    expect(seenAudit).toBe(discovered);
    expect(card.meta.audit).toBe(discovered);
    expect(card.meta.audit_source).toBe("auto_discovered_beside_vulkan_png");

    let seenExplicit: string | undefined;
    await runParityGate(
      { regionsFile, vulkanPng, audit: "explicit.json", gpuMs: 3.2, vramGb: 3.6 },
      {
        runLint: async (opts) => {
          seenExplicit = opts.audit;
          return cleanLint();
        },
      },
    );
    expect(seenExplicit).toBe("explicit.json");
  });

  test("parseCliArgs auto-discovers sibling parity-audit.json beside --vulkan (CLI path)", () => {
    const dir = tmpDir();
    const vulkanPng = path.join(dir, "vulkan.png");
    const discovered = path.join(dir, PARITY_AUDIT_FILENAME);
    writeFileSync(discovered, "{}", "utf8");
    const opts = parseCliArgs(["--native", path.join(dir, "native.png"), "--vulkan", vulkanPng]);
    expect(opts.audit).toBe(discovered);
    // Missing sibling: no invented audit path.
    const emptyDir = tmpDir();
    expect(parseCliArgs(["--vulkan", path.join(emptyDir, "vulkan.png")]).audit).toBeUndefined();
  });
});

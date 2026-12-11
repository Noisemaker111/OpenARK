// bench-real-shader.test.ts — Offline unit tests for the Phase 3 · Track 4 paired bench harness.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  BENCH_METRIC_KEYS,
  buildDryRunReport,
  buildPairedBenchPlan,
  buildProveRendererArgs,
  buildProveRendererEnv,
  computePairedBenchSummary,
  createProveRendererExecutor,
  DEFAULT_PROVE_RENDERER_SCRIPT,
  medianOf,
  parseCliArgs,
  parseProveRendererReceipt,
  runPairedBench,
  writeJsonAtomic,
  type BenchRunMetrics,
  type BenchRunResult,
} from "./bench-real-shader";

function metrics(overrides: Partial<BenchRunMetrics> = {}): BenchRunMetrics {
  return {
    fps_avg: 100,
    fps_1pct_low: 80,
    frame_ms_p50: 10,
    frame_ms_p95: 14,
    frame_ms_p99: 20,
    hitch_count_gt25ms: 4,
    peak_vram_mb: 6000,
    peak_ram_mb: 8000,
    vk_pipeline_cache_hit_pct: 50,
    vis_culled_passes: 0,
    vis_culled_draws: 0,
    ...overrides,
  };
}

function run(side: BenchRunResult["side"], overrides: Partial<BenchRunResult> = {}): BenchRunResult {
  return {
    side,
    round: 0,
    order_index: 0,
    metrics: metrics(),
    e010: { passed: true, delta_e_mean: 0.001, ssim: 0.9999, failed_tiles: 0 },
    ...overrides,
  };
}

describe("buildPairedBenchPlan", () => {
  test("defaults to 2 ABBA paired rounds (Native->OpenARK, OpenARK->Native)", () => {
    const plan = buildPairedBenchPlan();
    expect(plan.kind).toBe("asa-paired-real-shader-bench");
    expect(plan.phase).toBe("Phase 3 · Track 4");
    expect(plan.repeats).toBe(2);
    expect(plan.map).toBe("TheIsland_WP");
    expect(plan.pass_allowlist).toBeNull();
    expect(plan.steps.map((s) => s.side)).toEqual(["native", "openark", "openark", "native"]);
    expect(plan.steps.map((s) => s.step_index)).toEqual([0, 1, 2, 3]);
    expect(plan.steps.map((s) => s.round)).toEqual([0, 0, 1, 1]);
    expect(plan.steps.map((s) => s.order_in_round)).toEqual([0, 1, 0, 1]);
  });

  test("honors --repeats 1 and 3 with alternating lead side", () => {
    expect(buildPairedBenchPlan({ repeats: 1 }).steps.map((s) => s.side)).toEqual(["native", "openark"]);
    const three = buildPairedBenchPlan({ repeats: 3 });
    expect(three.steps).toHaveLength(6);
    expect(three.steps.map((s) => s.side)).toEqual([
      "native", "openark", "openark", "native", "native", "openark",
    ]);
  });

  test("rejects non-positive repeats", () => {
    expect(() => buildPairedBenchPlan({ repeats: 0 })).toThrow(/repeats/);
    expect(() => buildPairedBenchPlan({ repeats: 1.5 })).toThrow(/repeats/);
  });

  test("arms all Phase 3 optimizations only on the OpenARK half; native stays stock", () => {
    const plan = buildPairedBenchPlan({ vkPipelineCacheDir: "C:\\cache\\vkpc" });
    for (const step of plan.steps) {
      // Uncapped FPS for real speed measurement — never the -FPS=60 clarity cap.
      expect(step.fps_cap).toBe("uncapped");
      expect(step.game_args.join(" ")).not.toContain("-FPS=60");
      if (step.side === "openark") {
        expect(step.env.ASA_REAL_SHADER_CUTOVER).toBe("1");
        expect(step.env.ASA_REAL_SHADER_VIS_CULL).toBe("1");
        expect(step.env.ASA_VK_PIPELINE_CACHE_DIR).toBe("C:\\cache\\vkpc");
        expect(step.env.ASA_REAL_SHADER_VALIDATE_SPIRV).toBe("1");
        expect(step.optimizations).toContain("spirv_opt:--optimize");
        expect(step.optimizations).toContain("async_compute:on");
        expect(step.optimizations).toContain("vk_pipeline_cache:persistent");
        expect(step.optimizations).toContain("vis_cull");
      } else {
        expect(step.env.ASA_REAL_SHADER_CUTOVER).toBe("0");
        expect(step.env.ASA_REAL_SHADER_VIS_CULL).toBe("0");
        expect(step.env.ASA_VK_PIPELINE_CACHE_DIR).toBeUndefined();
        expect(step.optimizations).toEqual([]);
      }
    }
  });

  test("propagates --map and --pass-allowlist (allowlist only to OpenARK env)", () => {
    const plan = buildPairedBenchPlan({ map: "TheCenter_WP", passAllowlist: "seq=0..20" });
    expect(plan.map).toBe("TheCenter_WP");
    expect(plan.pass_allowlist).toBe("seq=0..20");
    for (const step of plan.steps) {
      expect(step.game_args[0]).toContain("TheCenter_WP");
      if (step.side === "openark") expect(step.env.ASA_REAL_SHADER_PASS_ALLOWLIST).toBe("seq=0..20");
      else expect(step.env.ASA_REAL_SHADER_PASS_ALLOWLIST).toBeUndefined();
    }
  });
});

describe("parseCliArgs", () => {
  test("defaults: dry-run off, repeats 2, TheIsland_WP", () => {
    const opts = parseCliArgs([]);
    expect(opts.dryRun).toBe(false);
    expect(opts.repeats).toBe(2);
    expect(opts.map).toBe("TheIsland_WP");
    expect(opts.out).toBeUndefined();
  });

  test("parses --dry-run/--out/--repeats/--map/--pass-allowlist (space and = forms)", () => {
    const a = parseCliArgs(["--dry-run", "--out", "C:\\tmp\\b.json", "--repeats", "3", "--map", "Ragnarok_WP", "--pass-allowlist", "all"]);
    expect(a).toMatchObject({ dryRun: true, out: "C:\\tmp\\b.json", repeats: 3, map: "Ragnarok_WP", passAllowlist: "all" });
    const b = parseCliArgs(["--repeats=4", "--map=Valguero_WP"]);
    expect(b.repeats).toBe(4);
    expect(b.map).toBe("Valguero_WP");
  });

  test("rejects invalid repeats, missing values, and unknown flags", () => {
    expect(() => parseCliArgs(["--repeats", "0"])).toThrow(/repeats/);
    expect(() => parseCliArgs(["--repeats", "abc"])).toThrow(/repeats/);
    expect(() => parseCliArgs(["--out"])).toThrow(/--out requires a value/);
    expect(() => parseCliArgs(["--bogus"])).toThrow(/unknown argument/);
  });
});

describe("medianOf", () => {
  test("odd, even, single, and empty inputs", () => {
    expect(medianOf([3, 1, 2])).toBe(2);
    expect(medianOf([4, 1, 2, 3])).toBe(2.5);
    expect(medianOf([7])).toBe(7);
    expect(medianOf([])).toBeNull();
    expect(medianOf([Number.NaN, 5])).toBe(5);
  });
});

describe("computePairedBenchSummary", () => {
  test("median/delta math across all paired metrics", () => {
    const native = [
      run("native", { metrics: metrics({ fps_avg: 90, frame_ms_p95: 16, peak_vram_mb: 6000 }) }),
      run("native", { metrics: metrics({ fps_avg: 110, frame_ms_p95: 14, peak_vram_mb: 6200 }) }),
    ];
    const openark = [
      run("openark", { metrics: metrics({ fps_avg: 120, frame_ms_p95: 12.5, peak_vram_mb: 5400, vis_culled_passes: 3, vis_culled_draws: 40 }) }),
      run("openark", { metrics: metrics({ fps_avg: 124, frame_ms_p95: 11.5, peak_vram_mb: 5600, vis_culled_passes: 5, vis_culled_draws: 60 }) }),
    ];
    const s = computePairedBenchSummary(native, openark);
    expect(Object.keys(s.metrics)).toEqual([...BENCH_METRIC_KEYS]);
    expect(s.metrics.fps_avg.native_median).toBe(100);
    expect(s.metrics.fps_avg.openark_median).toBe(122);
    expect(s.metrics.fps_avg.delta).toBe(22);
    expect(s.metrics.fps_avg.pct_change).toBe(22);
    expect(s.metrics.fps_avg.improved).toBe(true);
    expect(s.metrics.frame_ms_p95.delta).toBe(-3);
    expect(s.metrics.frame_ms_p95.improved).toBe(true);
    expect(s.metrics.peak_vram_mb.delta).toBe(-600);
    expect(s.metrics.vis_culled_passes.openark_median).toBe(4);
    expect(s.metrics.vis_culled_draws.openark_median).toBe(50);
    expect(s.e010.ssim.native_median).toBe(0.9999);
    expect(s.e010.delta_e_mean.openark_median).toBe(0.001);
    expect(s.overall_pass).toBe(true);
    expect(s.gate_reasons).toEqual([]);
  });

  test("pct_change is null when the native median is zero (cache hits)", () => {
    const s = computePairedBenchSummary(
      [run("native", { metrics: metrics({ vk_pipeline_cache_hit_pct: 0, vis_culled_passes: 0 }) })],
      [run("openark", { metrics: metrics({ vk_pipeline_cache_hit_pct: 100, vis_culled_passes: 2 }) })],
    );
    expect(s.metrics.vk_pipeline_cache_hit_pct.delta).toBe(100);
    expect(s.metrics.vk_pipeline_cache_hit_pct.pct_change).toBeNull();
    expect(s.metrics.vk_pipeline_cache_hit_pct.improved).toBe(true);
  });

  test("hard gate: E010 failure rejects overall_pass even when OpenARK is faster", () => {
    const s = computePairedBenchSummary(
      [run("native")],
      [
        run("openark", {
          metrics: metrics({ fps_avg: 200 }),
          e010: { passed: false, delta_e_mean: 4.2, ssim: 0.8, failed_tiles: 9 },
        }),
      ],
    );
    expect(s.metrics.fps_avg.improved).toBe(true);
    expect(s.e010.all_passed).toBe(false);
    expect(s.overall_pass).toBe(false);
    expect(s.gate_reasons.join(" ")).toMatch(/E010/);
  });

  test("hard gate: an OpenARK run without an E010 verdict is unproven and fails", () => {
    const s = computePairedBenchSummary(
      [run("native")],
      [run("openark", { e010: undefined })],
    );
    expect(s.e010.openark_all_passed).toBe(false);
    expect(s.e010.openark_passed).toBe(0);
    expect(s.e010.openark_total).toBe(1);
    expect(s.overall_pass).toBe(false);
    expect(s.gate_reasons.join(" ")).toMatch(/missing E010/);
  });

  test("hard gate: crashes and TDRs fail closed and are excluded from medians", () => {
    const crashed = run("openark", { crashed: true, metrics: undefined, e010: undefined, error: "boom" });
    const tdr = run("native", { tdr: true, metrics: undefined, e010: undefined });
    const s = computePairedBenchSummary(
      [run("native"), tdr],
      [run("openark"), crashed],
    );
    expect(s.crashes).toBe(1);
    expect(s.tdrs).toBe(1);
    expect(s.metrics.fps_avg.native_median).toBe(100);
    expect(s.metrics.fps_avg.openark_median).toBe(100);
    expect(s.overall_pass).toBe(false);
    expect(s.gate_reasons.join(" ")).toMatch(/crashed/);
    expect(s.gate_reasons.join(" ")).toMatch(/TDR/);
  });

  test("empty sides produce null medians and fail the gate", () => {
    const s = computePairedBenchSummary([], []);
    expect(s.metrics.fps_avg.native_median).toBeNull();
    expect(s.metrics.fps_avg.delta).toBeNull();
    expect(s.metrics.fps_avg.improved).toBeNull();
    expect(s.overall_pass).toBe(false);
    expect(s.gate_reasons).toContain("no native runs");
    expect(s.gate_reasons).toContain("no openark runs");
  });
});

describe("dry-run report & atomic --out", () => {
  test("dry-run plan JSON carries schema, alternating steps, and the hard gate", () => {
    const report = buildDryRunReport(buildPairedBenchPlan({ repeats: 2 }));
    expect(report.schema_version).toBe(1);
    expect(report.dry_run).toBe(true);
    expect(report.summary).toBeNull();
    expect(report.overall_pass).toBe(false);
    expect(report.plan.gate).toMatch(/overall_pass/);
    expect(report.plan.steps.map((s) => s.side)).toEqual(["native", "openark", "openark", "native"]);
    // Round-trips as plain JSON.
    expect(JSON.parse(JSON.stringify(report)).plan.steps).toHaveLength(4);
  });

  test("writeJsonAtomic writes valid JSON, leaves no temp file, and overwrites cleanly", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "bench-real-shader-"));
    try {
      const out = path.join(dir, "nested", "bench.json");
      const report = buildDryRunReport(buildPairedBenchPlan());
      writeJsonAtomic(out, report);
      const parsed = JSON.parse(readFileSync(out, "utf8")) as typeof report;
      expect(parsed.kind).toBe("asa-paired-real-shader-bench");
      expect(parsed.plan.steps).toHaveLength(4);
      writeJsonAtomic(out, { second: true });
      expect(JSON.parse(readFileSync(out, "utf8"))).toEqual({ second: true });
      const leftovers = readdirSync(path.dirname(out)).filter((f) => f.includes(".tmp-"));
      expect(leftovers).toEqual([]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("runPairedBench", () => {
  test("executes steps in plan order via the injected executor and aggregates", async () => {
    const plan = buildPairedBenchPlan({ repeats: 2 });
    const seen: string[] = [];
    const report = await runPairedBench(plan, async (step) => {
      seen.push(`${step.step_index}:${step.side}`);
      return step.side === "openark"
        ? { metrics: metrics({ fps_avg: 130 }), e010: { passed: true, delta_e_mean: 0.001, ssim: 0.9999, failed_tiles: 0 } }
        : { metrics: metrics({ fps_avg: 100 }), e010: { passed: true, delta_e_mean: 0, ssim: 1, failed_tiles: 0 } };
    });
    expect(seen).toEqual(["0:native", "1:openark", "2:openark", "3:native"]);
    expect(report.runs).toHaveLength(4);
    expect(report.runs.map((r) => r.side)).toEqual(["native", "openark", "openark", "native"]);
    expect(report.summary?.metrics.fps_avg.openark_median).toBe(130);
    expect(report.summary?.metrics.fps_avg.native_median).toBe(100);
    expect(report.overall_pass).toBe(true);
    expect(report.dry_run).toBe(false);
  });

  test("a throwing executor step is recorded as a crashed run and the rest still execute", async () => {
    const plan = buildPairedBenchPlan({ repeats: 1 });
    const report = await runPairedBench(plan, async (step) => {
      if (step.side === "openark") throw new Error("executor down");
      return { metrics: metrics(), e010: { passed: true, delta_e_mean: 0, ssim: 1, failed_tiles: 0 } };
    });
    expect(report.runs).toHaveLength(2);
    expect(report.runs[1]?.crashed).toBe(true);
    expect(report.runs[1]?.error).toContain("executor down");
    expect(report.summary?.crashes).toBe(1);
    expect(report.overall_pass).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// createProveRendererExecutor — fake prove-renderer.ts (never the real game)
// ---------------------------------------------------------------------------

const FAKE_PROVE_RENDERER = [
  'import { writeFileSync } from "node:fs";',
  "const argv = process.argv.slice(2);",
  "const outIdx = argv.indexOf('--out');",
  "const out = outIdx >= 0 ? argv[outIdx + 1] : '';",
  "const openark = process.env.ASA_REAL_SHADER_CUTOVER === '1';",
  "const capture = process.env.FAKE_CAPTURE || '';",
  "if (capture) writeFileSync(capture + (openark ? '.openark.json' : '.native.json'), JSON.stringify({",
  "  argv,",
  "  env: {",
  "    cutover: process.env.ASA_REAL_SHADER_CUTOVER ?? null,",
  "    visCull: process.env.ASA_REAL_SHADER_VIS_CULL ?? null,",
  "    cacheDir: process.env.ASA_VK_PIPELINE_CACHE_DIR ?? null,",
  "    validateSpirv: process.env.ASA_REAL_SHADER_VALIDATE_SPIRV ?? null,",
  "    passAllowlist: process.env.ASA_REAL_SHADER_PASS_ALLOWLIST ?? null,",
  "  },",
  "}, null, 2));",
  "// Stdout trap: the executor must ignore this and read only the receipt file.",
  "console.log(JSON.stringify({ fps_avg: 9999, stdout_trap: true }));",
  "if (process.env.FAKE_NO_RECEIPT === '1') process.exit(0);",
  "const e010fail = openark && process.env.FAKE_E010_FAIL === '1';",
  "const receipt = {",
  "  metrics: {",
  "    fps_avg: openark ? 130 : 100, fps_1pct_low: openark ? 104 : 80,",
  "    frame_ms_p50: openark ? 7.7 : 10, frame_ms_p95: openark ? 10.2 : 14, frame_ms_p99: openark ? 15 : 20,",
  "    hitch_count_gt25ms: openark ? 1 : 4, peak_vram_mb: openark ? 5400 : 6000, peak_ram_mb: openark ? 7600 : 8000,",
  "    vk_pipeline_cache_hit_pct: openark ? 98 : 50, vis_culled_passes: openark ? 3 : 0, vis_culled_draws: openark ? 42 : 0,",
  "  },",
  "  e010: { passed: !e010fail, delta_e_mean: e010fail ? 4.2 : 0.001, ssim: e010fail ? 0.8 : 0.9999, failed_tiles: e010fail ? 9 : 0 },",
  "};",
  "if (out) writeFileSync(out, JSON.stringify(receipt, null, 2));",
  "process.exit(process.env.FAKE_EXIT ? Number(process.env.FAKE_EXIT) : 0);",
  "",
].join("\n");

interface FakeHarness {
  dir: string;
  capture: string;
  receiptsDir: string;
  executor: ReturnType<typeof createProveRendererExecutor>;
  cleanup: () => void;
}

function fakeHarness(extraEnv: Record<string, string> = {}): FakeHarness {
  const dir = mkdtempSync(path.join(tmpdir(), "bench-fake-prove-"));
  const script = path.join(dir, "fake-prove-renderer.ts");
  writeFileSync(script, FAKE_PROVE_RENDERER, "utf8");
  const capture = path.join(dir, "capture.json");
  const receiptsDir = path.join(dir, "receipts");
  // Parent env is deliberately "armed + leaking" OpenARK vars: per-step
  // isolation must scrub them from the native half.
  const parentEnv: Record<string, string | undefined> = {
    ...process.env,
    ASA_REAL_SHADER_CUTOVER: "1",
    ASA_REAL_SHADER_VIS_CULL: "1",
    ASA_VK_PIPELINE_CACHE_DIR: "C:\\leak\\cache",
    ASA_REAL_SHADER_VALIDATE_SPIRV: "1",
    ASA_REAL_SHADER_PASS_ALLOWLIST: "leak",
    FAKE_CAPTURE: capture,
    ...extraEnv,
  };
  return {
    dir,
    capture,
    receiptsDir,
    executor: createProveRendererExecutor({ scriptPath: script, env: parentEnv, receiptsDir, cwd: dir }),
    cleanup: () => rmSync(dir, { recursive: true, force: true }),
  };
}

function readCapture(h: FakeHarness, side: "native" | "openark"): { argv: string[]; env: Record<string, string | null> } {
  return JSON.parse(readFileSync(`${h.capture}.${side}.json`, "utf8")) as { argv: string[]; env: Record<string, string | null> };
}

describe("createProveRendererExecutor (fake prove-renderer)", () => {
  test("default script path resolves to the real in-repo prove-renderer.ts", () => {
    expect(DEFAULT_PROVE_RENDERER_SCRIPT.replace(/\\/g, "/")).toContain("client/crates/asa-client-prof/prove-renderer.ts");
    expect(existsSync(DEFAULT_PROVE_RENDERER_SCRIPT)).toBe(true);
  });

  test("openark step: cutover+shadow flags, exact step env, metrics from receipt (never stdout)", async () => {
    const h = fakeHarness();
    try {
      const plan = buildPairedBenchPlan({ repeats: 1, vkPipelineCacheDir: "C:\\cache\\vkpc", passAllowlist: "seq=0..20" });
      const step = plan.steps.find((s) => s.side === "openark")!;
      const result = await h.executor(step);
      // 130 is in the receipt; 9999 was only on stdout and must be ignored.
      expect(result.metrics?.fps_avg).toBe(130);
      expect(result.metrics?.peak_vram_mb).toBe(5400);
      expect(result.metrics?.vis_culled_draws).toBe(42);
      expect(result.e010).toEqual({ passed: true, delta_e_mean: 0.001, ssim: 0.9999, failed_tiles: 0 });
      const cap = readCapture(h, "openark");
      expect(cap.argv).toContain("--real-shader-cutover");
      expect(cap.argv).toContain("--shadow-verify");
      expect(cap.argv).toContain("--uncapped");
      expect(cap.argv[cap.argv.indexOf("--pass-allowlist") + 1]).toBe("seq=0..20");
      const outIdx = cap.argv.indexOf("--out");
      expect(outIdx).toBeGreaterThanOrEqual(0);
      expect(cap.argv[outIdx + 1]).toBe(path.join(h.receiptsDir, `step-${step.step_index}-openark.json`));
      expect(cap.env).toEqual({
        cutover: "1", visCull: "1", cacheDir: "C:\\cache\\vkpc", validateSpirv: "1", passAllowlist: "seq=0..20",
      });
    } finally {
      h.cleanup();
    }
  });

  test("native step: stock env, no cutover flag, parent OpenARK leaks scrubbed", async () => {
    const h = fakeHarness();
    try {
      const plan = buildPairedBenchPlan({ repeats: 1, vkPipelineCacheDir: "C:\\cache\\vkpc", passAllowlist: "seq=0..20" });
      const step = plan.steps.find((s) => s.side === "native")!;
      const result = await h.executor(step);
      expect(result.metrics?.fps_avg).toBe(100);
      const cap = readCapture(h, "native");
      expect(cap.argv).toContain("--native-baseline");
      expect(cap.argv).toContain("--uncapped");
      expect(cap.argv).not.toContain("--real-shader-cutover");
      expect(cap.argv).not.toContain("--shadow-verify");
      expect(cap.argv).not.toContain("--pass-allowlist");
      expect(cap.argv[cap.argv.indexOf("--out") + 1]).toContain("native");
      expect(cap.env).toEqual({
        cutover: "0", visCull: "0", cacheDir: null, validateSpirv: null, passAllowlist: null,
      });
    } finally {
      h.cleanup();
    }
  });

  test("paired ABBA run through the fake executor aggregates and passes the gate", async () => {
    const h = fakeHarness();
    try {
      const plan = buildPairedBenchPlan({ repeats: 1 });
      const report = await runPairedBench(plan, h.executor);
      expect(report.runs).toHaveLength(2);
      expect(report.summary?.metrics.fps_avg.native_median).toBe(100);
      expect(report.summary?.metrics.fps_avg.openark_median).toBe(130);
      expect(report.summary?.crashes).toBe(0);
      expect(report.overall_pass).toBe(true);
    } finally {
      h.cleanup();
    }
  });

  test("E010 hard gate: receipt E010 failure fails overall_pass even when OpenARK is faster", async () => {
    const h = fakeHarness({ FAKE_E010_FAIL: "1" });
    try {
      const plan = buildPairedBenchPlan({ repeats: 1 });
      const report = await runPairedBench(plan, h.executor);
      const openarkRun = report.runs.find((r) => r.side === "openark");
      expect(openarkRun?.crashed).toBeUndefined();
      expect(openarkRun?.e010?.passed).toBe(false);
      expect(report.summary?.metrics.fps_avg.improved).toBe(true);
      expect(report.summary?.e010.all_passed).toBe(false);
      expect(report.summary?.crashes).toBe(0);
      expect(report.overall_pass).toBe(false);
      expect(report.summary?.gate_reasons.join(" ")).toMatch(/E010/);
    } finally {
      h.cleanup();
    }
  });

  test("non-zero exit fails closed even when a valid receipt was written", async () => {
    const h = fakeHarness({ FAKE_EXIT: "3" });
    try {
      const plan = buildPairedBenchPlan({ repeats: 1 });
      const step = plan.steps.find((s) => s.side === "openark")!;
      await expect(h.executor(step)).rejects.toThrow(/exited 3/);
      // Receipt exists on disk but must stay untrusted: via runPairedBench it is a crashed run.
      const report = await runPairedBench(plan, h.executor);
      expect(report.runs.every((r) => r.crashed === true && r.metrics === undefined)).toBe(true);
      expect(report.summary?.crashes).toBe(2);
      expect(report.overall_pass).toBe(false);
    } finally {
      h.cleanup();
    }
  });

  test("exit 0 without a receipt fails closed and never reads a stale receipt", async () => {
    const h = fakeHarness({ FAKE_NO_RECEIPT: "1" });
    try {
      const plan = buildPairedBenchPlan({ repeats: 1 });
      const step = plan.steps.find((s) => s.side === "openark")!;
      // Pre-seed a stale valid receipt at the exact --out path.
      const { mkdirSync } = await import("node:fs");
      mkdirSync(h.receiptsDir, { recursive: true });
      writeFileSync(
        path.join(h.receiptsDir, `step-${step.step_index}-openark.json`),
        JSON.stringify({ metrics: metrics({ fps_avg: 555 }), e010: { passed: true, delta_e_mean: 0, ssim: 1, failed_tiles: 0 } }),
        "utf8",
      );
      await expect(h.executor(step)).rejects.toThrow(/no receipt/);
    } finally {
      h.cleanup();
    }
  });
});

describe("buildProveRendererArgs / buildProveRendererEnv", () => {
  test("args: native gets --native-baseline --uncapped --out; openark gets cutover+shadow+--uncapped (+allowlist when configured) --out", () => {
    const plan = buildPairedBenchPlan({ repeats: 1 });
    const native = plan.steps[0]!;
    const openark = plan.steps[1]!;
    expect(buildProveRendererArgs(native, "C:\\r.json")).toEqual(["--native-baseline", "--uncapped", "--out", "C:\\r.json"]);
    expect(buildProveRendererArgs(openark, "C:\\r.json")).toEqual([
      "--real-shader-cutover", "--shadow-verify", "--uncapped", "--out", "C:\\r.json",
    ]);

    const allowPlan = buildPairedBenchPlan({ repeats: 1, passAllowlist: "seq=0..20" });
    expect(buildProveRendererArgs(allowPlan.steps[1]!, "C:\\r.json")).toEqual([
      "--real-shader-cutover", "--shadow-verify", "--uncapped", "--pass-allowlist", "seq=0..20", "--out", "C:\\r.json",
    ]);
    // Allowlist never leaks to the native baseline.
    expect(buildProveRendererArgs(allowPlan.steps[0]!, "C:\\r.json")).toEqual([
      "--native-baseline", "--uncapped", "--out", "C:\\r.json",
    ]);
  });

  test("env: managed keys stripped from parent, exactly the step env applied", () => {
    const plan = buildPairedBenchPlan({ repeats: 1, vkPipelineCacheDir: "C:\\cache\\vkpc" });
    const parent = {
      PATH: "C:\\bin",
      ASA_REAL_SHADER_CUTOVER: "1",
      ASA_REAL_SHADER_PASS_ALLOWLIST: "leak",
      ASA_VK_PIPELINE_CACHE_DIR: "C:\\leak",
      UNRELATED: "keep",
    };
    const nativeEnv = buildProveRendererEnv(plan.steps[0]!, parent);
    expect(nativeEnv.PATH).toBe("C:\\bin");
    expect(nativeEnv.UNRELATED).toBe("keep");
    expect(nativeEnv.ASA_REAL_SHADER_CUTOVER).toBe("0");
    expect(nativeEnv.ASA_REAL_SHADER_PASS_ALLOWLIST).toBeUndefined();
    expect(nativeEnv.ASA_VK_PIPELINE_CACHE_DIR).toBeUndefined();
    const openarkEnv = buildProveRendererEnv(plan.steps[1]!, parent);
    expect(openarkEnv.ASA_REAL_SHADER_CUTOVER).toBe("1");
    expect(openarkEnv.ASA_VK_PIPELINE_CACHE_DIR).toBe("C:\\cache\\vkpc");
    expect(openarkEnv.ASA_REAL_SHADER_PASS_ALLOWLIST).toBeUndefined();
  });
});

describe("parseProveRendererReceipt", () => {
  const canonical = () => ({
    metrics: metrics(),
    e010: { passed: true, delta_e_mean: 0.001, ssim: 0.9999, failed_tiles: 0 },
  });

  test("accepts the canonical metrics+e010 receipt", () => {
    const parsed = parseProveRendererReceipt(JSON.stringify(canonical()));
    expect(parsed.metrics.fps_avg).toBe(100);
    expect(parsed.e010.passed).toBe(true);
    expect(parsed.crashed).toBeUndefined();
  });

  test("accepts real telemetry aliases and a parityLint E010 block", () => {
    const parsed = parseProveRendererReceipt(JSON.stringify({
      telemetry: {
        mean_fps: 111, low_1pct_fps: 88, p50_ms: 9, p95_ms: 13, p99_ms: 19,
        hitches_25ms: 2, vram_local_mb: 6100, peak_ws_mb: 8100,
        vk_pipeline_cache_hit_pct: 75, vis_culled_passes: 1, vis_culled_draws: 7,
      },
      parityLint: {
        strictFailed: false,
        errorCodes: [],
        pixelDiff: { failing_tile_count: 0, whole_frame: { delta_e_mean: 0.002, ssim: 0.999 } },
      },
    }));
    expect(parsed.metrics.fps_avg).toBe(111);
    expect(parsed.metrics.peak_ram_mb).toBe(8100);
    expect(parsed.e010).toEqual({ passed: true, delta_e_mean: 0.002, ssim: 0.999, failed_tiles: 0 });
  });

  test("parityLint strict failure derives passed=false (E010 hard gate)", () => {
    const parsed = parseProveRendererReceipt(JSON.stringify({
      metrics: metrics(),
      parityLint: {
        strictFailed: true,
        errorCodes: ["E010"],
        pixelDiff: { failing_tile_count: 3, whole_frame: { delta_e_mean: 4, ssim: 0.9 } },
      },
    }));
    expect(parsed.e010.passed).toBe(false);
    expect(parsed.e010.failed_tiles).toBe(3);
  });

  test("rejects invalid JSON, missing/non-finite metrics, and missing E010", () => {
    expect(() => parseProveRendererReceipt("{nope")).toThrow(/not valid JSON/);
    const missing = canonical() as unknown as { metrics: Record<string, unknown> };
    delete missing.metrics.frame_ms_p99;
    expect(() => parseProveRendererReceipt(JSON.stringify(missing))).toThrow(/frame_ms_p99/);
    const stringy = canonical() as unknown as { metrics: Record<string, unknown> };
    stringy.metrics.fps_avg = "fast";
    expect(() => parseProveRendererReceipt(JSON.stringify(stringy))).toThrow(/not a finite number/);
    const noE010 = { metrics: metrics() };
    expect(() => parseProveRendererReceipt(JSON.stringify(noE010))).toThrow(/e010/);
    const badPassed = canonical() as { e010: Record<string, unknown> };
    badPassed.e010.passed = "yes";
    expect(() => parseProveRendererReceipt(JSON.stringify(badPassed))).toThrow(/boolean/);
  });

  test("passes through crashed/tdr booleans and rejects non-boolean flags", () => {
    const parsed = parseProveRendererReceipt(JSON.stringify({ ...canonical(), crashed: true, tdr: false }));
    expect(parsed.crashed).toBe(true);
    expect(parsed.tdr).toBe(false);
    expect(() => parseProveRendererReceipt(JSON.stringify({ ...canonical(), crashed: "yes" }))).toThrow(/boolean/);
  });
});

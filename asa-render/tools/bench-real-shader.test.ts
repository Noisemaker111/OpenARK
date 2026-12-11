// bench-real-shader.test.ts — Offline unit tests for the Phase 3 · Track 4 paired bench harness.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  BENCH_METRIC_KEYS,
  buildDryRunReport,
  buildPairedBenchPlan,
  computePairedBenchSummary,
  medianOf,
  parseCliArgs,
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

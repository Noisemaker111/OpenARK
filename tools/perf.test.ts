// perf.test.ts — Offline unit tests for tools/perf.ts JSONL parser, steady-window selector, diff math, RVA resolver, stream stats & anomaly flags.
import { describe, expect, test } from "bun:test";
import {
  aggregateLeaves,
  computeDiff,
  computeVucasRates,
  detectAnomalies,
  formatPlainReport,
  normalizeRva,
  parseAsatoolFnOutput,
  parseCliArgs,
  parseStreamProxyStats,
  parseTelemetryJsonl,
  selectSteadyWindows,
  summarizeRun,
  type StreamProxyStats,
  type WindowEvent,
} from "./perf";

function makeWin(overrides: Partial<WindowEvent> = {}): WindowEvent {
  return {
    event: "window",
    win: 2,
    t_sec: 10.0,
    run: "test_run",
    frames: 280,
    mean_fps: 56.0,
    mean_ms: 17.85,
    p50_ms: 17.5,
    p95_ms: 19.2,
    low_1pct_fps: 48.0,
    max_ms: 21.0,
    gt_ms: 8.0,
    rt_ms: 4.0,
    rhi_ms: 3.1,
    gpu_ms: 16.3,
    hitches_25ms: 0,
    hitches_50ms: 0,
    hitches_100ms: 0,
    limiter: "GPU",
    priv_mb: 10360,
    ws_mb: 4750,
    cpu_cores: 3.8,
    vram_local_mb: 5640,
    vram_budget_mb: 7250,
    vram_spill_mb: 240,
    dlss_passes: 280,
    tsr_passes: 0,
    mem_patches: 15,
    vucas_reads: 0,
    vucas_bytes: 0,
    vucas_p50_us: 0,
    vucas_p95_us: 0,
    vucas_errors: 0,
    hooks: { installed: 5, dlss_lock: true },
    cvars: { screen_pct: 66.7, tex_pool_mb: 3200, mesh_pool_mb: -1 },
    top_leaf: [{ rva: "0x04c2772f", n: 100, pct: 50.0 }],
    top_rt_leaf: [{ rva: "0x0174f796", n: 140, pct: 70.0 }],
    top_rhi_leaf: [{ rva: "0x04950c56", n: 10, pct: 5.0 }],
    ...overrides,
  };
}

describe("tools/perf.ts parsers and aggregations", () => {
  test("parseTelemetryJsonl splits multi-session logs and keeps the latest prof_init session", () => {
    const jsonl = [
      JSON.stringify({ event: "prof_init", run: "old_run", hooks_installed: 4 }),
      JSON.stringify(makeWin({ run: "old_run", win: 1, t_sec: 5.0, mean_fps: 30 })),
      JSON.stringify({ event: "prof_init", run: "new_run", hooks_installed: 5, mem_patches: 15 }),
      JSON.stringify(makeWin({ run: "new_run", win: 1, t_sec: 5.0, mean_fps: 55 })),
      JSON.stringify(makeWin({ run: "new_run", win: 2, t_sec: 10.0, mean_fps: 58 })),
    ].join("\n");

    const parsed = parseTelemetryJsonl(jsonl);
    expect(parsed.init?.run).toBe("new_run");
    expect(parsed.windows).toHaveLength(2);
    expect(parsed.windows[0].mean_fps).toBe(55);
    expect(parsed.totalFileElapsedSec).toBe(15);
  });

  test("selectSteadyWindows filters out pre-spawn menu/load/settle windows and win=1 hot-reload spikes", () => {
    const liveWindows = [
      makeWin({ win: 1, t_sec: 5.0, mean_fps: 21.0, max_ms: 1060, vram_local_mb: 5400, gpu_ms: 22.0 }),
      makeWin({ win: 2, t_sec: 10.0, mean_fps: 42.0, vram_local_mb: 1200, gpu_ms: 2.0 }), // menu
      makeWin({ win: 3, t_sec: 15.0, mean_fps: 57.0, vram_local_mb: 5600, gpu_ms: 16.3 }),
      makeWin({ win: 4, t_sec: 20.0, mean_fps: 58.0, vram_local_mb: 5650, gpu_ms: 16.2 }),
    ];
    expect(selectSteadyWindows(liveWindows, "live").map((w) => w.win)).toEqual([3, 4]);

    const proofWindows = [
      makeWin({ win: 5, t_sec: 25, mean_fps: 124, gpu_ms: 2.7, vram_local_mb: 4655 }), // menu
      makeWin({ win: 7, t_sec: 35, mean_fps: 55, gpu_ms: 11.9, hitches_100ms: 2, vram_local_mb: 5890 }), // spawn load
      makeWin({ win: 8, t_sec: 40, mean_fps: 61, gpu_ms: 14.8, rt_ms: 8.7, vram_local_mb: 5870 }), // settle
      makeWin({ win: 11, t_sec: 55, mean_fps: 57.1, gpu_ms: 16.35, rt_ms: 3.9, vram_local_mb: 5783 }),
      makeWin({ win: 12, t_sec: 60, mean_fps: 57.2, gpu_ms: 16.28, rt_ms: 4.0, vram_local_mb: 5770 }),
      makeWin({ win: 13, t_sec: 65, mean_fps: 57.4, gpu_ms: 16.23, rt_ms: 3.9, vram_local_mb: 5775 }),
      makeWin({ win: 14, t_sec: 70, mean_fps: 57.4, gpu_ms: 16.24, rt_ms: 3.8, vram_local_mb: 5742 }),
      makeWin({ win: 15, t_sec: 75, mean_fps: 56.8, gpu_ms: 16.36, rt_ms: 4.1, vram_local_mb: 5605 }),
      makeWin({ win: 16, t_sec: 80, mean_fps: 56.7, gpu_ms: 16.36, rt_ms: 4.1, vram_local_mb: 5478 }),
      makeWin({ win: 17, t_sec: 85, mean_fps: 57.3, gpu_ms: 16.26, rt_ms: 3.9, vram_local_mb: 5479 }),
    ];
    expect(selectSteadyWindows(proofWindows, "proof").map((w) => w.win)).toEqual([11, 12, 13, 14, 15, 16, 17]);
  });

  test("computeVucasRates calculates steady MB/s, recent MB/s, peak MB/s, reads/s, and median latencies", () => {
    const MB = 1024 * 1024;
    const windows = [
      makeWin({ win: 2, t_sec: 10, vucas_reads: 1000, vucas_bytes: 1000 * MB, vucas_p50_us: 450, vucas_p95_us: 900 }),
      makeWin({ win: 3, t_sec: 15, vucas_reads: 6000, vucas_bytes: 2250 * MB, vucas_p50_us: 500, vucas_p95_us: 1050 }),
      makeWin({ win: 4, t_sec: 20, vucas_reads: 7000, vucas_bytes: 2500 * MB, vucas_p50_us: 550, vucas_p95_us: 1100 }),
    ];

    const v = computeVucasRates(windows);
    expect(v.readsTotal).toBe(7000);
    expect(v.mbTotal).toBe(2500);
    expect(v.readsPerSec).toBe(600);
    expect(v.mbPerSec).toBe(150);
    expect(v.peakMbPerSec).toBe(250);
    expect(v.p50Us).toBe(500);
    expect(v.p95Us).toBe(1050);
    expect(v.errors).toBe(0);
  });

  test("parseStreamProxyStats computes cache hit rate, origin MB/s, and read amplification", () => {
    const raw: StreamProxyStats = {
      blocks_served: 1000,
      cache_hits: 9900,
      origin_bytes_fetched: 250 * 1024 * 1024,
      origin_fetches: 900,
      raw_bytes_read: 50 * 1024 * 1024 * 1024,
      requests: 10000,
      wire_bytes_sent: 50 * 1024 * 1024 * 1024,
      cache: {
        bytes_served_from_cache: 50 * 1024 * 1024 * 1024,
        capacity_bytes: 3072 * 1024 * 1024,
        cas_file_bytes: 2500 * 1024 * 1024,
        compactions: 0,
        corrupt_rejects: 0,
        disk_hits: 7000,
        evictions: 0,
        hits: 9900,
        misses: 100,
        ram_hits: 2900,
        resident_blocks: 90000,
        restored_from_disk: 80000,
        used_bytes: 2560 * 1024 * 1024,
      },
    };
    const s = parseStreamProxyStats(raw, "http://127.0.0.1:8088/stats", 125);
    expect(s.reachable).toBe(true);
    expect(s.cacheHitPct).toBe(99);
    expect(s.ramHitPct).toBe(29);
    expect(s.diskHitPct).toBe(70);
    expect(s.originFetchedMb).toBe(250);
    expect(s.originMbPerSec).toBe(2);
    expect(s.rawReadGb).toBe(50);
    expect(s.readAmpX).toBe(20);
  });

  test("parseAsatoolFnOutput extracts range, size, string hints, and known labels", () => {
    const out = [
      `=== FN 0x04950C56 [0x04950C56..0x04950D14] size=190B (offset +0x0, 0.3 ms) ===`,
      `  strings (1):`,
      `    0x0B872D60 [A] "C:\\j\\workspace\\RelA\\Engine\\Source\\Runtime\\D3D12RHI\\Private\\D3D12CommandList.cpp"`,
    ].join("\n");

    const info = parseAsatoolFnOutput("0x4950c56", out);
    expect(info.rva).toBe("0x04950c56");
    expect(info.range).toBe("0x04950C56..0x04950D14");
    expect(info.sizeBytes).toBe(190);
    expect(info.hint).toContain("FD3D12CommandList::Reset");
    expect(info.hint).toContain("D3D12CommandList.cpp");
  });

  test("detectAnomalies auto-flags THRASH, VRAM_SPILL, TSR_FALLBACK, HITCHES, MEM_PATCHES_OFF, READ_AMP", () => {
    const MB = 1024 * 1024;
    const jsonl = [
      JSON.stringify({ event: "prof_init", run: "thin_mp-remote", hooks_installed: 5, mem_patches: 0 }),
      JSON.stringify(
        makeWin({
          win: 2,
          t_sec: 10,
          vram_local_mb: 5900,
          vram_budget_mb: 6500,
          vram_spill_mb: 420,
          hitches_25ms: 40,
          dlss_passes: 180,
          tsr_passes: 10,
          mem_patches: 0,
          vucas_reads: 1000,
          vucas_bytes: 500 * MB,
        }),
      ),
      JSON.stringify(
        makeWin({
          win: 3,
          t_sec: 15,
          vram_local_mb: 5950,
          vram_budget_mb: 6500,
          vram_spill_mb: 430,
          hitches_25ms: 50,
          dlss_passes: 180,
          tsr_passes: 5,
          mem_patches: 0,
          vucas_reads: 5000,
          vucas_bytes: 1800 * MB,
        }),
      ),
    ].join("\n");

    const liveStream = {
      url: "http://127.0.0.1:8088/stats",
      reachable: true,
      requests: 1000,
      rawReadGb: 70,
      originFetchedMb: 250,
      originMbPerSec: 1.5,
      cacheHitPct: 99.5,
      ramHitPct: 30,
      diskHitPct: 69.5,
      cacheUsedMb: 2800,
      cacheCapacityMb: 3072,
      corruptRejects: 0,
      readAmpX: 25.6,
    };
    const summary = summarizeRun("live-session", "live", "live.jsonl", 1000, jsonl, liveStream)!;
    const codes = summary.anomalies.map((a) => a.code);
    expect(codes).toContain("THRASH");
    expect(codes).toContain("VRAM_SPILL");
    expect(codes).toContain("VRAM_PRESSURE");
    expect(codes).toContain("TSR_FALLBACK");
    expect(codes).toContain("HITCHES");
    expect(codes).toContain("MEM_PATCHES_OFF");
    expect(codes).toContain("READ_AMP");
    expect(detectAnomalies(summary, liveStream).length).toBeGreaterThanOrEqual(7);
  });

  test("computeDiff computes exact delta, % change, and speedup factor for higher/lower metrics", () => {
    const baseText = [
      JSON.stringify(makeWin({ win: 2, t_sec: 10, mean_fps: 46.85, gpu_ms: 20.37, vram_local_mb: 5900 })),
      JSON.stringify(makeWin({ win: 3, t_sec: 15, mean_fps: 46.85, gpu_ms: 20.37, vram_local_mb: 5900 })),
    ].join("\n");
    const nowText = [
      JSON.stringify(makeWin({ win: 2, t_sec: 10, mean_fps: 57.13, gpu_ms: 16.29, vram_local_mb: 5642 })),
      JSON.stringify(makeWin({ win: 3, t_sec: 15, mean_fps: 57.13, gpu_ms: 16.29, vram_local_mb: 5642 })),
    ].join("\n");

    const base = summarizeRun("stock", "proof", "stock.jsonl", 1, baseText)!;
    const now = summarizeRun("phase4a", "proof", "p4a.jsonl", 2, nowText)!;
    const diff = computeDiff(base, now);

    const fps = diff.metrics.find((m) => m.key === "meanFps")!;
    expect(fps.improved).toBe(true);
    expect(fps.pctChange).toBeCloseTo(21.9, 1);
    expect(fps.speedupX).toBeCloseTo(1.22, 2);

    const gpu = diff.metrics.find((m) => m.key === "gpuMs")!;
    expect(gpu.improved).toBe(true);
    expect(gpu.pctChange).toBeCloseTo(-20.0, 1);
    expect(gpu.speedupX).toBeCloseTo(1.25, 2);

    const plain = formatPlainReport(
      { timestamp: "2026-12-09T00:00:00Z", runs: [base, now], diff, liveStream: null, rvaCache: {} },
      now,
    );
    expect(plain).toContain("Perf Diff: stock -> phase4a");
    expect(plain).toContain("Hot CPU Leaf Functions");
    expect(plain).toContain("0x04c2772f");
  });

  test("normalizeRva, aggregateLeaves, and parseCliArgs handle edge cases cleanly", () => {
    expect(normalizeRva("0x4C2772f")).toBe("0x04c2772f");
    const leaves = aggregateLeaves(
      [
        makeWin({ top_leaf: [{ rva: "0x174f796", n: 50, pct: 50 }, { rva: "0x4c2772f", n: 20, pct: 20 }] }),
        makeWin({ top_leaf: [{ rva: "0x0174f796", n: 70, pct: 70 }] }),
      ],
      "top_leaf",
      2,
    );
    expect(leaves[0].rva).toBe("0x0174f796");
    expect(leaves[0].samples).toBe(120);
    expect(leaves[0].pct).toBe(60);

    const cli = parseCliArgs(["--latest", "--diff", "--live", "--json", "--baseline", "stock"]);
    expect(cli.latest).toBe(true);
    expect(cli.diff).toBe(true);
    expect(cli.live).toBe(true);
    expect(cli.json).toBe(true);
    expect(cli.baseline).toBe("stock");
  });
});

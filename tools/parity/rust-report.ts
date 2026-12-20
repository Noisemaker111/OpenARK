import type { ParityVerdict } from "./diff.ts";
import type { Boot, Resources } from "./ledger.ts";
import type { PhaseSummary, ProbeRun } from "./probe.ts";
import { BASELINE_REPLAY_HEADER } from "./rust-baseline.ts";
import {
  DEFAULT_RUST_PARITY_HOST,
  type ParityRunPlan,
  r1,
  type RustMeasureParsed,
  type SideReportMetrics,
  type StockVsRustReport,
  type WorldComparisonRow,
} from "./rust-engine.ts";

/** Formats a clean side-by-side human-readable Stock C++ vs Native Rust comparison table. */
export function formatStockVsRustReport(rep: Omit<StockVsRustReport, "table">): string {
  const fmt = (v: number | null | undefined, digits = 1, unit = "") =>
    v === null || v === undefined || !Number.isFinite(v) ? "-" : `${Math.abs(v) >= 1000 ? Math.round(v) : Number(v.toFixed(digits))}${unit}`;
  const fmtDelta = (a: number | null | undefined, b: number | null | undefined, digits = 1, unit = "") => {
    if (a === null || a === undefined || b === null || b === undefined || !Number.isFinite(a) || !Number.isFinite(b)) return "-";
    const d = b - a;
    const sign = d > 0 ? "+" : "";
    const ratio = a !== 0 ? ` (${(b / a).toFixed(2)}x)` : "";
    return `${sign}${Number(d.toFixed(digits))}${unit}${ratio}`;
  };

  const row = (label: string, a: string, b: string, note: string) =>
    `${label.padEnd(26)} ${a.padStart(14)}  ${b.padStart(14)}  ${note}`;

  const a = rep.side_a;
  const b = rep.side_b;
  const lines: string[] = [
    ...(rep.mode === "baseline-replay" ? [BASELINE_REPLAY_HEADER] : []),
    `=== Stock C++ ShooterGameServer (A) vs Native Rust ark-server (B) ===`,
    `run=${rep.run_id}  host=${rep.host}  map=${rep.map}  mods=${rep.active_mods || "none"}${rep.freeze_wild ? "  freeze_wild=true" : ""}  window=${rep.seconds.empty}s empty + ${rep.seconds.route}s route  seed=${rep.seed}`,
    `commit=${rep.commit}  save_sha256=${rep.save_sha256.slice(0, 16)}  rust_bin=${rep.rust_binary_sha256.slice(0, 16)} (${(rep.rust_binary_bytes / 1_048_576).toFixed(2)} MiB, ${rep.rust_build_place})`,
    `verdict=${rep.verdict.status}  (failed=${rep.verdict.failed_count}/${rep.verdict.total_metrics}, problems=${rep.verdict.problems.length})`,
    "",
    row("Resource / Performance", "Side A (C++)", "Side B (Rust)", "Delta / Ratio"),
    "-".repeat(78),
    row("CPU pin", a.cpu_pin ?? "-", b.cpu_pin ?? "-", "disjoint cores"),
    row("Boot time", fmt(a.boot_ms !== null ? a.boot_ms / 1000 : null, 2, " s"), fmt(b.boot_ms !== null ? b.boot_ms / 1000 : null, 2, " s"), fmtDelta(a.boot_ms !== null ? a.boot_ms / 1000 : null, b.boot_ms !== null ? b.boot_ms / 1000 : null, 2, " s")),
    row("Boot CPU", fmt(a.boot_cpu_s, 1, " s"), fmt(b.boot_cpu_s, 1, " s"), fmtDelta(a.boot_cpu_s, b.boot_cpu_s, 1, " s")),
    row("CPU % (empty)", fmt(a.cpu_pct_empty, 1, "%"), fmt(b.cpu_pct_empty, 1, "%"), fmtDelta(a.cpu_pct_empty, b.cpu_pct_empty, 1, "%")),
    row("CPU % (route)", fmt(a.cpu_pct_route, 1, "%"), fmt(b.cpu_pct_route, 1, "%"), fmtDelta(a.cpu_pct_route, b.cpu_pct_route, 1, "%")),
    row("CPU-s (empty)", fmt(a.cpu_s_empty, 1, " s"), fmt(b.cpu_s_empty, 1, " s"), fmtDelta(a.cpu_s_empty, b.cpu_s_empty, 1, " s")),
    row("CPU-s (route)", fmt(a.cpu_s_route, 1, " s"), fmt(b.cpu_s_route, 1, " s"), fmtDelta(a.cpu_s_route, b.cpu_s_route, 1, " s")),
    row("RSS steady", fmt(a.rss_mb, 0, " MB"), fmt(b.rss_mb, 0, " MB"), fmtDelta(a.rss_mb, b.rss_mb, 0, " MB")),
    row("RSS peak (VmHWM)", fmt(a.rss_peak_mb, 0, " MB"), fmt(b.rss_peak_mb, 0, " MB"), fmtDelta(a.rss_peak_mb, b.rss_peak_mb, 0, " MB")),
    row("PSS", fmt(a.pss_mb, 0, " MB"), fmt(b.pss_mb, 0, " MB"), fmtDelta(a.pss_mb, b.pss_mb, 0, " MB")),
    row("Tick FPS (empty)", fmt(a.fps_empty, 1), fmt(b.fps_empty, 1), fmtDelta(a.fps_empty, b.fps_empty, 1)),
    row("Tick FPS (route)", fmt(a.fps_route, 1), fmt(b.fps_route, 1), fmtDelta(a.fps_route, b.fps_route, 1)),
    row("Tick mean / p95 (ms)", fmt(a.tick_mean_ms, 2, " ms"), `${fmt(b.tick_mean_ms, 3)} / ${fmt(b.tick_p95_ms, 3)} ms`, b.tick_p99_ms !== null ? `p99=${b.tick_p99_ms.toFixed(3)}ms` : ""),
    row("Save bytes (.ark)", fmt(a.save_bytes, 0, " B"), fmt(b.save_bytes, 0, " B"), fmtDelta(a.save_bytes, b.save_bytes, 0, " B")),
    "",
    row("World Parity (diff.ts)", "Side A (C++)", "Side B (Rust)", "Status / Delta"),
    "-".repeat(78),
  ];

  for (const p of rep.verdict.problems) {
    lines.push(`INVALID  ${p}`);
  }
  for (const w of rep.world) {
    const tag = w.ok === null ? "info" : w.ok ? "ok  " : "FAIL";
    const label = `${tag} ${w.phase.padEnd(5)} ${w.metric}`;
    const dStr = w.delta !== null ? `${w.delta >= 0 ? "+" : ""}${Math.abs(w.delta) >= 100 ? Math.round(w.delta) : w.delta.toFixed(3)}` : "-";
    const note = w.ok === false && w.why ? `delta=${dStr}  ${w.why}` : `delta=${dStr}`;
    lines.push(row(label, fmt(w.a, 3), fmt(w.b, 3), note));
  }
  if (rep.rust_boot_diag && Object.keys(rep.rust_boot_diag).length > 0) {
    lines.push("");
    lines.push("Rust Boot Diagnostics (ark-server-diag/v1):");
    for (const [phase, detail] of Object.entries(rep.rust_boot_diag)) {
      lines.push(`  ${phase.padEnd(18)} ${detail}`);
    }
  }
  lines.push("");
  lines.push(rep.verdict.pass ? "PASS: native Rust ark-server matches stock C++ world parity" : `${rep.verdict.status}: ${rep.verdict.problems.length} problem(s), ${rep.verdict.failed_count} divergent metric(s)`);
  return lines.join("\n");
}

/** Extracts key boot phase detail strings from `ark-server-diag/v1` JSONL. */
export function parseRustBootDiag(diagJsonl: string): Record<string, string> {
  const want = new Set(["mount_vfs", "stack_pgd", "load_save_world", "hydrate_gameplay", "load_physics_nav", "bind_bpvm"]);
  const out: Record<string, string> = {};
  for (const line of diagJsonl.split(/\r?\n/)) {
    const t = line.trim();
    if (!t.startsWith("{")) continue;
    try {
      const obj = JSON.parse(t) as { event?: string; name?: string; detail?: string };
      if (obj.event === "phase" && obj.name && want.has(obj.name) && typeof obj.detail === "string") {
        out[obj.name] = obj.detail;
      }
    } catch {}
  }
  return out;
}

/** Builds a complete `StockVsRustReport` from Side A + Side B probe/resource captures and `diff.ts` verdict. */
export function buildStockVsRustReport(input: {
  plan: ParityRunPlan;
  saveSha256: string;
  activeMods?: string;
  probeA: ProbeRun;
  probeB: ProbeRun;
  verdict: ParityVerdict;
  resA: Resources;
  bootA?: Boot;
  peakRssA: number | null;
  saveBytesA: number | null;
  resB: Resources;
  bootB: Boot;
  peakRssB: number | null;
  totalCpuB: number | null;
  rustParsed: RustMeasureParsed;
}): StockVsRustReport {
  const { plan, verdict: v, resA, resB, bootA, bootB, rustParsed } = input;
  const rust = plan.rust!;
  const pEmpty = v.phases.empty;
  const pRoute = v.phases.route;

  const sideA: SideReportMetrics = {
    engine: "cpp-stock",
    cpu_pin: resA.cpu_pin ?? null,
    boot_ms: bootA?.secs != null ? Math.round(bootA.secs * 1000) : null,
    boot_cpu_s: bootA?.cpu_s ?? null,
    cpu_pct_empty: resA.cpu_pct_empty,
    cpu_pct_route: resA.cpu_pct_route,
    cpu_s_empty: resA.cpu_s_empty ?? null,
    cpu_s_route: resA.cpu_s_route ?? null,
    cpu_s_total:
      bootA && resA.cpu_s_empty != null && resA.cpu_s_route != null
        ? r1(bootA.cpu_s + resA.cpu_s_empty + resA.cpu_s_route)
        : null,
    cpu_psi_some_pct_empty: resA.cpu_psi_some_pct_empty ?? null,
    cpu_psi_some_pct_route: resA.cpu_psi_some_pct_route ?? null,
    rss_mb: resA.rss_mb,
    rss_peak_mb: input.peakRssA ?? resA.rss_mb,
    pss_mb: resA.pss_mb,
    fps_empty: pEmpty ? r1(pEmpty.a.fps) : null,
    fps_route: pRoute ? r1(pRoute.a.fps) : null,
    tick_mean_ms: pRoute && pRoute.a.fps > 0 ? Number((1000 / pRoute.a.fps).toFixed(2)) : null,
    tick_p95_ms: null,
    tick_p99_ms: null,
    tick_max_ms: null,
    save_bytes: input.saveBytesA,
    save_mb: input.saveBytesA !== null ? Number((input.saveBytesA / 1_048_576).toFixed(2)) : resA.save_mb,
  };

  const sideB: SideReportMetrics = {
    engine: "rust-ark-server",
    cpu_pin: resB.cpu_pin ?? null,
    boot_ms: rustParsed.summary.cold_boot_ms ?? (bootB.secs != null ? Math.round(bootB.secs * 1000) : null),
    boot_cpu_s: bootB.cpu_s,
    cpu_pct_empty: resB.cpu_pct_empty,
    cpu_pct_route: resB.cpu_pct_route,
    cpu_s_empty: resB.cpu_s_empty ?? null,
    cpu_s_route: resB.cpu_s_route ?? null,
    cpu_s_total: input.totalCpuB,
    cpu_psi_some_pct_empty: resB.cpu_psi_some_pct_empty ?? null,
    cpu_psi_some_pct_route: resB.cpu_psi_some_pct_route ?? null,
    rss_mb: resB.rss_mb,
    rss_peak_mb: input.peakRssB ?? resB.rss_mb,
    pss_mb: resB.pss_mb,
    fps_empty: pEmpty ? r1(pEmpty.b.fps) : null,
    fps_route: pRoute ? r1(pRoute.b.fps) : null,
    tick_mean_ms: rustParsed.summary.tick_mean_ms,
    tick_p95_ms: rustParsed.summary.tick_p95_ms,
    tick_p99_ms: rustParsed.summary.tick_p99_ms,
    tick_max_ms: rustParsed.summary.tick_max_ms,
    save_bytes: rustParsed.saveBytes,
    save_mb: rustParsed.saveBytes !== null ? Number((rustParsed.saveBytes / 1_048_576).toFixed(2)) : resB.save_mb,
  };

  const world: WorldComparisonRow[] = v.metrics.map((m) => ({
    metric: m.metric,
    phase: m.phase as "empty" | "route",
    a: m.a,
    b: m.b,
    delta: m.b - m.a,
    ok: m.ok,
    why: m.why,
  }));
  const addInfo = (metric: string, pa: PhaseSummary | undefined, pb: PhaseSummary | undefined, get: (s: PhaseSummary) => number) => {
    if (!pa || !pb) return;
    const va = get(pa);
    const vb = get(pb);
    world.push({ metric, phase: "info", a: va, b: vb, delta: vb - va, ok: null });
  };
  addInfo("moved_dino_s", pRoute?.a, pRoute?.b, (s) => s.moving_total);
  addInfo("near_moved_dino_s", pRoute?.a, pRoute?.b, (s) => s.near_moving_total);

  const failed = v.metrics.filter((m) => !m.ok);
  const status: "PASS" | "FAIL" | "INVALID" = v.problems.length ? "INVALID" : v.pass ? "PASS" : "FAIL";
  const bootDiag = parseRustBootDiag(rustParsed.diagJsonl);
  const base: Omit<StockVsRustReport, "table"> = {
    schema: 1,
    run_id: plan.id,
    at: new Date().toISOString(),
    commit: plan.commit,
    host: rust.host ?? DEFAULT_RUST_PARITY_HOST,
    map: plan.map,
    ...(input.activeMods !== undefined ? { active_mods: input.activeMods } : {}),
    ...(plan.cases[0]?.b.freeze_wild ? { freeze_wild: true } : {}),
    save_sha256: input.saveSha256,
    seconds: { empty: plan.empty, route: plan.route },
    seed: plan.seed,
    rust_binary_sha256: rust.sha256,
    rust_binary_bytes: rust.size_bytes,
    rust_build_place: rust.place,
    arkfix_sha256: plan.build.hashes.arkfix,
    livemods_sha256: plan.build.hashes.livemods,
    side_a: sideA,
    side_b: sideB,
    ...(Object.keys(bootDiag).length > 0 ? { rust_boot_diag: bootDiag } : {}),
    world,
    verdict: {
      status,
      pass: v.pass,
      problems: v.problems,
      failed_count: failed.length,
      total_metrics: v.metrics.length,
      failed,
      metrics: v.metrics,
    },
  };
  return { ...base, table: formatStockVsRustReport(base) };
}

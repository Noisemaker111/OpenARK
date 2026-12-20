import { TOLERANCE } from "./diff.ts";
import { explain, type ExplainedGroup, type ExplainedMetric } from "./explain.ts";
import type { StockVsRustReport } from "./rust-engine.ts";

function behaviorGroups(groups: ExplainedGroup[]) {
  const batches: { owners: string[]; metrics: ExplainedMetric[] }[] = [];
  for (const group of groups) {
    const overlapping = batches.filter(batch => batch.owners.some(owner => group.owners.includes(owner)));
    const merged = {
      owners: [...new Set([...group.owners, ...overlapping.flatMap(batch => batch.owners)])],
      metrics: [...group.metrics, ...overlapping.flatMap(batch => batch.metrics)],
    };
    for (const batch of overlapping) batches.splice(batches.indexOf(batch), 1);
    batches.push(merged);
  }
  return batches;
}

/** Plan from the measured verdict only. Display rows also include informational
 * metrics, and re-parsing a text table loses the run's completion status. */
export function planReplay(text: string, file: string) {
  const blocked = (reason: string) => ({ state: "blocked", next: reason, tasks: [] });
  let report: StockVsRustReport;
  try { report = JSON.parse(text); }
  catch { return blocked("The JSON report is incomplete or malformed."); }
  const v = report?.verdict;
  if (report?.schema !== 1 || !report.run_id || !report.map || !report.commit ||
      report.side_a?.engine !== "cpp-stock" || report.side_b?.engine !== "rust-ark-server" ||
      !Array.isArray(v?.problems) || !Array.isArray(v.metrics)) {
    return blocked("Provide one complete stock-vs-Rust JSON report with run, map and revision.");
  }
  if (v.status === "INVALID" || v.problems.length) {
    return blocked("Fix the shared measurement before investigating gameplay. " + (v.problems.join(" | ") || "Invalid run."));
  }
  const failed = v.metrics.filter((m) => m?.ok === false).length;
  if (new Set(v.metrics.map((m) => [m?.phase, m?.metric].join("/"))).size !== v.metrics.length ||
      !v.metrics.length || v.metrics.length !== v.total_metrics || failed !== v.failed_count ||
      v.pass !== (failed === 0) || v.status !== (failed ? "FAIL" : "PASS") ||
      v.metrics.some((m) => !m || typeof m.ok !== "boolean" ||
        !["empty", "route"].includes(m.phase) || !Object.hasOwn(TOLERANCE, m.metric) ||
        !Number.isFinite(m.a) || !Number.isFinite(m.b))) {
    return blocked("Reconcile the missing or inconsistent world metrics with the original run.");
  }
  if (!failed) return { state: "clear", next: "All recorded world metrics matched within tolerance. Live play remains separate.", tasks: [] };

  const { groups } = explain({ metrics: v.metrics, problems: [] });
  const all = groups.flatMap(group => group.metrics);
  const run = [report.run_id, report.map].join("/");
  const probe = (id: string, metrics: ExplainedMetric[], goal: string, scope: string, proof: string) => ({
    id: run + "/" + id,
    role: "research",
    task: [
      "Goal: " + goal,
      `Inputs: Run ${run}, revision ${report.commit}. ` +
        metrics.map(m => `${m.phase} ${m.metric}, stock ${m.a}, Rust ${m.b}, allowed ±${m.band}`).join(" | "),
      "Ownership: " + scope + " Read only. No edits, builds, rigs or live runs.",
      "Proof: " + proof + " Cite a source location or trace row and a counterexample.",
      "Stop: Return a shared cause or the remaining distinct blockers. Use the saved evidence.",
    ].join("\n"),
  });
  const tasks = [
    probe("measurement", all, "Check shared sampling, denominator and identity assumptions across the failing metrics.",
      "Comparison and probe code in tools/parity/probe.ts, tools/parity/diff.ts and games/evolved/ark-handover/src/parity_probe.rs.",
      "Show which samples and entities enter each side's calculation."),
    ...behaviorGroups(groups).map(({ owners, metrics }) => {
      const { phase, metric } = metrics[0]!;
      return probe(phase + "/" + metric + "/behavior", metrics,
        "Find the state changes that account for these failures and identify which failures share a cause.",
        "Trace simulation from " + owners.join(", ") + ".",
        "Give the smallest deterministic regression for each independent cause.");
    }),
  ];
  return {
    state: "investigate", sourceReport: file, failedMetrics: failed, groups, tasks,
    next: "Reconcile shared input problems and overlapping causes. Replay all metrics on the same save, seed and route after integration.",
  };
}

import { TOLERANCE } from "./diff.ts";
import { explain } from "./explain.ts";
import type { StockVsRustReport } from "./rust-engine.ts";

/** Plan from the measured verdict only. Display rows also include informational
 * metrics, and re-parsing a text table loses the run's completion status. */
export function planReplay(text: string, file: string) {
  const blocked = (reason: string) => ({ state: "blocked", lead: reason, tasks: [] });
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
    return blocked("Fix the shared measurement before investigating gameplay. " + (v.problems[0] ?? "Invalid run."));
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
  if (!failed) return { state: "clear", lead: "No divergent world metrics in this report. Live play remains separate.", tasks: [] };

  // Pick one discrepancy before fanning out. Several downstream metrics can
  // describe the same root cause. Replan from the next integrated measurement.
  const m = explain({ metrics: v.metrics, problems: [] }).groups[0]!.metrics[0]!;
  const id = [report.run_id, report.map, m.phase, m.metric].join("/");
  const inputs = `Use the inline measurement and source only (run ${report.run_id}, ${report.map}, revision ${report.commit}); ${m.phase} ${m.metric}, stock ${m.a}, Rust ${m.b}, allowed ±${m.band}.`;
  const probe = (key: string, goal: string, scope: string, proof: string) => ({
    id: id + "/" + key,
    role: "research",
    task: [
      "Goal: " + goal,
      "Inputs: " + inputs,
      "Ownership: " + scope + " Read only. No edits, builds, rigs or live runs.",
      "Proof: " + proof + " Cite the source location or trace row and one observation that would disprove your conclusion.",
      "Stop: Return one finding or blocker in at most 120 words, including proof and uncertainty. Stop before a second hypothesis, changing scope or rerunning the game.",
    ].join("\n"),
  });
  const tasks = [
    probe("measurement", `Can the sampling window or denominator explain the ${m.metric} gap?`,
      "Only tools/parity/probe.ts and tools/parity/diff.ts.",
      "Show the calculation and which samples are included on both sides."),
    probe("behavior", `Which state transition can change ${m.metric} in the observed direction?`,
      "Only the simulation path starting in " + m.owners.join(", ") + ".",
      "Trace one branch and give the smallest deterministic regression case."),
  ];
  if (m.metric === "wild_spawns_per_min") {
    tasks.push(probe("identity", "Can disappearance and replacement in a single sample hide births?",
      "Only entity identity accounting in games/evolved/ark-handover/src/parity_probe.rs.",
      "Work through a lost and replaced dinosaur with unchanged population. Show both counters."));
  }
  return {
    state: "investigate", sourceReport: file, focus: id, remainingFailures: failed - 1, tasks,
    lead: "Reconcile evidence first. Assign one writer per fix. Verify the regression, then replay the integrated build once against the same save, seed and route. Check every metric before replanning.",
  };
}

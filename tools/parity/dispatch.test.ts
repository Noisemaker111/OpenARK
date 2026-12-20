import { expect, test } from "bun:test";
import { planReplay } from "./dispatch.ts";
import { parseExplainArgs } from "./parity.ts";

function replay() {
  return {
    schema: 1, run_id: "ez2y40", map: "TheIsland", commit: "e68272bc",
    side_a: { engine: "cpp-stock" }, side_b: { engine: "rust-ark-server" },
    verdict: {
      status: "FAIL", pass: false, problems: [] as string[], failed_count: 1, total_metrics: 1,
      metrics: [{ phase: "route", metric: "wild_spawns_per_min", a: 7.45, b: 4.36, ok: false }],
    },
  };
}

test("the Island spawn failure yields separate, reusable read-only contracts", () => {
  expect(parseExplainArgs(["case.json", "--plan"]).plan).toBe(true);
  expect(() => parseExplainArgs(["case.json", "--plan", "--diag", "diag"])).toThrow();
  const report = replay();
  const plan = planReplay(JSON.stringify(report), "case.json");
  expect(plan.state).toBe("investigate");
  expect(new Set(plan.tasks.map((t) => t.id)).size).toBe(2);
  for (const { task } of plan.tasks) {
    expect(task.split("\n").map((line) => line.split(":")[0])).toEqual(["Goal", "Inputs", "Ownership", "Proof", "Stop"]);
    expect(task).toContain("stock 7.45, Rust 4.36");
    expect(task).toContain("No edits, builds, rigs or live runs");
    expect(task).toContain("e68272bc");
    expect(task).not.toContain("case.json");
  }
  report.verdict.metrics.push({ phase: "route", metric: "dinos_end", a: 100, b: 0, ok: false });
  report.verdict.failed_count++;
  report.verdict.total_metrics++;
  const next = planReplay(JSON.stringify(report), "case.json");
  expect(next).toMatchObject({ failedMetrics: 2 });
  expect(next.tasks).toHaveLength(3);
  expect(next.tasks[0]!.task).toContain("dinos_end");
  expect(next.tasks[0]!.task).toContain("wild_spawns_per_min");
});

test("a shared owner combines behavior work without hiding failures", () => {
  const report = replay();
  report.verdict.metrics.push(
    { phase: "empty", metric: "structures_end", a: 20, b: 8, ok: false },
    { phase: "route", metric: "dinos_end", a: 100, b: 12, ok: false },
    { phase: "route", metric: "crate_fall_rate", a: 4, b: 0, ok: false },
  );
  report.verdict.failed_count = report.verdict.total_metrics = 4;
  const plan = planReplay(JSON.stringify(report), "case.json");
  expect(plan).toMatchObject({ failedMetrics: 4 });
  expect(plan.tasks).toHaveLength(3);
  const combined = plan.tasks.find(task => task.id.endsWith("/behavior") && task.task.includes("structures_end"))!;
  expect(combined.task).toContain("dinos_end");
  expect(combined.task).toContain("wild_spawns_per_min");
  expect(combined.task).not.toContain("crate_fall_rate");
});

test("a clean measurement assigns no work", () => {
  const report = replay();
  Object.assign(report.verdict, { pass: true, status: "PASS", failed_count: 0 });
  Object.assign(report.verdict.metrics[0]!, { b: 7.45, ok: true });
  expect(planReplay(JSON.stringify(report), "case.json")).toMatchObject({ state: "clear", tasks: [] });
});

test("blocked evidence cannot fan out into gameplay assignments", () => {
  const report = replay();
  const v = report.verdict;
  for (const changes of [
    { status: "INVALID" }, { problems: ["Rust completed 40 of 9000 ticks"] },
    { metrics: [] }, { metrics: [null] }, { total_metrics: 31 }, { failed_count: 0 },
    { metrics: [...v.metrics, ...v.metrics], total_metrics: 2, failed_count: 2 },
  ]) {
    const text = JSON.stringify({ ...report, verdict: { ...v, ...changes } });
    expect(planReplay(text, "case.json")).toMatchObject({ state: "blocked", tasks: [] });
  }
  for (const text of ["{", "{}", "null", "FAIL route"]) {
    expect(planReplay(text, "case.json").state).toBe("blocked");
  }
});

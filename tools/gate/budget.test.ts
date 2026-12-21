// Adding a mod takes 10 minutes from the request to landed (Jon, Dec 21). gate/budget.ts reads real land runs.
import { describe, expect, test } from "bun:test";
import { BUDGET_S, loopRuns, TOTAL_S } from "./budget.ts";

const ev = (run: string, stage: string, event: string, at: string, extra: object = {}) => ({ run, stage, event, at, ...extra });

describe("add-a-mod budget", () => {
  test("the stage budgets sum to 10 minutes", () => {
    expect(TOTAL_S).toBe(600);
    expect(BUDGET_S.work + BUDGET_S.queue + BUDGET_S.gate + BUDGET_S.push).toBe(600);
  });

  test("a batched land within budget, and the Dec 21 03:57 land (32 min gate, red) over it", () => {
    const events = [
      ev("A", "prepare", "start", "2026-12-21T05:00:05Z"),
      ev("A", "check", "start", "2026-12-21T05:00:10Z"),
      ev("A", "check", "end", "2026-12-21T05:02:40Z", { ms: 150_000, ok: true }),
      ev("A", "push", "start", "2026-12-21T05:02:41Z"),
      ev("A", "land", "result", "2026-12-21T05:02:55Z", { ok: true, batch: { landed: ["s1", "s2"], dropped: [] } }),
      ev("B", "prepare", "start", "2026-12-21T03:57:47Z"),
      ev("B", "check", "start", "2026-12-21T03:58:37Z"),
      ev("B", "check", "end", "2026-12-21T04:30:40Z", { ms: 1_922_839, ok: false }),
      ev("B", "land", "result", "2026-12-21T04:30:40Z", { ok: false, batch: { landed: [], dropped: [], failed: ["s3"] } }),
    ];
    const queues = new Map([
      ["A", [{ sha: "s1", at: "2026-12-21T05:00:00Z" }, { sha: "s2", at: "2026-12-21T04:59:50Z" }]],
      ["B", [{ sha: "s3", at: "2026-12-21T03:57:43Z" }]],
    ]);
    const requests = new Map([["s1", "2026-12-21T04:55:00Z"], ["s3", "2026-12-21T03:20:00Z"]]);
    const [a1, a2, b] = loopRuns(events, queues, requests);
    expect(a1).toMatchObject({ sha: "s1", ok: true, over: [] });
    expect(a1!.s).toMatchObject({ work: 300, queue: 10, gate: 150, push: 15 });
    expect(a1!.totalS).toBe(475);
    expect(a2!.s.work).toBeUndefined(); // no request time: work is not guessed
    expect(a2!.over).toEqual([]);
    expect(b!.over.map((o) => o.stage).sort()).toEqual(["gate", "queue", "red", "total", "work"]);
  });
});

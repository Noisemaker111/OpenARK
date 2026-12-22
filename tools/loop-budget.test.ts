import { describe, expect, test } from "bun:test";
import { checkStaticInvariants, evaluateBudget, LOOP_BUDGETS_MS } from "./loop-budget.ts";

describe("openark loop-budget regression gate", () => {
  test("static invariants verify multi-platform dev-check coverage and door windows-client workspace isolation", () => {
    const rows = checkStaticInvariants();
    expect(rows.length).toBe(2);
    for (const r of rows) expect(r.ok).toBe(true);
  });

  test("evaluateBudget fails closed when latency exceeds budget or command fails", () => {
    expect(evaluateBudget("mod-ui-warm", 320, LOOP_BUDGETS_MS.modUiWarm, true, "ok").ok).toBe(true);
    const slow = evaluateBudget("mod-ui-warm", 2_500, LOOP_BUDGETS_MS.modUiWarm, true, "ok");
    expect(slow.ok).toBe(false);
    expect(slow.note).toContain("2500 ms > 1500 ms budget");
    const broken = evaluateBudget("mod-ui-warm", 100, LOOP_BUDGETS_MS.modUiWarm, false, "exit 1");
    expect(broken.ok).toBe(false);
    expect(broken.note).toContain("FAILED");
  });
});

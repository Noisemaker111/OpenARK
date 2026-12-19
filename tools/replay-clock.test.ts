import { describe, expect, test } from "bun:test";
import { replayClock } from "./replay-clock.ts";

const rpc = (t_ms: unknown, name: string, extra: Record<string, unknown> = {}) => ({
  t_ms, dir: "C2S", kind: "rpc", name, actor: "Pawn", target: "Pawn/MoveComp", class: "MoveComp", guid: 1, ...extra,
});
const trace = (times: number[], names: string[], extra: Record<string, unknown> = {}) =>
  names.map((name, i) => rpc(times[i], name, extra));

describe("replayClock", () => {
  test("normalises different epoch bases and reports zero drift for identical timing", () => {
    const stock = trace([10_000, 10_100, 10_250], ["A", "B", "C"]);
    const rust = trace([5_000_000, 5_000_100, 5_000_250], ["A", "B", "C"], { guid: 99, ch_index: 7 });
    const r = replayClock(stock, rust);
    expect(r.timing.pairCount).toBe(3);
    expect(r.pairs.map((p) => p.deltaMs)).toEqual([0, 0, 0]);
    expect(r.timing.delta).toMatchObject({ firstMs: 0, lastMs: 0, minMs: 0, maxMs: 0, rangeMs: 0, firstNonZeroPairIndex: null });
    expect(r.timing.stockDurationMs).toBe(250);
    expect(r.timing.rustDurationMs).toBe(250);
    expect(r.timing.durationRatio).toBe(1);
    expect(r.timing.linearFit?.slope).toBeCloseTo(1, 10);
    expect(r.timing.linearFit?.interceptMs).toBeCloseTo(0, 10);
    expect(r.unmatchedStock).toEqual([]);
    expect(r.unmatchedRust).toEqual([]);
    expect(r.orderViolations).toEqual([]);
  });

  test("a mid-stream stall shows as a step in delta, not steady drift", () => {
    const stock = trace([0, 100, 200, 300], ["A", "B", "C", "D"]);
    const rust = trace([1_000, 1_100, 1_500, 1_600], ["A", "B", "C", "D"]);
    const r = replayClock(stock, rust);
    expect(r.pairs.map((p) => p.deltaMs)).toEqual([0, 0, 300, 300]);
    expect(r.timing.largestIncrease).toMatchObject({ pairIndex: 2, name: "C", deltaBeforeMs: 0, deltaAfterMs: 300, changeMs: 300 });
    expect(r.timing.largestDecrease?.changeMs).toBe(0);
    expect(r.timing.postLargestStepFit).toMatchObject({ fromPairIndex: 2 });
    expect(r.timing.postLargestStepFit?.slope).toBeCloseTo(1, 10);
    expect(r.timing.postLargestStepFit?.interceptMs).toBeCloseTo(300, 10);
    expect(r.timing.durationDiffMs).toBe(300);
  });

  test("uniform stretching shows as slope and duration ratio", () => {
    const stock = trace([0, 100, 200, 300], ["A", "B", "C", "D"]);
    const rust = trace([50, 250, 450, 650], ["A", "B", "C", "D"]);
    const r = replayClock(stock, rust);
    expect(r.pairs.map((p) => p.deltaMs)).toEqual([0, 100, 200, 300]);
    expect(r.timing.linearFit?.slope).toBeCloseTo(2, 10);
    expect(r.timing.durationRatio).toBe(2);
    expect(r.timing.delta?.lastMs).toBe(300);
  });

  test("missing and non-numeric timestamps are listed per side and excluded from timing", () => {
    const stock = [rpc(0, "A"), { dir: "C2S", kind: "rpc", name: "B", actor: "Pawn", target: "Pawn/MoveComp", class: "MoveComp" }, rpc("soon", "C")];
    const rust = [rpc(9_000, "A"), rpc(9_100, "B"), rpc(Number.NaN, "C"), { dir: "S2C", kind: "rpc", name: "Reply" }];
    const r = replayClock(stock, rust);
    expect(r.stock.missingTimestamps.map((m) => m.index)).toEqual([1, 2]);
    expect(r.stock.missingTimestamps[0]).toMatchObject({ dir: "C2S", kind: "rpc", name: "B" });
    expect(r.rust.missingTimestamps.map((m) => m.index)).toEqual([2, 3]);
    expect(r.untimedMatches).toEqual([
      { stockIndex: 1, rustIndex: 1, name: "B" },
      { stockIndex: 2, rustIndex: 2, name: "C" },
    ]);
    expect(r.pairs.map((p) => p.name)).toEqual(["A"]);
    expect(r.rust.c2sRpcCount).toBe(3);
    expect(r.timing.linearFit).toBeNull();
  });

  test("a decreasing timestamp is a reset; equal timestamps are not", () => {
    const stock = [
      { t_ms: 1_000, dir: "C2S", kind: "sns", name: "hello" },
      rpc(1_100, "A"),
      rpc(900, "B"),
      rpc(900, "C"),
      rpc(950, "D"),
    ];
    const rust = trace([0, 100, 200, 250], ["A", "B", "C", "D"]);
    const r = replayClock(stock, rust);
    expect(r.stock.resets).toEqual([{ index: 2, previousIndex: 1, previousTms: 1100, tMs: 900, deltaMs: -200 }]);
    expect(r.rust.resets).toEqual([]);
    expect(r.stock.firstTimestampMs).toBe(1000);
    expect(r.stock.lastTimestampMs).toBe(950);
  });

  test("extra RPCs on either side are unmatched, and later same-identity RPCs still match", () => {
    const stock = trace([0, 100, 200], ["A", "B", "C"]);
    const rust = trace([0, 50, 150, 250], ["A", "X", "B", "C"]);
    const r = replayClock(stock, rust);
    expect(r.unmatchedStock).toEqual([]);
    expect(r.unmatchedRust.map((u) => [u.name, u.reason])).toEqual([["X", "no counterpart"]]);
    expect(r.pairs.map((p) => p.name)).toEqual(["A", "B", "C"]);
    expect(r.pairs.map((p) => p.deltaMs)).toEqual([0, 50, 50]);
  });

  test("swapped RPC order is matched by identity and reported as an order violation", () => {
    const stock = trace([0, 100], ["A", "B"]);
    const rust = trace([0, 100], ["B", "A"]);
    const r = replayClock(stock, rust);
    expect(r.pairs.map((p) => [p.name, p.rustIndex])).toEqual([["A", 1], ["B", 0]]);
    expect(r.orderViolations).toEqual([{ stockIndex: 1, rustIndex: 0, previousStockIndex: 0, previousRustIndex: 1, name: "B" }]);
  });

  test("repeated RPCs match in occurrence order", () => {
    const stock = trace([0, 10, 20, 30], ["A", "A", "A", "A"]);
    const rust = trace([0, 10, 20], ["A", "A", "A"]);
    const r = replayClock(stock, rust);
    expect(r.pairs.map((p) => p.stockIndex)).toEqual([0, 1, 2]);
    expect(r.unmatchedStock.map((u) => u.index)).toEqual([3]);
  });

  test("unnamed C2S RPCs are unmatched instead of silently paired", () => {
    const stock = [rpc(0, "A"), { t_ms: 10, dir: "C2S", kind: "rpc", actor: "Pawn" }];
    const rust = trace([0, 10], ["A", "A"]);
    const r = replayClock(stock, rust);
    expect(r.unmatchedStock.map((u) => u.reason)).toEqual(["missing-name"]);
    expect(r.unmatchedRust.map((u) => u.reason)).toEqual(["no counterpart"]);
    expect(r.pairs.map((p) => p.name)).toEqual(["A"]);
  });

  test("empty and single-pair traces yield nulls, never NaN, and no verdict field", () => {
    const empty = replayClock([], []);
    expect(empty.anchor).toBeNull();
    expect(empty.timing).toMatchObject({ pairCount: 0, stockDurationMs: null, durationRatio: null, delta: null, largestIncrease: null, linearFit: null });
    const single = replayClock(trace([5], ["A"]), trace([9], ["A"]));
    expect(single.timing.pairCount).toBe(1);
    expect(single.timing.durationRatio).toBeNull();
    expect(single.timing.largestIncrease).toBeNull();
    expect("verdict" in single).toBe(false);
    expect("ok" in single).toBe(false);
    expect(() => replayClock(null as any, [])).toThrow(TypeError);
  });
});

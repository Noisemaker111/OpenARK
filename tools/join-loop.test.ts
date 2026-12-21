import { describe, expect, test } from "bun:test";
import { classifyJoin, parseJoinLoopArgs, summarize } from "./join-loop.ts";

const okReport = (joinS: number) => ({
  ok: true,
  steps: [
    { kind: "join", ok: true, data: { join_s: joinS, phase: "in_world" }, detail: "in_world" },
    { kind: "state", ok: true, data: { phase: "in_world" } },
  ],
});

describe("join-loop args", () => {
  test("defaults and flags", () => {
    const o = parseJoinLoopArgs(["--owner", "join-wedge", "--runs", "5", "--timeout-s=90", "--restart-each"]);
    expect(o.runs).toBe(5);
    expect(o.timeoutS).toBe(90);
    expect(o.restartEach).toBe(true);
    expect(o.owner).toBe("join-wedge");
  });
  test("owner required, bad values rejected", () => {
    expect(() => parseJoinLoopArgs([])).toThrow(/--owner/);
    expect(() => parseJoinLoopArgs(["--owner", "x", "--runs", "0"])).toThrow(/--runs/);
    expect(() => parseJoinLoopArgs(["--owner", "x", "--slot", "rig-9"])).toThrow(/--slot/);
  });
});

describe("classifyJoin", () => {
  test("in_world within threshold is ok", () => {
    const r = classifyJoin(1, okReport(8.5), "", 9, 200);
    expect(r).toMatchObject({ ok: true, wedge: false, kind: "ok", join_s: 8.5 });
  });
  test("slower than threshold is a wedge (slow)", () => {
    const r = classifyJoin(2, okReport(250), "", 251, 200);
    expect(r.wedge).toBe(true);
    expect(r.kind).toBe("slow");
  });
  test("failed report is a wedge (error) with the report error", () => {
    const r = classifyJoin(3, { ok: false, error: "join ended in loading", steps: [] }, "", 30, 200);
    expect(r).toMatchObject({ wedge: true, kind: "error" });
    expect(r.detail).toContain("loading");
  });
  test("missing report falls back to stderr text", () => {
    const r = classifyJoin(4, null, "game join timed out after 180s", 181, 200);
    expect(r.wedge).toBe(true);
    expect(r.detail).toContain("timed out");
  });
});

describe("summarize", () => {
  test("wedge rate k/N", () => {
    const mk = (wedge: boolean, run: number) => ({ run, ok: !wedge, wedge, kind: wedge ? "error" as const : "ok" as const, join_s: 1, phase: "in_world", detail: "" });
    expect(summarize([mk(false, 1), mk(true, 2), mk(false, 3)])).toEqual({ wedges: 1, runs: 3, rate: "1/3" });
    expect(summarize([]).rate).toBe("0/0");
  });
});

// diag-reports.test.ts — pure-core tests for tools/diag-reports.ts (no SSH).
import { describe, expect, test } from "bun:test";
import { filterReports, formatReports, parseArgs, parseJsonl, parseSince, type Stored } from "./diag-reports.ts";

const report = (received_at: number, kind: string, detail?: string): Stored => ({
  received_at,
  report: {
    schema: 1,
    source: kind === "server_restart" ? "server" : "client",
    install_id: "dr-0123456789abcdef",
    app_version: "v0.1.0",
    payload_version: 1014,
    mode: kind === "server_restart" ? "server" : "tiny",
    sent_at: received_at,
    events: [{ kind, at: received_at, map: "TheIsland", summary: `${kind} summary`, detail, frames: ["ShooterGame.exe+0x22a45f8 x9"] }],
  },
});

describe("parseSince", () => {
  test("durations and unix times", () => {
    expect(parseSince("24h", 100_000)).toBe(100_000 - 86_400);
    expect(parseSince("7d", 1_000_000)).toBe(1_000_000 - 7 * 86_400);
    expect(parseSince("90m", 10_000)).toBe(4600);
    expect(parseSince("1765000000", 5)).toBe(1_765_000_000);
    expect(() => parseSince("3w", 5)).toThrow();
    expect(() => parseSince("soon", 5)).toThrow();
  });
});

describe("parseArgs", () => {
  test("defaults to the last 24 h", () => {
    expect(parseArgs([], 200_000)).toEqual({ since: 200_000 - 86_400, crash: false, limit: 200, json: false, files: [] });
  });
  test("flags", () => {
    const o = parseArgs(["--since=7d", "--crash", "--limit", "5", "--json", "--file", "a.jsonl"], 1_000_000);
    expect(o).toEqual({ since: 1_000_000 - 7 * 86_400, crash: true, limit: 5, json: true, files: ["a.jsonl"] });
  });
  test("rejects unknown flags and bad limits", () => {
    expect(() => parseArgs(["--bogus"], 1)).toThrow(/unknown argument/);
    expect(() => parseArgs(["--limit", "0"], 1)).toThrow(/positive/);
    expect(() => parseArgs(["--since"], 1)).toThrow(/needs a value/);
  });
});

describe("filter + format", () => {
  const rows = [
    report(100, "hitches"),
    report(300, "crash"),
    report(200, "server_restart", "crash"),
    report(250, "server_restart", "unexpected"),
    report(50, "join_failure"),
  ];
  test("since, crash-only, newest first, limit", () => {
    expect(filterReports(rows, { since: 100, crash: false, limit: 10 }).map((r) => r.received_at)).toEqual([300, 250, 200, 100]);
    expect(filterReports(rows, { since: 0, crash: true, limit: 10 }).map((r) => r.received_at)).toEqual([300, 200]);
    expect(filterReports(rows, { since: 0, crash: false, limit: 2 }).map((r) => r.received_at)).toEqual([300, 250]);
  });
  test("jsonl parsing skips torn and foreign lines", () => {
    const text = `${JSON.stringify(rows[0])}\n{"received_at":1}\nnot json\n${JSON.stringify(rows[1])}\n{"received_at":`;
    expect(parseJsonl(text).map((r) => r.received_at)).toEqual([100, 300]);
  });
  test("text shows events, crash frames and a totals line", () => {
    const text = formatReports(filterReports(rows, { since: 0, crash: false, limit: 10 }));
    expect(text).toContain("client/tiny  dr-0123456789abcdef  app v0.1.0  payload v1014");
    expect(text).toContain("  crash          TheIsland    crash summary");
    expect(text).toContain("      ShooterGame.exe+0x22a45f8 x9");
    expect(text.split("\n").filter((l) => l.includes("ShooterGame.exe")).length).toBe(2);
    expect(text.trim().split("\n").at(-1)).toBe("5 report(s) from 1 install(s): server_restart 2, crash 1, hitches 1, join_failure 1");
    expect(formatReports([])).toBe("no diagnostics reports in that window");
  });
});

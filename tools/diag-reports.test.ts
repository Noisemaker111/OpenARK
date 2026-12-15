// diag-reports.test.ts — pure-core tests for tools/diag-reports.ts (no SSH).
import { describe, expect, test } from "bun:test";
import {
  buildTimeline,
  filterReports,
  formatReports,
  formatTimeline,
  parseArgs,
  parseJsonl,
  parseSince,
  type Stored,
} from "./diag-reports.ts";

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
    expect(parseArgs([], 200_000)).toEqual({
      since: 200_000 - 86_400,
      follow: false,
      crash: false,
      limit: 200,
      json: false,
      files: [],
    });
  });
  test("flags", () => {
    const o = parseArgs(
      ["--since=7d", "--install", "dr-0123456789abcdef", "--follow", "--crash", "--limit", "5", "--json", "--file", "a.jsonl"],
      1_000_000,
    );
    expect(o).toEqual({
      since: 1_000_000 - 7 * 86_400,
      install: "dr-0123456789abcdef",
      follow: true,
      crash: true,
      limit: 5,
      json: true,
      files: ["a.jsonl"],
    });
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
  test("install filter and chronological timeline merge app and game reports", () => {
    const appRow: Stored = {
      received_at: 105,
      report: {
        schema: 1,
        source: "client",
        install_id: "dr-aaaaaaaaaaaaaaaa",
        app_version: "v0.1.18",
        mode: "app",
        sent_at: 105,
        events: [
          { kind: "app_step", at: 100, summary: "Diagnostics enabled", detail: "switch_on" },
          { kind: "app_freeze", at: 103, summary: "UI thread blocked 2.4 s", stats: { blocked_ms: 2400 } },
        ],
      },
    };
    const gameRow: Stored = {
      received_at: 160,
      report: {
        schema: 1,
        source: "client",
        install_id: "dr-aaaaaaaaaaaaaaaa",
        app_version: "v0.1.18",
        payload_version: 1018,
        mode: "tiny",
        sent_at: 160,
        events: [
          { kind: "join_stage", at: 102, map: "TheIsland", summary: "loading_map", detail: "loading_map", stats: { elapsed_ms: 12000 } },
          { kind: "mods_progress", at: 101, map: "TheIsland", summary: "2/8 ready", detail: "progress", stats: { ready: 2, total: 8, mb: 140 } },
        ],
      },
    };
    const otherRow = report(150, "hitches");
    const filtered = filterReports([appRow, gameRow, otherRow], {
      since: 0,
      install: "dr-aaaaaaaaaaaaaaaa",
      crash: false,
      limit: 50,
    });
    expect(filtered.length).toBe(2);
    const tl = buildTimeline(filtered);
    expect(tl.map((e) => [e.at, e.event.kind])).toEqual([
      [100, "app_step"],
      [101, "mods_progress"],
      [102, "join_stage"],
      [103, "app_freeze"],
    ]);
    const text = formatTimeline(filtered, "dr-aaaaaaaaaaaaaaaa");
    expect(text).toContain("Timeline for dr-aaaaaaaaaaaaaaaa (app v0.1.18, payload v1018, 4 event(s) from 2 report(s))");
    expect(text).toContain("app_step");
    expect(text).toContain("[switch_on]");
    expect(text).toContain("blocked_ms=2400");
    expect(formatTimeline([], "dr-aaaaaaaaaaaaaaaa")).toBe("no diagnostics events for dr-aaaaaaaaaaaaaaaa in that window");
  });
});

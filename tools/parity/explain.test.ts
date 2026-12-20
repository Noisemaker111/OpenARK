import { describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { explain, explainText, parseBootDiag, parseExplainJson, parseExplainText, subsystemOf } from "./explain.ts";
import { parseExplainArgs, parseReportText, parityMain, resolveReport } from "./parity.ts";
import { TOLERANCE } from "./diff.ts";

const metric = (metric: string, a: number, b: number, ok?: boolean, phase = "route") => ({
  phase, metric, a, b, ok: ok ?? true, why: (TOLERANCE as Record<string, { why: string }>)[metric]?.why ?? "synthetic",
});

function passingJson() {
  return JSON.stringify({
    schema: 1, run_id: "r-pass", map: "TheIsland", commit: "abc123",
    side_a: { save_bytes: 39_430_000 }, side_b: { save_bytes: 39_430_500 },
    world: [...Object.keys(TOLERANCE).map((m) => ({ metric: m, phase: "route", a: 100, b: 100, delta: 0, ok: true, why: "ok" })), ...Object.keys(TOLERANCE).filter((m) => !["near_awake", "near_moving_frac", "near_speed"].includes(m)).map((m) => ({ metric: m, phase: "empty", a: 100, b: 100, delta: 0, ok: true, why: "ok" }))],
    verdict: { status: "PASS", pass: true, problems: [], failed_count: 0, total_metrics: 31, failed: [], metrics: [] },
  });
}

function failingJson() {
  // dinos_end off by 300 (band 30 -> severity 10) in Wild Census; crates off by 40 (band 4 -> 10) too,
  // structures_end off by 500 (band max(10, 1% of 9500)=95 -> ~5.3); stuck_per_min off most.
  return JSON.stringify({
    schema: 1, run_id: "r-fail", map: "Ragnarok", commit: "def456",
    side_a: { save_bytes: 40_000_000 }, side_b: { save_bytes: 44_000_000 }, // +10% vs 1% band
    world: [
      { ...metric("dinos_end", 27000, 26700, false), why: "wild dinos alive at the end" },
      { ...metric("structures_end", 9000, 9500, false), why: "structures at the end" },
      { ...metric("crates", 10, 50, false), why: "supply drops present" },
      { ...metric("stuck_per_min", 1, 6, false), why: "stuck in floor" },
      metric("speed", 300, 305),
    ],
    verdict: { status: "FAIL", pass: false, problems: ["different worlds at start: 27000 vs 26000 wild dinos"], failed_count: 4, total_metrics: 31, failed: [], metrics: [] },
    rust_boot_diag: { bind_bpvm: "packages=29 classes=24 boot_ok=8 boot_err=2 static_cov=92.00% missing_static=3 runtime_missing=1", load_save_world: "objs=10 unknown_classes=7" },
  });
}

const DIAG = [
  '{"event":"phase","name":"bind_bpvm","status":"warn","detail":"boot_err=2 missing_static=3 runtime_missing=1 static_cov=92.00%"}',
  '{"event":"phase","name":"load_save_world","status":"ok","detail":"unknown_classes=7"}',
  '{"event":"verdict","status":"warn","reason":"2 phase warning(s)"}',
  "not json noise",
].join("\n");

describe("parity explain: passing report", () => {
  test("31/31 pass reads as 0 issues in text and JSON", () => {
    const e = explain(parseExplainJson(passingJson()));
    expect(e.issues).toBe(0);
    expect(e.total_metrics).toBe(31);
    expect(e.pass).toBe(true);
    expect(e.groups).toEqual([]);
    expect(explainText(e)).toContain("0 issues");
  });
});

describe("parity explain: multi-subsystem failure", () => {
  test("groups by subsystem with owners, exact delta/band, worst first", () => {
    const e = explain(parseExplainJson(failingJson()));
    expect(e.pass).toBe(false);
    expect(e.failed_count).toBe(5); // 4 world + synthetic save_bytes (+10% > 1% band)
    expect(e.groups[0]!.name).toBe("Wild Census & Classes"); // severity 10 like crates, but census also carries the INVALID problem
    const names = e.groups.map((g) => g.name);
    expect(names).toContain("Wild Census & Classes");
    expect(names).toContain("Structures & Dedup");
    expect(names).toContain("Save Export & Size");
    const census = e.groups.find((g) => g.name === "Wild Census & Classes")!;
    expect(census.owners).toContain("games/evolved/ark-server/src/boot.rs");
    expect(census.problems[0]).toMatch(/different worlds at start/);
    const dino = census.metrics.find((m) => m.metric === "dinos_end")!;
    expect(dino.delta).toBe(-300);
    expect(dino.band).toBe(30);
    expect(dino.severity).toBe(10);
    const t = explainText(e);
    expect(t).toContain("dinos_end: stock 27000 vs rust 26700 (delta -300, allowed ±30");
    expect(t).toContain("boot.rs");
  });

  test("ranked worst-first by severity then count", () => {
    const e = explain(parseExplainJson(failingJson()));
    for (let i = 1; i < e.groups.length; i++) expect(e.groups[i - 1]!.worst_severity).toBeGreaterThanOrEqual(e.groups[i]!.worst_severity);
    // stuck_per_min: delta 5 / band max(0.5, 0.5*6)=3 -> 1.67 is the mildest failing group
    expect(subsystemOf("stuck_per_min")).toBe("Stasis, Movement & Stuck Rate");
    expect(subsystemOf("crate_fall_rate")).toBe("Physics & Navmesh");
    expect(subsystemOf("save_bytes")).toBe("Save Export & Size");
  });

  test("embedded rust_boot_diag anomalies surface without --diag", () => {
    const e = explain(parseExplainJson(failingJson()));
    expect(e.diag_count).toBeGreaterThanOrEqual(4);
    expect(e.diag.map((d) => d.field)).toEqual(expect.arrayContaining(["unknown_classes", "missing_static", "runtime_missing", "boot_err"]));
    expect(explainText(e)).toContain("boot_diag unknown_classes=7");
  });
});

describe("parity explain: boot_diag JSONL", () => {
  test("extracts warned counters, coverage and verdict; skips noise and clean lines", () => {
    const a = parseBootDiag(DIAG);
    expect(a.find((x) => x.field === "missing_static")?.value).toBe(3);
    expect(a.find((x) => x.field === "unknown_classes")?.phase).toBe("load_save_world");
    expect(a.find((x) => x.field === "verdict")?.value).toBe("warn");
    expect(parseBootDiag('{"event":"phase","name":"x","status":"ok","detail":"boot_err=0 missing_static=0"}')).toEqual([]);
  });

  test("--diag anomalies attach to groups and count as issues", () => {
    const e = explain(parseExplainJson(passingJson()), DIAG);
    expect(e.issues).toBe(e.diag_count);
    expect(e.diag_count).toBeGreaterThan(0);
    expect(e.groups[0]!.name).toBe("Wild Census & Classes");
    expect(explainText(e)).toContain("boot_diag");
  });
});

test("empty, partial and malformed reports never certify world parity", () => {
  const good = metric("dinos_end", 10, 10);
  const report = (world: unknown[]) => JSON.stringify({ world, pass: true, side_a: {save_bytes: 1}, side_b: {save_bytes: 1} });
  expect(explain(parseReportText(report([good]))).pass).toBe(true);
  for (const text of ["", "garbage", "verdict=PASS", report([]),
    report([good, { ...good, ok: undefined, b: 1 }]), report([good, { ...good, ok: "false" }]),
    report([good, { ...good, b: null }]), "ok route crates 1 1\nFAIL route dinos_end A 10 B -",
    "ok route crates 1 1\nFAIL route dinos_end", "verdict=FAIL\nok route crates 1 1"]) {
    const result = explain(parseReportText(text));
    expect(result.pass).toBe(false);
    expect(result.issues).toBeGreaterThan(0);
    expect(explainText(result)).not.toContain("every metric within tolerance");
  }
});

describe("parity explain: text input", () => {
  const TEXT = [
    "INVALID different worlds at start: 27000 vs 26000 wild dinos (a boot-time change or a different save)",
    "ok   empty  crates             A        3.000  B        3.000",
    "FAIL route  dinos_end          A    27000  B    26700  wild dinos alive at the end",
    "FAIL route  stuck_per_min      A      1.000  B      6.000  stuck in their floor",
    "info route  fps                A     30.000  B     60.000  (speed, not parity)",
    "FAIL: the world does not behave like stock",
  ].join("\n");

  test("verdictTable text parses, groups and ranks", () => {
    const e = explain(parseExplainText(TEXT));
    expect(e.problem_count).toBe(1);
    expect(e.failed_count).toBe(2);
    expect(e.groups.map((g) => g.name)).toContain("Wild Census & Classes");
    expect(e.groups.find((g) => g.name === "Wild Census & Classes")!.metrics[0]!.delta).toBe(-300);
    expect(explainText(e)).toContain("PROBLEM different worlds at start");
  });

  test("StockVsRust table text (no A/B labels) parses too", () => {
    const table = ["verdict=FAIL  (failed=1/31, problems=0)", "FAIL route  dinos_end                 27000         26700  delta=-300  wild dinos", "Save bytes (.ark)               40000000      44000000  +4000000 (1.10x)"].join("\n");
    const e = explain(parseExplainText(table));
    expect(e.failed_count).toBeGreaterThanOrEqual(2); // dinos_end + save_bytes
    expect(e.groups.map((g) => g.name)).toContain("Wild Census & Classes");
    expect(e.groups.map((g) => g.name)).toContain("Save Export & Size");
  });
});

describe("parity explain: CLI wiring", () => {
  test("args parse: path, --diag, --json; usage errors name the verb", () => {
    expect(parseExplainArgs(["r.json", "--diag", "d.jsonl", "--json"])).toEqual({ path: "r.json", diag: "d.jsonl", json: true });
    expect(() => parseExplainArgs([])).toThrow(/openark parity explain/);
    expect(() => parseExplainArgs(["a", "b"])).toThrow(/unexpected/);
    expect(() => parityMain(["run"])).toThrow(/run\.ts/);
  });

  test("directory input picks the newest parseable report; file input round-trips", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-explain-"));
    writeFileSync(join(dir, "stock-vs-rust-old.txt"), "garbage\n");
    writeFileSync(join(dir, "stock-vs-rust-new.json"), failingJson());
    const { text, file } = resolveReport(dir);
    expect(file).toContain("stock-vs-rust-new.json");
    expect(parseReportText(text).metrics.length).toBeGreaterThan(0);
  });

  test("parityMain explain exits 1 on a failing report and 0 --json-clean on passing", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-explain-"));
    const bad = join(dir, "bad.json"); writeFileSync(bad, failingJson());
    const good = join(dir, "good.json"); writeFileSync(good, passingJson());
    expect(parityMain(["explain", bad])).toBe(1);
    expect(parityMain(["explain", good, "--json"])).toBe(0);
  });
});

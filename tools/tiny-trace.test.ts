// tiny-trace.test.ts — trace import/aggregation/report tests (synthetic JSONL, no I/O).
import { describe, expect, test } from "bun:test";
import { parseTraceSamples, traceReport } from "./tiny-trace.ts";
import type { Stage } from "./tiny-stages.ts";

const jsonl = (rows: Array<Record<string, unknown>>) => rows.map((r) => JSON.stringify(r)).join("\n") + "\n";

function fixture() {
  return jsonl([
    { map: "TheIsland", stage: "travel", second: 0, downloadBytes: 1_000_000, diskBytes: 10_000_000 },
    { map: "TheIsland", stage: "travel", second: 1, downloadBytes: 3_000_000, diskBytes: 13_000_000 },
    { map: "TheIsland", stage: "travel", second: 2, downloadBytes: 0, diskBytes: 13_000_000 },
    { map: "Ragnarok", stage: "base", second: 3, downloadBytes: 2_000_000, diskBytes: 11_000_000 },
    // Non-adjacent repeat of the first map/stage: must stay a separate row.
    { map: "TheIsland", stage: "travel", second: 4, downloadBytes: 500_000, diskBytes: 20_000_000 },
  ]);
}

describe("parseTraceSamples validation", () => {
  test("parses valid samples and tolerates blank lines / CRLF", () => {
    const text = "\r\n" + fixture().replace(/\n/g, "\r\n") + "\n\n";
    const samples = parseTraceSamples(text);
    expect(samples).toHaveLength(5);
    expect(samples[0]).toEqual({ map: "TheIsland", stage: "travel", second: 0, downloadBytes: 1_000_000, diskBytes: 10_000_000 });
  });

  test("rejects empty input", () => {
    expect(() => parseTraceSamples("")).toThrow(/no samples/);
    expect(() => parseTraceSamples("  \n\n")).toThrow(/no samples/);
  });

  test("rejects invalid JSON with the line number", () => {
    expect(() => parseTraceSamples('{"map":"A","stage":"s","second":0,"downloadBytes":0,"diskBytes":0}\nnot json\n')).toThrow(/line 2: invalid JSON/);
  });

  test("rejects non-object samples", () => {
    expect(() => parseTraceSamples("[1,2]\n")).toThrow(/must be a JSON object/);
    expect(() => parseTraceSamples("42\n")).toThrow(/must be a JSON object/);
    expect(() => parseTraceSamples("null\n")).toThrow(/must be a JSON object/);
  });

  test("requires consecutive seconds starting at 0", () => {
    const bad = (rows: Array<Record<string, unknown>>) => () => parseTraceSamples(jsonl(rows));
    const base = { map: "A", stage: "s", downloadBytes: 0, diskBytes: 0 };
    expect(bad([{ ...base, second: 1 }])).toThrow(/expected 0, got 1/);
    expect(bad([{ ...base, second: 0 }, { ...base, second: 2 }])).toThrow(/expected 1, got 2/);
    expect(bad([{ ...base, second: 0 }, { ...base, second: 0 }])).toThrow(/expected 1, got 0/);
  });

  test("rejects missing, negative, fractional, and mistyped fields", () => {
    const good = { map: "A", stage: "s", second: 0, downloadBytes: 1, diskBytes: 1 };
    const bad = (patch: Record<string, unknown>) => () => parseTraceSamples(jsonl([{ ...good, ...patch }]));
    expect(bad({ map: "" })).toThrow(/map must be a non-empty string/);
    expect(bad({ map: "   " })).toThrow(/map must be a non-empty string/);
    expect(bad({ stage: 7 })).toThrow(/stage must be a non-empty string/);
    expect(bad({ downloadBytes: -1 })).toThrow(/downloadBytes must be a non-negative integer/);
    expect(bad({ downloadBytes: 1.5 })).toThrow(/downloadBytes must be a non-negative integer/);
    expect(bad({ downloadBytes: "100" })).toThrow(/downloadBytes must be a non-negative integer/);
    expect(bad({ diskBytes: -5 })).toThrow(/diskBytes must be a non-negative integer/);
    expect(bad({ second: -1 })).toThrow(/second must be a non-negative integer/);
    expect(bad({ second: 0.5 })).toThrow(/second must be a non-negative integer/);
    const missing = { ...good } as Record<string, unknown>;
    delete missing.diskBytes;
    expect(() => parseTraceSamples(jsonl([missing]))).toThrow(/diskBytes must be a non-negative integer/);
    expect(bad({ extra: 1 })).toThrow(/unknown field "extra"/);
  });
});

describe("traceReport aggregation", () => {
  test("aggregates adjacent runs: totals, cumulative, mean, peak, peak disk", () => {
    const { rows } = traceReport(fixture());
    const stages = rows as Stage[];
    expect(stages).toHaveLength(3);

    const [travel, base, again] = stages as [Stage, Stage, Stage];
    // Run 1: 1 MB + 3 MB + idle 0 over 3 s (idle counts in seconds/mean).
    expect(travel.map).toBe("TheIsland");
    expect(travel.stage).toBe("travel");
    expect(travel.downloadBytes).toBe(4_000_000);
    expect(travel.totalBytes).toBe(4_000_000);
    expect(travel.diskBytes).toBe(13_000_000); // peak snapshot in run
    expect(travel.seconds).toBe(3);
    expect(travel.windowSeconds).toBe(3);
    expect(travel.mbps).toBeCloseTo((4_000_000 * 8) / 3 / 1e6, 9); // mean incl. idle second
    expect(travel.requiredMbps).toBeCloseTo((3_000_000 * 8) / 1e6, 9); // peak single second
    expect(travel.source).toBe("measured");

    expect(base.downloadBytes).toBe(2_000_000);
    expect(base.totalBytes).toBe(6_000_000); // cumulative through run end
    expect(base.diskBytes).toBe(11_000_000);
    expect(base.mbps).toBeCloseTo(16, 9);
    expect(base.requiredMbps).toBeCloseTo(16, 9);

    // Non-adjacent recurrence is its own row, cumulative keeps running.
    expect(again.map).toBe("TheIsland");
    expect(again.stage).toBe("travel");
    expect(again.downloadBytes).toBe(500_000);
    expect(again.totalBytes).toBe(6_500_000);
    expect(again.diskBytes).toBe(20_000_000);
  });

  test("a map or stage change breaks the run even for one second", () => {
    const { rows } = traceReport(jsonl([
      { map: "A", stage: "s", second: 0, downloadBytes: 10, diskBytes: 10 },
      { map: "A", stage: "t", second: 1, downloadBytes: 10, diskBytes: 10 },
      { map: "B", stage: "t", second: 2, downloadBytes: 10, diskBytes: 10 },
    ]));
    expect(rows as Stage[]).toHaveLength(3);
  });

  test("single idle sample: zero rates, one row", () => {
    const { rows } = traceReport(jsonl([{ map: "A", stage: "s", second: 0, downloadBytes: 0, diskBytes: 0 }]));
    const [row] = rows as Stage[];
    expect(row?.downloadBytes).toBe(0);
    expect(row?.totalBytes).toBe(0);
    expect(row?.mbps).toBe(0);
    expect(row?.requiredMbps).toBe(0);
    expect(row?.seconds).toBe(1);
  });
});

describe("traceReport html decimal units", () => {
  test("MB below 1000 MB, GB at/above it; Gbps at/above 1000 Mbps; no binary/raw units", () => {
    const { html } = traceReport(jsonl([
      { map: "A", stage: "s", second: 0, downloadBytes: 999_000_000, diskBytes: 999_000_000 },
      { map: "A", stage: "s", second: 1, downloadBytes: 1_000_000, diskBytes: 1_000_000_000 },
      { map: "A", stage: "s", second: 2, downloadBytes: 500_000_000, diskBytes: 500_000 },
    ]));
    expect(html).toContain("999 MB"); // just under the switch
    expect(html).toContain("1 GB"); // cumulative 1,000 MB
    expect(html).toContain("1.5 GB"); // total 1,500 MB
    expect(html).toContain("0.5 MB"); // small bytes shown in MB, not KiB/B
    expect(html).toContain("Gbps"); // peak 7,992 Mbps
    expect(html).not.toMatch(/\b(GiB|MiB|KiB)\b/);
    expect(html).not.toMatch(/\d[\d,]* B\b/);
    expect(html).not.toContain("Incremental");
  });
});

describe("traceReport html", () => {
  test("self-contained document: charts + tables, no script, no external references", () => {
    const { html } = traceReport(fixture());
    expect(html).toContain("<!doctype html>");
    expect(html).toContain("<svg");
    expect(html).toContain("Per-second download rate");
    expect(html).toContain("Disk snapshot per second");
    expect(html).toContain("Stages (3)");
    expect(html).toContain("Every second (5)");
    expect(html).not.toMatch(/<script/i);
    expect(html).not.toMatch(/https?:\/\//);
    expect(html).not.toContain("NaN");
    expect(html).not.toContain("Infinity");
  });

  test("graphs and tables every second, idle seconds included", () => {
    const { html } = traceReport(fixture());
    // Idle second 2 (0 MB) appears as its own per-second table row.
    expect(html).toContain("<td>2</td><td>TheIsland</td><td>travel</td>");
    expect(html).toContain("0 MB");
    // Rate chart carries points at the first and last seconds.
    expect(html).toContain("@ 0s");
    expect(html).toContain("@ 4s");
  });

  test("escapes map/stage text everywhere", () => {
    const evil = `Bad</script><b>&"'`;
    const { html } = traceReport(jsonl([{ map: evil, stage: "<x>", second: 0, downloadBytes: 1, diskBytes: 1 }]));
    expect(html).not.toContain(evil);
    expect(html).not.toContain("<script");
    expect(html).toContain("Bad&lt;/script&gt;");
    expect(html).toContain("&lt;x&gt;");
  });

  test("all-zero trace renders without NaN/Infinity", () => {
    const { html } = traceReport(jsonl([
      { map: "A", stage: "s", second: 0, downloadBytes: 0, diskBytes: 0 },
      { map: "A", stage: "s", second: 1, downloadBytes: 0, diskBytes: 0 },
    ]));
    expect(html).toContain("<svg");
    expect(html).not.toContain("NaN");
    expect(html).not.toContain("Infinity");
    expect(html).not.toContain("undefined");
  });

  test("propagates validation errors", () => {
    expect(() => traceReport("nope\n")).toThrow(/tiny-trace/);
    expect(() => traceReport("")).toThrow(/no samples/);
  });
});

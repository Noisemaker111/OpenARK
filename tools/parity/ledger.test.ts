import { describe, expect, test } from "bun:test";
import { mkdtempSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { migrateLedger, type ParityRecord, readLedger, recordFile, writeRecord } from "./ledger.ts";

const rec = (c: string, at: string): ParityRecord =>
  ({ case: c, at, commit: "x", code_hash: "h", pass: true, expect: "pass", a: { mask: "0", idle: 1 }, b: { mask: "0", idle: 1 }, map: "TheIsland", save_sha256: "", seconds: { empty: 1, route: 1 }, resources: { a: {} as never, b: {} as never }, problems: [], failed: [], metrics: [] }) as ParityRecord;

describe("parity records, one file each", () => {
  test("two branches recording the same case write different files (a cherry-pick never conflicts)", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-rec-"));
    const head = join(dir, "ledger.json");
    writeFileSync(head, JSON.stringify({ client_opts_unproven: { why: "w", opts: ["visfix"] } }));
    const recs = join(dir, "records");
    // Branch 1 and branch 2 each run arkfix-defaults; their files differ, so applying both adds two files.
    const f2 = writeRecord(rec("arkfix-defaults", "2026-12-14T17:22:33.537Z"), recs);
    const f1 = writeRecord(rec("arkfix-defaults", "2026-12-14T16:03:26.860Z"), recs);
    expect(f1).not.toBe(f2);
    expect(readdirSync(recs).sort()).toEqual(["2026-12-14T16-03-26-860Z-arkfix-defaults.json", "2026-12-14T17-22-33-537Z-arkfix-defaults.json"]);
    const l = readLedger(head, recs);
    expect(l.client_opts_unproven.opts).toEqual(["visfix"]);
    // Oldest first whatever order the files were written in: `latest` reads the last one.
    expect(l.records.map((r) => r.at)).toEqual(["2026-12-14T16:03:26.860Z", "2026-12-14T17:22:33.537Z"]);
  });

  test("a record's file name is Windows-safe and names its case", () => {
    expect(recordFile(rec("stock-vs-stock", "2026-12-14T03:06:46.946Z"), "d")).toBe(join("d", "2026-12-14T03-06-46-946Z-stock-vs-stock.json"));
  });

  test("a ledger.json that still holds records (an old branch) merges with the files", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-rec-"));
    const head = join(dir, "ledger.json");
    writeFileSync(head, JSON.stringify({ client_opts_unproven: { why: "", opts: [] }, records: [rec("a", "2026-12-14T02:00:00Z")] }));
    writeRecord(rec("b", "2026-12-14T01:00:00Z"), join(dir, "records"));
    expect(readLedger(head, join(dir, "records")).records.map((r) => r.case)).toEqual(["b", "a"]);
  });

  test("migrate moves records left in ledger.json (an old branch's conflict side) into files, once", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-rec-"));
    const head = join(dir, "ledger.json");
    const recs = join(dir, "records");
    writeRecord(rec("a", "2026-12-14T01:00:00Z"), recs);
    writeFileSync(head, JSON.stringify({ client_opts_unproven: { why: "", opts: ["visfix"] }, records: [rec("a", "2026-12-14T01:00:00Z"), rec("arkfix-defaults", "2026-12-14T18:04:00.075Z")] }));
    expect(migrateLedger(head, recs)).toBe(1);
    expect(migrateLedger(head, recs)).toBe(0);
    expect(readdirSync(recs).length).toBe(2);
    expect(readLedger(head, recs).client_opts_unproven.opts).toEqual(["visfix"]);
  });
});

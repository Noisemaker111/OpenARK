import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { arkfixBits, cases, clientOpts, defaultArkfixBits, findCase, lowTickDefault } from "./cases.ts";
import { compare } from "./diff.ts";
import { parityGate } from "./gate.ts";
import { codeHash, type Ledger, type ParityRecord } from "./ledger.ts";
import { type ProbeRun, parseProbe, type SampleRow } from "./probe.ts";
import { parseMeasure, requestText, resources } from "./run.ts";

const fixture = readFileSync(resolve(import.meta.dir, "fixture.jsonl"), "utf8");

/** A run like the probe writes: `frozen` parks every dino and supply drop in B's route phase. */
function synth(frozen = false, worldRate = 1): ProbeRun {
  const r = parseProbe(fixture);
  const s0 = r.samples[0]!;
  const samples: SampleRow[] = [];
  for (let t = 0; t < 60; t++) {
    const phase = t < 20 ? "empty" : "route";
    const still = frozen && phase === "route";
    const g = { total: 1000, tamed: 50, awake: still ? 2 : 200, moving: still ? 0 : 60 + (t % 3), speed_sum: still ? 0 : 60 * 300 };
    samples.push({ ...s0, t, phase, world_time: 1000 + t * worldRate, frames: 30, dinos: g, near: { ...g, total: 80, awake: still ? 0 : 40, moving: still ? 0 : 15, speed_sum: still ? 0 : 15 * 350 }, tamed_food: 5000 - t * 2, crates: 3, crates_moving: still ? 0 : 1, crates_fall_cm: still ? 0 : 500, structures: 4000, actors: 50000 });
  }
  return { ...r, start: { ...r.start, empty_secs: 20, route_secs: 40 }, samples, player_ok: true };
}

describe("probe rows", () => {
  test("the fixture the Rust probe writes parses", () => {
    const r = parseProbe(fixture);
    expect(r.start.run).toBe("fixture");
    expect(r.samples[0]!.dinos.speed_sum).toBe(1500);
    expect(r.end?.reason).toBe("done");
  });
  test("a probe that only wrote an error says why", () => {
    expect(() => parseProbe('{"kind":"error","error":"unknown parity.req key \'x\'"}\n')).toThrow(/unknown parity.req key/);
  });
});

describe("diff", () => {
  test("the same world passes", () => {
    const v = compare(synth(), synth());
    expect(v.problems).toEqual([]);
    expect(v.pass).toBe(true);
  });
  test("frozen dinos and supply drops while flying fail", () => {
    const v = compare(synth(), synth(true));
    expect(v.pass).toBe(false);
    const failed = v.metrics.filter((m) => !m.ok).map((m) => m.metric);
    expect(failed).toContain("near_moving_frac");
    expect(failed).toContain("crates_moving_frac");
    expect(failed).toContain("awake");
  });
  test("a slower world clock fails", () => {
    expect(compare(synth(), synth(false, 0.9)).metrics.find((m) => m.metric === "world_rate" && m.phase === "route")?.ok).toBe(false);
  });
  test("different saves are not compared", () => {
    const b = synth();
    b.start = { ...b.start, wild_spots: b.start.wild_spots + 1 };
    expect(compare(synth(), b).problems.join()).toMatch(/different saves/);
  });
});

describe("cases read today's defaults from the code", () => {
  test("arkfix: shortcuts are off by default, everything else on", () => {
    const b = arkfixBits();
    const d = defaultArkfixBits(b);
    expect(b.shortcuts).toContain("BIT_STASIS_TIMERS");
    for (const s of b.shortcuts) expect(d).not.toContain(s);
    expect(d.length + b.shortcuts.length).toBe(b.bits.size);
    expect(findCase("behavior-shortcuts").expect).toBe("fail");
  });
  test("a shortcut moved out of BEHAVIOR_SHORTCUTS joins the default set", () => {
    const text = readFileSync(resolve(import.meta.dir, "../../ark-render/crates/arkfix/src/lib.rs"), "utf8").replace("BIT_STASIS_TIMERS\n    | ", "");
    expect(defaultArkfixBits(arkfixBits(text))).toContain("BIT_STASIS_TIMERS");
  });
  test("panel low tick and client opts", () => {
    expect(typeof lowTickDefault()).toBe("boolean");
    const ids = clientOpts().map((o) => o.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(clientOpts().find((o) => o.id === "chat")?.on).toBe(false);
  });
  test("every case id is unique", () => {
    const ids = cases().map((c) => c.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});

function rec(c: string, pass: boolean, extra: Partial<ParityRecord> = {}): ParityRecord {
  const k = findCase(c);
  return { case: c, at: "2026-12-13T00:00:00Z", commit: "x", code_hash: codeHash(k.covers), pass, expect: k.expect, a: { mask: "0", idle: 1 }, b: { mask: "0", idle: 1 }, ...(k.bits ? { bits: k.bits } : {}), map: "TheIsland", save_sha256: "", seconds: { empty: 1, route: 1 }, resources: { a: {} as never, b: {} as never }, problems: [], failed: [], metrics: [], ...extra };
}

describe("gate", () => {
  const opts = clientOpts().filter((o) => o.on).map((o) => o.id);
  const good: Ledger = { client_opts_unproven: { why: "", opts }, records: [rec("stock-vs-stock", true), rec("behavior-shortcuts", false), rec("arkfix-defaults", true), rec("low-tick-when-empty", true)] };
  // parityGate shells out to git (codeHash) several times; give these tests room on a busy box.
  test("passing, current records open it", { timeout: 30_000 }, () => {
    expect(parityGate(true, good).errors).toEqual([]);
  });
  test("no record for today's default bits closes it", { timeout: 30_000 }, () => {
    const l = { ...good, records: good.records.map((r) => (r.case === "arkfix-defaults" ? { ...r, bits: ["BIT_CORES"] } : r)) };
    expect(parityGate(false, l).errors.join()).toMatch(/arkfix-defaults/);
  });
  test("a stale record warns for check and fails a release", { timeout: 30_000 }, () => {
    const l = { ...good, records: good.records.map((r) => (r.case === "arkfix-defaults" ? { ...r, code_hash: "0" } : r)) };
    expect(parityGate(false, l).errors).toEqual([]);
    expect(parityGate(false, l).warnings.join()).toMatch(/arkfix-defaults/);
    expect(parityGate(true, l).errors.join()).toMatch(/arkfix-defaults/);
  });
  test("a blind harness (shortcuts passed) closes it", { timeout: 30_000 }, () => {
    const l = { ...good, records: [...good.records, rec("behavior-shortcuts", true)] };
    expect(parityGate(false, l).errors.join()).toMatch(/can't see frozen/);
  });
  test("a new default-on client opt closes it", { timeout: 30_000 }, () => {
    const l = { ...good, client_opts_unproven: { why: "", opts: opts.slice(1) } };
    expect(parityGate(false, l).errors.join()).toMatch(new RegExp(opts[0]!.replace(".", "\\.")));
  });
});

describe("run plumbing", () => {
  test("request text round-trips the side", () => {
    expect(requestText("x-a", { mask: 0xffn, idle: 0 }, { empty: 5, route: 9, seed: 2 })).toBe("run x-a\nmask ff\nidle 0\nempty_secs 5\nroute_secs 9\nseed 2\n");
  });
  test("measure output gives CPU per phase, RSS and save size", () => {
    const out = "HZ 100 PIDS 1 2\nSNAP start A 100.0 1000 2048000 1024000\nSNAP start B 100.0 1000 2048000 1024000\nSNAP route A 110.0 1500 2048000 1024000\nSNAP route B 110.0 1200 2048000 1024000\nSNAP end A 130.0 2500 3072000 1024000\nSNAP end B 130.0 1600 2048000 1024000\nSAVE A 104857600\nSAVE B 104857600\n@@A\n{a}\n@@B\n{b}\n@@END\n";
    const m = parseMeasure(out);
    expect(resources(m, "A")).toEqual({ cpu_pct_empty: 50, cpu_pct_route: 50, rss_mb: 3000, pss_mb: 1000, save_mb: 100 });
    expect(resources(m, "B").cpu_pct_route).toBe(20);
    expect([m.a, m.b]).toEqual(["{a}\n", "{b}\n"]);
  });
});

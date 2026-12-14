import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { arkfixBits, cases, clientOpts, defaultArkfixBits, findCase, lowTickDefault } from "./cases.ts";
import { compare } from "./diff.ts";
import { parityGate } from "./gate.ts";
import { codeHash, type Ledger, type ParityRecord } from "./ledger.ts";
import { type ProbeRun, parseProbe, type SampleRow } from "./probe.ts";
import { bootScript, bootVerdict, caseArgs, MAX_MAPS, measureScript, parseMeasure, peekScript, planStart, PROGRESS_LINE, requestText, resources, START_LEAD_S, upWithMask, waveRoom } from "./run.ts";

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
  test("sides that start at different world times are not compared (a faster boot simulated longer)", () => {
    const a = synth();
    const b = synth();
    a.start = { ...a.start, world_time: 769416.6 };
    b.start = { ...b.start, world_time: 769445.8 };
    expect(compare(a, b).problems.join()).toMatch(/29\.2 s of world time apart/);
    b.start = { ...b.start, world_time: 769416.9 };
    expect(compare(a, b).problems).toEqual([]);
  });
  test("a few random spawns apart is noise; a different starting world or route is not compared", () => {
    const b = synth();
    b.start = { ...b.start, wild_spots: b.start.wild_spots + 5 };
    expect(compare(synth(), b).problems).toEqual([]);
    b.start = { ...b.start, wild_spots: b.start.wild_spots + 49 };
    expect(compare(synth(), b).problems.join()).toMatch(/different worlds at start/);
    const c = synth();
    c.start = { ...c.start, waypoints: c.start.waypoints.map((w) => [w[0]! + 1_000, w[1]!, w[2]!]) };
    expect(compare(synth(), c).problems).toEqual([]);
    c.start = { ...c.start, waypoints: c.start.waypoints.map((w) => [w[0]! + 900_000, w[1]!, w[2]!]) };
    expect(compare(synth(), c).problems.join()).toMatch(/different routes/);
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
  test("comments inside BEHAVIOR_SHORTCUTS (a ';', a BIT_ name) neither end nor join the list", () => {
    const text = readFileSync(resolve(import.meta.dir, "../../ark-render/crates/arkfix/src/lib.rs"), "utf8");
    const all = arkfixBits(text).shortcuts;
    expect(all).toContain("BIT_RAM_HIBERNATION_COMPAT");
    const noisy = text.replace("BIT_STASIS_TIMERS\n", "BIT_STASIS_TIMERS\n    // was -15 at start; see BIT_CORES\n");
    expect(arkfixBits(noisy).shortcuts).toEqual(all);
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
    expect(clientOpts().find((o) => o.id === "wheel")?.tags).toEqual(["ui", "input"]);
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
  test("a ui opt on by default needs no parity record; a perf opt does", { timeout: 30_000 }, () => {
    const l: Ledger = { ...good, client_opts_unproven: { why: "", opts: opts.filter((o) => o !== "wheel" && o !== "cpufix") } };
    const errs = parityGate(true, l).errors.join();
    expect(errs).toMatch(/'cpufix'/);
    expect(errs).not.toMatch(/'wheel'/);
  });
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
  test("three sides: every file and snapshot by label, @@END not read as a side", () => {
    const m = parseMeasure("HZ 100 PIDS 1 2 3\nSNAP start C 1.0 1 2 3\nSAVE C 5\n@@A\n{a}\n@@B\n{b}\n@@C\n{c}\n@@END\n");
    expect(m.files).toEqual({ A: "{a}\n", B: "{b}\n", C: "{c}\n" });
    expect(m.snaps[0]!.side).toBe("C");
  });
  test("the peek asks every side for its clock and seeded route candidates", () => {
    const s = peekScript(["p-a", "p-b", "p-c"], 7);
    expect(s.split("printf 'peek").length - 1).toBe(3);
    expect(s).toContain("seed 7");
    expect(s.split('echo "@@').length - 1).toBe(4);
  });
  test("one start time past the furthest clock, and a route only from dinos every side has", () => {
    const c = (ids: string[]) => ids.map((id, i) => [id, i, i * 2, 0] as [string, number, number, number]);
    // Dec 14: B lacked A's first-ranked dino; the shared route skips it instead of shifting.
    const p = planStart([{ world_time: 100, candidates: c(["9", "1", "2", "3"]) }, { world_time: 103, candidates: c(["1", "2", "3", "4"]) }], 3);
    expect(p.startWorld).toBe(103 + START_LEAD_S);
    expect(p.route).toEqual([[1, 2, 0], [2, 4, 0], [3, 6, 0]]);
    expect(() => planStart([{ world_time: 1, candidates: c(["1", "2"]) }, { world_time: 1, candidates: c(["3", "4"]) }])).toThrow(/route dinos/);
    const r = requestText("x-a", { mask: 0xffn, idle: 0 }, { empty: 5, route: 9, seed: 2 }, { startWorld: 12.5, route: [[1, 2, 3]] });
    expect(r).toBe("run x-a\nmask ff\nidle 0\nempty_secs 5\nroute_secs 9\nseed 2\nstart_world 12.500\nwaypoint 1 2 3\n");
  });
  test("the measure script writes every request at once and watches every side", () => {
    const s = measureScript(["p-a", "p-b", "p-c"], ["run x-a\n", "run x-b\n", "run x-c\n"], { empty: 30, route: 60 });
    expect(s).not.toContain("peek");
    expect(s.match(/^side [ABC] /gm)?.length).toBe(3);
  });
  test("a wave fits the box's free RAM, never more than MAX_MAPS testmaps, none under 8 GiB free", () => {
    expect(waveRoom(8000)).toBe(0);
    expect(waveRoom(14745)).toBe(1); // Dec 14 with Jon playing: stock A + one case
    expect(waveRoom(35726)).toBe(MAX_MAPS - 1);
    expect(caseArgs(["a", "--empty", "30", "b", "--keep", "c"])).toEqual(["a", "b", "c"]);
  });
  test("a host ark without --arkfix-mask still boots the testmap with the mask", () => {
    const s = upWithMask("par-x-b", "--owner parity --map TheIsland", "acf7f");
    expect(s).toContain("ark testmap up par-x-b --owner parity --map TheIsland --arkfix-mask acf7f");
    expect(s).toContain("/^exec .*ShooterGameServer/i export ARKFIX_MASK=acf7f' $f");
    expect(s).toContain("/srv/ark/testmaps/par-x-b/run.sh /srv/ark/testmaps/par-x-b/run-inner.sh");
    expect(s).toContain("systemctl --user restart ark-test-par-x-b.service");
  });
  test("arkfix-mask-<hex> names its bits and refuses undefined ones", () => {
    expect(findCase("arkfix-mask-7").bits).toEqual(["BIT_CORES", "BIT_FNAME", "BIT_HEARTBEAT"]);
    expect(() => findCase("arkfix-mask-400000")).toThrow(/does not define/);
  });
});

describe("what a wave booted", () => {
  const ark = "7bf03eff9366".padEnd(64, "0");
  const lm = "598d96fa6c76".padEnd(64, "0");
  const sides = [
    { name: "par-x-a", label: "A", mask: "0" },
    { name: "par-x-b", label: "B", mask: "fffbdef76f5acf7f" },
  ];

  test("the boot script reads each game process's own ARKFIX_MASK and library hashes", () => {
    const s = bootScript(["par-x-a"]);
    expect(s).toContain("/srv/ark/testmaps/par-x-a/state/child.pid");
    expect(s).toContain("/proc/$p/environ");
    expect(s).toContain("sha256sum /srv/ark/testmaps/par-x-a/libarkfix.so");
  });

  test("matching libraries and masks pass and are printed (host output from Dec 14)", () => {
    const v = bootVerdict(`BOOT par-x-a ${ark} ${lm} 0\nBOOT par-x-b ${ark} ${lm} fffbdef76f5acf7f\n`, sides, { arkfix: ark, livemods: lm });
    expect(v.errors).toEqual([]);
    expect(v.lines[1]).toBe("B par-x-b: arkfix 7bf03eff9366 livemods 598d96fa6c76 mask fffbdef76f5acf7f");
  });

  test("a stale library or a missing mask aborts the wave before anything is measured", () => {
    const stale = "f14a04717b0d".padEnd(64, "0");
    const v = bootVerdict(`BOOT par-x-a ${stale} ${lm} 0\nBOOT par-x-b ${ark} ${lm} none\n`, sides, { arkfix: ark, livemods: lm });
    expect(v.errors).toEqual([
      "A par-x-a: arkfix f14a04717b0d is not the build 7bf03eff9366",
      "B par-x-b: ARKFIX_MASK none, asked fffbdef76f5acf7f",
    ]);
    expect(bootVerdict("", sides.slice(0, 1), { arkfix: ark, livemods: lm }).errors).toEqual(["A par-x-a: no boot report"]);
  });

  test("progress lines from the box are shown, noise is not", () => {
    for (const l of ["[wait 31.2s] [log] Full Startup: 129.77 seconds", "START_WORLD 1234.000", "SNAP route A 1.5 10 20 30", "NOSTART", "[testmap] libarkfix.so sha256 7bf03eff9366 from /x"]) expect(PROGRESS_LINE.test(l)).toBe(true);
    for (const l of ["{\"kind\":\"sample\"}", "compiling arkfix"]) expect(PROGRESS_LINE.test(l)).toBe(false);
  });
});

test("world_rate fails only when the change runs slower, not when stock stalls", () => {
  const { within, TOLERANCE } = require("./diff");
  expect(within(0.98, 1.01, TOLERANCE.world_rate)).toBe(true);
  expect(within(1.0, 0.97, TOLERANCE.world_rate)).toBe(false);
  expect(within(1.0, 0.99, TOLERANCE.world_rate)).toBe(true);
});

test("cases openark land is running right now only warn in the check beside them", () => {
  const { parityGate } = require("./gate");
  const empty = { records: [], client_opts_unproven: { opts: [] } };
  const without = parityGate(false, empty);
  expect(without.errors.some((e: string) => e.startsWith("arkfix-defaults:"))).toBe(true);
  const pending = parityGate(false, empty, new Set(["arkfix-defaults", "stock-vs-stock"]));
  expect(pending.errors.some((e: string) => e.startsWith("arkfix-defaults:") || e.startsWith("stock-vs-stock:"))).toBe(false);
});

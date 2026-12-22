import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { shQuote } from "../../ark-render/tools/lib/ssh.ts";
import { arkfixBits, cases, clientOpts, defaultArkfixBits, findCase, lowTickDefault, maskOf, panelTickRate, sameTickBits, STOCK_TICK, TICK_COMPANIONS } from "./cases.ts";
import { compare } from "./diff.ts";
import { structureBreakdown } from "./run.ts";
import { parityGate } from "./gate.ts";
import { codeHash, HASH_V, type Ledger, type ParityRecord } from "./ledger.ts";
import { type ProbeRun, parseProbe, type SampleRow } from "./probe.ts";
import { bootReclaims, bootReclaimWaitS, bootScript, bootText, bootVerdict, buildLibsChildSpec, BUILD_LIBS_MARKER, caseArgs, copyStockBaselineReport, formatMapsScoreboard, measureScript, parseBuildLibsOutput, parseMaps, parseMeasure, parseSettle, peekScript, planRun, plansForMaps, planStart, PROGRESS_LINE, ramSlots, requestText, resources, runMapsBatch, SETTLE_RULES, settleAwk, settleScript, settleWalk, START_LEAD_S, tickAtBoot, upWithMask, waveRoom } from "./run.ts";
import { checkRustCompletion, assertNotOfficialRecordsDir, BASELINE_REPLAY_HEADER, buildStockBaseline, buildStockVsRustReport, hasRustSide, OFFICIAL_RECORDS_DIR, parseBaselineArgs, parseEngineB, parseRustBootDiag, parseRustMeasure, parseRustStdout, readStockBaseline, runBaselineReplayPlan, RUST_COMPUTE_NEED, RUST_UNIT_RUNTIME_MAX_SEC, rustBuildScript, rustComputeArgs, rustMeasureScript, rustResources, rustServerArgs, rustSystemdRunPrefix, writeStockBaseline } from "./rust-engine.ts";
import type { Exec } from "./wave.ts";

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
  test("structure diagnosis checks both totals and distinguishes substitutions",()=>{
    const a={structures:3,structure_classes:{Floor:2,Crate:1}};
    const b={structures:3,structure_classes:{Floor:2,Hive:1}};
    expect(structureBreakdown(a,b)).toEqual([
      {name:"Crate",first:1,second:0,delta:-1},
      {name:"Hive",first:0,second:1,delta:1},
    ]);
    expect(structureBreakdown({...a,structures:4},b)).toBeUndefined();
    expect(structureBreakdown(a,{structures:3})).toBeUndefined();
  });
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
    for (const s of [...b.shortcuts, ...b.measuring]) expect(d).not.toContain(s);
    expect(d.length + b.shortcuts.length + b.measuring.length).toBe(b.bits.size);
    expect(findCase("behavior-shortcuts").expect).toBe("fail");
  });
  test("a bit still measuring is off by default and has a pass case against the defaults", () => {
    const b = arkfixBits();
    expect(b.measuring).toContain("BIT_PHYSX_BITMAPS");
    const c = findCase("physx-bitmaps-vs-defaults");
    expect(c.expect).toBe("pass");
    expect(c.b.mask ^ c.a.mask).toBe(maskOf(["BIT_PHYSX_BITMAPS"], b));
    expect(findCase("arkfix-defaults").bits).not.toContain("BIT_PHYSX_BITMAPS");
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
    expect(clientOpts().find((o) => o.id === "wheel")).toMatchObject({ kind: "feature", on: true });
    expect(clientOpts().find((o) => o.id === "cpufix")?.kind).toBe("perf");
  });
  test("tick companions are judged against stock at 30, not against stock at the same tick", () => {
    const b = arkfixBits();
    for (const n of TICK_COMPANIONS) {
      expect(defaultArkfixBits(b)).toContain(n);
      expect(sameTickBits(b)).not.toContain(n);
    }
    const t = findCase("tick-vs-stock-30");
    expect([t.a.tick, t.a.mask, t.b.tick]).toEqual([STOCK_TICK, 0n, panelTickRate()]);
    expect(t.b.mask).toBe(maskOf(defaultArkfixBits(b), b));
    expect(findCase("arkfix-defaults").b.mask).toBe(maskOf(sameTickBits(b), b));
    const control=findCase("arkfix-defaults");
    expect([control.a.tick,control.b.tick]).toEqual([STOCK_TICK,STOCK_TICK]);
    expect(findCase("arkfix-defaults-fast").b.tick).toBeUndefined();
  });
  test("every case id is unique", () => {
    const ids = cases().map((c) => c.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});

function rec(c: string, pass: boolean, extra: Partial<ParityRecord> = {}): ParityRecord {
  const k = findCase(c);
  return { case: c, at: "2026-12-13T00:00:00Z", commit: "x", code_hash: codeHash(k.covers), hash_v: HASH_V, pass, expect: k.expect, a: { mask: "0", idle: 1, tick:k.a.tick }, b: { mask: "0", idle: 1, tick:k.b.tick }, ...(k.bits ? { bits: k.bits } : {}), map: "TheIsland", save_sha256: "", seconds: { empty: 1, route: 1 }, resources: { a: {} as never, b: {} as never }, problems: [], failed: [], metrics: [], ...extra };
}

describe("gate", () => {
  const opts = clientOpts().filter((o) => o.on).map((o) => o.id);
  const good: Ledger = { client_opts_unproven: { why: "", opts }, client_opts_proven: [], records: [rec("stock-vs-stock", true), rec("behavior-shortcuts", false), rec("arkfix-defaults", true), rec("low-tick-when-empty", true), rec("tick-vs-stock-30", true)] };
  test("an unpinned high-cap run cannot certify the stock-rate control",()=>{
    const records=good.records.map(r=>r.case==="arkfix-defaults"?{...r,b:{...r.b,tick:undefined}}:r);
    expect(parityGate(false,{...good,records}).rerun).toContain("arkfix-defaults");
  });
  test("a feature opt (the ammo wheel) on by default needs no parity record; a perf opt does", { timeout: 30_000 }, () => {
    const l: Ledger = { ...good, client_opts_unproven: { why: "", opts: opts.filter((o) => o !== "wheel" && o !== "cpufix") } };
    const errs = parityGate(true, l).errors.join();
    expect(errs).toMatch(/'cpufix'/);
    expect(errs).not.toMatch(/'wheel'/);
  });
  // parityGate shells out to git (codeHash) several times; give these tests room on a busy box.
  test("passing, current records open it", { timeout: 30_000 }, () => {
    expect(parityGate(true, good).errors).toEqual([]);
  });
  test("a server ticking faster than stock needs the stock-30 case with every default bit", { timeout: 30_000 }, () => {
    expect(panelTickRate()).toBeGreaterThan(STOCK_TICK);
    const missing = { ...good, records: good.records.filter((r) => r.case !== "tick-vs-stock-30") };
    expect(parityGate(false, missing).errors.join()).toMatch(/tick-vs-stock-30: panel maps tick at \d+ Hz/);
    const fewer = { ...good, records: good.records.map((r) => (r.case === "tick-vs-stock-30" ? { ...r, bits: sameTickBits() } : r)) };
    expect(parityGate(false, fewer).errors.join()).toMatch(/tick-vs-stock-30/);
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
  test("an INVALID stock-vs-stock run neither calibrates nor fails the tolerances", { timeout: 30_000 }, () => {
    const l = { ...good, records: [...good.records, rec("stock-vs-stock", false, { at: "2026-12-15T00:00:00Z", problems: ["route moved 0 dino-seconds on stock"] })] };
    expect(parityGate(false, l).errors).toEqual([]);
  });
  test("a blind harness (shortcuts passed) closes it", { timeout: 30_000 }, () => {
    const l = { ...good, records: [...good.records, rec("behavior-shortcuts", true)] };
    expect(parityGate(false, l).errors.join()).toMatch(/can't see frozen/);
  });
  test("a new default-on client opt closes it", { timeout: 30_000 }, () => {
    const l = { ...good, client_opts_unproven: { why: "", opts: opts.slice(1) } };
    expect(parityGate(false, l).errors.join()).toMatch(new RegExp(opts[0]!.replace(".", "\\.")));
  });
  test("a client opt's own proof opens it, for exactly the code it was made on", { timeout: 30_000 }, () => {
    const covers = ["tools/parity/gate.ts"];
    const with_ = (code_hash: string): Ledger => ({ ...good, client_opts_unproven: { why: "", opts: opts.slice(1) }, client_opts_proven: [{ id: opts[0]!, at: "2026-12-22", how: "same bits", covers, code_hash }] });
    expect(parityGate(true, with_(codeHash(covers))).errors).toEqual([]);
    expect(parityGate(false, with_("0")).errors.join()).toMatch(/changed since it was proven/);
  });
});

describe("run plumbing", () => {
  test("request text round-trips the side", () => {
    expect(requestText("x-a", { mask: 0xffn, idle: 0 }, { empty: 5, route: 9, seed: 2 })).toBe("run x-a\nmask ff\nidle 0\nempty_secs 5\nroute_secs 9\nseed 2\n");
  });
  test("measure output gives per-process CPU%, CPU-s, per-unit PSI, CPU pin, RSS and save size", () => {
    const out = "HZ 100 PIDS 1 2\nSNAP start A 100.0 1000 2048000 1024000 50000 0\nSNAP start B 100.0 1000 2048000 1024000 50000 1\nSNAP route A 110.0 1500 2048000 1024000 60000 0\nSNAP route B 110.0 1200 2048000 1024000 55000 1\nSNAP end A 130.0 2500 3072000 1024000 120000 0\nSNAP end B 130.0 1600 2048000 1024000 75000 1\nSAVE A 104857600\nSAVE B 104857600\n@@A\n{a}\n@@B\n{b}\n@@END\n";
    const m = parseMeasure(out);
    expect(resources(m, "A")).toEqual({
      cpu_pct_empty: 50,
      cpu_pct_route: 50,
      cpu_s_empty: 5,
      cpu_s_route: 10,
      cpu_psi_some_pct_empty: 0.1,
      cpu_psi_some_pct_route: 0.3,
      cpu_pin: "0",
      rss_mb: 3000,
      pss_mb: 1000,
      save_mb: 100,
    });
    expect(resources(m, "B").cpu_pct_route).toBe(20);
    expect(resources(m, "B").cpu_s_route).toBe(4);
    expect(resources(m, "B").cpu_pin).toBe("1");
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
  test("a wave fits the box's free RAM without an artificial 3-map cap, none under 8 GiB free", () => {
    expect(waveRoom(8000)).toBe(0);
    expect(waveRoom(14745)).toBe(1); // Dec 14 with Jon playing: stock A + one case
    expect(ramSlots(35726)).toBe(6); // Scales with host RAM while keeping >= 8 GiB free for live maps
    expect(waveRoom(35726)).toBe(5);
    expect(waveRoom(35726, 4)).toBe(3);
    expect(caseArgs(["a", "--empty", "30", "b", "--keep", "--libs", "/x", "--host", "ark2", "c"])).toEqual(["a", "b", "c"]);
  });
  // Stage 120: a parity build for a non-default host runs in a child forced to that host via ARK_SSH_HOST.
  test("build child spec propagates the resolved parity host into ARK_SSH_HOST (default and explicit)", () => {
    for (const host of ["offbox-a", "other-box"]) {
      const spec = buildLibsChildSpec(host, undefined, { KEEP: "1", ARK_SSH_HOST: "game-host" });
      expect(spec.env.ARK_SSH_HOST).toBe(host);
      expect(spec.env.KEEP).toBe("1");
      expect(spec.args.slice(1)).toEqual(["_build-libs", "", host]);
      expect(buildLibsChildSpec(host, "/srv/ark/libs").args).toContain("/srv/ark/libs");
    }
    const build = { arkfix: "/srv/ark/ws/live/x/libarkfix.so", livemods: "/srv/ark/ws/live/x/liblivemods.so", ark: "/srv/ark/ws/live/g/ark", hashes: {}, compiled: "compiled arkfix" };
    expect(parseBuildLibsOutput(`noise\n${BUILD_LIBS_MARKER} ${JSON.stringify(build)}\n`)).toEqual(build);
    expect(() => parseBuildLibsOutput("no marker here")).toThrow(/PARITY_BUILD_JSON/);
  });
  test("a side with its own tick rate boots at it and asks for it in the request", () => {
    const t = tickAtBoot("par-x-a", 30);
    expect(t).toContain("TestMap_par-x-a/Config/LinuxServer/Engine.ini");
    expect(t).toContain("grep -qx 'NetServerMaxTickRate=30'");
    expect(t).toContain("systemctl --user restart ark-test-par-x-a.service");
    expect(requestText("x-a", { mask: 0n, idle: 1, tick: 30 }, { empty: 5, route: 9, seed: 2 })).toContain("\ntick 30\n");
  });
  test("the wild-frozen negative control asks the probe to stop wild AI on B only, and must fail", () => {
    const c = findCase("wild-frozen");
    expect(c.expect).toBe("fail");
    expect(requestText("x-b", c.b, { empty: 5, route: 9, seed: 2 })).toContain("\nfreeze_wild 1\n");
    expect(requestText("x-a", c.a, { empty: 5, route: 9, seed: 2 })).not.toContain("freeze_wild");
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
    expect(s).toContain("journalctl --user -u ark-test-par-x-a.service");
    expect(s).toContain("arkfix: ARKFIX_MASK=");
  });

  test("matching libraries and masks pass and are printed (host output from Dec 14)", () => {
    const v = bootVerdict(`BOOT par-x-a ${ark} ${lm} 0 0\nBOOT par-x-b ${ark} ${lm} fffbdef76f5acf7f fffbdef76f5acf7f\n`, sides, { arkfix: ark, livemods: lm });
    expect(v.errors).toEqual([]);
    expect(v.lines[1]).toBe("B par-x-b: arkfix 7bf03eff9366 livemods 598d96fa6c76 mask fffbdef76f5acf7f");
  });

  test("a stale library or a missing mask aborts the wave before anything is measured", () => {
    const stale = "f14a04717b0d".padEnd(64, "0");
    const v = bootVerdict(`BOOT par-x-a ${stale} ${lm} 0 0\nBOOT par-x-b ${ark} ${lm} none none\n`, sides, { arkfix: ark, livemods: lm });
    expect(v.errors).toEqual([
      "A par-x-a: arkfix f14a04717b0d is not the build 7bf03eff9366",
      "B par-x-b: ARKFIX_MASK none, asked fffbdef76f5acf7f",
    ]);
    expect(bootVerdict("", sides.slice(0, 1), { arkfix: ark, livemods: lm }).errors).toEqual(["A par-x-a: no boot report"]);
  });

  test("a wrong booted mask fails the run: asked one, the game got or applied another (E22)", () => {
    const want = { arkfix: ark, livemods: lm };
    // The host CLI dropped --arkfix-mask and the side booted with the default mask in its env.
    expect(bootVerdict(`BOOT par-x-b ${ark} ${lm} ffffffffffffffff ffffffffffffffff\n`, sides.slice(1), want).errors).toEqual(["B par-x-b: ARKFIX_MASK ffffffffffffffff, asked fffbdef76f5acf7f"]);
    // The env had it but arkfix applied something else, or never read it.
    expect(bootVerdict(`BOOT par-x-b ${ark} ${lm} fffbdef76f5acf7f 0\n`, sides.slice(1), want).errors).toEqual(["B par-x-b: arkfix applied mask 0, asked fffbdef76f5acf7f"]);
    expect(bootVerdict(`BOOT par-x-b ${ark} ${lm} 0x0fffbdef76f5acf7f none\n`, sides.slice(1), want).errors).toEqual(["B par-x-b: arkfix never logged applying ARKFIX_MASK=fffbdef76f5acf7f (its env had it)"]);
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

test("a default with no passing record fails the parity lint", () => {
  const { parityGate } = require("./gate");
  const empty = { records: [], client_opts_unproven: { opts: [] }, client_opts_proven: [] };
  const g = parityGate(false, empty);
  expect(g.errors.some((e: string) => e.startsWith("arkfix-defaults:"))).toBe(true);
  expect(g.errors.some((e: string) => e.startsWith("stock-vs-stock:"))).toBe(true);
});

describe("boot settles before the empty window", () => {
  // Side B of run ndiwey (Dec 14, the box at the swap-slot edge): a save during the 19-minute boot pass
  // queued a save reclaim, the boot pass stopped at its pause budget and ran again 6 minutes later.
  const pass1 = "arkfix: ram/cold post-boot reclaim (observe 15 s, clients=0): rss 3609.8->1625.1 MB paged_out=2970.0 MB hot_dirty=42.5 MB hot_ws_kept=0.0 MB already_swapped=0.0 MB (33565 madvise calls, 0 errs=0, swap_stopped=true, 1158802 ms, kernel 35.8 s = 11.2 ms/MB, paused 9 x 972 s at the swap-slot edge)";
  const save = "arkfix: ram/cold save-world reclaim (observe 5 s, clients=0): rss 2155.4->1265.9 MB paged_out=959.5 MB hot_dirty=820.9 MB hot_ws_kept=295.0 MB already_swapped=1466.3 MB (38374 madvise calls, 0 errs=0, swap_stopped=false, 156936 ms, kernel 11.7 s = 11.3 ms/MB, paused 3 x 105 s at the swap-slot edge)";
  const pass2 = "arkfix: ram/cold post-boot reclaim (observe 15 s, clients=0): rss 1284.3->179.0 MB paged_out=1390.2 MB hot_dirty=25.1 MB hot_ws_kept=0.0 MB already_swapped=3303.4 MB (28620 madvise calls, 0 errs=0, swap_stopped=false, 77357 ms, kernel 14.8 s = 6.0 ms/MB, paused 2 x 15 s at the swap-slot edge)";
  const pause = "arkfix: ram/cold paging out costs 59 ms of kernel CPU per MB (normal 1-13): the slot target /swapfile-ark has 14 MB free; kernel 6.8 scans a nearly full device for every slot; pausing 15 s (swap: swapfile 8191/8191 MB p-2)";
  const journal = [
    pause,
    "arkfix: ram/cold detected SaveWorld completion (t=858.1s); scheduling zero-drift re-reclaim",
    pass1,
    pause,
    save,
    "arkfix: ram/cold learned 75.6 MB refaulted within the window into the idle set (busy 0.0 MB, idle 75.6 MB)",
    pause,
    pass2,
    "arkfix: ram/cold snapshotted read-hot working set: 164.4 MB (42092 pages, settled_rss=248.9 MB)",
  ];

  test("a side waits for its post-boot reclaim only when arkfix runs both RAM_OPT and RAM_COLD", () => {
    // Cold reclaim is off by default (lib.rs BEHAVIOR_SHORTCUTS, Dec 14), so a defaults side does not wait.
    expect(bootReclaims(findCase("arkfix-defaults").b.mask)).toBe(false);
    expect(bootReclaims(maskOf(["BIT_RAM_OPT", "BIT_RAM_COLD"], arkfixBits()))).toBe(true);
    expect(bootReclaims(0n)).toBe(false);
    expect(bootReclaims(findCase("arkfix-ram-cold").b.mask)).toBe(false);
    expect(bootReclaims(findCase("arkfix-ram-opt").b.mask)).toBe(false);
  });

  test("a side settles on its last unstopped boot pass with no queued re-reclaim left", () => {
    expect(settleWalk(journal)).toEqual({ passes: [pass1, save, pass2], settledAt: 7 });
    // Without the stop or the save, the first boot pass settles it.
    expect(settleWalk([pass1.replace("swap_stopped=true", "swap_stopped=false")]).settledAt).toBe(0);
    // A queued re-reclaim holds it until that job ran or was dropped.
    const queued = ["arkfix: ram/cold detected livemods reload; scheduling zero-drift re-reclaim", pass2];
    expect(settleWalk(queued).settledAt).toBe(null);
    expect(settleWalk([...queued, "arkfix: ram/cold livemods-reload deferred (swap guard: low); purged jemalloc/CAS cleanly, backing off"]).settledAt).toBe(2);
    expect(settleWalk(journal.slice(0, 7)).settledAt).toBe(null);
  });

  test("the rules read arkfix's own log formats", () => {
    const cold = readFileSync(resolve(import.meta.dir, "../../ark-render/crates/arkfix/src/ram/cold.rs"), "utf8");
    const ram = readFileSync(resolve(import.meta.dir, "../../ark-render/crates/arkfix/src/ram/mod.rs"), "utf8");
    for (const f of ['"arkfix: ram/cold {} reclaim (observe', "swap_stopped={}", '"arkfix: ram/cold {} deferred (swap guard:', '"arkfix: ram/cold clear_refs failed ({}); skipping pass"', 'Self::PostBoot => "post-boot"', 'Self::SaveWorld => "save-world"', 'Self::LivemodsReload => "livemods-reload"'])
      expect(cold).toContain(f);
    expect(ram).toContain('"arkfix: ram/cold detected SaveWorld completion (t={save_t:.1}s); scheduling zero-drift re-reclaim"');
    expect(ram).toContain('"arkfix: ram/cold detected livemods reload; scheduling zero-drift re-reclaim"');
  });

  test("the wait covers a boot pass stopped at the swap-slot edge and its re-run", () => {
    expect(bootReclaimWaitS("pub const PAUSE_BUDGET_MS: u64 = 15 * 60 * 1000;")).toBe(2400);
    expect(bootReclaimWaitS()).toBeGreaterThanOrEqual(600);
    expect(() => bootReclaimWaitS("nothing here")).toThrow(/PAUSE_BUDGET_MS/);
  });

  test("the settle script follows the journal of reclaiming sides with awk built from the same rules", () => {
    const s = settleScript(["p-a", "p-b", "p-c"], [false, true, true], 2400);
    expect(s.match(/^settle [ABC] p-[abc] [01] /gm)).toEqual(["settle A p-a 0 ", "settle B p-b 1 ", "settle C p-c 1 "]);
    // From this game process's start: a line from an earlier boot of the same unit never counts.
    expect(s).toContain('journalctl --user -u "$1" --since "@$3" -o cat -n all -f > "$f"');
    expect(s).toContain("follow ark-test-$2.service 2400 $(( BT + ${s:-0} / HZ ))");
    expect(s).toContain("/proc/$p/smaps_rollup");
    const awk = settleAwk("B");
    for (const r of Object.values(SETTLE_RULES)) expect(awk).toContain(r.source);
    expect(awk).toContain('print "RECLAIM B"');
    expect(s).toContain(shQuote(awk));
  });

  test("boot cost per side sums every pass before it settled", () => {
    const out = `HZ 100 BTIME 1797000000\nSETTLE A 1797257500.5 12000 25700000 4084436 4010788\n${[pass1, save, pass2].map((l) => `PASS B ${l}`).join("\n")}\nRECLAIM B\nSETTLE B 1797258718.2 30600 25700100 183296 170000\nSETTLE C 1797258718.0 9000 25700200 3000000 2900000\nNORECLAIM C\n`;
    const b = parseSettle(out);
    expect(b.A).toEqual({ secs: 500.5, cpu_s: 120, rss_mb: 3989, reclaim: null, settled: true });
    expect(b.B!.reclaim).toEqual({ passes: 3, out_mb: 5319.7, wall_s: 1393.1, kernel_s: 62.3, kernel_logged: true, pauses: 14 });
    expect(b.B!.secs).toBe(1717.2);
    expect(b.C!.settled).toBe(false);
    expect(bootText(b.B)).toBe("1717.2 s, 306 CPU-s, RSS 179 MB; reclaim 5320 MB in 3 pass(es), 1393.1 s, kernel 62.3 s, 14 pause(s) at the swap-slot edge");
    expect(bootText(b.C)).toMatch(/NOT SETTLED/);
    for (const l of ["SETTLE B 1.0 2 3 4 5", `PASS B ${pass1}`, "RECLAIM B", "NORECLAIM C"]) expect(PROGRESS_LINE.test(l)).toBe(true);
  });
});

describe("native Rust ark-server parity (--engine-b rust)", () => {
  test("rust-vs-stock case metadata is measure-only and never blocks parity gate", () => {
    const c = findCase("rust-vs-stock");
    expect(c.expect).toBe("measure");
    expect(c.a).toMatchObject({ mask: 0n, idle: 0, tick: STOCK_TICK, engine: "cpp" });
    expect(c.b).toMatchObject({ mask: 0n, idle: 0, tick: STOCK_TICK, engine: "rust" });
    expect(c.covers).toContain("games/evolved/ark-server");
    expect(c.covers).toContain("tools/parity/rust-engine.ts");
    const opts = clientOpts().filter((o) => o.on).map((o) => o.id);
    const l: Ledger = {
      client_opts_unproven: { why: "", opts },
      client_opts_proven: [],
      records: [rec("stock-vs-stock", true), rec("behavior-shortcuts", false), rec("arkfix-defaults", true), rec("low-tick-when-empty", true), rec("tick-vs-stock-30", true)],
    };
    const g = parityGate(true, l);
    expect(g.errors).toEqual([]);
    expect(g.rerun).not.toContain("rust-vs-stock");
  });

  test("CLI parsing supports --engine-b rust, --rust-bin, and --report-out", () => {
    expect(parseEngineB(["--map", "TheIsland"])).toBe("cpp");
    expect(parseEngineB(["--engine-b", "rust"])).toBe("rust");
    expect(parseEngineB(["--engine-b", "CPP"])).toBe("cpp");
    expect(() => parseEngineB(["--engine-b", "wasm"])).toThrow(/must be 'cpp' or 'rust'/);

    expect(caseArgs(["--engine-b", "rust", "--map", "TheIsland", "--empty", "60", "--route", "240", "--host", "offbox-a", "--rust-bin", "/tmp/ark-server", "--report-out", "/tmp/out.txt"])).toEqual([]);

    const plan = planRun([], ["--engine-b", "rust", "--map", "TheIsland", "--empty", "60", "--route", "240", "--host", "offbox-a"], true);
    expect(hasRustSide(plan)).toBe(true);
    expect(plan.cases).toHaveLength(1);
    expect(plan.cases[0]!.id).toBe("rust-vs-stock");
    expect(plan.cases[0]!.expect).toBe("measure");
    expect(plan.cases[0]!.a).toMatchObject({ mask: "0", idle: 0, tick: 30, reclaims: false });
    expect(plan.cases[0]!.b).toMatchObject({ mask: "0", idle: 0, tick: 30, reclaims: false });
    expect(plan.rust).toMatchObject({
      binary: `/srv/ark/parity/runs/${plan.id}/ark-server`,
      engine_b: "rust",
      tick_hz: 30,
      host: "offbox-a",
    });

    const frozenPlan = planRun(["wild-frozen"], ["--engine-b", "rust"], true);
    expect(frozenPlan.cases[0]!.b.freeze_wild).toBe(true);
    expect(hasRustSide(frozenPlan)).toBe(true);

    const moddedPlan = planRun(
      [],
      ["--engine-b", "rust", "--map", "TheIsland", "--mods", "731604991,2016338122", "--host", "offbox-a"],
      true,
    );
    expect(moddedPlan.rust?.mods).toBe("731604991,2016338122");
    expect(caseArgs(["--engine-b", "rust", "--map", "Gen2", "--mods", "none"])).toEqual([]);
    const vanillaGen2 = planRun([], ["--engine-b", "rust", "--map", "Gen2", "--mods", "none"], true);
    expect(vanillaGen2.map).toBe("Gen2");
    expect(vanillaGen2.rust?.mods).toBe("");
  });

  test("off-box ark-server build script & compute args target Linux cloud compute only", () => {
    const outRel = "target/parity/rust-build/test";
    const script = rustBuildScript(outRel);
    expect(script).toContain("games/evolved/ark-server/Cargo.toml");
    expect(script).toContain("helpers/ark-contracts");
    expect(script).toContain("games/evolved/ark-handover");
    expect(script).toContain("--target x86_64-unknown-linux-gnu --release --bin ark-server");
    expect(script).toContain("RUST_ENGINE_GLIBC");
    expect(script).toContain("RUST_ENGINE_SHA256");
    expect(script).toContain("RUST_ENGINE_BYTES");

    const args = rustComputeArgs(script, outRel);
    expect(args.slice(0, 4)).toEqual(["--need", RUST_COMPUTE_NEED, "--out", `${outRel}/**`]);
    expect(args[4]).toBe("bash");
    expect(args[5]).toBe("-c");
    expect(args[6]).toMatch(/base64 -d \| bash$/);
  });

  test("parses Rust stdout/proc samples and builds Stock-vs-Rust report with diff.ts verdict", () => {
    const stdout = [
      "ark-server [PASS] map=TheIsland boot=4060.5ms steady_rss=289.9MiB ticks=9000@30Hz mean=0.162ms p95=0.270ms p99=0.410ms max=1.200ms players_joined=0 rpcs=0 rcon=0",
      "  save_export: 39.43 MB (reparse_byte_identical=true)",
    ].join("\n");
    expect(parseRustStdout(stdout)).toEqual({
      verdict: "PASS",
      map: "TheIsland",
      cold_boot_ms: 4060.5,
      steady_rss_mib: 289.9,
      ticks: 9000,
      target_hz: 30,
      tick_mean_ms: 0.162,
      tick_p95_ms: 0.27,
      tick_p99_ms: 0.41,
      tick_max_ms: 1.2,
      save_export_mb: 39.43,
      save_reparse_identical: true,
    });

    const pa = synth(false);
    const pb = synth(true); // divergent (frozen wild dinos) -> FAIL
    const rawRust = [
      "HZ 100",
      "RUST_T0 1000.0",
      "RSAMPLE 1004.0 300 280000 260000 310000 1000 1",
      "RSAMPLE 1024.0 350 290000 270000 320000 2000 1",
      "RSAMPLE 1064.0 450 296960 276480 358400 5000 1",
      "RUST_TEND 1065.0",
      "RUST_EXIT 0",
      "RUST_CGROUP_CPU_NS 4800000000",
      "RUST_CGROUP_MEM_PEAK [not set]",
      "RUST_SAVE_BYTES 39430000",
      "@@STDOUT",
      stdout,
      "@@PARITY",
      [pa.start, ...pb.samples, { kind: "player", ok: true }, pb.end].map((r) => JSON.stringify(r)).join("\n"),
      "@@DIAG",
      '{"event":"verdict","status":"pass"}',
      "@@END",
    ].join("\n");

    const parsed = parseRustMeasure(rawRust);
    expect(parsed.exitCode).toBe(0);
    expect(parsed.cgroupCpuNs).toBe(4_800_000_000);
    expect(parsed.saveBytes).toBe(39_430_000);
    const rr = rustResources(parsed, { empty: 20, route: 40 });
    expect(rr.resources).toMatchObject({
      cpu_pct_empty: 2.5,
      cpu_pct_route: 2.5,
      cpu_s_empty: 0.5,
      cpu_s_route: 1,
      cpu_pin: "1",
      rss_mb: 290,
      pss_mb: 270,
    });
    expect(rr.peakRssMb).toBe(350);
    expect(rr.totalCpuS).toBe(4.8);

    const plan = planRun([], ["--engine-b", "rust", "--empty", "20", "--route", "40", "--host", "offbox-a"], true);
    plan.rust!.sha256 = "f".repeat(64);
    plan.rust!.size_bytes = 4_800_000;
    plan.rust!.place = "boat:bx_test";

    const v = compare(pa, parseProbe(parsed.parityJsonl));
    const stopped = parseRustMeasure("RUST_TIMEOUT\n" + rawRust);
    expect(stopped.exitCode).toBe(0);
    expect(checkRustCompletion(v, stopped)).toMatchObject({pass:false, problems:["Rust world measurement timed out"]});
    expect(checkRustCompletion(v, {...parsed, exitCode: 9}).pass).toBe(false);
    expect(checkRustCompletion(v, parsed)).toBe(v);
    expect(checkRustCompletion(v, parsed, 999999).pass).toBe(false);
    const rep = buildStockVsRustReport({
      plan,
      saveSha256: "e".repeat(64),
      probeA: pa,
      probeB: parseProbe(parsed.parityJsonl),
      verdict: v,
      resA: { cpu_pct_empty: 10, cpu_pct_route: 40, cpu_s_empty: 2, cpu_s_route: 16, cpu_pin: "0", rss_mb: 3980, pss_mb: 3800, save_mb: 38 },
      bootA: { secs: 105.2, cpu_s: 95.1, rss_mb: 3900, reclaim: null, settled: true },
      peakRssA: 4100,
      saveBytesA: 39_430_000,
      resB: rr.resources,
      bootB: rr.boot,
      peakRssB: rr.peakRssMb,
      totalCpuB: rr.totalCpuS,
      rustParsed: parsed,
    });
    expect(rep.verdict.status).toBe("FAIL");
    expect(rep.verdict.failed_count).toBeGreaterThan(0);
    expect(rep.side_a.boot_ms).toBe(105_200);
    expect(rep.side_b.boot_ms).toBe(4060.5);
    expect(rep.side_b.rss_peak_mb).toBe(350);
    expect(rep.table).toContain("Stock C++ ShooterGameServer (A) vs Native Rust ark-server (B)");
    expect(rep.table).toContain("FAIL route near_moving_frac");

    const diag = parseRustBootDiag(
      [
        '{"event":"phase","name":"bind_bpvm","detail":"packages=29 classes=24 functions=68 singletons=8 boot_ok=8 boot_err=0 static_cov=100.00% missing_static=0 runtime_missing=0"}',
        '{"event":"phase","name":"load_physics_nav","detail":"submaps=269 bodies=1347619 nav_tiles=1024 nav_indexed=242933"}',
      ].join("\n"),
    );
    expect(diag.bind_bpvm).toContain("missing_static=0");
    expect(diag.load_physics_nav).toContain("nav_indexed=242933");
  });

  test("rustServerArgs forwards synchronized startWorld and explicit waypoints when provided", () => {
    const base = {
      unitName: "par-sync-1b",
      cpuPin: "1",
      binary: "/srv/ark/parity/runs/sync/ark-server",
      workDir: "/srv/ark/parity/runs/sync/rust-side",
      map: "TheIsland",
      saveFile: "/srv/ark/parity/runs/sync/rust-side/save/TheIsland.ark",
      configDir: "/srv/ark/parity/runs/sync/rust-side/config",
      tickHz: 30,
      emptySecs: 60,
      routeSecs: 240,
      seed: 1,
    };
    const withoutSync = rustServerArgs(base);
    expect(withoutSync).not.toContain("--parity-start-world");
    expect(withoutSync).not.toContain("--parity-waypoints");

    const withSync = rustServerArgs({
      ...base,
      startWorld: 414043.8612,
      waypoints: [
        [62811.6, -269781.7, -8999.7],
        [-335225.9, 105348.0, -45715.3],
      ],
    });
    const swIdx = withSync.indexOf("--parity-start-world");
    expect(swIdx).toBeGreaterThan(-1);
    expect(withSync[swIdx + 1]).toBe("414043.861");
    const wpIdx = withSync.indexOf("--parity-waypoints");
    expect(wpIdx).toBeGreaterThan(-1);
    expect(withSync[wpIdx + 1]).toBe("62812,-269782,-9000;-335226,105348,-45715");

    const frozen = rustServerArgs({ ...base, freezeWild: true });
    expect(frozen).toContain("--freeze-wild");
    const frozenPlan = planRun(["wild-frozen"], ["--engine-b", "rust", "--map", "Gen2", "--host", "offbox-a"], true);
    expect(frozenPlan.cases[0]?.b.freeze_wild).toBe(true);
    expect(frozenPlan.map).toBe("Gen2");
  });
});

describe("stock baseline save / fast replay (--save-stock-baseline / --against-baseline --fast-rust)", () => {
  const trace = () => {
    const s = synth(false);
    return [s.start, ...s.samples, { kind: "player", ok: true }, ...(s.end ? [s.end] : [])].map((r) => JSON.stringify(r)).join("\n") + "\n";
  };
  const baseline = () =>
    buildStockBaseline({
      map: "TheIsland",
      seed: 7,
      seconds: { empty: 20, route: 40 },
      tickHz: 30,
      startWorld: 12345.678,
      waypoints: [[1, 2, 3], [4, 5, 6]],
      stockTraceJsonl: trace(),
      saveSha256: "e".repeat(64),
      saveBytes: 39_430_000,
      saveFileRemote: "/srv/ark/parity/runs/save1/rust-side/save/TheIsland.ark",
      configDirRemote: "/srv/ark/parity/runs/save1/rust-side/config",
      activeMods: "731604991",
      sideA: { boot_ms: 105_200, rss_mb: 3980, cpu_pct_route: 40, save_bytes: 39_430_000 },
    });

  test("baseline save/load round-trips <dir>/<map>.json and copyStockBaselineReport files a collected report", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-baseline-"));
    const b = baseline();
    const path = writeStockBaseline(dir, "TheIsland", b);
    expect(path).toBe(join(dir, "TheIsland.json"));
    const back = readStockBaseline(dir, "TheIsland");
    expect(back).toMatchObject({ schema: 1, mode: "stock-baseline", map: "TheIsland", seed: 7, start_world: 12345.678, save_sha256: "e".repeat(64) });
    expect(back.waypoints).toEqual([[1, 2, 3], [4, 5, 6]]);
    expect(back.stock_trace_jsonl).toContain('"kind":"start"');
    expect(() => readStockBaseline(dir, "Gen2")).toThrow(/no stock baseline/);

    const reportDir = mkdtempSync(join(tmpdir(), "parity-baseline-report-"));
    const reportPath = join(reportDir, "stock-baseline-theisland.json");
    writeFileSync(reportPath, JSON.stringify(b));
    const dir2 = mkdtempSync(join(tmpdir(), "parity-baseline-2-"));
    expect(copyStockBaselineReport(reportPath, dir2, "TheIsland")).toBe(join(dir2, "TheIsland.json"));
    expect(readStockBaseline(dir2, "TheIsland").map).toBe("TheIsland");
  });

  test("baseline dirs refuse the official records dir; flags are exclusive and --fast-rust needs a baseline", () => {
    expect(() => assertNotOfficialRecordsDir(OFFICIAL_RECORDS_DIR)).toThrow(/official parity records/);
    expect(() => writeStockBaseline(OFFICIAL_RECORDS_DIR, "TheIsland", baseline())).toThrow(/official parity records/);
    expect(() => parseBaselineArgs(["--fast-rust"])).toThrow(/only makes sense with --against-baseline/);
    expect(() => parseBaselineArgs(["--save-stock-baseline", "/tmp/a", "--against-baseline", "/tmp/b"])).toThrow(/mutually exclusive/);
    expect(parseBaselineArgs(["--against-baseline", "/tmp/base", "--fast-rust"])).toEqual({ againstDir: "/tmp/base", fastRust: true });
    expect(() => planRun([], ["--engine-b", "rust", "--save-stock-baseline", "/tmp/base"], true)).not.toThrow();
    expect(() => planRun(["stock-vs-stock"], ["--save-stock-baseline", "/tmp/base"], true)).toThrow(/--engine-b rust/);
    expect(caseArgs(["--engine-b", "rust", "--against-baseline", "/tmp/base", "--fast-rust", "--save-stock-baseline", "/tmp/b2"])).toEqual([]);
  });

  test("--against-baseline plan embeds the baseline, takes its timing, and --fast-rust adds --no-sleep argv", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-baseline-plan-"));
    writeStockBaseline(dir, "TheIsland", baseline());
    const plan = planRun([], ["--engine-b", "rust", "--map", "TheIsland", "--against-baseline", dir, "--fast-rust"], true);
    expect(plan.rust?.mode).toBe("baseline-replay");
    expect(plan.rust?.fastRust).toBe(true);
    expect(plan.rust?.baseline?.start_world).toBe(12345.678);
    expect({ empty: plan.empty, route: plan.route, seed: plan.seed }).toEqual({ empty: 20, route: 40, seed: 7 });

    const baseOpts = {
      unitName: "par-x-1b",
      cpuPin: "1",
      binary: "/srv/ark/parity/runs/x/ark-server",
      workDir: "/srv/ark/parity/runs/x/rust-side",
      map: "TheIsland",
      saveFile: "/srv/ark/parity/runs/x/rust-side/save/TheIsland.ark",
      configDir: "/srv/ark/parity/runs/x/rust-side/config",
      tickHz: 30,
      emptySecs: 20,
      routeSecs: 40,
      seed: 7,
      startWorld: plan.rust!.baseline!.start_world,
      waypoints: plan.rust!.baseline!.waypoints,
    };
    expect(rustServerArgs(baseOpts)).not.toContain("--no-sleep");
    const fast = rustServerArgs({ ...baseOpts, fastRust: true });
    expect(fast).toContain("--no-sleep");
    expect(fast[fast.indexOf("--parity-start-world") + 1]).toBe("12345.678");
    expect(fast[fast.indexOf("--parity-waypoints") + 1]).toBe("1,2,3;4,5,6");
  });

  test("baseline replay boots no Stock testmap, grades Rust against the saved trace, and returns no record", async () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-baseline-replay-"));
    writeStockBaseline(dir, "TheIsland", baseline());
    const plan = planRun([], ["--engine-b", "rust", "--map", "TheIsland", "--against-baseline", dir, "--fast-rust"], true);
    plan.rust!.sha256 = "f".repeat(64);
    const calls: string[] = [];
    const exec: Exec = async (cmd) => {
      calls.push(cmd);
      if (cmd.includes("pswpout")) return "HOST 0.2 12 45000 44 0 0.1\nCPU 0 0\nCPU 1 1\n";
      if (cmd.includes("set -o noclobber")) return `CLAIMED par-${plan.id}-1b 1\n`;
      if (cmd.includes("test -s")) return `${"e".repeat(64)}\n`;
      if (cmd.includes("RUST_T0")) {
        return [
          "HZ 100",
          "RUST_T0 1.0",
          "RSAMPLE 5.0 300 280000 260000 310000 1000 1",
          "RSAMPLE 65.0 420 296960 276480 340000 3000 1",
          "RUST_TEND 66.0",
          "RUST_EXIT 0",
          "RUST_CGROUP_CPU_NS 4500000000",
          "RUST_CGROUP_MEM_PEAK [not set]",
          "RUST_SAVE_BYTES 39430000",
          "@@STDOUT",
          "ark-server [PASS] map=TheIsland boot=4000.0ms steady_rss=290.0MiB ticks=1800@30Hz mean=0.160ms p95=0.250ms p99=0.400ms max=0.900ms players_joined=0 rpcs=0 rcon=0",
          "@@PARITY",
          trace(),
          "@@DIAG",
          '{"event":"verdict","status":"pass"}',
          "@@END",
        ].join("\n");
      }
      return "";
    };
    const lines: string[] = [];
    const res = await runBaselineReplayPlan(plan, "/srv/ark/parity/runs/replay1", exec, { say: (m) => lines.push(m), status: () => {}, stopping: () => false });
    expect(res.records).toEqual([]);
    expect(res.unexpected).toEqual([]);
    expect(lines[0]).toBe(BASELINE_REPLAY_HEADER);
    expect(calls.some((c) => c.includes("ark testmap up"))).toBe(false);
    expect(calls.some((c) => c.includes("--no-sleep"))).toBe(true);
    expect(calls.some((c) => c.includes(`RuntimeMaxSec=${RUST_UNIT_RUNTIME_MAX_SEC}`))).toBe(true);
    expect(calls.some((c) => c.includes("systemctl --user stop 'ark-test-par-"))).toBe(true);
    const rep = JSON.parse(res.reports["baseline-replay-theisland.json"]!);
    expect(rep.mode).toBe("baseline-replay");
    expect(rep.verdict.status).toBe("PASS");
    expect(rep.table).toContain(BASELINE_REPLAY_HEADER);
    expect(Object.keys(res.reports).sort()).toContain("baseline-replay-theisland.txt");
  });
});

describe("remote ark-server TTL scope and --maps batch", () => {
  test("remote ark-server runs under a RuntimeMaxSec=1800 systemd-run unit (and teardown stops it)", () => {
    expect(RUST_UNIT_RUNTIME_MAX_SEC).toBe(1800);
    const prefix = rustSystemdRunPrefix("par-x-1b", "1", "/srv/ark/parity/runs/x/rust-side");
    expect(prefix).toContain("systemd-run --user --quiet --unit='ark-test-par-x-1b.service'");
    expect(prefix).toContain("-p RuntimeMaxSec=1800");
    expect(prefix).toContain("-p AllowedCPUs='1'");
    const script = rustMeasureScript({
      unitName: "par-x-1b",
      cpuPin: "1",
      binary: "/srv/ark/parity/runs/x/ark-server",
      workDir: "/srv/ark/parity/runs/x/rust-side",
      map: "TheIsland",
      saveFile: "/srv/ark/parity/runs/x/rust-side/save/TheIsland.ark",
      configDir: "/srv/ark/parity/runs/x/rust-side/config",
      tickHz: 30,
      emptySecs: 20,
      routeSecs: 40,
      seed: 1,
    });
    expect(script).toContain("-p RuntimeMaxSec=1800");
    expect(script).toContain("deadline=$(( $(date +%s) + 360 ))");
    expect(script).toContain("systemctl --user stop 'ark-test-par-x-1b.service'");
  });

  test("--maps parsing, per-map plans, concurrent fan-out, scoreboard, and failure propagation", async () => {
    expect(parseMaps([])).toEqual([]);
    expect(parseMaps(["--maps", " TheIsland, Gen2 ,TheIsland,ScorchedEarth "])).toEqual(["TheIsland", "Gen2", "ScorchedEarth"]);
    expect(() => parseMaps(["--maps"])).toThrow(/needs a comma-separated/);
    expect(() => parseMaps(["--maps", " , "])).toThrow(/at least one map/);
    expect(caseArgs(["--engine-b", "rust", "--maps", "TheIsland,Gen2"])).toEqual([]);

    const plans = plansForMaps([], ["--engine-b", "rust", "--maps", "TheIsland,Gen2,ScorchedEarth", "--empty", "5", "--route", "9"], true);
    expect(plans.map((p) => p.map)).toEqual(["TheIsland", "Gen2", "ScorchedEarth"]);
    expect(new Set(plans.map((p) => p.id)).size).toBe(3);
    expect(plans.every((p) => hasRustSide(p) && p.empty === 5 && p.route === 9)).toBe(true);
    expect(() => plansForMaps([], ["--engine-b", "rust", "--maps", "TheIsland", "--map", "Gen2"], true)).toThrow(/ambiguous/);

    let active = 0;
    let maxActive = 0;
    const rows = await runMapsBatch(plans, async (plan) => {
      active++;
      maxActive = Math.max(maxActive, active);
      await new Promise((r) => setTimeout(r, 15));
      active--;
      if (plan.map === "Gen2") throw new Error("Gen2 blew up");
      return { ok: true, detail: "done" };
    });
    expect(maxActive).toBeGreaterThan(1);
    expect(rows.map((r) => [r.map, r.ok])).toEqual([
      ["TheIsland", true],
      ["Gen2", false],
      ["ScorchedEarth", true],
    ]);
    expect(rows[1]!.detail).toContain("Gen2 blew up");
    const board = formatMapsScoreboard(rows);
    expect(board).toContain("maps scoreboard:");
    expect(board).toContain("Gen2");
    expect(board).toContain("FAIL");
    expect(board).toContain("2/3 map(s) passed");
  });
});

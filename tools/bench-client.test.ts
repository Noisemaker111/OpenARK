import { describe, expect, test } from "bun:test";
import { frameWindow, parseDiagDelta, schedule } from "./bench-client.ts";
import { checkedLeaves, groupedLeaves } from "./bench-client-stacks.ts";
import { backgroundCpuPct, systemCpu } from "./kit/process-sample-win32.ts";

const line = (o: object) => JSON.stringify(o);

test("background load excludes idle and the measured game across all cores", () => {
  const a = { idle: 1e7, total: 2e7 }, b = { idle: 2e7, total: 6e7 };
  expect(backgroundCpuPct(a, b, 2)).toBe(25);
  expect(backgroundCpuPct(a, a, 0)).toBeNull();
  expect(backgroundCpuPct(null, b, 0)).toBeNull();
  expect(backgroundCpuPct(a, b, 7)).toBeNull();
  if (process.platform === "win32") expect(systemCpu()?.total).toBeGreaterThan(0);
});

test("sampler pairs reverse order and cannot mix treatments", () => {
  const args = ["--sampler-pairs", "3"];
  const legs = schedule(options(args));
  expect(legs.map(l => l.disabled)).toEqual([false,true,true,false,false,true]);
  expect(legs.map(l => l.pair)).toEqual([1,1,2,2,3,3]);
  for (const flag of ["--profile-walk", "--compare", "--open-control", "--no-load-sampler"])
    expect(() => options([...args, flag])).toThrow();
  for (const value of ["0", "1.5", "6"]) expect(() => options(["--sampler-pairs", value])).toThrow();
});

test("exact leaf counts keep unsymbolized and missing samples separate", () => {
  const data = checkedLeaves([[4097, 3], [4098, 4], [8192, 1]], 10)!;
  expect(data.missing).toBe(2);
  expect(groupedLeaves(data, new Map([["0x1001", "Free+0x1"], ["0x1002","Free+0x2"]]))).toEqual([
    {name:"Free", samples:7, pct:70}, {name:"0x2000", samples:1, pct:10}
  ]);
  expect(checkedLeaves(undefined, 2)).toBeUndefined();
  for (const rows of [[[1, 3]], [[1, 1], [1, 1]], [[-1, 1]], [[1, 0]], [[1,"2"]]])
    expect(() => checkedLeaves(rows, 2)).toThrow();
});

test("frame totals require a single complete PID-labelled interval, independent of heartbeats", () => {
  const label = "live:walk-22";
  const f = { kind: "live_frames", label, secs: 15.03, frames: 851, p50_ms: 16, p95_ms: 21, p99_ms: 29, gt_ms: 8, rt_ms: 4, gpu_ms: 0 };
  const rows = [line({ ...f, label: "live:walk-2" }), line({ kind: "heartbeat", gpu_ms: 15 }), line(f)];
  expect(frameWindow(rows.join("\n"), label, 15)).toMatchObject({ frames: 851, p95Ms: 21, gtSamples: 0, gpuTimelineMs: null });
  expect(frameWindow(line(f), label, 15).cpuMsPerFrame).toBeNull();
  expect(frameWindow(line({...f, cpu_100ns: 851 * 345000}), label, 15).cpuMsPerFrame).toBe(34.5);
  expect(frameWindow([...rows, line({ kind: "load_profile", label, gt_samples: 6011, sampler_suspended_ms: 291 })].join("\n"), label, 15))
    .toMatchObject({ gtSamples: 6011, suspendedMs: 291 });
  for (const invalid of ["", rows.slice(0,2).join("\n"), rows.join("\n")+"\n"+line(f), line({...f,secs: 10}), line({...f,frames: 0}),line({...f,secs: 21})])
    expect(() => frameWindow(invalid, label, 15)).toThrow();
});

test("no stack sampling and diagnostic walks cannot be mixed", () => {
  expect(() => options(["--profile-walk", "--no-load-sampler"])).toThrow();
  expect(() => options(["--profile-walk", "--frames"])).toThrow();
  expect(options(["--frames", "--no-load-sampler"]).frames).toBe(true);
});

describe("parseDiagDelta", () => {
  test("aggregates load shares, heartbeat medians and hitches from one run delta", () => {
    const text = [
      line({
        kind: "load_profile",
        label: "load_map:/Game/Maps/TheIslandSubMaps/TheIsland",
        dur_ms: 10000,
        gt_samples: 1000,
        top_gt: ["FWindowsPlatformFile::OpenRead (40%)", "0x22db200 (10%)", "Other (5%)"],
      }),
      line({
        kind: "load_profile",
        label: "browse:+load_map:/Game/Maps/MainMenu",
        dur_ms: 500,
        gt_samples: 100,
        top_gt: ["FWindowsPlatformFile::OpenRead (99%)"],
      }),
      line({
        kind: "load_profile",
        label: "browse:+load_map:/game/maps/theislandsubmaps/theisland+load_game_mods",
        dur_ms: 2000,
        gt_samples: 400,
        top_gt: ["FWindowsPlatformFile::OpenRead (25%)", "FindPackageFileWithoutExtension (10%)"],
      }),
      line({ kind: "heartbeat", in_body: true, loading: false, gt_ms: 7, rt_ms: 3, gpu_ms: 16, ram_ws_bytes: 5 * 1048576 }),
      line({ kind: "heartbeat", in_body: true, loading: false, gt_ms: 9, rt_ms: 5, gpu_ms: 18, ram_mb: 6000 }),
      line({ kind: "heartbeat", in_body: false, loading: false, gt_ms: 999, gpu_ms: 999 }),
      line({ kind: "hitch", frame_ms: 250 }),
      line({ kind: "hitch", frame_ms: 40 }),
      line({ kind: "stream_stats", l2_bytes: 12345 }),
      "not json",
    ].join("\n");
    const d = parseDiagDelta(text, "TheIsland");
    expect(d.loadMs).toBe(12000);
    expect(d.findPackageSharePct).toBeCloseTo(10); // (1000*10% + 400*10%) / 1400
    expect(d.openReadSharePct).toBeCloseTo(35.71, 1); // (1000*40% + 400*25%) / 1400
    expect(d.gtMsMedian).toBe(9); // upper median of [7, 9]
    expect(d.gpuMsMedian).toBe(18);
    expect(d.ramMedianMiB).toBe(6000); // upper median of [5, 6000]
    expect(d.hitches).toBe(2);
    expect(d.maxFrameMs).toBe(250);
    expect(d.l2Bytes).toBe(12345);
  });

  test("empty delta yields zeroes and nulls, not NaN", () => {
    const d = parseDiagDelta("", "TheIsland");
    expect(d.loadMs).toBe(0);
    expect(d.findPackageSharePct).toBeNull();
    expect(d.gtMsMedian).toBeNull();
    expect(d.hitches).toBe(0);
  });
});

import { options, summarize, verifyLoad, delta } from "./bench-client.ts";
import { processMeter } from "./kit/process-sample-win32.ts";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

test("default is a single current launch, and stock is labelled opts-off", () => {
  expect(options([]).variants).toEqual(["now"]);
  expect(options(["--compare"]).variants).toEqual(["now", "base", "opts-off"]);
  expect(options(["--variants", "stock"]).variants).toEqual(["opts-off"]);
  for (const args of [
    ["--seconds", "Infinity"],
    ["--seconds", "61"],
    ["--variants", "bad"],
    ["--slot", "oops"],
  ])
    expect(() => options(args)).toThrow();
});

test("wrong slot, missing scope, mixed builds and unlisted functions cannot report fake numbers", () => {
  const text = [
    line({ kind: "boot", cmd: "TheIsland?listen -unattended" }),
    line({ kind: "payload_loaded", sha256: "client", hooks: 104 }),
    line({
      kind: "load_profile",
      label: "browse:+load_map:/game/maps/theislandsubmaps/theisland+load_game_mods",
      dur_ms: 43152,
      gt_samples: 400,
    }),
  ].join("\n");
  expect(verifyLoad(text, "TheIsland", "client")).toMatchObject({ loadMs: 43152, findPackageSharePct: null });
  expect(() => verifyLoad(text, "TheIsland", "other")).toThrow();
  expect(() => verifyLoad(text + "\n" + text, "TheIsland", "client")).toThrow();
  expect(() => verifyLoad(text.replace("theisland+", "theisland2+"), "TheIsland", "client")).toThrow();
});

test("short input acknowledgements and failed counters cannot pass as 15 seconds", () => {
  const a = { ms: 0, cpu: 2, ws: 1048576, privateBytes: 1, peak: 1, read: 0, written: 1 };
  const b = { ...a, ms: 15000, cpu: 32, read: 15 };
  expect(summarize([a, b], 15)).toMatchObject({ cpuCores: 2, processReadBytes: 15, wsPeakMiB: 1 });
  expect(() => summarize([a, { ...b, ms: 1700 }], 15)).toThrow();
  expect(() => summarize([a, { ...b, cpu: 2 }], 15)).toThrow();
  expect(() => summarize([], 15)).toThrow();
});

test("diag offsets are bytes even after non-ASCII messages", () => {
  const dir = mkdtempSync(join(tmpdir(), "client-"));
  try {
    const file = join(dir, "diag");
    writeFileSync(file, "join · 世界\nnew");
    expect(delta(file, Buffer.byteLength("join · 世界\n"))).toBe("new");
    expect(() => delta(file, 99)).toThrow();
  } finally {
    rmSync(dir, { recursive: true });
  }
});

test.skipIf(process.platform !== "win32")("Win64 process counters read this process", () => {
  const m = processMeter(process.pid);
  try {
    const sample = m.read();
    expect(sample.ws).toBeGreaterThan(0);
    expect(sample.peak).toBeGreaterThanOrEqual(sample.ws);
    expect(sample.privateBytes).toBeGreaterThan(0);
  } finally {
    m.close();
  }
});

import { installedFiles } from "./bench-client-build.ts";
import { mkdirSync } from "node:fs";
import { createHash } from "node:crypto";

test("current boot log covers a missing load_profile event without mixing menu time", () => {
  const text = [line({ kind: "boot", cmd: "TheIsland?listen" }), line({ kind: "payload_loaded", sha256: "a" })].join("\n");
  const log =
    "diag: LOAD_PROFILE browse:+load_map:/Game/maps/theislandsubmaps/theisland+load_game_mods 60133ms samples=24235 suspended=2087ms assets=36270 | incl: other | leaves: FWindowsPlatformFile::OpenRead (4%), 0x22db200 (4%)";
  expect(verifyLoad(text, "TheIsland", "a", log)).toMatchObject({
    loadMs: 60133,
    loadSamples: 24235,
    suspendedMs: 2087,
    openReadSharePct: 4,
    findPackageSharePct: 4,
  });
  expect(() => verifyLoad(text, "TheIsland", "a", log.replace("theisland+", "menu+"))).toThrow();
});

test("reuse checks the active version, matched pair, symbols, manifest, game and installer", () => {
  const win64 = mkdtempSync(join(tmpdir(), "bench-client-"));
  try {
    const p = join(win64, "ark-payload");
    mkdirSync(p);
    const launcher = join(win64, "launcher.exe");
    const state = join(p, "state.json");
    writeFileSync(state, JSON.stringify({ active_version: 1020 }));
    const files = [
      join(win64, "d3d11.dll"),
      join(p, "payload-v1020.dll"),
      join(win64, "ark_symbols.bin"),
      join(p, "payload-v1020.manifest.json"),
      join(win64, "ShooterGame.exe"),
      launcher,
    ];
    files.forEach((file) => writeFileSync(file, "original"));
    const sha = createHash("sha256").update("original").digest("hex").slice(0, 12);
    const stamp = {
      version: "v0.1.20",
      buildId: "test",
      loaderSha12: sha,
      payloadSha12: sha,
      symbolsSha12: sha,
      stagedAt: "test",
    };
    const expected = installedFiles(win64, launcher, stamp);
    for (const [i, file] of files.entries()) {
      writeFileSync(file, "changed");
      if (i < 3) expect(() => installedFiles(win64, launcher, stamp)).toThrow();
      else expect(installedFiles(win64, launcher, stamp)).not.toEqual(expected);
      writeFileSync(file, "original");
    }
    writeFileSync(state, JSON.stringify({ active_version: 1020, pending_probe: 1020 }));
    expect(() => installedFiles(win64, launcher, stamp)).toThrow();
  } finally {
    rmSync(win64, { recursive: true });
  }
});

import { references } from "./bench-client.ts";
test("historical rows are labelled and different fixtures are refused", () => {
  const result = {
    run: "r",
    map: "TheIsland",
    slot: "rig-1",
    seconds: 15,
    elapsedMs: 15001,
    rows: options(["--compare"]).variants.map((variant) => ({ variant, ok: true, saveSha: "a" })),
  };
  const rows = references(result, "TheIsland", "rig-1", 15, "a");
  expect(rows.map((r) => r.variant)).toEqual(["base", "opts-off"]);
  expect(rows.every((r) => r.recorded)).toBeTrue();
  expect(() => references(result, "TheIsland", "rig-1", 15, "b")).toThrow();
  expect(() => references(result, "TheIsland", "rig-2", 15, "a")).toThrow();
  expect(() => references(result, "TheIsland", "rig-1", 10, "a")).toThrow();
});

test("reports elapsed Windows opens only for the matching load, not menu or sampler estimates", () => {
  const text = [
    line({ kind: "boot", cmd: "TheIsland?listen" }),
    line({ kind: "payload_loaded", sha256: "a" }),
    line({ kind: "load_profile", label: "load_map:TheIsland", dur_ms: 400, gt_samples: 120 }),
  ].join("\n");
  const log =
    'diag: WINDOWS_OPEN load_map:MainMenu {"asset":55}\n' +
    'diag: WINDOWS_OPEN browse:+load_map:/Game/maps/theisland+load_game_mods {"asset":100,"asset_us":201245}';
  expect(verifyLoad(text, "TheIsland", "a", log).windowsOpen).toEqual({ asset: 100, asset_us: 201245 });
  expect(verifyLoad(text, "TheIsland", "a").windowsOpen).toBeNull();
});

import { openMeans } from "./bench-client.ts";

test("Windows holdout means use disjoint calls and never divide by zero", () => {
  expect(openMeans({ asset: 100, asset_us: 700, control: 10, control_us: 250 })).toEqual({ controlUs: 25, eligibleUs: 5 });
  expect(openMeans({ asset: 100, asset_us: 700 })).toBeNull();
  expect(openMeans({ asset: 10, asset_us: 700, control: 10, control_us: 700 })).toBeNull();
});

import { confirmMovement } from "./bench-client.ts";
test("first spawn needs horizontal movement, not the spawn animation", () => {
  const at = (x: number, z: number): { pos: [number, number, number] } => ({ pos: [x, 0, z] });
  const frames = [at(0, 30), at(0, 45), at(80, 45)];
  expect(confirmMovement(at(0, 0), () => frames.shift()!, performance.now() + 500)).toEqual(at(80, 45));
  expect(() => confirmMovement(at(0, 0), () => at(0, 35), 0)).toThrow();
});

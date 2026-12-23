import { expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { addUp, checkSize, formatPlay, freezeBeat, freezeCauses, lookAround, missing, parseFrames, readPlayEvents, saved, SCENES, SWITCH_SCENES, SWITCHES, countStarts } from "./perf-loop.ts";

const at = (fps: number, gpu: number) => ({ fps, gpu, gt: 5, rt: 5, p99: 0 });

test("reads the client's frame line, and refuses one without numbers", () => {
  expect(parseFrames("diag: LIVE_FRAMES live:x 5.0s frames=290 fps=58.0 p50=17ms p95=20ms p99=24ms max=31ms gt=11.3ms rt=9.8ms gpu=17.0ms over100ms=0")).toEqual({ fps: 58, gt: 11.3, rt: 9.8, gpu: 17, p99: 24 });
  expect(parseFrames("diag: LIVE_FRAMES live:x no frames")).toBeNull();
  expect(parseFrames(undefined)).toBeNull();
});

test("a saving is measured against both neighbours, so slow drift does not count as one", () => {
  const row = { scene: "home", name: "n", kind: "cost" as const };
  const real = saved({ ...row, before: at(50, 20), on: at(100, 10), after: at(50, 20) });
  expect(real).toEqual({ frame: 10, gpu: 10, noise: 0 });
  // 20 ms, 16 ms, 12 ms: the game got faster by itself; nothing was saved and the noise says so.
  const drift = saved({ ...row, before: at(1000 / 20, 20), on: at(1000 / 16, 16), after: at(1000 / 12, 12) });
  expect(drift.frame).toBeCloseTo(0, 6);
  expect(drift.noise).toBeCloseTo(8, 6);
});

test("switches run only on scenes that may be tuned on, and each one really changes something", () => {
  for (const n of SWITCH_SCENES) expect(SCENES.find((s) => s.name === n && !s.aside), n).toBeDefined();
  for (const w of SWITCHES) expect(w.on, w.name).not.toBe(w.off);
});

test("freezes on a fixed frame count are called out, scattered ones are not", () => {
  const sweep = [1000, 1060, 1120, 1240, 1300, 1377, 1437, 1497, 1677, 1737];
  expect(freezeBeat(sweep)?.every).toBe(60);
  expect(freezeBeat([10, 77, 130, 291, 340, 463, 502, 611, 780, 853])).toBeNull();
  expect(freezeBeat([60, 120, 180])).toBeNull();
});

test("adds up what the freezes were spent on, worst first", () => {
  const causes = freezeCauses([
    { frame_ms: 200, gt_chains: ["A > B (50%)"], rt_chains: ["W (90%)"] },
    { frame_ms: 400, gt_chains: ["A > B (75%)", "odd line"] },
    { frame_ms: 300 },
  ]);
  expect(causes).toEqual([{ what: "game: A > B", ms: 400, freezes: 2 }, { what: "draw: W", ms: 180, freezes: 1 }]);
});

test("a recording carries on with the scenes it has no good row for", () => {
  const rows = SCENES.slice(0, 3).map((s, i) => JSON.stringify({ kind: "clean", scene: s.name, ...(i === 1 ? { error: "x" } : {}) })).join("\n");
  expect(missing(rows, "clean", SCENES.slice(0, 4)).map((s) => s.name)).toEqual([SCENES[1]!.name, SCENES[3]!.name]);
  expect(missing("", "frames", SCENES)).toEqual(SCENES);
});

test("a run at the wrong size is refused", () => {
  const png = (w: number, h: number) => {
    const b = new Uint8Array(24);
    new DataView(b.buffer).setUint32(16, w);
    new DataView(b.buffer).setUint32(20, h);
    return b;
  };
  expect(() => checkSize(png(1920, 1080))).not.toThrow();
  expect(() => checkSize(png(1024, 768))).toThrow("1024x768");
});

test("play reports no data when the diagnostic log is missing", () => {
  const dir = mkdtempSync(join(tmpdir(), "perf-loop-missing-"));
  try {
    const events = readPlayEvents(join(dir, "ark-render-diag.jsonl"));
    expect(events).toEqual([]);
    expect(formatPlay(events)).toEqual(["no data to show"]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("play prints dashes instead of NaN for slots with fewer than two heartbeats", () => {
  const lines = formatPlay([
    { kind: "heartbeat", ts: 1_700_000_000, t_ms: 1000, frames: 100, frame_ms: 16, gt_ms: 10, rt_ms: 8, gpu_ms: 14 },
    { kind: "hitch", ts: 1_700_000_300, t_ms: 301_000, frames: 500, frame_ms: 250, gt_ms: 0, rt_ms: 0, gpu_ms: 0 },
  ]);
  expect(lines.join("\n")).not.toContain("NaN");
  expect(lines[1]).toMatch(/^\d\d:\d\d\s+-\s+10\.0\s+8\.0\s+14\.0\s+-\s+-\s+-\s+-\s+0$/);
  expect(lines[2]).toMatch(/^\d\d:\d\d\s+-\s+-\s+-\s+-\s+-\s+-\s+-\s+-\s+1 \(250 ms\)$/);
  // Two heartbeats with identical timestamps produce non-finite fps -> still "-" instead of Infinity/NaN.
  const sameTs = formatPlay([
    { kind: "heartbeat", ts: 1_700_000_000, t_ms: 1000, frames: 100, frame_ms: 16, gt_ms: 10, rt_ms: 8, gpu_ms: 14 },
    { kind: "heartbeat", ts: 1_700_000_010, t_ms: 1000, frames: 200, frame_ms: 16, gt_ms: 10, rt_ms: 8, gpu_ms: 14 },
  ]);
  expect(sameTs.join("\n")).not.toMatch(/NaN|Infinity/);
  expect(sameTs[1]).toMatch(/^\d\d:\d\d\s+-\s+10\.0\s+8\.0\s+14\.0\s+-\s+-\s+-\s+-\s+0$/);
});

test("start-up crashes are counted per kind", () => {
  const at = "2026-12-22T00:00:00Z";
  expect(countStarts([{ kind: "ours", at, secs: 7, crash: "a.dmp" }, { kind: "ours", at, secs: 25 }, { kind: "off", at, secs: 25 }])).toEqual({ ours: { starts: 2, crashes: 1 }, off: { starts: 1, crashes: 0 } });
});

test("a program's engines on the card are added up, the busiest program first", () => {
  expect(addUp(["1.5 dwm", "20 electron", "", "2.5 dwm", "x y"])).toEqual([["electron", 20], ["dwm", 4]]);
});

test("a spot is looked at from every side, and once by night", () => {
  const views = lookAround([1, 2, 3]);
  expect(views.map((v) => v.look[0])).toEqual([0, 90, 180, 270, 0]);
  expect(new Set(views.map((v) => v.name)).size).toBe(5);
  expect(views.filter((v) => v.hour)).toHaveLength(1);
});

test("play shows who used the card, the screen's rate and the PC's load where the client logs them", () => {
  const beat = (t: number) => ({ kind: "heartbeat", ts: 1_800_000_000 + t, t_ms: t * 1000, frames: t * 60, frame_ms: 16, gt_ms: 9, rt_ms: 8, gpu_ms: 16.5, card_ark_pct: 60, card_others_pct: 5, screen_hz: 60, pc_busy_pct: 40 });
  expect(formatPlay([beat(0), beat(10), beat(20)])[1]).toMatch(/60\.0\s+9\.0\s+8\.0\s+16\.5\s+60\.0\s+5\.0\s+60\.0\s+40\.0\s+0$/);
});

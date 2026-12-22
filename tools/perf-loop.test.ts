import { expect, test } from "bun:test";
import { checkSize, freezeBeat, freezeCauses, missing, parseFrames, saved, SCENES, SWITCH_SCENES, SWITCHES } from "./perf-loop.ts";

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

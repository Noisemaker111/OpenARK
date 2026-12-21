import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { applyPreset, coreGroups, liveDifferences, playerPreset, stagePreset } from "./client-work-settings.ts";
import { measureWork } from "./client-work.ts";
import { workingSetPages } from "./kit/resident-win32.ts";

const profile = [
  "[/Script/ShooterGame.ShooterGameUserSettings]",
  "ResolutionSizeX=1600",
  "ResolutionSizeY=900",
  "FullscreenMode=2",
  "GroundClutterDensity=1.000000",
  "bMotionBlur=False",
  "MusicAudioVolume=0.6",
  "[ScalabilityGroups]",
  ...coreGroups.map((k, i) => k + "=" + (i === 0 ? 73 : 2)),
  "[ServerSettings]",
  "ServerPassword=irrelevant",
  "sg.ShadowQuality=0",
].join("\r\n");
const rig = profile
  .replace("1600", "960")
  .replace("900", "540")
  .replace("=73", "=50")
  .replace("0.6", "0")
  .replace("irrelevant", "rig");
const preset = playerPreset(profile);
const quality = Object.fromEntries(coreGroups.map((k) => [k, Number(preset[k])]));
quality["r.ScreenPercentage"] = 73;

test("player graphics replace the rig preset without importing other settings", () => {
  const out = applyPreset(rig, preset);
  expect(playerPreset(out)).toEqual(preset);
  expect(out).toContain("MusicAudioVolume=0\r\n");
  expect(out).toContain("ServerPassword=rig");
  expect(out).not.toContain("irrelevant");
  expect(out).toContain("FrameRateLimit=60.000000");
  expect(applyPreset(out, preset)).toBe(out);
  expect(() => playerPreset(profile.replace("ResolutionSizeX", "missing"))).toThrow();
  expect(() => playerPreset(profile.replace("=73", "=73\r\nsg.ResolutionQuality=50"))).toThrow();
});

test("rig file survives game writes and a stale backup prevents restaging", () => {
  const home = mkdtempSync(join(tmpdir(), "client-preset-"));
  try {
    const path = join(home, "settings.ini");
    writeFileSync(path, rig);
    const restore = stagePreset(path, preset);
    try {
      expect(() => stagePreset(path, preset)).toThrow();
      writeFileSync(path, "game changed settings");
    } finally {
      restore();
    }
    expect(readFileSync(path, "utf8")).toBe(rig);
    expect(readdirSync(home)).toHaveLength(1);
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

test("live override, missing group and unreadable resolution invalidate the capture", () => {
  const live = {
    ResolutionSizeX: "1600",
    ResolutionSizeY: "900",
    FullscreenMode: "2",
    GroundClutterDensity: "1",
    bMotionBlur: "false",
  };
  expect(liveDifferences(preset, live, quality)).toEqual([]);
  expect(liveDifferences(preset, { ...live, ResolutionSizeX: "960" }, quality)).toEqual(["ResolutionSizeX"]);
  expect(liveDifferences(preset, live, { ...quality, "sg.TextureQuality": 0 })).toEqual(["sg.TextureQuality"]);
  expect(liveDifferences(preset, live, {})).toContain("r.ScreenPercentage");
});
test("game ticks and rendered frames have separate denominators and partial work fails", () => {
  const row = {
    kind: "live_frames",
    frame_source: "rhi_end_frame",
    frames: 118,
    game_ticks: 120,
    cycles: 14160,
    cpu_100ns: 1200000,
    secs: 10,
  };
  expect(measureWork(row, 120)).toMatchObject({ cyclesPerFrame: 120, cyclesPerTick: 118, cpuMsPerTick: 1 });
  expect(measureWork({ ...row, frame_source: "engine_tick" }, 120)).toMatchObject({ frames: null, cyclesPerFrame: null });
  expect(() => measureWork(row, 119)).toThrow();
  expect(() => measureWork({ ...row, cycles: 0 }, 120)).toThrow();
  expect(() => measureWork({ ...row, frames: 0 }, 120)).toThrow();
});
test("working set blocks distinguish potentially shared pages from actual sharing", () => {
  const bytes = new BigUint64Array([4n, 4n, 256n + 32n + 2n, 256n + 64n + 2n, 0x12345001n]);
  expect(workingSetPages(bytes)).toEqual({
    totalMiB: 4 / 256,
    nonShareableMiB: 2 / 256,
    shareableMiB: 2 / 256,
    sharedBySeveralMiB: 1 / 256,
    executableMiB: 2 / 256,
    writableOrCopyOnWriteMiB: 1 / 256,
  });
  expect(() => workingSetPages(bytes.subarray(0, 3))).toThrow();
});
import { gaps, heapPair, type Observation } from "./client-work-review.ts";
test("comparison needs actual renderer counts, equal quality, pose and completed camera input", () => {
  const pose = { phase: "in_world", map: "TheIsland", pos: [1, 2, 3], rotation: [0, 0, 0] };
  const a: Observation = {
    label: "sweep1-55",
    screen: "in_world",
    gameTicks: 600,
    frames: 600,
    from: pose,
    to: pose,
    qualityFailures: [],
    row: {
      frames: 600,
      game_ticks: 600,
      sweep_views: 600,
      quality,
      quality_stable: true,
      frame_source: "rhi_end_frame",
      submitted: { start: 0, end: 600, draws: 2000, repeat_candidates: 230 },
      secs: 10,
      cycles: 100,
      cpu_100ns: 300,
      p99_ms: 20,
    },
    engines: { busy3dPct: 10 },
    meterWindowMs: 10040,
    processReadBytes: 40,
    processWriteBytes: 0,
    resident: { nonShareableMiB: 50 },
    peakSampledWsMiB: 150,
  };
  const b = { ...a, label: "sweep2-55" };
  const control: Observation = { ...a, row: { ...a.row, small_heap: "native" } };
  const pool: Observation = { ...b, row: { ...b.row, small_heap: "pool",
    submitted: { ...b.row.submitted!, start: 690, end: 1290 } } };
  expect(heapPair(control, pool).reasons).toEqual([]);
  expect(heapPair(control, b).reasons).toContain("missing control or pool");
  expect(heapPair(pool, control).reasons).toContain("different process or overlapping intervals");
  expect(heapPair(control, { ...pool, row: { ...pool.row, submitted: { ...pool.row.submitted!, draws: 1500 } } })
    .reasons).toContain("draw totals differ by over 2%");
  expect(gaps(a, b)).toEqual([]);
  expect(gaps(a, { ...b, row: { ...b.row, submitted: null } })).toContain("missing or mismatched submitted work");
  expect(gaps(a, a)).toContain("different scene or reused interval");
  expect(gaps(a, { ...b, row: { ...b.row, frame_source: "engine_tick" } })).toContain("no independent render count");
  expect(gaps(a, { ...b, row: { ...b.row, sweep_views: 599 } })).toContain("missing camera steps");
  expect(gaps(a, { ...b, engines: { busy3dPct: null } })).toContain("missing 3D coverage");
  expect(gaps(a, { ...b, to: { ...pose, pos: [1, 2, 4] } })).toContain("different survivor state");
  expect(gaps(a, { ...b, row: { ...b.row, quality: { ...quality, "r.ScreenPercentage": 50 } } })).toContain("different quality");
  expect(gaps(a, { ...b, screen: "inventory" })).toContain("wrong screen");
});
test("an already written menu receipt matches the new boot only", async () => {
  const home = mkdtempSync(join(tmpdir(), "client-menu-"));
  try {
    const path = join(home, "events.jsonl");
    const line = JSON.stringify({ kind: "ui_screen", screen: "main_menu" }) + "\n";
    writeFileSync(path, line);
    const { menu } = await import("./client-work.ts");
    await expect(menu(path, 0, 1000)).resolves.toBeUndefined();
    await expect(menu(path, line.length, 30)).rejects.toThrow("Missing main menu");
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

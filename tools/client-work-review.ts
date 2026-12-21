// Review repeated windows in one game session. This can disqualify a comparison.
// It cannot prove equal rendered images, equal simulation state or a speedup.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual as equal } from "node:util";
import { coreGroups } from "./client-work-settings.ts";

type View = {
  phase: string;
  map: string;
  pos: number[];
  rotation: number[];
  inventory?: number;
  mode?: number;
  riding?: boolean;
};
export type Observation = {
  label: string;
  screen: string;
  gameTicks: number;
  frames: number | null;
  row: {
    game_ticks: number;
    small_heap?: "pool" | "native" | "drain";
    frames: number;
    frame_source: string;
    quality_stable: boolean;
    quality: Record<string, number>;
    sweep_views?: number;
    cycles: number;
    cpu_100ns: number;
    submitted?: { start: number; end: number; draws: number; repeat_candidates: number } | null;
    secs: number;
    p99_ms: number;
    vram_used_mb?: number;
  };
  qualityFailures: string[];
  from: View;
  to: View;
  engines: { busy3dPct: number | null };
  meterWindowMs: number;
  backgroundPct?: number | null;
  processReadBytes: number;
  processWriteBytes: number;
  peakSampledWsMiB: number;
  resident: { nonShareableMiB: number };
};

export function gaps(a: Observation, b: Observation) {
  const reasons = new Set<string>();
  const kind = (v: Observation) => v.label.match(/^(world|inventory|sweep)\d+-\d+$/)?.[1];
  const pose = (v: View) => [v.map, v.pos, v.rotation, v.inventory, v.mode, v.riding];
  if (!kind(a) || kind(a) !== kind(b) || a.label === b.label) reasons.add("different scene or reused interval");
  for (const v of [a, b]) {
    if (
      !v.row.quality_stable ||
      v.qualityFailures?.length !== 0 ||
      ![...coreGroups, "r.ScreenPercentage"].every((k) => Number.isFinite(v.row.quality?.[k]))
    )
      reasons.add("unknown settings");
    if (v.screen !== (kind(v) === "inventory" ? "inventory" : "in_world")) reasons.add("wrong screen");
    if (
      !Number.isSafeInteger(v.gameTicks) ||
      v.gameTicks < 1 ||
      v.gameTicks !== v.row.game_ticks ||
      !(v.row.cycles > 0 && v.row.cpu_100ns > 0)
    )
      reasons.add("partial game work");
    if (kind(v) === "sweep" && v.row.sweep_views !== v.gameTicks) reasons.add("missing camera steps");
    if (
      v.row.frame_source !== "rhi_end_frame" ||
      !Number.isSafeInteger(v.frames) ||
      !(v.frames! > 0) ||
      v.row.frames !== v.frames
    )
      reasons.add("no independent render count");
    const submitted = v.row.submitted;
    if (
      !submitted ||
      submitted.end - submitted.start !== v.frames ||
      !Number.isSafeInteger(submitted.draws) ||
      submitted.draws < 1 ||
      !Number.isSafeInteger(submitted.repeat_candidates) ||
      submitted.repeat_candidates < 0 ||
      submitted.repeat_candidates > submitted.draws
    )
      reasons.add("missing or mismatched submitted work");
    if (!(v.engines?.busy3dPct != null && v.engines.busy3dPct > 0 && v.engines.busy3dPct <= 100))
      reasons.add("missing 3D coverage");
    if (!(Math.abs(v.meterWindowMs - v.row.secs * 1000) <= v.row.secs * 10)) reasons.add("meter window differs by over 1%");
    for (const p of [v.from, v.to]) {
      if (!p.map || p.phase !== "in_world" || ![p.pos, p.rotation].every((t) => t?.length === 3 && t.every(Number.isFinite)))
        reasons.add("missing survivor pose");
    }
    if (!equal(v.from.pos, v.to.pos)) reasons.add("survivor moved");
    if (kind(v) !== "sweep" && !equal(pose(v.from), pose(v.to))) reasons.add("scene state changed");
  }
  if (!equal(pose(a.from), pose(b.from)) || !equal(pose(a.to), pose(b.to))) reasons.add("different survivor state");
  if (!equal(a.row.quality, b.row.quality)) reasons.add("different quality");
  if (a.gameTicks !== b.gameTicks || a.frames !== b.frames) reasons.add("different work counts");
  return Array.from(reasons);
}

export function heapPair(a: Observation, b: Observation) {
  const pool = a.row.small_heap === "pool" ? a : b;
  const control = pool === a ? b : a;
  const reasons = gaps(a, b);
  if (pool.row.small_heap !== "pool" || !["native", "drain"].includes(control.row.small_heap ?? ""))
    reasons.push("missing control or pool");
  if (a.label.split("-").at(-1) !== b.label.split("-").at(-1) ||
      (a.row.submitted && b.row.submitted && a.row.submitted.end > b.row.submitted.start))
    reasons.push("different process or overlapping intervals");
  if (a.row.submitted && b.row.submitted &&
      Math.abs(a.row.submitted.draws - b.row.submitted.draws) > Math.min(a.row.submitted.draws, b.row.submitted.draws) * 0.02)
    reasons.push("draw totals differ by over 2%");
  return { pool, control, reasons };
}

if (import.meta.main) {
  const dir = process.argv[2];
  if (!dir) throw Error("Pass one private client-work capture directory");
  const read = (name: string): Observation => JSON.parse(readFileSync(join(dir, name + ".json"), "utf8"));
  const rows = [];
  const heap = process.argv.includes("--heap-ab");
  for (const name of ["world", "inventory", "sweep"]) for (let i = 1; i < (heap ? 8 : 2); i += 2) {
    const a = read(name + i),
      b = read(name + (i + 1));
    const reasons = heap ? heapPair(a, b).reasons : gaps(a, b);
    if (reasons.length) process.exitCode = 2;
    console.log(name + i, reasons.length ? reasons.join(", ") : "matching recorded inputs, visual and world parity unverified");
    for (const x of [a, b])
      rows.push({
        window: x.label,
        heap: x.row.small_heap,
        ticks: x.gameTicks,
        rhiFrames: x.frames,
        "draws/frame": x.frames && x.row.submitted ? +(x.row.submitted.draws / x.frames).toFixed(2) : null,
        "repeat candidates": x.row.submitted?.repeat_candidates ?? null,
        "M cycles/tick": +(x.row.cycles / x.gameTicks / 1e6).toFixed(2),
        "CPU ms/tick": +(x.row.cpu_100ns / 10000 / x.gameTicks).toFixed(2),
        "3D busy ms/tick (estimate)":
          x.engines.busy3dPct == null ? null : +((x.meterWindowMs * x.engines.busy3dPct) / 100 / x.gameTicks).toFixed(2),
        "p99 ms": x.row.p99_ms,
        "peak WS MiB": Math.round(x.peakSampledWsMiB),
        "nonshareable MiB": Math.round(x.resident.nonShareableMiB),
        "VRAM MiB": x.row.vram_used_mb,
        "read MiB": +(x.processReadBytes / 2 ** 20).toFixed(1),
        "written MiB": +(x.processWriteBytes / 2 ** 20).toFixed(1),
        "other CPU %": x.backgroundPct?.toFixed(1),
      });
  }
  console.table(rows);
}

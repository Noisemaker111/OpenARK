// Reads the parity probe's `parity.jsonl` (ark-render/crates/livemods/src/parity_probe.rs) and sums
// each phase into the numbers the diff compares. fixture.jsonl is checked by both sides.

export interface Group { total: number; tamed: number; awake: number; moving: number; speed_sum: number }

export interface StartRow {
  kind: "start";
  schema: number;
  run: string;
  unix_ms: number;
  mask_before: string | null;
  mask: string | null;
  idle_before: number;
  idle_ok: boolean;
  idle: number | null;
  empty_secs: number;
  route_secs: number;
  seed: number;
  tick_stasis_ok: boolean;
  wild_spots: number;
  waypoints: number[][];
  /** World clock when the run started (absent in rows from before Dec 14). */
  world_time?: number;
  /** The world time the runner asked every side to start at. */
  start_world?: number | null;
  /** `NetServerMaxTickRate` before and during the run (absent before Stage 96). */
  tick_before?: number | null;
  tick?: number | null;
}

export interface SampleRow {
  kind: "s";
  schema: number;
  run: string;
  t: number;
  phase: "empty" | "route";
  world_time: number;
  frames: number;
  viewer: number[] | null;
  dinos: Group;
  near: Group;
  tamed_food: number;
  crates: number;
  crates_moving: number;
  crates_fall_cm: number;
  structures: number;
  actors: number;
  /** Wild dinos and supply drops that appeared/vanished since the last row; the removal witness's
   *  stuck-in-floor destroys so far (absent before Stage 96: read as 0). */
  wild_born?: number;
  wild_gone?: number;
  crates_born?: number;
  stuck_total?: number;
}

export interface EndRow { kind: "end"; run: string; t: number; reason: string }

export interface ProbeRun { start: StartRow; samples: SampleRow[]; end: EndRow | null; errors: string[]; player_ok: boolean | null }

export const SCHEMA = 1;

export function parseProbe(text: string): ProbeRun {
  let start: StartRow | null = null;
  let end: EndRow | null = null;
  let player_ok: boolean | null = null;
  const samples: SampleRow[] = [];
  const errors: string[] = [];
  for (const line of text.split(/\r?\n/)) {
    if (!line.trim().startsWith("{")) continue;
    const row = JSON.parse(line);
    if (row.kind === "start") start = row;
    else if (row.kind === "s") samples.push(row);
    else if (row.kind === "end") end = row;
    else if (row.kind === "player") player_ok = row.ok === true;
    else if (row.kind === "error") errors.push(String(row.error));
  }
  if (!start) throw new Error(`no start row${errors.length ? ` (probe said: ${errors.join("; ")})` : ""}`);
  if (start.schema !== SCHEMA) throw new Error(`probe schema ${start.schema}, this reader knows ${SCHEMA}`);
  return { start, samples, end, errors, player_ok };
}

/** Seconds at the start of each phase left out while the world settles (the first row has no speeds). */
export const SETTLE_SECS = 5;

/** One phase summed into the compared numbers. Ratios are over sums, so quiet seconds weigh less. */
export interface PhaseSummary {
  seconds: number;
  world_rate: number;
  fps: number;
  awake: number;
  moving_frac: number;
  speed: number;
  near_awake: number;
  near_moving_frac: number;
  near_speed: number;
  tamed_food_rate: number;
  crates: number;
  crates_moving_frac: number;
  crate_fall_rate: number;
  dinos_end: number;
  structures_end: number;
  /** Per world minute: wild dinos spawned, wild dinos gone (deaths, despawns), supply drops spawned,
   *  stuck-in-floor destroys. Frame-counted rules at a faster tick show here (Stage 96). */
  wild_spawns_per_min: number;
  wild_gone_per_min: number;
  crate_spawns_per_min: number;
  stuck_per_min: number;
  /** Denominators behind the ratio metrics, so a ratio over ~nothing moved is not judged. */
  moving_total: number;
  near_moving_total: number;
  crates_moving_total: number;
  awake_total: number;
  near_awake_total: number;
  /** Counts behind the per-minute rates. */
  wild_spawns_total: number;
  wild_gone_total: number;
  crate_spawns_total: number;
  stuck_total: number;
}

const ratio = (a: number, b: number) => (b > 0 ? a / b : 0);

export function summarize(run: ProbeRun, phase: "empty" | "route"): PhaseSummary | null {
  const rows = run.samples.filter((s) => s.phase === phase);
  if (rows.length < SETTLE_SECS + 3) return null;
  const first = rows[0]!.t;
  const r = rows.filter((s) => s.t >= first + SETTLE_SECS);
  const a = r[0]!;
  const z = r[r.length - 1]!;
  const wall = Math.max(z.t - a.t, 1);
  const sum = (f: (s: SampleRow) => number) => r.reduce((n, s) => n + f(s), 0);
  // Rates per world minute over the rows after the first (each row counts since the one before).
  const worldMin = Math.max(z.world_time - a.world_time, 1) / 60;
  const after = (f: (s: SampleRow) => number) => r.slice(1).reduce((n, s) => n + f(s), 0);
  const wildSpawns = after((s) => s.wild_born ?? 0);
  const wildGone = after((s) => s.wild_gone ?? 0);
  const crateSpawns = after((s) => s.crates_born ?? 0);
  const stuck = (z.stuck_total ?? 0) - (a.stuck_total ?? 0);
  return {
    seconds: r.length,
    world_rate: (z.world_time - a.world_time) / wall,
    fps: sum((s) => s.frames) / r.length,
    awake: sum((s) => s.dinos.awake) / r.length,
    moving_frac: ratio(sum((s) => s.dinos.moving), sum((s) => s.dinos.awake)),
    speed: ratio(sum((s) => s.dinos.speed_sum), sum((s) => s.dinos.moving)),
    near_awake: sum((s) => s.near.awake) / r.length,
    near_moving_frac: ratio(sum((s) => s.near.moving), sum((s) => s.near.awake)),
    near_speed: ratio(sum((s) => s.near.speed_sum), sum((s) => s.near.moving)),
    tamed_food_rate: (z.tamed_food - a.tamed_food) / wall,
    crates: sum((s) => s.crates) / r.length,
    crates_moving_frac: ratio(sum((s) => s.crates_moving), sum((s) => s.crates)),
    crate_fall_rate: ratio(sum((s) => s.crates_fall_cm), sum((s) => s.crates_moving)),
    dinos_end: z.dinos.total,
    structures_end: z.structures,
    wild_spawns_per_min: wildSpawns / worldMin,
    wild_gone_per_min: wildGone / worldMin,
    crate_spawns_per_min: crateSpawns / worldMin,
    stuck_per_min: stuck / worldMin,
    moving_total: sum((s) => s.dinos.moving),
    near_moving_total: sum((s) => s.near.moving),
    crates_moving_total: sum((s) => s.crates_moving),
    awake_total: sum((s) => s.dinos.awake),
    near_awake_total: sum((s) => s.near.awake),
    wild_spawns_total: wildSpawns,
    wild_gone_total: wildGone,
    crate_spawns_total: crateSpawns,
    stuck_total: stuck,
  };
}

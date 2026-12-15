#!/usr/bin/env bun
// One players-on handover of a testmap with a networked rig player on it, timed from both sides
// (Stage 91): the server's stage line and the new process's first frames, and the rig client's
// reconnect from "told to reconnect" to "back in the world" (`hello`).
//
//   bun tools/accept/handover-timeline.ts --testmap <name> [--slot rig-2] [--label before] [--count N] [--out file.json]
// `--count N` is a soak: N handovers in a row, each must bring the player back with nothing lost and
// no new crash dump, crash stack or payload breadcrumb in the slot; it stops at the first crash.
// Each round also reads the world clock (`game state`) before and after: a jump beyond the day or
// night rate fails the round (clockCheck). `--census` arms arkfix's handover census: the old
// server takes one at its handover save and the new one right after its delta load, before its
// first tick, so the pair shows exactly what the handover did not carry (time passing does not
// count). Any class count, supply crate, or creature/unsaved actor more than 50 cm from where it
// stood fails the round (handoverCensusVerdict). `--dump a,b` adds a live census once the player
// is back with those objects' properties.
//
// Setup: a supervised `--from-save TheIsland` testmap (offpc by default, which the rig's Goldberg
// identity needs; tools/accept/identity.ts) and the rig slot in the world on it (`rig.ts up`, `rig.ts openark game join
// <host>:<qport>`, `game spawn`). Runs `ark gate handover <testmap>` on the game host.
import { existsSync, readdirSync, readFileSync, statSync, watch, writeFileSync } from "node:fs";
import { join } from "node:path";
import { sshExec } from "../../ark-render/tools/lib/ssh.ts";
import { slotPaths, type RigSlotName } from "./lease.ts";
import { openarkJson, rigPid } from "./rig.ts";

/** One client event: ms since the reconnect was received. */
export interface ClientTimeline {
  a2s_ms?: number;
  open_ms?: number;
  ticket_ms?: number;
  welcome_ms?: number;
  load_map_start_ms?: number;
  load_map_ms?: number;
  load_map_end_ms?: number;
  stall_after_load_ms?: number;
  hello_ms?: number;
  /** keep_world: the reconnect kept the world instead of loading it (no load_map). */
  kept_world_ms?: number;
  /** keep_world: the server's controller, pawn, HUD and GameState are all in. */
  back_in_ms?: number;
}

const STAMP = /^\[\+\s*(\d+)ms\]/;

/** Client stages from the rig's `ark-render.log` text after the handover started. */
export function parseClientTimeline(log: string): ClientTimeline | null {
  const lines = log.split(/\r?\n/);
  const at = (l: string) => Number(l.match(STAMP)?.[1] ?? NaN);
  const start = lines.findIndex((l) => l.includes("livemods: server handover; reconnecting"));
  if (start < 0) return null;
  const t0 = at(lines[start]!);
  const tl: ClientTimeline = {};
  const rel = (l: string) => at(l) - t0;
  for (const l of lines.slice(start + 1)) {
    if (!STAMP.test(l)) continue;
    if (tl.a2s_ms === undefined && /modsync: \S+ answered info=true owner=true/.test(l)) tl.a2s_ms = rel(l);
    else if (tl.open_ms === undefined && l.includes("arkjoin: switching to")) tl.open_ms = rel(l);
    else if (tl.ticket_ms === undefined && l.includes("autojoin: signed Steam auth ticket")) tl.ticket_ms = rel(l);
    else if (tl.welcome_ms === undefined && l.includes("modsync: ConvertIdToModInfo(")) tl.welcome_ms = rel(l);
    else if (tl.load_map_ms === undefined && /LOAD_PROFILE load_map:\S+ (\d+)ms/.test(l)) {
      tl.load_map_ms = Number(l.match(/LOAD_PROFILE load_map:\S+ (\d+)ms/)![1]);
      tl.load_map_end_ms = rel(l);
      tl.load_map_start_ms = tl.load_map_end_ms - tl.load_map_ms;
    } else if (tl.hello_ms === undefined && l.includes("livemods: told the server 'hello")) tl.hello_ms = rel(l);
    else if (tl.kept_world_ms === undefined && l.includes("keep_world: handover reconnect")) tl.kept_world_ms = rel(l);
    else if (tl.back_in_ms === undefined && l.includes("keep_world: back in ")) tl.back_in_ms = rel(l);
  }
  if (tl.hello_ms !== undefined && tl.load_map_end_ms !== undefined) tl.stall_after_load_ms = tl.hello_ms - tl.load_map_end_ms;
  return tl;
}

/** The panel's `... (split, 1 player(s)): warm N ms | ... | back 1/1 in N ms | ...` line as numbers. */
export function parseServerSummary(out: string): Record<string, number | string> | null {
  const line = out.split(/\r?\n/).reverse().find((l) => /\(\w+, \d+ player\(s\)\): warm \d+ ms/.test(l));
  if (!line) return null;
  const r: Record<string, number | string> = { mode: line.match(/\((\w+), \d+ player/)![1]! };
  for (const k of ["warm", "pause", "save", "delta", "swap", "rcon", "out"]) {
    const m = line.match(new RegExp(`\\| ${k} (\\d+) ms`)) ?? line.match(new RegExp(`: ${k} (\\d+) ms`));
    if (m) r[`${k}_ms`] = Number(m[1]);
  }
  const back = line.match(/back (\d+)\/(\d+) in (\d+) ms/);
  if (back) Object.assign(r, { players_back: Number(back[1]), players: Number(back[2]), back_ms: Number(back[3]) });
  r.lost = line.includes("nothing lost") ? "nothing lost" : line.split("| ").pop()!;
  const how = out.match(/: saved in \d+ ms \((.*)\)\s*$/m);
  if (how) r.save_how = how[1]!;
  return r;
}

/** The new process's own lines: delta load, first-pass cost, Steam ID before the swap. */
export function parseStandbyLines(journal: string): Record<string, number | string> {
  const r: Record<string, number | string> = {};
  const delta = journal.match(/handover delta applied \([^)]*\): load=([\d.]+) ms/);
  if (delta) r.delta_load_ms = Number(delta[1]);
  // Major faults: pages the game thread had to read back from zswap (the standby idles for minutes first).
  const dmaj = journal.match(/handover delta applied .*majflt=(\d+)/);
  if (dmaj) r.delta_majflt = Number(dmaj[1]);
  const fmaj = journal.match(/livemods: first pass .*majflt=(\d+)/);
  if (fmaj) r.first_pass_majflt = Number(fmaj[1]);
  const fp = journal.match(/livemods: first pass (\d+) ms \(slowest, ms: ([^)]*)\)/);
  if (fp) Object.assign(r, { livemods_first_pass_ms: Number(fp[1]), livemods_slowest: fp[2]! });
  const ready = journal.match(/handover ready at \S+ \S+ \(boot [\d.]+ s, owning_id=(\w+)\)/);
  if (ready) r.steam_id_before_swap = ready[1] === "none" ? "no" : "yes";
  return r;
}

/** Resolves once `file` (read from byte `from`) contains `needle`, or after `ms`. */
function waitForText(file: string, from: number, needle: string, ms: number): Promise<void> {
  const has = () => readFileSync(file).subarray(from).toString("utf8").includes(needle);
  if (has()) return Promise.resolve();
  return new Promise((resolve) => {
    const w = watch(file, () => {
      if (has()) done();
    });
    const t = setTimeout(done, ms);
    function done() {
      clearTimeout(t);
      w.close();
      resolve();
    }
  });
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

function row(name: string, v: number | undefined): string {
  return `  ${name.padEnd(34)} ${v === undefined ? "-" : `${(v / 1000).toFixed(2)} s`}`;
}

/** The server's world clock as the rig sees it (`game state`), with the wall time it was read. */
export interface ClockSample {
  day: number;
  day_time: number;
  network_time: number;
  wall_ms: number;
}

/** Game seconds since day 0. */
const gameSeconds = (c: ClockSample) => c.day * 86_400 + c.day_time;
const rateOf = (a: ClockSample, b: ClockSample) => (gameSeconds(b) - gameSeconds(a)) / ((b.wall_ms - a.wall_ms) / 1000);

/** Slack for when the clock was read against when it ticked (game seconds). */
const CLOCK_SLACK_S = 120;

/** Slack on the network clock beyond the handover's pause (seconds). */
const NETWORK_SLACK_S = 3;

/**
 * Whether the world clock ran on through the handover: the game time between the last sample
 * before and the first after must fit the wall time at the day or night rate measured on either
 * side (a day/night change in between moves the rate), less up to `pauseS` of standing still
 * (the old server's save and the swap, while players are disconnected; stock pauses the world for
 * a save too). The network clock may fall behind by that pause, never run ahead. `jump_s` is how
 * far outside the game time landed.
 */
export function clockCheck(before: [ClockSample, ClockSample], after: [ClockSample, ClockSample], pauseS = 0) {
  const [b0, b1] = before;
  const [a0, a1] = after;
  const elapsed_s = (a0.wall_ms - b1.wall_ms) / 1000;
  const game_s = gameSeconds(a0) - gameSeconds(b1);
  const rates = [rateOf(b0, b1), rateOf(a0, a1)];
  const lo = Math.max(0, elapsed_s - pauseS) * Math.min(...rates) - CLOCK_SLACK_S;
  const hi = elapsed_s * Math.max(...rates) + CLOCK_SLACK_S;
  const jump_s = game_s < lo ? game_s - lo : game_s > hi ? game_s - hi : 0;
  const network_jump_s = a0.network_time - b1.network_time - elapsed_s;
  const networkOk = network_jump_s >= -pauseS - NETWORK_SLACK_S && network_jump_s <= NETWORK_SLACK_S;
  return { elapsed_s, game_s, rate_before: rates[0]!, rate_after: rates[1]!, pause_s: pauseS, jump_s, network_jump_s, ok: jump_s === 0 && networkOk };
}

function readClock(slot: RigSlotName): ClockSample | null {
  const pid = rigPid(slot);
  if (!pid) return null;
  try {
    const c = openarkJson<{ state?: { clock?: Omit<ClockSample, "wall_ms"> } }>(["game", "state", "--pid", String(pid)], slot).state?.clock;
    return c ? { ...c, wall_ms: Date.now() } : null;
  } catch {
    return null;
  }
}

/** Two clock samples `gapMs` apart (the rate needs both). */
async function clockPair(slot: RigSlotName, gapMs = 5_000): Promise<[ClockSample, ClockSample] | null> {
  const a = readClock(slot);
  await new Promise((r) => setTimeout(r, gapMs));
  const b = readClock(slot);
  return a && b ? [a, b] : null;
}

/** One supply crate in a census: `name` (kept by a save, so the same crate on both servers), `unsaved` (the save skips it), `volume` (its spawn volume, "-" for none). */
export interface CensusCrate {
  class: string;
  at: [number, number, number];
  name?: string;
  unsaved?: boolean;
  volume?: string;
}

/** A creature, player body or unsaved actor in a census: class, object name, world location. */
export interface CensusPlaced {
  class: string;
  name: string;
  at: [number, number, number];
  /** The save skips it: the game may make it again under another name, so it matches by place. */
  unsaved?: boolean;
  /** A creature's health and torpor. */
  status?: [number, number];
}

/** A live world census (arkfix `world-census.txt`): actors per class, every supply crate, every crate spawn volume's fill, where every creature and unsaved actor stands. */
export interface Census {
  world_time: number;
  /** Day count and time of day players see (game state), when the census had a game state. */
  day?: { day: number; day_time: number };
  classes: Map<string, number>;
  crates: CensusCrate[];
  volumes: { name: string; crates: number; max: number }[];
  placed: CensusPlaced[];
  /**
   * Classes the game's save never writes: 1 the game or a mod makes them again (a mod's own actors),
   * 2 one per connection or awake creature (controllers, PlayerStates, structure placers).
   */
  runtime: Map<string, number>;
  /** Per class: how many the save skips (`bPreventSaving`). */
  unsaved: Map<string, number>;
}

export function parseCensus(text: string): Census {
  const c: Census = { world_time: Number(text.match(/world_time=([\d.]+)/)?.[1] ?? NaN), classes: new Map(), crates: [], volumes: [], placed: [], runtime: new Map(), unsaved: new Map() };
  const day = text.match(/ day=(-?\d+) day_time=([\d.]+)/);
  if (day) c.day = { day: Number(day[1]), day_time: Number(day[2]) };
  for (const l of text.split(/\r?\n/)) {
    const f = l.split("\t");
    if (f[0] === "C" && f.length >= 3) c.classes.set(f[2]!, Number(f[1]));
    else if (f[0] === "S" && f.length >= 5) {
      const k: CensusCrate = { class: f[1]!, at: [Number(f[2]), Number(f[3]), Number(f[4])] };
      if (f.length >= 8) Object.assign(k, { name: f[5]!, unsaved: f[6] === "1", volume: f[7]! });
      c.crates.push(k);
    } else if (f[0] === "V" && f.length === 4) c.volumes.push({ name: f[1]!, crates: Number(f[2]), max: Number(f[3]) });
    else if (f[0] === "A" && f.length >= 6) {
      const p: CensusPlaced = { class: f[1]!, name: f[2]!, at: [Number(f[3]), Number(f[4]), Number(f[5])] };
      if (f.length >= 7) p.unsaved = f[6] === "1";
      if (f.length >= 9 && f[7] !== "-") p.status = [Number(f[7]), Number(f[8])];
      c.placed.push(p);
    }
    if (f[0] === "C" && Number(f[5]) > 0) c.runtime.set(f[2]!, Number(f[5]));
    if (f[0] === "C" && Number(f[4]) > 0) c.unsaved.set(f[2]!, Number(f[4]));
  }
  return c;
}

/** The brief's bar: a creature stands within 50 cm of where it stood. */
export const SAME_PLACE_CM = 50;

const dist3 = (a: [number, number, number], b: [number, number, number]) => Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);

/**
 * Creatures, player bodies and unsaved actors before and after: by object name and class first (a
 * save keeps names), then, for actors the game makes again under a new name (a buff, a hive), the
 * nearest unmatched one of the same class within `tolCm`. `moved` are name matches further than
 * `tolCm`; `lost` and `new` have no match.
 */
export function diffPlaced(before: CensusPlaced[], after: CensusPlaced[], tolCm = SAME_PLACE_CM) {
  const byName = new Map(after.map((p, i) => [`${p.class}\t${p.name}`, i] as [string, number]).filter(([, i]) => !after[i]!.unsaved));
  const used = new Set<number>();
  const moved: { before: CensusPlaced; after: CensusPlaced; cm: number }[] = [];
  const changed: { before: CensusPlaced; after: CensusPlaced }[] = [];
  const unmatched: CensusPlaced[] = [];
  let kept = 0;
  let maxCm = 0;
  for (const p of before) {
    const i = p.unsaved ? undefined : byName.get(`${p.class}\t${p.name}`);
    if (i === undefined || used.has(i)) {
      unmatched.push(p);
      continue;
    }
    used.add(i);
    const q = after[i]!;
    const cm = dist3(p.at, q.at);
    maxCm = Math.max(maxCm, cm);
    if (cm > tolCm) moved.push({ before: p, after: q, cm });
    else if (p.status && q.status && !sameStatus(p.status, q.status)) changed.push({ before: p, after: q });
    else kept++;
  }
  const lost: CensusPlaced[] = [];
  let renamed = 0;
  for (const p of unmatched) {
    let best = -1;
    let bestCm = Infinity;
    after.forEach((q, i) => {
      if (used.has(i) || q.class !== p.class) return;
      const cm = dist3(p.at, q.at);
      if (cm <= tolCm && cm < bestCm) [best, bestCm] = [i, cm];
    });
    if (best < 0) lost.push(p);
    else {
      used.add(best);
      renamed++;
    }
  }
  const added = after.filter((_, i) => !used.has(i));
  moved.sort((a, b) => b.cm - a.cm);
  return { kept, renamed, moved, changed, lost, new: added, max_cm: maxCm };
}

/** Health or torpor further apart than this (the census prints one decimal) is a changed creature. */
const STATUS_TOL = 0.5;

const sameStatus = (a: [number, number], b: [number, number]) => Math.abs(a[0] - b[0]) <= STATUS_TOL && Math.abs(a[1] - b[1]) <= STATUS_TOL;

/** Per class: how many of `list`, most first. */
function classCounts(list: { class: string }[]): [string, number][] {
  const m = new Map<string, number>();
  for (const p of list) m.set(p.class, (m.get(p.class) ?? 0) + 1);
  return [...m].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
}

/**
 * The handover's own census pair (old server at its save, new server right after its delta load,
 * before its first tick): nothing a player could see may differ. Actors the game makes itself
 * (classes the save never writes, and actors it skips, such as a stego's backplate buff) may come
 * only after the first ticks or a player's login: they pass when `live`, a census once the player
 * is back, has them again (class count, and a placed one within 50 cm). Per-connection classes
 * (controllers, PlayerStates) never count. `differences` is 0 for a handover that carried everything.
 */
export function handoverCensusVerdict(before: Census, after: Census, live?: Census | null) {
  const world = diffCensus(before, after);
  const placed = diffPlaced(before.placed, after.placed);
  const perConnection = (c: string) => before.runtime.get(c) === 2 || after.runtime.get(c) === 2;
  const gameMade = (c: string) => before.runtime.get(c) === 1 || after.runtime.get(c) === 1 || (before.unsaved.get(c) ?? 0) > 0 || (after.unsaved.get(c) ?? 0) > 0;
  const remade = (c: string, n: number) => !!live && gameMade(c) && (live.classes.get(c) ?? 0) === n;
  const runtime = world.classes.filter(([c]) => perConnection(c));
  const counted = world.classes.filter(([c]) => !perConnection(c));
  const classes = counted.filter(([c, a]) => !remade(c, a));
  const remadeClasses = counted.filter(([c, a]) => remade(c, a));
  // A game-made actor missing at the instant is back once the player is: same class within 50 cm.
  const made = (p: CensusPlaced) => !!p.unsaved || gameMade(p.class);
  const lost = live ? [...placed.lost.filter((p) => !made(p)), ...diffPlaced(placed.lost.filter(made), live.placed.filter(made)).lost] : placed.lost;
  const added = placed.new.filter((p) => !(made(p) && remade(p.class, before.classes.get(p.class) ?? 0)));
  // A saved creature's status as the load leaves it is the game's to settle on its first tick
  // (tamed max stats; h106, Dec 14 2026: 8 tames at 40-70 % health after the delta load, the old
  // values to the decimal once the player was back). It counts only if it is not back by then.
  const liveStatus = new Map((live?.placed ?? []).filter((p) => p.status).map((p) => [p.name, p.status!]));
  const settled = placed.changed.filter((m) => {
    const s = liveStatus.get(m.before.name);
    return !!s && sameStatus(m.before.status!, s);
  });
  const changed = placed.changed.filter((m) => !settled.includes(m));
  const clockOk = sameDay(before, after);
  const differences =
    (clockOk ? 0 : 1) + classes.length + world.crates_lost.length + world.crates_new.length + world.crates_moved.length + placed.moved.length + changed.length + lost.length + added.length;
  return {
    differences,
    clock: { ok: clockOk, before: before.day ?? null, after: after.day ?? null },
    classes,
    remade_classes: remadeClasses,
    runtime_classes: runtime,
    crates: { kept: world.crates_kept, moved: world.crates_moved.length, lost: world.crates_lost.length, new: world.crates_new.length, volume_fill: world.volume_fill },
    placed: {
      kept: placed.kept,
      renamed: placed.renamed,
      max_cm: Math.round(placed.max_cm * 10) / 10,
      moved: placed.moved.length,
      changed: changed.length,
      settled: settled.length,
      lost: lost.length,
      new: added.length,
      moved_top: placed.moved.slice(0, 10).map((m) => `${m.before.name} ${m.cm.toFixed(0)} cm`),
      changed_top: changed.slice(0, 10).map((m) => `${m.before.name} health ${m.before.status![0]} -> ${m.after.status![0]}, torpor ${m.before.status![1]} -> ${m.after.status![1]}`),
      lost_by_class: classCounts(lost).slice(0, 15),
      new_by_class: classCounts(added).slice(0, 15),
    },
  };
}

/** A crate that stayed put: same class within this distance (cm). */
const SAME_CRATE_CM = 100;

/** Time of day the new server may differ from the old save's by (game seconds; both are taken while the world stands still). */
export const SAME_DAY_TIME_S = 60;

/** Whether both censuses read the same day and time of day (true when either has no clock). */
export function sameDay(before: Census, after: Census): boolean {
  if (!before.day || !after.day) return true;
  const g = (d: { day: number; day_time: number }) => d.day * 86_400 + d.day_time;
  return Math.abs(g(after.day) - g(before.day)) <= SAME_DAY_TIME_S;
}

/**
 * What the new server has that the old one did not, and the reverse: per-class count changes
 * (biggest first) and the supply crates kept in place, lost and new.
 */
export function diffCensus(before: Census, after: Census) {
  const classes = [...new Set([...before.classes.keys(), ...after.classes.keys()])]
    .map((c) => [c, before.classes.get(c) ?? 0, after.classes.get(c) ?? 0] as [string, number, number])
    .filter(([, a, b]) => a !== b)
    .sort((x, y) => Math.abs(y[2] - y[1]) - Math.abs(x[2] - x[1]) || x[0].localeCompare(y[0]));
  const left = [...after.crates];
  const kept: CensusCrate[] = [];
  const lost: CensusCrate[] = [];
  const moved: { before: CensusCrate; after: CensusCrate }[] = [];
  const dist = (a: CensusCrate, b: CensusCrate) => Math.hypot(a.at[0] - b.at[0], a.at[1] - b.at[1], a.at[2] - b.at[2]);
  for (const k of before.crates) {
    // By name when both censuses name crates (a moved crate is still the same crate), else by place.
    const i = k.name ? left.findIndex((n) => n.name === k.name && n.class === k.class) : left.findIndex((n) => n.class === k.class && dist(n, k) <= SAME_CRATE_CM);
    if (i < 0) lost.push(k);
    else if (dist(left[i]!, k) <= SAME_CRATE_CM) kept.push(left.splice(i, 1)[0]!);
    else moved.push({ before: k, after: left.splice(i, 1)[0]! });
  }
  const fill = (c: Census) => c.volumes.reduce((n, v) => n + v.crates, 0);
  return { classes, crates_kept: kept.length, crates_lost: lost, crates_new: left, crates_moved: moved, volume_fill: [fill(before), fill(after)] as [number, number] };
}

/** Objects (names or classes) whose properties each census also lists (`--dump a,b`). */
let censusDump: string[] = [];

/** Asks the testmap's live server for a census and returns its text (arkfix answers within ~2 s). */
function censusOnBox(testmap: string): string | null {
  const dir = `/srv/ark/testmaps/${testmap}/state`;
  const req = censusDump.length ? `printf '%s' 'dump ${censusDump.join(" ")}' > ${dir}/world-census.req.new && mv ${dir}/world-census.req.new ${dir}/world-census.req` : `touch ${dir}/world-census.req`;
  const out = sshExec(
    `rm -f ${dir}/world-census.txt; ${req}; watch-run wait --file ${dir}/world-census.txt --stall 15 --quiet >/dev/null 2>&1; cat ${dir}/world-census.txt 2>/dev/null`,
    { capture: true },
  );
  const text = String(out.stdout ?? "");
  return text.startsWith("world-census v1") ? text : null;
}

/**
 * Arms arkfix's handover census on the testmap's live server (`world-census.req` = `handover`):
 * the old server takes one at its handover save, the new one right after its delta load.
 */
function armHandoverCensus(testmap: string): boolean {
  const dir = `/srv/ark/testmaps/${testmap}/state`;
  const out = sshExec(
    `rm -f ${dir}/world-census-old.txt ${dir}/world-census-new.txt ${dir}/world-census-standby.txt; printf handover > ${dir}/world-census.req.new && mv ${dir}/world-census.req.new ${dir}/world-census.req; watch-run wait --file ${dir}/world-census.handover --stall 15 --quiet >/dev/null 2>&1; test -f ${dir}/world-census.handover && echo armed`,
    { capture: true },
  );
  return String(out.stdout ?? "").includes("armed");
}

/** The handover census pair arkfix wrote, or null for a side that has none. */
function handoverCensusTexts(testmap: string): { old: string | null; new: string | null } {
  const dir = `/srv/ark/testmaps/${testmap}/state`;
  const read = (f: string) => {
    const t = String(sshExec(`cat ${dir}/${f} 2>/dev/null`, { capture: true }).stdout ?? "");
    return t.startsWith("world-census v1") ? t : null;
  };
  return { old: read("world-census-old.txt"), new: read("world-census-new.txt") };
}

/** Crash evidence in a rig slot: dumps and crash stacks in Saved/Logs, and the payload's breadcrumb. */
export function crashMarks(dir: string, win64: string): string[] {
  const logs = join(dir, "ShooterGame", "Saved", "Logs");
  const dumps = existsSync(logs) ? readdirSync(logs).filter((f) => /\.(dmp|crashstack)$/i.test(f)) : [];
  const crumb = join(win64, "crash-breadcrumb.txt");
  return [...dumps, ...(existsSync(crumb) ? [`crash-breadcrumb.txt@${statSync(crumb).mtimeMs}`] : [])];
}

/** One soak round's verdict: the player came back (and, with a kept world, fully back) with nothing lost. */
export function roundOk(r: {
  server: Record<string, number | string> | null;
  client: ClientTimeline | null;
  new_crashes: string[];
  clock?: { ok: boolean } | null;
  /** With --census: the handover census pair; missing or any difference fails the round. */
  handover_census?: { differences: number } | null;
}): boolean {
  const c = r.client;
  const kept = c?.kept_world_ms !== undefined;
  const clockOk = r.clock?.ok ?? true;
  const censusOk = r.handover_census === undefined || r.handover_census?.differences === 0;
  return !!r.server && r.server.lost === "nothing lost" && c?.hello_ms !== undefined && (!kept || c.back_in_ms !== undefined) && r.new_crashes.length === 0 && clockOk && censusOk;
}

/** The box's `ark` that runs the gate (`--ark`: a dev build's, to try a panel change on a testmap). */
let arkBin = "/srv/ark/bin/ark";

/** Last line of a gate log run by [`runGateOnBox`], with the gate's exit code. */
const GATE_END = "HANDOVER-TIMELINE-EXIT";

/**
 * `ark gate handover <testmap>` detached on the box, its output in a log there, and that output
 * once it ends (first line: the box's 1-minute load). One ssh call for the whole 2-5 min handover
 * dropped under box load 20 (h106, Dec 14 2026) while the gate ran on, so the wait reconnects.
 */
function runGateOnBox(testmap: string, damageStasised = 0): { out: string; damage: string | null } {
  const state = `/srv/ark/testmaps/${testmap}/state`;
  const log = `${state}/handover-timeline-gate.log`;
  sshExec(
    `rm -f ${log} ${state}/world-census-damage.txt; setsid nohup sh -c 'cut -d" " -f1 /proc/loadavg; timeout 600 ${arkBin} gate handover ${testmap} 2>&1; echo ${GATE_END} $?' > ${log} 2>&1 < /dev/null &`,
    { capture: true },
  );
  // After the warm-up's whole-world save (warm.ark) and before the handover save: hit wild
  // creatures in stasis, so the census pair shows whether that change is carried.
  let damage: string | null = null;
  if (damageStasised > 0) {
    const r = sshExec(
      `timeout 300 grep -m1 -q 'warming up in the background' <(tail -n +1 -F ${log} 2>/dev/null) && printf 'damage-stasised ${damageStasised} 40' > ${state}/world-census.req.new && mv ${state}/world-census.req.new ${state}/world-census.req && watch-run wait --file ${state}/world-census-damage.txt --timeout 30 >/dev/null 2>&1; cat ${state}/world-census-damage.txt 2>/dev/null`,
      { capture: true },
    );
    damage = String(r.stdout ?? "").startsWith("damage v1") ? String(r.stdout) : null;
  }
  const deadline = Date.now() + 660_000;
  let out = "";
  while (Date.now() < deadline) {
    const r = sshExec(`timeout 120 grep -m1 -q ${GATE_END} <(tail -n +1 -F ${log} 2>/dev/null); cat ${log} 2>/dev/null`, { capture: true });
    out = String(r.stdout ?? "");
    if (out.includes(GATE_END)) break;
  }
  return { out, damage };
}

/** `--damage-stasised N`: wild creatures in stasis hit between the warm-up save and the handover save. */
let damageStasised = 0;

async function once(testmap: string, slot: RigSlotName, label: string | null, census = false) {
  const paths = slotPaths(slot);
  const logFile = paths.logFile;
  const mark = statSync(logFile).size;
  const crashesBefore = new Set(crashMarks(paths.dir, paths.win64));
  const clockBefore = await clockPair(slot);
  const armed = census ? armHandoverCensus(testmap) : false;
  if (census && !armed) console.log("  handover census: not armed (arkfix without world-census.handover?)");
  const gate = runGateOnBox(testmap, damageStasised);
  const serverOut = gate.out;
  if (damageStasised > 0) console.log(`  damaged in stasis after the warm-up save:\n${gate.damage?.trim() ?? "  (no damage list: arkfix without damage-stasised?)"}`);
  const pid = String(sshExec(`cat /srv/ark/testmaps/${testmap}/state/child.pid`, { capture: true }).stdout ?? "").trim();
  const journal = /^\d+$/.test(pid) ? String(sshExec(`journalctl _PID=${pid} --no-pager`, { capture: true }).stdout ?? "") : "";
  await waitForText(logFile, mark, "livemods: told the server 'hello", 60_000);
  // A kept world logs when the player is back (or what is missing) within 30 s of the reconnect.
  if (readFileSync(logFile).subarray(mark).toString("utf8").includes("keep_world: handover reconnect")) {
    await waitForText(logFile, mark, "keep_world: back in ", 35_000);
  }
  const client = parseClientTimeline(readFileSync(logFile).subarray(mark).toString("utf8"));
  const clockAfter = await clockPair(slot);
  const server = parseServerSummary(serverOut);
  const pauseS = ["pause_ms", "save_ms", "out_ms"].reduce((t, k) => t + (Number(server?.[k]) || 0), 0) / 1000;
  const clock = clockBefore && clockAfter ? clockCheck(clockBefore, clockAfter, pauseS) : null;
  const pair = census ? handoverCensusTexts(testmap) : null;
  // A live census once the player is back: what the game makes itself must be there again
  // (--dump: with the named objects' properties).
  const dumped = census || censusDump.length ? censusOnBox(testmap) : null;
  // `undefined` without --census; null when a side wrote none (fails the round).
  const handover_census = census
    ? pair?.old && pair.new
      ? handoverCensusVerdict(parseCensus(pair.old), parseCensus(pair.new), dumped ? parseCensus(dumped) : null)
      : null
    : undefined;
  const result = {
    label,
    testmap,
    slot,
    server,
    box_load: Number(serverOut.split(/\r?\n/, 1)[0]) || null,
    standby: parseStandbyLines(journal),
    client,
    damaged_in_stasis: gate.damage,
    new_crashes: crashMarks(paths.dir, paths.win64).filter((m) => !crashesBefore.has(m)),
    // With --dump the live census after (its P lines) goes into the record.
    ...(censusDump.length ? { census_text: { after: dumped } } : {}),
    clock,
    handover_census,
  };
  console.log(`handover ${testmap} with ${slot} (${label ?? "unlabelled"})`);
  console.log(serverOut.split(/\r?\n/).filter((l) => l.startsWith("[handover]")).slice(-1)[0] ?? `(no server summary; the gate said:\n${serverOut.trim().split(/\r?\n/).slice(-6).join("\n")})`);
  console.log(`  save: ${result.server?.save_how ?? "?"} | box load ${result.box_load ?? "?"}`);
  console.log(`  standby: ${JSON.stringify(result.standby)}`);
  console.log("  client (from 'told to reconnect'):");
  for (const [k, v] of Object.entries(client ?? {})) console.log(row(k, v));
  if (clock) {
    console.log(`  world clock: +${clock.game_s.toFixed(0)} game s in ${clock.elapsed_s.toFixed(1)} s (rate ${clock.rate_before.toFixed(1)} -> ${clock.rate_after.toFixed(1)}), jump ${clock.jump_s.toFixed(0)} game s, network time ${clock.network_jump_s.toFixed(1)} s (world paused up to ${clock.pause_s.toFixed(1)} s)${clock.ok ? "" : "  CLOCK JUMPED"}`);
  } else console.log("  world clock: not read (rig not in a game, or a build without the clock)");
  if (handover_census) {
    const h = handover_census;
    console.log(
      `  handover census (old at its save vs new after its delta load): ${h.differences} differences; day ${h.clock.before ? `${h.clock.before.day} ${h.clock.before.day_time.toFixed(0)} s -> ${h.clock.after?.day} ${h.clock.after?.day_time.toFixed(0)} s` : "not read"}${h.clock.ok ? "" : " (CHANGED)"}; ${h.classes.length} classes changed count; supply crates kept ${h.crates.kept}, moved ${h.crates.moved}, lost ${h.crates.lost}, new ${h.crates.new} (volumes ${h.crates.volume_fill[0]} -> ${h.crates.volume_fill[1]}); creatures and unsaved actors kept ${h.placed.kept} (+${h.placed.renamed} remade in place, farthest ${h.placed.max_cm} cm), moved ${h.placed.moved}, health/torpor changed ${h.placed.changed} (+${h.placed.settled} set by the game on its first tick), lost ${h.placed.lost}, new ${h.placed.new}; made again by the game once the player was back: ${h.remade_classes.map(([c, a, b]) => `${c} ${a}->${b}->${a}`).join(", ") || "none"}; per connection (not counted): ${h.runtime_classes.map(([c, a, b]) => `${c} ${a}->${b}`).join(", ") || "none"}`,
    );
    for (const [c, a, b] of h.classes.slice(0, 25)) console.log(`    ${c}: ${a} -> ${b}`);
    if (h.placed.moved_top.length) console.log(`    moved: ${h.placed.moved_top.join(", ")}`);
    if (h.placed.changed_top.length) console.log(`    changed: ${h.placed.changed_top.join(", ")}`);
    if (h.placed.lost_by_class.length) console.log(`    lost: ${h.placed.lost_by_class.map(([c, n]) => `${c} ${n}`).join(", ")}`);
    if (h.placed.new_by_class.length) console.log(`    new: ${h.placed.new_by_class.map(([c, n]) => `${c} ${n}`).join(", ")}`);
  } else if (census) console.log("  handover census: missing (a side wrote no world-census-old/new.txt)");
  if (result.new_crashes.length) console.log(`  CRASH: ${result.new_crashes.join(", ")}`);
  return result;
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const testmap = flag(args, "--testmap");
  const slot = (flag(args, "--slot") ?? "rig-2") as RigSlotName;
  const count = Number(flag(args, "--count") ?? 1);
  const census = args.includes("--census");
  arkBin = flag(args, "--ark") ?? arkBin;
  damageStasised = Number(flag(args, "--damage-stasised") ?? 0) || 0;
  censusDump = (flag(args, "--dump") ?? "").split(",").filter((w) => /^[\w.-]+$/.test(w));
  if (!testmap || !(count >= 1)) {
    console.error("usage: bun tools/accept/handover-timeline.ts --testmap <name> [--slot rig-2] [--label <x>] [--count N] [--census [--dump <object or class,...>] [--damage-stasised N]] [--ark <box path>] [--out <file.json>]");
    process.exit(2);
  }
  const label = flag(args, "--label") ?? null;
  const rounds = [];
  for (let i = 1; i <= count; i++) {
    const r = await once(testmap, slot, count > 1 ? `${label ?? "soak"}-${i}` : label, census);
    rounds.push({ ...r, ok: roundOk(r) });
    if (count > 1) console.log(`round ${i}/${count}: ${rounds.at(-1)!.ok ? "ok" : "FAILED"}`);
    if (r.new_crashes.length) break;
  }
  const out = flag(args, "--out");
  if (out) writeFileSync(out, `${JSON.stringify(count > 1 ? rounds : rounds[0], null, 2)}\n`);
  if (count > 1) {
    const ok = rounds.filter((r) => r.ok).length;
    const back = rounds.map((r) => r.client?.back_in_ms ?? r.client?.hello_ms).filter((v): v is number => v !== undefined);
    const fromWelcome = rounds.map((r) => (r.client?.back_in_ms ?? r.client?.hello_ms ?? NaN) - (r.client?.welcome_ms ?? NaN)).filter(Number.isFinite);
    console.log(`soak: ${ok}/${rounds.length} ok of ${count}, crashes ${rounds.reduce((n, r) => n + r.new_crashes.length, 0)}, back in from the reconnect ${back.map((v) => (v / 1000).toFixed(1)).join(" ")} s, from the welcome ${fromWelcome.map((v) => (v / 1000).toFixed(2)).join(" ")} s`);
    console.log(`  server out ${rounds.map((r) => (Number(r.server?.out_ms) / 1000).toFixed(2)).join(" ")} s (box load ${rounds.map((r) => r.box_load ?? "?").join(" ")})`);
    if (census) console.log(`  handover census differences ${rounds.map((r) => r.handover_census?.differences ?? "missing").join(" ")}`);
  }
  process.exit(rounds.length === count && rounds.every((r) => r.ok) ? 0 : 1);
}

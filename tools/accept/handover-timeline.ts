#!/usr/bin/env bun
// One players-on handover of a testmap with a networked rig player on it, timed from both sides
// (Stage 91): the server's stage line and the new process's first frames, and the rig client's
// reconnect from "told to reconnect" to "back in the world" (`hello`).
//
//   bun tools/accept/handover-timeline.ts --testmap <name> [--slot rig-2] [--label before] [--count N] [--out file.json]
// `--count N` is a soak: N handovers in a row, each must bring the player back with nothing lost and
// no new crash dump, crash stack or payload breadcrumb in the slot; it stops at the first crash.
// Each round also reads the world clock (`game state`) before and after: a jump beyond the day or
// night rate fails the round (clockCheck). `--census` takes a live world census (arkfix
// `world-census.req`) on the old server and the new one and lists what changed (diffCensus).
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

/** A live world census (arkfix `world-census.txt`): actors per class, every supply crate, every crate spawn volume's fill. */
export interface Census {
  world_time: number;
  classes: Map<string, number>;
  crates: CensusCrate[];
  volumes: { name: string; crates: number; max: number }[];
}

export function parseCensus(text: string): Census {
  const c: Census = { world_time: Number(text.match(/world_time=([\d.]+)/)?.[1] ?? NaN), classes: new Map(), crates: [], volumes: [] };
  for (const l of text.split(/\r?\n/)) {
    const f = l.split("\t");
    if (f[0] === "C" && f.length >= 3) c.classes.set(f[2]!, Number(f[1]));
    else if (f[0] === "S" && f.length >= 5) {
      const k: CensusCrate = { class: f[1]!, at: [Number(f[2]), Number(f[3]), Number(f[4])] };
      if (f.length >= 8) Object.assign(k, { name: f[5]!, unsaved: f[6] === "1", volume: f[7]! });
      c.crates.push(k);
    } else if (f[0] === "V" && f.length === 4) c.volumes.push({ name: f[1]!, crates: Number(f[2]), max: Number(f[3]) });
  }
  return c;
}

/** A crate that stayed put: same class within this distance (cm). */
const SAME_CRATE_CM = 100;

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

/** Crash evidence in a rig slot: dumps and crash stacks in Saved/Logs, and the payload's breadcrumb. */
export function crashMarks(dir: string, win64: string): string[] {
  const logs = join(dir, "ShooterGame", "Saved", "Logs");
  const dumps = existsSync(logs) ? readdirSync(logs).filter((f) => /\.(dmp|crashstack)$/i.test(f)) : [];
  const crumb = join(win64, "crash-breadcrumb.txt");
  return [...dumps, ...(existsSync(crumb) ? [`crash-breadcrumb.txt@${statSync(crumb).mtimeMs}`] : [])];
}

/** One soak round's verdict: the player came back (and, with a kept world, fully back) with nothing lost. */
export function roundOk(r: { server: Record<string, number | string> | null; client: ClientTimeline | null; new_crashes: string[]; clock?: { ok: boolean } | null }): boolean {
  const c = r.client;
  const kept = c?.kept_world_ms !== undefined;
  const clockOk = r.clock?.ok ?? true;
  return !!r.server && r.server.lost === "nothing lost" && c?.hello_ms !== undefined && (!kept || c.back_in_ms !== undefined) && r.new_crashes.length === 0 && clockOk;
}

/** The box's `ark` that runs the gate (`--ark`: a dev build's, to try a panel change on a testmap). */
let arkBin = "/srv/ark/bin/ark";

async function once(testmap: string, slot: RigSlotName, label: string | null, census = false) {
  const paths = slotPaths(slot);
  const logFile = paths.logFile;
  const mark = statSync(logFile).size;
  const crashesBefore = new Set(crashMarks(paths.dir, paths.win64));
  const clockBefore = await clockPair(slot);
  const censusBefore = census ? censusOnBox(testmap) : null;
  // The box's 1-minute load: the save and the standby's first frames slow down when other maps save at once.
  const h = sshExec(`cut -d' ' -f1 /proc/loadavg; timeout 600 ${arkBin} gate handover ${testmap} 2>&1`, { capture: true });
  const serverOut = String(h.stdout ?? "");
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
  const censusAfter = census ? censusOnBox(testmap) : null;
  const world = censusBefore && censusAfter ? diffCensus(parseCensus(censusBefore), parseCensus(censusAfter)) : null;
  const result = {
    label,
    testmap,
    slot,
    server,
    box_load: Number(serverOut.split(/\r?\n/, 1)[0]) || null,
    standby: parseStandbyLines(journal),
    client,
    new_crashes: crashMarks(paths.dir, paths.win64).filter((m) => !crashesBefore.has(m)),
    // With --dump the raw censuses (their P lines) go into the record.
    ...(censusDump.length ? { census_text: { before: censusBefore, after: censusAfter } } : {}),
    clock,
    world,
  };
  console.log(`handover ${testmap} with ${slot} (${label ?? "unlabelled"})`);
  console.log(serverOut.split(/\r?\n/).filter((l) => l.startsWith("[handover]")).slice(-1)[0] ?? "(no server summary)");
  console.log(`  save: ${result.server?.save_how ?? "?"} | box load ${result.box_load ?? "?"}`);
  console.log(`  standby: ${JSON.stringify(result.standby)}`);
  console.log("  client (from 'told to reconnect'):");
  for (const [k, v] of Object.entries(client ?? {})) console.log(row(k, v));
  if (clock) {
    console.log(`  world clock: +${clock.game_s.toFixed(0)} game s in ${clock.elapsed_s.toFixed(1)} s (rate ${clock.rate_before.toFixed(1)} -> ${clock.rate_after.toFixed(1)}), jump ${clock.jump_s.toFixed(0)} game s, network time ${clock.network_jump_s.toFixed(1)} s (world paused up to ${clock.pause_s.toFixed(1)} s)${clock.ok ? "" : "  CLOCK JUMPED"}`);
  } else console.log("  world clock: not read (rig not in a game, or a build without the clock)");
  if (world) {
    console.log(
      `  world census: ${world.classes.length} classes changed count; supply crates kept ${world.crates_kept}, moved ${world.crates_moved.length}, lost ${world.crates_lost.length}, new ${world.crates_new.length}; crates counted by volumes ${world.volume_fill[0]} -> ${world.volume_fill[1]}`,
    );
    for (const [c, a, b] of world.classes.slice(0, 25)) console.log(`    ${c}: ${a} -> ${b}`);
  } else if (census) console.log("  world census: not taken (arkfix without world-census.req?)");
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
  censusDump = (flag(args, "--dump") ?? "").split(",").filter((w) => /^[\w.-]+$/.test(w));
  if (!testmap || !(count >= 1)) {
    console.error("usage: bun tools/accept/handover-timeline.ts --testmap <name> [--slot rig-2] [--label <x>] [--count N] [--census [--dump <object or class,...>]] [--ark <box path>] [--out <file.json>]");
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
  }
  process.exit(rounds.length === count && rounds.every((r) => r.ok) ? 0 : 1);
}

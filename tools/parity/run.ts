// `openark parity`: A/B a performance change against stock on two testmaps booted from one save copy.
//   openark parity list                      cases and what the gate needs
//   openark parity run <case> [<case>...] [--map TheIsland] [--empty 60] [--route 240] [--seed 1] [--keep]
//   openark parity diff <a.jsonl> <b.jsonl>  compare two probe files
//   openark parity gate [--release]          the check.ts / app-release gate
// A run: builds this checkout's arkfix + livemods (the live build), brings up one stock testmap plus
// one per case from the same save (hashes must match), waits until every side has settled (a side
// whose arkfix pages out what boot touched finishes that work first, `SETTLE_RULES`; its boot cost
// is recorded apart), writes parity.req to all at once (A = stock, B, C, ... = the changes;
// `arkfix-mask-<hex>` is any ad-hoc mask, for bisecting), samples CPU and RAM at each phase edge on
// the probe's own rows, pulls both parity.jsonl, diffs them and appends the record to
// tools/parity/records/ (one file per record).
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { parsePass } from "../../ark-render/tools/vps/profile-live.ts";
import { buildServerLibs } from "../../ark-render/tools/vps/live.ts";
import { shQuote, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { ARKFIX_LIB, type ArkfixBits, arkfixBits, type Case, cases, findCase, hex, ROOT, type Side, sameSide } from "./cases.ts";
import { compare, verdictTable } from "./diff.ts";
import { gateText, parityGate } from "./gate.ts";
import { type Boot, codeHash, type ParityRecord, type Resources, sideOf, writeRecord } from "./ledger.ts";
import { parseProbe } from "./probe.ts";

const OUT = resolve(ROOT, "target/parity");

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

export function requestText(run: string, s: Side, o: { empty: number; route: number; seed: number }, at?: { startWorld: number; route: number[][] }): string {
  const base = `run ${run}\nmask ${hex(s.mask)}\nidle ${s.idle}\n${s.tick ? `tick ${s.tick}\n` : ""}empty_secs ${o.empty}\nroute_secs ${o.route}\nseed ${o.seed}\n`;
  if (!at) return base;
  return `${base}start_world ${at.startWorld.toFixed(3)}\n${at.route.map((p) => `waypoint ${p.join(" ")}\n`).join("")}`;
}

/** Waypoints on a route: the probe's own default. */
export const ROUTE_POINTS = 8;

/** Bash run on the box: every side writes its world clock and its seeded route candidates. */
export function peekScript(names: string[], seed: number): string {
  const st = (n: string) => `/srv/ark/testmaps/${n}/state`;
  return `set -u
waitrow() { timeout "$3" tail -n +1 -F "$1" 2>/dev/null | grep -q -m1 -- "$2"; }
${names.map((n) => `rm -f ${st(n)}/parity.jsonl; printf 'peek\\nseed ${seed}\\n' > ${st(n)}/.parity.req && mv ${st(n)}/.parity.req ${st(n)}/parity.req`).join("\n")}
${names.map((n) => `waitrow ${st(n)}/parity.jsonl '"kind":"peek"' 30 || echo NOPEEK`).join("\n")}
${names.map((n, i) => `echo "@@${sideLabel(i)}"; grep -m1 '"kind":"peek"' ${st(n)}/parity.jsonl`).join("; ")}; echo "@@END"
`;
}

/** One start world time past the furthest-ahead clock, and the route: the first dinos (in side A's
 *  seeded order) that every side has. Each side picking its own shifted the whole route when one
 *  dino was missing on B (Dec 14, a 9-minute run thrown away as "different routes"). */
export function planStart(peeks: { world_time: number; candidates: [string, number, number, number][] }[], points = ROUTE_POINTS): { startWorld: number; route: number[][] } {
  if (!peeks.length || peeks.some((p) => !Number.isFinite(p.world_time))) throw new Error("a side wrote no world clock on peek");
  const shared = peeks[0]!.candidates.filter(([id]) => peeks.every((p) => p.candidates.some(([o]) => o === id)));
  if (shared.length < 2) throw new Error(`only ${shared.length} route dinos are on every side (of ${peeks[0]!.candidates.length}); the sides did not load one world`);
  const route = Array.from({ length: points }, (_, i) => shared[i % Math.min(points, shared.length)]!.slice(1) as number[]);
  return { startWorld: Math.max(...peeks.map((p) => p.world_time)) + START_LEAD_S, route };
}

/** Side labels in measure output: A is the stock side, B, C, ... one per change run with it. */
export const sideLabel = (i: number) => String.fromCharCode(65 + i);

/** A side boots one cold-reclaim pass when its arkfix runs RAM_OPT (which schedules the pass after
 *  the post-stasis trim, ram/mod.rs) and RAM_COLD (which runs it, ram/cold.rs). */
export function bootReclaims(mask: bigint, b: ArkfixBits = arkfixBits()): boolean {
  return ["BIT_RAM_OPT", "BIT_RAM_COLD"].every((n) => {
    const bit = b.bits.get(n);
    if (bit === undefined) throw new Error(`${ARKFIX_LIB}: ${n} not found; teach tools/parity/run.ts which sides boot-reclaim`);
    return ((mask >> BigInt(bit)) & 1n) === 1n;
  });
}

/** How a side's journal says its boot reclaim work is over (ram/cold.rs, ram/mod.rs). arkfix keeps one
 *  pending job; a post-boot pass that stops at the swap-slot edge (`swap_stopped=true`) is deferred
 *  and runs again once swap frees up, and a world save or livemods reload queues a re-reclaim. A side
 *  has settled when its last post-boot pass finished unstopped and no queued re-reclaim is left (Dec 14:
 *  settling on the first post-boot line left a deferred boot pass and a save reclaim, queued by a save
 *  during the 19-minute boot pass, inside the empty window: B 12.9% CPU against A 4.8%). Every rule is
 *  a POSIX ERE as well, so the awk that waits on the box and `settleWalk` here read lines alike. */
export const SETTLE_RULES = {
  /** Any pass's end, with its numbers. */
  pass: /arkfix: ram\/cold [a-z-]+ reclaim \(/,
  /** A save or livemods reload queued a re-reclaim. */
  queued: /arkfix: ram\/cold detected .*scheduling zero-drift re-reclaim/,
  /** The queued job ran, or was dropped (swap guard, clear_refs failure). */
  ran: /arkfix: ram\/cold (save-world|livemods-reload) (reclaim|deferred) \(|arkfix: ram\/cold clear_refs failed \((save-world|livemods-reload)\)/,
  boot: /arkfix: ram\/cold post-boot reclaim \(/,
  /** Of a post-boot line: it finished; `swap_stopped=true` means it will run again. */
  bootDone: /swap_stopped=false/,
} as const;

/** `SETTLE_RULES` over journal lines: each pass's line and the index of the line the side settled on. */
export function settleWalk(lines: string[]): { passes: string[]; settledAt: number | null } {
  const passes: string[] = [];
  let [queued, bootDone] = [false, false];
  for (const [i, l] of lines.entries()) {
    if (SETTLE_RULES.pass.test(l)) passes.push(l);
    if (SETTLE_RULES.queued.test(l)) queued = true;
    if (SETTLE_RULES.ran.test(l)) queued = false;
    if (SETTLE_RULES.boot.test(l)) bootDone = SETTLE_RULES.bootDone.test(l);
    if (bootDone && !queued) return { passes, settledAt: i };
  }
  return { passes, settledAt: null };
}

/** The awk the box runs on a side's journal: `PASS <label> <line>` per pass, `RECLAIM <label>` and exit 0
 *  where `settleWalk` settles, exit 1 if the journal ends first (the wait timed out). */
export function settleAwk(label: string): string {
  const r = SETTLE_RULES;
  return [
    `/${r.pass.source}/ { print "PASS ${label} " $0; fflush() }`,
    `/${r.queued.source}/ { q = 1 }`,
    `/${r.ran.source}/ { q = 0 }`,
    `/${r.boot.source}/ { d = ($0 ~ /${r.bootDone.source}/) }`,
    `d && !q { print "RECLAIM ${label}"; ok = 1; exit 0 }`,
    `END { if (!ok) exit 1 }`,
  ].join("\n");
}

export const COLD_SWAP_RS = "ark-render/crates/arkfix/src/ram/cold/swap.rs";

/** Seconds a side may take to settle: two post-boot passes (the first stopped at the swap-slot edge,
 *  then its re-run), each up to arkfix's pause budget (read from swap.rs) plus 5 minutes of work. */
export function bootReclaimWaitS(text = readFileSync(resolve(ROOT, COLD_SWAP_RS), "utf8")): number {
  const m = /pub const PAUSE_BUDGET_MS: u64 = ([\d_ *]+);/.exec(text);
  if (!m) throw new Error(`${COLD_SWAP_RS}: PAUSE_BUDGET_MS not found`);
  return 2 * (Math.round(m[1]!.split("*").reduce((p, x) => p * Number(x.trim().replace(/_/g, "")), 1) / 1000) + 300);
}

/** Bash run on the box: each side that boot-reclaims follows its unit's journal from its game
 *  process's start (through a FIFO, so the wait ends on the line itself) with `settleAwk`, up to
 *  `waitS`; then each side is snapshotted at that moment (a side with no reclaim at once):
 *  `SETTLE <label> <epoch> <cpu ticks> <start ticks since boot> <rss kB> <pss kB>`, after its
 *  `PASS` lines and `RECLAIM <label>` or, on timeout, `NORECLAIM <label>`. */
export function settleScript(names: string[], reclaims: boolean[], waitS: number): string {
  const sides = names.map((n, i) => ({ n, l: sideLabel(i), r: reclaims[i] ? 1 : 0 }));
  return `set -u
HZ=$(getconf CLK_TCK); BT=$(awk '/^btime/{print $2}' /proc/stat)
echo "HZ $HZ BTIME $BT"
pid() { cat /srv/ark/testmaps/$1/state/child.pid 2>/dev/null || cat /srv/ark/testmaps/$1/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-$1.service; }
follow() {
  f=$(mktemp -u); mkfifo "$f"
  timeout "$2" journalctl --user -u "$1" --since "@$3" -o cat -n all -f > "$f" 2>/dev/null & j=$!
  awk "$4" < "$f"; r=$?
  kill $j 2>/dev/null; wait $j 2>/dev/null; rm -f "$f"; return $r
}
settle() {
  p=$(pid $2)
  if [ "$3" = 1 ]; then
    s=$(awk '{print $22}' /proc/$p/stat 2>/dev/null)
    follow ark-test-$2.service ${waitS} $(( BT + \${s:-0} / HZ )) "$4" || echo "NORECLAIM $1"
  fi
  echo "SETTLE $1 $(date +%s.%N) $(awk '{print $14+$15, $22}' /proc/$p/stat) $(awk '/^Rss:/{r=$2}/^Pss:/{p=$2}END{print r" "p}' /proc/$p/smaps_rollup)"
}
${sides.map((x) => `settle ${x.l} ${x.n} ${x.r} ${shQuote(settleAwk(x.l))} &`).join("\n")}
wait
`;
}

const tenth = (v: number) => Math.round(v * 10) / 10;

/** Each side's boot from the settle step's output. */
export function parseSettle(out: string): Record<string, Boot> {
  const hz = Number(/^HZ (\d+)/m.exec(out)?.[1] ?? 100);
  const btime = Number(/ BTIME (\d+)/.exec(out)?.[1] ?? Number.NaN);
  const boots: Record<string, Boot> = {};
  for (const m of out.matchAll(/^SETTLE ([A-Z]) ([\d.]+) (\d+) (\d+) (\d+) (\d+)$/gm)) {
    const [, side, t, ticks, start, rss] = m as unknown as [string, string, string, string, string, string];
    const passes = [...out.matchAll(new RegExp(`^PASS ${side} (.*)$`, "gm"))].flatMap((x) => parsePass("", Number(t), x[1]!) ?? []);
    const sum = (f: (p: (typeof passes)[number]) => number) => tenth(passes.reduce((s, p) => s + f(p), 0));
    boots[side] = {
      secs: Number.isFinite(btime) ? tenth(Number(t) - (btime + Number(start) / hz)) : null,
      cpu_s: tenth(Number(ticks) / hz),
      rss_mb: Math.round(Number(rss) / 1024),
      reclaim: passes.length
        ? { passes: passes.length, out_mb: sum((p) => p.out_mb), wall_s: sum((p) => p.wall_s), kernel_s: sum((p) => p.kernel_s), kernel_logged: passes.every((p) => p.logged), pauses: passes.reduce((s, p) => s + p.pauses, 0) }
        : null,
      settled: !new RegExp(`^NORECLAIM ${side}$`, "m").test(out),
    };
  }
  return boots;
}

/** One side's boot in a line. */
export function bootText(b?: Boot): string {
  if (!b) return "no boot snapshot";
  const r = b.reclaim;
  const reclaim = r
    ? `; reclaim ${Math.round(r.out_mb)} MB in ${r.passes} pass(es), ${r.wall_s} s, kernel ${r.kernel_logged ? "" : "~"}${r.kernel_s} s${r.pauses ? `, ${r.pauses} pause(s) at the swap-slot edge` : ""}`
    : "";
  return `${b.secs ?? "?"} s, ${b.cpu_s} CPU-s, RSS ${b.rss_mb} MB${reclaim}${b.settled ? "" : " (NOT SETTLED: boot reclaim not over in time)"}`;
}

/** World seconds past the furthest-ahead side's clock that every side starts at (time to write the
 *  requests before the leader gets there). */
export const START_LEAD_S = 15;

/** Bash run on the box: request every side at once (each request holds the start world time and the
 *  route), CPU/RAM at each side's own start, route start and end (on its probe rows), save size,
 *  every file. names[0] is A; names[i] gets reqs[i]. */
export function measureScript(names: string[], reqs: string[], o: { empty: number; route: number }): string {
  const sides = names.map((n, i) => ({ n, l: sideLabel(i), s: `/srv/ark/testmaps/${n}/state` }));
  const all = (f: (x: (typeof sides)[number]) => string) => sides.map(f).join("; ");
  return `set -u
HZ=$(getconf CLK_TCK)
pid() { cat /srv/ark/testmaps/$1/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-$1.service; }
${all((x) => `P${x.l}=$(pid ${x.n})`)}
snap() { echo "SNAP $1 $2 $(date +%s.%N) $(awk '{print $14+$15}' /proc/$3/stat) $(awk '/^Rss:/{r=$2}/^Pss:/{p=$2}END{print r" "p}' /proc/$3/smaps_rollup)"; }
waitrow() { timeout "$3" tail -n +1 -F "$1" 2>/dev/null | grep -q -m1 -- "$2"; }
${all((x) => `rm -f ${x.s}/parity.jsonl`)}
# Every request already holds the start world time (planStart): write them all at once.
${sides.map((x, i) => `printf %s ${shQuote(reqs[i]!)} > ${x.s}/.parity.req`).join(" && ")}
${all((x) => `mv ${x.s}/.parity.req ${x.s}/parity.req`)}
echo "HZ $HZ PIDS ${sides.map((x) => `$P${x.l}`).join(" ")}"
# Each side reaches the start world time at its own wall time: snapshot each on its own rows.
side() {
  waitrow $3/parity.jsonl '"kind":"start"' ${120 + START_LEAD_S * 4} && snap start $1 $2 || { echo NOSTART; return; }
  waitrow $3/parity.jsonl '"phase":"route"' ${o.empty + 90} && snap route $1 $2 || { echo NOROUTE; return; }
  waitrow $3/parity.jsonl '"kind":"end"' ${o.route + 90} && snap end $1 $2 || echo NOEND
}
${sides.map((x) => `side ${x.l} $P${x.l} ${x.s} &`).join("\n")}
wait
for x in ${sides.map((x) => `"${x.l} ${x.n}"`).join(" ")}; do set -- $x; echo "SAVE $1 $(du -sb /srv/ark/server/ShooterGame/Saved/TestMap_$2 | cut -f1)"; done
${sides.map((x) => `echo "@@${x.l}"; cat ${x.s}/parity.jsonl`).join("; ")}; echo "@@END"
`;
}

interface Snap { label: string; side: string; t: number; ticks: number; rss_kb: number; pss_kb: number }

export function parseMeasure(out: string): { hz: number; snaps: Snap[]; save: Record<string, number>; files: Record<string, string>; a: string; b: string; notes: string[] } {
  const hz = Number(/^HZ (\d+)/m.exec(out)?.[1] ?? 100);
  const snaps: Snap[] = [];
  for (const m of out.matchAll(/^SNAP (\w+) ([A-Z]) ([\d.]+) (\d+) (\d+) (\d+)$/gm)) {
    snaps.push({ label: m[1]!, side: m[2]!, t: Number(m[3]), ticks: Number(m[4]), rss_kb: Number(m[5]), pss_kb: Number(m[6]) });
  }
  const save: Record<string, number> = {};
  for (const m of out.matchAll(/^SAVE ([A-Z]) (\d+)$/gm)) save[m[1]!] = Number(m[2]);
  const files: Record<string, string> = {};
  const parts = out.split(/^@@(END|[A-Z])\n?/m);
  for (let i = 1; i + 1 < parts.length; i += 2) if (parts[i] !== "END") files[parts[i]!] = parts[i + 1]!;
  const notes = [...out.matchAll(/^(NOPEEK|NOSTART|NOROUTE|NOEND)$/gm)].map((m) => m[1]!);
  return { hz, snaps, save, files, a: files.A ?? "", b: files.B ?? "", notes };
}

export function resources(m: ReturnType<typeof parseMeasure>, side: string): Resources {
  const s = (l: string) => m.snaps.find((x) => x.label === l && x.side === side);
  const cpu = (x?: Snap, y?: Snap) => (x && y && y.t > x.t ? Math.round(((y.ticks - x.ticks) / m.hz / (y.t - x.t)) * 1000) / 10 : null);
  const end = s("end");
  return {
    cpu_pct_empty: cpu(s("start"), s("route")),
    cpu_pct_route: cpu(s("route"), end),
    rss_mb: end ? Math.round(end.rss_kb / 1024) : null,
    pss_mb: end ? Math.round(end.pss_kb / 1024) : null,
    save_mb: m.save[side] !== undefined ? Math.round(m.save[side]! / 1048576) : null,
  };
}

const t0 = performance.now();
/** A progress line with the run's elapsed time: a wave is ~10 min of remote work. */
const say = (msg: string) => console.log(`  [${Math.round((performance.now() - t0) / 1000)}s] ${msg}`);

/** Remote lines worth showing while a step runs: wait progress, probe phases, snapshots. */
export const PROGRESS_LINE = /^(\[wait|\[testmap\]|started testmap|START_WORLD|SNAP |SETTLE |PASS |RECLAIM |NORECLAIM |NO(PEEK|START|ROUTE|END)$|SAVE |host ark has no)/;

/** Runs `cmd` on the box; lines matching `show` print as they arrive (Dec 14: a 10-min run printed nothing, then died). */
async function ssh(cmd: string, show?: RegExp): Promise<string> {
  let partial = "";
  const onOutput = show
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) if (show.test(l)) say(l.trim());
      }
    : undefined;
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput });
  const out = String(r.stdout);
  if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return out;
}

/** Resident MB a testmap needs (stock TheIsland measured 3941 MB RSS) plus slack for boot peaks. */
const MAP_MB = 4300;
/** MB available on the box before a wave starts, or no wave starts: live maps people play on must
 *  never be pushed into swap (Lead, Dec 14). */
const KEEP_FREE_MB = 8192;
/** MB left over once a wave's testmaps are up. */
const SLACK_MB = 2048;
/** Testmaps up at once at most (stock A + 2 cases), next to live maps people play on (Dec 14). */
export const MAX_MAPS = 3;

/** Cases the next wave has room for (besides its stock A map), from the box's available MB. */
export function waveRoom(freeMb: number): number {
  if (freeMb < KEEP_FREE_MB) return 0;
  return Math.max(0, Math.min(MAX_MAPS, Math.floor((freeMb - SLACK_MB) / MAP_MB)) - 1);
}

async function availableMb(): Promise<number> {
  return Number((await ssh("awk '/^MemAvailable:/{print int($2/1024)}' /proc/meminfo")).trim());
}

/** Every case, in as few waves as the box's RAM allows; RAM is read again before each wave. */
async function runAll(list: Case[], args: string[]) {
  for (let i = 0; i < list.length; ) {
    const free = await availableMb();
    const room = waveRoom(free);
    if (!room) throw new Error(`the box has ${free} MB available; a wave needs ${KEEP_FREE_MB} MB free and room for 2 testmaps (${2 * MAP_MB + SLACK_MB} MB). ${list.length - i} cases not run: ${list.slice(i).map((c) => c.id).join(" ")}`);
    const wave = list.slice(i, i + room);
    // Cases with a different A side start the next wave.
    const k = wave.findIndex((c) => !sameSide(c.a, wave[0]!.a));
    const take = k < 0 ? wave : wave.slice(0, k);
    console.log(`wave of ${take.length} case(s): ${free} MB available`);
    await run(take, args);
    i += take.length;
  }
}

/** One wave: one stock A map and one map per case, all from one save copy, all measured at once.
 *  Cases beyond a wave's room run in the next wave (runAll), never one case per run by hand. */
async function run(list: Case[], args: string[]) {
  if (list.length + 1 > MAX_MAPS) throw new Error(`${list.length + 1} testmaps in one wave; at most ${MAX_MAPS}`);
  const map = flag(args, "--map", "TheIsland");
  const o = { empty: Number(flag(args, "--empty", "60")), route: Number(flag(args, "--route", "240")), seed: Number(flag(args, "--seed", "1")) };
  const a = list[0]!.a;
  for (const c of list) if (!sameSide(c.a, a)) throw new Error(`${c.id}: its A side differs from ${list[0]!.id}'s; run it on its own`);
  const id = Date.now().toString(36).slice(-6);
  const names = [`par-${id}-a`, ...list.map((_, i) => `par-${id}-${sideLabel(i + 1).toLowerCase()}`)];
  const freeMb = await availableMb();
  if (waveRoom(freeMb) < list.length) throw new Error(`${names.length} testmaps do not fit: the box has ${freeMb} MB available (keeps ${KEEP_FREE_MB} free before a wave, ${SLACK_MB} after)`);
  const codes = list.map((c) => codeHash(c.covers));
  for (const [i, c] of list.entries()) {
    const tick = (s: Side) => (s.tick ? ` tick ${s.tick}` : "");
    console.log(`parity ${c.id}: ${c.says}\n  A mask ${hex(c.a.mask)} idle ${c.a.idle}${tick(c.a)} | ${sideLabel(i + 1)} mask ${hex(c.b.mask)} idle ${c.b.idle}${tick(c.b)} | code ${codes[i]}`);
  }
  console.log(`  ${map}, ${o.empty} s empty + ${o.route} s route, seed ${o.seed}; ${names.length} testmaps (${freeMb} MB available)`);
  say("building arkfix + livemods (release) on the box");
  const build = await buildServerLibs();
  say(`built ${build.compiled}: arkfix ${build.hashes.arkfix!.slice(0, 12)} livemods ${build.hashes.livemods!.slice(0, 12)}`);
  // Every side boots with its mask in effect (ARKFIX_MASK env at preload): boot-only fixes then
  // apply from the first line, and the probe's mid-run switch only confirms it.
  const sides: Side[] = [a, ...list.map((c) => c.b)];
  const up = (i: number) => {
    const t = sides[i]!.tick;
    const masked = upWithMask(names[i]!, `--owner parity --map ${map} --from-save ${map} --arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`, hex(sides[i]!.mask));
    return t ? `${masked} && ${tickAtBoot(names[i]!, t)}` : masked;
  };
  const hashes = async () => (await ssh(names.map((n) => `sha256sum /srv/ark/server/ShooterGame/Saved/TestMap_${n}/${map}.ark | cut -c1-64`).join("; "))).trim().split(/\s+/);
  try {
    say(`starting ${names.join(", ")}`);
    await ssh(names.map((_, i) => up(i)).join(" && "), PROGRESS_LINE);
    let h = await hashes();
    const off = names.map((_, i) => i).filter((i) => h[i] !== h[0]);
    if (off.length) {
      // The live map saved between copies: copy the odd ones again.
      await ssh(off.map((i) => `ark testmap down ${names[i]} --purge; ${up(i)}`).join(" && "));
      h = await hashes();
      const still = names.filter((_, i) => h[i] !== h[0]);
      if (still.length) throw new Error(`testmaps loaded different saves: ${still.join(", ")} differ from ${names[0]} (${h[0]})`);
    }
    console.log(`  testmaps ${names.join(", ")} up from one save (${h[0]!.slice(0, 12)}); waiting for all to be ready`);
    await ssh(names.map((n) => `ark wait ${n} ready`).join(" && "), PROGRESS_LINE);
    // Every side must run this checkout's build with its own mask, or the A/B means nothing.
    const boot = bootVerdict(await ssh(bootScript(names)), names.map((n, i) => ({ name: n, label: sideLabel(i), mask: hex(sides[i]!.mask) })), build.hashes);
    for (const l of boot.lines) say(l);
    if (boot.errors.length) throw new Error(`testmaps did not boot what this run asked for; nothing measured:\n  ${boot.errors.join("\n  ")}`);
    // Boot cost apart from steady state: the empty window starts once every side has settled.
    const reclaims = sides.map((s) => bootReclaims(s.mask));
    const waitS = bootReclaimWaitS();
    if (reclaims.some(Boolean)) say(`waiting for the boot reclaim to finish on ${names.filter((_, i) => reclaims[i]).join(", ")} (up to ${waitS} s); the empty window starts after it`);
    const boots = parseSettle(await ssh(settleScript(names, reclaims, waitS), PROGRESS_LINE));
    for (const [i, n] of names.entries()) say(`boot ${sideLabel(i)} ${n}: ${bootText(boots[sideLabel(i)])}`);
    const peekOut = await ssh(peekScript(names, o.seed), PROGRESS_LINE);
    const peekFiles = parseMeasure(peekOut).files;
    const plan = planStart(names.map((_, i) => JSON.parse(peekFiles[sideLabel(i)]?.trim() || "{}")));
    say(`START_WORLD ${plan.startWorld.toFixed(3)}; route of ${plan.route.length} dinos on every side`);
    const reqs = [requestText(`${list[0]!.id}-a`, a, o, plan), ...list.map((c) => requestText(`${c.id}-b`, c.b, o, plan))];
    say(`running all ${names.length} (${o.empty + o.route} s of world time)`);
    const out = await ssh(measureScript(names, reqs, o), PROGRESS_LINE);
    const m = parseMeasure(out);
    mkdirSync(OUT, { recursive: true });
    const base = resolve(OUT, `run-${id}`);
    for (const [lb, body] of Object.entries(m.files)) writeFileSync(`${base}-${lb.toLowerCase()}.jsonl`, body);
    const pa = parseProbe(m.files.A ?? "");
    const commit = Bun.spawnSync(["git", "rev-parse", "--short", "HEAD"], { cwd: ROOT }).stdout.toString().trim();
    const ra = resources(m, "A");
    const summary: string[] = [];
    for (const [i, c] of list.entries()) {
      const lb = sideLabel(i + 1);
      const v = compare(pa, parseProbe(m.files[lb] ?? ""));
      if (m.notes.length) v.problems.push(`probe rows missing: ${m.notes.join(", ")}`), (v.pass = false);
      const rec: ParityRecord = {
        case: c.id,
        at: new Date().toISOString(),
        commit,
        code_hash: codes[i]!,
        pass: v.pass,
        expect: c.expect,
        a: sideOf(c.a),
        b: sideOf(c.b),
        ...(c.bits ? { bits: c.bits } : {}),
        map,
        save_sha256: h[0]!,
        seconds: { empty: o.empty, route: o.route },
        resources: { a: { ...ra, boot: boots.A }, b: { ...resources(m, lb), boot: boots[lb] } },
        problems: v.problems,
        failed: v.metrics.filter((x) => !x.ok),
        metrics: v.metrics,
      };
      writeRecord(rec);
      const rb = rec.resources.b;
      console.log(`\n== ${c.id} (A vs ${lb})\n${verdictTable(v)}`);
      console.log(`  CPU % empty/route  A ${ra.cpu_pct_empty}/${ra.cpu_pct_route}  B ${rb.cpu_pct_empty}/${rb.cpu_pct_route}`);
      console.log(`  RSS MB A ${ra.rss_mb} B ${rb.rss_mb} | save MB A ${ra.save_mb} B ${rb.save_mb}`);
      console.log(`  boot (process start to settled, before the empty window)\n    A ${bootText(boots.A)}\n    ${lb} ${bootText(rb.boot)}`);
      const unexpected = c.expect !== "measure" && (c.expect === "pass") !== v.pass;
      if (unexpected) {
        console.log(`  UNEXPECTED: ${c.id} should ${c.expect}`);
        process.exitCode = 1;
      }
      const fails = rec.failed.map((x) => `${x.phase} ${x.metric} ${+x.a.toFixed(2)}->${+x.b.toFixed(2)}`);
      summary.push(`${v.pass ? "PASS" : "FAIL"} ${c.id}${unexpected ? " (UNEXPECTED)" : ""}${fails.length || v.problems.length ? `: ${[...v.problems, ...fails].join(", ")}` : ""} | CPU B ${rb.cpu_pct_empty}/${rb.cpu_pct_route} RSS ${rb.rss_mb}`);
    }
    console.log(`\nsummary (A CPU ${ra.cpu_pct_empty}/${ra.cpu_pct_route} RSS ${ra.rss_mb})\n${summary.join("\n")}`);
    console.log(`  files ${base}-{a..${sideLabel(list.length).toLowerCase()}}.jsonl; recorded in tools/parity/records/`);
  } finally {
    if (!args.includes("--keep")) await ssh(names.map((n) => `ark testmap down ${n} --purge`).join("; ")).catch((e) => console.error(`testmap down: ${e}`));
  }
}

/** Bash: `BOOT <name> <libarkfix sha> <liblivemods sha> <ARKFIX_MASK of the game process|none>` per testmap. */
export function bootScript(names: string[]): string {
  return names
    .map((n) => {
      const d = `/srv/ark/testmaps/${n}`;
      const pid = `$(cat ${d}/state/child.pid 2>/dev/null || cat ${d}/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-${n}.service)`;
      const sha = (f: string) => `$(sha256sum ${d}/${f} 2>/dev/null | cut -c1-64 || echo missing)`;
      return `p=${pid}; m=$(tr '\\0' '\\n' < /proc/$p/environ 2>/dev/null | sed -n 's/^ARKFIX_MASK=//p'); echo "BOOT ${n} ${sha("libarkfix.so")} ${sha("liblivemods.so")} \${m:-none}"`;
    })
    .join("\n");
}

const normMask = (m: string) => m.toLowerCase().replace(/^0x/, "").replace(/^0+(?=.)/, "");

/** What each side booted against what the run built and asked for; any difference is an error. */
export function bootVerdict(out: string, sides: { name: string; label: string; mask: string }[], want: Record<string, string>): { lines: string[]; errors: string[] } {
  const lines: string[] = [];
  const errors: string[] = [];
  for (const s of sides) {
    const m = new RegExp(`^BOOT ${s.name} (\\S+) (\\S+) (\\S+)$`, "m").exec(out);
    if (!m) {
      errors.push(`${s.label} ${s.name}: no boot report`);
      continue;
    }
    const [, arkfix, livemods, mask] = m as unknown as [string, string, string, string];
    const bad: string[] = [];
    if (arkfix !== want.arkfix) bad.push(`arkfix ${arkfix.slice(0, 12)} is not the build ${want.arkfix?.slice(0, 12)}`);
    if (livemods !== want.livemods) bad.push(`livemods ${livemods.slice(0, 12)} is not the build ${want.livemods?.slice(0, 12)}`);
    if (normMask(mask) !== normMask(s.mask)) bad.push(`ARKFIX_MASK ${mask}, asked ${s.mask}`);
    if (bad.length) errors.push(`${s.label} ${s.name}: ${bad.join("; ")}`);
    else lines.push(`${s.label} ${s.name}: arkfix ${arkfix.slice(0, 12)} livemods ${livemods.slice(0, 12)} mask ${mask}`);
  }
  return { lines, errors };
}

/** `ark testmap up` booting with ARKFIX_MASK in effect from preload. A host `ark` built without
 *  `--arkfix-mask` (a deploy from a branch without it; seen Dec 14) gets the export written into the
 *  testmap's own run-inner.sh and the testmap restarted before anything is measured. */
export function upWithMask(name: string, opts: string, mask: string): string {
  const flagged = `ark testmap up ${name} ${opts} --arkfix-mask ${mask}`;
  // run.sh is either a wrapper around run-inner.sh or a full copy of it (older hosts): patch every
  // script that execs the server, and refuse to go on unless each one now exports the mask.
  const dir = `/srv/ark/testmaps/${name}`;
  const fallback = `ark testmap up ${name} ${opts} && for f in ${dir}/run.sh ${dir}/run-inner.sh; do [ -f $f ] && grep -q '^exec .*ShooterGameServer' $f || continue; sed -i '/^export ARKFIX_MASK=/d; /^exec .*ShooterGameServer/i export ARKFIX_MASK=${mask}' $f && grep -q '^export ARKFIX_MASK=${mask}$' $f || exit 1; done && systemctl --user restart ark-test-${name}.service`;
  // Arg parsing fails before anything is created, so the retry starts clean.
  return `{ if out=$(${flagged} 2>&1); then echo "$out"; elif echo "$out" | grep -q "unknown option '--arkfix-mask'"; then echo "host ark has no --arkfix-mask: mask via run-inner.sh" && ${fallback}; else echo "$out"; false; fi; }`;
}

/** A side with its own tick rate runs at it from its first frame: the testmap's Engine.ini gets
 *  `NetServerMaxTickRate` and the server restarts. Switching only when the run starts left the stock-30
 *  side ~3 boot minutes at 120 Hz with the frame-counted spawns that brings (Dec 14: +12 awake dinos,
 *  +11 structures at the start against the side that ran stock-30 pace all along). */
export function tickAtBoot(name: string, hz: number): string {
  const ini = `/srv/ark/server/ShooterGame/Saved/TestMap_${name}/Config/LinuxServer/Engine.ini`;
  const sec = "[/Script/OnlineSubsystemUtils.IpNetDriver]";
  return `{ f=${ini}; mkdir -p $(dirname $f); touch $f; sed -i '/^NetServerMaxTickRate=/d' $f; if grep -qF '${sec}' $f; then sed -i 's|^\\[/Script/OnlineSubsystemUtils.IpNetDriver\\]$|&\\nNetServerMaxTickRate=${hz}|' $f; else printf '\\n%s\\nNetServerMaxTickRate=${hz}\\n' '${sec}' >> $f; fi; grep -qx 'NetServerMaxTickRate=${hz}' $f && systemctl --user restart ark-test-${name}.service && echo "tick ${name}: ${hz} Hz from boot"; }`;
}

/** Case ids in `run` args: everything that is not a flag or a flag's value. */
export function caseArgs(rest: string[]): string[] {
  const valued = new Set(["--map", "--empty", "--route", "--seed"]);
  return rest.filter((x, i) => !x.startsWith("--") && !valued.has(rest[i - 1] ?? ""));
}

async function main(argv: string[]) {
  const [sub, ...rest] = argv;
  if (sub === "list" || !sub) {
    for (const c of cases()) console.log(`${c.id.padEnd(34)} expect ${c.expect.padEnd(7)} ${c.says}`);
    return;
  }
  if (sub === "run") {
    const ids = caseArgs(rest);
    if (!ids.length) throw new Error("openark parity run <case> [<case>...]: name at least one case (openark parity list)");
    return runAll(ids.map(findCase), rest);
  }
  if (sub === "diff") {
    const v = compare(parseProbe(readFileSync(rest[0]!, "utf8")), parseProbe(readFileSync(rest[1]!, "utf8")));
    console.log(verdictTable(v));
    process.exit(v.pass ? 0 : 1);
  }
  if (sub === "gate") {
    const g = parityGate(rest.includes("--release"));
    console.log(gateText(g));
    process.exit(g.errors.length ? 1 : 0);
  }
  throw new Error(`usage: openark parity list | run <case> [<case>...] [--map M] [--empty S] [--route S] [--seed N] [--keep] | diff <a> <b> | gate [--release]`);
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

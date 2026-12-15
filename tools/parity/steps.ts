// The steps of a parity wave, as bash for the box and parsers for what it prints. Pure: no ssh, no
// build, no repo writes, so the box driver (box.ts, bundled and run under systemd-run on the host) and
// the tests share them. `run.ts` is the CLI, `wave.ts` runs a wave with these, `remote.ts` launches it.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { shQuote } from "../../ark-render/tools/lib/ssh.ts";
import { parsePass } from "../../ark-render/tools/vps/profile-live.ts";
import { ARKFIX_LIB, type ArkfixBits, arkfixBits, hex, ROOT, type Side } from "./cases.ts";
import type { Boot, Resources } from "./ledger.ts";

export function requestText(run: string, s: Side, o: { empty: number; route: number; seed: number }, at?: { startWorld: number; route: number[][] }): string {
  const base = `run ${run}\nmask ${hex(s.mask)}\nidle ${s.idle}\n${s.tick ? `tick ${s.tick}\n` : ""}${s.freezeWild ? "freeze_wild 1\n" : ""}empty_secs ${o.empty}\nroute_secs ${o.route}\nseed ${o.seed}\n`;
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
 *  route), per-process CPU ticks, per-unit cgroup CPU PSI, CPU pin and RAM at each side's own start,
 *  route start and end (on its probe rows), save size, every file. names[0] is A; names[i] gets reqs[i]. */
export function measureScript(names: string[], reqs: string[], o: { empty: number; route: number }): string {
  const sides = names.map((n, i) => ({ n, l: sideLabel(i), s: `/srv/ark/testmaps/${n}/state` }));
  const all = (f: (x: (typeof sides)[number]) => string) => sides.map(f).join("; ");
  return `set -u
HZ=$(getconf CLK_TCK); U=$(id -u)
pid() { cat /srv/ark/testmaps/$1/state/child.pid 2>/dev/null || cat /srv/ark/testmaps/$1/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-$1.service; }
${all((x) => `P${x.l}=$(pid ${x.n})`)}
snap() {
  psi=$(awk '/^some /{for(i=1;i<=NF;i++) if($i~/^total=/){sub("total=","",$i); print $i}}' /sys/fs/cgroup/user.slice/user-$U.slice/user@$U.service/app.slice/ark-test-$4.service/cpu.pressure 2>/dev/null)
  pin=$(awk '/^Cpus_allowed_list:/{print $2}' /proc/$3/status 2>/dev/null)
  echo "SNAP $1 $2 $(date +%s.%N) $(awk '{print $14+$15}' /proc/$3/stat) $(awk '/^Rss:/{r=$2}/^Pss:/{p=$2}END{print r" "p}' /proc/$3/smaps_rollup) \${psi:--} \${pin:--}"
}
waitrow() { timeout "$3" tail -n +1 -F "$1" 2>/dev/null | grep -q -m1 -- "$2"; }
${all((x) => `rm -f ${x.s}/parity.jsonl`)}
# Every request already holds the start world time (planStart): write them all at once.
${sides.map((x, i) => `printf %s ${shQuote(reqs[i]!)} > ${x.s}/.parity.req`).join(" && ")}
${all((x) => `mv ${x.s}/.parity.req ${x.s}/parity.req`)}
echo "HZ $HZ PIDS ${sides.map((x) => `$P${x.l}`).join(" ")}"
# Each side reaches the start world time at its own wall time: snapshot each on its own rows.
side() {
  waitrow $3/parity.jsonl '"kind":"start"' ${120 + START_LEAD_S * 4} && snap start $1 $2 $4 || { echo NOSTART; return; }
  waitrow $3/parity.jsonl '"phase":"route"' ${o.empty + 90} && snap route $1 $2 $4 || { echo NOROUTE; return; }
  waitrow $3/parity.jsonl '"kind":"end"' ${o.route + 90} && snap end $1 $2 $4 || echo NOEND
}
${sides.map((x) => `side ${x.l} $P${x.l} ${x.s} ${x.n} &`).join("\n")}
wait
for x in ${sides.map((x) => `"${x.l} ${x.n}"`).join(" ")}; do set -- $x; echo "SAVE $1 $(du -sb /srv/ark/server/ShooterGame/Saved/TestMap_$2 | cut -f1)"; done
${sides.map((x) => `echo "@@${x.l}"; cat ${x.s}/parity.jsonl`).join("; ")}; echo "@@END"
`;
}

interface Snap { label: string; side: string; t: number; ticks: number; rss_kb: number; pss_kb: number; psi_us: number | null; cpu_pin: string | null }

export function parseMeasure(out: string): { hz: number; snaps: Snap[]; save: Record<string, number>; files: Record<string, string>; a: string; b: string; notes: string[] } {
  const hz = Number(/^HZ (\d+)/m.exec(out)?.[1] ?? 100);
  const snaps: Snap[] = [];
  for (const m of out.matchAll(/^SNAP (\w+) ([A-Z]) ([\d.]+) (\d+) (\d+) (\d+)(?: (\d+|-))?(?: (\S+))?$/gm)) {
    snaps.push({
      label: m[1]!,
      side: m[2]!,
      t: Number(m[3]),
      ticks: Number(m[4]),
      rss_kb: Number(m[5]),
      pss_kb: Number(m[6]),
      psi_us: m[7] && m[7] !== "-" ? Number(m[7]) : null,
      cpu_pin: m[8] && m[8] !== "-" ? m[8] : null,
    });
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
  const start = s("start");
  const route = s("route");
  const end = s("end");
  const cpuPct = (x?: Snap, y?: Snap) => (x && y && y.t > x.t ? Math.round(((y.ticks - x.ticks) / m.hz / (y.t - x.t)) * 1000) / 10 : null);
  const cpuSecs = (x?: Snap, y?: Snap) => (x && y && y.ticks >= x.ticks ? Math.round(((y.ticks - x.ticks) / m.hz) * 10) / 10 : null);
  const psiPct = (x?: Snap, y?: Snap) =>
    x && y && x.psi_us !== null && y.psi_us !== null && y.t > x.t && y.psi_us >= x.psi_us
      ? Math.round((((y.psi_us - x.psi_us) / 1e6) / (y.t - x.t)) * 1000) / 10
      : null;
  const cpuPin = end?.cpu_pin ?? route?.cpu_pin ?? start?.cpu_pin ?? null;
  return {
    cpu_pct_empty: cpuPct(start, route),
    cpu_pct_route: cpuPct(route, end),
    cpu_s_empty: cpuSecs(start, route),
    cpu_s_route: cpuSecs(route, end),
    cpu_psi_some_pct_empty: psiPct(start, route),
    cpu_psi_some_pct_route: psiPct(route, end),
    cpu_pin: cpuPin,
    rss_mb: end ? Math.round(end.rss_kb / 1024) : null,
    pss_mb: end ? Math.round(end.pss_kb / 1024) : null,
    save_mb: m.save[side] !== undefined ? Math.round(m.save[side]! / 1048576) : null,
  };
}

/** Remote lines worth showing while a step runs: wait progress, probe phases, CPU pins, snapshots. */
export const PROGRESS_LINE = /^(\[wait|\[testmap\]|started testmap|START_WORLD|SNAP |SETTLE |PASS |RECLAIM |NORECLAIM |PINNED |CLAIMED |NO(PEEK|START|ROUTE|END)$|SAVE |host ark has no)/;

/** Resident MB a testmap needs (stock TheIsland measured 3941 MB RSS) plus slack for boot peaks. */
export const MAP_MB = 4300;
/** MB available on the box before a wave starts, or no wave starts: live maps people play on must
 *  never be pushed into swap (Lead, Dec 14). */
export const KEEP_FREE_MB = 8192;
/** MB left over for a minimal 2-map wave when the host is tight (14.7 GiB free with Jon playing). */
export const SLACK_MB = 2048;

/** Total testmaps that fit in the host's available RAM while protecting live player maps from swap.
 *  No artificial map cap: scales with host RAM and available CPUs. */
export function ramSlots(freeMb: number): number {
  if (freeMb < KEEP_FREE_MB) return 0;
  const tight = Math.floor((freeMb - SLACK_MB) / MAP_MB);
  if (tight <= 2) return tight;
  return Math.max(2, Math.floor((freeMb - KEEP_FREE_MB) / MAP_MB));
}

/** Cases a single wave has room for (besides its 1 shared stock A map), from available RAM and optional CPU cap. */
export function waveRoom(freeMb: number, maxMaps?: number): number {
  const slots = maxMaps !== undefined ? Math.min(ramSlots(freeMb), maxMaps) : ramSlots(freeMb);
  return Math.max(0, slots - 1);
}


/** Bash: `BOOT <name> <libarkfix sha> <liblivemods sha> <ARKFIX_MASK in the game's environment|none>
 *  <mask arkfix logged it applied since that process started|none>` per testmap. The environment says
 *  what was asked; arkfix's own `arkfix: ARKFIX_MASK=<hex>` line (lib.rs install) says it took it (E22:
 *  a run booted with the default mask and only the numbers showed it). */
export function bootScript(names: string[]): string {
  return [
    `HZ=$(getconf CLK_TCK); BT=$(awk '/^btime/{print $2}' /proc/stat)`,
    ...names.map((n) => {
      const d = `/srv/ark/testmaps/${n}`;
      const pid = `$(cat ${d}/state/child.pid 2>/dev/null || cat ${d}/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-${n}.service)`;
      const sha = (f: string) => `$(sha256sum ${d}/${f} 2>/dev/null | cut -c1-64 || echo missing)`;
      const logged = `$(journalctl --user -u ark-test-${n}.service --since "@$(( BT + $(awk '{print $22}' /proc/$p/stat 2>/dev/null || echo 0) / HZ ))" -o cat 2>/dev/null | sed -n 's/^.*arkfix: ARKFIX_MASK=//p' | tail -1)`;
      return `p=${pid}; m=$(tr '\\0' '\\n' < /proc/$p/environ 2>/dev/null | sed -n 's/^ARKFIX_MASK=//p'); l=${logged}; echo "BOOT ${n} ${sha("libarkfix.so")} ${sha("liblivemods.so")} \${m:-none} \${l:-none}"`;
    }),
  ].join("\n");
}

const normMask = (m: string) => m.toLowerCase().replace(/^0x/, "").replace(/^0+(?=.)/, "");

/** What each side booted against what the run built and asked for; any difference is an error. */
export function bootVerdict(out: string, sides: { name: string; label: string; mask: string }[], want: Record<string, string>): { lines: string[]; errors: string[] } {
  const lines: string[] = [];
  const errors: string[] = [];
  for (const s of sides) {
    const m = new RegExp(`^BOOT ${s.name} (\\S+) (\\S+) (\\S+) (\\S+)$`, "m").exec(out);
    if (!m) {
      errors.push(`${s.label} ${s.name}: no boot report`);
      continue;
    }
    const [, arkfix, livemods, mask, logged] = m as unknown as [string, string, string, string, string];
    const bad: string[] = [];
    if (arkfix !== want.arkfix) bad.push(`arkfix ${arkfix.slice(0, 12)} is not the build ${want.arkfix?.slice(0, 12)}`);
    if (livemods !== want.livemods) bad.push(`livemods ${livemods.slice(0, 12)} is not the build ${want.livemods?.slice(0, 12)}`);
    if (normMask(mask) !== normMask(s.mask)) bad.push(`ARKFIX_MASK ${mask}, asked ${s.mask}`);
    else if (normMask(logged) !== normMask(s.mask)) bad.push(logged === "none" ? `arkfix never logged applying ARKFIX_MASK=${s.mask} (its env had it)` : `arkfix applied mask ${logged}, asked ${s.mask}`);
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
  const valued = new Set(["--map", "--empty", "--route", "--seed", "--libs", "--host"]);
  return rest.filter((x, i) => !x.startsWith("--") && !valued.has(rest[i - 1] ?? ""));
}


/** Where box runs live on the host: one dir per run (plan, bundled driver, log, status, records). */
export const BOX_ROOT = "/srv/ark/parity";
/** Lock-free atomic per-CPU claim files (`cpu-<N>.claim`) so concurrent runs pin disjoint CPUs without a global queue. */
export const CPU_CLAIMS_DIR = `${BOX_ROOT}/cpus`;
export const runDir = (id: string) => `${BOX_ROOT}/runs/${id}`;
export const unitOf = (id: string) => `openark-parity-${id}`;
/** Every testmap of run `id` starts with this. */
export const testmapPrefix = (id: string) => `par-${id}-`;

/** Groups cases that share an identical A side (baseline), preserving first-seen order, so one stock
 *  baseline testmap serves every case against that baseline instead of booting duplicates. */
export function groupByBaseline(list: PlanCase[]): PlanCase[][] {
  const groups: PlanCase[][] = [];
  for (const c of list) {
    const g = groups.find((x) => samePlanSide(x[0]!.a, c.a));
    if (g) g.push(c);
    else groups.push([c]);
  }
  return groups;
}

/** Parses Linux CPU list syntax ("0", "0,4", "0-3,6") into sorted unique logical CPU IDs. */
export function parseCpuList(spec: string): number[] {
  const out = new Set<number>();
  for (const part of spec.split(",").map((s) => s.trim()).filter(Boolean)) {
    const m = /^(\d+)-(\d+)$/.exec(part);
    if (m) {
      const lo = Number(m[1]);
      const hi = Number(m[2]);
      for (let c = lo; c <= hi; c++) out.add(c);
    } else if (/^\d+$/.test(part)) {
      out.add(Number(part));
    }
  }
  return [...out].sort((a, b) => a - b);
}

/** Parses `CPU <logical> <physical_core>` lines (from `lscpu -p=CPU,CORE`) into physical-core groups. */
export function parseCpuTopology(out: string, fallbackCores = 0): number[][] {
  const byCore = new Map<number, number[]>();
  for (const m of out.matchAll(/^CPU (\d+) (\d+)$/gm)) {
    const cpu = Number(m[1]);
    const core = Number(m[2]);
    const list = byCore.get(core) ?? [];
    if (!list.includes(cpu)) list.push(cpu);
    byCore.set(core, list);
  }
  if (byCore.size) {
    return [...byCore.entries()]
      .sort((a, b) => a[0] - b[0])
      .map(([, cpus]) => cpus.sort((a, b) => a - b));
  }
  return Array.from({ length: Math.max(0, fallbackCores) }, (_, i) => [i]);
}

/** Orders logical CPUs physical-core-first (round-robin across cores: e.g. [0,1,2,3,4,5,6,7] on a 4c/8t box)
 *  so the first `physCores` concurrent testmaps land on disjoint physical cores, and overflow lands on disjoint HT siblings. */
export function orderCpuCandidates(topology: number[][]): number[] {
  const out: number[] = [];
  const maxDepth = Math.max(0, ...topology.map((c) => c.length));
  for (let d = 0; d < maxDepth; d++) {
    for (const core of topology) {
      if (d < core.length) out.push(core[d]!);
    }
  }
  return out;
}

/** Picks `count` disjoint logical CPUs, preferring completely unoccupied physical cores first, then unused HT siblings. */
export function pickCpuPins(topology: number[][], inUse: ReadonlySet<number>, count: number): string[] | null {
  if (count <= 0) return [];
  const freeCoreFirst: number[] = [];
  const siblingFallback: number[] = [];
  for (const core of topology) {
    const unused = core.filter((c) => !inUse.has(c));
    if (!unused.length) continue;
    if (unused.length === core.length) {
      freeCoreFirst.push(unused[0]!);
      siblingFallback.push(...unused.slice(1));
    } else {
      siblingFallback.push(...unused);
    }
  }
  const ordered = [...freeCoreFirst, ...siblingFallback];
  if (ordered.length < count) return null;
  return ordered.slice(0, count).map(String);
}

/** Bash: atomically claims one disjoint logical CPU per testmap via `noclobber` files in CPU_CLAIMS_DIR
 *  (zero global flock, zero queue). Stale claims whose owning parity unit and testmap unit are inactive are
 *  reclaimed automatically. Prints `CLAIMED <name> <cpu>` on success, or releases partial claims and prints `NOCPUS <got>/<need>`. */
export function claimCpusScript(runId: string, names: string[], topology: number[][]): string {
  const candidates = orderCpuCandidates(topology);
  return `set -u
mkdir -p ${CPU_CLAIMS_DIR}
# Reclaim stale claims from dead runs/testmaps.
for f in ${CPU_CLAIMS_DIR}/cpu-*.claim; do
  [ -f "$f" ] || continue
  read -r rid tm < "$f" 2>/dev/null || { rm -f "$f"; continue; }
  [ -n "$rid" ] || { rm -f "$f"; continue; }
  u1=$(systemctl --user is-active ${unitOf("")}$rid.service 2>/dev/null || true)
  u2=$(systemctl --user is-active ark-test-$tm.service 2>/dev/null || true)
  if [ "$u1" != "active" ] && [ "$u1" != "activating" ] && [ "$u2" != "active" ] && [ "$u2" != "activating" ]; then
    rm -f "$f"
  fi
done
# Respect any live parity testmap pin even without a claim file.
live_pins=""
for u in $(systemctl --user list-units --type=service --state=running 'ark-test-par-*.service' --no-legend --plain 2>/dev/null | awk '{print $1}'); do
  c=$(systemctl --user show -p AllowedCPUs --value "$u" 2>/dev/null)
  [ -n "$c" ] && live_pins="$live_pins $c"
done
pinned_live() {
  case " $(echo "$live_pins" | tr ',' ' ') " in *" $1 "*) return 0 ;; esac
  return 1
}
claimed_files=""
claimed_lines=""
got=0
for name in ${names.map(shQuote).join(" ")}; do
  found=""
  for c in ${candidates.join(" ")}; do
    pinned_live "$c" && continue
    cf="${CPU_CLAIMS_DIR}/cpu-$c.claim"
    if ( set -o noclobber; printf '%s %s\\n' ${shQuote(runId)} "$name" > "$cf" ) 2>/dev/null; then
      found="$c"
      claimed_files="$claimed_files $cf"
      claimed_lines="$claimed_lines
CLAIMED $name $c"
      got=$((got + 1))
      break
    fi
  done
  if [ -z "$found" ]; then
    for cf in $claimed_files; do rm -f "$cf"; done
    echo "NOCPUS $got/${names.length}"
    exit 0
  fi
done
printf '%s\\n' "$claimed_lines" | sed '/^$/d'
`;
}

export function parseClaimCpus(out: string): Record<string, string> | null {
  if (/^NOCPUS /m.test(out)) return null;
  const pins: Record<string, string> = {};
  for (const m of out.matchAll(/^CLAIMED (\S+) (\S+)$/gm)) pins[m[1]!] = m[2]!;
  return Object.keys(pins).length ? pins : null;
}

/** Bash: releases CPU claim files owned by `runId` (all of them, or only `names` when given). */
export function releaseCpusScript(runId: string, names?: string[]): string {
  const filter = names?.length
    ? `case " ${names.join(" ")} " in *" $tm "*) rm -f "$f" ;; esac`
    : `rm -f "$f"`;
  return `for f in ${CPU_CLAIMS_DIR}/cpu-*.claim; do
  [ -f "$f" ] || continue
  read -r rid tm < "$f" 2>/dev/null || continue
  if [ "$rid" = ${shQuote(runId)} ]; then ${filter}; fi
done`;
}

/** Bash: pins testmap `name` to logical CPU set `cpu` via systemd cgroup AllowedCPUs (with taskset fallback). */
export function pinCpuScript(name: string, cpu: string): string {
  const unit = `ark-test-${name}.service`;
  return `{ if systemctl --user set-property --runtime ${unit} AllowedCPUs=${cpu} 2>/dev/null; then true; else p=$(cat /srv/ark/testmaps/${name}/state/child.pid 2>/dev/null || cat /srv/ark/testmaps/${name}/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ${unit}); [ -n "$p" ] && taskset -apc ${cpu} "$p" >/dev/null; fi; echo "PINNED ${name} cpu=${cpu}"; }`;
}

/** Bash: event-driven wait until any testmap or parity unit exits (kernel journald stream; zero polling). */
export function waitHostEventScript(timeoutS: number): string {
  return `timeout ${Math.max(1, Math.round(timeoutS))} journalctl --user -n 0 -f -u 'ark-test-*.service' -u 'openark-parity-*.service' -o cat 2>/dev/null | grep -q -m1 -E 'Deactivated|Stopped|Finished|Consumed' || true`;
}

/** One side of a planned case: arkfix mask (hex), empty-map switch, tick rate (unset: the testmap's
 *  own), and whether it boot-reclaims. */
export interface PlanSide { mask: string; idle: 0 | 1; tick?: number; freeze_wild?: true; reclaims: boolean }
export const samePlanSide = (x: PlanSide, y: PlanSide) => x.mask === y.mask && x.idle === y.idle && x.tick === y.tick && !x.freeze_wild === !y.freeze_wild;
export interface PlanCase { id: string; says: string; expect: "pass" | "fail" | "measure"; bits?: string[]; code_hash: string; a: PlanSide; b: PlanSide }
/** Everything the box driver needs, resolved on the PC (cases, code hashes, the build): the driver
 *  reads no repo file. */
export interface RunPlan {
  id: string;
  at: string;
  commit: string;
  owner: { host: string; root: string };
  map: string;
  empty: number;
  route: number;
  seed: number;
  keep: boolean;
  build: { arkfix: string; livemods: string; hashes: { arkfix: string; livemods: string } };
  /** Seconds a side may take to settle its boot reclaim (bootReclaimWaitS). */
  waitS: number;
  hash_v: 1 | 2;
  cases: PlanCase[];
}

export const sideOfPlan = (s: PlanSide): Side => ({ mask: BigInt(`0x${s.mask}`), idle: s.idle, ...(s.tick ? { tick: s.tick } : {}), ...(s.freeze_wild ? { freezeWild: true as const } : {}) });
/** A planned side as a record stores it. */
export const recordSide = (s: PlanSide) => ({ mask: s.mask, idle: s.idle, ...(s.tick ? { tick: s.tick } : {}), ...(s.freeze_wild ? { freeze_wild: true as const } : {}) });

/** What else the host was doing as a wave started and ended; kept in every record (A51, A89). */
/** `cpu_some_avg10`: CPU pressure of the slice the testmaps run in (the ark login's app.slice, where every
 *  ark-test-*.service and this run's unit live): % of the last 10 s some testmap task waited for a CPU. null where the
 *  cgroup file is missing (not cgroup v2). */
export interface HostSnap {
  load1: number;
  cores: number;
  mem_available_mb: number;
  swap_used_mb: number;
  swapout_kbps: number;
  cpu_some_avg10?: number | null;
  testmaps: string[];
  /** Physical-core groups of logical CPUs from `lscpu -p=CPU,CORE` (e.g. [[0,4],[1,5],[2,6],[3,7]]). */
  cpu_topology?: number[][];
  /** Logical CPUs currently pinned/claimed by active parity testmaps. */
  pinned_cpus?: number[];
}

/** Bash: `HOST <load1> <cores> <MemAvailable MB> <swap used MB> <swap-out KB/s over sampleS> <testmap slice cpu some avg10 | ->`,
 *  `CPU <logical> <core>` topology, `PIN <unit> <cpus>` live pins, and `TESTMAP <name>` per testmap on the host. */
export function hostScript(sampleS = 5): string {
  return `set -u
v() { awk '/^pswpout /{print $2}' /proc/vmstat; }
o1=$(v); sleep ${sampleS}; o2=$(v)
u=$(id -u); psi=$(awk '/^some /{sub("avg10=", "", $2); print $2}' /sys/fs/cgroup/user.slice/user-$u.slice/user@$u.service/app.slice/cpu.pressure 2>/dev/null)
echo "HOST $(cut -d' ' -f1 /proc/loadavg) $(nproc) $(awk '/^MemAvailable:/{a=$2}/^SwapTotal:/{t=$2}/^SwapFree:/{f=$2}END{print int(a/1024), int((t-f)/1024)}' /proc/meminfo) $(( (o2 - o1) * $(getconf PAGESIZE) / 1024 / ${sampleS} )) \${psi:--}"
lscpu -p=CPU,CORE 2>/dev/null | awk -F, '!/^#/ && NF>=2 {print "CPU " $1 " " $2}'
for unit in $(systemctl --user list-units --type=service --state=running 'ark-test-par-*.service' --no-legend --plain 2>/dev/null | awk '{print $1}'); do
  c=$(systemctl --user show -p AllowedCPUs --value "$unit" 2>/dev/null)
  [ -n "$c" ] && echo "PIN $unit $c"
done
for f in ${CPU_CLAIMS_DIR}/cpu-*.claim; do
  [ -f "$f" ] || continue
  c=\${f##*/cpu-}; c=\${c%.claim}
  read -r rid tm < "$f" 2>/dev/null || continue
  u1=$(systemctl --user is-active ${unitOf("")}$rid.service 2>/dev/null || true)
  u2=$(systemctl --user is-active ark-test-$tm.service 2>/dev/null || true)
  if [ "$u1" = "active" ] || [ "$u1" = "activating" ] || [ "$u2" = "active" ] || [ "$u2" = "activating" ]; then
    echo "PIN claim-$tm $c"
  fi
done
ark testmap list 2>/dev/null | awk 'NR > 1 && $1 != "" {print "TESTMAP " $1}'
`;
}

export function parseHost(out: string): HostSnap {
  const m = /^HOST ([\d.]+) (\d+) (\d+) (\d+) (-?\d+)(?: ([\d.]+|-))?$/m.exec(out);
  if (!m) throw new Error(`no HOST line from the host preflight:\n${out.trim().split("\n").slice(-5).join("\n")}`);
  const cores = Number(m[2]);
  const topology = parseCpuTopology(out, cores);
  const pinned = new Set<number>();
  for (const p of out.matchAll(/^PIN \S+ (\S+)$/gm)) {
    for (const c of parseCpuList(p[1]!)) pinned.add(c);
  }
  const hasTopology = /^CPU \d+ \d+$/m.test(out);
  return {
    load1: Number(m[1]),
    cores,
    mem_available_mb: Number(m[3]),
    swap_used_mb: Number(m[4]),
    swapout_kbps: Number(m[5]),
    cpu_some_avg10: m[6] && m[6] !== "-" ? Number(m[6]) : null,
    testmaps: [...out.matchAll(/^TESTMAP (\S+)$/gm)].map((x) => x[1]!),
    ...(hasTopology ? { cpu_topology: topology } : {}),
    ...(pinned.size ? { pinned_cpus: [...pinned].sort((a, b) => a - b) } : {}),
  };
}

/** A wave starts on a host that is not paging out or CPU-starved. Concurrent parity runs are allowed
 *  and pinned to disjoint CPUs (Stage 116: no single-slot lease queue or other-parity rejection).
 *  CPU is judged by the pressure the testmap slice itself sees, not load average: everything that is not
 *  a game or a testmap runs at idle CPU weight on the game host (compute host-share.mjs). */
export const HOST_LIMITS = { cpuSomeAvg10: 20, loadPerCore: 1, swapoutKbps: 2048 } as const;

/** Why the host can't start a wave now (empty: it can). Concurrent parity runs never block each other. */
export function hostBusy(h: HostSnap, _own = ""): string[] {
  const why: string[] = [];
  if (h.cpu_some_avg10 != null) {
    if (h.cpu_some_avg10 > HOST_LIMITS.cpuSomeAvg10) why.push(`testmaps waited for CPU ${h.cpu_some_avg10}% of the last 10 s (limit ${HOST_LIMITS.cpuSomeAvg10}%)`);
  } else if (h.load1 > h.cores * HOST_LIMITS.loadPerCore) why.push(`load ${h.load1} on ${h.cores} cores (limit ${h.cores * HOST_LIMITS.loadPerCore}; no testmap CPU pressure reading)`);
  if (h.swapout_kbps > HOST_LIMITS.swapoutKbps) why.push(`paging out ${h.swapout_kbps} KB/s (limit ${HOST_LIMITS.swapoutKbps})`);
  return why;
}

export const hostText = (h: HostSnap) => {
  const freeCpus = Math.max(0, h.cores - (h.pinned_cpus?.length ?? 0));
  return `load ${h.load1}/${h.cores} cores (${freeCpus} unpinned), testmap CPU wait ${h.cpu_some_avg10 ?? "?"}%, ${h.mem_available_mb} MB available, swap ${h.swap_used_mb} MB used, paging out ${h.swapout_kbps} KB/s, ${h.testmaps.length} testmaps`;
};

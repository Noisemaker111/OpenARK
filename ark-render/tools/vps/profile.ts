// `openark vps profile`: where a testmap's CPU goes, by subsystem, on the parity route (Stage 88).
//   openark vps profile [--map TheIsland] [--sides stock,default] [--empty 30] [--route 120] [--seed 1] [--keep]
//   openark vps profile [...] --phase empty [--idle 0] [--tick 120]   sample the empty map instead (live maps: --idle 0)
//   openark vps profile show <target/server-profile/run-<id>.json>
//   openark vps profile fns <run-<id>.json> [--side B] [--self | --under|--callers <regex> [--depth N] | --addr <regex>] [--top N]   by function
//   openark vps profile again <run-<id>.out> [<arkfix .so on the box> <livemods .so>]   re-classify a saved run
//   openark vps profile live [--secs 20] [--hours 12]   running maps, read-only (profile-live.ts)
// One testmap per side from one save copy (like `openark parity`, built from this checkout), the parity
// probe's empty phase then its route, and during the route: arkfix's game-thread stack sampler
// (`tick-profile.req`, bootprof.rs) plus every thread's CPU from /proc. The box runs
// perf_event_paranoid=4 and the ark user has no sudo, so `perf record` is refused; the in-process
// sampler is the same timer-driven stack sampling. Frames are named from the symxfer map
// (/srv/ark/ShooterGameServer.map) and the exe's exports, then grouped by profile-classify.ts.
// Sides: `stock` (mask 0), `default` (every default arkfix bit), or an arkfix mask in hex.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { arkfixBits, hex, maskOf } from "../../../tools/parity/cases.ts";
import { bootScript, bootVerdict, parseMeasure, peekScript, planStart, PROGRESS_LINE, requestText, sideLabel, START_LEAD_S, upWithMask } from "../../../tools/parity/run.ts";
import { shQuote, sshRun, stripMsysPrefix } from "../lib/ssh.ts";
import { buildServerLibs } from "./live.ts";
import { asmLabels, breakdown, fnTable, type FnMode, formatRows, loadSyms, parseProfileHeader, parseStacks, type Breakdown, threadCpu } from "./profile-classify.ts";
import { cmdProfileLive } from "./profile-live.ts";

const ROOT = resolve(import.meta.dir, "../../..");
const OUT = resolve(ROOT, "target/server-profile");
const MAP_FILE = "/srv/ark/ShooterGameServer.map";
const EXE = "/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer";
/** bootprof.rs CAP: samples one profile keeps; the rate is chosen so a full-core route fits. */
export const SAMPLE_CAP = 65_536;

/** `phase`: which window the sampler covers. `empty` is what a live map with nobody on spends
 *  (Stage 107: the six live maps burned 9-31% of a core each with 0 players, the route profile
 *  never saw it). `idle`: the server's empty-map switch, 1 as in every parity case; live maps run 0.
 *  `tick`: NetServerMaxTickRate for the run (unset: the testmap's own, the live maps' rate). */
export interface ProfileOpts { map: string; sides: string[]; empty: number; route: number; seed: number; keep: boolean; phase: "route" | "empty"; idle: 0 | 1; tick?: number }

export function parseArgs(args: string[]): ProfileOpts {
  const v = (name: string, d: string) => {
    const i = args.indexOf(name);
    return i >= 0 && args[i + 1] ? args[i + 1]! : d;
  };
  const sides = v("--sides", "stock,default").split(",").map((s) => s.trim()).filter(Boolean);
  if (!sides.length || sides.length > 3) throw new Error("--sides takes 1 to 3 of stock, default or a hex arkfix mask");
  const phase = v("--phase", "route");
  if (phase !== "route" && phase !== "empty") throw new Error("--phase is route or empty");
  const idle = v("--idle", "1");
  if (idle !== "0" && idle !== "1") throw new Error("--idle is 0 (live maps: full tick when empty) or 1 (the empty-map switch, as parity runs)");
  const tick = args.includes("--tick") ? Number(v("--tick", "")) : undefined;
  if (tick !== undefined && !(tick >= 1 && tick <= 1000)) throw new Error("--tick takes a rate in Hz");
  return { map: v("--map", "TheIsland"), sides, empty: Number(v("--empty", "30")), route: Number(v("--route", "120")), seed: Number(v("--seed", "1")), keep: args.includes("--keep"), phase, idle: Number(idle) as 0 | 1, ...(tick ? { tick } : {}) };
}

/** A side name -> its arkfix mask. */
export function sideMask(side: string, b = arkfixBits()): bigint {
  if (side === "stock") return 0n;
  if (side === "default") return ((1n << 64n) - 1n) & ~maskOf([...b.shortcuts, ...b.measuring], b);
  if (/^(0x)?[0-9a-f]+$/i.test(side)) return BigInt(`0x${side.replace(/^0x/i, "")}`);
  throw new Error(`side '${side}': use stock, default or a hex arkfix mask`);
}

/** Samples per game-thread CPU-second so a route at a full core stays under the sampler's cap. */
export function sampleHz(routeS: number): number {
  return Math.max(50, Math.min(1000, Math.floor((SAMPLE_CAP * 0.9) / Math.max(1, routeS))));
}

/** Bash on the box: every side runs the probe; at its route start (or, with phase `empty`, at the
 *  probe's start) the sampler starts and every thread's CPU is read; again at the end; then the
 *  sampler's files come back. */
export function profileScript(names: string[], reqs: string[], o: { empty: number; route: number; hz: number; phase?: "route" | "empty" }): string {
  const empty = o.phase === "empty";
  const sampler = (secs: number) => `printf '%s %s\\n' ${secs} ${o.hz} > $3/.tick-profile.req && mv $3/.tick-profile.req $3/tick-profile.req`;
  const sides = names.map((n, i) => ({ n, l: sideLabel(i), s: `/srv/ark/testmaps/${n}/state` }));
  return `set -u
HZ=$(getconf CLK_TCK)
pid() { cat /srv/ark/testmaps/$1/child.pid 2>/dev/null || systemctl --user show -p MainPID --value ark-test-$1.service; }
${sides.map((x) => `P${x.l}=$(pid ${x.n})`).join("; ")}
waitrow() { timeout "$3" tail -n +1 -F "$1" 2>/dev/null | grep -q -m1 -- "$2"; }
snap() { echo "SNAP $1 $2 $(date +%s.%N) $(awk '{print $14+$15}' /proc/$3/stat) $(awk '/^Rss:/{r=$2}/^Pss:/{p=$2}END{print r" "p}' /proc/$3/smaps_rollup)"; }
threads() { for t in /proc/$3/task/*; do awk -v P=$1 -v L=$2 -v T=\${t##*/} '{ i=index($0,"("); j=match($0,/\\) [A-Za-z] /); c=substr($0,i+1,j-i-1); rest=substr($0,j+2); split(rest,f," "); print "THR",P,L,T,f[12],f[13],c }' $t/stat 2>/dev/null; done; }
${sides.map((x) => `rm -f ${x.s}/parity.jsonl ${x.s}/tick-profile.txt ${x.s}/tick-profile.stacks`).join("; ")}
${sides.map((x, i) => `printf %s ${shQuote(reqs[i]!)} > ${x.s}/.parity.req`).join(" && ")}
${sides.map((x) => `mv ${x.s}/.parity.req ${x.s}/parity.req`).join("; ")}
echo "HZ $HZ PIDS ${sides.map((x) => `$P${x.l}`).join(" ")}"
side() {
  waitrow $3/parity.jsonl '"kind":"start"' ${120 + START_LEAD_S * 4} && { ${empty ? `${sampler(o.empty)}; ` : ""}snap start $1 $2; threads start $1 $2; } || { echo NOSTART; return; }
  waitrow $3/parity.jsonl '"phase":"route"' ${o.empty + 90} || { echo NOROUTE; return; }
  ${empty ? "" : `${sampler(o.route)}\n  `}snap route $1 $2; threads route $1 $2
  waitrow $3/parity.jsonl '"kind":"end"' ${o.route + 90} && { snap end $1 $2; threads end $1 $2; } || echo NOEND
  waitrow $3/tick-profile.stacks . 120 || echo NOPROFILE
}
${sides.map((x) => `side ${x.l} $P${x.l} ${x.s} > /tmp/profile-$$-${x.l}.out &`).join("\n")}
wait
cat ${sides.map((x) => `/tmp/profile-$$-${x.l}.out`).join(" ")}; rm -f /tmp/profile-$$-*.out
${sides.map((x) => `echo "@@${x.l}"; cat ${x.s}/parity.jsonl; echo "@@${x.l}TXT"; cat ${x.s}/tick-profile.txt 2>/dev/null; echo "@@${x.l}STACKS"; cat ${x.s}/tick-profile.stacks 2>/dev/null`).join("\n")}
echo "@@END"
`;
}

/** Splits `@@<label>` sections the script prints. */
export function sections(out: string): Record<string, string> {
  const files: Record<string, string> = {};
  const parts = out.split(/^@@(END|[A-Z](?:TXT|STACKS)?)\n?/m);
  for (let i = 1; i + 1 < parts.length; i += 2) if (parts[i] !== "END") files[parts[i]!] = parts[i + 1]!;
  return files;
}

export interface SideReport {
  label: string;
  side: string;
  mask: string;
  cpu_pct_empty: number | null;
  cpu_pct_route: number | null;
  rss_mb: number | null;
  /** Seconds of the sampled window (`phase`). */
  route_s: number | null;
  /** Which window the sampler and the thread CPU cover (absent in runs before Stage 107: route). */
  phase?: "route" | "empty";
  gt_cpu_s: number;
  threads: { name: string; threads: number; cpu_s: number }[];
  profile: Breakdown | null;
}

/** Everything the run measured, per side, from the script's output and the symbol tables. */
export function report(out: string, labels: { label: string; side: string; mask: string }[], mapText: string, nmText: string, libs: Record<string, string> = {}, phase: "route" | "empty" = "route"): SideReport[] {
  const m = parseMeasure(out);
  const f = sections(out);
  const syms = loadSyms(mapText, nmText);
  return labels.map(({ label, side, mask }) => {
    const s = (l: string) => m.snaps.find((x) => x.label === l && x.side === label);
    const pct = (x?: { t: number; ticks: number }, y?: { t: number; ticks: number }) => (x && y && y.t > x.t ? Math.round(((y.ticks - x.ticks) / m.hz / (y.t - x.t)) * 1000) / 10 : null);
    const [start, route, end] = [s("start"), s("route"), s("end")];
    // The sampled window: the route, or the empty phase before it.
    const [w0, w1] = phase === "empty" ? [start, route] : [route, end];
    const threads = phase === "empty" ? threadCpu(out, label, "start", "route", m.hz) : threadCpu(out, label, "route", "end", m.hz);
    const head = parseProfileHeader(f[`${label}TXT`] ?? "");
    const gt = (head?.gt_cpu_ms ?? 0) / 1000;
    const stacks = parseStacks(f[`${label}STACKS`] ?? "");
    return {
      label,
      side,
      mask,
      cpu_pct_empty: pct(start, route),
      cpu_pct_route: pct(route, end),
      rss_mb: end ? Math.round(end.rss_kb / 1024) : null,
      route_s: w0 && w1 ? Math.round((w1.t - w0.t) * 10) / 10 : null,
      phase,
      gt_cpu_s: gt,
      threads,
      profile: stacks.length ? breakdown(stacks, syms, gt, 4, libs) : null,
    };
  });
}

export function formatReport(sides: SideReport[]): string {
  const out: string[] = [];
  for (const x of sides) {
    const win = x.route_s ?? 0;
    const total = x.threads.reduce((a, t) => a + t.cpu_s, 0);
    out.push(`\n== ${x.label} ${x.side} (mask ${x.mask}): CPU ${x.cpu_pct_empty}% empty, ${x.cpu_pct_route}% route of one core; RSS ${x.rss_mb} MB; ${x.phase ?? "route"} window ${win} s`);
    out.push(`threads over the ${x.phase ?? "route"}: ${total.toFixed(2)} CPU-s total`);
    for (const t of x.threads.slice(0, 8)) out.push(`  ${t.name.padEnd(22)} x${String(t.threads).padEnd(3)} ${t.cpu_s.toFixed(2).padStart(7)} s ${(win ? (t.cpu_s / win) * 100 : 0).toFixed(2).padStart(6)}% core`);
    if (!x.profile) {
      out.push("  no game-thread profile came back");
      continue;
    }
    out.push(`game thread by owner (what the work was for), ${x.profile.samples} samples over ${x.gt_cpu_s.toFixed(2)} CPU-s:`);
    out.push(formatRows(x.profile.owner, win));
    out.push(`game thread by work (innermost named subsystem):`);
    out.push(formatRows(x.profile.work, win));
  }
  return out.join("\n");
}

async function ssh(cmd: string, show?: RegExp): Promise<string> {
  let partial = "";
  const onOutput = show
    ? (chunk: Buffer) => {
        const lines = (partial + chunk.toString("utf8")).split("\n");
        partial = lines.pop() ?? "";
        for (const l of lines) if (show.test(l)) console.log(`  ${l.trim()}`);
      }
    : undefined;
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput });
  const out = String(r.stdout);
  if (r.status !== 0) throw new Error(`remote step failed (exit ${r.status}):\n${out.trim().split("\n").slice(-20).join("\n")}`);
  return out;
}

/** Our own libraries' frames in a run's stacks: library file -> frame label -> offset. The server
 *  loads livemods as a private copy named `arkfix-livemods-<pid>-<stamp>.so`; it is liblivemods.so. */
export function libFrames(out: string): Map<string, Map<string, string>> {
  const m = new Map<string, Map<string, string>>();
  for (const x of out.matchAll(/\b(lib(?:arkfix|livemods)\.so|arkfix-livemods-[0-9-]+\.so)\+(0x[0-9a-f]+)/g)) {
    const file = x[1]!.startsWith("arkfix-livemods-") ? "liblivemods.so" : x[1]!;
    const s = m.get(file) ?? new Map<string, string>();
    s.set(x[0]!, x[2]!);
    m.set(file, s);
  }
  return m;
}

/** Names our own libraries' frames with addr2line on the box, against the exact .so files the run
 *  loaded (Rust hooks are not exported, so the sampler's dladdr cannot name them). Frames already
 *  in `have` are kept, so re-classifying a saved run only asks for the new ones. */
async function nameLibFrames(out: string, files: Record<string, string | undefined>, have: Record<string, string> = {}): Promise<Record<string, string>> {
  const names: Record<string, string> = { ...have };
  for (const [lib, frames] of libFrames(out)) {
    const path = files[lib] && stripMsysPrefix(files[lib]!);
    const todo = [...frames].filter(([label]) => !(label in names));
    if (!path || !todo.length) continue;
    const res = await ssh(`addr2line -f -C -e ${shQuote(path)} ${todo.map(([, off]) => off).join(" ")} 2>/dev/null | paste - - | cut -f1`);
    const fns = res.trim().split("\n");
    if (fns.length !== todo.length) throw new Error(`addr2line on ${path} named ${fns.length} of ${todo.length} frames`);
    fns.forEach((fn, i) => {
      if (fn && fn !== "??") names[todo[i]![0]] = fn.replace(/::h[0-9a-f]{16}$/, "");
    });
    // Asm stubs carry no debug info: their own ELF label wins over addr2line's neighbour.
    Object.assign(names, asmLabels(await ssh(`nm --defined-only -n ${shQuote(path)}`), new Map(todo)));
  }
  return names;
}

/** The symxfer map and the exe's exports, cached per exe hash under target/server-profile. */
async function symbolTables(): Promise<{ map: string; nm: string }> {
  const h = (await ssh(`sha256sum ${EXE} | cut -c1-16`)).trim();
  const file = resolve(OUT, `syms-${h}.json`);
  if (existsSync(file)) return JSON.parse(readFileSync(file, "utf8"));
  const map = await ssh(`cat ${MAP_FILE}`);
  const nm = await ssh(`nm -D -C -S --defined-only ${EXE}`);
  writeFileSync(file, JSON.stringify({ map, nm }));
  return { map, nm };
}

async function run(o: ProfileOpts) {
  const b = arkfixBits();
  const masks = o.sides.map((s) => sideMask(s, b));
  const id = Date.now().toString(36).slice(-6);
  const names = o.sides.map((_, i) => `prof-${id}-${sideLabel(i).toLowerCase()}`);
  const hz = sampleHz(o.phase === "empty" ? o.empty : o.route);
  mkdirSync(OUT, { recursive: true });
  console.log(`profile ${o.map}: ${o.sides.map((s, i) => `${sideLabel(i)}=${s} (${hex(masks[i]!)})`).join(", ")}; ${o.empty} s empty + ${o.route} s route, sampling the ${o.phase} (empty-map switch ${o.idle}${o.tick ? `, ${o.tick} Hz tick` : ""}), sampler ${hz} Hz`);
  const build = await buildServerLibs();
  console.log(`  built ${build.compiled}: arkfix ${build.hashes.arkfix!.slice(0, 12)} livemods ${build.hashes.livemods!.slice(0, 12)}`);
  const up = (i: number) => upWithMask(names[i]!, `--owner server-profile --map ${o.map} --from-save ${o.map} --arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`, hex(masks[i]!));
  try {
    await ssh(names.map((_, i) => up(i)).join(" && "), PROGRESS_LINE);
    await ssh(names.map((n) => `ark wait ${n} ready`).join(" && "), PROGRESS_LINE);
    const boot = bootVerdict(await ssh(bootScript(names)), names.map((n, i) => ({ name: n, label: sideLabel(i), mask: hex(masks[i]!) })), build.hashes);
    for (const l of boot.lines) console.log(`  ${l}`);
    if (boot.errors.length) throw new Error(`testmaps did not boot what this run asked for:\n  ${boot.errors.join("\n  ")}`);
    const peeks = parseMeasure(await ssh(peekScript(names, o.seed), PROGRESS_LINE)).files;
    const plan = planStart(names.map((_, i) => JSON.parse(peeks[sideLabel(i)]?.trim() || "{}")));
    const reqs = names.map((_, i) => requestText(`profile-${id}-${sideLabel(i).toLowerCase()}`, { mask: masks[i]!, idle: o.idle, ...(o.tick ? { tick: o.tick } : {}) }, o, plan));
    console.log(`  running ${o.empty + o.route} s of world time on ${names.join(", ")}`);
    const out = await ssh(profileScript(names, reqs, { empty: o.empty, route: o.route, hz, phase: o.phase }), PROGRESS_LINE);
    writeFileSync(resolve(OUT, `run-${id}.out`), out);
    const { map, nm } = await symbolTables();
    const files = { "libarkfix.so": build.arkfix, "liblivemods.so": build.livemods };
    const libs = await nameLibFrames(out, files);
    const labels = o.sides.map((s, i) => ({ label: sideLabel(i), side: s, mask: hex(masks[i]!) }));
    const sides = report(out, labels, map, nm, libs, o.phase);
    writeFileSync(resolve(OUT, `run-${id}.json`), JSON.stringify({ at: new Date().toISOString(), map: o.map, opts: o, build: build.hashes, files, libs, sides }, null, 1));
    console.log(formatReport(sides));
    console.log(`\n  saved target/server-profile/run-${id}.json (raw: run-${id}.out)`);
  } finally {
    if (!o.keep) await ssh(names.map((n) => `ark testmap down ${n} --purge`).join("; ")).catch((e) => console.error(`testmap down: ${e}`));
  }
}

export async function cmdProfile(args: string[]) {
  if (args[0] === "live") return cmdProfileLive(args.slice(1));
  if (args[0] === "show") {
    const j = JSON.parse(readFileSync(runPath(args[1]), "utf8"));
    console.log(formatReport(j.sides));
    return;
  }
  if (args[0] === "fns") return cmdFns(args.slice(1));
  if (args[0] === "again") {
    // Re-classify a saved raw run (after a rule change) without the box.
    const raw = runPath(args[1]);
    const out = readFileSync(raw, "utf8");
    const j = JSON.parse(readFileSync(raw.replace(/\.out$/, ".json"), "utf8"));
    const syms = readdirSyms();
    const files: Record<string, string | undefined> = j.files ?? { "libarkfix.so": args[2], "liblivemods.so": args[3] };
    const libs = await nameLibFrames(out, files, j.libs ?? {});
    const sides = report(out, j.sides.map((s: SideReport) => ({ label: s.label, side: s.side, mask: s.mask })), syms.map, syms.nm, libs, j.opts?.phase ?? "route");
    writeFileSync(raw.replace(/\.out$/, ".json"), JSON.stringify({ ...j, files, libs, sides }, null, 1));
    console.log(formatReport(sides));
    return;
  }
  await run(parseArgs(args));
}

/** A saved run's path as typed: `openark vps` runs from ark-render/, so a repo-relative path
 *  (target/server-profile/run-<id>.json) resolves from the repo root when it is not found as is. */
function runPath(arg: string | undefined): string {
  if (!arg) throw new Error("give a saved run: target/server-profile/run-<id>.json (or .out)");
  return existsSync(arg) ? arg : resolve(ROOT, arg);
}

/** `profile fns <run-<id>.json> [--side B] [--self | --under|--callers <regex> [--depth N] | --addr <regex>] [--top N]`: function-level
 *  CPU-seconds of a saved run, off the box (inclusive by default). */
export function cmdFns(args: string[]) {
  const arg = args.find((a) => /\.json$/.test(a));
  const file = arg && runPath(arg);
  if (!file) throw new Error("profile fns <target/server-profile/run-<id>.json> [--side B] [--self | --under|--callers <regex> [--depth N] | --addr <regex>] [--top N]");
  const v = (name: string) => {
    const i = args.indexOf(name);
    return i >= 0 ? args[i + 1] : undefined;
  };
  const j = JSON.parse(readFileSync(file, "utf8"));
  const side = v("--side") ?? j.sides.at(-1).label;
  const s = j.sides.find((x: SideReport) => x.label === side);
  if (!s) throw new Error(`no side ${side} in ${file} (sides ${j.sides.map((x: SideReport) => x.label).join(", ")})`);
  const stacks = parseStacks(sections(readFileSync(file.replace(/\.json$/, ".out"), "utf8"))[`${side}STACKS`] ?? "");
  const under = v("--under");
  const addr = v("--addr");
  const callers = v("--callers");
  const how: FnMode = under
    ? { mode: "under", re: new RegExp(under), depth: Number(v("--depth") ?? 1) }
    : callers
      ? { mode: "callers", re: new RegExp(callers), depth: Number(v("--depth") ?? 1) }
      : addr
        ? { mode: "addr", re: new RegExp(addr) }
      : args.includes("--self")
        ? { mode: "self" }
        : { mode: "incl" };
  const syms = readdirSyms();
  const rows = fnTable(stacks, loadSyms(syms.map, syms.nm), s.gt_cpu_s, how, j.libs ?? {});
  const win = s.route_s ?? 0;
  console.log(`${side} ${s.side} (mask ${s.mask}), ${s.phase ?? "route"} window ${win} s, game thread ${s.gt_cpu_s.toFixed(2)} CPU-s, ${how.mode}${under ?? callers ?? addr ? ` ${under ?? callers ?? addr}` : ""}:`);
  for (const r of rows.slice(0, Number(v("--top") ?? 40))) console.log(`  ${r.cpu_s.toFixed(2).padStart(6)} s ${(win ? (r.cpu_s / win) * 100 : 0).toFixed(2).padStart(6)}% core ${(r.share * 100).toFixed(1).padStart(5)}%  ${r.name.slice(0, 200)}`);
}

function readdirSyms(): { map: string; nm: string } {
  const f = readdirSync(OUT).find((x) => /^syms-[0-9a-f]+\.json$/.test(x));
  if (!f) throw new Error(`no cached symbol tables in ${OUT}; run a profile first`);
  return JSON.parse(readFileSync(resolve(OUT, f), "utf8"));
}

if (import.meta.main) {
  cmdProfile(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

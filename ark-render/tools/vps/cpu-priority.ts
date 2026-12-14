// `vps.ts cpu-priority <status|apply|bench>`: live ARK maps win the VPS CPU over builds, test copies and other projects.
// The policy (two cgroup v2 weights and the map slice's MemoryLow floor) lives in
// crates/panel/deploy/cpu-priority.sh, which install.sh also runs; that script additionally installs
// the ark polkit rule and enables the panel's cluster maps, so `apply` is also the boot-survival repair.
// This file reads its numbers from there, checks the kernel's live cgroup files and measures a map's ticks under a build.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { shQuote, SSH_OPTS, sshRun } from "../lib/ssh.ts";
import { MAIN_WORKSPACE } from "./build.ts";

export const CPU_PRIORITY_SCRIPT = new URL("../../crates/panel/deploy/cpu-priority.sh", import.meta.url);
/** The box's admin login (sudo). `ark` has none, so `apply` goes through this host. */
export const ADMIN_SSH_HOST = process.env.ARK_ADMIN_SSH_HOST || "vps";
export const MAP_SLICE = String.raw`system-ark\x2dmap.slice`;

export interface CpuPolicy {
  mapSliceWeight: number;
  sessionWeight: number;
  /** MemoryLow floor for the map slice, MiB: builds reclaim before map memory drops below this. */
  mapMemoryLowMb: number;
}

/** Reads the policy numbers from cpu-priority.sh so the check and the installer can never disagree. */
export function parseCpuPolicy(script: string): CpuPolicy {
  const num = (name: string) => {
    const m = new RegExp(`^${name}=(\\d+)\\s*(?:#.*)?$`, "m").exec(script);
    if (!m) throw new Error(`cpu-priority.sh has no ${name}=<number>`);
    return Number(m[1]);
  };
  return { mapSliceWeight: num("MAP_SLICE_WEIGHT"), sessionWeight: num("SESSION_WEIGHT"), mapMemoryLowMb: num("MAP_MEMORY_LOW_MB") };
}

export function loadCpuPolicy(): CpuPolicy {
  return parseCpuPolicy(readFileSync(CPU_PRIORITY_SCRIPT, "utf8"));
}

/** Runs as `ark` (no sudo): the live cgroup weights and the cgroup of every ShooterGameServer. */
export const CPU_PRIORITY_PROBE = String.raw`
R=/sys/fs/cgroup
w() { cat "$1/cpu.weight" 2>/dev/null || echo -; }
echo "weight map_slice $(w "$R/system.slice/system-ark\x2dmap.slice")"
echo "memory_low map_slice $(cat "$R/system.slice/system-ark\x2dmap.slice/memory.low" 2>/dev/null || echo -)"
echo "weight system $(w "$R/system.slice")"
echo "weight user $(w "$R/user.slice")"
for p in $(pgrep -x ShooterGameServ); do
  cg=$(sed -n 's/^0:://p' "/proc/$p/cgroup" 2>/dev/null)
  [ -n "$cg" ] && echo "proc $p $cg"
done
true
`.trim();

export type ServerKind = "map" | "test" | "other";

export interface ServerCgroup {
  pid: number;
  name: string;
  kind: ServerKind;
  cgroup: string;
}

export interface CpuPriorityProbe {
  weights: { mapSlice: number | null; system: number | null; user: number | null };
  /** Live MemoryLow of the map slice, bytes; null when the slice/file is absent. */
  mapSliceMemoryLowBytes: number | null;
  servers: ServerCgroup[];
}

export function classifyCgroup(cgroup: string): { kind: ServerKind; name: string } {
  const map = /\/ark-map@([^/]+)\.service(?:\/|$)/.exec(cgroup);
  if (map && cgroup.startsWith(`/system.slice/${MAP_SLICE}/`)) return { kind: "map", name: map[1]! };
  const test = /\/ark-test-([^/]+)\.service(?:\/|$)/.exec(cgroup);
  if (test) return { kind: "test", name: test[1]! };
  return { kind: "other", name: cgroup.split("/").filter(Boolean).pop() ?? cgroup };
}

export function parseCpuPriorityProbe(raw: string): CpuPriorityProbe {
  const weights: CpuPriorityProbe["weights"] = { mapSlice: null, system: null, user: null };
  let mapSliceMemoryLowBytes: number | null = null;
  const servers: ServerCgroup[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const [tag, a, ...rest] = line.trim().split(" ");
    if (tag === "memory_low" && a === "map_slice") {
      mapSliceMemoryLowBytes = /^\d+$/.test(rest[0] ?? "") ? Number(rest[0]) : null;
    } else if (tag === "weight") {
      const v = /^\d+$/.test(rest[0] ?? "") ? Number(rest[0]) : null;
      if (a === "map_slice") weights.mapSlice = v;
      else if (a === "system") weights.system = v;
      else if (a === "user") weights.user = v;
    } else if (tag === "proc" && a && /^\d+$/.test(a) && rest.length) {
      const cgroup = rest.join(" ");
      servers.push({ pid: Number(a), cgroup, ...classifyCgroup(cgroup) });
    }
  }
  return { weights, mapSliceMemoryLowBytes, servers };
}

export interface CpuPriorityVerdict {
  ok: boolean;
  problems: string[];
}

export function cpuPriorityVerdict(p: CpuPriorityProbe, policy: CpuPolicy): CpuPriorityVerdict {
  const problems: string[] = [];
  const maps = p.servers.filter((s) => s.kind === "map");
  if (maps.length && p.weights.mapSlice !== policy.mapSliceWeight) {
    problems.push(`map slice weight ${p.weights.mapSlice ?? "?"} (want ${policy.mapSliceWeight})`);
  }
  const wantLowBytes = policy.mapMemoryLowMb * 1024 * 1024;
  if (maps.length && (p.mapSliceMemoryLowBytes === null || p.mapSliceMemoryLowBytes < wantLowBytes)) {
    const have = p.mapSliceMemoryLowBytes === null ? "?" : `${Math.round(p.mapSliceMemoryLowBytes / 1048576)}MiB`;
    problems.push(`map slice MemoryLow ${have} (want >= ${policy.mapMemoryLowMb}MiB)`);
  }
  if (p.weights.user !== policy.sessionWeight) {
    problems.push(`user.slice weight ${p.weights.user ?? "?"} (want ${policy.sessionWeight})`);
  }
  for (const s of p.servers.filter((s) => s.kind === "other")) {
    problems.push(`ShooterGameServer pid ${s.pid} outside ark-map@ and testmaps (${s.cgroup})`);
  }
  return { ok: problems.length === 0, problems };
}

/** One line for `vps info`. */
export function formatCpuPriorityLine(p: CpuPriorityProbe, policy: CpuPolicy): string {
  const v = cpuPriorityVerdict(p, policy);
  const maps = p.servers.filter((s) => s.kind === "map").length;
  const tests = p.servers.filter((s) => s.kind === "test").length;
  const counts = `${maps} map${maps === 1 ? "" : "s"} high, ${tests} test cop${tests === 1 ? "y" : "ies"} low`;
  if (v.ok) {
    const low = p.mapSliceMemoryLowBytes === null ? "-" : `${Math.round(p.mapSliceMemoryLowBytes / 1048576)}MiB`;
    return `  CPU:       maps first (map slice ${p.weights.mapSlice ?? "-"}, user.slice ${p.weights.user}, MemoryLow ${low}): ${counts}`;
  }
  return `  CPU:       NOT SET: ${v.problems.join("; ")}; ${counts}. Fix: bun tools/vps.ts cpu-priority apply`;
}

export function formatCpuPriorityStatus(p: CpuPriorityProbe, policy: CpuPolicy): string {
  const lines = [formatCpuPriorityLine(p, policy).replace(/^ {2}CPU: {7}/, "CPU priority: ")];
  lines.push(
    `  weights: ${MAP_SLICE}=${p.weights.mapSlice ?? "-"} system.slice=${p.weights.system ?? "-"} user.slice=${p.weights.user ?? "-"}`,
  );
  lines.push(
    `  memory:  ${MAP_SLICE} MemoryLow=${p.mapSliceMemoryLowBytes === null ? "-" : `${Math.round(p.mapSliceMemoryLowBytes / 1048576)}MiB`} (want >= ${policy.mapMemoryLowMb}MiB; builds reclaim first)`,
  );
  for (const s of p.servers) {
    const tier = s.kind === "map" ? "map " : s.kind === "test" ? "test" : "??? ";
    lines.push(`  ${tier}  ${s.name.padEnd(18)} pid ${String(s.pid).padEnd(8)} ${s.cgroup}`);
  }
  return lines.join("\n");
}

export async function probeCpuPriority(): Promise<CpuPriorityProbe | null> {
  const r = await sshRun(`bash -c ${shQuote(CPU_PRIORITY_PROBE)}`, { capture: true });
  return r.status === 0 ? parseCpuPriorityProbe(String(r.stdout)) : null;
}

// ---- bench: a map's tick time with and without a full-core cargo build next to it ----

export interface BenchArgs {
  map: string;
  heartbeats: number;
  crate: string;
  /** A synced ark-render workspace on the VPS; the default is the main checkout's `vps live` one. */
  workspace: string;
  json: boolean;
}

/**
 * Where `vps live` from the main checkout builds arkfix + livemods (see live.ts liveWorkspace).
 * A function, not a constant: build.ts -> lib/env.ts -> this file -> build.ts is a load cycle.
 */
export function benchWorkspace(): string {
  return `${MAIN_WORKSPACE}-live/ark-render`;
}

export function parseBenchArgs(args: string[]): BenchArgs {
  const o: BenchArgs = { map: "TheIsland", heartbeats: 3, crate: "arkfix", workspace: benchWorkspace(), json: false };
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--map") o.map = args[++i] ?? o.map;
    else if (a === "--workspace") o.workspace = args[++i] ?? o.workspace;
    else if (a === "--heartbeats") o.heartbeats = Math.max(1, Number(args[++i]) || o.heartbeats);
    else if (a === "--crate") o.crate = args[++i] ?? o.crate;
    else if (a === "--json") o.json = true;
    else throw new Error(`cpu-priority bench: unknown argument ${a}`);
  }
  if (!/^[A-Za-z0-9_]+$/.test(o.map)) throw new Error(`cpu-priority bench: bad map name ${o.map}`);
  return o;
}

/**
 * Runs as `ark` from a login, like `vps live`: an idle window, then the same window with a looping
 * `cargo build --release` (no compiler cache, every core) in user.slice. Each window waits for
 * heartbeats+1 tick heartbeats (arkfix writes one every 30 s) and drops the first, which straddles the start.
 */
export const BENCH_REMOTE_SCRIPT = String.raw`
set -uo pipefail
MAP="$1"; N="$2"; PKG="$3"; WS="$4"
[ -f "$WS/Cargo.toml" ] || { echo "err no $WS/Cargo.toml (run vps live once, or pass --workspace)"; exit 2; }
DIAG="/srv/ark/maps/$MAP/server-diag.jsonl"
[ -f "$DIAG" ] || { echo "err no $DIAG (is $MAP a running cluster map?)"; exit 2; }
R=/sys/fs/cgroup
MS="$R/system.slice/system-ark\x2dmap.slice"
usec() { sed -n 's/^usage_usec //p' "$1/cpu.stat" 2>/dev/null || echo 0; }
# The game thread is the process's main thread; schedstat = ns on a CPU, ns runnable but waiting for one.
GT=
for p in $(cat "$MS/ark-map@$MAP.service/cgroup.procs" 2>/dev/null); do [ "$(cat /proc/$p/comm 2>/dev/null)" = ShooterGameServ ] && GT=$p; done
[ -n "$GT" ] || { echo "err no ShooterGameServer in ark-map@$MAP.service"; exit 2; }
sched() { cut -d' ' -f1,2 "/proc/$GT/schedstat" 2>/dev/null || echo "0 0"; }
T=$(mktemp -d /tmp/ark-cpu-bench.XXXXXX)
LOAD=
cleanup() { [ -n "$LOAD" ] && kill -- -"$LOAD" 2>/dev/null; wait 2>/dev/null; rm -rf "$T"; }
trap cleanup EXIT
window() {
  local label="$1" t0 m0 u0 s0 tp g0 g1
  t0=$(date +%s%N); m0=$(usec "$MS"); u0=$(usec "$R/user.slice"); s0=$(usec "$R/system.slice"); g0=($(sched))
  exec 3< <(exec tail -n 0 -F "$DIAG" 2>/dev/null); tp=$!
  timeout $(( (N + 2) * 45 )) grep --line-buffered -m $((N + 1)) '"kind":"heartbeat"' <&3 | tail -n +2 | sed "s/^/hb $label /"
  kill "$tp" 2>/dev/null; exec 3<&-
  g1=($(sched)); echo "sched $label $(( g1[0] - g0[0] )) $(( g1[1] - g0[1] ))"
  echo "usage $label $(( ($(date +%s%N) - t0) / 1000000 )) $(( $(usec "$MS") - m0 )) $(( $(usec "$R/user.slice") - u0 )) $(( $(usec "$R/system.slice") - s0 ))"
}
window idle
setsid bash -c 'cd "$1" || exit 1; while :; do RUSTC_WRAPPER= CARGO_TARGET_DIR="$2/target" cargo build --release -p "$3" >"$2/build.log" 2>&1 || exit 1; echo >>"$2/builds"; rm -rf "$2/target"; done' _ "$WS" "$T" "$PKG" &
LOAD=$!
window load
kill -0 "$LOAD" 2>/dev/null || { echo "err build loop exited early:"; tail -5 "$T/build.log" | sed 's/^/err   /'; }
echo "builds $(wc -l < "$T/builds" 2>/dev/null || echo 0)"
`.trim();

export interface HeartbeatStats {
  n: number;
  tick_hz: number;
  mean_ms: number;
  p99_ms: number;
  gap_p99_ms: number;
  gap_max_ms: number;
}

export interface BenchWindow {
  ticks: HeartbeatStats | null;
  secs: number;
  /** Cores used on average during the window, per cgroup. */
  cores: { maps: number; user: number; system: number };
  /** The map's game thread: ms on a CPU and ms runnable-but-waiting per wall second (what CPU weights decide). */
  gameThread: { cpu_ms_per_s: number; wait_ms_per_s: number } | null;
}

export interface BenchResult {
  idle: BenchWindow | null;
  load: BenchWindow | null;
  builds: number;
  errors: string[];
}

const avg = (xs: number[]) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : 0);
const r2 = (x: number) => Math.round(x * 100) / 100;

export function summarizeHeartbeats(rows: Record<string, number>[]): HeartbeatStats | null {
  if (!rows.length) return null;
  const col = (k: string) => rows.map((r) => Number(r[k] ?? 0));
  return {
    n: rows.length,
    tick_hz: r2(avg(col("tick_hz"))),
    mean_ms: r2(avg(col("mean_ms"))),
    p99_ms: r2(avg(col("p99_ms"))),
    gap_p99_ms: r2(avg(col("gap_p99_ms"))),
    gap_max_ms: r2(Math.max(...col("gap_max_ms"))),
  };
}

export function parseBenchOutput(raw: string): BenchResult {
  const hb: Record<string, Record<string, number>[]> = { idle: [], load: [] };
  const usage: Record<string, BenchWindow["cores"] & { secs: number }> = {};
  const sched: Record<string, [number, number]> = {};
  const errors: string[] = [];
  let builds = 0;
  for (const line of raw.split(/\r?\n/)) {
    const t = line.trim();
    let m: RegExpExecArray | null;
    if ((m = /^hb (idle|load) (\{.*\})$/.exec(t))) {
      try {
        hb[m[1]!]!.push(JSON.parse(m[2]!));
      } catch {
        errors.push(`bad heartbeat: ${m[2]}`);
      }
    } else if ((m = /^usage (idle|load) (\d+) (\d+) (\d+) (\d+)$/.exec(t))) {
      const secs = Number(m[2]) / 1000;
      const cores = (usec: string) => (secs > 0 ? r2(Number(usec) / 1e6 / secs) : 0);
      usage[m[1]!] = { secs: r2(secs), maps: cores(m[3]!), user: cores(m[4]!), system: cores(m[5]!) };
    } else if ((m = /^sched (idle|load) (\d+) (\d+)$/.exec(t))) sched[m[1]!] = [Number(m[2]), Number(m[3])];
    else if ((m = /^builds (\d+)$/.exec(t))) builds = Number(m[1]);
    else if (t.startsWith("err ")) errors.push(t.slice(4));
  }
  const win = (k: "idle" | "load"): BenchWindow | null => {
    const u = usage[k];
    if (!u) return null;
    const g = sched[k];
    const perSec = (ns: number) => (u.secs > 0 ? r2(ns / 1e6 / u.secs) : 0);
    const gameThread = g ? { cpu_ms_per_s: perSec(g[0]), wait_ms_per_s: perSec(g[1]) } : null;
    return { ticks: summarizeHeartbeats(hb[k]!), secs: u.secs, cores: { maps: u.maps, user: u.user, system: u.system }, gameThread };
  };
  return { idle: win("idle"), load: win("load"), builds, errors };
}

export function formatBenchResult(map: string, r: BenchResult): string {
  const row = (label: string, w: BenchWindow | null) => {
    if (!w) return `  ${label}: no data`;
    const t = w.ticks;
    const ticks = t
      ? `${t.tick_hz} Hz, tick mean ${t.mean_ms} ms, p99 ${t.p99_ms} ms, frame gap p99 ${t.gap_p99_ms} ms, max ${t.gap_max_ms} ms (${t.n} heartbeats)`
      : "no heartbeats";
    const gt = w.gameThread ? `; game thread on CPU ${w.gameThread.cpu_ms_per_s} ms/s, waiting for a CPU ${w.gameThread.wait_ms_per_s} ms/s` : "";
    return `  ${label}: ${ticks}${gt}; cores maps ${w.cores.maps} / user.slice ${w.cores.user} / system.slice ${w.cores.system} over ${w.secs} s`;
  };
  const lines = [`${map} ticks, idle box vs cargo build running:`, row("idle ", r.idle), row("build", r.load), `  release builds finished during the build window: ${r.builds}`];
  for (const e of r.errors) lines.push(`  error: ${e}`);
  return lines.join("\n");
}

function usage(): never {
  console.log(`Usage:
  bun tools/vps.ts cpu-priority status [--json]   live cgroup weights and which slice every ShooterGameServer runs in
  bun tools/vps.ts cpu-priority apply             run crates/panel/deploy/cpu-priority.sh as root on the box (live, no restarts: CPU weights, map-slice MemoryLow, ark polkit rule, enable cluster maps)
  bun tools/vps.ts cpu-priority bench [--map TheIsland] [--heartbeats 3] [--crate arkfix] [--workspace <vps dir>] [--json]
                                                  a map's tick heartbeats with and without a full-core cargo build (~4 min)`);
  process.exit(1);
}

export async function cmdCpuPriority(args: string[]) {
  const [sub = "status", ...rest] = args;
  const policy = loadCpuPolicy();
  if (sub === "status") {
    const p = await probeCpuPriority();
    if (!p) {
      console.error("cpu-priority: could not reach the VPS");
      process.exit(1);
    }
    const verdict = cpuPriorityVerdict(p, policy);
    console.log(rest.includes("--json") ? JSON.stringify({ policy, ...p, ...verdict }, null, 2) : formatCpuPriorityStatus(p, policy));
    process.exit(verdict.ok ? 0 : 1);
  }
  if (sub === "apply") {
    const script = readFileSync(CPU_PRIORITY_SCRIPT, "utf8").replace(/\r\n/g, "\n");
    const r = spawnSync("ssh", [...SSH_OPTS, ADMIN_SSH_HOST, "sudo bash -s"], {
      input: script,
      stdio: ["pipe", "inherit", "inherit"],
    });
    if (r.status !== 0) process.exit(r.status ?? 1);
    return cmdCpuPriority(["status"]);
  }
  if (sub === "bench") {
    const o = parseBenchArgs(rest);
    const remote = ["bash", "-s", "--", o.map, String(o.heartbeats), o.crate, o.workspace].map(shQuote).join(" ");
    const r = await sshRun(remote, { input: BENCH_REMOTE_SCRIPT, capture: true });
    const result = parseBenchOutput(String(r.stdout));
    console.log(o.json ? JSON.stringify({ map: o.map, ...result }, null, 2) : formatBenchResult(o.map, result));
    process.exit(r.status === 0 && !result.errors.length ? 0 : 1);
  }
  usage();
}

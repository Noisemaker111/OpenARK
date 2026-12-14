// `vps.ts live` (and `openark dev --server`): put the current server source live on running maps, no restart.
//
//   bun tools/vps.ts live [--maps <m1,m2>|all] [--libs <host dir>] [--stage-map <Map>] [--with-players] [--dry-run]
//
// `--libs <dir>` promotes libraries already built on the host (a `$WS/live/<arkfix12>-<livemods12>/` dir,
// e.g. what the other maps run) and builds only the gate tools from this checkout. Builds from another
// checkout differ by hash (the workspace path is in the binary), so this is how a gate fix reaches
// a map without a new build or a panel release.
//
// Steps, each one timed line:
//   build    sync this checkout to its VPS workspace (liveWorkspace), one `cargo build --release -p arkfix -p livemods
//            -p ark-panel -p arkswarm`, copy both .so into an immutable `$WS/live/<arkfix12>-<livemods12>/` and the
//            gate tools into `$WS/live/gate-<hash12>/`; every `ark` below is that one (GATE_TOOLS)
//   probe    per map: running pid, players, and whether its arkfix host can hot-swap (arkfix-loaded.json)
//   plan     `ark promote all --arkfix A --livemods L --maps <..> --dry-run --json` (the gate's own plan)
//   stage    only when a changing library has no staging pass: `vps.ts stage all --no-client --map <stage-map>`
//            on a held staging copy with arkswarm bots connected; a failure stops everything (nothing promoted)
//   promote  `ark promote all ... --maps <hot-swap maps> --empty-only`: canary first, in-place hot-swap,
//            auto-rollback + block on failure
// Maps whose host cannot hot-swap are never promoted (that would restart them): they are reported
// "restart-needed". Maps with players are skipped unless --with-players (promote then saves first).
// Never restarts a map and never writes /srv/ark/bin (the default for new maps).
import { spawn } from "node:child_process";
import { join } from "node:path";
import { REPO, shQuote, sshRun } from "../lib/ssh.ts";
import { parsePromotePlan, stagingNeeds, type PromotePlanJson } from "./ship.ts";
import { cargoEnv, collectFiles, defaultWorkspace, linuxMembers, packWorkspaceFiles, syncPrelude, targetSpec } from "./build.ts";

export const SERVER_LIBS = ["arkfix", "livemods"] as const;

/** live: running now; pending: verified and queued, applies at the next frame; planned: dry run only. */
export type LiveState = "live" | "pending" | "restart-needed" | "skipped" | "failed" | "planned";

/** One row of the final `openark dev` table; `at` = seconds from the command's start to this result. */
export interface LiveRow {
  target: string;
  version: string;
  state: LiveState;
  reason: string;
  at?: number;
}

export interface MapFacts {
  map: string;
  pid: number | null;
  hotSwap: boolean;
  why: string;
}

// ---------- pure helpers (tested in tools/openark.test.ts) ----------

/** Parses the probe's JSON lines into per-map hot-swap facts. */
export function parseMapFacts(out: string): MapFacts[] {
  const facts: MapFacts[] = [];
  for (const line of out.split(/\r?\n/)) {
    if (!line.trim().startsWith("{")) continue;
    try {
      const v = JSON.parse(line) as { map: string; pid: number | null; alive: boolean; receipt: { hot_swap?: boolean; pid?: number } | null };
      let why = "";
      if (!v.pid || !v.alive) why = "not running";
      else if (!v.receipt) why = "no arkfix-loaded.json (host predates hot-swap)";
      else if (v.receipt.hot_swap !== true) why = "arkfix host cannot hot-swap";
      else if (v.receipt.pid !== v.pid) why = `arkfix receipt is from pid ${v.receipt.pid}, server is ${v.pid}`;
      facts.push({ map: v.map, pid: v.pid, hotSwap: !why, why });
    } catch {}
  }
  return facts;
}

/** Maps the gate plan touches (canary, in place, handover) and those already running both libraries. */
export function planMaps(p: PromotePlanJson): { changing: string[]; current: string[] } {
  return { changing: [...p.canaries, ...p.in_place, ...p.handover], current: [...p.current] };
}

/** Splits the changing maps into ones safe to hot-swap and ones that would need a restart. */
export function splitHotSwap(changing: string[], facts: MapFacts[]): { swap: string[]; restart: { map: string; why: string }[] } {
  const swap: string[] = [];
  const restart: { map: string; why: string }[] = [];
  for (const m of changing) {
    const f = facts.find((x) => x.map === m);
    if (f?.hotSwap) swap.push(m);
    else restart.push({ map: m, why: f?.why || "no hot-swap facts for this map" });
  }
  return { swap, restart };
}

/** Per-map outcome from `ark promote` output (stdout + stderr merged). */
export function parsePromoteOutput(out: string, maps: string[]): Map<string, { state: LiveState; reason: string }> {
  const res = new Map<string, { state: LiveState; reason: string }>();
  const swaps = new Map<string, string[]>();
  for (const line of out.split(/\r?\n/)) {
    let m: RegExpMatchArray | null;
    if ((m = line.match(/\[promote\] (\S+): (arkfix|livemods) ([0-9a-f]+) live in gen (\d+) after (\d+) ms/))) {
      swaps.set(m[1]!, [...(swaps.get(m[1]!) ?? []), `${m[2]} gen ${m[4]} in ${m[5]} ms`]);
    } else if ((m = line.match(/\[promote\] (\S+): (canary_ok|applied|saved_and_applied) \((.*)\)$/))) {
      const how = swaps.get(m[1]!)?.join(", ") ?? "hot-swapped";
      res.set(m[1]!, { state: "live", reason: `${how}; ${m[2] === "canary_ok" ? "canary check passed" : m[3]}` });
    } else if ((m = line.match(/\[promote\] (\S+): skipped, players on/))) {
      res.set(m[1]!, { state: "skipped", reason: "players on (rerun with --with-players: promote saves the world first)" });
    } else if ((m = line.match(/PROMOTE HALTED on (\S+) \([^)]*\): (.*)$/))) {
      res.set(m[1]!, { state: "failed", reason: m[2]! });
    } else if ((m = line.match(/PROMOTE HALTED: canary (\S+) got players/))) {
      res.set(m[1]!, { state: "skipped", reason: "canary got players before its change; nothing promoted" });
    }
  }
  const halted = /PROMOTE HALTED|REFUSED/.test(out);
  for (const map of maps) {
    if (!res.has(map)) res.set(map, halted ? { state: "failed", reason: "not applied: the rollout halted earlier" } : { state: "failed", reason: "no result in promote output" });
  }
  return res;
}

// ---------- side effects ----------

export interface LiveOpts {
  maps: string;
  /** Host dir with libarkfix.so + liblivemods.so to promote instead of building them. */
  libs?: string;
  stageMap: string;
  withPlayers: boolean;
  dryRun: boolean;
  note: string;
  /** Timed-step runner from the caller (one line per step); throws on failure. */
  step: <T>(name: string, fn: () => Promise<T> | T) => Promise<T>;
  say: (s: string) => void;
}

const PROBE = String.raw`
const fs = require("node:fs");
const root = "/srv/ark/maps";
for (const map of fs.readdirSync(root)) {
  const dir = root + "/" + map;
  try { if (!fs.statSync(dir).isDirectory()) continue; } catch { continue; }
  let pid = null; try { pid = Number(fs.readFileSync(dir + "/child.pid", "utf8").trim()) || null; } catch {}
  let receipt = null; try { receipt = JSON.parse(fs.readFileSync(dir + "/arkfix-loaded.json", "utf8")); } catch {}
  console.log(JSON.stringify({ map, pid, alive: pid ? fs.existsSync("/proc/" + pid) : false, receipt }));
}`;

const tail = (s: string, n = 15) => s.trim().split(/\r?\n/).slice(-n).join("\n");

/**
 * The live build's VPS workspace mirrors the repo: `<ws>-live/ark-render` is the Cargo workspace and
 * `helpers/`, `games/` and the root `Cargo.toml` sit beside it, so path deps such as game-toolkit find
 * their own workspace root (`[lints] workspace = true`). The flat `vps build` workspace unpacks
 * `../helpers` into a shared `/srv/ark/helpers` with no root manifest, which fails for arkfix.
 */
export function liveWorkspace(): { top: string; ws: string } {
  const top = `${defaultWorkspace("")}-live`;
  return { top, ws: `${top}/ark-render` };
}

/** Members of the remote ark-render workspace: only crates inside it (repo-root crates stay path deps). */
export function liveMembers(members: string[]): string[] {
  return [...new Set(members.map((m) => m.replace(/\\/g, "/")).filter((m) => !m.startsWith("../")))];
}

/**
 * The gate's own tools, built from this checkout with the libraries: `ark` (stage, plan, promote)
 * and the `arkswarm` it starts. /srv/ark/bin only changes on a panel release, so a gate fix
 * never ran before one (Dec 13 2026: the Dec 9 gate's 2 s swarm hold failed every stage).
 */
export const GATE_TOOLS = ["ark-panel", "arkswarm"] as const;

export interface ServerBuild {
  arkfix: string;
  livemods: string;
  /** `ark` from this checkout; `arkswarm` sits beside it, where the gate looks first. */
  ark: string;
  hashes: Record<string, string>;
  compiled: string;
}

/**
 * Builds both server libraries and the gate tools (release, like `ark release`) in this checkout's VPS
 * workspace; returns immutable artifact paths + hashes. With `libs` (a host dir holding both .so) it
 * builds only the gate tools and hands back those libraries.
 */
export function buildServerLibs(libs?: string): Promise<ServerBuild> {
  return buildLive(libs ? { libs } : "all");
}

/** Only `ark` + `arkswarm` from this checkout (for `vps.ts panel`); `gate` is their immutable dir. */
export async function buildGateTools(): Promise<{ gate: string; ark: string; swarm: string; hash: string; compiled: string }> {
  const b = await buildLive("gate");
  const gate = b.ark.replace(/\/[^/]+$/, "");
  return { gate, ark: b.ark, swarm: `${gate}/${targetSpec(GATE_TOOLS[1]).artifacts[0]!.file}`, hash: b.hashes.gate!, compiled: b.compiled };
}

async function buildLive(what: "all" | "gate" | { libs: string }): Promise<ServerBuild> {
  const libs = typeof what === "object" ? what.libs : undefined;
  // The synced workspace is the same either way (a partial member list breaks Cargo); `libs` only narrows what builds.
  const specs = [...SERVER_LIBS, ...GATE_TOOLS].map((n) => targetSpec(n));
  const buildSpecs = what === "all" ? specs : specs.slice(SERVER_LIBS.length);
  const { top, ws } = liveWorkspace();
  const files: string[] = [];
  for (const p of new Set([...specs.flatMap((s) => s.paths), "../Cargo.toml"])) collectFiles(p, files);
  const { buf } = packWorkspaceFiles(files);
  const members = liveMembers([...linuxMembers(), ...specs.flatMap((s) => s.members)]);
  const pkgs = buildSpecs.flatMap((s) => s.packages).map((p) => `-p ${shQuote(p)}`).join(" ");
  const [so0, so1] = SERVER_LIBS.map((n) => targetSpec(n).artifacts[0]!.file);
  const [ark, swarm] = GATE_TOOLS.map((n) => targetSpec(n).artifacts[0]!.file);
  const built = what === "all" ? [so0, so1, ark, swarm] : [ark, swarm];
  const zero = "0".repeat(64);
  const libDir = what === "gate" ? `d=-; h1=${zero}; h2=${zero}` : libs ? `d=${shQuote(libs.replace(/\/+$/, ""))}
[ -f "$d/${so0}" ] && [ -f "$d/${so1}" ] || { echo "no ${so0} + ${so1} in $d"; exit 1; }
h1=$(sha256sum "$d/${so0}" | cut -c1-64); h2=$(sha256sum "$d/${so1}" | cut -c1-64)` : `h1=$(sha256sum ${so0} | cut -c1-64); h2=$(sha256sum ${so1} | cut -c1-64)
d="$WS/live/\${h1:0:12}-\${h2:0:12}"; mkdir -p "$d"
cp ${so0} ${so1} "$d/"`;
  // The cargo env may start with `VAR=...;`, so the build runs in a subshell: its exit status is cargo's.
  // Old artifacts are removed first so a failed build can never hand back a stale binary.
  const script = `mkdir -p ${shQuote(top)} && touch ${shQuote(`${top}/.last-used`)}
${syncPrelude(ws, members, "live")}
rm -f ${built.map((f) => `target/release/${f}`).join(" ")}
if ! ( ${cargoEnv(specs[0]!, "release")} nice -n 5 cargo build --release ${pkgs} ) > "$WS/live-build.log" 2>&1; then tail -30 "$WS/live-build.log"; exit 1; fi
grep -oE 'Compiling (arkfix|livemods|arkswarm|ark-[a-z-]+|game-toolkit)' "$WS/live-build.log" | sed 's/Compiling /compiled /' | sort -u | tr '\\n' ' ' || true; echo
cd target/release
${libDir}
h3=$(cat ${ark} ${swarm} | sha256sum | cut -c1-64)
g="$WS/live/gate-\${h3:0:12}"
if [ ! -x "$g/${ark}" ]; then mkdir -p "$g.new" && cp ${ark} ${swarm} "$g.new/" && rm -rf "$g" && mv "$g.new" "$g"; fi
echo "LIVE_ARTIFACTS $d $h1 $h2 $g $h3"
`;
  const r = await sshRun(`bash -c ${shQuote(script)} 2>&1`, { input: buf, capture: true });
  const out = String(r.stdout);
  const m = out.match(/LIVE_ARTIFACTS (\S+) ([0-9a-f]{64}) ([0-9a-f]{64}) (\S+) ([0-9a-f]{64})/);
  if (r.status !== 0 || !m) throw new Error(`server build failed (exit ${r.status}):\n${tail(out, 25)}`);
  const list = out.match(/^compiled .*$/m)?.[0].replace(/compiled /g, "").trim();
  const compiled = list ? `compiled ${list.split(/\s+/).join(", ")}` : "nothing compiled (up to date)";
  return {
    arkfix: `${m[1]}/${so0}`,
    livemods: `${m[1]}/${so1}`,
    ark: `${m[4]}/${ark}`,
    hashes: { arkfix: m[2]!, livemods: m[3]!, gate: m[5]! },
    compiled,
  };
}

/** `ark promote --dry-run --json` with the given gate; refusals are in the result, not thrown. */
export async function promotePlan(ark: string, arkfix: string, livemods: string, maps: string): Promise<PromotePlanJson> {
  const r = await sshRun(`${[ark, "promote", "all", "--arkfix", arkfix, "--livemods", livemods, "--maps", maps, "--dry-run", "--json"].map(shQuote).join(" ")} 2>&1`, { capture: true });
  const p = parsePromotePlan(String(r.stdout));
  if (!p) throw new Error(`no rollout plan from 'ark promote --dry-run': ${tail(String(r.stdout), 5)}`);
  return p;
}

/**
 * Runs `vps.ts stage all` (the gate: staging copy + arkswarm bots held across the swaps) as a
 * child with this checkout's `ark`; output kept for failures. `--no-client`: for libraries the
 * gate's verdict is arkswarm's, and the Wine client's ~6 min map load only added load and
 * retries beside it.
 */
function stageGate(ark: string, stageMap: string, arkfix: string, livemods: string): Promise<{ code: number; out: string }> {
  return new Promise((done) => {
    const args = [join(REPO, "tools", "vps.ts"), "stage", "all", "--no-client", "--map", stageMap, "--arkfix", arkfix, "--livemods", livemods];
    const p = spawn(process.execPath, args, {
      cwd: REPO,
      env: { ...process.env, ARK_BIN: ark },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    p.stdout.on("data", (d) => (out += String(d)));
    p.stderr.on("data", (d) => (out += String(d)));
    p.on("exit", (c) => done({ code: c ?? 1, out }));
  });
}

/** The server leg of `openark dev`: one row per map. Throws only on a build or gate failure. */
export async function runServerLive(o: LiveOpts): Promise<LiveRow[]> {
  const probe = sshRun(`bun -e ${shQuote(PROBE)}`, { capture: true }).then((r) => parseMapFacts(String(r.stdout)));
  if (o.dryRun) {
    const facts = await o.step("probe", () => probe);
    const want = o.maps === "all" ? null : o.maps.split(",").map((s) => s.trim());
    return facts
      .filter((f) => f.pid && (!want || want.some((w) => f.map.toLowerCase().startsWith(w.toLowerCase()))))
      .map((f) => ({
        target: `server ${f.map}`,
        version: "(dry run)",
        state: f.hotSwap ? "planned" : "restart-needed",
        reason: f.hotSwap ? `would build, gate on ${o.stageMap}'s staging copy, hot-swap in place (skipped while players are on)` : `${f.why}; would not be promoted`,
      }));
  }
  const built = await o.step("build", () => buildServerLibs(o.libs));
  const version = `arkfix ${built.hashes.arkfix!.slice(0, 12)} + livemods ${built.hashes.livemods!.slice(0, 12)} (${o.note})`;
  o.say(`  ${built.compiled}; ${version}; gate ${built.ark}`);
  const facts = await o.step("probe", () => probe);
  const plan = await o.step("plan", () => promotePlan(built.ark, built.arkfix, built.livemods, o.maps));
  const { changing, current } = planMaps(plan);
  if (plan.proven_by) o.say(`  gate: canary ${plan.proven_by} (already runs these libraries empty, past its crash window)`);
  const rows: LiveRow[] = current.map((m) => ({ target: `server ${m}`, version, state: "live", reason: "already runs both libraries" }));
  const { swap, restart } = splitHotSwap(changing, facts);
  for (const r of restart) rows.push({ target: `server ${r.map}`, version, state: "restart-needed", reason: `${r.why}; not promoted (would restart the map)` });
  if (!swap.length) return rows;

  const needs = stagingNeeds(plan);
  if (needs.blocked.length) throw new Error(`gate: blocked build(s) ${needs.blocked.join(", ")} (a past rollout failed on them); nothing promoted`);
  if (needs.stage.length) {
    await o.step("stage", async () => {
      const r = await stageGate(built.ark, o.stageMap, built.arkfix, built.livemods);
      if (r.code !== 0) throw new Error(`gate: staging on ${o.stageMap}'s copy failed (exit ${r.code}); nothing promoted\n${tail(r.out)}`);
    });
  } else o.say(`  gate: ${changing.length ? "both libraries already passed staging" : "nothing to stage"}`);

  const result = await o.step("promote", async () => {
    const maps = swap.join(",");
    const recheck = await promotePlan(built.ark, built.arkfix, built.livemods, maps);
    if (recheck.refusals.length) throw new Error(`gate refused: ${recheck.refusals.join("; ")}; nothing promoted`);
    const cmd = [built.ark, "promote", "all", "--arkfix", built.arkfix, "--livemods", built.livemods, "--maps", maps, "--by", o.note.replace(/\s+/g, ":")];
    if (!o.withPlayers) cmd.push("--empty-only");
    const r = await sshRun(`${cmd.map(shQuote).join(" ")} 2>&1`, { capture: true });
    const out = String(r.stdout);
    const t = out.match(/\[promote\] timing: .*$/m)?.[0];
    if (t) o.say(`  ${t.replace("[promote] ", "")}`);
    if (r.status !== 0) o.say(`  promote exit ${r.status}:\n${tail(out).replace(/^/gm, "    ")}`);
    return parsePromoteOutput(out, swap);
  });
  for (const m of swap) {
    const r = result.get(m)!;
    rows.push({ target: `server ${m}`, version, state: r.state, reason: r.reason });
  }
  return rows;
}

/** The final table: target | version | state | at | reason. */
export function formatLiveTable(rows: LiveRow[]): string {
  const cells = [["target", "version", "state", "at", "reason"], ...rows.map((r) => [r.target, r.version, r.state, r.at === undefined ? "-" : `${r.at.toFixed(1)}s`, r.reason])];
  const w = [0, 1, 2, 3].map((i) => Math.max(...cells.map((c) => c[i]!.length)));
  return cells.map((c) => `  ${c.slice(0, 4).map((x, i) => x.padEnd(w[i]!)).join(" | ")} | ${c[4]}`).join("\n");
}

export async function cmdLive(args: string[]) {
  const opt = (n: string) => (args.indexOf(n) >= 0 ? args[args.indexOf(n) + 1] : undefined);
  if (args.includes("--help") || args.includes("-h")) {
    console.log("usage: bun tools/vps.ts live [--maps <m1,m2>|all] [--libs <host dir>] [--stage-map <Map>] [--with-players] [--dry-run]");
    return;
  }
  const t0 = performance.now();
  const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(5)}s] ${s}`);
  const step = async <T>(name: string, fn: () => Promise<T> | T): Promise<T> => {
    const s = performance.now();
    const r = await fn();
    say(`server ${name} ${((performance.now() - s) / 1000).toFixed(1)}s`);
    return r;
  };
  const head = await new Promise<string>((res) => {
    const p = spawn("git", ["rev-parse", "--short", "HEAD"], { cwd: REPO });
    let s = "";
    p.stdout.on("data", (d) => (s += String(d)));
    p.on("exit", () => res(s.trim()));
  });
  try {
    const rows = await runServerLive({
      maps: opt("--maps") ?? "all",
      libs: opt("--libs"),
      stageMap: opt("--stage-map") ?? "TheIsland",
      withPlayers: args.includes("--with-players"),
      dryRun: args.includes("--dry-run"),
      note: `dev ${head}`,
      step,
      say,
    });
    const at = (performance.now() - t0) / 1000;
    console.log(formatLiveTable(rows.map((r) => ({ ...r, at: r.at ?? at }))));
    process.exit(rows.some((r) => r.state === "failed") ? 1 : 0);
  } catch (e) {
    console.error((e as Error).message);
    process.exit(1);
  }
}

// `vps.ts live` (and `openark dev --server`): put the current server source live on running maps, players on.
//
//   bun tools/vps.ts live [--maps <m1,m2>|all] [--testmap <name>] [--libs <host dir>] [--stage-map <Map>] [--dry-run]
//   bun tools/vps.ts live handover <map|testmap> [--engine rust|cpp] [--rust-bin <host path>] [--allow-prod-rust] [--testmap <name>] [--wait-players <secs>] [--fast|--release] [--test] [--build-only] [--dry-run]
//
// `--libs <dir>` promotes libraries already built on the host (a `$WS/live/<arkfix12>-<livemods12>/` dir,
// e.g. what the other maps run) and builds only the gate tools from this checkout. Builds from another
// checkout differ by hash (the workspace path is in the binary), so this is how a gate fix reaches
// a map without a new build or a panel release.
//
// Steps, each one timed line:
//   build    one `cargo build --release -p arkfix -p livemods -p ark-panel -p arkswarm` on a compute machine
//            (offbox.ts, Boat first; the box gets only the four files), falling back to the box workspace
//            only when compute has no machine. Both .so go into an immutable `$WS/live/<arkfix12>-<livemods12>/`
//            and the gate tools into `$WS/live/gate-<hash12>/`; every `ark` below is that one (GATE_TOOLS).
//   probe    per map: running pid and whether its arkfix host can hot-swap (arkfix-loaded.json)
//   plan     `ark promote all --arkfix A --livemods L --maps <..> --dry-run --json` (the gate's own plan)
//   stage    only when a changing library has no staging pass: `vps.ts stage all --no-client --map <stage-map>`
//            on a held staging copy with arkswarm bots connected; a failure stops everything (nothing promoted)
//   promote  `ark promote all ... --maps <changing maps>`: canary first; a host that can hot-swap takes the
//            libraries in place (world saved first), any other goes through the seamless handover (new server
//            in the background, players moved over, nothing lost; `ark gate handover`); auto-rollback + block
// Players stay on throughout: no map is skipped or restarted, and /srv/ark/bin (the default for new maps)
// is never written.
import { spawn } from "node:child_process";
import { appendFileSync, mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { packDeltaFiles, REPO, shQuote, sshRun, TARGET_DIR } from "../lib/ssh.ts";
import { checkWithLiveGuard, parseRollbackFlags, recordWithLiveGuard } from "../lib/live-guard.ts";
import { computeCargoBuild, prebuiltOnBox, type OffBoxBuilder, type OffBoxRequest } from "./offbox.ts";
import {
  assertRustEngineAllowed,
  buildArkServerOffBox,
  handoverCommand,
  handoverDryRunLines,
  parseHandoverArgs,
  rustServerRemoteBin,
  uploadArkServer,
} from "./rust-engine.ts";
import { parsePromotePlan, stagingNeeds, type PromotePlanJson } from "./ship.ts";
import { cargoEnv, collectFiles, defaultWorkspace, linuxMembers, MAIN_WORKSPACE, packWorkspaceFiles, syncPrelude, targetSpec, workspaceRoots } from "./build.ts";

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

/** How each changing map takes the new libraries: in place when its host can hot-swap, else a seamless handover. */
export function applyHow(map: string, facts: MapFacts[]): string {
  const f = facts.find((x) => x.map === map);
  return f?.hotSwap ? "hot swap in place" : `seamless handover (${f?.why || "no hot-swap facts for this map"})`;
}

/** Per-map outcome from `ark promote` output (stdout + stderr merged). */
export function parsePromoteOutput(out: string, maps: string[]): Map<string, { state: LiveState; reason: string }> {
  const res = new Map<string, { state: LiveState; reason: string }>();
  const swaps = new Map<string, string[]>();
  for (const line of out.split(/\r?\n/)) {
    let m: RegExpMatchArray | null;
    if ((m = line.match(/\[promote\] (\S+): (arkfix|livemods) ([0-9a-f]+) live in gen (\d+) after (\d+) ms/))) {
      swaps.set(m[1]!, [...(swaps.get(m[1]!) ?? []), `${m[2]} gen ${m[4]} in ${m[5]} ms`]);
    } else if ((m = line.match(/\[promote\] (\S+): handover \S+ \(([^,]+), (\d+) player\(s\)\): .*\| out (\S+) ms \| back (\S+) in (\S+) ms \| (.*)$/))) {
      const out = m[4] === "-" ? "" : `, players out ${m[4]} ms, back ${m[5]} in ${m[6]} ms`;
      swaps.set(m[1]!, [`handover (${m[2]}, ${m[3]} player(s)${out}; ${m[7]})`]);
    } else if ((m = line.match(/\[promote\] (\S+): (canary_ok|applied|saved_and_applied) \((.*)\)$/))) {
      const how = swaps.get(m[1]!)?.join(", ") ?? "hot-swapped";
      res.set(m[1]!, { state: "live", reason: `${how}; ${m[2] === "canary_ok" ? "canary check passed" : m[3]}` });
    } else if ((m = line.match(/PROMOTE HALTED on (\S+) \([^)]*\): (.*)$/))) {
      res.set(m[1]!, { state: "failed", reason: m[2]! });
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
  /** Rehearse against a prod-gate supervised testmap instead of live cluster maps. */
  testmap?: string;
  stageMap: string;
  dryRun: boolean;
  note: string;
  rollback?: boolean;
  reason?: string;
  noFetch?: boolean;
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
  const base = process.env.ARK_LIVE_MAIN_WS === "1" ? MAIN_WORKSPACE : defaultWorkspace("");
  const top = `${base}-live`;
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
 * Builds both server libraries and the gate tools (release, like `ark release`) off-box on compute
 * (Boat first; box fallback only if compute has no machine). With `libs` (a host dir holding both .so)
 * it builds only the gate tools and hands back those libraries.
 */
export function buildServerLibs(libs?: string, offbox: OffBoxBuilder = computeCargoBuild, say?: (s: string) => void): Promise<ServerBuild> {
  return buildLive(libs ? { libs } : "all", offbox, say);
}

/** Only `ark` + `arkswarm` from this checkout (for `vps.ts panel`); `gate` is their immutable dir. */
export async function buildGateTools(offbox: OffBoxBuilder = computeCargoBuild, say?: (s: string) => void): Promise<{ gate: string; ark: string; swarm: string; hash: string; compiled: string }> {
  const b = await buildLive("gate", offbox, say);
  const gate = b.ark.replace(/\/[^/]+$/, "");
  return { gate, ark: b.ark, swarm: `${gate}/${targetSpec(GATE_TOOLS[1]).artifacts[0]!.file}`, hash: b.hashes.gate!, compiled: b.compiled };
}

/** Formats a failed remote `buildLive` run naming its failing step and ssh stderr. */
export function describeLiveBuildFailure(status: number | null, out: string, stderr: string): string {
  const step = out.match(/^LIVE_STEP_FAILED (.*)$/m)?.[1];
  const head = step ? `server build failed at ${step}` : `server build failed (exit ${status})${out.trim() ? "" : " with no output from the host"}`;
  const body = out.trim() ? tail(out, 25) : "";
  return [head, body, stderr.trim() ? `ssh stderr: ${tail(stderr.trim(), 5)}` : ""].filter(Boolean).join("\n");
}

/**
 * The bash script `buildLive` runs on the host, plus the files it packs and the build it asks for.
 * stdin is the packed workspace, or with `prebuilt` only the artifacts compute built
 * (`target/release/<file>`): then the host runs no cargo and goes straight to hashing.
 */
export function liveBuildScript(
  what: "all" | "gate" | { libs: string },
  prebuilt = false,
): { script: string; files: string[]; built: string[]; request: OffBoxRequest } {
  const libs = typeof what === "object" ? what.libs : undefined;
  // The synced workspace is the same either way (a partial member list breaks Cargo); `libs` only narrows what builds.
  const specs = [...SERVER_LIBS, ...GATE_TOOLS].map((n) => targetSpec(n));
  const buildSpecs = what === "all" ? specs : specs.slice(SERVER_LIBS.length);
  const { top, ws } = liveWorkspace();
  const files: string[] = [];
  const roots = [...new Set([...specs.flatMap((s) => s.paths), "../Cargo.toml"])];
  for (const p of roots) collectFiles(p, files);
  const members = liveMembers([...linuxMembers(), ...specs.flatMap((s) => s.members)]);
  const packages = buildSpecs.flatMap((s) => s.packages);
  const pkgs = packages.map((p) => `-p ${shQuote(p)}`).join(" ");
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
  const script = `STEP=init
trap 'rc=$?; echo "LIVE_STEP_FAILED $STEP exit $rc: $BASH_COMMAND"' ERR
mkdir -p ${shQuote(top)} && touch ${shQuote(`${top}/.last-used`)}
STEP=sync
${syncPrelude(ws, members, "live")}
${
    prebuilt
      ? `STEP=prebuilt
${prebuiltOnBox(packages, built, "release")}`
      : `STEP=cargo
rm -f ${built.map((f) => `target/release/${f}`).join(" ")}
if ! ( ${cargoEnv(specs[0]!, "release")} nice -n 5 cargo build --release ${pkgs} ) > "$WS/live-build.log" 2>&1; then tail -30 "$WS/live-build.log"; echo "LIVE_STEP_FAILED cargo exit 1: cargo build --release ${pkgs.replace(/'/g, "")}"; exit 1; fi
grep -oE 'Compiling (arkfix|livemods|arkswarm|ark-[a-z-]+|game-toolkit)' "$WS/live-build.log" | sed 's/Compiling /compiled /' | sort -u | tr '\\n' ' ' || true; echo`
  }
STEP=hash-libraries
cd target/release
${libDir}
h3=$(cat ${ark} ${swarm} | sha256sum | cut -c1-64)
g="$WS/live/gate-\${h3:0:12}"
if [ ! -x "$g/${ark}" ]; then mkdir -p "$g.new" && cp ${ark} ${swarm} "$g.new/" && rm -rf "$g" && mv "$g.new" "$g"; fi
echo "LIVE_ARTIFACTS $d $h1 $h2 $g $h3"
`;
  const request: OffBoxRequest = {
    packages,
    profile: "release",
    artifacts: built,
    env: cargoEnv(specs[0]!, "release"),
    roots: [...new Set([...roots, ...workspaceRoots([], members, REPO, true)])],
    members,
  };
  return { script, files, built, request };
}

/** The crates a build list names, as `compiled a, b` (only this repo's crates: registry crates are noise here). */
function compiledLine(crates: string[]): string {
  const ours = [...new Set(crates.filter((c) => /^(arkfix|livemods|arkswarm|ark-[a-z-]+|game-toolkit)$/.test(c)))].sort();
  return ours.length ? `compiled ${ours.join(", ")}` : "nothing compiled (up to date)";
}

async function buildLive(what: "all" | "gate" | { libs: string }, offbox: OffBoxBuilder, say?: (s: string) => void): Promise<ServerBuild> {
  const base = liveBuildScript(what, false);
  const off = await offbox(base.request);
  const { script, files } = off ? liveBuildScript(what, true) : base;
  const [so0, so1] = SERVER_LIBS.map((n) => targetSpec(n).artifacts[0]!.file);
  const [ark] = GATE_TOOLS.map((n) => targetSpec(n).artifacts[0]!.file);
  let buf: Buffer;
  try {
    ({ buf } = off ? packDeltaFiles(off.root, off.files) : packWorkspaceFiles(files));
  } finally {
    if (off) rmSync(off.root, { recursive: true, force: true });
  }
  let pending = "";
  const r = await sshRun(`bash -c ${shQuote(script)} 2>&1`, {
    input: buf,
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split(/\r?\n/);
      pending = lines.pop() ?? "";
      for (const l of lines) {
        if (/^\[live\]|^\s*(Compiling (arkfix|livemods|arkswarm|ark-|game-toolkit)|Finished )|error(\[|:)/.test(l)) {
          (say ?? console.log)(`  ${l.trim()}`);
        }
      }
    },
  });
  const out = String(r.stdout);
  const m = out.match(/LIVE_ARTIFACTS (\S+) ([0-9a-f]{64}) ([0-9a-f]{64}) (\S+) ([0-9a-f]{64})/);
  if (r.status !== 0 || !m) throw new Error(describeLiveBuildFailure(r.status, out, String(r.stderr)));
  const compiled = off ? compiledLine(off.compiled) : compiledLine((out.match(/^compiled .*$/m)?.[0] ?? "").replace(/compiled /g, "").trim().split(/\s+/));
  return {
    arkfix: `${m[1]}/${so0}`,
    livemods: `${m[1]}/${so1}`,
    ark: `${m[4]}/${ark}`,
    hashes: { arkfix: m[2]!, livemods: m[3]!, gate: m[5]! },
    compiled,
  };
}

/** `ark promote --dry-run --json` with the given gate; refusals are in the result, not thrown. */
export async function promotePlan(ark: string, arkfix: string, livemods: string, maps: string, testmap?: string): Promise<PromotePlanJson> {
  const target = testmap ? ["--testmap", testmap] : ["--maps", maps];
  const r = await sshRun(`${[ark, "promote", "all", "--arkfix", arkfix, "--livemods", livemods, ...target, "--dry-run", "--json"].map(shQuote).join(" ")} 2>&1`, { capture: true });
  const p = parsePromotePlan(String(r.stdout));
  if (!p) throw new Error(`no rollout plan from 'ark promote --dry-run': ${tail(String(r.stdout), 5)}`);
  return p;
}

/**
 * Runs `vps.ts stage all` (the gate: staging copy + arkswarm bots held across the swaps) as a
 * child with this checkout's `ark`; streams output live and keeps it for failures. `--no-client`:
 * for libraries the gate's verdict is arkswarm's, and the Wine client's ~6 min map load only added
 * load and retries beside it.
 */
function stageGate(ark: string, stageMap: string, arkfix: string, livemods: string, say?: (s: string) => void): Promise<{ code: number; out: string }> {
  return new Promise((done) => {
    const args = [join(REPO, "tools", "vps.ts"), "stage", "all", "--no-client", "--map", stageMap, "--arkfix", arkfix, "--livemods", livemods];
    const p = spawn(process.execPath, args, {
      cwd: REPO,
      env: { ...process.env, ARK_BIN: ark },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    const pump = (src: NodeJS.ReadableStream) => {
      let buf = "";
      src.on("data", (d) => {
        const text = String(d);
        out += text;
        buf += text;
        const lines = buf.split(/\r?\n/);
        buf = lines.pop() ?? "";
        for (const l of lines) if (l.trim()) (say ?? console.log)(`  ${l.trimEnd()}`);
      });
      src.on("end", () => {
        if (buf.trim()) (say ?? console.log)(`  ${buf.trimEnd()}`);
      });
    };
    pump(p.stdout);
    pump(p.stderr);
    p.on("exit", (c) => done({ code: c ?? 1, out }));
  });
}

/** Copies real staging passes for exact library hashes from /srv/ark/gate/passes into a prod-gate testmap's gate dir. */
async function syncTestmapPasses(testmap: string, arkfixHash: string, livemodsHash: string): Promise<void> {
  const script = `set -euo pipefail
dst="/srv/ark/testmaps/${testmap}/gate/passes"
mkdir -p "$dst"
for h in ${shQuote(arkfixHash)} ${shQuote(livemodsHash)}; do
  for f in /srv/ark/gate/passes/*-"$h".pass; do
    [ -f "$f" ] && cp -f "$f" "$dst/"
  done
done`;
  await sshRun(`bash -c ${shQuote(script)}`, { capture: true });
}

/** Probes one prod-gate testmap's pid and arkfix hot-swap receipt. */
function testmapProbeScript(testmap: string): string {
  return `const fs = require("node:fs");
const dir = "/srv/ark/testmaps/" + ${JSON.stringify(testmap)} + "/state";
let pid = null; try { pid = Number(fs.readFileSync(dir + "/child.pid", "utf8").trim()) || null; } catch {}
let receipt = null; try { receipt = JSON.parse(fs.readFileSync(dir + "/arkfix-loaded.json", "utf8")); } catch {}
console.log(JSON.stringify({ map: "testmap:" + ${JSON.stringify(testmap)}, pid, alive: pid ? fs.existsSync("/proc/" + pid) : false, receipt }));`;
}

/** The server leg of `openark dev` and `openark train`: one row per map. Throws only on a build or gate failure. */
export async function runServerLive(o: LiveOpts): Promise<LiveRow[]> {
  let guardChecked: ReturnType<typeof checkWithLiveGuard> | null = null;
  if (!o.dryRun && !o.testmap) {
    const liveProbe = await sshRun("cat /srv/ark/releases/live.json 2>/dev/null || true", { capture: true });
    let liveSha: string | null = null;
    try {
      const parsed = JSON.parse(String(liveProbe.stdout).trim()) as { full_sha?: string; sha?: string; release_sha?: string };
      liveSha = parsed.full_sha || parsed.sha || parsed.release_sha || null;
    } catch {}
    guardChecked = checkWithLiveGuard({
      repo: REPO,
      target: "openark/server-libs",
      liveSha,
      requireClean: true,
      rollback: o.rollback,
      reason: o.reason,
      noFetch: o.noFetch,
    });
    o.say(`  live-guard ok: ${guardChecked.action} ${guardChecked.candidate?.slice(0, 9)} (live ${guardChecked.live?.slice(0, 9) ?? "none"})`);
  }
  const probeScript = o.testmap ? testmapProbeScript(o.testmap) : PROBE;
  const probe = sshRun(`bun -e ${shQuote(probeScript)}`, { capture: true }).then((r) => parseMapFacts(String(r.stdout)));
  if (o.dryRun) {
    const facts = await o.step("probe", () => probe);
    const want = o.testmap ? null : o.maps === "all" ? null : o.maps.split(",").map((s) => s.trim());
    return facts
      .filter((f) => f.pid && (!want || want.some((w) => f.map.toLowerCase().startsWith(w.toLowerCase()))))
      .map((f) => ({
        target: `server ${f.map}`,
        version: "(dry run)",
        state: "planned" as const,
        reason: `would build on Boat, gate on ${o.stageMap}'s staging copy, then ${applyHow(f.map, facts)}; players stay on`,
      }));
  }
  const built = await o.step("build", () => buildServerLibs(o.libs, computeCargoBuild, o.say));
  const version = `arkfix ${built.hashes.arkfix!.slice(0, 12)} + livemods ${built.hashes.livemods!.slice(0, 12)} (${o.note})`;
  o.say(`  ${built.compiled}; ${version}; gate ${built.ark}`);
  // Machine-readable same-run handoff: `train` passes this exact host path to `vps panel --bin`
  // so the panel step reuses this build instead of running a second Boat cargo build.
  o.say(`panel_bin: ${built.ark}`);

  if (o.testmap) await syncTestmapPasses(o.testmap, built.hashes.arkfix!, built.hashes.livemods!);
  const facts = await o.step("probe", () => probe);
  const plan = await o.step("plan", () => promotePlan(built.ark, built.arkfix, built.livemods, o.maps, o.testmap));
  const { changing, current } = planMaps(plan);
  if (plan.proven_by) o.say(`  gate: canary ${plan.proven_by} (already runs these libraries empty, past its crash window)`);
  const rows: LiveRow[] = current.map((m) => ({ target: `server ${m}`, version, state: "live", reason: "already runs both libraries" }));
  if (!changing.length) return rows;
  for (const m of changing) o.say(`  ${m}: ${applyHow(m, facts)}`);

  const needs = stagingNeeds(plan);
  if (needs.blocked.length) throw new Error(`gate: blocked build(s) ${needs.blocked.join(", ")} (a past rollout failed on them); nothing promoted`);
  if (needs.stage.length) {
    await o.step("stage", async () => {
      const r = await stageGate(built.ark, o.stageMap, built.arkfix, built.livemods, o.say);
      if (r.code !== 0) throw new Error(`gate: staging on ${o.stageMap}'s copy failed (exit ${r.code}); nothing promoted\n${tail(r.out)}`);
    });
    if (o.testmap) await syncTestmapPasses(o.testmap, built.hashes.arkfix!, built.hashes.livemods!);
  } else o.say(`  gate: ${changing.length ? "both libraries already passed staging" : "nothing to stage"}`);

  const result = await o.step("promote", async () => {
    const maps = changing.join(",");
    const recheck = await promotePlan(built.ark, built.arkfix, built.livemods, maps, o.testmap);
    if (recheck.refusals.length) throw new Error(`gate refused: ${recheck.refusals.join("; ")}; nothing promoted`);
    const targetArgs = o.testmap ? ["--testmap", o.testmap] : ["--maps", maps];
    const cmd = [built.ark, "promote", "all", "--arkfix", built.arkfix, "--livemods", built.livemods, ...targetArgs, "--by", o.note.replace(/\s+/g, ":")];
    let pending = "";
    const r = await sshRun(`${cmd.map(shQuote).join(" ")} 2>&1`, {
      capture: true,
      onOutput: (chunk) => {
        pending += chunk.toString("utf8");
        const lines = pending.split(/\r?\n/);
        pending = lines.pop() ?? "";
        for (const l of lines) if (l.trim()) o.say(`  ${l.trimEnd()}`);
      },
    });
    const out = String(r.stdout);
    if (pending.trim()) o.say(`  ${pending.trimEnd()}`);
    if (r.status !== 0) o.say(`  promote exit ${r.status}:\n${tail(out).replace(/^/gm, "    ")}`);
    return parsePromoteOutput(out, changing);
  });
  for (const m of changing) {
    const r = result.get(m)!;
    rows.push({ target: `server ${m}`, version, state: r.state, reason: r.reason });
  }
  if (guardChecked?.candidate && !rows.some((r) => r.state === "failed")) {
    recordWithLiveGuard({
      repo: REPO,
      target: "openark/server-libs",
      commit: guardChecked.candidate,
      prevCommit: guardChecked.live,
      action: o.rollback ? "rollback" : "deploy",
      reason: o.reason,
      artifactSha256: built.hashes.livemods,
    });
    if (o.maps === "all") {
      const payload = JSON.stringify({
        sha: guardChecked.candidate.slice(0, 12),
        full_sha: guardChecked.candidate,
        arkfix_sha256: built.hashes.arkfix,
        livemods_sha256: built.hashes.livemods,
        updated_at: new Date().toISOString(),
        source: "vps-live",
      });
      await sshRun(`printf '%s\\n' ${shQuote(payload)} > /srv/ark/releases/live.json.tmp && mv /srv/ark/releases/live.json.tmp /srv/ark/releases/live.json`, { capture: true });
    }
  }
  return rows;
}

/** The final table: target | version | state | at | reason. */
export function formatLiveTable(rows: LiveRow[]): string {
  const cells = [["target", "version", "state", "at", "reason"], ...rows.map((r) => [r.target, r.version, r.state, r.at === undefined ? "-" : `${r.at.toFixed(1)}s`, r.reason])];
  const w = [0, 1, 2, 3].map((i) => Math.max(...cells.map((c) => c[i]!.length)));
  return cells.map((c) => `  ${c.slice(0, 4).map((x, i) => x.padEnd(widthsAt(w, i))).join(" | ")} | ${c[4]}`).join("\n");
}

function widthsAt(w: number[], i: number): number {
  return w[i]!;
}

/** `ark gate handover --json` result (panel `handover::switch::Timings`). */
export interface HandoverTimings {
  site: string;
  mode: string;
  players: number;
  warm_ms: number;
  pause_ms: number | null;
  save_ms: number;
  delta_ms: number;
  swap_ms: number;
  resume_ms: number | null;
  rcon_ms: number;
  out_ms: number | null;
  last_player_ms: number | null;
  players_back: number;
  lost: string[];
  checked: boolean;
}

/** The last JSON object line of `ark gate handover --json` output. */
export function parseHandoverJson(out: string): HandoverTimings | null {
  const line = out.split(/\r?\n/).reverse().find((l) => l.trim().startsWith("{") && l.includes('"swap_ms"'));
  if (!line) return null;
  try {
    return JSON.parse(line) as HandoverTimings;
  } catch {
    return null;
  }
}

/**
 * `vps.ts live handover <map|testmap>`: builds this checkout's server side (arkfix, livemods, `ark`) in the
 * live workspace and runs the handover with it; each stage's time goes to target/handover-runs.jsonl.
 * Flags are parsed and validated first (usage/guard errors and `--dry-run` never build or touch the host).
 * `--engine rust` additionally builds `games/evolved/ark-server` off-box on cloud compute, uploads it to
 * the live workspace `bin/`, and passes `--engine rust` + `ARK_RUST_SERVER_BIN` to `ark handover`;
 * `--engine cpp` rolls a Rust map back the same way. Omitting `--engine` keeps `ark gate handover`.
 * `--build-only` prints the artifacts (for `ark testmap up --supervised --arkfix .. --livemods ..`);
 * `--test` runs the Linux unit tests of the handover crates in the same workspace first.
 */
export async function cmdLiveHandover(args: string[], say: (s: string) => void): Promise<number> {
  let plan: ReturnType<typeof parseHandoverArgs>;
  try {
    plan = parseHandoverArgs(args);
    assertRustEngineAllowed(plan);
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    return 2;
  }
  if (plan.dryRun) {
    const rustRemote = plan.engine === "rust" && plan.engineExplicit && !plan.rustBin ? rustServerRemoteBin(liveWorkspace().top) : undefined;
    for (const l of handoverDryRunLines(plan, "<ark>", rustRemote)) say(l);
    return 0;
  }
  const built = await buildServerLibs();
  say(`built: ${built.compiled}\n  arkfix   ${built.arkfix}\n  livemods ${built.livemods}\n  ark      ${built.ark}`);
  let rustRemoteBin: string | undefined;
  if (plan.engine === "rust" && plan.engineExplicit) {
    if (plan.rustBin) {
      const r = await sshRun(`test -x ${shQuote(plan.rustBin)}`, { capture: true });
      if (r.status !== 0) {
        console.error(`REFUSED: --rust-bin ${plan.rustBin} is not an executable file on the host`);
        return 1;
      }
      rustRemoteBin = plan.rustBin;
      say(`ark-server: using host binary ${rustRemoteBin} (--rust-bin)`);
    } else {
      const rust = await buildArkServerOffBox(plan.profile, { say });
      rustRemoteBin = rustServerRemoteBin(liveWorkspace().top);
      await uploadArkServer(rust.localPath, rustRemoteBin, sshRun, say);
      say(`ark-server: ${rustRemoteBin} (sha256 ${rust.sha256.slice(0, 12)})`);
    }
  }
  if (plan.test) {
    const { ws } = liveWorkspace();
    const r = await sshRun(`cd ${shQuote(ws)} && nice -n 5 cargo test --release -p ark-panel -p ark-server-abi -p livemods 2>&1 | grep -E "^test result|FAILED|panicked|^error" `, { capture: true });
    const out = String(r.stdout).trim();
    say(`linux tests:\n${out.replace(/^/gm, "  ")}`);
    if (/FAILED|panicked|^error/m.test(out) || !/test result/.test(out)) return 1;
  }
  if (plan.buildOnly) return 0;
  if (!plan.name) {
    console.error("usage: bun tools/vps.ts live handover <map|testmap> [--engine rust|cpp] [--wait-players <secs>] [--test] [--build-only]");
    return 2;
  }
  const r = await sshRun(`${handoverCommand(built.ark, plan, rustRemoteBin)} 2>&1`, { capture: true });
  const out = String(r.stdout);
  console.log(tail(out, 40));
  const t = parseHandoverJson(out);
  if (t) {
    mkdirSync(join(TARGET_DIR), { recursive: true });
    appendFileSync(join(TARGET_DIR, "handover-runs.jsonl"), `${JSON.stringify({ at: new Date().toISOString(), engine: plan.engine, ...t })}\n`);
  }
  return r.status ?? 1;
}

export async function cmdLive(args: string[]) {
  const opt = (n: string) => (args.indexOf(n) >= 0 ? args[args.indexOf(n) + 1] : undefined);
  if (args.includes("--help") || args.includes("-h")) {
    console.log("usage: bun tools/vps.ts live [--maps <m1,m2>|all] [--testmap <name>] [--libs <host dir>] [--stage-map <Map>] [--dry-run]\n" +
      "       bun tools/vps.ts live handover <map|testmap> [--engine rust|cpp] [--rust-bin <host path>] [--allow-prod-rust] [--testmap <name>] [--wait-players <secs>] [--fast|--release] [--test] [--build-only] [--dry-run]");
    return;
  }
  if (args[0] === "handover") {
    const t0h = performance.now();
    process.exit(await cmdLiveHandover(args.slice(1), (s) => console.log(`[${((performance.now() - t0h) / 1000).toFixed(1).padStart(5)}s] ${s}`)));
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
    const rb = parseRollbackFlags(args);
    const rows = await runServerLive({
      maps: opt("--maps") ?? "all",
      libs: opt("--libs"),
      testmap: opt("--testmap"),
      stageMap: opt("--stage-map") ?? "TheIsland",
      dryRun: args.includes("--dry-run"),
      note: `dev ${head}`,
      rollback: rb.rollback,
      reason: rb.reason,
      noFetch: rb.noFetch,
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

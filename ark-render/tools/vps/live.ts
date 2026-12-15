// `vps.ts live` (and `openark dev --server`): put the current server source live on running maps, players on.
//
//   bun tools/vps.ts live [--maps <m1,m2>|all] [--testmap <name>] [--prebuild [--stage]] [--libs <host dir>] [--stage-map <Map>] [--dry-run]
//   bun tools/vps.ts live handover <map|testmap> [--wait-players <secs>] [--test] [--build-only]
//
// `--libs <dir>` promotes libraries already built on the host (a `$WS/live/<arkfix12>-<livemods12>/` dir,
// e.g. what the other maps run) and builds only the gate tools from this checkout. Builds from another
// checkout differ by hash (the workspace path is in the binary), so this is how a gate fix reaches
// a map without a new build or a panel release.
//
// Steps, each one timed line:
//   build    3-tier content-hash lookup (zero cargo on the game box when Boat or a prebuild hit serves it):
//            1) VPS prebuild receipt (`$LIVE_PREBUILD_DIR/<sourceHash>.json`, verified by SHA-256 on disk)
//            2) Local Boat off-box prebuild cache (`<git-common-dir>/openark-prebuild/server/<sourceHash>/`,
//               populated by `vps live --prebuild` / `train prepare` on Boat with 0% game-box load)
//            3) Cold miss: one `cargo build --release -p arkfix -p livemods -p ark-panel -p arkswarm` on a
//               compute machine (offbox.ts, Boat first; the box gets only the four files), falling back to
//               the box workspace only when compute has no machine during a live ship (never during `--prebuild`).
//            Both .so go into an immutable `$WS/live/<arkfix12>-<livemods12>/` and the gate tools into
//            `$WS/live/gate-<hash12>/`; every `ark` below is that one (GATE_TOOLS).
//   probe    per map: running pid and whether its arkfix host can hot-swap (arkfix-loaded.json)
//   plan     `ark promote all --arkfix A --livemods L --maps <..> --dry-run --json` (the gate's own plan)
//   stage    only when a changing library has no staging pass: `vps.ts stage all --no-client --map <stage-map>`
//            on a held staging copy with arkswarm bots connected; a failure stops everything (nothing promoted)
//   promote  `ark promote all ... --maps <changing maps>`: canary first; a host that can hot-swap takes the
//            libraries in place (world saved first), any other goes through the seamless handover (new server
//            in the background, players moved over, nothing lost; `ark gate handover`); auto-rollback + block
// Players stay on throughout: no map is skipped or restarted, and /srv/ark/bin (the default for new maps)
// is never written.
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { packDeltaFiles, REPO, shQuote, sshRun, TARGET_DIR } from "../lib/ssh.ts";
import { computeCargoBuild, prebuiltOnBox, type OffBoxBuilder, type OffBoxRequest } from "./offbox.ts";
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

/** Local cache receipt for Boat-built release server binaries (zero game-box load at prebuild time). */
export interface ServerPrebuildReceipt {
  sourceHash: string;
  place: string;
  builtAt: string;
  compiled: string[];
  files: Record<string, string>;
}

const KEEP_LOCAL_SERVER_PREBUILDS = 6;

// ---------- pure helpers (tested in tools/openark.test.ts and tools/train.test.ts) ----------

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

/** Verifies a local Boat off-box server prebuild receipt against `sourceHash` and hashes every binary on disk. */
export function verifyLocalServerPrebuild(
  dir: string,
  receipt: ServerPrebuildReceipt | null,
  sourceHash: string,
  wantArtifacts: string[],
): { ok: true; receipt: ServerPrebuildReceipt } | { ok: false; why: string } {
  if (!receipt) return { ok: false, why: "no local off-box prebuild receipt" };
  if (receipt.sourceHash !== sourceHash) return { ok: false, why: `sourceHash ${receipt.sourceHash.slice(0, 12)} != ${sourceHash.slice(0, 12)}` };
  for (const file of wantArtifacts) {
    const expected = receipt.files[file];
    const fp = join(dir, "target", "release", file);
    if (!expected || !existsSync(fp)) return { ok: false, why: `missing prebuilt target/release/${file}` };
    const actual = createHash("sha256").update(readFileSync(fp)).digest("hex");
    if (actual !== expected) return { ok: false, why: `sha256 mismatch on target/release/${file}` };
  }
  return { ok: true, receipt };
}

// ---------- side effects ----------

export interface LiveOpts {
  maps: string;
  /** Host dir with libarkfix.so + liblivemods.so to promote instead of building them. */
  libs?: string;
  /** Rehearse against a prod-gate supervised testmap instead of live cluster maps. */
  testmap?: string;
  /** Prebuild server release binaries off-box on Boat only (0% game-box load; pass `stage: true` to also run the staging gate). */
  prebuild?: boolean;
  /** With `prebuild`, also upload Boat-built binaries to the VPS and run the staging gate (never used by `openark land`). */
  stage?: boolean;
  stageMap: string;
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
  const base = process.env.ARK_LIVE_MAIN_WS === "1" ? MAIN_WORKSPACE : defaultWorkspace("");
  const top = `${base}-live`;
  return { top, ws: `${top}/ark-render` };
}

/** Shared VPS directory holding per-source-hash prebuild receipts verified by binary SHA-256. */
export const LIVE_PREBUILD_DIR = `${MAIN_WORKSPACE}-live/prebuild`;

/** Content hash of every source file synced for the VPS live build (sorted, byte-exact). */
export function liveSourceHash(files: string[], repoDir = REPO): string {
  const h = createHash("sha256");
  for (const rel of [...new Set(files)].sort()) {
    const fileHash = createHash("sha256").update(readFileSync(join(repoDir, rel))).digest("hex");
    h.update(`${rel}\0${fileHash}\n`);
  }
  return h.digest("hex");
}

/** All repo-relative files under `ark-render/` that feed the server + gate live build. */
export function liveBuildFiles(repoDir = REPO): string[] {
  const specs = [...SERVER_LIBS, ...GATE_TOOLS].map((n) => targetSpec(n, repoDir));
  const files: string[] = [];
  for (const p of new Set([...specs.flatMap((s) => s.paths), "../Cargo.toml"])) collectFiles(p, files, repoDir);
  return [...new Set(files)].sort();
}

/** Shared local Boat off-box prebuild cache across main and every linked worktree. */
export function serverPrebuildRoot(repoDir = REPO): string {
  const r = spawnSync("git", ["rev-parse", "--path-format=absolute", "--git-common-dir"], { cwd: repoDir, encoding: "utf8" });
  const common = r.status === 0 && r.stdout.trim() ? resolve(repoDir, r.stdout.trim()) : join(resolve(repoDir, ".."), ".git");
  return join(common, "openark-prebuild", "server");
}

export function serverPrebuildDir(sourceHash: string, repoDir = REPO): string {
  return join(serverPrebuildRoot(repoDir), sourceHash);
}

function readLocalServerReceipt(dir: string): ServerPrebuildReceipt | null {
  const f = join(dir, "receipt.json");
  if (!existsSync(f)) return null;
  try {
    return JSON.parse(readFileSync(f, "utf8")) as ServerPrebuildReceipt;
  } catch {
    return null;
  }
}

function saveLocalServerPrebuild(
  sourceHash: string,
  offRoot: string,
  artifacts: string[],
  place: string,
  compiled: string[],
  repoDir = REPO,
): { dir: string; receipt: ServerPrebuildReceipt } {
  const dir = serverPrebuildDir(sourceHash, repoDir);
  const relDir = join(dir, "target", "release");
  mkdirSync(relDir, { recursive: true });
  const files: Record<string, string> = {};
  for (const file of artifacts) {
    const src = join(offRoot, "target", "release", file);
    const dst = join(relDir, file);
    copyFileSync(src, dst);
    files[file] = createHash("sha256").update(readFileSync(dst)).digest("hex");
  }
  const receipt: ServerPrebuildReceipt = {
    sourceHash,
    place,
    builtAt: new Date().toISOString(),
    compiled,
    files,
  };
  const f = join(dir, "receipt.json");
  const tmp = `${f}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(receipt, null, 2) + "\n");
  renameSync(tmp, f);

  // Prune older cached source hashes.
  const base = serverPrebuildRoot(repoDir);
  if (existsSync(base)) {
    const dirs = readdirSync(base, { withFileTypes: true })
      .filter((e) => e.isDirectory())
      .map((e) => {
        const full = join(base, e.name);
        return { full, mtime: statSync(full).mtimeMs };
      })
      .sort((a, b) => b.mtime - a.mtime);
    for (const d of dirs.slice(KEEP_LOCAL_SERVER_PREBUILDS)) {
      if (resolve(d.full) !== resolve(dir)) {
        try {
          rmSync(d.full, { recursive: true, force: true });
        } catch {}
      }
    }
  }
  return { dir, receipt };
}

/** Pure local probe (zero SSH): checks whether Boat already prebuilt this checkout's server binaries. */
export function probeLocalServerPrebuild(repoDir = REPO): { sourceHash: string; built: boolean; place?: string; why?: string } {
  const files = liveBuildFiles(repoDir);
  const sourceHash = liveSourceHash(files, repoDir);
  const want = [...SERVER_LIBS, ...GATE_TOOLS].map((n) => targetSpec(n, repoDir).artifacts[0]!.file);
  const dir = serverPrebuildDir(sourceHash, repoDir);
  const v = verifyLocalServerPrebuild(dir, readLocalServerReceipt(dir), sourceHash, want);
  return v.ok ? { sourceHash, built: true, place: v.receipt.place } : { sourceHash, built: false, why: v.why };
}

/**
 * Prebuilds release server + panel binaries strictly off-box on Boat (`computeCargoBuild`), caching
 * them locally with a SHA-256 receipt. Never runs cargo, sync, or staging on `147.135.6.166`; if no
 * compute machine is available, skips cleanly instead of touching the live game host.
 */
export async function prebuildServerOffBox(
  opts: { repoDir?: string; offbox?: OffBoxBuilder; say?: (s: string) => void } = {},
): Promise<{ sourceHash: string; status: "hit" | "built" | "skipped"; place?: string; compiled?: string[]; dir?: string }> {
  const repoDir = opts.repoDir ?? REPO;
  const offbox = opts.offbox ?? computeCargoBuild;
  const files = liveBuildFiles(repoDir);
  const sourceHash = liveSourceHash(files, repoDir);
  const want = [...SERVER_LIBS, ...GATE_TOOLS].map((n) => targetSpec(n, repoDir).artifacts[0]!.file);
  const dir = serverPrebuildDir(sourceHash, repoDir);
  const hit = verifyLocalServerPrebuild(dir, readLocalServerReceipt(dir), sourceHash, want);
  if (hit.ok) {
    opts.say?.(`  offbox prebuild hit (${sourceHash.slice(0, 12)}, built on ${hit.receipt.place}, verified sha256; 0% game-box load)`);
    return { sourceHash, status: "hit", place: hit.receipt.place, compiled: hit.receipt.compiled, dir };
  }
  opts.say?.(`  offbox prebuild miss (${sourceHash.slice(0, 12)}): building release server+panel on Boat (0% game-box load)`);
  const req = liveBuildScript("all").request;
  const off = await offbox(req);
  if (!off) {
    opts.say?.("  offbox prebuild skipped: no compute machine available (never falling back to game box during prepare)");
    return { sourceHash, status: "skipped" };
  }
  try {
    const saved = saveLocalServerPrebuild(sourceHash, off.root, req.artifacts, off.place, off.compiled, repoDir);
    opts.say?.(`  offbox prebuild cached (${sourceHash.slice(0, 12)} on ${off.place} in ${(off.ms / 1000).toFixed(1)}s; 0% game-box load)`);
    return { sourceHash, status: "built", place: off.place, compiled: off.compiled, dir: saved.dir };
  } finally {
    rmSync(off.root, { recursive: true, force: true });
  }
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
 * Builds both server libraries and the gate tools (release, like `ark release`) via 3-tier lookup:
 * VPS receipt hit -> local Boat off-box prebuild -> fresh Boat build (box fallback only if Boat has
 * no machine). With `libs` (a host dir holding both .so) it builds only the gate tools and hands back
 * those libraries.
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
  sourceHash?: string,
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
  const receiptWrite = sourceHash && !libs ? `mkdir -p ${shQuote(LIVE_PREBUILD_DIR)}
rf=${shQuote(`${LIVE_PREBUILD_DIR}/${sourceHash}.json`)}
if [ "${what}" = "all" ]; then
  printf '{"sourceHash":"%s","libDir":"%s","arkfixHash":"%s","livemodsHash":"%s","gateDir":"%s","gateHash":"%s"}\\n' ${shQuote(sourceHash)} "$d" "$h1" "$h2" "$g" "$h3" > "$rf.tmp" && mv "$rf.tmp" "$rf"
elif [ ! -f "$rf" ]; then
  printf '{"sourceHash":"%s","libDir":"-","arkfixHash":"%s","livemodsHash":"%s","gateDir":"%s","gateHash":"%s"}\\n' ${shQuote(sourceHash)} "$h1" "$h2" "$g" "$h3" > "$rf.tmp" && mv "$rf.tmp" "$rf"
fi` : "";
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
${receiptWrite}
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

/** Verifies an existing VPS prebuild receipt for `sourceHash` by hashing every binary on disk. */
async function lookupPrebuiltLive(what: "all" | "gate" | { libs: string }, sourceHash: string): Promise<ServerBuild | null> {
  const libs = typeof what === "object" ? what.libs.replace(/\/+$/, "") : "";
  const [so0, so1] = SERVER_LIBS.map((n) => targetSpec(n).artifacts[0]!.file);
  const [ark, swarm] = GATE_TOOLS.map((n) => targetSpec(n).artifacts[0]!.file);
  const check = `set -euo pipefail
rf=${shQuote(`${LIVE_PREBUILD_DIR}/${sourceHash}.json`)}
[ -f "$rf" ] || exit 3
eval "$(bun -e 'const r=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")); for (const k of ["libDir","arkfixHash","livemodsHash","gateDir","gateHash"]) console.log(k+"="+JSON.stringify(String(r[k]||"")));' "$rf")"
[ -x "$gateDir/${ark}" ] && [ -x "$gateDir/${swarm}" ] || exit 4
gh=$(cat "$gateDir/${ark}" "$gateDir/${swarm}" | sha256sum | cut -c1-64)
[ "$gh" = "$gateHash" ] || exit 5
if [ ${shQuote(what === "gate" ? "gate" : libs ? "libs" : "all")} = "all" ]; then
  [ "$libDir" != "-" ] && [ -f "$libDir/${so0}" ] && [ -f "$libDir/${so1}" ] || exit 6
  h1=$(sha256sum "$libDir/${so0}" | cut -c1-64)
  h2=$(sha256sum "$libDir/${so1}" | cut -c1-64)
  [ "$h1" = "$arkfixHash" ] && [ "$h2" = "$livemodsHash" ] || exit 7
  d="$libDir"
elif [ -n ${shQuote(libs)} ]; then
  d=${shQuote(libs)}
  [ -f "$d/${so0}" ] && [ -f "$d/${so1}" ] || exit 8
  h1=$(sha256sum "$d/${so0}" | cut -c1-64)
  h2=$(sha256sum "$d/${so1}" | cut -c1-64)
else
  d="-"; h1=${"0".repeat(64)}; h2=${"0".repeat(64)}
fi
echo "LIVE_PREBUILD_HIT $d $h1 $h2 $gateDir $gh"`;
  const r = await sshRun(`bash -c ${shQuote(check)}`, { capture: true });
  const m = String(r.stdout).match(/LIVE_PREBUILD_HIT (\S+) ([0-9a-f]{64}) ([0-9a-f]{64}) (\S+) ([0-9a-f]{64})/);
  if (r.status !== 0 || !m) return null;
  return {
    arkfix: `${m[1]}/${so0}`,
    livemods: `${m[1]}/${so1}`,
    ark: `${m[4]}/${ark}`,
    hashes: { arkfix: m[2]!, livemods: m[3]!, gate: m[5]! },
    compiled: `prebuilt ${sourceHash.slice(0, 12)} (verified sha256)`,
  };
}

/** Checks whether the current checkout's VPS binaries are prebuilt (verified by sha256) and staged. */
export async function probeServerPrebuild(repoDir = REPO): Promise<{ sourceHash: string; localBuilt: boolean; vpsBuilt: boolean; staged: boolean; place?: string; arkfixHash?: string; livemodsHash?: string }> {
  const local = probeLocalServerPrebuild(repoDir);
  const { sourceHash } = local;
  const [so0, so1] = SERVER_LIBS.map((n) => targetSpec(n, repoDir).artifacts[0]!.file);
  const [ark, swarm] = GATE_TOOLS.map((n) => targetSpec(n, repoDir).artifacts[0]!.file);
  const check = `set -euo pipefail
rf=${shQuote(`${LIVE_PREBUILD_DIR}/${sourceHash}.json`)}
[ -f "$rf" ] || { echo "PROBE_MISS"; exit 0; }
eval "$(bun -e 'const r=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")); for (const k of ["libDir","arkfixHash","livemodsHash","gateDir","gateHash"]) console.log(k+"="+JSON.stringify(String(r[k]||"")));' "$rf")"
[ -x "$gateDir/${ark}" ] && [ -x "$gateDir/${swarm}" ] && [ "$libDir" != "-" ] && [ -f "$libDir/${so0}" ] && [ -f "$libDir/${so1}" ] || { echo "PROBE_MISS"; exit 0; }
gh=$(cat "$gateDir/${ark}" "$gateDir/${swarm}" | sha256sum | cut -c1-64)
h1=$(sha256sum "$libDir/${so0}" | cut -c1-64)
h2=$(sha256sum "$libDir/${so1}" | cut -c1-64)
[ "$gh" = "$gateHash" ] && [ "$h1" = "$arkfixHash" ] && [ "$h2" = "$livemodsHash" ] || { echo "PROBE_MISS"; exit 0; }
p1=$(ls /srv/ark/gate/passes/arkfix-*-"$h1".pass 2>/dev/null | head -1 || true)
p2=$(ls /srv/ark/gate/passes/livemods-*-"$h2".pass 2>/dev/null | head -1 || true)
st=0; [ -n "$p1" ] && [ -n "$p2" ] && st=1
echo "PROBE_HIT $st $h1 $h2"`;
  const r = await sshRun(`bash -c ${shQuote(check)}`, { capture: true });
  const m = String(r.stdout).match(/PROBE_HIT ([01]) ([0-9a-f]{64}) ([0-9a-f]{64})/);
  if (r.status !== 0 || !m) return { sourceHash, localBuilt: local.built, vpsBuilt: false, staged: false, place: local.place };
  return { sourceHash, localBuilt: local.built, vpsBuilt: true, staged: m[1] === "1", place: local.place, arkfixHash: m[2], livemodsHash: m[3] };
}

/** The crates a build list names, as `compiled a, b` (only this repo's crates: registry crates are noise here). */
function compiledLine(crates: string[]): string {
  const ours = [...new Set(crates.filter((c) => /^(arkfix|livemods|arkswarm|ark-[a-z-]+|game-toolkit)$/.test(c)))].sort();
  return ours.length ? `compiled ${ours.join(", ")}` : "nothing compiled (up to date)";
}

async function buildLive(what: "all" | "gate" | { libs: string }, offbox: OffBoxBuilder, say?: (s: string) => void): Promise<ServerBuild> {
  const files = liveBuildFiles();
  const sourceHash = liveSourceHash(files);
  const vpsHit = await lookupPrebuiltLive(what, sourceHash);
  if (vpsHit) {
    say?.(`  prebuilt hit (${sourceHash.slice(0, 12)}): verified binary sha256 on VPS (0% cargo)`);
    return vpsHit;
  }

  const base = liveBuildScript(what, false, sourceHash);
  const localDir = serverPrebuildDir(sourceHash);
  const localHit = verifyLocalServerPrebuild(localDir, readLocalServerReceipt(localDir), sourceHash, base.built);

  let offRoot: string | null = null;
  let offFiles: string[] = [];
  let offCompiled: string[] | null = null;
  let offLabel = "";
  let cleanupOffRoot = false;

  if (localHit.ok) {
    say?.(`  offbox prebuild hit (${sourceHash.slice(0, 12)}, built on ${localHit.receipt.place}): uploading binaries only (0% game-box cargo)`);
    offRoot = localDir;
    offFiles = base.built.map((f) => `target/release/${f}`);
    offCompiled = localHit.receipt.compiled;
    offLabel = `offbox prebuilt ${sourceHash.slice(0, 12)} (${localHit.receipt.place})`;
  } else {
    const off = await offbox(base.request);
    if (off) {
      offRoot = off.root;
      offFiles = off.files;
      offCompiled = off.compiled;
      cleanupOffRoot = true;
      if (what === "all") {
        try {
          saveLocalServerPrebuild(sourceHash, off.root, base.built, off.place, off.compiled);
        } catch {}
      }
    }
  }

  const { script } = liveBuildScript(what, Boolean(offRoot), sourceHash);
  const [so0, so1] = SERVER_LIBS.map((n) => targetSpec(n).artifacts[0]!.file);
  const [ark] = GATE_TOOLS.map((n) => targetSpec(n).artifacts[0]!.file);
  let buf: Buffer;
  try {
    ({ buf } = offRoot ? packDeltaFiles(offRoot, offFiles) : packWorkspaceFiles(files));
  } finally {
    if (cleanupOffRoot && offRoot) rmSync(offRoot, { recursive: true, force: true });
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
  const compiled = offLabel || (offCompiled ? compiledLine(offCompiled) : compiledLine((out.match(/^compiled .*$/m)?.[0] ?? "").replace(/compiled /g, "").trim().split(/\s+/)));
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
  if (o.prebuild && !o.stage) {
    // Strictly off-box Boat build into local cache: zero CPU, zero disk, zero staging on 147.135.6.166.
    const res = await o.step("offbox-build", () => prebuildServerOffBox({ say: o.say }));
    return [
      {
        target: "server offbox-prebuild",
        version: `${res.sourceHash.slice(0, 12)} (${o.note})`,
        state: res.status === "skipped" ? "skipped" : "planned",
        reason: res.status === "skipped"
          ? "no compute machine available (never falling back to game box)"
          : `${res.status} on ${res.place ?? "compute"} (0% game-box load; no maps promoted)`,
      },
    ];
  }

  const probeScript = o.testmap ? testmapProbeScript(o.testmap) : PROBE;
  const probe = o.prebuild ? Promise.resolve([] as MapFacts[]) : sshRun(`bun -e ${shQuote(probeScript)}`, { capture: true }).then((r) => parseMapFacts(String(r.stdout)));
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

  if (o.prebuild && o.stage) {
    // Explicit pre-stage (e.g., `openark train prepare --stage` / `--rehearse`; never called by `openark land`).
    const check = await sshRun(
      `bash -c ${shQuote(`p1=$(ls /srv/ark/gate/passes/arkfix-*-${built.hashes.arkfix}.pass 2>/dev/null | head -1 || true); p2=$(ls /srv/ark/gate/passes/livemods-*-${built.hashes.livemods}.pass 2>/dev/null | head -1 || true); [ -n "$p1" ] && [ -n "$p2" ] && echo PASSED || echo NEED_STAGE`)}`,
      { capture: true },
    );
    if (String(check.stdout).includes("PASSED")) {
      o.say("  gate: both libraries already passed staging");
    } else {
      await o.step("stage", async () => {
        const r = await stageGate(built.ark, o.stageMap, built.arkfix, built.livemods, o.say);
        if (r.code !== 0) throw new Error(`gate: staging on ${o.stageMap}'s copy failed (exit ${r.code})\n${tail(r.out)}`);
      });
    }
    return [{ target: "server prebuild+stage", version, state: "planned", reason: "Boat-built, verified and staged (no maps promoted)" }];
  }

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
 * live workspace and runs `ark gate handover` with it; each stage's time goes to target/handover-runs.jsonl.
 * `--build-only` prints the artifacts (for `ark testmap up --supervised --arkfix .. --livemods ..`);
 * `--test` runs the Linux unit tests of the handover crates in the same workspace first.
 */
async function cmdLiveHandover(args: string[], say: (s: string) => void): Promise<number> {
  const opt = (n: string) => (args.indexOf(n) >= 0 ? args[args.indexOf(n) + 1] : undefined);
  const name = args.find((a, i) => !a.startsWith("--") && args[i - 1] !== "--wait-players");
  const built = await buildServerLibs();
  say(`built: ${built.compiled}\n  arkfix   ${built.arkfix}\n  livemods ${built.livemods}\n  ark      ${built.ark}`);
  if (args.includes("--test")) {
    const { ws } = liveWorkspace();
    const r = await sshRun(`cd ${shQuote(ws)} && nice -n 5 cargo test --release -p ark-panel -p ark-server-abi -p livemods 2>&1 | grep -E "^test result|FAILED|panicked|^error" `, { capture: true });
    const out = String(r.stdout).trim();
    say(`linux tests:\n${out.replace(/^/gm, "  ")}`);
    if (/FAILED|panicked|^error/m.test(out) || !/test result/.test(out)) return 1;
  }
  if (args.includes("--build-only")) return 0;
  if (!name) {
    console.error("usage: bun tools/vps.ts live handover <map|testmap> [--wait-players <secs>] [--test] [--build-only]");
    return 2;
  }
  const r = await sshRun(`${[built.ark, "gate", "handover", name, "--wait-players", opt("--wait-players") ?? "600", "--json"].map(shQuote).join(" ")} 2>&1`, { capture: true });
  const out = String(r.stdout);
  console.log(tail(out, 40));
  const t = parseHandoverJson(out);
  if (t) {
    mkdirSync(join(TARGET_DIR), { recursive: true });
    appendFileSync(join(TARGET_DIR, "handover-runs.jsonl"), `${JSON.stringify({ at: new Date().toISOString(), ...t })}\n`);
  }
  return r.status ?? 1;
}

export async function cmdLive(args: string[]) {
  const opt = (n: string) => (args.indexOf(n) >= 0 ? args[args.indexOf(n) + 1] : undefined);
  if (args.includes("--help") || args.includes("-h")) {
    console.log("usage: bun tools/vps.ts live [--maps <m1,m2>|all] [--testmap <name>] [--prebuild [--stage]] [--libs <host dir>] [--stage-map <Map>] [--dry-run]\n" +
      "       bun tools/vps.ts live handover <map|testmap> [--wait-players <secs>] [--test] [--build-only]");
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
    const rows = await runServerLive({
      maps: opt("--maps") ?? "all",
      libs: opt("--libs"),
      testmap: opt("--testmap"),
      prebuild: args.includes("--prebuild"),
      stage: args.includes("--stage"),
      stageMap: opt("--stage-map") ?? "TheIsland",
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

#!/usr/bin/env bun
// openark dev: put the current source live everywhere it runs, with no release and no restart.
//
//   bun tools/openark.ts dev [--dry-run] [--no-build] [--local-build] [--full] [--loader] [--tiny <dir>] [--timeout <s>] [--settle <s>]
//                            [--server [<m1,m2>|all]] [--stage-map <Map>] [--no-client]
//
// Targets: tiny (default), full (only with --full: Jon's playable Steam install), server maps (--server).
// The client and server legs run at once; each step prints one timed line, and the run ends with
// a target | version | state | at | reason table (state: live, pending, restart-needed, skipped, failed;
// `at` = seconds from start to that result). Exit 1 when any target failed.
//
// Server leg: ark-render/tools/vps/live.ts (build arkfix + livemods on the VPS, gate on a staging
// copy, hot-swap per map, players on; a map whose host can't hot-swap goes through the seamless handover).
//
// Client steps, each timed (also appended to target/dev-runs.jsonl):
//   plan   Tiny Win64 folder, version code = highest released code + 1 (local vX.Y.Z tags,
//          Tiny's ark-stream.json version, non-dev manifests in ark-payload/), running ARK
//   build  cargo build --release -p ark-render -p ark-loader OFF the PC: compute cross-builds it on a Linux box with the
//          PC's rustc (cargo xwin), ShooterGame.pdb pinned by SHA-256, the .dll/.pdb pair brought back to target/release.
//          --local-build (or no remote place free) builds here with cargo.exe
//   sign   Ed25519 manifest with the PC-only key (~/.ark-render/signing-key.pem), note "dev <sha>"
//   symbols fresh Win64/ark_symbols.bin per target (pdbscan export-symbols, keyed to its exe)
//   stage  ark_symbols.bin, payload-v<N>.dll + manifest via tmp+rename, then swap-now.txt LAST (the trigger)
//   wait   tail ark-render.log from the pre-trigger offset: staged -> active | REFUSED | skipped | FAILED
//   settle after LIVE, follow the game for --settle s (default 15, 0 skips): a UE4 crash file in
//          Saved/Logs (named frames via the installer CLI `game crash`), a loader rollback or ARK
//          exiting fails the run at once
//
// The loader's watcher (ark-loader/src/local_swap.rs) verifies the signature and swaps
// between frames, with the usual crash probe and rollback. A dev build keeps code N across
// rebuilds (same version, new bytes swaps); the real release N later replaces it
// (installer `sync_tiny_payload`: equal version, other sha).
// Says "restart needed" when the swap cannot carry the change: startup-only hooks skipped,
// payload mode differs from boot (ark-stream.json), loader sources changed, or the running
// loader predates the watcher. --loader copies the built d3d11.dll into Tiny (ARK closed only).
// --full also stages into the full Steam install (Jon's playable copy: explicit opt-in).
// Never launches or closes ShooterGame.exe.
// This is how an agent tries a client change in the real game: a clean tree that goes live (no hook failures,
// no crash or rollback while settling) writes a record to the primary checkout's target/hot-reload-proofs.jsonl
// (tools/gate/real-use.ts). Hot reload replaces booting the accept rig's second ARK for in-game changes.
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, watch, writeFileSync, openSync, readSync, closeSync } from "node:fs";
import { homedir } from "node:os";

// fleet-telemetry: append one event to the local fleet store; never throws into the deploy.
function fleetEmit(event: string, note = ""): void {
  try {
    const store = process.env.FLEET_TELEMETRY_STORE || join(homedir(), ".local", "share", "fleet-telemetry", "events.jsonl");
    mkdirSync(join(store, ".."), { recursive: true });
    appendFileSync(store, JSON.stringify({ v: 1, ts: new Date().toISOString(), project: "OpenARK", event, note: note.slice(0, 200) }) + "\n");
  } catch {}
}
import { join, resolve } from "node:path";
import { sha256Buffer, sha256File } from "./kit/fs.ts";
import { versionCode, versionLabel } from "./release-version.ts";
import { clientDirty, clientKey, primaryCheckoutRoot, proofFile, writeProof } from "./gate/real-use.ts";
import {
  defaultRigHome,
  detectRigSlot,
  LEASE_ENV_VAR,
  StageMismatchError,
  stampVerifiedLeaseBuild,
  verifyStageLease,
  type RigSlotName,
} from "./accept/lease.ts";

const root = resolve(import.meta.dir, "..");
const TRIGGER = "swap-now.txt";
const LOADER_SRC = ["ark-render/crates/ark-loader", "ark-render/crates/ark-loader-abi"];

// ---------- pure helpers (tested in tools/openark.test.ts) ----------

/** Highest released payload code: tags, Tiny's installed release tag, and non-dev signed manifests. */
export function releasedCode(tags: string[], manifests: { version: number; note: string }[]): number {
  let best = 0;
  for (const t of tags) {
    try {
      best = Math.max(best, versionCode(t));
    } catch {}
  }
  for (const m of manifests) if (!m.note.startsWith("dev ")) best = Math.max(best, m.version);
  return best;
}

export type SwapResult =
  | { kind: "active"; ms: number; hooks: number; startupOnly: number; mode: string | null; same?: boolean }
  | { kind: "refused" | "skipped" | "failed"; why: string };

export interface SwapProgress { staged: boolean; result: SwapResult | null }

/** Reads new ark-render.log text for the swap of `version` with manifest sha256 prefix `sha12`. */
export function parseSwapLog(text: string, version: number, sha12: string): SwapProgress {
  const p: SwapProgress = { staged: false, result: null };
  let mode: string | null = null;
  for (const line of text.split(/\r?\n/)) {
    let m: RegExpMatchArray | null;
    if ((m = line.match(/payload: v(\d+) \(tag=[^,]*, mode=(\w+), hotswap=true\)/)) && Number(m[1]) === version) mode = m[2]!;
    if (line.includes(`loader: local swap staged v${version} (sha256 ${sha12})`)) p.staged = true;
    if ((m = line.match(/loader: local swap REFUSED(?: v(\d+))?: (.*)$/)) && (m[1] === undefined || Number(m[1]) === version)) {
      p.result = { kind: "refused", why: m[2]! };
    } else if ((m = line.match(/loader: local swap skipped: v(\d+) with the same bytes is already active/)) && Number(m[1]) === version) {
      // An earlier swap already put these exact bytes live in this process: it is running now.
      p.result = { kind: "active", ms: 0, hooks: 0, startupOnly: 0, mode, same: true };
    } else if ((m = line.match(/loader: local swap (?:skipped|ignored): (.*)$/))) {
      p.result = { kind: "skipped", why: m[1]! };
    } else if ((m = line.match(/loader: hot-swap to v(\d+) FAILED \((.*)\); rolling back/)) && Number(m[1]) === version) {
      p.result = { kind: "failed", why: m[2]! };
    } else if ((m = line.match(/loader: hot-swapped payload v\d+ -> v(\d+) \(sha256 ([0-9a-f]{12}), (\d+) hooks, [^)]*\) in ([\d.]+) ms(.*)$/))
      && Number(m[1]) === version && m[2] === sha12) {
      const startup = m[5]!.match(/(\d+) startup-only/);
      p.result = { kind: "active", ms: Number(m[4]), hooks: Number(m[3]), startupOnly: startup ? Number(startup[1]) : 0, mode };
    }
  }
  return p;
}

/** Lines after a swap where a payload module says a hook or engine symbol did not attach (as tools/accept/scenarios.ts hookFailures). */
export function postSwapHookFailures(text: string): string[] {
  return text.split(/\r?\n/).filter((l) => /hook failed|symbols? missing|prologue (mismatch|differs)/i.test(l));
}

/** A rollback in new diag jsonl text (the loader's `payload_rollback` event), else null. */
export function parseRollback(diagText: string): string | null {
  for (const line of diagText.split(/\r?\n/)) {
    if (!line.includes('"payload_rollback"')) continue;
    try {
      const ev = JSON.parse(line) as { kind?: string; msg?: string };
      if (ev.kind === "payload_rollback") return ev.msg || "rolled back";
    } catch {}
  }
  return null;
}

/** UE4 crash files (`*.dmp` written at the crash, `*.crashstack` up to a minute later) at or after `sinceMs`. */
export function newCrashFiles(entries: { name: string; mtimeMs: number }[], sinceMs: number): string[] {
  return entries
    .filter((e) => /\.(dmp|crashstack)$/i.test(e.name) && e.mtimeMs >= sinceMs)
    .sort((a, b) => a.mtimeMs - b.mtimeMs)
    .map((e) => e.name);
}

/** Facts about the running process from the log so far: boot payload mode and whether its loader has the watcher. */
export function bootFacts(text: string): { mode: string | null; watcher: boolean } {
  const lines = text.split(/\r?\n/);
  let attach = -1;
  lines.forEach((l, i) => {
    if (/loader: v\d+ attached/.test(l)) attach = i;
  });
  const since = attach >= 0 ? lines.slice(attach) : lines;
  let mode: string | null = null;
  let watcher = false;
  for (const l of since) {
    const m = l.match(/payload: v\d+ \(tag=[^,]*, mode=(\w+), hotswap=false\)/);
    if (m) mode = m[1]!;
    if (l.includes("loader: local swap watcher on")) watcher = true;
  }
  return { mode, watcher };
}

/**
 * Why this run may not reload into Jon's game or the live maps, or null when it may. Jon, Dec 20: about eight workers
 * hot-reloaded into his game and The Island mid-task (one lag spike each, one overwrote another's build, nobody learned
 * whether it worked). Only `openark reload` (tools/reload.ts) does that now, after a change lands; it sets
 * OPENARK_RELOAD_RUN. `--jon-asked "<his words>"` is for when Jon himself asks for a build in his game; the rig's own
 * slots and dry runs are always fine.
 */
export function outOfPipeline(o: { pipelineRun?: string; jonAsked?: string; dryRun: boolean; jonTargets: string[] }): string | null {
  if (o.dryRun || o.pipelineRun || (o.jonAsked && o.jonAsked.trim().length >= 3) || !o.jonTargets.length) return null;
  return (
    `refusing to reload into ${o.jonTargets.join(" and ")} from a worker: changes reach Jon's game and the maps only after they land ` +
    "(openark land -> openark reload, one batched, announced reload). During work verify offline: openark mod, tests, a testmap " +
    "(openark server testmap up, openark sim run). If Jon asked for this build in his game, pass --jon-asked \"<his words>\"."
  );
}

// ---------- side effects ----------

const t0 = performance.now();
const run = new Date().toISOString().replace(/[:.]/g, "-");
const elapsed = () => (performance.now() - t0) / 1000;
const say = (s: string) => console.log(`[${elapsed().toFixed(1).padStart(5)}s] ${s}`);

/** One timed line per step (`<leg> <step> 12.3s`), also appended to target/dev-runs.jsonl; rethrows failures. */
async function step<T>(leg: string, name: string, fn: () => Promise<T> | T): Promise<T> {
  const start = performance.now();
  const done = (ok: boolean) => {
    const ms = Math.round(performance.now() - start);
    try {
      mkdirSync(join(root, "target"), { recursive: true });
      appendFileSync(join(root, "target", "dev-runs.jsonl"), JSON.stringify({ run, leg, step: name, ms, ok }) + "\n");
    } catch {}
    return (ms / 1000).toFixed(1);
  };
  try {
    const r = await fn();
    say(`${leg} ${name} ${done(true)}s`);
    return r;
  } catch (e) {
    say(`${leg} ${name} FAILED after ${done(false)}s`);
    throw e;
  }
}

type Row = import("../ark-render/tools/vps/live.ts").LiveRow;

function sh(cmd: string[], cwd = root): { code: number; out: string } {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  return { code: p.exitCode ?? 1, out: (p.stdout.toString() + p.stderr.toString()).trim() };
}

const sha256 = sha256File;

// ---------- client build: off the PC by default ----------

/** Where the remote build leaves what it brings back. */
export const REMOTE_CLIENT_DIR = "target/remote-client";
export const REMOTE_CLIENT_FILES = ["ark_payload.dll", "d3d11.dll", "ark_payload.pdb", "d3d11.pdb"];
const WIN_TARGET = "x86_64-pc-windows-msvc";

/**
 * The client build as one compute command line, run from the repo root. It names the Windows target itself: compute
 * turns a plain `cargo build` into a Windows one only for jobs that may run anywhere, and `--inputs` pins a job to
 * Linux. `+<rustc>` keeps the PC's compiler; ARK_PDB_SHA256 points ark-render's build.rs at the PDB pinned by
 * `compute --inputs`. The .dll and .pdb files are copied into the workspace so `--out` returns them.
 */
export function remoteBuildCommand(rustc: string, pdbSha: string): string {
  if (!/^\d+\.\d+\.\d+$/.test(rustc)) throw new Error(`rustc release "${rustc}" is not x.y.z`);
  if (!/^[0-9a-f]{64}$/.test(pdbSha)) throw new Error(`ShooterGame.pdb sha256 "${pdbSha}" is not 64 hex chars`);
  return (
    `ARK_PDB_SHA256=${pdbSha} cargo +${rustc} xwin build --target ${WIN_TARGET} --release --manifest-path ark-render/Cargo.toml -p ark-render -p ark-loader --color never` +
    ` && mkdir -p ${REMOTE_CLIENT_DIR} && cp ${REMOTE_CLIENT_FILES.map((f) => `"$CARGO_TARGET_DIR/${WIN_TARGET}/release/${f}"`).join(" ")} ${REMOTE_CLIENT_DIR}/`
  );
}

/** compute exit 69: no place could take the job (it prints why on a `compute: degraded:` line). */
export const COMPUTE_NO_PLACE = 69;

/** ShooterGame.pdb's SHA-256, cached by path + size + mtime in target/ (hashing 336 MB on every dev run costs the PC a second). */
function pdbSha256(pdb: string): string {
  const st = statSync(pdb);
  const cache = join(root, "target", "pdb-sha256.json");
  try {
    const c = JSON.parse(readFileSync(cache, "utf8")) as { path: string; size: number; mtimeMs: number; sha256: string };
    if (c.path === pdb && c.size === st.size && c.mtimeMs === st.mtimeMs) return c.sha256;
  } catch {}
  const sha = sha256File(pdb);
  mkdirSync(join(root, "target"), { recursive: true });
  writeFileSync(cache, JSON.stringify({ path: pdb, size: st.size, mtimeMs: st.mtimeMs, sha256: sha }));
  return sha;
}

/** Remote client build through compute. `fallback`: no remote place could take it, so building here is the only way. */
async function remoteClientBuild(): Promise<{ ok: true; where: string } | { ok: false; fallback: boolean; why: string }> {
  const compute = Bun.which("compute");
  if (!compute) return { ok: false, fallback: true, why: "`compute` is not on PATH" };
  const rustc = /^release:\s*(\S+)/m.exec(sh(["rustc", "-vV"], join(root, "ark-render")).out)?.[1] ?? "";
  const { arkWin64Dir } = await import("../ark-render/tools/lib/env.ts");
  const pdb = join(arkWin64Dir(), "ShooterGame.pdb");
  if (!existsSync(pdb)) return { ok: false, fallback: true, why: `no ShooterGame.pdb at ${pdb} to pin` };
  const sha = pdbSha256(pdb);
  const inputs = join(root, "target", "compute-inputs", "shootergame-pdb.json");
  mkdirSync(join(root, "target", "compute-inputs"), { recursive: true });
  writeFileSync(inputs, JSON.stringify([{ path: pdb, sha256: sha }]));
  // Gone first, so a file that did not come back can never be taken for this build.
  rmSync(join(root, REMOTE_CLIENT_DIR), { recursive: true, force: true });
  const p = Bun.spawn([compute, "--inputs", inputs, "--out", `${REMOTE_CLIENT_DIR}/*`, remoteBuildCommand(rustc, sha)], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const code = await p.exited;
  const text = out + err;
  if (code === COMPUTE_NO_PLACE) return { ok: false, fallback: true, why: /compute: degraded: (.*)/.exec(text)?.[1] ?? "no remote place could take it" };
  if (code !== 0) return { ok: false, fallback: false, why: `remote build failed (exit ${code}):\n${text.trim().split("\n").slice(-25).join("\n")}` };
  const missing = REMOTE_CLIENT_FILES.filter((name) => !existsSync(join(root, REMOTE_CLIENT_DIR, name)));
  if (missing.length) return { ok: false, fallback: false, why: `the remote build finished but did not bring back ${missing.join(", ")}` };
  mkdirSync(join(root, "target", "release"), { recursive: true });
  for (const name of REMOTE_CLIENT_FILES) {
    const to = join(root, "target", "release", name);
    rmSync(to, { force: true }); // cargo hard-links this to its own copy; writing through would change that too
    copyFileSync(join(root, REMOTE_CLIENT_DIR, name), to);
  }
  return { ok: true, where: /compute: ran on Linux \(([^)]+)\)/.exec(text)?.[1] ?? "a remote box" };
}

function tinyWin64(explicit?: string): string {
  let dir = explicit;
  if (!dir) {
    try {
      dir = JSON.parse(readFileSync(join(process.env.LOCALAPPDATA ?? "", "OpenARK", "tiny-folder.json"), "utf8")) as string;
    } catch {}
  }
  dir ??= "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK (Stream)";
  return join(dir, "ShooterGame", "Binaries", "Win64");
}

function fullWin64(): string {
  return join(process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK", "ShooterGame", "Binaries", "Win64");
}

/** Full paths of running ShooterGame.exe processes (lowercase). */
function runningArk(): string[] {
  const r = sh(["powershell", "-NoProfile", "-Command", "Get-Process ShooterGame -ErrorAction SilentlyContinue | ForEach-Object { $_.Path }"]);
  return r.out.split(/\r?\n/).map((s) => s.trim().toLowerCase()).filter((s) => s.endsWith(".exe"));
}

function manifestsIn(pdir: string): { version: number; note: string }[] {
  if (!existsSync(pdir)) return [];
  return readdirSync(pdir).flatMap((f) => {
    if (!/^payload-v\d+\.manifest\.json$/.test(f)) return [];
    try {
      const m = JSON.parse(readFileSync(join(pdir, f), "utf8")) as { version: number; note?: string };
      return [{ version: Number(m.version), note: String(m.note ?? "") }];
    } catch {
      return [];
    }
  });
}

/** Last `maxBytes` of a file starting at `from` (or the tail when from < 0). */
function readFrom(path: string, from: number, maxBytes = 4 << 20): string {
  if (!existsSync(path)) return "";
  const size = statSync(path).size;
  const start = from >= 0 ? Math.min(from, size) : Math.max(0, size - maxBytes);
  const len = Math.min(size - start, maxBytes);
  if (len <= 0) return "";
  const buf = Buffer.alloc(len);
  const fd = openSync(path, "r");
  try {
    readSync(fd, buf, 0, len, start);
  } finally {
    closeSync(fd);
  }
  return buf.toString("utf8");
}

/**
 * A dev loader is a legit OpenARK file: record its hash in the install receipt
 * (Tiny `.ark-patcher-stream.json`, full `.ark-patcher-state.json`, 3 levels above Win64)
 * so Join's integrity check accepts it instead of refusing "Modified stream file on disk".
 */
export function recordLoaderInReceipt(win64: string, bytes: Buffer): string {
  return recordInReceipt(win64, "d3d11.dll", bytes);
}

/**
 * Staging a build with ARK closed is an explicit pick of that build. A launch closed within the
 * loader's 5-frame probe (the accept rig closes right after a swap) leaves `pending_probe` set,
 * and the next launch would roll back and mark the staged build failed, again on every run.
 */
export function clearStaleProbe(pdir: string, code: number): boolean {
  const file = join(pdir, "state.json");
  if (!existsSync(file)) return false;
  const st = JSON.parse(readFileSync(file, "utf8")) as { pending_probe?: number; active_version?: number; highest_version?: number; failed_versions?: number[] };
  const failed = st.failed_versions ?? [];
  // An older active_version (another branch staged into this folder; Dec 14 a rig ran v1015 with v1016 staged)
  // is as stale as a pending probe: the loader would keep loading it.
  if (!st.pending_probe && !failed.includes(code) && (st.active_version === undefined || st.active_version === code) && (st.highest_version ?? 0) >= code) return false;
  st.pending_probe = 0;
  st.failed_versions = failed.filter((v) => v !== code);
  st.active_version = code;
  st.highest_version = Math.max(st.highest_version ?? 0, code);
  writeAtomic(file, `${JSON.stringify(st)}\n`);
  return true;
}

/** Record any file dev writes under Win64 (d3d11.dll, ark_symbols.bin, ark-payload/payload-vN.*) so Join's integrity check accepts it. */
export function recordInReceipt(win64: string, fileName: string, bytes: Buffer): string {
  const root = resolve(win64, "..", "..", "..");
  const hash = sha256Buffer(bytes);
  for (const name of [".ark-patcher-stream.json", ".ark-patcher-state.json"]) {
    const file = join(root, name);
    if (!existsSync(file)) continue;
    const receipt = JSON.parse(readFileSync(file, "utf8"));
    const files = receipt.files;
    if (!files || typeof files !== "object" || Array.isArray(files)) continue;
    // A superseded payload that is gone must leave the receipt too, or launch reports it missing and fails on a repair.
    const key = Object.keys(files).find((k) => k.toLowerCase().endsWith(`binaries/win64/${fileName.toLowerCase()}`));
    const gone = Object.keys(files).filter((k) => k !== key && /ark-payload\/payload-v\d+\.(dll|manifest\.json)$/i.test(k) && !existsSync(join(root, k)));
    for (const k of gone) delete files[k];
    if (key) {
      files[key].sha256 = hash;
      files[key].bytes = bytes.length;
    }
    if (key || gone.length) writeAtomic(file, `${JSON.stringify(receipt, null, 2)}\n`);
    if (key) return `receipt ${name} updated (sha ${hash.slice(0, 12)})`;
  }
  return `no receipt entry for ${fileName}`;
}

export function writeAtomic(dst: string, data: Buffer | string) {
  const tmp = `${dst}.dev-tmp`;
  writeFileSync(tmp, data);
  renameSync(tmp, dst);
}

/** True when loader sources differ from the installed release tag (fetches the tag if missing). */
function loaderSourcesChanged(tag: string | null): boolean | null {
  if (!tag) return null;
  if (sh(["git", "rev-parse", "-q", "--verify", `refs/tags/${tag}`]).code !== 0) {
    if (sh(["git", "fetch", "-q", "origin", "tag", tag, "--no-tags"]).code !== 0) return null;
  }
  return sh(["git", "diff", "--quiet", tag, "--", ...LOADER_SRC]).code !== 0;
}

export async function waitForSwap(log: string, offset: number, version: number, sha12: string, timeoutS: number): Promise<SwapProgress> {
  return await new Promise((resolveP) => {
    let last: SwapProgress = { staged: false, result: null };
    let stagedSaid = false;
    const check = () => {
      last = parseSwapLog(readFrom(log, offset), version, sha12);
      if (last.staged && !stagedSaid) {
        stagedSaid = true;
        say(`staged v${version} (signature ok); swapping between frames`);
      }
      if (last.result) finish();
    };
    const watcher = watch(log, () => check());
    const timer = setTimeout(() => finish(), timeoutS * 1000);
    function finish() {
      clearTimeout(timer);
      watcher.close();
      resolveP(last);
    }
    check();
  });
}

/** Saved/Logs beside a Win64 folder (where UE4 writes crash files). */
const logsDir = (win64: string) => join(win64, "..", "..", "Saved", "Logs");

function crashFilesSince(win64: string, sinceMs: number): string[] {
  const dir = logsDir(win64);
  if (!existsSync(dir)) return [];
  const entries = readdirSync(dir).flatMap((name) => {
    try {
      return [{ name, mtimeMs: statSync(join(dir, name)).mtimeMs }];
    } catch {
      return [];
    }
  });
  return newCrashFiles(entries, sinceMs);
}

/** Named crash report from the installer CLI (`game crash`), or null when no CLI build is around. */
export function crashReport(win64: string): string | null {
  const exe = [process.env.OPENARK_EXE, ...["fast", "release", "debug"].map((p) => join(root, "target", p, "ark-patcher.exe"))]
    .filter((p): p is string => Boolean(p))
    .find((p) => existsSync(p));
  if (!exe) return null;
  const r = sh([exe, "game", "crash", "--win64", win64]);
  return r.code === 0 ? r.out : null;
}

export type SettleResult = { kind: "ok" } | { kind: "crash"; files: string[] } | { kind: "rollback"; why: string } | { kind: "closed" };

/**
 * After a LIVE swap, follow game events for `settleS` seconds: a UE4 crash file, a loader
 * rollback or ARK exiting ends it at once (fs.watch on Saved/Logs + the diag log; a 5 s
 * process check is the backstop for an exit that writes nothing).
 */
export async function settle(win64: string, diagOffset: number, sinceMs: number, settleS: number): Promise<SettleResult> {
  const diag = join(win64, "ark-render-diag.jsonl");
  const exe = join(win64, "ShooterGame.exe").toLowerCase();
  return await new Promise((resolveP) => {
    const watchers: ReturnType<typeof watch>[] = [];
    let done = false;
    const finish = (r: SettleResult) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      clearInterval(alive);
      for (const w of watchers) w.close();
      resolveP(r);
    };
    const check = () => {
      const files = crashFilesSince(win64, sinceMs);
      if (files.length) return finish({ kind: "crash", files });
      const why = parseRollback(readFrom(diag, diagOffset));
      if (why) finish({ kind: "rollback", why });
    };
    for (const target of [logsDir(win64), diag]) {
      if (existsSync(target)) watchers.push(watch(target, () => check()));
    }
    const alive = setInterval(() => {
      if (!runningArk().includes(exe)) {
        check();
        finish({ kind: "closed" });
      }
    }, 5000);
    const timer = setTimeout(() => {
      check();
      finish({ kind: "ok" });
    }, settleS * 1000);
    check();
  });
}

interface Flags {
  has: (f: string) => boolean;
  opt: (f: string) => string | undefined;
  dryRun: boolean;
  /** OPENARK_RELOAD_RUN: set by `openark reload`, the only thing that reloads into Jon's game and the maps. */
  pipelineRun?: string;
  jonAsked?: string;
  timeoutS: number;
  settleS: number;
  note: string;
}

/**
 * Staging into a rig slot (under OPENARK_ACCEPT_RIG / %LOCALAPPDATA%\OpenARK-accept) MUST:
 * 1. leave loader + payload a matched pair from one build: `--loader` writes both, or (the live swap, `rig.ts dev`)
 *    the slot's d3d11.dll is byte-identical to this build's loader (`builtLoader`; "later" defers that check to the
 *    stage step, after the build). A lone payload next to another build's loader is refused, and
 * 2. hold an active, unexpired lease on that slot (verified via OPENARK_RIG_LEASE or caller pid).
 * Returns the RigSlotName when `win64` is a rig slot, or null for non-rig installs (Jon's Tiny / Steam).
 */
export function assertRigStageAllowed(
  win64: string,
  includeLoader: boolean,
  opts: { rigHome?: string; envToken?: string; callerPid?: number; builtLoader?: string | "later" } = {},
): RigSlotName | null {
  const home = opts.rigHome ?? defaultRigHome();
  const slot = detectRigSlot(win64, home);
  if (!slot) return null;
  if (!includeLoader) {
    const built = opts.builtLoader;
    const slotLoader = join(win64, "d3d11.dll");
    if (built === undefined || (built !== "later" && (!existsSync(built) || !existsSync(slotLoader) || sha256(built) !== sha256(slotLoader)))) {
      throw new StageMismatchError(
        `refusing lone payload stage into ${slot}: staging into a rig requires a matched loader + payload pair from one build (pass --loader with its ARK closed, or \`rig.ts install\`); the slot's d3d11.dll is not this build's loader`,
      );
    }
  }
  verifyStageLease(slot, opts.envToken ?? process.env[LEASE_ENV_VAR], home, Date.now(), undefined, opts.callerPid ?? process.pid);
  return slot;
}

/** Client leg: build, sign, stage into Tiny (and the full install with --full), follow each running ARK. */
async function clientLeg(f: Flags): Promise<Row[]> {
  const { has, opt } = f;
  const leg = "client";
  const plan = await step(leg, "plan", () => {
    if (process.platform !== "win32") throw new Error("run on the Windows PC (local cargo.exe build and the game folder)");
    const win64 = tinyWin64(opt("--tiny"));
    const tinyOk = existsSync(join(win64, "ShooterGame.exe"));
    if (!tinyOk && !has("--full")) throw new Error(`no Tiny ShooterGame.exe in ${win64} (pass --tiny <dir>)`);
    const targets = [...(tinyOk ? [{ name: "tiny", dir: win64 }] : []), ...(has("--full") ? [{ name: "full", dir: fullWin64() }] : [])];
    const rigSlots = new Map<string, RigSlotName>();
    for (const t of targets) {
      const slot = assertRigStageAllowed(t.dir, has("--loader"), { builtLoader: "later" });
      if (slot) rigSlots.set(t.dir, slot);
    }
    const refused = outOfPipeline({ pipelineRun: f.pipelineRun, jonAsked: f.jonAsked, dryRun: f.dryRun, jonTargets: targets.filter((t) => !rigSlots.has(t.dir)).map((t) => `Jon's ${t.name} game folder`) });
    if (refused) throw new Error(refused);
    let tinyTag: string | null = null;
    try {
      tinyTag = (JSON.parse(readFileSync(join(win64, "ark-stream.json"), "utf8")) as { version?: string }).version ?? null;
    } catch {}
    const tags = sh(["git", "tag", "--list", "v*"]).out.split(/\s+/).filter(Boolean);
    const released = releasedCode([...tags, ...(tinyTag ? [tinyTag] : [])], targets.flatMap((t) => manifestsIn(join(t.dir, "ark-payload"))));
    if (!released) throw new Error("no released version found (no vX.Y.Z tags or installed manifests)");
    const code = released + 1;
    const running = runningArk();
    const live = targets.filter((t) => running.includes(join(t.dir, "ShooterGame.exe").toLowerCase())).map((t) => t.dir);
    if (has("--loader") && live.length) throw new Error("--loader needs ARK closed (d3d11.dll is loaded). Close it, then rerun.");
    say(`  client ${targets.map((t) => `${t.name} ${t.dir}`).join(" + ")}`);
    say(`  code ${code} (${versionLabel(code)}; released ${versionLabel(released)}), source ${f.note}`);
    say(`  ${running.length ? `ARK running: ${live.length ? "live swap" : "other folder; files go live at next launch"}` : "ARK closed: files go live at next launch"}`);
    return { win64, targets, rigSlots, live, tinyTag, code };
  });
  const label = (t: { name: string }) => `client ${t.name}`;
  const logs = new Map(plan.live.map((d) => {
    const log = join(d, "ark-render.log");
    return [d, { log, facts: bootFacts(readFrom(log, -1)) }];
  }));
  if (f.dryRun) {
    const key = existsSync(join(process.env.USERPROFILE ?? "", ".ark-render", "signing-key.pem"));
    say(`  dry run: would build, sign ${versionLabel(plan.code)} (code ${plan.code}, note "${f.note}"), stage into ${plan.targets.length} folder(s)${has("--loader") ? " + d3d11.dll" : ""}; signing key ${key ? "present" : "MISSING"}`);
    return plan.targets.map((t) => {
      const l = logs.get(t.dir);
      const [state, reason]: [Row["state"], string] = !l
        ? ["restart-needed", "ARK not running here: would load at next launch"]
        : l.facts.watcher
          ? ["planned", "would swap between frames"]
          : ["restart-needed", "running loader has no live swap watcher (close ARK, run 'openark dev --loader')"];
      return { target: label(t), version: versionLabel(plan.code), state, reason, at: elapsed() };
    });
  }

  const relDir = join(root, "target", "release");
  if (!has("--no-build")) {
    await step(leg, "build", async () => {
      // Off the PC first (Jon: "every chat is running slow"): compute cross-builds on a Linux box; this PC builds
      // only with --local-build or when no remote place can take it.
      if (!has("--local-build")) {
        const r = await remoteClientBuild();
        if (r.ok) return say(`  built off this PC on ${r.where}`);
        if (!r.fallback) throw new Error(r.why);
        say(`  no remote build place (${r.why}); building on this PC`);
      }
      const p = Bun.spawn(["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"], { cwd: join(root, "ark-render"), stdout: "pipe", stderr: "pipe" });
      const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
      if ((await p.exited) !== 0) throw new Error(`cargo build failed:\n${(out + err).trim().split("\n").slice(-25).join("\n")}`);
      const compiled = (err.match(/Compiling (ark|game|helper)[^\s]*/g) ?? []).map((s) => s.replace("Compiling ", ""));
      say(`  compiled ${compiled.length ? compiled.join(", ") : "nothing (up to date)"}`);
    });
  }
  const dll = join(relDir, "ark_payload.dll");
  if (!existsSync(dll)) throw new Error(`no ${dll}; run without --no-build`);

  const manifest = await step(leg, "sign", async () => {
    const { loadSigningKey, buildSignedManifest } = await import("../ark-render/tools/publish-client-dll.ts");
    const { priv, pub } = loadSigningKey();
    return buildSignedManifest(readFileSync(dll), plan.code, f.note, priv, pub);
  });
  // The payload resolves engine names through Win64/ark_symbols.bin when there is no PDB (Tiny).
  // A table from an older payload lacks the names newer code calls (chat and hotbar stayed off
  // on Tiny, Dec 13), so every dev build stages a fresh one, keyed to each target's exe.
  const tables = await step(leg, "symbols", async () => {
    const { exportSymbols } = await import("../ark-render/tools/symbols.ts");
    const { arkWin64Dir } = await import("../ark-render/tools/lib/env.ts");
    const pdbDir = arkWin64Dir();
    if (!existsSync(join(pdbDir, "ShooterGame.pdb"))) throw new Error(`no ShooterGame.pdb in ${pdbDir} to export ark_symbols.bin`);
    const out = join(root, "target", "dev-symbols");
    mkdirSync(out, { recursive: true });
    return new Map(plan.targets.map((t) => {
      const bin = join(out, `${t.name}.bin`);
      say(`  ${t.name}: ${exportSymbols(bin, pdbDir, join(t.dir, "ShooterGame.exe"))}`);
      return [t.dir, readFileSync(bin)];
    }));
  });
  const sha12 = manifest.sha256.slice(0, 12);
  const version = `${versionLabel(plan.code)} ${sha12}`;
  say(`  sha256 ${sha12}, ${(manifest.size / 1024 / 1024).toFixed(1)} MiB`);

  const sizeOf = (p: string) => (existsSync(p) ? statSync(p).size : 0);
  const offsets = new Map(plan.live.map((d) => [d, sizeOf(join(d, "ark-render.log"))]));
  const diagOffsets = new Map(plan.live.map((d) => [d, sizeOf(join(d, "ark-render-diag.jsonl"))]));
  const stagedAtMs = Date.now();
  await step(leg, "stage", () => {
    for (const { dir: t } of plan.targets) {
      const rigSlot = plan.rigSlots.get(t);
      const loaderFile = join(relDir, "d3d11.dll");
      if (rigSlot) assertRigStageAllowed(t, has("--loader"), { builtLoader: loaderFile });
      if (rigSlot && !existsSync(loaderFile)) {
        throw new StageMismatchError(`refusing lone payload stage into ${rigSlot}: missing matched loader ${loaderFile}`);
      }
      const pdir = join(t, "ark-payload");
      mkdirSync(pdir, { recursive: true });
      const symBytes = tables.get(t)!;
      writeAtomic(join(t, "ark_symbols.bin"), symBytes);
      recordInReceipt(t, "ark_symbols.bin", symBytes);
      copyFileSync(dll, join(pdir, `payload-v${plan.code}.dll.dev-tmp`));
      renameSync(join(pdir, `payload-v${plan.code}.dll.dev-tmp`), join(pdir, `payload-v${plan.code}.dll`));
      writeAtomic(join(pdir, `payload-v${plan.code}.manifest.json`), `${JSON.stringify(manifest)}\n`);
      // Overwriting a payload the install shipped (same version code) must keep the receipt true too.
      recordInReceipt(t, `ark-payload/payload-v${plan.code}.dll`, readFileSync(dll));
      recordInReceipt(t, `ark-payload/payload-v${plan.code}.manifest.json`, Buffer.from(`${JSON.stringify(manifest)}\n`));
      let loaderSha12: string | undefined;
      if (has("--loader")) {
        const loaderBytes = readFileSync(loaderFile);
        loaderSha12 = sha256Buffer(loaderBytes).slice(0, 12);
        writeAtomic(join(t, "d3d11.dll"), loaderBytes);
        say(`  d3d11.dll replaced in ${t}; ${recordLoaderInReceipt(t, loaderBytes)}`);
      } else if (rigSlot) {
        loaderSha12 = sha256(join(t, "d3d11.dll")).slice(0, 12); // checked equal to this build's loader above
      }
      writeAtomic(join(pdir, TRIGGER), `${plan.code}\n`);
      if (!plan.live.includes(t)) clearStaleProbe(pdir, plan.code);
      if (rigSlot && loaderSha12) {
        const symSha12 = sha256Buffer(symBytes).slice(0, 12);
        const verLabel = versionLabel(plan.code);
        stampVerifiedLeaseBuild(rigSlot, {
          buildId: `${verLabel}-${loaderSha12}-${sha12}`,
          version: verLabel,
          loaderSha12,
          payloadSha12: sha12,
          symbolsSha12: symSha12,
          stagedAt: new Date().toISOString(),
        });
      }
    }
  });

  // A running loader that differs from the built one only matters when loader sources changed.
  const builtLoader = join(relDir, "d3d11.dll");
  const loaderDiffers = plan.live.some((d) => !has("--loader") && existsSync(builtLoader) && existsSync(join(d, "d3d11.dll")) && sha256(builtLoader) !== sha256(join(d, "d3d11.dll")));
  const loaderChanged = loaderDiffers && loaderSourcesChanged(plan.tinyTag) === true;

  const rows: Row[] = [];
  for (const t of plan.targets) {
    const row = (state: Row["state"], reason: string): Row => ({ target: label(t), version, state, reason, at: elapsed() });
    const l = logs.get(t.dir);
    if (!l) {
      rows.push(row("restart-needed", `ARK not running here: ${versionLabel(plan.code)} loads at next launch`));
      continue;
    }
    if (!l.facts.watcher) {
      rows.push(row("restart-needed", "running loader has no live swap watcher (close ARK, run 'openark dev --loader')"));
      continue;
    }
    const p = await step(leg, `wait ${t.name}`, () => waitForSwap(l.log, offsets.get(t.dir) ?? 0, plan.code, sha12, f.timeoutS));
    const r = p.result;
    if (!r) {
      const crashed = crashFilesSince(t.dir, stagedAtMs);
      if (crashed.length) {
        console.log((crashReport(t.dir) ?? "(no installer CLI build for named frames)").replace(/^/gm, "    "));
        rows.push(row("failed", `CRASH during the swap: ${crashed.map((c) => join(logsDir(t.dir), c)).join(", ")}`));
      } else if (p.staged) {
        // Verified and queued: the loader swaps at the next frame (a map load or a paused game ticks none).
        rows.push(row("pending", `staged and signature-checked; swaps at the next frame (none in ${f.timeoutS}s: loading or paused?); see ${l.log}`));
      } else {
        rows.push(row("failed", `never staged in ${f.timeoutS}s: is this loader's watcher running? see ${l.log}`));
      }
      continue;
    }
    if (r.kind !== "active") {
      rows.push(row(r.kind === "skipped" ? "skipped" : "failed", `${r.kind.toUpperCase()}: ${r.why}`));
      continue;
    }
    say(`  LIVE: ${version} active in ${t.dir} (${r.same ? "same bytes already active" : `swap ${r.ms} ms, ${r.hooks} hooks`})`);
    const liveAt = elapsed();
    let settled = "";
    if (f.settleS > 0) {
      const s = await step(leg, `settle ${t.name}`, () => settle(t.dir, diagOffsets.get(t.dir) ?? 0, stagedAtMs, f.settleS));
      if (s.kind === "rollback") { rows.push(row("failed", `ROLLBACK after the swap: ${s.why}`)); continue; }
      if (s.kind === "closed") { rows.push(row("failed", "ARK closed after the swap (no crash files); see ark-render.log")); continue; }
      if (s.kind === "crash") {
        const report = crashReport(t.dir);
        console.log(report ? report.replace(/^/gm, "    ") : "    (build the installer CLI for named frames: cd installer && cargo.exe build --profile fast)");
        rows.push(row("failed", `CRASH after the swap: ${s.files.map((c) => join(logsDir(t.dir), c)).join(", ")}`));
        continue;
      }
      settled = `; no crash or rollback in ${f.settleS}s`;
    }
    // A hook that failed to attach on the running exe is what the rig's hooks-match-shipping-exe scenario catches.
    const hookFails = postSwapHookFailures(readFrom(l.log, offsets.get(t.dir) ?? 0));
    if (hookFails.length) { rows.push(row("failed", `hooks failed after the swap: ${hookFails.slice(0, 3).join(" | ")}`)); continue; }
    const restart: string[] = [];
    if (r.startupOnly) restart.push(`${r.startupOnly} startup-only renderer/allocator change(s) apply on next launch`);
    if (r.mode && l.facts.mode && r.mode !== l.facts.mode) restart.push(`payload mode ${r.mode} != boot mode ${l.facts.mode} (ark-stream.json)`);
    if (loaderChanged) restart.push(`loader sources changed since ${plan.tinyTag}: close ARK, run 'openark dev --loader'`);
    const swapped = r.same ? `already live (same bytes swapped in earlier)${settled}` : `swapped in ${r.ms} ms (${r.hooks} hooks)${settled}`;
    rows.push({ ...row(restart.length ? "restart-needed" : "live", restart.length ? `${swapped}; but ${restart.join("; ")}` : swapped), at: liveAt });
    // The hot-reload record: this exact code went live in a real game (tools/gate/real-use.ts). Only a clean tree that
    // went fully live counts: a dirty build or one that still needs a restart proves nothing about this code.
    if (!restart.length && f.settleS > 0) {
      if (clientDirty(root)) say("  no hot-reload record: uncommitted client changes (commit, then run openark dev again)");
      else {
        writeProof(proofFile(primaryCheckoutRoot(root)), { key: clientKey(root), at: new Date().toISOString(), head: f.note.replace(/^dev /, ""), version, target: label(t), reason: swapped });
        say(`  hot-reload record written (client key ${clientKey(root)})`);
      }
    }
  }
  return rows;
}

async function main() {
  const args = process.argv.slice(2);
  const has = (f: string) => args.includes(f);
  const opt = (f: string) => (args.indexOf(f) >= 0 ? args[args.indexOf(f) + 1] : undefined);
  if (has("-h") || has("--help")) {
    console.log("usage: openark dev [--dry-run] [--no-build] [--local-build] [--full] [--loader] [--tiny <dir>] [--timeout <s>] [--settle <s>]\n" +
      "                   [--server [<m1,m2>|all]] [--stage-map <Map>] [--no-client] [--jon-asked \"<his words>\"]\n" +
      "Jon's game and the live maps take only landed changes, through `openark reload` (land starts it); a worker run\n" +
      "refuses them unless Jon asked (--jon-asked). Dry runs and the accept rig's slots are always fine.");
    return;
  }
  const serverMaps = has("--server") ? (opt("--server") && !opt("--server")!.startsWith("--") ? opt("--server")! : "all") : null;
  const wantClient = !has("--no-client");
  if (!wantClient && !serverMaps) throw new Error("--no-client needs --server");
  const head = sh(["git", "rev-parse", "--short", "HEAD"]).out;
  const dirty = sh(["git", "status", "--porcelain", "--", "ark-render", "helpers", "games"]).out ? "+dirty" : "";
  const f: Flags = {
    has,
    opt,
    dryRun: has("--dry-run"),
    timeoutS: Number(opt("--timeout") ?? 30),
    settleS: Number(opt("--settle") ?? 15),
    // `openark reload` names the landed commit (`land <sha>`), so `reload audit` can tell its builds from a worker's.
    note: process.env.OPENARK_RELOAD_NOTE || `dev ${head}${dirty}`,
    pipelineRun: process.env.OPENARK_RELOAD_RUN || undefined,
    jonAsked: opt("--jon-asked"),
  };
  if (serverMaps) {
    const refused = outOfPipeline({ pipelineRun: f.pipelineRun, jonAsked: f.jonAsked, dryRun: f.dryRun, jonTargets: [`the live maps (${serverMaps})`] });
    if (refused) throw new Error(refused);
  }
  fleetEmit("dev.start", `dryRun=${f.dryRun} client=${wantClient} server=${serverMaps ?? "-"}`);
  if (f.jonAsked) say(`  Jon asked for this build in his game: "${f.jonAsked}"`);
  const failedRow = (target: string) => (e: unknown): Row[] => [{ target, version: "-", state: "failed", reason: (e as Error).message, at: elapsed() }];
  const live = await import("../ark-render/tools/vps/live.ts");
  const legs: Promise<Row[]>[] = [];
  if (wantClient) legs.push(clientLeg(f).catch(failedRow("client")));
  if (serverMaps) {
    legs.push(
      live
        .runServerLive({
          maps: serverMaps,
          stageMap: opt("--stage-map") ?? "TheIsland",
          dryRun: f.dryRun,
          note: f.note,
          step: (name, fn) => step("server", name, fn),
          say,
        })
        .then((rows) => rows.map((r) => ({ ...r, at: r.at ?? elapsed() })))
        .catch(failedRow("server")),
    );
  }
  const rows = (await Promise.all(legs)).flat();
  fleetEmit("dev.finish", `failed=${rows.filter((r) => r.state === "failed").length} elapsed=${elapsed().toFixed(1)}s`);
  say(`done in ${elapsed().toFixed(1)}s`);
  console.log(live.formatLiveTable(rows));
  if (process.env.OPENARK_DEV_ROWS) writeFileSync(process.env.OPENARK_DEV_ROWS, JSON.stringify(rows));
  if (rows.some((r) => r.state === "failed")) process.exit(1);
}

if (import.meta.main) {
  try {
    await main();
  } catch (e) {
    console.error((e as Error).message);
    process.exit(1);
  }
}

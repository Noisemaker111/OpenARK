#!/usr/bin/env bun
// openark dev: put the current ark-render source live in the running ARK (Tiny) in ~30 s.
// No release, no Update, no restart.
//
//   bun tools/openark.ts dev [--dry-run] [--no-build] [--full] [--loader] [--tiny <dir>] [--timeout <s>] [--settle <s>]
//
// Steps, each timed (also appended to target/dev-runs.jsonl):
//   plan   Tiny Win64 folder, version code = highest released code + 1 (local vX.Y.Z tags,
//          Tiny's ark-stream.json version, non-dev manifests in ark-payload/), running ARK
//   build  cargo.exe build --release -p ark-render -p ark-loader (local PC, fine while ARK runs)
//   sign   Ed25519 manifest with the PC-only key (~/.ark-render/signing-key.pem), note "dev <sha>"
//   stage  payload-v<N>.dll + manifest via tmp+rename, then swap-now.txt LAST (the trigger)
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
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, statSync, watch, writeFileSync, openSync, readSync, closeSync } from "node:fs";
import { createHash } from "node:crypto";
import { join, resolve } from "node:path";
import { versionCode, versionLabel } from "./release-version.ts";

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
  | { kind: "active"; ms: number; hooks: number; startupOnly: number; mode: string | null }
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
    if ((m = line.match(/loader: local swap REFUSED v(\d+): (.*)$/)) && Number(m[1]) === version) {
      p.result = { kind: "refused", why: m[2]! };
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

// ---------- side effects ----------

const t0 = performance.now();
const run = new Date().toISOString().replace(/[:.]/g, "-");
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(5)}s] ${s}`);

async function step<T>(name: string, fn: () => Promise<T> | T): Promise<T> {
  const start = performance.now();
  const done = (ok: boolean) => {
    const ms = Math.round(performance.now() - start);
    try {
      mkdirSync(join(root, "target"), { recursive: true });
      appendFileSync(join(root, "target", "dev-runs.jsonl"), JSON.stringify({ run, step: name, ms, ok }) + "\n");
    } catch {}
    return (ms / 1000).toFixed(1);
  };
  try {
    const r = await fn();
    say(`${name} ${done(true)}s`);
    return r;
  } catch (e) {
    console.error(`${name} FAILED after ${done(false)}s: ${(e as Error).message}`);
    process.exit(1);
  }
}

function sh(cmd: string[], cwd = root): { code: number; out: string } {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  return { code: p.exitCode ?? 1, out: (p.stdout.toString() + p.stderr.toString()).trim() };
}

const sha256 = (path: string) => createHash("sha256").update(readFileSync(path)).digest("hex");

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

function writeAtomic(dst: string, data: Buffer | string) {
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

async function waitForSwap(log: string, offset: number, version: number, sha12: string, timeoutS: number): Promise<SwapProgress> {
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

async function main() {
  const args = process.argv.slice(2);
  const has = (f: string) => args.includes(f);
  const opt = (f: string) => (args.indexOf(f) >= 0 ? args[args.indexOf(f) + 1] : undefined);
  if (has("-h") || has("--help")) {
    console.log("usage: openark dev [--dry-run] [--no-build] [--full] [--loader] [--tiny <dir>] [--timeout <s>] [--settle <s>]");
    return;
  }
  const dryRun = has("--dry-run");
  const timeoutS = Number(opt("--timeout") ?? 30);
  const settleS = Number(opt("--settle") ?? 15);

  const plan = await step("plan", () => {
    if (process.platform !== "win32") throw new Error("run on the Windows PC (local cargo.exe build and the game folder)");
    const win64 = tinyWin64(opt("--tiny"));
    if (!existsSync(join(win64, "ShooterGame.exe"))) throw new Error(`no Tiny ShooterGame.exe in ${win64} (pass --tiny <dir>)`);
    const targets = [win64, ...(has("--full") ? [fullWin64()] : [])];
    let tinyTag: string | null = null;
    try {
      tinyTag = (JSON.parse(readFileSync(join(win64, "ark-stream.json"), "utf8")) as { version?: string }).version ?? null;
    } catch {}
    const tags = sh(["git", "tag", "--list", "v*"]).out.split(/\s+/).filter(Boolean);
    const released = releasedCode([...tags, ...(tinyTag ? [tinyTag] : [])], targets.flatMap((t) => manifestsIn(join(t, "ark-payload"))));
    if (!released) throw new Error("no released version found (no vX.Y.Z tags or installed manifests)");
    const code = released + 1;
    const head = sh(["git", "rev-parse", "--short", "HEAD"]).out;
    const dirty = sh(["git", "status", "--porcelain", "--", "ark-render", "helpers", "games"]).out ? "+dirty" : "";
    const running = runningArk();
    const live = targets.filter((t) => running.includes(join(t, "ShooterGame.exe").toLowerCase()));
    say(`target ${targets.join(" + ")}`);
    say(`code ${code} (${versionLabel(code)}; released ${versionLabel(released)}), source ${head}${dirty}`);
    say(running.length ? `ARK running: ${live.length ? "live swap" : "other folder; files go live at next launch"}` : "ARK closed: files go live at next launch");
    return { win64, targets, live, tinyTag, code, note: `dev ${head}${dirty}` };
  });

  if (has("--loader") && plan.live.length) {
    console.error("--loader needs ARK closed (d3d11.dll is loaded). Close it, then rerun.");
    process.exit(1);
  }
  const logs = plan.live.map((t) => {
    const log = join(t, "ark-render.log");
    const facts = bootFacts(readFrom(log, -1));
    return { dir: t, log, facts };
  });
  for (const l of logs) {
    if (!l.facts.watcher) say(`restart needed: the running loader in ${l.dir} has no live swap watcher (close ARK, run 'openark dev --loader')`);
  }
  if (dryRun) {
    const key = existsSync(join(process.env.USERPROFILE ?? "", ".ark-render", "signing-key.pem"));
    say(`dry run: would build, sign ${versionLabel(plan.code)} (code ${plan.code}, note "${plan.note}"), stage into ${plan.targets.length} folder(s)${has("--loader") ? " + d3d11.dll" : ""}; signing key ${key ? "present" : "MISSING"}`);
    return;
  }

  const ark = join(root, "ark-render");
  const relDir = join(root, "target", "release");
  if (!has("--no-build")) {
    await step("build", async () => {
      const p = Bun.spawn(["cargo.exe", "build", "--release", "-p", "ark-render", "-p", "ark-loader", "--color", "never"], { cwd: ark, stdout: "pipe", stderr: "pipe" });
      const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
      if ((await p.exited) !== 0) throw new Error(`cargo build failed:\n${(out + err).trim().split("\n").slice(-25).join("\n")}`);
      const compiled = (err.match(/Compiling (ark|game|helper)[^\s]*/g) ?? []).map((s) => s.replace("Compiling ", ""));
      say(`  compiled ${compiled.length ? compiled.join(", ") : "nothing (up to date)"}`);
    });
  }
  const dll = join(relDir, "ark_payload.dll");
  if (!existsSync(dll)) throw new Error(`no ${dll}; run without --no-build`);

  const manifest = await step("sign", async () => {
    const { loadSigningKey, buildSignedManifest } = await import("../ark-render/tools/publish-client-dll.ts");
    const { priv, pub } = loadSigningKey();
    return buildSignedManifest(readFileSync(dll), plan.code, plan.note, priv, pub);
  });
  const sha12 = manifest.sha256.slice(0, 12);
  say(`  sha256 ${sha12}, ${(manifest.size / 1024 / 1024).toFixed(1)} MiB`);

  const offsets = new Map(logs.map((l) => [l.dir, existsSync(l.log) ? statSync(l.log).size : 0]));
  const diagOffsets = new Map(logs.map((l) => {
    const d = join(l.dir, "ark-render-diag.jsonl");
    return [l.dir, existsSync(d) ? statSync(d).size : 0];
  }));
  const stagedAtMs = Date.now();
  await step("stage", () => {
    for (const t of plan.targets) {
      const pdir = join(t, "ark-payload");
      mkdirSync(pdir, { recursive: true });
      copyFileSync(dll, join(pdir, `payload-v${plan.code}.dll.dev-tmp`));
      renameSync(join(pdir, `payload-v${plan.code}.dll.dev-tmp`), join(pdir, `payload-v${plan.code}.dll`));
      writeAtomic(join(pdir, `payload-v${plan.code}.manifest.json`), `${JSON.stringify(manifest)}\n`);
      if (has("--loader")) {
        writeAtomic(join(t, "d3d11.dll"), readFileSync(join(relDir, "d3d11.dll")));
        say(`  d3d11.dll replaced in ${t} (OpenARK shows it as modified until the next Update/Repair)`);
      }
      writeAtomic(join(pdir, TRIGGER), `${plan.code}\n`);
    }
  });

  // Restart-needed checks that do not depend on the swap itself.
  const builtLoader = join(relDir, "d3d11.dll");
  const installedLoader = join(plan.win64, "d3d11.dll");
  if (!has("--loader") && existsSync(builtLoader) && existsSync(installedLoader) && sha256(builtLoader) !== sha256(installedLoader)) {
    if (loaderSourcesChanged(plan.tinyTag)) say(`restart needed: loader sources changed since ${plan.tinyTag}; close ARK, run 'openark dev --loader'`);
  }

  let failed = false;
  for (const l of logs) {
    if (!l.facts.watcher) continue;
    const p = await step("wait", () => waitForSwap(l.log, offsets.get(l.dir) ?? 0, plan.code, sha12, timeoutS));
    const r = p.result;
    if (!r) {
      failed = true;
      const crashed = crashFilesSince(l.dir, stagedAtMs);
      if (crashed.length) {
        say(`CRASH during the swap: ${crashed.map((f) => join(logsDir(l.dir), f)).join(", ")}`);
        console.log((crashReport(l.dir) ?? "(no installer CLI build for named frames)").replace(/^/gm, "    "));
        continue;
      }
      say(`no result after ${timeoutS}s (${p.staged ? "staged, never swapped: is the game ticking?" : "never staged: is this loader's watcher running?"}); see ${l.log}`);
    } else if (r.kind === "active") {
      say(`LIVE: ${versionLabel(plan.code)} sha ${sha12} active in ${l.dir} (swap ${r.ms} ms, ${r.hooks} hooks)`);
      if (r.startupOnly) say(`restart needed: ${r.startupOnly} startup-only renderer/allocator change(s) apply on next launch`);
      if (r.mode && l.facts.mode && r.mode !== l.facts.mode) say(`restart needed: payload mode ${r.mode} != boot mode ${l.facts.mode} (ark-stream.json)`);
      if (settleS > 0) {
        const s = await step("settle", () => settle(l.dir, diagOffsets.get(l.dir) ?? 0, stagedAtMs, settleS));
        if (s.kind === "ok") say(`settled: no crash or rollback in ${settleS}s`);
        else {
          failed = true;
          if (s.kind === "rollback") say(`ROLLBACK after the swap: ${s.why}`);
          if (s.kind === "closed") say("ARK closed after the swap (no crash files); see ark-render.log");
          if (s.kind === "crash") {
            say(`CRASH after the swap: ${s.files.map((f) => join(logsDir(l.dir), f)).join(", ")}`);
            const report = crashReport(l.dir);
            console.log(report ? report.replace(/^/gm, "    ") : "    (build the installer CLI for named frames: cd installer && cargo.exe build --profile fast)");
          }
        }
      }
    } else {
      failed = r.kind !== "skipped";
      say(`${r.kind.toUpperCase()}: ${r.why}`);
    }
  }
  say(`done in ${((performance.now() - t0) / 1000).toFixed(1)}s${logs.length ? "" : `; ${versionLabel(plan.code)} goes live at next launch`}`);
  if (failed) process.exit(1);
}

if (import.meta.main) {
  try {
    await main();
  } catch (e) {
    console.error((e as Error).message);
    process.exit(1);
  }
}

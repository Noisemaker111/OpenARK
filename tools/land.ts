#!/usr/bin/env bun
// Land local main commits on GitHub main as plain commits, behind one gate.
//
//   bun tools/openark.ts land
//
// The one gate runs every proof the change needs at the same time, then pushes main (fast-forward):
//   check     tools/check.ts on this PC (skipped when the same tree already passed here)
//   linux     `openark vps test <crate>` for the Linux-only crates (test-os linux) the commits touch
//   accept    `accept run`: rig scenarios not PROVEN on these files (rig slots run beside Jon's game)
//   parity    never run here (it took a median 592 s of every land, Dec 14): the record for the code being landed
//             must already exist (tools/parity/records/; a worker's `openark ready` runs it when its change needs
//             one), else land stops in its first second and names the command
// app-release then only reads the receipts these wrote (tools/accept/gate.ts), so a release adds no gate time.
// Jon, Dec 14: "one gate", no PRs ("they are bloated ... these should be commits"). The GitHub ruleset
// keeps main fast-forward only; CI still runs tools/check.ts on every push.
// Each stage writes a start and an end line to target/land-runs.jsonl and the land one result line, so a land's
// state is read, never guessed (tools/land-lock.ts runState); each proof's full output goes to target/land/<name>.log.
// target/land.lock makes a second land in the same checkout refuse at once.
import { appendFileSync, createWriteStream, existsSync, mkdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { acceptGate } from "./accept/gate.ts";
import { passFor, contentTree } from "./gate/pass.ts";
import { gateOs } from "./gate/plan.ts";
import { type LandEvent, releaseLock, takeLock } from "./land-lock.ts";
import { parityGate } from "./parity/gate.ts";

const root = resolve(import.meta.dir, "..");
const args = process.argv.slice(2);
if (args.includes("-h") || args.includes("--help")) {
  console.log("usage: openark land   (runs the one gate, then pushes local main to origin/main as plain commits)");
  process.exit(0);
}

const run = new Date().toISOString().replace(/[:.]/g, "-");
const ledger = join(root, "target", "land-runs.jsonl");
const logDir = join(root, "target", "land");
mkdirSync(logDir, { recursive: true });
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);
const event = (e: LandEvent) => appendFileSync(ledger, JSON.stringify(e) + "\n");

const lockFile = join(root, "target", "land.lock");
const lock = takeLock(lockFile, { pid: process.pid, run, at: new Date().toISOString() });
if (!lock.ok) {
  console.error(`openark land: ${lock.why}\nWait for it: its last line in target/land-runs.jsonl is {"event":"result"} when it ends.`);
  process.exit(1);
}
let resultWritten = false;
function result(ok: boolean, why?: string) {
  if (resultWritten) return;
  resultWritten = true;
  event({ run, stage: "land", event: "result", at: new Date().toISOString(), ms: Math.round(performance.now() - t0), ok, ...(why ? { why: why.slice(0, 300) } : {}) });
}
process.on("exit", (code) => {
  result(code === 0, code === 0 ? undefined : `exit ${code}`);
  releaseLock(lockFile);
});
for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => process.exit(130));
console.log(`land run ${run} (pid ${process.pid}); stages: target/land-runs.jsonl`);
const bun = process.execPath;

function sh(cmd: string[]): string {
  const p = Bun.spawnSync(cmd, { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${(p.stdout.toString() + p.stderr.toString()).trim().slice(-1500)}`);
  }
  return p.stdout.toString().trim();
}

function begin(stage: string): number {
  event({ run, stage, event: "start", at: new Date().toISOString(), pid: process.pid });
  return performance.now();
}

function record(stage: string, start: number, ok: boolean): string {
  const ms = Math.round(performance.now() - start);
  event({ run, stage, event: "end", at: new Date().toISOString(), ms, ok });
  return (ms / 1000).toFixed(1);
}

/** Runs one proof with its output in target/land/<name>.log; resolves to an error text or null. */
const running = new Set<string>();
async function proof(name: string, cmd: string[], env: Record<string, string> = {}): Promise<string | null> {
  running.add(name);
  try {
    return await proofRun(name, cmd, env);
  } finally {
    running.delete(name);
  }
}

async function proofRun(name: string, cmd: string[], env: Record<string, string> = {}): Promise<string | null> {
  const start = begin(name);
  const log = join(logDir, `${name}.log`);
  const out = createWriteStream(log);
  say(`   ${name}: ${cmd.slice(cmd[0] === bun ? 1 : 0).join(" ")}`);
  const p = Bun.spawn(cmd, { cwd: root, stdout: "pipe", stderr: "pipe", env: { ...process.env, ...env } });
  const pump = async (s: ReadableStream<Uint8Array>) => {
    for await (const chunk of s) out.write(chunk);
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  out.end();
  const secs = record(name, start, code === 0);
  if (code === 0) {
    say(`   ${name} ok in ${secs}s`);
    return null;
  }
  const tail = readFileSync(log, "utf8").trim().split("\n").slice(-15).join("\n");
  const still = [...running].filter((n) => n !== name);
  say(`   ${name} FAILED in ${secs}s (${log})${still.length ? `; nothing will be pushed, waiting for ${still.join(", ")} so their records are kept` : ""}`);
  return `${name} (exit ${code}, ${log}):\n${tail}`;
}

function fail(msg: string): never {
  console.error(`\n${msg}`);
  result(false, msg.split("\n")[0]);
  process.exit(1);
}

/** Parity records are files under tools/parity/records/ (one per run, so they never conflict). */
const PARITY_RECORDS = "tools/parity/records/";
const prepStart = begin("prepare");
let changed: string[];
try {
  if (sh(["git", "branch", "--show-current"]) !== "main") throw new Error("run from main");
  // A parity record from a run outside land is fine to carry; anything else must be committed first.
  const dirty = sh(["git", "status", "--porcelain", "--untracked-files=all"]).split("\n").filter((l) => l && !l.slice(3).startsWith(PARITY_RECORDS));
  if (dirty.length) throw new Error(`commit or stash changes first:\n${dirty.join("\n")}`);
  sh(["git", "fetch", "-q", "origin", "main"]);
  const [ahead, behind] = sh(["git", "rev-list", "--left-right", "--count", "main...origin/main"]).split(/\s+/).map(Number);
  if (!ahead) throw new Error("nothing to land: main equals origin/main");
  if (behind) throw new Error(`origin/main has ${behind} new commit(s); run: git rebase origin/main`);
  changed = sh(["git", "diff", "--name-only", "origin/main..main"]).split("\n").filter(Boolean);
  say(`landing ${ahead} commit(s), ${changed.length} file(s):\n${sh(["git", "log", "--format=  %h %s", "origin/main..main"])}`);
  record("prepare", prepStart, true);
} catch (e) {
  record("prepare", prepStart, false);
  fail(`prepare FAILED: ${(e as Error).message}`);
}

/** Linux-only crates (Cargo.toml says test-os = ["linux"]); the Windows check skips them, so the box runs them. */
function linuxCrates(): { name: string; dir: string }[] {
  const crates = join(root, "ark-render", "crates");
  const out: { name: string; dir: string }[] = [];
  for (const name of Bun.spawnSync(["git", "ls-files", "ark-render/crates/*/Cargo.toml"], { cwd: root }).stdout.toString().split("\n").filter(Boolean)) {
    const toml = readFileSync(join(root, name), "utf8");
    if (/test-os\s*=\s*\[\s*"linux"\s*\]/.test(toml)) {
      const dir = name.replace(/\/Cargo\.toml$/, "");
      out.push({ name: /^name\s*=\s*"([^"]+)"/m.exec(toml)?.[1] ?? dir.split("/").pop()!, dir });
    }
  }
  return existsSync(crates) ? out : [];
}

// Shared code the Linux crates build from: a change there needs them tested too.
const SHARED = ["helpers/", "games/", "Cargo.lock", "ark-render/Cargo.lock", "ark-render/Cargo.toml", "rust-toolchain"];
const linux = linuxCrates().filter((c) => changed.some((f) => f.startsWith(`${c.dir}/`) || SHARED.some((s) => f.startsWith(s))));
const parity = parityGate(true);
const rerun = [...new Set(parity.rerun)];
if (rerun.length) {
  fail(
    `parity FAILED: no passing record for the code being landed:\n${parity.errors.map((e) => `  ${e}`).join("\n")}\n` +
      `Land never runs parity (~10 min). Run it, then land again (the record file lands with this push):\n  bun tools/openark.ts parity run ${rerun.join(" ")}`,
  );
}
let acceptOpen = false;
try {
  acceptGate();
} catch {
  acceptOpen = true;
}

const proofs: Promise<string | null>[] = [];
say("── gate");
if (process.platform === "win32") {
  const reused = passFor(root, contentTree(root), gateOs());
  if (reused) say(`   check: this tree already passed at ${reused.at} (${reused.wallS}s); not run again`);
  else {
    say("   check: no pass recorded for this exact tree (a worker's `openark ready` records one; fast-forward main to its SHA to reuse it)");
    proofs.push(proof("check", [bun, "tools/check.ts"]));
  }
}
// One `vps test` for all of them: they share the box's workspace and its build lock.
if (linux.length) proofs.push(proof("linux", [bun, "tools/openark.ts", "vps", "test", ...linux.map((c) => c.name)]));
if (acceptOpen) proofs.push(proof("accept", ["accept", "run", "--repo", root]));
const failures = (await Promise.all(proofs)).filter((x): x is string => x !== null);
if (failures.length) fail(`gate FAILED; nothing pushed:\n\n${failures.join("\n\n")}`);

// The parity record is tracked (tools/parity/records/): it lands with the code it proved, or a
// later reset of main drops it and app-release finds the record missing (Dec 14, chain5).
if (sh(["git", "status", "--porcelain", "--untracked-files=all", "--", PARITY_RECORDS])) {
  sh(["git", "add", "--", PARITY_RECORDS]);
  sh(["git", "commit", "-q", "-m", "Parity record: run outside land", "--", PARITY_RECORDS]);
  say("   committed the parity record");
}

// Every receipt app-release reads must now be green.
try {
  acceptGate();
} catch (e) {
  fail(`gate FAILED after its proofs ran; nothing pushed:\n${(e as Error).message}`);
}

const pushStart = begin("push");
try {
  sh(["git", "push", "-q", "origin", "main:main"]);
  sh(["git", "fetch", "-q", "origin", "main"]);
  if (sh(["git", "rev-parse", "main"]) !== sh(["git", "rev-parse", "origin/main"])) throw new Error("origin/main is not local main after the push");
  say(`   push done in ${record("push", pushStart, true)}s`);
} catch (e) {
  record("push", pushStart, false);
  fail(`push FAILED: ${(e as Error).message}`);
}
say(`landed ${sh(["git", "log", "-1", "--format=%h %s"])}`);

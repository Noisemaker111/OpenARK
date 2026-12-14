#!/usr/bin/env bun
// Land local main commits on GitHub main as plain commits, behind one gate.
//
//   bun tools/openark.ts land
//
// The one gate runs every proof the change needs at the same time, then pushes main (fast-forward):
//   check     tools/check.ts on this PC (skipped when the same tree already passed here)
//   linux     `openark vps test <crate>` for the Linux-only crates (test-os linux) the commits touch
//   accept    `accept run`: rig scenarios not PROVEN on these files (rig slots run beside Jon's game)
//   parity    `openark parity run <case>` for every perf default whose record is missing or stale
// app-release then only reads the receipts these wrote (tools/accept/gate.ts), so a release adds no gate time.
// Jon, Dec 14: "one gate", no PRs ("they are bloated ... these should be commits"). The GitHub ruleset
// keeps main fast-forward only; CI still runs tools/check.ts on every push.
// Each stage is timed into target/land-runs.jsonl; each proof's full output goes to target/land/<name>.log.
import { appendFileSync, createWriteStream, existsSync, mkdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { acceptGate } from "./accept/gate.ts";
import { passFor, contentTree } from "./gate/pass.ts";
import { gateOs } from "./gate/plan.ts";
import { PARITY_PENDING_ENV, parityGate } from "./parity/gate.ts";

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
const bun = process.execPath;

function sh(cmd: string[]): string {
  const p = Bun.spawnSync(cmd, { cwd: root, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) {
    throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${(p.stdout.toString() + p.stderr.toString()).trim().slice(-1500)}`);
  }
  return p.stdout.toString().trim();
}

function record(stage: string, start: number, ok: boolean): string {
  const ms = Math.round(performance.now() - start);
  appendFileSync(ledger, JSON.stringify({ run, stage, ms, ok }) + "\n");
  return (ms / 1000).toFixed(1);
}

/** Runs one proof with its output in target/land/<name>.log; resolves to an error text or null. */
async function proof(name: string, cmd: string[], env: Record<string, string> = {}): Promise<string | null> {
  const start = performance.now();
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
  say(`   ${name} FAILED in ${secs}s (${log})`);
  return `${name} (exit ${code}, ${log}):\n${tail}`;
}

function fail(msg: string): never {
  console.error(`\n${msg}`);
  process.exit(1);
}

const prepStart = performance.now();
let changed: string[];
try {
  if (sh(["git", "branch", "--show-current"]) !== "main") throw new Error("run from main");
  // A parity record from a run outside land is fine to carry; anything else must be committed first.
  const dirty = sh(["git", "status", "--porcelain"]).split("\n").filter((l) => l && !l.endsWith("tools/parity/ledger.json"));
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
let acceptOpen = false;
try {
  acceptGate();
} catch {
  acceptOpen = true;
}

const rerun = [...new Set(parity.rerun)];
const proofs: Promise<string | null>[] = [];
say("── gate");
if (process.platform === "win32") {
  const reused = passFor(root, contentTree(root), gateOs());
  if (reused) say(`   check: this tree already passed at ${reused.at} (${reused.wallS}s); not run again`);
  else proofs.push(proof("check", [bun, "tools/check.ts"], { [PARITY_PENDING_ENV]: rerun.join(",") }));
}
// One `vps test` for all of them: they share the box's workspace and its build lock.
if (linux.length) proofs.push(proof("linux", [bun, "tools/openark.ts", "vps", "test", ...linux.map((c) => c.name)]));
if (acceptOpen) proofs.push(proof("accept", ["accept", "run", "--repo", root]));
if (rerun.length) proofs.push(proof("parity", [bun, "tools/openark.ts", "parity", "run", ...rerun]));
const failures = (await Promise.all(proofs)).filter((x): x is string => x !== null);
if (failures.length) fail(`gate FAILED; nothing pushed:\n\n${failures.join("\n\n")}`);

// The parity record is tracked (tools/parity/ledger.json): it lands with the code it proved, or a
// later reset of main drops it and app-release finds the record missing (Dec 14, chain5).
if (sh(["git", "status", "--porcelain", "tools/parity/ledger.json"])) {
  sh(["git", "commit", "-q", "-m", `Parity record: ${rerun.join(", ") || "run outside land"}`, "--", "tools/parity/ledger.json"]);
  say(`   committed the parity record (${rerun.join(", ")})`);
}

// Every receipt app-release reads must now be green.
try {
  acceptGate();
} catch (e) {
  fail(`gate FAILED after its proofs ran; nothing pushed:\n${(e as Error).message}`);
}

const pushStart = performance.now();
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

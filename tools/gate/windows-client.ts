#!/usr/bin/env bun
// gate/windows-client.ts — the Windows client compile: the payload (phone, wheel, map, pings, HUD), its d3d11 loader and
// the installer build only for Windows, so the door's Linux runner skipped them and a reload was their first compile,
// inside Jon's game (Dec 21). This checks them for x86_64-pc-windows-msvc on a Linux door runner (rustc's own Windows
// target; `cargo check` links nothing, so no MSVC or Windows SDK is needed) before a change lands and before any reload.
//
//   bun tools/gate/windows-client.ts run [-p <crate>]...   on a runner (door.json tests stage): when the change reaches a Windows
//                                                           client crate, check all of them and write this tree's proof
//   openark client-compile key [<rev>]                    the client tree key of <rev> (default HEAD)
//   openark client-compile verify [<rev>]                 exit 0 when that tree passed (this PC's proofs, then each runner's)
//   openark client-compile ensure [<rev>]                 verify, else compile <rev> on a door runner now (it must be on
//                                                          origin); exit 1 when it fails or no runner could run it
//   openark client-compile provision                      the pinned ShooterGame.pdb and the Windows target on every runner,
//                                                          then warm every door slot at origin/main there: the Windows check
//                                                          above plus the Linux door stages' own compiles (cargo check and
//                                                          cargo test --no-run per workspace, sccache on, into the slot's
//                                                          {shared} target), so no slot's first door pays a cold build
//
// One cargo target dir per checkout (door's per-slot {cache}, never its {shared}): cargo decides freshness by file mtimes
// and keys path crates the same in every checkout of the repo, so with one target dir across slots a compile in one slot
// made another slot's older files look fresh, and the check reused code that was not the change's (seen Dec 21: a slot
// "failed" on artifacts from another slot's older ark-ui; the same mix can pass a change that does not compile).
//
// A proof is keyed by the client tree (clientCompileKey: every file the Windows crates build from), not by the commit, so
// a server-only landing keeps the proof of the tree it did not touch. Every machine keeps its proofs in
// ~/.cache/OpenARK/client-compile/<key>.json. Runners are the door's (~/.door/config.json `runners`), never this PC.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir, hostname } from "node:os";
import path from "node:path";

const root = path.resolve(import.meta.dir, "../..");

export interface ClientCrate { name: string; dir: string; workspace: string }
export interface Spec { target: string; pdbSha256: string; crates: ClientCrate[] }

export const SPEC_FILE = "tools/gate/windows-client.json";
/** The spec beside this script (a runner compiling an older tree gets this script and its spec shipped with it). */
export const loadSpec = (text = readFileSync(path.join(import.meta.dir, "windows-client.json"), "utf8")): Spec => JSON.parse(text) as Spec;

/** Files every Windows client build reads besides the crates' own sources. */
export const FIXED_INPUTS = ["rust-toolchain.toml", ".cargo/config.toml", SPEC_FILE, "tools/gate/windows-client.ts"];

// ---------- the client tree ----------

const posix = (p: string) => path.posix.normalize(p.replace(/\\/g, "/")).replace(/\/$/, "");

/** Path dependencies of one Cargo.toml (every dependency table, target-specific ones too), repo-relative. */
export function pathDeps(dir: string, toml: string): string[] {
  const m = Bun.TOML.parse(toml) as Record<string, unknown>;
  const tables: unknown[] = [m.dependencies, m["dev-dependencies"], m["build-dependencies"]];
  for (const t of Object.values((m.target ?? {}) as Record<string, Record<string, unknown>>)) {
    tables.push(t.dependencies, t["dev-dependencies"], t["build-dependencies"]);
  }
  const out: string[] = [];
  for (const t of tables) {
    for (const d of Object.values((t ?? {}) as Record<string, unknown>)) {
      const p = typeof d === "object" && d ? (d as { path?: unknown }).path : undefined;
      if (typeof p === "string") out.push(posix(path.posix.join(dir, p)));
    }
  }
  return out;
}

/**
 * Every repo path the Windows client crates build from at a revision: each crate dir and the path dependencies it reaches
 * (read from that revision's Cargo.toml files), each workspace's Cargo.toml and Cargo.lock, and FIXED_INPUTS. `read`
 * returns a file's text at the revision, or null.
 */
export function compileInputs(spec: Spec, read: (file: string) => string | null): string[] {
  const dirs = new Set<string>();
  const queue = spec.crates.map((c) => posix(c.dir));
  while (queue.length) {
    const d = queue.shift()!;
    if (dirs.has(d)) continue;
    dirs.add(d);
    const toml = read(`${d}/Cargo.toml`);
    if (toml) queue.push(...pathDeps(d, toml));
  }
  const files = new Set<string>(FIXED_INPUTS);
  for (const c of spec.crates) for (const f of ["Cargo.toml", "Cargo.lock"]) files.add(`${posix(c.workspace)}/${f}`);
  return [...dirs, ...files].sort();
}

function git(args: string[], cwd = root): { code: number; out: string; err: string } {
  const p = spawnSync("git", args, { cwd, encoding: "utf8", maxBuffer: 256 << 20 });
  return { code: p.status ?? 1, out: p.stdout ?? "", err: p.stderr ?? "" };
}

/** The full sha of `rev`. */
export function resolveRev(rev: string, cwd = root): string {
  const r = git(["rev-parse", "--verify", `${rev}^{commit}`], cwd);
  if (r.code !== 0) throw new Error(`no commit ${rev}: ${r.err.trim()}`);
  return r.out.trim();
}

/** The client tree key of `rev`: sha-256 of `git ls-tree -r` over its compileInputs (first 20 hex). */
export function clientCompileKey(rev: string, cwd = root, spec = loadSpec()): string {
  const show = (f: string) => {
    const r = git(["show", `${rev}:${f}`], cwd);
    return r.code === 0 ? r.out : null;
  };
  const ls = git(["ls-tree", "-r", rev, "--", ...compileInputs(spec, show)], cwd);
  if (ls.code !== 0) throw new Error(`git ls-tree ${rev}: ${ls.err.trim()}`);
  return createHash("sha256").update(ls.out).digest("hex").slice(0, 20);
}

/** Per-workspace client tree key: sha-256 of `git ls-tree -r` over just one workspace's Windows client crates. */
export function workspaceCompileKey(rev: string, ws: string, cwd = root, spec = loadSpec()): string {
  const wsCrates = spec.crates.filter((c) => c.workspace === ws);
  const wsSpec: Spec = { ...spec, crates: wsCrates };
  const show = (f: string) => {
    const r = git(["show", `${rev}:${f}`], cwd);
    return r.code === 0 ? r.out : null;
  };
  const ls = git(["ls-tree", "-r", rev, "--", ...compileInputs(wsSpec, show)], cwd);
  if (ls.code !== 0) throw new Error(`git ls-tree ${rev} (${ws}): ${ls.err.trim()}`);
  return createHash("sha256").update(ls.out).digest("hex").slice(0, 20);
}

// ---------- proofs ----------

export interface Proof { key: string; sha: string; ok: true; at: string; host: string; ms: number; target: string; crates: string[] }

export const proofDir = (home = homedir()) => path.join(home, ".cache", "OpenARK", "client-compile");

export function readProof(key: string, dir = proofDir()): Proof | null {
  try {
    const p = JSON.parse(readFileSync(path.join(dir, `${key}.json`), "utf8")) as Proof;
    return p.key === key && p.ok === true ? p : null;
  } catch {
    return null;
  }
}

export function writeProof(p: Proof, dir = proofDir()) {
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, `${p.key}.json`), `${JSON.stringify(p)}\n`);
}

/** The line `run` ends with on success; the PC reads the proof from it. */
export const PROOF_LINE = "CLIENT-COMPILE-PROOF ";
export const parseProofLine = (out: string): Proof | null => {
  const line = out.split(/\r?\n/).reverse().find((l) => l.startsWith(PROOF_LINE));
  try {
    return line ? (JSON.parse(line.slice(PROOF_LINE.length)) as Proof) : null;
  } catch {
    return null;
  }
};

// ---------- run (on a runner) ----------

/** The `-p` crate names door passes (`{crates}`: owners of the change plus their dependents). */
export const cratesFromArgs = (args: string[]) => args.flatMap((a, i) => (args[i - 1] === "-p" ? [a] : a.startsWith("-p") && a.length > 2 ? [a.slice(2)] : []));

/**
 * The cargo commands that check Windows client crates: one per workspace, each with its own target dir.
 * When `onlyCrates` is non-empty (door's per-workspace `{crates}` fanout), only workspaces matching
 * `onlyCrates` are returned so parallel door entries (`ark-render` + `installer`) never fight over
 * the same `CARGO_TARGET_DIR` lock or compile each other twice.
 */
export function checkCommands(spec: Spec, targetBase: string, onlyCrates: string[] = []): { ws: string; crates: string[]; argv: string[]; targetDir: string }[] {
  const byWs = new Map<string, string[]>();
  for (const c of spec.crates) byWs.set(c.workspace, [...(byWs.get(c.workspace) ?? []), c.name]);
  const filter = onlyCrates.length ? new Set(onlyCrates) : null;
  return [...byWs]
    .map(([ws, names], i) => ({
      ws,
      crates: names,
      targetDir: i === 0 ? targetBase : `${targetBase}-${ws.replace(/[^\w.-]/g, "-")}`,
      argv: ["cargo", "check", "--manifest-path", `${ws}/Cargo.toml`, "--target", spec.target, ...names.flatMap((n) => ["-p", n]), "--all-targets", "--color", "never"],
    }))
    .filter((entry) => !filter || entry.crates.some((n) => filter.has(n)));
}

/**
 * Condense rustc/cargo diagnostics so every error (not just the last 80 lines) surfaces in one run,
 * eliminating one-error-at-a-time door retries.
 */
export function formatCargoErrors(text: string, maxLines = 120): string {
  const lines = text.trim().split(/\r?\n/).filter((l) => !/^\s*(Compiling|Checking|Fresh|Blocking|Finished|Updating|Downloading|Downloaded)\b/.test(l));
  if (lines.length <= maxLines) return lines.join("\n");
  // Keep every error/warning header + its primary location line (`-->`) + snippet line so nothing is dropped.
  const compact: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i]!;
    if (/^(error(?:\[E\d+\])?:|warning:)/.test(l)) {
      compact.push(l);
      if (lines[i + 1]?.trimStart().startsWith("-->")) compact.push(lines[i + 1]!);
      if (lines[i + 3] && /^\s*\d+\s*\|/.test(lines[i + 3]!)) compact.push(lines[i + 3]!);
    }
  }
  if (compact.length > 0 && compact.length <= maxLines) return compact.join("\n");
  return [...compact.slice(0, maxLines - 1), `... (${lines.length} total diagnostic lines; fix the errors above first)`].join("\n");
}

/** Runs on a Linux runner: checks affected Windows client crates of the tree at HEAD, writes and prints the proof. */
async function run(args: string[]): Promise<number> {
  const spec = loadSpec();
  const given = cratesFromArgs(args);
  if (given.length && !given.some((n) => spec.crates.some((c) => c.name === n))) {
    console.log(`windows client compile: the change reaches no Windows client crate (${given.join(", ")})`);
    return 0;
  }
  const inputs = process.env.COMPUTE_INPUTS || path.join(homedir(), ".cache", "compute-pool", "inputs-v1");
  const pdb = path.join(inputs, spec.pdbSha256);
  if (!existsSync(pdb)) {
    console.log(`windows client compile: this runner has no ShooterGame.pdb ${spec.pdbSha256.slice(0, 12)} at ${pdb}; run \`openark client-compile provision --pdb-only\` on the PC`);
    return 1;
  }
  // The checkout being checked is the one run from (door: a workspace dir of the slot; ensure: the runner's clone).
  const top = git(["rev-parse", "--show-toplevel"], process.cwd()).out.trim() || root;
  const sha = resolveRev("HEAD", top);
  const key = clientCompileKey("HEAD", top, spec);
  const base = process.env.CARGO_TARGET_DIR || path.join(homedir(), ".cache", "OpenARK", "client", "target-win");
  const t0 = Date.now();
  const allCmds = checkCommands(spec, base);
  const cmds = checkCommands(spec, base, given);
  const results = await Promise.all(
    cmds.map(async (c) => {
      const p = Bun.spawn(c.argv, {
        cwd: top,
        stdout: "pipe",
        stderr: "pipe",
        env: { ...process.env, ARK_PDB_SHA256: spec.pdbSha256, COMPUTE_INPUTS: inputs, CARGO_TARGET_DIR: c.targetDir },
      });
      const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
      return { c, code: await p.exited, text: out + err, ms: Date.now() - t0 };
    }),
  );
  const ms = Date.now() - t0;
  for (const r of results) {
    console.log(`$ ${r.c.argv.join(" ")}  (${(r.ms / 1000).toFixed(1)} s, exit ${r.code})`);
    if (r.code !== 0) console.log(formatCargoErrors(r.text));
  }
  const bad = results.filter((r) => r.code !== 0);
  if (bad.length) {
    console.log(`windows client compile FAILED at ${sha.slice(0, 10)} (${bad.map((r) => r.c.ws).join(", ")}) in ${(ms / 1000).toFixed(1)} s`);
    return 1;
  }
  // Record per-workspace proofs so parallel single-workspace door runs combine cleanly into the full-tree proof.
  const now = new Date().toISOString();
  for (const r of results) {
    const wsKey = `ws-${r.c.ws.replace(/[^\w.-]/g, "-")}-${workspaceCompileKey("HEAD", r.c.ws, top, spec)}`;
    writeProof({ key: wsKey, sha, ok: true, at: now, host: hostname(), ms: r.ms, target: spec.target, crates: r.c.crates });
  }
  const allProven =
    cmds.length === allCmds.length ||
    allCmds.every((c) => readProof(`ws-${c.ws.replace(/[^\w.-]/g, "-")}-${workspaceCompileKey("HEAD", c.ws, top, spec)}`) !== null);
  const checkedCrates = results.flatMap((r) => r.c.crates);
  if (allProven) {
    const proof: Proof = { key, sha, ok: true, at: now, host: hostname(), ms, target: spec.target, crates: spec.crates.map((c) => c.name) };
    writeProof(proof);
    console.log(`windows client compile: ${checkedCrates.join(", ")} clean for ${spec.target} at ${sha.slice(0, 10)} in ${(ms / 1000).toFixed(1)} s`);
    console.log(`${PROOF_LINE}${JSON.stringify(proof)}`);
  } else {
    console.log(`windows client compile: ${checkedCrates.join(", ")} clean for ${spec.target} at ${sha.slice(0, 10)} in ${(ms / 1000).toFixed(1)} s (partial workspace run; full proof written on after-land)`);
  }
  return 0;
}

// ---------- the PC: runners ----------

/** The door's runners (~/.door/config.json `runners`, or DOOR_RUNNER), in its order. */
export function doorRunners(env = process.env, file = path.join(homedir(), ".door", "config.json")): string[] {
  if (env.DOOR_RUNNER) return env.DOOR_RUNNER.split(",").map((s) => s.trim()).filter(Boolean);
  try {
    const c = JSON.parse(readFileSync(file, "utf8")) as { runners?: string[]; runner?: string };
    return c.runners ?? (c.runner ? [c.runner] : []);
  } catch {
    return [];
  }
}

const BOAT = () => process.env.DOOR_BOAT || [path.join(homedir(), ".ascii", "bin", process.platform === "win32" ? "boat.exe" : "boat")].find((p) => existsSync(p)) || "boat";
const boatEnv = () => ({ ...process.env, BOAT_NO_UPDATE: "1" });

/** [program, args] that run one shell line on a runner (an ssh alias, or `boat:<name>`, resumed when stopped). */
function reach(spec: string): (cmd: string) => [string, string[]] {
  if (!spec.startsWith("boat:")) return (cmd) => ["ssh", ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=10", spec, cmd]];
  const name = spec.slice(5);
  const ls = spawnSync(BOAT(), ["list", "--filter", "rsp", "--json"], { encoding: "utf8", env: boatEnv(), timeout: 30_000 });
  if (ls.status !== 0) throw new Error(`boat list: ${(ls.stderr || ls.stdout || "").trim().slice(0, 200)}`);
  const named = ((JSON.parse(ls.stdout) as { sandboxes?: { name: string; id: string; state: string }[] }).sandboxes ?? []).filter((s) => s.name === name);
  const box = named.find((s) => /^(?:ready|idle|running)$/.test(s.state)) ?? named[0];
  if (!box) throw new Error(`no Boat sandbox named ${name}`);
  if (!/^(?:ready|idle|running)$/.test(box.state)) {
    const r = spawnSync(BOAT(), ["resume", box.id, "--json"], { encoding: "utf8", env: boatEnv(), timeout: 60_000 });
    if (r.status !== 0) throw new Error(`boat resume ${box.id}: ${(r.stderr || r.stdout || "").trim().slice(0, 200)}`);
  }
  return (cmd) => [BOAT(), ["ssh", box.id, cmd]];
}

function onRunner(spec: string, cmd: string, opts: { timeoutMs?: number; input?: Uint8Array } = {}): { code: number; out: string } {
  const [prog, args] = reach(spec)(cmd);
  const p = spawnSync(prog, args, { encoding: "utf8", env: boatEnv(), timeout: opts.timeoutMs ?? 60_000, maxBuffer: 64 << 20, input: opts.input });
  return { code: p.status ?? 255, out: `${p.stdout ?? ""}${p.stderr ?? ""}${p.error ? String(p.error) : ""}` };
}

/** The https URL a runner clones from (it holds no GitHub key; the repo is public). */
export const httpsUrl = (url: string) => url.trim().replace(/^(?:ssh:\/\/)?git@github\.com[:/]/, "https://github.com/");

/** This script and its spec, as they ship to a runner. */
export const shippedGate = () => ({ ts: readFileSync(path.join(import.meta.dir, "windows-client.ts"), "utf8"), json: readFileSync(path.join(import.meta.dir, "windows-client.json"), "utf8") });

/** The bash a runner runs to compile `sha` from origin in its own reusable clone, inside a door seat. */
export function remoteScript(url: string, sha: string, gate: { ts: string; json: string } = shippedGate()): string {
  if (!/^[0-9a-f]{40}$/.test(sha)) throw new Error(`not a full sha: ${sha}`);
  return [
    "set -e",
    'src="$HOME/door/OpenARK.client"',
    `[ -d "$src/.git" ] || git clone -q --filter=blob:none --no-checkout '${url}' "$src"`,
    'cd "$src"',
    `git cat-file -e '${sha}^{commit}' 2>/dev/null || git fetch -q origin main`,
    `git cat-file -e '${sha}^{commit}' 2>/dev/null || git fetch -q origin '${sha}'`,
    `git checkout -q -f --detach '${sha}'`,
    "git clean -fdq",
    // This gate's own code, not the tree's: an older tree (or trunk before the gate landed) has none.
    'g="$HOME/.cache/OpenARK/gate" && mkdir -p "$g"',
    `echo ${Buffer.from(gate.ts).toString("base64")} | base64 -d > "$g/windows-client.ts"`,
    `echo ${Buffer.from(gate.json).toString("base64")} | base64 -d > "$g/windows-client.json"`,
    'exec bun "$g/windows-client.ts" run',
  ].join("\n");
}

/**
 * Runs `script` on a runner in a door seat: the script goes over stdin into ~/.cache/OpenARK/<name>, then the seat runs
 * that file (the runner refuses untagged builds over ssh; a seat mangles a multi-line `bash -c`; and a script carrying
 * this gate is past Windows' 32 KB command line, so it never rides in the command).
 */
function runInSeat(spec: string, name: string, script: string, timeoutMs: number): { code: number; out: string } {
  if (!/^[\w.-]+$/.test(name)) throw new Error(`bad script name ${name}`);
  const f = `"$HOME/.cache/OpenARK/${name}"`;
  return onRunner(spec, `mkdir -p "$HOME/.cache/OpenARK" && cat > ${f} && node "$HOME/door/.bin/door.mjs" seat -- bash ${f}`, { timeoutMs, input: new TextEncoder().encode(script) });
}

/** The runner's own proof for `key` (a door landing writes one there), or null. */
function runnerProof(spec: string, key: string): Proof | null {
  const r = onRunner(spec, `cat "$HOME/.cache/OpenARK/client-compile/${key}.json" 2>/dev/null || true`, { timeoutMs: 40_000 });
  try {
    const p = JSON.parse(r.out.trim().split("\n").pop() ?? "") as Proof;
    return p.key === key && p.ok === true ? p : null;
  } catch {
    return null;
  }
}

export type Ensure = { ok: true; proof: Proof; how: string } | { ok: false; why: string };

/** Compiles `sha` on one runner, in a door seat. env: the runner could not run it (try the next one). */
function compileOn(spec: string, sha: string): { ok: true; proof: Proof; out: string } | { ok: false; env: boolean; out: string } {
  const script = remoteScript(httpsUrl(git(["remote", "get-url", "origin"]).out), sha);
  let r: { code: number; out: string };
  try {
    r = runInSeat(spec, "client-compile.sh", script, 20 * 60_000);
  } catch (e) {
    return { ok: false, env: true, out: (e as Error).message };
  }
  const proof = parseProofLine(r.out);
  if (r.code === 0 && proof) return { ok: true, proof, out: r.out };
  // Our own run reached cargo and it failed: that is the code. Anything else (ssh, a full seat, a missing clone) is the runner.
  const reachedCargo = /windows client compile FAILED/.test(r.out);
  return { ok: false, env: !reachedCargo, out: r.out };
}

/** Proof that the client tree at `rev` compiled: this PC's, else a runner's; with `compile`, else compile it on a runner now. */
export function ensure(rev: string, { compile = true, runners = doorRunners(), say = (s: string) => console.log(s) } = {}): Ensure {
  const sha = resolveRev(rev);
  const key = clientCompileKey(sha);
  const local = readProof(key);
  if (local) return { ok: true, proof: local, how: `proven at ${local.sha.slice(0, 10)} on ${local.host} (${local.at})` };
  if (!runners.length) return { ok: false, why: "no door runner configured (~/.door/config.json runners)" };
  const misses: string[] = [];
  for (const r of runners) {
    try {
      const p = runnerProof(r, key);
      if (p) {
        writeProof(p);
        return { ok: true, proof: p, how: `proven at ${p.sha.slice(0, 10)} on ${r} (${p.at})` };
      }
    } catch (e) {
      misses.push(`${r}: ${(e as Error).message}`);
    }
  }
  if (!compile) return { ok: false, why: `the client tree at ${sha.slice(0, 10)} (key ${key}) has not passed the Windows client compile anywhere${misses.length ? ` (${misses.join("; ")})` : ""}` };
  for (const r of runners) {
    say(`client compile: ${sha.slice(0, 10)} on ${r}...`);
    const t0 = Date.now();
    const res = compileOn(r, sha);
    if (res.ok) {
      writeProof(res.proof);
      return { ok: true, proof: res.proof, how: `compiled at ${sha.slice(0, 10)} on ${r} in ${((Date.now() - t0) / 1000).toFixed(1)} s (cargo ${(res.proof.ms / 1000).toFixed(1)} s)` };
    }
    if (!res.env) return { ok: false, why: `the Windows client compile failed at ${sha.slice(0, 10)} on ${r}:\n${res.out.trim().split("\n").slice(-40).join("\n")}` };
    misses.push(`${r}: ${res.out.trim().split("\n").slice(-3).join(" | ").slice(0, 300)}`);
  }
  return { ok: false, why: `no runner could compile ${sha.slice(0, 10)}: ${misses.join("; ")}` };
}

// ---------- provision ----------

function pcPdb(): string | null {
  const candidates = [path.join(homedir(), ".openark", "ase-dev", "ARK", "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb"), "C:/Program Files (x86)/Steam/steamapps/common/ARK/ShooterGame/Binaries/Win64/ShooterGame.pdb"];
  return candidates.find((p) => existsSync(p)) ?? null;
}

async function provisionOne(r: string, spec: Spec, channel: string, main: string, url: string, hasSpecOnMain: boolean, pdbOnly: boolean, ahead?: { sha: string; bundle: Uint8Array }): Promise<{ runner: string; ok: boolean; lines: string[] }> {
  const out: string[] = [`${r}:`];
  const has = onRunner(r, `f="$HOME/.cache/compute-pool/inputs-v1/${spec.pdbSha256}"; [ -f "$f" ] && echo "${spec.pdbSha256}  $f" | sha256sum -c --status - && echo HAVE || echo MISSING`, { timeoutMs: 120_000 });
  if (!/HAVE/.test(has.out)) {
    const pdb = pcPdb();
    if (!pdb) {
      out.push("  no ShooterGame.pdb on this PC to send");
      return { runner: r, ok: false, lines: out };
    }
    const sha = createHash("sha256").update(readFileSync(pdb)).digest("hex");
    if (sha !== spec.pdbSha256) {
      out.push(`  this PC's ShooterGame.pdb is ${sha}, not the pinned ${spec.pdbSha256}: update ${SPEC_FILE} first`);
      return { runner: r, ok: false, lines: out };
    }
    const dest = `$HOME/.cache/compute-pool/inputs-v1`;
    const put = onRunner(r, `mkdir -p "${dest}" && cd "${dest}" && gunzip > ${sha}.part && echo "${sha}  ${sha}.part" | sha256sum -c --status - && mv ${sha}.part ${sha} && echo SENT`, {
      timeoutMs: 20 * 60_000,
      input: Bun.gzipSync(readFileSync(pdb), { level: 1 }),
    });
    out.push(/SENT/.test(put.out) ? "  ShooterGame.pdb sent and verified" : `  sending ShooterGame.pdb failed: ${put.out.trim().slice(-300)}`);
    if (!/SENT/.test(put.out)) return { runner: r, ok: false, lines: out };
  } else out.push("  ShooterGame.pdb present");
  const tgt = onRunner(r, `rustup target add --toolchain ${channel} ${spec.target} 2>&1 | tail -1`, { timeoutMs: 10 * 60_000 });
  out.push(`  rustup ${channel} ${spec.target}: ${tgt.out.trim().split("\n").pop()}`);
  if (pdbOnly || !hasSpecOnMain) return { runner: r, ok: true, lines: out };
  let ok = true;
  const sha = ahead?.sha ?? main;
  if (ahead) {
    // The commit is not on origin yet, so hand it to the door clone as a bundle.
    const put = onRunner(r, `cd "$HOME/door/OpenARK" && GIT_TERMINAL_PROMPT=0 git fetch -q --no-tags '${url}' '+refs/heads/main:refs/door/trunk' && cat > "$HOME/door/warm-ahead.bundle" && git fetch -q --no-tags "$HOME/door/warm-ahead.bundle" HEAD && echo GOT`, { timeoutMs: 10 * 60_000, input: ahead.bundle });
    if (!/GOT/.test(put.out)) {
      out.push(`  could not send ${sha.slice(0, 10)}: ${put.out.trim().slice(-300)}`);
      return { runner: r, ok: false, lines: out };
    }
  }
  const t1 = Date.now();
  const warm = runInSeat(r, "client-warm.sh", warmSlotsScript(spec, sha, url), 60 * 60_000);
  const lines = warm.out.trim().split("\n").filter((l) => l.startsWith("warm"));
  out.push(`  door slots warmed at ${sha.slice(0, 10)} in ${((Date.now() - t1) / 1000).toFixed(1)} s:\n${lines.map((l) => `    ${l}`).join("\n")}`);
  if (!lines.length || lines.some((l) => /could not|FAILED|no door clone/.test(l))) ok = false;
  // A commit ahead of main is only warmed; its proof comes from landing it.
  if (ahead) return { runner: r, ok, lines: out };
  const t0 = Date.now();
  const c = compileOn(r, main);
  out.push(c.ok ? `  origin/main ${main.slice(0, 10)} compiled in ${((Date.now() - t0) / 1000).toFixed(1)} s` : `  compile of origin/main failed${c.env ? " (runner)" : ""}:\n${c.out.trim().split("\n").slice(-20).join("\n")}`);
  if (c.ok) writeProof(c.proof);
  else ok = false;
  return { runner: r, ok, lines: out };
}

async function provision(args: string[] = []): Promise<number> {
  const spec = loadSpec();
  const pdbOnly = args.includes("--pdb-only");
  const channel = /channel\s*=\s*"([^"]+)"/.exec(readFileSync(path.join(root, "rust-toolchain.toml"), "utf8"))?.[1] ?? "stable";
  const hasSpecOnMain = git(["cat-file", "-e", `origin/main:${SPEC_FILE}`]).code === 0;
  const main = hasSpecOnMain ? git(["rev-parse", "origin/main"]).out.trim() : "";
  const url = hasSpecOnMain ? httpsUrl(git(["remote", "get-url", "origin"]).out) : "";
  // `--at <rev>`: warm for a commit that cannot land cold (a new, heavy dependency puts door over its budget).
  const at = args.indexOf("--at");
  let ahead: { sha: string; bundle: Uint8Array } | undefined;
  if (at >= 0) {
    const sha = resolveRev(args[at + 1] ?? "HEAD");
    const b = spawnSync("git", ["bundle", "create", "-", "origin/main..HEAD"], { cwd: root, maxBuffer: 256 << 20 });
    if (sha !== resolveRev("HEAD") || b.status !== 0) throw new Error("--at takes the checked-out commit, ahead of origin/main");
    ahead = { sha, bundle: b.stdout };
  }
  const results = await Promise.all(doorRunners().map((r) => provisionOne(r, spec, channel, main, url, hasSpecOnMain, pdbOnly, ahead)));
  for (const res of results) console.log(res.lines.join("\n"));
  return results.some((r) => !r.ok) ? 1 : 0;
}


/** Door's slot names on a runner (door.mjs: SLOTS = 4, plus the after-land tree). */
export const DOOR_SLOTS = ["1", "2", "3", "4", "after"];

/**
 * The Linux workspaces door.json's rust stages build (its lint `cargo check` and tests `cargo test --profile fast
 * --lib`, sccache on): the root workspace, ark-render's, and each games crate's own workspace. `exclude` drops the
 * crates those stages skip on a Linux runner (door.json `skipCrates`: the Windows-only ark-render/ark-loader/
 * ark-patcher, and ark-panel from the tests). The installer workspace is Windows-only and stays out (the client
 * check above covers it). A new workspace joins this list when it gets one.
 */
export const LINUX_WARM_WORKSPACES: { ws: string; excludeCheck: string[]; excludeTests: string[] }[] = [
  { ws: "", excludeCheck: [], excludeTests: [] },
  { ws: "ark-render", excludeCheck: ["ark-render", "ark-loader"], excludeTests: ["ark-render", "ark-loader", "ark-panel"] },
  { ws: "installer/crates/openark-ui", excludeCheck: [], excludeTests: [] },
  ...[
    "games/evolved/ark-ai",
    "games/evolved/ark-bp-thunks",
    "games/evolved/ark-bpvm",
    "games/evolved/ark-gameplay",
    "games/evolved/ark-handover",
    "games/evolved/ark-mods-runtime",
    "games/evolved/ark-movement",
    "games/evolved/ark-native-diag",
    "games/evolved/ark-physics",
    "games/evolved/ark-server",
    "games/evolved/ark-server-net",
    "games/evolved/ark-world",
  ].map((ws) => ({ ws, excludeCheck: [], excludeTests: [] })),
];

/** door.json's per-workspace target dir suffix inside a slot's {shared}: `target` at the root, `target-<ws dashed>` elsewhere. */
export const linuxWarmTargetSuffix = (ws: string): string => (ws ? `-${ws.replace(/\//g, "-")}` : "");

/**
 * Bash that warms every door slot of this repo on a runner at `sha` (origin/main): cargo keys path crates by their path,
 * so a slot's first client change would otherwise pay a cold check of ark-render (and its build.rs reading the PDB)
 * inside the door's 60 s. Each slot is moved to `sha` first, the way door's takeSlot does it, under the slot's own lock
 * (a slot a live door holds is skipped): warming whatever a slot held left it cold (Dec 21: slot 2 still held a commit
 * from before the history rewrite whose build.rs wanted the PDB at its Windows path, failed in 1 s, and the next door
 * to take it paid 40 s of cold compile, 62.4 s in all), and slots no door had made yet were never warmed at all.
 *
 * Each slot is then warmed for the door's Linux stages too, with their own commands (door.json: sccache on, into
 * the slot's {shared}/target<ws>), because {shared} is per slot: a slot that only ever compiled for Windows still
 * paid a cold Linux check/test build on its first Rust door (Dec 21: 13 parallel cold `cargo check` entries at
 * 28–45 s ate the whole 60 s budget before the tests stage started; the same sha warm took 0.3–1.1 s per entry).
 * Two Dec 21 provision bugs lived here: `--exclude` without `--workspace` is a cargo usage error (ark-render's
 * warm failed on every slot while looking like a compile failure), and a runner with no sccache (Boat) failed
 * every Linux warm. Excludes now ride with --workspace, and sccache is used only when the runner has it.
 */
export function warmSlotsScript(spec: Spec, sha: string, url: string): string {
  if (!/^[0-9a-f]{40}$/.test(sha)) throw new Error(`warm needs a full commit sha, got ${sha}`);
  if (!/^https:\/\/[\w./-]+$/.test(url)) throw new Error(`warm needs the repo's https URL, got ${url}`);
  for (const w of LINUX_WARM_WORKSPACES) if (!/^[\w/-]*$/.test(w.ws) || w.ws.includes("..")) throw new Error(`warm: bad linux workspace ${w.ws}`);
  // door.json's {cache}/target-win: ~/door/.cache/<repo>/<slot>/target-win on the runner.
  const cmds = checkCommands(spec, '$HOME/door/.cache/OpenARK/$n/target-win');
  const env = `ARK_PDB_SHA256=${spec.pdbSha256} COMPUTE_INPUTS="$HOME/.cache/compute-pool/inputs-v1"`;
  // `--exclude` needs `--workspace` (cargo refuses it beside a bare `-p`-less invocation: the ark-render warm
  // bug). sccache is detected, not assumed: a runner without it (Boat) warms unwrapped instead of failing all.
  const excl = (xs: string[]) => (xs.length ? ` --workspace${xs.map((x) => ` --exclude ${x}`).join("")}` : "");
  const linuxCmds = LINUX_WARM_WORKSPACES.flatMap((w) => {
    const dir = w.ws ? `"$d/${w.ws}"` : '"$d"';
    const tgt = `"$HOME/door/.cache/OpenARK/$n/shared/target${linuxWarmTargetSuffix(w.ws)}"`;
    const label = w.ws || ".";
    return [
      `  (cd ${dir} && RUSTC_WRAPPER="$SCC" CARGO_TARGET_DIR=${tgt} cargo check --all-targets${excl(w.excludeCheck)} -q >/dev/null 2>&1) || bad="$bad check:${label}"`,
      `  (cd ${dir} && RUSTC_WRAPPER="$SCC" RUST_BACKTRACE=1 CARGO_TARGET_DIR=${tgt} cargo test --profile fast --lib --no-run${excl(w.excludeTests)} -q >/dev/null 2>&1) || bad="$bad test:${label}"`,
    ];
  });
  return [
    `clone="$HOME/door/OpenARK"; slots="$HOME/door/OpenARK.slots"; sha=${sha}`,
    `[ -d "$clone" ] || { echo "warm: no door clone of OpenARK on this runner (door seed it first)"; exit 0; }`,
    // Door's clone has no origin remote (door seed fetches the URL into refs/door/trunk), so fetch the URL the same way.
    `git -C "$clone" cat-file -e "$sha^{commit}" 2>/dev/null || GIT_TERMINAL_PROMPT=0 git -C "$clone" fetch -q --no-tags '${url}' '+refs/heads/main:refs/door/trunk'`,
    `git -C "$clone" cat-file -e "$sha^{commit}" 2>/dev/null || { echo "warm: could not fetch $sha into the door clone"; exit 0; }`,
    `mkdir -p "$slots"`,
    `SCC=$(command -v sccache || true)`,
    `for n in ${DOOR_SLOTS.join(" ")}; do`,
    `  d="$slots/$n"; lock="$slots/$n.lock"; stamp="$HOME/door/.cache/OpenARK/$n/.warm-sha"`,
    // Skip any slot already warmed at this exact sha (0 s no-op on re-provision).
    `  if [ -f "$stamp" ] && [ "$(cat "$stamp" 2>/dev/null)" = "$sha" ] && [ -e "$d/.git" ]; then echo "warm $n: 0 s (already at \${sha:0:10})"; continue; fi`,
    // door.mjs tryLock: a lock dir whose pid is gone (or never written and older than 10 s) is stale.
    `  if ! mkdir "$lock" 2>/dev/null; then`,
    `    p=$(cat "$lock/pid" 2>/dev/null); if [ -n "$p" ] && kill -0 "$p" 2>/dev/null; then echo "warm $n: held by a door (pid $p), skipped"; continue; fi`,
    `    if [ -z "$p" ] && [ $(( $(date +%s) - $(stat -c %Y "$lock") )) -lt 10 ]; then echo "warm $n: being taken, skipped"; continue; fi`,
    `    rm -rf "$lock"; mkdir "$lock" 2>/dev/null || { echo "warm $n: taken meanwhile, skipped"; continue; }`,
    `  fi`,
    `  echo $$ > "$lock/pid"`,
    `  if [ -e "$d/.git" ]; then git -C "$d" checkout -q -f --detach "$sha" && git -C "$d" clean -fdq; ok=$?`,
    `  else git -C "$clone" worktree prune; rm -rf "$d"; git -C "$clone" worktree add -q --detach "$d" "$sha"; ok=$?; fi`,
    `  if [ $ok -ne 0 ]; then echo "warm $n: could not check out $sha"; rm -rf "$lock"; continue; fi`,
    `  cd "$d"; s=$(date +%s); bad=""`,
    ...cmds.map((c) => `  ${env} CARGO_TARGET_DIR="${c.targetDir}" ${c.argv.join(" ")} -q >/dev/null 2>&1 || bad="$bad ${c.ws}"`),
    ...linuxCmds,
    `  cd /; rm -rf "$lock"`,
    `  if [ -n "$bad" ]; then echo "warm $n: check FAILED at \${sha:0:10} in$bad"; else mkdir -p "$(dirname "$stamp")" && printf '%s\n' "$sha" > "$stamp"; echo "warm $n: $(( $(date +%s) - s )) s"; fi`,
    "done",
  ].join("\n");
}

// ---------- CLI ----------

if (import.meta.main) {
  const [cmd = "", ...rest] = process.argv.slice(2);
  const rev = rest.find((a) => !a.startsWith("-")) ?? "HEAD";
  if (cmd === "run") process.exit(await run(rest));
  if (cmd === "key") {
    console.log(clientCompileKey(resolveRev(rev)));
    process.exit(0);
  }
  if (cmd === "verify" || cmd === "ensure") {
    const res = ensure(rev, { compile: cmd === "ensure" });
    console.log(res.ok ? `client compile: ${res.how}` : `client compile: NOT PROVEN: ${res.why}`);
    process.exit(res.ok ? 0 : 1);
  }
  if (cmd === "provision") process.exit(await provision(rest));
  console.log("usage: openark client-compile key|verify|ensure [<rev>] | provision [--pdb-only | --at HEAD]\n       bun tools/gate/windows-client.ts run [-p <crate>]...   (door, on a runner)");
  process.exit(2);
}

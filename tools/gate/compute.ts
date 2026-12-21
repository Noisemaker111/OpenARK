// gate/compute.ts — `openark ready` and `openark land` run the one gate through compute, never on the PC directly.
//
//   bun tools/gate/compute.ts [--json]     the gate for this checkout's tree; records the pass when both parts pass
//
// Dec 21: six workers' `ready`/`land` gates ran tools/check.ts straight on Jon's PC at once (99% CPU, 30+ min each,
// failures on timeouts, reruns), and each worker invented its own coping: longer limits, polling, waiting. Compute
// already queues PC work and places the rest, so the gate hands it both halves at the same time:
//   linux  `compute --need os=linux -- bun tools/check.ts`: the whole gate as a Linux box runs it (cloud-box, boat, GCP;
//          compute picks, keeps a warm cargo target per repo there, and syncs this exact tree)
//   pc     `compute --here -- bun tools/check.ts --part pc`: only what a Linux box cannot run (gate/plan.ts pcWorkspaces,
//          pcTsTestFiles, check.ts PC_LINTS), queued by compute for a PC slot under its Job Object ceiling
// When compute can place no Linux box (exit 69), the whole gate runs through compute on the PC instead.
// The pass is recorded for this tree (gate/pass.ts) once both parts passed, so `land` reuses it after a fast-forward.
// Workers never manage load: no waits, polling, raised limits or "is anyone else running"; compute does that.
import { createWriteStream, existsSync, mkdirSync } from "node:fs";
import path from "node:path";
import { contentTree, recordPass } from "./pass.ts";
import { gateOs } from "./plan.ts";

/** The compute CLI (tests point it at a stub that runs the command in place). */
export const computeExe = (env: Record<string, string | undefined> = process.env) => env.OPENARK_COMPUTE || "compute";

export interface GatePart {
  name: "linux" | "pc" | "whole";
  argv: string[];
}

/** The two halves, both handed to compute. `bun` (not this process's path): the Linux part runs on another machine. */
export function gateParts(compute: string[] = [computeExe()]): GatePart[] {
  return [
    { name: "linux", argv: [...compute, "--need", "os=linux", "--", "bun", "tools/check.ts"] },
    { name: "pc", argv: [...compute, "--here", "--", "bun", "tools/check.ts", "--part", "pc"] },
  ];
}

/** When no Linux box can take the Linux part: the whole gate through compute on the PC (still slotted and capped). */
export const wholeOnPc = (compute: string[] = [computeExe()]): GatePart => ({ name: "whole", argv: [...compute, "--here", "--", "bun", "tools/check.ts"] });

/** compute's "could not place or start the job" exit. */
export const COMPUTE_UNPLACED = 69;

export interface PartResult {
  name: GatePart["name"];
  code: number;
  ms: number;
  /** compute's own lines (placement, queueing, where it ran). */
  compute: string[];
  log: string;
  tail: string;
}

export interface GateResult {
  ok: boolean;
  ms: number;
  parts: PartResult[];
  tree: string | null;
}

/** Splits "compute ..." argv strings: OPENARK_COMPUTE may be "bun path/to/stub.ts". */
function computeArgv(env: Record<string, string | undefined>): string[] {
  return computeExe(env).split(" ").filter(Boolean);
}

async function runPart(root: string, part: GatePart, logDir: string, say: (s: string) => void, env: Record<string, string>): Promise<PartResult> {
  const t0 = performance.now();
  const log = path.join(logDir, `${part.name}.log`);
  const out = createWriteStream(log);
  say(`gate ${part.name}: ${part.argv.join(" ")}`);
  const p = Bun.spawn(part.argv, { cwd: root, stdout: "pipe", stderr: "pipe", stdin: "ignore", env: { ...process.env, ...env } });
  const compute: string[] = [];
  const lines: string[] = [];
  const pump = async (s: ReadableStream<Uint8Array>) => {
    const dec = new TextDecoder();
    let buf = "";
    for await (const chunk of s) {
      out.write(chunk);
      buf += dec.decode(chunk, { stream: true });
      let i: number;
      while ((i = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, i).replace(/\r$/, "");
        buf = buf.slice(i + 1);
        lines.push(line);
        if (lines.length > 400) lines.shift();
        // compute's own lines and each suite's result line are what a worker needs to see while it runs.
        if (/^\[\+\s*[\d.]+s\] compute:|^compute:|^(ok  |FAIL) |^\[check\]|^check/.test(line)) {
          if (/compute:/.test(line)) compute.push(line);
          say(`[${part.name}] ${line}`);
        }
      }
    }
    if (buf) lines.push(buf);
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  out.end();
  const ms = performance.now() - t0;
  say(`gate ${part.name}: ${code === 0 ? "ok" : `FAILED (exit ${code})`} in ${(ms / 1000).toFixed(0)} s (log ${log})`);
  return { name: part.name, code, ms, compute, log, tail: lines.filter(Boolean).slice(-25).join("\n") };
}

/**
 * Runs the gate on `root`'s tree through compute: the Linux and PC parts at once, or the whole gate on the PC when
 * no Linux box can be placed. Records the pass on success.
 */
export async function runGate(root: string, opts: { say?: (s: string) => void; env?: Record<string, string> } = {}): Promise<GateResult> {
  const say = opts.say ?? console.log;
  const env = opts.env ?? {};
  const compute = computeArgv({ ...process.env, ...env });
  const logDir = path.join(root, "target", "gate", new Date().toISOString().replace(/[:.]/g, "-"));
  mkdirSync(logDir, { recursive: true });
  const t0 = performance.now();
  const treeAtStart = contentTree(root);
  // Off the Windows PC (CI, a Linux box) or with no compute installed there is no PC to protect: the gate runs as is.
  const routed = process.platform === "win32" && Boolean(Bun.which(compute[0]!) || existsSync(compute[0]!));
  let parts = routed
    ? await Promise.all(gateParts(compute).map((p) => runPart(root, p, logDir, say, env)))
    : [await runPart(root, { name: "whole", argv: [process.execPath, "tools/check.ts"] }, logDir, say, env)];
  const linux = parts.find((p) => p.name === "linux");
  if (linux?.code === COMPUTE_UNPLACED) {
    say("gate: compute placed no Linux box for the Linux part; running the whole gate through compute on the PC");
    parts = [await runPart(root, wholeOnPc(compute), logDir, say, env)];
  }
  const ok = parts.every((p) => p.code === 0);
  const ms = performance.now() - t0;
  const tree = contentTree(root);
  // OPENARK_GATE_NO_RECORD: a test drove this through a stub compute; a pass it recorded would be a lie land could reuse.
  if (ok && tree && tree === treeAtStart && !process.env.OPENARK_GATE_NO_RECORD) {
    const head = Bun.spawnSync(["git", "rev-parse", "HEAD"], { cwd: root }).stdout.toString().trim();
    recordPass(root, { tree, os: gateOs(), head, at: new Date().toISOString(), wallS: Math.round(ms / 1000) });
  }
  say(`gate: ${ok ? "passed" : "FAILED"} in ${(ms / 1000).toFixed(0)} s (${parts.map((p) => `${p.name} ${(p.ms / 1000).toFixed(0)} s${p.code ? ` exit ${p.code}` : ""}`).join(", ")})`);
  return { ok, ms, parts, tree };
}

if (import.meta.main) {
  const json = process.argv.includes("--json");
  const root = Bun.spawnSync(["git", "rev-parse", "--show-toplevel"], { cwd: process.cwd() }).stdout.toString().trim() || process.cwd();
  const r = await runGate(root, { say: json ? (s) => console.error(s) : console.log });
  if (json) console.log(JSON.stringify({ ok: r.ok, ms: Math.round(r.ms), tree: r.tree, parts: r.parts.map(({ tail, ...p }) => ({ ...p, ms: Math.round(p.ms), tail })) }, null, 1));
  else for (const p of r.parts.filter((x) => x.code !== 0)) console.log(`\n---- ${p.name} (exit ${p.code}) ----\n${p.tail}`);
  process.exit(r.ok ? 0 : 1);
}

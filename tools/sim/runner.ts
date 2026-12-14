// runner.ts — `openark sim run <scenario>` and `openark sim eval '<js>'` against a testmap.
// A scenario exports `scenario` (named steps, each standing on its own after `setup`) or a legacy
// `run(ctx)`. Every step prints its result to stderr as it ends and has a timeout under the 600 s
// tool wall that names it; `--out <file>` holds clean JSON (rewritten after each step, so a dropped
// run keeps what finished); `--only <step>[,<step>]` reruns steps on a warm testmap.
import { existsSync, mkdirSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { connectTestmap } from "./harness.ts";
import { SimClient, SimRpcError, testmapSocketPath } from "./rpc.ts";

export interface SimScenarioStepLog {
  step: string;
  ok: boolean;
  ms: number;
  error?: string;
  /** What the step returned (JSON; long ones cut to a summary). */
  result?: unknown;
}

export interface SimScenarioResult {
  name: string;
  pass: boolean;
  metrics: Record<string, unknown>;
  notes?: string[];
}

export interface StepOpts {
  /** Seconds before the step fails naming itself; default [`STEP_TIMEOUT_S`], at most [`MAX_STEP_TIMEOUT_S`]. */
  timeoutS?: number;
}

/** A step that is still going after this fails, naming itself. */
export const STEP_TIMEOUT_S = 300;
/** Under the 600 s foreground tool wall, so a stuck step fails with its name instead of a killed shell (B16). */
export const MAX_STEP_TIMEOUT_S = 570;

export interface SimScenarioContext {
  client: SimClient;
  testmap: string | null;
  socketPath: string;
  contentDir: string | null;
  args: string[];
  step: <T>(name: string, fn: () => Promise<T>, opts?: StepOpts) => Promise<T>;
  steps: SimScenarioStepLog[];
  cleanup: (fn: () => Promise<void>) => void;
  /** A fresh `client` for a server process that replaced the old one (a handover): the old client
   *  refuses calls once the socket answers from another pid, since its pointers are void there. */
  reopen: () => Promise<SimClient>;
}

export type ScenarioFn = (ctx: SimScenarioContext) => Promise<SimScenarioResult>;

export interface StepVerdict {
  pass: boolean;
  metrics?: Record<string, unknown>;
  notes?: string[];
}

export interface ScenarioStep<S> {
  name: string;
  timeoutS?: number;
  /** Runs only when `--only` names it (a check after a restart, say). */
  manual?: boolean;
  run: (ctx: SimScenarioContext, state: S) => Promise<StepVerdict>;
}

/** Named steps that each stand on their own once `setup` ran: `--only` runs setup + the chosen ones. */
export interface SimScenario<S = void> {
  name: string;
  /** Brings the testmap to the state every step starts from (a rerun is one command). */
  setup?: (ctx: SimScenarioContext) => Promise<S>;
  setupTimeoutS?: number;
  steps: ScenarioStep<S>[];
}

export function defineScenario<S>(s: SimScenario<S>): SimScenario<S> {
  return s;
}

/** Resolves a scenario argument (builtin short name like `collision`, or any `.ts` file path). */
export function resolveScenarioPath(scriptArg: string, baseDir: string = import.meta.dir): string {
  const builtin = path.join(baseDir, "scenarios", scriptArg.endsWith(".ts") ? scriptArg : `${scriptArg}.ts`);
  if (existsSync(builtin)) return builtin;
  const direct = path.resolve(scriptArg);
  if (existsSync(direct)) return direct;
  const fromRepo = path.resolve(baseDir, "..", "..", scriptArg);
  if (existsSync(fromRepo)) return fromRepo;
  throw new SimRpcError("run", "resolve_script", `scenario script not found: '${scriptArg}' (tried ${builtin}, ${direct}, ${fromRepo})`);
}

export function getFlag(args: string[], name: string): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === name && i + 1 < args.length) return args[i + 1];
    if (a.startsWith(`${name}=`)) return a.slice(name.length + 1);
  }
  return undefined;
}

/** A step result as JSON for the log: whole up to 16 KB, else its first 2 KB as a string. */
export function stepResultJson(v: unknown): unknown {
  if (v === undefined) return undefined;
  let s: string;
  try {
    s = JSON.stringify(v);
  } catch {
    return String(v);
  }
  if (s === undefined) return undefined;
  return s.length <= 16_384 ? JSON.parse(s) : `${s.slice(0, 2048)}... (${s.length} bytes)`;
}

/** `p` or a timeout error naming the step, whichever comes first. */
export function withStepTimeout<T>(name: string, p: Promise<T>, timeoutS: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const t = new Promise<never>((_, reject) => {
    timer = setTimeout(
      () => reject(new SimRpcError("scenario", name, `step '${name}' still running after ${timeoutS} s (its timeout; pass a larger timeoutS up to ${MAX_STEP_TIMEOUT_S})`)),
      timeoutS * 1000,
    );
  });
  return Promise.race([p, t]).finally(() => clearTimeout(timer));
}

export function clampStepTimeout(timeoutS: number | undefined): number {
  return Math.min(MAX_STEP_TIMEOUT_S, Math.max(1, timeoutS ?? STEP_TIMEOUT_S));
}

/** The step log and the `ctx.step` that writes it: nested steps are `parent/child`, each line streams as it ends. */
export function makeStepper(onStep: (log: SimScenarioStepLog) => void) {
  const steps: SimScenarioStepLog[] = [];
  const stack: string[] = [];
  const step = async <T>(name: string, body: () => Promise<T>, opts?: StepOpts): Promise<T> => {
    const full = [...stack, name].join("/");
    stack.push(name);
    const st0 = performance.now();
    const ms = () => Math.round((performance.now() - st0) * 10) / 10;
    try {
      const res = await withStepTimeout(full, body(), clampStepTimeout(opts?.timeoutS));
      const log: SimScenarioStepLog = { step: full, ok: true, ms: ms(), result: stepResultJson(res) };
      steps.push(log);
      onStep(log);
      return res;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const log: SimScenarioStepLog = { step: full, ok: false, ms: ms(), error: msg };
      steps.push(log);
      onStep(log);
      if (err instanceof SimRpcError) {
        throw err.step.startsWith(full) || err.method === "scenario" ? err : new SimRpcError(err.method, `${full} -> ${err.step}`, err.message, err.code);
      }
      throw new SimRpcError("scenario", full, msg);
    } finally {
      stack.pop();
    }
  };
  return { steps, step };
}

/** Runs a named-step scenario: setup, then each chosen step; a failed step does not stop the next. */
export async function runSteps<S>(sc: SimScenario<S>, ctx: SimScenarioContext, only: string[] | null): Promise<SimScenarioResult> {
  const names = sc.steps.map((s) => s.name);
  const unknown = (only ?? []).filter((n) => !names.includes(n));
  if (unknown.length) throw new SimRpcError("run", "only", `no step ${unknown.map((n) => `'${n}'`).join(", ")} in ${sc.name}; its steps: ${names.join(", ")}`);
  const state = sc.setup ? await ctx.step("setup", () => sc.setup!(ctx), { timeoutS: sc.setupTimeoutS }) : (undefined as S);
  const metrics: Record<string, unknown> = {};
  const notes: string[] = [];
  let pass = true;
  for (const st of sc.steps) {
    if (only ? !only.includes(st.name) : st.manual) continue;
    try {
      const v = await ctx.step(st.name, () => st.run(ctx, state), { timeoutS: st.timeoutS });
      metrics[st.name] = { pass: v.pass, ...(v.metrics ?? {}) };
      for (const n of v.notes ?? []) notes.push(`${st.name}: ${n}`);
      pass &&= v.pass;
    } catch (e) {
      metrics[st.name] = { pass: false, error: (e as Error).message };
      pass = false;
    }
  }
  return { name: sc.name, pass, metrics, notes };
}

function writeJsonAtomic(file: string, v: unknown) {
  mkdirSync(path.dirname(path.resolve(file)), { recursive: true });
  const tmp = `${file}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(v, null, 2)}\n`);
  renameSync(tmp, file);
}

const OWN_VALUE_FLAGS = new Set(["--testmap", "--socket", "--content", "--owner", "--ttl", "--map", "--out", "--only"]);

/** CLI handler for `openark sim run <scenario> (--testmap <name> | --socket <path>) [--only a,b] [--json] [--out f] [--steps] [--no-stage] [-- ...]`. */
export async function cmdSimRun(args: string[]): Promise<number> {
  const dashIdx = args.indexOf("--");
  const ownArgs = dashIdx >= 0 ? args.slice(0, dashIdx) : args;
  // `openark sim run x -- --flag v` arrives here without its `--` (openark takes the first one),
  // so with no `--` the scenario sees every flag; it looks its own up by name.
  const scenarioArgs = dashIdx >= 0 ? args.slice(dashIdx + 1) : ownArgs;

  const testmap = getFlag(ownArgs, "--testmap") ?? null;
  const socket = getFlag(ownArgs, "--socket") ?? null;
  const contentDir = getFlag(ownArgs, "--content") ?? null;
  const outFile = getFlag(ownArgs, "--out") ?? null;
  const onlyRaw = getFlag(ownArgs, "--only");
  const only = onlyRaw ? onlyRaw.split(",").map((s) => s.trim()).filter(Boolean) : null;
  const asJson = ownArgs.includes("--json");
  let scriptArg: string | undefined;
  for (let i = 0; i < ownArgs.length; i++) {
    const a = ownArgs[i]!;
    if (OWN_VALUE_FLAGS.has(a)) {
      i++;
      continue;
    }
    if (!a.startsWith("-")) {
      scriptArg = a;
      break;
    }
  }
  if (!scriptArg) {
    console.error("usage: openark sim run <scenario|script.ts> (--testmap <name> | --socket <path>) [--only <step>[,<step>]] [--json] [--out <file>] [--steps]");
    return 2;
  }

  const scriptPath = resolveScenarioPath(scriptArg);
  const mod = (await import(pathToFileURL(scriptPath).href)) as { scenario?: SimScenario<unknown>; default?: ScenarioFn; run?: ScenarioFn };
  const sc = mod.scenario;
  const fn = mod.run ?? mod.default;
  if (!sc && typeof fn !== "function") {
    throw new SimRpcError("run", "load_script", `${scriptPath} must export 'scenario' (defineScenario) or 'run(ctx)'`);
  }
  if (ownArgs.includes("--steps")) {
    console.log(sc ? sc.steps.map((s) => s.name).join("\n") : "(one run(), no named steps)");
    return 0;
  }
  if (only && !sc) {
    throw new SimRpcError("run", "only", `${path.basename(scriptPath)} is one run() with no named steps; --only works on scenarios that export 'scenario' (see scenarios/live-mod-add.ts)`);
  }

  const socketPath = socket ?? (testmap ? testmapSocketPath(testmap) : "");
  let client = await connectTestmap({ testmap, socket, stage: !ownArgs.includes("--no-stage") });
  let reconnects = 0;
  const cleanups: Array<() => Promise<void>> = [];
  const t0 = performance.now();
  const base = { script: path.basename(scriptPath), testmap, ...(only ? { only } : {}) };

  const { steps, step } = makeStepper((log) => {
    const res = log.ok ? (log.result === undefined ? "" : ` ${JSON.stringify(log.result).slice(0, 300)}`) : ` ${log.error}`;
    process.stderr.write(`[sim step] ${log.step} ${log.ok ? "ok" : "FAIL"} ${log.ms} ms${res}\n`);
    if (outFile) writeJsonAtomic(outFile, { ...base, pass: null, running: true, steps });
  });
  const ctx: SimScenarioContext = {
    client,
    testmap,
    socketPath,
    contentDir,
    args: scenarioArgs,
    steps,
    step,
    cleanup(cb) {
      cleanups.push(cb);
    },
    async reopen() {
      reconnects += client.reconnects;
      client.close();
      client = await connectTestmap({ testmap, socket, stage: false });
      ctx.client = client;
      return client;
    },
  };

  let result: SimScenarioResult | null = null;
  let failure: string | null = null;
  try {
    result = sc ? await runSteps(sc, ctx, only) : await fn!(ctx);
  } catch (err) {
    failure = err instanceof Error ? err.message : String(err);
  } finally {
    for (const cb of cleanups.reverse()) {
      try {
        await cb();
      } catch (e) {
        console.error(`[sim cleanup warning] ${(e as Error).message}`);
      }
    }
    client.close();
  }

  const totalMs = Math.round((performance.now() - t0) * 10) / 10;
  const pass = Boolean(result?.pass) && failure === null;
  const payload = {
    ...base,
    pass,
    totalMs,
    reconnects: reconnects + client.reconnects,
    ...(result ? { name: result.name, metrics: result.metrics, notes: result.notes ?? [] } : {}),
    ...(failure ? { error: failure } : {}),
    steps,
  };

  if (outFile) writeJsonAtomic(outFile, payload);
  if (asJson) {
    console.log(JSON.stringify(payload, null, 2));
  } else {
    const label = result?.name ?? path.basename(scriptPath);
    console.log(`[sim run] ${label}: ${pass ? "PASS" : "FAIL"} (${totalMs} ms, ${steps.length} steps${reconnects + client.reconnects ? `, ${reconnects + client.reconnects} reconnects` : ""})`);
    if (result?.metrics) {
      for (const [k, v] of Object.entries(result.metrics)) {
        console.log(`  ${k}: ${typeof v === "object" ? JSON.stringify(v) : String(v)}`);
      }
    }
    for (const n of result?.notes ?? []) console.log(`  note: ${n}`);
    if (failure) console.error(`  FAILED: ${failure}`);
    if (outFile) console.log(`  json: ${outFile}`);
  }
  return pass ? 0 : 1;
}

/** Turns `sim eval` source into an async function body: a bare expression is returned. */
export function evalBody(src: string): string {
  const t = src.trim();
  if (/(^|[;\n{}]\s*)return\b/.test(t) || t.includes(";") || t.includes("\n")) return t;
  return `return (${t});`;
}

/** CLI handler for `openark sim eval --testmap <name> '<js>'`: one-off probes in one call (`c` is the
 *  SimClient, `player` the stand-in player module, `log` writes to stderr; `await` works). */
export async function cmdSimEval(args: string[]): Promise<number> {
  const testmap = getFlag(args, "--testmap") ?? null;
  const socket = getFlag(args, "--socket") ?? null;
  const positional: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (OWN_VALUE_FLAGS.has(a)) {
      i++;
      continue;
    }
    if (a.startsWith("--")) continue;
    positional.push(a);
  }
  const src = positional.join(" ");
  if (!src) {
    console.error(`usage: openark sim eval (--testmap <name> | --socket <path>) '<js>'   e.g. 'await c.findActors({ class: "Forge_C" })'`);
    return 2;
  }
  const player = await import("./player.ts");
  const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor as new (...a: string[]) => (...v: unknown[]) => Promise<unknown>;
  const body = new AsyncFunction("c", "player", "log", evalBody(src));
  const client = await connectTestmap({ testmap, socket, stage: !args.includes("--no-stage") });
  try {
    const out = await body(client, player, (...m: unknown[]) => console.error(...m));
    console.log(JSON.stringify(out ?? null, null, 2));
    return 0;
  } finally {
    client.close();
  }
}

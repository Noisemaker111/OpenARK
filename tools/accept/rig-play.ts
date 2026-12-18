// Composable, event-driven rig play scripts: `bun tools/accept/rig.ts play [--slot rig-1|rig-2|rig-3] [--owner <who>]
// [--fps <N>] [--password <pw>] [--dry-run] [--json] <step>...` (Stage 124).
//
// One command replaces hand-rolled keepalive daemons and chained one-off `game` calls: steps run in order
// against the running rig ARK through OpenARK.exe (`game state/join/spawn/move/look/console/screenshot/wait/events`),
// fail fast with the step index, command and stderr, and print one compact timing table (or JSON with --json).
// `wait-reconnect` is event-driven (`game events --follow`), never a blind sleep: it records the position before,
// watches for the client leaving the world (or the server session changing) and returning, then reports the exact
// 3D delta in cm and the reconnect time. This module never launches ShooterGame.exe; the runner is injected.

import { RIG_SLOTS, type RigSlotName } from "./lease.ts";

export type PlaySlot = RigSlotName;
export const PLAY_SLOTS: PlaySlot[] = [...RIG_SLOTS];
export const DEFAULT_PLAY_FPS = 60;
export const DEFAULT_RECONNECT_TIMEOUT_S = 90;
export const DIRECTIONS = ["forward", "back", "left", "right"] as const;
export type WalkDirection = (typeof DIRECTIONS)[number];

/** Injected OpenARK.exe runner: resolves with stdout on success, throws with stderr-bearing text on failure. */
export type OpenArkRunner = (args: string[], opts?: { stdin?: string }) => string | Promise<string>;

export type PlayStep =
  | { kind: "join"; target: string }
  | { kind: "spawn" }
  | { kind: "walk"; seconds: number; direction: WalkDirection }
  | { kind: "look"; yaw: number; pitch: number | null }
  | { kind: "say"; text: string }
  | { kind: "console"; command: string }
  | { kind: "pos" }
  | { kind: "state" }
  | { kind: "shot"; path: string }
  | { kind: "wait-reconnect"; timeoutS: number };

export interface PlayCli {
  slot?: PlaySlot;
  owner?: string;
  fps: number;
  password?: string;
  dryRun: boolean;
  json: boolean;
  steps: PlayStep[];
}

export interface GameStateView {
  phase: string | null;
  map: string | null;
  server: string | null;
  pos: [number, number, number] | null;
  fps: number | null;
  level: number | null;
  health: number | null;
}

export interface PlayStepResult {
  i: number;
  step: string;
  kind: string;
  ok: boolean;
  seconds: number;
  commands: string[][];
  detail?: string;
  data?: Record<string, unknown>;
}

export interface PlayReport {
  ok: boolean;
  dryRun: boolean;
  slot: PlaySlot | null;
  fps: number;
  steps: PlayStepResult[];
  error?: string;
}

export class PlayParseError extends Error {}
export class PlayStepError extends Error {
  constructor(
    message: string,
    readonly index: number,
    readonly step: string,
    readonly command: string,
    readonly results: PlayStepResult[],
  ) {
    super(message);
    this.name = "PlayStepError";
  }
}

const num = (raw: string, what: string): number => {
  const n = Number(raw);
  if (raw.trim() === "" || !Number.isFinite(n)) throw new PlayParseError(`${what} needs a number (got '${raw}')`);
  return n;
};

function parseTarget(raw: string): string {
  const i = raw.lastIndexOf(":");
  const host = i > 0 ? raw.slice(0, i) : "";
  const port = i > 0 ? Number(raw.slice(i + 1)) : NaN;
  if (!host || !raw.slice(i + 1) || !Number.isInteger(port) || port < 1 || port > 65535) {
    throw new PlayParseError(`join needs <host:query_port> (got '${raw}')`);
  }
  return raw;
}

/** Parse one step token; `say:`/`console:`/`shot:` keep everything after the first colon verbatim. */
export function parsePlayStep(raw: string): PlayStep {
  const colon = raw.indexOf(":");
  const head = colon < 0 ? raw : raw.slice(0, colon);
  const rest = colon < 0 ? "" : raw.slice(colon + 1);
  switch (head) {
    case "join": return { kind: "join", target: parseTarget(rest.trim()) };
    case "spawn":
      if (colon >= 0) throw new PlayParseError(`spawn takes no argument (got '${raw}')`);
      return { kind: "spawn" };
    case "walk": {
      if (!rest) throw new PlayParseError("walk needs seconds: walk:<sec>[:forward|back|left|right]");
      const [s, dir] = rest.split(":");
      const seconds = num(s!, "walk seconds");
      if (seconds <= 0 || seconds > 60) throw new PlayParseError(`walk seconds must be > 0 and <= 60 (game move holds at most 60 s; got ${seconds})`);
      if (dir !== undefined && !(DIRECTIONS as readonly string[]).includes(dir)) throw new PlayParseError(`walk direction must be one of ${DIRECTIONS.join(", ")} (got '${dir}')`);
      return { kind: "walk", seconds, direction: (dir as WalkDirection | undefined) ?? "forward" };
    }
    case "look": {
      if (!rest) throw new PlayParseError("look needs a yaw: look:<yaw>[:<pitch>]");
      const [y, p] = rest.split(":");
      return { kind: "look", yaw: num(y!, "look yaw"), pitch: p !== undefined && p !== "" ? num(p, "look pitch") : null };
    }
    case "say":
      if (!rest) throw new PlayParseError("say needs text: say:<text>");
      return { kind: "say", text: rest };
    case "console":
      if (!rest) throw new PlayParseError("console needs a command: console:<cmd>");
      return { kind: "console", command: rest };
    case "pos":
      if (colon >= 0) throw new PlayParseError(`pos takes no argument (got '${raw}')`);
      return { kind: "pos" };
    case "state":
      if (colon >= 0) throw new PlayParseError(`state takes no argument (got '${raw}')`);
      return { kind: "state" };
    case "shot":
      if (!rest) throw new PlayParseError("shot needs a path: shot:<path>");
      return { kind: "shot", path: rest };
    case "wait-reconnect": {
      const timeoutS = rest === "" ? DEFAULT_RECONNECT_TIMEOUT_S : num(rest, "wait-reconnect timeout");
      if (timeoutS <= 0) throw new PlayParseError(`wait-reconnect timeout must be > 0 (got ${timeoutS})`);
      return { kind: "wait-reconnect", timeoutS };
    }
    default:
      throw new PlayParseError(`unknown play step '${raw}': use join:<host:qport>, spawn, walk:<sec>[:<dir>], look:<yaw>[:<pitch>], say:<text>, console:<cmd>, pos, state, shot:<path>, wait-reconnect[:<sec>]`);
  }
}

export function parsePlaySteps(raw: string[]): PlayStep[] {
  if (!raw.length) throw new PlayParseError("play needs at least one step (join:<host:qport>, spawn, walk:<sec>, say:<text>, shot:<path>, wait-reconnect, ...)");
  return raw.map((s, i) => {
    try { return parsePlayStep(s); } catch (e) { throw new PlayParseError(`step ${i + 1} '${s}': ${(e as Error).message}`); }
  });
}

/** Canonical one-line rendering of a step, used in tables and errors. */
export function stepText(step: PlayStep): string {
  switch (step.kind) {
    case "join": return `join:${step.target}`;
    case "spawn": return "spawn";
    case "walk": return `walk:${step.seconds}:${step.direction}`;
    case "look": return step.pitch === null ? `look:${step.yaw}` : `look:${step.yaw}:${step.pitch}`;
    case "say": return `say:${step.text}`;
    case "console": return `console:${step.command}`;
    case "pos": return "pos";
    case "state": return "state";
    case "shot": return `shot:${step.path}`;
    case "wait-reconnect": return `wait-reconnect:${step.timeoutS}`;
  }
}

/** Play flags may appear anywhere before `--`; everything else is a step. */
export function parsePlayArgs(argv: string[]): PlayCli {
  let slot: PlaySlot | undefined;
  let owner: string | undefined;
  let fps = DEFAULT_PLAY_FPS;
  let password: string | undefined;
  let dryRun = false;
  let json = false;
  const raw: string[] = [];
  let literal = false;
  const take = (flag: string, i: number): string => {
    const eq = argv[i]!.startsWith(`${flag}=`) ? argv[i]!.slice(flag.length + 1) : undefined;
    const v = eq ?? argv[i + 1];
    if (v === undefined || v === "") throw new PlayParseError(`${flag} needs a value`);
    return v;
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (literal) { raw.push(a); continue; }
    if (a === "--") { literal = true; continue; }
    if (a === "--dry-run") { dryRun = true; continue; }
    if (a === "--json") { json = true; continue; }
    const flag = a.startsWith("--") ? a.split("=")[0]! : "";
    if (["--slot", "--owner", "--fps", "--password"].includes(flag)) {
      const v = take(flag, i);
      if (!a.includes("=")) i++;
      if (flag === "--slot") {
        if (!PLAY_SLOTS.includes(v as PlaySlot)) throw new PlayParseError(`--slot must be one of ${PLAY_SLOTS.join(", ")} (got ${v})`);
        slot = v as PlaySlot;
      } else if (flag === "--owner") owner = v;
      else if (flag === "--password") password = v;
      else {
        fps = num(v, "--fps");
        if (!Number.isInteger(fps) || fps <= 0 || fps > 240) throw new PlayParseError(`--fps must be a whole number 1..240 (got ${v})`);
      }
      continue;
    }
    if (a.startsWith("--")) throw new PlayParseError(`unknown play flag '${a}' (supported: --slot, --owner, --fps, --password, --dry-run, --json)`);
    raw.push(a);
  }
  return { slot, owner, fps, password, dryRun, json, steps: parsePlaySteps(raw) };
}

const asPos = (v: unknown): [number, number, number] | null =>
  Array.isArray(v) && v.length >= 3 && v.slice(0, 3).every((n) => typeof n === "number" && Number.isFinite(n))
    ? [v[0] as number, v[1] as number, v[2] as number] : null;

const asNum = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** `game state --json` (an AgentResponse wrapping GameState, or a bare GameState) -> flat view. Unknown fields become null. */
export function parseGameState(text: string): GameStateView {
  let v: unknown;
  try { v = JSON.parse(text); } catch { throw new Error(`game state did not answer JSON: ${text.trim().slice(-300) || "(no output)"}`); }
  const root = (v && typeof v === "object" ? v : {}) as Record<string, unknown>;
  const s = (root.state && typeof root.state === "object" ? root.state : root) as Record<string, unknown>;
  const player = (s.player && typeof s.player === "object" ? s.player : {}) as Record<string, unknown>;
  let health = asNum(s.health);
  if (health === null && Array.isArray(player.stats)) {
    for (const e of player.stats as unknown[]) {
      if (Array.isArray(e) && e[0] === "health") { health = asNum(e[1]) ?? asNum(Array.isArray(e[1]) ? e[1][0] : null); break; }
    }
  }
  return {
    phase: typeof s.phase === "string" ? s.phase : null,
    map: typeof s.map === "string" ? s.map : null,
    server: typeof s.server === "string" ? s.server : null,
    pos: asPos(s.location) ?? asPos(s.pos),
    fps: asNum(s.fps),
    level: asNum(player.level) ?? asNum(s.level),
    health,
  };
}

export function formatPos(pos: [number, number, number] | null): string {
  return pos ? `[${pos.map((n) => Math.round(n * 100) / 100).join(", ")}]` : "(no position)";
}

export function deltaCm(a: [number, number, number] | null, b: [number, number, number] | null): number | null {
  if (!a || !b) return null;
  return Math.hypot(b[0] - a[0], b[1] - a[1], b[2] - a[2]);
}

/** Commands as printed anywhere user-visible: the join password is never shown. */
export function maskCommands(commands: string[][]): string[][] {
  return commands.map((c) => c.map((a, i) => (a === "--password" && i + 1 < c.length ? a : c[i - 1] === "--password" ? "***" : a)));
}

const cmdText = (c: string[]): string => c.join(" ");

interface RunCtx {
  runner: OpenArkRunner;
  fps: number;
  password?: string;
  now: () => number;
  calls: string[][];
}

/** Run one game command, recording its exact argv (real password included; masked only when reported). */
async function run(ctx: RunCtx, args: string[]): Promise<string> {
  ctx.calls.push(args);
  return String(await ctx.runner(args));
}

async function stateOf(ctx: RunCtx): Promise<GameStateView> {
  return parseGameState(await run(ctx, ["game", "state", "--json"]));
}

function walkArgs(step: Extract<PlayStep, { kind: "walk" }>): string[] {
  const axis = step.direction === "forward" ? ["--forward", "1"]
    : step.direction === "back" ? ["--forward", "-1"]
    : step.direction === "right" ? ["--right", "1"] : ["--right", "-1"];
  return ["game", "move", ...axis, "--ms", String(Math.round(step.seconds * 1000))];
}

/** Events from `game events --follow`: one JSON event per line, or one {events:[...]} object. */
export function parseEvents(text: string): Array<{ kind?: string; value?: string }> {
  const out: Array<{ kind?: string; value?: string }> = [];
  for (const line of text.split(/\r?\n/)) {
    const t = line.trim();
    if (!t.startsWith("{")) continue;
    try {
      const v = JSON.parse(t) as { kind?: string; value?: string; events?: Array<{ kind?: string; value?: string }> };
      if (Array.isArray(v.events)) out.push(...v.events);
      else out.push(v);
    } catch { /* a partial streamed line: state probes below still decide */ }
  }
  return out;
}

const DEPARTURE_SCREENS = new Set(["loading", "connecting", "mod_download", "main_menu"]);
function sawDeparture(events: Array<{ kind?: string; value?: string }>): boolean {
  return events.some((e) => e.kind === "disconnected" || e.kind === "join_stage" ||
    (e.kind === "screen" && DEPARTURE_SCREENS.has(e.value ?? "")));
}

async function execStep(step: PlayStep, ctx: RunCtx): Promise<{ detail?: string; data?: Record<string, unknown> }> {
  switch (step.kind) {
    case "join": {
      const t0 = ctx.now();
      let before: GameStateView | null = null;
      try { before = await stateOf(ctx); } catch { before = null; }
      if (before?.phase !== "in_world") await run(ctx, ["game", "wait", "menu", "--timeout", "120"]);
      await run(ctx, ["game", "join", step.target, ...(ctx.password ? ["--password", ctx.password] : []), "--wait"]);
      let st = await stateOf(ctx);
      if (st.phase === "character_creation" || st.phase === "dead") {
        await run(ctx, ["game", "spawn"]);
        await run(ctx, ["game", "wait", "world", "--timeout", "120"]);
        st = await stateOf(ctx);
      }
      await run(ctx, ["game", "console", `t.MaxFPS ${ctx.fps}`]);
      st = await stateOf(ctx);
      if (st.phase !== "in_world") throw new Error(`join ended in ${st.phase ?? "unknown"} on ${st.map ?? "unknown"}`);
      const joinS = Math.round(((ctx.now() - t0) / 1000) * 1000) / 1000;
      return {
        detail: `${st.phase ?? "?"} on ${st.map ?? "?"} at ${formatPos(st.pos)} (${joinS} s)`,
        data: { pos: st.pos, fps: st.fps, level: st.level, health: st.health, map: st.map, phase: st.phase, join_s: joinS, target: step.target },
      };
    }
    case "spawn":
      await run(ctx, ["game", "spawn"]);
      await run(ctx, ["game", "wait", "world", "--timeout", "120"]);
      return { detail: "in the world" };
    case "walk": {
      const before = await stateOf(ctx);
      await run(ctx, walkArgs(step));
      const after = await stateOf(ctx);
      const moved = deltaCm(before.pos, after.pos);
      return {
        detail: `${formatPos(after.pos)} (moved ${moved === null ? "?" : `${Math.round(moved * 100) / 100} cm`})`,
        data: { pos: after.pos, pos_before: before.pos, moved_cm: moved, seconds: step.seconds, direction: step.direction },
      };
    }
    case "look":
      await run(ctx, ["game", "look", "--yaw", String(step.yaw), ...(step.pitch === null ? [] : ["--pitch", String(step.pitch)])]);
      return { detail: `yaw ${step.yaw}${step.pitch === null ? "" : ` pitch ${step.pitch}`}` };
    case "say":
      await run(ctx, ["game", "console", `say ${step.text}`]);
      return { detail: `say ${step.text}` };
    case "console":
      await run(ctx, ["game", "console", step.command]);
      return { detail: step.command };
    case "pos":
    case "state": {
      const st = await stateOf(ctx);
      return {
        detail: `${formatPos(st.pos)} fps ${st.fps ?? "?"} level ${st.level ?? "?"} health ${st.health ?? "?"} phase ${st.phase ?? "?"}`,
        data: { pos: st.pos, fps: st.fps, level: st.level, health: st.health, map: st.map, phase: st.phase, server: st.server },
      };
    }
    case "shot":
      await run(ctx, ["game", "screenshot", step.path]);
      return { detail: step.path };
    case "wait-reconnect": {
      const t0 = ctx.now();
      const before = await stateOf(ctx);
      let events: Array<{ kind?: string; value?: string }> = [];
      let eventsError: string | null = null;
      try {
        const text = await run(ctx, ["game", "events", "--follow", "--until", "screen:in_world", "--timeout", String(step.timeoutS), "--json"]);
        events = parseEvents(text);
      } catch (e) { eventsError = (e as Error).message; }
      const after = await stateOf(ctx);
      const reconnectS = Math.round(((ctx.now() - t0) / 1000) * 1000) / 1000;
      const serverChanged = before.server !== null && after.server !== null && before.server !== after.server;
      const delta = deltaCm(before.pos, after.pos);
      if (after.phase === "main_menu") {
        throw new Error(`wait-reconnect: client dropped to main_menu without reconnecting within ${step.timeoutS} s (phase ${after.phase})`);
      }
      if (after.phase !== "in_world") {
        throw new Error(`wait-reconnect: did not return to in_world within ${step.timeoutS} s (phase ${after.phase ?? "?"})`);
      }
      if (!sawDeparture(events) && !serverChanged) {
        throw new Error(`wait-reconnect: no disconnect or server change observed within ${step.timeoutS} s (still in_world${eventsError ? `; events: ${eventsError.split("\n")[0]}` : ""})`);
      }
      if (delta === null) throw new Error("wait-reconnect: game state gave no position before/after, so the exact delta is unknown");
      return {
        detail: `reconnected in ${reconnectS} s, delta ${Math.round(delta * 100) / 100} cm at ${formatPos(after.pos)}`,
        data: {
          pos_before: before.pos, pos_after: after.pos, delta_cm: Math.round(delta * 100) / 100,
          reconnect_s: reconnectS, server_before: before.server, server_after: after.server, phase: after.phase,
        },
      };
    }
  }
}

/** The commands a step would run, for --dry-run (conditional join branches listed in execution order, password masked). */
export function dryRunCommands(step: PlayStep, opts: { fps?: number; password?: string } = {}): string[][] {
  const fps = opts.fps ?? DEFAULT_PLAY_FPS;
  switch (step.kind) {
    case "join": return maskCommands([
      ["game", "state", "--json"],
      ["game", "wait", "menu", "--timeout", "120"],
      ["game", "join", step.target, ...(opts.password ? ["--password", opts.password] : []), "--wait"],
      ["game", "state", "--json"],
      ["game", "spawn"],
      ["game", "wait", "world", "--timeout", "120"],
      ["game", "console", `t.MaxFPS ${fps}`],
      ["game", "state", "--json"],
    ]);
    case "spawn": return [["game", "spawn"], ["game", "wait", "world", "--timeout", "120"]];
    case "walk": return [["game", "state", "--json"], walkArgs(step), ["game", "state", "--json"]];
    case "look": return [["game", "look", "--yaw", String(step.yaw), ...(step.pitch === null ? [] : ["--pitch", String(step.pitch)])]];
    case "say": return [["game", "console", `say ${step.text}`]];
    case "console": return [["game", "console", step.command]];
    case "pos": case "state": return [["game", "state", "--json"]];
    case "shot": return [["game", "screenshot", step.path]];
    case "wait-reconnect": return [
      ["game", "state", "--json"],
      ["game", "events", "--follow", "--until", "screen:in_world", "--timeout", String(step.timeoutS), "--json"],
      ["game", "state", "--json"],
    ];
  }
}

export interface ExecuteOpts {
  runner: OpenArkRunner;
  fps?: number;
  password?: string;
  dryRun?: boolean;
  slot?: PlaySlot | null;
  now?: () => number;
}

/** Run steps in order, fail-fast. Throws PlayStepError (with completed results) on the first failing step. */
export async function executePlaySteps(steps: PlayStep[], opts: ExecuteOpts): Promise<PlayReport> {
  const fps = opts.fps ?? DEFAULT_PLAY_FPS;
  const now = opts.now ?? (() => Date.now());
  const results: PlayStepResult[] = [];
  for (let i = 0; i < steps.length; i++) {
    const step = steps[i]!;
    const text = stepText(step);
    const t0 = now();
    const ctx: RunCtx = { runner: opts.runner, fps, password: opts.password, now, calls: [] };
    try {
      const commands = opts.dryRun
        ? dryRunCommands(step, { fps, password: opts.password })
        : maskCommands(ctx.calls);
      const out = opts.dryRun ? undefined : await execStep(step, ctx);
      results.push({
        i: i + 1, step: text, kind: step.kind, ok: true,
        seconds: Math.round(((now() - t0) / 1000) * 1000) / 1000,
        commands: opts.dryRun ? commands : maskCommands(ctx.calls),
        detail: opts.dryRun ? "dry-run (not executed)" : out?.detail,
        data: out?.data,
      });
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      const failedCmd = ctx.calls.length ? cmdText(maskCommands([ctx.calls[ctx.calls.length - 1]!])[0]!) : "(no command ran)";
      results.push({
        i: i + 1, step: text, kind: step.kind, ok: false,
        seconds: Math.round(((now() - t0) / 1000) * 1000) / 1000,
        commands: maskCommands(ctx.calls),
        detail: msg.split("\n")[0],
      });
      throw new PlayStepError(`step ${i + 1} '${text}' failed at \`${failedCmd}\`: ${msg}`, i + 1, text, failedCmd, results);
    }
  }
  return { ok: true, dryRun: opts.dryRun ?? false, slot: opts.slot ?? null, fps, steps: results };
}

/** One compact timing table: step, kind, seconds, detail. */
export function formatPlayTable(report: PlayReport): string {
  const lines = ["step | kind | seconds | detail"];
  for (const r of report.steps) {
    lines.push(`${r.i} ${r.step} | ${r.kind} | ${r.seconds.toFixed(3)} | ${r.ok ? "" : "FAILED "}${r.detail ?? ""}`);
  }
  return lines.join("\n");
}

export function formatPlayJson(report: PlayReport): string {
  return JSON.stringify(report, null, 2);
}

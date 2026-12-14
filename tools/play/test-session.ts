// test-session.ts — shared plumbing for the play suite (tools/play/*): process
// spawning, the resolved OpenARK.exe, VPS testmap ensuring, session state under
// the accept rig, and the error/result conventions every verb shares.
//
// Conventions (Stage 71 brief): every verb takes --json, prints one human line
// on success, names a next step on every error, exits non-zero on failure, and
// never prompts or stalls at a menu (game goto / game wait drive through).
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { dirname, join, resolve } from "node:path";
import * as rig from "../accept/rig.ts";

export const root = resolve(import.meta.dir, "../..");
const LOCAL = process.env.LOCALAPPDATA ?? "";

/** An error that always carries the exact next command for the user to run. */
export class PlayError extends Error {
  readonly next: string;
  readonly code: number;
  constructor(message: string, next = "", code = 1) {
    super(message);
    this.next = next;
    this.code = code;
  }
}

export function usageError(message: string, usage: string): PlayError {
  return new PlayError(message, usage, 2);
}

/** Print a failure (JSON or human + next step) and return the exit code. */
export function errOut(e: unknown, json: boolean): number {
  const err = e instanceof PlayError ? e : new PlayError(e instanceof Error ? e.message : String(e), "see `openark ps --json` for what is running");
  if (json) console.log(JSON.stringify({ ok: false, error: err.message, next: err.next || undefined }));
  else {
    console.error(`openark: ${err.message}`);
    if (err.next) console.error(`next: ${err.next}`);
  }
  return err.code;
}

/** Print a success result (JSON object or one human line) and return 0. */
export function outOk(json: boolean, obj: Record<string, unknown>, human: string): number {
  if (json) console.log(JSON.stringify({ ok: true, ...obj }));
  else console.log(human);
  return 0;
}

// ---------- generic flag parsing ----------

export interface ParsedFlags {
  bools: Set<string>;
  values: Map<string, string>;
  multi: Map<string, string[]>;
  positional: string[];
}

export const isHelp = (argv: string[]): boolean => argv.includes("--help") || argv.includes("-h");

/**
 * Parse `--flag`, `--flag value`, `--flag=value` against a spec. Unknown flags
 * are usage errors (never a prompt); `multi` flags collect every occurrence.
 */
export function parseFlags(argv: string[], spec: { bools?: string[]; values?: string[]; multi?: string[] }, usage: string): ParsedFlags {
  const bools = new Set(spec.bools ?? []);
  const values = new Set(spec.values ?? []);
  const multi = new Set(spec.multi ?? []);
  const out: ParsedFlags = { bools: new Set(), values: new Map(), multi: new Map(), positional: [] };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (!arg.startsWith("--") || arg === "--") {
      out.positional.push(arg);
      continue;
    }
    const eq = arg.indexOf("=");
    const name = (eq >= 0 ? arg.slice(2, eq) : arg.slice(2)).replace(/-/g, "_");
    const inline = eq >= 0 ? arg.slice(eq + 1) : undefined;
    if (bools.has(name)) {
      if (inline !== undefined) throw usageError(`--${name} takes no value`, usage);
      out.bools.add(name);
    } else if (values.has(name) || multi.has(name)) {
      const value = inline ?? argv[++i];
      if (value === undefined || (value.startsWith("--") && inline === undefined)) throw usageError(`--${name} needs a value`, usage);
      if (multi.has(name)) out.multi.set(name, [...(out.multi.get(name) ?? []), value]);
      else out.values.set(name, value);
    } else {
      throw usageError(`unknown option --${name}`, usage);
    }
  }
  return out;
}

export const wantsJson = (f: ParsedFlags): boolean => f.bools.has("json");

/** `--fps 30` / `--fps max`: a cap value, "max", or a usage error. Range 1..1000. */
export function parseFps(v: string): string {
  if (v === "max") return "max";
  if (!/^\d+$/.test(v)) throw new PlayError(`--fps needs a number or max, got '${v}'`, "example: openark launch client --test --fps 30");
  const n = Number(v);
  if (n < 1 || n > 1000) throw new PlayError(`--fps ${n} is out of range (1..1000 or max)`, "example: openark launch client --test --fps 30");
  return String(n);
}

/** `--res 1920x1080`: width x height, both sane. */
export function parseRes(v: string): { w: number; h: number } {
  const m = /^(\d{3,5})x(\d{3,5})$/.exec(v);
  if (!m) throw new PlayError(`--res needs WxH like 1920x1080, got '${v}'`, "example: openark launch client --test --res 1280x720");
  return { w: Number(m[1]), h: Number(m[2]) };
}

/** A UE4 map name for --map / local games (letters, digits, underscore). */
export function validMapName(v: string): string {
  if (!/^[A-Za-z0-9_]{1,64}$/.test(v)) throw new PlayError(`bad map name '${v}'`, "example: --map TheIsland");
  return v;
}

// ---------- process spawning ----------

export interface RunOut {
  code: number;
  out: string;
  err: string;
}

export function runCaptureSync(argv: string[], opts: { cwd?: string; env?: Record<string, string>; stdin?: string; timeoutMs?: number } = {}): RunOut {
  const p = Bun.spawnSync(argv, {
    cwd: opts.cwd ?? root,
    env: { ...process.env, ...opts.env },
    stdin: opts.stdin === undefined ? "ignore" : Buffer.from(opts.stdin),
    stdout: "pipe",
    stderr: "pipe",
    ...(opts.timeoutMs ? { timeout: opts.timeoutMs } : {}),
  });
  return { code: p.exitCode ?? -1, out: p.stdout.toString(), err: p.stderr.toString() };
}

/** First JSON value in a blob of CLI output (some verbs print log lines first). */
export function extractJson<T = unknown>(text: string): T | null {
  const trimmed = text.trim();
  if (!trimmed) return null;
  try {
    return JSON.parse(trimmed) as T;
  } catch {}
  const start = trimmed.search(/[[{]/);
  if (start < 0) return null;
  try {
    return JSON.parse(trimmed.slice(start)) as T;
  } catch {
    return null;
  }
}

/** `bun tools/openark.ts ...` from this checkout (the vps surface). */
export function runOpenark(args: string[], opts: { stdin?: string; timeoutMs?: number } = {}): RunOut {
  return runCaptureSync([process.execPath, join(root, "tools", "openark.ts"), ...args], opts);
}

export function sha256File12(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex").slice(0, 12);
}

// ---------- which OpenARK.exe ----------

let exeCache: string | null | undefined;
const fpsCache = new Map<string, boolean>();

/** The main checkout root (git common dir), so a worktree finds the shared target/. */
export function mainCheckoutRoot(): string {
  const r = runCaptureSync(["git", "-C", root, "rev-parse", "--path-format=absolute", "--git-common-dir", "--show-prefix"], { timeoutMs: 15_000 });
  const [common, prefix = ""] = r.code === 0 ? r.out.trimEnd().split(/\r?\n/) : [];
  return common ? resolve(common, "..", prefix) : root;
}

/** Built/installed OpenARK.exe for non-rig operations (Jon's install, play). */
export function resolveExe(): string | null {
  if (exeCache !== undefined) return exeCache;
  const main = mainCheckoutRoot();
  const candidates = [
    process.env.OPENARK_EXE,
    join(root, "target", "fast", "ark-patcher.exe"),
    join(root, "target", "release", "ark-patcher.exe"),
    join(main, "target", "fast", "ark-patcher.exe"),
    join(main, "target", "release", "ark-patcher.exe"),
    LOCAL ? join(LOCAL, "Programs", "OpenARK", "OpenARK.exe") : null,
    LOCAL ? join(LOCAL, "OpenARK", "OpenARK.exe") : null,
  ].filter((p): p is string => Boolean(p));
  exeCache = candidates.find((p) => existsSync(p)) ?? null;
  return exeCache;
}

/**
 * Does this exe's `launch` accept --fps (Stage 70)? Until that lands the flag
 * would be rejected, so callers capability-detect instead of guessing: the rig
 * path falls back to the rig ini FrameRateLimit, other paths say so plainly.
 */
export function exeSupportsFps(exe: string | null): boolean {
  if (!exe || !existsSync(exe)) return false;
  const hit = fpsCache.get(exe);
  if (hit !== undefined) return hit;
  const r = runCaptureSync([exe, "launch", "--help"], { timeoutMs: 15_000 });
  const ok = `${r.out}\n${r.err}`.includes("--fps");
  fpsCache.set(exe, ok);
  return ok;
}

export function runExeCapture(exe: string, args: string[], opts: { stdin?: string; timeoutMs?: number } = {}): RunOut {
  return runCaptureSync([exe, ...args], opts);
}

// ---------- rig game driving (any pid answers on its own pipe) ----------

export function rigGame(args: string[], stdin?: string): string {
  try {
    return rig.openark(args, [0, 1], stdin);
  } catch (e) {
    throw new PlayError(`rig OpenARK.exe failed: ${e instanceof Error ? e.message.split("\n")[0] : String(e)}`, "bun tools/accept/rig.ts install");
  }
}

export function rigGameJson<T = Record<string, unknown>>(args: string[], stdin?: string): T | null {
  try {
    return extractJson<T>(rig.openark([...args, "--json"], [0, 1], stdin));
  } catch {
    return null;
  }
}

export interface GameState {
  phase?: string;
  map?: string;
  server?: string;
  fps?: number;
  [k: string]: unknown;
}

export function gameState(pid: number): GameState | null {
  const j = rigGameJson<{ state?: GameState }>(["game", "state", "--pid", String(pid), "--timeout", "10"]);
  return j?.state ?? null;
}

export function gameUiScreen(pid: number): string | null {
  const j = rigGameJson<{ ui?: { screen?: string }; screen?: string }>(["game", "ui", "--pid", String(pid), "--timeout", "10"]);
  return j?.ui?.screen ?? j?.screen ?? null;
}

/**
 * Screenshot for a test game. The exe's window capture enumerates only the
 * current desktop, and its HighResShot path is known-dead (Stage 24.6), so a
 * hidden-desktop rig window cannot be captured short of an exe fix. We still
 * try the exe capture (it works if the game is visible), then HighResShot,
 * and return null honestly when neither lands — callers report the phase
 * from `game state` (the game's own answer) instead of a fake PNG path.
 */
export function takeScreenshot(pid: number, path: string): string | null {
  mkdirSync(dirname(path), { recursive: true });
  try {
    rig.openark(["game", "screenshot", path, "--pid", String(pid), "--timeout", "20"], [0, 1]);
  } catch {}
  if (existsSync(path)) return path;
  try {
    rig.openark(["game", "console", `HighResShot ${path}`, "--pid", String(pid), "--timeout", "20"], [0, 1]);
  } catch {
    return null;
  }
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (existsSync(path)) return path;
    Bun.sleepSync(500); // watch-run: ok — bounded file-arrival wait for HighResShot's PNG
  }
  return null;
}

/**
 * Wait for the game's phase via the payload's own event wait (`game wait`),
 * never a poll: the exe blocks until the world/menu event or its timeout,
 * and the stuck screen is named from `game ui` when it times out.
 */
export function waitForPhase(pid: number, want: "in_world" | "main_menu", timeoutMs: number): GameState {
  const what = want === "in_world" ? "world" : "menu";
  rigGame(["game", "wait", what, "--pid", String(pid), "--timeout", String(Math.max(1, Math.ceil(timeoutMs / 1000)))]);
  const st = gameState(pid);
  if (st?.phase === want) return st;
  const screen = gameUiScreen(pid) ?? st?.phase ?? "unknown";
  throw new PlayError(
    `game did not reach ${want} in ${Math.round(timeoutMs / 1000)}s (stuck at screen ${screen}${st?.map ? `, map ${st.map}` : ""})`,
    `openark ps; tail ${rig.rigLog()}`,
  );
}

// ---------- testmaps on the VPS ----------

/** Canonical staging testmap name (mirrors ark-render/tools/lib/env.ts stageTestmapName). */
export function stageTestmapName(mapArg: string): string {
  return `stage-${mapArg.toLowerCase().replace(/[^a-z0-9]/g, "")}`;
}

export interface TestmapInfo {
  name: string;
  map: string;
  ip: string;
  gamePort: number;
  queryPort: number;
  serverPassword: string;
  state: string;
  mods: string[];
  owner: string;
  stateDir: string;
}

export interface TestmapStatus {
  name?: string;
  map?: string;
  game_port?: number;
  query_port?: number;
  server_password?: string;
  state?: string;
  mods?: string[];
  owner?: string;
  state_dir?: string;
}

export function vpsIp(): string {
  const r = runCaptureSync(["ssh", "-G", "ark"], { timeoutMs: 10_000 });
  const line = r.out.split(/\r?\n/).find((l) => l.startsWith("hostname "));
  const ip = line?.slice("hostname ".length).trim();
  return ip && /^\d+\.\d+\.\d+\.\d+$/.test(ip) ? ip : "147.135.6.166";
}

export function getTestmapStatus(name: string): TestmapStatus | null {
  const r = runOpenark(["vps", "testmap", "status", name, "--json"], { timeoutMs: 60_000 });
  if (r.code !== 0) return null;
  return extractJson<TestmapStatus>(r.out);
}

function toInfo(st: TestmapStatus): TestmapInfo {
  return {
    name: st.name ?? "",
    map: st.map ?? "",
    ip: vpsIp(),
    gamePort: st.game_port ?? 0,
    queryPort: st.query_port ?? 0,
    serverPassword: st.server_password ?? "",
    state: st.state ?? "",
    mods: st.mods ?? [],
    owner: st.owner ?? "",
    stateDir: st.state_dir ?? "",
  };
}

/** Block on the VPS's own event wait (`openark vps wait <name> ready`) until online. */
async function waitTestmapReady(name: string, deadlineMs: number): Promise<TestmapStatus> {
  let last: TestmapStatus | null = null;
  for (;;) {
    const remaining = deadlineMs - Date.now();
    if (remaining <= 0) break;
    runOpenark(["vps", "wait", name, "ready"], { timeoutMs: Math.min(120_000, remaining) });
    last = getTestmapStatus(name);
    if (last?.state === "online") return last;
  }
  throw new PlayError(`testmap ${name} did not come online (last state: ${last?.state ?? "unknown"})`, "openark ps; openark vps testmap list");
}

export interface EnsureTestmapOpts {
  mods?: string;
  testmap?: string;
  timeoutS?: number;
}

/**
 * Bring the stage testmap for `map` online (or reuse it), event-waited via
 * `openark vps wait`. Fresh copies come from the live map's save (--from-save,
 * the staging-gate semantics). A running testmap for another map is refused,
 * never stolen.
 */
export async function ensureTestmap(map: string, opts: EnsureTestmapOpts = {}): Promise<TestmapInfo> {
  const name = opts.testmap ?? stageTestmapName(map);
  const deadline = Date.now() + (opts.timeoutS ?? 600) * 1000;
  const wantMods = opts.mods?.split(",").map((s) => s.trim()).filter(Boolean).sort();

  const check = (st: TestmapStatus): TestmapInfo => {
    if ((st.map ?? "").toLowerCase() !== map.toLowerCase()) {
      throw new PlayError(`testmap ${name} runs ${st.map ?? "?"}, not ${map}`, `openark stop --testmap ${name} first`);
    }
    if (wantMods?.length) {
      const have = [...(st.mods ?? [])].sort();
      if (JSON.stringify(have) !== JSON.stringify(wantMods)) {
        throw new PlayError(`testmap ${name} has mods [${have.join(",")}], not [${wantMods.join(",")}]`, `openark stop --testmap ${name}, then relaunch with --mods`);
      }
    }
    return toInfo(st);
  };

  let st = getTestmapStatus(name);
  if (st?.state === "online") return check(st);
  if (st?.state === "starting") return check(await waitTestmapReady(name, deadline));

  const upArgs = ["vps", "testmap", "up", name, "--from-save", map, "--owner", "play", "--wait"];
  if (opts.mods) upArgs.push("--mods", opts.mods);
  const r = runOpenark(upArgs, { timeoutMs: Math.max(30_000, deadline - Date.now()) });
  st = getTestmapStatus(name);
  if (!st) {
    throw new PlayError(`testmap up failed for ${name}: ${(r.err || r.out).trim().split(/\r?\n/).slice(-2).join("; ") || `exit ${r.code}`}`, "openark ps; openark vps testmap list");
  }
  if (st.state !== "online") st = await waitTestmapReady(name, deadline);
  return check(st);
}

/** Apply one live setting to a testmap only (its own live-settings.kv, never the cluster's). */
export function applyTestmapSetting(tm: TestmapInfo, key: string, value: string): void {
  if (!/^[A-Za-z0-9_.-]+$/.test(key) || /[\s'"]/.test(value)) {
    throw new PlayError(`bad --set ${key}=${value}`, "example: openark launch server --test --map TheIsland --set TamingSpeedMultiplier=3");
  }
  const file = `${tm.stateDir}/live-settings.kv`;
  const line = `${key}=${value}`;
  const r = runOpenark(["vps", "sh", "--cmd", `printf '%s\\n' '${line}' >> '${file}'`], { timeoutMs: 60_000 });
  if (r.code !== 0) {
    throw new PlayError(`could not write ${line} to ${file}: ${(r.err || r.out).trim().split(/\r?\n/).slice(-1)[0] ?? ""}`, `openark vps sh --cmd "cat ${file}"`);
  }
}

// ---------- play session state (under the rig) ----------

export interface PlaySession {
  pid: number | null;
  testmap: string | null;
  map: string;
  server: string | null;
  fpsCap: string | null;
  startedAt: string;
}

const sessionPath = () => join(rig.rigHome, "play-session.json");

export function readSession(): PlaySession | null {
  try {
    return JSON.parse(readFileSync(sessionPath(), "utf8")) as PlaySession;
  } catch {
    return null;
  }
}

export function writeSession(s: PlaySession): void {
  mkdirSync(rig.rigHome, { recursive: true });
  writeFileSync(sessionPath(), JSON.stringify(s, null, 1));
}

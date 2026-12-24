#!/usr/bin/env bun
// rust-loop — local checks for the pure-Rust ark-server (`bun.exe tools/openark.ts rust-loop`).
//
//   quick   compare existing stock layouts offline, optionally check startup tables.
//   focus   exact Rust tests and typed comparator checks, optionally on save.
//   check   ark-server lib tests (+ whole-save audit test), wire-pdb-lint, hygiene-check.
//   audit   offline whole-save audit scorecard (wire_contract_audit if present, else real_save_audit).
//   serve   build ark-server, copy a save into an isolated scratch dir, boot on loopback isolated
//           ports, wait event-driven for the ready line. The source save is never modified.
//   status  tracked scratch server: alive?, uptime, ports, last log lines.
//   stop    terminate the tracked scratch server PID only, remove state.json.
//
// Cross-platform: on win32 the tools are cargo.exe/bun.exe/ark-server.exe, elsewhere cargo/bun/ark-server.
import { focus, focusUsage } from "./rust-focus.ts";
import { pidAlive } from "./lock.ts";
export { pidAlive };
import { quick, quickUsage } from "./rust-quick.ts";
import { spawn } from "node:child_process";
import { closeSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, unwatchFile, watch, watchFile, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";

export type RustLoopCommand = "check" | "audit" | "serve" | "status" | "stop" | "help";
export type CrateChoice = "ark-server" | "ark-server-net" | "ark-movement" | "all";

export interface CheckOpts { tests: string[]; crate: CrateChoice }
export interface AuditOpts { save?: string }
export interface ServeOpts {
  freshSave?: boolean;
  mods?: string;
  trace?: string;
  map: string;
  save?: string;
  content?: string;
  port: number;
  queryPort: number;
  rconPort: number;
  noBuild: boolean;
  noPhysics: boolean;
  foreground: boolean;
}
export interface ParsedArgs {
  command: RustLoopCommand;
  check: CheckOpts;
  audit: AuditOpts;
  serve: ServeOpts;
}

export const USAGE = `usage: openark rust-loop <subcommand> [flags]

Local checks for the pure-Rust ark-server with per-step timings.

  plan
      Show the saved offline score, ordered work and numeric completion criteria.
  score [--refresh | --json]
      Regrade the last Island baseline or refresh it from pinned inputs offline.
      Exit 0 when a score was produced (differences are in the numbers), 2 when stale or blocked.
      During movement edits use openark stock-compare moves (all 4 captures, movement only, ~30 s).
  port [--refresh | --json | --tree | --subtree <Class::Function>]
      The movement scoreboard: every stock function under the ServerMove RPCs, SendClientAdjustment
      and UpdateSwimmingState, with its Rust port and whether it was checked line by line.
  port verify <Class::Function> --by <who> [--note <text> | --not-needed <reason>]
      Record a line-by-line check against the decompile. Editing the Rust port later marks it stale.
  drift [path...] [--json]
      Every float literal in server gameplay code checked against the decompiled stock
      function its comments cite: in-stock, not-in-stock, uncited. hygiene-check ratchets uncited.
  ${quickUsage}
      Compare source RPC numbers against saved layouts under target/net or named files.
      --api also builds the offline checker and compares Rust startup tables.
      Exit 1 for differences, 2 for incomplete evidence or invalid inputs. No game or host.
  ${focusUsage}
      Run exact Rust tests, comparator tests and strict tool type checks.
      Watch repeats the affected checks on save. This is local feedback only.
  check [--test <name>...] [--crate ark-server|ark-server-net|ark-movement|all]
      Local gate: cargo test --lib (+ whole-save audit test)
      for the chosen crate(s), then wire-pdb-lint, then hygiene-check.
      Never runs the full tools/check.ts gate.
  audit [--save <path>]
      Offline whole-save audit (wire_contract_audit if present, else
      real_save_audit); --save passes OPENARK_AUDIT_SAVE through.
  serve [--fresh-save] [--map TheIsland|Ragnarok|Aberration|Extinction|Genesis|Gen2] [--save|--from-save <path>] [--content <dir>] [--mods <id,id,...>] [--trace <jsonl>]
        [--port 7891] [--query-port 27091] [--rcon-port 32391]
        [--no-build] [--no-physics] [--foreground]
      Requires --from-save or a staged parity save. Copy the save (+ .arkprofile/.arktribe siblings) into
      target/rust-loop-scratch/<map>/ (source save never modified), boot on
      127.0.0.1 isolated ports, wait for the server-ready log line.
  status  Tracked scratch server state: alive?, uptime, ports, last log lines.
  stop    Terminate the tracked scratch server PID and remove state.json.
  --help  This text.`;

export function toolExe(name: string, platform: string = process.platform): string {
  return platform === "win32" ? `${name}.exe` : name;
}

/**
 * Prefer the real local `~/.cargo/bin/cargo.exe` on Windows so local fast-loop
 * builds, Windows `.exe` binaries, and local-save audits are never silently
 * routed to a remote Linux box by an `mbx` shim on PATH.
 */
export function resolveCargoExe(
  platform: string = process.platform,
  env: Record<string, string | undefined> = process.env,
  exists: (p: string) => boolean = existsSync,
): string {
  if (platform === "win32") {
    const home = env.USERPROFILE ?? env.HOME;
    if (home) {
      const localCargo = join(home, ".cargo", "bin", "cargo.exe");
      if (exists(localCargo)) return localCargo;
    }
  }
  return toolExe("cargo", platform);
}

function takeVal(args: string[], i: number, flag: string, inline?: string): { value: string; next: number } {
  if (inline !== undefined) return { value: inline, next: i };
  const v = args[i + 1];
  if (v === undefined) throw new Error(`missing value for ${flag}`);
  return { value: v, next: i + 1 };
}

/**
 * Canonical ASE server package names (the string ark-server loads and
 * `<package>.ark` saves carry), keyed by lowercase alias. `Aberration` is the
 * display name players use; the server package is `Aberration_P`, and
 * `Genesis2` loads as `Gen2`. Unknown names pass through unchanged so custom
 * map names keep working. Mirrors `ark-server-abi` maps.rs.
 */
export const CANONICAL_MAPS: Readonly<Record<string, string>> = {
  theisland: "TheIsland",
  "the island": "TheIsland",
  thecenter: "TheCenter",
  "the center": "TheCenter",
  scorchedearth_p: "ScorchedEarth_P",
  scorchedearth: "ScorchedEarth_P",
  "scorched earth": "ScorchedEarth_P",
  ragnarok: "Ragnarok",
  aberration_p: "Aberration_P",
  aberration: "Aberration_P",
  extinction: "Extinction",
  valguero_p: "Valguero_P",
  valguero: "Valguero_P",
  genesis: "Genesis",
  "genesis part 1": "Genesis",
  gen2: "Gen2",
  genesis2: "Gen2",
  "genesis part 2": "Gen2",
  crystalisles: "CrystalIsles",
  "crystal isles": "CrystalIsles",
  lostisland: "LostIsland",
  "lost island": "LostIsland",
  fjordur: "Fjordur",
};

export function canonicalMapName(name: string): string {
  const key = name.trim().toLowerCase();
  return CANONICAL_MAPS[key] ?? name.trim();
}

function parsePort(flag: string, v: string): number {
  const n = Number(v);
  if (!Number.isInteger(n) || n < 1 || n > 65535) throw new Error(`${flag} must be a port 1-65535, got "${v}"`);
  return n;
}

export function parseRustLoopArgs(argv: string[]): ParsedArgs {
  const check: CheckOpts = { tests: [], crate: "ark-server" };
  const audit: AuditOpts = {};
  const serve: ServeOpts = {
    map: "TheIsland", port: 7891, queryPort: 27091, rconPort: 32391,
    noBuild: false, noPhysics: false, foreground: false,
  };
  let command: RustLoopCommand = "help";
  const args = [...argv];
  if (args.length === 0 || args[0] === "--help" || args[0] === "-h" || args[0] === "help") {
    if (args.length > 1 && args[0] !== "--help" && args[0] !== "-h") throw new Error(`unknown flag "${args[1]}" for help`);
    return { command: "help", check, audit, serve };
  }
  const head = args.shift()!;
  if (head === "check" || head === "audit" || head === "serve" || head === "status" || head === "stop") command = head;
  else throw new Error(`unknown subcommand "${head}"\n${USAGE}`);

  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    const eq = arg.indexOf("=");
    const flag = eq > 0 && arg.startsWith("--") ? arg.slice(0, eq) : arg;
    const inline = eq > 0 && arg.startsWith("--") ? arg.slice(eq + 1) : undefined;
    const val = (f: string) => { const r = takeVal(args, i, f, inline); i = r.next; return r.value; };

    if (command === "check") {
      if (flag === "--test") { for (const t of val(flag).split(",").map((s) => s.trim()).filter(Boolean)) check.tests.push(t); continue; }
      if (flag === "--crate") {
        const v = val(flag);
        if (v !== "ark-server" && v !== "ark-server-net" && v !== "ark-movement" && v !== "all") throw new Error(`--crate must be ark-server|ark-server-net|ark-movement|all, got "${v}"`);
        check.crate = v;
        continue;
      }
      throw new Error(`unknown flag "${flag}" for check\n${USAGE}`);
    }
    if (command === "audit") {
      if (flag === "--save") { audit.save = val(flag); continue; }
      throw new Error(`unknown flag "${flag}" for audit\n${USAGE}`);
    }
    if (command === "serve") {
      if (flag === "--map") { serve.map = canonicalMapName(val(flag)); continue; }
      if (flag === "--save" || flag === "--from-save") { serve.save = val(flag); continue; }
      if (flag === "--content") { serve.content = val(flag); continue; }
      if (flag === "--mods") {
        const ids = val(flag);
        if (!/^[1-9]\d*(,[1-9]\d*)*$/.test(ids)) throw new Error("expected comma-separated Workshop IDs");
        serve.mods = ids;
        continue;
      }
      if (flag === "--fresh-save") { serve.freshSave = true; continue; }
      if (flag === "--trace") { serve.trace = val(flag); continue; }
      if (flag === "--port") { serve.port = parsePort(flag, val(flag)); continue; }
      if (flag === "--query-port") { serve.queryPort = parsePort(flag, val(flag)); continue; }
      if (flag === "--rcon-port") { serve.rconPort = parsePort(flag, val(flag)); continue; }
      if (flag === "--no-build" && inline === undefined) { serve.noBuild = true; continue; }
      if (flag === "--no-physics" && inline === undefined) { serve.noPhysics = true; continue; }
      if (flag === "--foreground" && inline === undefined) { serve.foreground = true; continue; }
      throw new Error(`unknown flag "${flag}" for serve\n${USAGE}`);
    }
    // status / stop take no flags
    throw new Error(`unknown flag "${flag}" for ${command}\n${USAGE}`);
  }
  return { command, check, audit, serve };
}

// ---------- timing ----------

export interface StepTiming { name: string; ms: number; ok: boolean; code?: number }

export function formatTimingSummary(command: string, steps: StepTiming[], totalMs: number, ok: boolean): string {
  const parts = steps.map((s) => `${s.name} ${Math.round(s.ms)}ms ${s.ok ? "ok" : `FAIL(${s.code ?? "?"})`}`);
  return `rust-loop ${command}: ${parts.length ? parts.join(" | ") + " | " : ""}total ${Math.round(totalMs)}ms ${ok ? "PASS" : "FAIL"}`;
}

type Runner = (argv: string[], cwd: string, env?: Record<string, string>) => Promise<{ code: number; ms: number }>;

const inheritRunner: Runner = (argv, cwd, env) =>
  new Promise((res) => {
    const t0 = performance.now();
    const p = Bun.spawn(argv, { cwd, stdout: "inherit", stderr: "inherit", env: env ? { ...process.env, ...env } : process.env });
    p.exited.then((code) => res({ code, ms: performance.now() - t0 }));
  });

// ---------- plans (pure, hermetically testable) ----------

export interface StepPlan { name: string; argv: string[]; env?: Record<string, string> }
export interface PlanDeps { root: string; platform?: string; exists?: (p: string) => boolean }

const ARK_SERVER_MANIFEST = "games/evolved/ark-server/Cargo.toml";
const ARK_SERVER_NET_MANIFEST = "games/evolved/ark-server-net/Cargo.toml";
const ARK_MOVEMENT_MANIFEST = "games/evolved/ark-movement/Cargo.toml";

/** The whole-save audit integration test that exists in this checkout, if any. */
export function auditTestTarget(root: string, exists: (p: string) => boolean = existsSync): string {
  const dir = join(root, "games/evolved/ark-server/tests");
  if (exists(join(dir, "wire_contract_audit.rs"))) return "wire_contract_audit";
  return "real_save_audit";
}

export function planCheckSteps(opts: CheckOpts, deps: PlanDeps): StepPlan[] {
  const platform = deps.platform ?? process.platform;
  const exists = deps.exists ?? existsSync;
  const cargo = deps.platform ? toolExe("cargo", platform) : resolveCargoExe(platform, process.env, exists);
  const bun = toolExe("bun", platform);
  const steps: StepPlan[] = [];
  const crates = opts.crate === "all" ? ["ark-movement", "ark-server", "ark-server-net"] : [opts.crate];
  for (const crate of crates) {
    const manifest = crate === "ark-server-net" ? ARK_SERVER_NET_MANIFEST : crate === "ark-movement" ? ARK_MOVEMENT_MANIFEST : ARK_SERVER_MANIFEST;
    // ark-movement is outside the root workspace (`cargo test -p ark-movement` finds nothing) and keeps its suite in tests/.
    const argv = [cargo, "test", "--manifest-path", manifest, "--profile", "fast", "--target-dir", "target", ...(crate === "ark-movement" ? [] : ["--lib"])];
    if (crate === "ark-server") {
      argv.push("--test", auditTestTarget(deps.root, exists));
      for (const t of opts.tests) argv.push("--test", t);
    }
    steps.push({ name: `cargo-test-${crate}`, argv });
  }
  steps.push({ name: "wire-pdb-lint", argv: [bun, "tools/wire-pdb-lint.ts"] });
  steps.push({ name: "hygiene-check", argv: [bun, "tools/openark.ts", "hygiene-check"] });
  return steps;
}

export function planAuditSteps(opts: AuditOpts, deps: PlanDeps): StepPlan[] {
  const platform = deps.platform ?? process.platform;
  const exists = deps.exists ?? existsSync;
  const cargo = deps.platform ? toolExe("cargo", platform) : resolveCargoExe(platform, process.env, exists);
  const target = auditTestTarget(deps.root, exists);
  const argv = [cargo, "test", "--manifest-path", ARK_SERVER_MANIFEST, "--profile", "fast", "--target-dir", "target", "--test", target];
  const env: Record<string, string> = {};
  if (target === "wire_contract_audit") {
    argv.push("--", "--nocapture");
    if (opts.save) env.OPENARK_AUDIT_SAVE = resolve(deps.root, opts.save);
  } else if (opts.save) {
    // real_save_audit reads OPENARK_AUDIT_SAVES_DIR + OPENARK_AUDIT_ONLY and its real
    // audit test is #[ignore]d; map the single --save file onto those env vars.
    const save = resolve(deps.root, opts.save);
    argv.push("audit_real_cluster_saves", "--", "--ignored", "--nocapture");
    env.OPENARK_AUDIT_SAVE = save;
    env.OPENARK_AUDIT_SAVES_DIR = dirname(save);
    env.OPENARK_AUDIT_ONLY = basename(save);
  } else {
    argv.push("--", "--nocapture");
  }
  return [{ name: `audit-${target}`, argv, ...(Object.keys(env).length ? { env } : {}) }];
}

/** Exact ark-server.exe CLI args (see games/evolved/ark-server/src/cli.rs LaunchConfig::parse_args). */
export interface ServerPaths { contentDir?: string | null; saveFile?: string | null; saveOut?: string | null; diagOut?: string | null }
export function serverArgs(opts: ServeOpts, paths: ServerPaths): string[] {
  const args: string[] = [
    `${opts.map}?listen`,
    "--bind=127.0.0.1",
    `-Port=${opts.port}`,
    `-QueryPort=${opts.queryPort}`,
    `-RCONPort=${opts.rconPort}`,
    "-NoBattlEye",
    // Explicit Goldberg opt-in: the rig client presents no Steam ticket.
    // (Secure default is Steam ticket admission; see ark-server cli.rs.)
    "--no-steam-auth",
  ];
  if (paths.contentDir) args.push(`--content-dir=${paths.contentDir}`);
  if (opts.mods) args.push(`-ActiveMods=${opts.mods}`);
  if (opts.trace) args.push(`--net-trace=${opts.trace}`);
  if (paths.saveFile) args.push(`--save-file=${paths.saveFile}`);
  if (paths.saveOut) args.push(`--save-out=${paths.saveOut}`);
  if (paths.diagOut) args.push(`--diag-out=${paths.diagOut}`);
  if (opts.noPhysics) args.push("--no-physics-submaps");
  return args;
}

export function serverBinPath(root: string, platform: string = process.platform): string {
  return join(root, "target", "fast", toolExe("ark-server", platform));
}

/**
 * Copies the built ark-server exe to its runnable scratch path. On Windows the
 * previous scratch server's image stays locked briefly after SIGTERM (the pid
 * already reads dead while the file handle is still held), so a stop->serve
 * sequence used to die with EBUSY. Retry briefly, then surface the last error.
 */
export async function copyServerExeForRun(
  src: string,
  dest: string,
  copyFn: (s: string, d: string) => void = copyFileSync,
  sleepFn: (ms: number) => Promise<unknown> = (ms) => Bun.sleep(ms),
  tries = 50,
  delayMs = 100,
): Promise<number> {
  let lastErr: unknown;
  for (let attempt = 1; attempt <= tries; attempt++) {
    try {
      copyFn(src, dest);
      return attempt;
    } catch (e) {
      lastErr = e;
      const code = (e as NodeJS.ErrnoException).code;
      const locked = code === "EBUSY" || code === "EPERM" || code === "EACCES";
      if (!locked) throw e;
      if (attempt < tries) await sleepFn(delayMs);
    }
  }
  throw lastErr instanceof Error ? lastErr : new Error(String(lastErr));
}

// ---------- content dir auto-detection ----------

export type ExistsFn = (p: string) => boolean;

export function detectContentDir(
  env: Record<string, string | undefined> = process.env,
  exists: ExistsFn = existsSync,
  readTinyFolder: () => string | null = () => {
    const local = env.LOCALAPPDATA ?? "";
    if (!local) return null;
    try {
      const dir = JSON.parse(readFileSync(join(local, "OpenARK", "tiny-folder.json"), "utf8")) as string;
      return typeof dir === "string" && dir ? dir : null;
    } catch {
      return null;
    }
  },
): string | null {
  const local = env.LOCALAPPDATA ?? "";
  const candidates: string[] = [];
  if (env.OPENARK_CONTENT_DIR) candidates.push(env.OPENARK_CONTENT_DIR);
  if (local) {
    candidates.push(join(local, "OpenARK", "stream", "ShooterGame", "Content"));
    candidates.push(join(local, "OpenARK", "tiny", "ShooterGame", "Content"));
  }
  const tiny = readTinyFolder();
  if (tiny) candidates.push(join(tiny, "ShooterGame", "Content"));
  if (local) candidates.push(join(local, "OpenARK-accept", "rig-1", "ARK (Stream)", "ShooterGame", "Content"));
  for (const c of candidates) if (exists(c)) return c;
  return null;
}

// ---------- isolated save copy ----------

export interface CopyResult { saveDest: string; copied: string[] }

/**
 * Copies `srcArk` plus every sibling `.arkprofile`/`.arktribe` file into `destDir`.
 * The source files are only read (copyFileSync never writes the source) and the
 * destination must be a different directory, so a scratch boot can never mutate
 * the source save or a live server directory.
 */
export function copySaveIsolated(srcArk: string, destDir: string): CopyResult {
  const src = resolve(srcArk);
  const dest = resolve(destDir);
  if (dirname(src) === dest) throw new Error(`refusing to copy save onto itself: ${src} (destination ${dest})`);
  if (!existsSync(src)) throw new Error(`save not found: ${src}`);
  mkdirSync(dest, { recursive: true });
  const copied: string[] = [];
  for (const file of saveFiles(src)) {
    const to = join(dest,basename(file));
    copyFileSync(file,to);
    copied.push(to);
  }
  return { saveDest: copied[0]!, copied };
}

function saveFiles(src:string) {
  return [src,...readdirSync(dirname(src)).filter(name=>/\.ark(profile|tribe)$/i.test(name))
    .map(name=>join(dirname(src),name))];
}

// Hash the same file set for the untouched reference and the staged clone.
export function saveFingerprint(src:string) {
  const files = saveFiles(resolve(src)).sort();
  const digest = new Bun.CryptoHasher("sha256");
  for (const file of files) {
    digest.update(JSON.stringify([basename(file),new Bun.CryptoHasher("sha256").update(readFileSync(file)).digest("hex")]));
  }
  return {sha256:digest.digest("hex"),files:files.length};
}

export function stageFreshSave(src: string, dir: string) {
  const staged = copySaveIsolated(src, mkdtempSync(join(dir,"fixture-")));
  return {save:staged.saveDest, fixture:saveFingerprint(staged.saveDest)};
}

export function defaultSavePath(root: string, map: string): string {
  return join(root, "ark-render", "target", "parity-1to1", `${canonicalMapName(map)}.ark`);
}

// ---------- state ----------

export interface LoopState {
  fixture?: {sha256:string;files:number};
  pid: number;
  ports: { game: number; query: number; rcon: number };
  map: string;
  logPath: string;
  tracePath?: string;
  startedAt: string;
  savePath?: string | null;
  contentDir?: string | null;
  binPath?: string;
  readyMs?: number;
}

export function scratchDir(root: string, map: string): string {
  return join(root, "target", "rust-loop-scratch", map);
}
export function stateFile(root: string): string {
  return join(root, "target", "rust-loop-scratch", "state.json");
}
export function physicsCacheDir(root: string): string {
  return join(root, "target", "rust-loop-cache");
}

export function writeState(root: string, state: LoopState): string {
  const file = stateFile(root);
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, JSON.stringify(state, null, 1) + "\n");
  return file;
}
export function readState(root: string): LoopState | null {
  try {
    const v = JSON.parse(readFileSync(stateFile(root), "utf8")) as LoopState;
    return typeof v?.pid === "number" && typeof v?.map === "string" ? v : null;
  } catch {
    return null;
  }
}
export function removeState(root: string): boolean {
  const file = stateFile(root);
  const had = existsSync(file);
  rmSync(file, { force: true });
  return had;
}

export function formatUptime(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  return `${Math.floor(s / 60)}m ${s % 60}s`;
}

// ---------- ready detection ----------

/** Boot-complete line(s) ark-server prints after network bind, before the tick loop. */
export const READY_PATTERNS: RegExp[] = [/live_world_sync hydrate:/, /^ark-server \[/];
export function isReadyLine(line: string): boolean {
  return READY_PATTERNS.some((re) => re.test(line));
}
export function isFailureLine(line: string): boolean {
  return /^ark-server error:/.test(line);
}

// ---------- subcommands ----------

async function runSteps(command: string, steps: StepPlan[], root: string, run: Runner = inheritRunner): Promise<number> {
  const t0 = performance.now();
  const timings: StepTiming[] = [];
  for (const step of steps) {
    const { code, ms } = await run(step.argv, root, step.env);
    timings.push({ name: step.name, ms, ok: code === 0, code });
    if (code !== 0) {
      console.log(formatTimingSummary(command, timings, performance.now() - t0, false));
      console.error(`rust-loop ${command}: step ${step.name} failed (exit ${code}) after ${Math.round(ms)}ms`);
      return code === 0 ? 1 : code;
    }
  }
  console.log(formatTimingSummary(command, timings, performance.now() - t0, true));
  return 0;
}

async function cmdCheck(opts: CheckOpts, root: string): Promise<number> {
  return runSteps("check", planCheckSteps(opts, { root }), root);
}

async function cmdAudit(opts: AuditOpts, root: string): Promise<number> {
  if (opts.save && !existsSync(resolve(root, opts.save))) {
    console.error(formatTimingSummary("audit", [], 0, false));
    console.error(`rust-loop audit: save not found: ${resolve(root, opts.save)}`);
    return 2;
  }
  return runSteps("audit", planAuditSteps(opts, { root }), root);
}

function waitForReady(logPath: string, exited: Promise<number>, timeoutMs: number): Promise<{ ready: boolean; why: string }> {
  return new Promise((res) => {
    let settled = false;
    const onStatChange = () => checkLog();
    const done = (ready: boolean, why: string) => {
      if (!settled) {
        settled = true;
        watcher.close();
        unwatchFile(logPath, onStatChange);
        clearTimeout(timer);
        res({ ready, why });
      }
    };
    const checkLog = () => {
      try {
        for (const line of readFileSync(logPath, "utf8").split(/\r?\n/)) {
          if (isFailureLine(line)) return done(false, line.trim());
          if (isReadyLine(line)) return done(true, line.trim());
        }
      } catch { /* log not flushed yet */ }
    };
    const watcher = watch(logPath, () => checkLog());
    // Windows NTFS ReadDirectoryChangesW often omits events for appends to an open fd
    // until handle close; pair fs.watch with fs.watchFile so ready triggers promptly.
    watchFile(logPath, { interval: 150 }, onStatChange);
    const timer = setTimeout(() => done(false, `no server-ready line within ${Math.round(timeoutMs / 1000)}s`), timeoutMs);
    checkLog();
    exited.then((code) => done(false, `ark-server exited (${code}) before ready`));
  });
}

export async function cmdServe(opts: ServeOpts, root: string): Promise<number> {
  const t0 = performance.now();
  const timings: StepTiming[] = [];
  const fail = (name: string, ms: number, code: number, msg: string): number => {
    timings.push({ name, ms, ok: false, code });
    console.log(formatTimingSummary("serve", timings, performance.now() - t0, false));
    console.error(`rust-loop serve: ${msg}`);
    return code || 1;
  };

  const tracked = readState(root);
  if (tracked && pidAlive(tracked.pid)) {
    return fail("preflight", 0, 1, `a rust-loop server is already running (pid ${tracked.pid}, map ${tracked.map}); stop it with: openark rust-loop stop`);
  }

  // The rig accepts only a clone. A fresh worktree lacks the ignored parity saves.
  const srcSave = opts.save ? resolve(root, opts.save) : defaultSavePath(root, opts.map);
  if (!existsSync(srcSave)) {
    return fail("preflight", performance.now() - t0, 2, `no clone source at ${srcSave}; pass --from-save <backup.ark> before starting a rig`);
  }
  if (!opts.noBuild) {
    const t = performance.now();
    const { code, ms } = await inheritRunner(
      [resolveCargoExe(), "build", "--manifest-path", ARK_SERVER_MANIFEST, "--profile", "fast", "--bin", "ark-server"],
      root,
    );
    timings.push({ name: "build", ms, ok: code === 0, code });
    if (code !== 0) return fail("build", ms, code, `cargo build failed (exit ${code}) after ${Math.round(ms)}ms`);
    void t;
  }

  const bin = serverBinPath(root);
  if (!existsSync(bin)) {
    return fail("preflight", 0, 1, `ark-server binary not found: ${bin} (build it first, or drop --no-build)`);
  }

  const dir = scratchDir(root, opts.map);
  mkdirSync(dir, { recursive: true });
  mkdirSync(physicsCacheDir(root), { recursive: true });

  let copiedSave: string;
  let fixture: LoopState["fixture"];
  const tCopy = performance.now();
  try {
    if (opts.freshSave) {
      const staged = stageFreshSave(srcSave,dir);
      copiedSave = staged.save;
      fixture = staged.fixture;
    } else copiedSave = copySaveIsolated(srcSave, dir).saveDest;
  } catch (e) {
    return fail("copy-save", performance.now() - tCopy, 1, (e as Error).message);
  }
  const copyMs = performance.now() - tCopy;
  timings.push({ name: "copy-save", ms: copyMs, ok: true });

  let contentDir: string | null = null;
  if (opts.content) {
    contentDir = resolve(root, opts.content);
    if (!existsSync(contentDir)) return fail("preflight", 0, 2, `content dir not found: ${contentDir}`);
  } else {
    contentDir = detectContentDir();
  }
  if (!contentDir) console.error("rust-loop serve: no local ARK content dir detected (OPENARK_CONTENT_DIR / stream / tiny); booting without --content-dir");

  const logPath = join(dir, "server.log");
  writeFileSync(logPath, "");
  const diagOut = join(dir, "diag.jsonl");
  const args = serverArgs(opts, { contentDir, saveFile: copiedSave, saveOut: copiedSave, diagOut });
  // Windows locks a running executable. Keep Cargo's output replaceable.
  const runBin = join(root, "target", "rust-loop-scratch", basename(bin));
  try {
    await copyServerExeForRun(bin, runBin);
  } catch (e) {
    return fail("spawn", 0, 1, `could not stage server exe at ${runBin}: ${(e as Error).message}`);
  }
  const fd = openSync(logPath, "a");
  const child = spawn(runBin, args, {
    cwd: root,
    detached: !opts.foreground,
    windowsHide: true,
    stdio: ["ignore", fd, fd],
    env: {
      ...process.env,
      OPENARK_PHYSICS_CACHE_DIR: physicsCacheDir(root),
      ...(contentDir ? { OPENARK_CONTENT_DIR: contentDir } : {}),
    },
  });
  closeSync(fd);
  const pid = child.pid;
  if (!pid) return fail("spawn", 0, 1, `could not spawn ${bin}`);
  if (!opts.foreground) child.unref(); // background: the detached server outlives this CLI

  const state: LoopState = {
    pid,
    ports: { game: opts.port, query: opts.queryPort, rcon: opts.rconPort },
    map: opts.map,
    logPath,
    ...(opts.trace ? {tracePath:resolve(root,opts.trace)} : {}),
    startedAt: new Date().toISOString(),
    savePath: copiedSave,
    ...(fixture ? {fixture} : {}),
    contentDir,
    binPath: runBin,
  };
  writeState(root, state);

  const tReady = performance.now();
  const exited = new Promise<number>((res) => child.once("exit", (code) => res(code ?? 1)));
  const wait = await waitForReady(logPath, exited, 180_000);
  const readyMs = performance.now() - tReady;
  if (!wait.ready) {
    // This child was detached for the interactive loop. A failed startup
    // must not leave an untracked listener after the state file goes away.
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    removeState(root);
    return fail("wait-ready", readyMs, 1, `server never became ready: ${wait.why}; log: ${logPath}`);
  }
  state.readyMs = Math.round(readyMs);
  writeState(root, state);
  timings.push({ name: "wait-ready", ms: readyMs, ok: true });
  console.log(`rust-loop serve: ready in ${Math.round(readyMs)}ms — join 127.0.0.1:${opts.queryPort} (game ${opts.port}, rcon ${opts.rconPort}, pid ${pid})`);
  if (opts.foreground) {
    console.error("rust-loop serve: foreground — Ctrl+C stops the server (log: " + logPath + ")");
    const code = await exited;
    console.log(formatTimingSummary("serve", timings, performance.now() - t0, code === 0));
    return code;
  }
  console.log(formatTimingSummary("serve", timings, performance.now() - t0, true));
  return 0;
}

function lastLines(path: string, n: number): string[] {
  try {
    return readFileSync(path, "utf8").split(/\r?\n/).filter((l) => l.trim()).slice(-n);
  } catch {
    return [];
  }
}

async function cmdStatus(root: string): Promise<number> {
  const t0 = performance.now();
  const state = readState(root);
  if (!state) {
    console.log("rust-loop status: no tracked server (run: openark rust-loop serve)");
    console.log(formatTimingSummary("status", [{ name: "read-state", ms: performance.now() - t0, ok: true }], performance.now() - t0, true));
    return 0;
  }
  const alive = pidAlive(state.pid);
  const uptime = formatUptime(Date.now() - Date.parse(state.startedAt));
  console.log(
    `rust-loop status: ${alive ? "running" : "not running"} pid=${state.pid} map=${state.map} ` +
    `game=127.0.0.1:${state.ports.game} query=127.0.0.1:${state.ports.query} rcon=${state.ports.rcon} uptime=${uptime} log=${state.logPath}`,
  );
  for (const line of lastLines(state.logPath, 5)) console.log(`  ${line}`);
  console.log(formatTimingSummary("status", [{ name: "read-state", ms: performance.now() - t0, ok: true }], performance.now() - t0, true));
  return alive ? 0 : 1;
}

/** Waits until `pid` is gone. A pid owned by another (already-exited) CLI process exposes no
 *  waitable exit event here, so liveness polling is the event source. // watch-run: ok */
async function waitPidGone(pid: number, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (pidAlive(pid) && Date.now() < deadline) await Bun.sleep(50); // watch-run: ok
}

async function cmdStop(root: string): Promise<number> {
  const t0 = performance.now();
  const state = readState(root);
  if (!state) {
    console.log("rust-loop stop: no tracked server");
    console.log(formatTimingSummary("stop", [{ name: "read-state", ms: performance.now() - t0, ok: true }], performance.now() - t0, true));
    return 0;
  }
  const t = performance.now();
  if (pidAlive(state.pid)) {
    // Only ever the tracked PID from state.json — never any other process.
    try { process.kill(state.pid, "SIGTERM"); } catch { /* already gone */ }
    await waitPidGone(state.pid, 5_000);
    if (pidAlive(state.pid)) {
      try { process.kill(state.pid, "SIGKILL"); } catch { /* already gone */ }
      await waitPidGone(state.pid, 2_000);
    }
  }
  const stillAlive = pidAlive(state.pid);
  removeState(root);
  const ms = performance.now() - t;
  const ok = !stillAlive;
  console.log(formatTimingSummary("stop", [{ name: "terminate", ms, ok, code: ok ? 0 : 1 }], performance.now() - t0, ok));
  if (ok) console.log(`rust-loop stop: terminated pid ${state.pid} and removed state.json`);
  else console.error(`rust-loop stop: pid ${state.pid} still alive after SIGKILL (state.json removed)`);
  return ok ? 0 : 1;
}

export async function main(argv: string[]): Promise<number> {
  let parsed: ParsedArgs;
  try {
    if (argv[0]==="plan" && argv.length===1) {
      console.log((await import("./rust-plan.ts")).plan());
      return 0;
    }
    if (argv[0]==="drift") return await (await import("./stock-drift.ts")).drift(argv.slice(1));
    if (argv[0]==="port") return await (await import("./stock-drift.ts")).port(argv.slice(1));
    if (argv[0]==="score") return await (await import("./rust-score.ts")).score(argv.slice(1));
    if (argv[0] === "quick") return quick(resolve(import.meta.dir, ".."), resolveCargoExe(), argv.slice(1));
    if (argv[0] === "focus") return await focus(resolve(import.meta.dir, ".."), resolveCargoExe(), argv.slice(1));
    parsed = parseRustLoopArgs(argv);
  } catch (e) {
    console.error((e as Error).message);
    return 2;
  }
  if (parsed.command === "help") {
    console.log(USAGE);
    return 0;
  }
  const root = resolve(import.meta.dir, "..");
  switch (parsed.command) {
    case "check": return cmdCheck(parsed.check, root);
    case "audit": return cmdAudit(parsed.audit, root);
    case "serve": return cmdServe(parsed.serve, root);
    case "status": return cmdStatus(root);
    case "stop": return cmdStop(root);
  }
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

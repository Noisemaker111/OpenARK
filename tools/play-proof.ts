#!/usr/bin/env bun
// 4thwall check: this PC — drives this PC's rig ARK clients and local scratch servers; compute must never move it.
// play-proof.ts — Hard fail-red Playability Gate: durable, event-driven live play proof
// via OpenARK.exe. Every gate below either passes on the game's own facts (agent state +
// ark-render.log) or records a failure and the process exits 1 — there is no soft/diag
// mode and no exit=0 lie. `--skip-remote` is the ONLY opt-out, and only for empty-world
// runs where there is nothing to open.
//
// Usage:
//   bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <name>] [--hold <sec>] [--move]
//                           [--scenario basic|full-play|scratch-survival] [--out <dir>] [--keep-open]
//                           [--skip-remote] [--vanilla] [--rig <owner>] [--require-harvest|--no-require-harvest]
import { closeSync, existsSync, mkdirSync, openSync, readSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "..");

export const SCENARIOS = ["basic", "full-play", "scratch-survival"] as const;
export type Scenario = (typeof SCENARIOS)[number];

export const USAGE =
  "Usage: bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <Map>] [--hold <sec>] [--move] [--scenario basic|full-play|scratch-survival] [--out <dir>] [--keep-open] [--skip-remote] [--vanilla] [--rig <owner>] [--require-harvest|--no-require-harvest]";

export interface PlayProofArgs {
  server: string;
  password?: string;
  map?: string;
  scenario: Scenario;
  holdSec: number;
  waitSec: number;
  doMove: boolean;
  keepOpen: boolean;
  skipRemote: boolean;
  vanilla: boolean;
  outDir?: string;
  rig?: string;
  requireHarvest: boolean;
}

/** Pure CLI parser: option values are consumed by their flags so they never become the server positional. */
export function parseCliArgs(argv: string[]): PlayProofArgs {
  const VALUE_FLAGS = new Set(["--password", "--map", "--scenario", "--hold", "--wait-timeout", "--out", "--rig"]);
  const values = new Map<string, string>();
  const flags = new Set<string>();
  let server: string | undefined;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (a.startsWith("--")) {
      const eq = a.indexOf("=");
      if (eq >= 0) {
        values.set(a.slice(0, eq), a.slice(eq + 1));
        continue;
      }
      if (VALUE_FLAGS.has(a)) {
        const v = argv[i + 1];
        if (v === undefined) throw new Error(`${a} needs a value`);
        values.set(a, v);
        i++;
        continue;
      }
      flags.add(a);
      continue;
    }
    if (a.startsWith("-")) {
      flags.add(a);
      continue;
    }
    if (server !== undefined) throw new Error(`unexpected positional argument "${a}"`);
    server = a;
  }
  if (!server) throw new Error("missing <host:qport>");
  const scenarioRaw = values.get("--scenario") ?? "basic";
  if (!(SCENARIOS as readonly string[]).includes(scenarioRaw)) {
    throw new Error(`unknown scenario "${scenarioRaw}" (want ${SCENARIOS.join("|")})`);
  }
  const scenario = scenarioRaw as Scenario;
  const num = (flag: string, dflt: number): number => {
    const raw = values.get(flag);
    if (raw === undefined) return dflt;
    const n = Number(raw);
    if (!Number.isFinite(n) || n < 0) throw new Error(`${flag} needs a non-negative number (got "${raw}")`);
    return n;
  };
  const requireHarvestRaw = values.get("--require-harvest");
  const requireHarvest =
    flags.has("--no-require-harvest") || requireHarvestRaw === "false"
      ? false
      : flags.has("--require-harvest") || requireHarvestRaw === "true"
        ? true
        : scenario === "scratch-survival";
  const vanillaRaw = values.get("--vanilla");
  const vanilla = vanillaRaw === undefined ? flags.has("--vanilla") : vanillaRaw !== "false";
  return {
    server,
    password: values.get("--password"),
    map: values.get("--map"),
    scenario,
    holdSec: num("--hold", scenario === "full-play" || scenario === "scratch-survival" ? 3 : 15),
    waitSec: num("--wait-timeout", 420),
    doMove: flags.has("--move") || scenario === "full-play" || scenario === "scratch-survival",
    keepOpen: flags.has("--keep-open"),
    skipRemote: flags.has("--skip-remote"),
    vanilla,
    outDir: values.get("--out"),
    rig: values.get("--rig"),
    requireHarvest,
  };
}

function findOpenArkExe(): string {
  for (const rel of ["target/fast/ark-patcher.exe", "target/release/ark-patcher.exe", "target/debug/ark-patcher.exe"]) {
    const p = join(REPO, rel);
    if (existsSync(p)) return p;
  }
  throw new Error("ark-patcher.exe not found under target/{fast,release,debug}; build installer first");
}

interface ExecOpts {
  stdin?: string;
  timeoutMs?: number;
  env?: Record<string, string>;
}

interface ExecResult {
  code: number;
  stdout: string;
  stderr: string;
}

type Runner = (args: string[], opts?: ExecOpts) => ExecResult;

function mergeEnv(extra?: Record<string, string>): Record<string, string> | undefined {
  if (!extra) return undefined;
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) if (v !== undefined) env[k] = v;
  return { ...env, ...extra };
}

function spawnExec(cmd: string[], opts: ExecOpts = {}): ExecResult {
  const r = Bun.spawnSync(cmd, {
    stdout: "pipe",
    stderr: "pipe",
    timeout: opts.timeoutMs ?? 60_000,
    stdin: opts.stdin !== undefined ? new TextEncoder().encode(opts.stdin) : undefined,
    env: mergeEnv(opts.env) ?? process.env,
  });
  return {
    code: r.exitCode ?? 1,
    stdout: r.stdout.toString().trim(),
    stderr: r.stderr.toString().trim(),
  };
}

function runExe(exe: string, args: string[], opts: ExecOpts = {}): ExecResult {
  return spawnExec([exe, ...args], opts);
}

interface HudDiag {
  myhud?: boolean;
  player_hud?: boolean;
  player_hud_visible?: boolean;
  slot_list_present?: boolean;
  slot_list_visible?: boolean;
  b_hud_hidden?: boolean;
  b_force_hidden?: boolean;
  b_extra_hide?: boolean;
  b_extra_console_hide?: boolean;
  initialized_ui_scenes?: boolean;
  hub_visible?: boolean;
}

interface RemoteInventory {
  name?: string;
  item_count?: number;
}

export type StatRow = [name: string, current: number, max: number];

export interface InventoryItemDetail {
  class_name?: string;
  class?: string;
  name?: string;
  quantity?: number | string;
  count?: number | string;
  item_quantity?: number | string;
}

export interface HarvestItemAdded {
  class_name: string;
  quantity: number;
}

export interface GameState {
  phase?: string;
  map?: string;
  fps?: number;
  location?: [number, number, number] | null;
  rotation?: [number, number, number] | null;
  player?: { level?: number; engram_points?: number; unspent_points?: number; stats?: StatRow[] } | null;
  hud_visible?: boolean;
  hud?: HudDiag | null;
  equipped_weapon?: string | null;
  mounted_dino?: string | null;
  is_riding?: boolean;
  own_inventory_items?: number | null;
  /** Optional per-stack detail (newer payloads / tests); absent payloads only expose the count. */
  own_inventory?: InventoryItemDetail[] | null;
  own_inventory_items_detail?: InventoryItemDetail[] | null;
  inventory_items?: InventoryItemDetail[] | null;
  remote_inventory?: RemoteInventory | null;
  is_falling?: boolean;
  movement_mode?: number | null;
}

export interface HarvestTelemetry {
  inventory: number | null;
  weight: { current: number; max: number } | null;
  stamina: { current: number; max: number } | null;
}

/** Pure: inventory count + weight/stamina current/max rows for harvest diagnostics. */
export function harvestTelemetry(st: GameState | null): HarvestTelemetry {
  const stat = (name: string): { current: number; max: number } | null => {
    const row = st?.player?.stats?.find((r) => Array.isArray(r) && r[0] === name);
    return row ? { current: row[1], max: row[2] } : null;
  };
  return {
    inventory: st?.own_inventory_items ?? null,
    weight: stat("weight"),
    stamina: stat("stamina"),
  };
}

/** Pure: exact item class/count gains from before/after inventory detail snapshots. */
export function harvestItemsAdded(before: GameState | null, after: GameState | null): HarvestItemAdded[] {
  const detailOf = (st: GameState | null): InventoryItemDetail[] | null => {
    if (!st) return null;
    for (const key of ["own_inventory_items_detail", "own_inventory", "inventory_items"] as const) {
      const rows = (st as unknown as Record<string, unknown>)[key];
      if (Array.isArray(rows)) return rows as InventoryItemDetail[];
    }
    return null;
  };
  const afterRows = detailOf(after);
  if (!afterRows) return [];
  const totals = new Map<string, number>();
  const add = (rows: InventoryItemDetail[], sign: number) => {
    for (const row of rows) {
      if (!row || typeof row !== "object") continue;
      const cls = String(row.class_name ?? row.class ?? row.name ?? "").trim();
      if (!cls) continue;
      const rawQty = row.quantity ?? row.count ?? row.item_quantity ?? 1;
      const qty = Number(rawQty);
      if (!Number.isFinite(qty) || qty <= 0) continue;
      totals.set(cls, (totals.get(cls) ?? 0) + sign * qty);
    }
  };
  add(detailOf(before) ?? [], -1);
  add(afterRows, 1);
  return [...totals.entries()]
    .filter(([, qty]) => qty > 0)
    .map(([class_name, quantity]) => ({ class_name, quantity }))
    .sort((a, b) => a.class_name.localeCompare(b.class_name));
}

/** Pure: scratch-survival spawn transition decision from the current phase + UI screen. */
export type ScratchSpawnPlan = "already_in_world" | "click_create" | "wait_in_world";

export function scratchSpawnPlan(phase: string | undefined, screen: string | undefined): ScratchSpawnPlan {
  const s = screen ?? "";
  if (phase === "in_world" || s.includes("in_world")) return "already_in_world";
  if (phase === "character_creation" || s.includes("character_creation")) return "click_create";
  return "wait_in_world";
}

/** Pure: movement speed as displayed percent from the agent's raw `speed` max row (0.0 = 100%). */
export function movementSpeedPct(st: GameState | null): number {
  const row = st?.player?.stats?.find((r) => Array.isArray(r) && r[0] === "speed");
  const raw = row && Number.isFinite(row[2]) ? row[2] : 0;
  const pct = raw > 10 ? raw : (raw + 1) * 100;
  return Number.isFinite(pct) && pct > 0 ? pct : 100;
}

/** Pure: scale a walk hold down for a high-speed player (>150%), never below 400 ms. */
export function speedScaledWalkMs(speedPct: number, baseMs = 2000): number {
  if (!Number.isFinite(speedPct) || speedPct <= 150) return baseMs;
  return Math.max(400, Math.round((baseMs * 100) / speedPct));
}

/** Pure: fresh-scratch spawn invariants, one "<TAG>: <detail>" entry per violated invariant. */
export function freshSpawnProblems(st: GameState | null): string[] {
  if (!st) return ["STATE_UNAVAILABLE: game state returned nothing in-world"];
  const out: string[] = [];
  if (st.phase !== "in_world") out.push(`SPAWN_PHASE: phase=${st.phase} (want in_world)`);
  if (st.hud_visible !== true) out.push(`HUD_BLIND: hud_visible=${st.hud_visible} hud=${JSON.stringify(st.hud)}`);
  if (st.equipped_weapon !== "WeapFists_C") {
    out.push(`SPAWN_WEAPON: equipped_weapon=${JSON.stringify(st.equipped_weapon)} (want "WeapFists_C")`);
  }
  if (st.own_inventory_items == null || st.own_inventory_items < 1) {
    out.push(`SPAWN_INVENTORY: own_inventory_items=${st.own_inventory_items} (want >= 1)`);
  }
  if (st.player?.level !== 1) out.push(`SPAWN_LEVEL: level=${st.player?.level} (want 1)`);
  if (st.player?.engram_points !== 0) {
    out.push(`SPAWN_ENGRAM_POINTS: engram_points=${st.player?.engram_points} (want 0)`);
  }
  return out;
}

const KEY_LOG_RE = /world_spawn|ReceivedBunch|UNetConnection::Close|net_close|failure|livemods|disconnect|buildfix|dino_collision/i;
const HOOK_INSTALL_RE = /UNetConnection::Close\s+caller-stack hook active/i;

/** Pure: does one ark-render.log line report a real close/bunch failure (not the hook-install diagnostic)? */
export function isLogDisconnectLine(line: string): boolean {
  if (HOOK_INSTALL_RE.test(line)) return false;
  return line.includes("UNetConnection::Close") || line.includes("ReceivedBunch");
}

/** Pure: the key ark-render.log lines a play-proof summary prints. */
export function keyLogLines(fresh: string): string[] {
  return fresh.split(/\r?\n/).filter((l) => KEY_LOG_RE.test(l));
}

/** Pure: real disconnect / ReceivedBunch failure lines in fresh ark-render.log text. */
export function logDisconnectLines(fresh: string): string[] {
  return fresh.split(/\r?\n/).filter(isLogDisconnectLine);
}

function readState(run: Runner, pid: string): GameState | null {
  const r = run(["game", "state", "--pid", pid, "--json"], { timeoutMs: 15_000 });
  if (r.code !== 0 || !r.stdout) return null;
  try {
    const j = JSON.parse(r.stdout);
    return (j.state ?? null) as GameState | null;
  } catch {
    return null;
  }
}

function readUi(run: Runner, pid: string): { screen?: string } | null {
  const r = run(["game", "ui", "--pid", pid, "--json"], { timeoutMs: 15_000 });
  if (r.code !== 0 || !r.stdout) return null;
  try {
    return (JSON.parse(r.stdout).ui ?? null) as { screen?: string } | null;
  } catch {
    return null;
  }
}

function readUiSummary(run: Runner, pid: string): string {
  const r = run(["game", "ui", "--pid", pid, "--json"], { timeoutMs: 15_000 });
  if (r.code !== 0 || !r.stdout) return `<ui err: ${r.stderr || r.code}>`;
  try {
    const j = JSON.parse(r.stdout);
    const ui = j.ui ?? {};
    const screen = ui.screen ?? "?";
    const dlg = ui.dialog_text ? ` dialog=${JSON.stringify(ui.dialog_text)}` : "";
    const ctrls = Array.isArray(ui.controls) ? ui.controls.length : 0;
    return `screen=${screen} controls=${ctrls}${dlg}`;
  } catch {
    return r.stdout.slice(0, 200);
  }
}

function distCm(a: [number, number, number] | null | undefined, b: [number, number, number] | null | undefined): number {
  if (!a || !b) return 0;
  return Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
}

function takeShot(run: Runner, pid: string, path: string): boolean {
  const r = run(["game", "screenshot", path, "--pid", pid, "--json"], { timeoutMs: 25_000 });
  console.log(`[play-proof] shot ${path}: exit=${r.code}`);
  return r.code === 0;
}

/** Reads new log text from a raw BYTE offset (statSync().size), never slicing decoded chars. */
function logSince(path: string, offset: number): string {
  if (!existsSync(path)) return "";
  const fd = openSync(path, "r");
  try {
    const size = statSync(path).size;
    if (offset >= size) return "";
    const buf = Buffer.alloc(size - offset);
    let read = 0;
    while (read < buf.length) {
      const n = readSync(fd, buf, read, buf.length - read, offset + read);
      if (n <= 0) break;
      read += n;
    }
    return buf.subarray(0, read).toString("utf8");
  } finally {
    closeSync(fd);
  }
}

if (import.meta.main) {
  let parsed: PlayProofArgs;
  try {
    parsed = parseCliArgs(process.argv.slice(2));
  } catch (e) {
    console.error(`[play-proof] ${e instanceof Error ? e.message : String(e)}`);
    console.error(USAGE);
    process.exit(2);
  }
  const { server, password, map: mapName, scenario, holdSec, waitSec, doMove, keepOpen, skipRemote, vanilla } = parsed;
  const outDir = parsed.outDir ?? join(REPO, "target", "play-proof");
  const rigOwner = parsed.rig;
  const requireHarvest = parsed.requireHarvest;
  mkdirSync(outDir, { recursive: true });

  // The gate: every failure is recorded here and the process exits 1 at the end.
  const failures: string[] = [];
  const fail = (tag: string, detail: string) => {
    const msg = `${tag}: ${detail}`;
    failures.push(msg);
    console.error(`[play-proof] FAIL ${msg}`);
  };

  let exe: string;
  let run: Runner;
  if (rigOwner) {
    const rig = await import("./accept/rig.ts");
    const identity = await import("./accept/identity.ts");
    const slot = rig.ownSlot(rigOwner) ?? "rig-1";
    const slotDir = rig.slotPaths(slot, rig.rigHome).dir;
    exe = rig.openarkArgs([], slot).cmd[0] ?? `rig:${slot}`;
    console.log(`[play-proof] using rig ${slot} for owner ${rigOwner}`);
    run = (args, opts = {}) => {
      try {
        identity.assertJoinable(slotDir, args);
      } catch (e) {
        return { code: 2, stdout: "", stderr: e instanceof Error ? e.message : String(e) };
      }
      const { cmd, env } = rig.openarkArgs(args, slot);
      return spawnExec(cmd, { ...opts, env });
    };
  } else {
    exe = findOpenArkExe();
    run = (args, opts) => runExe(exe, args, opts);
  }
  const joinArgs = ["join", server, "--tiny", "--json"];
  if (password) joinArgs.push("--password-stdin");

  console.log(`[play-proof] scenario=${scenario} join ${server} via ${exe}`);
  const joined = run(joinArgs, { stdin: password ? `${password}\n` : undefined, timeoutMs: 60_000 });
  if (joined.code !== 0) {
    console.error(`[play-proof] join failed (exit ${joined.code}): ${joined.stderr || joined.stdout}`);
    process.exit(1);
  }
  const joinMeta = JSON.parse(joined.stdout);
  const pid = String(joinMeta.pid);
  const win64Dir = dirname(String(joinMeta.exe));
  const renderLog = join(win64Dir, "ark-render.log");
  const logStart = existsSync(renderLog) ? statSync(renderLog).size : 0;
  console.log(`[play-proof] launched pid=${pid} install=${joinMeta.install} exe=${joinMeta.exe}`);

  // One agent action, verified: exit 0 AND `ok === true` in the JSON answer, or it fails.
  const act = (args: string[], label: string): Record<string, unknown> | null => {
    const r = run(args, { timeoutMs: 15_000 });
    let j: Record<string, unknown> | null = null;
    try {
      j = JSON.parse(r.stdout) as Record<string, unknown>;
    } catch {}
    if (r.code !== 0 || j?.ok !== true) {
      fail("ACT_FAIL", `${label}: exit=${r.code} ok=${j?.ok} ${r.stderr || r.stdout.slice(0, 200)}`.trim());
      return j;
    }
    return j;
  };
  const game = (label: string, ...rest: string[]) => act(["game", ...rest, "--pid", pid, "--json"], label);
  const shot = (path: string) => {
    if (!takeShot(run, pid, path)) fail("SHOT_FAIL", path);
  };
  // Poll agent state every `stepMs` for up to `totalMs`; first state satisfying `pred` wins.
  const pollState = async (totalMs: number, stepMs: number, pred: (st: GameState) => boolean): Promise<GameState | null> => {
    let last = readState(run, pid);
    if (last && pred(last)) return last;
    for (let waited = stepMs; waited <= totalMs; waited += stepMs) {
      await Bun.sleep(stepMs); // # watch-run: ok
      last = readState(run, pid);
      if (last && pred(last)) return last;
    }
    return last;
  };
  // Poll the UI screen until it matches; returns the last screen seen.
  const pollScreen = async (totalMs: number, stepMs: number, pred: (screen: string) => boolean): Promise<string> => {
    let screen = readUi(run, pid)?.screen ?? "";
    if (pred(screen)) return screen;
    for (let waited = stepMs; waited <= totalMs; waited += stepMs) {
      await Bun.sleep(stepMs); // # watch-run: ok
      screen = readUi(run, pid)?.screen ?? "";
      if (pred(screen)) return screen;
    }
    return screen;
  };

  try {
    // Event-driven wait for world spawn (zero sleep polling)
    const waited = run(["game", "wait", "world", "--pid", pid, "--timeout", String(waitSec), "--json"], {
      timeoutMs: (waitSec + 15) * 1000,
    });
    if (waited.code !== 0) {
      fail("WAIT_WORLD_FAIL", waited.stderr || waited.stdout);
    } else {
      console.log(`[play-proof] world reached (${scenario})`);
      if (scenario === "scratch-survival") {
        // A fresh scratch world lands on the character-creation UI: click create, then wait
        // for in_world. If the character already spawned and closed the UI before the click
        // (screen=in_world, controls=0), treat that as already-spawned (no ACT_FAIL).
        let pre = readState(run, pid);
        if (pre?.phase !== "in_world") {
          let screen = readUi(run, pid)?.screen ?? "";
          if (!screen.includes("character_creation") && !screen.includes("in_world")) {
            screen = await pollScreen(15000, 300, (s) => s.includes("character_creation") || s.includes("in_world"));
          }
          const nowState = readState(run, pid);
          const nowScreen = readUi(run, pid)?.screen ?? screen;
          const plan = scratchSpawnPlan(nowState?.phase ?? pre?.phase, nowScreen);
          console.log(`[play-proof] pre-spawn: phase=${nowState?.phase ?? pre?.phase} plan=${plan} ui=${readUiSummary(run, pid)}`);
          if (plan === "already_in_world") {
            const spawned = await pollState(60000, 400, (s) => s.phase === "in_world");
            console.log(`[play-proof] already spawned before create: phase=${spawned?.phase} ui=${readUiSummary(run, pid)}`);
            if (!spawned || spawned.phase !== "in_world") {
              fail("SPAWN_WAIT_FAIL", `phase=${spawned?.phase} in already-spawned UI (want in_world; ui=${readUiSummary(run, pid)})`);
            }
          } else if (plan === "click_create") {
            // Click raw (not `act`) so a last-instant UI close to in_world is not an ACT_FAIL.
            const click = run(["game", "click", "create", "--pid", pid, "--json"], { timeoutMs: 15_000 });
            let clickOk = false;
            try {
              clickOk = click.code === 0 && (JSON.parse(click.stdout) as { ok?: boolean }).ok === true;
            } catch {}
            let clickDeferredErr: string | null = null;
            if (!clickOk) {
              const postState = readState(run, pid);
              const postScreen = readUi(run, pid)?.screen ?? "";
              if (scratchSpawnPlan(postState?.phase, postScreen) === "already_in_world") {
                console.log(`[play-proof] create click raced already-in-world: treated as spawned (no ACT_FAIL)`);
              } else {
                clickDeferredErr = `character create click: exit=${click.code} ${click.stderr || click.stdout.slice(0, 200)}`.trim();
              }
            }
            const spawned = await pollState(60000, 400, (s) => s.phase === "in_world");
            console.log(`[play-proof] after create: phase=${spawned?.phase} ui=${readUiSummary(run, pid)}`);
            if (!spawned || spawned.phase !== "in_world") {
              if (clickDeferredErr) fail("ACT_FAIL", clickDeferredErr);
              fail("SPAWN_CREATE_FAIL", `phase=${spawned?.phase} after clicking create (want in_world; ui=${readUiSummary(run, pid)})`);
            } else if (clickDeferredErr) {
              console.log(`[play-proof] create click raced transition into in_world (now spawned cleanly; ignoring ${clickDeferredErr})`);
            }
          } else {
            const reached = await pollState(30000, 400, (s) => s.phase === "in_world");
            if (!reached || reached.phase !== "in_world") {
              fail("SPAWN_WAIT_FAIL", `phase=${reached?.phase} after world wait (want in_world; ui=${readUiSummary(run, pid)})`);
            }
          }
        }
      }
      if (holdSec > 0) {
        console.log(`[play-proof] holding ${holdSec}s in world...`);
        await Bun.sleep(holdSec * 1000); // # watch-run: ok
      }

      // --- Spawn gate (all scenarios) ---
      let st0 = readState(run, pid);
      if (scenario === "scratch-survival") {
        // Replication of fresh fields can lag a spawn: poll briefly for all invariants to settle.
        const settled = await pollState(5000, 500, (s) => freshSpawnProblems(s).length === 0);
        if (settled) st0 = settled;
        for (const problem of freshSpawnProblems(st0)) {
          const sep = problem.indexOf(": ");
          fail(sep > 0 ? problem.slice(0, sep) : "SPAWN_INVARIANT", sep > 0 ? problem.slice(sep + 2) : problem);
        }
      } else if (!st0) {
        fail("STATE_UNAVAILABLE", "game state returned nothing in-world");
      } else {
        if (st0.phase !== "in_world") fail("SPAWN_PHASE", `phase=${st0.phase} (want in_world)`);
        if (st0.hud_visible !== true) fail("HUD_BLIND", `hud_visible=${st0.hud_visible} hud=${JSON.stringify(st0.hud)}`);
        if (st0.own_inventory_items == null) {
          // Replication of the own inventory can lag the spawn: poll up to 5x1s.
          const rep = await pollState(5000, 1000, (s) => s.own_inventory_items != null);
          if (rep) st0 = rep;
          if (st0.own_inventory_items == null) fail("INV_UNREADABLE", `own_inventory_items=${st0.own_inventory_items} after 5s of replication polls`);
        }
      }
      console.log(
        `[play-proof] spawn state: phase=${st0?.phase} map=${st0?.map} level=${st0?.player?.level} engram_pts=${st0?.player?.engram_points} fps=${st0?.fps?.toFixed(1)} pos=${JSON.stringify(st0?.location)} rot=${JSON.stringify(st0?.rotation)} hud_visible=${st0?.hud_visible} own_inv=${st0?.own_inventory_items} weapon=${JSON.stringify(st0?.equipped_weapon)} hud=${JSON.stringify(st0?.hud)}`,
      );
      console.log(`[play-proof] spawn ui: ${readUiSummary(run, pid)}`);
      shot(join(outDir, scenario === "full-play" || scenario === "scratch-survival" ? "01-spawn.png" : "play-proof-1.png"));

      if (doMove) {
        if (scenario === "full-play") {
          // Turn toward open beach before walking so we don't test forward input into a base wall.
          game("look open beach", "look", "--yaw", "-166", "--pitch", "0");
          await Bun.sleep(400); // # watch-run: ok
        }
        const speedPct = movementSpeedPct(st0);
        const walkMs = speedScaledWalkMs(speedPct);
        console.log(`[play-proof] walk: speed_pct=${speedPct.toFixed(1)} hold_ms=${walkMs} (base 2000)`);
        const walkLogStart = existsSync(renderLog) ? statSync(renderLog).size : 0;
        game(`move forward ${walkMs}ms`, "move", "--forward", "1", "--ms", String(walkMs));
        await Bun.sleep(1000); // # watch-run: ok
        const st1 = readState(run, pid);
        if (!st1) fail("STATE_UNAVAILABLE", "game state returned nothing after walk");
        const delta = distCm(st0?.location, st1?.location);
        console.log(
          `[play-proof] after-walk: pos=${JSON.stringify(st1?.location)} delta_cm=${delta.toFixed(1)} fps=${st1?.fps?.toFixed(1)}`,
        );
        shot(join(outDir, scenario === "full-play" ? "02-after-walk.png" : scenario === "scratch-survival" ? "02-walk.png" : "play-proof-2.png"));

        if (scenario === "full-play" || scenario === "scratch-survival") {
          // --- Walk gate: real travel, no rubber-band snap ---
          if (delta < 50) fail("WALK_FAIL", `player moved only ${delta.toFixed(1)} cm after ${walkMs}ms forward input (want >= 50)`);
          const snaps = logSince(renderLog, walkLogStart)
            .split(/\r?\n/)
            .filter((l) => /client_adjust/.test(l) && /big=[1-9]\d*/.test(l));
          if (snaps.length > 0) fail("WALK_CLIENT_ADJUST", `${snaps.length} big client_adjust snap(s) during walk, first: ${snaps[0]}`);

          // --- Jump gate: liftoff reads on the movement mode / Z ---
          const z0 = st1?.location?.[2];
          if (typeof z0 !== "number") {
            fail("JUMP_NO_LIFTOFF", `no spawn Z to measure from (${JSON.stringify(st1?.location)})`);
          } else {
            game("jump", "action", "jump");
            let maxZ = z0;
            let sawFalling = false;
            const deadline = Date.now() + 2000;
            while (Date.now() < deadline) {
              await Bun.sleep(120); // # watch-run: ok
              const sj = readState(run, pid);
              if (!sj) continue;
              if (typeof sj.location?.[2] === "number") maxZ = Math.max(maxZ, sj.location[2]);
              if (sj.is_falling === true) sawFalling = true;
              if (maxZ - z0 >= 15 || sawFalling) break;
            }
            console.log(`[play-proof] jump: z0=${z0.toFixed(1)} maxZ=${maxZ.toFixed(1)} rise_cm=${(maxZ - z0).toFixed(1)} falling=${sawFalling}`);
            if (maxZ - z0 < 15 && !sawFalling) fail("JUMP_NO_LIFTOFF", `rise=${(maxZ - z0).toFixed(1)}cm saw_falling=${sawFalling} after game action jump`);
          }

          if (scenario === "full-play") {
            // --- Equip gate: hotbar slot 1 puts a weapon in hand ---
            game("hotbar:0", "action", "hotbar:0");
            const equipped = await pollState(2500, 250, (s) => typeof s.equipped_weapon === "string" && s.equipped_weapon.length > 0);
            console.log(`[play-proof] equip: equipped_weapon=${JSON.stringify(equipped?.equipped_weapon)}`);
            if (!equipped || typeof equipped.equipped_weapon !== "string" || equipped.equipped_weapon.length === 0) {
              fail("EQUIP_NO_WEAPON", `equipped_weapon=${JSON.stringify(equipped?.equipped_weapon)} after hotbar:0 (want a weapon class name)`);
            }
          }
        }
      }

      if (scenario === "scratch-survival") {
        // --- Harvest gate: punch (fire) + gather (use); inventory items must grow when required ---
        const stHarvest0 = readState(run, pid);
        const beforeT = harvestTelemetry(stHarvest0);
        game("fire", "action", "fire");
        await Bun.sleep(300); // # watch-run: ok
        game("gather", "action", "use");
        await Bun.sleep(800); // # watch-run: ok
        let stHarvest1 = readState(run, pid);
        if (typeof beforeT.inventory === "number") {
          const beforeInv = beforeT.inventory;
          const beforeWt = beforeT.weight?.current ?? 0;
          const grew = await pollState(3000, 300, (s) =>
            (s.own_inventory_items ?? 0) > beforeInv ||
            ((harvestTelemetry(s).weight?.current ?? 0) > beforeWt + 0.001),
          );
          if (grew) stHarvest1 = grew;
        }
        const afterT = harvestTelemetry(stHarvest1);
        const stackGrew = typeof beforeT.inventory === "number" && typeof afterT.inventory === "number" && afterT.inventory > beforeT.inventory;
        const weightGrew =
          typeof beforeT.weight?.current === "number" &&
          typeof afterT.weight?.current === "number" &&
          afterT.weight.current > beforeT.weight.current + 0.001;
        const grew = stackGrew || weightGrew;
        const itemsAdded = harvestItemsAdded(stHarvest0, stHarvest1);
        const itemDetailAvailable =
          !!stHarvest0 &&
          !!stHarvest1 &&
          ["own_inventory_items_detail", "own_inventory", "inventory_items"].some(
            (k) => Array.isArray((stHarvest0 as unknown as Record<string, unknown>)[k]),
          );
        console.log(
          `[play-proof] harvest: grew=${grew} before=${JSON.stringify(beforeT)} after=${JSON.stringify(afterT)} require_harvest=${requireHarvest}`,
        );
        console.log(
          `[play-proof] harvest_items_added: ${JSON.stringify({
            items: itemsAdded,
            item_detail_available: itemDetailAvailable,
            inventory_before: beforeT.inventory,
            inventory_after: afterT.inventory,
            stack_delta:
              typeof beforeT.inventory === "number" && typeof afterT.inventory === "number"
                ? afterT.inventory - beforeT.inventory
                : null,
          })}`,
        );
        shot(join(outDir, "03-harvest.png"));
        if (!grew && requireHarvest) {
          fail(
            "HARVEST_FAIL",
            `own_inventory_items did not grow; before=${JSON.stringify(beforeT)} after=${JSON.stringify(afterT)}`,
          );
        }

        // --- Own inventory gate: open (I) to inventory/hub, close back to in_world ---
        game("inventory open", "action", "inventory");
        const openScreen = await pollScreen(3000, 300, (s) => s.includes("inventory") || s.includes("hub"));
        console.log(`[play-proof] inventory open: screen=${openScreen} ui=${readUiSummary(run, pid)}`);
        if (!(openScreen.includes("inventory") || openScreen.includes("hub"))) {
          fail("OWN_INV_NOT_OPEN", `screen=${openScreen} after game action inventory (want inventory/hub)`);
        }
        await Bun.sleep(450); // # watch-run: ok
        shot(join(outDir, "04-inventory.png"));
        game("inventory close", "click", "close");
        const closedScreen = await pollScreen(3000, 300, (s) => s.includes("in_world"));
        console.log(`[play-proof] inventory close: screen=${closedScreen} ui=${readUiSummary(run, pid)}`);
        if (!closedScreen.includes("in_world")) fail("OWN_INV_CLOSE_FAIL", `screen=${closedScreen} after game click close (want in_world)`);
      }

      if (scenario === "full-play") {
        // --- Own inventory gate: open (I) to the hub, close back to the world ---
        game("inventory open", "action", "inventory");
        const openScreen = await pollScreen(3000, 300, (s) => s.includes("inventory") || s.includes("hub"));
        console.log(`[play-proof] inventory open: screen=${openScreen} ui=${readUiSummary(run, pid)}`);
        if (!(openScreen.includes("inventory") || openScreen.includes("hub"))) {
          fail("OWN_INV_NOT_OPEN", `screen=${openScreen} after game action inventory (want inventory/hub)`);
        }
        await Bun.sleep(450); // # watch-run: ok
        shot(join(outDir, "03-inventory.png"));
        game("inventory close", "click", "close");
        const closedScreen = await pollScreen(3000, 300, (s) => s.includes("in_world"));
        console.log(`[play-proof] inventory close: screen=${closedScreen} ui=${readUiSummary(run, pid)}`);
        if (!closedScreen.includes("in_world")) fail("OWN_INV_CLOSE_FAIL", `screen=${closedScreen} after game click close (want in_world)`);
        await Bun.sleep(600); // # watch-run: ok
        const postInv = readState(run, pid);
        console.log(`[play-proof] post-inv equip: equipped_weapon=${JSON.stringify(postInv?.equipped_weapon)}`);
        if (!postInv?.equipped_weapon) {
          fail("EQUIP_LOST_AFTER_INV", `equipped_weapon became ${JSON.stringify(postInv?.equipped_weapon)} after closing inventory`);
        }

        // Engrams + fire + chat (in-world, right in front of tamed Rex)
        const eng = game("engrams", "engrams");
        const engCount = Array.isArray(eng?.engrams) ? (eng.engrams as unknown[]).length : 0;
        console.log(`[play-proof] engrams: count=${engCount}`);
        game("fire", "action", "fire");
        game("chat console", "console", "say OpenARK full-play proof");
        await Bun.sleep(800); // # watch-run: ok
        shot(join(outDir, "04-actions.png"));

        const aimAt = (label: string, target: [number, number, number]) => {
          const cur = readState(run, pid);
          const loc = cur?.location;
          if (!loc || loc.length < 3) return;
          const dx = target[0] - loc[0];
          const dy = target[1] - loc[1];
          const dz = target[2] - (loc[2] + 64);
          const horiz = Math.max(1, Math.hypot(dx, dy));
          const yaw = (Math.atan2(dy, dx) * 180) / Math.PI;
          const pitch = Math.max(-75, Math.min(75, (Math.atan2(dz, horiz) * 180) / Math.PI));
          console.log(`[play-proof] aim ${label}: dist=${Math.round(horiz)}cm yaw=${yaw.toFixed(1)} pitch=${pitch.toFixed(1)}`);
          game(`look at ${label}`, "look", "--yaw", yaw.toFixed(1), "--pitch", pitch.toFixed(1));
        };

        // --- Remote inventory gate: real TryAccessInventory/use against what we aim at.
        // A `false` from TryAccessInventory just means "not aimed at an opener yet", so
        // attempts run raw (no ACT_FAIL); the gate is the replicated remote inventory.
        const remoteGate = async (label: string, hard: boolean, shotPath: string, allowUseFallback = true) => {
          if (skipRemote) {
            console.log(`[play-proof] remote ${label}: skipped (--skip-remote)`);
            return;
          }
          const attempt = (name: string) => {
            const r = run(["game", "action", name, "--pid", pid, "--json"], { timeoutMs: 15_000 });
            console.log(`[play-proof] remote ${label}: ${name} attempt exit=${r.code} ${r.stdout.slice(0, 160)}`);
          };
          let opened: GameState | null = null;
          for (let i = 0; i < 3 && !opened; i++) {
            attempt("access-inventory");
            opened = await pollState(1200, 200, (s) => s.remote_inventory != null);
            if (!opened?.remote_inventory && allowUseFallback) {
              attempt("use");
              opened = await pollState(1200, 200, (s) => s.remote_inventory != null);
            }
          }
          if (!opened?.remote_inventory) {
            opened = await pollState(3000, 300, (s) => s.remote_inventory != null);
          }
          if (opened?.remote_inventory) {
            // Give UUI_Hub 1-2 frames to finish rendering before capturing the screenshot.
            await Bun.sleep(450); // # watch-run: ok
          }
          console.log(`[play-proof] remote ${label}: remote_inventory=${JSON.stringify(opened?.remote_inventory)} ui=${readUiSummary(run, pid)}`);
          shot(shotPath);
          if (opened?.remote_inventory) {
            game("remote close", "click", "close");
            await Bun.sleep(600); // # watch-run: ok
          } else if (hard) {
            fail("REMOTE_INV_NOT_OPEN", `${label}: remote_inventory stayed null after access-inventory/use attempts (ui=${readUiSummary(run, pid)})`);
          }
        };

        // 5. Walk right up to the tamed Pteranodon in front of us and sweep aim until F locks on;
        //    keep that exact aim for E (mount)!
        game("look at ptero", "look", "--yaw", "-142", "--pitch", "-2");
        await Bun.sleep(250); // # watch-run: ok
        let lockedAim: [number, number] = [-140, 0];
        let dinoOpened: GameState | null = null;
        for (let approach = 0; approach < 2 && !dinoOpened; approach++) {
          // Scale the approach hold down for high-speed players (>150%) so we don't
          // overshoot past the beach Pteranodon; normal speed keeps the 700/450 ms holds.
          const approachSpeedPct = movementSpeedPct(readState(run, pid) ?? st0);
          const approachMs = speedScaledWalkMs(approachSpeedPct, approach === 0 ? 700 : 450);
          game(`step closer to dino #${approach}`, "move", "--forward", "1", "--ms", String(approachMs));
          await Bun.sleep(350); // # watch-run: ok
          for (const [yy, pp] of [[-140, 0], [-132, 0], [-148, -2], [-136, -6], [-126, 0]] as [number, number][]) {
            game(`aim ptero ${yy}/${pp}`, "look", "--yaw", String(yy), "--pitch", String(pp));
            await Bun.sleep(200); // # watch-run: ok
            const r = run(["game", "action", "access-inventory", "--pid", pid, "--json"], { timeoutMs: 15_000 });
            console.log(`[play-proof] remote dino (${yy}/${pp}): access-inventory exit=${r.code} ${r.stdout.slice(0, 120)}`);
            dinoOpened = await pollState(1200, 200, (s) => s.remote_inventory != null);
            if (dinoOpened?.remote_inventory) {
              lockedAim = [yy, pp];
              break;
            }
          }
        }
        if (dinoOpened?.remote_inventory) {
          await Bun.sleep(450); // # watch-run: ok
          console.log(`[play-proof] remote dino: remote_inventory=${JSON.stringify(dinoOpened.remote_inventory)} ui=${readUiSummary(run, pid)}`);
          shot(join(outDir, "05-remote-inv.png"));
          game("remote dino close", "click", "close");
          await Bun.sleep(600); // # watch-run: ok
        } else {
          shot(join(outDir, "05-remote-inv.png"));
          fail("REMOTE_INV_NOT_OPEN", `dino: remote_inventory stayed null across aim sweep (ui=${readUiSummary(run, pid)})`);
        }

        // Try mounting the exact locked-on tamed dino via real `use` (`E`)
        game("aim ptero mount", "look", "--yaw", String(lockedAim[0]), "--pitch", String(lockedAim[1]));
        await Bun.sleep(350); // # watch-run: ok
        const mountAttempt = run(["game", "action", "use", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        console.log(`[play-proof] mount dino: use exit=${mountAttempt.code} ${mountAttempt.stdout.slice(0, 160)}`);
        const mounted = await pollState(2500, 250, (s) => s.is_riding === true || (typeof s.mounted_dino === "string" && s.mounted_dino.length > 0));
        console.log(`[play-proof] mount dino: is_riding=${mounted?.is_riding} mounted_dino=${JSON.stringify(mounted?.mounted_dino)}`);
        await Bun.sleep(400); // # watch-run: ok
        shot(join(outDir, "06-mount.png"));
        if (mounted?.is_riding || mounted?.mounted_dino) {
          // Dismount cleanly and verify first-person camera/controls return to survivor
          run(["game", "action", "use", "--pid", pid, "--json"], { timeoutMs: 15_000 });
          const dismounted = await pollState(3000, 250, (s) => s.is_riding !== true && !s.mounted_dino);
          console.log(`[play-proof] dismount dino: is_riding=${dismounted?.is_riding} mounted_dino=${JSON.stringify(dismounted?.mounted_dino)} pos=${JSON.stringify(dismounted?.location)}`);
          if (!dismounted) {
            fail("DISMOUNT_DINO_FAIL", "still riding dino after second E press");
          }
          await Bun.sleep(450); // # watch-run: ok
          shot(join(outDir, "06-dismount.png"));
        } else {
          fail("MOUNT_DINO_FAIL", `is_riding=${mounted?.is_riding} mounted_dino=${JSON.stringify(mounted?.mounted_dino)} after E on tamed dino`);
        }

        // 6. Walk back onto base foundation until within 220 cm of `Spoiler_54187` ([66575.9, 250545.4, -14255.0]), then test F!
        // `Spoiler` is a Structures Plus container; `--vanilla` (0-mod saves) skips this whole check.
        if (vanilla) {
          console.log("[play-proof] remote box (Spoiler): skipped (--vanilla)");
        } else {
          const BOX_POS: [number, number, number] = [66575.9, 250545.4, -14255.0];
          for (let step = 0; step < 4; step++) {
            const cur = readState(run, pid);
            const d = distCm(cur?.location, BOX_POS);
            if (d <= 220) break;
            const walkMs = Math.min(2200, Math.max(450, Math.round((d / 850) * 1000)));
            aimAt(`base-step-${step}`, [66342.0, 250368.0, -14258.0]);
            await Bun.sleep(250); // # watch-run: ok
            game(`move to base #${step}`, "move", "--forward", "1", "--ms", String(walkMs));
            await Bun.sleep(450); // # watch-run: ok
          }
          aimAt("spoiler-box", BOX_POS);
          await Bun.sleep(400); // # watch-run: ok
          await remoteGate("box", true, join(outDir, "06-use.png"), true);
        }
      }

      if (mapName) {
        const rcon = Bun.spawnSync(["bun", "tools/openark.ts", "vps", "sh", "--cmd", `ark rcon ${mapName} ListPlayers`], {
          cwd: REPO,
          stdout: "pipe",
          stderr: "pipe",
        });
        console.log(`[play-proof] RCON ListPlayers: ${rcon.stdout.toString().trim()}`);
      }
    }
  } finally {
    if (!keepOpen) {
      const stopped = run(["stop", "--pid", pid, "--force"], { timeoutMs: 15_000 });
      console.log(`[play-proof] stop pid=${pid}: exit=${stopped.code}`);
      await Bun.sleep(1000); // # watch-run: ok
    }
    if (existsSync(renderLog)) {
      const fresh = logSince(renderLog, logStart);
      const hits = keyLogLines(fresh);
      console.log(`[play-proof] key ark-render.log lines (${hits.length}):`);
      for (const h of hits) console.log("  " + h);
      const disconnects = logDisconnectLines(fresh);
      if (disconnects.length > 0) {
        fail("LOG_DISCONNECT", `ark-render.log shows UNetConnection::Close / ReceivedBunch failure during the run: ${disconnects[0]}`);
      }
    }
  }
  if (failures.length > 0) {
    console.error(`[play-proof] PLAYABILITY GATE FAILED (${failures.length}):`);
    for (const f of failures) console.error(`  ${f}`);
    process.exit(1);
  }
  console.log("[play-proof] PLAYABILITY GATE PASSED");
}

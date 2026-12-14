// launch.ts — `openark launch client|server`, `openark play`, and the
// `openark game` passthrough (Stage 71): one front door from nothing to
// standing in a test world, every step driven with game goto/wait instead of
// sitting at a menu. Every verb: --json, one human line, a next step on every
// error, non-zero exit on failure, never a prompt.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import * as rig from "../accept/rig.ts";
import {
  PlayError, applyTestmapSetting, errOut, exeSupportsFps, extractJson, gameState, gameUiScreen,
  isHelp, outOk, parseFps, parseFlags, parseRes, readSession, resolveExe, root, runCaptureSync, runExeCapture,
  rigGame, stageTestmapName, takeScreenshot, ensureTestmap, validMapName, usageError, waitForPhase,
  writeSession, type GameState, type TestmapInfo,
} from "./test-session.ts";
import { listArkProcesses, presenceLine } from "./instances.ts";
import { GAME_HELP, LAUNCH_HELP, PLAY_HELP, SUITE_HELP, USAGES } from "./help.ts";

const stamp = () => new Date().toISOString().replace(/[:.]/g, "-");
const secsSince = (t0: number) => Math.round(((Date.now() - t0) / 1000) * 10) / 10;

// ---------- launch client ----------

export interface ClientOpts {
  test: boolean;
  perf: boolean;
  tiny: boolean;
  full: boolean;
  visible: boolean;
  fresh: boolean;
  fps?: string;
  fpsExplicit: boolean;
  map?: string;
  join?: string;
  joinIsMap: boolean;
  res?: { w: number; h: number };
  wait?: "world" | "menu" | "none";
  timeoutS: number;
  mods?: string;
  json: boolean;
}

export function parseClientArgs(argv: string[]): ClientOpts {
  const f = parseFlags(argv, {
    bools: ["test", "perf", "tiny", "full", "visible", "fresh", "json"],
    values: ["fps", "map", "join", "res", "wait", "timeout", "mods"],
  }, USAGES.launch!);
  if (f.positional.length) throw usageError(`launch client takes no positional arguments, got '${f.positional.join(" ")}'`, USAGES.launch!);
  if (f.bools.has("tiny") && f.bools.has("full")) throw usageError("pick --tiny or --full, not both", USAGES.launch!);
  if (f.values.has("map") && f.values.has("join")) throw usageError("--map and --join conflict (join already says where to go)", USAGES.launch!);
  const test = f.bools.has("test");
  const map = f.values.has("map") ? validMapName(f.values.get("map")!) : undefined;
  let join: string | undefined;
  let joinIsMap = false;
  if (f.values.has("join")) {
    join = f.values.get("join")!;
    if (join.includes(":")) {
      if (!/^[^:\s]+:\d{1,5}$/.test(join)) throw usageError(`--join needs host:query_port or a map name, got '${join}'`, USAGES.launch!);
    } else {
      join = validMapName(join);
      joinIsMap = true;
    }
  }
  const waitRaw = f.values.get("wait");
  if (waitRaw !== undefined && !["world", "menu", "none"].includes(waitRaw)) {
    throw usageError(`--wait needs world|menu|none, got '${waitRaw}'`, USAGES.launch!);
  }
  const wait = waitRaw as ClientOpts["wait"];
  if (wait === "world" && !test && !join && !map) {
    throw usageError("--wait world needs --test, --join or --map", USAGES.launch!);
  }
  const timeoutRaw = f.values.get("timeout");
  const timeoutS = timeoutRaw === undefined ? 900 : Number(timeoutRaw);
  if (!Number.isInteger(timeoutS) || timeoutS < 5 || timeoutS > 3600) {
    throw usageError(`--timeout needs seconds 5..3600, got '${timeoutRaw}'`, USAGES.launch!);
  }
  return {
    test,
    perf: f.bools.has("perf"),
    tiny: f.bools.has("tiny"),
    full: f.bools.has("full"),
    visible: f.bools.has("visible"),
    fresh: f.bools.has("fresh"),
    fps: f.values.has("fps") ? parseFps(f.values.get("fps")!) : undefined,
    fpsExplicit: f.values.has("fps"),
    map,
    join,
    joinIsMap,
    res: f.values.has("res") ? parseRes(f.values.get("res")!) : undefined,
    wait,
    timeoutS,
    mods: f.values.get("mods"),
    json: f.bools.has("json"),
  };
}

const effectiveFps = (o: ClientOpts): string => (o.perf ? "max" : (o.fps ?? "30"));

function applyRigIni(values: Record<string, string>): void {
  const cfg = join(rig.rigDir, "ShooterGame", "Saved", "Config", "WindowsNoEditor", "GameUserSettings.ini");
  mkdirSync(dirname(cfg), { recursive: true });
  const text = existsSync(cfg) ? readFileSync(cfg, "utf8") : "";
  writeFileSync(cfg, rig.setIni(text, values));
}

/** Jon's Tiny resolution (for --perf's "real resolution"), or null. */
function jonResolution(): { w: number; h: number } | null {
  try {
    const ini = join(rig.jonTiny(), "ShooterGame", "Saved", "Config", "WindowsNoEditor", "GameUserSettings.ini");
    const text = readFileSync(ini, "utf8");
    const w = Number(/ResolutionSizeX=(\d+)/.exec(text)?.[1]);
    const h = Number(/ResolutionSizeY=(\d+)/.exec(text)?.[1]);
    return w > 0 && h > 0 ? { w, h } : null;
  } catch {
    return null;
  }
}

/**
 * One `game goto` drive with its output kept: a refusal names the screen and
 * carries goto's own reason (exit codes alone hide both).
 */
function gotoDrive(pid: number, goal: string, timeoutS: number, password?: string | null): { screen: string | null; detail: string } {
  const args = ["game", "goto", goal, "--pid", String(pid), "--timeout", String(timeoutS), "--json"];
  if (password) args.push("--password-stdin");
  else if (goal.startsWith("server:")) args.push("--use-saved-password");
  let cmd: string[];
  let env: Record<string, string>;
  try {
    ({ cmd, env } = rig.openarkArgs(args));
  } catch (e) {
    throw new PlayError(`rig OpenARK.exe unavailable: ${e instanceof Error ? e.message.split("\n")[0] : String(e)}`, "bun tools/accept/rig.ts install");
  }
  const r = runCaptureSync(cmd, { env, stdin: password ? `${password}\n` : undefined, timeoutMs: (timeoutS + 60) * 1000 });
  const j = extractJson<{ screen?: string; error?: string }>(r.out);
  const detail = (j?.error ?? `${r.err}\n${r.out}`.trim().replace(/\s+/g, " ")).slice(-400);
  return { screen: j?.screen ?? null, detail };
}

async function launchTestClient(opts: ClientOpts, t0: number): Promise<number> {
  const map = opts.joinIsMap ? opts.join! : (opts.map ?? "TheIsland");
  const wait = opts.wait ?? "world";
  const deadline = t0 + opts.timeoutS * 1000;
  const remaining = () => Math.max(5, Math.floor((deadline - Date.now()) / 1000));
  const desiredFps = effectiveFps(opts);

  let release: () => void;
  try {
    release = rig.lock("play launch --test");
  } catch (e) {
    throw new PlayError(`the rig is in use: ${e instanceof Error ? e.message.split("\n")[0] : String(e)}`, "openark ps — wait for the other rig user, then retry");
  }
  try {
    let existing = rig.rigPid();
    if (existing && opts.fresh) {
      rig.down();
      existing = null;
    }
    const mapMatches = (st: GameState | null): boolean =>
      Boolean(st && (opts.join && !opts.joinIsMap ? true : !st.map || st.map.toLowerCase() === map.toLowerCase()));

    if (existing) {
      const st = gameState(existing);
      if (wait === "world" && st?.phase === "in_world" && mapMatches(st)) {
        const shot = takeScreenshot(existing, join(root, "target", "play", `test-${stamp()}.png`));
        const sess = readSession();
        return outOk(opts.json,
          { pid: existing, map, server: sess?.server ?? null, phase: "world", secs: secsSince(t0), screenshot: shot, testmap: sess?.testmap ?? null, fpsCap: sess?.fpsCap ?? desiredFps, reused: true },
          `test game already in-world: pid ${existing} map ${map} phase world in ${secsSince(t0)}s (reused)${shot ? ` screenshot ${shot}` : ""}`);
      }
      if (wait !== "world") {
        const phase = st?.phase ?? "unknown";
        const shot = wait === "menu" ? takeScreenshot(existing, join(root, "target", "play", `test-menu-${stamp()}.png`)) : null;
        return outOk(opts.json,
          { pid: existing, map, server: readSession()?.server ?? null, phase, secs: secsSince(t0), screenshot: shot, reused: true },
          `test game pid ${existing} phase ${phase} (reused) in ${secsSince(t0)}s`);
      }
    }

    let tm: TestmapInfo | null = null;
    let server: string | null = null;
    let password: string | null = null;
    const wantJoin = wait === "world" || opts.join !== undefined;
    if (wantJoin) {
      if (opts.join && !opts.joinIsMap) {
        server = opts.join;
      } else {
        tm = await ensureTestmap(map, { mods: opts.mods, timeoutS: Math.min(remaining(), 600) });
        server = `${tm.ip}:${tm.queryPort}`;
        password = tm.serverPassword;
      }
    }

    if (!existing) {
      if (!existsSync(rig.openarkExe)) rig.install();
      else if (!existsSync(join(rig.rigWin64, "ShooterGame.exe"))) {
        rig.prepare(false);
        rig.install();
      }
    }

    const notes: string[] = [];
    let fpsCapSource: "flag" | "ini" | "none" = "none";
    const extra: string[] = [];
    if (!existing) {
      const fpsFlag = exeSupportsFps(rig.openarkExe);
      const iniValues: Record<string, string> = {};
      if (opts.res) {
        iniValues.ResolutionSizeX = String(opts.res.w);
        iniValues.ResolutionSizeY = String(opts.res.h);
      } else if (opts.perf) {
        const jr = jonResolution();
        if (jr) {
          iniValues.ResolutionSizeX = String(jr.w);
          iniValues.ResolutionSizeY = String(jr.h);
        }
      }
      if (fpsFlag) {
        extra.push("--fps", desiredFps);
        fpsCapSource = "flag";
      } else if (desiredFps !== "max") {
        iniValues.FrameRateLimit = `${desiredFps}.000000`;
        fpsCapSource = "ini";
        notes.push("cap via rig ini (this exe predates Stage 70 --fps)");
      } else {
        notes.push("--perf needs Stage 70 --fps in OpenARK.exe; rig ini still caps 30fps");
      }
      if (Object.keys(iniValues).length) applyRigIni(iniValues);
    } else if (opts.fpsExplicit || opts.perf || opts.res) {
      notes.push("running test game keeps its current cap/resolution; use --fresh to apply new ones");
    }

    const pid = existing ?? rig.up(Math.min(remaining(), 600), extra, opts.visible ? null : rig.DESKTOP, wait !== "none");

    if (wait === "none") {
      writeSession({ pid, testmap: tm?.name ?? null, map, server, fpsCap: desiredFps, startedAt: new Date().toISOString() });
      return outOk(opts.json,
        { pid, map, server, phase: "launching", secs: secsSince(t0), fpsCap: desiredFps, fpsCapSource },
        `test game launched: pid ${pid} map ${map} phase launching in ${secsSince(t0)}s${notes.length ? ` (${notes.join("; ")})` : ""}`);
    }
    if (wait === "menu") {
      const st = gameState(pid);
      const shot = takeScreenshot(pid, join(root, "target", "play", `test-menu-${stamp()}.png`));
      writeSession({ pid, testmap: tm?.name ?? null, map, server, fpsCap: desiredFps, startedAt: new Date().toISOString() });
      const phase = st?.phase ?? "main_menu";
      return outOk(opts.json,
        { pid, map, server, phase, secs: secsSince(t0), screenshot: shot, fpsCap: desiredFps, fpsCapSource },
        `test game at menu: pid ${pid} phase ${phase} in ${secsSince(t0)}s`);
    }

    // world: drive through the screens, then verify on the game's own state.
    // Fresh boots are at the menu by construction (up() waited for it): drive
    // server-first at once. A reused game may be travelling or parked, so its
    // phase picks the drive order.
    let st = existing ? gameState(pid) : null;
    let drv: { screen: string | null; detail: string } | null = null;
    const drives = !existing || st?.phase === "main_menu" ? [`server:${server!}`, "in-world"] : ["in-world", `server:${server!}`];
    for (const goal of drives) {
      if (st?.phase === "in_world" && mapMatches(st)) break;
      if (goal.startsWith("server:") && !server) continue;
      drv = gotoDrive(pid, goal, remaining(), goal.startsWith("server:") ? password : undefined);
      st = gameState(pid);
      if (st?.phase === "in_world") break;
    }
    if (st?.phase !== "in_world") {
      const screen = gameUiScreen(pid) ?? drv?.screen ?? st?.phase ?? "unknown";
      throw new PlayError(`game stuck at screen ${screen} (map ${st?.map ?? "-"}); goto could not drive it in-world${drv?.detail ? `: ${drv.detail}` : ""}`, `openark ps; tail ${rig.rigLog()}`);
    }
    const shot = takeScreenshot(pid, join(root, "target", "play", `test-${stamp()}.png`));
    writeSession({ pid, testmap: tm?.name ?? null, map, server, fpsCap: desiredFps, startedAt: new Date().toISOString() });
    const secs = secsSince(t0);
    return outOk(opts.json,
      { pid, map, server, phase: "world", secs, screenshot: shot, testmap: tm?.name ?? null, fpsCap: desiredFps, fpsCapSource, reused: Boolean(existing), ...(notes.length ? { note: notes.join("; ") } : {}) },
      `test world up: pid ${pid} map ${map} server ${server} phase world in ${secs}s cap ${desiredFps}fps${shot ? ` screenshot ${shot}` : " (state-verified; hidden-desktop capture unavailable)"}${notes.length ? ` (${notes.join("; ")})` : ""}`);
  } finally {
    release();
  }
}

// ---------- launch client (Jon's installs) ----------

function exeState(exe: string, pid: number): GameState | null {
  const r = runExeCapture(exe, ["game", "state", "--pid", String(pid), "--timeout", "10", "--json"], { timeoutMs: 30_000 });
  return extractJson<{ state?: GameState }>(r.out)?.state ?? null;
}

function exeUiScreen(exe: string, pid: number): string | null {
  const r = runExeCapture(exe, ["game", "ui", "--pid", String(pid), "--timeout", "10", "--json"], { timeoutMs: 30_000 });
  const j = extractJson<{ ui?: { screen?: string }; screen?: string }>(r.out);
  return j?.ui?.screen ?? j?.screen ?? null;
}

function exeWaitPhase(exe: string, pid: number, want: "in_world" | "main_menu", timeoutS: number): GameState {
  const what = want === "in_world" ? "world" : "menu";
  runExeCapture(exe, ["game", "wait", what, "--pid", String(pid), "--timeout", String(timeoutS), "--json"], { timeoutMs: (timeoutS + 30) * 1000 });
  const st = exeState(exe, pid);
  if (st?.phase === want) return st;
  throw new PlayError(`game did not reach ${want} in ${timeoutS}s (stuck at screen ${exeUiScreen(exe, pid) ?? st?.phase ?? "unknown"})`, "openark ps; OpenARK.exe game status");
}

function launchClient(opts: ClientOpts, t0: number): number {
  const jon = listArkProcesses().filter((p) => p.owner === "jon");
  if (jon.length) {
    const presence = presenceLine();
    throw new PlayError(
      `Jon's ARK is running (pid ${jon.map((p) => p.pid).join(", ")}); refusing to start in his install (presence: ${presence || "unknown"})`,
      "openark ps; or an agent game that never touches Jon's: openark launch client --test",
    );
  }
  const exe = resolveExe();
  if (!exe) throw new PlayError("no OpenARK.exe found", "cd installer && cargo build --profile fast --bin ark-patcher");
  const fpsFlag = exeSupportsFps(exe);
  const desiredFps = effectiveFps(opts);
  if (!fpsFlag && (opts.fpsExplicit || opts.perf)) {
    throw new PlayError(`--fps/--perf needs Stage 70 in OpenARK.exe; ${basename(exe)} predates it`, "rebuild OpenARK.exe from a checkout with Stage 70, or drop --fps/--perf");
  }
  const notes: string[] = [];
  if (!fpsFlag) notes.push("launched uncapped: this exe predates --fps (Stage 70)");
  const installFlags = opts.tiny ? ["--tiny"] : opts.full ? ["--full"] : [];
  const wait = opts.wait ?? "menu";

  let pid: number;
  if (opts.join) {
    const args = ["join", opts.join, ...installFlags, ...(fpsFlag ? ["--fps", desiredFps] : []), "--json"];
    const r = runExeCapture(exe, args, { timeoutMs: 300_000 });
    const j = extractJson<{ pid?: number }>(r.out);
    if (r.code !== 0 || !j?.pid) {
      throw new PlayError(`join failed: ${(r.err || r.out).trim().split(/\r?\n/).slice(-2).join("; ") || `exit ${r.code}`}`, "openark ps; OpenARK.exe game status");
    }
    pid = j.pid;
  } else {
    const args = ["launch", ...installFlags, ...(opts.map ? ["--map", opts.map] : []), ...(fpsFlag ? ["--fps", desiredFps] : []), "--json"];
    const r = runExeCapture(exe, args, { timeoutMs: 300_000 });
    const j = extractJson<{ pid?: number }>(r.out);
    if (r.code !== 0 || !j?.pid) {
      throw new PlayError(`launch failed: ${(r.err || r.out).trim().split(/\r?\n/).slice(-2).join("; ") || `exit ${r.code}`}`, "openark ps; OpenARK.exe game status");
    }
    pid = j.pid;
  }

  let phase = "launching";
  if (wait === "menu") {
    phase = exeWaitPhase(exe, pid, "main_menu", Math.min(opts.timeoutS, 600)).phase ?? "main_menu";
  } else if (wait === "world") {
    if (opts.join) {
      runExeCapture(exe, ["game", "goto", "in-world", "--pid", String(pid), "--timeout", String(Math.min(opts.timeoutS, 900)), "--json"], { timeoutMs: (Math.min(opts.timeoutS, 900) + 30) * 1000 });
    } else {
      // --map local listen game: spawn edge into the world.
      runExeCapture(exe, ["game", "goto", "in-world", "--pid", String(pid), "--timeout", String(Math.min(opts.timeoutS, 900)), "--json"], { timeoutMs: (Math.min(opts.timeoutS, 900) + 30) * 1000 });
    }
    const st = exeState(exe, pid);
    if (st?.phase !== "in_world") {
      throw new PlayError(`game stuck at screen ${exeUiScreen(exe, pid) ?? st?.phase ?? "unknown"} (map ${st?.map ?? "-"})`, "openark ps; OpenARK.exe game status");
    }
    phase = "in_world";
  }

  if (opts.res) {
    for (const [k, v] of [["ResolutionSizeX", opts.res.w], ["ResolutionSizeY", opts.res.h]] as const) {
      const r = runExeCapture(exe, ["game", "settings", "--set", `${k}=${v}`, "--pid", String(pid), "--timeout", "20", "--json"], { timeoutMs: 60_000 });
      if (r.code !== 0) notes.push(`${k} not applied live (exit ${r.code})`);
    }
  }

  const secs = secsSince(t0);
  return outOk(opts.json,
    { pid, map: opts.map ?? null, server: opts.join ?? null, phase, secs, fpsCap: desiredFps, capApplied: fpsFlag, ...(notes.length ? { note: notes.join("; ") } : {}) },
    `launched: pid ${pid} phase ${phase} in ${secs}s cap ${desiredFps}fps${notes.length ? ` (${notes.join("; ")})` : ""}`);
}

async function cmdLaunchClient(argv: string[]): Promise<number> {
  if (isHelp(argv)) {
    console.log(LAUNCH_HELP);
    return 0;
  }
  const opts = parseClientArgs(argv);
  const t0 = Date.now();
  return opts.test ? launchTestClient(opts, t0) : launchClient(opts, t0);
}

// ---------- launch server ----------

export interface ServerOpts {
  test: boolean;
  down: boolean;
  map: string;
  mods?: string;
  testmap?: string;
  sets: string[];
  timeoutS: number;
  json: boolean;
}

export function parseServerArgs(argv: string[]): ServerOpts {
  const f = parseFlags(argv, { bools: ["test", "down", "json"], values: ["map", "mods", "testmap", "timeout"], multi: ["set"] }, USAGES.launch!);
  if (f.positional.length) throw usageError(`launch server takes no positional arguments, got '${f.positional.join(" ")}'`, USAGES.launch!);
  const timeoutRaw = f.values.get("timeout");
  const timeoutS = timeoutRaw === undefined ? 600 : Number(timeoutRaw);
  if (!Number.isInteger(timeoutS) || timeoutS < 5 || timeoutS > 3600) {
    throw usageError(`--timeout needs seconds 5..3600, got '${timeoutRaw}'`, USAGES.launch!);
  }
  return {
    test: f.bools.has("test"),
    down: f.bools.has("down"),
    map: f.values.has("map") ? validMapName(f.values.get("map")!) : "TheIsland",
    mods: f.values.get("mods"),
    testmap: f.values.get("testmap"),
    sets: f.multi.get("set") ?? [],
    timeoutS,
    json: f.bools.has("json"),
  };
}

async function cmdLaunchServer(argv: string[]): Promise<number> {
  if (isHelp(argv)) {
    console.log(LAUNCH_HELP);
    return 0;
  }
  const o = parseServerArgs(argv);
  if (!o.test && !o.down) {
    throw usageError("launch server runs testmaps only; live maps are `openark vps start <map>`", USAGES.launch!);
  }
  const name = o.testmap ?? stageTestmapName(o.map);
  if (o.down) {
    const r = runCaptureSync(["bun", join(root, "tools", "openark.ts"), "vps", "testmap", "down", name, "--force"], { timeoutMs: 180_000 });
    if (r.code !== 0) {
      throw new PlayError(`testmap down failed for ${name}: ${(r.err || r.out).trim().split(/\r?\n/).slice(-1)[0] ?? r.code}`, "openark ps");
    }
    return outOk(o.json, { testmap: name, map: o.map, state: "down" }, `testmap ${name} down`);
  }
  const tm = await ensureTestmap(o.map, { mods: o.mods, testmap: o.testmap, timeoutS: o.timeoutS });
  const applied: string[] = [];
  for (const kv of o.sets) {
    const eq = kv.indexOf("=");
    if (eq <= 0) throw usageError(`--set needs k=v, got '${kv}'`, USAGES.launch!);
    applyTestmapSetting(tm, kv.slice(0, eq), kv.slice(eq + 1));
    applied.push(kv);
  }
  const server = `${tm.ip}:${tm.queryPort}`;
  return outOk(o.json,
    { testmap: tm.name, map: tm.map, server, join: server, gamePort: tm.gamePort, queryPort: tm.queryPort, state: tm.state, mods: tm.mods, ...(applied.length ? { applied } : {}) },
    `testmap ${tm.name} (${tm.map}) online — join ${server} (game ${tm.gamePort})${applied.length ? ` settings: ${applied.join(", ")}` : ""}`);
}

// ---------- play (Jon's own launch) ----------

const PLAY_WARNING = "warning: this is Jon's own game (his install, visible, uncapped) — agents use `openark launch client --test` instead";

export function parsePlayArgs(argv: string[]): { map?: string; tiny: boolean; full: boolean; json: boolean } {
  const f = parseFlags(argv, { bools: ["json", "tiny", "full"] }, USAGES.play!);
  if (f.bools.has("tiny") && f.bools.has("full")) throw usageError("pick --tiny or --full, not both", USAGES.play!);
  if (f.positional.length > 1) throw usageError(`play takes at most one map, got '${f.positional.join(" ")}'`, USAGES.play!);
  return { map: f.positional[0] ? validMapName(f.positional[0]) : undefined, tiny: f.bools.has("tiny"), full: f.bools.has("full"), json: f.bools.has("json") };
}

export async function cmdPlay(argv: string[]): Promise<number> {
  if (isHelp(argv)) {
    console.log(PLAY_HELP);
    return 0;
  }
  const o = parsePlayArgs(argv);
  const exe = resolveExe();
  if (!exe) throw new PlayError("no OpenARK.exe found", "cd installer && cargo build --profile fast --bin ark-patcher");

  const jon = listArkProcesses().filter((p) => p.owner === "jon");
  if (jon.length) {
    const pid = jon[0]!.pid;
    const st = gameState(pid);
    const phase = st?.phase ?? "unknown";
    if (!o.json) console.log(PLAY_WARNING);
    return outOk(o.json, { pid, phase, alreadyRunning: true, map: o.map ?? st?.map ?? null, warning: PLAY_WARNING },
      `Jon's game already running: pid ${pid} phase ${phase}`);
  }

  if (!o.json) console.log(PLAY_WARNING);
  const args = ["launch", ...(o.tiny ? ["--tiny"] : o.full ? ["--full"] : []), ...(o.map ? ["--map", o.map] : [])];
  // No cap for Jon: pass --fps max explicitly when the exe knows it (Stage 70's default would cap).
  const capped = exeSupportsFps(exe);
  if (capped) args.push("--fps", "max");
  args.push("--json");
  const r = runExeCapture(exe, args, { timeoutMs: 300_000 });
  const j = extractJson<{ pid?: number }>(r.out);
  if (r.code !== 0 || !j?.pid) {
    throw new PlayError(`launch failed: ${(r.err || r.out).trim().split(/\r?\n/).slice(-2).join("; ") || `exit ${r.code}`}`, "OpenARK.exe game status");
  }
  return outOk(o.json,
    { pid: j.pid, map: o.map ?? null, cap: capped ? "max" : null, warning: PLAY_WARNING },
    `Jon's game launched: pid ${j.pid} map ${o.map ?? "-"} (visible, uncapped)`);
}

// ---------- game passthrough ----------

export const GAME_READONLY = new Set(["hello", "state", "ui", "events", "status", "crash", "screenshot", "browser", "engrams", "logs", "wait", "servers"]);

/** Read-only for Jon's game: known passive verbs, and settings only without --set. */
export function isReadonlyGameVerb(verb: string, rest: string[]): boolean {
  if (verb === "settings") return !rest.some((a) => a === "--set" || a.startsWith("--set="));
  return GAME_READONLY.has(verb);
}

export async function cmdGame(argv: string[]): Promise<number> {
  if (!argv.length || argv[0] === "--help" || argv[0] === "-h") {
    console.log(GAME_HELP);
    return argv.length ? 0 : 2;
  }
  const json = argv.includes("--json");
  let jon = false;
  let pidArg: string | undefined;
  const passthrough: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (a === "--jon") jon = true;
    else if (a === "--pid") pidArg = argv[++i];
    else if (a.startsWith("--pid=")) pidArg = a.slice("--pid=".length);
    else passthrough.push(a);
  }
  const verb = passthrough[0] ?? "";

  const procs = listArkProcesses();
  let pid: number;
  if (pidArg !== undefined) {
    pid = Number(pidArg);
    if (!Number.isInteger(pid) || pid <= 0) throw usageError(`--pid needs a number, got '${pidArg}'`, USAGES.game!);
  } else if (jon) {
    const p = procs.find((x) => x.owner === "jon");
    if (!p) throw new PlayError("Jon is not playing right now", "openark ps");
    pid = p.pid;
  } else {
    const sess = readSession();
    const alive = sess?.pid && procs.some((x) => x.pid === sess.pid) ? sess.pid : rig.rigPid();
    if (!alive) throw new PlayError("no test game running", "openark launch client --test");
    pid = alive;
  }

  const owner = procs.find((x) => x.pid === pid)?.owner ?? (jon ? "jon" : "rig");
  if ((jon || owner === "jon") && !isReadonlyGameVerb(verb, passthrough)) {
    throw new PlayError(`--jon is read-only; '${verb || "?"}' would change Jon's game`, `drive the test game instead without --jon, or check with: openark game state --jon`);
  }

  const exe = owner === "rig" ? rig.openarkExe : (resolveExe() ?? rig.openarkExe);
  if (!exe || !existsSync(exe)) {
    throw new PlayError(`OpenARK.exe not found (${exe ?? "none resolved"})`, owner === "rig" ? "bun tools/accept/rig.ts install" : "cd installer && cargo build --profile fast --bin ark-patcher");
  }
  const args = [exe, "game", ...passthrough];
  if (pidArg === undefined) args.push("--pid", String(pid));
  const proc = Bun.spawn(args, { stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

// ---------- dispatcher ----------

async function cmdLaunch(argv: string[]): Promise<number> {
  const sub = argv[0];
  if (sub === "client") return cmdLaunchClient(argv.slice(1));
  if (sub === "server") return cmdLaunchServer(argv.slice(1));
  if (!sub || isHelp(argv)) {
    console.log(LAUNCH_HELP);
    return sub ? 0 : 2;
  }
  throw usageError(`launch needs client or server, got '${sub}'`, USAGES.launch!);
}

export async function main(argv: string[]): Promise<number> {
  const json = argv.includes("--json");
  try {
    const [verb, ...rest] = argv;
    switch (verb) {
      case "launch":
        return await cmdLaunch(rest);
      case "play":
        return await cmdPlay(rest);
      case "game":
        return await cmdGame(rest);
      default:
        throw usageError(`unknown play verb '${verb ?? ""}'\n${SUITE_HELP}`, USAGES.launch!);
    }
  } catch (e) {
    return errOut(e, json);
  }
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

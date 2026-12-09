// play.ts — Durable 1-command interactive ASA play launcher wrapping client-seed/launch-mp-thin.ts.
// Prevents the 3 classic live-play footguns BEFORE launching ArkAscended.exe:
//   1. Checks GameUserSettings.ini for accidentally disabled visual/foliage settings (warns, or fixes with --fix-ini).
//   2. Queries lock-free RCON ListPlayers and auto-kicks any stale ghost session for Jon's PlayerId.
//   3. Detects hidden sandbox desktops (GetThreadDesktop != "Default") and refuses invisible launches unless --allow-hidden.
// Usage:
//   bun tools/play.ts [--host <IP:7777>] [--local] [--no-virtual-ucas] [--fix-ini] [--no-kick]
//                     [--allow-hidden] [--dry-run] [--json] [-- <extra launch-mp-thin args>]

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import {
  DEFAULT_RCON_PASSWORD,
  DEFAULT_RCON_PORT,
  parseHostPort,
  parseListPlayersOutput,
  resolveGcpServerIp,
  sendRconCommand,
  type PlayerEntry,
} from "./rcon";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_CLIENT_DIR =
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
export const DEFAULT_GAME_USER_SETTINGS_INI = path.join(
  DEFAULT_CLIENT_DIR,
  "ShooterGame",
  "Saved",
  "Config",
  "Windows",
  "GameUserSettings.ini",
);
export const DEFAULT_LAUNCH_SCRIPT = path.join(REPO_ROOT, "client-seed", "launch-mp-thin.ts");
export const DEFAULT_JON_PLAYER_ID = "0002f4b5802f4f83a856cba1ac06ed5f";
export const DEFAULT_JON_PLAYER_NAME = "Jon";

export interface IniVisualIssue {
  key: string;
  currentValue: string;
  recommendedValue: string;
  reason: string;
}

export interface DesktopCheckResult {
  desktopName: string;
  isInteractiveDefault: boolean;
  allowed: boolean;
  reason: string;
}

export interface StaleSessionPlan {
  playersOnline: PlayerEntry[];
  matchedGhosts: PlayerEntry[];
  willKick: PlayerEntry[];
  skippedReason?: string;
}

export interface PlayOptions {
  mode: "mp-remote" | "mp-local" | "singleplayer";
  host: string | null;
  rconHost: string | null;
  rconPort: number;
  rconPassword: string;
  virtualUcas: boolean;
  withServer: boolean;
  gusIniPath: string;
  fixIni: boolean;
  noKick: boolean;
  forceKick: boolean;
  playerId: string;
  playerName: string;
  allowHidden: boolean;
  dryRun: boolean;
  json: boolean;
  extraArgs: string[];
}

/** Audit GameUserSettings.ini text for accidentally disabled fluid/foliage visual settings. */
export function auditGameUserSettingsIni(content: string): IniVisualIssue[] {
  const issues: IniVisualIssue[] = [];
  const kv = new Map<string, string>();
  for (const raw of content.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line || line.startsWith(";") || line.startsWith("[")) continue;
    const eq = line.indexOf("=");
    if (eq === -1) continue;
    const k = line.slice(0, eq).trim();
    const v = line.slice(eq + 1).trim();
    kv.set(k.toLowerCase(), v);
  }

  const fluid = kv.get("benablefluidinteraction");
  if (fluid !== undefined && fluid.toLowerCase() === "false") {
    issues.push({
      key: "bEnableFluidInteraction",
      currentValue: fluid,
      recommendedValue: "True",
      reason: "Fluid/water & foliage interaction simulation is disabled (still plants/water)",
    });
  }

  const folDist = kv.get("foliageinteractiondistance");
  if (folDist !== undefined) {
    const num = Number(folDist);
    if (Number.isFinite(num) && num < 0.5) {
      issues.push({
        key: "FoliageInteractionDistance",
        currentValue: folDist,
        recommendedValue: "1.000000",
        reason: `FoliageInteractionDistance=${folDist} (< 0.5) suppresses foliage wind/brush reaction`,
      });
    }
  }

  const folDistLimit = kv.get("foliageinteractiondistancelimit");
  if (folDistLimit !== undefined) {
    const num = Number(folDistLimit);
    if (Number.isFinite(num) && num < 0.5) {
      issues.push({
        key: "FoliageInteractionDistanceLimit",
        currentValue: folDistLimit,
        recommendedValue: "1.000000",
        reason: `FoliageInteractionDistanceLimit=${folDistLimit} (< 0.5) clamps foliage interaction radius`,
      });
    }
  }

  const folQtyLimit = kv.get("foliageinteractionquantitylimit");
  if (folQtyLimit !== undefined) {
    const num = Number(folQtyLimit);
    if (Number.isFinite(num) && num < 0.5) {
      issues.push({
        key: "FoliageInteractionQuantityLimit",
        currentValue: folQtyLimit,
        recommendedValue: "1.000000",
        reason: `FoliageInteractionQuantityLimit=${folQtyLimit} (< 0.5) clamps simultaneous foliage reactions`,
      });
    }
  }

  return issues;
}

/** Patch detected visual issues inside GameUserSettings.ini content cleanly, preserving line endings. */
export function fixGameUserSettingsIniContent(
  content: string,
  issues: IniVisualIssue[],
): { updated: string; fixedKeys: string[] } {
  if (issues.length === 0) return { updated: content, fixedKeys: [] };
  const eol = content.includes("\r\n") ? "\r\n" : "\n";
  const byKey = new Map(issues.map((i) => [i.key.toLowerCase(), i]));
  const fixedKeys: string[] = [];

  const lines = content.split(/\r?\n/).map((line) => {
    const trimmed = line.trim();
    const eq = trimmed.indexOf("=");
    if (eq === -1 || trimmed.startsWith(";") || trimmed.startsWith("[")) return line;
    const rawKey = trimmed.slice(0, eq).trim();
    const issue = byKey.get(rawKey.toLowerCase());
    if (!issue) return line;
    fixedKeys.push(issue.key);
    return `${issue.key}=${issue.recommendedValue}`;
  });

  return { updated: lines.join(eol), fixedKeys };
}

/** Query the current Win32 thread desktop name via GetThreadDesktop + GetUserObjectInformationW (zero subprocesses). */
export function detectCurrentDesktopName(): string {
  if (process.platform !== "win32") return "Default";
  try {
    // Lazy-load bun:ffi so offline test runners never initialize FFI bindings unless invoked.
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const { dlopen, FFIType, ptr } = require("bun:ffi") as typeof import("bun:ffi");
    const kernel32 = dlopen("kernel32.dll", {
      GetCurrentThreadId: { args: [], returns: FFIType.u32 },
    });
    const user32 = dlopen("user32.dll", {
      GetThreadDesktop: { args: [FFIType.u32], returns: FFIType.ptr },
      GetUserObjectInformationW: {
        args: [FFIType.ptr, FFIType.i32, FFIType.ptr, FFIType.u32, FFIType.ptr],
        returns: FFIType.i32,
      },
    });
    const tid = kernel32.symbols.GetCurrentThreadId();
    const hDesk = user32.symbols.GetThreadDesktop(tid);
    if (!hDesk) return "Unknown";
    const UOI_NAME = 2;
    const buf = new Uint8Array(512);
    const needed = new Uint32Array(1);
    const ok = user32.symbols.GetUserObjectInformationW(hDesk, UOI_NAME, ptr(buf), buf.byteLength, ptr(needed));
    if (!ok) return "Unknown";
    const byteLen = Math.min(needed[0] || buf.byteLength, buf.byteLength);
    // Decode UTF-16LE up to first NUL
    const view = new Uint16Array(buf.buffer, buf.byteOffset, Math.floor(byteLen / 2));
    let end = view.indexOf(0);
    if (end === -1) end = view.length;
    const name = String.fromCharCode(...view.subarray(0, end)).trim();
    return name || "Unknown";
  } catch {
    return "Unknown";
  }
}

export function evaluateDesktopVisibility(desktopName: string, allowHidden: boolean): DesktopCheckResult {
  const clean = desktopName.trim() || "Unknown";
  const isInteractiveDefault = clean.toLowerCase() === "default";
  if (isInteractiveDefault) {
    return {
      desktopName: clean,
      isInteractiveDefault: true,
      allowed: true,
      reason: `Visible interactive desktop '${clean}'`,
    };
  }
  if (allowHidden) {
    return {
      desktopName: clean,
      isInteractiveDefault: false,
      allowed: true,
      reason: `Hidden desktop '${clean}' permitted via --allow-hidden`,
    };
  }
  return {
    desktopName: clean,
    isInteractiveDefault: false,
    allowed: false,
    reason: `Refusing silent invisible launch on non-interactive desktop '${clean}' (expected 'Default'; run on Jon's visible desktop or pass --allow-hidden)`,
  };
}

/** Decide which online sessions in RCON ListPlayers are stale ghosts that should be kicked before joining. */
export function planStaleSessionKicks(opts: {
  players: PlayerEntry[];
  playerId: string;
  playerName: string;
  localClientRunning: boolean;
  forceKick: boolean;
}): StaleSessionPlan {
  const targetId = opts.playerId.trim().toLowerCase();
  const targetName = opts.playerName.trim().toLowerCase();
  const matchedGhosts = opts.players.filter(
    (p) =>
      (targetId && p.playerId.toLowerCase() === targetId) ||
      (targetName && p.name.toLowerCase() === targetName),
  );
  if (matchedGhosts.length === 0) {
    return { playersOnline: opts.players, matchedGhosts: [], willKick: [] };
  }
  if (opts.localClientRunning && !opts.forceKick) {
    return {
      playersOnline: opts.players,
      matchedGhosts,
      willKick: [],
      skippedReason: "ArkAscended.exe is already running locally (pass --force-kick to kick active session)",
    };
  }
  return {
    playersOnline: opts.players,
    matchedGhosts,
    willKick: matchedGhosts,
  };
}

/** Build the exact launch-mp-thin.ts argv from resolved PlayOptions. */
export function buildLaunchMpThinArgs(opts: PlayOptions, resolvedHost: string | null): string[] {
  const args = [DEFAULT_LAUNCH_SCRIPT, "--mode", opts.mode];
  if (opts.mode === "mp-remote" && resolvedHost) {
    args.push("--host", resolvedHost);
  } else if (opts.mode === "mp-local") {
    if (opts.withServer) args.push("--with-server");
    if (resolvedHost) args.push("--target", resolvedHost);
  }
  if (opts.virtualUcas) {
    args.push("--virtual-ucas");
  }
  if (opts.dryRun) {
    args.push("--dry-run");
  }
  args.push(...opts.extraArgs);
  return args;
}

export function parsePlayArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): PlayOptions {
  let mode: PlayOptions["mode"] = "mp-remote";
  let host: string | null = null;
  let rconHost: string | null = null;
  let rconPort = DEFAULT_RCON_PORT;
  let rconPassword = env.ASA_RCON_PASSWORD ?? DEFAULT_RCON_PASSWORD;
  let virtualUcas = true;
  let withServer = false;
  let gusIniPath = env.ASA_GAME_USER_SETTINGS_INI ?? DEFAULT_GAME_USER_SETTINGS_INI;
  let fixIni = false;
  let noKick = false;
  let forceKick = false;
  let playerId = env.ASA_PLAYER_ID ?? DEFAULT_JON_PLAYER_ID;
  let playerName = env.ASA_PLAYER_NAME ?? DEFAULT_JON_PLAYER_NAME;
  let allowHidden = false;
  let dryRun = false;
  let json = false;
  const extraArgs: string[] = [];

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--") {
      extraArgs.push(...argv.slice(i + 1));
      break;
    }
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`Missing value for ${a}`);
      return v;
    };
    if (a === "--host") {
      host = next();
    } else if (a === "--local") {
      mode = "mp-local";
      withServer = true;
    } else if (a === "--singleplayer") {
      mode = "singleplayer";
    } else if (a === "--mode") {
      const m = next();
      if (m !== "mp-remote" && m !== "mp-local" && m !== "singleplayer") {
        throw new Error(`Invalid --mode '${m}'`);
      }
      mode = m;
    } else if (a === "--rcon-host") {
      rconHost = next();
    } else if (a === "--rcon-port") {
      rconPort = Number(next());
    } else if (a === "--rcon-pass" || a === "--pass") {
      rconPassword = next();
    } else if (a === "--virtual-ucas") {
      virtualUcas = true;
    } else if (a === "--no-virtual-ucas") {
      virtualUcas = false;
    } else if (a === "--with-server") {
      withServer = true;
    } else if (a === "--gus-ini") {
      gusIniPath = next();
    } else if (a === "--fix-ini") {
      fixIni = true;
    } else if (a === "--no-kick") {
      noKick = true;
    } else if (a === "--force-kick") {
      forceKick = true;
    } else if (a === "--player-id") {
      playerId = next();
    } else if (a === "--player-name") {
      playerName = next();
    } else if (a === "--allow-hidden") {
      allowHidden = true;
    } else if (a === "--dry-run") {
      dryRun = true;
    } else if (a === "--json") {
      json = true;
    } else if (a === "--help" || a === "-h") {
      throw new Error(
        "Usage: bun tools/play.ts [--host <IP:7777>] [--local] [--no-virtual-ucas] [--fix-ini] [--no-kick] [--allow-hidden] [--dry-run] [--json] [-- <extra launch-mp-thin args>]",
      );
    } else {
      throw new Error(`Unknown argument '${a}' (use '--' before launch-mp-thin passthrough flags)`);
    }
  }

  return {
    mode,
    host,
    rconHost,
    rconPort,
    rconPassword,
    virtualUcas,
    withServer,
    gusIniPath,
    fixIni,
    noKick,
    forceKick,
    playerId,
    playerName,
    allowHidden,
    dryRun,
    json,
    extraArgs,
  };
}

function isLocalClientRunning(): boolean {
  if (process.platform !== "win32") return false;
  const res = Bun.spawnSync([
    "powershell",
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    "if (Get-Process -Name 'ArkAscended' -ErrorAction SilentlyContinue) { '1' } else { '0' }",
  ]);
  return res.stdout.toString().trim() === "1";
}

export interface PlayPreflightDeps {
  desktopName?: string;
  gcpCachePath?: string;
  localClientRunning?: boolean;
  rconExec?: (opts: {
    host: string;
    port: number;
    password: string;
    command: string;
    timeoutMs?: number;
  }) => Promise<{ reply: string; ms: number }>;
}

export interface PlayPreflightReport {
  ok: boolean;
  blockedReason: string | null;
  desktop: DesktopCheckResult;
  resolvedGameHost: string | null;
  resolvedRconTarget: { host: string; port: number } | null;
  iniPath: string;
  iniExists: boolean;
  iniIssues: IniVisualIssue[];
  iniFixedKeys: string[];
  staleSession: StaleSessionPlan | null;
  kickedPlayers: string[];
  rconError: string | null;
  launchArgv: string[];
  dryRun: boolean;
}

/** Execute all preflight checks (desktop visibility, GameUserSettings INI audit/fix, RCON ghost-session kick). */
export async function runPlayPreflight(
  opts: PlayOptions,
  deps: PlayPreflightDeps = {},
): Promise<PlayPreflightReport> {
  const desktopName = deps.desktopName ?? detectCurrentDesktopName();
  const desktop = evaluateDesktopVisibility(desktopName, opts.allowHidden);

  // 1) Resolve game host & RCON target
  let resolvedGameHost: string | null = opts.host;
  let rconIp: string | null = null;
  let rconPort = opts.rconPort;

  if (opts.mode === "mp-remote") {
    if (!resolvedGameHost) {
      const gcp = resolveGcpServerIp(deps.gcpCachePath);
      if (gcp.ip) {
        resolvedGameHost = `${gcp.ip}:7777`;
        rconIp = gcp.ip;
      }
    } else {
      const parsed = parseHostPort(resolvedGameHost, 7777);
      resolvedGameHost = `${parsed.host}:${parsed.port}`;
      rconIp = parsed.host;
    }
  }
  if (opts.rconHost) {
    const parsed = parseHostPort(opts.rconHost, opts.rconPort);
    rconIp = parsed.host;
    rconPort = parsed.port;
  }
  const resolvedRconTarget = rconIp ? { host: rconIp, port: rconPort } : null;

  // 2) Audit (and optionally fix) GameUserSettings.ini
  const iniExists = existsSync(opts.gusIniPath);
  let iniIssues: IniVisualIssue[] = [];
  let iniFixedKeys: string[] = [];
  if (iniExists) {
    const raw = readFileSync(opts.gusIniPath, "utf8");
    iniIssues = auditGameUserSettingsIni(raw);
    if (opts.fixIni && iniIssues.length > 0 && !opts.dryRun) {
      const backupPath = `${opts.gusIniPath}.asa-play-backup`;
      if (!existsSync(backupPath)) {
        writeFileSync(backupPath, raw, "utf8");
      }
      const fixed = fixGameUserSettingsIniContent(raw, iniIssues);
      writeFileSync(opts.gusIniPath, fixed.updated, "utf8");
      iniFixedKeys = fixed.fixedKeys;
      iniIssues = auditGameUserSettingsIni(fixed.updated);
    }
  }

  // 3) Check RCON ListPlayers & plan/execute stale ghost kick
  let staleSession: StaleSessionPlan | null = null;
  const kickedPlayers: string[] = [];
  let rconError: string | null = null;
  const rconFn = deps.rconExec ?? sendRconCommand;

  if (!opts.noKick && resolvedRconTarget) {
    try {
      const lp = await rconFn({
        host: resolvedRconTarget.host,
        port: resolvedRconTarget.port,
        password: opts.rconPassword,
        command: "ListPlayers",
        timeoutMs: 3_000,
      });
      const players = parseListPlayersOutput(lp.reply);
      const localRunning = deps.localClientRunning ?? isLocalClientRunning();
      staleSession = planStaleSessionKicks({
        players,
        playerId: opts.playerId,
        playerName: opts.playerName,
        localClientRunning: localRunning,
        forceKick: opts.forceKick,
      });
      if (!opts.dryRun && desktop.allowed) {
        for (const ghost of staleSession.willKick) {
          await rconFn({
            host: resolvedRconTarget.host,
            port: resolvedRconTarget.port,
            password: opts.rconPassword,
            command: `KickPlayer ${ghost.playerId}`,
            timeoutMs: 3_000,
          });
          kickedPlayers.push(`${ghost.name} (${ghost.playerId})`);
        }
      }
    } catch (err) {
      rconError = err instanceof Error ? err.message : String(err);
    }
  }

  const launchArgv = buildLaunchMpThinArgs(opts, resolvedGameHost);
  let blockedReason: string | null = null;
  if (!desktop.allowed) {
    blockedReason = desktop.reason;
  } else if (opts.mode === "mp-remote" && !resolvedGameHost) {
    blockedReason =
      "Could not resolve remote server IP from ~/.compute-fleet/gcp-status.json; pass --host <IP:7777>";
  }

  return {
    ok: blockedReason === null,
    blockedReason,
    desktop,
    resolvedGameHost,
    resolvedRconTarget,
    iniPath: opts.gusIniPath,
    iniExists,
    iniIssues,
    iniFixedKeys,
    staleSession,
    kickedPlayers,
    rconError,
    launchArgv,
    dryRun: opts.dryRun,
  };
}

if (import.meta.main) {
  const t0 = performance.now();
  try {
    const opts = parsePlayArgs(process.argv.slice(2));
    const report = await runPlayPreflight(opts);
    const ms = Number((performance.now() - t0).toFixed(1));

    if (opts.json || opts.dryRun || !report.ok) {
      if (opts.json) {
        console.log(JSON.stringify({ ...report, preflightMs: ms }, null, 2));
      } else {
        console.log(`=== ASA PLAY PREFLIGHT (${ms} ms, dryRun=${opts.dryRun}) ===`);
        console.log(`  desktop: ${report.desktop.desktopName} (${report.desktop.reason})`);
        console.log(`  target:  mode=${opts.mode}  game=${report.resolvedGameHost ?? "none"}  rcon=${report.resolvedRconTarget ? `${report.resolvedRconTarget.host}:${report.resolvedRconTarget.port}` : "none"}`);
        if (report.iniFixedKeys.length > 0) {
          console.log(`  ini:     FIXED [${report.iniFixedKeys.join(", ")}] in ${report.iniPath}`);
        } else if (report.iniIssues.length > 0) {
          console.log(`  ini:     WARN ${report.iniIssues.length} visual issue(s) in ${report.iniPath} (pass --fix-ini to repair):`);
          for (const iss of report.iniIssues) {
            console.log(`             - ${iss.key}=${iss.currentValue} -> ${iss.recommendedValue} (${iss.reason})`);
          }
        } else {
          console.log(`  ini:     OK (${report.iniExists ? "no visual regressions" : "file not present"})`);
        }
        if (report.rconError) {
          console.log(`  rcon:    WARN ${report.rconError}`);
        } else if (report.staleSession) {
          const s = report.staleSession;
          console.log(
            `  rcon:    online=${s.playersOnline.length}  matched_ghosts=${s.matchedGhosts.length}  kicked=${report.kickedPlayers.length}${s.skippedReason ? ` (${s.skippedReason})` : ""}`,
          );
          if (opts.dryRun && s.willKick.length > 0) {
            console.log(
              `           dry-run: would KickPlayer [${s.willKick.map((g) => `${g.name}:${g.playerId}`).join(", ")}]`,
            );
          }
        }
        console.log(`  launch:  bun ${report.launchArgv.join(" ")}`);
        if (report.blockedReason) {
          console.error(`BLOCKED: ${report.blockedReason}`);
        }
      }
      if (!report.ok) process.exit(2);
      if (opts.dryRun) process.exit(0);
    }

    // Live interactive handoff to launch-mp-thin.ts (inherits stdio cleanly)
    const proc = Bun.spawn(["bun", ...report.launchArgv], {
      cwd: REPO_ROOT,
      stdin: "inherit",
      stdout: "inherit",
      stderr: "inherit",
    });
    const code = await proc.exited;
    process.exit(code);
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}

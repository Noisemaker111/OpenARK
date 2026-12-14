#!/usr/bin/env bun
// Thin CLI dispatcher for `bun tools/vps.ts <build|check|test|sh|sync|pull|prune|web|context|stage|staging|release|warm|prove|bench-testmap|stream-origin|stream-service|ship|live|panel|info|cpu-priority|client|deploy|cmd|exec|mux>`.
import { readFileSync } from "node:fs";
import { cmdInfo, resolvePdbscanPath, stageTestmapName } from "./lib/env.ts";
import { vpsHelp } from "./vps/help.ts";
import { cmdTestmap } from "./vps/testmap.ts";
import { callerPath, cmdLogs, cmdPut } from "./vps/host-files.ts";
import { ARK_BIN, cmdMux, holdTestmap, runMuxDaemon, shQuote, sshExec, sshRun, stripMsysPrefix, undoMsysPaths, withCargoPath } from "./lib/ssh.ts";
import {
  buildWineTestRunnerSnippet,
  cargoEnv,
  cmdBuild,
  cmdCheck,
  cmdPrune,
  cmdPull,
  cmdSh,
  cmdSync,
  cmdTest,
  DEFAULT_TEST_TARGETS,
  defaultTestTargets,
  devWorkspace,
  discoverWorkspace,
  dllMembers,
  formatTestSummary,
  isProgressLine,
  linuxMembers,
  MAIN_WORKSPACE,
  packWorkspaceFiles,
  remoteArtifactPath,
  resolveBuildCargoArgs,
  summarizeCargoTest,
  syncPrelude,
  targetSpec,
  WORKSPACE_IDLE_HOURS,
  WORKTREE_PREFIX,
} from "./vps/build.ts";
import {
  CLIENT_PATHS,
  cmdShip,
  formatTimings,
  parsePreflightSnapshot,
  parsePrepareJson,
  parsePromotePlan,
  parseReleaseStatusJson,
  payloadGitSha,
  planShip,
  selectShipMode,
  SHIP_DLL_BUILD_ARGS,
  stagingNeeds,
  VPS_PREFLIGHT_SCRIPT,
} from "./vps/ship.ts";
import {
  cmdClient,
  cmdClientSync,
  cmdDeploy,
  cmdStage,
  DETERMINISTIC_FAILURE_RE,
  isNonRetryableClientFailure,
  shouldRetryClientLaunch,
} from "./vps/stage.ts";
import {
  BENCH_TESTMAP_MARKER,
  buildBenchTestmapRemoteScript,
  buildBenchTestmapWatchRunArgs,
  cmdBenchTestmap,
  DEFAULT_DWELL_SECS,
  formatBenchTestmapSummary,
  parseBenchTestmapArgs,
  parseBenchTestmapOutput,
  parsePerfStatCsv,
  parseProcStat,
  parseSmapsRollup,
} from "./vps/bench-testmap.ts";
import {
  buildSmokeRemoteCommand,
  buildStatusRemoteScript,
  buildStreamOriginUnit,
  cmdStreamOrigin,
  extractMarkedJson,
  formatBench,
  formatStatus,
  parseStreamOriginArgs,
  planStreamOrigin,
  portCollisions,
  STREAM_ORIGIN_PORT,
  STREAM_ORIGIN_UNIT,
  statusVerdict,
} from "./vps/stream-origin.ts";
import {
  buildBenchRemoteCommand as buildStreamServiceBenchCommand,
  buildFixtureRemoteScript,
  buildInstallRemoteScript,
  buildServiceStatusRemoteScript,
  buildStreamServiceUnit,
  buildUninstallRemoteScript,
  cmdStreamService,
  isLoopbackOnly,
  parseSsListenerAddrs,
  parseStreamServiceArgs,
  planStreamService,
  serviceVerdict,
  STREAM_SERVICE_BIN,
  STREAM_SERVICE_DIR,
  STREAM_SERVICE_PACK,
  STREAM_SERVICE_PORT,
  STREAM_SERVICE_ROOT,
  STREAM_SERVICE_UNIT,
} from "./vps/stream-service.ts";
import { cmdCpuPriority } from "./vps/cpu-priority.ts";
import { cmdDino, cmdEvents } from "./vps/events.ts";
import { cmdLive } from "./vps/live.ts";
import { cmdPanel } from "./vps/panel.ts";
import { cmdWarm, cmdProve } from "./vps/warm.ts";
import { cmdCoverage } from "./vps/coverage.ts";
import { cmdProfile } from "./vps/profile.ts";
import { cmdContext, cmdWeb, hasTscBin, suggestVerifyCommands } from "./vps/web.ts";

export {
  BENCH_TESTMAP_MARKER,
  buildBenchTestmapRemoteScript,
  buildBenchTestmapWatchRunArgs,
  buildWineTestRunnerSnippet,
  cargoEnv,
  CLIENT_PATHS,
  DEFAULT_DWELL_SECS,
  DEFAULT_TEST_TARGETS,
  DETERMINISTIC_FAILURE_RE,
  MAIN_WORKSPACE,
  SHIP_DLL_BUILD_ARGS,
  WORKSPACE_IDLE_HOURS,
  WORKTREE_PREFIX,
  defaultTestTargets,
  devWorkspace,
  discoverWorkspace,
  dllMembers,
  formatBenchTestmapSummary,
  formatTestSummary,
  formatTimings,
  hasTscBin,
  holdTestmap,
  isNonRetryableClientFailure,
  isProgressLine,
  linuxMembers,
  parseBenchTestmapArgs,
  parseBenchTestmapOutput,
  parsePerfStatCsv,
  parsePreflightSnapshot,
  parsePrepareJson,
  parseProcStat,
  parsePromotePlan,
  parseReleaseStatusJson,
  parseSmapsRollup,
  payloadGitSha,
  packWorkspaceFiles,
  planShip,
  remoteArtifactPath,
  resolveBuildCargoArgs,
  resolvePdbscanPath,
  selectShipMode,
  shQuote,
  shouldRetryClientLaunch,
  sshExec,
  sshRun,
  stageTestmapName,
  stagingNeeds,
  suggestVerifyCommands,
  summarizeCargoTest,
  syncPrelude,
  targetSpec,
  VPS_PREFLIGHT_SCRIPT,
  withCargoPath,
  buildFixtureRemoteScript,
  buildInstallRemoteScript,
  buildServiceStatusRemoteScript,
  buildSmokeRemoteCommand,
  buildStatusRemoteScript,
  buildStreamOriginUnit,
  buildStreamServiceBenchCommand,
  buildStreamServiceUnit,
  buildUninstallRemoteScript,
  extractMarkedJson,
  formatBench,
  formatStatus,
  isLoopbackOnly,
  parseSsListenerAddrs,
  parseStreamOriginArgs,
  parseStreamServiceArgs,
  planStreamOrigin,
  planStreamService,
  portCollisions,
  serviceVerdict,
  STREAM_ORIGIN_PORT,
  STREAM_ORIGIN_UNIT,
  STREAM_SERVICE_BIN,
  STREAM_SERVICE_DIR,
  STREAM_SERVICE_PACK,
  STREAM_SERVICE_PORT,
  STREAM_SERVICE_ROOT,
  STREAM_SERVICE_UNIT,
  statusVerdict,
};

/** Full verb table (tools/vps/help.ts). Exit 0 when asked for, 1 after a usage error. */
function usage(code = 1, verb?: string): never {
  console.log(vpsHelp(verb));
  process.exit(code);
}

async function cmdExec(args: string[]) {
  const file = args[0];
  if (!file) usage(1, "exec");
  const scriptArgs = args.slice(1);
  const raw = file === "-" ? readFileSync(0, "utf8") : readFileSync(callerPath(file, { mustExist: true }), "utf8");
  const clean = undoMsysPaths(raw.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n"));
  const quotedArgs = scriptArgs.map(shQuote).join(" ");
  const remote = quotedArgs ? `bash -s -- ${quotedArgs}` : "bash -s";
  const r = await sshRun(remote, { input: clean });
  process.exit(r.status ?? 1);
}

async function cmdRunOne(args: string[]) {
  if (args.length === 0) usage(1, "cmd");
  // One argument with spaces, pipes or `;` is a shell line: run it through bash instead of as one
  // program name ("bash: line 1: ark testmap list; free -g: not found", Dec 14, three times).
  const r = await sshRun(args.length === 1 && /[\s|;&<>$`]/.test(args[0]!) ? `bash -c ${shQuote(args[0]!)}` : args.map(shQuote).join(" "));
  process.exit(r.status ?? 1);
}

async function cmdArkForward(sub: string, args: string[]) {
  const t0 = performance.now();
  const r = await sshRun([ARK_BIN, sub, ...args].map(shQuote).join(" "));
  if (process.env.VPS_TIMING === "1") {
    console.error(`[vps.ts] ark ${sub} finished in ${((performance.now() - t0) / 1000).toFixed(2)}s`);
  }
  process.exit(r.status ?? 1);
}

if (import.meta.main) {
  const [sub, ...rest] = process.argv.slice(2).map(stripMsysPrefix);
  if (!sub || sub === "-h" || sub === "--help" || sub === "help") usage(0, sub === "help" ? rest[0] : undefined);

  switch (sub) {
    case "_mux-daemon":
      await runMuxDaemon();
      break;
    case "info":
      await cmdInfo(rest);
      break;
    case "cpu-priority":
      await cmdCpuPriority(rest);
      break;
    case "events":
    case "dino":
      await (sub === "events" ? cmdEvents : cmdDino)(rest).catch((e: Error) => {
        console.error(`vps ${sub}: ${e.message}`);
        process.exit(1);
      });
      break;
    case "mux":
      await cmdMux(rest);
      break;
    case "sh":
      await cmdSh(rest);
      break;
    case "exec":
    case "run-script":
      await cmdExec(rest);
      break;
    case "cmd":
      await cmdRunOne(rest);
      break;
    case "sync":
      await cmdSync(rest);
      break;
    case "pull":
      await cmdPull(rest);
      break;
    case "put":
      process.exit(await cmdPut(rest));
    case "logs":
      process.exit(await cmdLogs(rest));
    case "prune":
      await cmdPrune(rest);
      break;
    case "web":
      await cmdWeb(rest);
      break;
    case "context":
      await cmdContext(rest);
      break;
    case "build":
      await cmdBuild(rest);
      break;
    case "check":
      await cmdCheck(rest);
      break;
    case "test":
      await cmdTest(rest);
      break;
    case "deploy":
      cmdDeploy(rest);
      break;
    case "ship":
      await cmdShip(rest);
      break;
    case "live":
      await cmdLive(rest);
      break;
    case "panel":
      await cmdPanel(rest);
      break;
    case "stage":
      await cmdStage(rest);
      break;
    case "warm":
      await cmdWarm(rest);
      break;
    case "prove":
      await cmdProve(rest);
      break;
    case "bench-testmap":
      await cmdBenchTestmap(rest);
      break;
    case "profile":
      await cmdProfile(rest);
      break;
    case "coverage":
      await cmdCoverage(rest);
      break;
    case "testmap-udp": {
      if (rest.length === 0 || rest.includes("--help")) usage(rest.length ? 0 : 1, "testmap-udp");
      const script = readFileSync(new URL("./vps/testmap-udp.ts", import.meta.url), "utf8");
      const result = await sshRun(["bun", "run", "-", ...rest].map(shQuote).join(" "), { input: script });
      process.exit(result.status ?? 1);
    }
    case "stream-origin":
      await cmdStreamOrigin(rest);
      break;
    case "stream-service":
      await cmdStreamService(rest);
      break;
    case "client":
      await cmdClient(rest);
      break;
    case "client-sync":
      await cmdClientSync();
      break;
    case "testmap":
      try {
        await cmdTestmap(rest);
      } catch (e) {
        console.error(e instanceof Error ? e.message : String(e));
        process.exit(1);
      }
      break;
    case "promote":
    case "release":
    case "staging":
    case "rollback":
    case "gate":
    case "wait":
    case "run":
      await cmdArkForward(sub, rest);
      break;
    default:
      console.error(`Unknown subcommand: ${sub}`);
      usage();
  }
}

#!/usr/bin/env bun
// Thin CLI dispatcher for `bun tools/vps.ts <build|check|test|sh|sync|pull|prune|web|context|stage|staging|release|warm|prove|bench-testmap|stream-origin|stream-service|ship|live|info|cpu-priority|client|deploy|cmd|exec|mux>`.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cmdInfo, resolvePdbscanPath, stageTestmapName } from "./lib/env.ts";
import { ARK_BIN, cmdMux, holdTestmap, runMuxDaemon, shQuote, sshExec, sshRun, stripMsysPrefix, withCargoPath } from "./lib/ssh.ts";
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
import { cmdLive } from "./vps/live.ts";
import { cmdWarm, cmdProve } from "./vps/warm.ts";
import { cmdContext, cmdWeb, ensureWebNodeModules, hasTscBin, suggestVerifyCommands } from "./vps/web.ts";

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
  ensureWebNodeModules,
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

function usage(): never {
  console.log(`Usage:
  bun tools/vps.ts info [--json] [--offline]
  bun tools/vps.ts cpu-priority <status|apply|bench> [--json]   (live maps win the CPU over builds, test copies and other projects; --help)
  bun tools/vps.ts sh [--dll] [--workspace <dir>] [--cmd "<script>"] [-- <args...>]
  bun tools/vps.ts exec <script-file|-> [args...]
  bun tools/vps.ts cmd <program> [args...]
  bun tools/vps.ts sync [<crate|dll|all>...] [--workspace <dir>]
  bun tools/vps.ts pull [--dll] [--workspace <dir>] <remote-path> <local-path>
  bun tools/vps.ts prune [--hours <N>] [--all] [--dry-run]
  bun tools/vps.ts web <check|build|dev|install>
  bun tools/vps.ts context <words...>
  bun tools/vps.ts build [<crate|ark-payload|dll|all>] [--fast|--release|--shrink] [--payload-only] [--no-download] [--workspace <dir>] [--install-to <path>] [--testmap <name>] [--test]
  bun tools/vps.ts check [<crate|dll>...] [--workspace <dir>] [--release] [--no-tests]
  bun tools/vps.ts test [<crate|dll>...] [--workspace <dir>] [--release] [--win] [-- <cargo-test-args...>]
  bun tools/vps.ts deploy [--dry-run]
  bun tools/vps.ts ship [--dry-run [--offline]] [--skip-client] [--with-client] [--client-mode <swarm|warm|none>] [--keep-warm] [--maps <list>|all] [--stage-map <Map>] [--note "..."]
  bun tools/vps.ts ship rollback [--to <sha>] [--from <sha>] [--dry-run]
  bun tools/vps.ts live [--maps <m1,m2>|all] [--stage-map <Map>] [--with-players] [--dry-run]   (this checkout's arkfix + livemods: build, gate, hot-swap; never restarts a map)
  bun tools/vps.ts release <prepare|start|execute|status|watch|rollback> [args...]
  bun tools/vps.ts staging <up|status|refresh> [--map <Map>] [--json]
  bun tools/vps.ts stage <kind> <artifact> [<kind> <artifact>...] | all --map <Map> [--testmap <name>] [--no-client] [--pc-client] [--client-extra "<switches>"]
  bun tools/vps.ts warm <up|status|down> --map <Map> [--pc] [--testmap <name>] [--arkfix <so>] [--livemods <so>] [--extra "<switches>"]
  bun tools/vps.ts prove <livemods|arkfix|mod> [artifact-or-dir] --map <Map> [--testmap <name>] [--fast|--release] [--soak <secs>]
  bun tools/vps.ts bench-testmap --map <name> [--testmap <alias>] [--cpu] [--ram] [--perf] [--dwell <sec>] [--json] [--dry-run]
  bun tools/vps.ts testmap-udp <alias> [--inspect | <off|mmsg|uring-gso> <VPS-libarkfix.so>]
  bun tools/vps.ts stream-origin <plan|status|smoke|advertise> [--port 8792] [--json] [--dry-run]   (ASE thin-client HTTP origin; advertise --url <https> | --off is dry-run unless --apply; --help for all)
  bun tools/vps.ts stream-service <plan|install|status|uninstall|prove> [--port 18792] [--json] [--dry-run]   (reversible loopback-only staging origin, synthetic fixture; install/uninstall need --apply; --help for all)
  bun tools/vps.ts mux <start|status|stop>
  bun tools/vps.ts client <script> [--map <Map>] [--testmap <name>] [--keep] [--no-build] [--extra "<switches>"]
  bun tools/vps.ts client-sync
  bun tools/vps.ts promote <livemods|arkfix|mod|spawns> <artifact> | all [args...]
  bun tools/vps.ts rollback <web|map>
  bun tools/vps.ts gate [status|log|unblock|reset-breaker]
  bun tools/vps.ts testmap <up|down|list|status> [args...]
  bun tools/vps.ts wait <map-or-testmap> <ready|stopped|players>
  bun tools/vps.ts run <map-or-testmap> <command...>`);
  process.exit(1);
}

async function cmdExec(args: string[]) {
  const file = args[0];
  if (!file) usage();
  const scriptArgs = args.slice(1);
  const raw = file === "-" ? readFileSync(0, "utf8") : readFileSync(resolve(file), "utf8");
  const clean = raw.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
  const quotedArgs = scriptArgs.map(shQuote).join(" ");
  const remote = quotedArgs ? `bash -s -- ${quotedArgs}` : "bash -s";
  const r = await sshRun(remote, { input: clean });
  process.exit(r.status ?? 1);
}

async function cmdRunOne(args: string[]) {
  if (args.length === 0) usage();
  if (args.length === 1 && /[\s|;&<>]/.test(args[0])) {
    console.error(
      `[vps.ts] hint: 'vps.ts cmd' executes a single program + args directly (no shell). ` +
        `For shell expressions, pipes, or && chains use: bun tools/vps.ts sh --cmd "..." or pipe stdin to 'bun tools/vps.ts sh'`,
    );
  }
  const r = await sshRun(args.map(shQuote).join(" "));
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
  if (!sub || sub === "-h" || sub === "--help" || sub === "help") usage();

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
    case "testmap-udp": {
      if (rest.length === 0 || rest.includes("--help")) usage();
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
    case "promote":
    case "release":
    case "staging":
    case "rollback":
    case "gate":
    case "testmap":
    case "wait":
    case "run":
      await cmdArkForward(sub, rest);
      break;
    default:
      console.error(`Unknown subcommand: ${sub}`);
      usage();
  }
}

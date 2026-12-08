#!/usr/bin/env bun
// Thin CLI dispatcher for `bun tools/vps.ts <build|test|stage|warm|prove|ship|info|client|deploy|cmd|exec|mux>`.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cmdInfo, resolvePdbscanPath, stageTestmapName } from "./lib/env.ts";
import { ARK_BIN, cmdMux, holdTestmap, runMuxDaemon, shQuote, sshExec, sshRun, stripMsysPrefix, withCargoPath } from "./lib/ssh.ts";
import {
  cmdBuild,
  cmdTest,
  DEFAULT_TEST_TARGETS,
  defaultTestTargets,
  devWorkspace,
  formatTestSummary,
  isProgressLine,
  linuxMembers,
  MAIN_WORKSPACE,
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
  parsePromotePlan,
  payloadGitSha,
  planShip,
  stagingNeeds,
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
import { cmdProve, cmdWarm } from "./vps/warm.ts";

export {
  CLIENT_PATHS,
  DEFAULT_TEST_TARGETS,
  DETERMINISTIC_FAILURE_RE,
  MAIN_WORKSPACE,
  WORKSPACE_IDLE_HOURS,
  WORKTREE_PREFIX,
  defaultTestTargets,
  devWorkspace,
  formatTestSummary,
  formatTimings,
  holdTestmap,
  isNonRetryableClientFailure,
  isProgressLine,
  linuxMembers,
  parsePromotePlan,
  payloadGitSha,
  planShip,
  resolvePdbscanPath,
  shQuote,
  shouldRetryClientLaunch,
  sshExec,
  sshRun,
  stageTestmapName,
  stagingNeeds,
  summarizeCargoTest,
  syncPrelude,
  targetSpec,
  withCargoPath,
};

function usage(): never {
  console.log(`Usage:
  bun tools/vps.ts info [--json] [--offline]
  bun tools/vps.ts exec <script-file> [args...]
  bun tools/vps.ts cmd <program> [args...]
  bun tools/vps.ts build [livemods|arkfix|offpc|panel|modharness|dll|all] [--fast|--release] [--workspace <dir>] [--install-to <path>] [--testmap <name>] [--test]
  bun tools/vps.ts test [arkfix|livemods|panel|offpc|modharness ...] [--workspace <dir>]
  bun tools/vps.ts deploy [--dry-run]
  bun tools/vps.ts ship [--dry-run [--offline]] [--skip-client] [--keep-warm] [--maps <list>|all] [--stage-map <Map>] [--note "..."]
  bun tools/vps.ts stage <kind> <artifact> [<kind> <artifact>...] | all --map <Map> [--testmap <name>] [--no-client] [--pc-client] [--client-extra "<switches>"]
  bun tools/vps.ts warm <up|status|down> --map <Map> [--pc] [--testmap <name>] [--arkfix <so>] [--livemods <so>] [--extra "<switches>"]
  bun tools/vps.ts prove <livemods|arkfix|mod> [artifact-or-dir] --map <Map> [--testmap <name>] [--fast|--release] [--soak <secs>]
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
    case "mux":
      await cmdMux(rest);
      break;
    case "exec":
    case "run-script":
      await cmdExec(rest);
      break;
    case "cmd":
      await cmdRunOne(rest);
      break;
    case "build":
      await cmdBuild(rest);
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
    case "stage":
      await cmdStage(rest);
      break;
    case "warm":
      await cmdWarm(rest);
      break;
    case "prove":
      await cmdProve(rest);
      break;
    case "client":
      await cmdClient(rest);
      break;
    case "client-sync":
      await cmdClientSync();
      break;
    case "promote":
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

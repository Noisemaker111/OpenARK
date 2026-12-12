// ship.ts — Unified 1-command live hot-shipper for ASA client & server payloads (zero restart, zero player kick).
// Usage:
//   bun tools/ship.ts [--client] [--server] [--dry-run] [--force]
//     [--client-dir <Win64Dir>] [--server-host <user@ip|ip>] [--server-dir <RemoteWin64Dir>]
//     [--ssh-key <Path>] [--json]

import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { exec, Failure, main, step, verify, watchRun } from "../lib/run";
import { DEFAULT_SERVER_HOST as BARE_METAL_HOST } from "./rcon";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_CLIENT_STAGE_DIR =
  process.env.ASA_CLIENT_PAYLOAD_DIR ??
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Binaries\\Win64";
export const DEFAULT_SERVER_HOST = process.env.ASA_SERVER_HOST ?? BARE_METAL_HOST;
export const DEFAULT_SERVER_DIR = "/srv/asa/server/ShooterGame/Binaries/Win64";
export const DEFAULT_SSH_USER = process.env.ASA_VPS_SSH_USER ?? "ubuntu";
export const DEFAULT_SSH_KEY =
  process.env.ASA_VPS_SSH_KEY ?? path.join(os.homedir(), ".ssh", "vps");

export type ShipTarget =
  | "asa-client-prof"
  | "asa-client-loader"
  | "asa-payload"
  | "asa-loader";

export interface ShipOptions {
  client: boolean;
  server: boolean;
  dryRun: boolean;
  force: boolean;
  json: boolean;
  clientDir: string;
  serverHost: string;
  serverDir: string;
  sshUser: string;
  sshKey: string;
}

export interface TargetArtifact {
  target: ShipTarget;
  side: "client" | "server";
  hotSwappable: boolean;
  cargoDir: string;
  cargoArgs: string[];
  artifactPath: string;
}

export interface ClientStageResult {
  srcPath: string;
  destPath: string;
  sha256: string;
  bytes: number;
  dryRun: boolean;
}

export interface ServerUploadPlan {
  localPath: string;
  remoteTempPath: string;
  remoteStageTmpPath: string;
  remoteFinalPath: string;
  sshTarget: string;
  scpArgv: string[];
  watchRunSshArgv: string[];
}

export function targetArtifacts(repoRoot: string = REPO_ROOT): Record<ShipTarget, TargetArtifact> {
  const clientRoot = path.join(repoRoot, "..", "client");
  return {
    "asa-client-prof": {
      target: "asa-client-prof",
      side: "client",
      hotSwappable: true,
      cargoDir: clientRoot,
      cargoArgs: ["cargo", "build", "--release", "-p", "asa-client-prof"],
      artifactPath: path.join(clientRoot, "target", "release", "asa_client_prof.dll"),
    },
    "asa-client-loader": {
      target: "asa-client-loader",
      side: "client",
      hotSwappable: false,
      cargoDir: clientRoot,
      cargoArgs: ["cargo", "build", "--release", "-p", "asa-client-loader"],
      artifactPath: path.join(clientRoot, "target", "release", "asa_client_loader.dll"),
    },
    "asa-payload": {
      target: "asa-payload",
      side: "server",
      hotSwappable: true,
      cargoDir: repoRoot,
      cargoArgs: ["cargo", "build", "--release", "-p", "asa-payload"],
      artifactPath: path.join(repoRoot, "target", "release", "asa_payload.dll"),
    },
    "asa-loader": {
      target: "asa-loader",
      side: "server",
      hotSwappable: false,
      cargoDir: clientRoot,
      cargoArgs: [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        path.join(clientRoot, "Cargo.toml"),
        "-p",
        "asa-loader",
      ],
      artifactPath: path.join(clientRoot, "target", "release", "asa_loader.dll"),
    },
  };
}

export function parseShipArgs(argv: string[]): ShipOptions {
  let client = false;
  let server = false;
  let dryRun = false;
  let force = false;
  let json = false;
  let clientDir = DEFAULT_CLIENT_STAGE_DIR;
  let serverHost = DEFAULT_SERVER_HOST;
  let serverDir = DEFAULT_SERVER_DIR;
  let sshUser = DEFAULT_SSH_USER;
  let sshKey = DEFAULT_SSH_KEY;

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    switch (a) {
      case "--client":
        client = true;
        break;
      case "--server":
        server = true;
        break;
      case "--dry-run":
        dryRun = true;
        break;
      case "--force":
        force = true;
        break;
      case "--json":
        json = true;
        break;
      case "--client-dir":
        clientDir = argv[++i] ?? "";
        if (!clientDir) throw new Failure("--client-dir requires a path", 2);
        break;
      case "--server-host":
        serverHost = argv[++i] ?? "";
        if (!serverHost) throw new Failure("--server-host requires a host or user@ip", 2);
        break;
      case "--server-dir":
        serverDir = argv[++i] ?? "";
        if (!serverDir) throw new Failure("--server-dir requires a remote directory", 2);
        break;
      case "--ssh-user":
        sshUser = argv[++i] ?? "";
        if (!sshUser) throw new Failure("--ssh-user requires a username", 2);
        break;
      case "--ssh-key":
        sshKey = argv[++i] ?? "";
        if (!sshKey) throw new Failure("--ssh-key requires a path", 2);
        break;
      case "-h":
      case "--help":
        console.log(
          [
            "Usage: bun tools/ship.ts [--client] [--server] [--dry-run] [--force] [--json]",
            "  --client              Build & atomically stage client payload (asa_client_payload.dll)",
            "  --server              Build & atomically upload server payload (asa_payload.dll) via watch-run ssh",
            "  --dry-run             Print exact build/stage/upload plan without modifying files or contacting server",
            "  --force               Force building & shipping selected targets even when git shows no diffs",
            "  --client-dir <path>   Override live client payload directory",
            "  --server-host <host>  Override server IP/host (default: 147.135.6.166)",
            "  --server-dir <path>   Override remote Win64 dir (default: /srv/asa/server/ShooterGame/Binaries/Win64)",
          ].join("\n"),
        );
        process.exit(0);
      default:
        throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }

  // Default to both client & server if neither flag was specified.
  if (!client && !server) {
    client = true;
    server = true;
  }

  return {
    client,
    server,
    dryRun,
    force,
    json,
    clientDir,
    serverHost,
    serverDir,
    sshUser,
    sshKey,
  };
}

/** Pure change detector mapping modified repo-relative paths (+ missing artifacts / --force) to Rust targets. */
export function detectChangedTargets(
  changedPaths: string[],
  scope: { client: boolean; server: boolean; force: boolean },
  artifactExists: (target: ShipTarget) => boolean = () => true,
): ShipTarget[] {
  const wanted = new Set<ShipTarget>();

  if (scope.force) {
    if (scope.client) {
      wanted.add("asa-client-prof");
      wanted.add("asa-client-loader");
    }
    if (scope.server) {
      wanted.add("asa-payload");
      wanted.add("asa-loader");
    }
  } else {
    for (const raw of changedPaths) {
      const p = raw.replace(/\\/g, "/").replace(/^\.\//, "");
      if (scope.client) {
        if (
          p.startsWith("client/crates/asa-client-prof/") ||
          p === "client/Cargo.toml" ||
          p === "client/Cargo.lock"
        ) {
          wanted.add("asa-client-prof");
        }
        if (
          p.startsWith("client/crates/asa-client-loader/") ||
          p === "client/Cargo.toml" ||
          p === "client/Cargo.lock"
        ) {
          wanted.add("asa-client-loader");
        }
      }
      if (scope.server) {
        if (
          p.startsWith("crates/asa-payload/") ||
          p.startsWith("../games/ascended/asa-abi/") ||
          p === "Cargo.toml" ||
          p === "Cargo.lock"
        ) {
          wanted.add("asa-payload");
        }
        if (
          p.startsWith("../client/crates/asa-loader/") ||
          p.startsWith("../games/ascended/asa-abi/") ||
          p === "Cargo.toml" ||
          p === "Cargo.lock"
        ) {
          wanted.add("asa-loader");
        }
      }
    }

    // If a hot-swappable payload artifact has not been built yet, include it automatically.
    if (scope.client && !artifactExists("asa-client-prof")) {
      wanted.add("asa-client-prof");
    }
    if (scope.server && !artifactExists("asa-payload")) {
      wanted.add("asa-payload");
    }
  }

  const ordered: ShipTarget[] = [
    "asa-client-prof",
    "asa-client-loader",
    "asa-payload",
    "asa-loader",
  ];
  return ordered.filter((t) => wanted.has(t));
}

export function sha256File(filePath: string): { sha256: string; bytes: number } {
  const buf = readFileSync(filePath);
  const sha256 = createHash("sha256").update(buf).digest("hex");
  return { sha256, bytes: buf.length };
}

/**
 * Atomically copy `asa_client_prof.dll` -> `<destDir>/asa_client_payload.dll` using a sibling `.tmp.<pid>` + `renameSync`.
 * NEVER touches `VERSION.dll` in the Steam folder! Triggers `<1 s` live hot-reload when `asa-client-loader` is loaded.
 */
export function stageClientPayloadAtomic(
  srcDll: string,
  destDir: string,
  opts: { dryRun?: boolean; pid?: number } = {},
): ClientStageResult {
  const destPath = path.join(destDir, "asa_client_payload.dll");
  const dryRun = Boolean(opts.dryRun);

  if (dryRun) {
    const meta = existsSync(srcDll)
      ? sha256File(srcDll)
      : { sha256: "<unbuilt>", bytes: 0 };
    return {
      srcPath: srcDll,
      destPath,
      sha256: meta.sha256,
      bytes: meta.bytes,
      dryRun: true,
    };
  }

  if (!existsSync(srcDll)) {
    throw new Failure(`Client payload DLL missing: ${srcDll}`, 2);
  }
  mkdirSync(destDir, { recursive: true });
  const pid = opts.pid ?? process.pid;
  const tmpPath = path.join(destDir, `asa_client_payload.dll.tmp.${pid}`);
  try {
    copyFileSync(srcDll, tmpPath);
    renameSync(tmpPath, destPath);
  } catch (err) {
    rmSync(tmpPath, { force: true });
    throw new Failure(
      `Atomic stage ${srcDll} -> ${destPath} failed: ${err instanceof Error ? err.message : String(err)}`,
      1,
    );
  }
  const { sha256, bytes } = sha256File(destPath);
  return { srcPath: srcDll, destPath, sha256, bytes, dryRun: false };
}

export function formatSshTarget(host: string, user: string): string {
  return host.includes("@") ? host : `${user}@${host}`;
}

export function buildSshCommonArgs(sshKey: string): string[] {
  const nullKnownHosts = process.platform === "win32" ? "NUL" : "/dev/null";
  const args: string[] = [];
  if (sshKey.trim()) {
    args.push("-i", sshKey);
  }
  args.push(
    "-o",
    "StrictHostKeyChecking=no",
    "-o",
    `UserKnownHostsFile=${nullKnownHosts}`,
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=15",
    "-o",
    "ServerAliveInterval=10",
  );
  return args;
}

/**
 * Construct the zero-downtime, zero-restart atomic upload plan for bare-metal `asa-wave9-server` using `watch-run ssh`.
 * Uploads to `/tmp`, verifies SHA-256 (auto-rollback/fail-closed on mismatch), backs up `.bak`, promotes via atomic
 * `mv -f` inside `remoteDir`, and triggers `asa-loader` hot-swap (<1s, same PID, ZERO service restart, ZERO player kick!).
 */
export function buildServerUploadPlan(params: {
  localPath: string;
  serverHost: string;
  sshUser: string;
  sshKey: string;
  serverDir: string;
  expectedSha256?: string;
  forceReload?: boolean;
  pid?: number;
  watchRunBin?: string;
}): ServerUploadPlan {
  const pid = params.pid ?? process.pid;
  const sshTarget = formatSshTarget(params.serverHost, params.sshUser);
  const sshOpts = buildSshCommonArgs(params.sshKey);
  const remoteDir = params.serverDir.replace(/\/+$/, "");
  const remoteTempPath = `/tmp/asa_payload.dll.upload.${pid}`;
  const remoteStageTmpPath = `${remoteDir}/asa_payload.dll.tmp.${pid}`;
  const remoteBackupPath = `${remoteDir}/asa_payload.dll.bak`;
  const remoteFinalPath = `${remoteDir}/asa_payload.dll`;
  const remoteReloadFlag = `${remoteDir}/asa_payload.reload`;
  const wr = params.watchRunBin ?? watchRun();

  const scpArgv = ["scp", ...sshOpts, params.localPath, `${sshTarget}:${remoteTempPath}`];
  const verifyStageCmd = params.expectedSha256
    ? `echo '${params.expectedSha256.toLowerCase()}  ${remoteStageTmpPath}' | sha256sum -c - >/dev/null || (sudo rm -f '${remoteStageTmpPath}' '${remoteTempPath}'; exit 3)`
    : null;
  const steps: string[] = [
    `sudo install -m 0644 '${remoteTempPath}' '${remoteStageTmpPath}'`,
    `(id asa >/dev/null 2>&1 && sudo chown asa:asa '${remoteStageTmpPath}' || true)`,
  ];
  if (verifyStageCmd) {
    steps.push(verifyStageCmd);
  }
  steps.push(
    `(test -f '${remoteFinalPath}' && sudo cp -f '${remoteFinalPath}' '${remoteBackupPath}' || true)`,
    `sudo mv -f '${remoteStageTmpPath}' '${remoteFinalPath}'`,
  );
  if (params.forceReload) {
    steps.push(
      `sudo touch '${remoteReloadFlag}'`,
      `(id asa >/dev/null 2>&1 && sudo chown asa:asa '${remoteReloadFlag}' || true)`,
    );
  }
  steps.push(`rm -f '${remoteTempPath}'`, `sha256sum '${remoteFinalPath}'`);
  const remotePromoteCmd = steps.join(" && ");

  const watchRunSshArgv = [
    wr,
    "ssh",
    "--stall",
    "60s",
    ...sshOpts,
    sshTarget,
    "--",
    remotePromoteCmd,
  ];

  return {
    localPath: params.localPath,
    remoteTempPath,
    remoteStageTmpPath,
    remoteFinalPath,
    sshTarget,
    scpArgv,
    watchRunSshArgv,
  };
}

async function listDirtyGitPaths(repoRoot: string): Promise<string[]> {
  const r = await exec(["git", "status", "--porcelain", "-uall"], {
    cwd: repoRoot,
    quiet: true,
    ok: [0],
    _noIssueLog: true,
  });
  const paths: string[] = [];
  for (const line of r.out.split(/\r?\n/)) {
    if (line.length < 4) continue;
    let p = line.slice(3).trim();
    if (p.includes(" -> ")) {
      p = p.split(" -> ").pop()!.trim();
    }
    p = p.replace(/^"|"$/g, "");
    if (p) paths.push(p);
  }
  return paths;
}

if (import.meta.main) {
  main("ship", async () => {
    const opts = parseShipArgs(process.argv.slice(2));
    const artifacts = targetArtifacts(REPO_ROOT);

    const changedPaths = await step("detect changed Rust targets", async () => {
      return await listDirtyGitPaths(REPO_ROOT);
    });

    const targets = detectChangedTargets(
      changedPaths,
      { client: opts.client, server: opts.server, force: opts.force },
      (t) => existsSync(artifacts[t].artifactPath),
    );

    const buildPlan = targets.map((t) => artifacts[t]);
    const wantClientStage = opts.client && (targets.includes("asa-client-prof") || opts.force);
    const wantServerUpload = opts.server && (targets.includes("asa-payload") || opts.force);

    if (opts.dryRun) {
      const clientStage = wantClientStage
        ? stageClientPayloadAtomic(artifacts["asa-client-prof"].artifactPath, opts.clientDir, {
            dryRun: true,
          })
        : null;
      const serverPlan = wantServerUpload
        ? buildServerUploadPlan({
            localPath: artifacts["asa-payload"].artifactPath,
            serverHost: opts.serverHost,
            sshUser: opts.sshUser,
            sshKey: opts.sshKey,
            serverDir: opts.serverDir,
          })
        : null;

      const summary = {
        dryRun: true,
        scope: { client: opts.client, server: opts.server, force: opts.force },
        targetsToBuild: buildPlan.map((b) => ({
          target: b.target,
          side: b.side,
          hotSwappable: b.hotSwappable,
          cmd: b.cargoArgs.join(" "),
          cwd: b.cargoDir,
          artifactPath: b.artifactPath,
        })),
        clientHotStage: clientStage,
        serverHotUpload: serverPlan
          ? {
              sshTarget: serverPlan.sshTarget,
              remoteFinalPath: serverPlan.remoteFinalPath,
              scpCmd: serverPlan.scpArgv.join(" "),
              watchRunSshCmd: serverPlan.watchRunSshArgv.join(" "),
              restartsService: false,
            }
          : null,
        notes: [
          "Hot-swappable payloads (asa_client_payload.dll, asa_payload.dll) trigger <1s live reload with ZERO restart and ZERO player kick.",
          "Loaders (asa_client_loader.dll, asa_loader.dll) are built only; VERSION.dll is NEVER overwritten while game/server runs.",
        ],
      };

      await verify("dry-run ship plan constructed cleanly", () => {
        if (serverPlan && serverPlan.watchRunSshArgv.join(" ").includes("systemctl restart")) {
          return "server hot-ship must never restart asa-wave9-server.service";
        }
        return true;
      });

      if (opts.json) {
        console.log(JSON.stringify(summary, null, 2));
      } else {
        console.log("=== ship.ts --dry-run ===");
        console.log(
          `Targets to build (${buildPlan.length}): ${buildPlan.length ? buildPlan.map((b) => b.target).join(", ") : "none (up to date)"}`,
        );
        for (const b of buildPlan) {
          console.log(`  [build] (${b.cargoDir}) ${b.cargoArgs.join(" ")}`);
        }
        if (clientStage) {
          console.log(
            `  [client hot-stage] ${clientStage.srcPath} -> ${clientStage.destPath} (atomic rename, sha256=${clientStage.sha256.slice(0, 12)})`,
          );
        }
        if (serverPlan) {
          console.log(
            `  [server hot-upload] ${serverPlan.localPath} -> ${serverPlan.sshTarget}:${serverPlan.remoteFinalPath} (watch-run ssh atomic mv -f, NO service restart)`,
          );
        }
      }
      return;
    }

    // 1. Build changed Rust targets
    for (const item of buildPlan) {
      await step(`build ${item.target} (--release)`, async () => {
        await exec(item.cargoArgs, { cwd: item.cargoDir });
      });
    }

    // 2. Atomically stage client payload (`asa_client_payload.dll` — triggers <1s live hot-reload)
    let stagedClient: ClientStageResult | null = null;
    if (wantClientStage) {
      stagedClient = await step("stage client payload atomically", async () => {
        return stageClientPayloadAtomic(
          artifacts["asa-client-prof"].artifactPath,
          opts.clientDir,
        );
      });
    }

    // 3. Atomically upload server payload (`asa_payload.dll` via `watch-run ssh` — triggers <1s live hot-reload)
    let uploadedServerSha: string | null = null;
    if (wantServerUpload) {
      const localPath = artifacts["asa-payload"].artifactPath;
      const localSha = sha256File(localPath).sha256;
      const plan = buildServerUploadPlan({
        localPath,
        serverHost: opts.serverHost,
        sshUser: opts.sshUser,
        sshKey: opts.sshKey,
        serverDir: opts.serverDir,
        expectedSha256: localSha,
        forceReload: opts.force,
      });
      await step(`upload server payload to ${plan.sshTarget}`, async () => {
        await exec(plan.scpArgv);
        const res = await exec(plan.watchRunSshArgv);
        const m = /([0-9a-f]{64})/i.exec(res.out);
        uploadedServerSha = m ? m[1].toLowerCase() : null;
        if (uploadedServerSha !== localSha.toLowerCase()) {
          throw new Failure(
            `Remote sha256 mismatch: expected ${localSha}, got ${uploadedServerSha ?? "none"}`,
            3,
          );
        }
      });
    }

    await verify("all requested hot-ship targets verified", () => {
      if (stagedClient && !existsSync(stagedClient.destPath)) {
        return `Missing staged client payload: ${stagedClient.destPath}`;
      }
      return true;
    });

    if (opts.json) {
      console.log(
        JSON.stringify(
          {
            dryRun: false,
            built: targets,
            stagedClient,
            uploadedServerSha,
          },
          null,
          2,
        ),
      );
    }
  });
}

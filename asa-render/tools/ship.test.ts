// ship.test.ts — Offline unit & dry-run proof for tools/ship.ts (change detection, atomic client staging, watch-run ssh server upload plan).

import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  buildServerUploadPlan,
  detectChangedTargets,
  parseShipArgs,
  REPO_ROOT,
  sha256File,
  stageClientPayloadAtomic,
} from "./ship";

describe("tools/ship.ts", () => {
  test("parseShipArgs defaults to bare-metal 147.135.6.166 /srv/asa and respects flags", () => {
    const def = parseShipArgs([]);
    expect(def.client).toBe(true);
    expect(def.server).toBe(true);
    expect(def.dryRun).toBe(false);
    expect(def.serverHost).toBe("147.135.6.166");
    expect(def.serverDir).toBe("/srv/asa/server/ShooterGame/Binaries/Win64");
    expect(def.sshUser).toBe("ubuntu");

    const clientOnly = parseShipArgs(["--client", "--dry-run", "--client-dir", "C:\\tmp\\win64"]);
    expect(clientOnly.client).toBe(true);
    expect(clientOnly.server).toBe(false);
    expect(clientOnly.dryRun).toBe(true);
    expect(clientOnly.clientDir).toBe("C:\\tmp\\win64");

    const serverOnly = parseShipArgs(["--server", "--force", "--server-host", "147.135.6.166"]);
    expect(serverOnly.client).toBe(false);
    expect(serverOnly.server).toBe(true);
    expect(serverOnly.force).toBe(true);
    expect(serverOnly.serverHost).toBe("147.135.6.166");
  });

  test("detectChangedTargets builds ONLY changed Rust crates in scope", () => {
    expect(
      detectChangedTargets(
        ["client/crates/asa-client-prof/src/hooks.rs"],
        { client: true, server: true, force: false },
        () => true,
      ),
    ).toEqual(["asa-client-prof"]);

    expect(
      detectChangedTargets(
        ["crates/asa-payload/src/world_pop.rs", "tools/ship.ts"],
        { client: true, server: true, force: false },
        () => true,
      ),
    ).toEqual(["asa-payload"]);

    expect(
      detectChangedTargets(
        [
          "client/crates/asa-client-loader/src/lifecycle.rs",
          "../client/crates/asa-loader/src/lifecycle.rs",
        ],
        { client: true, server: false, force: false },
        () => true,
      ),
    ).toEqual(["asa-client-loader"]);

    expect(
      detectChangedTargets(
        ["README.md"],
        { client: true, server: true, force: false },
        () => true,
      ),
    ).toEqual([]);

    expect(
      detectChangedTargets(
        [],
        { client: true, server: true, force: true },
        () => true,
      ),
    ).toEqual(["asa-client-prof", "asa-client-loader", "asa-payload", "asa-loader"]);
  });

  test("stageClientPayloadAtomic atomically replaces asa_client_payload.dll without touching VERSION.dll", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-ship-stage-"));
    try {
      const srcDir = path.join(tmp, "build");
      const stageDir = path.join(tmp, "win64");
      mkdirSync(srcDir, { recursive: true });
      mkdirSync(stageDir, { recursive: true });

      const v1 = path.join(srcDir, "asa_client_prof.dll");
      const versionDll = path.join(stageDir, "VERSION.dll");
      writeFileSync(versionDll, "PERMANENT_LOADER_UNTOUCHED");
      writeFileSync(v1, "CLIENT_PAYLOAD_V1_BYTES");

      const res1 = stageClientPayloadAtomic(v1, stageDir, { pid: 4242 });
      expect(res1.dryRun).toBe(false);
      expect(res1.destPath).toBe(path.join(stageDir, "asa_client_payload.dll"));
      expect(readFileSync(res1.destPath, "utf8")).toBe("CLIENT_PAYLOAD_V1_BYTES");
      expect(res1.sha256).toBe(sha256File(v1).sha256);

      // Update to v2 and atomically replace -> no leftover .tmp files, VERSION.dll untouched!
      writeFileSync(v1, "CLIENT_PAYLOAD_V2_BYTES_UPDATED");
      const res2 = stageClientPayloadAtomic(v1, stageDir, { pid: 4242 });
      expect(readFileSync(res2.destPath, "utf8")).toBe("CLIENT_PAYLOAD_V2_BYTES_UPDATED");
      expect(readFileSync(versionDll, "utf8")).toBe("PERMANENT_LOADER_UNTOUCHED");
      const entries = readdirSync(stageDir);
      expect(entries.some((e) => e.includes(".tmp."))).toBe(false);
      expect(existsSync(res2.destPath)).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("buildServerUploadPlan uses watch-run ssh SHA-256 verification, backup, atomic mv -f, and NEVER restarts systemd service", () => {
    const plan = buildServerUploadPlan({
      localPath: path.join(REPO_ROOT, "target", "release", "asa_payload.dll"),
      serverHost: "147.135.6.166",
      sshUser: "ubuntu",
      sshKey: "C:\\Users\\Jk101\\.ssh\\vps",
      serverDir: "/srv/asa/server/ShooterGame/Binaries/Win64",
      expectedSha256: "a".repeat(64),
      forceReload: true,
      pid: 9999,
      watchRunBin: "watch-run.exe",
    });

    expect(plan.sshTarget).toBe("ubuntu@147.135.6.166");
    expect(plan.scpArgv[0]).toBe("scp");
    expect(plan.watchRunSshArgv[0]).toBe("watch-run.exe");
    expect(plan.watchRunSshArgv[1]).toBe("ssh");
    const remoteCmd = plan.watchRunSshArgv[plan.watchRunSshArgv.length - 1];
    expect(remoteCmd).toContain("sha256sum -c -");
    expect(remoteCmd).toContain("asa_payload.dll.bak");
    expect(remoteCmd).toContain("mv -f");
    expect(remoteCmd).toContain("/srv/asa/server/ShooterGame/Binaries/Win64/asa_payload.dll");
    expect(remoteCmd).toContain("asa_payload.reload");
    expect(remoteCmd).toContain("sha256sum");
    expect(remoteCmd).not.toContain("systemctl");
    expect(remoteCmd).not.toContain("restart");
  });

  test("CLI --dry-run --json executes cleanly with exit 0", () => {
    const proc = Bun.spawnSync(["bun", "tools/ship.ts", "--dry-run", "--json"], {
      cwd: REPO_ROOT,
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
    });
    const stdout = new TextDecoder().decode(proc.stdout);
    const stderr = new TextDecoder().decode(proc.stderr);
    expect(proc.exitCode).toBe(0);
    const parsed = JSON.parse(stdout) as {
      dryRun: boolean;
      targetsToBuild: Array<{ target: string }>;
      serverHotUpload: { restartsService: boolean } | null;
    };
    expect(parsed.dryRun).toBe(true);
    expect(Array.isArray(parsed.targetsToBuild)).toBe(true);
    if (parsed.serverHotUpload) {
      expect(parsed.serverHotUpload.restartsService).toBe(false);
    }
    expect(stderr).toContain("ok detect changed Rust targets");
  });
});

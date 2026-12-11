// install-thin.test.ts — Offline & real loopback ark-modsync end-to-end proofs for tools/install-thin.ts.

import { describe, expect, test } from "bun:test";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  auditBundleZeroGameFiles,
  buildInstallerConfig,
  packInstallerBundle,
  parseInstallThinArgs,
  planSteamSlimPull,
  probePreflight,
  REPO_ROOT,
  RUNTIME_BINARIES,
  runSetupFlow,
  sha256File,
  verifySha256SumsFile,
} from "./install-thin";

/** Start a real loopback `ark-modsync.exe serve` and await its JSON `listening` stdout event (zero blind sleeps). */
async function startLoopbackModsyncServer(
  modsyncExe: string,
  modsDir: string,
): Promise<{
  addr: string;
  url: string;
  generation: number;
  mods: number;
  stop: () => Promise<void>;
}> {
  const proc = Bun.spawn(
    [modsyncExe, "serve", "--mods-dir", modsDir, "--bind", "127.0.0.1:0", "--game", "asa"],
    { stdout: "pipe", stderr: "pipe" },
  );

  const reader = proc.stdout.getReader();
  const dec = new TextDecoder();
  let buf = "";

  const listenLine = await Promise.race([
    (async () => {
      while (true) {
        const { value, done } = await reader.read();
        if (done) throw new Error("ark-modsync serve exited before emitting listening event");
        buf += dec.decode(value, { stream: true });
        const nl = buf.indexOf("\n");
        if (nl !== -1) {
          const line = buf.slice(0, nl).trim();
          if (line.startsWith("{")) return line;
          buf = buf.slice(nl + 1);
        }
      }
    })(),
    new Promise<never>((_, reject) =>
      setTimeout(() => reject(new Error("Timed out waiting for ark-modsync serve listening event")), 10_000),
    ),
  ]);

  reader.releaseLock();
  const parsed = JSON.parse(listenLine) as {
    event: string;
    addr: string;
    generation: number;
    mods: number;
  };
  if (parsed.event !== "listening" || !parsed.addr) {
    proc.kill();
    throw new Error(`Unexpected ark-modsync startup payload: ${listenLine}`);
  }

  return {
    addr: parsed.addr,
    url: `http://${parsed.addr}`,
    generation: parsed.generation,
    mods: parsed.mods,
    stop: async () => {
      try {
        proc.kill();
      } catch {}
      await Promise.race([proc.exited.catch(() => 0), new Promise((r) => setTimeout(r, 2_000))]);
    },
  };
}

/** Real `ark-modsync.exe` release build (built by `tools/check.ts` when missing; see pack-live.test.ts precedent). */
const MODSYNC_RELEASE_EXE = path.join(REPO_ROOT, "target", "release", "ark-modsync.exe");

/**
 * Hermetic pack source root: a fake repo root under `tmp` whose `RUNTIME_BINARIES` srcRel paths hold the
 * real release binaries when present, otherwise synthetic stub bytes (pack/install treat binaries as opaque
 * SHA-256-checked blobs, so stubs exercise identical logic in a fresh worktree with no `target/release`).
 */
function makePackRepoRoot(tmp: string): string {
  const fakeRoot = path.join(tmp, "pack-repo");
  for (const spec of RUNTIME_BINARIES) {
    const dest = path.join(fakeRoot, spec.srcRel);
    mkdirSync(path.dirname(dest), { recursive: true });
    const realSrc = path.join(REPO_ROOT, spec.srcRel);
    if (existsSync(realSrc)) copyFileSync(realSrc, dest);
    else writeFileSync(dest, `SYNTHETIC_STUB_${spec.id}_`.repeat(64));
  }
  const slimDest = path.join(fakeRoot, "client-seed", "small-files.filelist.txt");
  mkdirSync(path.dirname(slimDest), { recursive: true });
  const slimSrc = path.join(REPO_ROOT, "client-seed", "small-files.filelist.txt");
  writeFileSync(
    slimDest,
    existsSync(slimSrc) ? readFileSync(slimSrc) : "ShooterGame/Binaries/Win64/ArkAscended.exe\r\n",
  );
  return fakeRoot;
}

describe("tools/install-thin.ts", () => {
  test("parses pack and setup CLI arguments and defaults pack to bare-metal 147.135.6.166:7877", () => {
    const defPack = parseInstallThinArgs(["pack"], REPO_ROOT);
    expect(defPack.command).toBe("pack");
    if (defPack.command === "pack") {
      expect(defPack.serverHost).toBe("147.135.6.166:7877");
      expect(defPack.modsyncUrl).toBe("http://147.135.6.166:8790");
      expect(defPack.game).toBe("asa");
    }

    const pack = parseInstallThinArgs(
      ["pack", "--server", "147.135.6.166:7877", "--out", "dist/custom-installer"],
      REPO_ROOT,
    );
    expect(pack.command).toBe("pack");
    if (pack.command === "pack") {
      expect(pack.serverHost).toBe("147.135.6.166:7877");
      expect(pack.modsyncUrl).toBe("http://147.135.6.166:8790");
      expect(pack.game).toBe("asa");
      expect(pack.cacheMb).toBe(3072);
      expect(pack.ramMb).toBe(512);
      expect(pack.outDir).toBe(path.resolve(REPO_ROOT, "dist/custom-installer"));
    }

    const aseCfg = buildInstallerConfig({ serverHost: "1.2.3.4", game: "ase" });
    expect(aseCfg.serverHost).toBe("1.2.3.4:7777");
    expect(aseCfg.steamAppId).toBe(346110);
    expect(aseCfg.depotId).toBe(346111);

    const setup = parseInstallThinArgs([
      "setup",
      "--config",
      "dist/ark-installer/config.json",
      "--install-dir",
      "C:\\Games\\ARK-Thin",
      "--skip-steam",
      "--dry-run",
    ]);
    expect(setup.command).toBe("setup");
    if (setup.command === "setup") {
      expect(setup.skipSteam).toBe(true);
      expect(setup.dryRun).toBe(true);
    }

    expect(() => parseInstallThinArgs(["pack", "--server", "bad host:99999"])).toThrow();
    expect(() => parseInstallThinArgs(["setup", "--config", "only-config.json"])).toThrow();
  });

  test("pack produces valid SHA256SUMS.txt, zero copyrighted game files, and rejects planted game assets", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-install-thin-pack-"));
    try {
      const outDir = path.join(tmp, "ark-installer");
      const res = packInstallerBundle({
        command: "pack",
        serverHost: "35.212.87.112:7777",
        modsyncUrl: "http://35.212.87.112:8790",
        outDir,
        game: "asa",
        cacheMb: 3072,
        ramMb: 512,
        originPort: 8089,
        proxyPort: 8088,
        dryRun: false,
        json: false,
        repoRoot: makePackRepoRoot(tmp),
      });

      expect(res.dryRun).toBe(false);
      expect(res.missingBinaries).toEqual([]);
      expect(res.compliance.ok).toBe(true);
      expect(res.compliance.violations).toEqual([]);

      // Verify all expected bundle files exist
      for (const expectedRel of [
        "ark-installer.cmd",
        "config.json",
        "Play-Jon-ARK.cmd",
        "slim-filelist.txt",
        "README.txt",
        "SHA256SUMS.txt",
        ...RUNTIME_BINARIES.map((b) => b.bundleRel),
      ]) {
        expect(existsSync(path.join(outDir, expectedRel))).toBe(true);
      }

      // Verify config.json fields match exact ASA thin-client contract
      const cfg = JSON.parse(readFileSync(path.join(outDir, "config.json"), "utf8"));
      expect(cfg.serverHost).toBe("35.212.87.112:7777");
      expect(cfg.modsyncUrl).toBe("http://35.212.87.112:8790");
      expect(cfg.game).toBe("asa");
      expect(cfg.steamAppId).toBe(2399830);
      expect(cfg.depotId).toBe(2399831);
      expect(cfg.cacheMb).toBe(3072);
      expect(cfg.ramMb).toBe(512);

      // Verify SHA256SUMS.txt passes cleanly
      const sha = verifySha256SumsFile(outDir);
      expect(sha.ok).toBe(true);
      expect(sha.checked).toBe(res.files.length);
      expect(sha.errors).toEqual([]);

      // Explicit zero-copyrighted-game-files compliance gate: planting a .pak or ArkAscended.exe MUST fail!
      writeFileSync(path.join(outDir, "pakchunk0-Windows.pak"), "FAKE_COPYRIGHTED_PAK");
      const badPak = auditBundleZeroGameFiles(outDir);
      expect(badPak.ok).toBe(false);
      expect(badPak.violations.some((v) => v.includes(".pak"))).toBe(true);
      rmSync(path.join(outDir, "pakchunk0-Windows.pak"));

      writeFileSync(path.join(outDir, "bin", "ArkAscended.exe"), "FAKE_GAME_EXE");
      const badExe = auditBundleZeroGameFiles(outDir);
      expect(badExe.ok).toBe(false);
      expect(badExe.violations.some((v) => v.includes("arkascended.exe"))).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("preflight enforces >=32 GiB free disk vs 212.5 GiB stock and plans exact DepotDownloader slim pull", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-install-thin-pre-"));
    try {
      const cfg = buildInstallerConfig({ serverHost: "35.212.87.112:7777", game: "asa" });

      // Insufficient disk (<32 GiB) must fail preflight
      const lowDisk = probePreflight(
        tmp,
        cfg,
        { skipSteam: true },
        {
          platform: "win32",
          arch: "x64",
          freeDiskBytes: 20 * 1024 ** 3,
          gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "mock" },
          steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
          depotDownloaderPath: null,
        },
      );
      expect(lowDisk.ok).toBe(false);
      expect(lowDisk.disk.ok).toBe(false);
      expect(lowDisk.errors.some((e) => e.includes("Insufficient free disk space"))).toBe(true);

      // Missing DepotDownloader fails when skipSteam is false
      const noDepot = probePreflight(
        tmp,
        cfg,
        { skipSteam: false },
        {
          platform: "win32",
          arch: "x64",
          freeDiskBytes: 64 * 1024 ** 3,
          gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "mock" },
          steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
          depotDownloaderPath: null,
        },
      );
      expect(noDepot.ok).toBe(false);
      expect(noDepot.errors.some((e) => e.includes("DepotDownloader"))).toBe(true);

      // Healthy 64 GiB + DepotDownloader passes cleanly
      const healthy = probePreflight(
        tmp,
        cfg,
        { skipSteam: false },
        {
          platform: "win32",
          arch: "x64",
          freeDiskBytes: 64 * 1024 ** 3,
          gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "mock" },
          steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
          depotDownloaderPath: "C:\\tools\\DepotDownloader.exe",
        },
      );
      expect(healthy.ok).toBe(true);
      expect(healthy.disk.savedGib).toBeCloseTo(186.9, 1);

      // Steam slim pull plan checks
      writeFileSync(path.join(tmp, "slim-filelist.txt"), "ShooterGame/Binaries/Win64/ArkAscended.exe\n");
      const plan = planSteamSlimPull(cfg, path.join(tmp, "install"), tmp, {
        steamUser: "friend_account",
        depotDownloaderPath: "C:\\tools\\DepotDownloader.exe",
      });
      expect(plan.steamAppId).toBe(2399830);
      expect(plan.depotId).toBe(2399831);
      expect(plan.argv).toContain("-app");
      expect(plan.argv).toContain("2399830");
      expect(plan.argv).toContain("-depot");
      expect(plan.argv).toContain("2399831");
      expect(plan.argv).toContain("-username");
      expect(plan.argv).toContain("friend_account");
      expect(plan.footprintBreakdown.totalThinGib).toBe(25.6);
      expect(plan.footprintBreakdown.stockFullGib).toBe(212.5);
      expect(plan.footprintBreakdown.savedPercent).toBeGreaterThan(85);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  // Real-binary loopback proof: skipped in a fresh worktree until `tools/check.ts` builds ark-modsync
  // (same skipIf precedent as pack-live.test.ts); runs fully wherever the release exe exists.
  test.skipIf(!existsSync(MODSYNC_RELEASE_EXE))(
    "END-TO-END: empty folder -> verified binaries -> live loopback ark-modsync.exe serve -> ready Play-Jon-ARK.cmd",
    async () => {
    const modsyncReleaseExe = MODSYNC_RELEASE_EXE;
    expect(existsSync(modsyncReleaseExe)).toBe(true);

    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-install-thin-e2e-"));
    const serverModsDir = path.join(tmp, "server-mods");
    const bundleDir = path.join(tmp, "bundle");
    const friendInstallDir = path.join(tmp, "friend-pc", "ARK-Thin");

    // Populate real server mods for loopback ark-modsync.exe serve
    mkdirSync(path.join(serverModsDir, "spyglass_qol"), { recursive: true });
    mkdirSync(path.join(serverModsDir, "stack_sizes"), { recursive: true });
    const mod1Path = path.join(serverModsDir, "spyglass_qol", "spyglass_qol.pak");
    const mod2Path = path.join(serverModsDir, "stack_sizes", "stacks.ini");
    writeFileSync(mod1Path, "SYNTHETIC_MOD_PAYLOAD_SPYGLASS_V1_".repeat(256));
    writeFileSync(mod2Path, "[StackSizes]\nMultiplier=10\n");
    const mod1Sha = sha256File(mod1Path);
    const mod2Sha = sha256File(mod2Path);

    const srv = await startLoopbackModsyncServer(modsyncReleaseExe, serverModsDir);
    try {
      expect(srv.mods).toBe(2);

      // 1) Pack real installer bundle pointing at our live loopback ark-modsync server
      const packed = packInstallerBundle({
        command: "pack",
        serverHost: "35.212.87.112:7777",
        modsyncUrl: srv.url,
        outDir: bundleDir,
        game: "asa",
        cacheMb: 3072,
        ramMb: 512,
        originPort: 8089,
        proxyPort: 8088,
        dryRun: false,
        json: false,
        repoRoot: makePackRepoRoot(tmp),
      });
      expect(packed.compliance.ok).toBe(true);
      expect(packed.missingBinaries).toEqual([]);

      // Seed a broken GameUserSettings.ini inside friend's folder to prove Stage 5 auto-repairs it
      const gusIniPath = path.join(
        friendInstallDir,
        "ShooterGame",
        "Saved",
        "Config",
        "Windows",
        "GameUserSettings.ini",
      );
      mkdirSync(path.dirname(gusIniPath), { recursive: true });
      writeFileSync(
        gusIniPath,
        [
          "[/Script/ShooterGame.ShooterGameUserSettings]",
          "bEnableFluidInteraction=False",
          "FoliageInteractionDistance=0.010000",
          "FoliageInteractionDistanceLimit=0.100000",
        ].join("\r\n") + "\r\n",
        "utf8",
      );

      // 2) Run full 5-stage setup (--skip-steam) against the real loopback ark-modsync server
      const setup = await runSetupFlow(
        {
          command: "setup",
          configPath: path.join(bundleDir, "config.json"),
          installDir: friendInstallDir,
          dryRun: false,
          skipSteam: true,
          skipPreflightDisk: true,
          json: false,
        },
        {
          preflightDeps: {
            platform: "win32",
            arch: "x64",
            freeDiskBytes: 120 * 1024 ** 3,
            gpuInfo: { available: true, name: "NVIDIA GeForce RTX 3070", vramMib: 8192, detail: "test" },
            steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
            depotDownloaderPath: null,
          },
        },
      );

      // 3) Assert every stage succeeded cleanly
      expect(setup.preflight.ok).toBe(true);
      expect(setup.steamPull.skipped).toBe(true);
      expect(setup.runtime.installedFiles.length).toBe(5); // 4 binaries + config.json
      expect(setup.modsync.summary.modsCount).toBe(2);
      expect(setup.modsync.summary.filesDownloaded).toBe(2);
      expect(setup.modsync.summary.errors).toEqual([]);
      expect(setup.ready.ok).toBe(true);
      expect(setup.ready.errors).toEqual([]);

      // 4) Assert bit-exact downloaded mods on disk
      const syncedMod1 = path.join(friendInstallDir, "mods", "active", "spyglass_qol", "spyglass_qol.pak");
      const syncedMod2 = path.join(friendInstallDir, "mods", "active", "stack_sizes", "stacks.ini");
      expect(existsSync(syncedMod1)).toBe(true);
      expect(existsSync(syncedMod2)).toBe(true);
      expect(sha256File(syncedMod1)).toBe(mod1Sha);
      expect(sha256File(syncedMod2)).toBe(mod2Sha);

      // 5) Assert verified runtime binaries in <install-dir>\ark-live\
      const runtimeCheck = verifySha256SumsFile(path.join(friendInstallDir, "ark-live"));
      expect(runtimeCheck.ok).toBe(true);
      expect(runtimeCheck.checked).toBe(5);

      // 6) Assert GameUserSettings.ini auto-repaired & healthy
      expect(setup.iniHealth.healthy).toBe(true);
      expect(setup.iniHealth.fixedKeys).toEqual([
        "bEnableFluidInteraction",
        "FoliageInteractionDistance",
        "FoliageInteractionDistanceLimit",
      ]);
      const repairedIni = readFileSync(gusIniPath, "utf8");
      expect(repairedIni).toContain("bEnableFluidInteraction=True");
      expect(repairedIni).toContain("FoliageInteractionDistance=1.000000");

      // 7) Assert Play-Jon-ARK.cmd generated and wired properly
      expect(existsSync(setup.launcherPath)).toBe(true);
      const launcherTxt = readFileSync(setup.launcherPath, "utf8");
      expect(launcherTxt).toContain("35.212.87.112:7777");
      expect(launcherTxt).toContain(srv.url);
      expect(launcherTxt).toContain("ark-modsync.exe");
      expect(launcherTxt).toContain("asa-client-stream.exe");
      expect(launcherTxt).toContain("-NoBattlEye");
      expect(launcherTxt).toContain("VERSION.dll");
      expect(launcherTxt).toContain(":cleanup");
    } finally {
      await srv.stop();
      rmSync(tmp, { recursive: true, force: true });
    }
    },
  );

  test("FAIL-CLOSED: tampered binary or tampered SHA256SUMS.txt aborts setup with zero files installed", async () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-install-thin-tamper-"));
    try {
      const bundleDir = path.join(tmp, "bundle");
      const installA = path.join(tmp, "install-tampered-bin");
      const installB = path.join(tmp, "install-tampered-sums");

      packInstallerBundle({
        command: "pack",
        serverHost: "35.212.87.112:7777",
        modsyncUrl: "http://127.0.0.1:8790",
        outDir: bundleDir,
        game: "asa",
        cacheMb: 3072,
        ramMb: 512,
        originPort: 8089,
        proxyPort: 8088,
        dryRun: false,
        json: false,
        repoRoot: makePackRepoRoot(tmp),
      });

      const preflightMock = {
        platform: "win32",
        arch: "x64",
        freeDiskBytes: 120 * 1024 ** 3,
        gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "test" },
        steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
        depotDownloaderPath: null,
      };

      // Case A: Tamper with a binary inside bundle/bin/
      const origProf = readFileSync(path.join(bundleDir, "bin", "asa_client_prof.dll"));
      writeFileSync(path.join(bundleDir, "bin", "asa_client_prof.dll"), "MALICIOUS_TAMPERED_DLL");

      let errA: unknown = null;
      try {
        await runSetupFlow(
          {
            command: "setup",
            configPath: path.join(bundleDir, "config.json"),
            installDir: installA,
            dryRun: false,
            skipSteam: true,
            skipPreflightDisk: true,
            json: false,
          },
          { preflightDeps: preflightMock },
        );
      } catch (e) {
        errA = e;
      }
      expect(errA).toBeTruthy();
      expect(String(errA)).toContain("SHA-256 mismatch");
      expect(existsSync(path.join(installA, "ark-live"))).toBe(false);

      // Restore binary, now Case B: Tamper with SHA256SUMS.txt itself!
      writeFileSync(path.join(bundleDir, "bin", "asa_client_prof.dll"), origProf);
      const sumsPath = path.join(bundleDir, "SHA256SUMS.txt");
      const sumsText = readFileSync(sumsPath, "utf8");
      const corrupted = sumsText.replace(/^[0-9a-f]{64}/m, "0".repeat(64));
      writeFileSync(sumsPath, corrupted, "utf8");

      let errB: unknown = null;
      try {
        await runSetupFlow(
          {
            command: "setup",
            configPath: path.join(bundleDir, "config.json"),
            installDir: installB,
            dryRun: false,
            skipSteam: true,
            skipPreflightDisk: true,
            json: false,
          },
          { preflightDeps: preflightMock },
        );
      } catch (e) {
        errB = e;
      }
      expect(errB).toBeTruthy();
      expect(String(errB)).toContain("SHA-256 mismatch");
      expect(existsSync(path.join(installB, "ark-live"))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test.skipIf(!existsSync(MODSYNC_RELEASE_EXE))(
    "CLI subprocess: setup --skip-steam --json succeeds end-to-end and fails closed on tampered SHA256SUMS.txt",
    async () => {
    const modsyncReleaseExe = MODSYNC_RELEASE_EXE;
    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-install-thin-cli-"));
    const serverModsDir = path.join(tmp, "srv-mods");
    const bundleDir = path.join(tmp, "bundle");
    const friendDir = path.join(tmp, "friend-cli");
    const tamperDir = path.join(tmp, "friend-tamper");

    mkdirSync(path.join(serverModsDir, "dino_finder"), { recursive: true });
    writeFileSync(path.join(serverModsDir, "dino_finder", "finder.pak"), "DINO_FINDER_MOD_V1");

    const srv = await startLoopbackModsyncServer(modsyncReleaseExe, serverModsDir);
    try {
      packInstallerBundle({
        command: "pack",
        serverHost: "35.212.87.112:7777",
        modsyncUrl: srv.url,
        outDir: bundleDir,
        game: "asa",
        cacheMb: 3072,
        ramMb: 512,
        originPort: 8089,
        proxyPort: 8088,
        dryRun: false,
        json: false,
        repoRoot: makePackRepoRoot(tmp),
      });

      // Validate generated .cmd files have no broken caret line-continuations
      for (const cmdFile of ["ark-installer.cmd", "Play-Jon-ARK.cmd"]) {
        const txt = readFileSync(path.join(bundleDir, cmdFile), "utf8");
        expect(txt).not.toMatch(/\^\r?\n/);
      }

      // Run real CLI `bun tools/install-thin.ts setup ...`
      const okProc = Bun.spawnSync(
        [
          "bun",
          path.join(REPO_ROOT, "tools", "install-thin.ts"),
          "setup",
          "--config",
          path.join(bundleDir, "config.json"),
          "--install-dir",
          friendDir,
          "--skip-steam",
          "--skip-preflight-disk",
          "--json",
        ],
        {
          cwd: REPO_ROOT,
          env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
        },
      );
      expect(okProc.exitCode).toBe(0);
      const parsed = JSON.parse(okProc.stdout.toString()) as {
        ready: { ok: boolean };
        modsync: { summary: { modsCount: number; filesDownloaded: number } };
      };
      expect(parsed.ready.ok).toBe(true);
      expect(parsed.modsync.summary.modsCount).toBe(1);
      expect(parsed.modsync.summary.filesDownloaded).toBe(1);
      expect(existsSync(path.join(friendDir, "mods", "active", "dino_finder", "finder.pak"))).toBe(true);
      expect(existsSync(path.join(friendDir, "Play-Jon-ARK.cmd"))).toBe(true);

      // Tamper with SHA256SUMS.txt and verify CLI exits non-zero (fail-closed)
      const sumsPath = path.join(bundleDir, "SHA256SUMS.txt");
      writeFileSync(
        sumsPath,
        readFileSync(sumsPath, "utf8").replace(/^[0-9a-f]{64}/m, "f".repeat(64)),
        "utf8",
      );
      const badProc = Bun.spawnSync(
        [
          "bun",
          path.join(REPO_ROOT, "tools", "install-thin.ts"),
          "setup",
          "--config",
          path.join(bundleDir, "config.json"),
          "--install-dir",
          tamperDir,
          "--skip-steam",
          "--skip-preflight-disk",
        ],
        {
          cwd: REPO_ROOT,
          env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
        },
      );
      expect(badProc.exitCode).not.toBe(0);
      expect(existsSync(path.join(tamperDir, "ark-live"))).toBe(false);
    } finally {
      await srv.stop();
      rmSync(tmp, { recursive: true, force: true });
    }
    },
  );
});

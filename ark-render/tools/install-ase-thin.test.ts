// install-ase-thin.test.ts — Offline unit & temp-dir E2E tests for standalone ASE thin-client bundler & friend installer (tamper rejection, zero-game-files compliance gate, disk preflight, launcher generation).

import { afterAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  ASE_DEFAULT_CACHE_MB,
  ASE_MIN_FREE_DISK_GIB,
  ASE_STEAM_APP_ID,
  ASE_STEAM_DEPOT_ID,
  ASE_STOCK_INSTALL_GIB,
  InstallerError,
  REPO_ROOT,
  auditAseBundleZeroGameFiles,
  buildAseInstallerConfig,
  buildAseLaunchArgs,
  generateAseInstallerCmd,
  generateAseThinFilelist,
  generatePlayJonAseCmd,
  normalizeServerHost,
  packAseInstallerBundle,
  parseInstallAseThinArgs,
  parseSha256Sums,
  planAseSteamPull,
  probeAsePreflight,
  runAseSetupFlow,
  validateAseInstallerConfig,
  validateOriginUrl,
  verifySha256SumsFile,
} from "./install-ase-thin";

const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "ase-thin-installer-test-"));

afterAll(() => {
  rmSync(tmpRoot, { recursive: true, force: true });
});

/** Create a synthetic fake repo containing ONLY our non-copyrighted synthetic binaries.
 *  Mirrors the real layout: the engine dir (`ark-render/`) sits beside the shared repo-root `target/`. */
function makeSyntheticRepo(name: string, opts: { withSymbols?: boolean } = {}): string {
  const dir = path.join(tmpRoot, name, "ark-render");
  const relDir = path.join(tmpRoot, name, "target", "release");
  mkdirSync(relDir, { recursive: true });
  writeFileSync(path.join(relDir, "d3d11.dll"), Buffer.from("SYNTHETIC-ARK-LOADER-D3D11-V1"));
  writeFileSync(
    path.join(relDir, "ark_payload.dll"),
    Buffer.from("SYNTHETIC-ARK-PAYLOAD-V18-STREAM-VISORACLE"),
  );
  if (opts.withSymbols !== false) {
    writeFileSync(
      path.join(relDir, "ark_symbols.bin"),
      Buffer.from("ARKSYMV1-SYNTHETIC-22KB-TABLE"),
    );
  }
  return dir;
}

describe("ASE config, URL & CLI argument validation", () => {
  test("normalizes server host with default port 7777 and rejects malformed hosts", () => {
    expect(normalizeServerHost("203.0.113.166")).toBe("203.0.113.166:7777");
    expect(normalizeServerHost("203.0.113.166:7795")).toBe("203.0.113.166:7795");
    expect(() => normalizeServerHost("")).toThrow(InstallerError);
    expect(() => normalizeServerHost("bad host:7777")).toThrow(InstallerError);
    expect(() => normalizeServerHost("203.0.113.166:99999")).toThrow(InstallerError);
  });

  test("validates https://, http://, tcp://, and bare host:port stream origins", () => {
    expect(validateOriginUrl("https://ase.r2.noisemakerjon.com/")).toBe(
      "https://ase.r2.noisemakerjon.com",
    );
    expect(validateOriginUrl("http://203.0.113.166:17780/")).toBe("http://203.0.113.166:17780");
    expect(validateOriginUrl("tcp://203.0.113.166:17780")).toBe("tcp://203.0.113.166:17780");
    expect(validateOriginUrl("203.0.113.166:17780")).toBe("203.0.113.166:17780");

    expect(() => validateOriginUrl("ftp://203.0.113.166/ase")).toThrow(InstallerError);
    expect(() => validateOriginUrl("203.0.113.166")).toThrow(InstallerError);
    expect(() => validateOriginUrl("tcp://203.0.113.166")).toThrow(InstallerError);
    expect(() => validateOriginUrl("")).toThrow(InstallerError);
  });

  test("builds and validates ASE config with AppID 346110, 6 GiB min disk, and 3072 MiB L2 cache", () => {
    const cfg = buildAseInstallerConfig({
      serverHost: "203.0.113.166:7777",
      originUrl: "https://ase.r2.noisemakerjon.com",
    });
    expect(cfg.game).toBe("ase");
    expect(cfg.steamAppId).toBe(ASE_STEAM_APP_ID);
    expect(cfg.depotId).toBe(ASE_STEAM_DEPOT_ID);
    expect(cfg.minFreeDiskGib).toBe(ASE_MIN_FREE_DISK_GIB);
    expect(cfg.cacheMb).toBe(ASE_DEFAULT_CACHE_MB);
    expect(cfg.stockInstallGib).toBe(ASE_STOCK_INSTALL_GIB);

    expect(validateAseInstallerConfig(cfg)).toEqual(cfg);
    expect(() => validateAseInstallerConfig({ ...cfg, game: "asa" })).toThrow(InstallerError);
    expect(() => validateAseInstallerConfig({ serverHost: "203.0.113.166:7777" })).toThrow(
      InstallerError,
    );
  });

  test("parses pack & setup CLI flags and rejects missing/invalid arguments", () => {
    const p = parseInstallAseThinArgs(
      [
        "pack",
        "--server",
        "203.0.113.166:7777",
        "--origin",
        "https://ase.r2.noisemakerjon.com",
        "--out",
        "dist/ase-installer",
        "--cache-mb",
        "3072",
        "--dry-run",
      ],
      tmpRoot,
    );
    expect(p.command).toBe("pack");
    if (p.command === "pack") {
      expect(p.serverHost).toBe("203.0.113.166:7777");
      expect(p.originUrl).toBe("https://ase.r2.noisemakerjon.com");
      expect(p.outDir).toBe(path.join(tmpRoot, "dist", "ase-installer"));
      expect(p.cacheMb).toBe(3072);
      expect(p.dryRun).toBe(true);
    }

    const s = parseInstallAseThinArgs(
      [
        "setup",
        "--config",
        path.join(tmpRoot, "config.json"),
        "--install-dir",
        path.join(tmpRoot, "game"),
        "--skip-steam",
        "--dry-run",
      ],
      tmpRoot,
    );
    expect(s.command).toBe("setup");
    if (s.command === "setup") {
      expect(s.skipSteam).toBe(true);
      expect(s.dryRun).toBe(true);
    }

    expect(() => parseInstallAseThinArgs(["pack", "--server", "203.0.113.166:7777"])).toThrow();
    expect(() => parseInstallAseThinArgs(["setup", "--config", "a.json"])).toThrow();
    expect(() => parseInstallAseThinArgs(["unknown"])).toThrow();
  });
});

describe("Preflight checks, Steam pull plan & script generation", () => {
  const cfg = buildAseInstallerConfig({
    serverHost: "203.0.113.166:7777",
    originUrl: "https://ase.r2.noisemakerjon.com",
  });

  test("enforces >= 6 GiB free disk (vs 338.5 GiB stock) and Windows x64 OS", () => {
    const ok = probeAsePreflight(
      path.join(tmpRoot, "install-ok"),
      cfg,
      { skipSteam: true },
      {
        platform: "win32",
        arch: "x64",
        freeDiskBytes: 8 * 1024 ** 3,
        gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "ok" },
        steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
        depotDownloaderPath: null,
      },
    );
    expect(ok.ok).toBe(true);
    expect(ok.disk.ok).toBe(true);
    expect(ok.disk.requiredGib).toBe(6);

    const lowDisk = probeAsePreflight(
      path.join(tmpRoot, "install-low"),
      cfg,
      { skipSteam: true },
      {
        platform: "win32",
        arch: "x64",
        freeDiskBytes: 4.5 * 1024 ** 3,
        gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "ok" },
        steamPath: null,
        depotDownloaderPath: null,
      },
    );
    expect(lowDisk.ok).toBe(false);
    expect(lowDisk.disk.ok).toBe(false);
    expect(lowDisk.errors.join("\n")).toContain("need >= 6 GiB");
    expect(lowDisk.errors.join("\n")).toContain("338.5 GiB stock");

    const badOs = probeAsePreflight(
      path.join(tmpRoot, "install-linux"),
      cfg,
      { skipSteam: true },
      { platform: "linux", arch: "x64", freeDiskBytes: 20 * 1024 ** 3 },
    );
    expect(badOs.ok).toBe(false);
    expect(badOs.os.ok).toBe(false);
  });

  test("generates ASE DepotDownloader plan, thin filelist (no .pdb), and Play-Jon-ASE.cmd flags", () => {
    const filelist = generateAseThinFilelist();
    expect(filelist).toContain("ShooterGame/Binaries/Win64/(?!.*\\.pdb$).+");
    expect(filelist).not.toContain("SeekFreeContent");
    expect(filelist).not.toContain("PrimalEarth");

    const plan = planAseSteamPull(cfg, "C:\\Games\\ASE-Thin", tmpRoot, {
      steamUser: "friend1",
      depotDownloaderPath: "C:\\Tools\\DepotDownloader.exe",
    });
    expect(plan.argv).toContain("-app");
    expect(plan.argv).toContain("346110");
    expect(plan.argv).toContain("-depot");
    expect(plan.argv).toContain("346111");
    expect(plan.argv).toContain("friend1");
    expect(plan.footprintBreakdown.savedPercent).toBeGreaterThan(98);

    const args = buildAseLaunchArgs(cfg, "C:\\Games\\ASE-Thin\\ark-stream-cache");
    expect(args).toContain("+connect");
    expect(args).toContain("203.0.113.166:7777");
    expect(args).toContain("-arkstream=https://ase.r2.noisemakerjon.com");
    expect(args).toContain("-arkstreamcachemb=3072");
    expect(args).toContain("-NoBattlEye");

    const instCmd = generateAseInstallerCmd(cfg);
    expect(instCmd).toContain("203.0.113.166:7777");
    expect(instCmd).toContain("https://ase.r2.noisemakerjon.com");
    expect(instCmd).toContain("SHA256SUMS.txt");

    const playCmd = generatePlayJonAseCmd(cfg);
    expect(playCmd).toContain("-arkstream=%ORIGIN_URL%");
    expect(playCmd).toContain("-arkstreamcachemb=%CACHE_MB%");
    expect(playCmd).toContain("CACHE_MB=3072");
    expect(playCmd).toContain("+connect %SERVER_HOST%");
    expect(playCmd).toContain("ark_symbols.bin");
  });
});

describe("Zero-game-files legal compliance gate & SHA-256 tamper rejection", () => {
  test("packs a clean synthetic bundle and passes zero-game-files compliance + SHA256SUMS", () => {
    const repo = makeSyntheticRepo("repo-clean");
    const outDir = path.join(tmpRoot, "bundle-clean");
    const res = packAseInstallerBundle({
      command: "pack",
      serverHost: "203.0.113.166:7777",
      originUrl: "https://ase.r2.noisemakerjon.com",
      panelUrl: "https://play.ark.noisemakerjon.com",
      outDir,
      cacheMb: 3072,
      ramMb: 256,
      dryRun: false,
      json: false,
      repoRoot: repo,
    });

    expect(res.compliance.ok).toBe(true);
    expect(res.compliance.violations).toEqual([]);
    expect(res.missingRequiredBinaries).toEqual([]);
    expect(res.missingOptionalBinaries).toEqual([]);
    expect(existsSync(path.join(outDir, "ark-installer.cmd"))).toBe(true);
    expect(existsSync(path.join(outDir, "Play-Jon-ASE.cmd"))).toBe(true);
    expect(existsSync(path.join(outDir, "config.json"))).toBe(true);
    expect(existsSync(path.join(outDir, "SHA256SUMS.txt"))).toBe(true);
    expect(existsSync(path.join(outDir, "bin", "d3d11.dll"))).toBe(true);
    expect(existsSync(path.join(outDir, "bin", "ark_payload.dll"))).toBe(true);
    expect(existsSync(path.join(outDir, "bin", "ark_symbols.bin"))).toBe(true);

    const sha = verifySha256SumsFile(outDir);
    expect(sha.ok).toBe(true);
    expect(sha.checked).toBe(res.files.length);
  });

  test("compliance gate REJECTS copyrighted game assets/binaries (.uasset, .umap, .pdb, ShooterGame.exe, steam_api64.dll)", () => {
    const repo = makeSyntheticRepo("repo-gate");
    const outDir = path.join(tmpRoot, "bundle-gate");
    packAseInstallerBundle({
      command: "pack",
      serverHost: "203.0.113.166:7777",
      originUrl: "https://ase.r2.noisemakerjon.com",
      panelUrl: "https://play.ark.noisemakerjon.com",
      outDir,
      cacheMb: 3072,
      ramMb: 256,
      dryRun: false,
      json: false,
      repoRoot: repo,
    });

    const forbiddenSamples = [
      "TheIsland.umap",
      "Rex.uasset",
      "ShooterGame.pdb",
      "ShooterGame.exe",
      "steam_api64.dll",
      "unexpected-extra.txt",
    ];

    for (const sample of forbiddenSamples) {
      const badPath = path.join(outDir, sample);
      writeFileSync(badPath, "forbidden-test-payload");
      const audit = auditAseBundleZeroGameFiles(outDir);
      expect(audit.ok).toBe(false);
      expect(audit.violations.length).toBeGreaterThan(0);
      rmSync(badPath, { force: true });
    }
    expect(auditAseBundleZeroGameFiles(outDir).ok).toBe(true);
  });

  test("setup FAILS CLOSED (exit 3, ZERO files written) on any tampered file or path traversal in SHA256SUMS.txt", async () => {
    const repo = makeSyntheticRepo("repo-tamper");
    const bundleDir = path.join(tmpRoot, "bundle-tamper");
    packAseInstallerBundle({
      command: "pack",
      serverHost: "203.0.113.166:7777",
      originUrl: "https://ase.r2.noisemakerjon.com",
      panelUrl: "https://play.ark.noisemakerjon.com",
      outDir: bundleDir,
      cacheMb: 3072,
      ramMb: 256,
      dryRun: false,
      json: false,
      repoRoot: repo,
    });

    // Flip 1 byte in bin/ark_payload.dll
    const payloadPath = path.join(bundleDir, "bin", "ark_payload.dll");
    const orig = readFileSync(payloadPath);
    const tampered = Buffer.from(orig);
    tampered[0] ^= 0xff;
    writeFileSync(payloadPath, tampered);

    const installDir = path.join(tmpRoot, "install-tampered-should-not-exist");
    let caught: unknown = null;
    try {
      await runAseSetupFlow(
        {
          command: "setup",
          configPath: path.join(bundleDir, "config.json"),
          installDir,
          dryRun: false,
          skipSteam: true,
          skipPreflightDisk: true,
          json: false,
        },
        {
          preflightDeps: {
            platform: "win32",
            arch: "x64",
            freeDiskBytes: 20 * 1024 ** 3,
          },
        },
      );
    } catch (e) {
      caught = e;
    }

    expect(caught).toBeInstanceOf(InstallerError);
    expect((caught as InstallerError).code).toBe(3);
    expect((caught as InstallerError).message).toContain("SHA-256 mismatch");
    expect(existsSync(installDir)).toBe(false);

    // Also prove parseSha256Sums rejects path traversal entries
    const badSums = parseSha256Sums(`${"a".repeat(64)}  ../outside.dll\n`);
    expect(badSums.errors.length).toBeGreaterThan(0);
  });
});

describe("End-to-end temp-dir pack -> setup -> verify & CLI subprocess proof", () => {
  test("full temp-dir E2E setup verifies SHA-256, configures -arkstream + -arkstreamcachemb=3072, and generates Play-Jon-ASE.cmd", async () => {
    const repo = makeSyntheticRepo("repo-e2e");
    const bundleDir = path.join(tmpRoot, "bundle-e2e");
    const installDir = path.join(tmpRoot, "install-e2e");

    packAseInstallerBundle({
      command: "pack",
      serverHost: "203.0.113.166:7777",
      originUrl: "https://ase.r2.noisemakerjon.com",
      panelUrl: "https://play.ark.noisemakerjon.com",
      outDir: bundleDir,
      cacheMb: 3072,
      ramMb: 256,
      dryRun: false,
      json: false,
      repoRoot: repo,
    });

    const res = await runAseSetupFlow(
      {
        command: "setup",
        configPath: path.join(bundleDir, "config.json"),
        installDir,
        dryRun: false,
        skipSteam: true,
        skipPreflightDisk: false,
        json: false,
      },
      {
        preflightDeps: {
          platform: "win32",
          arch: "x64",
          freeDiskBytes: 12 * 1024 ** 3,
          gpuInfo: { available: true, name: "RTX 3070", vramMib: 8192, detail: "ok" },
          steamPath: "C:\\Program Files (x86)\\Steam\\steam.exe",
        },
      },
    );

    expect(res.ready.ok).toBe(true);
    expect(res.runtime.installedFiles.length).toBe(4); // d3d11.dll, ark_payload.dll, ark_symbols.bin, config.json
    expect(existsSync(path.join(installDir, "ark-live", "d3d11.dll"))).toBe(true);
    expect(existsSync(path.join(installDir, "ark-live", "ark_payload.dll"))).toBe(true);
    expect(existsSync(path.join(installDir, "ark-live", "ark_symbols.bin"))).toBe(true);
    expect(existsSync(path.join(installDir, "ark-stream-cache"))).toBe(true);

    const playCmd = readFileSync(res.launcherPath, "utf8");
    expect(playCmd).toContain("SERVER_HOST=203.0.113.166:7777");
    expect(playCmd).toContain("ORIGIN_URL=https://ase.r2.noisemakerjon.com");
    expect(playCmd).toContain("CACHE_MB=3072");
    expect(playCmd).toContain("-arkstream=%ORIGIN_URL%");
    expect(playCmd).toContain("-arkstreamcachemb=%CACHE_MB%");
    expect(playCmd).toContain("-NoBattlEye");

    const installedSha = verifySha256SumsFile(path.join(installDir, "ark-live"));
    expect(installedSha.ok).toBe(true);
    expect(installedSha.checked).toBe(4);
  });

  test("CLI subprocess: pack -> setup --skip-steam --json succeeds end-to-end against real repo binaries", () => {
    const cliOut = path.join(tmpRoot, "cli-bundle");
    const cliInstall = path.join(tmpRoot, "cli-install");

    const packProc = Bun.spawnSync(
      [
        "bun",
        "tools/install-ase-thin.ts",
        "pack",
        "--server",
        "203.0.113.166:7777",
        "--origin",
        "https://ase.r2.noisemakerjon.com",
        "--out",
        cliOut,
        "--json",
      ],
      { cwd: REPO_ROOT },
    );
    expect(packProc.exitCode).toBe(0);
    const packJson = JSON.parse(packProc.stdout.toString());
    expect(packJson.compliance.ok).toBe(true);
    expect(packJson.config.steamAppId).toBe(346110);
    expect(packJson.config.serverHost).toBe("203.0.113.166:7777");

    // If real release DLLs exist in target/release, run full CLI setup --skip-steam too!
    if (packJson.missingRequiredBinaries.length === 0) {
      const setupProc = Bun.spawnSync(
        [
          "bun",
          "tools/install-ase-thin.ts",
          "setup",
          "--config",
          path.join(cliOut, "config.json"),
          "--install-dir",
          cliInstall,
          "--skip-steam",
          "--json",
        ],
        { cwd: REPO_ROOT },
      );
      expect(setupProc.exitCode).toBe(0);
      const setupJson = JSON.parse(setupProc.stdout.toString());
      expect(setupJson.ready.ok).toBe(true);
      expect(existsSync(path.join(cliInstall, "Play-Jon-ASE.cmd"))).toBe(true);
    }
  });
});

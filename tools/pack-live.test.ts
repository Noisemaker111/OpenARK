// pack-live.test.ts — Offline unit & package integrity proofs for tools/pack-live.ts.

import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  assemblePackage,
  cargoTargetDir,
  defaultBundleSources,
  MODSYNC_EXE,
  parsePackLiveArgs,
  proveSignedSync,
  REPO_ROOT,
  verifyPackageChecksums,
  type BundleSourceEntry,
} from "./pack-live";

/** `ARK_MODSYNC_EXE`, else the newest ark-modsync under CARGO_TARGET_DIR / the track dir / target. */
function findModsyncExe(): string | undefined {
  if (process.env.ARK_MODSYNC_EXE) return process.env.ARK_MODSYNC_EXE;
  const dirs = [
    cargoTargetDir(REPO_ROOT),
    path.join(REPO_ROOT, "target", "track-stream-live"),
    path.join(REPO_ROOT, "target"),
  ];
  const found = dirs
    .flatMap((d) => ["release", "debug"].map((p) => path.join(d, p, MODSYNC_EXE)))
    .filter((p) => existsSync(p))
    .map((p) => ({ p, t: statSync(p).mtimeMs }))
    .sort((a, b) => b.t - a.t);
  return found[0]?.p;
}

describe("tools/pack-live.ts", () => {
  test("parsePackLiveArgs defaults cleanly and parses flags", () => {
    const def = parsePackLiveArgs([], "C:\\repo");
    expect(def.outDir).toBe(path.join("C:\\repo", "dist", "ark-live"));
    expect(def.dryRun).toBe(false);
    expect(def.skipBuild).toBe(false);
    expect(def.json).toBe(false);

    const custom = parsePackLiveArgs(
      ["--out", "dist/custom", "--dry-run", "--skip-build", "--skip-prove", "--json"],
      "C:\\repo",
    );
    expect(custom.outDir).toBe(path.resolve("C:\\repo", "dist/custom"));
    expect(custom.dryRun).toBe(true);
    expect(custom.skipBuild).toBe(true);
    expect(custom.skipProve).toBe(true);
    expect(custom.json).toBe(true);
    expect(def.skipProve).toBe(false);
  });

  test("bundle sources follow CARGO_TARGET_DIR", () => {
    const repo = path.resolve("C:\\repo");
    expect(cargoTargetDir(repo, {})).toBe(path.join(repo, "target"));
    expect(cargoTargetDir(repo, { CARGO_TARGET_DIR: "target/track-stream-live" })).toBe(
      path.join(repo, "target", "track-stream-live"),
    );
    const abs = path.resolve("D:\\cargo-out");
    const cli = defaultBundleSources(repo, { CARGO_TARGET_DIR: abs }).find((s) => s.required)!;
    expect(cli.srcPath).toBe(path.join(abs, "release", MODSYNC_EXE));
  });

  // The real binary, over loopback: keygen, signed sync, wrong key, bad-DLL rollback, quarantine, status.
  const exe = findModsyncExe();
  test.skipIf(!exe)(
    `proveSignedSync drives the real ark-modsync end to end (${exe ?? "no ark-modsync build found"})`,
    async () => {
      const work = mkdtempSync(path.join(os.tmpdir(), "ark-live-prove-test-"));
      try {
        const p = await proveSignedSync(exe!, work);
        console.log(JSON.stringify(p));
        expect(p.rollback).toMatchObject({ failedGeneration: 2, restoredGeneration: 1 });
        expect(p.rollback.reason).toContain("beta/beta.dll");
        expect(p.activeRestoredBitExact).toBe(true);
        expect(p.reloadTriggerUntouched).toBe(true);
        expect(p.quarantinedRepushRejected).toBe(true);
        expect(p.wrongKeyError).toContain("signature");
        expect(p.fixedPushGeneration).toBe(3);
        expect(p.statusDriftExit).toBe(2);
        expect(p.statusReadyExit).toBe(0);
        expect(p.statusElapsedUs).toBeLessThan(20_000);
      } finally {
        rmSync(work, { recursive: true, force: true });
      }
    },
    60_000,
  );

  test("assemblePackage builds client/server layout, SHA256SUMS.txt, and detects tampering", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-pack-live-"));
    try {
      const stage = path.join(tmp, "stage");
      const outDir = path.join(tmp, "dist", "ark-live");
      mkdirSync(stage, { recursive: true });

      const modsyncBin = path.join(stage, "ark-modsync.exe");
      const clientLoader = path.join(stage, "asa_client_loader.dll");
      const serverLoader = path.join(stage, "asa_loader.dll");
      const missingPayload = path.join(stage, "asa_payload.dll");

      writeFileSync(modsyncBin, "SYNTHETIC_MODSYNC_EXE_v1");
      writeFileSync(clientLoader, "SYNTHETIC_CLIENT_LOADER_DLL");
      writeFileSync(serverLoader, "SYNTHETIC_SERVER_LOADER_DLL");

      const sources: BundleSourceEntry[] = [
        { label: "ark-modsync CLI", srcPath: modsyncBin, destRel: "ark-modsync.exe", required: true },
        {
          label: "ASA client loader",
          srcPath: clientLoader,
          destRel: "client/asa_client_loader.dll",
          required: false,
        },
        {
          label: "ASA server loader",
          srcPath: serverLoader,
          destRel: "server/asa_loader.dll",
          required: false,
        },
        {
          label: "ASA server payload",
          srcPath: missingPayload,
          destRel: "server/asa_payload.dll",
          required: false,
        },
      ];

      // Dry-run does not create output directory.
      const dry = assemblePackage(outDir, sources, true);
      expect(dry.dryRun).toBe(true);
      expect(dry.files.length).toBe(3);
      expect(dry.missingOptional.length).toBe(1);
      expect(existsSync(outDir)).toBe(false);

      // Real assembly writes all files, README.md, and verified SHA256SUMS.txt.
      const res = assemblePackage(outDir, sources, false);
      expect(res.dryRun).toBe(false);
      expect(existsSync(path.join(outDir, "ark-modsync.exe"))).toBe(true);
      expect(existsSync(path.join(outDir, "client", "asa_client_loader.dll"))).toBe(true);
      expect(existsSync(path.join(outDir, "server", "asa_loader.dll"))).toBe(true);
      expect(existsSync(path.join(outDir, "README.md"))).toBe(true);
      expect(existsSync(path.join(outDir, "SHA256SUMS.txt"))).toBe(true);
      expect(res.files.length).toBe(4); // 3 binaries + README.md
      expect(res.missingOptional).toEqual(["ASA server payload (server/asa_payload.dll)"]);

      const readme = readFileSync(path.join(outDir, "README.md"), "utf8");
      expect(readme).toContain("ark-modsync.exe serve");
      expect(readme).toContain("ark-modsync.exe sync");
      expect(readme).toContain("ark-modsync.exe keygen --out ./keys");
      expect(readme).toContain("--sign-key ./keys/ark-live.key");
      expect(readme).toContain("--verify-pubkey ./ark-live.pub");
      expect(readme).toContain("ark-modsync.exe status --out");
      expect(readme).toContain("## Automatic Rollback");

      // Verification passes cleanly on honest bundle.
      const okCheck = verifyPackageChecksums(outDir);
      expect(okCheck.ok).toBe(true);
      expect(okCheck.checked).toBe(4);
      expect(okCheck.errors).toEqual([]);

      // Tampering a packaged binary must fail checksum verification!
      writeFileSync(path.join(outDir, "client", "asa_client_loader.dll"), "TAMPERED_BYTES");
      const badCheck = verifyPackageChecksums(outDir);
      expect(badCheck.ok).toBe(false);
      expect(badCheck.errors.some((e) => e.includes("SHA-256 mismatch"))).toBe(true);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

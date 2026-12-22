import { describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  markTested,
  panelBuildKey,
  readManifest,
  serverBuildKey,
  shipKey,
  stageArtifacts,
  verifyArtifacts,
  vpsArtifactDir,
} from "./ship-artifacts.ts";

describe("ship-artifacts build-once-ship-unchanged contract", () => {
  test("produces deterministic 20-hex tree keys for all three lanes and keeps server and panel keys distinct", () => {
    const winKey = shipKey("win-client", "HEAD");
    const srvKey = serverBuildKey("HEAD");
    const panKey = panelBuildKey("HEAD");
    for (const k of [winKey, srvKey, panKey]) {
      expect(k).toMatch(/^[0-9a-f]{20}$/);
    }
    expect(srvKey).not.toBe(panKey);
    expect(vpsArtifactDir("linux-server", srvKey)).toBe(`/srv/ark/artifacts/linux-server/${srvKey}`);
  });

  test("stages binaries, verifies exact sha256, marks tested, and rejects tampered bytes", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "ship-art-"));
    const srcDir = mkdtempSync(path.join(tmpdir(), "ship-src-"));
    const arkfix = path.join(srcDir, "libarkfix.so");
    const livemods = path.join(srcDir, "liblivemods.so");
    writeFileSync(arkfix, "ELF-arkfix-v1");
    writeFileSync(livemods, "ELF-livemods-v1");

    const key = "0123456789abcdef0123";
    const m = stageArtifacts(
      {
        lane: "linux-server",
        key,
        sha: "a".repeat(40),
        profile: "release",
        sources: { "libarkfix.so": arkfix, "liblivemods.so": livemods },
        compat: { arkmodsProto: 2, loaderAbi: 3 },
      },
      dir,
    );

    expect(m.version).toBe(1);
    expect(m.compat).toEqual({ arkmodsProto: 2, loaderAbi: 3 });
    expect(m.tested).toBeUndefined();
    expect(readManifest("linux-server", key, dir)?.files["libarkfix.so"]?.size).toBe(13);

    // Untested passes plain verify, fails --require-tested.
    expect(verifyArtifacts("linux-server", key, { cacheRoot: dir }).ok).toBe(true);
    expect(verifyArtifacts("linux-server", key, { cacheRoot: dir, requireTested: true }).ok).toBe(false);

    // After markTested, --require-tested passes.
    markTested("linux-server", key, dir, "2026-12-22T00:00:00Z");
    const verified = verifyArtifacts("linux-server", key, {
      cacheRoot: dir,
      requireTested: true,
      expectedFiles: ["libarkfix.so", "liblivemods.so"],
    });
    expect(verified.ok).toBe(true);
    expect(verified.manifest?.testedAt).toBe("2026-12-22T00:00:00Z");

    // Tampering with staged bytes fails verification.
    writeFileSync(verified.manifest!.files["liblivemods.so"]!.path, "TAMPERED");
    const bad = verifyArtifacts("linux-server", key, { cacheRoot: dir, requireTested: true });
    expect(bad.ok).toBe(false);
    expect(bad.reason).toContain("sha256/size mismatch");
  });
});

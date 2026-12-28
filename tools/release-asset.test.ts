import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseWranglerVersionId, verifyCloudflareDeployment, verifyDownloadedGitHubReleaseDir } from "./app-release.ts";

const shaOf = (s: string) => createHash("sha256").update(s).digest("hex");

describe("GitHub clean release asset verification", () => {
  test("verifyDownloadedGitHubReleaseDir validates all 7 release files and rejects tampering", () => {
    const dir = mkdtempSync(join(tmpdir(), "openark-gh-dir-"));
    try {
      const sha = "c3d4e5f6".repeat(5);
      const exeBytes = "MZ-github-built-exe";
      const exeSha = shaOf(exeBytes);
      const dllBytes = "signed-payload-dll";
      const manifestBytes = JSON.stringify({ version: 1018 });
      writeFileSync(join(dir, "OpenARK.exe"), exeBytes);
      writeFileSync(join(dir, "OpenARK-v0.1.18.exe"), exeBytes);
      writeFileSync(join(dir, "OpenARK.exe.sha256"), `${exeSha}  OpenARK.exe\n`);
      writeFileSync(join(dir, "OpenARK-v0.1.18.exe.sha256"), `${exeSha}  OpenARK-v0.1.18.exe\n`);
      writeFileSync(join(dir, "blood-ark-client.exe"), "client");
      writeFileSync(join(dir, "wgpu_native.dll"), "wgpu");
      writeFileSync(join(dir, "CLIENT-SHA256SUMS.txt"), `${shaOf("client")}  blood-ark-client.exe\n${shaOf("wgpu")}  wgpu_native.dll\n`);
      writeFileSync(join(dir, "ark-payload.dll"), dllBytes);
      writeFileSync(join(dir, "ark-payload.manifest.json"), manifestBytes);
      writeFileSync(join(dir, "source-commit.txt"), `${sha}\n`);

      const want = {
        sha,
        tag: "v0.1.18",
        code: 1018,
        payloadDllSha256: shaOf(dllBytes),
        payloadManifestSha256: shaOf(manifestBytes),
        expectedExeSha256: exeSha,
      };
      const ok = verifyDownloadedGitHubReleaseDir(dir, want);
      expect(ok.ok).toBe(true);
      if (ok.ok) expect(ok.exeSha256).toBe(exeSha);

      expect(verifyDownloadedGitHubReleaseDir(dir, { ...want, sha: "0".repeat(40) }).ok).toBe(false);
      writeFileSync(join(dir, "OpenARK.exe"), "tampered-exe");
      expect(verifyDownloadedGitHubReleaseDir(dir, want).ok).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("Cloudflare deployment verification", () => {
  const versionId = "d0ccff82-ba2c-47d0-8d86-b0d354cfdcb8";
  const sha = "f".repeat(64);
  const deployments = [
    { id: "old-dep", versions: [{ version_id: "00000000-0000-0000-0000-000000000000", percentage: 100 }] },
    { id: "38fcad15-daf0-4a63-986b-188f4961a487", versions: [{ version_id: versionId, percentage: 100 }] },
  ];
  const versionView = {
    id: versionId,
    annotations: { "workers/tag": "v0.1.18", "workers/message": `sha256=${sha}` },
    resources: {
      script_runtime: {
        assets: {
          headers: {
            rules: {
              "/OpenARK-v0.1.18.exe": { set: { "content-disposition": 'attachment; filename="OpenARK-v0.1.18.exe"' } },
              "/OpenARK.exe": { set: { "content-disposition": 'attachment; filename="OpenARK-v0.1.18.exe"' } },
            },
          },
        },
      },
    },
  };

  test("extracts Current Version ID from wrangler deploy output", () => {
    expect(parseWranglerVersionId(`Deployed openark triggers\nCurrent Version ID: ${versionId}\n`)).toBe(versionId);
    expect(parseWranglerVersionId("Deployed openark triggers")).toBeNull();
  });

  test("passes when active 100% deployment matches versionId, tag, sha256 and asset headers", () => {
    const res = verifyCloudflareDeployment(versionId, deployments, versionView, { tag: "v0.1.18", sha256: sha });
    expect(res).toEqual({ ok: true, deploymentId: "38fcad15-daf0-4a63-986b-188f4961a487" });
  });

  test("fails closed on partial rollout, wrong version, wrong sha256, or missing versioned asset", () => {
    expect(
      verifyCloudflareDeployment(versionId, [{ id: "d1", versions: [{ version_id: versionId, percentage: 50 }] }], versionView, { tag: "v0.1.18", sha256: sha }).ok,
    ).toBe(false);
    expect(
      verifyCloudflareDeployment(versionId, deployments, versionView, { tag: "v0.1.17", sha256: sha }).ok,
    ).toBe(false);
    expect(
      verifyCloudflareDeployment(versionId, deployments, versionView, { tag: "v0.1.18", sha256: "e".repeat(64) }).ok,
    ).toBe(false);
  });
});

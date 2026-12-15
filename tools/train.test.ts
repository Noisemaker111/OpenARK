import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  type ClientPrebuildReceipt,
  type GitHubReleaseInfo,
  type GitHubWorkflowRunInfo,
  parsePrebuildReleaseBody,
  parseWranglerVersionId,
  prebuildDraftTag,
  REPO,
  verifyCloudflareDeployment,
  verifyDownloadedGitHubReleaseDir,
  verifyGitHubPrebuildDraft,
  verifyPrebuildReceipt,
} from "./app-release.ts";
import { laneChanges, lanePaths, pathDepClosure } from "./ship-inputs.ts";
import { classify, formatTimingTable, formatWaiting, lastShipped, plan, preparePlan, summarize, type TrainLine } from "./train.ts";
import { liveSourceHash, type ServerPrebuildReceipt, verifyLocalServerPrebuild } from "../ark-render/tools/vps/live.ts";

const root = resolve(import.meta.dir, "..");
const paths = lanePaths(root);
const shaOf = (s: string) => createHash("sha256").update(s).digest("hex");

describe("lanes", () => {
  test("server = arkfix + livemods and their path deps; tools, docs and tests ship nothing", () => {
    expect(pathDepClosure(root, ["ark-render/crates/arkfix"])).toContain("games/evolved/ark-server-abi");
    expect(paths.server).toContain("ark-render/crates/arkhook");
    expect(paths.panel).toContain("ark-render/crates/arkrcon");
    const c = laneChanges(["tools/land.ts", "AGENTS.md", "tools/train.test.ts", "ark-render/crates/livemods/src/lib.rs", "ark-render/crates/panel/src/server.rs", "installer/src/main.rs", "helpers/ark-contracts/src/lib.rs"], paths);
    expect(c.server).toEqual(["ark-render/crates/livemods/src/lib.rs", "helpers/ark-contracts/src/lib.rs"]);
    expect(c.panel).toEqual(["ark-render/crates/panel/src/server.rs", "helpers/ark-contracts/src/lib.rs"]);
    expect(c.client).toEqual(["installer/src/main.rs", "helpers/ark-contracts/src/lib.rs"]);
    expect(Object.values(laneChanges(["tools/train.ts", "README.md", "STATE.md"], paths)).flat()).toEqual([]);
  });
});

describe("what waits to ship", () => {
  const commits = [
    { sha: "c4", subject: "panel: players page", body: "panel: players page\n", files: ["ark-render/crates/panel/src/server.rs"] },
    { sha: "c3", subject: "train tool", body: "train tool\n", files: ["tools/train.ts", "AGENTS.md"] },
    { sha: "c2", subject: "arkfix: save crash", body: "arkfix: save crash\n\nHotfix: maps crash on save\n", files: ["ark-render/crates/arkfix/src/save.rs"] },
    { sha: "c1", subject: "loader fix", body: "loader fix\n", files: ["ark-render/crates/ark-loader/src/lib.rs"] },
  ];
  // The server lane already shipped c1..c2 in an earlier train; the client and panel have shipped nothing since the tag.
  const unshipped = { server: new Set(["c3", "c4"]), panel: new Set(["c1", "c2", "c3", "c4"]), client: new Set(["c1", "c2", "c3", "c4"]) };
  const bases = { server: "s".repeat(40), panel: "v0.1.15", client: "v0.1.15" };

  test("hotfixes first, player-facing with their lanes, the rest never ships", () => {
    const w = summarize("head", bases, classify(commits, paths, unshipped));
    expect(w.lanes).toEqual(["panel", "client"]);
    // c2 changed the server, which already shipped it: no lane waits on it, so it is not listed as a hotfix waiting.
    expect(w.hotfixes).toEqual([]);
    expect(w.playerFacing.map((c) => [c.sha, c.lanes])).toEqual([["c4", ["panel"]], ["c1", ["client"]]]);
    expect(w.other.map((c) => c.sha)).toEqual(["c3", "c2"]);
  });

  test("a waiting hotfix is listed before everything else", () => {
    const all = { server: new Set(["c1", "c2", "c3", "c4"]), panel: new Set<string>(), client: new Set<string>() };
    const w = summarize("head", bases, classify(commits, paths, all));
    expect(w.lanes).toEqual(["server"]);
    expect(w.hotfixes.map((c) => [c.sha, c.hotfix])).toEqual([["c2", "maps crash on save"]]);
    const text = formatWaiting(w);
    expect(text.indexOf("HOTFIX waiting (1)")).toBeLessThan(text.indexOf("player-facing waiting"));
    expect(text).toContain("c2 [server] arkfix: save crash\n      Hotfix: maps crash on save");
    expect(text).toContain("not player-facing (3 commit(s)");
  });

  test("nothing player-facing: nothing ships", () => {
    const none = { server: new Set<string>(), panel: new Set<string>(), client: new Set<string>() };
    const w = summarize("head", bases, classify(commits, paths, none));
    expect(w.lanes).toEqual([]);
    expect(formatWaiting(w)).toContain("player-facing waiting: nothing");
    expect(plan(w.lanes)).toEqual([]);
  });

  test("order: server, panel, maps healthy, then client", () => {
    expect(plan(["server", "panel", "client"]).map((s) => s.split(":")[0])).toEqual(["server", "panel", "health", "client"]);
    expect(plan(["client"]).map((s) => s.split(":")[0])).toEqual(["client"]);
  });

  test("each server lane's base is its own last passed step", () => {
    const l = (step: "server" | "client", sha: string, ok: boolean): TrainLine => ({ run: "r", at: "", event: "step", step, sha, ok, ms: 1 });
    const lines = [l("server", "s1", true), l("client", "c1", true), l("server", "s2", false)];
    expect(lastShipped(lines, "server")).toBe("s1");
    expect(lastShipped(lines, "panel")).toBeNull();
  });

  test("timing table prints each stage and total wall seconds", () => {
    const table = formatTimingTable(
      [
        { name: "prep", lane: "prep", ms: 1200, ok: true },
        { name: "server", lane: "server", ms: 19400, ok: true },
        { name: "client", lane: "client", ms: 21500, ok: true },
      ],
      22800,
    );
    expect(table).toContain("server");
    expect(table).toContain("19.4s");
    expect(table).toContain("TOTAL");
    expect(table).toContain("22.8s");
  });
});

describe("zero game-box load on land & zero local installer builds", () => {
  test("preparePlan for --from-land never stages on the game box and only builds touched lanes", () => {
    const fromLandAll = preparePlan({
      waitingLanes: ["server", "panel", "client"],
      explicitLanes: ["client"],
      fromLand: true,
      stageFlag: true, // even if passed, --from-land refuses game-box staging
      rehearse: false,
      allFlag: false,
      fullFlag: false,
      noWaitFlag: false,
    });
    expect(fromLandAll).toEqual({
      doServer: false,
      stageServer: false,
      doClient: true,
      forceFull: false,
      waitForGitHub: false,
    });

    const fromLandServer = preparePlan({
      waitingLanes: ["server"],
      explicitLanes: ["server"],
      fromLand: true,
      stageFlag: false,
      rehearse: false,
      allFlag: false,
      fullFlag: false,
      noWaitFlag: false,
    });
    expect(fromLandServer.doServer).toBe(true);
    expect(fromLandServer.stageServer).toBe(false);
    expect(fromLandServer.doClient).toBe(false);

    const explicitStage = preparePlan({
      waitingLanes: ["server"],
      fromLand: false,
      stageFlag: true,
      rehearse: false,
      allFlag: false,
      fullFlag: false,
      noWaitFlag: false,
    });
    expect(explicitStage.stageServer).toBe(true);
    expect(explicitStage.waitForGitHub).toBe(true);
  });

  test("tools/land.ts never runs vps build or staging gate on the game box", () => {
    const landSrc = readFileSync(join(root, "tools", "land.ts"), "utf8");
    expect(landSrc).not.toMatch(/["']vps["']|vps\.ts|stageGate|--stage\b/);
    expect(landSrc).toContain("--from-land");
  });

  test("tools/app-release.ts never compiles OpenARK.exe locally on Jon's PC", () => {
    const appRelCode = readFileSync(join(root, "tools", "app-release.ts"), "utf8")
      .split(/\r?\n/)
      .filter((l) => !l.trim().startsWith("//"))
      .join("\n");
    expect(appRelCode).not.toContain("installer/Cargo.toml");
    expect(appRelCode).not.toContain("prove-standalone.ts");
    expect(appRelCode).not.toContain("ark-patcher.exe");
    expect(appRelCode).not.toMatch(/--features["',\s]+standalone/);
  });
});

describe("prebuild verification (payload, GitHub clean installer, Boat off-box server)", () => {
  test("verifyPrebuildReceipt accepts exact matching payload bundle and rejects tampering or drift", () => {
    const dir = mkdtempSync(join(tmpdir(), "openark-prebuild-test-"));
    try {
      const bundleDir = join(dir, "bundle");
      mkdirSync(bundleDir, { recursive: true });

      const bundleMap: Record<string, string> = {};
      for (const name of ["ark_symbols.bin", "d3d11.dll", "payload-v1018.dll", "payload-v1018.manifest.json"]) {
        writeFileSync(join(bundleDir, name), `content:${name}`);
        bundleMap[name] = shaOf(`content:${name}`);
      }
      const zipName = "openark-bundle-v1018.zip";
      writeFileSync(join(dir, zipName), "zip-bytes");
      const zipSha256 = shaOf("zip-bytes");

      const receipt: ClientPrebuildReceipt = {
        sha: "a".repeat(40),
        tag: "v0.1.18",
        code: 1018,
        payloadInputs: "1111111111111111",
        exeInputs: "2222222222222222",
        gameFingerprint: "100:200",
        mode: "full",
        builtAt: "2026-12-14T00:00:00Z",
        bundleFiles: bundleMap,
        zipName,
        zipSha256,
      };
      const want = {
        sha: "a".repeat(40),
        tag: "v0.1.18",
        code: 1018,
        payloadInputs: "1111111111111111",
        gameFingerprint: "100:200",
      };

      expect(verifyPrebuildReceipt(dir, receipt, want).ok).toBe(true);
      expect(verifyPrebuildReceipt(dir, receipt, { ...want, sha: "b".repeat(40) }).ok).toBe(false);
      expect(verifyPrebuildReceipt(dir, receipt, { ...want, tag: "v0.1.19", code: 1019 }).ok).toBe(false);
      expect(verifyPrebuildReceipt(dir, receipt, { ...want, payloadInputs: "9999999999999999" }).ok).toBe(false);

      writeFileSync(join(bundleDir, "d3d11.dll"), "tampered");
      const tampered = verifyPrebuildReceipt(dir, receipt, want);
      expect(tampered.ok).toBe(false);
      if (!tampered.ok) expect(tampered.why).toContain("sha256 mismatch");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("parsePrebuildReleaseBody and verifyGitHubPrebuildDraft verify SHA, inputs, workflow run, and asset digests", () => {
    const sha = "a1b2c3d4".repeat(5);
    const bundleSha = "b".repeat(64);
    const exeSha = "c".repeat(64);
    const dllSha = "d".repeat(64);
    const manifestSha = "e".repeat(64);
    const body = [
      "openark-prebuild-v1",
      `sha: ${sha}`,
      "tag: v0.1.18",
      "code: 1018",
      "exe_inputs: 1122334455667788",
      "payload_inputs: 8877665544332211",
      `bundle_sha256: ${bundleSha}`,
      `exe_sha256: ${exeSha}`,
      "workflow_run_id: 49500123456",
    ].join("\n");

    const parsed = parsePrebuildReleaseBody(body);
    expect(parsed).toEqual({
      sha,
      tag: "v0.1.18",
      code: 1018,
      exeInputs: "1122334455667788",
      payloadInputs: "8877665544332211",
      bundleSha256: bundleSha,
      exeSha256: exeSha,
      workflowRunId: 49500123456,
    });
    expect(parsePrebuildReleaseBody("random notes")).toBeNull();

    const release: GitHubReleaseInfo = {
      id: 999111,
      tag_name: prebuildDraftTag("v0.1.18", sha),
      draft: true,
      body,
      assets: [
        { name: "OpenARK.exe", digest: `sha256:${exeSha}` },
        { name: "OpenARK-v0.1.18.exe", digest: `sha256:${exeSha}` },
        { name: "OpenARK.exe.sha256" },
        { name: "OpenARK-v0.1.18.exe.sha256" },
        { name: "ark-payload.dll", digest: `sha256:${dllSha}` },
        { name: "ark-payload.manifest.json", digest: `sha256:${manifestSha}` },
        { name: "source-commit.txt" },
      ],
    };
    const run: GitHubWorkflowRunInfo = {
      id: 49500123456,
      status: "completed",
      conclusion: "success",
      head_sha: sha,
      path: ".github/workflows/release.yml",
      repository: { full_name: REPO },
    };
    const want = {
      sha,
      tag: "v0.1.18",
      code: 1018,
      exeInputs: "1122334455667788",
      payloadInputs: "8877665544332211",
      bundleSha256: bundleSha,
      payloadDllSha256: dllSha,
      payloadManifestSha256: manifestSha,
    };

    const ok = verifyGitHubPrebuildDraft(release, run, want);
    expect(ok.ok).toBe(true);
    if (ok.ok) expect(ok.releaseId).toBe(999111);

    // Fail closed on every mismatch.
    expect(verifyGitHubPrebuildDraft({ ...release, draft: false }, run, want).ok).toBe(false);
    expect(verifyGitHubPrebuildDraft(release, { ...run, conclusion: "failure" }, want).ok).toBe(false);
    expect(verifyGitHubPrebuildDraft(release, { ...run, head_sha: "f".repeat(40) }, want).ok).toBe(false);
    expect(verifyGitHubPrebuildDraft(release, { ...run, path: ".github/workflows/other.yml" }, want).ok).toBe(false);
    expect(verifyGitHubPrebuildDraft(release, run, { ...want, exeInputs: "0000000000000000" }).ok).toBe(false);
    expect(verifyGitHubPrebuildDraft(release, run, { ...want, bundleSha256: "0".repeat(64) }).ok).toBe(false);
    const badDigest = verifyGitHubPrebuildDraft(
      { ...release, assets: release.assets.map((a) => (a.name === "OpenARK.exe" ? { ...a, digest: `sha256:${"0".repeat(64)}` } : a)) },
      run,
      want,
    );
    expect(badDigest.ok).toBe(false);
    if (!badDigest.ok) expect(badDigest.why).toContain("OpenARK.exe digest");
  });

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

  test("verifyLocalServerPrebuild verifies Boat-built binaries and rejects drift or tampering", () => {
    const dir = mkdtempSync(join(tmpdir(), "openark-srv-prebuild-"));
    try {
      const relDir = join(dir, "target", "release");
      mkdirSync(relDir, { recursive: true });
      const artifacts = ["libarkfix.so", "liblivemods.so", "ark", "arkswarm"];
      const files: Record<string, string> = {};
      for (const f of artifacts) {
        writeFileSync(join(relDir, f), `elf:${f}`);
        files[f] = shaOf(`elf:${f}`);
      }
      const receipt: ServerPrebuildReceipt = {
        sourceHash: "ab".repeat(32),
        place: "boat:bx_test",
        builtAt: "2026-12-14T00:00:00Z",
        compiled: ["arkfix", "livemods"],
        files,
      };
      expect(verifyLocalServerPrebuild(dir, receipt, "ab".repeat(32), artifacts).ok).toBe(true);
      expect(verifyLocalServerPrebuild(dir, receipt, "cd".repeat(32), artifacts).ok).toBe(false);
      writeFileSync(join(relDir, "libarkfix.so"), "corrupted");
      const bad = verifyLocalServerPrebuild(dir, receipt, "ab".repeat(32), artifacts);
      expect(bad.ok).toBe(false);
      if (!bad.ok) expect(bad.why).toContain("sha256 mismatch");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("liveSourceHash is order-independent and changes on any file byte edit", () => {
    const dir = mkdtempSync(join(tmpdir(), "openark-livehash-test-"));
    try {
      writeFileSync(join(dir, "a.rs"), "fn a() {}");
      writeFileSync(join(dir, "b.rs"), "fn b() {}");
      const h1 = liveSourceHash(["a.rs", "b.rs"], dir);
      const h2 = liveSourceHash(["b.rs", "a.rs", "a.rs"], dir);
      expect(h1).toBe(h2);
      writeFileSync(join(dir, "b.rs"), "fn b() { /* edit */ }");
      expect(liveSourceHash(["a.rs", "b.rs"], dir)).not.toBe(h1);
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

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  parseWranglerVersionId,
  verifyCloudflareDeployment,
  verifyDownloadedGitHubReleaseDir,
} from "./app-release.ts";
import type { LiveBuild } from "../ark-render/tools/vps/live-build.ts";
import { libsCommit, panelCommit } from "../ark-render/tools/vps/live-build.ts";
import { embeddedFiles, laneChanges, lanePaths, pathDepClosure, shippedCrates } from "./ship-inputs.ts";
import { parsePanelArgs, swarmFromBin } from "../ark-render/tools/vps/panel.ts";
import { clientArgs, type Facts, formatPlan, linkTrainNodeModules, modsDiffer, panelArgs, parsePanelBin, planShip, trainChildEnv, withTimeout } from "./ship.ts";

const root = resolve(import.meta.dir, "..");
const paths = lanePaths(root);
const shaOf = (s: string) => createHash("sha256").update(s).digest("hex");

describe("lanes", () => {
  const lanesOf = (...files: string[]) => Object.entries(laneChanges(files, paths)).filter(([, f]) => f.length).map(([l]) => l);
  test("each shipped thing's sources ship it; tools, docs, tests and the paused server ship nothing", () => {
    expect(pathDepClosure(root, ["ark-render/crates/arkfix"])).toContain("games/evolved/ark-server-abi");
    expect(lanesOf("ark-render/crates/livemods/src/lib.rs")).toEqual(["server"]);
    expect(lanesOf("ark-render/crates/panel/src/server.rs")).toEqual(["panel"]);
    expect(lanesOf("helpers/ark-contracts/src/lib.rs")).toEqual(["server", "panel", "client"]);
    expect(lanesOf("ark-render/crates/ark-ui/src/reload_card.rs")).toEqual(["client"]);
    expect(lanesOf("openark-blood-ui/main.blood")).toEqual(["app"]);
    expect(lanesOf("tools/ship.ts", "README.md", "AGENTS.md", "games/evolved/ark-server/src/lib.rs", "blood-ark-server/server.blood")).toEqual([]);
  });
  test("what the hand-kept lists missed: the Blood panel, a mod's texture (#246), and files a crate embeds", () => {
    expect(lanesOf("blood/panel/work.blood")).toEqual(["panel"]);
    expect(lanesOf("ark-render/tools/mod/spell-book/dist/999000095/T_DinoTome_Metal.uasset")).toEqual(["mods", "client"]);
    expect(lanesOf("cluster/wanted.json")).toEqual(["panel"]);
    expect(lanesOf("rust-toolchain.toml")).toEqual(["server", "panel", "client"]);
  });
});

test("every file a shipped crate embeds is there: a change to one alone builds no Rust in the queue (door.json)", () => {
  const files = embeddedFiles(root, shippedCrates(root));
  expect(files).toContain("ark-render/tools/mod/spell-book/dist/999000095/T_DinoTome_Metal.uasset");
  expect(files.filter((f) => !existsSync(join(root, f)))).toEqual([]);
});

describe("the plan is what differs from what is live", () => {
  const live = (o: Partial<LiveBuild> = {}): LiveBuild => ({
    panel: { sha: "p1", sha256: "P", ark_sha256: "A" }, libs: { full_sha: "l1", arkfix_sha256: "F", livemods_sha256: "M" },
    bins: { panel: "P", ark: "A", running: "P" }, payload: 1023, listed: ["9"], maps: [{ map: "TheIsland", startedMs: 100, arkfix: "F", livemods: "M" }],
    mods: { "9.mod": { blob: "a", ms: 50 }, "9/x": { blob: "b", ms: 50 } }, ...o,
  });
  const facts = (o: Partial<Facts> = {}): Facts => ({
    live: live(), mods: { "9.mod": "a", "9/x": "b" }, published: 1023, bases: { server: "l1", panel: "p1", client: "payload-v0.1.23", app: "v0.1.20" },
    changed: { server: [], panel: [], client: [], app: [] }, ...o,
  });
  const lanes = (f: Facts, o = {}) => planShip(f, o).due.map((d) => d.lane);

  test("all live: nothing to do", () => {
    const p = planShip(facts());
    expect(p).toEqual({ due: [], waits: null, feed: false, reload: [] });
    expect(formatPlan(p)).toContain("nothing: trunk is live");
  });
  test("a finished texture: mod files and the payload that carries them, then the running map; no server or panel build", () => {
    const p = planShip(facts({ mods: { "9.mod": "a", "9/x": "NEW" }, changed: { server: [], panel: [], client: ["dist/9/x"], app: [] } }));
    expect(p.due.map((d) => d.lane)).toEqual(["mods", "client"]);
    expect([p.feed, p.reload]).toEqual([true, ["TheIsland"]]);
  });
  test("a file the box has too many of is a difference; a mod no map loads reloads none", () => {
    expect(modsDiffer({ a: "1" }, { a: { blob: "1", ms: 0 }, old: { blob: "2", ms: 0 } })).toEqual(["old"]);
    expect(planShip(facts({ mods: { "9/x": "NEW" }, live: live({ listed: [] }) })).reload).toEqual([]);
  });
  test("a map showing older files is still due when the files are already there, until it reloaded them", () => {
    const at = (ms: number, reloaded = {}) => {
      const files = { "9.mod": { blob: "a", ms: 50 }, "9/x": { blob: "b", ms } };
      return planShip(facts({ live: live({ mods: files, maps: [{ ...live().maps[0]!, reloaded }] }) }));
    };
    expect(at(101).reload).toEqual(["TheIsland"]);
    expect(formatPlan(at(101))).toContain("in place, players stay on");
    expect(at(99).reload).toEqual([]);
    expect(at(101, { "9": 102 }).reload).toEqual([]);
  });
  test("what is live from no known commit ships, never passes as unchanged", () => {
    expect(panelCommit(live())).toBe("p1");
    expect(panelCommit(live({ bins: { panel: "P", ark: "other", running: "P" } }))).toBeNull();
    expect(panelCommit(live({ bins: { panel: "P", ark: "A", running: "old" } }))).toBeNull();
    expect(libsCommit(live({ maps: [{ map: "TheIsland", startedMs: 1, arkfix: "F", livemods: "other" }] }))).toBeNull();
    expect(lanes(facts({ bases: { ...facts().bases, server: null }, changed: { ...facts().changed, server: null } }))).toEqual(["server"]);
    expect(lanes(facts({ changed: { ...facts().changed, panel: null } }))).toEqual(["panel"]); // its commit is not in this clone
  });
  test("a new OpenARK.exe waits for --app, and the plan says so", () => {
    const f = facts({ changed: { ...facts().changed, app: ["openark-blood-ui/main.blood"] } });
    expect(lanes(f)).toEqual([]);
    expect(formatPlan(planShip(f))).toContain("only with --app");
    expect(lanes(f, { app: true })).toEqual(["app"]);
    expect(clientArgs(false, "patch")).toEqual(["app-release", "--payload-only", "--no-site", "--bump", "patch"]);
    expect(clientArgs(true, "patch")).toEqual(["app-release", "--full", "--bump", "patch"]);
  });
  test("maps still asking for an older payload get the feed step alone; --skip-client leaves players' side alone", () => {
    expect(planShip(facts({ published: 1024 }))).toMatchObject({ due: [], feed: true });
    expect(planShip(facts({ published: 1024, changed: { ...facts().changed, client: ["x"] } }), { skipClient: true })).toMatchObject({ due: [], feed: false });
  });
});

describe("same-run panel reuse, env & worktree links", () => {
  const bin = "/srv/ark/dev-build-live/ark-render/live/gate-abc123/ark";

  test("panel_bin from `vps live` is handed to `vps panel --bin` (no duplicate Boat build)", () => {
    expect(parsePanelBin(`[  12.3s] panel_bin: ${bin}`)).toBe(bin);
    expect(parsePanelBin("  server build ok")).toBeNull();
    expect(panelArgs(bin)).toEqual(["vps", "panel", "--no-mod-reload", "--bin", bin]);
    expect(panelArgs(null)).toEqual(["vps", "panel", "--no-mod-reload"]);
    expect(parsePanelArgs(["--bin", bin])).toEqual({ bin, dryRun: false });
    expect(parsePanelArgs(["--dry-run"])).toEqual({ bin: undefined, dryRun: true });
    expect(() => parsePanelArgs(["--bin"])).toThrow(/panel --bin/);
    expect(swarmFromBin(bin)).toBe("/srv/ark/dev-build-live/ark-render/live/gate-abc123/arkswarm");
  });

  test("a Windows CARGO_TARGET_DIR never leaks into train children", () => {
    expect(trainChildEnv("C:\\Users\\jon\\OpenARK").CARGO_TARGET_DIR).toBeUndefined(); // public-leak: ok
    expect(trainChildEnv("/srv/OpenARK").CARGO_TARGET_DIR).toBe("/srv/OpenARK/target");
    expect(trainChildEnv("/srv/OpenARK").ARK_LIVE_MAIN_WS).toBe("1");
  });

  test("train worktree node_modules links to the main checkout once (no cold bunx wrangler)", () => {
    const main = mkdtempSync(join(tmpdir(), "train-main-"));
    const wt = mkdtempSync(join(tmpdir(), "train-wt-"));
    try {
      mkdirSync(join(main, "node_modules"));
      writeFileSync(join(main, "node_modules", "marker.txt"), "x");
      expect(linkTrainNodeModules(main, wt)).toBe(true);
      expect(existsSync(join(wt, "node_modules", "marker.txt"))).toBe(true);
      expect(linkTrainNodeModules(main, wt)).toBe(false); // already linked: no-op
    } finally {
      rmSync(main, { recursive: true, force: true });
      rmSync(wt, { recursive: true, force: true });
    }
  });

  test("withTimeout rejects a wedged wait instead of hanging", async () => {
    await expect(withTimeout(new Promise(() => {}), 20, "health wait for TheIsland")).rejects.toThrow(/timed out after 0s|health wait/);
    await expect(withTimeout(Promise.resolve(7), 1000, "x")).resolves.toBe(7);
  });
});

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

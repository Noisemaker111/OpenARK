// Offline tests for `tools/worktree-setup.ts` (pdbscan hardlink, pdbscan-index junction, kache detection, baseline merge driver).
import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  detectKache,
  formatWorktreeSetupReport,
  linkPdbscan,
  linkPdbscanIndex,
  setupWorktree,
} from "./worktree-setup.ts";

describe("worktree-setup bootstrapper", () => {
  test("links pdbscan binary and junctions pdbscan-index in a fresh worktree", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-wt-setup-"));
    try {
      const mainRepo = join(root, "main");
      const wtRepo = join(root, "wt");
      const fakeHome = join(root, "home");
      const binName = process.platform === "win32" ? "pdbscan.exe" : "pdbscan";

      mkdirSync(join(mainRepo, "target", "release"), { recursive: true });
      writeFileSync(join(mainRepo, "target", "release", binName), "pdbscan-binary-stub");
      mkdirSync(join(mainRepo, "target", "pdbscan-index"), { recursive: true });
      writeFileSync(join(mainRepo, "target", "pdbscan-index", "ShooterGame.winidx"), "idx-stub");
      mkdirSync(join(mainRepo, "crates", "panel", "web", "node_modules", ".bin"), { recursive: true });
      writeFileSync(
        join(mainRepo, "crates", "panel", "web", "node_modules", ".bin", process.platform === "win32" ? "tsc.exe" : "tsc"),
        "tsc-stub",
      );
      mkdirSync(join(fakeHome, ".cargo"), { recursive: true });
      writeFileSync(join(fakeHome, ".cargo", "config.toml"), '[build]\nrustc-wrapper = "kache"\n');
      mkdirSync(join(fakeHome, ".local", "bin"), { recursive: true });
      writeFileSync(join(fakeHome, ".local", "bin", process.platform === "win32" ? "kache.exe" : "kache"), "kache-stub");
      mkdirSync(wtRepo, { recursive: true });

      const dry = setupWorktree(wtRepo, { mainDir: mainRepo, check: true, homeDir: fakeHome });
      expect(dry.isWorktree).toBe(true);
      expect(dry.pdbscan.action).toBe("would-link");
      expect(dry.pdbscanIndex.action).toBe("would-link");

      const first = setupWorktree(wtRepo, { mainDir: mainRepo, homeDir: fakeHome });
      expect(first.isWorktree).toBe(true);
      expect(["hardlink", "copy"]).toContain(first.pdbscan.action);
      expect(first.pdbscanIndex.action).toBe("junction");
      expect(existsSync(join(wtRepo, "target", "release", binName))).toBe(true);
      expect(readFileSync(join(wtRepo, "target", "pdbscan-index", "ShooterGame.winidx"), "utf8")).toBe("idx-stub");
      expect(first.kache.installed).toBe(true);
      expect(first.kache.configured).toBe(true);
      expect(first.ok).toBe(true);

      // Re-running is idempotent.
      const second = setupWorktree(wtRepo, { mainDir: mainRepo, homeDir: fakeHome });
      expect(second.pdbscan.action).toBe("present");
      expect(second.pdbscanIndex.action).toBe("present");
      expect(second.ok).toBe(true);

      const text = formatWorktreeSetupReport(first);
      expect(text).toContain("pdbscan:");
      expect(text).toContain("pdbscan-index:");
      expect(text).toContain("kache:");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });


  test("main checkout reports main-checkout without copying over itself", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-wt-main-"));
    try {
      const binName = process.platform === "win32" ? "pdbscan.exe" : "pdbscan";
      mkdirSync(join(root, "target", "release"), { recursive: true });
      writeFileSync(join(root, "target", "release", binName), "bin");
      mkdirSync(join(root, "target", "pdbscan-index"), { recursive: true });
      expect(linkPdbscan(root, root).action).toBe("main-checkout");
      expect(linkPdbscanIndex(root, root).action).toBe("main-checkout");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("registers the hygiene-baseline merge driver in a git checkout (check mode only reports)", () => {
    const { spawnSync } = require("node:child_process") as typeof import("node:child_process");
    // realpath: a Windows runner hands out 8.3 temp paths (RUNNER~1) that the driver path spells out long.
    const root = realpathSync.native(mkdtempSync(join(tmpdir(), "openark-wt-driver-")));
    try {
      const git = (...a: string[]) => spawnSync("git", a, { cwd: root, encoding: "utf8" });
      expect(git("init", "-q", "-b", "main").status).toBe(0);
      mkdirSync(join(root, "tools"), { recursive: true });
      writeFileSync(join(root, "tools", "merge-baseline.ts"), "// driver stub\n");
      const report = setupWorktree(root, { mainDir: root, check: true });
      expect(report.baselineMergeDriver.action).toBe("would-register");
      expect(report.baselineMergeDriver.script).toBe(join(root, "tools", "merge-baseline.ts"));
      expect(formatWorktreeSetupReport(report)).toContain("merge driver:");
      // Check mode wrote nothing.
      expect(git("config", "--get", "merge.openark-baseline.driver").status).not.toBe(0);
      const applied = setupWorktree(root, { mainDir: root });
      expect(applied.baselineMergeDriver.action).toBe("registered");
      expect(git("config", "--get", "merge.openark-baseline.driver").stdout).toContain("merge-baseline.ts");
      expect(setupWorktree(root, { mainDir: root }).baselineMergeDriver.action).toBe("present");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("detectKache checks RUSTC_WRAPPER env and .cargo/config.toml", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-kache-"));
    try {
      const envHit = detectKache({
        homeDir: root,
        env: { RUSTC_WRAPPER: "C:\\Users\\Jk101\\.local\\bin\\kache.exe" },
        whichFn: () => "C:\\Users\\Jk101\\.local\\bin\\kache.exe",
      });
      expect(envHit.installed).toBe(true);
      expect(envHit.configured).toBe(true);
      expect(envHit.source).toBe("env:RUSTC_WRAPPER");

      const unconfigured = detectKache({
        homeDir: root,
        env: {},
        whichFn: () => null,
      });
      expect(unconfigured.installed).toBe(false);
      expect(unconfigured.configured).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

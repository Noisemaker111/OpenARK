import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { ENGINE_DIR } from "./repo-paths.ts";
import { checkPanelDistFreshness, PANEL_DIST_OUTPUTS } from "./panel-dist.ts";

function writeRel(root: string, rel: string, text: string) {
  const abs = join(root, rel);
  mkdirSync(dirname(abs), { recursive: true });
  writeFileSync(abs, text);
  return abs;
}

function withFixture(fn: (root: string) => void) {
  const root = mkdtempSync(join(tmpdir(), "ark-panel-dist-"));
  try {
    fn(root);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

function seedPanel(engineDir: string) {
  writeRel(engineDir, "crates/panel/web/src/App.tsx", "export const App = () => null;\n");
  writeRel(engineDir, "crates/panel/web/index.html", "<html></html>\n");
  writeRel(engineDir, "crates/panel/web/vite.config.ts", "export default {};\n");
  writeRel(engineDir, "crates/panel/web/tsconfig.json", "{}\n");
  writeRel(engineDir, "crates/panel/web/package.json", "{}\n");
  writeRel(engineDir, "crates/panel/web/bun.lock", "");
  writeRel(engineDir, "crates/panel/static/dist/index.html", "<html></html>\n");
  writeRel(engineDir, "crates/panel/static/dist/assets/app.js", "console.log(1);\n");
  writeRel(engineDir, "crates/panel/static/dist/assets/app.css", "body{}\n");
}

function git(cwd: string, args: string[]) {
  const r = spawnSync("git", args, { cwd, encoding: "utf8" });
  if (r.status !== 0) throw new Error(`git ${args.join(" ")} failed: ${r.stderr || r.stdout}`);
  return r.stdout.trim();
}

function initGitRepo(root: string) {
  git(root, ["init", "-q", "-b", "main"]);
  git(root, ["config", "user.name", "Test"]);
  git(root, ["config", "user.email", "test@example.com"]);
}

function commitAll(root: string, msg: string) {
  git(root, ["add", "-A"]);
  git(root, ["commit", "-q", "-m", msg]);
}

describe("checkPanelDistFreshness", () => {
  test("fails closed when any embedded dist output is missing or empty", () => {
    withFixture((root) => {
      seedPanel(root);
      rmSync(join(root, PANEL_DIST_OUTPUTS[1]));
      const r1 = checkPanelDistFreshness(root);
      expect(r1.ok).toBe(false);
      if (!r1.ok) {
        expect(r1.reason).toBe("missing");
        expect(r1.message).toContain("assets/app.js (missing)");
        expect(r1.message).toContain("openark vps web build");
      }

      writeRel(root, PANEL_DIST_OUTPUTS[1], "");
      const r2 = checkPanelDistFreshness(root);
      expect(r2.ok).toBe(false);
      if (!r2.ok) {
        expect(r2.reason).toBe("missing");
        expect(r2.message).toContain("assets/app.js (empty)");
      }
    });
  });

  test("falls back to mtime outside git repos", () => {
    withFixture((root) => {
      seedPanel(root);
      const t0 = new Date(Date.now() - 60_000);
      const t1 = new Date(Date.now());
      for (const rel of PANEL_DIST_OUTPUTS) utimesSync(join(root, rel), t0, t0);
      utimesSync(join(root, "crates/panel/web/src/App.tsx"), t1, t1);
      const stale = checkPanelDistFreshness(root);
      expect(stale.ok).toBe(false);
      if (!stale.ok) expect(stale.reason).toBe("stale-mtime");

      const t2 = new Date(Date.now() + 5_000);
      for (const rel of PANEL_DIST_OUTPUTS) utimesSync(join(root, rel), t2, t2);
      expect(checkPanelDistFreshness(root)).toEqual({ ok: true, mode: "mtime" });
    });
  });

  test("matching git commit passes even when web/src has newer checkout mtime than static/dist", () => {
    withFixture((root) => {
      const engine = join(root, "ark-render");
      seedPanel(engine);
      initGitRepo(root);
      commitAll(root, "initial panel + dist");

      // Simulate fresh git worktree checkout order: dist written before src.
      const older = new Date(Date.now() - 10_000);
      const newer = new Date(Date.now() + 10_000);
      for (const rel of PANEL_DIST_OUTPUTS) utimesSync(join(engine, rel), older, older);
      utimesSync(join(engine, "crates/panel/web/src/App.tsx"), newer, newer);

      expect(checkPanelDistFreshness(engine)).toEqual({ ok: true, mode: "git" });
    });
  });

  test("catches uncommitted web edits, untracked files, and re-edits after rebuild", () => {
    withFixture((root) => {
      const engine = join(root, "ark-render");
      seedPanel(engine);
      initGitRepo(root);
      commitAll(root, "initial panel + dist");

      // Dirty web edit with untouched dist.
      const appPath = writeRel(engine, "crates/panel/web/src/App.tsx", "export const App = () => 1;\n");
      const dirty1 = checkPanelDistFreshness(engine);
      expect(dirty1.ok).toBe(false);
      if (!dirty1.ok) {
        expect(dirty1.reason).toBe("dirty-unbuilt");
        expect(dirty1.message).toContain("crates/panel/web/src/App.tsx");
      }

      // Rebuild dist after the edit -> passes.
      const tEdit = new Date(Date.now());
      const tBuild = new Date(Date.now() + 10_000);
      const jsPath = writeRel(engine, "crates/panel/static/dist/assets/app.js", "console.log(2);\n");
      utimesSync(appPath, tEdit, tEdit);
      utimesSync(jsPath, tBuild, tBuild);
      expect(checkPanelDistFreshness(engine)).toEqual({ ok: true, mode: "git-dirty-built" });

      // Edit web source again after rebuilding -> fails.
      const tEdit2 = new Date(Date.now() + 20_000);
      utimesSync(appPath, tEdit2, tEdit2);
      const dirty2 = checkPanelDistFreshness(engine);
      expect(dirty2.ok).toBe(false);
      if (!dirty2.ok) expect(dirty2.reason).toBe("stale-dirty");

      // Restore App.tsx; an untracked file under web/src/ with untouched dist fails.
      git(root, ["checkout", "--", "ark-render/crates/panel/web/src/App.tsx", "ark-render/crates/panel/static/dist/assets/app.js"]);
      writeRel(engine, "crates/panel/web/src/NewView.tsx", "export const NewView = () => null;\n");
      const untracked = checkPanelDistFreshness(engine);
      expect(untracked.ok).toBe(false);
      if (!untracked.ok) expect(untracked.reason).toBe("dirty-unbuilt");
    });
  });

  test("catches committed web edits without dist update and passes after follow-up rebuild", () => {
    withFixture((root) => {
      const engine = join(root, "ark-render");
      seedPanel(engine);
      initGitRepo(root);
      commitAll(root, "initial panel + dist");

      writeRel(engine, "crates/panel/web/src/App.tsx", "export const App = () => 42;\n");
      commitAll(root, "web edit without rebuild");

      const stale = checkPanelDistFreshness(engine);
      expect(stale.ok).toBe(false);
      if (!stale.ok) {
        expect(stale.reason).toBe("stale-commit");
        expect(stale.message).toContain("web edit without rebuild");
        expect(stale.message).toContain("initial panel + dist");
      }

      // Uncommitted rebuild fixes it locally.
      writeRel(engine, "crates/panel/static/dist/assets/app.js", "console.log(42);\n");
      expect(checkPanelDistFreshness(engine)).toEqual({ ok: true, mode: "git-dirty-built" });

      // Follow-up commit passes cleanly.
      commitAll(root, "rebuild dist");
      expect(checkPanelDistFreshness(engine)).toEqual({ ok: true, mode: "git" });
    });
  });

  test("catches diverged merge where web and dist changed on separate branches without rebuild", () => {
    withFixture((root) => {
      const engine = join(root, "ark-render");
      seedPanel(engine);
      initGitRepo(root);
      commitAll(root, "base");

      git(root, ["checkout", "-q", "-b", "web-only"]);
      writeRel(engine, "crates/panel/web/src/App.tsx", "export const App = () => 7;\n");
      commitAll(root, "web change");

      git(root, ["checkout", "-q", "main"]);
      writeRel(engine, "crates/panel/static/dist/assets/app.css", "body{color:red}\n");
      commitAll(root, "dist only");

      git(root, ["merge", "--no-ff", "--no-edit", "web-only"]);
      const merged = checkPanelDistFreshness(engine);
      expect(merged.ok).toBe(false);
      if (!merged.ok) expect(merged.reason).toBe("stale-commit");
    });
  });

  test("live repo passes freshness check", () => {
    const res = checkPanelDistFreshness(ENGINE_DIR);
    expect(res).toEqual({ ok: true, mode: "git" });
  });
});

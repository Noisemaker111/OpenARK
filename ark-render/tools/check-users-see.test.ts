import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import {
  checkCommits,
  isUserVisiblePath,
  parseCommitLog,
  readCommits,
  USER_VISIBLE_PATHS,
} from "./check-users-see.ts";
import { ENGINE_DIR, REPO_ROOT } from "./lib/repo-paths.ts";
import { splitAuditOutput } from "./ram-audit.ts";

const rec = (sha: string, msg: string, files: string[]) => `\x1e${sha}\x1f${msg}\n\x1f\n\n${files.join("\n")}\n`;

/** Real `git -C ark-render ls-files --full-name` paths from this checkout (works in shallow clones too). */
function gitRepoPaths(args: string[]): string[] {
  const r = spawnSync("git", ["-C", ENGINE_DIR, "ls-files", "--full-name", "--", ...args], { encoding: "utf8" });
  expect(r.status).toBe(0);
  return r.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
}

/** Real `git -C ark-render log --no-renames --name-only --format=%x1e%H%x1f%B%x1f` output captured from commit f44126f (modsync) + 27b08d2 (panel/web). */
const REAL_PANEL_WEB_LOG = rec(
  "27b08d29e510c53aee81e2a1df6c57d94fd63eb0",
  "Bring GitHub main up to date with the installer/ lineage and fix app versioning (#4)",
  [
    "ark-render/crates/panel/web/src/views/PerformanceView.tsx",
    "ark-render/tools/vps/ship.ts",
  ],
);

const REAL_MODSYNC_LOG = rec(
  "f44126fb1d2815448e1cea95cd6b3ff80e3ba682",
  "Stage 65: rig joins spawn in-world instead of sitting on character_creation; mod progress reports SteamCMD bytes (#89)",
  [
    "ark-render/crates/ark-render/src/modsync.rs",
    "ark-render/crates/ark-render/src/modsync/anon.rs",
    "tools/accept/scenarios.test.ts",
    "tools/accept/scenarios.ts",
  ],
);

describe("users-see batched check", () => {
  test("every configured user-visible path exists at REPO_ROOT (catches layout drift or renamed modules)", () => {
    expect(USER_VISIBLE_PATHS.length).toBeGreaterThan(0);
    for (const p of USER_VISIBLE_PATHS) {
      expect(existsSync(join(REPO_ROOT, p))).toBe(true);
    }
  });

  test("parseCommitLog + checkCommits flags real monorepo git log output for panel/web and modsync", () => {
    const parsed = parseCommitLog(REAL_PANEL_WEB_LOG + REAL_MODSYNC_LOG);
    expect(parsed).toHaveLength(2);
    expect(parsed[0].files).toContain("ark-render/crates/panel/web/src/views/PerformanceView.tsx");
    expect(parsed[1].files).toContain("ark-render/crates/ark-render/src/modsync/anon.rs");

    const refusals = checkCommits(parsed);
    expect(refusals).toHaveLength(2);
    expect(refusals[0]).toContain("REFUSED: commit 27b08d29");
    expect(refusals[0]).toContain("ark-render/crates/panel/web/src/views/PerformanceView.tsx");
    expect(refusals[1]).toContain("REFUSED: commit f44126fb");
    expect(refusals[1]).toContain("ark-render/crates/ark-render/src/modsync.rs");
  });

  test("checkCommits matches real git ls-files paths from this checkout and honors Users see + cover lines", () => {
    const uiFiles = gitRepoPaths([
      "crates/panel/web/src/views/PerformanceView.tsx",
      "crates/panel/static/settings.json",
      "crates/panel/src/config.rs",
      "crates/livemods/src/spawns/mod.rs",
      "crates/livemods/src/live_settings/mod.rs",
      "crates/ark-render/src/join_overlay.rs",
      "crates/ark-render/src/modsync/anon.rs",
    ]);
    expect(uiFiles).toHaveLength(7);
    for (const f of uiFiles) expect(isUserVisiblePath(f)).toBe(true);

    const bare = { sha: "1234567890abcdef", message: "tweak", files: [uiFiles[0]] };
    expect(checkCommits([bare])).toHaveLength(1);
    expect(checkCommits([bare])[0]).toContain('REFUSED: commit 12345678 ("tweak")');
    expect(checkCommits([{ ...bare, message: "tweak\n\nUsers see: a bigger map button" }])).toEqual([]);
    const cover = {
      sha: "f".repeat(40),
      message: "docs\n\nUsers see (1234567): a bigger map button",
      files: ["README.md"],
    };
    expect(checkCommits([cover, bare])).toEqual([]);
    const nonUi = gitRepoPaths(["tools/vps/ship.ts"]);
    expect(checkCommits([{ sha: "c".repeat(40), message: "tools only", files: nonUi }])).toEqual([]);
  });

  test("readCommits reads HEAD with one git call and rejects a bad range", () => {
    const head = readCommits({ commit: "HEAD" });
    expect(head.ok).toBe(true);
    if (head.ok) expect(head.commits).toHaveLength(1);
    expect(readCommits({ range: "no-such-ref..HEAD" }).ok).toBe(false);
  });
});

describe("ram-audit one-round-trip output", () => {
  test("splitAuditOutput separates the report from the saved JSON", () => {
    expect(splitAuditOutput("report\n===RAM_AUDIT_JSON===\n{\"a\":1}\n")).toEqual({ report: "report\n", json: '{"a":1}\n' });
    expect(splitAuditOutput("report only\n")).toEqual({ report: "report only\n", json: null });
  });
});

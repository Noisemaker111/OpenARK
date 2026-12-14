import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { ENGINE_DIR, REPO_ROOT } from "../lib/repo-paths.ts";
import { CLIENT_PATHS, planShip } from "./ship.ts";

const HEAD = "768b2cb000000000000000000000000000000000";
const LIVE = "f44126f000000000000000000000000000000000";

/** Captured verbatim from `git diff --name-only f44126f..768b2cb` in this repo (touched ark-render + ark-stream). */
const REAL_DIFF_CLIENT_CHANGE = [
  "STATE.md",
  "ark-render/crates/ark-render/src/lib.rs",
  "ark-render/crates/ark-render/src/loadfix/mod.rs",
  "ark-render/crates/ark-stream/src/origin/read_handle.rs",
  "tools/accept/jon.ts",
  "tools/check.ts",
  "tools/merge-baseline.test.ts",
  "tools/openark-ready.test.ts",
  "tools/openark.test.ts",
];

/** Captured verbatim from `git diff --name-only 49feb51~1..49feb51` (helpers/ark-contracts + games/evolved/arkpdb + server crates). */
const REAL_DIFF_SHARED_DEPS = [
  "README.md",
  "ark-render/crates/livemods/src/handover.rs",
  "ark-render/crates/panel/src/handover/mod.rs",
  "games/evolved/ark-server-abi/src/lib.rs",
  "games/evolved/arkpdb/src/bindings.rs",
  "helpers/ark-contracts/src/handover.rs",
];

/** Captured verbatim from `git diff --name-only e05c916..34c2045` (tools-only change, zero client files). */
const REAL_DIFF_NON_CLIENT = [
  "tools/openark.ts",
  "tools/sim/sim.test.ts",
  "tools/sim/sim.ts",
  "tools/sim/supply-crates.ts",
  "tools/sim/taming.ts",
  "tools/sim/uasset-props.ts",
];

describe("vps/ship monorepo client path detection", () => {
  test("every derived CLIENT_PATHS entry exists under REPO_ROOT and includes transitive client deps", () => {
    expect(CLIENT_PATHS.length).toBeGreaterThan(0);
    for (const p of CLIENT_PATHS) {
      expect(p.startsWith("..")).toBe(false);
      expect(p.endsWith("/")).toBe(true);
      expect(existsSync(join(REPO_ROOT, p))).toBe(true);
    }
    expect(CLIENT_PATHS).toContain("ark-render/crates/ark-render/");
    expect(CLIENT_PATHS).toContain("ark-render/crates/ark-loader/");
    expect(CLIENT_PATHS).toContain("ark-render/crates/ark-stream/");
    expect(CLIENT_PATHS).toContain("helpers/ark-contracts/");
    expect(CLIENT_PATHS).toContain("games/evolved/arkpdb/");
  });

  test("planShip detects client files from real git diff --name-only f44126f..768b2cb output", () => {
    const plan = planShip({
      headSha: HEAD,
      liveSha: LIVE,
      clientSha: LIVE.slice(0, 12),
      changedSinceClient: REAL_DIFF_CLIENT_CHANGE,
      skipClient: false,
    });
    expect(plan.deploy).toBe(true);
    expect(plan.buildClient).toBe(true);
    expect(plan.clientFiles).toEqual([
      "ark-render/crates/ark-render/src/lib.rs",
      "ark-render/crates/ark-render/src/loadfix/mod.rs",
      "ark-render/crates/ark-stream/src/origin/read_handle.rs",
    ]);
    expect(plan.why.join("\n")).toContain("3 client file(s) changed");
  });

  test("planShip detects shared helper and arkpdb changes from real git diff output and ignores server/tools-only diffs", () => {
    const shared = planShip({
      headSha: HEAD,
      liveSha: HEAD,
      clientSha: LIVE.slice(0, 12),
      changedSinceClient: REAL_DIFF_SHARED_DEPS,
      skipClient: false,
    });
    expect(shared.buildClient).toBe(true);
    expect(shared.clientFiles).toEqual([
      "games/evolved/arkpdb/src/bindings.rs",
      "helpers/ark-contracts/src/handover.rs",
    ]);

    const toolsOnly = planShip({
      headSha: HEAD,
      liveSha: HEAD,
      clientSha: LIVE.slice(0, 12),
      changedSinceClient: REAL_DIFF_NON_CLIENT,
      skipClient: false,
    });
    expect(toolsOnly.buildClient).toBe(false);
    expect(toolsOnly.clientFiles).toEqual([]);
  });

  test("planShip matches live git ls-files --full-name output from this checkout", () => {
    const r = spawnSync(
      "git",
      ["-C", ENGINE_DIR, "ls-files", "--full-name", "--", "crates/ark-render/src/lib.rs", "../helpers/ark-contracts/src/lib.rs"],
      { encoding: "utf8" },
    );
    expect(r.status).toBe(0);
    const realFiles = r.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    expect(realFiles).toHaveLength(2);
    const plan = planShip({
      headSha: HEAD,
      liveSha: HEAD,
      clientSha: LIVE.slice(0, 12),
      changedSinceClient: realFiles,
      skipClient: false,
    });
    expect(plan.buildClient).toBe(true);
    expect(plan.clientFiles).toEqual(realFiles);
  });
});

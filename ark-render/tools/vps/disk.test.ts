// Offline tests for the VPS disk guard (`tools/vps/disk.ts`) and its syncPrelude wiring.
import { describe, expect, test } from "bun:test";
import { syncPrelude, WORKSPACE_IDLE_HOURS } from "./build.ts";
import {
  BUILD_LOCK_TIMEOUT_S,
  DISK_STATUS_SCRIPT,
  formatDiskLine,
  KEEP_RELEASES,
  KEEP_WORKSPACES,
  MAX_WORKTREE_WORKSPACES,
  MIN_FREE_GB,
  MIN_FREE_KB,
  parseDiskSnapshot,
  pruneWorkspacesScript,
} from "./disk.ts";

describe("VPS disk guard (vps/disk.ts)", () => {
  test("syncPrelude never copies the main target/ and guards disk (lock, floor, LRU prune)", () => {
    expect(WORKSPACE_IDLE_HOURS).toBe(4);
    expect(MIN_FREE_GB).toBe(40);
    expect(MIN_FREE_KB).toBe(40 * 1024 * 1024);
    expect(MAX_WORKTREE_WORKSPACES).toBeLessThanOrEqual(12);
    expect(BUILD_LOCK_TIMEOUT_S).toBeGreaterThan(0);
    expect(KEEP_WORKSPACES).toEqual(["/srv/ark/dev-build", "/srv/ark/dev-build-dll", "/srv/ark/dev-build-live"]);
    for (const ws of ["/srv/ark/dev-build-wt-12345678", "/srv/ark/dev-build-wt-12345678-dll"]) {
      const pre = syncPrelude(ws, ["crates/arkfix"], "vps");
      // No per-worktree `cp -a` of the main target: that cost ~5 GB per agent (Dec 13 disk-full).
      expect(pre).not.toMatch(/cp -a .*\/target/);
      expect(pre).not.toContain("seeded from");
      // Build lock held for the whole remote script; other builders queue on it.
      expect(pre).toContain('exec 9>"$WS/.build.lock"');
      expect(pre).toContain(`flock -w ${BUILD_LOCK_TIMEOUT_S} 9`);
      // Free-space floor: prune, then refuse below it.
      expect(pre).toContain(`DG_FLOOR_KB=${MIN_FREE_KB}`);
      expect(pre).toContain("REFUSED:");
      expect(pre).toContain("pruned workspace");
      // LRU cap and idle prune run on every build.
      expect(pre).toContain(`over workspace cap ${MAX_WORKTREE_WORKSPACES}`);
      expect(pre).toContain("idle ${dg_age_min}m");
      // Main workspaces are never pruned by the guard.
      for (const keep of KEEP_WORKSPACES) expect(pre).toContain(`'${keep}'`);
    }
  });

  test("parseDiskSnapshot reads the DISK line and formatDiskLine shows free vs floor", () => {
    const s = parseDiskSnapshot("noise\nDISK free_bytes=54909132390 total_bytes=424245108736 workspaces=9 workspace_bytes=24000000000 releases_bytes=2900000000\n");
    expect(s).toEqual({ freeBytes: 54909132390, totalBytes: 424245108736, workspaces: 9, workspaceBytes: 24000000000, releasesBytes: 2900000000 });
    expect(formatDiskLine(s!)).toContain("51.1 GiB free");
    expect(formatDiskLine(s!)).toContain("(floor 40 GiB)");
    expect(formatDiskLine(s!)).toContain("9 workspaces");
    expect(formatDiskLine({ freeBytes: 10 * 1024 ** 3, totalBytes: 395 * 1024 ** 3, workspaces: 0, workspaceBytes: 0, releasesBytes: 0 })).toContain("BELOW FLOOR");
    expect(parseDiskSnapshot("no disk line here")).toBeNull();
  });

  test("disk status script and release prune protect live.json/prev/current references", () => {
    expect(DISK_STATUS_SCRIPT).toContain("DISK free_bytes=");
    expect(DISK_STATUS_SCRIPT).toContain("/srv/ark/releases");
    expect(DISK_STATUS_SCRIPT).toContain("/srv/ark/dev-build-wt-*");
    const prune = pruneWorkspacesScript({ pattern: "/srv/ark/dev-build-wt-*", keep: [], idleMinutes: 240, dryRun: false, releases: true });
    // Referenced releases (live + previous + current.json) are never pruned.
    expect(prune).toContain('"$dg_root/live.json" "$dg_root/prev.json" "$dg_root/current.json"');
    expect(prune).toContain(`[ "$dg_i" -le ${KEEP_RELEASES} ] && continue`);
    // A workspace with a running build (held lock / cwd inside) is kept.
    expect(prune).toContain("flock -n");
    expect(prune).toContain("dg_ws_in_use");
    for (const keep of KEEP_WORKSPACES) expect(prune).toContain(`'${keep}'`);
    const noRel = pruneWorkspacesScript({ pattern: "/srv/ark/dev-build-wt-*", keep: [], idleMinutes: 240, dryRun: true, releases: false });
    expect(noRel).not.toContain("dg_prune_releases\n");
  });
});

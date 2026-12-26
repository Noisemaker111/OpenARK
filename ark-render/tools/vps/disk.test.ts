// Offline tests for the VPS disk guard (`tools/vps/disk.ts`) and its syncPrelude wiring.
import { describe, expect, test } from "bun:test";
import { DISK_STATUS_SCRIPT, formatDiskLine, KEEP_RELEASES, KEEP_WORKSPACES, parseDiskSnapshot, pruneWorkspacesScript } from "./disk.ts";

describe("VPS disk guard (vps/disk.ts)", () => {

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

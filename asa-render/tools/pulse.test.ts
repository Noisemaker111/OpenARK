// pulse.test.ts — Offline unit tests for tools/pulse.ts parsers and plain/JSON formatting.
import { describe, expect, test } from "bun:test";
import {
  formatPlainReport,
  parseAcfManifest,
  parseBenchHistory,
  parseComputeStatus,
  parseGitPorcelainV2,
  parseTasklistCsv,
  type PulseReport,
} from "./pulse";

describe("pulse parsers", () => {
  test("parseGitPorcelainV2 extracts branch, 7-char HEAD sha, and dirty count", () => {
    const sample = [
      "# branch.oid affe09d1234567890abcdef1234567890abcdef1",
      "# branch.head main",
      "# branch.upstream origin/main",
      "1 .M N... 100644 100644 100644 abc def tools/check.ts",
      "? tools/pulse.ts",
    ].join("\n");
    const r = parseGitPorcelainV2(sample, "asa-render", "C:\\asa");
    expect(r.branch).toBe("main");
    expect(r.head).toBe("affe09d");
    expect(r.dirtyCount).toBe(2);
  });
  test("parseAcfManifest extracts StateFlags, buildid, SizeOnDisk, AutoUpdateBehavior", () => {
    const sample = `"AppState"
{
\t"appid"\t\t"2399830"
\t"StateFlags"\t\t"4"
\t"SizeOnDisk"\t\t"27318326990"
\t"buildid"\t\t"26821536"
\t"AutoUpdateBehavior"\t\t"1"
}`;
    const m = parseAcfManifest(sample, "C:\\Steam\\appmanifest_2399830.acf");
    expect(m.exists).toBe(true);
    expect(m.stateFlags).toBe("4");
    expect(m.stateLabel).toBe("FullyInstalled");
    expect(m.buildId).toBe("26821536");
    expect(m.sizeOnDiskGb).toBe(25.44);
    expect(m.autoUpdateBehavior).toBe("1");
  });

  test("parseBenchHistory picks the latest run and aggregates boot/steady/saveworld", () => {
    const jsonl = [
      JSON.stringify({ run: "old-run", stage: "TheIsland_WP:boot", ms: 40000, peak_mb: 2500 }),
      JSON.stringify({ run: "new-run", stage: "TheIsland_WP:boot", ms: 25058, peak_mb: 1563 }),
      JSON.stringify({
        run: "new-run",
        stage: "TheIsland_WP:steady_15s",
        ms: 15000,
        items: 99,
        cpu_s: 0.86,
        peak_mb: 1580,
      }),
      JSON.stringify({
        run: "new-run",
        stage: "TheIsland_WP:saveworld",
        ms: 85,
        bytes_out: 45039616,
        peak_mb: 1563,
      }),
    ].join("\n");

    const b = parseBenchHistory(jsonl);
    expect(b).not.toBeNull();
    expect(b!.run).toBe("new-run");
    expect(b!.map).toBe("TheIsland_WP");
    expect(b!.bootMs).toBe(25058);
    expect(b!.peakMb).toBe(1580);
    expect(b!.saveWorldMs).toBe(85);
    expect(b!.saveWorldMb).toBe(43);
    expect(b!.steadyCpuS).toBe(0.86);
    expect(b!.steadyTicks).toBe(99);
  });

  test("parseTasklistCsv filters only ArkAscended* and ShooterGame* processes", () => {
    const csv = [
      `"svchost.exe","412","Services","0","12,340 K"`,
      `"ArkAscendedServer.exe","19044","Console","1","820,000 K"`,
      `"ShooterGame.exe","8812","Console","1","4,100,000 K"`,
      `"chrome.exe","9910","Console","1","250,000 K"`,
    ].join("\r\n");

    const procs = parseTasklistCsv(csv);
    expect(procs).toEqual([
      { name: "ShooterGame.exe", pid: 8812, mem: "4,100,000 K" },
      { name: "ArkAscendedServer.exe", pid: 19044, mem: "820,000 K" },
    ]);
  });

  test("parseComputeStatus extracts PC line, GCP credit/burn, and VMs", () => {
    const sample = [
      "PC (jons-pc): idle | NVIDIA GeForce RTX 3070: 33% GPU, 7.4/8.0 GB VRAM, 45C | RAM 27.4/63.9 GB free | C: 251.6 GB free",
      "  GCP noisemaker-compute: $149.89 of $152.92 credit left ($144.89 above the $5 floor) | burning $0.00/h",
      "    from the Dec 8, 11:33 PM read",
      "    VMs: none",
    ].join("\n");

    const c = parseComputeStatus(sample);
    expect(c.ok).toBe(true);
    expect(c.pcLine).toContain("RTX 3070");
    expect(c.gcpLine).toContain("$149.89");
    expect(c.gcpVms).toBe("VMs: none");
  });

  test("formatPlainReport renders compact multi-line snapshot", () => {
    const r: PulseReport = {
      timestamp: "2026-12-09T05:00:00.000Z",
      elapsedMs: 812,
      repos: [
        { name: "asa-render", path: "C:\\asa", exists: true, branch: "main", head: "affe09d", dirtyCount: 0 },
        { name: "ark-render", path: "C:\\ark", exists: true, branch: "main", head: "1234abc", dirtyCount: 2 },
      ],
      steamClient: {
        dir: "C:\\Steam\\ASA",
        exists: true,
        sizeBytes: 27_400_000_000,
        sizeGb: 25.52,
        fileCount: 193,
        manifest: {
          path: "C:\\Steam\\appmanifest_2399830.acf",
          exists: true,
          stateFlags: "4",
          stateLabel: "FullyInstalled",
          buildId: "26821536",
          sizeOnDiskGb: 25.44,
          autoUpdateBehavior: "1",
        },
      },
      latestBench: {
        run: "2026-12-09T04-23-12-683Z",
        map: "TheIsland_WP",
        bootMs: 25058,
        peakMb: 1563,
        saveWorldMs: 85,
        saveWorldMb: 43,
        steadyCpuS: 0.86,
        steadyTicks: 99,
      },
      processes: { count: 0, items: [] },
      compute: {
        ok: true,
        pcLine: "PC (jons-pc): idle | RTX 3070",
        gcpLine: "GCP noisemaker-compute: $149.89 left | burning $0.00/h",
        gcpVms: "VMs: none",
      },
    };
    const out = formatPlainReport(r);
    expect(out).toContain("asa-render main@affe09d (clean)");
    expect(out).toContain("ark-render main@1234abc (2 dirty)");
    expect(out).toContain("25.52 GB (193 files)");
    expect(out).toContain("boot=25058ms peak=1563MB save=85ms");
    expect(out).toContain("0 stray");
  });
});

import { describe, expect, test } from "bun:test";
import { parseDiagDelta } from "./bench-client.ts";

const line = (o: object) => JSON.stringify(o);

describe("parseDiagDelta", () => {
  test("aggregates load shares, heartbeat medians and hitches from one run delta", () => {
    const text = [
      line({ kind: "load_profile", label: "load_map:/Game/Maps/TheIslandSubMaps/TheIsland", dur_ms: 10000, gt_samples: 1000, top_gt: ["FWindowsPlatformFile::OpenRead (40%)", "0x22db200 (10%)", "Other (5%)"] }),
      line({ kind: "load_profile", label: "browse:+load_map:/Game/Maps/MainMenu", dur_ms: 500, gt_samples: 100, top_gt: ["FWindowsPlatformFile::OpenRead (99%)"] }),
      line({ kind: "load_profile", label: "browse:+load_map:/game/maps/theislandsubmaps/theisland+load_game_mods", dur_ms: 2000, gt_samples: 400, top_gt: ["FWindowsPlatformFile::OpenRead (25%)", "FindPackageFileWithoutExtension (10%)"] }),
      line({ kind: "heartbeat", in_body: true, loading: false, gt_ms: 7, rt_ms: 3, gpu_ms: 16, ram_ws_bytes: 5 * 1048576 }),
      line({ kind: "heartbeat", in_body: true, loading: false, gt_ms: 9, rt_ms: 5, gpu_ms: 18, ram_mb: 6000 }),
      line({ kind: "heartbeat", in_body: false, loading: false, gt_ms: 999, gpu_ms: 999 }),
      line({ kind: "hitch", frame_ms: 250 }),
      line({ kind: "hitch", frame_ms: 40 }),
      line({ kind: "stream_stats", l2_bytes: 12345 }),
      "not json",
    ].join("\n");
    const d = parseDiagDelta(text, "TheIsland");
    expect(d.loadMs).toBe(12000);
    expect(d.findPackageSharePct).toBeCloseTo(10); // (1000*10% + 400*10%) / 1400
    expect(d.openReadSharePct).toBeCloseTo(35.71, 1); // (1000*40% + 400*25%) / 1400
    expect(d.gtMsMedian).toBe(9); // upper median of [7, 9]
    expect(d.gpuMsMedian).toBe(18);
    expect(d.ramMedianMiB).toBe(6000); // upper median of [5, 6000]
    expect(d.hitches).toBe(2);
    expect(d.maxFrameMs).toBe(250);
    expect(d.l2Bytes).toBe(12345);
  });

  test("empty delta yields zeroes and nulls, not NaN", () => {
    const d = parseDiagDelta("", "TheIsland");
    expect(d.loadMs).toBe(0);
    expect(d.findPackageSharePct).toBeNull();
    expect(d.gtMsMedian).toBeNull();
    expect(d.hitches).toBe(0);
  });
});

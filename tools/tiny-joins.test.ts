import { describe, expect, test } from "bun:test";
import { MAPS, milestonesOf, ruleBreaks, sessionNumbers, tableMd, type Row } from "./tiny-joins.ts";

const ev = (o: Record<string, unknown>) => JSON.stringify(o);

describe("tiny-joins", () => {
  test("every ASE map the brief names is measured", () => {
    expect(Object.keys(MAPS).sort()).toEqual(
      ["Aberration", "CrystalIsles", "Extinction", "Fjordur", "Gen2", "Genesis", "LostIsland", "Ragnarok", "ScorchedEarth", "TheCenter", "TheIsland", "Valguero"],
    );
  });

  test("reads the newest session's Steam bytes at menu and world", () => {
    const text = [
      ev({ kind: "stream_connected" }),
      ev({ kind: "stream_stats", milestone: "main_menu", map: "MainMenu", chunk_net_bytes: 9, raw_served_bytes: 1, wire_fetched_bytes: 1, t_ms: 1 }),
      ev({ kind: "stream_connected" }),
      "not json",
      ev({ kind: "stream_stats", milestone: "main_menu", map: "MainMenu", chunk_net_bytes: 500, raw_served_bytes: 400, wire_fetched_bytes: 300, t_ms: 10_000 }),
      ev({ kind: "stream_stats", milestone: "world_spawn", map: "TheIsland", chunk_net_bytes: 4_000, raw_served_bytes: 12_000, wire_fetched_bytes: 3_000, t_ms: 70_000, mirror_bytes_written: 11_000, mirror_blocks_served: 5 }),
    ].join("\n");
    expect(sessionNumbers(milestonesOf(text))).toEqual({ menuNet: 500, worldNet: 4_000, gameReadToWorld: 12_000, joinSeconds: 60, written: 11_000, servedFromParts: 5 });
  });

  test("a session that never spawned has no world numbers", () => {
    const text = ev({ kind: "stream_stats", milestone: "main_menu", map: "MainMenu", raw_served_bytes: 1, wire_fetched_bytes: 7, t_ms: 1 });
    expect(sessionNumbers(milestonesOf(text))).toEqual({ menuNet: 7, worldNet: null, gameReadToWorld: null, joinSeconds: null, written: null, servedFromParts: null });
  });

  test("table shows GB and the error", () => {
    const md = tableMd([
      { map: "TheIsland", menuNet: 5e8, worldNet: 4.2e9, gameReadToWorld: 12e9, joinSeconds: 60, diskAfter: 13e9, duplicateAfter: 0, rejoinNet: 0, diskAfterRejoin: 13e9, coldJoins: 2, rejoinJoins: 1 },
      { map: "Fjordur", menuNet: null, worldNet: null, gameReadToWorld: null, joinSeconds: null, diskAfter: null, duplicateAfter: null, rejoinNet: null, diskAfterRejoin: null, error: "testmap failed" },
    ]);
    expect(md).toContain("| TheIsland | 0.50 | 4.20 | 12.00 | 13.00 | 0.00 | 0.00 | 13.00 | 60 | 2, 1 |");
    expect(md).toContain("| Fjordur | - | - | - | - | - | - | - | - | -, - | testmap failed");
  });

  test("the rule: re-join fetches nothing, packed cache empty, nothing twice", () => {
    const ok: Row = { map: "TheIsland", menuNet: 1, worldNet: 2, gameReadToWorld: 3, joinSeconds: 4, diskAfter: 5, duplicateAfter: 0, rejoinNet: 0, diskAfterRejoin: 5, packedAfter: 0 };
    expect(ruleBreaks(ok)).toEqual([]);
    expect(ruleBreaks({ ...ok, rejoinNet: 1234 })).toEqual(["TheIsland: the re-join fetched 1234 bytes from Steam (want 0: every loaded block is on disk)"]);
    expect(ruleBreaks({ ...ok, packedAfter: 9, duplicateAfter: 8 })).toHaveLength(2);
    expect(ruleBreaks({ ...ok, worldNet: null, rejoinNet: null })).toHaveLength(2);
  });
});

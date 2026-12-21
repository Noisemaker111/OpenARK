import { describe, expect, test } from "bun:test";
import { formatSwapReadout, parseGateLogSwaps, parseSwapJsonl, renderSwapReadoutHtml, summarizeSwaps, type SwapRecord } from "./swap-readout.ts";

const mk = (over: Partial<SwapRecord> = {}): SwapRecord => ({
  ts: "2026-12-21T23:00:00Z",
  ts_unix: 1000,
  actor: "train",
  map: "TheIsland",
  source: "live",
  mode: "hotswap",
  from_arkfix: "aaa",
  to_arkfix: "bbb",
  from_livemods: "ccc",
  to_livemods: "ddd",
  duration_ms: 480,
  players_before: 2,
  players_after: 2,
  drops: 0,
  worst_gap_ms: 42.0,
  errors: [],
  fell_back: false,
  rolled_back: false,
  ok: true,
  detail: "ok",
  ...over,
});

describe("live-swap readout (ask 75)", () => {
  test("says not enough swaps yet below 5 live swaps with players or with missing metrics", () => {
    const s = summarizeSwaps([mk(), mk()]);
    expect(s.verdict).toBe("not_enough_swaps");
    expect(s.verdictText).toContain("not enough swaps yet");
    expect(formatSwapReadout(s, [mk()])).toContain("not enough swaps yet");
  });

  test("returns KEEP when pre-committed limits pass across >= 5 live swaps with players", () => {
    const rows = [mk({ duration_ms: 300, worst_gap_ms: 38 }), mk({ duration_ms: 400 }), mk({ duration_ms: 500 }), mk({ duration_ms: 600 }), mk({ duration_ms: 700, worst_gap_ms: 65 })];
    const s = summarizeSwaps(rows);
    expect(s.verdict).toBe("keep");
    expect(s.medianDurationMs).toBe(500);
    expect(s.maxWorstGapMs).toBe(65);
    expect(s.totalDrops).toBe(0);
    expect(renderSwapReadoutHtml(s, rows)).toContain("KEEP: hot-swap beats full restart");
  });

  test("returns FIX OR SWITCH when drops, lag spikes, rollbacks or fallbacks breach limits", () => {
    expect(summarizeSwaps([mk({ drops: 1 }), mk(), mk(), mk(), mk()]).verdict).toBe("fix_or_switch");
    expect(summarizeSwaps([mk({ worst_gap_ms: 145 }), mk(), mk(), mk(), mk()]).verdict).toBe("fix_or_switch");
    expect(summarizeSwaps([mk({ rolled_back: true, ok: false }), mk(), mk(), mk(), mk()]).verdict).toBe("fix_or_switch");
    expect(summarizeSwaps([mk({ fell_back: true }), mk(), mk(), mk(), mk()]).verdict).toBe("fix_or_switch");
    expect(summarizeSwaps([mk({ duration_ms: 6500 }), mk({ duration_ms: 6500 }), mk({ duration_ms: 6500 }), mk(), mk()]).verdict).toBe("fix_or_switch");
  });

  test("historical gate log rows stay honest: unrecorded metrics are null, never fabricated", () => {
    const sample = [
      "20261221-184903  land:a7dc7f33a6 TheIsland      6e77901a1e97 canary_ok              promote arkfix /srv/ark/libarkfix.so (empty map)",
      "20261221-030648  ark          TheIsland      a9623e0c4d9a applied                seamless handover (cpp->cpp) (players 1 | out Some(23305) ms)",
    ].join("\n");
    const rows = parseGateLogSwaps(sample);
    expect(rows.length).toBe(2);
    expect(rows[0]!.mode).toBe("hotswap");
    expect(rows[0]!.players_before).toBe(0);
    expect(rows[0]!.players_after).toBeNull();
    expect(rows[0]!.worst_gap_ms).toBeNull();
    expect(rows[0]!.drops).toBeNull();
    expect(rows[1]!.mode).toBe("handover");
    expect(rows[1]!.duration_ms).toBe(23305);
    expect(rows[1]!.fell_back).toBe(true);
    const s = summarizeSwaps(rows);
    expect(s.verdict).toBe("not_enough_swaps");
  });

  test("parses swap-log JSONL skipping bad lines", () => {
    const raw = `${JSON.stringify(mk())}\nnot-json\n`;
    expect(parseSwapJsonl(raw).length).toBe(1);
  });
});

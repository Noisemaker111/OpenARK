// tiny-stages.ts — analytic per-map Tiny Streaming stage model.
//
// Independent cold start per map: every map replays the same five stages
// from an empty cache (no sharing across maps, no tour/eviction replay):
//   cold menu -> arrival (16%) -> look around (+5% = 21% cumulative)
//   -> flight to 60% -> remaining to 100% of the distinct footprint.
// Each distinct footprint byte is downloaded at most once across the
// stages; this is a staged first-fetch model, not an all-gameplay model.
//
// Exclusions, by design:
// - The Tiny core install is excluded from every byte field: its wire
//   bytes are unknown (ASSUMPTIONS.tinyCoreBytes is on-disk bytes, not a
//   wire measurement). downloadBytes/totalBytes count only the menu +
//   footprint wire fetched by the stages below.
// - diskBytes is L2 ring occupancy only (bounded by the cacheMiB cap):
//   it excludes the core install and L1 RAM, which are not on the L2 ring.
//
// Timing: each row is one stage at one nominal link speed (mbps, from
// SLOW_LINK_MBPS); seconds is that stage's incremental wire transfer at
// ASSUMPTIONS.efficiency. requiredMbps is the nominal link speed that
// fits the stage's illustrative windowSeconds at the same efficiency.
import type { MapFootprint } from "./stream-simulation.ts";

export type Stage = {
  map: string;
  stage: string;
  downloadBytes: number;
  totalBytes: number;
  diskBytes: number;
  seconds: number;
  mbps: number;
  requiredMbps: number;
  windowSeconds: number;
  source: string;
};

const MIB = 1024 * 1024;

/** Slow nominal link speeds (Mbps) reported per stage. */
export const SLOW_LINK_MBPS = [1, 3, 5, 10, 25, 50, 100, 300, 1000] as const;

/** Illustrative per-stage windows (seconds), aligned with STAGE_DEFS order. */
export const STAGE_WINDOWS_SECONDS = [60, 120, 60, 600, 1800] as const;

// After quitting at this stage, RAM is empty. An unchanged catalog and no
// intervening play are assumed. A FIFO scan of equal-sized distinct blocks
// larger than the ring can displace every remaining block before its turn.
// Reading retained blocks first instead gives the lower bound below.
export function replay(totalBytes: number, cacheMiB: number | null) {
  const retainedBytes = cacheMiB === null ? totalBytes : Math.min(totalBytes, cacheMiB * MIB);
  const minimumDownloadBytes = totalBytes - retainedBytes;
  return {
    cacheMiB, retainedBytes, minimumDownloadBytes,
    sameOrderDownloadBytes: minimumDownloadBytes > 0 ? totalBytes : 0,
    diskBytes: ASSUMPTIONS.tinyCoreBytes + retainedBytes,
  };
}

import { ASSUMPTIONS } from "./tiny-assumptions";
const { wireRatio: WIRE_RATIO, efficiency: EFFICIENCY, startupWorkingSetMiB: STARTUP_WORKING_SET_MIB,
  travelFraction: TRAVEL_FRACTION, baseFraction: BASE_FRACTION } = ASSUMPTIONS;

/** Cumulative footprint fractions per stage (menu fetches no footprint). */
const STAGE_DEFS = [
  { stage: "cold menu", windowSeconds: STAGE_WINDOWS_SECONDS[0], cumulativeFraction: 0 },
  { stage: "arrival", windowSeconds: STAGE_WINDOWS_SECONDS[1], cumulativeFraction: TRAVEL_FRACTION },
  { stage: "look around", windowSeconds: STAGE_WINDOWS_SECONDS[2], cumulativeFraction: TRAVEL_FRACTION + BASE_FRACTION },
  { stage: "flight to 60%", windowSeconds: STAGE_WINDOWS_SECONDS[3], cumulativeFraction: 0.6 },
  { stage: "remaining to 100%", windowSeconds: STAGE_WINDOWS_SECONDS[4], cumulativeFraction: 1 },
] as const;

function secondsForDownload(downloadBytes: number, mbps: number): number {
  return downloadBytes <= 0 ? 0 : (downloadBytes * 8) / (mbps * 1e6 * EFFICIENCY);
}

function requiredMbpsFor(downloadBytes: number, windowSeconds: number): number {
  return downloadBytes <= 0 ? 0 : (downloadBytes * 8) / (windowSeconds * EFFICIENCY * 1e6);
}

/**
 * Stage rows for every map (input order) x stage (model order) x slow link
 * (ascending). Cumulative totals reset per map (independent cold menu).
 * Non-finite / non-positive footprintBytes count as 0; a non-positive or
 * non-finite cacheMiB is a zero-byte L2 cap (diskBytes stays 0).
 */
export function stages(footprints: MapFootprint[], cacheMiB: number | null): Stage[] {
  const capBytes = cacheMiB === null ? Infinity : Number.isFinite(cacheMiB) && cacheMiB > 0 ? Math.floor(cacheMiB * MIB) : 0;
  const menuWireBytes = Math.round(STARTUP_WORKING_SET_MIB * MIB * WIRE_RATIO);
  const out: Stage[] = [];

  for (const footprint of footprints) {
    const footprintBytes =
      Number.isFinite(footprint.footprintBytes) && footprint.footprintBytes > 0 ? footprint.footprintBytes : 0;
    const source = typeof footprint.source === "string" && footprint.source ? footprint.source : "unknown";

    // Cumulative footprint wire per stage; increments are diffs of these so
    // the five stages sum to the distinct footprint wire exactly once.
    const cumulativeFootprintWire = STAGE_DEFS.map((def) =>
      Math.round(footprintBytes * def.cumulativeFraction * WIRE_RATIO),
    );

    STAGE_DEFS.forEach((def, i) => {
      const downloadBytes =
        i === 0
          ? menuWireBytes
          : (cumulativeFootprintWire[i] as number) - (cumulativeFootprintWire[i - 1] as number);
      const totalBytes = menuWireBytes + (cumulativeFootprintWire[i] as number);
      const diskBytes = Math.min(totalBytes, capBytes);
      const requiredMbps = requiredMbpsFor(downloadBytes, def.windowSeconds);
      for (const mbps of SLOW_LINK_MBPS) {
        out.push({
          map: footprint.map,
          stage: def.stage,
          downloadBytes,
          totalBytes,
          diskBytes,
          seconds: secondsForDownload(downloadBytes, mbps),
          mbps,
          requiredMbps,
          windowSeconds: def.windowSeconds,
          source,
        });
      }
    });
  }
  return out;
}

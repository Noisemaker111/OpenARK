// The band a counted-rate parity metric is judged by, measured from noise-floor runs, never typed in.
//
// A route window counts ~50 wild spawns (Dec 21: 63 vs 47), not the "few hundred" the first
// tolerance assumed, so its fixed 25% band was ~1.3 sigma of counting noise and failed stock-identical
// code about one run in five. The band is now BAND_SIGMAS x the rms of B-A over every committed
// noise-floor record (two identical sides from one save in one wave). noise.test.ts holds diff.ts's
// TOLERANCE to this number, so adding noise samples re-derives it and it can't drift back to a guess.
//
//   bun tools/parity/noise.ts    prints each metric's samples and band
import { readdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { RECORDS } from "./ledger.ts";

/** Cases whose two sides run identical code at stock's 30 Hz (the pace `arkfix-defaults` is judged at). */
export const NOISE_CASES = ["stock-vs-stock-30", "arkfix-vs-arkfix-30"] as const;
/** Metrics whose TOLERANCE.abs is this band (rel 0). */
export const NOISE_METRICS = ["wild_spawns_per_min", "wild_gone_per_min"] as const;
export type NoiseMetric = (typeof NOISE_METRICS)[number];
/** Phase the band is measured in: the empty window counts too few spawns to be judged (RATIO_DENOM). */
export const NOISE_PHASE = "route";
/** Sigmas of noise a single run may differ by: ~0.3% of identical-code runs fail on one metric. */
export const BAND_SIGMAS = 3;
/** Fewer samples than this measure nothing (Dec 21: 3 lucky stock-vs-stock pairs read |d| <= 1.3, then 2.9). */
export const MIN_NOISE_SAMPLES = 8;

interface RecordLike { case: string; metrics?: { phase: string; metric: string; a: number; b: number }[] }

export function readNoiseRecords(dir = RECORDS): RecordLike[] {
  const ids = new Set<string>(NOISE_CASES);
  return readdirSync(dir)
    .filter((f) => f.endsWith(".json"))
    .sort()
    .map((f) => JSON.parse(readFileSync(resolve(dir, f), "utf8")) as RecordLike)
    .filter((r) => ids.has(r.case));
}

/** B - A of `metric` in every noise-floor record that has it. */
export function noiseDiffs(records: RecordLike[], metric: NoiseMetric): number[] {
  return records.flatMap((r) => (r.metrics ?? []).filter((m) => m.phase === NOISE_PHASE && m.metric === metric).map((m) => m.b - m.a));
}

/** BAND_SIGMAS x rms(diffs), rounded up to 0.1. */
export function measuredBand(diffs: number[]): number {
  if (diffs.length < MIN_NOISE_SAMPLES) {
    throw new Error(`${diffs.length} noise samples, need ${MIN_NOISE_SAMPLES}: run more of ${NOISE_CASES.join(" / ")} (openark parity run <case> --host game-server --background)`);
  }
  const rms = Math.sqrt(diffs.reduce((s, d) => s + d * d, 0) / diffs.length);
  return Math.ceil(BAND_SIGMAS * rms * 10 - 1e-9) / 10;
}

if (import.meta.main) {
  const records = readNoiseRecords();
  for (const m of NOISE_METRICS) {
    const d = noiseDiffs(records, m);
    console.log(`${m}: n ${d.length}, B-A ${d.map((x) => x.toFixed(2)).join(" ")}, band ${measuredBand(d)}`);
  }
}

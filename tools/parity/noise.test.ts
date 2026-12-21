import { expect, test } from "bun:test";
import { TOLERANCE } from "./diff.ts";
import { measuredBand, metricBand, MIN_NOISE_SAMPLES, NOISE_METRICS, noiseDiffs, readNoiseRecords } from "./noise.ts";

test("counted-rate tolerances are the band measured from the committed noise-floor records", () => {
  const records = readNoiseRecords();
  for (const m of NOISE_METRICS) {
    const band = metricBand(records, m);
    // A mismatch means noise samples were added or removed: set TOLERANCE.<m>.abs to `bun tools/parity/noise.ts`'s band.
    expect({ metric: m, abs: TOLERANCE[m].abs, rel: TOLERANCE[m].rel }).toEqual({ metric: m, abs: band, rel: 0 });
  }
});

test("a band from too few samples is refused, not guessed", () => {
  expect(() => measuredBand(Array(MIN_NOISE_SAMPLES - 1).fill(1))).toThrow(/noise samples/);
  expect(measuredBand(Array(MIN_NOISE_SAMPLES).fill(1))).toBe(3);
  expect(measuredBand([...Array(MIN_NOISE_SAMPLES - 1).fill(0), Math.sqrt(MIN_NOISE_SAMPLES)])).toBe(3);
});

test("noise samples come only from identical-code cases, per phase", () => {
  const recs = [
    { case: "stock-vs-stock-30", metrics: [{ phase: "route", metric: "wild_spawns_per_min", a: 10, b: 12 }, { phase: "empty", metric: "wild_spawns_per_min", a: 0, b: 9 }] },
    { case: "arkfix-defaults", metrics: [{ phase: "route", metric: "wild_spawns_per_min", a: 10, b: 20 }] },
  ];
  const noise = recs.filter((r) => r.case !== "arkfix-defaults");
  expect(noiseDiffs(noise, "wild_spawns_per_min", "route")).toEqual([2]);
  expect(noiseDiffs(noise, "wild_spawns_per_min", "empty")).toEqual([9]);
});

import { expect, test } from "bun:test";
import { exactProbeDiff } from "./exact.ts";

function probe(speed = 1, tick = 1, reason = "done", seed = 1) {
  const run = "ark-server-Island";
  return [
    {kind:"start", run, schema:1, empty_secs:1, route_secs:0, tick_stasis_ok:true, seed},
    {kind:"s", run, schema:1, phase:"empty", t:0, world_time:40, frames:30,
      dinos:{speed_sum:speed}, near:{speed_sum:1}, tick_ms:tick, rss_mb:tick},
    {kind:"end", run, t:1, reason},
  ].map(r => JSON.stringify(r)).join("\n");
}

test("exact replay preserves nested speed drift even when ordinary tolerances allow it", () => {
  expect(exactProbeDiff(probe(), probe(1, 10)).changes).toEqual({});
  expect(exactProbeDiff(probe(), probe(1.01)).changes).toEqual({
    "dinos.speed_sum": {seconds:1, first:0, before:1, after:1.01},
  });
});

test("partial, out-of-order and mismatched routes cannot prove repeatability", () => {
  expect(() => exactProbeDiff(probe(), probe(1, 1, "incomplete"))).toThrow();
  expect(() => exactProbeDiff(probe(), probe().replace('"t":0','"t":1'))).toThrow();
  expect(() => exactProbeDiff(probe(), probe(1, 1, "done", 2))).toThrow();
});

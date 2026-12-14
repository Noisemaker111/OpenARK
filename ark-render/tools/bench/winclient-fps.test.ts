// Stage 70: agent-launched winclient runs default to a 30 fps per-process cap; --perf lifts it.
import { describe, expect, it } from "bun:test";
import { fpsCapFromArgs, withDefaultFpsCap } from "./winclient-payload.ts";

describe("winclient fps cap (Stage 70)", () => {
  it("defaults to -arkfpscap=30 and strips --perf", () => {
    expect(withDefaultFpsCap([])).toEqual(["-arkfpscap=30"]);
    expect(withDefaultFpsCap(["-arkheadless"])).toEqual(["-arkfpscap=30", "-arkheadless"]);
    expect(withDefaultFpsCap(["--perf"])).toEqual([]);
    expect(withDefaultFpsCap(["-arkheadless", "--perf"])).toEqual(["-arkheadless"]);
  });

  it("honors an explicit cap and unlimited", () => {
    expect(withDefaultFpsCap(["-arkfpscap=60"])).toEqual(["-arkfpscap=60"]);
    expect(withDefaultFpsCap(["-arkfpscap=0"])).toEqual(["-arkfpscap=0"]);
    expect(fpsCapFromArgs(withDefaultFpsCap([]))).toBe(30);
    expect(fpsCapFromArgs(withDefaultFpsCap(["--perf"]))).toBeNull();
    expect(fpsCapFromArgs(["-ARKFPSCAP=144"])).toBe(144);
    expect(fpsCapFromArgs(["-arkfpscap=abc"])).toBeNull();
  });
});

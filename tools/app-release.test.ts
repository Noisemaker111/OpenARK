import { describe, expect, test } from "bun:test";
import { pollSiteEdge, siteEdgeMatches } from "./app-release.ts";

describe("polled site edge verify (Stage 134)", () => {
  const want = { tag: "v0.1.19", sha256: "c".repeat(64) };
  const fakeClock = () => {
    let t = 0;
    return { now: () => t, sleep: async (ms: number) => { t += ms; } };
  };

  test("siteEdgeMatches requires exact tag + sha (and payload_code when wanted)", () => {
    expect(siteEdgeMatches({ tag: "v0.1.19", sha256: "C".repeat(64) }, want)).toBe(true);
    expect(siteEdgeMatches({ tag: "v0.1.18", sha256: "c".repeat(64) }, want)).toBe(false);
    expect(siteEdgeMatches({ tag: "v0.1.19", sha256: "d".repeat(64) }, want)).toBe(false);
    expect(siteEdgeMatches({ tag: "v0.1.19", sha256: "c".repeat(64), payload_code: 1018 }, { ...want, payloadCode: 1019 })).toBe(false);
    expect(siteEdgeMatches({ tag: "v0.1.19", sha256: "c".repeat(64), payload_code: 1019 }, { ...want, payloadCode: 1019 })).toBe(true);
    expect(siteEdgeMatches(null, want)).toBe(false);
  });

  test("pollSiteEdge converges on the 2nd poll after the edge flips", async () => {
    const clock = fakeClock();
    let calls = 0;
    const res = await pollSiteEdge({
      fetchJson: async () => (++calls === 1 ? { tag: "v0.1.18", sha256: "d".repeat(64) } : { tag: "v0.1.19", sha256: "c".repeat(64) }),
      want,
      timeoutMs: 60_000,
      intervalMs: 2_000,
      sleep: clock.sleep,
      now: clock.now,
    });
    expect(res.attempts).toBe(2);
    expect(res.live.tag).toBe("v0.1.19");
  });

  test("pollSiteEdge fails loudly on timeout instead of calling a stale edge live", async () => {
    const clock = fakeClock();
    await expect(
      pollSiteEdge({
        fetchJson: async () => ({ tag: "v0.1.18", sha256: "d".repeat(64) }),
        want,
        timeoutMs: 6_000,
        intervalMs: 2_000,
        sleep: clock.sleep,
        now: clock.now,
      }),
    ).rejects.toThrow("did not converge");
    await expect(
      pollSiteEdge({
        fetchJson: async () => { throw new Error("boom"); },
        want,
        timeoutMs: 1_000,
        intervalMs: 500,
        sleep: clock.sleep,
        now: clock.now,
      }),
    ).rejects.toThrow("refusing to call a stale edge live");
  });

});

import { describe, expect, test } from "bun:test";
import {
  PAYLOAD_FEED_DLL,
  PAYLOAD_FEED_MANIFEST,
  mergePayloadFeed,
  payloadFeedMetadata,
  payloadOnlyReleaseIsStableLatest,
  pollSiteEdge,
  resolveWranglerCmd,
  siteEdgeMatches,
  stagedSiteMatchesLive,
} from "./app-release.ts";

const dllSha = "a".repeat(64);
const manifestSha = "B".repeat(64);

describe("payload-only stable feed (Stage 131)", () => {
  test("a real payload-only release becomes GitHub latest; drafts and full inputs do not", () => {
    expect(payloadOnlyReleaseIsStableLatest("payload-only", false)).toBe(true);
    expect(payloadOnlyReleaseIsStableLatest("payload-only", true)).toBe(false);
    expect(payloadOnlyReleaseIsStableLatest("full", false)).toBe(false);
    // Canonical names are exactly what releases/latest/download consumers request.
    expect(PAYLOAD_FEED_DLL).toBe("ark-payload.dll");
    expect(PAYLOAD_FEED_MANIFEST).toBe("ark-payload.manifest.json");
  });

  test("payloadFeedMetadata names the payload release and normalizes shas", () => {
    expect(payloadFeedMetadata("v0.1.19", 1019, dllSha, manifestSha)).toEqual({
      payload_tag: "payload-v0.1.19",
      payload_code: 1019,
      payload_dll_sha256: dllSha,
      payload_manifest_sha256: manifestSha.toLowerCase(),
    });
    expect(() => payloadFeedMetadata("payload-v0.1.19", 1019, dllSha, manifestSha)).toThrow("not vX.Y.Z");
    expect(() => payloadFeedMetadata("v0.1.19", 1019, "zz", manifestSha)).toThrow("64 hex");
  });

  test("mergePayloadFeed advances the payload feed without touching the exe fields", () => {
    const live = { tag: "v0.1.18", asset: "OpenARK-v0.1.18.exe", sha256: "c".repeat(64), size: 123 };
    const meta = payloadFeedMetadata("v0.1.19", 1019, dllSha, manifestSha);
    const merged = mergePayloadFeed(live, meta);
    expect(merged.tag).toBe("v0.1.18");
    expect(merged.asset).toBe("OpenARK-v0.1.18.exe");
    expect(merged.sha256).toBe("c".repeat(64));
    expect(merged.size).toBe(123);
    expect(merged.payload_code).toBe(1019);
    expect(merged.payload_tag).toBe("payload-v0.1.19");
    // A second payload-only release advances the payload fields again, exe still intact.
    const again = mergePayloadFeed(merged, payloadFeedMetadata("v0.1.20", 1020, dllSha, dllSha));
    expect(again.payload_code).toBe(1020);
    expect(again.tag).toBe("v0.1.18");
    expect(() => mergePayloadFeed({ noTag: true }, meta)).toThrow("no exe tag/sha256");
    expect(() => mergePayloadFeed(null, meta)).toThrow("no exe tag/sha256");
  });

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

  test("pollSiteEdge requests no-cache URLs by default (payload-only convergence)", async () => {
    const clock = fakeClock();
    const urls: string[] = [];
    const res = await pollSiteEdge({
      fetchJson: async (url) => {
        urls.push(url);
        return urls.length === 1
          ? { tag: "v0.1.18", sha256: "c".repeat(64), payload_code: 1018 }
          : { tag: "v0.1.18", sha256: "c".repeat(64), payload_code: 1019 };
      },
      want: { tag: "v0.1.18", sha256: "c".repeat(64), payloadCode: 1019 },
      timeoutMs: 60_000,
      intervalMs: 2_000,
      sleep: clock.sleep,
      now: clock.now,
    });
    expect(res.attempts).toBe(2);
    expect(urls[0]).toContain("version.json");
  });
});

describe("wrangler local resolution (Stage 134)", () => {
  test("local node_modules/.bin wins over PATH and bunx (repo root, then cwd)", () => {
    const norm = (p: string) => p.replaceAll("\\", "/");
    const exists = (p: string) => norm(p) === "/main/node_modules/.bin/wrangler";
    expect(
      resolveWranglerCmd("/worktree", { exists, which: () => "/usr/bin/wrangler", cwd: "/main", platform: "linux" }).map(norm),
    ).toEqual(["/main/node_modules/.bin/wrangler"]);
    expect(
      resolveWranglerCmd("/main", { exists, which: () => "/usr/bin/wrangler", cwd: "/elsewhere", platform: "linux" }).map(norm),
    ).toEqual(["/main/node_modules/.bin/wrangler"]);
  });

  test("falls back to PATH, then bunx, when no local install exists", () => {
    const none = () => false;
    expect(resolveWranglerCmd("/repo", { exists: none, which: () => "/usr/bin/wrangler", cwd: "/repo", platform: "linux" }))
      .toEqual(["/usr/bin/wrangler"]);
    expect(resolveWranglerCmd("/repo", { exists: none, which: () => null, cwd: "/repo", platform: "linux" }))
      .toEqual(["bunx", "wrangler"]);
    expect(resolveWranglerCmd("/repo", { exists: none, which: () => null, cwd: "/repo", platform: "win32" }))
      .toEqual(["bunx", "wrangler"]);
  });
});

describe("payload-only stable feed (continued)", () => {
  test("stagedSiteMatchesLive refuses to redeploy a stale staged exe over the live site", () => {
    const live = { tag: "v0.1.18", sha256: "c".repeat(64) };
    expect(stagedSiteMatchesLive({ ...live }, live)).toBe(true);
    expect(stagedSiteMatchesLive({ tag: "v0.1.17", sha256: "c".repeat(64) }, live)).toBe(false);
    expect(stagedSiteMatchesLive({ tag: "v0.1.18", sha256: "d".repeat(64) }, live)).toBe(false);
    expect(stagedSiteMatchesLive(null, live)).toBe(false);
  });
});
});

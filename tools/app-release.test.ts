import { describe, expect, test } from "bun:test";
import {
  PAYLOAD_FEED_DLL,
  PAYLOAD_FEED_MANIFEST,
  mergePayloadFeed,
  payloadFeedMetadata,
  payloadOnlyReleaseIsStableLatest,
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

  test("stagedSiteMatchesLive refuses to redeploy a stale staged exe over the live site", () => {
    const live = { tag: "v0.1.18", sha256: "c".repeat(64) };
    expect(stagedSiteMatchesLive({ ...live }, live)).toBe(true);
    expect(stagedSiteMatchesLive({ tag: "v0.1.17", sha256: "c".repeat(64) }, live)).toBe(false);
    expect(stagedSiteMatchesLive({ tag: "v0.1.18", sha256: "d".repeat(64) }, live)).toBe(false);
    expect(stagedSiteMatchesLive(null, live)).toBe(false);
  });
});

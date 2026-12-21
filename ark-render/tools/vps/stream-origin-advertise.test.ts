// Offline tests for `vps.ts stream-origin advertise` (opt-in global stream-origin.kv switch).
// Pure validation plus a real local run of the remote atomic-write script against a temp dir.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  ADVERTISE_MARKER,
  buildAdvertiseKv,
  buildAdvertiseRemoteScript,
  fetchAdvertiseHealth,
  formatAdvertiseDryRun,
  formatAdvertiseResult,
  GLOBAL_STREAM_ORIGIN_KV,
  normalizeCatalogFingerprint,
  parseStreamOriginArgs,
  streamOriginUsage,
  validateAdvertiseHealth,
  validateAdvertiseUrl,
  type AdvertiseApplyResult,
  type AdvertisedOrigin,
} from "./stream-origin.ts";

const HEALTH = {
  ok: true,
  server: "ark-stream",
  uptime_s: 12.5,
  files: 3,
  catalog_sha256: "0123456789abcdef".repeat(4),
  catalog_fingerprint: "4C6A112233445566",
  blocks: "v1",
  prepacked: true,
  codecs: ["texwire", "zstd"],
};

function adv(overrides: Partial<AdvertisedOrigin> = {}): AdvertisedOrigin {
  return {
    url: "https://ase-origin.noisemakerjon.com",
    catalogFingerprint: "4c6a112233445566",
    codecs: ["texwire", "zstd"],
    prepacked: true,
    catalogSha256: "0123456789abcdef".repeat(4),
    files: 3,
    ...overrides,
  };
}

describe("advertise URL validation (HTTPS root only)", () => {
  test("normalizes trailing slashes, ports and case", () => {
    expect(validateAdvertiseUrl("https://Example.COM:8443/")).toBe("https://example.com:8443");
    expect(validateAdvertiseUrl(" https://ase-origin.noisemakerjon.com/// ")).toBe("https://ase-origin.noisemakerjon.com");
  });

  test("rejects http/tcp, paths, query, userinfo, injection chars and oversize URLs", () => {
    expect(() => validateAdvertiseUrl("http://127.0.0.1:8792")).toThrow(/must be https/);
    expect(() => validateAdvertiseUrl("tcp://203.0.113.166:17780")).toThrow(/must be https/);
    expect(() => validateAdvertiseUrl("https://host.example.com/minigame")).toThrow(/origin root/);
    expect(() => validateAdvertiseUrl("https://host.example.com/?x=1")).toThrow(/query or fragment/);
    expect(() => validateAdvertiseUrl("https://user:pass@host.example.com")).toThrow(/userinfo/);
    expect(() => validateAdvertiseUrl("https://host.example.com|inject")).toThrow(/delimiter/);
    expect(() => validateAdvertiseUrl("https://host.example.com\nquit")).toThrow(/delimiter/);
    expect(() => validateAdvertiseUrl(`https://${"a".repeat(195)}.example.com`)).toThrow(/200 chars/);
    expect(() => validateAdvertiseUrl("")).toThrow(/needs an https/);
  });
});

describe("advertise fingerprint + health validation", () => {
  test("normalizes fingerprints like ark_contracts parse_fingerprint_hex", () => {
    expect(normalizeCatalogFingerprint("0x4C6A")).toBe("0000000000004c6a");
    expect(normalizeCatalogFingerprint(" 0123456789ABCDEF ")).toBe("0123456789abcdef");
    expect(() => normalizeCatalogFingerprint("zz")).toThrow(/1-16 hex/);
    expect(() => normalizeCatalogFingerprint("1".repeat(17))).toThrow(/1-16 hex/);
  });

  test("accepts a healthy origin and pins its fingerprint/codecs/prepacked", () => {
    const a = validateAdvertiseHealth("https://origin.example.com/", HEALTH, "0x4c6a112233445566");
    expect(a).toEqual({
      url: "https://origin.example.com",
      catalogFingerprint: "4c6a112233445566",
      codecs: ["texwire", "zstd"],
      prepacked: true,
      catalogSha256: "0123456789abcdef".repeat(4),
      files: 3,
    });
  });

  test("rejects unhealthy, empty, mismatched-fingerprint and codec-less origins", () => {
    const url = "https://origin.example.com";
    expect(() => validateAdvertiseHealth(url, { ...HEALTH, ok: false })).toThrow(/ok is not true/);
    expect(() => validateAdvertiseHealth(url, { ...HEALTH, files: 0 })).toThrow(/empty/);
    expect(() => validateAdvertiseHealth(url, HEALTH, "deadbeef00001111")).toThrow(/fingerprint mismatch.*healthz=4c6a112233445566 expected=deadbeef00001111/);
    expect(() => validateAdvertiseHealth(url, { ...HEALTH, catalog_fingerprint: "0000000000000000" })).toThrow(/zero/);
    expect(() => validateAdvertiseHealth(url, { ...HEALTH, catalog_sha256: "xyz" })).toThrow(/64 hex/);
    expect(() => validateAdvertiseHealth(url, { ...HEALTH, codecs: ["texwire"] })).toThrow(/must include zstd/);
    expect(() => validateAdvertiseHealth(url, { ...HEALTH, codecs: ["bogus", "ZSTD", "zstd"] })).not.toThrow();
    expect(() => validateAdvertiseHealth(url, null)).toThrow(/not a JSON object/);
  });

  test("health probe uses <url>/healthz, refuses redirects and non-200/oversize/non-JSON bodies", async () => {
    const ok = await fetchAdvertiseHealth("https://origin.example.com", {
      fetchFn: async (u, init) => {
        expect(u).toBe("https://origin.example.com/healthz");
        expect(init?.redirect).toBe("error");
        return { ok: true, status: 200, text: async () => JSON.stringify(HEALTH) };
      },
    });
    expect(ok).toMatchObject({ ok: true });
    await expect(
      fetchAdvertiseHealth("https://origin.example.com", { fetchFn: async () => ({ ok: false, status: 503, text: async () => "" }) }),
    ).rejects.toThrow(/HTTP 503/);
    await expect(
      fetchAdvertiseHealth("https://origin.example.com", { fetchFn: async () => ({ ok: true, status: 200, text: async () => "not json" }) }),
    ).rejects.toThrow(/did not return JSON/);
    await expect(
      fetchAdvertiseHealth("https://origin.example.com", {
        fetchFn: async () => {
          throw new Error("ECONNREFUSED");
        },
      }),
    ).rejects.toThrow(/health probe .* failed: ECONNREFUSED/);
  });
});

describe("advertise KV rendering + arg parsing", () => {
  test("KV matches the livemods from_kv contract exactly", () => {
    expect(buildAdvertiseKv(adv())).toBe(
      "url=https://ase-origin.noisemakerjon.com\nfingerprint=4c6a112233445566\ncodecs=texwire,zstd\nprepacked=1\n",
    );
    expect(buildAdvertiseKv(adv({ prepacked: false, codecs: ["zstd"] }))).toContain("prepacked=0\n");
    expect(() => buildAdvertiseKv(adv({ codecs: ["texwire"] }))).toThrow(/without zstd/);
    expect(() => buildAdvertiseKv(adv({ url: "http://insecure.example.com" }))).toThrow(/must be https/);
  });

  test("advertise requires exactly one of --url/--off; --apply defaults off (safe dry-run)", () => {
    const on = parseStreamOriginArgs(["advertise", "--url", "https://origin.example.com/", "--fingerprint", "0x4C6A"]);
    expect(on).toMatchObject({ sub: "advertise", url: "https://origin.example.com", off: false, apply: false, fingerprint: "0000000000004c6a" });
    const off = parseStreamOriginArgs(["advertise", "--off"]);
    expect(off).toMatchObject({ sub: "advertise", off: true, apply: false });
    expect(parseStreamOriginArgs(["advertise", "--off", "--apply"]).apply).toBe(true);
    expect(() => parseStreamOriginArgs(["advertise"])).toThrow(/needs --url .* or --off/);
    expect(() => parseStreamOriginArgs(["advertise", "--url", "https://x.example.com", "--off"])).toThrow(/mutually exclusive/);
    expect(() => parseStreamOriginArgs(["advertise", "--off", "--fingerprint", "abcd"])).toThrow(/only applies with --url/);
    expect(() => parseStreamOriginArgs(["advertise", "--url", "http://x.example.com"])).toThrow(/must be https/);
    expect(() => parseStreamOriginArgs(["advertise", "--off", "--apply", "--dry-run"])).toThrow(/conflict/);
  });

  test("advertise flags are rejected on plan/status/smoke instead of being silently ignored", () => {
    expect(() => parseStreamOriginArgs(["status", "--url", "https://x.example.com"])).toThrow(/only valid with the advertise/);
    expect(() => parseStreamOriginArgs(["plan", "--apply"])).toThrow(/only valid with the advertise/);
    expect(() => parseStreamOriginArgs(["deploy"])).toThrow(/plan\|status\|smoke\|advertise/);
  });

  test("usage/help documents the opt-in switch, dry-run default and precedence", () => {
    const usage = streamOriginUsage();
    expect(usage).toContain("advertise  Opt-in server switch");
    expect(usage).toContain(GLOBAL_STREAM_ORIGIN_KV);
    expect(usage).toContain("SAFE DRY-RUN by default");
    expect(usage).toContain("--apply");
    expect(usage).toContain("--fingerprint");
  });

  test("dry-run + result formatting never claim a write happened", () => {
    const dry = formatAdvertiseDryRun("write", adv(), buildAdvertiseKv(adv()));
    expect(dry).toContain("DRY-RUN (nothing written");
    expect(dry).toContain("fingerprint=4c6a112233445566");
    expect(formatAdvertiseDryRun("remove", null, null)).toContain("would remove");
    const res: AdvertiseApplyResult = {
      ok: true, action: "write", path: GLOBAL_STREAM_ORIGIN_KV, existed_before: false,
      removed: false, bytes_written: 42, verified: true, per_map_overrides: ["/srv/ark/maps/Gen2/stream-origin.kv"], error: null,
    };
    const text = formatAdvertiseResult(res);
    expect(text).toContain("OK");
    expect(text).toContain("per-map overrides still take precedence");
    expect(formatAdvertiseResult({ ...res, ok: false, error: "boom" })).toContain("FAILED");
  });
});

describe("advertise remote script (run locally against a temp dir)", () => {
  function runRemote(script: string): AdvertiseApplyResult {
    const r = spawnSync(process.execPath, ["-e", script], { encoding: "utf8" });
    expect(r.status).toBe(0);
    const markerIdx = r.stdout.lastIndexOf(ADVERTISE_MARKER);
    expect(markerIdx).toBeGreaterThanOrEqual(0);
    return JSON.parse(r.stdout.slice(markerIdx + ADVERTISE_MARKER.length).trim()) as AdvertiseApplyResult;
  }

  test("write is atomic (temp+rename, read-back verified), idempotent, reports per-map overrides; remove unlinks only the global KV", () => {
    const base = mkdtempSync(join(tmpdir(), "stream-origin-advertise-"));
    try {
      const clientDir = join(base, "client");
      const mapsRoot = join(base, "maps");
      mkdirSync(join(mapsRoot, "Gen2"), { recursive: true });
      mkdirSync(join(mapsRoot, "TheIsland"), { recursive: true });
      writeFileSync(join(mapsRoot, "Gen2", "stream-origin.kv"), "url=https://per-map.example.com\n");
      const kvPath = join(clientDir, "stream-origin.kv");
      const opts = { kvPath, mapsRoot };
      const kv = buildAdvertiseKv(adv());

      const w1 = runRemote(buildAdvertiseRemoteScript("write", kv, opts));
      expect(w1).toMatchObject({ ok: true, action: "write", existed_before: false, verified: true, per_map_overrides: [join(mapsRoot, "Gen2", "stream-origin.kv")] });
      expect(readFileSync(kvPath, "utf8")).toBe(kv);
      expect(existsSync(`${kvPath}.tmp.${process.pid}`)).toBe(false);

      // overwrite + remove
      const kv2 = buildAdvertiseKv(adv({ catalogFingerprint: "0000000000004c6a" }));
      const w2 = runRemote(buildAdvertiseRemoteScript("write", kv2, opts));
      expect(w2).toMatchObject({ ok: true, existed_before: true });
      expect(readFileSync(kvPath, "utf8")).toBe(kv2);

      const rm = runRemote(buildAdvertiseRemoteScript("remove", null, opts));
      expect(rm).toMatchObject({ ok: true, action: "remove", existed_before: true, removed: true, verified: true });
      expect(existsSync(kvPath)).toBe(false);
      // per-map override untouched
      expect(readFileSync(join(mapsRoot, "Gen2", "stream-origin.kv"), "utf8")).toContain("per-map.example.com");

      const rm2 = runRemote(buildAdvertiseRemoteScript("remove", null, opts));
      expect(rm2).toMatchObject({ ok: true, existed_before: false, removed: false });
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });
});

// Offline tests for `vps.ts stream-service` (loopback-only staging origin service).
// Pure builders/parsers plus a real local run of the fixture-generator remote script.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  assertStagingPath,
  buildBenchRemoteCommand,
  buildFixtureRemoteScript,
  buildInstallRemoteScript,
  buildServiceStatusRemoteScript,
  buildStreamServiceUnit,
  buildUninstallRemoteScript,
  isLoopbackOnly,
  parseSsListenerAddrs,
  parseStreamServiceArgs,
  serviceVerdict,
  streamServiceExecStart,
  streamServicePaths,
  streamServiceUsage,
  STREAM_FIXTURE_MARKER,
  type FixtureResult,
  type StreamServiceStatus,
} from "./stream-service.ts";

function status(overrides: Partial<StreamServiceStatus> = {}): StreamServiceStatus {
  return {
    unit: "ark-stream-staging.service",
    port: 18792,
    installed: true,
    active_state: "active",
    sub_state: "running",
    main_pid: 4242,
    n_restarts: 0,
    memory_current_mib: 12.3,
    rss_mib: 10.1,
    listener_addrs: ["127.0.0.1"],
    port_owned_by_unit: true,
    loopback_only: true,
    fixture: { root: "/srv/ark/ark-stream-staging/root", files: 100, bytes: 33_554_432, manifest_files: 100, synthetic: true },
    pack_present: true,
    bin_present: true,
    bin_sha256_16: "0123456789abcdef",
    advertise_kv_present: false,
    healthz: { ok: true, files: 100, prepacked: true },
    metrics: null,
    http_error: null,
    ...overrides,
  };
}

describe("stream-service arg parsing (loopback-only, dry-run mutations)", () => {
  test("defaults: loopback staging port, prepack on, install/uninstall dry-run", () => {
    const o = parseStreamServiceArgs(["install"]);
    expect(o).toMatchObject({ sub: "install", port: 18792, prepack: true, apply: false, fixtureMib: 32, rebuild: true });
    expect(parseStreamServiceArgs(["install", "--apply"]).apply).toBe(true);
    expect(parseStreamServiceArgs(["install", "--no-prepack"]).prepack).toBe(false);
    expect(parseStreamServiceArgs(["prove", "--no-build"]).rebuild).toBe(false);
  });

  test("rejects external binds, the production port, reserved ports and misplaced --apply", () => {
    expect(() => parseStreamServiceArgs(["install", "--bind-host", "0.0.0.0"])).toThrow(/no --bind-host/);
    expect(() => parseStreamServiceArgs(["install", "--port", "8792"])).toThrow(/production stream origin/);
    expect(() => parseStreamServiceArgs(["status", "--port", "8080"])).toThrow(/reserved/);
    expect(() => parseStreamServiceArgs(["status", "--apply"])).toThrow(/only valid with install\|uninstall/);
    expect(() => parseStreamServiceArgs(["install", "--apply", "--dry-run"])).toThrow(/conflict/);
    expect(() => parseStreamServiceArgs(["deploy"])).toThrow(/plan\|install\|status\|uninstall\|prove/);
  });

  test("path guards refuse live trees and paths outside staging", () => {
    expect(() => assertStagingPath("/srv/ark/maps/root")).toThrow(/isolated staging/);
    expect(() => assertStagingPath("/srv/ark/ark-stream-staging/../maps/x")).toThrow(/live tree/);
    expect(() => assertStagingPath("/tmp/whatever")).toThrow(/isolated staging/);
    expect(streamServicePaths()).toMatchObject({ dir: "/srv/ark/ark-stream-staging", unitName: "ark-stream-staging.service" });
  });
});

describe("stream-service unit (loopback bind, isolated paths, no sudo/firewall)", () => {
  test("ExecStart binds 127.0.0.1 only, HTTP binary RPC off, staging paths", () => {
    const o = parseStreamServiceArgs(["install"]);
    const exec = streamServiceExecStart(o);
    expect(exec).toContain("--http-bind 127.0.0.1:18792");
    expect(exec).toContain("--bind none");
    expect(exec).toContain("/srv/ark/ark-stream-staging/bin/ark-stream");
    expect(exec).toContain("/srv/ark/ark-stream-staging/root");
    expect(exec).toContain("--pack-dir /srv/ark/ark-stream-staging/pack");
    expect(exec).not.toContain("0.0.0.0");
  });

  test("unit is a user unit with caps and never references live trees", () => {
    const unit = buildStreamServiceUnit(parseStreamServiceArgs(["install", "--no-prepack"]));
    expect(unit).toContain("WantedBy=default.target");
    expect(unit).toContain("MemoryMax=");
    expect(unit).not.toContain("--pack-dir");
    expect(unit).not.toContain("/srv/ark/maps");
    expect(unit).not.toContain("/srv/ark/thin-origin");
    expect(unit).not.toContain("sudo");
  });

  test("remote install/uninstall scripts contain no sudo, firewall or advertising writes", () => {
    const paths = streamServicePaths();
    const install = buildInstallRemoteScript({ port: 18792, cacheMb: 256, maxConns: 128, prepack: true },"/srv/ark/dev-build/target/release/ark-stream", paths);
    const uninstall = buildUninstallRemoteScript({ port: 18792 }, paths);
    const statusScript = buildServiceStatusRemoteScript({ port: 18792 }, paths);
    for (const s of [install, uninstall]) {
      expect(s).not.toContain("sudo");
      expect(s).not.toContain("ufw");
      expect(s).not.toContain("iptables");
      expect(s).not.toContain("stream-origin.kv\"");
      expect(s).not.toContain("0.0.0.0");
    }
    // status only *reads* whether the advertise KV exists; it must never write it
    expect(statusScript).toContain("advertise_kv_present");
    expect(statusScript).not.toContain("writeFileSync(cfg.advertiseKv");
    expect(install).toContain("watch-run");
    expect(install).toContain("--http");
    expect(uninstall).toContain("/srv/ark/ark-stream-staging");
    expect(uninstall).toContain("disable");
  });

  test("bench command supports prepack passthrough for the same-fixture prove runs", () => {
    const base = parseStreamServiceArgs(["prove"]);
    expect(buildBenchRemoteCommand({ ...base, prepack: false }, "/srv/ark/dev-build/target/release/ark-stream")).not.toContain("--prepack");
    expect(buildBenchRemoteCommand({ ...base, prepack: true }, "/srv/ark/dev-build/target/release/ark-stream")).toContain("--prepack");
  });

  test("usage documents loopback-only safety and dry-run defaults", () => {
    const u = streamServiceUsage();
    expect(u).toContain("127.0.0.1 only");
    expect(u).toContain("Dry-run unless --apply");
    expect(u).toContain("no sudo, no firewall");
    expect(u).toContain("never writes");
    expect(u).toContain("prove");
  });
});

describe("stream-service listener parsing + verdict", () => {
  test("parses ss local addrs and detects loopback-only", () => {
    const ss = [
      "LISTEN 0 4096 127.0.0.1:18792 0.0.0.0:* users:((\"ark-stream\",pid=42,fd=9))",
      "LISTEN 0 4096 0.0.0.0:22 0.0.0.0:*",
      "LISTEN 0 4096 [::1]:18792 [::]:*",
    ].join("\n");
    expect(parseSsListenerAddrs(ss, 18792)).toEqual(["127.0.0.1", "[::1]"]);
    expect(isLoopbackOnly(parseSsListenerAddrs(ss, 18792))).toBe(true);
    expect(isLoopbackOnly(["0.0.0.0"])).toBe(false);
    expect(isLoopbackOnly([])).toBe(false);
  });

  test("verdict: healthy loopback passes; external bind, foreign owner, empty catalog fail", () => {
    expect(serviceVerdict(status()).ok).toBe(true);
    expect(serviceVerdict(status({ loopback_only: false, listener_addrs: ["0.0.0.0"] })).summary).toContain("EXPOSED");
    expect(serviceVerdict(status({ port_owned_by_unit: false })).ok).toBe(false);
    expect(serviceVerdict(status({ healthz: { ok: true, files: 0 } })).ok).toBe(false);
    expect(serviceVerdict(status({ installed: false, listener_addrs: [], loopback_only: false })).summary).toContain("free");
    expect(serviceVerdict(status({ installed: false, listener_addrs: ["0.0.0.0"] })).ok).toBe(false);
  });
});

describe("stream-service fixture script (run locally against a temp staging dir)", () => {
  function runFixture(script: string): FixtureResult {
    const r = spawnSync(process.execPath, ["-e", script], { encoding: "utf8", maxBuffer: 8 * 1024 * 1024 });
    expect(r.status).toBe(0);
    const idx = r.stdout.lastIndexOf(STREAM_FIXTURE_MARKER);
    expect(idx).toBeGreaterThanOrEqual(0);
    return JSON.parse(r.stdout.slice(idx + STREAM_FIXTURE_MARKER.length).trim()) as FixtureResult;
  }

  test("generates a deterministic synthetic fixture, reuses it, and refuses live-tree roots", () => {
    const base = mkdtempSync(join(tmpdir(), "stream-service-fixture-"));
    try {
      const stage = join(base, "ark-stream-staging");
      const root = join(stage, "root").replace(/\\/g, "/");
      const script = buildFixtureRemoteScript(root, 4);
      // The remote script is POSIX-oriented; on Windows pass the path through as-is (Bun handles it).
      const r1 = runFixture(script);
      expect(r1).toMatchObject({ ok: true, synthetic: true, reused: false });
      expect(r1.files).toBeGreaterThan(80);
      expect(r1.bytes).toBeGreaterThan(3 * 1024 * 1024);
      expect(existsSync(join(stage, "fixture-manifest.json"))).toBe(true);
      const manifest = JSON.parse(readFileSync(join(stage, "fixture-manifest.json"), "utf8"));
      expect(manifest.synthetic).toBe(true);
      // deterministic reuse: same mib -> reused, bytes unchanged
      const r2 = runFixture(script);
      expect(r2).toMatchObject({ ok: true, reused: true, files: r1.files, bytes: r1.bytes });
      const r3 = runFixture(buildFixtureRemoteScript(root, 4, { force: true }));
      expect(r3).toMatchObject({ ok: true, reused: false, files: r1.files });
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });

  test("fixture script refuses a root under /srv/ark/maps or /srv/ark/thin-origin", () => {
    expect(() => buildFixtureRemoteScript("/srv/ark/maps/ark-stream-staging/root", 4)).toThrow(/live tree/);
    expect(() => buildFixtureRemoteScript("/srv/ark/thin-origin/ark-stream-staging/root", 4)).toThrow(/live tree/);
  });
});

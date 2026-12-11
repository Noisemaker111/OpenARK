import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  buildGcpRecordArgs,
  DEFAULT_GCP_PROJECT,
  resolveGcpProject,
  sshBaseArgs,
  wrapPipeSafeRemoteCmd,
} from "./deploy";

describe("gcp-node deploy safety invariants", () => {
  test("resolveGcpProject reads ~/.compute-fleet/gcp.json and defaults to noisemaker-compute", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "ark-gcp-test-"));
    const prev = process.env.GCP_PROJECT;
    delete process.env.GCP_PROJECT;
    try {
      const missing = path.join(dir, "missing.json");
      expect(resolveGcpProject(missing)).toBe(DEFAULT_GCP_PROJECT);
      expect(DEFAULT_GCP_PROJECT).toBe("noisemaker-compute");

      const cfg = path.join(dir, "gcp.json");
      writeFileSync(cfg, JSON.stringify({ project: "noisemaker-compute" }));
      expect(resolveGcpProject(cfg)).toBe("noisemaker-compute");
    } finally {
      if (prev !== undefined) process.env.GCP_PROJECT = prev;
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("sshBaseArgs enforces liveness keepalives and connect timeout", () => {
    const args = sshBaseArgs().join(" ");
    expect(args).toContain("BatchMode=yes");
    expect(args).toContain("ConnectTimeout=15");
    expect(args).toContain("ServerAliveInterval=10");
    expect(args).toContain("ServerAliveCountMax=3");
  });

  test("wrapPipeSafeRemoteCmd isolates process group, redirects FDs, and uses SIGKILL fallback", () => {
    const wrapped = wrapPipeSafeRemoteCmd("python3 proton run ./ArkAscendedServer.exe", 120);
    expect(wrapped).toContain("timeout -k 5 120 setsid bash");
    expect(wrapped).toContain("</dev/null");
    expect(wrapped).toContain('>"$LOG" 2>&1');
    expect(wrapped).not.toContain("python3 proton"); // safely base64-encoded
  });

  test("buildGcpRecordArgs emits exact compute gcp record contract", () => {
    const args = buildGcpRecordArgs("down", {
      zone: "us-central1-a",
      machine: "e2-standard-4",
      diskGb: 50,
      egressGb: 0.265,
    });
    expect(args).toContain("gcp");
    expect(args).toContain("record");
    expect(args).toContain("--event");
    expect(args).toContain("down");
    expect(args).toContain("--egress-gb");
    expect(args).toContain("0.265");
    expect(args).toContain("--json");
  });
});

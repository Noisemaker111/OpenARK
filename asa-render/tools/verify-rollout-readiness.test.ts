// verify-rollout-readiness.test.ts — Pure offline proof for the READ-ONLY Phase 4 · Track 3 preflight (no SSH, no secret reads).

import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  ASA_MODSYNC_SERVICE,
  ASA_SERVER_SERVICE,
  buildRemoteProbeCommand,
  checkSecretPresence,
  evaluateReadiness,
  parseDfBg,
  parseListeningPorts,
  parseMemAvailableMb,
  parseRemoteProbe,
  parseRolloutArgs,
  parseUfwStatus,
  writeReportAtomic,
  type ReadinessInput,
  type RemoteVitals,
} from "./verify-rollout-readiness";

function healthyRemote(overrides: Partial<RemoteVitals> = {}): RemoteVitals {
  return {
    hostname: "prod-box",
    uptime: "up 3 days",
    mem_total_mb: 63488,
    mem_available_mb: 40000,
    disk_srv: { filesystem: "/dev/sda1", size_gb: 200, used_gb: 80, avail_gb: 120, use_pct: 40, mount: "/srv" },
    units: {
      [ASA_SERVER_SERVICE]: "active",
      [ASA_MODSYNC_SERVICE]: "active",
      "ark-map@TheIsland.service": "active",
    },
    user_units: { "ark-stream-origin.service": "inactive" },
    listeners: { 7877: "udp 0.0.0.0:7877 users:(ark)", 8790: "tcp 0.0.0.0:8790 users:(ark-modsync)" },
    ufw: { active: true, rules: { 7877: "ALLOW", 8790: "ALLOW" } },
    ...overrides,
  };
}

function baseInput(overrides: Partial<ReadinessInput> = {}): ReadinessInput {
  return {
    secret: { path: "C:\\Users\\Jon\\.openark\\secrets\\asa-rcon-password", present: true, non_empty: true, mode: "600" },
    sshKeyPresent: true,
    artifacts: [{ label: "asa-wave11-payload", path: "x\\asa_payload.dll", present: true, bytes: 1234 }],
    shipDryRuns: { asa: { ok: true, exitCode: 0, tail: "dry-run ok" }, ase: { ok: true, exitCode: 0, tail: "dry run (nothing changed)" } },
    remote: healthyRemote(),
    remoteError: null,
    offline: false,
    ...overrides,
  };
}

describe("tools/verify-rollout-readiness.ts", () => {
  test("parseRolloutArgs defaults to 147.135.6.166 and honors --offline/--out/--strict", () => {
    const def = parseRolloutArgs([]);
    expect(def.host).toBe("147.135.6.166");
    expect(def.offline).toBe(false);
    expect(def.strict).toBe(false);
    const custom = parseRolloutArgs(["--offline", "--strict", "--out", "C:\\tmp\\r.json", "--host", "147.135.6.166"]);
    expect(custom.offline).toBe(true);
    expect(custom.strict).toBe(true);
    expect(custom.out).toBe("C:\\tmp\\r.json");
    expect(() => parseRolloutArgs(["--bogus"])).toThrow("Unknown argument");
  });

  test("checkSecretPresence is stat-only: empty file is not_ready, content never needed", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "rollout-secret-"));
    try {
      const empty = path.join(tmp, "asa-rcon-password");
      writeFileSync(empty, "");
      const emptyCheck = checkSecretPresence(empty);
      expect(emptyCheck.present).toBe(true);
      expect(emptyCheck.non_empty).toBe(false);
      writeFileSync(empty, "x".repeat(20));
      const ok = checkSecretPresence(empty);
      expect(ok.non_empty).toBe(true);
      expect(checkSecretPresence(path.join(tmp, "missing")).present).toBe(false);
      expect(JSON.stringify(ok)).not.toContain("x".repeat(20));
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("parsers: free RAM, df -BG, ss listeners, ufw status", () => {
    expect(parseMemAvailableMb("              total        used        free\ndMem:        63488       20000       30000\nMem:         63488       21000       29000       1000       12345       40000\n")).toEqual({ totalMb: 63488, availableMb: 40000 });
    expect(parseDfBg("/dev/sda1       200G        80G      120G      40% /srv\ntmpfs           32G         0G       32G       0% /run\n")[0]).toMatchObject({ avail_gb: 120, mount: "/srv" });
    const bound = parseListeningPorts("tcp LISTEN 0 4096 0.0.0.0:8790 0.0.0.0:* users:((\"ark-modsync\",pid=1,fd=3))\nudp UNCONN 0 0 0.0.0.0:7877 0.0.0.0:*\n");
    expect(bound[8790]).toContain("8790");
    expect(bound[7877]).toContain("7877"); // UDP ASA game socket reports UNCONN, not LISTEN
    expect(parseUfwStatus("Status: active\n8792/tcp                 ALLOW       Anywhere\n")).toEqual({ active: true, rules: { 8792: "ALLOW" } });
  });

  test("parseRemoteProbe splits marker sections", () => {
    const raw = [
      "__MEM__", "Mem: 63488 21000 29000 1000 12345 40000",
      "__DF__", "/dev/sda1 200G 80G 120G 40% /srv",
      "__UNITS__", "asa-wave9-server.service=active",
      "__USERUNITS__", "ark-stream-origin.service=inactive",
      "__SS__", 'tcp LISTEN 0 4096 0.0.0.0:8790 0.0.0.0:* users:(("ark-modsync",pid=1,fd=3))',
      "__UFW__", "Status: active",
      "__HOST__", "prod-box", "up 3 days",
    ].join("\n");
    const v = parseRemoteProbe(raw);
    expect(v.hostname).toBe("prod-box");
    expect(v.mem_available_mb).toBe(40000);
    expect(v.disk_srv?.avail_gb).toBe(120);
    expect(v.units["asa-wave9-server.service"]).toBe("active");
    expect(v.listeners[8790]).toContain("ark-modsync");
  });

  test("remote probe command is strictly read-only (no restart/mutation verbs)", () => {
    const cmd = buildRemoteProbeCommand();
    for (const banned of ["restart", "systemctl start", "systemctl stop", "enable", "ufw allow", "ufw delete", "daemon-reload", "cp ", "mv ", "install ", "rm ", "scp"]) {
      expect(cmd.toLowerCase()).not.toContain(banned);
    }
    expect(cmd).toContain("systemctl is-active");
    expect(cmd).toContain("ufw status");
    expect(cmd).toContain("free -m");
  });

  test("ready state: healthy remote + closed :8792 (expected pre-rollout) => ready_for_go with warning only", () => {
    const r = evaluateReadiness(baseInput());
    expect(r.ready_for_go).toBe(true);
    expect(r.blockers).toEqual([]);
    expect(r.warnings.some((w) => w.includes("port-8792"))).toBe(true);
    expect(r.rollout_steps_on_go.join("\n")).toContain("8792");
    expect(r.checks.find((c) => c.id === "port-8792")?.status).toBe("warning");
  });

  test("missing secret is a blocker", () => {
    const r = evaluateReadiness(baseInput({ secret: { path: "x", present: false, non_empty: false, mode: "" } }));
    expect(r.ready_for_go).toBe(false);
    expect(r.blockers.some((b) => b.includes("local-secret"))).toBe(true);
    const empty = evaluateReadiness(baseInput({ secret: { path: "x", present: true, non_empty: false, mode: "600" } }));
    expect(empty.ready_for_go).toBe(false);
    expect(empty.blockers.join(" ")).toContain("EMPTY");
  });

  test("low disk and low RAM are blockers; :8792 collision is a blocker", () => {
    const lowDisk = evaluateReadiness(baseInput({ remote: healthyRemote({ disk_srv: { filesystem: "/dev/sda1", size_gb: 200, used_gb: 195, avail_gb: 5, use_pct: 98, mount: "/srv" } }) }));
    expect(lowDisk.ready_for_go).toBe(false);
    expect(lowDisk.blockers.some((b) => b.includes("remote-disk"))).toBe(true);

    const lowRam = evaluateReadiness(baseInput({ remote: healthyRemote({ mem_available_mb: 2000 }) }));
    expect(lowRam.blockers.some((b) => b.includes("remote-ram"))).toBe(true);

    const collision = evaluateReadiness(baseInput({ remote: healthyRemote({ listeners: { 7877: "x", 8790: "x", 8792: 'tcp LISTEN 0 4096 0.0.0.0:8792 users:(("rogue",pid=9,fd=3))' } }) }));
    expect(collision.ready_for_go).toBe(false);
    expect(collision.blockers.some((b) => b.includes("port-8792"))).toBe(true);
  });

  test("offline mode skips remote checks without blocking; unreachable remote blocks", () => {
    const off = evaluateReadiness(baseInput({ offline: true, remote: null, shipDryRuns: { asa: null, ase: null } }));
    expect(off.checks.find((c) => c.id === "remote-probe")?.status).toBe("skip");
    expect(off.ready_for_go).toBe(true);
    const down = evaluateReadiness(baseInput({ remote: null, remoteError: "ssh: connect timeout" }));
    expect(down.ready_for_go).toBe(false);
    expect(down.blockers.some((b) => b.includes("remote-probe"))).toBe(true);
  });

  test("--offline --out writes report atomically (reenews tmp, valid JSON)", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "rollout-out-"));
    try {
      const out = path.join(tmp, "nested", "rollout-readiness.json");
      const proc = Bun.spawnSync(["bun", "asa-render/tools/verify-rollout-readiness.ts", "--offline", "--out", out, "--json"], {
        cwd: path.resolve(import.meta.dir, "..", ".."),
        stdout: "pipe",
        stderr: "pipe",
        env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
      });
      expect(proc.exitCode).toBe(0);
      expect(existsSync(out)).toBe(true);
      const parsed = JSON.parse(readFileSync(out, "utf8")) as { schema: string; ready_for_go: boolean; checks: Array<{ id: string }> };
      expect(parsed.schema).toBe("openark-rollout-readiness/v1");
      expect(parsed.checks.some((c) => c.id === "remote-probe")).toBe(true);
      expect(readdirSync(path.dirname(out)).some((f) => f.includes(".tmp."))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("writeReportAtomic replaces in place via sibling tmp + rename", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "rollout-atomic-"));
    try {
      const out = path.join(tmp, "r.json");
      const report = { schema: "x", ready_for_go: true } as never;
      writeReportAtomic(out, report);
      writeReportAtomic(out, report);
      expect(JSON.parse(readFileSync(out, "utf8")).ready_for_go).toBe(true);
      expect(readdirSync(tmp).some((f) => f.includes(".tmp."))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

// launch-mp-thin.test.ts — Offline unit tests for ASA thin-client & Wave 7 MP-local launcher (arg parsing, VRAM gate, INI apply/restore, launch spec).

import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  MP_INI_BEGIN_MARKER,
  MP_INI_END_MARKER,
  applyMpLocalIniContent,
  applyMpLocalIniFile,
  buildClientLaunchSpec,
  buildExecutionCommand,
  buildServerLaunchSpec,
  defaultBackupPathForIni,
  evaluateGpuAccess,
  evaluateVramGate,
  parseArgs,
  parseNvidiaSmiCsv,
  queryGpuBrokerStatus,
  restoreMpLocalIniFile,
  stripMpLocalIniBlock,
  type GpuBrokerStatus,
} from "./launch-mp-thin";

const tempDirs: string[] = [];

function makeTempDir(): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), "asa-launch-mp-thin-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("launch-mp-thin CLI argument parsing", () => {
  test("parses defaults and mode-specific targets", () => {
    const mp = parseArgs([]);
    expect(mp.mode).toBe("mp-local");
    expect(mp.target).toBe("127.0.0.1:7777");
    expect(mp.withServer).toBe(false);
    expect(mp.saveDir).toBe("ArkLocalPlay");
    expect(mp.virtualUcas).toBe(false);
    expect(mp.dryRun).toBe(false);
    expect(mp.proxyPort).toBe(8088);
    expect(mp.originPort).toBe(8089);

    const mpWithSrv = parseArgs(["--mode", "mp-local", "--with-server", "--server-port", "7788", "--save-dir", "ArkBenchJoin"]);
    expect(mpWithSrv.withServer).toBe(true);
    expect(mpWithSrv.serverPort).toBe(7788);
    expect(mpWithSrv.target).toBe("127.0.0.1:7788");
    expect(mpWithSrv.saveDir).toBe("ArkBenchJoin");

    const sp = parseArgs(["--mode", "singleplayer", "--virtual-ucas", "--dry-run"]);
    expect(sp.mode).toBe("singleplayer");
    expect(sp.target).toBe("TheIsland_WP");
    expect(sp.virtualUcas).toBe(true);
    expect(sp.dryRun).toBe(true);
  });

  test("supports --mode mp-remote --host <IP:7777> with and without --virtual-ucas", () => {
    const remoteVirtual = parseArgs([
      "--mode",
      "mp-remote",
      "--host",
      "34.86.10.20:7777",
      "--virtual-ucas",
    ]);
    expect(remoteVirtual.mode).toBe("mp-remote");
    expect(remoteVirtual.target).toBe("34.86.10.20:7777");
    expect(remoteVirtual.virtualUcas).toBe(true);

    const spec = buildClientLaunchSpec(remoteVirtual, 59_049_790_432);
    expect(spec.args).toContain("-NoBattlEye");
    expect(spec.args).not.toContain("34.86.10.20:7777");
    expect(spec.args).not.toContain("-autoconnect=34.86.10.20:7777");
    expect(spec.env.ASA_ALLOW_LOCAL_MP).toBe("1");
    expect(spec.env.ASA_CONNECT_URL).toBe("34.86.10.20:7777");
    expect(spec.env.ASA_PROF_RUN).toBe("thin_mp-remote");
    expect(spec.env.ASA_VIRTUAL_UCAS_URL).toBe("http://127.0.0.1:8088/ucas/pakchunk99-Windows");

    // Default port 7777 appended if omitted
    const bareIp = parseArgs(["--mode", "mp-remote", "--host", "34.86.10.20"]);
    expect(bareIp.target).toBe("34.86.10.20:7777");
    const localPaksSpec = buildClientLaunchSpec(bareIp);
    expect(localPaksSpec.env.ASA_PROF_RUN).toBe("local_mp-remote");
    expect(localPaksSpec.env.ASA_CONNECT_URL).toBe("34.86.10.20:7777");
    expect(localPaksSpec.env.ASA_VIRTUAL_UCAS_URL).toBeUndefined();

    // Missing --host or combining --with-server is rejected cleanly
    expect(() => parseArgs(["--mode", "mp-remote"])).toThrow(/requires --host/i);
    expect(() => parseArgs(["--mode", "mp-remote", "--host", "34.86.10.20:7777", "--with-server"])).toThrow(
      /--with-server/i,
    );
  });

  test("rejects conflicting INI flags and invalid modes", () => {
    expect(() => parseArgs(["--mp-ini-apply", "--mp-ini-restore"])).toThrow();
    expect(() => parseArgs(["--mode", "invalid"])).toThrow();
    expect(() => parseArgs(["--proxy-port", "99999"])).toThrow();
    expect(() => parseArgs(["--unknown-flag"])).toThrow();
  });
});

describe("RTX 3070 VRAM safety gate", () => {
  test("blocks real launch when free VRAM < 5,000 MiB (e.g. Qwen4 active)", () => {
    const status = parseNvidiaSmiCsv("NVIDIA GeForce RTX 3070, 8192, 6878, 1141\n");
    expect(status.available).toBe(true);
    expect(status.gpuName).toBe("NVIDIA GeForce RTX 3070");
    expect(status.totalMib).toBe(8192);
    expect(status.usedMib).toBe(6878);
    expect(status.freeMib).toBe(1141);

    const gate = evaluateVramGate(status, 5000);
    expect(gate.allowed).toBe(false);
    expect(gate.reason).toContain("1141 MiB");
  });

  test("allows launch when free VRAM >= 5,000 MiB and rejects missing nvidia-smi", () => {
    const free = parseNvidiaSmiCsv("NVIDIA GeForce RTX 3070, 8192, 950, 7242\n");
    expect(evaluateVramGate(free, 5000).allowed).toBe(true);

    const broken = parseNvidiaSmiCsv("");
    expect(evaluateVramGate(broken, 5000).allowed).toBe(false);
  });
});

describe("RTX 3070 GPU Tenant Broker integration", () => {
  test("leases via compute run --need rtx3070 when broker is reachable and card is free (even with resident Qwen4)", () => {
    const broker: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: null,
      jonGame: null,
      tenants: [{ id: "qwen4", vramGb: 6.5, parked: null }],
    };
    const decision = evaluateGpuAccess(broker, null, 5000, undefined);
    expect(decision.allowed).toBe(true);
    expect(decision.strategy).toBe("compute-run-rtx3070");
    expect(decision.brokerReachable).toBe(true);
    expect(decision.reason).toContain("qwen4");

    const opts = parseArgs(["--mode", "singleplayer", "--virtual-ucas"]);
    const spec = buildClientLaunchSpec(opts, 59_049_790_432);
    const cmd = buildExecutionCommand(spec, decision.strategy, "compute.cmd");
    expect(cmd.slice(0, 6)).toEqual(["compute.cmd", "run", "--here", "--need", "rtx3070", "--"]);
    expect(cmd[6]).toBe(spec.exe);
    expect(cmd).toContain("-NoBattlEye");
  });

  test("inherits active lease when launched inside compute run --need rtx3070 and blocks other holders / Jon gaming", () => {
    const heldBySelf: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: { id: "cj-1234", tier: 1, label: "asa-bench", pid: 4242 },
      jonGame: null,
      tenants: [],
    };
    const inherited = evaluateGpuAccess(heldBySelf, null, 5000, "cj-1234");
    expect(inherited.allowed).toBe(true);
    expect(inherited.strategy).toBe("broker-inherited");

    const spec = buildClientLaunchSpec(parseArgs(["--mode", "singleplayer"]));
    expect(buildExecutionCommand(spec, inherited.strategy, "compute.cmd")[0]).toBe(spec.exe);

    const heldByOther = evaluateGpuAccess(heldBySelf, null, 5000, "cj-9999");
    expect(heldByOther.allowed).toBe(false);
    expect(heldByOther.strategy).toBe("blocked");

    const jonPlaying: GpuBrokerStatus = {
      reachable: true,
      url: "http://127.0.0.1:3778",
      holder: null,
      jonGame: [{ pid: 9001, name: "Cyberpunk2077.exe" }],
      tenants: [],
    };
    const blockedJon = evaluateGpuAccess(jonPlaying, null, 5000, undefined);
    expect(blockedJon.allowed).toBe(false);
    expect(blockedJon.strategy).toBe("blocked");
    expect(blockedJon.reason).toContain("Cyberpunk2077.exe");
  });

  test("falls back to nvidia-smi VRAM gate only when broker is unreachable", async () => {
    const offlineFetch = (async () => {
      throw new Error("ECONNREFUSED");
    }) as unknown as typeof fetch;
    const offline = await queryGpuBrokerStatus("http://127.0.0.1:3778", offlineFetch);
    expect(offline.reachable).toBe(false);

    const busyVram = parseNvidiaSmiCsv("NVIDIA GeForce RTX 3070, 8192, 7400, 792\n");
    const blocked = evaluateGpuAccess(offline, busyVram, 5000, undefined);
    expect(blocked.allowed).toBe(false);
    expect(blocked.strategy).toBe("blocked");
    expect(blocked.brokerReachable).toBe(false);

    const freeVram = parseNvidiaSmiCsv("NVIDIA GeForce RTX 3070, 8192, 900, 7292\n");
    const allowed = evaluateGpuAccess(offline, freeVram, 5000, undefined);
    expect(allowed.allowed).toBe(true);
    expect(allowed.strategy).toBe("direct-vram-fallback");
  });
});

describe("Symmetrical MP-local Engine.ini apply & restore", () => {
  test("applies idempotently and restores byte-exact original via backup", () => {
    const dir = makeTempDir();
    const iniPath = path.join(dir, "Engine.ini");
    const original = [
      "[Core.System]",
      "Paths=../../../Engine/Content",
      "",
      "[/Script/Engine.RendererSettings]",
      "r.DefaultFeature.AutoExposure=True",
      "",
    ].join("\r\n");
    writeFileSync(iniPath, original, "utf8");

    const r1 = applyMpLocalIniFile(iniPath);
    expect(r1.applied).toBe(true);
    expect(r1.createdBackup).toBe(true);
    expect(existsSync(defaultBackupPathForIni(iniPath))).toBe(true);

    const appliedOnce = readFileSync(iniPath, "utf8");
    expect(appliedOnce).toContain("[Core.System]");
    expect(appliedOnce).toContain("r.DefaultFeature.AutoExposure=True");
    // Must NEVER inject DefaultPlatformService=Null or OnlineEngineInterfaceImpl (breaks server UDP bind).
    expect(appliedOnce).not.toContain("DefaultPlatformService=Null");
    expect(appliedOnce).not.toContain("OnlineEngineInterfaceImpl");
    expect(appliedOnce).toContain("[/Script/Engine.Engine]");
    expect(appliedOnce).toContain("[/Script/Engine.GameEngine]");
    expect(appliedOnce).toContain("[/Script/ShooterGame.ShooterEngine]");
    expect(appliedOnce).toContain("!NetDriverDefinitions=ClearArray");
    expect(appliedOnce).toContain("IpNetDriver");
    expect(appliedOnce).toContain('NetConnectionClassName="/Script/OnlineSubsystemUtils.IpConnection"');
    expect(appliedOnce).toContain("net.AllowEncryption=0");
    expect(appliedOnce).toContain("net.IgnoreNetworkChecksumMismatch=1");

    // Second apply is idempotent (no duplicate block, backup remains pristine original)
    const r2 = applyMpLocalIniFile(iniPath);
    expect(r2.createdBackup).toBe(false);
    const appliedTwice = readFileSync(iniPath, "utf8");
    expect(appliedTwice).toBe(appliedOnce);
    expect(appliedTwice.split(MP_INI_BEGIN_MARKER).length - 1).toBe(1);
    expect(appliedTwice.split(MP_INI_END_MARKER).length - 1).toBe(1);

    // Restore brings back exact original bytes and removes backup file
    const rr = restoreMpLocalIniFile(iniPath);
    expect(rr).toEqual({ restored: true, method: "backup" });
    expect(readFileSync(iniPath, "utf8")).toBe(original);
    expect(existsSync(defaultBackupPathForIni(iniPath))).toBe(false);
  });

  test("falls back to marker-block stripping if backup file was deleted", () => {
    const dir = makeTempDir();
    const iniPath = path.join(dir, "Engine.ini");
    const original = "[UserCustom]\r\nFoo=Bar\r\n";
    writeFileSync(iniPath, applyMpLocalIniContent(original), "utf8");

    const rr = restoreMpLocalIniFile(iniPath);
    expect(rr).toEqual({ restored: true, method: "strip-block" });
    const restored = readFileSync(iniPath, "utf8");
    expect(restored).toBe(original);
    expect(stripMpLocalIniBlock(restored)).toBe(original);
  });
});

describe("buildClientLaunchSpec & buildServerLaunchSpec", () => {
  test("wires ASA_ALLOW_LOCAL_MP + ASA_CONNECT_URL (never positional IP or -autoconnect=) and ASA_VIRTUAL_UCAS_* cleanly", () => {
    const mpVirtual = parseArgs([
      "--mode",
      "mp-local",
      "--target",
      "127.0.0.1:7777",
      "--virtual-ucas",
      "--proxy-port",
      "8088",
      "--overlay-path",
      "C:\\tmp\\pakchunk99-Windows.hdr",
      "--overlay-offset",
      "59049073296",
    ]);
    const spec = buildClientLaunchSpec(mpVirtual, 59_049_790_432);
    expect(spec.args).not.toContain("127.0.0.1:7777");
    expect(spec.args).not.toContain("-autoconnect=127.0.0.1:7777");
    expect(spec.args).toContain("-NoBattlEye");
    expect(spec.env.ASA_ALLOW_LOCAL_MP).toBe("1");
    expect(spec.env.ASA_CONNECT_URL).toBe("127.0.0.1:7777");
    expect(spec.env.ASA_VIRTUAL_UCAS_URL).toBe(
      "http://127.0.0.1:8088/ucas/pakchunk99-Windows",
    );
    expect(spec.env.ASA_VIRTUAL_UCAS_SIZE).toBe("59049790432");
    expect(spec.env.ASA_VIRTUAL_UCAS_FILE).toBe("pakchunk99-Windows.ucas");
    expect(spec.env.ASA_VIRTUAL_UCAS_OVERLAY_PATH).toBe("C:\\tmp\\pakchunk99-Windows.hdr");
    expect(spec.env.ASA_VIRTUAL_UCAS_OVERLAY_OFFSET).toBe("59049073296");

    // Without --virtual-ucas, zero ASA_VIRTUAL_UCAS_* env vars are set
    const spLocal = parseArgs(["--mode", "singleplayer"]);
    const spSpec = buildClientLaunchSpec(spLocal);
    expect(spSpec.args).toContain("TheIsland_WP");
    expect(spSpec.args).not.toContain("-autoconnect=127.0.0.1:7777");
    expect(spSpec.args).toContain("-NoBattlEye");
    expect(spSpec.env.ASA_ALLOW_LOCAL_MP).toBeUndefined();
    expect(spSpec.env.ASA_CONNECT_URL).toBeUndefined();
    expect(spSpec.env.ASA_VIRTUAL_UCAS_URL).toBeUndefined();
    expect(spSpec.env.ASA_VIRTUAL_UCAS_SIZE).toBeUndefined();
  });

  test("builds Wave 9 server launch spec with ASA_ALLOW_LOCAL_MP=1 and isolated AltSaveDirectoryName", () => {
    const opts = parseArgs([
      "--mode",
      "mp-local",
      "--with-server",
      "--save-dir",
      "ArkLocalPlay",
      "--server-port",
      "7777",
      "--rcon-port",
      "32330",
    ]);
    const srv = buildServerLaunchSpec(opts);
    expect(srv.exe).toContain("ArkAscendedServer.exe");
    expect(srv.args[0]).toContain("TheIsland_WP?listen?Port=7777");
    expect(srv.args[0]).toContain("AltSaveDirectoryName=ArkLocalPlay");
    expect(srv.args).toContain("-AltSaveDirectoryName=ArkLocalPlay");
    expect(srv.args).toContain("-NoBattlEye");
    expect(srv.env.ASA_ALLOW_LOCAL_MP).toBe("1");
    expect(srv.env.ASA_PAYLOAD_DIR).toBe(srv.win64Dir);
  });
});

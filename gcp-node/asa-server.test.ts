// asa-server.test.ts — Offline unit tests for CPU-only Wave 9 GCP ASA Dedicated Server CLI (safety, firewall, Spot/STANDARD/disk, systemd, watch-run ssh).
import { describe, expect, test } from "bun:test";
import {
  ASA_SERVER_FIREWALL_RULES,
  buildFirewallArgs,
  buildRemoteProvisionScript,
  buildServerRecordArgs,
  buildSystemdServiceUnit,
  buildVmCreateArgs,
  buildWatchRunSshArgs,
  DEFAULT_DISK_GB,
  DEFAULT_MACHINE,
  DEFAULT_MAX_HOURS,
  DEFAULT_NETWORK_TIER,
  DEFAULT_RCON_PORT,
  DEFAULT_SAVE_DIR,
  DEFAULT_ZONE,
  DISK_NAME,
  estimateHourlyCostUsd,
  FW_NAME,
  normalizeCidrEntry,
  parseAllowIps,
  parseArgs,
  validateCpuOnlyMachine,
  VM_NAME,
} from "./asa-server";

describe("asa-server CLI defaults & CPU-only enforcement", () => {
  test("defaults to us-east4-a, e2-standard-4 Spot, STANDARD tier, 40 GB disk, 12h cap, RCON 27020", () => {
    const opts = parseArgs(["up"]);
    expect(opts.cmd).toBe("up");
    expect(opts.zone).toBe(DEFAULT_ZONE);
    expect(opts.zone).toBe("us-east4-a");
    expect(opts.machine).toBe(DEFAULT_MACHINE);
    expect(opts.machine).toBe("e2-standard-4");
    expect(opts.networkTier).toBe(DEFAULT_NETWORK_TIER);
    expect(opts.networkTier).toBe("STANDARD");
    expect(opts.diskGb).toBe(DEFAULT_DISK_GB);
    expect(opts.diskGb).toBe(40);
    expect(opts.maxHours).toBe(DEFAULT_MAX_HOURS);
    expect(opts.maxHours).toBe(12);
    expect(opts.rconPort).toBe(DEFAULT_RCON_PORT);
    expect(opts.rconPort).toBe(27020);
    expect(opts.saveDir).toBe(DEFAULT_SAVE_DIR);
    expect(opts.saveDir).toBe("ArkCloudIsland");
    expect(opts.spot).toBe(true);
  });

  test("strictly forbids cloud GPU machine types", () => {
    expect(() => validateCpuOnlyMachine("g2-standard-4")).toThrow(/GPU machine type/i);
    expect(() => validateCpuOnlyMachine("g2-standard-8")).toThrow(/GPU machine type/i);
    expect(() => validateCpuOnlyMachine("a2-highgpu-1g")).toThrow(/GPU machine type/i);
    expect(() => parseArgs(["up", "--machine", "g2-standard-8"])).toThrow(/GPU machine type/i);
    expect(validateCpuOnlyMachine("e2-standard-4")).toBe("e2-standard-4");
    expect(validateCpuOnlyMachine("e2-standard-8")).toBe("e2-standard-8");
  });

  test("parses multi-word rcon subcommand and rejects empty rcon", () => {
    const r = parseArgs(["rcon", "ServerChat", "hello", "from", "Detroit"]);
    expect(r.cmd).toBe("rcon");
    expect(r.rconCommand).toBe("ServerChat hello from Detroit");
    expect(() => parseArgs(["rcon"])).toThrow(/requires a command/i);
  });
});

describe("asa-server firewall & cost/lifecycle safety", () => {
  test("enforces strict /32 CIDR by default and forbids 0.0.0.0/0 unless explicitly in --allow-ips", () => {
    expect(normalizeCidrEntry("73.145.22.10")).toBe("73.145.22.10/32");
    expect(normalizeCidrEntry("73.145.22.10/32")).toBe("73.145.22.10/32");
    expect(() => normalizeCidrEntry("0.0.0.0/0", false)).toThrow(/Wildcard CIDR/i);
    expect(() => normalizeCidrEntry("999.1.1.1", false)).toThrow(/octet/i);

    expect(parseAllowIps("73.145.22.10, 198.51.100.4/32")).toEqual([
      "73.145.22.10/32",
      "198.51.100.4/32",
    ]);

    const fwArgs = buildFirewallArgs("create", "noisemaker-compute", ["73.145.22.10/32"]);
    expect(fwArgs).toContain(FW_NAME);
    expect(fwArgs).toContain("--project=noisemaker-compute");
    expect(fwArgs).toContain("--source-ranges=73.145.22.10/32");
    expect(fwArgs).toContain(`--rules=${ASA_SERVER_FIREWALL_RULES}`);
    expect(ASA_SERVER_FIREWALL_RULES).toBe("tcp:22,tcp:27020,udp:7777-7778,udp:27015");
    expect(fwArgs).toContain(`--target-tags=${FW_NAME}`);
  });

  test("builds CPU-only Spot VM args with STANDARD tier, 40 GB persistent disk, and 12h STOP cap", () => {
    const opts = parseArgs(["up"]);
    const createArgs = buildVmCreateArgs(opts, "noisemaker-compute", true, "/tmp/keys.txt");
    expect(createArgs).toContain(VM_NAME);
    expect(createArgs).toContain("--project=noisemaker-compute");
    expect(createArgs).toContain("--zone=us-east4-a");
    expect(createArgs).toContain("--machine-type=e2-standard-4");
    expect(createArgs).toContain("--provisioning-model=SPOT");
    expect(createArgs).toContain("--max-run-duration=12h");
    expect(createArgs).toContain("--instance-termination-action=STOP");
    expect(createArgs).toContain("--network-interface=network-tier=STANDARD,subnet=default");
    expect(createArgs).toContain(
      `--create-disk=name=${DISK_NAME},size=40GB,type=pd-balanced,image-family=ubuntu-2404-lts-amd64,image-project=ubuntu-os-cloud,boot=yes,auto-delete=no`,
    );
    expect(createArgs.join(" ")).not.toContain("--accelerator");

    // Re-attaching existing persistent disk preserves saves
    const reuseArgs = buildVmCreateArgs(opts, "noisemaker-compute", false);
    expect(reuseArgs).toContain(`--disk=name=${DISK_NAME},boot=yes,auto-delete=no`);
  });

  test("records compute gcp lifecycle and estimates ~$0.05-0.08/hr for e2-standard-4 Spot in us-east4-a", () => {
    const opts = parseArgs(["up"]);
    const rec = buildServerRecordArgs("up", opts);
    expect(rec).toContain("gcp");
    expect(rec).toContain("record");
    expect(rec).toContain("--event");
    expect(rec).toContain("up");
    expect(rec).toContain("--name");
    expect(rec).toContain(VM_NAME);
    expect(rec).toContain("--zone");
    expect(rec).toContain("us-east4-a");
    expect(rec).toContain("--machine");
    expect(rec).toContain("e2-standard-4");
    expect(rec).toContain("--disk-gb");
    expect(rec).toContain("40");
    expect(rec).toContain("--spot");

    const cost = estimateHourlyCostUsd("e2-standard-4", 40, "us-east4-a");
    expect(cost.totalUsdH).toBeGreaterThan(0.04);
    expect(cost.totalUsdH).toBeLessThan(0.09);
  });

  test("uses watch-run ssh with stall/timeout guards so detached Proton daemons never hang pipes", () => {
    const argv = buildWatchRunSshArgs("34.86.10.20", "systemctl status asa-wave9-server.service", {
      stallSec: 60,
      timeoutSec: 120,
      sshUser: "Jk101",
      watchRunBin: "watch-run.exe",
    });
    expect(argv[0]).toBe("watch-run.exe");
    expect(argv[1]).toBe("ssh");
    expect(argv).toContain("--stall");
    expect(argv).toContain("60s");
    expect(argv).toContain("--timeout");
    expect(argv).toContain("120s");
    expect(argv).toContain("--kill-after");
    expect(argv).toContain("Jk101@34.86.10.20");
    const sepIdx = argv.indexOf("--");
    expect(sepIdx).toBeGreaterThan(0);
    expect(argv[sepIdx + 1]).toBe("systemctl status asa-wave9-server.service");
  });
});

describe("asa-server systemd unit & remote provisioner generation", () => {
  test("systemd unit wires GE-Proton, Wave 9 DLL overrides, ASA_ALLOW_LOCAL_MP=1, RCON 27020, and clean SaveWorld ExecStop", () => {
    const opts = parseArgs(["up"]);
    const unit = buildSystemdServiceUnit(opts, "Jk101");
    expect(unit).toContain("Environment=STEAM_COMPAT_DATA_PATH=/opt/asa-proton-compat/2430930");
    expect(unit).toContain("Environment=STEAM_COMPAT_APP_ID=2430930");
    expect(unit).toContain("Environment=PROTONFIXES_DISABLE=1");
    expect(unit).toContain("Environment=WINEDLLOVERRIDES=version=n,b");
    expect(unit).toContain("Environment=ASA_ALLOW_LOCAL_MP=1");
    expect(unit).toContain("Environment=AWS_EC2_METADATA_DISABLED=true");
    // Ensure ExecStart is a single line with zero accidental embedded newlines
    const execStartLine = unit.split("\n").find((l) => l.startsWith("ExecStart=")) ?? "";
    expect(execStartLine).toContain("waitforexitandrun ./ArkAscendedServer.exe");
    expect(execStartLine).not.toContain("\r");
    expect(unit).toContain("RCONEnabled=True?RCONPort=27020");
    expect(unit).toContain("AltSaveDirectoryName=ArkCloudIsland");
    // ServerAdminPassword must remain LAST in the map URL (ASA greedy URL parser)
    expect(unit).toMatch(/SessionName=JonWave9Cloud\?ServerAdminPassword=asacloudplay"/);
    expect(unit).toContain("waitforexitandrun ./ArkAscendedServer.exe");
    expect(unit).toContain("rcon.ts save-and-exit");
    expect(unit).toContain("Restart=on-failure");
  });

  test("remote provision script downloads AppID 2430930 (win64), installs GE-Proton, Wave 9 DLLs, and safe Engine.ini", () => {
    const opts = parseArgs(["up"]);
    const script = buildRemoteProvisionScript(opts, "Jk101");
    expect(script).toContain("+@sSteamCmdForcePlatformType");
    expect(script).toContain("+@sSteamCmdForcePlatformBitness");
    expect(script).toContain('"2430930"');
    expect(script).toContain("proton-ge-custom");
    expect(script).toContain("libvulkan1");
    expect(script).toContain("VERSION.dll");
    expect(script).toContain("asa_payload.dll");
    expect(script).toContain("net.AllowEncryption=0");
    expect(script).not.toContain("DefaultPlatformService=Null");
    expect(script).toContain("asa-wave9-server.service");
  });
});

// cloud-play.test.ts — Offline unit tests proving quota guard, budget floor, /32 firewall lockdown, pricing math, dual auto-stop safety nets, and Sunshine/Proton provisioner invariants ($0.00 GCP).
import { describe, expect, test } from "bun:test";
import {
  buildCloudPlayRecordArgs,
  buildDiskCreateArgs,
  buildDryRunPlan,
  buildFirewallArgs,
  buildVmCreateArgs,
  buildZoneFallbackOrder,
  calculateCostEstimate,
  DEFAULT_DISK_GB,
  DEFAULT_IDLE_MIN,
  DEFAULT_MACHINE,
  DEFAULT_MAX_HOURS,
  DEFAULT_MIN_CREDIT_USD,
  DEFAULT_NETWORK_TIER,
  DEFAULT_ZONE,
  DISK_NAME,
  evaluateQuotaAndBudgetGuard,
  FW_NAME,
  parseArgs,
  parseGcloudInstancesJson,
  regionFromZone,
  SUNSHINE_FIREWALL_RULES,
  validateSingleHostCidr,
  VM_NAME,
  type GcpFlightSnapshot,
} from "./cloud-play";
import {
  buildAsaServerServiceUnit,
  buildClientLaunchScript,
  buildIdleWatchdogScript,
  buildIdleWatchdogSystemdUnits,
  buildRconSaveExitScript,
  buildSunshineAppsJson,
  buildSunshineConfig,
  buildSynthetic1080p120EdidBytes,
  buildXorgHeadlessConfig,
  MP_LOCAL_ENGINE_INI_BLOCK,
} from "./sunshine-provision";

function makeSnapshot(overrides: Partial<GcpFlightSnapshot> = {}): GcpFlightSnapshot {
  return {
    project: "noisemaker-compute",
    instances: [],
    gpuQuotaUsed: 0,
    gpuQuotaLimit: 1,
    remainingCreditUsd: 147.15,
    creditTotalUsd: 152.92,
    floorUsd: 5,
    burnUsdH: 0,
    probedAt: "2026-12-09T18:00:00.000Z",
    warnings: [],
    ...overrides,
  };
}

describe("gcp-node cloud-play quota & budget guards", () => {
  test("refuses launch when qwen4-smart0 occupies 1/1 NVIDIA L4 quota and prints holder details", () => {
    const rawGcloud = JSON.stringify([
      {
        name: "qwen4-smart0",
        zone: "https://www.googleapis.com/compute/v1/projects/noisemaker-compute/zones/us-east4-a",
        status: "RUNNING",
        machineType: "https://www.googleapis.com/compute/v1/projects/noisemaker-compute/zones/us-east4-a/machineTypes/g2-standard-16",
        guestAccelerators: [
          {
            acceleratorCount: 1,
            acceleratorType: "https://www.googleapis.com/compute/v1/projects/noisemaker-compute/zones/us-east4-a/acceleratorTypes/nvidia-l4",
          },
        ],
        networkInterfaces: [{ accessConfigs: [{ natIP: "35.236.220.226" }] }],
        resourceStatus: { scheduling: { terminationTimestamp: "2026-12-09T21:30:15.189497Z" } },
      },
    ]);
    const instances = parseGcloudInstancesJson(rawGcloud);
    expect(instances).toHaveLength(1);
    expect(instances[0].name).toBe("qwen4-smart0");
    expect(instances[0].gpuCount).toBe(1);
    expect(instances[0].gpuType).toBe("nvidia-l4");

    const snap = makeSnapshot({ instances, gpuQuotaUsed: 1, gpuQuotaLimit: 1, burnUsdH: 0.7239 });
    const opts = parseArgs(["up", "--zone", "us-east4-a", "--machine", "g2-standard-8"]);
    const guard = evaluateQuotaAndBudgetGuard(snap, opts);

    expect(guard.allowed).toBe(false);
    expect(guard.blockers.length).toBe(1);
    expect(guard.blockers[0]).toContain("1/1 NVIDIA L4");
    expect(guard.blockers[0]).toContain("qwen4-smart0");
    expect(guard.blockers[0]).toContain("g2-standard-16");
    expect(guard.blockers[0]).toContain("us-east4-a");
    expect(guard.blockers[0]).toContain("4:30 PM");
  });

  test("allows launch when 0/1 L4 GPUs are in use and credit is comfortably above $5 floor", () => {
    const snap = makeSnapshot({ gpuQuotaUsed: 0, gpuQuotaLimit: 1, remainingCreditUsd: 147.15 });
    const opts = parseArgs(["up", "--zone", "us-east4-a", "--machine", "g2-standard-8"]);
    const guard = evaluateQuotaAndBudgetGuard(snap, opts);

    expect(guard.allowed).toBe(true);
    expect(guard.blockers).toHaveLength(0);
    expect(guard.usableCreditUsd).toBe(142.15);
  });

  test("allows start when ark-cloud-play exists in TERMINATED state and no external GPU VM runs", () => {
    const snap = makeSnapshot({
      gpuQuotaUsed: 0,
      gpuQuotaLimit: 1,
      instances: [
        {
          name: VM_NAME,
          zone: "us-east4-a",
          status: "TERMINATED",
          machine: "g2-standard-8",
          ip: null,
          gpuCount: 1,
          gpuType: "nvidia-l4",
          endsAt: null,
          created: "2026-12-09T18:00:00Z",
        },
      ],
    });
    const opts = parseArgs(["start", "--zone", "us-east4-a"]);
    const guard = evaluateQuotaAndBudgetGuard(snap, opts);
    expect(guard.allowed).toBe(true);
  });

  test("blocks launch when remaining credit is at/below $5 floor or cannot cover max-hours session", () => {
    const opts = parseArgs(["up", "--zone", "us-east4-a", "--machine", "g2-standard-8", "--max-hours", "3"]);

    const atFloor = evaluateQuotaAndBudgetGuard(makeSnapshot({ remainingCreditUsd: 5.0 }), opts);
    expect(atFloor.allowed).toBe(false);
    expect(atFloor.blockers[0]).toContain("at or below safety floor");

    const nearFloor = evaluateQuotaAndBudgetGuard(makeSnapshot({ remainingCreditUsd: 5.9 }), opts);
    expect(nearFloor.allowed).toBe(false);
    expect(nearFloor.blockers[0]).toContain("too close to $5.00 floor");
  });
});

describe("gcp-node cloud-play /32 firewall lockdown", () => {
  test("normalizes valid public IPv4 to /32 and rejects 0.0.0.0/0, wide CIDRs, and private ranges", () => {
    expect(validateSingleHostCidr("38.81.233.222")).toBe("38.81.233.222/32");
    expect(validateSingleHostCidr("38.81.233.222/32")).toBe("38.81.233.222/32");

    for (const bad of [
      "",
      "0.0.0.0/0",
      "38.81.233.0/24",
      "38.81.0.0/16",
      "127.0.0.1/32",
      "10.0.0.5/32",
      "192.168.1.50",
      "172.16.0.10/32",
      "256.1.2.3/32",
      "not-an-ip",
    ]) {
      expect(() => validateSingleHostCidr(bad)).toThrow();
    }
  });

  test("buildFirewallArgs locks Sunshine + SSH ports strictly to /32 and never emits 0.0.0.0/0", () => {
    const createArgs = buildFirewallArgs("create", "noisemaker-compute", "38.81.233.222");
    expect(createArgs).toContain(FW_NAME);
    expect(createArgs).toContain("--source-ranges=38.81.233.222/32");
    expect(createArgs).toContain(`--rules=${SUNSHINE_FIREWALL_RULES}`);
    expect(createArgs.join(" ")).not.toContain("0.0.0.0/0");

    const updateArgs = buildFirewallArgs("update", "noisemaker-compute", "38.81.233.222/32");
    expect(updateArgs).toContain("update");
    expect(updateArgs).toContain("--source-ranges=38.81.233.222/32");
  });
});

describe("gcp-node cloud-play pricing, persistent disk, CLI args & dry-run plan", () => {
  test("computes exact verified live Cloud Billing Catalog rates for g2-standard-4 vs g2-standard-8", () => {
    const std8East4 = calculateCostEstimate(
      {
        zone: "us-east4-a",
        machine: "g2-standard-8",
        spot: true,
        diskGb: 100,
        maxHours: 3,
        minCreditUsd: 5,
      },
      147.15,
    );
    // us-east4 Spot: 8*0.01388 + 32*0.001626 + 0.3110 = 0.474072
    expect(std8East4.linuxComputeGpuUsdH).toBeCloseTo(0.4741, 4);
    // + 100GB pd-balanced ($11/730 = 0.015068) + Spot IP ($0.0025) = 0.49164
    expect(std8East4.linuxAllInVmUsdH).toBeCloseTo(0.4916, 3);
    expect(std8East4.windowsLicenseUsdH).toBeCloseTo(0.368, 3);
    expect(std8East4.stoppedDiskUsdMonth).toBe(11);
    expect(std8East4.usableCreditUsd).toBe(142.15);
    expect(std8East4.freeHoursComputeOnlyToFloor).toBeGreaterThan(285);
    expect(std8East4.latencyFloorMs.totalNetworkPlusCodecMs).toBe(28); // 21 RTT + 4 NVENC + 3 NVDEC

    const std4Central1 = calculateCostEstimate(
      {
        zone: "us-central1-a",
        machine: "g2-standard-4",
        spot: true,
        diskGb: 100,
        maxHours: 3,
        minCreditUsd: 5,
      },
      147.15,
    );
    // us-central1 Spot: 4*0.01495 + 16*0.001751 + 0.3352 = 0.423016
    expect(std4Central1.linuxComputeGpuUsdH).toBeCloseTo(0.423, 4);
    expect(std4Central1.stoppedDiskUsdMonth).toBe(10);
    expect(std4Central1.stoppedDiskUsdH).toBeCloseTo(0.0137, 4);
    expect(std4Central1.windowsLicenseUsdH).toBeCloseTo(0.184, 3);
    expect(std4Central1.latencyFloorMs.totalNetworkPlusCodecMs).toBe(29); // 22 RTT + 4 + 3
  });

  test("builds persistent-disk create, Spot STOP VM create, and compute gcp record args cleanly", () => {
    const opts = parseArgs(["up", "--zone", "us-east4-a", "--machine", "g2-standard-8", "--max-hours", "3"]);
    expect(opts.networkTier).toBe("STANDARD");
    const diskArgs = buildDiskCreateArgs(opts, "noisemaker-compute");
    expect(diskArgs).toContain(DISK_NAME);
    expect(diskArgs).toContain(`--size=${DEFAULT_DISK_GB}GB`);
    expect(diskArgs).toContain("--type=pd-balanced");
    expect(diskArgs).toContain("--image-family=ubuntu-2404-lts-amd64");

    const vmArgs = buildVmCreateArgs(opts, "noisemaker-compute");
    expect(vmArgs).toContain(VM_NAME);
    expect(vmArgs).toContain("--machine-type=g2-standard-8");
    expect(vmArgs).toContain("--provisioning-model=SPOT");
    expect(vmArgs).toContain("--network-interface=network-tier=STANDARD,subnet=default");
    expect(vmArgs).toContain("--max-run-duration=3h");
    expect(vmArgs).toContain("--instance-termination-action=STOP");
    expect(vmArgs).toContain(`--disk=name=${DISK_NAME},boot=yes,auto-delete=no`);
    expect(vmArgs).toContain("--maintenance-policy=TERMINATE");
    expect(vmArgs.join(" ")).not.toContain("qwen4-heal");

    // Atomic inline disk creation avoids orphan disks on Spot stockout failover
    const inlineArgs = buildVmCreateArgs(opts, "noisemaker-compute", "/tmp/ssh-keys.txt", true);
    expect(inlineArgs).toContain(
      `--create-disk=name=${DISK_NAME},size=${DEFAULT_DISK_GB}GB,type=pd-balanced,image-family=ubuntu-2404-lts-amd64,image-project=ubuntu-os-cloud,boot=yes,auto-delete=no`,
    );
    expect(inlineArgs).toContain("--metadata-from-file=ssh-keys=/tmp/ssh-keys.txt");

    // Zone fallback keeps preferred zone first and covers all low-latency Detroit L4 zones
    expect(buildZoneFallbackOrder("us-east4-a")).toEqual([
      "us-east4-a",
      "us-east4-c",
      "us-central1-a",
      "us-central1-b",
      "us-central1-c",
    ]);
    expect(buildZoneFallbackOrder("us-central1-b")[0]).toBe("us-central1-b");

    const recUp = buildCloudPlayRecordArgs("up", opts);
    expect(recUp).toContain("gcp");
    expect(recUp).toContain("record");
    expect(recUp).toContain("--event");
    expect(recUp).toContain("up");
    expect(recUp).toContain("--name");
    expect(recUp).toContain(VM_NAME);
    expect(recUp).toContain("--spot");
    expect(recUp).toContain("--project-tag");
    expect(recUp).toContain("ark");
    expect(recUp).toContain("--json");
  });

  test("buildDryRunPlan enforces $0.00 spend, /32 firewall, and both auto-stop safety nets", () => {
    const opts = parseArgs(["dry-run", "--zone", "us-east4-a", "--machine", "g2-standard-8", "--max-hours", "3", "--idle-min", "15"]);
    const snap = makeSnapshot({
      gpuQuotaUsed: 1,
      gpuQuotaLimit: 1,
      instances: [
        {
          name: "qwen4-smart0",
          zone: "us-east4-a",
          status: "RUNNING",
          machine: "g2-standard-16",
          ip: "35.236.220.226",
          gpuCount: 1,
          gpuType: "nvidia-l4",
          endsAt: "2026-12-09T21:30:15Z",
          created: "2026-12-09T15:30:12Z",
        },
      ],
    });
    const plan = buildDryRunPlan(opts, snap, "38.81.233.222");
    expect(plan.dryRun).toBe(true);
    expect(plan.gcpSpendUsd).toBe(0);
    expect(plan.launchReady).toBe(false);
    expect(plan.security.firewallSourceCidr).toBe("38.81.233.222/32");
    expect(plan.security.allowsWildcardZeroCidr).toBe(false);
    expect(plan.autoStopSafetyNets.inVmIdleWatchdog.idleMin).toBe(15);
    expect(plan.autoStopSafetyNets.gcpHardCap.maxRunDuration).toBe("3h");
    expect(plan.autoStopSafetyNets.gcpHardCap.terminationAction).toBe("STOP");
    expect(plan.machineComparison["g2-standard-4"].linuxSpotVmUsdH).toBeLessThan(
      plan.machineComparison["g2-standard-8"].linuxSpotVmUsdH,
    );
  });

  test("parseArgs validates defaults and rejects unsafe bounds", () => {
    const d = parseArgs(["dry-run"]);
    expect(d.zone).toBe(DEFAULT_ZONE);
    expect(d.machine).toBe(DEFAULT_MACHINE);
    expect(d.maxHours).toBe(DEFAULT_MAX_HOURS);
    expect(d.idleMin).toBe(DEFAULT_IDLE_MIN);
    expect(d.diskGb).toBe(DEFAULT_DISK_GB);
    expect(d.networkTier).toBe(DEFAULT_NETWORK_TIER);
    expect(d.networkTier).toBe("STANDARD");
    expect(d.minCreditUsd).toBe(DEFAULT_MIN_CREDIT_USD);
    expect(regionFromZone("us-east4-a")).toBe("us-east4");

    expect(() => parseArgs(["up", "--max-hours", "48"])).toThrow();
    expect(() => parseArgs(["up", "--idle-min", "1"])).toThrow();
    expect(() => parseArgs(["up", "--machine", "a2-highgpu-1g"])).toThrow();
    expect(() => parseArgs(["up", "--zone", "badzone"])).toThrow();
    expect(() => parseArgs(["nuke"])).toThrow();
  });
});

describe("gcp-node sunshine-provision headless NVENC, GE-Proton & idle watchdog invariants", () => {
  test("synthetic 1080p120 EDID has valid header and zero mod-256 checksum", () => {
    const edid = buildSynthetic1080p120EdidBytes();
    expect(edid.length).toBe(128);
    expect(Array.from(edid.slice(0, 8))).toEqual([0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    const checksum = edid.reduce((s, b) => (s + b) & 0xff, 0);
    expect(checksum).toBe(0);
  });

  test("Xorg + Sunshine configs enable headless 1920x1080@120 + HEVC/AV1 NVENC", () => {
    const xorg = buildXorgHeadlessConfig(1920, 1080, 120);
    expect(xorg).toContain('Driver         "nvidia"');
    expect(xorg).toContain('ConnectedMonitor" "DFP-0"');
    expect(xorg).toContain("CustomEDID");
    expect(xorg).toContain("1920x1080_120");

    const sun = buildSunshineConfig();
    expect(sun).toContain("encoder = nvenc");
    expect(sun).toContain("nvenc_preset = 1");
    expect(sun).toContain("hevc_mode = 2");
    expect(sun).toContain("av1_mode = 2");
    expect(sun).toContain("port = 47989");

    const apps = JSON.parse(buildSunshineAppsJson());
    expect(apps.env.PROTON_ENABLE_NVAPI).toBe("1");
    expect(apps.env.ASA_ALLOW_LOCAL_MP).toBe("1");
    expect(apps.env.ASA_CONNECT_URL).toBe("127.0.0.1:7777");
    expect(apps.apps[0].name).toContain("Wave 9 Loopback");
  });

  test("Wave 9 server service, slim client script, RCON helper, and idle watchdog preserve loopback & save safety", () => {
    const serverUnit = buildAsaServerServiceUnit({ saveDir: "ArkCloudPlay", rconPassword: "secret" });
    expect(serverUnit).toContain("ASA_ALLOW_LOCAL_MP=1");
    expect(serverUnit).toContain("WINEDLLOVERRIDES=version=n,b");
    expect(serverUnit).toContain("ServerAdminPassword=secret\""); // greedy parser: must be LAST in map URL
    expect(serverUnit).toContain("rcon-save-exit.ts save-and-exit");

    const clientSh = buildClientLaunchScript();
    expect(clientSh).toContain("PROTON_ENABLE_NVAPI=1");
    expect(clientSh).toContain("ASA_ALLOW_LOCAL_MP=1");
    expect(clientSh).toContain('ASA_CONNECT_URL="127.0.0.1:7777"');
    expect(clientSh).toContain("-NoBattlEye");

    const rconTs = buildRconSaveExitScript();
    expect(rconTs).toContain('sendRcon("SaveWorld"');
    expect(rconTs).toContain('sendRcon("DoExit"');

    const watchdog = buildIdleWatchdogScript({ idleMin: 15 });
    expect(watchdog).toContain("47998|47999|48000|48010");
    expect(watchdog).toContain("rcon-save-exit.ts");
    expect(watchdog).toContain('"/sbin/shutdown", "-h", "now"');

    const units = buildIdleWatchdogSystemdUnits({ idleMin: 15 });
    expect(units.timer).toContain("OnUnitActiveSec=60s");
    expect(units.service).toContain("ARK_IDLE_MIN=15");
    expect(units.xorgService).toContain("/etc/X11/xorg-nvidia-headless.conf");
    expect(units.openboxService).toContain("After=ark-xorg.service");
    expect(units.sunshineService).toContain("After=ark-xorg.service");
    expect(watchdog).toContain("/home/");
    expect(watchdog).not.toContain("C:\\Users");

    // Symmetrical Engine.ini override must NEVER set DefaultPlatformService=Null
    expect(MP_LOCAL_ENGINE_INI_BLOCK).not.toContain("DefaultPlatformService=Null");
    expect(MP_LOCAL_ENGINE_INI_BLOCK).toContain("net.AllowEncryption=0");
  });
});

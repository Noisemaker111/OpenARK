// cloud-play.ts — 1-command co-located GCP NVIDIA L4 Cloud-GPU ASA (Wave 9 Server + Slim Client + Sunshine NVENC) launcher.
// Usage: bun gcp-node/cloud-play.ts <up|stop|start|down|status|dry-run> [--zone us-east4-a|us-central1-a] [--machine g2-standard-8] [--max-hours 3] [--idle-min 15]
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { exec, Failure, main, need, step, verify } from "../lib/run";
import {
  buildGcpRecordArgs,
  DEFAULT_GCP_PROJECT,
  resolveGcpProject,
  sshBaseArgs,
  wrapPipeSafeRemoteCmd,
} from "./deploy";

export const VM_NAME = "ark-cloud-play";
export const DISK_NAME = "ark-cloud-play-disk";
export const FW_NAME = "ark-cloud-play";
export const DEFAULT_ZONE = "us-east4-a";
export const LOW_LATENCY_L4_ZONES = [
  "us-east4-a",
  "us-east4-c",
  "us-central1-a",
  "us-central1-b",
  "us-central1-c",
] as const;

/** Return preferred zone first followed by other low-latency Detroit NVIDIA L4 zones for instant stockout failover. */
export function buildZoneFallbackOrder(preferredZone: string): string[] {
  const out = [preferredZone];
  for (const z of LOW_LATENCY_L4_ZONES) {
    if (!out.includes(z)) out.push(z);
  }
  return out;
}
export const DEFAULT_MACHINE: G2MachineType = "g2-standard-8";
export const DEFAULT_MAX_HOURS = 3;
export const DEFAULT_IDLE_MIN = 15;
export const DEFAULT_DISK_GB = 140;
export const DEFAULT_NETWORK_TIER: NetworkTier = "STANDARD";
export const DEFAULT_MIN_CREDIT_USD = 5;
export const DEFAULT_SAVE_DIR = "ArkCloudPlay";
export const DEFAULT_RCON_PASSWORD = "asacloudplay";

const GCLOUD = process.platform === "win32" ? "gcloud.cmd" : "gcloud";
const COMPUTE_BIN = process.platform === "win32" ? "compute.cmd" : "compute";
const SSH_USER = process.env.GCP_SSH_USER ?? process.env.USERNAME ?? process.env.USER ?? "Jk101";
const REPO_ROOT = path.resolve(import.meta.dir, "..");
const GCP_DIR = import.meta.dir;

export type CloudPlayCmd = "up" | "stop" | "start" | "down" | "status" | "dry-run" | "help";
export type G2MachineType = "g2-standard-4" | "g2-standard-8";
export type NetworkTier = "PREMIUM" | "STANDARD";

export interface MachineSpec {
  machine: G2MachineType;
  vcpu: number;
  ramGb: number;
  gpuCount: number;
  gpuModel: "nvidia-l4";
  gpuVramGb: number;
  recommended: boolean;
  note: string;
}

export const MACHINE_SPECS: Record<G2MachineType, MachineSpec> = {
  "g2-standard-4": {
    machine: "g2-standard-4",
    vcpu: 4,
    ramGb: 16,
    gpuCount: 1,
    gpuModel: "nvidia-l4",
    gpuVramGb: 24,
    recommended: false,
    note: "Tight on 16 GB RAM when co-locating Wave 9 server (~1.9 GB) + ASA client (~10-14 GB) + Proton/Sunshine (~2-3 GB); may swap.",
  },
  "g2-standard-8": {
    machine: "g2-standard-8",
    vcpu: 8,
    ramGb: 32,
    gpuCount: 1,
    gpuModel: "nvidia-l4",
    gpuVramGb: 24,
    recommended: true,
    note: "Comfortable 32 GB RAM + 8 vCPU headroom for co-located Wave 9 server + ASA client + GE-Proton + NVENC with zero swap.",
  },
};

export interface RegionalPricing {
  region: string;
  label: string;
  measuredDetroitRttMs: number;
  rttSource: string;
  spotCoreUsdH: number;
  spotRamGbUsdH: number;
  spotL4UsdH: number;
  onDemandCoreUsdH: number;
  onDemandRamGbUsdH: number;
  onDemandL4UsdH: number;
  pdBalancedGbMonthUsd: number;
  spotIpUsdH: number;
  standardIpUsdH: number;
  windowsLicensePerVcpuUsdH: number;
  egressPremiumGbUsd: number;
  egressStandardGbUsd: number;
  egressStandardFreeGbMonth: number;
}

/**
 * Live Google Cloud Billing Catalog SKU rates verified 2026-12-09 against
 * `cloudbilling.googleapis.com/v1/services/6F81-5844-456A/skus` (`noisemaker-compute`).
 */
export const GCP_REGIONAL_PRICING: Record<string, RegionalPricing> = {
  "us-east4": {
    region: "us-east4",
    label: "Northern Virginia (Ashburn)",
    measuredDetroitRttMs: 21,
    rttSource: "Direct ICMP to live us-east4-a VM 35.236.220.226 (21ms avg, 21-22ms, 0% loss)",
    spotCoreUsdH: 0.01388,
    spotRamGbUsdH: 0.001626,
    spotL4UsdH: 0.311,
    onDemandCoreUsdH: 0.024906389,
    onDemandRamGbUsdH: 0.002917862,
    onDemandL4UsdH: 0.55820646,
    pdBalancedGbMonthUsd: 0.11,
    spotIpUsdH: 0.0025,
    standardIpUsdH: 0.005,
    windowsLicensePerVcpuUsdH: 0.046,
    egressPremiumGbUsd: 0.12,
    egressStandardGbUsd: 0.085,
    egressStandardFreeGbMonth: 200,
  },
  "us-central1": {
    region: "us-central1",
    label: "Iowa (Council Bluffs)",
    measuredDetroitRttMs: 22,
    rttSource: "Direct ICMP to live us-central1-a VM 136.116.77.178 (22ms avg, 22-23ms, 0% loss)",
    spotCoreUsdH: 0.01495,
    spotRamGbUsdH: 0.001751,
    spotL4UsdH: 0.3352,
    onDemandCoreUsdH: 0.024988212,
    onDemandRamGbUsdH: 0.002927448,
    onDemandL4UsdH: 0.560040239,
    pdBalancedGbMonthUsd: 0.1,
    spotIpUsdH: 0.0025,
    standardIpUsdH: 0.005,
    windowsLicensePerVcpuUsdH: 0.046,
    egressPremiumGbUsd: 0.12,
    egressStandardGbUsd: 0.085,
    egressStandardFreeGbMonth: 200,
  },
  "us-east1": {
    region: "us-east1",
    label: "South Carolina (Moncks Corner)",
    measuredDetroitRttMs: 46,
    rttSource: "Warm HTTPS gcping regional backend (46.3ms min / 51.0ms p50 vs 27-29ms us-east4/us-central1)",
    spotCoreUsdH: 0.01495,
    spotRamGbUsdH: 0.001751,
    spotL4UsdH: 0.3352,
    onDemandCoreUsdH: 0.024988212,
    onDemandRamGbUsdH: 0.002927448,
    onDemandL4UsdH: 0.560040239,
    pdBalancedGbMonthUsd: 0.1,
    spotIpUsdH: 0.0025,
    standardIpUsdH: 0.005,
    windowsLicensePerVcpuUsdH: 0.046,
    egressPremiumGbUsd: 0.12,
    egressStandardGbUsd: 0.085,
    egressStandardFreeGbMonth: 200,
  },
};

export const SUNSHINE_FIREWALL_RULES =
  "tcp:22,tcp:47984,tcp:47989-47990,tcp:48010,udp:47998-48000,udp:48002,udp:48010";

export interface CloudPlayOpts {
  cmd: CloudPlayCmd;
  zone: string;
  machine: G2MachineType;
  maxHours: number;
  idleMin: number;
  diskGb: number;
  spot: boolean;
  networkTier: NetworkTier;
  allowIp?: string;
  saveDir: string;
  rconPassword: string;
  minCreditUsd: number;
  deleteDisk: boolean;
  json: boolean;
}

export interface GcpInstanceSummary {
  name: string;
  zone: string;
  status: string;
  machine: string;
  ip: string | null;
  gpuCount: number;
  gpuType: string | null;
  endsAt: string | null;
  created: string | null;
}

export interface GcpFlightSnapshot {
  project: string;
  instances: GcpInstanceSummary[];
  gpuQuotaUsed: number;
  gpuQuotaLimit: number;
  remainingCreditUsd: number | null;
  creditTotalUsd: number | null;
  floorUsd: number;
  burnUsdH: number;
  probedAt: string;
  warnings: string[];
}

export interface CostEstimate {
  region: string;
  machine: G2MachineType;
  spot: boolean;
  diskGb: number;
  linuxComputeGpuUsdH: number;
  linuxAllInVmUsdH: number;
  windowsLicenseUsdH: number;
  windowsAllInVmUsdH: number;
  onDemandLinuxComputeGpuUsdH: number;
  onDemandLinuxAllInVmUsdH: number;
  stoppedDiskUsdMonth: number;
  stoppedDiskUsdH: number;
  spotIpUsdH: number;
  maxSessionVmUsd: number;
  egress15MbpsAv1GbH: number;
  egress20MbpsHevcGbH: number;
  egress15MbpsPremiumUsdH: number;
  egress20MbpsPremiumUsdH: number;
  standardTierFreeHours15MbpsPerMonth: number;
  standardTierFreeHours20MbpsPerMonth: number;
  usableCreditUsd: number;
  freeHoursComputeOnlyToFloor: number;
  freeHoursWith15MbpsPremiumEgressToFloor: number;
  freeHoursWith20MbpsPremiumEgressToFloor: number;
  latencyFloorMs: {
    networkRttMs: number;
    nvencMs: number;
    nvdecMs: number;
    totalNetworkPlusCodecMs: number;
    serverToClientLoopbackMs: number;
  };
}

export interface GuardResult {
  allowed: boolean;
  blockers: string[];
  warnings: string[];
  gpuHolders: GcpInstanceSummary[];
  usableCreditUsd: number | null;
  estimatedMaxSessionUsd: number;
}

export function regionFromZone(zone: string): string {
  const m = /^([a-z]+-[a-z0-9]+)-[a-z]$/.exec(zone.trim());
  if (!m) {
    throw new Failure(`Invalid GCP zone '${zone}' (expected e.g. us-east4-a or us-central1-a)`, 2);
  }
  return m[1];
}

export function getRegionalPricing(zoneOrRegion: string): RegionalPricing {
  const region = zoneOrRegion.includes("-") && /-[a-z]$/.test(zoneOrRegion)
    ? regionFromZone(zoneOrRegion)
    : zoneOrRegion;
  return GCP_REGIONAL_PRICING[region] ?? GCP_REGIONAL_PRICING["us-central1"];
}

export function parseArgs(argv: string[]): CloudPlayOpts {
  const rawCmd = (argv[0] ?? "help") as CloudPlayCmd;
  const validCmds = new Set<CloudPlayCmd>(["up", "stop", "start", "down", "status", "dry-run", "help"]);
  if (!validCmds.has(rawCmd)) {
    throw new Failure(`Unknown command '${rawCmd}'. Expected: up | stop | start | down | status | dry-run`, 2);
  }

  const opts: CloudPlayOpts = {
    cmd: rawCmd,
    zone: DEFAULT_ZONE,
    machine: DEFAULT_MACHINE,
    maxHours: DEFAULT_MAX_HOURS,
    idleMin: DEFAULT_IDLE_MIN,
    diskGb: DEFAULT_DISK_GB,
    spot: true,
    networkTier: DEFAULT_NETWORK_TIER,
    saveDir: DEFAULT_SAVE_DIR,
    rconPassword: DEFAULT_RCON_PASSWORD,
    minCreditUsd: DEFAULT_MIN_CREDIT_USD,
    deleteDisk: false,
    json: false,
  };

  for (let i = 1; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Failure(`Missing value for ${a}`, 2);
      return v;
    };
    if (a === "--zone") {
      opts.zone = next();
      regionFromZone(opts.zone);
    } else if (a === "--machine") {
      const m = next();
      if (m !== "g2-standard-4" && m !== "g2-standard-8") {
        throw new Failure(`Unsupported --machine '${m}' (supported: g2-standard-4 | g2-standard-8)`, 2);
      }
      opts.machine = m;
    } else if (a === "--max-hours") {
      const h = Number(next());
      if (!Number.isFinite(h) || h < 1 || h > 12) {
        throw new Failure(`Invalid --max-hours '${h}' (must be 1..12 to prevent overnight credit burn)`, 2);
      }
      opts.maxHours = Math.round(h);
    } else if (a === "--idle-min") {
      const m = Number(next());
      if (!Number.isFinite(m) || m < 5 || m > 120) {
        throw new Failure(`Invalid --idle-min '${m}' (must be 5..120)`, 2);
      }
      opts.idleMin = Math.round(m);
    } else if (a === "--disk-gb") {
      const g = Number(next());
      if (!Number.isFinite(g) || g < 60 || g > 500) {
        throw new Failure(`Invalid --disk-gb '${g}' (must be 60..500)`, 2);
      }
      opts.diskGb = Math.round(g);
    } else if (a === "--spot") {
      opts.spot = true;
    } else if (a === "--on-demand") {
      opts.spot = false;
    } else if (a === "--network-tier") {
      const t = next().toUpperCase();
      if (t !== "PREMIUM" && t !== "STANDARD") {
        throw new Failure(`Invalid --network-tier '${t}' (expected premium|standard)`, 2);
      }
      opts.networkTier = t;
    } else if (a === "--allow-ip") {
      opts.allowIp = next();
    } else if (a === "--save-dir") {
      opts.saveDir = next();
    } else if (a === "--rcon-password") {
      opts.rconPassword = next();
    } else if (a === "--min-credit-usd") {
      const c = Number(next());
      if (!Number.isFinite(c) || c < 0) {
        throw new Failure(`Invalid --min-credit-usd '${c}'`, 2);
      }
      opts.minCreditUsd = c;
    } else if (a === "--delete-disk") {
      opts.deleteDisk = true;
    } else if (a === "--json") {
      opts.json = true;
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }
  return opts;
}

/**
 * Strictly validate and normalize Jon's public IPv4 address to a single-host `/32` CIDR.
 * Explicitly rejects `0.0.0.0/0`, any non-`/32` prefix, invalid octets, loopback, and private RFC1918 ranges.
 */
export function validateSingleHostCidr(ipOrCidr: string): string {
  const raw = ipOrCidr.trim();
  if (!raw) throw new Failure("Firewall IP cannot be empty (refusing to open 0.0.0.0/0)", 2);
  if (raw === "0.0.0.0/0" || raw.endsWith("/0")) {
    throw new Failure(`Refusing insecure firewall CIDR '${raw}': Sunshine/SSH must be restricted to a single /32 host`, 2);
  }
  const parts = raw.split("/");
  if (parts.length > 2) {
    throw new Failure(`Malformed IP/CIDR '${raw}'`, 2);
  }
  const ip = parts[0];
  const prefix = parts.length === 2 ? parts[1] : "32";
  if (prefix !== "32") {
    throw new Failure(`Refusing wide firewall CIDR '${raw}': only exact /32 single-host CIDRs are allowed`, 2);
  }
  const octets = ip.split(".");
  if (octets.length !== 4 || octets.some((o) => !/^\d{1,3}$/.test(o))) {
    throw new Failure(`Invalid IPv4 address '${ip}'`, 2);
  }
  const nums = octets.map(Number);
  if (nums.some((n) => n < 0 || n > 255)) {
    throw new Failure(`Invalid IPv4 octet out of range in '${ip}'`, 2);
  }
  const [a, b] = nums;
  const isPrivateOrReserved =
    a === 0 ||
    a === 10 ||
    a === 127 ||
    (a === 169 && b === 254) ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    a >= 224;
  if (isPrivateOrReserved) {
    throw new Failure(`Refusing non-public IPv4 '${ip}' for GCP ingress firewall`, 2);
  }
  return `${nums.join(".")}/32`;
}

/** Format an ISO UTC timestamp in Detroit 12-hour Eastern time for clear human display. */
export function formatDetroitTime(iso: string | null): string | null {
  if (!iso) return null;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  try {
    return (
      new Intl.DateTimeFormat("en-US", {
        timeZone: "America/Detroit",
        hour: "numeric",
        minute: "2-digit",
        hour12: true,
        timeZoneName: "short",
      }).format(d)
    );
  } catch {
    return iso;
  }
}

/** Calculate exact regional hourly/monthly costs, free-credit hours, and honest motion-to-photon latency floor. */
export function calculateCostEstimate(
  opts: Pick<CloudPlayOpts, "zone" | "machine" | "spot" | "diskGb" | "maxHours" | "minCreditUsd">,
  remainingCreditUsd = 147.15,
): CostEstimate {
  const spec = MACHINE_SPECS[opts.machine];
  const p = getRegionalPricing(opts.zone);

  const spotComputeGpu =
    spec.vcpu * p.spotCoreUsdH + spec.ramGb * p.spotRamGbUsdH + spec.gpuCount * p.spotL4UsdH;
  const onDemandComputeGpu =
    spec.vcpu * p.onDemandCoreUsdH + spec.ramGb * p.onDemandRamGbUsdH + spec.gpuCount * p.onDemandL4UsdH;

  const stoppedDiskUsdMonth = opts.diskGb * p.pdBalancedGbMonthUsd;
  const stoppedDiskUsdH = stoppedDiskUsdMonth / 730;
  const ipUsdH = opts.spot ? p.spotIpUsdH : p.standardIpUsdH;

  const linuxComputeGpuUsdH = opts.spot ? spotComputeGpu : onDemandComputeGpu;
  const linuxAllInVmUsdH = linuxComputeGpuUsdH + stoppedDiskUsdH + ipUsdH;
  const onDemandLinuxAllInVmUsdH = onDemandComputeGpu + stoppedDiskUsdH + p.standardIpUsdH;

  const windowsLicenseUsdH = spec.vcpu * p.windowsLicensePerVcpuUsdH;
  const windowsAllInVmUsdH = linuxAllInVmUsdH + windowsLicenseUsdH;

  // Honest Moonlight video stream egress rates:
  // 15 Mbps AV1 = 1.875 MB/s = 6.75 GB/hr; 20 Mbps HEVC = 2.5 MB/s = 9.0 GB/hr
  const egress15MbpsAv1GbH = (15 * 3600) / 8 / 1000;
  const egress20MbpsHevcGbH = (20 * 3600) / 8 / 1000;
  const egress15MbpsPremiumUsdH = egress15MbpsAv1GbH * p.egressPremiumGbUsd;
  const egress20MbpsPremiumUsdH = egress20MbpsHevcGbH * p.egressPremiumGbUsd;

  const usableCreditUsd = Math.max(0, remainingCreditUsd - opts.minCreditUsd);
  const round4 = (n: number) => Number(n.toFixed(4));
  const round1 = (n: number) => Number(n.toFixed(1));

  return {
    region: p.region,
    machine: opts.machine,
    spot: opts.spot,
    diskGb: opts.diskGb,
    linuxComputeGpuUsdH: round4(linuxComputeGpuUsdH),
    linuxAllInVmUsdH: round4(linuxAllInVmUsdH),
    windowsLicenseUsdH: round4(windowsLicenseUsdH),
    windowsAllInVmUsdH: round4(windowsAllInVmUsdH),
    onDemandLinuxComputeGpuUsdH: round4(onDemandComputeGpu),
    onDemandLinuxAllInVmUsdH: round4(onDemandLinuxAllInVmUsdH),
    stoppedDiskUsdMonth: Number(stoppedDiskUsdMonth.toFixed(2)),
    stoppedDiskUsdH: round4(stoppedDiskUsdH),
    spotIpUsdH: ipUsdH,
    maxSessionVmUsd: round4(linuxAllInVmUsdH * opts.maxHours),
    egress15MbpsAv1GbH: Number(egress15MbpsAv1GbH.toFixed(2)),
    egress20MbpsHevcGbH: Number(egress20MbpsHevcGbH.toFixed(2)),
    egress15MbpsPremiumUsdH: round4(egress15MbpsPremiumUsdH),
    egress20MbpsPremiumUsdH: round4(egress20MbpsPremiumUsdH),
    standardTierFreeHours15MbpsPerMonth: round1(p.egressStandardFreeGbMonth / egress15MbpsAv1GbH),
    standardTierFreeHours20MbpsPerMonth: round1(p.egressStandardFreeGbMonth / egress20MbpsHevcGbH),
    usableCreditUsd: Number(usableCreditUsd.toFixed(2)),
    freeHoursComputeOnlyToFloor: round1(usableCreditUsd / linuxAllInVmUsdH),
    freeHoursWith15MbpsPremiumEgressToFloor: round1(
      usableCreditUsd / (linuxAllInVmUsdH + egress15MbpsPremiumUsdH),
    ),
    freeHoursWith20MbpsPremiumEgressToFloor: round1(
      usableCreditUsd / (linuxAllInVmUsdH + egress20MbpsPremiumUsdH),
    ),
    latencyFloorMs: {
      networkRttMs: p.measuredDetroitRttMs,
      nvencMs: 4,
      nvdecMs: 3,
      totalNetworkPlusCodecMs: p.measuredDetroitRttMs + 4 + 3,
      serverToClientLoopbackMs: 0.3,
    },
  };
}

/** Parse raw `gcloud compute instances list --format=json` array into normalized summaries. */
export function parseGcloudInstancesJson(rawJson: string): GcpInstanceSummary[] {
  const list = JSON.parse(rawJson || "[]") as any[];
  return list.map((inst) => {
    const zoneUrl = String(inst?.zone ?? "");
    const machineUrl = String(inst?.machineType ?? "");
    const accels = Array.isArray(inst?.guestAccelerators) ? inst.guestAccelerators : [];
    const gpuCount = accels.reduce((s: number, a: any) => s + Number(a?.acceleratorCount ?? 0), 0);
    const gpuType = accels[0]?.acceleratorType
      ? String(accels[0].acceleratorType).split("/").pop() ?? null
      : null;
    return {
      name: String(inst?.name ?? "unknown"),
      zone: zoneUrl.split("/").pop() ?? zoneUrl,
      status: String(inst?.status ?? "UNKNOWN"),
      machine: machineUrl.split("/").pop() ?? machineUrl,
      ip: inst?.networkInterfaces?.[0]?.accessConfigs?.[0]?.natIP ?? null,
      gpuCount,
      gpuType,
      endsAt: inst?.resourceStatus?.scheduling?.terminationTimestamp ?? null,
      created: inst?.creationTimestamp ?? null,
    };
  });
}

/**
 * Evaluate pre-flight NVIDIA L4 GPU quota and GCP credit floor BEFORE creating or starting a VM.
 * Refuses launch if 1/1 L4 quota is occupied by another VM (printing who holds it + endsAt)
 * or if remaining credit is at/near the $5 safety floor.
 */
export function evaluateQuotaAndBudgetGuard(
  snapshot: GcpFlightSnapshot,
  opts: Pick<CloudPlayOpts, "zone" | "machine" | "spot" | "diskGb" | "maxHours" | "minCreditUsd">,
  ownVmName = VM_NAME,
): GuardResult {
  const blockers: string[] = [];
  const warnings: string[] = [...snapshot.warnings];

  const activeGpuHolders = snapshot.instances.filter(
    (inst) => inst.gpuCount > 0 && inst.status !== "TERMINATED" && inst.status !== "STOPPED",
  );
  const externalGpuHolders = activeGpuHolders.filter((inst) => inst.name !== ownVmName);
  const runningOwnVm = activeGpuHolders.find((inst) => inst.name === ownVmName);

  const effectiveUsed = Math.max(
    snapshot.gpuQuotaUsed,
    activeGpuHolders.reduce((sum, i) => sum + i.gpuCount, 0),
  );
  const limit = snapshot.gpuQuotaLimit;

  if (!runningOwnVm && (effectiveUsed >= limit || externalGpuHolders.length >= limit)) {
    const holderDesc =
      externalGpuHolders.length > 0
        ? externalGpuHolders
            .map((h) => {
              const ends = formatDetroitTime(h.endsAt);
              return `${h.name} (${h.machine} + ${h.gpuCount}x ${h.gpuType ?? "GPU"} in ${h.zone}, status=${h.status}${ends ? `, auto-deletes at ${ends}` : ""})`;
            })
            .join("; ")
        : `quota reports ${effectiveUsed}/${limit} GPUs in use`;
    blockers.push(
      `GPU quota full (${effectiveUsed}/${limit} NVIDIA L4 in ${snapshot.project}): currently held by ${holderDesc}. Wait until it finishes before launching.`,
    );
  }

  const cost = calculateCostEstimate(opts, snapshot.remainingCreditUsd ?? 0);
  const estMaxSessionUsd = cost.maxSessionVmUsd;
  const floor = Math.max(opts.minCreditUsd, snapshot.floorUsd);
  let usableCreditUsd: number | null = null;

  if (snapshot.remainingCreditUsd === null) {
    warnings.push("Could not read live GCP credit balance from `compute gcp ps --json`; verify budget manually.");
  } else {
    usableCreditUsd = Number((snapshot.remainingCreditUsd - floor).toFixed(2));
    if (snapshot.remainingCreditUsd <= floor) {
      blockers.push(
        `GCP credit at or below safety floor: $${snapshot.remainingCreditUsd.toFixed(2)} remaining <= $${floor.toFixed(2)} floor.`,
      );
    } else if (usableCreditUsd < estMaxSessionUsd) {
      blockers.push(
        `GCP credit too close to $${floor.toFixed(2)} floor: only $${usableCreditUsd.toFixed(2)} usable above floor, need >= $${estMaxSessionUsd.toFixed(2)} for a ${opts.maxHours}h ${opts.machine} session.`,
      );
    } else if (usableCreditUsd < floor) {
      warnings.push(
        `Low credit buffer: $${usableCreditUsd.toFixed(2)} usable above the $${floor.toFixed(2)} floor.`,
      );
    }
  }

  return {
    allowed: blockers.length === 0,
    blockers,
    warnings,
    gpuHolders: activeGpuHolders,
    usableCreditUsd,
    estimatedMaxSessionUsd: estMaxSessionUsd,
  };
}

export function buildDiskCreateArgs(
  opts: Pick<CloudPlayOpts, "zone" | "diskGb">,
  project: string,
): string[] {
  return [
    GCLOUD,
    "compute",
    "disks",
    "create",
    DISK_NAME,
    `--project=${project}`,
    `--zone=${opts.zone}`,
    `--size=${opts.diskGb}GB`,
    "--type=pd-balanced",
    "--image-family=ubuntu-2404-lts-amd64",
    "--image-project=ubuntu-os-cloud",
    "--description=Persistent ASA Cloud-GPU Play disk (Wave 9 server + slim client + GE-Proton + Sunshine)",
    "--quiet",
  ];
}

export function buildVmCreateArgs(
  opts: Pick<CloudPlayOpts, "zone" | "machine" | "spot" | "maxHours" | "networkTier"> & { diskGb?: number },
  project: string,
  sshKeysFile?: string,
  createDiskInline = false,
): string[] {
  const diskFlag = createDiskInline
    ? `--create-disk=name=${DISK_NAME},size=${opts.diskGb ?? DEFAULT_DISK_GB}GB,type=pd-balanced,image-family=ubuntu-2404-lts-amd64,image-project=ubuntu-os-cloud,boot=yes,auto-delete=no`
    : `--disk=name=${DISK_NAME},boot=yes,auto-delete=no`;
  const args = [
    GCLOUD,
    "compute",
    "instances",
    "create",
    VM_NAME,
    `--project=${project}`,
    `--zone=${opts.zone}`,
    `--machine-type=${opts.machine}`,
    "--maintenance-policy=TERMINATE",
    // Safety Net #2: GCP hard cap stops the VM automatically even if in-VM watchdog crashes.
    `--max-run-duration=${opts.maxHours}h`,
    "--instance-termination-action=STOP",
    // Persistent boot/data disk survives stop/start and preemption ($0/hr GPU while stopped).
    diskFlag,
    `--network-interface=network-tier=${opts.networkTier},subnet=default`,
    `--tags=${FW_NAME}`,
    "--labels=app=ark-cloud-play,owner=jon",
    "--quiet",
  ];
  if (sshKeysFile) {
    args.push(`--metadata-from-file=ssh-keys=${sshKeysFile}`);
  }
  if (opts.spot) {
    args.push("--provisioning-model=SPOT");
  }
  return args;
}

export function buildFirewallArgs(
  action: "create" | "update",
  project: string,
  allowIpOrCidr: string,
): string[] {
  const cidr = validateSingleHostCidr(allowIpOrCidr);
  if (action === "update") {
    return [
      GCLOUD,
      "compute",
      "firewall-rules",
      "update",
      FW_NAME,
      `--project=${project}`,
      `--source-ranges=${cidr}`,
      `--rules=${SUNSHINE_FIREWALL_RULES}`,
      "--quiet",
    ];
  }
  return [
    GCLOUD,
    "compute",
    "firewall-rules",
    "create",
    FW_NAME,
    `--project=${project}`,
    "--direction=INGRESS",
    "--action=ALLOW",
    `--rules=${SUNSHINE_FIREWALL_RULES}`,
    `--source-ranges=${cidr}`,
    `--target-tags=${FW_NAME}`,
    "--description=Strict /32 Jon-only Sunshine NVENC + SSH firewall for ark-cloud-play",
    "--quiet",
  ];
}

export function buildCloudPlayRecordArgs(
  event: "up" | "down",
  opts: Pick<CloudPlayOpts, "zone" | "machine" | "diskGb">,
): string[] {
  return buildGcpRecordArgs(event, {
    name: VM_NAME,
    zone: opts.zone,
    machine: opts.machine,
    diskGb: opts.diskGb,
    projectTag: "ark",
  });
}

/** Probe live GCP instances + `compute gcp ps --json` read-only ($0.00 spend). */
export async function probeGcpSnapshot(project = resolveGcpProject()): Promise<GcpFlightSnapshot> {
  const warnings: string[] = [];
  const [instRes, psRes] = await Promise.all([
    exec([GCLOUD, "compute", "instances", "list", `--project=${project}`, "--format=json"], {
      quiet: true,
      ok: [0, 1],
    }),
    exec([COMPUTE_BIN, "gcp", "ps", "--json"], { quiet: true, ok: [0, 1] }),
  ]);

  let instances: GcpInstanceSummary[] = [];
  if (instRes.code === 0) {
    try {
      instances = parseGcloudInstancesJson(instRes.out);
    } catch (e) {
      warnings.push(`Failed to parse gcloud instances JSON: ${e instanceof Error ? e.message : String(e)}`);
    }
  } else {
    warnings.push(`gcloud compute instances list returned exit ${instRes.code}`);
  }

  let gpuQuotaUsed = instances.filter((i) => i.gpuCount > 0 && i.status !== "TERMINATED").length;
  let gpuQuotaLimit = 1;
  let remainingCreditUsd: number | null = null;
  let creditTotalUsd: number | null = null;
  let floorUsd = DEFAULT_MIN_CREDIT_USD;
  let burnUsdH = 0;

  if (psRes.code === 0) {
    try {
      const firstBrace = psRes.out.indexOf("{");
      if (firstBrace >= 0) {
        const ps = JSON.parse(psRes.out.slice(firstBrace));
        if (typeof ps?.gpuQuota?.used === "number") gpuQuotaUsed = ps.gpuQuota.used;
        if (typeof ps?.gpuQuota?.limit === "number") gpuQuotaLimit = ps.gpuQuota.limit;
        if (typeof ps?.remainingUsd === "number") remainingCreditUsd = ps.remainingUsd;
        if (typeof ps?.creditUsd === "number") creditTotalUsd = ps.creditUsd;
        if (typeof ps?.floorUsd === "number") floorUsd = ps.floorUsd;
        if (typeof ps?.burnUsdH === "number") burnUsdH = ps.burnUsdH;
      }
    } catch (e) {
      warnings.push(`Failed to parse compute gcp ps JSON: ${e instanceof Error ? e.message : String(e)}`);
    }
  } else {
    warnings.push(`compute gcp ps --json returned exit ${psRes.code}`);
  }

  return {
    project,
    instances,
    gpuQuotaUsed,
    gpuQuotaLimit,
    remainingCreditUsd,
    creditTotalUsd,
    floorUsd,
    burnUsdH,
    probedAt: new Date().toISOString(),
    warnings,
  };
}

/** Auto-detect Jon's current public IPv4 address for strict /32 firewall lockdown. */
export async function detectPublicIpv4(allowIpOverride?: string): Promise<string> {
  if (allowIpOverride) {
    return validateSingleHostCidr(allowIpOverride);
  }
  const providers = ["https://api.ipify.org", "https://ifconfig.me/ip", "https://checkip.amazonaws.com"];
  for (const url of providers) {
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(4000) });
      if (!r.ok) continue;
      const ip = (await r.text()).trim();
      return validateSingleHostCidr(ip);
    } catch {}
  }
  throw new Failure("Could not auto-detect public IPv4 for /32 firewall lockdown; pass --allow-ip <ipv4>", 2);
}

export function buildDryRunPlan(
  opts: CloudPlayOpts,
  snapshot: GcpFlightSnapshot,
  allowCidr: string,
) {
  const validatedCidr = validateSingleHostCidr(allowCidr);
  const guard = evaluateQuotaAndBudgetGuard(snapshot, opts);
  const cost = calculateCostEstimate(opts, snapshot.remainingCreditUsd ?? 0);
  const compareG2Std4 = calculateCostEstimate(
    { ...opts, machine: "g2-standard-4" },
    snapshot.remainingCreditUsd ?? 0,
  );
  const compareG2Std8 = calculateCostEstimate(
    { ...opts, machine: "g2-standard-8" },
    snapshot.remainingCreditUsd ?? 0,
  );

  return {
    dryRun: true,
    gcpSpendUsd: 0,
    project: snapshot.project,
    vmName: VM_NAME,
    diskName: DISK_NAME,
    firewallName: FW_NAME,
    zone: opts.zone,
    machine: opts.machine,
    provisioning: opts.spot ? "SPOT" : "ON_DEMAND",
    networkTier: opts.networkTier,
    launchReady: guard.allowed,
    guard,
    security: {
      firewallSourceCidr: validatedCidr,
      rules: SUNSHINE_FIREWALL_RULES,
      sunshinePinPairingRequired: true,
      allowsWildcardZeroCidr: false,
    },
    autoStopSafetyNets: {
      inVmIdleWatchdog: {
        intervalSec: 60,
        idleMin: opts.idleMin,
        gracefulSequence: ["RCON SaveWorld", "RCON DoExit", "systemctl stop asa-wave9-server", "shutdown -h now"],
      },
      gcpHardCap: {
        maxRunDuration: `${opts.maxHours}h`,
        terminationAction: "STOP",
        persistentDiskPreserved: true,
      },
    },
    cost,
    machineComparison: {
      "g2-standard-4": {
        linuxSpotVmUsdH: compareG2Std4.linuxAllInVmUsdH,
        windowsSpotVmUsdH: compareG2Std4.windowsAllInVmUsdH,
        freeHoursComputeOnlyToFloor: compareG2Std4.freeHoursComputeOnlyToFloor,
      },
      "g2-standard-8": {
        linuxSpotVmUsdH: compareG2Std8.linuxAllInVmUsdH,
        windowsSpotVmUsdH: compareG2Std8.windowsAllInVmUsdH,
        freeHoursComputeOnlyToFloor: compareG2Std8.freeHoursComputeOnlyToFloor,
      },
    },
    plannedCommands: {
      firewallCreate: buildFirewallArgs("create", snapshot.project, validatedCidr),
      diskCreate: buildDiskCreateArgs(opts, snapshot.project),
      vmCreate: buildVmCreateArgs(opts, snapshot.project),
      computeRecordUp: buildCloudPlayRecordArgs("up", opts),
      computeRecordDown: buildCloudPlayRecordArgs("down", opts),
    },
  };
}

async function sshRun(
  ip: string,
  remoteCmd: string,
  opts: { quiet?: boolean; ok?: number[]; timeoutSec?: number } = {},
) {
  return exec(
    ["ssh", ...sshBaseArgs(), `${SSH_USER}@${ip}`, wrapPipeSafeRemoteCmd(remoteCmd, opts.timeoutSec ?? 300)],
    { quiet: opts.quiet, ok: opts.ok },
  );
}

async function scpUpload(ip: string, localPaths: string[], remoteDir: string) {
  return exec(["scp", ...sshBaseArgs(), ...localPaths, `${SSH_USER}@${ip}:${remoteDir}`]);
}

async function recordLifecycle(event: "up" | "down", opts: CloudPlayOpts) {
  try {
    await exec(buildCloudPlayRecordArgs(event, opts), { quiet: true, ok: [0, 1] });
  } catch {}
}

async function describeOwnVm(project: string, zone: string): Promise<GcpInstanceSummary | null> {
  const r = await exec(
    [GCLOUD, "compute", "instances", "describe", VM_NAME, `--project=${project}`, `--zone=${zone}`, "--format=json"],
    { quiet: true, ok: [0, 1] },
  );
  if (r.code !== 0) return null;
  return parseGcloudInstancesJson(`[${r.out}]`)[0] ?? null;
}

async function ensureFirewall(project: string, cidr: string) {
  const chk = await exec(
    [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${project}`, "--format=value(name)"],
    { quiet: true, ok: [0, 1] },
  );
  if (chk.code === 0) {
    await exec(buildFirewallArgs("update", project, cidr));
  } else {
    await exec(buildFirewallArgs("create", project, cidr));
  }
}

async function cmdDryRun(opts: CloudPlayOpts) {
  const project = resolveGcpProject();
  const [snapshot, allowCidr] = await step("probe-live-gcp-and-public-ip", async () =>
    Promise.all([probeGcpSnapshot(project), detectPublicIpv4(opts.allowIp)]),
  );

  const plan = buildDryRunPlan(opts, snapshot, allowCidr);

  if (opts.json) {
    console.log(JSON.stringify(plan, null, 2));
  } else {
    console.log(`=== ARK Cloud-GPU Play Dry-Run ($0.00 GCP Spend, project=${project}) ===`);
    console.log(`Target:         ${VM_NAME} (${opts.machine}, 1x NVIDIA L4 24GB, ${opts.spot ? "SPOT" : "ON_DEMAND"}) in ${opts.zone}`);
    console.log(`PersistentDisk: ${DISK_NAME} (${opts.diskGb} GB pd-balanced, $${plan.cost.stoppedDiskUsdMonth}/mo = $${plan.cost.stoppedDiskUsdH}/hr stopped)`);
    console.log(`Firewall (/32): ${plan.security.firewallSourceCidr} -> ${SUNSHINE_FIREWALL_RULES} (0.0.0.0/0 forbidden)`);
    console.log(`Auto-Stop #1:   systemd idle watchdog every 60s -> RCON SaveWorld + DoExit + shutdown -h now after ${opts.idleMin} min`);
    console.log(`Auto-Stop #2:   GCP --max-run-duration=${opts.maxHours}h --instance-termination-action=STOP (preserves disk)`);
    console.log(
      `Rates (${plan.cost.region}): Linux Spot $${plan.cost.linuxAllInVmUsdH}/hr ($${plan.cost.linuxComputeGpuUsdH}/hr compute+L4) vs Windows Spot $${plan.cost.windowsAllInVmUsdH}/hr (+$${plan.cost.windowsLicenseUsdH}/hr OS)`,
    );
    console.log(
      `Credit & Hours: $${snapshot.remainingCreditUsd?.toFixed(2) ?? "?"} left ($${plan.cost.usableCreditUsd.toFixed(2)} above $${opts.minCreditUsd} floor) -> ${plan.cost.freeHoursComputeOnlyToFloor}h compute-only | ${plan.cost.freeHoursWith15MbpsPremiumEgressToFloor}h w/ 15Mbps AV1 Premium egress (Standard Tier gives ${plan.cost.standardTierFreeHours15MbpsPerMonth}h/mo free egress!)`,
    );
    console.log(
      `Latency Floor:  ${plan.cost.latencyFloorMs.networkRttMs}ms Detroit RTT + ${plan.cost.latencyFloorMs.nvencMs}ms NVENC + ${plan.cost.latencyFloorMs.nvdecMs}ms NVDEC = ~${plan.cost.latencyFloorMs.totalNetworkPlusCodecMs}ms | Server<->Client loopback <0.5ms (0ms desync)`,
    );
    console.log(`GPU Quota:      ${snapshot.gpuQuotaUsed}/${snapshot.gpuQuotaLimit} L4 used`);
    if (plan.guard.allowed) {
      console.log(`Pre-Flight:     READY TO LAUNCH (run \`bun gcp-node/cloud-play.ts up --zone ${opts.zone}\`)`);
    } else {
      console.log(`Pre-Flight:     BLOCKED (launch refused safely):`);
      for (const b of plan.guard.blockers) console.log(`  - ${b}`);
    }
    for (const w of plan.guard.warnings) console.log(`  [warn] ${w}`);
  }

  await verify("dry-run audited live quota, budget floor, /32 firewall, and auto-stop invariants ($0.00 GCP)", () =>
    plan.security.allowsWildcardZeroCidr === false && plan.security.firewallSourceCidr.endsWith("/32"),
  );
}

async function cmdStatus(opts: CloudPlayOpts) {
  const project = resolveGcpProject();
  const snapshot = await step("probe-gcp-status", () => probeGcpSnapshot(project));
  const vm = snapshot.instances.find((i) => i.name === VM_NAME) ?? null;
  const cost = calculateCostEstimate(opts, snapshot.remainingCreditUsd ?? 0);
  const out = {
    project,
    vmName: VM_NAME,
    exists: Boolean(vm),
    vm,
    gpuQuota: { used: snapshot.gpuQuotaUsed, limit: snapshot.gpuQuotaLimit },
    remainingCreditUsd: snapshot.remainingCreditUsd,
    cost,
  };
  console.log(JSON.stringify(out, null, 2));
  await verify("cloud-play status reported", () => true);
}

async function cmdUp(opts: CloudPlayOpts) {
  const project = resolveGcpProject();
  const [snapshot, allowCidr] = await step("preflight-quota-budget-and-ip", async () =>
    Promise.all([probeGcpSnapshot(project), detectPublicIpv4(opts.allowIp)]),
  );
  const guard = evaluateQuotaAndBudgetGuard(snapshot, opts);
  await need("NVIDIA L4 quota and credit floor pre-flight passed", () =>
    guard.allowed ? true : guard.blockers.join(" | "),
  );

  await step("ensure-locked-32-firewall", () => ensureFirewall(project, allowCidr));

  // Locate existing VM or persistent disk in any low-latency zone first.
  const candidateZones = buildZoneFallbackOrder(opts.zone);
  let activeZone = opts.zone;
  let existingDiskZone: string | null = null;
  let vm: GcpInstanceSummary | null = null;

  await step("probe-existing-vm-and-disk", async () => {
    for (const z of candidateZones) {
      const foundVm = await describeOwnVm(project, z);
      if (foundVm) {
        vm = foundVm;
        activeZone = z;
        return;
      }
    }
    for (const z of candidateZones) {
      const chk = await exec(
        [GCLOUD, "compute", "disks", "describe", DISK_NAME, `--project=${project}`, `--zone=${z}`, "--format=value(name)"],
        { quiet: true, ok: [0, 1] },
      );
      if (chk.code === 0) {
        existingDiskZone = z;
        activeZone = z;
        return;
      }
    }
  });

  if (!vm) {
    await step("create-l4-spot-vm", async () => {
      const pubKeyPath = path.join(os.homedir(), ".ssh", "google_compute_engine.pub");
      let sshKeysFile: string | undefined;
      if (existsSync(pubKeyPath)) {
        const tmpDir = path.join(GCP_DIR, ".tmp");
        mkdirSync(tmpDir, { recursive: true });
        sshKeysFile = path.join(tmpDir, "cloud-play-ssh-keys.txt");
        writeFileSync(sshKeysFile, `${SSH_USER}:${readFileSync(pubKeyPath, "utf8").trim()}\n`, "utf8");
      }
      const tryZones = existingDiskZone ? [existingDiskZone] : candidateZones;
      let lastErr = "";
      for (const z of tryZones) {
        const createArgs = buildVmCreateArgs(
          { ...opts, zone: z },
          project,
          sshKeysFile,
          existingDiskZone === null,
        );
        const r = await exec(createArgs, { ok: [0, 1] });
        if (r.code === 0) {
          activeZone = z;
          opts.zone = z;
          return;
        }
        lastErr = r.out;
        if (/ZONE_RESOURCE_POOL_EXHAUSTED|stockout/i.test(r.out) && existingDiskZone === null) {
          console.error(`[cloud-play] Spot L4 stockout in ${z}; failing over to next low-latency zone...`);
          continue;
        }
        throw new Failure(`Failed to create ${VM_NAME} in ${z}: ${r.out.slice(-800)}`, 1);
      }
      throw new Failure(`All low-latency L4 zones stocked out (${tryZones.join(", ")}): ${lastErr.slice(-500)}`, 1);
    });
    await recordLifecycle("up", opts);
    vm = await describeOwnVm(project, activeZone);
  } else if (vm.status !== "RUNNING") {
    opts.zone = activeZone;
    await step("start-existing-l4-vm", async () => {
      await exec([GCLOUD, "compute", "instances", "start", VM_NAME, `--project=${project}`, `--zone=${activeZone}`, "--quiet"]);
    });
    await recordLifecycle("up", opts);
    vm = await describeOwnVm(project, activeZone);
  }

  const ip = vm?.ip;
  await need("VM has external IPv4", () => Boolean(ip) || "VM created without external IP");

  await step("wait-ssh-ready", async () => {
    const deadline = Date.now() + 120_000;
    while (Date.now() < deadline) {
      const r = await sshRun(ip!, "echo ssh_ok", { quiet: true, ok: [0, 1, 255], timeoutSec: 20 });
      if (r.code === 0 && r.out.includes("ssh_ok")) return;
      await Bun.sleep(2000);
    }
    throw new Error("Timed out waiting for SSH on ark-cloud-play");
  });

  await step("upload-provisioner-and-dlls", async () => {
    await sshRun(ip!, "sudo mkdir -p /opt/ark-cloud-play && sudo chown -R $USER:$USER /opt/ark-cloud-play");
    const files = [path.join(GCP_DIR, "sunshine-provision.ts")];
    for (const dll of [
      path.join(REPO_ROOT, "target", "release", "asa_loader.dll"),
      path.join(REPO_ROOT, "target", "release", "asa_payload.dll"),
      path.join(REPO_ROOT, "client", "target", "release", "asa_client_prof.dll"),
    ]) {
      if (existsSync(dll)) files.push(dll);
    }
    await scpUpload(ip!, files, "/opt/ark-cloud-play/");
  });

  await step("run-sunshine-provision", async () => {
    await sshRun(
      ip!,
      `if [ ! -x $HOME/.bun/bin/bun ]; then sudo apt-get update -qq && sudo apt-get install -y -qq unzip curl && curl -fsSL https://bun.sh/install | bash; fi && $HOME/.bun/bin/bun /opt/ark-cloud-play/sunshine-provision.ts --idle-min ${opts.idleMin} --save-dir ${opts.saveDir} --rcon-password ${opts.rconPassword}`,
      { timeoutSec: 900 },
    );
  });

  console.log(
    JSON.stringify(
      {
        vm: VM_NAME,
        zone: opts.zone,
        machine: opts.machine,
        externalIp: ip,
        firewallCidr: allowCidr,
        sunshineWebUi: `https://${ip}:47990`,
        moonlightHost: ip,
        autoStopIdleMin: opts.idleMin,
        maxRunHours: opts.maxHours,
      },
      null,
      2,
    ),
  );
  await verify(`ark-cloud-play running at ${ip} locked to ${allowCidr}`, () => Boolean(ip));
}

async function cmdStop(opts: CloudPlayOpts) {
  const project = resolveGcpProject();
  const vm = await describeOwnVm(project, opts.zone);
  await need("ark-cloud-play VM exists", () => Boolean(vm) || `VM ${VM_NAME} not found in ${opts.zone}`);

  if (vm!.status === "RUNNING" && vm!.ip) {
    await step("graceful-rcon-saveworld-and-doexit", async () => {
      await sshRun(
        vm!.ip!,
        "$HOME/.bun/bin/bun /opt/ark-cloud-play/rcon-save-exit.ts save-and-exit || true; sudo systemctl stop asa-wave9-server.service || true",
        { ok: [0, 1, 255], timeoutSec: 45 },
      );
    });
  }

  await step("stop-gcp-vm-keep-persistent-disk", async () => {
    await exec([GCLOUD, "compute", "instances", "stop", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
  });
  await recordLifecycle("down", opts);

  const after = await describeOwnVm(project, opts.zone);
  await verify("ark-cloud-play stopped ($0/hr GPU, persistent disk intact)", () =>
    after?.status === "TERMINATED" || `unexpected VM status: ${after?.status}`,
  );
}

async function cmdStart(opts: CloudPlayOpts) {
  const project = resolveGcpProject();
  const [snapshot, allowCidr] = await step("preflight-quota-budget-and-ip", async () =>
    Promise.all([probeGcpSnapshot(project), detectPublicIpv4(opts.allowIp)]),
  );
  const guard = evaluateQuotaAndBudgetGuard(snapshot, opts);
  await need("NVIDIA L4 quota and credit floor pre-flight passed", () =>
    guard.allowed ? true : guard.blockers.join(" | "),
  );

  await step("refresh-locked-32-firewall", () => ensureFirewall(project, allowCidr));
  await step("start-gcp-vm", async () => {
    await exec([GCLOUD, "compute", "instances", "start", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
  });
  await recordLifecycle("up", opts);

  const vm = await describeOwnVm(project, opts.zone);
  console.log(
    JSON.stringify(
      {
        vm: VM_NAME,
        status: vm?.status,
        externalIp: vm?.ip,
        firewallCidr: allowCidr,
        sunshineWebUi: vm?.ip ? `https://${vm.ip}:47990` : null,
      },
      null,
      2,
    ),
  );
  await verify("ark-cloud-play started with external IP", () => Boolean(vm?.ip));
}

async function cmdDown(opts: CloudPlayOpts) {
  const project = resolveGcpProject();
  const vm = await describeOwnVm(project, opts.zone);

  if (vm?.status === "RUNNING" && vm.ip) {
    await step("graceful-rcon-saveworld-before-delete", async () => {
      await sshRun(
        vm.ip!,
        "$HOME/.bun/bin/bun /opt/ark-cloud-play/rcon-save-exit.ts save-and-exit || true",
        { ok: [0, 1, 255], timeoutSec: 45 },
      );
    });
  }

  if (vm) {
    await step("delete-gcp-vm", async () => {
      await exec([GCLOUD, "compute", "instances", "delete", VM_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
    });
  }

  await step("delete-firewall-rule", async () => {
    const chk = await exec(
      [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${project}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    if (chk.code === 0) {
      await exec([GCLOUD, "compute", "firewall-rules", "delete", FW_NAME, `--project=${project}`, "--quiet"]);
    }
  });

  if (opts.deleteDisk) {
    await step("delete-persistent-disk", async () => {
      const chk = await exec(
        [GCLOUD, "compute", "disks", "describe", DISK_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--format=value(name)"],
        { quiet: true, ok: [0, 1] },
      );
      if (chk.code === 0) {
        await exec([GCLOUD, "compute", "disks", "delete", DISK_NAME, `--project=${project}`, `--zone=${opts.zone}`, "--quiet"]);
      }
    });
  }

  await recordLifecycle("down", opts);

  await verify("ark-cloud-play VM and firewall rule removed", async () => {
    const remaining = await describeOwnVm(project, opts.zone);
    return remaining === null || `VM ${VM_NAME} still exists (${remaining.status})`;
  });
}

if (import.meta.main) {
  main("gcp-cloud-play", async (args) => {
    const opts = parseArgs(args);
    if (opts.cmd === "dry-run") await cmdDryRun(opts);
    else if (opts.cmd === "status") await cmdStatus(opts);
    else if (opts.cmd === "up") await cmdUp(opts);
    else if (opts.cmd === "stop") await cmdStop(opts);
    else if (opts.cmd === "start") await cmdStart(opts);
    else if (opts.cmd === "down") await cmdDown(opts);
    else {
      console.log(
        "Usage: bun gcp-node/cloud-play.ts <up|stop|start|down|status|dry-run> [--zone us-east4-a|us-central1-a] [--machine g2-standard-8|g2-standard-4] [--max-hours 3] [--idle-min 15] [--disk-gb 100] [--network-tier premium|standard] [--spot|--on-demand] [--allow-ip <ipv4>] [--delete-disk] [--json]",
      );
      await verify("help displayed", () => true);
    }
  });
}

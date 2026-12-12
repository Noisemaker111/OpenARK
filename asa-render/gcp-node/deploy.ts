// deploy.ts — Reproducible Bun+TS CLI to spin up, benchmark, inspect, and tear down the all-in-one GCP Spot ASA + IoStore streaming node.
// Usage: bun gcp-node/deploy.ts <up|status|bench|down> [--zone us-central1-a] [--machine e2-standard-4] [--max-run 2h]
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { exec, main, need, step, verify } from "../lib/run";

export const DEFAULT_GCP_PROJECT = "noisemaker-compute";

/** Read active GCP project dynamically from GCP_PROJECT env or ~/.compute-fleet/gcp.json (fallback: noisemaker-compute). */
export function resolveGcpProject(configPath = path.join(os.homedir(), ".compute-fleet", "gcp.json")): string {
  const fromEnv = process.env.GCP_PROJECT?.trim();
  if (fromEnv) return fromEnv;
  try {
    if (existsSync(configPath)) {
      const parsed = JSON.parse(readFileSync(configPath, "utf8"));
      if (typeof parsed?.project === "string" && parsed.project.trim()) {
        return parsed.project.trim();
      }
    }
  } catch {}
  return DEFAULT_GCP_PROJECT;
}

const PROJECT = resolveGcpProject();
const VM_NAME = "ark-gcp-proto";
const FW_NAME = "ark-gcp-proto";
const STREAM_PORT = 8088;
const CONTABO_EU_IP = "77.216.152.253";
const GCLOUD = process.platform === "win32" ? "gcloud.cmd" : "gcloud";
const COMPUTE_BIN = process.platform === "win32" ? "compute.cmd" : "compute";
const REPO_ROOT = path.resolve(import.meta.dir, "..");
const GCP_DIR = import.meta.dir;

interface Opts {
  cmd: string;
  zone: string;
  machine: string;
  maxRun: string;
  diskGb: number;
  skipStream: boolean;
  skipProton: boolean;
  protonMode: "both" | "stock" | "patched";
  sampleSec: number;
}

function parseArgs(args: string[]): Opts {
  const opts: Opts = {
    cmd: args[0] ?? "help",
    zone: "us-central1-a",
    machine: "e2-standard-4",
    maxRun: "2h",
    diskGb: 50,
    skipStream: false,
    skipProton: false,
    protonMode: "both",
    sampleSec: 30,
  };
  for (let i = 1; i < args.length; i++) {
    const a = args[i];
    if (a === "--zone" && args[i + 1]) opts.zone = args[++i];
    else if (a === "--machine" && args[i + 1]) opts.machine = args[++i];
    else if (a === "--max-run" && args[i + 1]) opts.maxRun = args[++i];
    else if (a === "--disk-gb" && args[i + 1]) opts.diskGb = Number(args[++i]);
    else if (a === "--skip-stream") opts.skipStream = true;
    else if (a === "--skip-proton") opts.skipProton = true;
    else if (a === "--proton-mode" && args[i + 1]) opts.protonMode = args[++i] as any;
    else if (a === "--sample-sec" && args[i + 1]) opts.sampleSec = Number(args[++i]);
  }
  return opts;
}

async function getVmInfo(zone: string): Promise<{ status: string; ip: string | null; created: string | null } | null> {
  const r = await exec(
    [
      GCLOUD,
      "compute",
      "instances",
      "describe",
      VM_NAME,
      `--project=${PROJECT}`,
      `--zone=${zone}`,
      "--format=json",
    ],
    { quiet: true, ok: [0, 1] },
  );
  if (r.code !== 0) return null;
  const data = JSON.parse(r.out);
  const ip = data?.networkInterfaces?.[0]?.accessConfigs?.[0]?.natIP ?? null;
  return {
    status: data?.status ?? "UNKNOWN",
    ip,
    created: data?.creationTimestamp ?? null,
  };
}

export async function execStdout(
  argv: string[],
  opts: { cwd?: string; timeoutMs?: number } = {},
): Promise<string> {
  const timeoutMs = opts.timeoutMs ?? 600_000;
  const p = Bun.spawn(argv, { cwd: opts.cwd ?? REPO_ROOT, stdout: "pipe", stderr: "pipe" });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    try {
      p.kill();
    } catch {}
  }, timeoutMs);
  let stdout = "";
  let stderr = "";
  const pumpOut = async () => {
    const dec = new TextDecoder();
    for await (const c of p.stdout) stdout += dec.decode(c, { stream: true });
  };
  const pumpErr = async () => {
    const dec = new TextDecoder();
    for await (const c of p.stderr) {
      const txt = dec.decode(c, { stream: true });
      stderr = (stderr + txt).slice(-64_000);
      process.stderr.write(txt);
    }
  };
  try {
    await Promise.all([pumpOut(), pumpErr()]);
    const code = await p.exited;
    if (timedOut) {
      throw new Error(`timed out after ${timeoutMs}ms: ${argv.join(" ")}\n${stderr.trimEnd().split("\n").slice(-20).join("\n")}`);
    }
    if (code !== 0) {
      throw new Error(`exit ${code}: ${argv.join(" ")}\n${stderr.trimEnd().split("\n").slice(-30).join("\n")}`);
    }
    return stdout;
  } finally {
    clearTimeout(timer);
  }
}

const SSH_KEY = path.join(process.env.USERPROFILE ?? process.env.HOME ?? "", ".ssh", "google_compute_engine");
const SSH_USER = process.env.GCP_SSH_USER ?? process.env.USERNAME ?? process.env.USER ?? "Jk101";
const NULL_KNOWN_HOSTS = process.platform === "win32" ? "NUL" : "/dev/null";

export function sshBaseArgs(): string[] {
  return [
    "-i",
    SSH_KEY,
    "-o",
    "StrictHostKeyChecking=no",
    "-o",
    `UserKnownHostsFile=${NULL_KNOWN_HOSTS}`,
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=15",
    "-o",
    "ServerAliveInterval=10",
    "-o",
    "ServerAliveCountMax=3",
  ];
}

/**
 * Wrap any remote shell command so orphaned grandchildren (e.g. wineserver/Proton/daemons)
 * CANNOT hold OpenSSH's stdout/stderr pipes open after timeout or exit:
 * - runs in its own process group (`setsid`) under `timeout -k 5 <sec>`
 * - redirects stdin from `/dev/null` and stdout/stderr to a temp log file
 * - kills the entire child process group (`kill -9 -- -$pgid`) on exit, then prints the log.
 */
export function wrapPipeSafeRemoteCmd(remoteCmd: string, timeoutSec = 300): string {
  const b64 = Buffer.from(remoteCmd, "utf8").toString("base64");
  return [
    `LOG=/tmp/ark-ssh-$$.log`,
    `SCRIPT=/tmp/ark-ssh-$$.sh`,
    `printf '%s' '${b64}' | base64 -d > "$SCRIPT"`,
    `timeout -k 5 ${timeoutSec} setsid bash "$SCRIPT" </dev/null >"$LOG" 2>&1`,
    `RC=$?`,
    `cat "$LOG" 2>/dev/null || true`,
    `rm -f "$LOG" "$SCRIPT"`,
    `exit $RC`,
  ].join("; ");
}

export function buildGcpRecordArgs(
  event: "up" | "down",
  opts: { name?: string; zone: string; machine: string; diskGb: number; egressGb?: number; projectTag?: string },
): string[] {
  const args = [
    COMPUTE_BIN,
    "gcp",
    "record",
    "--event",
    event,
    "--name",
    opts.name ?? VM_NAME,
    "--zone",
    opts.zone,
    "--machine",
    opts.machine,
    "--disk-gb",
    String(opts.diskGb),
    "--spot",
    "--project-tag",
    opts.projectTag ?? "ark",
    "--json",
  ];
  if (typeof opts.egressGb === "number" && opts.egressGb > 0) {
    args.push("--egress-gb", opts.egressGb.toFixed(3));
  }
  return args;
}

async function recordComputeGcp(
  event: "up" | "down",
  opts: { zone: string; machine: string; diskGb: number; egressGb?: number },
) {
  try {
    await exec(buildGcpRecordArgs(event, opts), { quiet: true, ok: [0, 1] });
  } catch {}
}

async function sshRun(
  ip: string,
  remoteCmd: string,
  opts: { quiet?: boolean; ok?: number[]; timeoutSec?: number } = {},
) {
  const timeoutSec = opts.timeoutSec ?? 300;
  return exec(["ssh", ...sshBaseArgs(), `${SSH_USER}@${ip}`, wrapPipeSafeRemoteCmd(remoteCmd, timeoutSec)], {
    quiet: opts.quiet,
    ok: opts.ok,
  });
}

async function scpUpload(ip: string, localPaths: string[], remoteDir: string) {
  return exec(["scp", ...sshBaseArgs(), ...localPaths, `${SSH_USER}@${ip}:${remoteDir}`]);
}

async function pingHost(ip: string, count = 10): Promise<{ ip: string; minMs: number; avgMs: number; maxMs: number; lossPct: number }> {
  if (process.platform === "win32") {
    const r = await exec(["ping", "-n", String(count), ip], { quiet: true, ok: [0, 1] });
    const lossM = /\((\d+)% loss\)/.exec(r.out);
    const statM = /Minimum = (\d+)ms, Maximum = (\d+)ms, Average = (\d+)ms/.exec(r.out);
    return {
      ip,
      minMs: statM ? Number(statM[1]) : -1,
      avgMs: statM ? Number(statM[3]) : -1,
      maxMs: statM ? Number(statM[2]) : -1,
      lossPct: lossM ? Number(lossM[1]) : 100,
    };
  }
  const r = await exec(["ping", "-c", String(count), "-i", "0.2", ip], { quiet: true, ok: [0, 1] });
  const lossM = /(\d+)% packet loss/.exec(r.out);
  const statM = /= ([0-9.]+)\/([0-9.]+)\/([0-9.]+)\//.exec(r.out);
  return {
    ip,
    minMs: statM ? Number(statM[1]) : -1,
    avgMs: statM ? Number(statM[2]) : -1,
    maxMs: statM ? Number(statM[3]) : -1,
    lossPct: lossM ? Number(lossM[1]) : 100,
  };
}

async function cmdUp(opts: Opts) {
  const loaderDll = path.join(REPO_ROOT, "..", "client", "target", "release", "asa_loader.dll");
  const payloadDll = path.join(REPO_ROOT, "target", "release", "asa_payload.dll");

  await need("asa_loader.dll and asa_payload.dll built", () =>
    (existsSync(loaderDll) && existsSync(payloadDll)) || "missing target/release/asa_{loader,payload}.dll",
  );
  await need("client-stream source exists", () =>
    existsSync(path.join(REPO_ROOT, "client-stream", "Cargo.toml")) || "missing client-stream/Cargo.toml",
  );

  await step("ensure-firewall-rule", async () => {
    const chk = await exec(
      [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${PROJECT}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    if (chk.code !== 0) {
      await exec([
        GCLOUD,
        "compute",
        "firewall-rules",
        "create",
        FW_NAME,
        `--project=${PROJECT}`,
        "--direction=INGRESS",
        "--action=ALLOW",
        `--rules=tcp:${STREAM_PORT},tcp:32330,udp:7777-7778,udp:27015`,
        `--target-tags=${FW_NAME}`,
        "--description=Temporary all-in-one ASA + IoStore streaming test ports (deleted by deploy.ts down)",
      ]);
    }
  });

  let info = await getVmInfo(opts.zone);
  if (!info) {
    await step("create-gcp-spot-vm", async () => {
      await exec([
        GCLOUD,
        "compute",
        "instances",
        "create",
        VM_NAME,
        `--project=${PROJECT}`,
        `--zone=${opts.zone}`,
        `--machine-type=${opts.machine}`,
        "--provisioning-model=SPOT",
        "--instance-termination-action=DELETE",
        `--max-run-duration=${opts.maxRun}`,
        `--boot-disk-size=${opts.diskGb}GB`,
        "--boot-disk-type=pd-balanced",
        "--image-family=ubuntu-2404-lts-amd64",
        "--image-project=ubuntu-os-cloud",
        `--tags=${FW_NAME}`,
        "--quiet",
      ]);
    });
    info = await getVmInfo(opts.zone);
    await recordComputeGcp("up", { zone: opts.zone, machine: opts.machine, diskGb: opts.diskGb });
  }

  const ip = info?.ip;
  if (!ip) throw new Error("GCP VM created without an external IP");

  await step("wait-ssh-ready", async () => {
    const deadline = Date.now() + 120_000;
    while (Date.now() < deadline) {
      const r = await sshRun(ip, "echo ssh_ok", { quiet: true, ok: [0, 1, 255] });
      if (r.code === 0 && r.out.includes("ssh_ok")) return;
      await Bun.sleep(2000);
    }
    throw new Error("Timed out waiting for SSH on GCP VM");
  });

  const tmpDir = path.join(GCP_DIR, ".tmp");
  mkdirSync(tmpDir, { recursive: true });
  const srcTar = path.join(tmpDir, "client-stream-src.tar.gz");

  await step("package-and-upload-assets", async () => {
    rmSync(srcTar, { force: true });
    await exec([
      "tar",
      "-czf",
      srcTar,
      "-C",
      path.join(REPO_ROOT, "client-stream"),
      "Cargo.toml",
      "Cargo.lock",
      "src",
    ]);
    await sshRun(ip, "sudo mkdir -p /opt/ark-gcp/client-stream && sudo chown -R $USER:$USER /opt/ark-gcp");
    await scpUpload(
      ip,
      [
        srcTar,
        path.join(GCP_DIR, "remote-provision.ts"),
        path.join(GCP_DIR, "remote-bench-asa.ts"),
        loaderDll,
        payloadDll,
      ],
      "/opt/ark-gcp/",
    );
    await sshRun(
      ip,
      "tar -xzf /opt/ark-gcp/client-stream-src.tar.gz -C /opt/ark-gcp/client-stream && rm -f /opt/ark-gcp/client-stream-src.tar.gz",
    );
  });

  await step("install-bun-and-provision-vm", async () => {
    await sshRun(
      ip,
      "if [ ! -x $HOME/.bun/bin/bun ]; then sudo apt-get update -qq && sudo apt-get install -y -qq unzip curl && curl -fsSL https://bun.sh/install | bash; fi && $HOME/.bun/bin/bun /opt/ark-gcp/remote-provision.ts",
    );
  });

  info = await getVmInfo(opts.zone);
  await verify(`live GCP IoStore /health reachable at http://${info?.ip}:${STREAM_PORT}/health`, async () => {
    if (!info?.ip) return "VM has no external IP";
    const r = await fetch(`http://${info.ip}:${STREAM_PORT}/health`);
    if (!r.ok) return `HTTP ${r.status}`;
    const body = await r.text();
    return body.includes('"ok":true') || `unexpected body: ${body}`;
  });

  console.log(
    JSON.stringify(
      {
        vm: VM_NAME,
        zone: opts.zone,
        machine: opts.machine,
        maxRunDuration: opts.maxRun,
        externalIp: info?.ip,
        streamHealthUrl: `http://${info?.ip}:${STREAM_PORT}/health`,
      },
      null,
      2,
    ),
  );
}

async function cmdStatus(opts: Opts) {
  const info = await getVmInfo(opts.zone);
  if (!info) {
    console.log(JSON.stringify({ running: false, vm: VM_NAME, project: PROJECT }, null, 2));
    await verify("status reported", () => true);
    return;
  }
  let healthMs: number | null = null;
  let healthOk = false;
  if (info.ip) {
    try {
      const t0 = performance.now();
      const r = await fetch(`http://${info.ip}:${STREAM_PORT}/health`);
      healthMs = Number((performance.now() - t0).toFixed(2));
      healthOk = r.ok;
    } catch {}
  }
  const uptimeMin = info.created
    ? Number(((Date.now() - Date.parse(info.created)) / 60_000).toFixed(1))
    : null;
  const estComputeUsd = uptimeMin !== null ? Number(((uptimeMin / 60) * 0.085).toFixed(4)) : null;

  console.log(
    JSON.stringify(
      {
        running: true,
        vm: VM_NAME,
        status: info.status,
        externalIp: info.ip,
        uptimeMin,
        estSpotComputeUsd: estComputeUsd,
        streamHealthOk: healthOk,
        streamHealthMs: healthMs,
      },
      null,
      2,
    ),
  );
  await verify("status checked", () => true);
}

async function cmdBench(opts: Opts) {
  const info = await getVmInfo(opts.zone);
  await need("GCP VM is running with external IP", () => Boolean(info?.ip) || "VM not running; run deploy.ts up first");
  const ip = info!.ip!;

  if (!opts.skipStream) {
    const remoteBenchExe = path.join(
      GCP_DIR,
      "remote-bench",
      "target",
      "release",
      process.platform === "win32" ? "gcp-remote-bench.exe" : "gcp-remote-bench",
    );
    if (!existsSync(remoteBenchExe)) {
      await step("build-remote-bench-client", async () => {
        await exec([
          "cargo",
          "build",
          "--manifest-path",
          path.join(GCP_DIR, "remote-bench", "Cargo.toml"),
          "--release",
        ]);
      });
    }

    const pingResults = await step("measure-icmp-rtt-gcp-vs-contabo", async () => {
      const [gcpPing, contaboPing] = await Promise.all([pingHost(ip, 10), pingHost(CONTABO_EU_IP, 10)]);
      return { gcpPing, contaboPing };
    });

    const wanJson = await step("run-real-wan-iostore-bench", async () => {
      const stdout = await execStdout([remoteBenchExe, `${ip}:${STREAM_PORT}`]);
      const parsed = JSON.parse(stdout.trim());
      return {
        measuredAtUtc: new Date().toISOString(),
        zone: opts.zone,
        machine: opts.machine,
        icmp: pingResults,
        stream: parsed,
      };
    });

    writeFileSync(path.join(GCP_DIR, "bench-wan-latest.json"), JSON.stringify(wanJson, null, 2));
    await verify("WAN streaming integrity verified (16/16 blocks exact byte match)", () =>
      wanJson.stream.integrity_verified_blocks === 16 || "integrity check failed",
    );
  }

  if (!opts.skipProton) {
    const protonJson = await step("run-linux-proton-asa-server-bench", async () => {
      const remoteCmd = `$HOME/.bun/bin/bun /opt/ark-gcp/remote-bench-asa.ts --mode ${opts.protonMode} --sample-sec ${opts.sampleSec}`;
      const stdout = await execStdout(
        [
          "ssh",
          ...sshBaseArgs(),
          `${SSH_USER}@${ip}`,
          wrapPipeSafeRemoteCmd(remoteCmd, 600),
        ],
        { timeoutMs: 630_000 },
      );
      const firstBrace = stdout.indexOf("{");
      if (firstBrace < 0) throw new Error(`No JSON returned by remote-bench-asa.ts:\n${stdout.slice(-2000)}`);
      const parsed = JSON.parse(stdout.slice(firstBrace));
      return {
        measuredAtUtc: new Date().toISOString(),
        zone: opts.zone,
        machine: opts.machine,
        ...parsed,
      };
    });
    writeFileSync(path.join(GCP_DIR, "bench-proton-latest.json"), JSON.stringify(protonJson, null, 2));
    await verify("Linux Proton ASA benchmark completed and recorded", () =>
      Array.isArray(protonJson.results) && protonJson.results.length > 0,
    );
  }
}

async function cmdDown(opts: Opts) {
  await step("delete-gcp-vm", async () => {
    const info = await getVmInfo(opts.zone);
    if (info) {
      await exec([
        GCLOUD,
        "compute",
        "instances",
        "delete",
        VM_NAME,
        `--project=${PROJECT}`,
        `--zone=${opts.zone}`,
        "--quiet",
      ]);
    }
  });

  await step("delete-firewall-rule", async () => {
    const chk = await exec(
      [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${PROJECT}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    if (chk.code === 0) {
      await exec([
        GCLOUD,
        "compute",
        "firewall-rules",
        "delete",
        FW_NAME,
        `--project=${PROJECT}`,
        "--quiet",
      ]);
    }
  });

  await recordComputeGcp("down", { zone: opts.zone, machine: opts.machine, diskGb: opts.diskGb });

  await verify(`zero GCP VMs remaining in project ${PROJECT}`, async () => {
    const r = await exec(
      [GCLOUD, "compute", "instances", "list", `--project=${PROJECT}`, "--format=json"],
      { quiet: true },
    );
    const list = JSON.parse(r.out || "[]");
    return list.length === 0 || `still ${list.length} VM(s) running!`;
  });

  await verify("ark-gcp-proto firewall rule deleted", async () => {
    const chk = await exec(
      [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${PROJECT}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1] },
    );
    return chk.code !== 0 || "firewall rule still exists";
  });
}

if (import.meta.main) {
  main("gcp-deploy", async (args) => {
    const opts = parseArgs(args);
    if (opts.cmd === "up") await cmdUp(opts);
    else if (opts.cmd === "status") await cmdStatus(opts);
    else if (opts.cmd === "bench") await cmdBench(opts);
    else if (opts.cmd === "down") await cmdDown(opts);
    else {
      console.log(
        "Usage: bun gcp-node/deploy.ts <up|status|bench|down> [--zone us-central1-a] [--machine e2-standard-4] [--max-run 2h] [--skip-stream] [--skip-proton] [--proton-mode both|stock|patched] [--sample-sec 30]",
      );
      await verify("help displayed", () => true);
    }
  });
}

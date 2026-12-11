// gcp-seed.ts — Budget-guarded (<=$4.00) GCP Spot cloud seed for ASA pakchunk0-Windows.ucas -> <=24.8 GB slim Island .ucas.
// Usage: bun client-seed/gcp-seed.ts <run|down|status> [--max-tex-kib 512] [--max-out-gb 24.8]
import crypto from "node:crypto";
import { createWriteStream, existsSync, mkdirSync, openSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync, writeSync, closeSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const PROJECT = (() => {
  const cfgPath = path.join(os.homedir(), ".compute-fleet", "gcp.json");
  let proj = "noisemaker-compute";
  try {
    if (existsSync(cfgPath)) {
      const j = JSON.parse(readFileSync(cfgPath, "utf8"));
      if (typeof j?.project === "string" && j.project.trim()) proj = j.project.trim();
    }
  } catch {}
  if (proj === "qwen4-heal") {
    throw new Error("REFUSED: GCP project must be noisemaker-compute, NEVER qwen4-heal!");
  }
  return proj;
})();

const VM_NAME = "asa-client-seed";
const FW_NAME = "asa-client-seed-http";
const ZONE = "us-central1-a";
const MACHINE = "e2-standard-8";
const DISK_GB = 280;
const HTTP_PORT = 8099;
const GCLOUD = process.platform === "win32" ? "gcloud.cmd" : "gcloud";
const COMPUTE = process.platform === "win32" ? "compute.cmd" : "compute";
const SSH_KEY = path.join(os.homedir(), ".ssh", "google_compute_engine");
const SSH_USER = process.env.GCP_SSH_USER ?? process.env.USERNAME ?? "Jk101";
const NULL_KH = process.platform === "win32" ? "NUL" : "/dev/null";
const PAKS_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Content\\Paks";
const SEED_DIR = import.meta.dir;

function sshBaseArgs(): string[] {
  return [
    "-i", SSH_KEY,
    "-o", "StrictHostKeyChecking=no",
    "-o", `UserKnownHostsFile=${NULL_KH}`,
    "-o", "BatchMode=yes",
    "-o", "ConnectTimeout=15",
    "-o", "ServerAliveInterval=10",
    "-o", "ServerAliveCountMax=3",
  ];
}

function wrapPipeSafe(cmd: string, timeoutSec: number): string {
  const b64 = Buffer.from(cmd, "utf8").toString("base64");
  return [
    `LOG=/tmp/seed-ssh-$$.log`,
    `SCR=/tmp/seed-ssh-$$.sh`,
    `printf '%s' '${b64}' | base64 -d > "$SCR"`,
    `timeout -k 5 ${timeoutSec} setsid bash "$SCR" </dev/null >"$LOG" 2>&1`,
    `RC=$?`,
    `cat "$LOG" 2>/dev/null || true`,
    `rm -f "$LOG" "$SCR"`,
    `exit $RC`,
  ].join("; ");
}

async function runProc(argv: string[], opts: { quiet?: boolean; ok?: number[]; timeoutMs?: number } = {}): Promise<{ code: number; out: string; err: string }> {
  const p = Bun.spawn(argv, { stdout: "pipe", stderr: "pipe" });
  const timeoutMs = opts.timeoutMs ?? 1_800_000;
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    try { p.kill(); } catch {}
  }, timeoutMs);

  let out = "";
  let err = "";
  const dec = new TextDecoder();
  const pOut = (async () => {
    for await (const c of p.stdout) {
      const s = dec.decode(c, { stream: true });
      out += s;
      if (!opts.quiet) process.stdout.write(s);
    }
  })();
  const pErr = (async () => {
    for await (const c of p.stderr) {
      const s = dec.decode(c, { stream: true });
      err += s;
      if (!opts.quiet) process.stderr.write(s);
    }
  })();
  try {
    await Promise.all([pOut, pErr]);
    const code = await p.exited;
    if (timedOut) throw new Error(`Timed out after ${timeoutMs}ms: ${argv.join(" ")}`);
    const ok = opts.ok ?? [0];
    if (!ok.includes(code)) {
      throw new Error(`Command failed (exit ${code}): ${argv.join(" ")}\n${err.slice(-2000)}`);
    }
    return { code, out, err };
  } finally {
    clearTimeout(timer);
  }
}

async function sshRun(ip: string, cmd: string, opts: { timeoutSec?: number; quiet?: boolean; ok?: number[] } = {}) {
  const ts = opts.timeoutSec ?? 600;
  return runProc(["ssh", ...sshBaseArgs(), `${SSH_USER}@${ip}`, wrapPipeSafe(cmd, ts)], {
    quiet: opts.quiet,
    ok: opts.ok,
    timeoutMs: (ts + 60) * 1000,
  });
}

async function scpUp(ip: string, localPaths: string[], remoteDir: string) {
  return runProc(["scp", ...sshBaseArgs(), ...localPaths, `${SSH_USER}@${ip}:${remoteDir}`], { timeoutMs: 120_000 });
}

function findAccountConfig(): string {
  const root = path.join(process.env.LOCALAPPDATA ?? "", "IsolatedStorage");
  const stack = [root];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (!existsSync(cur)) continue;
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) stack.push(full);
      else if (ent.name === "account.config") return full;
    }
  }
  throw new Error(`Could not find DepotDownloader account.config under ${root}`);
}

async function recordGcp(event: "up" | "down", egressGb?: number): Promise<string> {
  const args = [
    COMPUTE, "gcp", "record",
    "--event", event,
    "--name", VM_NAME,
    "--zone", ZONE,
    "--machine", MACHINE,
    "--disk-gb", String(DISK_GB),
    "--spot",
    "--project-tag", "ark",
    "--json",
  ];
  if (typeof egressGb === "number" && egressGb > 0) {
    args.push("--egress-gb", egressGb.toFixed(3));
  }
  const r = await runProc(args, { ok: [0, 1], timeoutMs: 30_000 });
  return r.out.trim();
}

async function getVmIp(): Promise<string | null> {
  const r = await runProc(
    [GCLOUD, "compute", "instances", "describe", VM_NAME, `--project=${PROJECT}`, `--zone=${ZONE}`, "--format=value(networkInterfaces[0].accessConfigs[0].natIP)"],
    { quiet: true, ok: [0, 1], timeoutMs: 30_000 },
  );
  if (r.code !== 0) return null;
  const ip = r.out.trim();
  return ip.length > 0 ? ip : null;
}

async function tearDown(egressGb = 0): Promise<{ recordOut: string; remainingVms: string }> {
  console.log(`\n[teardown] Deleting GCP VM ${VM_NAME} and firewall ${FW_NAME} in ${PROJECT}...`);
  const delVm = await runProc(
    [GCLOUD, "compute", "instances", "delete", VM_NAME, `--project=${PROJECT}`, `--zone=${ZONE}`, "--quiet"],
    { ok: [0, 1], timeoutMs: 180_000 },
  );
  const recordOut = delVm.code === 0 ? await recordGcp("down", egressGb) : "(vm already absent)";
  await runProc(
    [GCLOUD, "compute", "firewall-rules", "delete", FW_NAME, `--project=${PROJECT}`, "--quiet"],
    { ok: [0, 1], timeoutMs: 60_000 },
  );
  const list = await runProc(
    [GCLOUD, "compute", "instances", "list", `--project=${PROJECT}`],
    { timeoutMs: 30_000 },
  );
  return { recordOut, remainingVms: list.out.trim() };
}

/** Parallel multi-connection HTTP Range downloader with exact byte tracking & retry per chunk. */
async function downloadParallel(
  url: string,
  token: string,
  destPath: string,
  conns = 8,
  chunkBytes = 16 * 1024 * 1024,
  maxBytesCap = 25_000_000_000,
): Promise<{ fileBytes: number; wireBytes: number; sha256: string; elapsedSec: number }> {
  const head = await fetch(url, { method: "HEAD", headers: { Authorization: `Bearer ${token}` } });
  if (!head.ok) throw new Error(`HEAD ${url} failed: ${head.status}`);
  const total = Number(head.headers.get("content-length") ?? "0");
  if (!Number.isFinite(total) || total <= 0) throw new Error(`Invalid content-length for ${url}: ${total}`);
  if (total > maxBytesCap) {
    throw new Error(`BUDGET GUARD ABORT: ${url} is ${(total / 1e9).toFixed(3)} GB > cap ${(maxBytesCap / 1e9).toFixed(3)} GB`);
  }

  const tmpPath = destPath + ".part";
  mkdirSync(path.dirname(destPath), { recursive: true });
  rmSync(tmpPath, { force: true });

  // Pre-create file and fill chunks via pwrite-style positioned writes.
  const fd = openSync(tmpPath, "w+");
  const ranges: Array<{ start: number; end: number }> = [];
  for (let start = 0; start < total; start += chunkBytes) {
    ranges.push({ start, end: Math.min(total - 1, start + chunkBytes - 1) });
  }

  let nextIdx = 0;
  let wireBytes = 0;
  let completedBytes = 0;
  let lastLog = Date.now();
  const t0 = performance.now();

  async function worker() {
    while (true) {
      const idx = nextIdx++;
      if (idx >= ranges.length) return;
      const { start, end } = ranges[idx];
      const expected = end - start + 1;

      let ok = false;
      let lastErr: unknown = null;
      for (let attempt = 0; attempt < 4; attempt++) {
        try {
          const resp = await fetch(url, {
            headers: {
              Authorization: `Bearer ${token}`,
              Range: `bytes=${start}-${end}`,
            },
          });
          if (resp.status !== 206 && resp.status !== 200) {
            throw new Error(`HTTP ${resp.status} for range ${start}-${end}`);
          }
          const ab = await resp.arrayBuffer();
          const buf = Buffer.from(ab);
          wireBytes += buf.length;
          if (buf.length !== expected) {
            throw new Error(`Short read: got ${buf.length}, expected ${expected}`);
          }
          let written = 0;
          while (written < buf.length) {
            written += writeSync(fd, buf, written, buf.length - written, start + written);
          }
          completedBytes += buf.length;
          ok = true;
          break;
        } catch (e) {
          lastErr = e;
          await Bun.sleep(500 * (attempt + 1));
        }
      }
      if (!ok) throw new Error(`Failed chunk ${start}-${end}: ${String(lastErr)}`);

      const now = Date.now();
      if (now - lastLog >= 5000) {
        lastLog = now;
        const sec = (performance.now() - t0) / 1000;
        const pct = ((completedBytes / total) * 100).toFixed(1);
        const mbps = (completedBytes / 1e6 / Math.max(sec, 0.001)).toFixed(1);
        console.log(`  [dl] ${path.basename(destPath)}: ${pct}% (${(completedBytes / 1e9).toFixed(2)}/${(total / 1e9).toFixed(2)} GB) @ ${mbps} MB/s`);
      }
    }
  }

  try {
    await Promise.all(Array.from({ length: Math.min(conns, ranges.length) }, () => worker()));
  } finally {
    closeSync(fd);
  }

  const elapsedSec = (performance.now() - t0) / 1000;
  // Compute SHA-256 locally in streaming fashion to verify bit-exact transfer.
  const hasher = new Bun.CryptoHasher("sha256");
  const fileStream = Bun.file(tmpPath).stream();
  for await (const chunk of fileStream) {
    hasher.update(chunk);
  }
  const sha256 = hasher.digest("hex");
  renameSync(tmpPath, destPath);
  return { fileBytes: total, wireBytes, sha256, elapsedSec };
}

async function cmdRun(maxTexKib: number, maxOutGb: number) {
  const accountCfg = findAccountConfig();
  console.log(`[init] Project=${PROJECT} VM=${VM_NAME} Zone=${ZONE} Machine=${MACHINE} Disk=${DISK_GB}GB`);
  console.log(`[init] Found local DepotDownloader account.config (${statSync(accountCfg).size} bytes)`);
  console.log(`[init] Repack profile: --max-tex-kib ${maxTexKib} --max-out-gb ${maxOutGb}`);

  const token = crypto.randomBytes(24).toString("hex");
  let totalWireBytes = 0;
  let vmCreated = false;
  let networkTier = "STANDARD";
  let receiptUp = "";
  const tStart = performance.now();

  try {
    // 1. Create temporary firewall rule for TCP 8099 (Bearer-token gated).
    const fwChk = await runProc(
      [GCLOUD, "compute", "firewall-rules", "describe", FW_NAME, `--project=${PROJECT}`, "--format=value(name)"],
      { quiet: true, ok: [0, 1], timeoutMs: 30_000 },
    );
    if (fwChk.code !== 0) {
      await runProc([
        GCLOUD, "compute", "firewall-rules", "create", FW_NAME,
        `--project=${PROJECT}`,
        "--direction=INGRESS",
        "--action=ALLOW",
        `--rules=tcp:${HTTP_PORT}`,
        `--target-tags=${FW_NAME}`,
        "--description=Temporary Bearer-gated HTTP transfer for ASA client seed (deleted on teardown)",
      ], { timeoutMs: 60_000 });
    }

    // 2. Create Spot VM (try STANDARD network tier first for $0.085/GB egress, fallback to PREMIUM $0.12/GB).
    const pubKey = readFileSync(SSH_KEY + ".pub", "utf8").trim();
    const tmpDir = path.join(SEED_DIR, ".tmp");
    mkdirSync(tmpDir, { recursive: true });
    const sshKeysFile = path.join(tmpDir, "ssh-keys.txt");
    writeFileSync(sshKeysFile, `${SSH_USER}:${pubKey}\n`, "utf8");

    let ip = await getVmIp();
    if (!ip) {
      const baseCreate = [
        GCLOUD, "compute", "instances", "create", VM_NAME,
        `--project=${PROJECT}`,
        `--zone=${ZONE}`,
        `--machine-type=${MACHINE}`,
        "--provisioning-model=SPOT",
        "--instance-termination-action=DELETE",
        "--max-run-duration=2h",
        `--boot-disk-size=${DISK_GB}GB`,
        "--boot-disk-type=pd-balanced",
        "--image-family=ubuntu-2404-lts-amd64",
        "--image-project=ubuntu-os-cloud",
        `--metadata-from-file=ssh-keys=${sshKeysFile}`,
        `--tags=${FW_NAME}`,
        "--quiet",
      ];
      const rStd = await runProc([...baseCreate, "--network-tier=STANDARD"], { ok: [0, 1], timeoutMs: 180_000 });
      if (rStd.code !== 0) {
        console.log("[vm] STANDARD network-tier unavailable, falling back to PREMIUM tier ($0.12/GB)...");
        networkTier = "PREMIUM";
        await runProc(baseCreate, { timeoutMs: 180_000 });
      }
      vmCreated = true;
      receiptUp = await recordGcp("up");
      console.log("[telemetry] up:", receiptUp);
      ip = await getVmIp();
    }
    if (!ip) throw new Error("VM has no external IP");
    console.log(`[vm] Ready at ${ip} (tier=${networkTier})`);

    // 3. Wait for SSH
    const deadline = Date.now() + 120_000;
    let sshReady = false;
    while (Date.now() < deadline) {
      const r = await sshRun(ip, "echo ssh_ok", { quiet: true, ok: [0, 1, 255], timeoutSec: 20 });
      if (r.code === 0 && r.out.includes("ssh_ok")) {
        sshReady = true;
        break;
      }
      await Bun.sleep(2000);
    }
    if (!sshReady) throw new Error(`Timed out waiting for SSH on ${ip}`);
    console.log("[vm] SSH verified!");

    // 4. Upload repacker src, http_serve src, and account.config
    await sshRun(ip, "sudo mkdir -p /work/src /work/raw /work/slim /work/dd && sudo chown -R $USER:$USER /work", { timeoutSec: 30 });
    await scpUp(ip, [
      path.join(SEED_DIR, "repacker", "src", "main.rs"),
      path.join(SEED_DIR, "repacker", "src", "http_serve.rs"),
    ], "/work/src/");
    await scpUp(ip, [accountCfg], "/tmp/account.config");

    // 5. Install tools (rustc, unzip, strace), compile repacker + http_serve, download DepotDownloader 3.4.0 Linux
    console.log("\n[vm] Provisioning rustc, DepotDownloader 3.4.0 Linux, and compiling repacker...");
    await sshRun(ip, `
set -euo pipefail
chmod 600 /tmp/account.config
sudo apt-get update -qq
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq rustc unzip strace curl ca-certificates
rustc -O --edition=2021 /work/src/main.rs -o /work/asa-seed-repack
rustc -O --edition=2021 /work/src/http_serve.rs -o /work/http-serve
curl -fsSL -o /work/dd/dd.zip "https://github.com/SteamRE/DepotDownloader/releases/download/DepotDownloader_3.4.0/DepotDownloader-linux-x64.zip"
unzip -qo /work/dd/dd.zip -d /work/dd
chmod +x /work/dd/DepotDownloader
rm -f /work/dd/dd.zip
cat > /work/ucas-only.txt <<'EOF'
ShooterGame/Content/Paks/pakchunk0-Windows.utoc
ShooterGame/Content/Paks/pakchunk0-Windows.ucas
EOF
echo "PROVISION_OK"
`, { timeoutSec: 300 });

    // 6. Place account.config in Linux IsolatedStorage, download pakchunk0-Windows.{utoc,ucas}, IMMEDIATELY WIPE token via trap!
    console.log("\n[vm] Downloading 189.18 GiB pakchunk0-Windows.ucas at GCP datacenter speed (token wiped on exit)...");
    await sshRun(ip, `
set -euo pipefail
cleanup_token() {
  rm -rf "$HOME/.local/share/IsolatedStorage" /tmp/account.config /work/raw/.DepotDownloader || true
  echo "TOKEN_WIPED_CHECK:"
  find "$HOME" /tmp -maxdepth 5 \\( -name "account.config" -o -name "IsolatedStorage" \\) 2>/dev/null || true
}
trap cleanup_token EXIT

# Discover exact .NET 8 IsolatedStorage path for /work/dd/DepotDownloader
STRACE_OUT=$(timeout -k 2 8 strace -f -e trace=file /work/dd/DepotDownloader -app 2399830 -depot 2399831 -manifest-only -username noisemaker11 -remember-password -loginid 778 </dev/null 2>&1 || true)
ASSEM_DIR=$(printf '%s\n' "$STRACE_OUT" | grep -oE '/home/[^"]+/IsolatedStorage/[^"]+/AssemFiles' | head -n 1 || true)
if [ -z "$ASSEM_DIR" ]; then
  # Fallback: check if IsolatedStorage dir was created
  ASSEM_DIR=$(find "$HOME/.local/share/IsolatedStorage" -type d -name "AssemFiles" 2>/dev/null | head -n 1 || true)
fi
if [ -z "$ASSEM_DIR" ]; then
  echo "STRACE_SAMPLE:"
  printf '%s\n' "$STRACE_OUT" | grep -i isolated | head -n 20 || true
  echo "ERROR: Could not locate Linux IsolatedStorage AssemFiles dir"
  exit 1
fi
echo "ISOLATED_STORAGE_DIR=$ASSEM_DIR"
mkdir -p "$ASSEM_DIR"
mv /tmp/account.config "$ASSEM_DIR/account.config"
chmod 600 "$ASSEM_DIR/account.config"

T0=$(date +%s)
/work/dd/DepotDownloader \
  -app 2399830 \
  -depot 2399831 \
  -manifest 2361110110825778296 \
  -username noisemaker11 \
  -remember-password \
  -loginid 778 \
  -filelist /work/ucas-only.txt \
  -dir /work/raw \
  -max-downloads 32
T1=$(date +%s)
echo "STEAM_DOWNLOAD_SEC=$((T1 - T0))"
ls -lh /work/raw/ShooterGame/Content/Paks/
`, { timeoutSec: 1500 });

    // 7. Run zero-decompress Oodle-passthrough repacker right on GCP, delete 189 GiB raw immediately, hash outputs, start HTTP Range server!
    console.log("\n[vm] Running asa-seed-repack (zero-decompress native Oodle passthrough)...");
    const repackOut = await sshRun(ip, `
set -euo pipefail
/work/asa-seed-repack repack /work/raw/ShooterGame/Content/Paks/pakchunk0-Windows.utoc /work/slim --max-tex-kib ${maxTexKib} --max-out-gb ${maxOutGb}
rm -rf /work/raw
gzip -1 /work/slim/pakchunk0-Windows.cold-blocks.jsonl
sha256sum /work/slim/pakchunk0-Windows.utoc /work/slim/pakchunk0-Windows.ucas /work/slim/pakchunk0-Windows.cold-blocks.jsonl.gz > /work/slim/SHA256SUMS
cat /work/slim/SHA256SUMS
ls -lh /work/slim/
setsid /work/http-serve ${HTTP_PORT} /work/slim "${token}" </dev/null >/tmp/http-serve.log 2>&1 &
sleep 1
curl -fsS http://127.0.0.1:${HTTP_PORT}/health
echo ""
echo "REPACK_AND_SERVE_OK"
`, { timeoutSec: 600 });

    // Parse remote SHA256SUMS
    const remoteSha = new Map<string, string>();
    for (const line of repackOut.out.split(/\r?\n/)) {
      const m = /^([0-9a-f]{64})\s+\/work\/slim\/(.+)$/.exec(line.trim());
      if (m) remoteSha.set(m[2], m[1]);
    }
    if (!remoteSha.has("pakchunk0-Windows.ucas") || !remoteSha.has("pakchunk0-Windows.utoc")) {
      throw new Error("Missing SHA256SUMS from VM repack output!");
    }

    // 8. Download slim files in parallel (8 streams) directly to Steam Paks dir!
    console.log("\n[dl] Downloading slimmed Island .utoc, cold-blocks manifest, and .ucas via 8-stream HTTP Range...");
    const filesToPull = [
      { name: "pakchunk0-Windows.utoc", dest: path.join(PAKS_DIR, "pakchunk0-Windows.utoc"), conns: 2 },
      { name: "pakchunk0-Windows.cold-blocks.jsonl.gz", dest: path.join(PAKS_DIR, "pakchunk0-Windows.cold-blocks.jsonl.gz"), conns: 2 },
      { name: "pakchunk0-Windows.ucas", dest: path.join(PAKS_DIR, "pakchunk0-Windows.ucas"), conns: 8 },
    ];

    const dlResults: Record<string, { fileBytes: number; wireBytes: number; sha256: string; elapsedSec: number }> = {};
    for (const f of filesToPull) {
      const url = `http://${ip}:${HTTP_PORT}/${f.name}`;
      const res = await downloadParallel(url, token, f.dest, f.conns);
      totalWireBytes += res.wireBytes;
      const expected = remoteSha.get(f.name);
      if (expected && res.sha256 !== expected) {
        throw new Error(`SHA-256 MISMATCH for ${f.name}: got ${res.sha256}, expected ${expected}`);
      }
      dlResults[f.name] = res;
      console.log(
        `[dl] VERIFIED ${f.name}: ${(res.fileBytes / 1e9).toFixed(3)} GB in ${res.elapsedSec.toFixed(1)}s (${(res.fileBytes / 1e6 / Math.max(res.elapsedSec, 0.001)).toFixed(1)} MB/s) sha256=${res.sha256.slice(0, 16)}...`,
      );
    }

    const totalEgressGb = totalWireBytes / 1e9;
    const elapsedMin = (performance.now() - tStart) / 60_000;
    const vmCost = (elapsedMin / 60) * 0.17;
    const diskCost = (elapsedMin / 60) * (DISK_GB * 0.10 / 730);
    const ratePerGb = networkTier === "STANDARD" ? 0.085 : 0.12;
    const egressCost = totalEgressGb * ratePerGb;
    const totalCost = vmCost + diskCost + egressCost;

    console.log("\n[summary] Cloud Seed Transfer Complete:");
    console.log(JSON.stringify({
      networkTier,
      elapsedMin: Number(elapsedMin.toFixed(2)),
      totalEgressGb: Number(totalEgressGb.toFixed(3)),
      estVmUsd: Number(vmCost.toFixed(3)),
      estDiskUsd: Number(diskCost.toFixed(3)),
      estEgressUsd: Number(egressCost.toFixed(3)),
      estTotalUsd: Number(totalCost.toFixed(3)),
      estPremiumWorstCaseUsd: Number((vmCost + diskCost + totalEgressGb * 0.12).toFixed(3)),
      files: dlResults,
    }, null, 2));
  } finally {
    const egressGb = totalWireBytes / 1e9;
    if (vmCreated || (await getVmIp()) !== null) {
      const td = await tearDown(egressGb);
      console.log("[teardown] compute gcp record down:", td.recordOut);
      console.log("[teardown] remaining VMs:", td.remainingVms);
    } else {
      await runProc(
        [GCLOUD, "compute", "firewall-rules", "delete", FW_NAME, `--project=${PROJECT}`, "--quiet"],
        { quiet: true, ok: [0, 1], timeoutMs: 60_000 },
      );
    }
  }
}

if (import.meta.main) {
  const cmd = process.argv[2] ?? "status";
  let maxTexKib = 512;
  let maxOutGb = 24.8;
  for (let i = 3; i < process.argv.length; i++) {
    if (process.argv[i] === "--max-tex-kib" && process.argv[i + 1]) maxTexKib = Number(process.argv[++i]);
    if (process.argv[i] === "--max-out-gb" && process.argv[i + 1]) maxOutGb = Number(process.argv[++i]);
  }
  if (cmd === "run") {
    await cmdRun(maxTexKib, maxOutGb);
  } else if (cmd === "down") {
    const td = await tearDown(0);
    console.log(td);
  } else {
    const r = await runProc([GCLOUD, "compute", "instances", "list", `--project=${PROJECT}`], { timeoutMs: 30_000 });
    console.log(r.out);
  }
}

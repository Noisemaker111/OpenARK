// remote-provision.ts — Provision GCP Ubuntu 24.04 Spot VM with SteamCMD, ASA Dedicated Server (2430930), GE-Proton, and live Rust IoStore HTTP streaming server.
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";

const T0 = performance.now();
const log = (msg: string) => {
  const s = ((performance.now() - T0) / 1000).toFixed(1).padStart(5, " ");
  console.error(`[provision +${s}s] ${msg}`);
};

async function run(
  cmd: string[],
  opts: { cwd?: string; env?: Record<string, string>; ok?: number[]; quiet?: boolean } = {},
): Promise<{ code: number; out: string }> {
  const p = Bun.spawn(cmd, {
    cwd: opts.cwd,
    env: { ...process.env, DEBIAN_FRONTEND: "noninteractive", ...opts.env },
    stdout: "pipe",
    stderr: "pipe",
  });
  let out = "";
  const pump = async (s: ReadableStream<Uint8Array>, sink: NodeJS.WriteStream) => {
    const dec = new TextDecoder();
    for await (const c of s) {
      const txt = dec.decode(c, { stream: true });
      out = (out + txt).slice(-128_000);
      if (!opts.quiet) sink.write(txt);
    }
  };
  await Promise.all([pump(p.stdout, process.stderr), pump(p.stderr, process.stderr)]);
  const code = await p.exited;
  if (!(opts.ok ?? [0]).includes(code)) {
    const tail = out.trimEnd().split("\n").slice(-30).join("\n");
    throw new Error(`Command failed (exit ${code}): ${cmd.join(" ")}\n${tail}`);
  }
  return { code, out };
}

async function installBasePackages() {
  log("Installing base packages (i386 libs for SteamCMD, build-essential, python3, curl, zstd)...");
  await run(["sudo", "dpkg", "--add-architecture", "i386"]);
  await run(["sudo", "apt-get", "update", "-qq"]);
  await run([
    "sudo",
    "apt-get",
    "install",
    "-y",
    "-qq",
    "curl",
    "ca-certificates",
    "tar",
    "zstd",
    "unzip",
    "build-essential",
    "pkg-config",
    "python3",
    "lib32gcc-s1",
    "lib32stdc++6",
    "libc6:i386",
    "libfreetype6",
    "libfontconfig1",
    "libdbus-1-3",
    "xvfb",
  ]);
  log("Base packages installed.");
}

async function installSteamCmdAndAsa() {
  const steamDir = "/opt/steamcmd";
  const asaDir = "/opt/asa-server";
  await run(["sudo", "mkdir", "-p", steamDir, asaDir]);
  await run(["sudo", "chown", "-R", `${process.env.USER}:${process.env.USER}`, steamDir, asaDir]);

  if (!existsSync(path.join(steamDir, "steamcmd.sh"))) {
    log("Downloading Valve SteamCMD Linux tarball...");
    await run([
      "curl",
      "-fsSL",
      "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz",
      "-o",
      "/tmp/steamcmd_linux.tar.gz",
    ]);
    await run(["tar", "-xzf", "/tmp/steamcmd_linux.tar.gz", "-C", steamDir]);
  }

  const exePath = path.join(asaDir, "ShooterGame", "Binaries", "Win64", "ArkAscendedServer.exe");
  if (!existsSync(exePath)) {
    log("Downloading ASA Dedicated Server (AppID 2430930, ~10.98 GB anonymous free login)...");
    const t0 = performance.now();
    // 32-bit Linux SteamCMD MUST set BOTH ForcePlatformType=windows AND ForcePlatformBitness=64 for 2430930!
    await run([
      path.join(steamDir, "steamcmd.sh"),
      "+@sSteamCmdForcePlatformType",
      "windows",
      "+@sSteamCmdForcePlatformBitness",
      "64",
      "+force_install_dir",
      asaDir,
      "+login",
      "anonymous",
      "+app_update",
      "2430930",
      "validate",
      "+quit",
    ]);
    log(`ASA Dedicated Server downloaded in ${((performance.now() - t0) / 1000).toFixed(1)}s.`);
  } else {
    log("ASA Dedicated Server already present.");
  }
  if (!existsSync(exePath)) {
    throw new Error(`ArkAscendedServer.exe missing at ${exePath} after SteamCMD download!`);
  }
}

async function installGeProton(): Promise<string> {
  const protonRoot = "/opt/ge-proton";
  await run(["sudo", "mkdir", "-p", protonRoot, "/opt/asa-proton-compat", "/opt/asa-proton-client"]);
  await run([
    "sudo",
    "chown",
    "-R",
    `${process.env.USER}:${process.env.USER}`,
    protonRoot,
    "/opt/asa-proton-compat",
    "/opt/asa-proton-client",
  ]);

  const findProtonDir = () => {
    for (const ent of readdirSync(protonRoot)) {
      if (ent.includes("aarch64") || ent.includes("arm64")) continue;
      const p = path.join(protonRoot, ent, "proton");
      if (existsSync(p)) return path.join(protonRoot, ent);
    }
    return null;
  };

  let dir = findProtonDir();
  if (!dir) {
    log("Fetching latest x86_64 GE-Proton release metadata from GitHub...");
    const resp = await fetch("https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases?per_page=10", {
      headers: { "User-Agent": "ark-gcp-proto" },
    });
    if (!resp.ok) throw new Error(`GitHub API error: ${resp.status}`);
    const rels = (await resp.json()) as { tag_name: string; assets: { name: string; browser_download_url: string }[] }[];
    let asset: { name: string; browser_download_url: string } | undefined;
    let tag = "";
    for (const rel of rels) {
      const hit = rel.assets.find(
        (a) =>
          a.name.endsWith(".tar.gz") &&
          !a.name.endsWith(".sha512sum") &&
          !a.name.includes("aarch64") &&
          !a.name.includes("arm64"),
      );
      if (hit) {
        asset = hit;
        tag = rel.tag_name;
        break;
      }
    }
    if (!asset) throw new Error("No x86_64 .tar.gz asset found in recent GE-Proton releases");
    log(`Downloading ${asset.name} (${tag})...`);
    const t0 = performance.now();
    await run(["curl", "-fsSL", asset.browser_download_url, "-o", "/tmp/ge-proton.tar.gz"]);
    await run(["tar", "-xzf", "/tmp/ge-proton.tar.gz", "-C", protonRoot]);
    await run(["rm", "-f", "/tmp/ge-proton.tar.gz"]);
    dir = findProtonDir();
    log(`GE-Proton ready at ${dir} (${((performance.now() - t0) / 1000).toFixed(1)}s).`);
  } else {
    log(`GE-Proton already installed at ${dir}.`);
  }
  if (!dir) throw new Error("Failed to locate proton executable after extracting GE-Proton");
  writeFileSync("/opt/ark-gcp/proton-path.txt", `${dir}\n`);
  return dir;
}

async function buildClientStream() {
  const workDir = "/opt/ark-gcp";
  const srcDir = path.join(workDir, "client-stream");
  const binDest = path.join(workDir, "asa-client-stream");

  const cargoBin = `${process.env.HOME}/.cargo/bin/cargo`;
  if (!existsSync(cargoBin)) {
    log("Installing Rust toolchain (minimal profile)...");
    await run([
      "bash",
      "-lc",
      "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal",
    ]);
  }
  log("Compiling asa-client-stream (--release) natively on Linux...");
  const t0 = performance.now();
  await run([cargoBin, "build", "--release"], {
    cwd: srcDir,
    env: { PATH: `${process.env.HOME}/.cargo/bin:${process.env.PATH}` },
  });
  await run(["cp", path.join(srcDir, "target", "release", "asa-client-stream"), binDest]);
  log(`asa-client-stream compiled in ${((performance.now() - t0) / 1000).toFixed(1)}s.`);
}

async function startStreamService() {
  log("Installing & starting asa-stream.service on 0.0.0.0:8088...");
  const unit = `[Unit]
Description=ASA UE 5.8.3 Live IoStore HTTP/1.1 Streaming Server
After=network.target

[Service]
Type=simple
User=${process.env.USER}
ExecStart=/opt/ark-gcp/asa-client-stream serve /opt/asa-server/ShooterGame/Content/Paks 0.0.0.0:8088
Restart=always
RestartSec=2
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
`;
  writeFileSync("/tmp/asa-stream.service", unit);
  await run(["sudo", "mv", "/tmp/asa-stream.service", "/etc/systemd/system/asa-stream.service"]);
  await run(["sudo", "systemctl", "daemon-reload"]);
  await run(["sudo", "systemctl", "enable", "--now", "asa-stream.service"]);

  // Event-driven readiness wait on /health (up to 30s)
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    try {
      const r = await fetch("http://127.0.0.1:8088/health");
      if (r.ok) {
        const body = await r.text();
        log(`asa-stream.service healthy: ${body}`);
        return;
      }
    } catch {}
    await Bun.sleep(250);
  }
  const st = await run(["sudo", "journalctl", "-u", "asa-stream.service", "-n", "40", "--no-pager"], {
    ok: [0, 1],
  });
  throw new Error(`asa-stream.service failed to answer /health:\n${st.out}`);
}

async function main() {
  mkdirSync("/opt/ark-gcp", { recursive: true });
  await installBasePackages();

  // Parallelize the three independent downloads/builds for minimum VM uptime & credit spend!
  log("Running ASA SteamCMD download, GE-Proton download, and Rust client-stream build in parallel...");
  const [protonDir] = await Promise.all([
    installGeProton(),
    installSteamCmdAndAsa(),
    buildClientStream(),
  ]);

  await startStreamService();

  // Verify `.utoc` count and disk footprint
  const paksDir = "/opt/asa-server/ShooterGame/Content/Paks";
  const utocs = readdirSync(paksDir).filter((f) => f.endsWith(".utoc"));
  const summary = {
    ok: true,
    protonDir,
    utocCount: utocs.length,
    streamUrl: "http://0.0.0.0:8088",
    elapsedSec: Number(((performance.now() - T0) / 1000).toFixed(1)),
  };
  console.log(JSON.stringify(summary, null, 2));
}

main().catch((err) => {
  console.error("PROVISION FAILED:", err);
  process.exit(1);
});

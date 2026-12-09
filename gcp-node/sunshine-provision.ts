// sunshine-provision.ts — Provision Ubuntu 24.04 GCP NVIDIA L4 VM with headless Xorg 1080p120, Sunshine NVENC (HEVC/AV1), GE-Proton (NVAPI/DLSS), co-located Wave 9 ASA Server + slim ASA Client on 127.0.0.1:7777, and 15-min idle auto-stop watchdog.
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";

export interface ProvisionConfig {
  user: string;
  idleMin: number;
  width: number;
  height: number;
  refreshHz: number;
  serverPort: number;
  queryPort: number;
  rconPort: number;
  rconPassword: string;
  saveDir: string;
  serverMap: string;
  sessionName: string;
  asaServerDir: string;
  asaClientDir: string;
  workDir: string;
}

export const DEFAULT_PROVISION_CONFIG: ProvisionConfig = {
  user: process.env.USER || "Jk101",
  idleMin: 15,
  width: 1920,
  height: 1080,
  refreshHz: 120,
  serverPort: 7777,
  queryPort: 27015,
  rconPort: 32330,
  rconPassword: "asacloudplay",
  saveDir: "ArkCloudPlay",
  serverMap: "TheIsland_WP",
  sessionName: "JonCloudWave9",
  asaServerDir: "/opt/asa-server",
  asaClientDir: "/opt/asa-client",
  workDir: "/opt/ark-cloud-play",
};

export const SUNSHINE_TCP_PORTS = [47984, 47989, 47990, 48010] as const;
export const SUNSHINE_UDP_PORTS = [47998, 47999, 48000, 48002, 48010] as const;

export const MP_INI_BEGIN_MARKER = "; >>> ASA-MP-LOCAL-OVERRIDE-BEGIN <<<";
export const MP_INI_END_MARKER = "; >>> ASA-MP-LOCAL-OVERRIDE-END <<<";

// Symmetrical Engine.ini override for direct 127.0.0.1:7777 UDP join with ASA_ALLOW_LOCAL_MP=1.
// NEVER set DefaultPlatformService=Null here (causes server UDP bind failure and 3s reload loop).
export const MP_LOCAL_ENGINE_INI_BLOCK = [
  MP_INI_BEGIN_MARKER,
  "[/Script/Engine.Engine]",
  "!NetDriverDefinitions=ClearArray",
  '+NetDriverDefinitions=(DefName="GameNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  '+NetDriverDefinitions=(DefName="BeaconNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  "",
  "[/Script/Engine.GameEngine]",
  "!NetDriverDefinitions=ClearArray",
  '+NetDriverDefinitions=(DefName="GameNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  '+NetDriverDefinitions=(DefName="BeaconNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  "",
  "[/Script/ShooterGame.ShooterEngine]",
  "!NetDriverDefinitions=ClearArray",
  '+NetDriverDefinitions=(DefName="GameNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  '+NetDriverDefinitions=(DefName="BeaconNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")',
  "",
  "[/Script/OnlineSubsystemUtils.IpNetDriver]",
  'NetConnectionClassName="/Script/OnlineSubsystemUtils.IpConnection"',
  "",
  "[SystemSettings]",
  "net.AllowEncryption=0",
  "net.IgnoreNetworkChecksumMismatch=1",
  MP_INI_END_MARKER,
].join("\n");

/** Minimal 128-byte EDID v1.4 block advertising a headless 1920x1080@120 Hz digital display for NVIDIA L4 Xorg. */
export function buildSynthetic1080p120EdidBytes(): Uint8Array {
  // Base 128-byte EDID with 1920x1080 @ 120Hz CVT-RB timing (pixel clock 285.50 MHz -> 28550 -> 0x6F86 LE)
  const edid = new Uint8Array(128);
  // Header
  edid.set([0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00], 0);
  // Manufacturer ID "ARK" (A=1, R=18, K=11 -> 0b0_00001_10010_01011 = 0x064B)
  edid[8] = 0x06;
  edid[9] = 0x4b;
  // Product code 0x0120, serial 1, week 1, year 2026 (36)
  edid[10] = 0x20;
  edid[11] = 0x01;
  edid[12] = 0x01;
  edid[16] = 1;
  edid[17] = 36;
  // EDID 1.4
  edid[18] = 1;
  edid[19] = 4;
  // Digital input, 8-bit, DisplayPort
  edid[20] = 0xa5;
  edid[21] = 53; // 53 cm wide (~24")
  edid[22] = 30; // 30 cm tall
  edid[23] = 120; // gamma 2.2
  edid[24] = 0x06; // RGB444 + preferred timing
  // Standard sRGB chromaticity
  edid.set([0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54], 25);
  // Standard timings unused (0x01 0x01)
  for (let i = 38; i < 54; i += 2) {
    edid[i] = 0x01;
    edid[i + 1] = 0x01;
  }
  // Detailed Timing Descriptor #1: 1920x1080 @ 120Hz CVT-RB (285.50 MHz, Hblank=160, Vblank=64)
  // Hactive = 1920 (0x780), Hblank = 160 (0x0A0), Vactive = 1080 (0x438), Vblank = 64 (0x040)
  // HsyncOffset = 48, HsyncPulse = 32, VsyncOffset = 3, VsyncPulse = 5
  const dtd = [
    0x86, 0x6f, // 28550 (285.50 MHz)
    0x80, 0xa0, 0x70, // Hactive low, Hblank low, Hactive/Hblank high
    0x38, 0x40, 0x40, // Vactive low, Vblank low, Vactive/Vblank high
    0x30, 0x20, 0x35, 0x00, // Hsync offset=48, Hsync width=32, Vsync offset=3 width=5
    0x12, 0x2c, 0x21, // image size 530x300 mm
    0x00, 0x00, // borders
    0x1a, // non-interlaced, digital separate +H/-V
  ];
  edid.set(dtd, 54);
  // Monitor range limits descriptor (24..144 Hz, 30..160 kHz, max 300 MHz)
  edid.set(
    [0x00, 0x00, 0x00, 0xfd, 0x00, 24, 144, 30, 160, 30, 0x00, 0x0a, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20],
    72,
  );
  // Monitor name descriptor: "ARK L4 1080p120"
  edid.set(
    [
      0x00, 0x00, 0x00, 0xfc, 0x00,
      0x41, 0x52, 0x4b, 0x20, 0x4c, 0x34, 0x20, 0x31, 0x30, 0x38, 0x30, 0x70, 0x0a,
    ],
    90,
  );
  // Dummy descriptor
  edid.set([0x00, 0x00, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 108);
  edid[126] = 0; // extension count
  let sum = 0;
  for (let i = 0; i < 127; i++) sum = (sum + edid[i]) & 0xff;
  edid[127] = (256 - sum) & 0xff;
  return edid;
}

/** Generate Xorg headless NVIDIA L4 config with virtual EDID 1920x1080@120 Hz output. */
export function buildXorgHeadlessConfig(width = 1920, height = 1080, refreshHz = 120, busId?: string): string {
  const modeName = `${width}x${height}_${refreshHz}`;
  const busLine = busId ? `    BusID          "${busId}"\n` : "";
  return `# Generated by sunshine-provision.ts — Headless NVIDIA L4 virtual display (${width}x${height}@${refreshHz}Hz)
Section "ServerLayout"
    Identifier     "Layout0"
    Screen      0  "Screen0" 0 0
EndSection

Section "Monitor"
    Identifier     "Monitor0"
    VendorName     "ARKCloud"
    ModelName      "VirtualEDID-${modeName}"
    HorizSync       30.0 - 160.0
    VertRefresh     24.0 - 144.0
    Option         "DPMS" "false"
EndSection

Section "Device"
    Identifier     "Device0"
    Driver         "nvidia"
    VendorName     "NVIDIA Corporation"
${busLine}    Option         "AllowEmptyInitialConfiguration" "true"
    Option         "ConnectedMonitor" "DFP-0"
    Option         "UseDisplayDevice" "DFP-0"
    Option         "CustomEDID" "DFP-0:/etc/X11/ark-edid-1080p120.bin"
    Option         "HardDPMS" "false"
    Option         "UseHotplugEvents" "false"
    Option         "Coolbits" "0"
EndSection

Section "Screen"
    Identifier     "Screen0"
    Device         "Device0"
    Monitor        "Monitor0"
    DefaultDepth    24
    Option         "MetaModes" "DFP-0: ${width}x${height}_${refreshHz} +0+0"
    SubSection     "Display"
        Depth       24
        Modes      "${width}x${height}"
    EndSubSection
EndSection
`;
}

/** Generate Sunshine config tuned for NVIDIA L4 Ada Lovelace low-latency HEVC + AV1 NVENC streaming. */
export function buildSunshineConfig(cfg: Partial<ProvisionConfig> = {}): string {
  const workDir = cfg.workDir ?? DEFAULT_PROVISION_CONFIG.workDir;
  return `# Generated by sunshine-provision.ts — NVIDIA L4 NVENC low-latency Moonlight host
sunshine_name = ARK-Cloud-L4
encoder = nvenc
nvenc_preset = 1
nvenc_twopass = quarter_res
nvenc_spatial_aq = disabled
nvenc_vbv_increase = 0
nvenc_h264_cavlc = disabled
hevc_mode = 2
av1_mode = 2
min_threads = 2
fec_percentage = 20
qp = 28
port = 47989
address_family = ipv4
# Web UI (TCP 47990) is firewalled strictly to Jon's /32 IPv4 CIDR on GCP.
origin_web_ui_allowed = wan
file_apps = ${workDir}/sunshine-apps.json
min_log_level = info
`;
}

/** Generate Sunshine apps.json exposing the co-located ASA Wave 9 loopback session to Moonlight. */
export function buildSunshineAppsJson(cfg: Partial<ProvisionConfig> = {}): string {
  const workDir = cfg.workDir ?? DEFAULT_PROVISION_CONFIG.workDir;
  const width = cfg.width ?? DEFAULT_PROVISION_CONFIG.width;
  const height = cfg.height ?? DEFAULT_PROVISION_CONFIG.height;
  const refreshHz = cfg.refreshHz ?? DEFAULT_PROVISION_CONFIG.refreshHz;
  const payload = {
    env: {
      DISPLAY: ":0",
      PROTON_ENABLE_NVAPI: "1",
      DXVK_ENABLE_NVAPI: "1",
      ASA_ALLOW_LOCAL_MP: "1",
      ASA_CONNECT_URL: `127.0.0.1:${cfg.serverPort ?? DEFAULT_PROVISION_CONFIG.serverPort}`,
    },
    apps: [
      {
        name: "ARK: Survival Ascended (Wave 9 Loopback)",
        "output": `${workDir}/logs/sunshine-asa-client.log`,
        "cmd": `${workDir}/launch-asa-client.sh`,
        "working-dir": `${cfg.asaClientDir ?? DEFAULT_PROVISION_CONFIG.asaClientDir}/ShooterGame/Binaries/Win64`,
        "prep-cmd": [
          {
            "do": `xrandr --display :0 --output DFP-0 --mode ${width}x${height} --rate ${refreshHz} || true`,
            "undo": "",
          },
        ],
        "auto-detach": "true",
        "wait-all": "true",
      },
      {
        name: "Cloud Desktop (1080p120)",
        "cmd": "",
        "image-path": "desktop.png",
      },
    ],
  };
  return `${JSON.stringify(payload, null, 2)}\n`;
}

/** Generate standalone Bun Source RCON SaveWorld + DoExit helper executed on graceful stop and idle shutdown. */
export function buildRconSaveExitScript(cfg: Partial<ProvisionConfig> = {}): string {
  const rconPort = cfg.rconPort ?? DEFAULT_PROVISION_CONFIG.rconPort;
  const rconPassword = cfg.rconPassword ?? DEFAULT_PROVISION_CONFIG.rconPassword;
  return `#!/usr/bin/env bun
// Auto-generated by sunshine-provision.ts — Source RCON SaveWorld + DoExit helper for Wave 9 ASA Server.
import net from "node:net";

const HOST = "127.0.0.1";
const PORT = Number(process.env.ASA_RCON_PORT ?? ${rconPort});
const PASSWORD = process.env.ASA_RCON_PASSWORD ?? ${JSON.stringify(rconPassword)};

function sendRcon(command: string, timeoutMs = 8000): Promise<string> {
  return new Promise((resolve, reject) => {
    const sock = net.createConnection({ host: HOST, port: PORT });
    let buf = Buffer.alloc(0);
    let authed = false;
    let settled = false;
    const done = (err: Error | null, reply = "") => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { sock.destroy(); } catch {}
      if (err) reject(err);
      else resolve(reply);
    };
    const sendPkt = (id: number, type: number, body: string) => {
      const b = Buffer.from(body, "utf8");
      const pkt = Buffer.alloc(14 + b.length);
      pkt.writeInt32LE(10 + b.length, 0);
      pkt.writeInt32LE(id, 4);
      pkt.writeInt32LE(type, 8);
      b.copy(pkt, 12);
      sock.write(pkt);
    };
    const timer = setTimeout(() => done(new Error(\`RCON timeout (\${command})\`)), timeoutMs);
    sock.on("error", (e) => done(e));
    sock.on("connect", () => sendPkt(1, 3, PASSWORD));
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 4) {
        const len = buf.readInt32LE(0);
        if (len < 10 || len > 1024 * 1024) return done(new Error(\`bad RCON len \${len}\`));
        if (buf.length < 4 + len) break;
        const id = buf.readInt32LE(4);
        const type = buf.readInt32LE(8);
        const body = buf.subarray(12, 4 + len - 2).toString("utf8");
        buf = buf.subarray(4 + len);
        if (!authed && type === 2) {
          if (id === -1) return done(new Error("RCON auth failed"));
          authed = true;
          sendPkt(2, 2, command);
        } else if (authed && id === 2) {
          return done(null, body.trim());
        }
      }
    });
  });
}

const mode = process.argv[2] ?? "save-and-exit";
try {
  const saveReply = await sendRcon("SaveWorld", 15000);
  console.log(\`[rcon] SaveWorld -> \${saveReply || "ok"}\`);
  if (mode === "save-and-exit") {
    const exitReply = await sendRcon("DoExit", 5000).catch((e) => String(e));
    console.log(\`[rcon] DoExit -> \${exitReply || "sent"}\`);
  }
} catch (err) {
  console.error(\`[rcon] warning: \${err instanceof Error ? err.message : String(err)}\`);
  process.exit(mode === "strict" ? 1 : 0);
}
`;
}

/** Generate systemd unit for co-located Wave 9 ASA Dedicated Server under GE-Proton on loopback. */
export function buildAsaServerServiceUnit(cfg: Partial<ProvisionConfig> = {}): string {
  const c = { ...DEFAULT_PROVISION_CONFIG, ...cfg };
  const win64 = `${c.asaServerDir}/ShooterGame/Binaries/Win64`;
  // Note: ServerAdminPassword MUST remain LAST in the ASA launch URL (greedy parser!).
  const mapUrl = `${c.serverMap}?listen?Port=${c.serverPort}?QueryPort=${c.queryPort}?RCONEnabled=True?RCONPort=${c.rconPort}?AltSaveDirectoryName=${c.saveDir}?SessionName=${c.sessionName}?ServerAdminPassword=${c.rconPassword}`;
  return `[Unit]
Description=ASA Wave 9 Dedicated Server (GE-Proton, 127.0.0.1:${c.serverPort} loopback)
After=network-online.target

[Service]
Type=simple
User=${c.user}
WorkingDirectory=${win64}
Environment=STEAM_COMPAT_DATA_PATH=/opt/asa-proton-compat
Environment=STEAM_COMPAT_CLIENT_INSTALL_PATH=/opt/asa-proton-client
Environment=WINEDLLOVERRIDES=version=n,b
Environment=ASA_ALLOW_LOCAL_MP=1
Environment=ASA_PAYLOAD_DIR=${win64}
Environment=AWS_EC2_METADATA_DISABLED=true
ExecStart=/bin/bash -lc 'PROTON_DIR=$(cat ${c.workDir}/proton-path.txt | tr -d "\\r\\n"); exec python3 "$PROTON_DIR/proton" run ./ArkAscendedServer.exe "${mapUrl}" -AltSaveDirectoryName=${c.saveDir} -NoBattlEye -ServerGameLog -unattended -NoHangDetection -noundermeshchecking'
ExecStop=/bin/bash -lc '$HOME/.bun/bin/bun ${c.workDir}/rcon-save-exit.ts save-and-exit; for i in $(seq 1 20); do pgrep -f ArkAscendedServer.exe >/dev/null || exit 0; sleep 1; done'
TimeoutStopSec=30
Restart=on-failure
RestartSec=3
LimitNOFILE=1048576

[Install]
WantedBy=multi-user.target
`;
}

/** Generate launch script for slim ASA Client under GE-Proton with NVIDIA L4 NVAPI/DLSS + loopback MP join. */
export function buildClientLaunchScript(cfg: Partial<ProvisionConfig> = {}): string {
  const c = { ...DEFAULT_PROVISION_CONFIG, ...cfg };
  const win64 = `${c.asaClientDir}/ShooterGame/Binaries/Win64`;
  return `#!/usr/bin/env bash
# Auto-generated by sunshine-provision.ts — Launches slim ArkAscended.exe under GE-Proton with L4 DLSS + 127.0.0.1:${c.serverPort} Wave 9 loopback join.
set -euo pipefail

export DISPLAY=":0"
export STEAM_COMPAT_DATA_PATH="/opt/asa-client-proton-compat"
export STEAM_COMPAT_CLIENT_INSTALL_PATH="/opt/asa-proton-client"
export PROTON_ENABLE_NVAPI=1
export DXVK_ENABLE_NVAPI=1
export VKD3D_CONFIG="dxr11"
export WINEDLLOVERRIDES="version=n,b"
export ASA_ALLOW_LOCAL_MP=1
export ASA_CONNECT_URL="127.0.0.1:${c.serverPort}"
export ASA_PROF_RUN="cloud_l4_loopback"

PROTON_DIR="$(tr -d '\\r\\n' < ${c.workDir}/proton-path.txt)"
if [ ! -x "${win64}/ArkAscended.exe" ] && [ ! -f "${win64}/ArkAscended.exe" ]; then
  echo "ERROR: Slim ASA client not found at ${win64}/ArkAscended.exe" >&2
  exit 1
fi

# Ensure co-located Wave 9 server is running before launching client
if ! systemctl is-active --quiet asa-wave9-server.service; then
  sudo systemctl start asa-wave9-server.service || true
fi

cd "${win64}"
exec python3 "$PROTON_DIR/proton" run ./ArkAscended.exe \\
  -NoBattlEye \\
  -NOSPLASH \\
  -unattended \\
  -Fullscreen \\
  -ResX=${c.width} \\
  -ResY=${c.height}
`;
}

/** Generate the 60s systemd idle-shutdown watchdog script (SaveWorld + DoExit + shutdown -h now after idleMin). */
export function buildIdleWatchdogScript(cfg: Partial<ProvisionConfig> = {}): string {
  const c = { ...DEFAULT_PROVISION_CONFIG, ...cfg };
  return `#!/usr/bin/env bun
// Auto-generated by sunshine-provision.ts — Auto-Stop Safety Net #1:
// Checks active Sunshine/Moonlight client streams every 60s; after ${c.idleMin} idle min,
// runs RCON SaveWorld + DoExit on Wave 9 ASA server and powers off the VM ($0/hr GPU).
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";

const IDLE_LIMIT_MIN = Number(process.env.ARK_IDLE_MIN ?? ${c.idleMin});
const STATE_DIR = "/run/ark-cloud-play";
const STATE_FILE = \`\${STATE_DIR}/idle-minutes\`;
const INHIBIT_FILE = \`\${STATE_DIR}/inhibit-idle\`;
const LOG_FILE = "${c.workDir}/logs/idle-watchdog.log";

function log(msg: string) {
  const line = \`[\${new Date().toISOString()}] \${msg}\\n\`;
  process.stderr.write(line);
  try {
    mkdirSync("${c.workDir}/logs", { recursive: true });
    writeFileSync(LOG_FILE, line, { flag: "a" });
  } catch {}
}

function hasActiveMoonlightStream(): boolean {
  // Check established/connected UDP/TCP sockets on Sunshine media & control ports (47998-48000, 48010)
  const udp = Bun.spawnSync(["ss", "-H", "-un", "state", "connected"]);
  const tcp = Bun.spawnSync(["ss", "-H", "-tn", "state", "established"]);
  const combined = udp.stdout.toString() + "\\n" + tcp.stdout.toString();
  if (/:(47998|47999|48000|48010)\\b/.test(combined)) {
    return true;
  }
  // Secondary check: Sunshine active session indicator in recent journald output (<90s)
  const j = Bun.spawnSync([
    "journalctl",
    "-u",
    "sunshine.service",
    "--since",
    "90 seconds ago",
    "--no-pager",
    "-q",
  ]);
  const jOut = j.stdout.toString();
  if (/CLIENT CONNECTED|New streaming session|Launching app/i.test(jOut) && !/CLIENT DISCONNECTED/i.test(jOut)) {
    return true;
  }
  return false;
}

mkdirSync(STATE_DIR, { recursive: true });

if (existsSync(INHIBIT_FILE)) {
  writeFileSync(STATE_FILE, "0\\n");
  log("inhibit-idle file present; idle counter reset to 0.");
  process.exit(0);
}

if (hasActiveMoonlightStream()) {
  writeFileSync(STATE_FILE, "0\\n");
  log("Active Sunshine/Moonlight stream detected; idle counter reset to 0.");
  process.exit(0);
}

const prev = existsSync(STATE_FILE) ? Number(readFileSync(STATE_FILE, "utf8").trim()) || 0 : 0;
const next = prev + 1;
writeFileSync(STATE_FILE, \`\${next}\\n\`);
log(\`Zero active Moonlight streams: idle \${next}/\${IDLE_LIMIT_MIN} min.\`);

if (next >= IDLE_LIMIT_MIN) {
  log(\`Idle limit (\${IDLE_LIMIT_MIN} min) reached! Running SaveWorld + DoExit and shutting down VM.\`);
  Bun.spawnSync(["/home/${c.user}/.bun/bin/bun", "${c.workDir}/rcon-save-exit.ts", "save-and-exit"], {
    stdout: "inherit",
    stderr: "inherit",
  });
  Bun.spawnSync(["sudo", "systemctl", "stop", "asa-wave9-server.service"], { stdout: "inherit", stderr: "inherit" });
  Bun.spawnSync(["sudo", "systemctl", "stop", "sunshine.service"], { stdout: "inherit", stderr: "inherit" });
  Bun.spawnSync(["sudo", "/sbin/shutdown", "-h", "now"], { stdout: "inherit", stderr: "inherit" });
}
`;
}

/** Generate systemd service + 60s timer units for the idle auto-stop watchdog + Xorg + Sunshine services. */
export function buildIdleWatchdogSystemdUnits(cfg: Partial<ProvisionConfig> = {}): {
  service: string;
  timer: string;
  xorgService: string;
  openboxService: string;
  sunshineService: string;
} {
  const c = { ...DEFAULT_PROVISION_CONFIG, ...cfg };
  const bunBin = `/home/${c.user}/.bun/bin/bun`;

  const service = `[Unit]
Description=ARK Cloud-Play Idle Stream Watchdog (SaveWorld + DoExit + shutdown -h now)
After=sunshine.service

[Service]
Type=oneshot
User=${c.user}
Environment=ARK_IDLE_MIN=${c.idleMin}
ExecStart=${bunBin} ${c.workDir}/idle-watchdog.ts
`;

  const timer = `[Unit]
Description=Run ARK Cloud-Play Idle Stream Watchdog every 60 seconds

[Timer]
OnBootSec=180s
OnUnitActiveSec=60s
AccuracySec=5s
Unit=ark-idle-watchdog.service

[Install]
WantedBy=timers.target
`;

  const xorgService = `[Unit]
Description=Headless NVIDIA L4 Xorg Display (:0, ${c.width}x${c.height}@${c.refreshHz}Hz)
After=systemd-user-sessions.service

[Service]
Type=simple
ExecStart=/usr/bin/Xorg :0 -config /etc/X11/xorg-nvidia-headless.conf -noreset +extension GLX +extension RANDR +extension RENDER vt7
ExecStartPost=/bin/bash -c 'for i in $(seq 1 30); do DISPLAY=:0 xrandr >/dev/null 2>&1 && exit 0; sleep 0.5; done; exit 1'
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
`;

  const openboxService = `[Unit]
Description=Headless Openbox Window Manager on :0
After=ark-xorg.service
Requires=ark-xorg.service

[Service]
Type=simple
User=${c.user}
Environment=DISPLAY=:0
ExecStart=/usr/bin/openbox
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
`;

  const sunshineService = `[Unit]
Description=Sunshine NVIDIA L4 NVENC Moonlight Game Streaming Host
After=ark-xorg.service ark-openbox.service network-online.target
Requires=ark-xorg.service

[Service]
Type=simple
User=${c.user}
Environment=DISPLAY=:0
Environment=XDG_RUNTIME_DIR=/run/user/1000
ExecStart=/usr/bin/sunshine ${c.workDir}/sunshine.conf
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
`;

  return { service, timer, xorgService, openboxService, sunshineService };
}

// ============================================================================
// Remote VM Provisioning Runtime (executes on Ubuntu 24.04 GCP L4 VM only)
// ============================================================================

const T0 = performance.now();
const log = (msg: string) => {
  const s = ((performance.now() - T0) / 1000).toFixed(1).padStart(5, " ");
  console.error(`[sunshine-provision +${s}s] ${msg}`);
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

function parseRemoteArgs(argv: string[]): ProvisionConfig {
  const cfg: ProvisionConfig = { ...DEFAULT_PROVISION_CONFIG };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--idle-min" && argv[i + 1]) cfg.idleMin = Number(argv[++i]);
    else if (a === "--save-dir" && argv[i + 1]) cfg.saveDir = argv[++i];
    else if (a === "--rcon-password" && argv[i + 1]) cfg.rconPassword = argv[++i];
    else if (a === "--width" && argv[i + 1]) cfg.width = Number(argv[++i]);
    else if (a === "--height" && argv[i + 1]) cfg.height = Number(argv[++i]);
    else if (a === "--refresh-hz" && argv[i + 1]) cfg.refreshHz = Number(argv[++i]);
  }
  return cfg;
}

async function installGpuAndDesktopPackages() {
  log("Installing NVIDIA L4 driver/NVENC, Vulkan, Xorg headless, Openbox, PulseAudio, and i386 SteamCMD libs...");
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
    "python3",
    "iproute2",
    "gcc",
    "liblzma-dev",
    "strace",
    "pciutils",
    "lib32gcc-s1",
    "lib32stdc++6",
    "libc6:i386",
    "libfreetype6",
    "libfontconfig1",
    "libdbus-1-3",
    "libvulkan1",
    "libgl1",
    "vulkan-tools",
    "xserver-xorg-core",
    "x11-xserver-utils",
    "xauth",
    "openbox",
    "pulseaudio",
    "pulseaudio-utils",
    "avahi-daemon",
    "libcap2-bin",
    "nvidia-driver-550",
    "libnvidia-encode-550",
  ]);
  await run(["sudo", "modprobe", "nvidia"], { ok: [0, 1] });
  await run(["sudo", "modprobe", "nvidia_modeset"], { ok: [0, 1] });
  await run(["sudo", "modprobe", "nvidia_drm"], { ok: [0, 1] });
  await run(["sudo", "modprobe", "nvidia_uvm"], { ok: [0, 1] });
  log("NVIDIA driver, Vulkan, and headless Xorg packages installed.");
}

async function installSunshine() {
  const check = await run(["which", "sunshine"], { ok: [0, 1], quiet: true });
  if (check.code === 0) {
    log("Sunshine already installed.");
    return;
  }
  log("Fetching latest Sunshine Ubuntu 24.04 amd64 .deb from GitHub...");
  const resp = await fetch("https://api.github.com/repos/LizardByte/Sunshine/releases/latest", {
    headers: { "User-Agent": "ark-cloud-play" },
  });
  if (!resp.ok) throw new Error(`GitHub Sunshine API error: ${resp.status}`);
  const rel = (await resp.json()) as { tag_name: string; assets: { name: string; browser_download_url: string }[] };
  const deb = rel.assets.find((a) => a.name === "sunshine-ubuntu-24.04-amd64.deb")
    ?? rel.assets.find((a) => a.name.includes("ubuntu-24.04") && a.name.endsWith(".deb"));
  if (!deb) throw new Error(`No Ubuntu 24.04 .deb asset found in Sunshine release ${rel.tag_name}`);
  log(`Downloading ${deb.name} (${rel.tag_name})...`);
  await run(["curl", "-fsSL", deb.browser_download_url, "-o", "/tmp/sunshine.deb"]);
  await run(["sudo", "apt-get", "install", "-y", "-qq", "/tmp/sunshine.deb"]);
  await run(["rm", "-f", "/tmp/sunshine.deb"]);
  // Grant CAP_SYS_ADMIN for KMS/NvFBC capture if needed
  const sunBin = (await run(["readlink", "-f", "/usr/bin/sunshine"], { ok: [0, 1], quiet: true })).out.trim() || "/usr/bin/sunshine";
  await run(["sudo", "setcap", "cap_sys_admin+p", sunBin], { ok: [0, 1] });
  log("Sunshine installed.");
}

async function installSteamCmdAndAsaServer(cfg: ProvisionConfig) {
  const steamDir = "/opt/steamcmd";
  await run(["sudo", "mkdir", "-p", steamDir, cfg.asaServerDir, cfg.asaClientDir]);
  await run(["sudo", "chown", "-R", `${cfg.user}:${cfg.user}`, steamDir, cfg.asaServerDir, cfg.asaClientDir]);

  if (!existsSync(path.join(steamDir, "steamcmd.sh"))) {
    log("Downloading SteamCMD...");
    await run([
      "curl",
      "-fsSL",
      "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz",
      "-o",
      "/tmp/steamcmd_linux.tar.gz",
    ]);
    await run(["tar", "-xzf", "/tmp/steamcmd_linux.tar.gz", "-C", steamDir]);
    await run(["rm", "-f", "/tmp/steamcmd_linux.tar.gz"]);
  }

  const exePath = path.join(cfg.asaServerDir, "ShooterGame", "Binaries", "Win64", "ArkAscendedServer.exe");
  if (!existsSync(exePath)) {
    log("Downloading ASA Dedicated Server (AppID 2430930)...");
    await run([
      path.join(steamDir, "steamcmd.sh"),
      "+@sSteamCmdForcePlatformType",
      "windows",
      "+@sSteamCmdForcePlatformBitness",
      "64",
      "+force_install_dir",
      cfg.asaServerDir,
      "+login",
      "anonymous",
      "+app_update",
      "2430930",
      "validate",
      "+quit",
    ]);
  } else {
    log("ASA Dedicated Server already present on persistent disk.");
  }
}

async function installGeProton(cfg: ProvisionConfig): Promise<string> {
  const protonRoot = "/opt/ge-proton";
  await run([
    "sudo",
    "mkdir",
    "-p",
    protonRoot,
    "/opt/asa-proton-compat",
    "/opt/asa-client-proton-compat",
    "/opt/asa-proton-client",
  ]);
  await run([
    "sudo",
    "chown",
    "-R",
    `${cfg.user}:${cfg.user}`,
    protonRoot,
    "/opt/asa-proton-compat",
    "/opt/asa-client-proton-compat",
    "/opt/asa-proton-client",
  ]);

  const findProton = () => {
    for (const ent of readdirSync(protonRoot)) {
      if (ent.includes("aarch64") || ent.includes("arm64")) continue;
      if (existsSync(path.join(protonRoot, ent, "proton"))) return path.join(protonRoot, ent);
    }
    return null;
  };

  let dir = findProton();
  if (!dir) {
    log("Downloading latest x86_64 GE-Proton...");
    const resp = await fetch("https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases?per_page=10", {
      headers: { "User-Agent": "ark-cloud-play" },
    });
    if (!resp.ok) throw new Error(`GitHub GE-Proton API error: ${resp.status}`);
    const rels = (await resp.json()) as { tag_name: string; assets: { name: string; browser_download_url: string }[] }[];
    let asset: { name: string; browser_download_url: string } | undefined;
    for (const rel of rels) {
      asset = rel.assets.find(
        (a) =>
          a.name.endsWith(".tar.gz") &&
          !a.name.endsWith(".sha512sum") &&
          !a.name.includes("aarch64") &&
          !a.name.includes("arm64"),
      );
      if (asset) break;
    }
    if (!asset) throw new Error("No x86_64 GE-Proton tarball found");
    await run(["curl", "-fsSL", asset.browser_download_url, "-o", "/tmp/ge-proton.tar.gz"]);
    await run(["tar", "-xzf", "/tmp/ge-proton.tar.gz", "-C", protonRoot]);
    await run(["rm", "-f", "/tmp/ge-proton.tar.gz"]);
    dir = findProton();
  }
  if (!dir) throw new Error("GE-Proton missing after extraction");
  writeFileSync(path.join(cfg.workDir, "proton-path.txt"), `${dir}\n`);
  return dir;
}

async function installConfigsAndUnits(cfg: ProvisionConfig) {
  mkdirSync(path.join(cfg.workDir, "logs"), { recursive: true });

  // Headless 1920x1080@120Hz EDID + Xorg config (with exact NVIDIA L4 PCI BusID)
  let busId: string | undefined;
  const smiBus = await run(["nvidia-smi", "--query-gpu=pci.bus_id", "--format=csv,noheader"], { ok: [0, 1], quiet: true });
  const mBus = /([0-9a-fA-F]+):([0-9a-fA-F]{2}):([0-9a-fA-F]{2})\.([0-9a-fA-F])/.exec(smiBus.out.trim());
  if (mBus) {
    busId = `PCI:${parseInt(mBus[2], 16)}:${parseInt(mBus[3], 16)}:${parseInt(mBus[4], 16)}`;
    log(`Detected NVIDIA L4 Xorg BusID: ${busId}`);
  }
  writeFileSync("/tmp/ark-edid-1080p120.bin", buildSynthetic1080p120EdidBytes());
  writeFileSync("/tmp/xorg-nvidia-headless.conf", buildXorgHeadlessConfig(cfg.width, cfg.height, cfg.refreshHz, busId));
  await run(["sudo", "rm", "-f", "/etc/X11/xorg.conf.d/10-nvidia-headless.conf"], { ok: [0, 1] });
  await run(["sudo", "mv", "/tmp/ark-edid-1080p120.bin", "/etc/X11/ark-edid-1080p120.bin"]);
  await run(["sudo", "mv", "/tmp/xorg-nvidia-headless.conf", "/etc/X11/xorg-nvidia-headless.conf"]);

  // Sunshine config, apps & initial Web UI credentials for automated PIN pairing
  writeFileSync(path.join(cfg.workDir, "sunshine.conf"), buildSunshineConfig(cfg));
  writeFileSync(path.join(cfg.workDir, "sunshine-apps.json"), buildSunshineAppsJson(cfg));
  await run(["sunshine", `${cfg.workDir}/sunshine.conf`, "--creds", "arkplay", cfg.rconPassword], {
    ok: [0, 1],
    quiet: true,
  });

  // RCON helper, client launch script, idle watchdog script
  const rconPath = path.join(cfg.workDir, "rcon-save-exit.ts");
  const clientLaunchPath = path.join(cfg.workDir, "launch-asa-client.sh");
  const watchdogPath = path.join(cfg.workDir, "idle-watchdog.ts");
  writeFileSync(rconPath, buildRconSaveExitScript(cfg));
  writeFileSync(clientLaunchPath, buildClientLaunchScript(cfg));
  writeFileSync(watchdogPath, buildIdleWatchdogScript(cfg));
  await run(["chmod", "+x", rconPath, clientLaunchPath, watchdogPath]);

  // Install Wave 9 DLLs if uploaded into workDir
  const serverWin64 = path.join(cfg.asaServerDir, "ShooterGame", "Binaries", "Win64");
  const clientWin64 = path.join(cfg.asaClientDir, "ShooterGame", "Binaries", "Win64");
  if (existsSync(path.join(cfg.workDir, "asa_loader.dll")) && existsSync(serverWin64)) {
    await run(["cp", path.join(cfg.workDir, "asa_loader.dll"), path.join(serverWin64, "VERSION.dll")]);
  }
  if (existsSync(path.join(cfg.workDir, "asa_payload.dll")) && existsSync(serverWin64)) {
    await run(["cp", path.join(cfg.workDir, "asa_payload.dll"), path.join(serverWin64, "asa_payload.dll")]);
  }
  if (existsSync(path.join(cfg.workDir, "asa_client_prof.dll")) && existsSync(clientWin64)) {
    await run(["cp", path.join(cfg.workDir, "asa_client_prof.dll"), path.join(clientWin64, "VERSION.dll")]);
  }

  // Symmetrical Engine.ini override for loopback direct IPv4 join
  for (const iniPath of [
    path.join(cfg.asaServerDir, "ShooterGame", "Saved", "Config", "WindowsServer", "Engine.ini"),
    path.join(cfg.asaClientDir, "ShooterGame", "Saved", "Config", "Windows", "Engine.ini"),
  ]) {
    mkdirSync(path.dirname(iniPath), { recursive: true });
    writeFileSync(iniPath, `${MP_LOCAL_ENGINE_INI_BLOCK}\n`);
  }

  // Systemd units (Xorg, Openbox, Sunshine, Wave 9 server, 60s Idle Watchdog timer)
  const units = buildIdleWatchdogSystemdUnits(cfg);
  const unitFiles: Array<[string, string]> = [
    ["ark-xorg.service", units.xorgService],
    ["ark-openbox.service", units.openboxService],
    ["sunshine.service", units.sunshineService],
    ["asa-wave9-server.service", buildAsaServerServiceUnit(cfg)],
    ["ark-idle-watchdog.service", units.service],
    ["ark-idle-watchdog.timer", units.timer],
  ];
  for (const [name, content] of unitFiles) {
    writeFileSync(`/tmp/${name}`, content);
    await run(["sudo", "mv", `/tmp/${name}`, `/etc/systemd/system/${name}`]);
  }

  // Allow non-interactive watchdog shutdown + service stop via scoped sudoers drop-in
  const sudoers = `${cfg.user} ALL=(root) NOPASSWD: /sbin/shutdown, /bin/systemctl stop asa-wave9-server.service, /bin/systemctl start asa-wave9-server.service, /bin/systemctl stop sunshine.service\n`;
  writeFileSync("/tmp/ark-cloud-play-sudoers", sudoers);
  await run(["sudo", "mv", "/tmp/ark-cloud-play-sudoers", "/etc/sudoers.d/ark-cloud-play"]);
  await run(["sudo", "chmod", "0440", "/etc/sudoers.d/ark-cloud-play"]);

  await run(["sudo", "loginctl", "enable-linger", cfg.user], { ok: [0, 1] });
  await run(["sudo", "systemctl", "daemon-reload"]);
  await run(["sudo", "systemctl", "enable", "ark-xorg.service", "ark-openbox.service", "sunshine.service", "asa-wave9-server.service", "ark-idle-watchdog.timer"]);
  await run(["sudo", "systemctl", "start", "ark-idle-watchdog.timer"]);
}

async function runProvision() {
  const cfg = parseRemoteArgs(process.argv.slice(2));
  await run(["sudo", "mkdir", "-p", cfg.workDir, "/run/ark-cloud-play"]);
  await run(["sudo", "chown", "-R", `${cfg.user}:${cfg.user}`, cfg.workDir, "/run/ark-cloud-play"]);
  // Inhibit idle auto-stop while initial provisioning runs
  writeFileSync("/run/ark-cloud-play/inhibit-idle", "provisioning\n");

  try {
    await installGpuAndDesktopPackages();
    const [protonDir] = await Promise.all([
      installGeProton(cfg),
      installSunshine(),
      installSteamCmdAndAsaServer(cfg),
    ]);
    await installConfigsAndUnits(cfg);

    const summary = {
      ok: true,
      protonDir,
      display: `${cfg.width}x${cfg.height}@${cfg.refreshHz}Hz`,
      idleMin: cfg.idleMin,
      serverLoopback: `127.0.0.1:${cfg.serverPort}`,
      rconLoopback: `127.0.0.1:${cfg.rconPort}`,
      sunshineWebUiPort: 47990,
      elapsedSec: Number(((performance.now() - T0) / 1000).toFixed(1)),
    };
    console.log(JSON.stringify(summary, null, 2));
  } finally {
    await run(["rm", "-f", "/run/ark-cloud-play/inhibit-idle"], { ok: [0, 1], quiet: true });
  }
}

if (import.meta.main) {
  runProvision().catch((err) => {
    console.error("SUNSHINE PROVISION FAILED:", err);
    process.exit(1);
  });
}

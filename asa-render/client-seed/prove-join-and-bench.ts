// prove-join-and-bench.ts — Live Wave 7 dedicated server TheIsland_WP join proof & RTX 3070 zero-downgrade [!CanSee] benchmark.
// Usage:
//   bun client-seed/prove-join-and-bench.ts join [--connect-mode url|plus|sp] [--hold-sec 45]
//   bun client-seed/prove-join-and-bench.ts bench <baseline|zero-downgrade> [--target TheIsland_WP|127.0.0.1:7777] [--sample-sec 35]

import { closeSync, copyFileSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, readSync, rmSync, statSync, writeFileSync } from "node:fs";
import net from "node:net";
import path from "node:path";
import { resolveLaunchVisibility, spawnHidden, type HiddenProcess } from "../lib/hidden-launch";

const VISIBILITY = resolveLaunchVisibility(process.argv.slice(2), process.env);

const REPO = path.resolve(import.meta.dir, "..");
const SERVER_DIR = "C:\\Users\\Jk101\\asa-server\\server";
const SERVER_WIN64 = path.join(SERVER_DIR, "ShooterGame", "Binaries", "Win64");
const SERVER_EXE = path.join(SERVER_WIN64, "ArkAscendedServer.exe");
const SERVER_SAVED = path.join(SERVER_DIR, "ShooterGame", "Saved");
const SERVER_LOG = path.join(SERVER_SAVED, "Logs", "ShooterGame.log");

const CLIENT_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
const CLIENT_WIN64 = path.join(CLIENT_DIR, "ShooterGame", "Binaries", "Win64");
const CLIENT_EXE = path.join(CLIENT_WIN64, "ArkAscended.exe");
const CLIENT_CFG_DIR = path.join(CLIENT_DIR, "ShooterGame", "Saved", "Config", "Windows");
const CLIENT_LOGS_DIR = path.join(CLIENT_DIR, "ShooterGame", "Saved", "Logs");

const LOADER_SRC = path.join(REPO, "..", "client", "target", "release", "asa_loader.dll");
const PAYLOAD_SRC = path.join(REPO, "target", "release", "asa_payload.dll");
const PROF_SRC = path.join(REPO, "..", "client", "target", "release", "asa_client_prof.dll");
const ASATOOL = path.join(REPO, "target", "release", "asatool.exe");

const RUNS_DIR = path.join(REPO, ".runs", "client-proof");
mkdirSync(RUNS_DIR, { recursive: true });

// Zero-downgrade CVar validator (mirrors client/crates/asa-client-prof/src/visibility.rs)
const FORBIDDEN_CUT_CVARS = new Set([
  "r.volumetriccloud",
  "r.volumetricfog",
  "r.lumen.diffuseindirect.allow",
  "r.lumen.reflections.allow",
  "r.shadow.virtual.enable",
  "r.nanite",
  "r.dynamicglobalilluminationmethod",
  "r.reflectionmethod",
]);

const BASELINE_CVARS: Record<string, string> = {
  "r.HZBOcclusion": "0",
  "r.VolumetricCloud.EmptySpaceSkipping": "0",
  "r.VolumetricRenderTarget.PreferAsyncCompute": "0",
  "r.Lumen.DiffuseIndirect.AsyncCompute": "0",
  "r.Streaming.HiddenPrimitiveScale": "0.5",
  "r.Streaming.PoolSizeForMeshes": "-1",
  "r.LumenScene.SurfaceCache.MeshCardsCullFaces": "0",
  "a.Budget.Enabled": "0",
  "a.Budget.ComponentsWithZeroSigAreNonRendered": "0",
  "r.NGX.DLSS.Enable": "0",
  "r.ScreenPercentage": "100",
  "t.MaxFPS": "0",
  "r.VSync": "0",
};

const ZERO_DOWNGRADE_NATIVE_CVARS: Record<string, string> = {
  "r.HZBOcclusion": "1",
  "r.VolumetricCloud.EmptySpaceSkipping": "1",
  "r.VolumetricRenderTarget.PreferAsyncCompute": "1",
  "r.Lumen.DiffuseIndirect.AsyncCompute": "1",
  "r.LumenScene.SurfaceCache.MeshCardsCullFaces": "1",
  "r.Shadow.Virtual.Cache.InvalidateUseHZB": "1",
  "r.Shadow.Virtual.Cache.CPUCullInvalidationsOutsideLightRadius": "1",
  "r.Streaming.HiddenPrimitiveScale": "0",
  "r.Streaming.PoolSizeForMeshes": "768",
  "a.Budget.Enabled": "1",
  "a.Budget.ComponentsWithZeroSigAreNonRendered": "1",
  "r.NGX.DLSS.Enable": "0",
  "r.ScreenPercentage": "100",
  "t.MaxFPS": "0",
  "r.VSync": "0",
};

const ZERO_DOWNGRADE_DLSS_CVARS: Record<string, string> = {
  ...ZERO_DOWNGRADE_NATIVE_CVARS,
  "r.NGX.DLSS.Enable": "1",
  "r.ScreenPercentage": "66.7",
};

function validateZeroDowngrade(cvars: Record<string, string>) {
  for (const [k, v] of Object.entries(cvars)) {
    const kl = k.toLowerCase();
    const vl = v.trim().toLowerCase();
    if (FORBIDDEN_CUT_CVARS.has(kl) && (vl === "0" || vl === "false")) {
      throw new Error(`ZERO-DOWNGRADE VIOLATION: ${k}=${v} is forbidden!`);
    }
  }
}

function checkPcIdleGate() {
  const r = Bun.spawnSync(["compute.cmd", "status", "--fast"]);
  const out = r.stdout.toString();
  const pcLine = out.split(/\r?\n/).find((l) => l.startsWith("PC (")) ?? "";
  console.log("[gate]", pcLine);
  if (!pcLine.includes("idle")) {
    throw new Error(`PC-IDLE GATE REFUSED: ${pcLine}`);
  }
}

function countCrashstacks(): number {
  const r = Bun.spawnSync([
    "pwsh", "-NoProfile", "-Command",
    `(Get-ChildItem '${CLIENT_LOGS_DIR}' -Filter '*.crashstack' -ErrorAction SilentlyContinue).Count`,
  ]);
  return Number(r.stdout.toString().trim() || "0");
}

function captureWindowScreenshot(pid: number, outPng: string): boolean {
  const ps = `
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class WinCap {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdcBlt, uint nFlags);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr best = IntPtr.Zero;
    long bestArea = 0;
    EnumWindows((h, l) => {
      uint p = 0;
      GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) {
        RECT r;
        if (GetWindowRect(h, out r)) {
          long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
          if (area > bestArea) { bestArea = area; best = h; }
        }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
$hwnd = [WinCap]::FindMainWindow(${pid})
if ($hwnd -eq [IntPtr]::Zero) { Write-Output "NO_HWND"; exit 1 }
$rect = New-Object WinCap+RECT
[WinCap]::GetWindowRect($hwnd, [ref]$rect) | Out-Null
$w = [Math]::Max(1, $rect.Right - $rect.Left)
$h = [Math]::Max(1, $rect.Bottom - $rect.Top)
$bmp = New-Object System.Drawing.Bitmap($w, $h)
$gfx = [System.Drawing.Graphics]::FromImage($bmp)
# PW_RENDERFULLCONTENT = 2 captures D3D12 DWM composition surface reliably
$hdc = $gfx.GetHdc()
$ok = [WinCap]::PrintWindow($hwnd, $hdc, 2)
$gfx.ReleaseHdc($hdc)
if (-not $ok) {
  $gfx.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size($w, $h)))
}
$bmp.Save('${outPng.replace(/'/g, "''")}', [System.Drawing.Imaging.ImageFormat]::Png)
$gfx.Dispose(); $bmp.Dispose()
Write-Output ("SAVED " + $w + "x" + $h + " ok=" + $ok)
`;
  const r = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", ps]);
  const out = r.stdout.toString().trim();
  console.log(`[screenshot] ${out} -> ${outPng}`);
  return existsSync(outPng) && statSync(outPng).size > 2000;
}

class RconClient {
  private sock!: net.Socket;
  private buf = Buffer.alloc(0);
  private nextId = 10;
  private pending: { id: number; resolve: (r: { reply: string; ms: number }) => void; reject: (e: Error) => void; t0: number; reply: string; timer: ReturnType<typeof setTimeout> } | null = null;
  private authResolver: { resolve: () => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout> } | null = null;

  async connect(host: string, port: number, password: string, timeoutMs = 15_000): Promise<void> {
    return new Promise((resolve, reject) => {
      this.sock = net.createConnection({ host, port });
      const timer = setTimeout(() => { this.sock.destroy(); reject(new Error("RCON timeout")); }, timeoutMs);
      this.authResolver = { resolve, reject, timer };
      this.sock.on("error", (err) => {
        if (this.authResolver) { clearTimeout(this.authResolver.timer); this.authResolver.reject(err); this.authResolver = null; }
        if (this.pending) { clearTimeout(this.pending.timer); this.pending.reject(err); this.pending = null; }
      });
      this.sock.on("connect", () => this.sendPkt(1, 3, password));
      this.sock.on("data", (chunk) => {
        this.buf = Buffer.concat([this.buf, chunk as Buffer]);
        while (this.buf.length >= 4) {
          const len = this.buf.readInt32LE(0);
          if (len < 10 || len > 1024 * 1024) { this.sock.destroy(); return; }
          if (this.buf.length < 4 + len) break;
          const id = this.buf.readInt32LE(4);
          const type = this.buf.readInt32LE(8);
          const body = this.buf.subarray(12, 4 + len - 2).toString("utf8");
          this.buf = this.buf.subarray(4 + len);
          if (this.authResolver && type === 2) {
            clearTimeout(this.authResolver.timer);
            const r = this.authResolver; this.authResolver = null;
            if (id === -1) r.reject(new Error("RCON auth failed")); else r.resolve();
          } else if (this.pending && type === 0) {
            if (body.trim() === "Keep Alive") continue;
            this.pending.reply += body;
            clearTimeout(this.pending.timer);
            const p = this.pending; this.pending = null;
            p.resolve({ reply: p.reply.trim(), ms: performance.now() - p.t0 });
          }
        }
      });
    });
  }
  private sendPkt(id: number, type: number, body: string) {
    const b = Buffer.from(body, "utf8");
    const pkt = Buffer.alloc(14 + b.length);
    pkt.writeInt32LE(10 + b.length, 0); pkt.writeInt32LE(id, 4); pkt.writeInt32LE(type, 8);
    b.copy(pkt, 12); pkt[12 + b.length] = 0; pkt[13 + b.length] = 0;
    this.sock.write(pkt);
  }
  async cmd(command: string, timeoutMs = 15_000): Promise<{ reply: string; ms: number }> {
    const id = this.nextId++;
    const t0 = performance.now();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending = null; reject(new Error(`RCON '${command}' timeout`)); }, timeoutMs);
      this.pending = { id, resolve, reject, t0, reply: "", timer };
      this.sendPkt(id, 2, command);
    });
  }
  close() { try { this.sock?.end(); this.sock?.destroy(); } catch {} }
}

function cleanupServerArtifacts() {
  for (let attempt = 0; attempt < 5; attempt++) {
    let anyLeft = false;
    for (const f of ["VERSION.dll", "asa_payload.dll", "asa-loader.log", "asa-diag.jsonl", "asa-crash.log"]) {
      const p = path.join(SERVER_WIN64, f);
      if (existsSync(p)) {
        try { rmSync(p, { force: true }); } catch { anyLeft = true; }
      }
    }
    try {
      for (const ent of readdirSync(SERVER_WIN64)) {
        if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) {
          try { rmSync(path.join(SERVER_WIN64, ent), { force: true }); } catch { anyLeft = true; }
        }
      }
    } catch {}
    if (!anyLeft) return;
    Bun.spawnSync(["pwsh", "-NoProfile", "-Command", "Start-Sleep -Milliseconds 500"]);
  }
}

function sendWindowClickAndKeys(pid: number, action: "click" | "console", rx = 0.5, ry = 0.5, cmd = "") {
  const ps = `
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class WinInput {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT lpPoint);
  [DllImport("user32.dll")] public static extern void SwitchToThisWindow(IntPtr hWnd, bool fAltTab);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int X, int Y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint dwFlags, uint dx, uint dy, uint dwData, UIntPtr dwExtraInfo);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);
  [DllImport("user32.dll")] public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);
  [DllImport("user32.dll")] public static extern short VkKeyScanA(char ch);
  [DllImport("user32.dll")] public static extern uint MapVirtualKeyA(uint uCode, uint uMapType);
  public static void TapKey(byte vk) {
    byte scan = (byte)MapVirtualKeyA(vk, 0);
    keybd_event(vk, scan, 0, UIntPtr.Zero);
    System.Threading.Thread.Sleep(35);
    keybd_event(vk, scan, 2, UIntPtr.Zero);
    System.Threading.Thread.Sleep(35);
  }
  public static void TypeAscii(string s) {
    foreach (char c in s) {
      short vks = VkKeyScanA(c);
      byte vk = (byte)(vks & 0xFF);
      bool shift = (vks & 0x100) != 0;
      if (shift) { keybd_event(0x10, 0x2A, 0, UIntPtr.Zero); System.Threading.Thread.Sleep(20); }
      TapKey(vk);
      if (shift) { keybd_event(0x10, 0x2A, 2, UIntPtr.Zero); System.Threading.Thread.Sleep(20); }
    }
  }
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  public static IntPtr FindMainWindow(uint targetPid) {
    IntPtr best = IntPtr.Zero; long bestArea = 0;
    EnumWindows((h, l) => {
      uint p = 0; GetWindowThreadProcessId(h, out p);
      if (p == targetPid && IsWindowVisible(h)) {
        RECT r; if (GetWindowRect(h, out r)) {
          long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
          if (area > bestArea) { bestArea = area; best = h; }
        }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
$hwnd = [WinInput]::FindMainWindow(${pid})
if ($hwnd -eq [IntPtr]::Zero) { Write-Output "NO_HWND"; exit 1 }
[WinInput]::ShowWindow($hwnd, 9) | Out-Null
[WinInput]::SwitchToThisWindow($hwnd, $true)
[WinInput]::SetForegroundWindow($hwnd) | Out-Null
Start-Sleep -Milliseconds 300
$crect = New-Object WinInput+RECT
[WinInput]::GetClientRect($hwnd, [ref]$crect) | Out-Null
$w = [Math]::Max(1, $crect.Right - $crect.Left)
$h = [Math]::Max(1, $crect.Bottom - $crect.Top)
$origin = New-Object WinInput+POINT
$origin.X = 0; $origin.Y = 0
[WinInput]::ClientToScreen($hwnd, [ref]$origin) | Out-Null
if ('${action}' -eq 'click') {
  $cx = [int]($w * ${rx})
  $cy = [int]($h * ${ry})
  $sx = $origin.X + $cx
  $sy = $origin.Y + $cy
  [WinInput]::SetCursorPos($sx, $sy) | Out-Null
  Start-Sleep -Milliseconds 150
  $lp = [IntPtr]((($cy -band 0xFFFF) -shl 16) -bor ($cx -band 0xFFFF))
  [WinInput]::PostMessage($hwnd, 0x0200, [IntPtr]::Zero, $lp) | Out-Null
  Start-Sleep -Milliseconds 60
  [WinInput]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 90
  [WinInput]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 120
  [WinInput]::PostMessage($hwnd, 0x0201, [IntPtr]1, $lp) | Out-Null
  Start-Sleep -Milliseconds 60
  [WinInput]::PostMessage($hwnd, 0x0202, [IntPtr]::Zero, $lp) | Out-Null
  Write-Output ("CLICKED client=" + $cx + "," + $cy + " screen=" + $sx + "," + $sy)
} else {
  # 1. Dismiss first-run modal popup "(A)" at (0.55, 0.575) if present
  $ax = $origin.X + [int]($w * 0.55)
  $ay = $origin.Y + [int]($h * 0.575)
  [WinInput]::SetCursorPos($ax, $ay) | Out-Null
  Start-Sleep -Milliseconds 120
  [WinInput]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 70; [WinInput]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 1200
  # 2. Click "PRESS ENTER TO START" at (0.50, 0.79) + Tap Enter
  $x = $origin.X + [int]($w * 0.50)
  $y = $origin.Y + [int]($h * 0.79)
  [WinInput]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 120
  [WinInput]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 70; [WinInput]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 300
  [WinInput]::TapKey(0x0D)
  Start-Sleep -Milliseconds 4000
  # 3. Open UE console (Tilde VK_OEM_3 = 0xC0), type command + Enter via pure Win32 keybd_event
  [WinInput]::TapKey(0xC0)
  Start-Sleep -Milliseconds 400
  [WinInput]::TypeAscii('${cmd.replace(/'/g, "''")}')
  Start-Sleep -Milliseconds 250
  [WinInput]::TapKey(0x0D)
  Write-Output ("SENT_CONSOLE_WIN32 ${cmd}")
}
`;
  const r = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", ps]);
  console.log("[input]", r.stdout.toString().trim(), r.stderr.toString().trim());
}

function killAllAsa() {
  Bun.spawnSync(["taskkill", "/IM", "ArkAscended.exe", "/F"]);
  Bun.spawnSync(["taskkill", "/IM", "ArkAscendedServer.exe", "/F"]);
  Bun.spawnSync(["taskkill", "/IM", "CrashReportClient.exe", "/F"]);
}

function killClientOnly() {
  Bun.spawnSync(["taskkill", "/IM", "ArkAscended.exe", "/F"]);
  Bun.spawnSync(["taskkill", "/IM", "CrashReportClient.exe", "/F"]);
}

function writeHighScalabilityAndCvars(cvars: Record<string, string>, superRes = 0): () => void {
  validateZeroDowngrade(cvars);
  mkdirSync(CLIENT_CFG_DIR, { recursive: true });
  const engPath = path.join(CLIENT_CFG_DIR, "Engine.ini");
  const gusPath = path.join(CLIENT_CFG_DIR, "GameUserSettings.ini");
  const engBak = existsSync(engPath) ? readFileSync(engPath, "utf8") : null;
  const gusBak = existsSync(gusPath) ? readFileSync(gusPath, "utf8") : null;

  // Preserve existing Engine.ini lines, strip previous [SystemSettings] / [/Script/Engine.RendererSettings] overrides we added
  const marker = "; === ASA_CLIENT_BENCH_OVERRIDES ===";
  const cleanEng = (engBak ?? "").split(marker)[0].trimEnd();
  const cvarLines = Object.entries(cvars).map(([k, v]) => `${k}=${v}`).join("\n");
  const newEng = `${cleanEng}\n\n${marker}\n[SystemSettings]\n${cvarLines}\n\n[/Script/Engine.RendererSettings]\n${cvarLines}\n`;
  writeFileSync(engPath, newEng, "utf8");

  // Set uniform High (2) scalability with 100% UE5 features ON (Volumetric Clouds, Lumen GI/Reflections, VSM, Nanite)
  let gus = gusBak ?? "";
  const highBlock = [
    "[ScalabilityGroups]",
    "sg.ResolutionQuality=100",
    "sg.ViewDistanceQuality=2",
    "sg.AntiAliasingQuality=2",
    "sg.ShadowQuality=2",
    "sg.GlobalIlluminationQuality=2",
    "sg.ReflectionQuality=2",
    "sg.PostProcessQuality=2",
    "sg.TextureQuality=2",
    "sg.EffectsQuality=2",
    "sg.FoliageQuality=2",
    "sg.ShadingQuality=2",
    "sg.LandscapeQuality=2",
  ].join("\n");
  if (/\[ScalabilityGroups\][\s\S]*?(?=\n\[|$)/.test(gus)) {
    gus = gus.replace(/\[ScalabilityGroups\][\s\S]*?(?=\n\[|$)/, highBlock);
  } else {
    gus = `${highBlock}\n\n${gus}`;
  }
  if (/^FrameRateLimit=/m.test(gus)) {
    gus = gus.replace(/^FrameRateLimit=.*/m, "FrameRateLimit=0.000000");
  } else {
    gus += "\n[/Script/Engine.GameUserSettings]\nbUseVSync=False\nFrameRateLimit=0.000000\n";
  }
  gus = gus.replace(/^bUseVSync=.*/m, "bUseVSync=False");
  // Disable FSR3 Frame Interpolation & Auto-FSR 42.5% override for clean 1920x1080 real-frame A/B measurement
  gus = gus.replace(/^FrameGenerationMethod=.*/m, "FrameGenerationMethod=0");
  gus = gus.replace(/^SuperResolutionSystem=.*/m, `SuperResolutionSystem=${superRes}`);
  gus = gus.replace(/^SuperResolutionQualityLevel=.*/m, "SuperResolutionQualityLevel=3");
  gus = gus.replace(/^ScreenPercentage=.*/m, "ScreenPercentage=1.000000");
  gus = gus.replace(/^ResolutionSizeX=.*/m, "ResolutionSizeX=1920");
  gus = gus.replace(/^ResolutionSizeY=.*/m, "ResolutionSizeY=1080");
  writeFileSync(gusPath, gus, "utf8");

  return () => {
    if (engBak !== null) writeFileSync(engPath, engBak, "utf8");
    if (gusBak !== null) writeFileSync(gusPath, gusBak, "utf8");
  };
}

function summarizeProfJsonl(jsonlPath: string) {
  if (!existsSync(jsonlPath)) return null;
  const lines = readFileSync(jsonlPath, "utf8").split(/\r?\n/).filter(Boolean);
  const parsed = lines.map((l) => { try { return JSON.parse(l); } catch { return null; } }).filter(Boolean);
  const init = parsed.find((x) => x.event === "prof_init") ?? null;
  const windows = parsed.filter((x) => x.event === "window");
  const heartbeats = parsed.filter((x) => x.event === "heartbeat");
  return { totalLines: lines.length, init, windows, heartbeats };
}

async function runJoinProof(connectMode: string, holdSec: number) {
  checkPcIdleGate();
  killAllAsa();
  cleanupServerArtifacts();

  // Install Wave 7 server loader + payload
  copyFileSync(LOADER_SRC, path.join(SERVER_WIN64, "VERSION.dll"));
  copyFileSync(PAYLOAD_SRC, path.join(SERVER_WIN64, "asa_payload.dll"));
  // Clean isolated ArkBenchJoin save + server log
  const saveDir = path.join(SERVER_SAVED, "SavedArks", "ArkBenchJoin");
  rmSync(saveDir, { recursive: true, force: true });
  rmSync(SERVER_LOG, { force: true });

  // Optionally switch both server & client to raw UDP IpNetDriver for direct 127.0.0.1:7777 LAN join (no EOS P2P!)
  const srvEngPath = path.join(SERVER_SAVED, "Config", "WindowsServer", "Engine.ini");
  const cliEngPath = path.join(CLIENT_CFG_DIR, "Engine.ini");
  const srvEngBak = existsSync(srvEngPath) ? readFileSync(srvEngPath, "utf8") : null;
  const cliEngBak = existsSync(cliEngPath) ? readFileSync(cliEngPath, "utf8") : null;
  if (connectMode === "ipnet") {
    const ipNetBlock = `\n\n[OnlineSubsystem]\nDefaultPlatformService=Null\n\n[/Script/Engine.Engine]\n!NetDriverDefinitions=ClearArray\n+NetDriverDefinitions=(DefName="GameNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")\n+NetDriverDefinitions=(DefName="BeaconNetDriver",DriverClassName="/Script/OnlineSubsystemUtils.IpNetDriver",DriverClassNameFallback="/Script/OnlineSubsystemUtils.IpNetDriver")\n`;
    mkdirSync(path.dirname(srvEngPath), { recursive: true });
    mkdirSync(path.dirname(cliEngPath), { recursive: true });
    writeFileSync(srvEngPath, (srvEngBak ?? "") + ipNetBlock, "utf8");
    writeFileSync(cliEngPath, (cliEngBak ?? "") + ipNetBlock, "utf8");
    console.log("[net] Configured DefaultPlatformService=Null + [/Script/Engine.Engine] IpNetDriver for direct 127.0.0.1:7777 join");
  }

  const srvPort = 7777;
  const queryPort = 27015;
  const rconPort = 32330;
  const srvUrl = `TheIsland_WP?listen?Port=${srvPort}?QueryPort=${queryPort}?RCONEnabled=True?RCONPort=${rconPort}?AltSaveDirectoryName=ArkBenchJoin?SessionName=AsaWave7JoinProof?ServerAdminPassword=asabench`;
  const srvArgs = [
    SERVER_EXE,
    srvUrl,
    "-AltSaveDirectoryName=ArkBenchJoin",
    "-NoBattlEye",
    "-ServerGameLog",
    "-unattended",
    "-NoHangDetection",
    "-noundermeshchecking",
  ];
  console.log(`[server] Launching Wave 7 ArkAscendedServer.exe (visibility=${VISIBILITY.hidden ? "hidden" : "visible"}, ${VISIBILITY.reason})...`);
  const tSrv0 = performance.now();
  const srvProc = spawnHidden(srvArgs, { cwd: SERVER_WIN64, hidden: VISIBILITY.hidden, consoleApp: true });
  const rcon = new RconClient();

  // Install client profiler DLL & enable ConsoleAccess in GameUserSettings.ini for console open
  copyFileSync(PROF_SRC, path.join(CLIENT_WIN64, "VERSION.dll"));
  const gusPath = path.join(CLIENT_CFG_DIR, "GameUserSettings.ini");
  const gusOrig = existsSync(gusPath) ? readFileSync(gusPath, "utf8") : null;
  if (gusOrig !== null) {
    let patchedGus = gusOrig.replace(/ConsoleAccess\s*=\s*False/gi, "ConsoleAccess=True");
    if (!/ConsoleAccess\s*=\s*True/i.test(patchedGus)) {
      patchedGus = patchedGus.replace(/\[\/Script\/ShooterGame\.ShooterGameUserSettings\]/, "[/Script/ShooterGame.ShooterGameUserSettings]\nConsoleAccess=True");
    }
    writeFileSync(gusPath, patchedGus, "utf8");
  }
  const profOut = path.join(RUNS_DIR, `join-${connectMode}.jsonl`);
  rmSync(profOut, { force: true });

  let cliProc: HiddenProcess | null = null;
  const initCrashes = countCrashstacks();

  try {
    // Wait for server advertising ready
    console.log("[server] Waiting for 'advertising for join'...");
    const srvDeadline = Date.now() + 120_000;
    let srvReady = false;
    while (Date.now() < srvDeadline) {
      await Bun.sleep(1000);
      if (existsSync(SERVER_LOG)) {
        const txt = readFileSync(SERVER_LOG, "utf8");
        if (txt.includes("Server has completed startup and is now advertising for join")) {
          srvReady = true;
          break;
        }
        if (/Fatal error!|Unhandled Exception:/i.test(txt)) {
          throw new Error("Server crashed during startup!");
        }
      }
    }
    if (!srvReady) throw new Error("Server timed out waiting for advertising ready");
    const srvBootSec = ((performance.now() - tSrv0) / 1000).toFixed(2);
    console.log(`[server] Ready in ${srvBootSec}s (PID=${srvProc.pid})`);

    // Query pre-join server RAM + RCON
    const srvMemPre = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", `$p=Get-Process -Id ${srvProc.pid}; Write-Output ("WS=" + [math]::Round($p.WorkingSet64/1MB,1) + "MB Priv=" + [math]::Round($p.PrivateMemorySize64/1MB,1) + "MB")`]).stdout.toString().trim();
    await rcon.connect("127.0.0.1", rconPort, "asabench", 15_000);
    const lpPre = await rcon.cmd("ListPlayers");
    const udpOut = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", `Get-NetUDPEndpoint -OwningProcess ${srvProc.pid} -ErrorAction SilentlyContinue | Select-Object LocalAddress,LocalPort | Format-Table -AutoSize | Out-String`]).stdout.toString().trim();
    console.log(`[server pre-join] ${srvMemPre} | ListPlayers="${lpPre.reply}"`);
    console.log(`[server UDP endpoints]\n${udpOut}`);

    // 2. Launch client connecting to 127.0.0.1:7777 (or chosen connectMode)
    const cliArgs = [CLIENT_EXE];
    if (connectMode === "url" || connectMode === "ipnet") {
      cliArgs.push(`127.0.0.1:${srvPort}`);
    } else if (connectMode === "plus") {
      cliArgs.push("+connect", `127.0.0.1:${srvPort}`);
    } else if (connectMode === "exec") {
      cliArgs.push(`-ExecCmds=open 127.0.0.1:${srvPort}`);
    } else if (connectMode === "console") {
      // Boot cleanly to MainMenu, dismiss modal, then send `open 127.0.0.1:7777` via UE console!
    } else if (connectMode === "inworld") {
      cliArgs.push("TheIsland_WP");
    } else {
      cliArgs.push("TheIsland_WP");
    }
    cliArgs.push("-NoBattlEye", "-Windowed", "-ResX=1920", "-ResY=1080", "-NOSPLASH", "-unattended");

    console.log(`[client] Launching (${VISIBILITY.hidden ? "hidden" : "visible"} desktop=${VISIBILITY.desktopName ?? "Default"}):`, cliArgs.join(" "));
    const tCli0 = performance.now();
    cliProc = spawnHidden(cliArgs, {
      cwd: CLIENT_WIN64,
      hidden: VISIBILITY.hidden,
      consoleApp: false,
      env: { ASA_PROF_OUT: profOut, ASA_PROF_RUN: `join_${connectMode}` },
    });

    let cliExited = false;
    cliProc.exited.then(() => { cliExited = true; });
    let joinedOnServer = false;
    let sentConsole = false;
    let clickedCreate = false;
    let clickedSpawn = false;
    let shotTaken = false;
    const joinDeadline = Date.now() + (holdSec + 75) * 1000;
    let joinedAt = 0;

    while (Date.now() < joinDeadline && !cliExited) {
      await Bun.sleep(2000);
      const elapsedNum = (performance.now() - tCli0) / 1000;
      const elapsed = elapsedNum.toFixed(1);
      if (countCrashstacks() > initCrashes) {
        console.log(`[client @ ${elapsed}s] CRASH detected!`);
        break;
      }
      if (connectMode === "console" && !sentConsole && elapsedNum >= 22) {
        sentConsole = true;
        captureWindowScreenshot(cliProc.pid, path.join(RUNS_DIR, `join_console_mainmenu.png`));
        sendWindowClickAndKeys(cliProc.pid, "click", 0.55, 0.598); // Click (A) I AGREE on Terms modal
        await Bun.sleep(1500);
        sendWindowClickAndKeys(cliProc.pid, "click", 0.50, 0.79); // Click PRESS TO START
        await Bun.sleep(2500);
        captureWindowScreenshot(cliProc.pid, path.join(RUNS_DIR, `join_console_after_start.png`));
        sendWindowClickAndKeys(cliProc.pid, "console", 0.10, 0.15, `open 127.0.0.1:${srvPort}`);
      }
      if (connectMode === "inworld" && !sentConsole && elapsedNum >= 24) {
        sentConsole = true;
        sendWindowClickAndKeys(cliProc.pid, "console", 0.5, 0.5, `open 127.0.0.1:${srvPort}`);
      }
      const srvLog = existsSync(SERVER_LOG) ? readFileSync(SERVER_LOG, "utf8") : "";
      const hasLogin = /Login request:|Join succeeded:|AddClientConnection|NotifyAcceptingConnection|UNetConnection|ServerAcceptConnection/i.test(srvLog);
      if (hasLogin && !joinedOnServer) {
        joinedOnServer = true;
        joinedAt = Date.now();
        console.log(`[server @ ${elapsed}s] Client connection activity detected in server log!`);
      }
      if (joinedOnServer && !clickedCreate && Date.now() - joinedAt >= 20_000) {
        clickedCreate = true;
        captureWindowScreenshot(cliProc.pid, path.join(RUNS_DIR, `join_${connectMode}_charcreate.png`));
        sendWindowClickAndKeys(cliProc.pid, "click", 0.87, 0.89); // CREATE button
      }
      if (clickedCreate && !clickedSpawn && Date.now() - joinedAt >= 26_000) {
        clickedSpawn = true;
        sendWindowClickAndKeys(cliProc.pid, "click", 0.87, 0.90); // SPAWN SURVIVOR button (if shown)
      }
      const prof = summarizeProfJsonl(profOut);
      const lastW = prof?.windows.at(-1);
      const cliMem = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", `$p=Get-Process -Id ${cliProc.pid} -ErrorAction SilentlyContinue; if($p){Write-Output ([math]::Round($p.WorkingSet64/1MB,0).ToString()+"/"+[math]::Round($p.PrivateMemorySize64/1MB,0).ToString())}`]).stdout.toString().trim();
      console.log(`[t=${elapsed}s] cli_WS/Priv=${cliMem}MB srv_login=${joinedOnServer} prof_wins=${prof?.windows.length ?? 0}${lastW ? ` fps=${lastW.mean_fps} gpu=${lastW.gpu_ms}ms vram=${lastW.vram_local_mb}/${lastW.vram_budget_mb}MB` : ""}`);

      if (!shotTaken && ((joinedOnServer && Date.now() - joinedAt >= 36_000) || (!joinedOnServer && elapsedNum >= 45))) {
        shotTaken = captureWindowScreenshot(cliProc.pid, path.join(RUNS_DIR, `join_${connectMode}.png`));
      }
      if (joinedOnServer && Date.now() - joinedAt >= holdSec * 1000) break;
      if (!joinedOnServer && elapsedNum >= holdSec + 15) break;
    }

    const lpPost = await rcon.cmd("ListPlayers").catch(() => ({ reply: "<err>", ms: 0 }));
    const srvMemPost = Bun.spawnSync(["pwsh", "-NoProfile", "-Command", `$p=Get-Process -Id ${srvProc.pid} -ErrorAction SilentlyContinue; if($p){Write-Output ("WS=" + [math]::Round($p.WorkingSet64/1MB,1) + "MB Priv=" + [math]::Round($p.PrivateMemorySize64/1MB,1) + "MB")}`]).stdout.toString().trim();
    console.log(`[server post-join] ${srvMemPost} | ListPlayers="${lpPost.reply}"`);

    // Dump interesting server log lines
    if (existsSync(SERVER_LOG)) {
      const sLines = readFileSync(SERVER_LOG, "utf8").split(/\r?\n/);
      const interesting = sLines.filter((l) => /Login|Join|Net|EOS|Connection|Hibernat|WorldPartition|Streaming|NPC|Error|Warn|Kick|Reject|Auth|Client/i.test(l));
      console.log(`\n=== Server ShooterGame.log highlights (${interesting.length} matching / ${sLines.length} total) ===`);
      for (const l of interesting.slice(-50)) console.log("  " + l);
    }
    const diagPath = path.join(SERVER_WIN64, "asa-diag.jsonl");
    if (existsSync(diagPath)) {
      const dLines = readFileSync(diagPath, "utf8").split(/\r?\n/).filter(Boolean);
      console.log(`\n=== Server asa-diag.jsonl (${dLines.length} lines, last 15) ===`);
      for (const l of dLines.slice(-15)) console.log("  " + l);
    }
    const prof = summarizeProfJsonl(profOut);
    console.log(`\n=== Client asa_client_prof.jsonl (${prof?.windows.length ?? 0} windows) ===`);
    for (const w of (prof?.windows ?? [])) {
      console.log(`  win=${w.win} t=${w.t_sec}s fps=${w.mean_fps} p50=${w.p50_ms}ms 1%low=${w.low_1pct_fps} gt=${w.gt_ms}ms rt=${w.rt_ms}ms gpu=${w.gpu_ms}ms draws=${w.draws} vram=${w.vram_local_mb}/${w.vram_budget_mb}MB spill=${w.vram_spill_mb}MB`);
    }
  } finally {
    if (cliProc) {
      await cliProc.kill();
    }
    try { await rcon.cmd("DoExit", 5000); } catch {}
    rcon.close();
    await Bun.sleep(2000);
    await srvProc.kill();
    killAllAsa();
    cleanupServerArtifacts();
    if (gusOrig !== null) writeFileSync(gusPath, gusOrig, "utf8");
    if (connectMode === "ipnet") {
      if (srvEngBak !== null) writeFileSync(srvEngPath, srvEngBak, "utf8"); else rmSync(srvEngPath, { force: true });
      if (cliEngBak !== null) writeFileSync(cliEngPath, cliEngBak, "utf8");
    }
    console.log("[cleanup] Stopped client & server and removed server VERSION.dll/asa_payload.dll");
  }
}

type BenchMode =
  | "baseline"
  | "zero-downgrade"
  | "zero-downgrade-dlss"
  | "stock-hooks0"
  | "native-hooks1"
  | "native-hooks1-nodlss";

async function runBench(mode: BenchMode, target: string, sampleSec: number, extraEnv: Record<string, string> = {}, superRes = 0) {
  checkPcIdleGate();
  killClientOnly();

  const cvars =
    mode === "baseline" || mode === "stock-hooks0"
      ? BASELINE_CVARS
      : mode === "zero-downgrade-dlss" || mode === "native-hooks1"
        ? ZERO_DOWNGRADE_DLSS_CVARS
        : ZERO_DOWNGRADE_NATIVE_CVARS;
  // For pure stock-hooks0 vs native-hooks1 A/B, keep Engine.ini minimal (only uncapped framerate/vsync)
  // so `ASA_CLIENT_HOOKS=0` is stock UE 5.8.3 and `ASA_CLIENT_HOOKS=1` proves the native DLL hooks alone!
  const iniCvars =
    mode === "stock-hooks0" || mode === "native-hooks1" || mode === "native-hooks1-nodlss"
      ? { "t.MaxFPS": "0", "r.VSync": "0" }
      : cvars;
  const restoreInis = writeHighScalabilityAndCvars(iniCvars, superRes);
  copyFileSync(PROF_SRC, path.join(CLIENT_WIN64, "VERSION.dll"));

  const profOut = path.join(RUNS_DIR, `bench-${mode}.jsonl`);
  const shotOut = path.join(RUNS_DIR, `theisland_${mode}.png`);
  rmSync(profOut, { force: true });
  rmSync(shotOut, { force: true });

  const hooksEnv: Record<string, string> = {};
  if (mode === "baseline" || mode === "stock-hooks0") {
    hooksEnv.ASA_CLIENT_HOOKS = "0";
  } else if (mode === "native-hooks1") {
    hooksEnv.ASA_CLIENT_HOOKS = "1";
    hooksEnv.ASA_CLIENT_DLSS = "1";
  } else if (mode === "native-hooks1-nodlss") {
    hooksEnv.ASA_CLIENT_HOOKS = "1";
    hooksEnv.ASA_CLIENT_DLSS = "0";
  }

  const initCrashes = countCrashstacks();
  const cliArgs = [
    CLIENT_EXE,
    target,
    "-NoBattlEye",
    "-Windowed",
    "-ResX=1920",
    "-ResY=1080",
    "-NOSPLASH",
    "-unattended",
  ];
  console.log(`[bench:${mode}] Launching (visibility=${VISIBILITY.hidden ? "hidden" : "visible"}, target=${target}, sample=${sampleSec}s, env=${JSON.stringify({ ...hooksEnv, ...extraEnv })}):`, cliArgs.join(" "));
  const t0 = performance.now();
  const proc = spawnHidden(cliArgs, {
    cwd: CLIENT_WIN64,
    hidden: VISIBILITY.hidden,
    consoleApp: false,
    env: { ASA_PROF_OUT: profOut, ASA_PROF_RUN: `bench_${mode}`, ...hooksEnv, ...extraEnv },
  });
  let exited = false;
  proc.exited.then(() => { exited = true; });

  try {
    const hasLocalProfile = existsSync(path.join(CLIENT_DIR, "ShooterGame", "Saved", "SavedArksLocal", "TheIsland_WP", "LocalPlayer.arkprofile"));
    let firstWinAt: number | null = null;
    let clickedCreate = hasLocalProfile;
    let clickedSpawn = hasLocalProfile;
    let spawnDoneAt: number | null = hasLocalProfile ? 25 : null;
    let steadyStartSec: number | null = hasLocalProfile ? 25 : null;
    let shotTaken = false;
    const maxWallSec = 180;

    while (!exited && (performance.now() - t0) / 1000 < maxWallSec) {
      await Bun.sleep(2500);
      const elapsedNum = (performance.now() - t0) / 1000;
      const elapsed = elapsedNum.toFixed(1);
      if (countCrashstacks() > initCrashes) {
        console.log(`[bench:${mode} @ ${elapsed}s] CRASH detected!`);
        break;
      }
      const prof = summarizeProfJsonl(profOut);
      const wins = prof?.windows ?? [];
      if (firstWinAt === null && wins.length >= 1) {
        firstWinAt = elapsedNum;
      }
      if (extraEnv.ASA_BOOT_ONLY === "1" && wins.length >= 1) {
        break;
      }
      if (!clickedCreate && firstWinAt !== null && elapsedNum >= firstWinAt + 2) {
        clickedCreate = true;
        captureWindowScreenshot(proc.pid, path.join(RUNS_DIR, `theisland_${mode}_charcreate.png`));
        sendWindowClickAndKeys(proc.pid, "click", 0.87, 0.89); // CREATE button on Char Creation
      }
      if (clickedCreate && !clickedSpawn && firstWinAt !== null && elapsedNum >= firstWinAt + 9) {
        clickedSpawn = true;
        captureWindowScreenshot(proc.pid, path.join(RUNS_DIR, `theisland_${mode}_pre_spawn.png`));
        sendWindowClickAndKeys(proc.pid, "click", 0.87, 0.90); // SPAWN SURVIVOR if map screen appears
        spawnDoneAt = elapsedNum;
        steadyStartSec = elapsedNum + 28; // allow 28s post-spawn world streaming & DX12 PSO settle
      }
      const lastW = wins.at(-1);
      const cv = lastW?.cvars;
      const hk = lastW?.hooks;
      const steadyCount = steadyStartSec !== null
        ? wins.filter((w) => w.t_sec >= steadyStartSec! && w.frames >= 10).length
        : 0;
      console.log(
        `[bench:${mode} @ ${elapsed}s] wins=${wins.length} steady=${steadyCount}/${Math.max(1, Math.round(sampleSec / 5))}` +
          (lastW
            ? ` fps=${lastW.mean_fps} p50=${lastW.p50_ms}ms 1%low=${lastW.low_1pct_fps} gt=${lastW.gt_ms} rt=${lastW.rt_ms} rhi=${lastW.rhi_ms} gpu=${lastW.gpu_ms} ram=${lastW.priv_mb}/${lastW.ws_mb}MB cpu=${lastW.cpu_pct}% vram=${lastW.vram_local_mb}+${lastW.vram_spill_mb}MB dlss[act/beg/pass/ngx/tsr]=${lastW.dlss_is_active}/${lastW.dlss_begin_view}/${lastW.dlss_passes}/${lastW.ngx_evals}/${lastW.tsr_passes}` +
              (cv ? ` sp=${cv.screen_pct}% dlss=${cv.dlss_en} supEnum=${cv.dlss_sup_enum} mode=${cv.dlss_mode_enum} vend=${lastW.grhi_vendor} d3d12=${lastW.dlss_d3d12} ngxInit=${lastW.ngx_init_calls}/${lastW.ngx_init_rc} nvngx=${lastW.nvngx_core}/${lastW.nvngx_loaded}` : "")
            : ""),
      );
      if (!shotTaken && steadyStartSec !== null && elapsedNum >= steadyStartSec + 10) {
        shotTaken = captureWindowScreenshot(proc.pid, shotOut);
      }
      const targetWins = Math.max(1, Math.round(sampleSec / 5));
      if (steadyCount >= targetWins) {
        break;
      }
    }
    if (!shotTaken && !exited) {
      captureWindowScreenshot(proc.pid, shotOut);
    }
    (proc as any).__steadyStartSec = steadyStartSec ?? (spawnDoneAt !== null ? spawnDoneAt + 18 : 45);
  } finally {
    await proc.kill();
    killClientOnly();
    await Bun.sleep(500);
    for (let i = 0; i < 6; i++) {
      try { rmSync(path.join(CLIENT_WIN64, "VERSION.dll"), { force: true }); } catch {}
      if (!existsSync(path.join(CLIENT_WIN64, "VERSION.dll"))) break;
      await Bun.sleep(250);
    }
    restoreInis();
    console.log(`[bench:${mode}] Cleanly stopped, removed VERSION.dll & restored client INIs`);
  }

  const prof = summarizeProfJsonl(profOut);
  const steadyMinSec: number = (proc as any).__steadyStartSec ?? 45;
  const steady = (prof?.windows ?? []).filter((w) => w.t_sec >= steadyMinSec && w.frames >= 10).slice(0, Math.max(1, Math.round(sampleSec / 5)));
  if (steady.length === 0) {
    console.log(`[bench:${mode}] No steady windows captured (total windows=${prof?.windows.length ?? 0})`);
    return;
  }
  const avg = (fn: (w: any) => number) => steady.reduce((a, w) => a + fn(w), 0) / steady.length;
  // Aggregate top .pdata RVAs (inclusive + GT/RT/RHI leaf) across steady windows
  const rvaCounts = new Map<string, number>();
  const leafCounts = new Map<string, number>();
  const rtLeafCounts = new Map<string, number>();
  const rhiLeafCounts = new Map<string, number>();
  let totalSamples = 0;
  for (const w of steady) {
    totalSamples += w.samples ?? 0;
    for (const r of (w.top_rvas ?? [])) {
      rvaCounts.set(r.rva, (rvaCounts.get(r.rva) ?? 0) + r.n);
    }
    for (const r of (w.top_leaf ?? [])) {
      leafCounts.set(r.rva, (leafCounts.get(r.rva) ?? 0) + r.n);
    }
    for (const r of (w.top_rt_leaf ?? [])) {
      rtLeafCounts.set(r.rva, (rtLeafCounts.get(r.rva) ?? 0) + r.n);
    }
    for (const r of (w.top_rhi_leaf ?? [])) {
      rhiLeafCounts.set(r.rva, (rhiLeafCounts.get(r.rva) ?? 0) + r.n);
    }
  }
  const rankMap = (m: Map<string, number>, nMax: number) =>
    [...m.entries()]
      .sort((a, b) => b[1] - a[1])
      .slice(0, nMax)
      .map(([rva, n]) => ({ rva, n, pct: Number(((n / Math.max(totalSamples, 1)) * 100).toFixed(1)) }));
  const topRvas = rankMap(rvaCounts, 10);
  const topLeaf = rankMap(leafCounts, 8);
  const topRtLeaf = rankMap(rtLeafCounts, 8);
  const topRhiLeaf = rankMap(rhiLeafCounts, 8);

  const lastSteady = steady.at(-1);
  const summary = {
    mode,
    target,
    profInit: prof?.init ?? null,
    steadyWindows: steady.length,
    totalFrames: steady.reduce((a, w) => a + w.frames, 0),
    meanFps: Number(avg((w) => w.mean_fps).toFixed(2)),
    meanMs: Number(avg((w) => w.mean_ms).toFixed(2)),
    p50Ms: Number(avg((w) => w.p50_ms).toFixed(2)),
    p95Ms: Number(avg((w) => w.p95_ms).toFixed(2)),
    low1PctFps: Number(avg((w) => w.low_1pct_fps).toFixed(2)),
    gtMs: Number(avg((w) => w.gt_ms).toFixed(2)),
    rtMs: Number(avg((w) => w.rt_ms).toFixed(2)),
    rhiMs: Number(avg((w) => w.rhi_ms).toFixed(2)),
    gpuMs: Number(avg((w) => w.gpu_ms).toFixed(2)),
    draws: Math.round(avg((w) => w.draws)),
    prims: Math.round(avg((w) => w.prims)),
    privMb: Number(avg((w) => w.priv_mb ?? 0).toFixed(1)),
    wsMb: Number(avg((w) => w.ws_mb ?? 0).toFixed(1)),
    peakWsMb: Number(Math.max(...steady.map((w) => w.peak_ws_mb ?? 0)).toFixed(1)),
    cpuPct: Number(avg((w) => w.cpu_pct ?? 0).toFixed(2)),
    cpuCores: Number(avg((w) => w.cpu_cores ?? 0).toFixed(2)),
    vramLocalMb: Number(avg((w) => w.vram_local_mb).toFixed(1)),
    vramBudgetMb: Number(avg((w) => w.vram_budget_mb).toFixed(1)),
    vramSpillMb: Number(avg((w) => w.vram_spill_mb).toFixed(1)),
    dlssIsActive: steady.reduce((a, w) => a + (w.dlss_is_active ?? 0), 0),
    dlssBeginView: steady.reduce((a, w) => a + (w.dlss_begin_view ?? 0), 0),
    dlssPasses: steady.reduce((a, w) => a + (w.dlss_passes ?? 0), 0),
    ngxEvals: steady.reduce((a, w) => a + (w.ngx_evals ?? 0), 0),
    tsrPasses: steady.reduce((a, w) => a + (w.tsr_passes ?? 0), 0),
    nvngxCoreLoaded: Boolean(lastSteady?.nvngx_core),
    nvngxLoaded: Boolean(lastSteady?.nvngx_loaded),
    slInterposerLoaded: Boolean(lastSteady?.sl_interposer),
    slDlssLoaded: Boolean(lastSteady?.sl_dlss_loaded),
    memPatches: lastSteady?.mem_patches ?? 0,
    navmeshCaps: lastSteady?.navmesh_caps ?? 0,
    hitches25ms: steady.reduce((a, w) => a + w.hitches_25ms, 0),
    hooks: lastSteady?.hooks ?? null,
    cvars: lastSteady?.cvars ?? null,
    vucas: {
      reads: lastSteady?.vucas_reads ?? 0,
      bytes: lastSteady?.vucas_bytes ?? 0,
      p50_us: lastSteady?.vucas_p50_us ?? 0,
      p95_us: lastSteady?.vucas_p95_us ?? 0,
      errors: lastSteady?.vucas_errors ?? 0,
    },
    topRvas,
    topLeaf,
    topRtLeaf,
    topRhiLeaf,
    screenshot: existsSync(shotOut) ? shotOut : null,
    crashes: countCrashstacks() - initCrashes,
  };
  writeFileSync(path.join(RUNS_DIR, `summary-${mode}.json`), JSON.stringify(summary, null, 2));
  console.log(`\n=== BENCH SUMMARY (${mode}) ===`);
  console.log(JSON.stringify(summary, null, 2));
}

async function runVirtualUcasProof(sampleSec: number, originPort = 8089, proxyPort = 8088) {
  checkPcIdleGate();
  killClientOnly();

  const ORIGIN_SCRIPT = path.join(REPO, "client-seed", "on-demand-cdn.ts");
  const STREAM_EXE = path.join(REPO, "client-stream", "target", "release", "asa-client-stream.exe");
  const PAK99_UTOC = path.join(CLIENT_DIR, "ShooterGame", "Content", "Paks", "pakchunk99-Windows.utoc");
  const PAK99_UCAS = path.join(CLIENT_DIR, "ShooterGame", "Content", "Paks", "pakchunk99-Windows.ucas");
  const CACHE_DIR = "C:\\Users\\Jk101\\asa-server\\stream-cache";
  const VIRTUAL_UCAS_SIZE = 59_049_790_432;
  // Last 11 compression blocks (717,136 B = 700.3 KiB) are the repacked synthetic FIoContainerHeader (EIoChunkType::ContainerHeader=6),
  // which does not exist in Depot 2399831. Extract as a tiny standalone sidecar so all 1,990,992 asset blocks (99.999%) stream 100% live from Valve Steam CDN.
  const OVERLAY_OFFSET = 59_049_073_296;
  const OVERLAY_LEN = VIRTUAL_UCAS_SIZE - OVERLAY_OFFSET;
  const OVERLAY_PATH = path.join(RUNS_DIR, "pakchunk99-Windows.hdr");
  if (!existsSync(OVERLAY_PATH) || statSync(OVERLAY_PATH).size !== OVERLAY_LEN) {
    const fd = openSync(PAK99_UCAS, "r");
    try {
      const hdrBuf = Buffer.alloc(OVERLAY_LEN);
      let got = 0;
      while (got < OVERLAY_LEN) {
        const n = readSync(fd, hdrBuf, got, OVERLAY_LEN - got, OVERLAY_OFFSET + got);
        if (n <= 0) break;
        got += n;
      }
      writeFileSync(OVERLAY_PATH, hdrBuf.subarray(0, got));
      console.log(`[vucas] Extracted ${got} B FIoContainerHeader sidecar -> ${OVERLAY_PATH} (offset=${OVERLAY_OFFSET})`);
    } finally {
      closeSync(fd);
    }
  }

  const originUrl = `http://127.0.0.1:${originPort}`;
  const proxyUrl = `http://127.0.0.1:${proxyPort}`;
  const vucasUrl = `${proxyUrl}/ucas/pakchunk99-Windows`;

  console.log(`[vucas] Starting on-demand-cdn.ts on :${originPort}...`);
  const originProc = spawnHidden(
    ["bun", ORIGIN_SCRIPT, "--host", "127.0.0.1", "--port", String(originPort), "--pak99-utoc", PAK99_UTOC],
    { cwd: REPO, hidden: VISIBILITY.hidden, consoleApp: true },
  );
  let proxyProc: HiddenProcess | null = null;
  let cliProc: HiddenProcess | null = null;
  // Raise gc.MaxTimeForFinishDestroyGC from 10s -> 120s so cold WAN SteamPipe CDN bursts
  // during LoadMap's "Attempted GC & Defrag" never trip UE 5.8.3's 10s IncrementalPurgeGarbage timeout.
  const restoreInis = writeHighScalabilityAndCvars({
    "t.MaxFPS": "0",
    "r.VSync": "0",
    "gc.MaxTimeForFinishDestroyGC": "120",
  });

  try {
    // Wait for origin /health
    const origDeadline = Date.now() + 60_000;
    let origReady = false;
    while (Date.now() < origDeadline) {
      try {
        const r = await fetch(`${originUrl}/health`, { signal: AbortSignal.timeout(1000) });
        if (r.ok) { origReady = true; break; }
      } catch {}
      await Bun.sleep(500);
    }
    if (!origReady) throw new Error(`on-demand-cdn.ts failed to come up on :${originPort}`);
    console.log(`[vucas] Origin ready on ${originUrl}`);

    // Start asa-client-stream.exe proxy
    console.log(`[vucas] Starting asa-client-stream.exe proxy on :${proxyPort}...`);
    proxyProc = spawnHidden(
      [
        STREAM_EXE,
        "proxy",
        "--utoc", PAK99_UTOC,
        "--origin", originUrl,
        "--cache-dir", CACHE_DIR,
        "--cache-mb", "3072",
        "--ram-mb", "128",
        "--bind", `127.0.0.1:${proxyPort}`,
        "--force-origin",
      ],
      { cwd: REPO, hidden: VISIBILITY.hidden, consoleApp: true },
    );
    const proxyDeadline = Date.now() + 30_000;
    let proxyReady = false;
    while (Date.now() < proxyDeadline) {
      try {
        const r = await fetch(`${proxyUrl}/health`, { signal: AbortSignal.timeout(1000) });
        if (r.ok) { proxyReady = true; break; }
      } catch {}
      await Bun.sleep(500);
    }
    if (!proxyReady) throw new Error(`asa-client-stream.exe proxy failed to come up on :${proxyPort}`);
    console.log(`[vucas] Proxy ready on ${proxyUrl}`);

    copyFileSync(PROF_SRC, path.join(CLIENT_WIN64, "VERSION.dll"));
    const profOut = path.join(RUNS_DIR, "bench-virtual-ucas.jsonl");
    const shotOut = path.join(RUNS_DIR, "theisland_virtual_ucas.png");
    rmSync(profOut, { force: true });
    rmSync(shotOut, { force: true });
    const initCrashes = countCrashstacks();

    const cliArgs = [
      CLIENT_EXE,
      "TheIsland_WP",
      "-NoBattlEye",
      "-NoHangDetection",
      "-Windowed",
      "-ResX=1920",
      "-ResY=1080",
      "-NOSPLASH",
      "-unattended",
    ];
    console.log(`[vucas] Launching ArkAscended.exe (visibility=${VISIBILITY.hidden ? "hidden" : "visible"}) with ASA_VIRTUAL_UCAS_URL=${vucasUrl} SIZE=${VIRTUAL_UCAS_SIZE}`);
    const t0 = performance.now();
    cliProc = spawnHidden(cliArgs, {
      cwd: CLIENT_WIN64,
      hidden: VISIBILITY.hidden,
      consoleApp: false,
      env: {
        ASA_PROF_OUT: profOut,
        ASA_PROF_RUN: "live_virtual_ucas",
        ASA_CLIENT_HOOKS: "1",
        ASA_CLIENT_DLSS: "1",
        ASA_VIRTUAL_UCAS_URL: vucasUrl,
        ASA_VIRTUAL_UCAS_FILE: "pakchunk99-Windows.ucas",
        ASA_VIRTUAL_UCAS_SIZE: String(VIRTUAL_UCAS_SIZE),
        ASA_VIRTUAL_UCAS_OVERLAY_PATH: OVERLAY_PATH,
        ASA_VIRTUAL_UCAS_OVERLAY_OFFSET: String(OVERLAY_OFFSET),
      },
    });
    let exited = false;
    cliProc.exited.then(() => { exited = true; });

    const hasLocalProfile = existsSync(path.join(CLIENT_DIR, "ShooterGame", "Saved", "SavedArksLocal", "TheIsland_WP", "LocalPlayer.arkprofile"));
    let firstWinAt: number | null = null;
    let clickedCreate = hasLocalProfile;
    let clickedSpawn = hasLocalProfile;
    let steadyStartSec: number | null = hasLocalProfile ? 30 : null;
    let shotTaken = false;
    const maxWallSec = 240;

    while (!exited && (performance.now() - t0) / 1000 < maxWallSec) {
      await Bun.sleep(2500);
      const elapsedNum = (performance.now() - t0) / 1000;
      const elapsed = elapsedNum.toFixed(1);
      if (countCrashstacks() > initCrashes) {
        console.log(`[vucas @ ${elapsed}s] CRASH detected!`);
        break;
      }
      const prof = summarizeProfJsonl(profOut);
      const wins = prof?.windows ?? [];
      // Wait until the 3D Character Creation screen is actually rendering smoothly (>=10 FPS) before clicking CREATE!
      if (firstWinAt === null && wins.some((w) => w.mean_fps >= 10)) {
        firstWinAt = elapsedNum;
      }
      if (process.argv.includes("--boot-only") && wins.length >= 1) {
        break;
      }
      if (!clickedCreate && firstWinAt !== null && elapsedNum >= firstWinAt + 2) {
        clickedCreate = true;
        sendWindowClickAndKeys(cliProc.pid, "click", 0.87, 0.89); // CREATE
      }
      if (clickedCreate && !clickedSpawn && firstWinAt !== null && elapsedNum >= firstWinAt + 9) {
        clickedSpawn = true;
        sendWindowClickAndKeys(cliProc.pid, "click", 0.87, 0.90); // SPAWN
        steadyStartSec = elapsedNum + 24;
      }
      const last = wins.at(-1) ?? prof?.heartbeats.at(-1);
      const steadyCount = steadyStartSec !== null
        ? wins.filter((w) => w.t_sec >= steadyStartSec! && w.frames >= 10).length
        : 0;
      console.log(
        `[vucas @ ${elapsed}s] init=${prof?.init ? `active=${prof.init.vucas_active},hooks=${prof.init.vucas_hooks}` : "pending"} wins=${wins.length} steady=${steadyCount}` +
          (last
            ? ` reads=${last.vucas_reads} bytes=${last.vucas_bytes} p50=${last.vucas_p50_us}us p95=${last.vucas_p95_us}us err=${last.vucas_errors}` +
              (last.mean_fps ? ` fps=${last.mean_fps} gpu=${last.gpu_ms}ms vram=${last.vram_local_mb}MB` : "")
            : ""),
      );
      if (!shotTaken && steadyStartSec !== null && elapsedNum >= steadyStartSec + 10) {
        shotTaken = captureWindowScreenshot(cliProc.pid, shotOut);
      }
      const targetWins = Math.max(1, Math.round(sampleSec / 5));
      if (steadyCount >= targetWins) {
        break;
      }
    }
    if (!shotTaken && !exited) {
      captureWindowScreenshot(cliProc.pid, shotOut);
    }

    const proxyStats = await (await fetch(`${proxyUrl}/stats`)).json().catch(() => null);
    const originStats = await (await fetch(`${originUrl}/health`)).json().catch(() => null);
    const prof = summarizeProfJsonl(profOut);
    const lastWin = prof?.windows.at(-1) ?? prof?.heartbeats.at(-1);
    const summary = {
      profInit: prof?.init ?? null,
      windows: prof?.windows.length ?? 0,
      lastWindow: lastWin ?? null,
      proxyStats,
      originStats,
      screenshot: existsSync(shotOut) ? shotOut : null,
      crashes: countCrashstacks() - initCrashes,
    };
    writeFileSync(path.join(RUNS_DIR, "summary-virtual-ucas.json"), JSON.stringify(summary, null, 2));
    console.log("\n=== VIRTUAL UCAS LIVE PROOF SUMMARY ===");
    console.log(JSON.stringify(summary, null, 2));
  } finally {
    if (cliProc) await cliProc.kill();
    killClientOnly();
    if (proxyProc) await proxyProc.kill();
    await originProc.kill();
    restoreInis();
    console.log("[vucas] Cleanly stopped client, proxy, origin & restored INIs");
  }
}

const cmd = process.argv[2];
if (cmd === "join") {
  const cmIdx = process.argv.indexOf("--connect-mode");
  const connectMode = cmIdx >= 0 ? process.argv[cmIdx + 1] : "url";
  const hsIdx = process.argv.indexOf("--hold-sec");
  const holdSec = hsIdx >= 0 ? Number(process.argv[hsIdx + 1]) : 45;
  await runJoinProof(connectMode, holdSec);
} else if (cmd === "bench") {
  const mode = process.argv[3] as BenchMode;
  const valid: BenchMode[] = [
    "baseline",
    "zero-downgrade",
    "zero-downgrade-dlss",
    "stock-hooks0",
    "native-hooks1",
    "native-hooks1-nodlss",
  ];
  if (!valid.includes(mode)) {
    throw new Error(`mode must be ${valid.join("|")}`);
  }
  const tIdx = process.argv.indexOf("--target");
  const target = tIdx >= 0 ? process.argv[tIdx + 1] : "TheIsland_WP";
  const sIdx = process.argv.indexOf("--sample-sec");
  const sampleSec = sIdx >= 0 ? Number(process.argv[sIdx + 1]) : 35;
  const extraEnv: Record<string, string> = {};
  if (process.argv.includes("--mem-audit")) extraEnv.ASA_CLIENT_MEM_AUDIT = "1";
  if (process.argv.includes("--boot-only")) extraEnv.ASA_BOOT_ONLY = "1";
  if (process.argv.includes("--dlss-probe")) extraEnv.ASA_DLSS_PROBE = "1";
  if (process.argv.includes("--gpu-probe")) {
    extraEnv.ASA_GPU_PASS_PROBE = "1";
    extraEnv.ASA_GPU_PASS_PROBE_OUT = path.join(RUNS_DIR, `gpu-probe-${mode}.jsonl`);
    rmSync(extraEnv.ASA_GPU_PASS_PROBE_OUT, { force: true });
  }
  const srIdx = process.argv.indexOf("--super-res");
  const superRes = srIdx >= 0 ? Number(process.argv[srIdx + 1]) : 0;
  const spIdx = process.argv.indexOf("--shader-preload");
  if (spIdx >= 0) extraEnv.ASA_SHADER_PRELOAD = process.argv[spIdx + 1];
  await runBench(mode, target, sampleSec, extraEnv, superRes);
} else if (cmd === "virtual-ucas") {
  const sIdx = process.argv.indexOf("--sample-sec");
  const sampleSec = sIdx >= 0 ? Number(process.argv[sIdx + 1]) : 30;
  await runVirtualUcasProof(sampleSec);
} else {
  console.log("Usage: bun client-seed/prove-join-and-bench.ts <join|bench|virtual-ucas> ...");
  process.exit(1);
}

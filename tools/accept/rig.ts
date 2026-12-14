#!/usr/bin/env bun
// The accept rig: an ARK only agents use, safe to start and kill while Jon plays his own.
//
//   bun tools/accept/rig.ts prepare [--refresh]   copy Jon's Tiny into the rig folder (his files are only read)
//   bun tools/accept/rig.ts install               build this checkout's OpenARK.exe + payload + loader + symbols into the rig
//   bun tools/accept/rig.ts up                    start the rig's ARK hidden and wait for the main menu (prints the pid)
//   bun tools/accept/rig.ts down                  close the rig's ARK (only its pid; never Jon's)
//   bun tools/accept/rig.ts openark <args...>     run the rig's OpenARK.exe against the rig
//   bun tools/accept/rig.ts status
//
// Isolation, each one a rule the scenarios rely on:
// - Folder: %LOCALAPPDATA%\OpenARK-accept\ARK (Stream) (OPENARK_ACCEPT_RIG moves it). Saves, logs, payload and
//   loader are the rig's own. The stream cache is a one-time copy of Jon's (index first, then the
//   append-only data file, so every indexed block is present), so the rig never streams what Jon already has.
// - Settings: OpenARK.exe runs with LOCALAPPDATA=<rig>\appdata, so its tiny-folder.json, launcher.json and saved
//   passwords are the rig's; Jon's remembered Tiny folder is never rewritten.
// - Screen: `launch --desktop openark-accept` starts ARK on a separate Windows desktop. Its window never shows
//   on Jon's screen, never takes focus or input; the ini mutes audio and caps the frame rate.
// - Process: launch/stop only see ARK started from the rig's Win64 (`process::pids_in`), and `down` passes --pid.
// - GPU/RAM: refuses to start under RIG_MIN_VRAM_MIB free VRAM or RIG_MIN_RAM_GIB free RAM (AGENTS.md zero-TDR rule).
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

export const root = resolve(import.meta.dir, "../..");
const LOCAL = process.env.LOCALAPPDATA ?? "";
export const rigHome = process.env.OPENARK_ACCEPT_RIG || join(LOCAL, "OpenARK-accept");
export const rigDir = join(rigHome, "ARK (Stream)");
export const rigWin64 = join(rigDir, "ShooterGame", "Binaries", "Win64");
export const rigAppData = join(rigHome, "appdata");
export const DESKTOP = "openark-accept";
const STATE = join(rigHome, "rig.json");
const LOCK = join(rigHome, "rig.lock");
export const RIG_MIN_VRAM_MIB = 2560;
export const RIG_MIN_RAM_GIB = 8;
/** OpenARK.exe built from this checkout (`cargo build --profile fast --bin ark-patcher` in installer/). */
export const openarkExe = join(root, "target", "fast", "ark-patcher.exe");

const t0 = performance.now();
export const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);

export function sh(cmd: string[], opts: { cwd?: string; env?: Record<string, string>; ok?: number[]; stdin?: string } = {}): string {
  const stdin = opts.stdin === undefined ? "ignore" : Buffer.from(opts.stdin);
  const p = Bun.spawnSync(cmd, { cwd: opts.cwd ?? root, env: { ...process.env, ...opts.env }, stdin, stdout: "pipe", stderr: "pipe" });
  const out = p.stdout.toString() + p.stderr.toString();
  if (!(opts.ok ?? [0]).includes(p.exitCode ?? -1)) throw new Error(`${cmd.join(" ")} failed (${p.exitCode}):\n${out.trim().slice(-2000)}`);
  return p.stdout.toString();
}

/** Jon's Tiny folder, from the app's own remembered setting. Read, never written. */
export function jonTiny(): string {
  const dir = JSON.parse(readFileSync(join(LOCAL, "OpenARK", "tiny-folder.json"), "utf8")) as string;
  if (!existsSync(join(dir, "ShooterGame", "Binaries", "Win64", "ShooterGame.exe"))) throw new Error(`no Tiny ARK in ${dir}`);
  return dir;
}

/** Files in Jon's Tiny that are his session, not the install: never copied. */
const SKIP_DIRS = ["Logs", "SavedArksLocal", "ark-stream-cache", "Crashes", "Webcache"];
const SKIP_FILES = ["ark-render.log", "ark-render-diag.jsonl", "crash-breadcrumb.txt", "swap-now.txt", "ark-join-now.txt", "run-v*.dll", "*.dmp", "*.crashstack"];

/** Settings that keep the rig light and silent next to Jon's game. */
export const RIG_SETTINGS: Record<string, string> = {
  MasterAudioVolume: "0.000000",
  MusicAudioVolume: "0.000000",
  SFXAudioVolume: "0.000000",
  VoiceAudioVolume: "0.000000",
  CharacterAudioVolume: "0.000000",
  AmbientSoundVolume: "0.000000",
  ResolutionSizeX: "960",
  ResolutionSizeY: "540",
  LastUserConfirmedResolutionSizeX: "960",
  LastUserConfirmedResolutionSizeY: "540",
  FullscreenMode: "2",
  LastConfirmedFullscreenMode: "2",
  FrameRateLimit: "30.000000",
  bUseVSync: "False",
  "sg.ResolutionQuality": "50",
  "sg.ViewDistanceQuality": "0",
  "sg.AntiAliasingQuality": "0",
  "sg.ShadowQuality": "0",
  "sg.PostProcessQuality": "0",
  "sg.TextureQuality": "0",
  "sg.EffectsQuality": "0",
};

/** Set `key=value` lines in an ini text: replace where the key exists, else append under its section. */
export function setIni(text: string, values: Record<string, string>): string {
  const lines = text.split(/\r?\n/);
  const left = new Map(Object.entries(values));
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i]!.match(/^([^=;\[]+)=/);
    if (m && left.has(m[1]!)) {
      lines[i] = `${m[1]}=${left.get(m[1]!)}`;
      left.delete(m[1]!);
    }
  }
  const add = (section: string, keys: string[]) => {
    if (!keys.length) return;
    let at = lines.findIndex((l) => l.trim() === section);
    if (at < 0) {
      lines.push(section);
      at = lines.length - 1;
    }
    lines.splice(at + 1, 0, ...keys.map((k) => `${k}=${left.get(k)}`));
  };
  const keys = [...left.keys()];
  add("[ScalabilityGroups]", keys.filter((k) => k.startsWith("sg.")));
  add("[/Script/ShooterGame.ShooterGameUserSettings]", keys.filter((k) => !k.startsWith("sg.")));
  return lines.join("\r\n");
}

function robocopy(src: string, dst: string, extra: string[]): void {
  const p = Bun.spawnSync(["robocopy", src, dst, "/E", "/NFL", "/NDL", "/NJH", "/NP", "/R:1", "/W:1", ...extra], { stdout: "pipe", stderr: "pipe" });
  // robocopy: 0-7 = success (bits: copied, extra, mismatched); 8+ = a copy failed.
  if ((p.exitCode ?? 16) >= 8) throw new Error(`robocopy ${src} -> ${dst} failed (${p.exitCode}):\n${p.stdout.toString().slice(-1500)}`);
}

export function prepare(refresh: boolean): void {
  const src = jonTiny();
  if (src.toLowerCase().startsWith(rigHome.toLowerCase())) throw new Error("Jon's Tiny folder points into the rig; refusing to copy onto itself");
  mkdirSync(rigHome, { recursive: true });
  if (refresh || !existsSync(join(rigWin64, "ShooterGame.exe"))) {
    say(`copy install ${src} -> ${rigDir}`);
    robocopy(src, rigDir, ["/XD", ...SKIP_DIRS, "/XF", ...SKIP_FILES]);
  }
  const cacheSrc = join(src, "ShooterGame", "Binaries", "Win64", "ark-stream-cache");
  const cacheDst = join(rigWin64, "ark-stream-cache");
  if (existsSync(cacheSrc) && (refresh || !existsSync(cacheDst))) {
    mkdirSync(cacheDst, { recursive: true });
    // Index first, data after: the data file only grows, so every block the copied index names is in the copied data.
    const names = readdirSync(cacheSrc).sort((a, b) => Number(a.endsWith(".bin")) - Number(b.endsWith(".bin")));
    for (const n of names) {
      const from = join(cacheSrc, n);
      if (statSync(from).isDirectory()) robocopy(from, join(cacheDst, n), []);
      else copyFileSync(from, join(cacheDst, n));
    }
    say(`copied stream cache (${(names.length)} entries)`);
  }
  const cfg = join(rigDir, "ShooterGame", "Saved", "Config", "WindowsNoEditor", "GameUserSettings.ini");
  mkdirSync(join(cfg, ".."), { recursive: true });
  writeFileSync(cfg, setIni(existsSync(cfg) ? readFileSync(cfg, "utf8") : "", RIG_SETTINGS));
  const app = join(rigAppData, "OpenARK");
  mkdirSync(app, { recursive: true });
  writeFileSync(join(app, "tiny-folder.json"), JSON.stringify(rigDir));
  writeFileSync(join(app, "launcher.json"), JSON.stringify({ tiny_install: true, skip_intro: true }));
  // Saved server passwords (DPAPI, this Windows user): the rig joins Jon's passworded cluster like his app does. Copied, never written back.
  const pw = join(LOCAL, "OpenARK", "server-passwords.dpapi");
  if (existsSync(pw)) copyFileSync(pw, join(app, "server-passwords.dpapi"));
  say(`rig ready: ${rigDir}`);
}

/** The rig's OpenARK.exe call: this checkout's build, the rig's settings, the rig's Tiny folder. */
export function openarkArgs(args: string[]): { cmd: string[]; env: Record<string, string> } {
  if (!existsSync(openarkExe)) throw new Error(`${openarkExe} missing: run \`bun tools/accept/rig.ts install\``);
  return { cmd: [openarkExe, "--stream-dir", rigDir, ...args], env: { LOCALAPPDATA: rigAppData } };
}

export function openark(args: string[], ok: number[] = [0], stdin?: string): string {
  const { cmd, env } = openarkArgs(args);
  return sh(cmd, { env, ok, stdin });
}

/** The cluster join password agents use (~/.openark/secrets/ase-join-password), or null. Never printed. */
export function joinPassword(): string | null {
  const f = join(process.env.USERPROFILE ?? "", ".openark", "secrets", "ase-join-password");
  return existsSync(f) ? readFileSync(f, "utf8").trim() : null;
}

export function openarkJson<T>(args: string[]): T {
  return JSON.parse(openark([...args, "--json"])) as T;
}

/** What `install` put into the rig: the payload version label and the first 12 hex of its sha256. */
export type Built = { version: string; sha12: string };

/** Build this checkout into the rig: OpenARK.exe, then payload + loader + symbols through `openark dev` (the path Jon's Tiny gets). */
export function install(): Built {
  if (rigPid()) down();
  say("build OpenARK.exe (installer, fast)");
  sh(["cargo.exe", "build", "-q", "--profile", "fast", "--bin", "ark-patcher"], { cwd: join(root, "installer") });
  say("build + sign + stage payload, loader and ark_symbols.bin into the rig (openark dev --loader)");
  const out = sh(["bun", "tools/openark.ts", "dev", "--tiny", rigDir, "--loader", "--settle", "0"], { ok: [0, 1] });
  const row = out.split("\n").find((l) => /^\s*client tiny\s*\|/.test(l.replace(/^\[[^\]]*\]\s*/, "")));
  const m = row?.match(/\|\s*(v\d+\.\d+\.\d+)\s+([0-9a-f]{12})\s*\|\s*(restart-needed|live)/);
  if (!m) throw new Error(`openark dev did not stage into the rig:\n${out.slice(-2000)}`);
  say(`   rig has ${m[1]} ${m[2]}`);
  return { version: m[1]!, sha12: m[2]! };
}

type RigState = { pid: number; startedAt: string };

function readState(): RigState | null {
  try {
    return JSON.parse(readFileSync(STATE, "utf8")) as RigState;
  } catch {
    return null;
  }
}

/** Full paths of running ShooterGame.exe by pid. */
export function runningArk(): Map<number, string> {
  const out = sh(["powershell", "-NoProfile", "-Command", "Get-Process ShooterGame -ErrorAction SilentlyContinue | ForEach-Object { \"$($_.Id)|$($_.Path)\" }"], { ok: [0, 1] });
  return new Map(out.split(/\r?\n/).filter(Boolean).map((l) => {
    const [pid, path] = l.split("|");
    return [Number(pid), (path ?? "").toLowerCase()];
  }));
}

/** The rig's ARK pid when it runs (matched by exe path, so Jon's game is never mistaken for it). */
export function rigPid(): number | null {
  const exe = join(rigWin64, "ShooterGame.exe").toLowerCase();
  for (const [pid, path] of runningArk()) if (path === exe) return pid;
  return null;
}

export function jonPids(): number[] {
  const exe = join(rigWin64, "ShooterGame.exe").toLowerCase();
  return [...runningArk()].filter(([, p]) => p !== exe).map(([pid]) => pid);
}

export function freeVramMiB(): number | null {
  try {
    const out = sh(["nvidia-smi", "--query-gpu=memory.free", "--format=csv,noheader,nounits"]);
    return Number(out.trim().split(/\r?\n/)[0]);
  } catch {
    return null;
  }
}

export function freeRamGiB(): number {
  const out = sh(["powershell", "-NoProfile", "-Command", "(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory"]);
  return Number(out.trim()) / 1024 / 1024;
}

/** One scenario at a time drives the rig. */
export function lock(owner: string): () => void {
  mkdirSync(rigHome, { recursive: true });
  if (existsSync(LOCK)) {
    const held = JSON.parse(readFileSync(LOCK, "utf8")) as { owner: string; pid: number };
    let alive = false;
    try {
      process.kill(held.pid, 0);
      alive = true;
    } catch {}
    if (alive) throw new Error(`the rig is in use by ${held.owner} (pid ${held.pid})`);
  }
  writeFileSync(LOCK, JSON.stringify({ owner, pid: process.pid }));
  return () => rmSync(LOCK, { force: true });
}

/** Start the rig's ARK through the rig's OpenARK.exe on the hidden desktop; wait for the main menu.
 *  `extraLaunchArgs` are appended to `launch` (the play suite passes --fps when
 *  the exe supports Stage 70); `waitForMenu=false` returns right after launch. */
export function up(timeoutS = 300, extraLaunchArgs: string[] = [], desktop: string | null = DESKTOP, waitForMenu = true): number {
  const already = rigPid();
  if (already) {
    say(`rig ARK already running (pid ${already})`);
    return already;
  }
  const vram = freeVramMiB();
  if (vram !== null && vram < RIG_MIN_VRAM_MIB) throw new Error(`only ${vram} MiB VRAM free (< ${RIG_MIN_VRAM_MIB}); not starting a second ARK next to Jon's`);
  const ram = freeRamGiB();
  if (ram < RIG_MIN_RAM_GIB) throw new Error(`only ${ram.toFixed(1)} GiB RAM free (< ${RIG_MIN_RAM_GIB}); not starting the rig`);
  say(`guards ok: VRAM free ${vram ?? "?"} MiB, RAM free ${ram.toFixed(1)} GiB, Jon's ARK pids [${jonPids().join(", ")}] untouched`);
  const started = openarkJson<{ pid: number; args: string[] }>(["launch", "--tiny", ...(desktop ? ["--desktop", desktop] : []), ...extraLaunchArgs]);
  writeFileSync(STATE, JSON.stringify({ pid: started.pid, startedAt: new Date().toISOString() } satisfies RigState));
  say(`launched rig ARK pid ${started.pid}: ${started.args.join(" ")}`);
  if (!waitForMenu) return started.pid;
  const ev = openarkJson<{ matched?: { kind: string; value?: string }; stopped: string }>(
    ["game", "events", "--until", "screen:main_menu", "--pid", String(started.pid), "--timeout", String(timeoutS)],
  );
  if (!ev.matched) throw new Error(`rig ARK never reached the main menu (${ev.stopped})`);
  say(`main menu (pid ${started.pid})`);
  return started.pid;
}

/** Close the rig's ARK: the game's own `exit` console command, then terminate after 20 s. Only its pid. */
export function down(): void {
  const pid = rigPid();
  if (!pid) return say("rig ARK not running");
  try {
    openark(["game", "console", "exit", "--pid", String(pid), "--timeout", "5"], [0, 1]);
  } catch {}
  openark(["stop", "--pid", String(pid), "--timeout", "20", "--force"]);
  say(`rig ARK pid ${pid} closed`);
}

export function rigLog(): string {
  return join(rigWin64, "ark-render.log");
}

async function main(argv: string[]): Promise<number> {
  const [verb, ...rest] = argv;
  switch (verb) {
    case "prepare":
      prepare(rest.includes("--refresh"));
      return 0;
    case "install": {
      const release = lock("rig install");
      try {
        install();
      } finally {
        release();
      }
      return 0;
    }
    case "up": {
      const release = lock("rig up");
      try {
        console.log(up());
      } finally {
        release();
      }
      return 0;
    }
    case "down":
      down();
      return 0;
    case "openark": {
      const { cmd, env } = openarkArgs(rest);
      const p = Bun.spawnSync(cmd, { env: { ...process.env, ...env }, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
      return p.exitCode ?? 1;
    }
    case "status": {
      const st = readState();
      console.log(JSON.stringify({ rig: rigDir, ready: existsSync(join(rigWin64, "ShooterGame.exe")), pid: rigPid(), last: st, jon: jonPids() }, null, 2));
      return 0;
    }
    default:
      console.error("usage: bun tools/accept/rig.ts prepare [--refresh] | install | up | down | openark <args...> | status");
      return 2;
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

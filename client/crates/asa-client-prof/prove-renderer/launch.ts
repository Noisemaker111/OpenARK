// prove-renderer launch helpers: isolated install clone, hidden-window ops, screenshots (Stage U2.4 untangle).
import {
  copyFileSync, existsSync, linkSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync,
  statSync, symlinkSync, writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { crc32, deflateSync } from "node:zlib";
import { dlopen, FFIType, ptr, toArrayBuffer } from "bun:ffi";
import { DEFAULT_HIDDEN_DESKTOP, enumDesktopWindows, spawnHidden } from "../../../../asa-render/lib/hidden-launch";
import { Failure } from "../../../../asa-render/lib/run";
import { DEFAULT_CLIENT_DIR } from "../../../../asa-render/client-seed/launch-mp-thin";

/** Facade entrypoint path (spawns must target it, not this module). */
const PROVE_RENDERER_FACADE_PATH = path.join(path.dirname(import.meta.path), "..", "prove-renderer.ts");

export function cloneInstall(output: string): string {
  const game = path.join(output, "game");
  const fromGame = path.join(DEFAULT_CLIENT_DIR, "ShooterGame");
  const toGame = path.join(game, "ShooterGame");
  const relative = path.join("Binaries", "Win64");
  const win64 = path.join(toGame, relative);
  mkdirSync(win64, { recursive: true });
  symlinkSync(path.join(DEFAULT_CLIENT_DIR, "Engine"), path.join(game, "Engine"), "junction");
  for (const dir of ["Content", "Plugins"]) {
    symlinkSync(path.join(fromGame, dir), path.join(toGame, dir), "junction");
  }
  const from = path.join(fromGame, relative);
  for (const file of readdirSync(from, { withFileTypes: true })) {
    if (file.name === "ShooterGame" || file.name === "BattlEye" || /^(version\.dll|asa[-_])/i.test(file.name)) continue;
    const target = path.join(win64, file.name);
    if (file.isDirectory()) symlinkSync(path.join(from, file.name), target, "junction");
    else if (/\.(dll|exe|txt)$/i.test(file.name)) linkSync(path.join(from, file.name), target);
  }
  const config = path.join(toGame, "Saved", "Config", "Windows");
  mkdirSync(config, { recursive: true });
  for (const ini of ["Engine.ini", "Game.ini", "GameUserSettings.ini", "Input.ini"]) {
    copyFileSync(path.join(fromGame, "Saved", "Config", "Windows", ini), path.join(config, ini));
  }
  return win64;
}

/** Files that make a cached `AsaBenchRenderer` save a usable beach-spawn seed (ASA SQLite `.ark` holds world + local survivor). */
export const BENCH_SAVE_SEED_FILES = ["TheIsland_WP.ark"] as const;

/** Default cache dir for the harvested beach seed save (`OPENARK_BENCH_SAVE_DIR` overrides). */
export const DEFAULT_BENCH_SAVE_CACHE_DIR = path.join(
  homedir(), ".cache", "openark", "bench-save-AsaBenchRenderer",
);

/** Resolve the bench-save cache dir: `OPENARK_BENCH_SAVE_DIR` wins, else the `~/.cache` default. */
export function resolveBenchSaveCacheDir(
  env: Record<string, string | undefined> = process.env,
): string {
  const override = env.OPENARK_BENCH_SAVE_DIR?.trim();
  return override ? path.resolve(override) : DEFAULT_BENCH_SAVE_CACHE_DIR;
}

/** `<gameDir>/ShooterGame/Saved/AsaBenchRendererLocal/TheIsland_WP` under an isolated install root (verified live UE 5.8.3 ASA `-AltSaveDirectoryName=AsaBenchRenderer` path). */
export function benchSaveDir(gameDir: string): string {
  return path.join(gameDir, "ShooterGame", "Saved", "AsaBenchRendererLocal", "TheIsland_WP");
}

function hasNonEmptyFile(dir: string, name: string): boolean {
  try {
    const file = path.join(dir, name);
    return existsSync(file) && statSync(file).isFile() && statSync(file).size > 0;
  } catch {
    return false;
  }
}

/** True when `dir` holds both non-empty seed files. */
export function hasBenchSaveSeed(dir: string): boolean {
  return BENCH_SAVE_SEED_FILES.every((name) => hasNonEmptyFile(dir, name));
}

function copyDirFiles(srcDir: string, dstDir: string): void {
  mkdirSync(dstDir, { recursive: true });
  for (const entry of readdirSync(srcDir, { withFileTypes: true })) {
    const src = path.join(srcDir, entry.name);
    const dst = path.join(dstDir, entry.name);
    if (entry.isDirectory()) copyDirFiles(src, dst);
    else if (entry.isFile()) copyFileSync(src, dst);
  }
}

/**
 * Seed the isolated install from the cached beach save: when `cacheDir`
 * holds both seed files, copy everything into the game's
 * `SavedArksLocal/AsaBenchRenderer/` so ASA boots straight into the spawned
 * survivor (skipping character creation + wake-up). Returns whether seeded.
 */
export function seedBenchSave(gameDir: string, cacheDir: string): boolean {
  if (!hasBenchSaveSeed(cacheDir)) return false;
  copyDirFiles(cacheDir, benchSaveDir(gameDir));
  return true;
}

/**
 * Harvest a fresh beach save into `cacheDir` (atomically, via temp+rename in
 * the same directory) once the live save holds both non-empty seed files.
 * Returns whether harvested.
 */
export function harvestBenchSave(gameDir: string, cacheDir: string): boolean {
  const srcDir = benchSaveDir(gameDir);
  if (!hasBenchSaveSeed(srcDir)) return false;
  mkdirSync(cacheDir, { recursive: true });
  for (const name of BENCH_SAVE_SEED_FILES) {
    const tmp = path.join(cacheDir, `.${name}.harvest-${process.pid}.tmp`);
    try {
      copyFileSync(path.join(srcDir, name), tmp);
      renameSync(tmp, path.join(cacheDir, name));
    } catch {
      rmSync(tmp, { force: true });
      throw new Failure(`failed to harvest bench save ${name} into ${cacheDir}`);
    }
  }
  return true;
}

let cachedUser32: ReturnType<typeof loadUser32> | undefined;
function loadUser32() {
  return dlopen("user32.dll", {
    GetClientRect: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.i32 },
    PostMessageW: { args: [FFIType.u64, FFIType.u32, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
    PrintWindow: { args: [FFIType.u64, FFIType.u64, FFIType.u32], returns: FFIType.i32 },
  });
}
export function getUser32() {
  return (cachedUser32 ??= loadUser32());
}

export function hiddenClientWindow(pid: number): bigint | undefined {
  const visible = enumDesktopWindows("Default").filter((win) => win.pid === pid);
  if (visible.length) throw new Failure(`${visible.length} client windows on Default`);
  return enumDesktopWindows(DEFAULT_HIDDEN_DESKTOP)
    .find((win) => win.pid === pid && win.visible && /^ark:/i.test(win.title))?.hwnd;
}

export function click(window: bigint, x: number, y: number) {
  const user32 = getUser32();
  const rect = new Int32Array(4);
  if (!user32.symbols.GetClientRect(window, ptr(rect))) throw new Failure("GetClientRect failed");
  const pos = BigInt((Math.round(rect[3]! * y) << 16) | Math.round(rect[2]! * x));
  user32.symbols.PostMessageW(window, 0x0006, 1n, 0n);
  user32.symbols.PostMessageW(window, 0x0200, 0n, pos);
  user32.symbols.PostMessageW(window, 0x0201, 1n, pos);
  user32.symbols.PostMessageW(window, 0x0202, 0n, pos);
}

export type ScreenshotCapture = { width: number; height: number; pixels: Uint8Array };

/** Fast PrintWindow pixel grab only (no row conversion / PNG encode) so back-to-back
 * same-moment captures stay within a few ms of each other. */
export function captureScreenshotPixels(window: bigint): ScreenshotCapture {
  const user32 = getUser32();
  const rect = new Int32Array(4);
  if (!user32.symbols.GetClientRect(window, ptr(rect))) throw new Failure("GetClientRect failed");
  const width = rect[2]!;
  const height = rect[3]!;
  if (width <= 0 || height <= 0) throw new Failure("ASA window has no drawable area");
  const gdi = dlopen("gdi32.dll", {
    CreateCompatibleDC: { args: [FFIType.u64], returns: FFIType.u64 },
    CreateDIBSection: { args: [FFIType.u64, FFIType.ptr, FFIType.u32, FFIType.ptr, FFIType.u64, FFIType.u32], returns: FFIType.u64 },
    SelectObject: { args: [FFIType.u64, FFIType.u64], returns: FFIType.u64 },
    DeleteObject: { args: [FFIType.u64], returns: FFIType.i32 },
    DeleteDC: { args: [FFIType.u64], returns: FFIType.i32 },
  });
  const dc = gdi.symbols.CreateCompatibleDC(0n);
  const info = Buffer.alloc(40);
  info.writeUInt32LE(40);
  info.writeInt32LE(width, 4);
  info.writeInt32LE(-height, 8);
  info.writeUInt16LE(1, 12);
  info.writeUInt16LE(32, 14);
  const address = new BigUint64Array(1);
  const dib = gdi.symbols.CreateDIBSection(dc, ptr(info), 0, ptr(address), 0n, 0);
  const previous = gdi.symbols.SelectObject(dc, dib);
  try {
    if (!dc || !dib || !previous || !user32.symbols.PrintWindow(window, dc, 3)) throw new Failure("PrintWindow failed");
    // Copy out before the DIB is released in `finally`.
    const pixels = new Uint8Array(toArrayBuffer(Number(address[0]!), 0, width * height * 4)).slice();
    return { width, height, pixels };
  } finally {
    gdi.symbols.SelectObject(dc, previous);
    gdi.symbols.DeleteObject(dib);
    gdi.symbols.DeleteDC(dc);
    gdi.close();
  }
}

export function writeScreenshotPng(capture: ScreenshotCapture, out: string) {
  const { width, height, pixels } = capture;
  {
    const stride = width * 3 + 1;
    const rows = Buffer.alloc(stride * height);
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        const src = 4 * (y * width + x);
        const dst = y * stride + 1 + 3 * x;
        rows[dst] = pixels[src + 2]!;
        rows[dst + 1] = pixels[src + 1]!;
        rows[dst + 2] = pixels[src]!;
      }
    }
    const chunk = (kind: string, data: Buffer) => {
      const type = Buffer.from(kind);
      const size = Buffer.alloc(4);
      const crc = Buffer.alloc(4);
      size.writeUInt32BE(data.length);
      crc.writeUInt32BE(crc32(Buffer.concat([type, data])));
      return Buffer.concat([size, type, data, crc]);
    };
    const hdr = Buffer.alloc(13);
    hdr.writeUInt32BE(width);
    hdr.writeUInt32BE(height, 4);
    hdr[8] = 8;
    hdr[9] = 2;
    // Level 1: ~8x faster 1080p encode, still valid lossless PNG (proof
    // screenshots are compared pixel-exact, never re-compressed downstream).
    const encoded = deflateSync(rows, { level: 1 });
    if (encoded.length < 4000) throw new Failure("hidden capture is blank");
    writeFileSync(out, Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"),
      chunk("IHDR", hdr), chunk("IDAT", encoded), chunk("IEND", Buffer.alloc(0))]));
  }
}

export function screenshot(window: bigint, out: string) {
  writeScreenshotPng(captureScreenshotPixels(window), out);
}

export type WindowCommand = "create" | "spawn" | "screenshot" | "close";

export async function windowOp(pid: number, command: WindowCommand, output?: string) {
  const proc = spawnHidden(["bun", PROVE_RENDERER_FACADE_PATH, "--window-op", String(pid), command, ...(output ? [output] : [])], {
    consoleApp: true, hidden: true, offscreenFallback: false,
  });
  try {
    if (await proc.exited !== 0) throw new Failure(`hidden ${command} failed`);
  } finally {
    proc.dispose();
  }
}
/** `--inspect-layout` diagnostic: dump world/level/actor layout offsets for a hidden client pid. */
export function inspectLayout(): void {
  const pid = Number(process.argv[3]);
  if (!hiddenClientWindow(pid)) throw new Failure("expected the isolated hidden ASA client");
  const init = JSON.parse(readFileSync(process.argv[4]!, "utf8").split("\n")[0]!) as { exe_base: string };
  const win = dlopen("kernel32.dll", {
    OpenProcess: { args: [FFIType.u32, FFIType.i32, FFIType.u32], returns: FFIType.u64 },
    ReadProcessMemory: { args: [FFIType.u64, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
    CloseHandle: { args: [FFIType.u64], returns: FFIType.i32 },
  });
  const handle = win.symbols.OpenProcess(0x10, 0, pid);
  if (!handle) throw new Failure("cannot read hidden test client");
  const view = Buffer.alloc(16);
  const read = (address: bigint, size: number) =>
    win.symbols.ReadProcessMemory(handle, address, ptr(view), BigInt(size), 0n) ? view : undefined;
  const pointer = (address: bigint) => read(address, 8)?.readBigUInt64LE() ?? 0n;
  const array = (address: bigint) => {
    const v = read(address, 16);
    if (!v) return;
    const data = v.readBigUInt64LE();
    const count = v.readUInt32LE(8);
    const capacity = v.readUInt32LE(12);
    if (data >= 0x10000n && count > 0 && count <= capacity && capacity < 1_000_000) return { data, count };
  };
  try {
    const base = BigInt(init.exe_base);
    const engine = pointer(base + 0x0DEF5260n);
    const contexts = array(engine + 0x12c0n);
    if (!contexts) throw new Failure("no world contexts");
    for (let i = 0; i < contexts.count; i++) {
      const context = pointer(contexts.data + BigInt(i * 8));
      if (read(context, 1)?.[0] !== 1) continue;
      const world = pointer(context + 0x2c0n);
      const level = pointer(world + 0x300n);
      console.log({ world, level, owner: pointer(level + 0x1a8n) });
      for (let off = 0x180; off <= 0x600; off += 8) {
        const header = array(world + BigInt(off));
        if (!header) continue;
        const first = pointer(header.data);
        if (first === level || pointer(first + 0x1a8n) === world) {
          console.log({ levelsOffset: off.toString(16), count: header.count });
        }
      }
      for (let off = 0x50; off <= 0x180; off += 8) {
        const header = array(level + BigInt(off));
        if (!header) continue;
        const actors = [];
        for (let a = 0; a < Math.min(header.count, 32); a++) {
          const actor = pointer(header.data + BigInt(a * 8));
          const actorVtable = pointer(actor);
          if (actorVtable > base && actorVtable < base + 0x0EE81000n) actors.push(actor);
        }
        if (actors.length) console.log({ actorOffset: off.toString(16), count: header.count,
          objects: actors.length, rootsAt3a8: actors.filter(a => {
            const vtable = pointer(pointer(a + 0x3a8n));
            return vtable > base && vtable < base + 0x0EE81000n;
          }).length });
      }
    }
  } finally {
    win.symbols.CloseHandle(handle);
    win.close();
  }
}

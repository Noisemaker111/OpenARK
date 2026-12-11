// Hidden TheIsland_WP renderer ingress A/B proof on an isolated ASA install.
import {
  copyFileSync, existsSync, linkSync, mkdirSync, mkdtempSync, readdirSync,
  readFileSync, rmSync, symlinkSync, watch, writeFileSync,
} from "node:fs";
import path from "node:path";
import { crc32, deflateSync } from "node:zlib";
import { dlopen, FFIType, ptr, toArrayBuffer } from "bun:ffi";
import { DEFAULT_HIDDEN_DESKTOP, enumDesktopWindows, spawnHidden, type HiddenProcess } from "../../../lib/hidden-launch";
import { Failure, main, need, step, verify, waitFor } from "../../../lib/run";
import { isInWorldWindow } from "../../../tools/grind";
import {
  DEFAULT_CACHE_DIR, DEFAULT_CLIENT_DIR, DEFAULT_CLIENT_LOADER_DLL, DEFAULT_ORIGIN_SCRIPT,
  DEFAULT_PAK99_UCAS, DEFAULT_PAK99_UTOC, DEFAULT_PROF_DLL, DEFAULT_STREAM_EXE, REPO_ROOT,
} from "../../../client-seed/launch-mp-thin";

type Window = Parameters<typeof isInWorldWindow>[0] & {
  event: "window";
  rust_renderer?: {
    stage: string;
    reason?: string;
    enabled: boolean;
    stock_present?: boolean;
    render_frame?: number;
    render_ms?: number | null;
    discovery_frames?: number;
    published_unix_us?: number;
    cutover?: {
      desired: boolean;
      bound: boolean;
      active_mode: number;
      cutover_frames: number;
      skip_cleanup_acks: number;
      fallback_events: number;
      last_fallback_reason: number;
      resize_epoch: number;
      slate_draws: number;
      direct_swapchain_share: boolean;
      gpu_ms: number;
      cull_ms: number;
      submit_ms: number;
      total_presents: number;
      stock_bypasses: number;
      last_error: string | null;
    };
  };
};

type ParityLintDiagnostic = {
  code: string;
  slug: string;
  severity: "Error" | "Warning";
  pillar: string;
  impact_score: number;
  title: string;
};

type ParityLintResult = {
  capture_id: string;
  map_name: string;
  engine_version: string;
  frame_index: number;
  error_count: number;
  warning_count: number;
  diagnostics: ParityLintDiagnostic[];
  pillar_summary: Array<{
    pillar: string;
    errors: number;
    warnings: number;
    status: string;
  }>;
  pixel_diff?: {
    width: number;
    height: number;
    failing_tile_count: number;
    whole_frame: {
      delta_e_mean: number;
      delta_e_p95: number;
      delta_e_max: number;
      ssim: number;
      luma_hist_jsd: number;
      chroma_hist_jsd: number;
      hf_ratio: number;
      luma_mean_delta: number;
      highlight_clip_delta_pct: number;
    };
  };
};

export type ParityLintOptions = {
  nativePngPath?: string;
  vulkanPngPath?: string;
  baselinePngPath?: string;
};

export type ParityLintSummary = {
  auditPath: string;
  lintReportPath?: string;
  nativePngPath?: string;
  vulkanPngPath?: string;
  baselinePngPath?: string;
  exitCode?: number;
  strictFailed: boolean;
  missing?: boolean;
  error?: string;
  errorCount?: number;
  warningCount?: number;
  errorCodes?: string[];
  warningCodes?: string[];
  pillarSummary?: ParityLintResult["pillar_summary"];
  pixelDiff?: ParityLintResult["pixel_diff"];
};

const MIN_STEADY_CUTOVER_FRAMES = 20;

export function isCutoverTransitionWindow(rec: Window): boolean {
  return rec.rust_renderer?.stage === "cutover_active"
    && (rec.rust_renderer.cutover?.cutover_frames ?? 0) > 0
    && (rec.rust_renderer.cutover?.skip_cleanup_acks ?? 0) > 0;
}

export function isSteadyCutoverWindow(rec: Window): boolean {
  return isCutoverTransitionWindow(rec)
    && (rec.rust_renderer?.cutover?.cutover_frames ?? 0) >= MIN_STEADY_CUTOVER_FRAMES
    && (rec.rust_renderer?.cutover?.gpu_ms ?? 0) > 0;
}

function resolveRenderLintCommand(): string[] {
  const candidates = [
    path.join(REPO_ROOT, "target", "release", "ark-render-lint.exe"),
    path.join(REPO_ROOT, "target", "debug", "ark-render-lint.exe"),
    path.join(REPO_ROOT, "target", "release", "ark-render-lint"),
    path.join(REPO_ROOT, "target", "debug", "ark-render-lint"),
  ];
  for (const bin of candidates) {
    if (existsSync(bin)) return [bin];
  }
  return ["cargo", "run", "--quiet", "-p", "ark-render-lint", "--"];
}

export function buildParityLintArgs(
  auditPath: string,
  options: ParityLintOptions & { json?: boolean } = {},
): string[] {
  const args = ["check", auditPath, "--strict"];
  if (options.nativePngPath && options.vulkanPngPath) {
    args.push("--native-png", options.nativePngPath, "--vulkan-png", options.vulkanPngPath);
    if (options.baselinePngPath) {
      args.push("--baseline-png", options.baselinePngPath);
    }
  }
  if (options.json) {
    args.push("--json");
  }
  return args;
}

export function assertParityLintPassed(summary: ParityLintSummary, allowLintFail: boolean): void {
  const failed =
    summary.strictFailed
    || summary.missing === true
    || summary.error !== undefined
    || (summary.errorCount ?? 0) > 0;
  if (!failed) return;

  const codes = (summary.errorCodes ?? []).join(", ");
  const reason = summary.missing
    ? `parity-audit.json missing at ${summary.auditPath}${codes ? ` (codes=[${codes}])` : ""}`
    : summary.error
      ? `ark-render-lint failed: ${summary.error}`
      : `ark-render-lint --strict failed with ${summary.errorCount ?? "unknown"} error(s): [${codes}]`;

  if (allowLintFail) {
    console.warn(`WARNING (--allow-lint-fail diagnostic override): ${reason}`);
    return;
  }
  throw new Failure(reason);
}

function runParityLint(
  auditPath: string,
  outputDir: string,
  options: ParityLintOptions = {},
): ParityLintSummary {
  const auditMissing = !existsSync(auditPath);
  const nativePngPath = options.nativePngPath && existsSync(options.nativePngPath)
    ? options.nativePngPath
    : undefined;
  const vulkanPngPath = options.vulkanPngPath && existsSync(options.vulkanPngPath)
    ? options.vulkanPngPath
    : undefined;
  const baselinePngPath = options.baselinePngPath && existsSync(options.baselinePngPath)
    ? options.baselinePngPath
    : undefined;
  const hasPngPair = nativePngPath !== undefined && vulkanPngPath !== undefined;

  if (auditMissing) {
    console.warn(`ark-render-lint: parity audit file not emitted at ${auditPath}`);
    if (!hasPngPair) {
      return {
        auditPath,
        missing: true,
        strictFailed: true,
        errorCount: 1,
        errorCodes: ["E009"],
      };
    }
  }

  const cmd = resolveRenderLintCommand();
  const lintOpts: ParityLintOptions = hasPngPair
    ? { nativePngPath, vulkanPngPath, baselinePngPath }
    : {};
  const jsonRes = Bun.spawnSync([...cmd, ...buildParityLintArgs(auditPath, { ...lintOpts, json: true })], {
    cwd: REPO_ROOT,
    stdout: "pipe",
    stderr: "pipe",
  });
  if (jsonRes.exitCode !== 0 && jsonRes.exitCode !== 1) {
    const errText = jsonRes.stderr.toString().trim() || `exit ${jsonRes.exitCode}`;
    console.warn(`ark-render-lint --strict --json failed: ${errText}`);
    return {
      auditPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      exitCode: jsonRes.exitCode,
      missing: auditMissing || undefined,
      strictFailed: true,
      error: errText,
    };
  }
  const rawJson = jsonRes.stdout.toString().trim();
  let parsed: ParityLintResult | undefined;
  try {
    parsed = JSON.parse(rawJson) as ParityLintResult;
  } catch (err) {
    const msg = `failed to parse ark-render-lint JSON output: ${String(err)}`;
    console.warn(msg);
    return {
      auditPath,
      nativePngPath,
      vulkanPngPath,
      baselinePngPath,
      exitCode: jsonRes.exitCode,
      missing: auditMissing || undefined,
      strictFailed: true,
      error: msg,
    };
  }
  const lintReportPath = path.join(outputDir, "parity-lint.json");
  writeFileSync(lintReportPath, JSON.stringify(parsed, null, 2));

  // Print grouped rustc-style E001-E010 diagnostics + 8x8 pixel diff + pillar summary.
  const humanRes = Bun.spawnSync([...cmd, ...buildParityLintArgs(auditPath, { ...lintOpts, json: false })], {
    cwd: REPO_ROOT,
    stdout: "pipe",
    stderr: "pipe",
  });
  const humanText = humanRes.stdout.toString();
  if (humanText.trim().length > 0) {
    console.log(humanText.trimEnd());
  }

  const strictFailed = auditMissing || jsonRes.exitCode !== 0 || parsed.error_count > 0;
  return {
    auditPath,
    lintReportPath,
    nativePngPath,
    vulkanPngPath,
    baselinePngPath,
    exitCode: jsonRes.exitCode,
    strictFailed,
    missing: auditMissing || undefined,
    errorCount: parsed.error_count,
    warningCount: parsed.warning_count,
    errorCodes: parsed.diagnostics.filter((d) => d.severity === "Error").map((d) => d.code),
    warningCodes: parsed.diagnostics.filter((d) => d.severity === "Warning").map((d) => d.code),
    pillarSummary: parsed.pillar_summary,
    pixelDiff: parsed.pixel_diff,
  };
}

function cloneInstall(output: string): string {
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

const user32 = dlopen("user32.dll", {
  GetClientRect: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.i32 },
  PostMessageW: { args: [FFIType.u64, FFIType.u32, FFIType.u64, FFIType.u64], returns: FFIType.i32 },
  PrintWindow: { args: [FFIType.u64, FFIType.u64, FFIType.u32], returns: FFIType.i32 },
});

function hiddenClientWindow(pid: number): bigint | undefined {
  const visible = enumDesktopWindows("Default").filter((win) => win.pid === pid);
  if (visible.length) throw new Failure(`${visible.length} client windows on Default`);
  return enumDesktopWindows(DEFAULT_HIDDEN_DESKTOP)
    .find((win) => win.pid === pid && win.visible && /^ark:/i.test(win.title))?.hwnd;
}

function click(window: bigint, x: number, y: number) {
  const rect = new Int32Array(4);
  if (!user32.symbols.GetClientRect(window, ptr(rect))) throw new Failure("GetClientRect failed");
  const pos = BigInt((Math.round(rect[3]! * y) << 16) | Math.round(rect[2]! * x));
  user32.symbols.PostMessageW(window, 0x0006, 1n, 0n);
  user32.symbols.PostMessageW(window, 0x0200, 0n, pos);
  user32.symbols.PostMessageW(window, 0x0201, 1n, pos);
  user32.symbols.PostMessageW(window, 0x0202, 0n, pos);
}

function screenshot(window: bigint, out: string) {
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
    const pixels = new Uint8Array(toArrayBuffer(Number(address[0]!), 0, width * height * 4));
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
    const encoded = deflateSync(rows);
    if (encoded.length < 4000) throw new Failure("hidden capture is blank");
    writeFileSync(out, Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"),
      chunk("IHDR", hdr), chunk("IDAT", encoded), chunk("IEND", Buffer.alloc(0))]));
  } finally {
    gdi.symbols.SelectObject(dc, previous);
    gdi.symbols.DeleteObject(dib);
    gdi.symbols.DeleteDC(dc);
    gdi.close();
  }
}

type WindowCommand = "create" | "spawn" | "screenshot" | "close";

async function windowOp(pid: number, command: WindowCommand, output?: string) {
  const proc = spawnHidden(["bun", import.meta.path, "--window-op", String(pid), command, ...(output ? [output] : [])], {
    consoleApp: true, hidden: true, offscreenFallback: false,
  });
  try {
    if (await proc.exited !== 0) throw new Failure(`hidden ${command} failed`);
  } finally {
    proc.dispose();
  }
}

if (import.meta.main && process.argv[2] === "--close-run") {
  await windowOp(Number(process.argv[3]), "close");
} else if (import.meta.main && process.argv[2] === "--inspect-layout") {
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
} else if (import.meta.main && process.argv[2] === "--window-op") {
  const hwnd = hiddenClientWindow(Number(process.argv[3]));
  if (!hwnd) throw new Failure("no hidden ASA window");
  switch (process.argv[4] as WindowCommand) {
    case "create": click(hwnd, 0.87, 0.89); break;
    case "spawn": click(hwnd, 0.87, 0.9); break;
    case "screenshot": screenshot(hwnd, process.argv[5]!); break;
    case "close": user32.symbols.PostMessageW(hwnd, 0x0010, 0n, 0n); break;
    default: throw new Failure("unknown window command");
  }
} else if (import.meta.main) await main("renderer-phase2", async () => {
  const onlyPlan = process.argv.includes("--plan");
  const smoke = process.argv.includes("--smoke");
  const allowLintFail = process.argv.includes("--allow-lint-fail");
  const baselineFlagIdx = process.argv.indexOf("--baseline-png");
  const baselinePngPath = baselineFlagIdx >= 0
    ? process.argv[baselineFlagIdx + 1]
    : process.env.ASA_RENDERER_BASELINE_PNG;
  const cutoverMode = process.argv.includes("--cutover") || process.env.ASA_RUST_RENDERER_CUTOVER === "1";
  const offWindows = smoke ? 1 : 3;
  const onWindows = smoke ? 1 : (cutoverMode ? 4 : 3);
  const hostDll = path.join(REPO_ROOT, "crates/ark-renderer-host/target/release/ark_renderer_host.dll");
  for (const file of [hostDll, DEFAULT_CLIENT_LOADER_DLL, DEFAULT_PROF_DLL]) {
    await need(`built ${path.basename(file)}`, () => existsSync(file));
  }
  await need("no existing ArkAscended.exe", () => {
    const res = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq ArkAscended.exe", "/NH"]);
    return res.exitCode === 0 && !res.stdout.toString().includes("ArkAscended.exe");
  });
  const parent = path.join(REPO_ROOT, ".runs", "renderer");
  mkdirSync(parent, { recursive: true });
  const output = mkdtempSync(path.join(parent, "island-"));
  const win64 = await step("prepare isolated game tree", () => cloneInstall(output));
  console.log(output);
  if (onlyPlan) {
    await verify("isolated executable exists and loader is absent", () =>
      existsSync(path.join(win64, "ArkAscended.exe")) && !existsSync(path.join(win64, "VERSION.dll")));
    return;
  }

  const artifact = path.join(win64, "VERSION.dll");
  const payload = path.join(win64, "asa_client_payload.dll");
  const sidecar = path.join(output, "asa_opt_override.env");
  const telemetry = path.join(output, "asa_client_prof.jsonl");
  const parityAuditPath = path.join(output, "parity-audit.json");
  const args = [path.join(win64, "ArkAscended.exe"), "TheIsland_WP?AltSaveDirectoryName=AsaBenchRenderer",
    "-NoBattlEye", "-NOSPLASH", "-unattended", "-Windowed", "-ResX=1920", "-ResY=1080",
    "-AltSaveDirectoryName=AsaBenchRenderer", "-NoHangDetection"];
  const env: Record<string, string> = {
    ASA_RUST_RENDERER: "1", ASA_RENDERER_HOST_PATH: hostDll, ASA_OPT_OVERRIDE_FILE: sidecar,
    ASA_RENDERER_FRAME_DIR: output, ASA_RENDERER_RETAIN_MESH_CPU: "1",
    ARK_PARITY_AUDIT_OUT: parityAuditPath,
    ASA_PROF_OUT: telemetry, ASA_PROF_RUN: cutoverMode ? "renderer_phase2e_cutover" : "renderer_phase2",
    ASA_CLIENT_HOOKS: "1", ASA_CLIENT_DLSS: "1", ASA_GPU_PROF: "1", ASA_ALL_OPTS: "1",
    ...(cutoverMode ? { ASA_RUST_RENDERER_CUTOVER: "1" } : {}),
    ...(process.env.ASA_SLATE_BLEND_MODE ? { ASA_SLATE_BLEND_MODE: process.env.ASA_SLATE_BLEND_MODE } : {}),
    ...(process.env.ASA_RENDERER_DUMP_SCENE ? { ASA_RENDERER_DUMP_SCENE: process.env.ASA_RENDERER_DUMP_SCENE } : {}),
  };
  const processes: HiddenProcess[] = [];
  const launch = (argv: string[], log: string, options: Parameters<typeof spawnHidden>[1] = {}) => {
    const proc = spawnHidden(argv, {
      ...options, logFile: path.join(output, log), hidden: true, offscreenFallback: false,
    });
    processes.push(proc);
    if (proc.mode !== "hidden-desktop") throw new Failure(`expected hidden desktop, got ${proc.mode}`);
    return proc;
  };
  let client: HiddenProcess | undefined;
  let forcedExit = false;
  let completed = false;
  let parityLintRan = false;
  try {
    if (!existsSync(DEFAULT_PAK99_UCAS)) {
      await step("start isolated loopback streaming ports", async () => {
        const originPort = 18089;
        const proxyPort = 18088;
        const originUrl = `http://127.0.0.1:${originPort}`;
        const proxyUrl = `http://127.0.0.1:${proxyPort}`;
        const origin = launch(["bun", DEFAULT_ORIGIN_SCRIPT, "--host", "127.0.0.1", "--port",
          String(originPort), "--pak99-utoc", DEFAULT_PAK99_UTOC], "origin.log", { consoleApp: true });
        await waitFor({ http: `${originUrl}/health`, pid: origin.pid, stall: 30 });
        const health = await (await fetch(`${originUrl}/health`)).json() as { containers: Array<{ name: string; virtualUcasSize: number }> };
        const pak = health.containers.find((info) => info.name === "pakchunk99-Windows");
        if (!pak?.virtualUcasSize) throw new Failure("origin did not advertise pakchunk99 size");
        const proxy = launch([DEFAULT_STREAM_EXE, "proxy", "--utoc", DEFAULT_PAK99_UTOC, "--origin",
          originUrl, "--cache-dir", DEFAULT_CACHE_DIR, "--cache-mb", "3072", "--ram-mb", "128",
          "--bind", `127.0.0.1:${proxyPort}`, "--force-origin"], "proxy.log", { consoleApp: true });
        await waitFor({ http: `${proxyUrl}/health`, pid: proxy.pid, stall: 30 });
        Object.assign(env, {
          ASA_VIRTUAL_UCAS_URL: `${proxyUrl}/ucas/pakchunk99-Windows`,
          ASA_VIRTUAL_UCAS_FILE: "pakchunk99-Windows.ucas",
          ASA_VIRTUAL_UCAS_CACHE_DIR: DEFAULT_CACHE_DIR,
          ASA_VIRTUAL_UCAS_UTOC_PATH: DEFAULT_PAK99_UTOC,
          ASA_VIRTUAL_UCAS_SIZE: String(pak.virtualUcasSize),
        });
      });
    }
    copyFileSync(DEFAULT_CLIENT_LOADER_DLL, artifact);
    copyFileSync(DEFAULT_PROF_DLL, payload);
    writeFileSync(sidecar, cutoverMode ? "ASA_RUST_RENDERER=0\nASA_RUST_RENDERER_CUTOVER=0\n" : "ASA_RUST_RENDERER=0\n");
    writeFileSync(telemetry, "");
    client = launch(args, "client.log", { cwd: win64, env });
    const active = client;
    console.log(`ArkAscended.exe PID ${active.pid} on ${active.desktopName}`);
    const pending = new Set<() => void>();
    let rescan = false;
    let signaledUnixMs = Date.now();
    const watcher = watch(telemetry, () => {
      signaledUnixMs = Date.now();
      rescan = true;
      for (const notify of pending) notify();
    });
    const stop = AbortSignal.timeout(240_000);
    stop.addEventListener("abort", () => { for (const notify of pending) notify(); });
    void active.exited.then(() => { for (const notify of pending) notify(); });
    let read = 0;
    let windowChecks = 0;
    let count = 0;
    let off = 0;
    let on = 0;
    let missed = 0;
    const watcherLatencyMs: number[] = [];
    const matched: Window[] = [];
    try {
      while (!stop.aborted && active.isAlive()) {
        const log = readFileSync(telemetry, "utf8");
        const lastComplete = log.lastIndexOf("\n") + 1;
        for (const line of log.slice(read, lastComplete).trim().split("\n").filter(Boolean)) {
          const rec = JSON.parse(line) as Window;
          if (rec.rust_renderer?.stage === "rejected") throw new Failure(rec.rust_renderer.reason ?? "renderer rejected");
          if (rec.event !== "window") continue;
          const published = rec.rust_renderer?.published_unix_us;
          if (published !== undefined) {
            const latency = signaledUnixMs - published / 1000;
            if (latency >= -1) watcherLatencyMs.push(Math.max(0, latency));
          }
          const hwnd = hiddenClientWindow(active.pid);
          windowChecks++;
          const cutoverTransition = cutoverMode && isCutoverTransitionWindow(rec);
          const cutoverActive = cutoverMode && isSteadyCutoverWindow(rec);
          const inWorld = isInWorldWindow(rec) || (off >= offWindows && cutoverTransition);
          console.log(JSON.stringify({
            window: rec.win, fps: rec.mean_fps, gpuMs: rec.gpu_ms,
            vramMiB: rec.vram_local_mb, world: inWorld, renderer: rec.rust_renderer,
          }));
          if (!inWorld) {
            if (hwnd && rec.frames >= 10 && ++count % 2 === 0) await windowOp(active.pid, count % 4 === 0 ? "spawn" : "create");
            continue;
          }
          if (off < offWindows && rec.rust_renderer?.stage === "hot_toggle_off") {
            matched.push(rec);
            if (++off === offWindows) {
              await windowOp(active.pid, "screenshot", path.join(output, "renderer-off.png"));
              writeFileSync(
                sidecar,
                cutoverMode ? "ASA_RUST_RENDERER=1\nASA_RUST_RENDERER_CUTOVER=1\n" : "ASA_RUST_RENDERER=1\n",
              );
            }
          }
          if (cutoverTransition && !cutoverActive) {
            // Transition window (e.g. cutover_frames=1, gpu_ms=0 still presenting UE5):
            // wait for the first steady Vulkan cutover window before screenshotting.
            missed = 0;
          } else if ((cutoverMode && cutoverActive) || (!cutoverMode && rec.rust_renderer?.stage === "world_submitted")) {
            missed = 0;
            matched.push(rec);
            if (++on === onWindows) {
              await windowOp(
                active.pid,
                "screenshot",
                path.join(output, cutoverMode ? "renderer-cutover-on.png" : "renderer-on.png"),
              );
              writeFileSync(
                sidecar,
                cutoverMode ? "ASA_RUST_RENDERER=0\nASA_RUST_RENDERER_CUTOVER=0\n" : "ASA_RUST_RENDERER=0\n",
              );
            }
          } else if (
            rec.rust_renderer?.enabled
            && ++missed >= (cutoverMode ? ((rec.rust_renderer.discovery_frames ?? 0) > 0 ? 15 : 5) : 3)
          ) {
            throw new Failure(`playable windows without a host submission/cutover: ${JSON.stringify(rec.rust_renderer)}`);
          }
          if (rec.rust_renderer?.stage === "hot_toggle_off" && on >= onWindows) {
            const rustPngs = cutoverMode
              ? [path.join(output, "renderer-cutover-on.png")].filter((f) => existsSync(f))
              : matched.flatMap((window) => {
                  const renderer = window.rust_renderer;
                  if (!renderer?.render_ms || renderer.render_frame === undefined) return [];
                  const file = path.join(output, `renderer-rust-${renderer.render_frame}.png`);
                  return existsSync(file) ? [file] : [];
                });
            const nativePngPath = path.join(output, "renderer-off.png");
            const vulkanPngPath = cutoverMode
              ? path.join(output, "renderer-cutover-on.png")
              : (rustPngs[0] ?? path.join(output, "renderer-on.png"));
            const parityLint = runParityLint(parityAuditPath, output, {
              nativePngPath,
              vulkanPngPath,
              baselinePngPath,
            });
            parityLintRan = true;
            writeFileSync(
              path.join(output, "result.json"),
              JSON.stringify(
                { windowChecks, watcherLatencyMs, matched, rollback: rec, rustPngs, cutoverMode, allowLintFail, parityLint },
                null,
                2,
              ),
            );
            completed = true;
            if (rustPngs.length === 0) throw new Failure("the live host produced no timed Vulkan frame or PNG");
            assertParityLintPassed(parityLint, allowLintFail);
            return;
          }
        }
        read = lastComplete;
        if (!rescan && !stop.aborted && active.isAlive()) {
          await new Promise<void>((resolve) => {
            const notify = () => { pending.delete(notify); resolve(); };
            pending.add(notify);
          });
        }
        rescan = false;
      }
      throw new Failure(active.isAlive() ? "timed out waiting for TheIsland_WP A/B windows" : `client exited ${active.exitCode}`);
    } finally {
      watcher.close();
    }
  } finally {
    if (client?.isAlive()) {
      const hwnd = hiddenClientWindow(client.pid);
      if (hwnd) {
        await windowOp(client.pid, "close").catch(() => {});
        await client.waitExit(12_000).catch(() => {});
      }
      forcedExit = client.isAlive();
    }
    for (const proc of processes.reverse()) {
      if (proc.isAlive()) await proc.kill();
      proc.dispose();
    }
    rmSync(artifact, { force: true });
    rmSync(payload, { force: true });
    for (const file of readdirSync(win64)) {
      if (/^asa_client_payload\.active\.\d+\.\d+\.dll$/.test(file)) rmSync(path.join(win64, file));
    }
    if (!parityLintRan && (existsSync(parityAuditPath) || existsSync(path.join(output, "renderer-off.png")))) {
      runParityLint(parityAuditPath, output, {
        nativePngPath: path.join(output, "renderer-off.png"),
        vulkanPngPath: path.join(output, cutoverMode ? "renderer-cutover-on.png" : "renderer-on.png"),
        baselinePngPath,
      });
    }
    if (client) {
      console.log(JSON.stringify({ exitCode: client.exitCode, forcedExit, versionDllPresent: existsSync(artifact), output }));
      if (completed) {
        await verify("ArkAscended exited cleanly and test VERSION.dll was removed", () =>
          !forcedExit && client?.exitCode === 0 && !existsSync(artifact));
      }
    }
  }
});

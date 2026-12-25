#!/usr/bin/env bun
/**
 * Exact-Pose 3D Client Verification & Telemetry Capture (`blood-ark-client slice`)
 *
 * Runs `blood-ark-client slice` at a locked UE pose (`ue_x, ue_y, ue_z, eye_offset_z, yaw_deg,
 * pitch_deg, fov_deg, time_of_day`) at 1920x1080 High (`sg.*=2`) and verifies engine-level
 * 1:1 parity automatically:
 *   - `[NOT-1:1][HANDWRITTEN]` shader/adapter count (target: 0)
 *   - Real cooked UE 4.5 DXBC shader count loaded & 0 WebGPU validation errors
 *   - Startup TTFF, warm frame ms, FPS, and optional record-once `runtime-hook` GPU/cbuffer trace check
 *
 * NOTE: Do NOT use `visual-hillclimb` 2D pixel-SSIM/EdgeIoU or repeated live-game Stock screenshot
 * loops for 3D scenes (moving waves, swaying foliage, clouds, and TAA make pixel-SSIM misleading).
 * Keep `visual-hillclimb` strictly for static 2D UMG UI screens (`--ui-hillclimb`).
 *
 * Usage:
 *   bun tools/parity-capture.ts --reuse-stock <pose.json> --out-prefix <path-prefix> [--bench 30] [--max-tex 2048] [--slice-radius 28000] [--no-cache]
 *   bun tools/parity-capture.ts --pose footpaw-beach|footpaw-ocean --out-prefix <path-prefix> [--bench 30]
 *   bun tools/parity-capture.ts --ui-hillclimb --real <stock-umg.png> --blood <blood-umg.png> --out <diff.png>
 */
import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";

interface PoseManifest {
  name: string;
  ue_x: number;
  ue_y: number;
  ue_z: number;
  eye_offset_z: number;
  yaw_deg: number;
  pitch_deg: number;
  fov_deg: number;
  time_of_day: number;
  stock_fps?: number;
  stock_frame_ms?: number;
  stock_png: string;
  preset?: string;
}

const PRESET_POSES: Record<string, Omit<PoseManifest, "stock_png">> = {
  "footpaw-beach": {
    name: "footpaw-beach",
    ue_x: -113927.0,
    ue_y: 234913.0,
    ue_z: -14341.5137,
    eye_offset_z: 64.0,
    yaw_deg: -35.0,
    pitch_deg: 0.0,
    fov_deg: 90.0,
    time_of_day: 12.0,
    preset: "High (sg.*=2)",
  },
  "footpaw-ocean": {
    name: "footpaw-ocean",
    ue_x: -113927.0,
    ue_y: 234913.0,
    ue_z: -14341.5137,
    eye_offset_z: 64.0,
    yaw_deg: 12.0,
    pitch_deg: -4.0,
    fov_deg: 90.0,
    time_of_day: 12.0,
    preset: "High (sg.*=2)",
  },
};

function run(
  cmd: string,
  args: string[],
  cwd?: string,
  extraEnv?: Record<string, string>,
): { rc: number; stdout: string; stderr: string } {
  const res = spawnSync(cmd, args, {
    cwd,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    env: extraEnv ? { ...process.env, ...extraEnv } : process.env,
  });
  return {
    rc: res.status ?? 1,
    stdout: res.stdout ?? "",
    stderr: res.stderr ?? "",
  };
}

export interface GpuInputTrace {
  schema: string;
  resolution: [number, number];
  camera_pos: [number, number, number];
  render_targets: Record<string, string | number>;
  passes_ready: Record<string, boolean>;
  mi_new_island_cb4: { loaded: boolean; diff_mult: number; spec_def: number; wet_rgh: number; far_sand: number };
  mm_cheap_distant_water_cb3: { loaded: boolean; var_b: number[]; macro: number[]; tile_a: number; spec: number; rough: number };
  deferred_light: { sun_radiance_rgb: number[]; sun_dir: number[]; dir_mult: number; shadow_enabled: boolean };
  skylight: { capture_ibl_intensity: number; pp_ibl_mult: number; sh_r: number[]; sh_g: number[]; sh_b: number[] };
  atmospheric_fog: { b_visible: number; ts_haze: number; eff_fog_mult: number; eff_dist_scale: number; eff_start_km: number; sky_rad_rgb: number[] };
  eye_adaptation: { low_pct: number; high_pct: number; ae_min: number; ae_max: number; speed_up: number; speed_down: number };
  tonemap: { sat: number; contrast: number; bloom_int: number; bloom_thr: number; vignette: number; dirt: number; eff_expo: number; lut_strip_loaded: boolean; film_cm0_cd2_cm1_ch3: number[]; film_ch1_ch2: number[] };
}

export function validateGpuInputTrace(trace: GpuInputTrace): string[] {
  const issues: string[] = [];
  if (trace.schema !== "openark-gpu-inputs-v1") issues.push(`unexpected schema: ${trace.schema}`);
  for (const [k, ok] of Object.entries(trace.passes_ready ?? {})) {
    if (!ok) issues.push(`pass not ready: ${k}`);
  }
  const rt = trace.render_targets ?? {};
  if (rt.scene_color !== "RGBA16Float") issues.push(`scene_color format=${rt.scene_color}`);
  if (rt.shadow_depth !== "Depth32Float" || rt.shadow_r32 !== "R32Float") issues.push(`shadow RT mismatch`);
  if (Number(rt.shadow_map_size) !== 2048 || Number(rt.shadow_cascades) !== 3) issues.push(`shadow CSM mismatch`);
  const land = trace.mi_new_island_cb4;
  if (!land?.loaded) issues.push("MI_NewIsland cooked cb4 not loaded");
  else {
    if (Math.abs(land.diff_mult - 0.75) > 0.01) issues.push(`MI_NewIsland diff_mult=${land.diff_mult} (expected 0.75)`);
    if (Math.abs(land.spec_def - 0.015) > 0.002) issues.push(`MI_NewIsland spec_def=${land.spec_def} (expected 0.015)`);
    if (Math.abs(land.wet_rgh - 0.2) > 0.01) issues.push(`MI_NewIsland wet_rgh=${land.wet_rgh} (expected 0.20)`);
    if (Math.abs(land.far_sand - 128.0) > 0.5) issues.push(`MI_NewIsland far_sand=${land.far_sand} (expected 128)`);
  }
  const water = trace.mm_cheap_distant_water_cb3;
  if (!water?.loaded) issues.push("MM_CheapDistantWater cooked cb3 not loaded");
  else {
    if (Math.abs(water.tile_a - 20.0) > 0.1) issues.push(`MM_CheapDistantWater tile_a=${water.tile_a} (expected 20.0)`);
    if (Math.abs(water.spec - 0.5) > 0.01) issues.push(`MM_CheapDistantWater spec=${water.spec} (expected 0.50)`);
  }
  if (!trace.deferred_light?.shadow_enabled) issues.push("deferred_light shadow_enabled=false");
  if (Math.abs((trace.eye_adaptation?.ae_min ?? 0) - 0.995) > 0.01) issues.push(`eye_adaptation ae_min=${trace.eye_adaptation?.ae_min}`);
  if (Math.abs((trace.tonemap?.vignette ?? 0) - 0.33) > 0.02) issues.push(`tonemap vignette=${trace.tonemap?.vignette}`);
  return issues;
}

export function diffGpuInputTraces(actual: unknown, expected: unknown, tol = 1e-3, prefix = ""): string[] {
  const diffs: string[] = [];
  if (typeof actual === "number" && typeof expected === "number") {
    if (!Number.isFinite(actual) || !Number.isFinite(expected) || Math.abs(actual - expected) > tol) {
      diffs.push(`${prefix}: actual=${actual} expected=${expected} (tol=${tol})`);
    }
    return diffs;
  }
  if (typeof actual !== typeof expected || actual === null || expected === null) {
    if (actual !== expected) diffs.push(`${prefix}: actual=${JSON.stringify(actual)} expected=${JSON.stringify(expected)}`);
    return diffs;
  }
  if (Array.isArray(actual) && Array.isArray(expected)) {
    const n = Math.max(actual.length, expected.length);
    for (let i = 0; i < n; i++) {
      diffs.push(...diffGpuInputTraces(actual[i], expected[i], tol, `${prefix}[${i}]`));
    }
    return diffs;
  }
  if (typeof actual === "object") {
    const aObj = actual as Record<string, unknown>;
    const eObj = expected as Record<string, unknown>;
    const keys = new Set([...Object.keys(aObj), ...Object.keys(eObj)]);
    for (const k of keys) {
      diffs.push(...diffGpuInputTraces(aObj[k], eObj[k], tol, prefix ? `${prefix}.${k}` : k));
    }
    return diffs;
  }
  if (actual !== expected) diffs.push(`${prefix}: actual=${JSON.stringify(actual)} expected=${JSON.stringify(expected)}`);
  return diffs;
}

function parseArgs(argv: string[]) {
  const opts: Record<string, string | boolean> = {
    bench: "30",
    "max-tex": "1024",
    "slice-radius": "28000",
    rig: "2",
    width: "1920",
    height: "1080",
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a.startsWith("--")) {
      const k = a.slice(2);
      const next = argv[i + 1];
      if (!next || next.startsWith("--")) {
        opts[k] = true;
      } else {
        opts[k] = next;
        i++;
      }
    }
  }
  return opts;
}

function resolveClientExe(explicit?: string): string {
  const candidates = [
    explicit,
    process.env.BLOOD_ARK_CLIENT_EXE,
    "C:/b/blood-ark-client.exe",
    path.resolve("blood-ark-client/target/release/blood-ark-client.exe"),
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error(`blood-ark-client.exe not found (checked: ${candidates.join(", ")})`);
}

function captureStockAtPose(pose: Omit<PoseManifest, "stock_png">, outStockPng: string, rigId: string): PoseManifest {
  const rawPng = outStockPng.replace(/\.png$/i, ".raw.png");
  const hh = Math.floor(pose.time_of_day);
  const mm = Math.round((pose.time_of_day - hh) * 60);
  const todStr = `${String(hh).padStart(2, "0")}:${String(mm).padStart(2, "0")}`;

  const driveCmds: string[][] = [
    ["tools/accept/rig.ts", "drive", rigId, "console", `cheat SetPlayerPos ${pose.ue_x} ${pose.ue_y} ${pose.ue_z}`],
    ["tools/accept/rig.ts", "drive", rigId, "console", `cheat SetTimeOfDay ${todStr}`],
    ["tools/accept/rig.ts", "drive", rigId, "console", `fov ${pose.fov_deg}`],
    ["tools/accept/rig.ts", "drive", rigId, "console", "togglegun"],
    ["tools/accept/rig.ts", "drive", rigId, "look", `${pose.yaw_deg}`, `${pose.pitch_deg}`],
  ];
  for (const args of driveCmds) {
    const r = run("bun", args);
    if (r.rc !== 0) {
      console.warn(`[parity] rig drive warning (${args.join(" ")}): ${r.stderr || r.stdout}`);
    }
  }

  // Query live Stock ARK position + FPS after teleport settles
  const st = run("bun", ["tools/accept/rig.ts", "drive", rigId, "state"]);
  let stockFps: number | undefined;
  let actualX = pose.ue_x;
  let actualY = pose.ue_y;
  let actualZ = pose.ue_z;
  let actualYaw = pose.yaw_deg;
  let actualPitch = pose.pitch_deg;
  try {
    const parsed = JSON.parse(st.stdout);
    if (typeof parsed.fps === "number") stockFps = parsed.fps;
    if (parsed.pos) {
      actualX = parsed.pos.x ?? actualX;
      actualY = parsed.pos.y ?? actualY;
      actualZ = parsed.pos.z ?? actualZ;
    }
    if (parsed.rot) {
      actualYaw = parsed.rot.yaw ?? actualYaw;
      actualPitch = parsed.rot.pitch ?? actualPitch;
    }
  } catch {
    // Keep requested pose if state output is non-JSON
  }

  const shot = run("bun", ["tools/accept/rig.ts", "drive", rigId, "screenshot", rawPng]);
  if (shot.rc !== 0) {
    throw new Error(`Stock screenshot failed: ${shot.stderr || shot.stdout}`);
  }

  // Crop Win32 frame (1936x1119 -> exact 1920x1080 client area at offset 8,31)
  const cropPs = `
Add-Type -AssemblyName System.Drawing
$src = [System.Drawing.Bitmap]::FromFile('${rawPng.replace(/'/g, "''")}')
if ($src.Width -gt 1920 -or $src.Height -gt 1080) {
  $ox = [Math]::Max(0, [int](($src.Width - 1920) / 2))
  $oy = [Math]::Max(0, $src.Height - 1080 - $ox)
  $rect = New-Object System.Drawing.Rectangle($ox, $oy, 1920, 1080)
  $dst = $src.Clone($rect, $src.PixelFormat)
  $dst.Save('${outStockPng.replace(/'/g, "''")}', [System.Drawing.Imaging.ImageFormat]::Png)
  $dst.Dispose()
} else {
  $src.Save('${outStockPng.replace(/'/g, "''")}', [System.Drawing.Imaging.ImageFormat]::Png)
}
$src.Dispose()
`;
  const cr = run("pwsh", ["-NoProfile", "-Command", cropPs]);
  if (cr.rc !== 0) throw new Error(`Crop failed: ${cr.stderr}`);
  if (fs.existsSync(rawPng)) fs.unlinkSync(rawPng);

  return {
    ...pose,
    ue_x: actualX,
    ue_y: actualY,
    ue_z: actualZ,
    yaw_deg: actualYaw,
    pitch_deg: actualPitch,
    stock_fps: stockFps,
    stock_frame_ms: stockFps && stockFps > 0 ? 1000 / stockFps : undefined,
    stock_png: outStockPng,
  };
}

function compositeSideBySide(
  stockPng: string,
  bloodPng: string,
  outSbsPng: string,
  leftTitle: string,
  rightTitle: string,
  subBanner: string,
) {
  const ps = `
Add-Type -AssemblyName System.Drawing
$a = [System.Drawing.Bitmap]::FromFile('${stockPng.replace(/'/g, "''")}')
$b = [System.Drawing.Bitmap]::FromFile('${bloodPng.replace(/'/g, "''")}')
$w = [Math]::Max($a.Width, $b.Width)
$h = [Math]::Max($a.Height, $b.Height)
$hdr = 64
$gap = 4
$out = New-Object System.Drawing.Bitmap(($w * 2 + $gap), ($h + $hdr))
$g = [System.Drawing.Graphics]::FromImage($out)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit
$g.Clear([System.Drawing.Color]::FromArgb(18, 22, 28))
$g.DrawImage($a, 0, $hdr, $w, $h)
$g.DrawImage($b, ($w + $gap), $hdr, $w, $h)
$fTitle = New-Object System.Drawing.Font('Segoe UI', 16, [System.Drawing.FontStyle]::Bold)
$fSub = New-Object System.Drawing.Font('Consolas', 11, [System.Drawing.FontStyle]::Regular)
$brLeft = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 240, 210, 120))
$brRight = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 110, 225, 255))
$brSub = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 210, 218, 228))
$g.DrawString('${leftTitle.replace(/'/g, "''")}', $fTitle, $brLeft, 18, 8)
$g.DrawString('${rightTitle.replace(/'/g, "''")}', $fTitle, $brRight, ($w + $gap + 18), 8)
$g.DrawString('${subBanner.replace(/'/g, "''")}', $fSub, $brSub, 18, 38)
$out.Save('${outSbsPng.replace(/'/g, "''")}', [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $out.Dispose(); $a.Dispose(); $b.Dispose()
`;
  const r = run("pwsh", ["-NoProfile", "-Command", ps]);
  if (r.rc !== 0) {
    throw new Error(`Side-by-side composite failed: ${r.stderr || r.stdout}`);
  }
}

function main() {
  if (!process.env.WGPU_NATIVE_LIB) {
    for (const dll of ["C:/b/wgpu_native.dll", `${process.env.USERPROFILE}/.cache/blood-bins/wgpu_native.dll`]) {
      if (fs.existsSync(dll)) { process.env.WGPU_NATIVE_LIB = dll; break; }
    }
  }
  const opts = parseArgs(process.argv.slice(2));
  const outPrefix = String(opts["out-prefix"] ?? "parity-capture");
  fs.mkdirSync(path.dirname(path.resolve(outPrefix)), { recursive: true });

  let pose: PoseManifest;
  if (typeof opts["reuse-stock"] === "string") {
    const raw = JSON.parse(fs.readFileSync(opts["reuse-stock"], "utf8"));
    const stockPng = raw.stock_png ?? opts["reuse-stock"].replace(/pose-/i, "stock-").replace(/\.json$/i, ".png");
    if (!fs.existsSync(stockPng)) {
      throw new Error(`Stock reference PNG missing: ${stockPng}`);
    }
    pose = {
      name: raw.name ?? path.basename(outPrefix),
      ue_x: Number(raw.ue_x),
      ue_y: Number(raw.ue_y),
      ue_z: Number(raw.ue_z),
      eye_offset_z: Number(raw.eye_offset_z ?? 64.0),
      yaw_deg: Number(raw.yaw_deg),
      pitch_deg: Number(raw.pitch_deg),
      fov_deg: Number(raw.fov_deg ?? 90.0),
      time_of_day: Number(raw.time_of_day ?? 12.0),
      stock_fps: raw.stock_fps != null ? Number(raw.stock_fps) : undefined,
      stock_frame_ms: raw.stock_frame_ms != null ? Number(raw.stock_frame_ms) : undefined,
      stock_png: stockPng,
      preset: raw.preset ?? "High (sg.*=2)",
    };
  } else if (opts["live-stock"]) {
    const presetName = String(opts.pose ?? "footpaw-beach");
    const base = PRESET_POSES[presetName] ?? PRESET_POSES["footpaw-beach"];
    const customPose = { ...base };
    if (typeof opts["ue-pos"] === "string") {
      const [x, y, z] = opts["ue-pos"].split(",").map(Number);
      customPose.ue_x = x; customPose.ue_y = y; customPose.ue_z = z;
    }
    if (typeof opts["ue-rot"] === "string") {
      const [yaw, pitch] = opts["ue-rot"].split(",").map(Number);
      customPose.yaw_deg = yaw; customPose.pitch_deg = pitch;
    }
    if (typeof opts.fov === "string") customPose.fov_deg = Number(opts.fov);
    if (typeof opts.tod === "string") customPose.time_of_day = Number(opts.tod);
    const stockPng = `${outPrefix}-stock.png`;
    pose = captureStockAtPose(customPose, stockPng, String(opts.rig));
    fs.writeFileSync(`${outPrefix}-pose.json`, JSON.stringify(pose, null, 2));
  } else if (typeof opts.pose === "string" || typeof opts["ue-pos"] === "string") {
    const presetName = String(opts.pose ?? "footpaw-beach");
    const base = PRESET_POSES[presetName] ?? PRESET_POSES["footpaw-beach"];
    const customPose = { ...base };
    if (typeof opts["ue-pos"] === "string") {
      const [x, y, z] = opts["ue-pos"].split(",").map(Number);
      customPose.ue_x = x; customPose.ue_y = y; customPose.ue_z = z;
    }
    if (typeof opts["ue-rot"] === "string") {
      const [yaw, pitch] = opts["ue-rot"].split(",").map(Number);
      customPose.yaw_deg = yaw; customPose.pitch_deg = pitch;
    }
    if (typeof opts.fov === "string") customPose.fov_deg = Number(opts.fov);
    if (typeof opts.tod === "string") customPose.time_of_day = Number(opts.tod);
    pose = { ...customPose, stock_png: "" };
  } else {
    throw new Error("Pass --pose <name>, --ue-pos X,Y,Z, or --reuse-stock <pose.json> (avoid repeated --live-stock screenshot loops for 3D)");
  }

  const clientExe = resolveClientExe(typeof opts.client === "string" ? opts.client : undefined);
  const bloodPng = `${outPrefix}-blood.png`;
  const diffPng = `${outPrefix}-diff.png`;
  const sbsPng = `${outPrefix}-sbs.png`;

  const sliceArgs = [
    "slice",
    bloodPng,
    "--ue-pos", `${pose.ue_x},${pose.ue_y},${pose.ue_z}`,
    "--ue-rot", `${pose.yaw_deg},${pose.pitch_deg}`,
    "--eye-offset", `${pose.eye_offset_z}`,
    "--fov", `${pose.fov_deg}`,
    "--time-of-day", `${pose.time_of_day}`,
    "--width", String(opts.width),
    "--height", String(opts.height),
    "--max-tex", String(opts["max-tex"]),
    "--slice-radius", String(opts["slice-radius"]),
    "--bench", String(opts.bench),
  ];
  if (opts["no-cache"]) sliceArgs.push("--no-cache");
  if (typeof opts["drop-asset"] === "string") sliceArgs.push("--drop-asset", opts["drop-asset"]);
  if (typeof opts["drop-diff"] === "string") sliceArgs.push("--drop-diff", opts["drop-diff"]);
  if (typeof opts["drop-norm"] === "string") sliceArgs.push("--drop-norm", opts["drop-norm"]);

  const useCompute = !opts["no-compute"];
  const tracePath = `${outPrefix}-gpu-inputs.json`;
  const traceEnv = { OPENARK_DUMP_GPU_INPUTS: path.resolve(tracePath) };
  const t0 = performance.now();
  const runRes = useCompute
    ? run("compute", ["--here", "--gpu", "--", clientExe, ...sliceArgs], undefined, traceEnv)
    : run(clientExe, sliceArgs, undefined, traceEnv);
  const wallMs = performance.now() - t0;

  process.stdout.write(runRes.stdout);
  if (runRes.stderr) process.stderr.write(runRes.stderr);
  if (runRes.rc !== 0) {
    throw new Error(`blood-ark-client slice failed with rc=${runRes.rc}`);
  }

  const mTtff = runRes.stdout.match(/time_to_first_frame=([0-9.]+)/);
  const mFps = runRes.stdout.match(/\bfps=([0-9.]+)/);
  const mFrameMs = runRes.stdout.match(/bench_avg_frame=([0-9.]+)/);
  const mCache = runRes.stdout.match(/cache_hit=(true|false)/);
  const ttffMs = mTtff ? Number(mTtff[1]) : wallMs;
  const bloodFps = mFps ? Number(mFps[1]) : 0;
  const bloodFrameMs = mFrameMs ? Number(mFrameMs[1]) : 0;
  const cacheHit = mCache ? mCache[1] === "true" : false;

  const combinedLog = `${runRes.stdout}\n${runRes.stderr}`;
  const not1to1Hits = (combinedLog.match(/\[NOT-1:1\]\[HANDWRITTEN\]/g) ?? []).length;
  const dxbcLines = (combinedLog.match(/\[DXBC->WGSL\] loaded /g) ?? []).length;
  const wgpuErrors = (combinedLog.match(/wgpu.*(?:error|panic|validation)/gi) ?? []).length;

  // 3D scenes do NOT run visual-hillclimb pixel-SSIM/EdgeIoU; keep visual-hillclimb strictly for static 2D UMG UI (--ui-hillclimb).
  let mSsim: RegExpMatchArray | null = null;
  let mEdge: RegExpMatchArray | null = null;
  let mScore: RegExpMatchArray | null = null;
  if (opts["ui-hillclimb"] && pose.stock_png && fs.existsSync(pose.stock_png)) {
    const vh = run("visual-hillclimb", ["--real", pose.stock_png, "--blood", bloodPng, "--out", diffPng]);
    process.stdout.write(vh.stdout);
    if (vh.stderr) process.stderr.write(vh.stderr);
    mSsim = vh.stdout.match(/ssim[=:\s]+([0-9.]+)/i);
    mEdge = vh.stdout.match(/edge(?:\/layout)?[\s_]+iou[=:\s]+([0-9.]+)/i);
    mScore = vh.stdout.match(/(?:total|score|combined|overall)[=:\s]+([0-9.]+)/i);
  }

  if (pose.stock_png && fs.existsSync(pose.stock_png) && opts["sbs"]) {
    const stockFpsStr = pose.stock_fps ? `${pose.stock_fps.toFixed(1)} FPS` : "N/A";
    const bloodFpsStr = bloodFps > 0 ? `${bloodFps.toFixed(1)} FPS (${bloodFrameMs.toFixed(2)} ms)` : "N/A";
    const leftTitle = `STOCK ARK 1920x1080 High | ${stockFpsStr}`;
    const rightTitle = `BLOOD-ARK-CLIENT 1:1 Slice 1920x1080 High | ${bloodFpsStr} | TTFF ${ttffMs.toFixed(0)} ms (${cacheHit ? "warm" : "cold"})`;
    const subBanner =
      `LOCKED POSE [${pose.name}] UE=(${pose.ue_x.toFixed(0)}, ${pose.ue_y.toFixed(0)}, ${pose.ue_z.toFixed(1)}) eyeZ=+${pose.eye_offset_z} ` +
      `rot=(yaw ${pose.yaw_deg}deg, pitch ${pose.pitch_deg}deg) FOV=${pose.fov_deg}deg TOD=${pose.time_of_day.toFixed(1)}h ` +
      `| [NOT-1:1]=${not1to1Hits} | DXBC=${dxbcLines}`;
    compositeSideBySide(pose.stock_png, bloodPng, sbsPng, leftTitle, rightTitle, subBanner);
  }

  let traceIssues: string[] = [];
  let traceDiffs: string[] = [];
  let tracePassCount = 0;
  if (fs.existsSync(tracePath)) {
    const trace = JSON.parse(fs.readFileSync(tracePath, "utf8")) as GpuInputTrace;
    traceIssues = validateGpuInputTrace(trace);
    tracePassCount = Object.values(trace.passes_ready ?? {}).filter(Boolean).length;
    if (typeof opts["compare-trace"] === "string" && fs.existsSync(opts["compare-trace"])) {
      const refTrace = JSON.parse(fs.readFileSync(opts["compare-trace"], "utf8"));
      const tol = opts["trace-tol"] ? Number(opts["trace-tol"]) : 1e-3;
      traceDiffs = diffGpuInputTraces(trace, refTrace, tol);
    }
  } else {
    traceIssues.push(`missing GPU shader-input trace: ${tracePath}`);
  }

  console.log(
    JSON.stringify(
      {
        pose: pose.name,
        blood_png: bloodPng,
        gpu_inputs_json: tracePath,
        not_1to1_handwritten: not1to1Hits,
        dxbc_load_lines: dxbcLines,
        dxbc_passes_ready: tracePassCount,
        wgpu_errors: wgpuErrors,
        trace_issues: traceIssues,
        trace_diffs: traceDiffs,
        cache_hit: cacheHit,
        ttff_ms: Number(ttffMs.toFixed(1)),
        wall_ms: Number(wallMs.toFixed(1)),
        stock_fps: pose.stock_fps ?? null,
        blood_fps: Number(bloodFps.toFixed(1)),
        blood_frame_ms: Number(bloodFrameMs.toFixed(2)),
        ui_ssim: mSsim ? Number(mSsim[1]) : null,
        ui_edge_iou: mEdge ? Number(mEdge[1]) : null,
      },
      null,
      2,
    ),
  );
  if (not1to1Hits > 0 || wgpuErrors > 0 || traceIssues.length > 0 || traceDiffs.length > 0) {
    process.exit(2);
  }
}

if (import.meta.main) main();

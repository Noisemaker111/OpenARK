#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Scorer
 *
 * Renders our Blood client at the exact locked poses from REAL Stock ARK (`ShooterGame.exe`)
 * captures (`s25-stock-footpaw-beach.png`, `s25-stock-footpaw-ocean.png`), compares the
 * rendered 1920x1080 frames directly against the real stock captures, and prints:
 *   OpenARK client: N of M recorded features match
 *
 * Builders cannot edit this file or truth-pack/* (cryptographically locked by `door`).
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { compareGrids, computeFrameMetrics, type FrameMetrics } from "./png_metrics.ts";

interface StockPoseRecording {
  schema: string;
  source: string;
  name: string;
  map: string;
  width: number;
  height: number;
  ue_x: number;
  ue_y: number;
  ue_z: number;
  eye_offset_z: number;
  yaw_deg: number;
  pitch_deg: number;
  fov_deg: number;
  time_of_day: number;
  stock_fps: number;
  stock_png_sha256: string;
  stock_frame: FrameMetrics;
}

interface FeatureResult {
  id: string;
  pass: boolean;
  detail: string;
}

const ROOT = path.resolve(import.meta.dir, "..");
const REC_DIR = path.join(ROOT, "truth-pack", "recordings");
const CLIENT_DIR = path.join(ROOT, "blood-ark-client");

function approxEq(a: unknown, b: unknown, tol: number): boolean {
  return typeof a === "number" && typeof b === "number" && Number.isFinite(a) && Math.abs(a - b) <= tol;
}

function approxVec(a: unknown, b: unknown, tol: number): boolean {
  if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
  return a.every((v, i) => approxEq(v, b[i], tol));
}

function hashClientSources(): string {
  const h = crypto.createHash("sha256");
  const walk = (dir: string) => {
    for (const ent of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      if (ent.name === ".blood" || ent.name === "target" || ent.name === "build" || ent.name === ".git") continue;
      const full = path.join(dir, ent.name);
      if (ent.isDirectory()) {
        walk(full);
      } else if (/\.(?:blood|c|h|wgsl|lock)$/.test(ent.name) || ent.name === "package.blood") {
        h.update(path.relative(CLIENT_DIR, full).replace(/\\/g, "/"));
        h.update("\0");
        h.update(fs.readFileSync(full));
        h.update("\0");
      }
    }
  };
  walk(CLIENT_DIR);
  return h.digest("hex");
}

function countNonVendoredCLines(): number {
  const cDir = path.join(CLIENT_DIR, "c");
  if (!fs.existsSync(cDir)) return 0;
  let total = 0;
  const walk = (dir: string) => {
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, ent.name);
      if (ent.isDirectory()) {
        if (ent.name === "include" || ent.name === "third_party" || ent.name === "vendor") continue;
        walk(full);
      } else if (/\.(?:c|h)$/i.test(ent.name) && !/^stb_|^miniaudio|^sqlite3/.test(ent.name)) {
        const txt = fs.readFileSync(full, "utf8");
        total += txt.split("\n").length - (txt.endsWith("\n") ? 1 : 0);
      }
    }
  };
  walk(cDir);
  return total;
}

function ensureClientBinary(): string {
  const srcHash = hashClientSources().slice(0, 16);
  const cacheDir = path.join(os.homedir(), ".cache", "truth-pack");
  fs.mkdirSync(cacheDir, { recursive: true });
  const ext = process.platform === "win32" ? ".exe" : "";
  const cached = path.join(cacheDir, `openark-client-${srcHash}${ext}`);
  if (fs.existsSync(cached) && fs.statSync(cached).size > 100_000) {
    return cached;
  }

  const tmpOut = process.platform === "win32"
    ? `C:/b/tp-oa-${process.pid}.exe`
    : `${cached}.tmp.${process.pid}${ext}`;
  if (process.platform === "win32") fs.mkdirSync("C:\\b", { recursive: true });
  const cmd = process.platform === "win32"
    ? ["compute", "--here", "--", "blood", "build", "-o", tmpOut]
    : ["blood", "build", "-o", tmpOut];
  const r = spawnSync(cmd[0], cmd.slice(1), {
    cwd: CLIENT_DIR,
    encoding: "utf8",
    timeout: 180_000,
    maxBuffer: 32 * 1024 * 1024,
    windowsHide: true,
  });
  if (r.status !== 0 || !fs.existsSync(tmpOut)) {
    throw new Error(`blood-ark-client build failed (exit ${r.status}):\n${(r.stderr || r.stdout).slice(-1200)}`);
  }
  try {
    fs.renameSync(tmpOut, cached);
  } catch {
    fs.copyFileSync(tmpOut, cached);
    try { fs.unlinkSync(tmpOut); } catch {}
  }
  return cached;
}

interface RunPoseResult {
  rc: number;
  frame: FrameMetrics | null;
  gpu: Record<string, any> | null;
  fps: number;
  handwrittenCount: number;
  wgpuErrors: number;
}

function parsePoseOutput(rc: number, stdout: string, stderr: string, outPng: string, outJson: string): RunPoseResult {
  const combined = `${stdout}\n${stderr}`;
  const frame = fs.existsSync(outPng) ? computeFrameMetrics(outPng) : null;
  const gpu = fs.existsSync(outJson) ? JSON.parse(fs.readFileSync(outJson, "utf8")) : null;
  const fps = Number(/fps=([0-9.]+)/.exec(combined)?.[1] ?? 0);
  const handwrittenCount = (combined.match(/\[NOT-1:1\]\[HANDWRITTEN\]/g) ?? []).length;
  const wgpuErrors = (combined.match(/wgpu.*(?:validation|error)|Validation Error/gi) ?? []).length;
  return { rc, frame, gpu, fps, handwrittenCount, wgpuErrors };
}

function poseArgs(pose: StockPoseRecording, outPng: string): string[] {
  return [
    "slice", outPng,
    "--ue-pos", `${pose.ue_x},${pose.ue_y},${pose.ue_z}`,
    "--eye-z", String(pose.eye_offset_z),
    "--yaw", String(pose.yaw_deg),
    "--pitch", String(pose.pitch_deg),
    "--fov", String(pose.fov_deg),
    "--tod", String(pose.time_of_day),
    "--width", String(pose.width),
    "--height", String(pose.height),
    "--bench", "1",
    "--max-tex", "1024",
    "--slice-radius", "28000",
  ];
}

function runBothPoses(exe: string, beach: StockPoseRecording, ocean: StockPoseRecording): { beach: RunPoseResult; ocean: RunPoseResult } {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-tp-both-"));
  const bPng = path.join(tmpDir, "beach.png");
  const bJson = path.join(tmpDir, "beach-gpu.json");
  const bLog = path.join(tmpDir, "beach.log");
  const oPng = path.join(tmpDir, "ocean.png");
  const oJson = path.join(tmpDir, "ocean-gpu.json");
  const oLog = path.join(tmpDir, "ocean.log");
  try {
    const bArgs = poseArgs(beach, bPng);
    const oArgs = poseArgs(ocean, oPng);
    if (process.platform === "win32") {
      const q = (s: string) => `'${s.replace(/'/g, "''")}'`;
      const psCmd = [
        `$env:OPENARK_DUMP_GPU_INPUTS=${q(bJson)}`,
        `& ${q(exe)} ${bArgs.map(q).join(" ")} *> ${q(bLog)}`,
        `$brc=$LASTEXITCODE`,
        `$env:OPENARK_DUMP_GPU_INPUTS=${q(oJson)}`,
        `& ${q(exe)} ${oArgs.map(q).join(" ")} *> ${q(oLog)}`,
        `$orc=$LASTEXITCODE`,
        `Write-Output "RCS=$brc,$orc"`,
      ].join("; ");
      const r = spawnSync("compute", ["--here", "--gpu", "--", "pwsh", "-NoProfile", "-Command", psCmd], {
        cwd: ROOT,
        encoding: "utf8",
        timeout: 90_000,
        maxBuffer: 16 * 1024 * 1024,
        windowsHide: true,
      });
      const m = /RCS=(\d+),(\d+)/.exec(r.stdout ?? "");
      const brc = m ? Number(m[1]) : (r.status ?? 1);
      const orc = m ? Number(m[2]) : (r.status ?? 1);
      const bOut = fs.existsSync(bLog) ? fs.readFileSync(bLog, "utf8") : (r.stderr ?? "");
      const oOut = fs.existsSync(oLog) ? fs.readFileSync(oLog, "utf8") : (r.stderr ?? "");
      return {
        beach: parsePoseOutput(brc, bOut, "", bPng, bJson),
        ocean: parsePoseOutput(orc, oOut, "", oPng, oJson),
      };
    } else {
      const rb = spawnSync(exe, bArgs, { cwd: ROOT, encoding: "utf8", timeout: 90_000, maxBuffer: 16 * 1024 * 1024, windowsHide: true, env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: bJson } });
      const ro = spawnSync(exe, oArgs, { cwd: ROOT, encoding: "utf8", timeout: 90_000, maxBuffer: 16 * 1024 * 1024, windowsHide: true, env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: oJson } });
      return {
        beach: parsePoseOutput(rb.status ?? 1, rb.stdout ?? "", rb.stderr ?? "", bPng, bJson),
        ocean: parsePoseOutput(ro.status ?? 1, ro.stdout ?? "", ro.stderr ?? "", oPng, oJson),
      };
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function fmtRgb(rgb?: number[]): string {
  return rgb ? `[${rgb.map((v) => v.toFixed(3)).join(",")}]` : "missing";
}

function main() {
  const jsonMode = process.argv.includes("--json");
  const verbose = process.argv.includes("--verbose");
  const t0 = Date.now();

  const beach: StockPoseRecording = JSON.parse(fs.readFileSync(path.join(REC_DIR, "footpaw-beach.json"), "utf8"));
  const ocean: StockPoseRecording = JSON.parse(fs.readFileSync(path.join(REC_DIR, "footpaw-ocean.json"), "utf8"));
  const exe = ensureClientBinary();
  const { beach: bRun, ocean: oRun } = runBothPoses(exe, beach, ocean);

  const bStock = beach.stock_frame;
  const oStock = ocean.stock_frame;
  const bf = bRun.frame;
  const of = oRun.frame;
  const bCmp = bf ? compareGrids(bf.grid_rgb, bStock.grid_rgb) : { mae: 1, corr: 0 };
  const oCmp = of ? compareGrids(of.grid_rgb, oStock.grid_rgb) : { mae: 1, corr: 0 };

  const features: FeatureResult[] = [];
  const add = (id: string, pass: boolean, detail: string) => features.push({ id, pass, detail });

  // --- Footpaw Beach: direct comparison against REAL Stock ARK s25-stock-footpaw-beach.png ---
  add(
    "stock_beach.resolution_1080p",
    Boolean(bRun.rc === 0 && bf && bf.width === bStock.width && bf.height === bStock.height),
    bf ? `${bf.width}x${bf.height} vs stock ${bStock.width}x${bStock.height}` : `render failed (rc=${bRun.rc})`,
  );
  add(
    "stock_beach.sky_color_match",
    Boolean(bf && approxVec(bf.sky_rgb, bStock.sky_rgb, 0.05)),
    `blood=${fmtRgb(bf?.sky_rgb)} stock=${fmtRgb(bStock.sky_rgb)} (tol 0.05)`,
  );
  add(
    "stock_beach.foreground_sand_color_match",
    Boolean(bf && approxVec(bf.bot_rgb, bStock.bot_rgb, 0.05)),
    `blood=${fmtRgb(bf?.bot_rgb)} stock=${fmtRgb(bStock.bot_rgb)} (tol 0.05)`,
  );
  add(
    "stock_beach.midground_foliage_color_match",
    Boolean(bf && approxVec(bf.mid_rgb, bStock.mid_rgb, 0.05)),
    `blood=${fmtRgb(bf?.mid_rgb)} stock=${fmtRgb(bStock.mid_rgb)} (tol 0.05)`,
  );
  add(
    "stock_beach.exposure_mean_luminance",
    Boolean(bf && approxEq(bf.lum_mean, bStock.lum_mean, 0.05)),
    bf ? `blood=${bf.lum_mean} stock=${bStock.lum_mean} (tol 0.05)` : "missing",
  );
  add(
    "stock_beach.shadow_depth_p10",
    Boolean(bf && approxEq(bf.lum_p10, bStock.lum_p10, 0.06)),
    bf ? `blood=${bf.lum_p10} stock=${bStock.lum_p10} (tol 0.06)` : "missing",
  );
  add(
    "stock_beach.highlight_peak_p90",
    Boolean(bf && approxEq(bf.lum_p90, bStock.lum_p90, 0.06)),
    bf ? `blood=${bf.lum_p90} stock=${bStock.lum_p90} (tol 0.06)` : "missing",
  );
  add(
    "stock_beach.contrast_dynamic_range",
    Boolean(bf && approxVec(bf.std_rgb, bStock.std_rgb, 0.05)),
    `blood=${fmtRgb(bf?.std_rgb)} stock=${fmtRgb(bStock.std_rgb)} (tol 0.05)`,
  );
  add(
    "stock_beach.structural_correlation_32x18",
    Boolean(bf && bCmp.corr >= 0.85),
    `corr=${bCmp.corr} (target >= 0.85 vs real stock)`,
  );
  add(
    "stock_beach.pixel_mae_32x18",
    Boolean(bf && bCmp.mae <= 0.06),
    `mae=${bCmp.mae} (target <= 0.06 vs real stock)`,
  );

  // --- Footpaw Ocean: direct comparison against REAL Stock ARK s25-stock-footpaw-ocean.png ---
  add(
    "stock_ocean.resolution_1080p",
    Boolean(oRun.rc === 0 && of && of.width === oStock.width && of.height === oStock.height),
    of ? `${of.width}x${of.height} vs stock ${oStock.width}x${oStock.height}` : `render failed (rc=${oRun.rc})`,
  );
  add(
    "stock_ocean.sky_color_match",
    Boolean(of && approxVec(of.sky_rgb, oStock.sky_rgb, 0.05)),
    `blood=${fmtRgb(of?.sky_rgb)} stock=${fmtRgb(oStock.sky_rgb)} (tol 0.05)`,
  );
  add(
    "stock_ocean.foreground_sand_color_match",
    Boolean(of && approxVec(of.bot_rgb, oStock.bot_rgb, 0.05)),
    `blood=${fmtRgb(of?.bot_rgb)} stock=${fmtRgb(oStock.bot_rgb)} (tol 0.05)`,
  );
  add(
    "stock_ocean.ocean_horizon_color_match",
    Boolean(of && approxVec(of.mid_rgb, oStock.mid_rgb, 0.05)),
    `blood=${fmtRgb(of?.mid_rgb)} stock=${fmtRgb(oStock.mid_rgb)} (tol 0.05)`,
  );
  add(
    "stock_ocean.exposure_mean_luminance",
    Boolean(of && approxEq(of.lum_mean, oStock.lum_mean, 0.05)),
    of ? `blood=${of.lum_mean} stock=${oStock.lum_mean} (tol 0.05)` : "missing",
  );
  add(
    "stock_ocean.shadow_depth_p10",
    Boolean(of && approxEq(of.lum_p10, oStock.lum_p10, 0.06)),
    of ? `blood=${of.lum_p10} stock=${oStock.lum_p10} (tol 0.06)` : "missing",
  );
  add(
    "stock_ocean.highlight_peak_p90",
    Boolean(of && approxEq(of.lum_p90, oStock.lum_p90, 0.06)),
    of ? `blood=${of.lum_p90} stock=${oStock.lum_p90} (tol 0.06)` : "missing",
  );
  add(
    "stock_ocean.structural_correlation_32x18",
    Boolean(of && oCmp.corr >= 0.85),
    `corr=${oCmp.corr} (target >= 0.85 vs real stock)`,
  );

  // --- Engine & Pure-Blood invariants ---
  const lutOk = Boolean(bRun.gpu?.tonemap?.lut_strip_loaded === true);
  add(
    "engine.cooked_shaders_clean_and_lut",
    bRun.rc === 0 && oRun.rc === 0 && bRun.handwrittenCount === 0 && oRun.handwrittenCount === 0 &&
      bRun.wgpuErrors === 0 && oRun.wgpuErrors === 0 && lutOk,
    `handwritten=${bRun.handwrittenCount + oRun.handwrittenCount} wgpu_errors=${bRun.wgpuErrors + oRun.wgpuErrors} lut_strip=${lutOk}`,
  );
  const cLines = countNonVendoredCLines();
  add(
    "engine.pure_blood_c_budget",
    cLines <= 800,
    `non_vendored_c_lines=${cLines} (target <= 800)`,
  );

  const matched = features.filter((f) => f.pass).length;
  const total = features.length;
  const elapsedMs = Date.now() - t0;
  const telemetry = {
    beach_fps: Number(bRun.fps.toFixed(1)),
    beach_stock_fps: beach.stock_fps,
    ocean_fps: Number(oRun.fps.toFixed(1)),
    ocean_stock_fps: ocean.stock_fps,
    beach_corr: bCmp.corr,
    beach_mae: bCmp.mae,
    ocean_corr: oCmp.corr,
    ocean_mae: oCmp.mae,
  };

  if (jsonMode) {
    console.log(JSON.stringify({ client: "OpenARK client", matched, total, elapsed_ms: elapsedMs, telemetry, features }));
    return;
  }

  console.log(`OpenARK client: ${matched} of ${total} recorded features match (${(elapsedMs / 1000).toFixed(2)}s; vs real stock PNGs: beach corr=${bCmp.corr} mae=${bCmp.mae}, ocean corr=${oCmp.corr} mae=${oCmp.mae})`);
  if (verbose) {
    for (const f of features) {
      console.log(`  [${f.pass ? "PASS" : "FAIL"}] ${f.id} — ${f.detail}`);
    }
  }
}

main();

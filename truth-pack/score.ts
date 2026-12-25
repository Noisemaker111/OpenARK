#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Scorer
 *
 * Replays locked Stock ARK exact-pose recordings against our Blood client build
 * in seconds and prints:
 *   OpenARK client: N of M recorded features match
 *
 * Builders cannot edit this file or truth-pack/recordings/* (refused by `door`).
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

interface PoseRecording {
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
  expected_gpu_inputs: Record<string, any>;
  expected_world_slice: {
    min_tiles: number;
    min_prop_batches: number;
    min_prop_instances: number;
    min_drawn_tris: number;
  };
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
  stdout: string;
  stderr: string;
  gpu: Record<string, any> | null;
  fps: number;
  tiles: number;
  propBatches: number;
  propInstances: number;
  drawnTris: number;
  handwrittenCount: number;
  wgpuErrors: number;
}

interface RunBothResult {
  beach: RunPoseResult;
  ocean: RunPoseResult;
}

function parsePoseOutput(rc: number, stdout: string, stderr: string, outJson: string): RunPoseResult {
  const combined = `${stdout}\n${stderr}`;
  const gpu = fs.existsSync(outJson) ? JSON.parse(fs.readFileSync(outJson, "utf8")) : null;
  const fps = Number(/fps=([0-9.]+)/.exec(combined)?.[1] ?? 0);
  const tiles = Number(/tiles=(\d+)/.exec(combined)?.[1] ?? 0);
  const propBatches = Number(/prop_batches=(\d+)/.exec(combined)?.[1] ?? 0);
  const propInstances = Number(/prop_instances=(\d+)/.exec(combined)?.[1] ?? 0);
  const drawnTris = Number(/drawn_tris=(\d+)/.exec(combined)?.[1] ?? 0);
  const handwrittenCount = (combined.match(/\[NOT-1:1\]\[HANDWRITTEN\]/g) ?? []).length;
  const wgpuErrors = (combined.match(/wgpu.*(?:validation|error)|Validation Error/gi) ?? []).length;
  return { rc, stdout, stderr, gpu, fps, tiles, propBatches, propInstances, drawnTris, handwrittenCount, wgpuErrors };
}

function poseArgs(pose: PoseRecording, outPng: string): string[] {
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

function runBothPoses(exe: string, beach: PoseRecording, ocean: PoseRecording): RunBothResult {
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
      // Single GPU lease for both poses so compute never double-queues under load.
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
        beach: parsePoseOutput(brc, bOut, "", bJson),
        ocean: parsePoseOutput(orc, oOut, "", oJson),
      };
    } else {
      const rb = spawnSync(exe, bArgs, { cwd: ROOT, encoding: "utf8", timeout: 90_000, maxBuffer: 16 * 1024 * 1024, windowsHide: true, env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: bJson } });
      const ro = spawnSync(exe, oArgs, { cwd: ROOT, encoding: "utf8", timeout: 90_000, maxBuffer: 16 * 1024 * 1024, windowsHide: true, env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: oJson } });
      return {
        beach: parsePoseOutput(rb.status ?? 1, rb.stdout ?? "", rb.stderr ?? "", bJson),
        ocean: parsePoseOutput(ro.status ?? 1, ro.stdout ?? "", ro.stderr ?? "", oJson),
      };
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function checkPasses(gpu: Record<string, any> | null, names: string[]): { ok: boolean; detail: string } {
  if (!gpu?.passes_ready) return { ok: false, detail: "missing GPU trace passes_ready" };
  const missing = names.filter((n) => gpu.passes_ready[n] !== true);
  return missing.length === 0
    ? { ok: true, detail: `${names.length}/${names.length} cooked DXBC passes ready` }
    : { ok: false, detail: `not ready: ${missing.join(", ")}` };
}

function main() {
  const jsonMode = process.argv.includes("--json");
  const verbose = process.argv.includes("--verbose");
  const t0 = Date.now();

  const beach: PoseRecording = JSON.parse(fs.readFileSync(path.join(REC_DIR, "footpaw-beach.json"), "utf8"));
  const ocean: PoseRecording = JSON.parse(fs.readFileSync(path.join(REC_DIR, "footpaw-ocean.json"), "utf8"));
  const exe = ensureClientBinary();

  const { beach: bRun, ocean: oRun } = runBothPoses(exe, beach, ocean);
  const bExp = beach.expected_gpu_inputs;
  const oExp = ocean.expected_gpu_inputs;
  const bGpu = bRun.gpu;
  const oGpu = oRun.gpu;

  const features: FeatureResult[] = [];
  const add = (id: string, pass: boolean, detail: string) => features.push({ id, pass, detail });

  // 1. Camera & resolution at locked footpaw-beach pose
  add(
    "pose.footpaw_beach.camera_and_resolution",
    Boolean(bGpu && bGpu.schema === "openark-gpu-inputs-v1" &&
      bGpu.resolution?.[0] === beach.width && bGpu.resolution?.[1] === beach.height &&
      approxVec(bGpu.camera_pos, bExp.camera_pos, 0.05)),
    bGpu ? `res=${bGpu.resolution?.join("x")} cam=${JSON.stringify(bGpu.camera_pos)}` : `no GPU trace (rc=${bRun.rc})`,
  );

  // 2. Render targets
  const rtKeys = Object.keys(bExp.render_targets);
  const rtBad = bGpu?.render_targets
    ? rtKeys.filter((k) => bGpu.render_targets[k] !== bExp.render_targets[k])
    : rtKeys;
  add(
    "pose.footpaw_beach.render_targets",
    rtBad.length === 0,
    rtBad.length === 0 ? `${rtKeys.length}/${rtKeys.length} RT formats match` : `mismatch: ${rtBad.join(", ")}`,
  );

  // 3-5. All 23 cooked UE 4.5 DXBC passes cut by pipeline family
  const p1 = checkPasses(bGpu, ["mi_new_island", "mm_cheap_distant_water", "m_sky_panning_clouds2", "world_ism_opq", "world_ism_msk", "world_fx_particle"]);
  add("pose.footpaw_beach.cooked_dxbc_passes_landscape_sky_water", p1.ok, p1.detail);
  const p2 = checkPasses(bGpu, ["shadow_ism_dxbc", "shadow_land_dxbc", "shadow_msk_dxbc", "shadow_proj_pcf16", "deferred_light", "point_light", "skylight", "ssao"]);
  add("pose.footpaw_beach.cooked_dxbc_passes_shadows_lighting", p2.ok, p2.detail);
  const p3 = checkPasses(bGpu, ["atmo_fog", "ssr", "reflection_apply", "exp_height_fog", "bloom", "lensflare", "eye_adapt", "tonemap", "fxaa"]);
  add("pose.footpaw_beach.cooked_dxbc_passes_post_process", p3.ok, p3.detail);

  // 6. MI_NewIsland cooked cb4
  const land = bGpu?.mi_new_island_cb4;
  const landExp = bExp.mi_new_island_cb4;
  add(
    "pose.footpaw_beach.mi_new_island_cb4",
    Boolean(land?.loaded && approxEq(land.diff_mult, landExp.diff_mult, 0.01) &&
      approxEq(land.spec_def, landExp.spec_def, 0.002) && approxEq(land.wet_rgh, landExp.wet_rgh, 0.01) &&
      approxEq(land.far_sand, landExp.far_sand, 0.5)),
    land ? `diff=${land.diff_mult} spec=${land.spec_def} wet=${land.wet_rgh} sand=${land.far_sand}` : "missing",
  );

  // 7. MM_CheapDistantWater cooked cb3
  const wat = bGpu?.mm_cheap_distant_water_cb3;
  const watExp = bExp.mm_cheap_distant_water_cb3;
  add(
    "pose.footpaw_beach.mm_cheap_distant_water_cb3",
    Boolean(wat?.loaded && approxVec(wat.var_b, watExp.var_b, 0.005) && approxVec(wat.macro, watExp.macro, 0.01) &&
      approxEq(wat.tile_a, watExp.tile_a, 0.1) && approxEq(wat.spec, watExp.spec, 0.01) && approxEq(wat.rough, watExp.rough, 0.01)),
    wat ? `tile_a=${wat.tile_a} spec=${wat.spec} rough=${wat.rough}` : "missing",
  );

  // 8. DeferredLight noon sun
  const dl = bGpu?.deferred_light;
  const dlExp = bExp.deferred_light;
  add(
    "pose.footpaw_beach.deferred_light_sun",
    Boolean(dl && dl.shadow_enabled === true && approxEq(dl.dir_mult, dlExp.dir_mult, 0.05) &&
      approxVec(dl.sun_dir, dlExp.sun_dir, 0.01) && approxVec(dl.sun_radiance_rgb, dlExp.sun_radiance_rgb, 1.0)),
    dl ? `dir_mult=${dl.dir_mult} shadow=${dl.shadow_enabled}` : "missing",
  );

  // 9. SkyLight IBL & 4-band SH
  const sl = bGpu?.skylight;
  const slExp = bExp.skylight;
  add(
    "pose.footpaw_beach.skylight_ibl_sh",
    Boolean(sl && approxEq(sl.capture_ibl_intensity, slExp.capture_ibl_intensity, 0.02) &&
      approxVec(sl.sh_r, slExp.sh_r, 0.05) && approxVec(sl.sh_g, slExp.sh_g, 0.05) && approxVec(sl.sh_b, slExp.sh_b, 0.05)),
    sl ? `ibl=${sl.capture_ibl_intensity}` : "missing",
  );

  // 10. AtmosphericFog
  const af = bGpu?.atmospheric_fog;
  const afExp = bExp.atmospheric_fog;
  add(
    "pose.footpaw_beach.atmospheric_fog",
    Boolean(af && approxEq(af.eff_fog_mult, afExp.eff_fog_mult, 0.02) &&
      approxEq(af.eff_dist_scale, afExp.eff_dist_scale, 0.02) && approxEq(af.eff_start_km, afExp.eff_start_km, 0.01) &&
      approxVec(af.sky_rad_rgb, afExp.sky_rad_rgb, 2.0)),
    af ? `fog_mult=${af.eff_fog_mult} start_km=${af.eff_start_km}` : "missing",
  );

  // 11. EyeAdaptation
  const ea = bGpu?.eye_adaptation;
  const eaExp = bExp.eye_adaptation;
  add(
    "pose.footpaw_beach.eye_adaptation",
    Boolean(ea && approxEq(ea.low_pct, eaExp.low_pct, 0.02) && approxEq(ea.high_pct, eaExp.high_pct, 0.02) &&
      approxEq(ea.ae_min, eaExp.ae_min, 0.01) && approxEq(ea.ae_max, eaExp.ae_max, 0.1) &&
      approxEq(ea.speed_up, eaExp.speed_up, 0.1) && approxEq(ea.speed_down, eaExp.speed_down, 0.1)),
    ea ? `ae_min=${ea.ae_min} ae_max=${ea.ae_max}` : "missing",
  );

  // 12. Tonemap film curve
  const tm = bGpu?.tonemap;
  const tmExp = bExp.tonemap;
  add(
    "pose.footpaw_beach.tonemap_film_curve",
    Boolean(tm && approxEq(tm.sat, tmExp.sat, 0.02) && approxEq(tm.contrast, tmExp.contrast, 0.01) &&
      approxEq(tm.bloom_int, tmExp.bloom_int, 0.05) && approxEq(tm.bloom_thr, tmExp.bloom_thr, 0.05) &&
      approxEq(tm.vignette, tmExp.vignette, 0.02) && approxEq(tm.eff_expo, tmExp.eff_expo, 0.02) &&
      approxVec(tm.film_cm0_cd2_cm1_ch3, tmExp.film_cm0_cd2_cm1_ch3, 0.02) && approxVec(tm.film_ch1_ch2, tmExp.film_ch1_ch2, 0.02)),
    tm ? `sat=${tm.sat} bloom=${tm.bloom_int} vig=${tm.vignette}` : "missing",
  );

  // 13. Tonemap 3D color grading LUT strip (honest gap if false)
  add(
    "pose.footpaw_beach.tonemap_lut_strip",
    Boolean(tm?.lut_strip_loaded === true),
    `lut_strip_loaded=${tm?.lut_strip_loaded ?? false}`,
  );

  // 14. World slice real cooked UMAP geometry
  const ws = beach.expected_world_slice;
  add(
    "pose.footpaw_beach.world_slice_geometry",
    bRun.tiles >= ws.min_tiles && bRun.propBatches >= ws.min_prop_batches &&
      bRun.propInstances >= ws.min_prop_instances && bRun.drawnTris >= ws.min_drawn_tris,
    `tiles=${bRun.tiles} batches=${bRun.propBatches} instances=${bRun.propInstances} tris=${bRun.drawnTris}`,
  );

  // 15. Zero handwritten shaders & zero WebGPU validation errors
  add(
    "pose.footpaw_beach.zero_handwritten_shaders",
    bRun.rc === 0 && bRun.handwrittenCount === 0 && bRun.wgpuErrors === 0,
    `handwritten=${bRun.handwrittenCount} wgpu_errors=${bRun.wgpuErrors}`,
  );

  // 16. Footpaw ocean SkyLight IBL & EyeAdaptation parity (100% deterministic; live FPS stays informational)
  const oSl = oGpu?.skylight;
  const oEa = oGpu?.eye_adaptation;
  add(
    "pose.footpaw_ocean.skylight_and_eye_adaptation",
    Boolean(oSl && approxEq(oSl.capture_ibl_intensity, oExp.skylight.capture_ibl_intensity, 0.02) &&
      oEa && approxEq(oEa.ae_min, oExp.eye_adaptation.ae_min, 0.01) && approxEq(oEa.ae_max, oExp.eye_adaptation.ae_max, 0.1)),
    oSl ? `ibl=${oSl.capture_ibl_intensity} ae_min=${oEa?.ae_min}` : "missing",
  );

  // 17. Second locked pose: footpaw-ocean camera & all 23 cooked DXBC passes
  const all23 = Object.keys(oExp.passes_ready);
  const oPasses = checkPasses(oGpu, all23);
  add(
    "pose.footpaw_ocean.camera_and_passes",
    Boolean(oRun.rc === 0 && oGpu && oGpu.resolution?.[0] === ocean.width && oGpu.resolution?.[1] === ocean.height && oPasses.ok),
    oPasses.detail,
  );

  // 18. Footpaw ocean water + lighting + fog parity
  const oWat = oGpu?.mm_cheap_distant_water_cb3;
  const oDl = oGpu?.deferred_light;
  const oAf = oGpu?.atmospheric_fog;
  add(
    "pose.footpaw_ocean.ocean_water_and_lighting",
    Boolean(oWat?.loaded && approxEq(oWat.tile_a, oExp.mm_cheap_distant_water_cb3.tile_a, 0.1) &&
      oDl?.shadow_enabled === true && approxVec(oDl.sun_dir, oExp.deferred_light.sun_dir, 0.01) &&
      oAf && approxEq(oAf.eff_fog_mult, oExp.atmospheric_fog.eff_fog_mult, 0.02)),
    oWat ? `water_loaded=${oWat.loaded} sun_shadow=${oDl?.shadow_enabled}` : "missing",
  );

  // 19. Footpaw ocean tonemap film curve & UMAP world slice geometry (100% deterministic)
  const oTm = oGpu?.tonemap;
  const oWs = ocean.expected_world_slice;
  add(
    "pose.footpaw_ocean.tonemap_and_world_slice",
    Boolean(oTm && approxEq(oTm.sat, oExp.tonemap.sat, 0.02) && approxEq(oTm.vignette, oExp.tonemap.vignette, 0.02) &&
      oRun.tiles >= oWs.min_tiles && oRun.propBatches >= oWs.min_prop_batches && oRun.propInstances >= oWs.min_prop_instances && oRun.drawnTris >= oWs.min_drawn_tris),
    oTm ? `sat=${oTm.sat} tiles=${oRun.tiles} tris=${oRun.drawnTris}` : "missing",
  );

  // 20. Pure-Blood C FFI budget (<= 800 non-vendored C lines)
  const cLines = countNonVendoredCLines();
  add(
    "client.pure_blood_c_budget",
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
  };

  if (jsonMode) {
    console.log(JSON.stringify({ client: "OpenARK client", matched, total, elapsed_ms: elapsedMs, telemetry, features }));
    return;
  }

  console.log(`OpenARK client: ${matched} of ${total} recorded features match (${(elapsedMs / 1000).toFixed(2)}s; info fps: beach=${telemetry.beach_fps}/${telemetry.beach_stock_fps}, ocean=${telemetry.ocean_fps}/${telemetry.ocean_stock_fps})`);
  if (verbose) {
    for (const f of features) {
      console.log(`  [${f.pass ? "PASS" : "FAIL"}] ${f.id} — ${f.detail}`);
    }
  }
}

main();

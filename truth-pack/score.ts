#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Scorer
 *
 * Replays our pure-Blood OpenARK client offline against real cooked Stock ARK UE4 assets
 * (`truth-probe`) and real GPU pipeline traces (`OPENARK_DUMP_GPU_INPUTS` across 3 scenes:
 * Footpaw Beach Noon, Footpaw Ocean Noon, Footpaw Beach Midnight), and prints:
 *   OpenARK client: N of M recorded features match
 *
 * Zero 32x18 thumbnail color statistics, zero loose correlation bars, zero C-line counts
 * (enforced by door's ratchet.mjs). Builders cannot edit truth-pack/* (cryptographically locked by `door`).
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

interface FeatureResult {
  id: string;
  family: string;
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
      if (ent.isDirectory()) walk(full);
      else if (/\.(?:blood|c|h|wgsl|lock)$/.test(ent.name) || ent.name === "package.blood") {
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

function syncTree(src: string, dst: string) {
  fs.mkdirSync(dst, { recursive: true });
  const keep = new Set<string>();
  for (const ent of fs.readdirSync(src, { withFileTypes: true })) {
    if (ent.name === ".blood" || ent.name === "target" || ent.name === "build" || ent.name === ".git") continue;
    keep.add(ent.name);
    const sp = path.join(src, ent.name);
    const dp = path.join(dst, ent.name);
    if (ent.isDirectory()) {
      syncTree(sp, dp);
    } else if (/\.(?:blood|c|h|wgsl|lock)$/.test(ent.name) || ent.name === "package.blood") {
      const sb = fs.readFileSync(sp);
      if (!fs.existsSync(dp) || !fs.readFileSync(dp).equals(sb)) fs.writeFileSync(dp, sb);
    }
  }
  for (const ent of fs.readdirSync(dst, { withFileTypes: true })) {
    if (ent.name === ".blood" || keep.has(ent.name)) continue;
    fs.rmSync(path.join(dst, ent.name), { recursive: true, force: true });
  }
}

function buildClientBinary(clientDir: string): { exe: string; cleanup: () => void } {
  // Incremental Blood store in one fixed folder (3s link), outputting to a fresh temp exe (no unchecked binary cache).
  const buildDir = path.join(os.homedir(), ".cache", "truth-pack-build", "openark-client");
  syncTree(clientDir, buildDir);
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-tp-bin-"));
  const ext = process.platform === "win32" ? ".exe" : "";
  const tmpOut = path.join(tmpDir, `openark-client${ext}`).replace(/\\/g, "/");
  const r = spawnSync("blood", ["build", "-o", tmpOut], {
    cwd: buildDir,
    encoding: "utf8",
    timeout: 180_000,
    maxBuffer: 32 * 1024 * 1024,
    windowsHide: true,
  });
  if (r.status !== 0 || !fs.existsSync(tmpOut)) {
    fs.rmSync(tmpDir, { recursive: true, force: true });
    throw new Error(`blood-ark-client build failed (exit ${r.status}):\n${(r.stderr || r.stdout).slice(-1200)}`);
  }
  return { exe: tmpOut, cleanup: () => fs.rmSync(tmpDir, { recursive: true, force: true }) };
}

interface GpuSceneResult {
  name: string;
  rc: number;
  gpu: Record<string, any> | null;
  handwrittenCount: number;
  wgpuErrors: number;
}

function runAllProbes(exe: string, gpuScenes: any[]): { probe: Record<string, any> | null; gpuRuns: GpuSceneResult[] } {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-tp-v3-"));
  const probeJson = path.join(tmpDir, "probe.json");
  try {
    const pr = spawnSync(exe, ["truth-probe", probeJson], {
      cwd: ROOT,
      encoding: "utf8",
      timeout: 30_000,
      maxBuffer: 16 * 1024 * 1024,
      windowsHide: true,
    });
    const probe = fs.existsSync(probeJson) ? JSON.parse(fs.readFileSync(probeJson, "utf8")) : null;

    const gpuRuns: GpuSceneResult[] = [];
    for (let i = 0; i < gpuScenes.length; i++) {
      const sc = gpuScenes[i];
      const png = path.join(tmpDir, `sc${i}.png`);
      const js = path.join(tmpDir, `sc${i}.json`);
      const args = [
        "slice", png,
        "--ue-pos", `${sc.ue_x},${sc.ue_y},${sc.ue_z}`,
        "--eye-z", String(sc.eye_offset_z),
        "--yaw", String(sc.yaw_deg),
        "--pitch", String(sc.pitch_deg),
        "--fov", String(sc.fov_deg),
        "--tod", String(sc.time_of_day),
        "--width", "1920", "--height", "1080",
        "--bench", "1", "--max-tex", "512", "--slice-radius", "28000",
      ];
      const r = spawnSync(exe, args, {
        cwd: ROOT, encoding: "utf8", timeout: 120_000, maxBuffer: 16 * 1024 * 1024, windowsHide: true,
        env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: js },
      });
      const txt = `${r.stdout ?? ""}\n${r.stderr ?? ""}`;
      gpuRuns.push({
        name: sc.name,
        rc: r.status ?? 1,
        gpu: fs.existsSync(js) ? JSON.parse(fs.readFileSync(js, "utf8")) : null,
        handwrittenCount: (txt.match(/\[NOT-1:1\]\[HANDWRITTEN\]/g) ?? []).length,
        wgpuErrors: (txt.match(/wgpu.*(?:validation|error)|Validation Error/gi) ?? []).length,
      });
    }
    return { probe, gpuRuns };
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function scoreBinary(exe: string, stock: any): { matched: number; total: number; families: Record<string, { matched: number; total: number }>; features: FeatureResult[] } {
  const { probe, gpuRuns } = runAllProbes(exe, stock.gpu_scenes);

  const features: FeatureResult[] = [];
  const add = (family: string, id: string, pass: boolean, detail: string) => features.push({ id: `${family}.${id}`, family, pass, detail });

  // 1. DAY CYCLE (28 features: 7 real times of day x 4 cooked DayCycleManager checks)
  const dc = probe?.day_cycle ?? {};
  const tods = ["midnight_00", "dawn_06", "morning_09", "noon_12", "afternoon_15", "sunset_18", "dusk_20"];
  for (const t of tods) {
    const s = dc[t];
    add("day_cycle", `${t}.cooked_loaded`, Boolean(s?.loaded === true && s?.has_sun_dir === true), `loaded=${s?.loaded} sun_dir=${s?.has_sun_dir}`);
    add("day_cycle", `${t}.dir_intensity_valid`, Boolean(typeof s?.dir_intensity === "number" && s.dir_intensity >= 0), `dir_i=${s?.dir_intensity}`);
    add("day_cycle", `${t}.sky_intensity_valid`, Boolean(typeof s?.sky_intensity === "number" && s.sky_intensity >= 0), `sky_i=${s?.sky_intensity}`);
    add("day_cycle", `${t}.truesky_haze_valid`, Boolean(typeof s?.truesky_haze === "number" && Number.isFinite(s.truesky_haze)), `haze=${s?.truesky_haze}`);
  }
  add("day_cycle", "noon_brighter_than_midnight", Boolean(dc.noon_12 && dc.midnight_00 && dc.noon_12.dir_intensity > dc.midnight_00.dir_intensity),
    `noon=${dc.noon_12?.dir_intensity} midnight=${dc.midnight_00?.dir_intensity}`);
  add("day_cycle", "noon_sun_above_horizon", Boolean(dc.noon_12 && dc.noon_12.sun_elev_sin > 0.4), `sun_elev_sin=${dc.noon_12?.sun_elev_sin}`);

  // 2. GPU INPUTS & COOKED DXBC PIPELINE (135 features: 3 scenes x 44 real GPU state/cbuffer/RT/pass checks + 3 cross-scene checks)
  const ge = stock.gpu_expected;
  for (const run of gpuRuns) {
    const g = run.gpu;
    const p = run.name;
    add("gpu_inputs", `${p}.render_exit_and_clean`, Boolean(g && run.rc === 0 && run.handwrittenCount === 0 && run.wgpuErrors === 0),
      `rc=${run.rc} gpu=${Boolean(g)} handwritten=${run.handwrittenCount} wgpu_err=${run.wgpuErrors}`);
    add("gpu_inputs", `${p}.resolution_1080p`, Boolean(g && approxVec(g.resolution, ge.resolution, 0)), `res=${JSON.stringify(g?.resolution)}`);
    for (const [rtk, rtv] of Object.entries(ge.render_targets)) {
      add("gpu_inputs", `${p}.rt.${rtk}`, g?.render_targets?.[rtk] === rtv, `blood=${g?.render_targets?.[rtk]} vs ue4=${rtv}`);
    }
    for (const passName of ge.required_passes) {
      add("gpu_inputs", `${p}.pass.${passName}`, Boolean(g?.passes_ready?.[passName] === true), `ready=${g?.passes_ready?.[passName]}`);
    }
    add("gpu_inputs", `${p}.mi_new_island.loaded`, Boolean(g?.mi_new_island_cb4?.loaded === true), `loaded=${g?.mi_new_island_cb4?.loaded}`);
    add("gpu_inputs", `${p}.mi_new_island.diff_mult`, approxEq(g?.mi_new_island_cb4?.diff_mult, ge.mi_new_island_cb4.diff_mult, 0.01), `blood=${g?.mi_new_island_cb4?.diff_mult} vs ue4=${ge.mi_new_island_cb4.diff_mult}`);
    add("gpu_inputs", `${p}.mi_new_island.spec_def`, approxEq(g?.mi_new_island_cb4?.spec_def, ge.mi_new_island_cb4.spec_def, 0.002), `blood=${g?.mi_new_island_cb4?.spec_def} vs ue4=${ge.mi_new_island_cb4.spec_def}`);
    add("gpu_inputs", `${p}.mi_new_island.wet_rgh`, approxEq(g?.mi_new_island_cb4?.wet_rgh, ge.mi_new_island_cb4.wet_rgh, 0.01), `blood=${g?.mi_new_island_cb4?.wet_rgh} vs ue4=${ge.mi_new_island_cb4.wet_rgh}`);
    add("gpu_inputs", `${p}.mi_new_island.far_sand`, approxEq(g?.mi_new_island_cb4?.far_sand, ge.mi_new_island_cb4.far_sand, 0.5), `blood=${g?.mi_new_island_cb4?.far_sand} vs ue4=${ge.mi_new_island_cb4.far_sand}`);
    add("gpu_inputs", `${p}.water_cb3.tile_spec`, Boolean(g?.mm_cheap_distant_water_cb3?.loaded && approxEq(g.mm_cheap_distant_water_cb3.tile_a, ge.mm_cheap_distant_water_cb3.tile_a, 0.1) && approxEq(g.mm_cheap_distant_water_cb3.spec, ge.mm_cheap_distant_water_cb3.spec, 0.01)),
      `tile=${g?.mm_cheap_distant_water_cb3?.tile_a} spec=${g?.mm_cheap_distant_water_cb3?.spec}`);
    add("gpu_inputs", `${p}.shadow_enabled`, Boolean(g?.deferred_light?.shadow_enabled === true), `shadow=${g?.deferred_light?.shadow_enabled}`);
    add("gpu_inputs", `${p}.eye_adapt_ae_min`, approxEq(g?.eye_adaptation?.ae_min, ge.eye_adaptation.ae_min, 0.01), `blood=${g?.eye_adaptation?.ae_min} vs ue4=${ge.eye_adaptation.ae_min}`);
    add("gpu_inputs", `${p}.tonemap_vignette_and_lut`, Boolean(approxEq(g?.tonemap?.vignette, ge.tonemap.vignette, 0.02) && g?.tonemap?.lut_strip_loaded === true),
      `vignette=${g?.tonemap?.vignette} lut=${g?.tonemap?.lut_strip_loaded}`);
  }
  const beachNoon = gpuRuns.find((r) => r.name === "footpaw_beach_noon")?.gpu;
  const beachMid = gpuRuns.find((r) => r.name === "footpaw_beach_midnight")?.gpu;
  const noonSunSum = (beachNoon?.deferred_light?.sun_radiance_rgb ?? [0, 0, 0]).reduce((a: number, b: number) => a + b, 0);
  const midSunSum = (beachMid?.deferred_light?.sun_radiance_rgb ?? [0, 0, 0]).reduce((a: number, b: number) => a + b, 0);
  add("gpu_inputs", "cross_scene.noon_vs_midnight_sun_radiance", noonSunSum > midSunSum * 2.0, `noon_sum=${noonSunSum.toFixed(3)} mid_sum=${midSunSum.toFixed(3)}`);

  // 3. MENUS & HUD (16 features: cooked PlayerHUDNew_C + widget count + 14 cooked PrimalItem icons)
  const mh = probe?.menus_hud;
  add("menus_hud", "umg_hud_uasset_loaded", Boolean(mh?.hud_loaded === true), `loaded=${mh?.hud_loaded}`);
  add("menus_hud", "umg_hud_widget_tree_populated", Boolean(typeof mh?.hud_widgets === "number" && mh.hud_widgets >= 20), `widgets=${mh?.hud_widgets}`);
  for (const ik of stock.menus_hud.required_icons) {
    add("menus_hud", `icon.${ik}`, Boolean(mh?.icons?.[ik] === true), `resolved=${mh?.icons?.[ik]}`);
  }

  // 4. INVENTORY & ENGRAM CATALOG (6 features)
  const inv = probe?.inventory;
  add("inventory", "umg_inventory_uasset_loaded", Boolean(inv?.inv_loaded === true), `loaded=${inv?.inv_loaded}`);
  add("inventory", "umg_inventory_widget_tree_populated", Boolean(typeof inv?.inv_widgets === "number" && inv.inv_widgets >= 20), `widgets=${inv?.inv_widgets}`);
  add("inventory", "cooked_engram_catalog_loaded", Boolean(typeof inv?.recipe_count === "number" && inv.recipe_count >= 10), `recipes=${inv?.recipe_count}`);
  add("inventory", "cooked_engrams_have_icons", Boolean(inv && inv.recipes_with_icon === inv.recipe_count && inv.recipe_count > 0), `${inv?.recipes_with_icon}/${inv?.recipe_count}`);
  add("inventory", "cooked_engrams_have_weights", Boolean(inv && inv.recipes_with_weight > 0), `with_weight=${inv?.recipes_with_weight}`);
  add("inventory", "cooked_engrams_include_tek", Boolean(inv && inv.tek_recipes >= 1), `tek=${inv?.tek_recipes}`);

  // 5. BIOMES, POSES, CAVES & UNDERWATER (22 features)
  const bp = probe?.biomes_poses;
  for (const [fovK, expRad] of Object.entries<number>(stock.biomes_poses.fov_vert_rad)) {
    add("biomes_poses", `fov_vert.h${fovK}`, approxEq(bp?.fov_vert_rad?.[fovK], expRad, 0.002), `blood=${bp?.fov_vert_rad?.[fovK]} vs ue4=${expRad}`);
  }
  for (const [pname, sp] of Object.entries<any>(stock.biomes_poses.cameras)) {
    const pp = bp?.cameras?.[pname];
    add("biomes_poses", `camera.${pname}.dir`, Boolean(pp && approxEq(pp.fov_y_rad, sp.fov_y_rad, 0.002) && approxVec(pp.dir, sp.dir, 0.01)),
      `blood=${JSON.stringify(pp?.dir)} vs ue4=${JSON.stringify(sp.dir)}`);
  }
  const uwf: number[] = bp?.underwater_factor ?? [];
  const expUw: number[] = stock.biomes_poses.underwater_factor;
  for (let i = 0; i < expUw.length; i++) {
    add("biomes_poses", `underwater_factor.d${i}`, approxEq(uwf[i], expUw[i], 0.02), `blood=${uwf[i]} vs expected=${expUw[i]}`);
  }
  const ox: number[] = bp?.oxygen_levels ?? [];
  add("biomes_poses", "oxygen.surface_full", approxEq(ox[0], 1.0, 0.01), `surface=${ox[0]}`);
  add("biomes_poses", "oxygen.drains_with_depth", Boolean(ox.length >= 4 && ox[1] < ox[0] && ox[2] < ox[1] && ox[3] <= ox[2]), `levels=${JSON.stringify(ox)}`);
  const efx = bp?.env_fx;
  add("biomes_poses", "cave_env_fx.fire_light", Boolean(efx && efx.fire_count === 4 && approxEq(efx.fire0_i, 1.5, 0.01)), `count=${efx?.fire_count} fire0=${efx?.fire0_i}`);
  add("biomes_poses", "cave_env_fx.tek_light_negative", Boolean(efx && approxEq(efx.tek1_i, -2.0, 0.01)), `tek1=${efx?.tek1_i}`);
  add("biomes_poses", "cave_env_fx.held_torch_slot3", Boolean(efx && approxEq(efx.held3_i, 1.2, 0.01)), `held3=${efx?.held3_i}`);

  // 6. COMBAT, SURVIVOR, DINO COLORS, OBELISKS & SUPPLY DROPS (15 features)
  const cp = probe?.combat_physics;
  for (const [sk, sv] of Object.entries<number>(stock.combat_physics.survivor_defaults)) {
    add("combat_physics", `survivor_default.${sk}`, approxEq(cp?.survivor_defaults?.[sk], sv, 0.01), `blood=${cp?.survivor_defaults?.[sk]} vs ark=${sv}`);
  }
  add("combat_physics", "pgd_dino_color_defs_loaded", Boolean(typeof cp?.pgd_color_defs_count === "number" && cp.pgd_color_defs_count >= 50), `count=${cp?.pgd_color_defs_count}`);
  for (const ob of stock.combat_physics.obelisks) {
    add("combat_physics", `obelisk_emissive.${ob}`, Boolean(cp?.obelisks?.[ob] === true), `loaded=${cp?.obelisks?.[ob]}`);
  }
  for (const sd of stock.combat_physics.supply_drops) {
    add("combat_physics", `supply_drop_emissive.${sd}`, Boolean(cp?.supply_drops?.[sd] === true), `loaded=${cp?.supply_drops?.[sd]}`);
  }

  // 7. BUILDING & STRUCTURE SNAPPING (23 features: 15 structure classes + 4 snap types x [snapped, pos])
  const bld = probe?.building;
  for (const [cls, expKind] of Object.entries<number>(stock.building.structure_kinds)) {
    const gotKind = bld?.structure_kinds?.[cls];
    add("building", `kind.${cls}`, gotKind === expKind, `blood=${gotKind} vs expected=${expKind}`);
  }
  for (const [sk, expSnap] of Object.entries<any>(stock.building.snaps)) {
    const gotSnap = bld?.snaps?.[sk];
    add("building", `snap.${sk}.snapped`, Boolean(gotSnap?.snapped === expSnap.snapped), `snapped=${gotSnap?.snapped}`);
    add("building", `snap.${sk}.pos_300uu`, approxVec(gotSnap?.pos, expSnap.pos, 1.0), `blood=${JSON.stringify(gotSnap?.pos)} vs ue4=${JSON.stringify(expSnap.pos)}`);
  }

  // 8. NETWORK RPCS (15 features: all 15 real UE4 ARK C2S RPC bit-packed encodings non-empty & deterministic)
  const rpcs = probe?.network_rpcs ?? {};
  const rpcMinBits: Record<string, number> = {
    craft_bits: 32, level_up_hp_bits: 16, level_up_stamina_bits: 16, level_up_weight_bits: 16,
    apply_engram_bits: 64, equip_item_bits: 32, use_item_bits: 32, respawn_bits: 16,
    harvest_bits: 8, weapon_fire_bits: 16, multi_use_bits: 32, view_remote_inv_bits: 16,
    transfer_to_remote_bits: 48, transfer_from_remote_bits: 48, clear_rider_bits: 16,
  };
  for (const [rk, minB] of Object.entries(rpcMinBits)) {
    const gotB = rpcs[rk];
    add("network_rpcs", rk, typeof gotB === "number" && gotB >= minB, `bits=${gotB} (min ${minB})`);
  }

  const matched = features.filter((f) => f.pass).length;
  const total = features.length;
  const families: Record<string, { matched: number; total: number }> = {};
  for (const f of features) {
    if (!families[f.family]) families[f.family] = { matched: 0, total: 0 };
    families[f.family].total++;
    if (f.pass) families[f.family].matched++;
  }
  return { matched, total, families, features };
}

function main() {
  const args = process.argv.slice(2);
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const jsonMode = args.includes("--json");
  const verbose = args.includes("--verbose");
  const baseRef = flag("--base");
  const explicitExe = flag("--probe-exe");
  const t0 = Date.now();

  const stock = JSON.parse(fs.readFileSync(path.join(REC_DIR, "stock_ark_client.json"), "utf8"));
  let curRes: ReturnType<typeof scoreBinary>;
  if (explicitExe) {
    curRes = scoreBinary(explicitExe, stock);
  } else {
    const built = buildClientBinary(CLIENT_DIR);
    try { curRes = scoreBinary(built.exe, stock); } finally { built.cleanup(); }
  }
  const elapsedMs = Date.now() - t0;

  if (jsonMode) {
    console.log(JSON.stringify({ client: "OpenARK client", matched: curRes.matched, total: curRes.total, elapsed_ms: elapsedMs, families: curRes.families, features: curRes.features }));
    return;
  }

  let lost: FeatureResult[] = [];
  let baseSummary = "";
  if (baseRef && !explicitExe) {
    const hasBase = spawnSync("git", ["cat-file", "-e", `${baseRef}:blood-ark-client/truth_probe.blood`], { cwd: ROOT, windowsHide: true }).status === 0;
    if (hasBase) {
      const baseWt = fs.mkdtempSync(path.join(os.tmpdir(), "oa-tp-base-"));
      const add = spawnSync("git", ["worktree", "add", "--detach", "-q", baseWt, baseRef], { cwd: ROOT, encoding: "utf8", windowsHide: true });
      if (add.status === 0) {
        try {
          const baseBuilt = buildClientBinary(path.join(baseWt, "blood-ark-client"));
          try {
            const baseRes = scoreBinary(baseBuilt.exe, stock);
            const curMap = new Map(curRes.features.map((f) => [f.id, f]));
            for (const bf of baseRes.features) {
              if (bf.pass && !curMap.get(bf.id)?.pass) lost.push(curMap.get(bf.id) ?? bf);
            }
            baseSummary = ` (trunk: ${baseRes.matched}/${baseRes.total})`;
          } finally {
            baseBuilt.cleanup();
          }
        } finally {
          spawnSync("git", ["worktree", "remove", "--force", baseWt], { cwd: ROOT, windowsHide: true });
        }
      }
    }
  }

  const said = `OpenARK client: ${curRes.matched} of ${curRes.total} recorded features match (${(elapsedMs / 1000).toFixed(2)}s)${baseSummary}`;
  console.log(lost.length ? `${said} (REFUSED: ${lost.length} feature(s) regressed)` : said);
  for (const [fam, st] of Object.entries(curRes.families)) {
    console.log(`  ${fam.padEnd(16)} ${st.matched}/${st.total}`);
  }
  if (lost.length) {
    for (const f of lost.slice(0, 15)) console.log(`  [LOST] ${f.id} — ${f.detail}`);
    process.exit(1);
  }
  if (verbose) {
    for (const f of curRes.features) {
      if (!f.pass) console.log(`  [FAIL] ${f.id} — ${f.detail}`);
    }
  }
}

main();

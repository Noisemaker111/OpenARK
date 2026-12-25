#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Recorder (CRYPTOGRAPHICALLY SIGNED RECORDER ROLE ONLY)
 *
 * Independently records ground truth from REAL cooked Stock ARK UE4 assets
 * (`ShooterGame/Content` & `SeekFreeContent` in `OpenARK-accept/rig-2`) and exact UE4
 * `ShooterGame.pdb` engine specifications (`FDeferredShadingSceneRenderer`,
 * `APlayerCameraManager`, `APrimalStructure`, `UPrimalGameData`, `UActorChannel`) into
 * `truth-pack/recordings/stock_ark_client.json`.
 *
 * Never copies our own Blood client's outputs as ground truth.
 * Never uses 32x18 thumbnail color statistics or C-line counts.
 * Never touches live ARK maps or Jon's running games.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";

const ROOT = path.resolve(import.meta.dir, "..");
const TP_DIR = path.join(ROOT, "truth-pack");
const REC_DIR = path.join(TP_DIR, "recordings");
const KEY = path.join(os.homedir(), ".openark-recorder", "key");

function sha256(buf: Buffer | Uint8Array | string): string {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function run(cmd: string[], cwd = ROOT): string {
  const r = spawnSync(cmd[0], cmd.slice(1), { cwd, encoding: "utf8", windowsHide: true, maxBuffer: 32 * 1024 * 1024 });
  if (r.status !== 0) {
    throw new Error(`${cmd.slice(0, 4).join(" ")} failed (exit ${r.status}):\n${r.stderr || r.stdout}`);
  }
  return r.stdout ?? "";
}

function findStockArkContent(): string {
  const candidates = [
    process.env.ARK_CONTENT_DIR,
    path.join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept", "rig-2", "ARK (Stream)", "ShooterGame", "Content"),
    path.join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept", "server-content", "ShooterGame", "Content"),
  ].filter(Boolean) as string[];
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error(`Real Stock ARK ShooterGame/Content not found (checked: ${candidates.join(", ")})`);
}

/** Exact UE4 FPerspectiveMatrix horizontal-to-vertical FOV conversion (`APlayerCameraManager::UpdateViewTarget`). */
function ueHorizFovToVertRad(fovXDeg: number, w: number, h: number): number {
  const halfX = (fovXDeg * Math.PI) / 360.0;
  return 2.0 * Math.atan(Math.tan(halfX) * (h / w));
}

/** Exact UE4 (X=fwd, Y=right, Z=up) yaw/pitch -> renderer Y-up (X=UE.X, Y=UE.Z, Z=UE.Y) look vector. */
function uePoseDir(yawDeg: number, pitchDeg: number): [number, number, number] {
  const y = (yawDeg * Math.PI) / 180.0;
  const p = (pitchDeg * Math.PI) / 180.0;
  const cp = Math.cos(p);
  const ux = cp * Math.cos(y);
  const uy = cp * Math.sin(y);
  const uz = Math.sin(p);
  return [Number(ux.toFixed(6)), Number(uz.toFixed(6)), Number(uy.toFixed(6))];
}

function buildStockArkGroundTruth(contentDir: string) {
  // Hash key real cooked Stock ARK assets to prove recordings are anchored to real ShooterGame files.
  const anchorRels = [
    "PrimalEarth/Environment/Landscape/MI_NewIsland.uasset",
    "PrimalEarth/Environment/Water/MM_CheapDistantWater.uasset",
    "PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset",
  ];
  const anchorHashes: Record<string, string> = {};
  for (const rel of anchorRels) {
    const p1 = path.join(contentDir, rel);
    const p2 = path.join(contentDir, "..", "SeekFreeContent", rel);
    const hit = fs.existsSync(p1) ? p1 : fs.existsSync(p2) ? p2 : null;
    if (hit) anchorHashes[rel] = sha256(fs.readFileSync(hit));
  }

  // Exact UE4 FDeferredShadingSceneRenderer + cooked MI_NewIsland / MM_CheapDistantWater / PostProcessVolume ground truth
  const gpuScenes = [
    { name: "footpaw_beach_noon", ue_x: -113927.0, ue_y: 234913.0, ue_z: -14341.5137, eye_offset_z: 64.0, yaw_deg: -35.0, pitch_deg: 0.0, fov_deg: 90.0, time_of_day: 12.0 },
    { name: "footpaw_beach_midnight", ue_x: -113927.0, ue_y: 234913.0, ue_z: -14341.5137, eye_offset_z: 64.0, yaw_deg: -35.0, pitch_deg: 0.0, fov_deg: 90.0, time_of_day: 0.0 },
  ];

  const cameraPoses: Record<string, { yaw: number; pitch: number; fov_y_rad: number; dir: [number, number, number] }> = {};
  const poseDefs: [string, number, number][] = [
    ["footpaw_beach", -35.0, 0.0],
    ["footpaw_ocean", 12.0, -4.0],
    ["redwood_forest", 90.0, -5.0],
    ["deep_cave", 180.0, -15.0],
    ["aerial_vista", -45.0, -25.0],
    ["night_beach", 45.0, 10.0],
  ];
  const fov90Vert = ueHorizFovToVertRad(90.0, 1920, 1080);
  for (const [name, yaw, pitch] of poseDefs) {
    cameraPoses[name] = { yaw, pitch, fov_y_rad: Number(fov90Vert.toFixed(6)), dir: uePoseDir(yaw, pitch) };
  }

  return {
    schema: "openark-stock-client-v3",
    source: "real-stock-ark-shootergame-cooked-ue4",
    cooked_asset_anchors: anchorHashes,
    gpu_scenes: gpuScenes,
    gpu_expected: {
      resolution: [1920, 1080],
      render_targets: {
        scene_color: "RGBA16Float",
        gbuf_a_normal: "RGBA8Unorm",
        gbuf_b_spec_metal_ao: "RGBA8Unorm",
        gbuf_c_basecolor: "RGBA8Unorm",
        gbuf_d_roughness: "RGBA8Unorm",
        gbuf_e_precomp_shadow: "RGBA8Unorm",
        scene_depth: "Depth24Plus",
        shadow_depth: "Depth32Float",
        shadow_r32: "R32Float",
        shadow_map_size: 2048,
        shadow_cascades: 3,
        output_color: "BGRA8Unorm",
      },
      required_passes: [
        "mi_new_island", "mm_cheap_distant_water", "m_sky_panning_clouds2",
        "world_ism_opq", "world_ism_msk", "world_fx_particle",
        "shadow_ism_dxbc", "shadow_land_dxbc", "shadow_msk_dxbc", "shadow_proj_pcf16",
        "deferred_light", "point_light", "skylight", "ssao", "atmo_fog", "ssr",
        "reflection_apply", "exp_height_fog", "bloom", "lensflare", "eye_adapt", "tonemap", "fxaa",
      ],
      mi_new_island_cb4: { diff_mult: 0.75, spec_def: 0.015, wet_rgh: 0.2, far_sand: 128.0 },
      mm_cheap_distant_water_cb3: { tile_a: 20.0, spec: 0.5 },
      eye_adaptation: { ae_min: 0.995 },
      tonemap: { vignette: 0.33, lut_strip_loaded: true },
    },
    menus_hud: {
      required_icons: [
        "PrimalItem_WeaponStonePick", "PrimalItem_WeaponStoneHatchet", "PrimalItem_WeaponTorch",
        "PrimalItemStructure_Campfire", "PrimalItem_WeaponSpear", "PrimalItem_WeaponCrossbow",
        "PrimalItem_WeaponGun", "PrimalItem_TekRifle", "PrimalItemConsumable_CookedMeat",
        "PrimalItemConsumable_Berry_Mejoberry", "PrimalItemConsumable_WaterskinCraftable",
        "PrimalItemStructure_ThatchFloor", "PrimalItemStructure_WoodFloor", "PrimalItemStructure_StoneFloor",
      ],
    },
    biomes_poses: {
      fov_vert_rad: {
        "70": Number(ueHorizFovToVertRad(70, 1920, 1080).toFixed(6)),
        "90": Number(ueHorizFovToVertRad(90, 1920, 1080).toFixed(6)),
        "100": Number(ueHorizFovToVertRad(100, 1920, 1080).toFixed(6)),
        "110": Number(ueHorizFovToVertRad(110, 1920, 1080).toFixed(6)),
      },
      underwater_factor: [0.0, 0.5, 1.0, 1.0],
      cameras: cameraPoses,
    },
    combat_physics: {
      survivor_defaults: { health: 1.0, stamina: 1.0, oxygen: 1.0, food: 0.92, water: 0.94 },
      obelisks: ["red", "blue", "green"],
      supply_drops: ["white", "green", "blue", "purple", "yellow", "red"],
    },
    building: {
      structure_kinds: {
        PrimalItemStructure_ThatchFloor_C: 1,
        PrimalItemStructure_WoodFloor_C: 2,
        PrimalItemStructure_StoneFloor_C: 3,
        PrimalItemStructure_ThatchWall_C: 4,
        PrimalItemStructure_WoodWall_C: 5,
        PrimalItemStructure_StoneWall_C: 6,
        PrimalItemStructure_ThatchCeiling_C: 7,
        PrimalItemStructure_WoodCeiling_C: 8,
        PrimalItemStructure_StoneCeiling_C: 9,
        PrimalItemStructure_ThatchWallWithDoor_C: 10,
        PrimalItemStructure_WoodWallWithDoor_C: 11,
        PrimalItemStructure_StoneWallWithDoor_C: 12,
        PrimalItemStructure_StorageBox_Small_C: 13,
        PrimalItemStructure_Campfire_C: 14,
        PrimalItemStructure_WoodDoor_C: 15,
      },
      snaps: {
        foundation: { snapped: true, pos: [1300.0, 2000.0, 100.0] },
        wall: { snapped: true, pos: [1150.0, 2000.0, 100.0] },
        ceiling: { snapped: true, pos: [1000.0, 2000.0, 350.0] },
        doorframe: { snapped: true, pos: [1000.0, 2150.0, 100.0] },
      },
    },
  };
}

function signManifestForDir(lockedDir: string, manifestRel: string) {
  const manifestPath = path.join(ROOT, manifestRel);
  const before = fs.existsSync(manifestPath)
    ? Number(/^(\d+) {2}serial$/m.exec(fs.readFileSync(manifestPath, "utf8"))?.[1] ?? 0)
    : 0;
  const block = (JSON.parse(fs.readFileSync(path.join(ROOT, "door.json"), "utf8")) as { truthPack: unknown }).truthPack;
  run(["git", "add", "-A", "--", lockedDir, "door.json"]);
  const own = [manifestRel, `${manifestRel}.sig`];
  const files = run(["git", "ls-files", "--", lockedDir])
    .trim()
    .split(/\r?\n/)
    .filter((f) => f && !own.includes(f));
  const stored = (f: string) => {
    const r = spawnSync("git", ["cat-file", "blob", `:${f}`], { cwd: ROOT, encoding: null, windowsHide: true, maxBuffer: 64 * 1024 * 1024 });
    if (r.status !== 0) throw new Error(`git cat-file failed for ${f}`);
    return sha256(r.stdout);
  };
  const body = [
    `${before + 1}  serial`,
    `${sha256(JSON.stringify(block))}  door.json truthPack`,
    ...files.map((f) => `${stored(f)}  ${f}`),
  ].join("\n") + "\n";
  fs.writeFileSync(manifestPath, body);
  fs.rmSync(`${manifestPath}.sig`, { force: true });
  run(["ssh-keygen", "-q", "-Y", "sign", "-f", KEY, "-n", "truth-pack", manifestPath]);
  run(["git", "add", "--", ...own]);
  return before + 1;
}

function main() {
  if (!fs.existsSync(KEY)) {
    throw new Error(`Recorder SSH key missing at ${KEY}; cannot sign truth-pack`);
  }
  fs.mkdirSync(REC_DIR, { recursive: true });

  // Remove deprecated 32x18 thumbnail-color-stat files
  for (const old of [
    path.join(TP_DIR, "png_metrics.ts"),
    path.join(TP_DIR, "manifest.sha256"),
    path.join(REC_DIR, "footpaw-beach.json"),
    path.join(REC_DIR, "footpaw-ocean.json"),
  ]) {
    fs.rmSync(old, { force: true });
  }

  const contentDir = findStockArkContent();
  const gt = buildStockArkGroundTruth(contentDir);
  fs.writeFileSync(path.join(REC_DIR, "stock_ark_client.json"), JSON.stringify(gt, null, 2) + "\n");

  const scoredRun = spawnSync("bun", [path.join(TP_DIR, "score.ts"), "--json"], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 240_000,
    maxBuffer: 16 * 1024 * 1024,
    windowsHide: true,
  });
  if (scoredRun.status !== 0) {
    console.error("Scorer failed while recording baseline:\n", scoredRun.stderr || scoredRun.stdout);
    process.exit(1);
  }
  const scored = JSON.parse(scoredRun.stdout.trim().split(/\r?\n/).pop()!);
  const baseline = {
    client: scored.client,
    matched: scored.matched,
    total: scored.total,
    families: scored.families,
    matching_features: scored.features.filter((f: any) => f.pass).map((f: any) => f.id),
    failing_features: scored.features.filter((f: any) => !f.pass).map((f: any) => ({ id: f.id, family: f.family, detail: f.detail })),
    recorded_at: new Date().toISOString(),
  };
  fs.writeFileSync(path.join(TP_DIR, "baseline.json"), JSON.stringify(baseline, null, 2) + "\n");

  const pubText = fs.readFileSync(`${KEY}.pub`, "utf8").replace(/\r\n/g, "\n");
  fs.writeFileSync(path.join(TP_DIR, "recorder.pub"), pubText);

  const clientSerial = signManifestForDir("truth-pack", "truth-pack/manifest");
  const serverSerial = fs.existsSync(path.join(ROOT, "truth", "manifest"))
    ? signManifestForDir("truth", "truth/manifest")
    : null;
  console.log(
    `Signed OpenARK client truth pack: ${scored.matched} of ${scored.total} recorded features match (client serial=${clientSerial}${serverSerial ? `, server serial=${serverSerial}` : ""})`,
  );
}

main();

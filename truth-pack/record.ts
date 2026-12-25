#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Recorder (SINGLE RECORDER ROLE ONLY)
 *
 * The ONLY script permitted to record stock ARK exact-pose ground truth and update
 * truth-pack/recordings/*, truth-pack/baseline.json, and truth-pack/manifest.sha256.
 * Requires DOOR_RECORDER_ROLE=1. Never touches live ARK maps or Jon's running games.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";

const ROOT = path.resolve(import.meta.dir, "..");
const TP_DIR = path.join(ROOT, "truth-pack");
const REC_DIR = path.join(TP_DIR, "recordings");

if (process.env.DOOR_RECORDER_ROLE !== "1") {
  console.error("REFUSED: truth-pack/record.ts requires DOOR_RECORDER_ROLE=1 (builders may not re-record or edit truth packs).");
  process.exit(1);
}

const PROOF_DIR = path.join(process.env.USERPROFILE ?? process.env.HOME ?? "", "Projects", "_proof", "blood-ark-client");

function loadJson(p: string): any {
  if (!fs.existsSync(p)) throw new Error(`Missing stock recording input: ${p}`);
  return JSON.parse(fs.readFileSync(p, "utf8"));
}

function sha256File(p: string): string {
  return crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex");
}

function main() {
  fs.mkdirSync(REC_DIR, { recursive: true });

  const beachPose = loadJson(path.join(PROOF_DIR, "s25-pose-footpaw-beach.json"));
  const oceanPose = loadJson(path.join(PROOF_DIR, "s25-pose-footpaw-ocean.json"));
  const beachGpu = loadJson(path.join(PROOF_DIR, "s50a-beach-gpu-inputs.json"));
  const oceanGpu = loadJson(path.join(PROOF_DIR, "s50a-ocean-gpu-inputs.json"));

  const beachRec = {
    name: beachPose.name,
    map: beachPose.map ?? "TheIsland",
    width: beachPose.width ?? 1920,
    height: beachPose.height ?? 1080,
    ue_x: beachPose.ue_x,
    ue_y: beachPose.ue_y,
    ue_z: beachPose.ue_z,
    eye_offset_z: beachPose.eye_offset_z ?? 64,
    yaw_deg: beachPose.yaw_deg,
    pitch_deg: beachPose.pitch_deg,
    fov_deg: beachPose.fov_deg ?? 90,
    time_of_day: beachPose.time_of_day ?? 12,
    stock_fps: beachPose.stock_fps,
    expected_gpu_inputs: beachGpu,
    expected_world_slice: {
      min_tiles: 80,
      min_prop_batches: 1000,
      min_prop_instances: 30000,
      min_drawn_tris: 5000000,
    },
  };

  const oceanRec = {
    name: oceanPose.name,
    map: oceanPose.map ?? "TheIsland",
    width: oceanPose.width ?? 1920,
    height: oceanPose.height ?? 1080,
    ue_x: oceanPose.ue_x,
    ue_y: oceanPose.ue_y,
    ue_z: oceanPose.ue_z,
    eye_offset_z: oceanPose.eye_offset_z ?? 64,
    yaw_deg: oceanPose.yaw_deg,
    pitch_deg: oceanPose.pitch_deg,
    fov_deg: oceanPose.fov_deg ?? 90,
    time_of_day: oceanPose.time_of_day ?? 12,
    stock_fps: oceanPose.stock_fps,
    expected_gpu_inputs: oceanGpu,
    expected_world_slice: {
      min_tiles: 80,
      min_prop_batches: 1000,
      min_prop_instances: 30000,
      min_drawn_tris: 3000000,
    },
  };

  fs.writeFileSync(path.join(REC_DIR, "footpaw-beach.json"), JSON.stringify(beachRec, null, 2) + "\n");
  fs.writeFileSync(path.join(REC_DIR, "footpaw-ocean.json"), JSON.stringify(oceanRec, null, 2) + "\n");

  // Run the scorer against current trunk to establish the locked non-dropping baseline.
  const run = spawnSync("bun", [path.join(TP_DIR, "score.ts"), "--json"], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 240_000,
    maxBuffer: 16 * 1024 * 1024,
    windowsHide: true,
  });
  if (run.status !== 0) {
    console.error("Scorer failed while recording baseline:\n", run.stderr || run.stdout);
    process.exit(1);
  }
  const scored = JSON.parse(run.stdout.trim().split(/\r?\n/).pop()!);
  const baseline = {
    client: scored.client,
    matched: scored.matched,
    total: scored.total,
    matching_features: scored.features.filter((f: any) => f.pass).map((f: any) => f.id),
    failing_features: scored.features.filter((f: any) => !f.pass).map((f: any) => ({ id: f.id, detail: f.detail })),
    recorded_at: new Date().toISOString(),
  };
  fs.writeFileSync(path.join(TP_DIR, "baseline.json"), JSON.stringify(baseline, null, 2) + "\n");

  // Generate immutable SHA-256 manifest of all locked truth-pack files.
  const lockedRelPaths = [
    "truth-pack/score.ts",
    "truth-pack/record.ts",
    "truth-pack/baseline.json",
    "truth-pack/recordings/footpaw-beach.json",
    "truth-pack/recordings/footpaw-ocean.json",
  ];
  const manifest = lockedRelPaths.map((rel) => `${sha256File(path.join(ROOT, rel))}  ${rel}`).join("\n") + "\n";
  fs.writeFileSync(path.join(TP_DIR, "manifest.sha256"), manifest);

  console.log(`Recorded OpenARK client truth pack: ${scored.matched} of ${scored.total} recorded features match`);
}

main();

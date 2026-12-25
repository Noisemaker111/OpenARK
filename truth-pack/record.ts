#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Recorder (CRYPTOGRAPHICALLY SIGNED RECORDER ROLE ONLY)
 *
 * Extracts ground-truth frame metrics directly from REAL Stock ARK (`ShooterGame.exe`)
 * 1920x1080 renders captured at locked poses on the hidden accept rig (`rig-2`),
 * runs the scorer to record the honest baseline, and signs `truth-pack/manifest`
 * (and `truth/manifest` if `door.json` changed) with `~/.openark-recorder/key`.
 *
 * Never copies our own Blood client's `gpu_trace.blood` outputs as ground truth.
 * Never touches live ARK maps or Jon's running games.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { computeFrameMetrics } from "./png_metrics.ts";

const ROOT = path.resolve(import.meta.dir, "..");
const TP_DIR = path.join(ROOT, "truth-pack");
const REC_DIR = path.join(TP_DIR, "recordings");
const KEY = path.join(os.homedir(), ".openark-recorder", "key");
const PROOF_DIR = path.join(os.homedir(), "Projects", "_proof", "blood-ark-client");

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

function loadJson(p: string): any {
  if (!fs.existsSync(p)) throw new Error(`Missing real stock capture input: ${p}`);
  return JSON.parse(fs.readFileSync(p, "utf8"));
}

function buildStockPoseRecording(posePath: string, stockPngPath: string) {
  const pose = loadJson(posePath);
  if (!fs.existsSync(stockPngPath)) {
    throw new Error(`Missing real Stock ARK 1080p capture PNG: ${stockPngPath}`);
  }
  const pngBytes = fs.readFileSync(stockPngPath);
  const stockFrame = computeFrameMetrics(stockPngPath);
  return {
    schema: "openark-stock-client-pose-v2",
    source: "real-stock-ark-shootergame-rig2",
    name: pose.name,
    map: pose.map ?? "TheIsland",
    width: stockFrame.width,
    height: stockFrame.height,
    ue_x: pose.ue_x,
    ue_y: pose.ue_y,
    ue_z: pose.ue_z,
    eye_offset_z: pose.eye_offset_z ?? 64,
    yaw_deg: pose.yaw_deg,
    pitch_deg: pose.pitch_deg,
    fov_deg: pose.fov_deg ?? 90,
    time_of_day: pose.time_of_day ?? 12,
    stock_fps: pose.stock_fps,
    stock_png_sha256: sha256(pngBytes),
    stock_frame: stockFrame,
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

  const beachRec = buildStockPoseRecording(
    path.join(PROOF_DIR, "s25-pose-footpaw-beach.json"),
    path.join(PROOF_DIR, "s25-stock-footpaw-beach.png"),
  );
  const oceanRec = buildStockPoseRecording(
    path.join(PROOF_DIR, "s25-pose-footpaw-ocean.json"),
    path.join(PROOF_DIR, "s25-stock-footpaw-ocean.png"),
  );

  fs.writeFileSync(path.join(REC_DIR, "footpaw-beach.json"), JSON.stringify(beachRec, null, 2) + "\n");
  fs.writeFileSync(path.join(REC_DIR, "footpaw-ocean.json"), JSON.stringify(oceanRec, null, 2) + "\n");

  // Run the scorer against current checkout to record the honest baseline.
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
    matching_features: scored.features.filter((f: any) => f.pass).map((f: any) => f.id),
    failing_features: scored.features.filter((f: any) => !f.pass).map((f: any) => ({ id: f.id, detail: f.detail })),
    recorded_at: new Date().toISOString(),
  };
  fs.writeFileSync(path.join(TP_DIR, "baseline.json"), JSON.stringify(baseline, null, 2) + "\n");

  // Remove legacy unsigned manifest.sha256 if present and install recorder.pub + signed manifest.
  fs.rmSync(path.join(TP_DIR, "manifest.sha256"), { force: true });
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

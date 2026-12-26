#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Recorder (CRYPTOGRAPHICALLY SIGNED RECORDER ROLE ONLY)
 *
 * Subcommands:
 *   bun truth-pack/record.ts capture-up [--slot rig-1|rig-2] [--into <dir>]
 *       Launches pure-stock ShooterGame.exe (`ARK_ALL_OPTS=0`, verified `opt_registry: 0/N enabled`)
 *       hidden on the leased accept rig with RenderDoc 1.47 attached, spawns onto TheIsland,
 *       verifies 1920x1080 High/Epic profile, and saves session state for capture-scenes.
 *   bun truth-pack/record.ts capture-scenes [--scenes a,b,...] [--into <dir>]
 *       Teleports the running pure-stock ShooterGame.exe through each scene, captures raw
 *       RenderDoc .rdc + live engine state (scenes.jsonl) + 1080p reference PNG.
 *   bun truth-pack/record.ts capture-down [--into <dir>]
 *       Saves pure-stock ark-render.log proof, shuts down ShooterGame.exe, restores rig config/save,
 *       and releases the rig & gpu-broker leases.
 *   bun truth-pack/record.ts extract [--captures <dir>]
 *       Unpacks .rdc -> .zip.xml + .zip via renderdoccmd.exe and deterministically extracts
 *       truth-pack/recordings/stock_ark_client.json directly from the raw stock captures.
 *   bun truth-pack/record.ts sign [--captures <dir>]
 *       Runs extract (if needed), verifies all adversarial stubs score 0, records honest baseline,
 *       and Ed25519-signs truth-pack/manifest (and truth/manifest if door.json changed).
 *
 * Never edits blood-ark-client/ product code. Never runs while Jon's own ARK is open.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import {
  acquire,
  down,
  jonPids,
  jonTiny,
  openark,
  readLease,
  rigLog,
  root as REPO_ROOT,
  say,
  setIni,
  sh,
  slotExe,
  slotPaths,
  up,
  type RigSlotName,
} from "../tools/accept/rig.ts";
import { updateReceiptFile } from "../tools/accept/stage.ts";
import { acquireGpuBrokerLease, releaseGpuBrokerLease, repointGpuBrokerLease } from "../tools/kit/gpu-broker.ts";
import { PROFILE, checkSize } from "../tools/perf-loop.ts";
import { DEFAULT_CAPTURE_DIR, DEFAULT_HELDOUT_DIR, HELDOUT_SCENE_NAMES, extractStockTruthPack } from "./extract.ts";

const ROOT = path.resolve(import.meta.dir, "..");
const TP_DIR = path.join(ROOT, "truth-pack");
const REC_DIR = path.join(TP_DIR, "recordings");
const KEY = path.join(os.homedir(), ".openark-recorder", "key");
const PERF_HOME = path.join(os.homedir(), ".openark", "perf-loop");
const FRAME_BIN = path.join(ROOT, "tools", "frame-replay", "bin");
const RECORDER_DLL = path.join(PERF_HOME, "quiet", "renderdoc.dll");
const WORLD_ARK = path.join(PERF_HOME, "world", "SavedArks", "TheIsland.ark");

interface CaptureSceneDef {
  name: string;
  what: string;
  at: [number, number, number];
  land: "fall" | "fly";
  look: [number, number];
  hour: string;
  inventory?: boolean;
  setup?: string[];
  settleS?: number;
}

const lat = (v: number) => (v - 50) * 8000;
const lon = lat;
const bp = (p: string) => `"Blueprint'${p}.${p.split("/").pop()}'"`;
const FLOOR_METAL = bp("/Game/PrimalEarth/Structures/Metal/Floor_Metal");
const WALL_METAL = bp("/Game/PrimalEarth/Structures/Metal/Wall_Metal");

export const TRUTH_SCENES: CaptureSceneDef[] = [
  { name: "home", what: "day beach & base", at: [65500, 249200, -13500], land: "fall", look: [50, -8], hour: "12:00", settleS: 4 },
  { name: "home-inventory", what: "same beach with inventory/HUD open", at: [65500, 249200, -13500], land: "fall", look: [50, -8], hour: "12:00", inventory: true, settleS: 2 },
  { name: "home-night", what: "same beach at night", at: [65500, 249200, -13500], land: "fall", look: [50, -8], hour: "23:30", settleS: 3 },
  { name: "underwater", what: "under the sea off the beach", at: [60000, 285000, -17500], land: "fly", look: [90, -10], hour: "12:00", settleS: 3 },
  { name: "jungle", what: "dense jungle foliage", at: [lon(42), lat(66), 12000], land: "fall", look: [20, 0], hour: "12:00", settleS: 4 },
  { name: "creatures", what: "wild dinos habitat on TheIsland", at: [-78000, 100000, 12000], land: "fall", look: [60, -5], hour: "12:00", settleS: 4 },
  { name: "snow", what: "snow biome at dusk", at: [lon(35), lat(22), 14000], land: "fall", look: [30, -3], hour: "20:00", settleS: 4 },
  {
    name: "big-base",
    what: "metal floors and walls structures at Footpaw",
    at: [-113927, 234913, -14342],
    land: "fall",
    look: [0, 0],
    hour: "12:00",
    settleS: 4,
    setup: [
      `cheat SpawnActorSpread ${FLOOR_METAL} 2500 0 0 20 1400`,
      `cheat SpawnActorSpread ${WALL_METAL} 2500 0 0 20 1400`,
    ],
  },
  { name: "redwoods", what: "redwood canopy at golden hour", at: [lon(48), lat(58), 14000], land: "fall", look: [40, -4], hour: "16:30", settleS: 4 },
  { name: "sunrise-beach", what: "low-angle sunrise over beach and ocean", at: [65500, 249200, -13500], land: "fall", look: [50, -8], hour: "06:15", settleS: 3 },
  { name: "volcano-rim", what: "high-altitude volcano terrain and fog", at: [lon(43), lat(43), 38000], land: "fall", look: [120, -6], hour: "14:00", settleS: 4 },
];

interface CaptureSessionState {
  slot: RigSlotName;
  pid: number;
  outDir: string;
  gpuBrokerJobId: string | null;
  logOffsetBefore: number;
  startedAt: string;
}

const sessionStateFile = (outDir: string) => path.join(outDir, ".capture-session.json");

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

function wait(s: number) {
  return Bun.sleep(s * 1000);
}

function assertMachineSafe() {
  const jon = jonPids();
  if (jon.length) throw new Error(`REFUSED: Jon's own ARK is open (pid ${jon.join(", ")}); never capture while Jon plays`);
}

function stageForCapture(slot: RigSlotName) {
  const paths = slotPaths(slot);
  const from = path.join(jonTiny(), "ShooterGame", "Binaries", "Win64");
  for (const f of ["d3d11.dll", "ark_symbols.bin"]) {
    fs.copyFileSync(path.join(from, f), path.join(paths.win64, f));
    updateReceiptFile(paths.win64, f, fs.readFileSync(path.join(paths.win64, f)));
  }
  const st = JSON.parse(fs.readFileSync(path.join(from, "ark-payload", "state.json"), "utf8")) as { active_version: number };
  fs.mkdirSync(path.join(paths.win64, "ark-payload"), { recursive: true });
  for (const f of fs.readdirSync(path.join(from, "ark-payload"))) {
    if (f.startsWith(`payload-v${st.active_version}.`) || f.startsWith("ark_symbols-")) {
      fs.copyFileSync(path.join(from, "ark-payload", f), path.join(paths.win64, "ark-payload", f));
    }
  }
  fs.writeFileSync(
    path.join(paths.win64, "ark-payload", "state.json"),
    JSON.stringify({
      highest_version: st.active_version,
      active_version: st.active_version,
      prev_version: 0,
      pending_probe: 0,
      failed_versions: [],
      probe_crash: 0,
      probe_strikes: 0,
    }),
  );
  // Ensure NO override file enables any optimization!
  fs.rmSync(path.join(paths.win64, "ark_opt_override.env"), { force: true });

  const saved = path.join(paths.dir, "ShooterGame", "Saved");
  const ini = path.join(saved, "Config", "WindowsNoEditor", "GameUserSettings.ini");
  const arks = path.join(saved, "SavedArksLocal");
  const iniKeep = `${ini}.before-truth-capture`;
  const arksKeep = `${arks}.before-truth-capture`;
  if (!fs.existsSync(iniKeep) && fs.existsSync(ini)) fs.copyFileSync(ini, iniKeep);
  fs.mkdirSync(path.dirname(ini), { recursive: true });
  const curIni = fs.existsSync(ini) ? fs.readFileSync(ini, "utf8") : "[/Script/ShooterGame.ShooterGameUserSettings]\n";
  fs.writeFileSync(ini, setIni(curIni, PROFILE));

  if (!fs.existsSync(arksKeep) && fs.existsSync(arks)) fs.renameSync(arks, arksKeep);
  fs.rmSync(arks, { recursive: true, force: true });
  fs.mkdirSync(arks, { recursive: true });
  // Start a fresh pure-stock TheIsland save (fast ~60-90s boot vs 5m+ for a 37 MB cluster base save)
  if (fs.existsSync(arksKeep)) {
    for (const f of fs.readdirSync(arksKeep)) {
      if (/\.(arkprofile|arktribe)$/i.test(f)) fs.copyFileSync(path.join(arksKeep, f), path.join(arks, f));
    }
  }
}

function restoreAfterCapture(slot: RigSlotName) {
  const paths = slotPaths(slot);
  const saved = path.join(paths.dir, "ShooterGame", "Saved");
  const ini = path.join(saved, "Config", "WindowsNoEditor", "GameUserSettings.ini");
  const arks = path.join(saved, "SavedArksLocal");
  const iniKeep = `${ini}.before-truth-capture`;
  const arksKeep = `${arks}.before-truth-capture`;
  if (fs.existsSync(iniKeep)) {
    fs.rmSync(ini, { force: true });
    fs.renameSync(iniKeep, ini);
  }
  if (fs.existsSync(arksKeep)) {
    fs.rmSync(arks, { recursive: true, force: true });
    fs.renameSync(arksKeep, arks);
  }
}

async function captureLaunch(slot: RigSlotName, outDir: string) {
  assertMachineSafe();
  for (const f of [RECORDER_DLL, WORLD_ARK, path.join(FRAME_BIN, "recorder.exe"), slotExe(slot)]) {
    if (!fs.existsSync(f)) throw new Error(`Missing capture prerequisite: ${f}`);
  }
  fs.mkdirSync(outDir, { recursive: true });

  const broker = await acquireGpuBrokerLease({
    label: "openark-truth-capture",
    pid: process.pid,
    summary: `pure-stock client truth capture (${slot})`,
    wait: true,
    log: say,
  });
  let lease = null as ReturnType<typeof acquire> | null;
  try {
    lease = acquire("truth-capture", 3600, { slot, only: true, session: true });
    down(lease);
    stageForCapture(slot);

    const logPath = rigLog(slot);
    const logOffsetBefore = fs.existsSync(logPath) ? fs.statSync(logPath).size : 0;
    const readNewLog = () => (fs.existsSync(logPath) ? fs.readFileSync(logPath).subarray(logOffsetBefore).toString("utf8") : "");
    const countLoaded = () => readNewLog().split("ark_symbols.bin loaded").length - 1;

    if (broker.jobId) lease.setGpuBrokerJobId(broker.jobId);
    const pid = up(lease, 60, ["--map", "TheIsland"], lease.paths.desktop, false, {
      env: { ARK_1080P_SCREEN: "1", ARK_ALL_OPTS: "0" },
    });
    lease.bindPid(pid);
    if (broker.jobId) await repointGpuBrokerLease(broker.jobId, pid, { log: say }).catch(() => {});

    for (let i = 0; countLoaded() === 0 && i < 600; i++) await wait(0.05);
    const bootLog = readNewLog();
    const optLine = /opt_registry:[^\r\n]+/.exec(bootLog)?.[0] ?? "";
    if (!/opt_registry:\s*0\/\d+\s+enabled/.test(optLine)) {
      throw new Error(`REFUSED: ShooterGame did not boot with opt_registry 0/N enabled!\nBoot log:\n${bootLog.slice(0, 800)}`);
    }
    fs.writeFileSync(path.join(outDir, "ark-render-pure-stock.log"), bootLog.slice(0, 65536));
    say(`verified pure-stock boot: ${optLine}`);

    say(sh([path.join(FRAME_BIN, "recorder.exe"), "attach", String(pid), RECORDER_DLL, path.join(outDir, "frame")], { timeoutS: 120 }).trim());

    const state: CaptureSessionState = {
      slot,
      pid,
      outDir,
      gpuBrokerJobId: broker.jobId,
      logOffsetBefore,
      startedAt: new Date().toISOString(),
    };
    fs.writeFileSync(sessionStateFile(outDir), JSON.stringify(state, null, 2) + "\n");
    say(`pure-stock ShooterGame pid ${pid} launched with RenderDoc on ${slot}; run capture-wait next`);
  } catch (e) {
    if (lease) {
      try { down(lease); } catch {}
      try { restoreAfterCapture(slot); } catch {}
      try { lease.release(); } catch {}
    }
    if (broker.jobId) {
      await releaseGpuBrokerLease(broker.jobId, { log: say }).catch(() => {});
    }
    throw e;
  }
}

async function captureCheck(outDir: string) {
  const sf = sessionStateFile(outDir);
  if (!fs.existsSync(sf)) throw new Error(`No active capture session at ${sf}`);
  const sess = JSON.parse(fs.readFileSync(sf, "utf8")) as CaptureSessionState;
  const alive = spawnSync("tasklist", ["/FI", `PID eq ${sess.pid}`, "/NH"], { encoding: "utf8", windowsHide: true }).stdout.includes(String(sess.pid));
  if (!alive) {
    console.log(JSON.stringify({ state: "exited", pid: sess.pid, slot: sess.slot }));
    process.exit(2);
  }
  const lease = acquire("truth-capture", 3600, { slot: sess.slot, only: true, session: true });
  try {
    const raw = openark(["game", "state", "--json", "--pid", String(sess.pid)], [0], undefined, lease);
    const st = JSON.parse(raw);
    const map = String(st?.state?.map ?? "").toLowerCase();
    const loading = Boolean(st?.state?.loading);
    const ready = map.includes("theisland") && !loading;
    console.log(JSON.stringify({ state: ready ? "world_ready" : "loading", map, loading, pid: sess.pid, slot: sess.slot }));
  } catch {
    console.log(JSON.stringify({ state: "loading", pid: sess.pid, slot: sess.slot }));
  }
}

async function captureSpawn(outDir: string) {
  assertMachineSafe();
  const sf = sessionStateFile(outDir);
  if (!fs.existsSync(sf)) throw new Error(`No active capture session at ${sf}`);
  const sess = JSON.parse(fs.readFileSync(sf, "utf8")) as CaptureSessionState;
  const lease = acquire("truth-capture", 3600, { slot: sess.slot, only: true, session: true });
  const game = (...args: string[]) => openark(["game", ...args, "--pid", String(sess.pid)], [0], undefined, lease);
  game("wait", "world", "--timeout", "180");
  game("spawn", "--timeout", "120");
  // Wait for first-spawn wakeup animation to finish (hud_visible === true) so RenderDoc View matches player pose
  for (let w = 0; w < 20; w++) {
    try {
      const st = JSON.parse(game("state", "--json"));
      if (st?.state?.hud_visible) break;
    } catch {}
    await wait(0.5);
  }
  for (const c of ["cheat God", "cheat InfiniteStats", "cheat gcm", "t.MaxFPS 0"]) game("console", c);
  fs.writeFileSync(path.join(outDir, "settings-frames.json"), game("settings", "--json"));
  await wait(2);
  game("screenshot", path.join(outDir, "size.png"));
  checkSize(fs.readFileSync(path.join(outDir, "size.png")));
  say(`pure-stock ShooterGame spawned & verified 1920x1080 on ${sess.slot}; run capture-scenes next`);
}

async function captureWait(outDir: string) {
  assertMachineSafe();
  const sf = sessionStateFile(outDir);
  if (!fs.existsSync(sf)) throw new Error(`No active capture session at ${sf}; run capture-launch first`);
  const sess = JSON.parse(fs.readFileSync(sf, "utf8")) as CaptureSessionState;
  const lease = acquire("truth-capture", 3600, { slot: sess.slot, only: true, session: true });
  const game = (...args: string[]) => openark(["game", ...args, "--pid", String(sess.pid)], [0], undefined, lease);
  game("wait", "world", "--timeout", "340");
  game("spawn", "--timeout", "120");
  // Wait for first-spawn wakeup animation to finish (hud_visible === true) so RenderDoc View matches player pose
  for (let w = 0; w < 20; w++) {
    try {
      const st = JSON.parse(game("state", "--json"));
      if (st?.state?.hud_visible) break;
    } catch {}
    await wait(0.5);
  }
  for (const c of ["cheat God", "cheat InfiniteStats", "cheat gcm", "t.MaxFPS 0"]) game("console", c);
  fs.writeFileSync(path.join(outDir, "settings-frames.json"), game("settings", "--json"));
  await wait(2);
  game("screenshot", path.join(outDir, "size.png"));
  checkSize(fs.readFileSync(path.join(outDir, "size.png")));
  say(`pure-stock ShooterGame pid ${sess.pid} spawned & verified 1920x1080 on ${sess.slot}; run capture-scenes next`);
}

async function captureServe(slot: RigSlotName, outDir: string) {
  await captureLaunch(slot, outDir);
  const sf = sessionStateFile(outDir);
  const sess = JSON.parse(fs.readFileSync(sf, "utf8")) as CaptureSessionState;
  try {
    await captureWait(outDir);
    fs.writeFileSync(sf, JSON.stringify({ ...sess, ready: true }, null, 2) + "\n");
    say(`READY pid=${sess.pid} slot=${slot}`);
    // Stay alive while ShooterGame.exe is running so Job Object cleanup doesn't kill it between capture-scenes calls.
    for (;;) {
      await wait(2);
      if (!fs.existsSync(sf)) break;
      const alive = spawnSync("tasklist", ["/FI", `PID eq ${sess.pid}`, "/NH"], { encoding: "utf8", windowsHide: true }).stdout;
      if (!alive.includes(String(sess.pid))) break;
    }
    say(`capture-serve exiting cleanly (pid ${sess.pid} stopped)`);
  } catch (e) {
    say(`capture-serve failed: ${(e as Error).message}`);
    await captureDown(outDir).catch(() => {});
    throw e;
  }
}

async function captureAll(slot: RigSlotName, outDir: string, onlyNames?: string[]) {
  await captureLaunch(slot, outDir);
  try {
    await captureWait(outDir);
    await captureScenes(outDir, onlyNames);
  } finally {
    await captureDown(outDir);
  }
}

async function captureUp(slot: RigSlotName, outDir: string) {
  await captureLaunch(slot, outDir);
  await captureWait(outDir);
}

async function captureScenes(outDir: string, onlyNames?: string[]) {
  assertMachineSafe();
  const sf = sessionStateFile(outDir);
  if (!fs.existsSync(sf)) throw new Error(`No active capture session at ${sf}; run capture-up first`);
  const sess = JSON.parse(fs.readFileSync(sf, "utf8")) as CaptureSessionState;
  const leaseRec = readLease(sess.slot);
  if (!leaseRec) throw new Error(`Lease missing for ${sess.slot}`);
  const lease = acquire("truth-capture", 3600, { slot: sess.slot, only: true, session: true });
  const game = (...args: string[]) => openark(["game", ...args, "--pid", String(sess.pid)], [0], undefined, lease);
  const cmd = (line: string) => game("console", line);
  const recTool = (...args: string[]) => sh([path.join(FRAME_BIN, "recorder.exe"), ...args], { timeoutS: 200 }).trim();

  const heldoutDefsPath = path.join(DEFAULT_HELDOUT_DIR, "scenes-config.json");
  const extraHeldout: CaptureSceneDef[] = fs.existsSync(heldoutDefsPath)
    ? (JSON.parse(fs.readFileSync(heldoutDefsPath, "utf8")) as CaptureSceneDef[])
    : [];
  const allDefs = [...TRUTH_SCENES, ...extraHeldout];
  const scenes = allDefs.filter((s) => !onlyNames || onlyNames.includes(s.name));
  const jsonlPath = path.join(outDir, "scenes.jsonl");

  for (const s of scenes) {
    const isHeldout = extraHeldout.some((h) => h.name === s.name) || HELDOUT_SCENE_NAMES.has(s.name);
    const targetDir = isHeldout ? DEFAULT_HELDOUT_DIR : outDir;
    const targetJsonl = isHeldout ? path.join(DEFAULT_HELDOUT_DIR, "scenes.jsonl") : jsonlPath;
    fs.mkdirSync(targetDir, { recursive: true });
    if (fs.existsSync(path.join(targetDir, `${s.name}.rdc`))) {
      say(`skip ${s.name}: already captured`);
      continue;
    }
    assertMachineSafe();
    const t0 = Date.now();
    say(`capturing pure-stock scene${isHeldout ? " [HELDOUT]" : ""}: ${s.name} (${s.what})`);
    cmd("cheat Fly");
    cmd(`cheat SetTimeOfDay ${s.hour}`);
    cmd(`cheat SetPlayerPos ${s.at.join(" ")}`);
    game("look", "--yaw", String(s.look[0]), "--pitch", String(s.look[1]));
    await wait(1.5);
    if (s.land === "fall") {
      cmd("cheat Walk");
      // Wait for character to finish falling (movement_mode != 2) so engine_state.location_ue is grounded
      for (let w = 0; w < 24; w++) {
        await wait(0.5);
        try {
          const st = JSON.parse(game("state", "--json"));
          if (Number(st?.state?.movement_mode ?? 2) !== 2) break;
        } catch {}
      }
    }
    for (const c of s.setup ?? []) {
      try {
        cmd(c);
      } catch (e) {
        say(`${s.name} setup note: ${(e as Error).message.split("\n").at(-1)}`);
      }
      await wait(0.8);
    }
    await wait(Math.min(2.5, s.settleS ?? 2.5));
    cmd(`cheat SetTimeOfDay ${s.hour}`);
    game("look", "--yaw", String(s.look[0]), "--pitch", String(s.look[1]));
    if (s.inventory) game("action", "inventory");
    await wait(1.0);

    const state = JSON.parse(game("state", "--json"));
    const count = () => Number(recTool("count", String(sess.pid), RECORDER_DLL));
    const had = count();
    recTool("trigger", String(sess.pid), RECORDER_DLL);
    for (let i = 0; i < 120 && count() === had; i++) await wait(0.5);
    if (count() === had) throw new Error(`${s.name}: RenderDoc frame was not recorded in 60s`);

    const newest = fs
      .readdirSync(outDir)
      .filter((f) => f.startsWith("frame_") && f.endsWith(".rdc"))
      .map((f) => ({ f, t: fs.statSync(path.join(outDir, f)).mtimeMs }))
      .sort((a, b) => b.t - a.t)[0];
    if (!newest) throw new Error(`${s.name}: no frame_*.rdc written in ${outDir}`);
    const destRdc = path.join(targetDir, `${s.name}.rdc`);
    fs.renameSync(path.join(outDir, newest.f), destRdc);
    const mb = Math.round(fs.statSync(destRdc).size / 2 ** 20);

    game("screenshot", path.join(targetDir, `${s.name}-frames.png`));
    if (s.inventory) game("close");

    fs.appendFileSync(
      targetJsonl,
      `${JSON.stringify({ kind: "frames", scene: s.name, heldout: isHeldout, at: new Date(t0).toISOString(), pure_stock: true, state, mb })}\n`,
    );
    say(`captured ${s.name}: ${mb} MB .rdc (${((Date.now() - t0) / 1000).toFixed(1)}s)`);
  }

  // Persist the exact live session's pure-stock TheIsland.ark world save (including real wild dinos
  // and big-base structures) before capture-down restores SavedArksLocal, so offline slice can load it.
  try {
    const arksDir = path.join(slotPaths(sess.slot).dir, "ShooterGame", "Saved", "SavedArksLocal");
    const liveArk = path.join(arksDir, "TheIsland.ark");
    const beforeMtime = fs.existsSync(liveArk) ? fs.statSync(liveArk).mtimeMs : 0;
    cmd("cheat saveworld");
    for (let w = 0; w < 20; w++) {
      await wait(0.5);
      if (fs.existsSync(liveArk) && fs.statSync(liveArk).mtimeMs > beforeMtime) break;
    }
    if (fs.existsSync(liveArk)) {
      const destArk = path.join(outDir, "TheIsland.ark");
      fs.copyFileSync(liveArk, destArk);
      const arkMb = (fs.statSync(destArk).size / 2 ** 20).toFixed(2);
      say(`saved session world snapshot: ${destArk} (${arkMb} MB)`);
    }
  } catch (e) {
    say(`world save snapshot note: ${(e as Error).message}`);
  }
}

async function captureDown(outDir: string) {
  const sf = sessionStateFile(outDir);
  if (!fs.existsSync(sf)) {
    say(`no active capture session at ${sf}`);
    return;
  }
  const sess = JSON.parse(fs.readFileSync(sf, "utf8")) as CaptureSessionState;
  const logPath = rigLog(sess.slot);
  if (fs.existsSync(logPath)) {
    const slice = fs.readFileSync(logPath).subarray(sess.logOffsetBefore).toString("utf8");
    fs.writeFileSync(path.join(outDir, "ark-render-pure-stock.log"), slice.slice(0, 65536));
  }
  try {
    const lease = acquire("truth-capture", 300, { slot: sess.slot, only: true, session: true });
    down(lease);
    restoreAfterCapture(sess.slot);
    lease.release();
  } catch (e) {
    say(`capture-down cleanup note: ${(e as Error).message}`);
    restoreAfterCapture(sess.slot);
  }
  if (sess.gpuBrokerJobId) {
    await releaseGpuBrokerLease(sess.gpuBrokerJobId, { log: say }).catch(() => {});
  }
  fs.rmSync(sf, { force: true });
  say(`capture session on ${sess.slot} closed & restored; raw captures saved in ${outDir}`);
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
  const body =
    [`${before + 1}  serial`, `${sha256(JSON.stringify(block))}  door.json truthPack`, ...files.map((f) => `${stored(f)}  ${f}`)].join("\n") + "\n";
  fs.writeFileSync(manifestPath, body);
  fs.rmSync(`${manifestPath}.sig`, { force: true });
  run(["ssh-keygen", "-q", "-Y", "sign", "-f", KEY, "-n", "truth-pack", manifestPath]);
  run(["git", "add", "--", ...own]);
  return before + 1;
}

function doExtract(captureDir: string) {
  fs.mkdirSync(REC_DIR, { recursive: true });
  const pack = extractStockTruthPack(captureDir);
  const outPath = path.join(REC_DIR, "stock_ark_client.json");
  fs.writeFileSync(outPath, JSON.stringify(pack, null, 2) + "\n");
  console.log(`Extracted ${pack.scenes.length} pure-stock scenes -> ${outPath}`);
}

function doSign(captureDir: string, skipExtract = false) {
  if (!fs.existsSync(KEY)) throw new Error(`Recorder SSH key missing at ${KEY}; cannot sign truth-pack`);
  if (!skipExtract) doExtract(captureDir);

  // Verify adversarial stubs ALL score 0 before signing!
  const stubCheck = spawnSync("bun", [path.join(TP_DIR, "score.ts"), "--verify-stubs"], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 60_000,
    windowsHide: true,
  });
  if (stubCheck.status !== 0) {
    throw new Error(`REFUSED: adversarial stub verification failed:\n${stubCheck.stdout}\n${stubCheck.stderr}`);
  }
  console.log(stubCheck.stdout.trim());

  // Score current blood-ark-client honestly (no cache)
  const scoredRun = spawnSync("bun", [path.join(TP_DIR, "score.ts"), "--json", "--no-cache"], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 240_000,
    maxBuffer: 16 * 1024 * 1024,
    windowsHide: true,
  });
  if (scoredRun.status !== 0) {
    throw new Error(`Scorer failed while recording baseline:\n${scoredRun.stderr || scoredRun.stdout}`);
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
  console.log(`Signed OpenARK client truth pack: ${scored.matched} of ${scored.total} recorded features match (serial=${clientSerial})`);
}

if (import.meta.main) {
  const longJob = path.join(os.homedir(), "Projects/tokens-and-context/tools/long-job.mjs");
  if (fs.existsSync(longJob)) await (await import(longJob)).longJob();
  const [verb, ...rest] = process.argv.slice(2);
  const flag = (n: string) => (rest.includes(n) ? rest[rest.indexOf(n) + 1] : undefined);
  const slot = (flag("--slot") ?? "rig-2") as RigSlotName;
  const outDir = flag("--into") ?? flag("--captures") ?? DEFAULT_CAPTURE_DIR;
  try {
    if (verb === "capture-launch") await captureLaunch(slot, outDir);
    else if (verb === "capture-check") await captureCheck(outDir);
    else if (verb === "capture-spawn") await captureSpawn(outDir);
    else if (verb === "capture-wait") await captureWait(outDir);
    else if (verb === "capture-serve") await captureServe(slot, outDir);
    else if (verb === "capture-all") await captureAll(slot, outDir, flag("--scenes")?.split(","));
    else if (verb === "capture-up") await captureUp(slot, outDir);
    else if (verb === "capture-scenes") await captureScenes(outDir, flag("--scenes")?.split(","));
    else if (verb === "capture-down") await captureDown(outDir);
    else if (verb === "extract") doExtract(outDir);
    else if (verb === "sign") doSign(outDir, rest.includes("--skip-extract"));
    else throw new Error("usage: bun truth-pack/record.ts capture-launch|capture-wait|capture-up|capture-scenes|capture-down|extract|sign [--slot rig-1|rig-2] [--into|--captures <dir>] [--scenes a,b]");
  } catch (e) {
    console.error(`recorder: ${(e as Error).message}`);
    process.exit(1);
  }
}

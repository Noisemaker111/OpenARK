#!/usr/bin/env bun
// Durable fast dev-loop CLI for the ASA Rust Vulkan renderer:
// - `replay` (~0.45 s cold / ~70 ms hot): builds with `--profile fast` (lto=false, cgu=16), hot-loads
//   live.wgsl on RTX 3070, runs Rayon-parallel deterministic RGBA byte parity (SSIM, CIELAB dE,
//   Laplacian HF sharpness, Sobel edge alignment, contrast, worst-64x64 tiles) + baseline delta.
// - `watch`: single persistent Vulkan + RefParityCache process (~70 ms per WGSL edit, zero respawn!).
// - `check`: `--profile fast` parallel test runner over dirty crates (`--all` runs full suite in parallel).
// - `live`: builds production `--release` (LTO) DLLs, runs hidden TheIsland_WP proof, refreshes snapshot.
// - `once`: 1-command offline loop — replays the durable ARKVKSP2 snapshot (default
//   `%USERPROFILE%\.cache\openark\island-snapshot.arkvksp2`, written by
//   `prove-renderer.ts --save-snapshot`) vs its `island-ref.png` neighbour into
//   `<out-dir>/vulkan.png` + `diff-contact-sheet.png` + `parity.json` in ~84 ms
//   (no 3-minute `ArkAscended.exe` relaunch).

import {
  appendFileSync,
  copyFileSync,
  existsSync,
  linkSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  watch,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "../../../asa-render");
const RUNS_DIR = join(REPO, ".runs/renderer");
const DEFAULT_SCENE = join(RUNS_DIR, "island-scene.bin");
const DEFAULT_REF = join(RUNS_DIR, "island-ref.png");
// Durable cache pair written by `prove-renderer.ts --save-snapshot` (bare flag):
// the ARKVKSP2 scene snapshot plus its `island-ref.png` reference neighbour.
// `once` resolves these first, then falls back to the `.runs/renderer` pair.
const CACHE_DIR = join(homedir(), ".cache", "openark");
const CACHE_SNAPSHOT = join(CACHE_DIR, "island-snapshot.arkvksp2");
const CACHE_REF = join(CACHE_DIR, "island-ref.png");
const DEFAULT_DIFF_PNG = join(RUNS_DIR, "parity-diff.png");
const DEFAULT_PARITY_JSON = join(RUNS_DIR, "parity.json");
const DEFAULT_REPORT = join(RUNS_DIR, "parity-report.json");
const DEFAULT_BASELINE = join(RUNS_DIR, "parity-baseline.json");
const PERF_JSONL = join(RUNS_DIR, "devloop-perf.jsonl");
const DEFAULT_WGSL = join(REPO, "../client/renderer/crates/ark-vk-renderer/src/live.wgsl");
const DEFAULT_CLOUDS_WGSL = join(REPO, "../client/renderer/crates/ark-vk-renderer/src/live/volumetric_clouds.wgsl");
const FAST_REPLAY_BIN = join(REPO, "../client/renderer/target/fast/ark_vk_replay.exe");
const WORKSPACE_RELEASE_REPLAY_BIN = join(REPO, "../client/renderer/target/release/ark_vk_replay.exe");
const WORKSPACE_FAST_REPLAY_BIN = join(REPO, "../client/renderer/target/fast/ark_vk_replay.exe");

function resolveReplayBin(): string | null {
  const candidates = [
    process.env.ARK_VK_REPLAY_BIN?.trim(),
    WORKSPACE_FAST_REPLAY_BIN,
    WORKSPACE_RELEASE_REPLAY_BIN,
    FAST_REPLAY_BIN,
  ].filter((p): p is string => Boolean(p));
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}
const LINUX_REPLAY_BIN = join(RUNS_DIR, "ark_vk_replay-linux");
const DEVBOX_SSH_HOST = "t3";
const DEVBOX_SCENE_CACHE_DIR = "/srv/t3/.cache/asa-renderer";
const LAVAPIPE_ICD = "/usr/share/vulkan/icd.d/lvp_icd.json";

function resolveComputeCmd(): string[] {
  if (process.platform !== "win32") return ["compute"];
  const shim = Bun.which("compute.cmd") ?? join(homedir(), ".local/bin/compute.cmd");
  if (existsSync(shim)) {
    const content = readFileSync(shim, "utf8");
    const m = content.match(/node\s+"([^"]+\.mjs)"/i);
    if (m && existsSync(m[1])) return ["node", m[1]];
  }
  const fallbackMjs = join(homedir(), "Projects/compute/tools/compute.mjs");
  if (existsSync(fallbackMjs)) return ["node", fallbackMjs];
  return ["compute.cmd"];
}

interface RegionMetric {
  name: string;
  score_100: number;
  ssim: number;
  delta_e: number;
  hf_ratio: number;
  edge_corr: number;
  contrast_ratio: number;
  luma_delta: number;
  chroma_ratio: number;
  mae_rgb: number;
  diagnosis: string;
}

interface ParityJson {
  width: number;
  height: number;
  gpu_ms: number;
  replay_ms?: number;
  diff_png?: string;
  regions: RegionMetric[];
  worst_tiles: Array<{
    x: number;
    y: number;
    region: string;
    ssim: number;
    delta_e: number;
    hf_ratio: number;
    edge_corr: number;
    luma_delta: number;
    diagnosis: string;
  }>;
}

const RUN_ID = `r-${Date.now().toString(36)}`;
const tStart = performance.now();
function stamp(): string {
  const s = (performance.now() - tStart) / 1000;
  const m = Math.floor(s / 60);
  const rem = (s - m * 60).toFixed(1).padStart(4, "0");
  return `[${String(m).padStart(2, "0")}:${rem}]`;
}

function log(msg: string) {
  console.log(`${stamp()} ${msg}`);
}

function fail(msg: string): never {
  console.error(`${stamp()} FAIL ${msg}`);
  process.exit(1);
}

function recordPerf(stage: string, ms: number, items = 0, extra: Record<string, unknown> = {}) {
  mkdirSync(RUNS_DIR, { recursive: true });
  const rec = {
    run: RUN_ID,
    ts: new Date().toISOString(),
    stage,
    ms: Number(ms.toFixed(1)),
    items,
    ...extra,
  };
  appendFileSync(PERF_JSONL, `${JSON.stringify(rec)}\n`);
}

function runSync(cmd: string[], envExtra: Record<string, string> = {}): { stdout: string; code: number } {
  const proc = Bun.spawnSync(cmd, {
    cwd: REPO,
    env: { ...process.env, ...envExtra },
    stdout: "pipe",
    stderr: "inherit",
  });
  const stdout = new TextDecoder().decode(proc.stdout);
  if (stdout.trim().length > 0) process.stdout.write(stdout);
  return { stdout, code: proc.exitCode ?? 1 };
}

async function runAsync(
  label: string,
  cmd: string[],
  envExtra: Record<string, string> = {},
): Promise<{ label: string; code: number; ms: number; stdout: string; stderr: string }> {
  const t0 = performance.now();
  const proc = Bun.spawn(cmd, {
    cwd: REPO,
    env: { ...process.env, ...envExtra },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { label, code, ms: performance.now() - t0, stdout, stderr };
}

function newestMtime(paths: string[]): number {
  let latest = 0;
  for (const p of paths) {
    if (!existsSync(p)) continue;
    const mt = statSync(p).mtimeMs;
    if (mt > latest) latest = mt;
  }
  return latest;
}

function resolveMainRepoRunsDir(): string | undefined {
  const proc = Bun.spawnSync(["git", "rev-parse", "--git-common-dir"], {
    cwd: REPO,
    stdout: "pipe",
    stderr: "ignore",
  });
  if (proc.exitCode !== 0) return undefined;
  const commonDir = new TextDecoder().decode(proc.stdout).trim();
  if (!commonDir) return undefined;
  const mainRepo = dirname(resolve(REPO, commonDir));
  if (mainRepo === REPO) return undefined;
  const candidate = join(mainRepo, ".runs/renderer");
  return existsSync(candidate) ? candidate : undefined;
}

function resolveSceneBin(explicitScene?: string): string {
  if (explicitScene) {
    const abs = resolve(REPO, explicitScene);
    if (existsSync(abs)) return abs;
    const mainRuns = resolveMainRepoRunsDir();
    if (mainRuns) {
      const alt = join(mainRuns, basename(explicitScene));
      if (existsSync(alt)) return alt;
    }
    return abs;
  }
  if (existsSync(CACHE_SNAPSHOT)) return CACHE_SNAPSHOT;
  if (existsSync(DEFAULT_SCENE)) return DEFAULT_SCENE;
  const mainRuns = resolveMainRepoRunsDir();
  if (mainRuns) {
    const alt = join(mainRuns, "island-scene.bin");
    if (existsSync(alt)) return alt;
  }
  return DEFAULT_SCENE;
}

function findNewestIslandRef(dir: string): string | undefined {
  if (!existsSync(dir)) return undefined;
  let bestPath: string | undefined;
  let bestMtime = 0;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith("island-")) continue;
    const candidate = join(dir, entry.name, "renderer-on.png");
    if (!existsSync(candidate)) continue;
    const mt = statSync(candidate).mtimeMs;
    if (mt > bestMtime) {
      bestMtime = mt;
      bestPath = candidate;
    }
  }
  return bestPath;
}

function resolveRefPng(explicitRef?: string): string | undefined {
  if (explicitRef) {
    const abs = resolve(REPO, explicitRef);
    if (existsSync(abs)) return abs;
  }
  if (existsSync(CACHE_REF)) return CACHE_REF;
  if (existsSync(DEFAULT_REF)) return DEFAULT_REF;
  const localBest = findNewestIslandRef(RUNS_DIR);
  if (localBest) return localBest;
  const mainRuns = resolveMainRepoRunsDir();
  if (mainRuns) {
    const mainDefault = join(mainRuns, "island-ref.png");
    if (existsSync(mainDefault)) return mainDefault;
    return findNewestIslandRef(mainRuns);
  }
  return undefined;
}

const REPLAY_RUST_SOURCES = [
  "../client/renderer/crates/ark-vk-renderer/Cargo.toml",
  "../client/renderer/crates/ark-vk-renderer/src/lib.rs",
  "../client/renderer/crates/ark-vk-renderer/src/live/mod.rs",
  "../client/renderer/crates/ark-vk-renderer/src/live/passes.rs",
  "../client/renderer/crates/ark-vk-renderer/src/live/pipelines.rs",
  "../client/renderer/crates/ark-vk-renderer/src/live/resources.rs",
  "../client/renderer/crates/ark-vk-renderer/src/live/clouds.rs",
  "../client/renderer/crates/ark-vk-renderer/src/parity.rs",
  "../client/renderer/crates/ark-vk-renderer/src/snapshot.rs",
  "../client/renderer/crates/ark-vk-renderer/src/bin/ark_vk_replay.rs",
];

function needsBinaryBuild(binPath: string): boolean {
  if (!existsSync(binPath)) return true;
  const binTime = statSync(binPath).mtimeMs;
  const srcTime = newestMtime(REPLAY_RUST_SOURCES.map((p) => join(REPO, p)));
  return srcTime > binTime;
}

function shQuote(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

function toPosixPath(p: string): string {
  return p.replace(/\\/g, "/");
}

function stageFileOrCopy(src: string, dst: string) {
  try {
    linkSync(src, dst);
  } catch {
    copyFileSync(src, dst);
  }
}

function stageFileToDevBox(localPath: string, quiet = false): string {
  const st = statSync(localPath);
  const safeBase = basename(localPath).replace(/[^A-Za-z0-9._-]/g, "_");
  const mtimeSec = Math.floor(st.mtimeMs / 1000);
  const remotePath = `${DEVBOX_SCENE_CACHE_DIR}/${st.size}-${mtimeSec}-${safeBase}`;
  const checkCmd = `test -f ${shQuote(remotePath)} && [ "$(stat -c%s ${shQuote(remotePath)})" = ${shQuote(String(st.size))} ]`;
  const check = Bun.spawnSync(
    ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", DEVBOX_SSH_HOST, checkCmd],
    { cwd: REPO, stdout: "ignore", stderr: "pipe" },
  );
  if (check.exitCode === 0) {
    if (!quiet) log(`dev-box cache hit ${basename(localPath)} (${(st.size / (1024 * 1024)).toFixed(1)} MiB, 0 B upload)`);
    return remotePath;
  }
  const mkdir = Bun.spawnSync(
    [
      "ssh",
      "-o",
      "BatchMode=yes",
      "-o",
      "ConnectTimeout=10",
      DEVBOX_SSH_HOST,
      `mkdir -p ${shQuote(DEVBOX_SCENE_CACHE_DIR)}`,
    ],
    { cwd: REPO, stdout: "ignore", stderr: "inherit" },
  );
  if (mkdir.exitCode !== 0) {
    fail(`failed to create ${DEVBOX_SCENE_CACHE_DIR} on ${DEVBOX_SSH_HOST}`);
  }
  const tmpRemote = `${remotePath}.tmp.${process.pid}`;
  if (!quiet) {
    log(`-> staging ${basename(localPath)} (${(st.size / (1024 * 1024)).toFixed(1)} MiB) -> dev-box:${remotePath}`);
  }
  const t0 = performance.now();
  const scp = Bun.spawnSync(
    ["scp", "-q", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", localPath, `${DEVBOX_SSH_HOST}:${tmpRemote}`],
    { cwd: REPO, stdout: "inherit", stderr: "inherit" },
  );
  if (scp.exitCode !== 0) fail(`scp ${localPath} -> ${DEVBOX_SSH_HOST}:${tmpRemote} failed`);
  const mv = Bun.spawnSync(
    [
      "ssh",
      "-o",
      "BatchMode=yes",
      "-o",
      "ConnectTimeout=10",
      DEVBOX_SSH_HOST,
      `mv -f ${shQuote(tmpRemote)} ${shQuote(remotePath)}`,
    ],
    { cwd: REPO, stdout: "ignore", stderr: "inherit" },
  );
  if (mv.exitCode !== 0) fail(`atomic rename on ${DEVBOX_SSH_HOST} failed for ${remotePath}`);
  const ms = performance.now() - t0;
  recordPerf("stage_devbox", ms, 1, { file: basename(localPath), bytes: st.size });
  if (!quiet) log(`ok staged ${basename(localPath)} to dev-box (${(ms / 1000).toFixed(2)}s)`);
  return remotePath;
}

function ensureLinuxReplayBuilt(quiet = false) {
  if (!needsBinaryBuild(LINUX_REPLAY_BIN)) {
    if (!quiet) log("Linux ark_vk_replay binary up to date (0.0s build — WGSL hot-loaded)");
    return;
  }
  mkdirSync(RUNS_DIR, { recursive: true });
  if (!quiet) log("-> building Linux ark_vk_replay on dev-box (--profile fast via compute --cloud)");
  const t0 = performance.now();
  const buildScript =
    'cargo build --profile fast -p ark-vk-renderer --bin ark_vk_replay && mkdir -p .runs/renderer && cp "${CARGO_TARGET_DIR:-target}/fast/ark_vk_replay" .runs/renderer/ark_vk_replay-linux && chmod +x .runs/renderer/ark_vk_replay-linux';
  const res = runSync([
    ...resolveComputeCmd(),
    "--cloud",
    "--no-paid",
    "--out",
    ".runs/renderer/ark_vk_replay-linux",
    "--",
    buildScript,
  ]);
  const ms = performance.now() - t0;
  recordPerf("build_replay_linux_cloud", ms, 1);
  if (res.code !== 0 || !existsSync(LINUX_REPLAY_BIN)) {
    fail(`Linux ark_vk_replay cloud build failed (exit ${res.code})`);
  }
  if (!quiet) log(`ok Linux ark_vk_replay ready (${(ms / 1000).toFixed(2)}s)`);
}

function ensureReplayBuilt() {
  if (!needsBinaryBuild(FAST_REPLAY_BIN)) {
    log("replay binary up to date (0.0s build — WGSL hot-loaded from disk)");
    return;
  }
  log("-> building ark_vk_replay (--profile fast, lto=false, cgu=16)");
  const t0 = performance.now();
  const res = runSync(
    [
      "cargo",
      "build",
      "--profile",
      "fast",
      "--manifest-path",
      "../client/renderer/crates/ark-vk-renderer/Cargo.toml",
      "--bin",
      "ark_vk_replay",
    ],
    { CARGO_TARGET_DIR: "../client/renderer/target" },
  );
  const ms = performance.now() - t0;
  recordPerf("build_replay_fast", ms, 1);
  if (res.code !== 0) fail(`cargo build ark_vk_replay exited ${res.code}`);
  log(`ok ark_vk_replay built (${(ms / 1000).toFixed(2)}s)`);
}

function printBaselineDelta(cur: ParityJson, base: ParityJson) {
  const baseMap = new Map(base.regions.map((r) => [r.name, r]));
  const dGpu = cur.gpu_ms - base.gpu_ms;
  console.log(
    `delta vs baseline: gpu_ms ${base.gpu_ms.toFixed(3)} -> ${cur.gpu_ms.toFixed(3)} (${dGpu >= 0 ? "+" : ""}${dGpu.toFixed(3)}ms)`,
  );
  for (const r of cur.regions) {
    const b = baseMap.get(r.name);
    if (!b) continue;
    const ds = r.score_100 - b.score_100;
    const dssim = r.ssim - b.ssim;
    const dde = r.delta_e - b.delta_e;
    const dhf = r.hf_ratio - b.hf_ratio;
    const tag = ds > 0.3 ? "BETTER" : ds < -0.3 ? "WORSE " : "SAME  ";
    console.log(
      `  [${tag}] ${r.name.padEnd(12)} score ${ds >= 0 ? "+" : ""}${ds.toFixed(1)}% | SSIM ${dssim >= 0 ? "+" : ""}${dssim.toFixed(3)} | dE ${dde >= 0 ? "+" : ""}${dde.toFixed(1)} | HF ${dhf >= 0 ? "+" : ""}${dhf.toFixed(2)}x`,
    );
  }
}

function finalizeReplayParity(jsonPath: string, saveBaseline: boolean, jsonOnly: boolean) {
  if (!existsSync(jsonPath)) return;
  if (resolve(jsonPath) !== resolve(DEFAULT_REPORT)) {
    mkdirSync(dirname(DEFAULT_REPORT), { recursive: true });
    copyFileSync(jsonPath, DEFAULT_REPORT);
  }
  if (jsonOnly) return;
  const cur = JSON.parse(readFileSync(jsonPath, "utf8")) as ParityJson;
  if (cur.regions.length > 0 && existsSync(DEFAULT_BASELINE) && !saveBaseline) {
    const base = JSON.parse(readFileSync(DEFAULT_BASELINE, "utf8")) as ParityJson;
    printBaselineDelta(cur, base);
  }
  if (cur.regions.length > 0 && (saveBaseline || !existsSync(DEFAULT_BASELINE))) {
    writeFileSync(DEFAULT_BASELINE, JSON.stringify(cur, null, 2));
    log(`ok saved byte-parity baseline -> ${DEFAULT_BASELINE}`);
  }
}

interface RemoteReplayOpts {
  wgsl: string;
  scene: string;
  refPng?: string;
  diffOut: string;
  jsonOut: string;
  noDiff: boolean;
  saveBaseline: boolean;
  gate: boolean;
  benchHot: boolean;
  writePng: boolean;
  jsonOnly: boolean;
  frames: number;
}

function cmdReplayCloud(opts: RemoteReplayOpts): number {
  mkdirSync(RUNS_DIR, { recursive: true });
  mkdirSync(dirname(opts.diffOut), { recursive: true });
  mkdirSync(dirname(opts.jsonOut), { recursive: true });

  const remoteScene = stageFileToDevBox(opts.scene, opts.jsonOnly);
  const remoteRef = opts.refPng ? stageFileToDevBox(opts.refPng, opts.jsonOnly) : undefined;

  const relWgsl = toPosixPath(relative(REPO, resolve(REPO, opts.wgsl)));
  if (relWgsl.startsWith("..")) {
    fail(`--cloud requires --wgsl inside repo (${REPO}), got ${opts.wgsl}`);
  }

  const stageJsonRel = ".runs/renderer/parity.json";
  const stageDiffRel = ".runs/renderer/parity-diff.png";
  const stageReplayPngRel = ".runs/renderer/replay.png";
  const stageComparePngRel = ".runs/renderer/compare.png";

  const replayArgs = [
    "--scene",
    remoteScene,
    "--wgsl",
    relWgsl,
    "--frames",
    String(opts.frames),
    "--json-out",
    stageJsonRel,
  ];
  const outFlags: string[] = ["--out", stageJsonRel];
  if (opts.jsonOnly) replayArgs.push("--json");
  if (opts.writePng) {
    replayArgs.push("--out", stageReplayPngRel);
    outFlags.push("--out", stageReplayPngRel);
  }
  if (remoteRef) {
    replayArgs.push("--ref", remoteRef);
    if (!opts.noDiff) {
      replayArgs.push("--diff-out", stageDiffRel);
      outFlags.push("--out", stageDiffRel);
    }
    if (opts.writePng) {
      replayArgs.push("--compare", stageComparePngRel);
      outFlags.push("--out", stageComparePngRel);
    }
  }
  if (opts.gate) replayArgs.push("--max-gpu-ms", "6.5");
  if (opts.benchHot) replayArgs.push("--bench-hot");

  if (!opts.jsonOnly) {
    log(
      `-> cloud Lavapipe Vulkan 1.4 replay (dev-box) ${opts.scene}${opts.refPng ? ` vs ${opts.refPng}` : ""}`,
    );
  }
  const t0 = performance.now();
  // Invoke `env ... cargo run ...` directly (not wrapped in `bash -lc`) so `compute`'s
  // capability router sees `cargo` and routes straight to dev-box instead of cargo-less Colab.
  const res = runSync([
    ...resolveComputeCmd(),
    "--cloud",
    "--no-paid",
    ...outFlags,
    "--",
    "env",
    `VK_ICD_FILENAMES=${LAVAPIPE_ICD}`,
    `VK_DRIVER_FILES=${LAVAPIPE_ICD}`,
    "ARK_VK_ALLOW_SOFTWARE=1",
    "cargo",
    "run",
    "--profile",
    "fast",
    "-p",
    "ark-vk-renderer",
    "--bin",
    "ark_vk_replay",
    "--",
    ...replayArgs,
  ]);
  const ms = performance.now() - t0;
  recordPerf("replay_cloud", ms, 1, {
    gate: opts.gate,
    benchHot: opts.benchHot,
    diff: !opts.noDiff && Boolean(opts.refPng),
    frames: opts.frames,
  });
  if (res.code !== 0) {
    console.error(`${stamp()} FAIL cloud Lavapipe replay exited ${res.code}`);
    return res.code;
  }

  const pulledJson = join(REPO, stageJsonRel);
  const pulledDiff = join(REPO, stageDiffRel);
  if (existsSync(pulledJson) && resolve(pulledJson) !== resolve(opts.jsonOut)) {
    copyFileSync(pulledJson, opts.jsonOut);
  }
  if (existsSync(pulledDiff) && resolve(pulledDiff) !== resolve(opts.diffOut)) {
    copyFileSync(pulledDiff, opts.diffOut);
  }
  finalizeReplayParity(opts.jsonOut, opts.saveBaseline, opts.jsonOnly);
  if (!opts.jsonOnly) {
    log(
      `ok cloud Lavapipe replay done (${(ms / 1000).toFixed(2)}s) | parity -> ${opts.jsonOut}${!opts.noDiff && opts.refPng ? ` | diff -> ${opts.diffOut}` : ""}`,
    );
  }
  return 0;
}

function cmdReplayL4(opts: RemoteReplayOpts): number {
  mkdirSync(RUNS_DIR, { recursive: true });
  mkdirSync(dirname(opts.diffOut), { recursive: true });
  mkdirSync(dirname(opts.jsonOut), { recursive: true });

  ensureLinuxReplayBuilt(opts.jsonOnly);

  const stageDir = mkdtempSync(join(tmpdir(), "ark-l4-replay-"));
  try {
    stageFileOrCopy(LINUX_REPLAY_BIN, join(stageDir, "ark_vk_replay"));
    stageFileOrCopy(resolve(REPO, opts.wgsl), join(stageDir, "live.wgsl"));
    stageFileOrCopy(opts.scene, join(stageDir, "scene.bin"));
    if (opts.refPng) {
      stageFileOrCopy(opts.refPng, join(stageDir, "ref.png"));
    }

    const replayArgs = [
      "--scene",
      "./scene.bin",
      "--wgsl",
      "./live.wgsl",
      "--frames",
      String(opts.frames),
      "--json-out",
      "./parity.json",
    ];
    const outFlags: string[] = ["--out", "parity.json"];
    if (opts.jsonOnly) replayArgs.push("--json");
    if (opts.writePng) {
      replayArgs.push("--out", "./replay.png");
      outFlags.push("--out", "replay.png");
    }
    if (opts.refPng) {
      replayArgs.push("--ref", "./ref.png");
      if (!opts.noDiff) {
        replayArgs.push("--diff-out", "./parity-diff.png");
        outFlags.push("--out", "parity-diff.png");
      }
      if (opts.writePng) {
        replayArgs.push("--compare", "./compare.png");
        outFlags.push("--out", "compare.png");
      }
    }
    if (opts.gate) replayArgs.push("--max-gpu-ms", "6.5");
    if (opts.benchHot) replayArgs.push("--bench-hot");

    // Stock Colab L4 images ship /usr/lib64-nvidia/libGLX_nvidia.so.0 + libvulkan.so.1.3.275 with
    // empty /etc/vulkan/icd.d. Preserve LD_LIBRARY_PATH (bash -c, not -lc), emit a temporary
    // NVIDIA ICD manifest pointing at the resolved libGLX_nvidia.so.0 path, and set VK_DRIVER_FILES.
    const remoteScript = [
      "set -euo pipefail",
      'if [ -d /usr/lib64-nvidia ]; then export LD_LIBRARY_PATH="/usr/lib64-nvidia${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"; fi',
      'if ! ls /etc/vulkan/icd.d/*nvidia*.json /usr/share/vulkan/icd.d/*nvidia*.json >/dev/null 2>&1; then',
      '  NVIDIA_LIB="libGLX_nvidia.so.0"',
      '  if [ -f /usr/lib64-nvidia/libGLX_nvidia.so.0 ]; then NVIDIA_LIB="/usr/lib64-nvidia/libGLX_nvidia.so.0"; fi',
      '  printf \'{"file_format_version":"1.0.0","ICD":{"library_path":"%s","api_version":"1.3.275"}}\\n\' "$NVIDIA_LIB" > /tmp/nvidia_icd.json',
      "  export VK_DRIVER_FILES=/tmp/nvidia_icd.json",
      "  export VK_ICD_FILENAMES=/tmp/nvidia_icd.json",
      "fi",
      "chmod +x ./ark_vk_replay",
      `./ark_vk_replay ${replayArgs.map(shQuote).join(" ")}`,
    ].join("\n");

    if (!opts.jsonOnly) {
      log(
        `-> Colab L4 Vulkan replay (compute --gpu=L4) ${opts.scene}${opts.refPng ? ` vs ${opts.refPng}` : ""}`,
      );
    }
    const t0 = performance.now();
    const res = runSync([
      ...resolveComputeCmd(),
      "--gpu=L4",
      "--no-paid",
      "--cwd",
      stageDir,
      ...outFlags,
      "--",
      "bash",
      "-c",
      remoteScript,
    ]);
    const ms = performance.now() - t0;
    recordPerf("replay_l4", ms, 1, {
      gate: opts.gate,
      benchHot: opts.benchHot,
      diff: !opts.noDiff && Boolean(opts.refPng),
      frames: opts.frames,
    });
    if (res.code !== 0) {
      console.error(`${stamp()} FAIL Colab L4 replay exited ${res.code}`);
      return res.code;
    }

    const pulledJson = join(stageDir, "parity.json");
    const pulledDiff = join(stageDir, "parity-diff.png");
    const pulledPng = join(stageDir, "replay.png");
    const pulledCmp = join(stageDir, "compare.png");
    if (existsSync(pulledJson)) copyFileSync(pulledJson, opts.jsonOut);
    if (existsSync(pulledDiff)) copyFileSync(pulledDiff, opts.diffOut);
    if (opts.writePng && existsSync(pulledPng)) copyFileSync(pulledPng, join(RUNS_DIR, "replay.png"));
    if (opts.writePng && existsSync(pulledCmp)) copyFileSync(pulledCmp, join(RUNS_DIR, "compare.png"));

    finalizeReplayParity(opts.jsonOut, opts.saveBaseline, opts.jsonOnly);
    if (!opts.jsonOnly) {
      log(
        `ok Colab L4 replay done (${(ms / 1000).toFixed(2)}s) | parity -> ${opts.jsonOut}${!opts.noDiff && opts.refPng ? ` | diff -> ${opts.diffOut}` : ""}`,
      );
    }
    return 0;
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }
}

function cmdReplay(args: string[]): number {
  const wgsl = args.includes("--wgsl") ? args[args.indexOf("--wgsl") + 1] : DEFAULT_WGSL;
  const explicitScene = args.includes("--scene") ? args[args.indexOf("--scene") + 1] : undefined;
  const scene = resolveSceneBin(explicitScene);
  const explicitRef = args.includes("--ref") ? args[args.indexOf("--ref") + 1] : undefined;
  const diffOut = args.includes("--diff-out")
    ? resolve(REPO, args[args.indexOf("--diff-out") + 1])
    : DEFAULT_DIFF_PNG;
  const cloudMode = args.includes("--cloud");
  const l4Mode = args.includes("--l4");
  if (cloudMode && l4Mode) {
    fail("cannot combine --cloud and --l4; pick one off-PC Vulkan replay mode");
  }
  const jsonOut = args.includes("--json-out")
    ? resolve(REPO, args[args.indexOf("--json-out") + 1])
    : cloudMode || l4Mode
      ? DEFAULT_PARITY_JSON
      : DEFAULT_REPORT;
  const explicitFrames = args.includes("--frames")
    ? Number(args[args.indexOf("--frames") + 1])
    : undefined;
  const frames =
    explicitFrames && Number.isFinite(explicitFrames) && explicitFrames >= 2
      ? Math.floor(explicitFrames)
      : cloudMode
        ? 2
        : 3;
  const noDiff = args.includes("--no-diff");
  const saveBaseline = args.includes("--save-baseline");
  const gate = args.includes("--gate");
  const benchHot = args.includes("--bench-hot");
  const writePng = args.includes("--png");
  const jsonOnly = args.includes("--json");
  if (!existsSync(scene)) {
    fail(`missing scene snapshot ${scene} — run 'bun client/crates/asa-client-prof/render-dev.ts live' once`);
  }
  const refPng = resolveRefPng(explicitRef);
  if (cloudMode) {
    return cmdReplayCloud({
      wgsl,
      scene,
      refPng,
      diffOut,
      jsonOut,
      noDiff,
      saveBaseline,
      gate,
      benchHot,
      writePng,
      jsonOnly,
      frames,
    });
  }
  if (l4Mode) {
    return cmdReplayL4({
      wgsl,
      scene,
      refPng,
      diffOut,
      jsonOut,
      noDiff,
      saveBaseline,
      gate,
      benchHot,
      writePng,
      jsonOnly,
      frames,
    });
  }

  ensureReplayBuilt();
  mkdirSync(dirname(jsonOut), { recursive: true });
  const cmd = [
    FAST_REPLAY_BIN,
    "--scene",
    scene,
    "--wgsl",
    wgsl,
    "--frames",
    String(frames),
    "--json-out",
    jsonOut,
  ];
  if (jsonOnly) cmd.push("--json");
  if (writePng) cmd.push("--out", join(RUNS_DIR, "replay.png"));
  if (refPng) {
    cmd.push("--ref", refPng);
    if (!noDiff) cmd.push("--diff-out", diffOut);
    if (writePng) cmd.push("--compare", join(RUNS_DIR, "compare.png"));
  }
  if (gate) cmd.push("--max-gpu-ms", "6.5");
  if (benchHot) cmd.push("--bench-hot");

  if (!jsonOnly) log(`-> byte-parity replay ${scene}${refPng ? ` vs ${refPng}` : ""}`);
  const t0 = performance.now();
  const res = runSync(cmd);
  const ms = performance.now() - t0;
  recordPerf("replay", ms, 1, { gate, benchHot, diff: !noDiff && Boolean(refPng) });
  if (res.code !== 0) {
    console.error(`${stamp()} FAIL ark_vk_replay exited ${res.code}`);
    return res.code;
  }
  finalizeReplayParity(jsonOut, saveBaseline, jsonOnly);
  if (!jsonOnly) {
    log(
      `ok byte-parity replay done (${(ms / 1000).toFixed(2)}s)${!noDiff && refPng ? ` | contact sheet -> ${diffOut}` : ""}`,
    );
  }
  return 0;
}

function cmdWatch(args: string[]) {
  const wgsl = args.includes("--wgsl") ? args[args.indexOf("--wgsl") + 1] : DEFAULT_WGSL;
  const scene = args.includes("--scene") ? args[args.indexOf("--scene") + 1] : DEFAULT_SCENE;
  const explicitRef = args.includes("--ref") ? args[args.indexOf("--ref") + 1] : undefined;
  const diffOut = args.includes("--diff-out") ? args[args.indexOf("--diff-out") + 1] : DEFAULT_DIFF_PNG;
  const noDiff = args.includes("--no-diff");
  if (!existsSync(scene)) fail(`missing scene snapshot ${scene}`);
  const refPng = resolveRefPng(explicitRef);
  ensureReplayBuilt();
  const cmd = [
    FAST_REPLAY_BIN,
    "--scene",
    scene,
    "--wgsl",
    wgsl,
    "--stdin",
    "--frames",
    "2",
    "--json-out",
    DEFAULT_REPORT,
  ];
  if (refPng) {
    cmd.push("--ref", refPng);
    if (!noDiff) cmd.push("--diff-out", diffOut);
  }
  log(`-> starting persistent warm GPU daemon (${wgsl}, OS fs.watch -> stdin, zero polling)`);
  const child = Bun.spawn(cmd, {
    cwd: REPO,
    stdin: "pipe",
    stdout: "inherit",
    stderr: "inherit",
  });
  let debounce: ReturnType<typeof setTimeout> | null = null;
  const watcher = watch(wgsl, () => {
    if (debounce) clearTimeout(debounce);
    debounce = setTimeout(() => {
      child.stdin.write("reload\n");
      child.stdin.flush();
    }, 60);
  });
  process.on("SIGINT", () => {
    watcher.close();
    child.stdin.write("quit\n");
    child.stdin.end();
    process.exit(0);
  });
}

function dirtyPaths(): string[] {
  const r = Bun.spawnSync(["git", "status", "--porcelain"], { cwd: REPO, stdout: "pipe" });
  const text = new TextDecoder().decode(r.stdout);
  return text
    .split(/\r?\n/)
    .map((l) => l.slice(3).trim())
    .filter(Boolean);
}

async function cmdCheck(args: string[]) {
  const runAll = args.includes("--all");
  const releaseMode = args.includes("--release");
  const profileArgs = releaseMode ? ["--release"] : ["--profile", "fast"];
  const profileDir = releaseMode ? "release" : "fast";
  const hostEnv = { CARGO_TARGET_DIR: "../client/renderer/target" };
  const clientEnv = { CARGO_TARGET_DIR: "../client/target" };
  const touched = (prefix: string) => runAll || dirty.some((p) => p.startsWith(prefix));
  const touchedHost =
    runAll ||
    touched("../helpers/ark-simd/") ||
    touched("../client/renderer/crates/ark-ue-bridge/") ||
    touched("../client/renderer/crates/ark-vk-renderer/") ||
    touched("../client/renderer/crates/ark-renderer-host/");
  const touchedClient = runAll || touched("../client/crates/asa-client-prof/") || touched("../client/crates/asa-client-loader/");

  const jobs: Array<() => Promise<{ label: string; code: number; ms: number; stdout: string; stderr: string }>> = [];

  // Host crates share CARGO_TARGET_DIR, so run the minimal needed subset cleanly while client runs in parallel!
  const runHostChain = async () => {
    const t0 = performance.now();
    const crates: string[] = [];
    if (touched("../helpers/ark-simd/")) crates.push("../helpers/ark-simd/Cargo.toml");
    if (touched("../client/renderer/crates/ark-ue-bridge/")) crates.push("../client/renderer/crates/ark-ue-bridge/Cargo.toml");
    if (touched("../client/renderer/crates/ark-vk-renderer/")) crates.push("../client/renderer/crates/ark-vk-renderer/Cargo.toml");
    if (touchedHost) crates.push("../client/renderer/crates/ark-renderer-host/Cargo.toml");
    if (crates.length === 0) {
      return { label: "host-crates", code: 0, ms: 0, stdout: "skipped (no dirty host crates)\n", stderr: "" };
    }
    let out = "";
    let err = "";
    for (const m of crates) {
      const r = await runAsync(m, ["cargo", "test", ...profileArgs, "--manifest-path", m], hostEnv);
      out += `[${m} ${(r.ms / 1000).toFixed(2)}s]\n${r.stdout}`;
      err += r.stderr;
      recordPerf(`test_${m.split("/")[1]}`, r.ms, 1, { profile: profileDir });
      if (r.code !== 0) return { label: m, code: r.code, ms: performance.now() - t0, stdout: out, stderr: err };
    }
    return { label: `host(${crates.length})`, code: 0, ms: performance.now() - t0, stdout: out, stderr: err };
  };

  if (touchedHost) jobs.push(runHostChain);
  if (touchedClient) {
    jobs.push(async () => {
      // Only test our owned client renderer crates unless --all is requested!
      const cmd = runAll
        ? ["cargo", "test", "--release", "--manifest-path", "../client/Cargo.toml"]
        : ["cargo", "test", "--release", "--manifest-path", "../client/Cargo.toml", "-p", "asa-client-prof", "renderer::"];
      const r = await runAsync("client-tests", cmd, clientEnv);
      recordPerf("test_client", r.ms, 1, { runAll });
      return r;
    });
  }

  log(`-> parallel check (${profileDir}, ${runAll ? "ALL crates" : "dirty crates only"})`);
  const tAll = performance.now();
  const results = await Promise.all(jobs.map((fn) => fn()));
  for (const r of results) {
    if (r.code !== 0) {
      process.stderr.write(r.stderr);
      process.stdout.write(r.stdout);
      fail(`${r.label} failed (${(r.ms / 1000).toFixed(2)}s)`);
    }
    const summaryLines = r.stdout
      .split(/\r?\n/)
      .filter((l) => l.includes("test result:") || l.startsWith("[../client/renderer/"));
    log(`ok ${r.label} (${(r.ms / 1000).toFixed(2)}s) ${summaryLines.join(" | ")}`);
  }

  if (runAll || touchedHost) {
    const tDll = performance.now();
    const buildDll = runSync(
      ["cargo", "build", ...profileArgs, "--manifest-path", "../client/renderer/crates/ark-renderer-host/Cargo.toml"],
      hostEnv,
    );
    if (buildDll.code !== 0) fail("ark-renderer-host DLL build failed");
    const hostDll = join(REPO, `../client/renderer/target/${profileDir}/ark_renderer_host.dll`);
    const dt = runSync(
      [
        "cargo",
        "test",
        "--release",
        "--manifest-path",
        "../client/Cargo.toml",
        "-p",
        "asa-client-prof",
        "dynamic_loader_uses_the_shipped_export_table_and_live_mode",
        "--",
        "--ignored",
      ],
      { ...clientEnv, ASA_RENDERER_HOST_PATH: hostDll },
    );
    recordPerf("test_shipped_dll", performance.now() - tDll, 1, { profile: profileDir });
    if (dt.code !== 0) fail("dynamic loader shipped DLL test failed");
  }

  const totalMs = performance.now() - tAll;
  recordPerf("check_total", totalMs, results.length, { profile: profileDir, runAll });
  log(`ok check complete in ${(totalMs / 1000).toFixed(2)}s`);
}

function cmdLive() {
  const hostEnv = { CARGO_TARGET_DIR: "../client/renderer/target" };
  const clientEnv = { CARGO_TARGET_DIR: "../client/target" };
  log("-> building production --release DLLs (ark-renderer-host + asa-client-loader + asa-client-prof)");
  const tBuild = performance.now();
  if (
    runSync(
      ["cargo", "build", "--release", "--manifest-path", "../client/renderer/crates/ark-renderer-host/Cargo.toml"],
      hostEnv,
    ).code !== 0
  ) {
    fail("ark-renderer-host release build failed");
  }
  if (
    runSync(
      [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        "../client/Cargo.toml",
        "-p",
        "asa-client-loader",
        "-p",
        "asa-client-prof",
      ],
      clientEnv,
    ).code !== 0
  ) {
    fail("client release build failed");
  }
  recordPerf("live_build_release", performance.now() - tBuild, 3);

  mkdirSync(RUNS_DIR, { recursive: true });
  log(`-> running live hidden proof + capturing scene snapshot -> ${DEFAULT_SCENE}`);
  const tLive = performance.now();
  const res = runSync(["bun", "../client/crates/asa-client-prof/prove-renderer.ts"], {
    ASA_RENDERER_DUMP_SCENE: DEFAULT_SCENE,
  });
  recordPerf("live_prove", performance.now() - tLive, 1);
  if (res.code !== 0) fail(`prove-renderer.ts exited ${res.code}`);

  const match = res.stdout.match(/"output":"([^"]+)"/);
  if (match) {
    const runDir = match[1].replace(/\\\\/g, "\\");
    const refPng = join(runDir, "renderer-on.png");
    if (existsSync(refPng)) {
      copyFileSync(refPng, DEFAULT_REF);
      log(`ok refreshed reference ${DEFAULT_REF} from ${refPng}`);
    }
  }
  if (!existsSync(DEFAULT_SCENE)) {
    fail(`expected captured snapshot at ${DEFAULT_SCENE} but file was not written`);
  }
  const mb = (statSync(DEFAULT_SCENE).size / (1024 * 1024)).toFixed(1);
  log(`ok live proof & snapshot capture complete (${mb} MiB)`);
}

/**
 * `once` — the 1-command offline before/after loop. Replays the durable
 * ARKVKSP2 snapshot (cache default, then `.runs/renderer/island-scene.bin`)
 * through the prebuilt `ark_vk_replay` binary with the current WGSL on disk,
 * diffing against the snapshot's `island-ref.png` neighbour. Produces
 * `vulkan.png` (rendered frame), `diff-contact-sheet.png` (3-panel ΔE sheet)
 * and `parity.json` under `--out-dir` (default `.runs/renderer`).
 * Returns the replay exit code; never builds (a stale binary just replays).
 */
function cmdOnce(args: string[]): number {
  const opt = (flag: string): string | undefined => {
    const spaced = args.indexOf(flag);
    if (spaced >= 0) return args[spaced + 1];
    const eq = args.find((a) => a.startsWith(`${flag}=`));
    return eq ? eq.slice(flag.length + 1) : undefined;
  };
  const outDir = resolve(REPO, opt("--out-dir") ?? join(RUNS_DIR, "once"));
  const scene = resolveSceneBin(opt("--scene"));
  const refPng = resolveRefPng(opt("--ref"));
  const wgsl = resolve(REPO, opt("--wgsl") ?? DEFAULT_WGSL);
  const cloudsWgsl = opt("--clouds-wgsl") ? resolve(REPO, opt("--clouds-wgsl")!) : DEFAULT_CLOUDS_WGSL;
  const framesRaw = opt("--frames");
  const frames = framesRaw !== undefined && Number.isFinite(Number(framesRaw)) && Number(framesRaw) >= 2
    ? Math.floor(Number(framesRaw))
    : 2;
  if (!existsSync(scene)) {
    fail(`missing snapshot ${scene} — run 'bun client/crates/asa-client-prof/prove-renderer.ts --cutover --save-snapshot' once`);
  }
  const replayBin = resolveReplayBin();
  if (!replayBin) {
    fail(`missing replay binary (${WORKSPACE_RELEASE_REPLAY_BIN} / ${FAST_REPLAY_BIN}) — build it first ('bun client/crates/asa-client-prof/render-dev.ts replay' or 'bun tools/openark.ts build-live-dlls --cutover')`);
  }
  mkdirSync(outDir, { recursive: true });
  const vulkanPng = join(outDir, "vulkan.png");
  const diffPng = join(outDir, "diff-contact-sheet.png");
  const parityJson = join(outDir, "parity.json");
  const cmd = [
    replayBin,
    "--scene", scene,
    "--wgsl", wgsl,
    ...(existsSync(cloudsWgsl) ? ["--clouds-wgsl", cloudsWgsl] : []),
    "--frames", String(frames),
    "--json-out", parityJson,
    "--out", vulkanPng,
  ];
  if (refPng) cmd.push("--ref", refPng, "--diff-out", diffPng);
  const t0 = performance.now();
  const res = runSync(cmd);
  const ms = performance.now() - t0;
  recordPerf("once", ms, 1, { frames, ref: Boolean(refPng) });
  if (res.code !== 0) {
    console.error(`${stamp()} FAIL ark_vk_replay (once) exited ${res.code}`);
    return res.code;
  }
  log(`ok once in ${ms.toFixed(1)} ms | ${vulkanPng}${refPng ? ` | ${diffPng} | ${parityJson}` : ""}`);
  return 0;
}

const sub = process.argv[2] ?? "replay";
const rest = process.argv.slice(3);
switch (sub) {
  case "replay": {
    const rc = cmdReplay(rest);
    if (rc !== 0) process.exit(rc);
    break;
  }
  case "watch":
    cmdWatch(rest);
    break;
  case "check":
    await cmdCheck(rest);
    break;
  case "live":
    cmdLive();
    break;
  case "once": {
    const rc = cmdOnce(rest);
    if (rc !== 0) process.exit(rc);
    break;
  }
  default:
    console.error(
      "Usage: bun client/crates/asa-client-prof/render-dev.ts <replay|watch|check|live|once> [--cloud|--l4] [--all] [--gate] [--bench-hot] [--save-baseline] [--png] [--frames <N>] [--scene <bin>] [--wgsl <wgsl>] [--ref <png>] [--diff-out <png>] [--json-out <json>] [--out-dir <dir>] [--no-diff] [--json]",
    );
    process.exit(2);
}

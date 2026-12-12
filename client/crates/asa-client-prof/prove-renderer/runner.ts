// prove-renderer runner: main live run loop (Stage U2.4 untangle).
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync,
  rmSync, watch, writeFileSync,
} from "node:fs";
import path from "node:path";
import { spawnHidden, type HiddenProcess } from "../../../../asa-render/lib/hidden-launch";
import { Failure, main, need, step, verify, waitFor } from "../../../../asa-render/lib/run";
import { isInWorldWindow } from "../../../../asa-render/tools/grind";
import {
  DEFAULT_CACHE_DIR, DEFAULT_CLIENT_LOADER_DLL, DEFAULT_ORIGIN_SCRIPT, DEFAULT_PAK99_UCAS,
  DEFAULT_PAK99_UTOC, DEFAULT_PROF_DLL, DEFAULT_STREAM_EXE, REPO_ROOT,
} from "../../../../asa-render/client-seed/launch-mp-thin";
import { readCrashBreadcrumb, formatCrashBreadcrumbDiagnosis } from "./breadcrumb";
import {
  assertCameraPoseDriftPassed, createCameraSettlementState, extractCameraPoseFromWindow,
  readLiveCameraPose, shouldRecaptureOffAfterRollback, stepCameraSettlement,
  validateCameraPoseDrift,
} from "./camera";
import { assertD3d12CapturePassed, runDxilVkBatchTranslate } from "./capture";
import {
  buildClientEnv, buildLaunchPlan, getRequiredSettlementWindows, missingArtifactMessage,
  parseCliArgs, PROVE_TELEMETRY_WINDOW_MS, PROVE_WINDOWS_PER_LEGACY_WINDOW, resolveFpsCapArgs,
  resolveRendererHostDll, resolveRequiredArtifacts, resolveVkPipelineDll,
} from "./cli";
import { assertPassLadderPassed, runPassLadder } from "./ladder";
import {
  captureScreenshotPixels, click, cloneInstall, getUser32, harvestBenchSave, hiddenClientWindow,
  resolveBenchSaveCacheDir, screenshot, seedBenchSave, writeScreenshotPng, type ScreenshotCapture,
} from "./launch";
import {
  assertParityLintPassed, findShadowPassPairs, isCutoverTransitionWindow, isSteadyCutoverWindow,
  resolveRealShaderLintPngs, runParityLint,
} from "./lint";
import {
  assertRealShaderCutoverPassed, buildBenchReceipt, buildRealShaderCutoverSummary,
  parseRealShaderReceiptsFile, runRealShaderPixelLint, writeBenchReceiptAtomic,
} from "./receipt";
import {
  recordProgressSnapshot, type PhaseMarks,
} from "./progress";
import {
  SNAPSHOT_DUMP_ENV, copyRendererOffToSnapshotRef,
  type CameraDriftLimits, type CameraPose, type TelemetryRecord, type Window,
} from "./types";

/** Facade entrypoint path (ladder children must spawn it, not this module). */
const PROVE_RENDERER_FACADE_PATH = path.join(path.dirname(import.meta.path), "..", "prove-renderer.ts");

export async function runProveRendererMain(): Promise<void> {
  await main("renderer-phase2", async () => {
  const cli = parseCliArgs(process.argv.slice(2), process.env);
  const {
    onlyPlan, smoke, allowLintFail, baselinePngPath, cutoverMode, realShaderCutover, shadowVerify,
    nativeBaseline, uncapped,
    vkPipelineDllPath, captureD3d12, passFilter, rtReadback, maxCameraDriftCm, maxCameraRotDeg,
    passAllowlist, minVramMb, crashBreadcrumbPath: cliCrashBreadcrumbPath,
    passLadder, outPath: cliOutPath, saveSnapshot: cliSaveSnapshot, freshSave, seedSave,
  } = cli;
  const driftLimits: CameraDriftLimits = {
    maxTranslationCm: maxCameraDriftCm,
    maxRotationDeg: maxCameraRotDeg,
  };
  // Stage P1.5 progress ledger: phase marks feed the durable
  // test-image-(N).png archive + progress-history.jsonl record at exit.
  const marks: PhaseMarks = { runStartMs: Date.now() };
  const offWindows = smoke ? 1 : 3;
  const onWindows = smoke ? (realShaderCutover ? 2 : 1) : (cutoverMode ? 4 : 3);
  // Legacy host proofs run telemetry at PROVE_TELEMETRY_WINDOW_MS (500 ms vs
  // the 5 s default), so window-count failure thresholds scale ×10 to keep
  // the same time-based grace. Other modes keep 5 s windows (scale 1).
  const missedScale = (!realShaderCutover && !captureD3d12 && !nativeBaseline) ? PROVE_WINDOWS_PER_LEGACY_WINDOW : 1;
  const requiredSettlementWindows = getRequiredSettlementWindows({ smoke, realShaderCutover });
  if (passLadder) {
    // Progressive ladder: one isolated child run per rung (own cwd isolates the
    // run.ts pid lock, own crash-breadcrumb.txt per rung). Children run without
    // --pass-ladder, so no recursion; each child caps frames at -FPS=60.
    const ladderOutPath = cliOutPath
      ? path.resolve(cliOutPath)
      : path.join(REPO_ROOT, ".runs", "renderer", "pass-ladder.json");
    const rungRoot = path.join(REPO_ROOT, ".runs", "renderer", "pass-ladder-rungs");
    mkdirSync(rungRoot, { recursive: true });
    const receipt = runPassLadder({
      rungs: passLadder,
      outPath: ladderOutPath,
      runRung: (rung) => {
        const slug = rung.label.replace(/[^a-z0-9]+/gi, "-").replace(/^-+|-+$/g, "") || "rung";
        const rungDir = path.join(rungRoot, slug);
        mkdirSync(rungDir, { recursive: true });
        const rungBreadcrumbPath = path.join(rungDir, "crash-breadcrumb.txt");
        const childArgs = ["--real-shader-cutover", "--shadow-verify"];
        if (smoke) childArgs.push("--smoke");
        if (allowLintFail) childArgs.push("--allow-lint-fail");
        if (cli.maxShadowPasses !== undefined) childArgs.push(`--max-shadow-passes=${cli.maxShadowPasses}`);
        if (vkPipelineDllPath) childArgs.push(`--vk-pipeline-dll=${vkPipelineDllPath}`);
        if (baselinePngPath) childArgs.push(`--baseline-png=${baselinePngPath}`);
        if (passFilter) childArgs.push(`--pass-filter=${passFilter}`);
        if (minVramMb !== undefined) childArgs.push(`--min-vram-mb=${minVramMb}`);
        if (rung.allowlist) childArgs.push(`--pass-allowlist=${rung.allowlist}`);
        childArgs.push(
          `--crash-breadcrumb-path=${rungBreadcrumbPath}`,
          `--max-camera-drift-cm=${maxCameraDriftCm}`,
          `--max-camera-rot-deg=${maxCameraRotDeg}`,
        );
        const res = Bun.spawnSync([process.execPath, PROVE_RENDERER_FACADE_PATH, ...childArgs], {
          cwd: rungDir, stdout: "pipe", stderr: "pipe",
        });
        const combined = `${res.stdout.toString()}\n${res.stderr.toString()}`;
        try {
          writeFileSync(path.join(rungDir, "child.log"), combined);
        } catch { /* diagnostic only */ }
        const diagnosisLine = combined.split(/\r?\n/).filter((l) => l.includes("crash breadcrumb:")).at(-1);
        return {
          passed: res.exitCode === 0,
          exitCode: res.exitCode,
          diagnosis: diagnosisLine,
          crashBreadcrumb: readCrashBreadcrumb(rungBreadcrumbPath),
          childLog: combined,
          childLogPath: path.join(rungDir, "child.log"),
        };
      },
    });
    console.log(JSON.stringify({ mode: "pass-ladder", passed: receipt.passed, failedRung: receipt.failedRung, outPath: ladderOutPath }));
    assertPassLadderPassed(receipt, allowLintFail);
    await verify("pass-ladder receipt written and all rungs passed", () => receipt.passed);
    return;
  }
  const vkPipelineDll = resolveVkPipelineDll(REPO_ROOT, vkPipelineDllPath);
  // --dry-run/--plan: print the resolved plan BEFORE any artifact pre-check,
  // so a machine without compiled DLLs still produces an actionable plan.
  // (The plan itself is the postcondition `main()` requires, hence verify().)
  if (onlyPlan || cli.dryRun) {
    const plan = buildLaunchPlan(cli, { vkPipelineDll });
    console.log(JSON.stringify(plan, null, 2));
    await verify("dry-run launch plan resolved", () => plan.dryRun === true && Array.isArray(plan.requiredArtifacts));
    return;
  }
  const hostDll = resolveRendererHostDll(REPO_ROOT);
  const requiredFiles = resolveRequiredArtifacts({ realShaderCutover, vkPipelineDll, cutoverMode, hostDll });
  for (const file of requiredFiles) {
    await need(`built ${path.basename(file)}`, () => existsSync(file) || missingArtifactMessage(file));
  }
  await need("no existing ArkAscended.exe", () => {
    const res = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq ArkAscended.exe", "/NH"]);
    return res.exitCode === 0 && !res.stdout.toString().includes("ArkAscended.exe");
  });
  const parent = path.join(REPO_ROOT, ".runs", "renderer");
  mkdirSync(parent, { recursive: true });
  const output = mkdtempSync(path.join(parent, "island-"));
  const win64 = await step("prepare isolated game tree", () => cloneInstall(output));
  marks.cloneDoneMs = Date.now();
  console.log(output);

  const artifact = path.join(win64, "VERSION.dll");
  const payload = path.join(win64, "asa_client_payload.dll");
  const deployedVkPipelineDll = path.join(win64, "ark_vk_pipeline.dll");
  const sidecar = path.join(output, "asa_opt_override.env");
  const telemetry = path.join(output, "asa_client_prof.jsonl");
  const parityAuditPath = path.join(output, "parity-audit.json");
  const receiptsOutPath = path.join(output, "pass_receipts.json");
  const crashBreadcrumbPath = cliCrashBreadcrumbPath ?? path.join(output, "crash-breadcrumb.txt");
  const d3d12CaptureDir = path.join(output, "d3d12-capture");
  const d3d12ManifestPath = path.join(d3d12CaptureDir, "manifest.json");
  const spirvOutDir = path.join(output, "spirv");
  if (captureD3d12) {
    mkdirSync(d3d12CaptureDir, { recursive: true });
  }
  const args = [path.join(win64, "ArkAscended.exe"), "TheIsland_WP?AltSaveDirectoryName=AsaBenchRenderer",
    "-NoBattlEye", "-NOSPLASH", "-unattended", "-Windowed", "-ResX=1920", "-ResY=1080",
    "-AltSaveDirectoryName=AsaBenchRenderer", "-NoHangDetection",
    // Visual-clarity proofs measure pixels, not speed: cap the frame rate so the
    // proof never monopolizes the GPU (coexists quietly with other games).
    // `--uncapped` (Phase 3 · Track 4 benchmarks) omits the cap entirely.
    ...resolveFpsCapArgs(cli)];
  const env = buildClientEnv({
    outputDir: output,
    hostDll,
    sidecarPath: sidecar,
    telemetryPath: telemetry,
    parityAuditPath,
    vkPipelineDll: deployedVkPipelineDll,
    receiptsOutPath,
    crashBreadcrumbPath,
    snapshotPath: cliSaveSnapshot,
    cli,
    parentEnv: process.env,
  });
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
  let proofPassed = false;
  let parityLintRan = false;
  // Cached beach seed save (Stage P1.3, opt-in since P1.6): seeded before
  // launch only with `--seed-save` (default off — seeding slowed UE5 boot
  // ~60s live); still harvested after a successful spawned run when the
  // cache had no seed yet (or `--fresh-save` forced a recreate) so a later
  // `--seed-save` run has a seed ready.
  const benchSaveCacheDir = resolveBenchSaveCacheDir(process.env);
  let saveAlreadyCached = false;
  let spawnedRun = false;
  const needsSeedHarvest = () => completed && spawnedRun && (!saveAlreadyCached || freshSave);
  const closeClientCleanly = async () => {
    if (!client?.isAlive()) return;
    // In-process WM_CLOSE: the old `windowOp(.., "close")` spawned a fresh bun
    // + hidden desktop per re-post (up to 5× during shutdown drain).
    const postClose = async () => {
      const hwnd = hiddenClientWindow(client!.pid);
      if (hwnd) {
        try { getUser32().symbols.PostMessageW(hwnd, 0x0010, 0n, 0n); } catch { /* re-posted by caller loop */ }
      }
    };
    const taskkillAndWait = async (waitMs: number) => {
      // No `/F`: taskkill sends WM_CLOSE to GUI apps and waits for a clean exit (code 0).
      Bun.spawnSync(["taskkill", "/PID", String(client!.pid)]);
      await client!.waitExit(waitMs).catch(() => {});
    };
    if (completed && saveAlreadyCached && seedSave) {
      // Post-rollback shutdown with a pristine cached seed: screenshots,
      // parity audit, snapshot and rollback are ALL already verified and no
      // first-time seed harvest is pending, so the save flush is not
      // load-bearing — but the old snappy 2.5 s WM_CLOSE + taskkill killed
      // ArkAscended.exe mid-quit (forcedExit, exit 3) live. Give graceful
      // WM_CLOSE up to 12 s (3 x 4_000 ms polling waitExit, re-posting
      // WM_CLOSE between polls) before falling back to taskkill, so clean
      // runs exit 0 with forcedExit=false (typically ~3-5 s).
      await postClose();
      for (let attempt = 0; attempt < 3 && client.isAlive(); attempt++) {
        await client.waitExit(4_000).catch(() => {});
        if (client.isAlive()) await postClose();
      }
      if (client.isAlive()) await taskkillAndWait(4_000);
      forcedExit = client.isAlive();
      return;
    }
    if (completed) {
      // Harvesting a new seed save: keep the graceful drain (re-posted
      // WM_CLOSE, 3 * 5 s) so UE5 flushes `TheIsland_WP.ark` cleanly.
      await postClose();
      for (let attempt = 0; attempt < 3 && client.isAlive(); attempt++) {
        await client.waitExit(5_000).catch(() => {});
        if (client.isAlive()) await postClose();
      }
      if (client.isAlive()) await taskkillAndWait(5_000);
      forcedExit = client.isAlive();
      return;
    }
    // Graceful WM_CLOSE first, re-posted while the client drains its save/quit path;
    // a single 12 s wait raced UE5 shutdown and left `forcedExit` true on clean runs.
    await postClose();
    for (let attempt = 0; attempt < 4 && client.isAlive(); attempt++) {
      await client.waitExit(6_000).catch(() => {});
      if (client.isAlive()) await postClose();
    }
    if (client.isAlive()) await taskkillAndWait(12_000);
    forcedExit = client.isAlive();
  };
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
        marks.streamDoneMs = Date.now();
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
    if (realShaderCutover) {
      copyFileSync(vkPipelineDll, deployedVkPipelineDll);
    }
    writeFileSync(sidecar, cutoverMode ? "ASA_RUST_RENDERER=0\nASA_RUST_RENDERER_CUTOVER=0\n" : "ASA_RUST_RENDERER=0\n");
    writeFileSync(telemetry, "");
    if (seedSave) {
      // Cached beach seed (opt-in only): ASA boots directly into the spawned
      // survivor, skipping character creation + wake-up animation.
      saveAlreadyCached = seedBenchSave(path.join(output, "game"), benchSaveCacheDir);
      if (saveAlreadyCached) console.log(`[prove-renderer] seeded AsaBenchRenderer from ${benchSaveCacheDir}`);
    }
    client = launch(args, "client.log", { cwd: win64, env });
    const active = client;
    console.log(`ArkAscended.exe PID ${active.pid} on ${active.desktopName}`);
    const pending = new Set<() => void>();
    let rescan = false;
    let signaledUnixMs = Date.now();
    const wake = () => {
      signaledUnixMs = Date.now();
      rescan = true;
      for (const notify of pending) notify();
    };
    const watcher = watch(telemetry, wake);
    const captureWatcher = captureD3d12 ? watch(d3d12CaptureDir, wake) : undefined;
    const stop = AbortSignal.timeout(240_000);
    stop.addEventListener("abort", () => { for (const notify of pending) notify(); });
    void active.exited.then(() => { for (const notify of pending) notify(); });
    let read = 0;
    let exeBase: bigint | undefined;
    let windowChecks = 0;
    let off = 0;
    let on = 0;
    let missed = 0;
    let rollbackAttempts = 0;
    let settlement = createCameraSettlementState();
    let shadowPairBypassed = false;
    let offCamera: CameraPose | null = null;
    let initialOffCamera: CameraPose | null = null;
    let onCamera: CameraPose | null = null;
    let offRecapturedAfterRollback = false;
    // Phased menu clicks (in-process). The old loop blindly alternated
    // create/spawn every 2nd window via a bun subprocess per click
    // (`windowOp`), burning ~10 windows at 5 s cadence before the survivor
    // spawned. Phased: Create once, Spawn at the next window, then retry
    // Spawn only every 4 windows until the sampled camera reports spawned.
    let menuPhase: "none" | "create_clicked" | "spawn_clicked" = "none";
    let menuClickWin = -1;
    let menuSpawnAttempts = 0;
    const clickMenuStep = (hwnd: bigint, win: number, spawned: boolean) => {
      if (spawned) {
        menuPhase = "none";
        menuClickWin = -1;
        menuSpawnAttempts = 0;
        return;
      }
      if (menuPhase === "none") {
        click(hwnd, 0.87, 0.89); // Create survivor
        menuPhase = "create_clicked";
        menuClickWin = win;
        menuSpawnAttempts = 0;
      } else if (menuPhase === "create_clicked" && win > menuClickWin) {
        click(hwnd, 0.87, 0.9); // Spawn survivor (character card ready next window)
        menuPhase = "spawn_clicked";
        menuClickWin = win;
        menuSpawnAttempts = 1;
      } else if (menuPhase === "spawn_clicked" && win >= menuClickWin + 4) {
        if (menuSpawnAttempts >= 6) {
          // Spawn clicks keep missing — likely the Create click itself missed
          // during loading, so we never left the main menu. Restart the phase.
          menuPhase = "none";
          menuSpawnAttempts = 0;
          return;
        }
        click(hwnd, 0.87, 0.9);
        menuClickWin = win;
        menuSpawnAttempts++;
      }
    };
    const watcherLatencyMs: number[] = [];
    const matched: Window[] = [];
    const sampleCamera = (rec: Window): CameraPose | null =>
      extractCameraPoseFromWindow(rec) ?? (exeBase !== undefined ? readLiveCameraPose(active.pid, exeBase, rec.win) : null);

    try {
      while (!stop.aborted && active.isAlive()) {
        if (captureD3d12 && existsSync(d3d12ManifestPath)) {
          const captureCamera = exeBase !== undefined ? readLiveCameraPose(active.pid, exeBase) : null;
          const captureHwnd = hiddenClientWindow(active.pid);
          if (captureHwnd) {
            try { screenshot(captureHwnd, path.join(output, "d3d12-capture-frame.png")); } catch { /* diagnostic only */ }
          }
          await closeClientCleanly();
          const d3d12Capture = await step("batch-translate captured D3D12 DXIL shaders via ark-dxil-vk", () =>
            runDxilVkBatchTranslate({
              captureDir: d3d12CaptureDir,
              spirvOutDir,
              passFilter,
              rtReadback,
            }));
          writeFileSync(
            path.join(output, "result.json"),
            JSON.stringify(
              {
                mode: "capture-d3d12",
                windowChecks,
                watcherLatencyMs,
                captureCamera,
                d3d12Capture,
                allowLintFail,
              },
              null,
              2,
            ),
          );
          console.log(JSON.stringify({
            rdgPasses: d3d12Capture.rdgPassCount,
            matchedPasses: d3d12Capture.matchedRdgPassCount,
            shaders: d3d12Capture.translation,
          }));
          completed = true;
          assertD3d12CapturePassed(d3d12Capture, allowLintFail);
          return;
        }
        const log = readFileSync(telemetry, "utf8");
        const lastComplete = log.lastIndexOf("\n") + 1;
        for (const line of log.slice(read, lastComplete).trim().split("\n").filter(Boolean)) {
          const parsedRec = JSON.parse(line) as TelemetryRecord;
          if (parsedRec.event === "prof_init" && "exe_base" in parsedRec && typeof parsedRec.exe_base === "string") {
            exeBase = BigInt(parsedRec.exe_base);
            continue;
          }
          if (parsedRec.rust_renderer?.stage === "rejected") {
            throw new Failure(parsedRec.rust_renderer.reason ?? "renderer rejected");
          }
          if (parsedRec.event !== "window") continue;
          const rec = parsedRec as Window;
          marks.firstWindowMs ??= Date.now();
          const published = rec.rust_renderer?.published_unix_us;
          if (published !== undefined) {
            const latency = signaledUnixMs - published / 1000;
            if (latency >= -1) watcherLatencyMs.push(Math.max(0, latency));
          }
          const hwnd = hiddenClientWindow(active.pid);
          windowChecks++;
          const camera = sampleCamera(rec);
          if (camera?.spawned) { spawnedRun = true; marks.spawnedMs ??= Date.now(); }
          const cutoverTransition = cutoverMode && isCutoverTransitionWindow(rec);
          const cutoverActive = cutoverMode && isSteadyCutoverWindow(rec);
          const inWorld = isInWorldWindow(rec) || (off >= offWindows && cutoverTransition);
          console.log(JSON.stringify({
            window: rec.win, fps: rec.mean_fps, gpuMs: rec.gpu_ms,
            vramMiB: rec.vram_local_mb, world: inWorld,
            camera: camera ? {
              x: Math.round(camera.x), y: Math.round(camera.y), z: Math.round(camera.z),
              pitch: Number(camera.pitch.toFixed(2)), yaw: Number(camera.yaw.toFixed(2)),
              spawned: camera.spawned,
            } : null,
            renderer: rec.rust_renderer,
            ...(rec.real_shader_cutover ? { realShaderCutover: rec.real_shader_cutover } : {}),
          }));

          if (captureD3d12) {
            if ((!inWorld || !camera?.spawned) && hwnd && (rec.frames ?? 0) >= 1) {
              clickMenuStep(hwnd, rec.win, camera?.spawned ?? false);
            }
            continue;
          }

          // Same-frame ShadowVerify pairs (native RTV0 readback + offscreen
          // Vulkan PNG from one executed pass) are camera-independent: when a
          // pair exists and shadow passes executed in-world, settlement drift
          // is meaningless, so proceed straight to the E010 lint. Whole-screen
          // A/B captures still require full camera settlement below.
          if (
            !settlement.settled
            && realShaderCutover
            && shadowVerify
            && (rec.real_shader_cutover?.shadow_passes ?? 0) > 0
            && findShadowPassPairs(output).length > 0
          ) {
            settlement = {
              ...settlement,
              settled: true,
              settledCamera: settlement.settledCamera ?? camera,
              settledAtWindow: rec.win,
            };
            shadowPairBypassed = true;
            marks.settledMs ??= Date.now();
            console.log(`[prove-renderer] shadow-pair settlement bypass at window ${rec.win} (same-frame pair present)`);
          }

          if (!settlement.settled) {
            const stepped = stepCameraSettlement(
              settlement,
              { inWorld, camera, windowIndex: rec.win },
              {
                requiredStableWindows: requiredSettlementWindows,
                maxTranslationCm: maxCameraDriftCm,
                maxRotationDeg: maxCameraRotDeg,
              },
            );
            settlement = stepped.state;
            if (settlement.settled) marks.settledMs ??= Date.now();
            if (!settlement.settled) {
              // Require at least 1 rendered frame (`frames >= 1`) so we never
              // send mouse clicks into a 0-FPS loading window before UE5 Slate
              // finishes initializing (which caused a null-deref crash in
              // GameThread), while still working on the 5–10 FPS menu vista
              // where `frames >= 10` at 500 ms cadence starved clicks.
              if (stepped.action !== "wait_settle" && hwnd && (rec.frames ?? 0) >= 1) {
                clickMenuStep(hwnd, rec.win, camera?.spawned ?? false);
              }
              continue;
            }
          } else if (!inWorld && !shadowPairBypassed) {
            continue;
          }

          if (realShaderCutover) {
            const curCamera = sampleCamera(rec) ?? settlement.settledCamera;
            const realNativePng = baselinePngPath && existsSync(baselinePngPath)
              ? baselinePngPath
              : path.join(output, "real-shader-native.png");
            const realVulkanPng = path.join(output, "real-shader-cutover.png");
            // If camera moved between the first settled capture and this window (e.g. late wake-up twitch),
            // reset settlement and recapture real-shader-native.png once stable so E010 compares identical poses.
            if (!baselinePngPath && offCamera && curCamera && !validateCameraPoseDrift(offCamera, curCamera, driftLimits).passed) {
              settlement = createCameraSettlementState();
              const restepped = stepCameraSettlement(
                settlement,
                { inWorld, camera: curCamera, windowIndex: rec.win },
                { requiredStableWindows: requiredSettlementWindows, maxTranslationCm: maxCameraDriftCm, maxRotationDeg: maxCameraRotDeg },
              );
              settlement = restepped.state;
              offCamera = null;
              matched.length = 0;
              continue;
            }
            matched.push(rec);
            if (matched.length === 1) {
              // Pose anchor only: the native PNG is captured back-to-back with the
              // Vulkan PNG below (same settled moment), never windows apart, so
              // drifting cloud shadows cannot skew E010.
              offCamera = curCamera;
            }
            const waitingForShadow = shadowVerify
              && (rec.real_shader_cutover?.shadow_passes ?? 0) === 0
              && matched.length < onWindows + 4;
            if (matched.length >= onWindows && !waitingForShadow) {
              onCamera = curCamera;
              // Same-frame pair first (native RTV0 readback + offscreen Vulkan PNG
              // from one executed pass); otherwise capture both whole-screen PNGs
              // back-to-back in-process (<200 ms apart on the settled camera).
              const shadowPair = resolveRealShaderLintPngs({
                outputDir: output,
                nativePngPath: realNativePng,
                vulkanPngPath: realVulkanPng,
              }).shadowPair;
              // Same-frame pairs need no camera-drift gate (one frame by construction).
              const cameraDrift = baselinePngPath || shadowPair
                ? undefined
                : validateCameraPoseDrift(offCamera, onCamera, driftLimits);
              let backToBackCaptureMs: number | null = null;
              if (!shadowPair && hwnd) {
                const startedAt = Date.now();
                let grabbedNative: ScreenshotCapture | undefined;
                let grabbedVulkan: ScreenshotCapture | undefined;
                try {
                  if (!baselinePngPath) grabbedNative = captureScreenshotPixels(hwnd);
                  grabbedVulkan = captureScreenshotPixels(hwnd);
                } catch {
                  grabbedNative = undefined;
                  grabbedVulkan = undefined;
                }
                const grabbedAt = Date.now();
                backToBackCaptureMs = grabbedAt - startedAt;
                if (grabbedVulkan) {
                  if (grabbedNative && !baselinePngPath) writeScreenshotPng(grabbedNative, realNativePng);
                  writeScreenshotPng(grabbedVulkan, realVulkanPng);
                } else {
                  if (!baselinePngPath) screenshot(hwnd, realNativePng);
                  screenshot(hwnd, realVulkanPng);
                }
              }
              await closeClientCleanly();
              if (!existsSync(receiptsOutPath)) {
                throw new Failure(`pass_receipts.json not emitted at ${receiptsOutPath}`);
              }
              const receiptsFile = parseRealShaderReceiptsFile(readFileSync(receiptsOutPath, "utf8"));
              const realShaderSummary = buildRealShaderCutoverSummary({
                receiptsPath: receiptsOutPath,
                pipelineDllPath: deployedVkPipelineDll,
                passFilter,
                passAllowlist,
                minVramMb,
                crashBreadcrumb: readCrashBreadcrumb(crashBreadcrumbPath),
                receiptsFile,
                telemetryWindows: matched,
              });
              const lintPngs = resolveRealShaderLintPngs({
                outputDir: output,
                nativePngPath: realNativePng,
                vulkanPngPath: realVulkanPng,
              });
              const parityLint = runRealShaderPixelLint(output, {
                receiptsPath: receiptsOutPath,
                nativePngPath: lintPngs.nativePngPath,
                vulkanPngPath: lintPngs.vulkanPngPath,
                baselinePngPath: lintPngs.shadowPair ? undefined : baselinePngPath,
              });
              parityLintRan = true; marks.lintDoneMs = Date.now();
              writeFileSync(
                path.join(output, "result.json"),
                JSON.stringify(
                  {
                    mode: "real-shader-cutover",
                    shadowVerify,
                    windowChecks,
                    watcherLatencyMs,
                    offCamera,
                    onCamera,
                    ...(cameraDrift ? { cameraDrift } : {}),
                    ...(lintPngs.shadowPair ? { shadowPair: lintPngs.shadowPair } : {}),
                    ...(backToBackCaptureMs !== null ? { backToBackCaptureMs } : {}),
                    cameraSettlement: {
                      preSpawnSkipped: settlement.preSpawnSkipped,
                      unsettledSkipped: settlement.unsettledSkipped,
                      settledAtWindow: settlement.settledAtWindow,
                      stableWindows: settlement.stableWindows,
                    },
                    realShaderCutover: realShaderSummary,
                    parityLint,
                    allowLintFail,
                  },
                  null,
                  2,
                ),
              );
              if (cliOutPath) {
                // Canonical bench receipt for bench-real-shader.ts (Phase 3 · Track 4):
                // written before the strict asserts so a failed lint still leaves
                // evidence, but a non-zero exit means the bench ignores it.
                writeBenchReceiptAtomic(path.resolve(cliOutPath), buildBenchReceipt({
                  mode: "real-shader-cutover",
                  uncapped,
                  windows: matched,
                  parityLint,
                }));
              }
              console.log(JSON.stringify({
                mode: "real-shader-cutover",
                shadowVerify,
                active: realShaderSummary.active,
                registeredPsos: realShaderSummary.registeredPsos,
                skippedMeshPsos: realShaderSummary.skippedMeshPsos,
                cutoverPasses: realShaderSummary.cutoverPasses,
                shadowPasses: realShaderSummary.shadowPasses,
                nativeFallbackPasses: realShaderSummary.nativeFallbackPasses,
                totalVulkanGpuMs: realShaderSummary.totalVulkanGpuMs,
                totalReceipts: realShaderSummary.totalReceipts,
                pixelDiff: parityLint.pixelDiff?.whole_frame ?? null,
              }));
              completed = true;
              if (cameraDrift) {
                assertCameraPoseDriftPassed(cameraDrift);
              }
              assertRealShaderCutoverPassed(realShaderSummary, allowLintFail, { shadowVerify });
              assertParityLintPassed(parityLint, allowLintFail);
              proofPassed = true;
              return;
            }
            continue;
          }

          if (nativeBaseline) {
            // Stock baseline: collect settled in-world telemetry windows, then
            // emit the canonical bench receipt (cutover/vis-cull strictly OFF
            // via buildClientEnv) and finish. No screenshots or pixel lint —
            // the native run is the reference every OpenARK run diffs against.
            matched.push(rec);
            if (matched.length >= onWindows) {
              await closeClientCleanly();
              const receipt = buildBenchReceipt({
                mode: "native-baseline",
                uncapped,
                windows: matched,
              });
              if (cliOutPath) {
                writeBenchReceiptAtomic(path.resolve(cliOutPath), receipt);
              }
              writeFileSync(
                path.join(output, "result.json"),
                JSON.stringify(
                  {
                    mode: "native-baseline",
                    uncapped,
                    windowChecks,
                    watcherLatencyMs,
                    cameraSettlement: {
                      preSpawnSkipped: settlement.preSpawnSkipped,
                      unsettledSkipped: settlement.unsettledSkipped,
                      settledAtWindow: settlement.settledAtWindow,
                      stableWindows: settlement.stableWindows,
                    },
                    receipt,
                    allowLintFail,
                  },
                  null,
                  2,
                ),
              );
              console.log(JSON.stringify({
                mode: "native-baseline",
                uncapped,
                metrics: receipt.metrics,
                e010: receipt.e010,
              }));
              completed = true;
              return;
            }
          }

          if (off < offWindows && rec.rust_renderer?.stage === "hot_toggle_off") {
            matched.push(rec);
            if (++off === offWindows) {
              offCamera = sampleCamera(rec) ?? settlement.settledCamera;
              initialOffCamera = offCamera;
              if (!hwnd) throw new Failure("no hidden ASA window for renderer-off.png");
              screenshot(hwnd, path.join(output, "renderer-off.png"));
              marks.offCaptureMs = Date.now();
              writeFileSync(
                sidecar,
                cutoverMode ? "ASA_RUST_RENDERER=1\nASA_RUST_RENDERER_CUTOVER=1\n" : "ASA_RUST_RENDERER=1\n",
              );
              marks.cutoverToggleMs = Date.now();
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
              onCamera = sampleCamera(rec);
              if (!hwnd) throw new Failure("no hidden ASA window for renderer-on.png");
              screenshot(hwnd, path.join(output, cutoverMode ? "renderer-cutover-on.png" : "renderer-on.png"));
              marks.onCaptureMs = Date.now();
              writeFileSync(
                sidecar,
                cutoverMode ? "ASA_RUST_RENDERER=0\nASA_RUST_RENDERER_CUTOVER=0\n" : "ASA_RUST_RENDERER=0\n",
              );
            }
          } else if (
            rec.rust_renderer?.enabled
            && ++missed >= missedScale * (cutoverMode ? ((rec.rust_renderer.discovery_frames ?? 0) > 0 ? 15 : 5) : 3)
          ) {
            throw new Failure(`playable windows without a host submission/cutover: ${JSON.stringify(rec.rust_renderer)}`);
          }
          if (rec.rust_renderer?.stage === "hot_toggle_off" && on >= onWindows) {
            marks.rollbackMs ??= Date.now();
            const nativePngPath = path.join(output, "renderer-off.png");
            if (shouldRecaptureOffAfterRollback(offCamera, onCamera, driftLimits)) {
              if (rec.frames < 10 && rollbackAttempts < 2) {
                rollbackAttempts++;
                continue;
              }
              const postOffCamera = sampleCamera(rec);
              const postDrift = validateCameraPoseDrift(postOffCamera, onCamera, driftLimits);
              if (postDrift.passed && postOffCamera) {
                const postOffPath = path.join(output, "renderer-off-post.png");
                if (!hwnd) throw new Failure("no hidden ASA window for renderer-off-post.png");
                screenshot(hwnd, postOffPath);
                if (existsSync(nativePngPath)) {
                  renameSync(nativePngPath, path.join(output, "renderer-off-pre.png"));
                }
                renameSync(postOffPath, nativePngPath);
                offCamera = postOffCamera;
                offRecapturedAfterRollback = true;
              }
            }
            const cameraDrift = validateCameraPoseDrift(offCamera, onCamera, driftLimits);
            const rustPngs = cutoverMode
              ? [path.join(output, "renderer-cutover-on.png")].filter((f) => existsSync(f))
              : matched.flatMap((window) => {
                  const renderer = window.rust_renderer;
                  if (!renderer?.render_ms || renderer.render_frame === undefined) return [];
                  const file = path.join(output, `renderer-rust-${renderer.render_frame}.png`);
                  return existsSync(file) ? [file] : [];
                });
            const vulkanPngPath = cutoverMode
              ? path.join(output, "renderer-cutover-on.png")
              : (rustPngs[0] ?? path.join(output, "renderer-on.png"));
            const parityLint = runParityLint(parityAuditPath, output, {
              nativePngPath,
              vulkanPngPath,
              baselinePngPath,
            });
            parityLintRan = true; marks.lintDoneMs = Date.now();
            writeFileSync(
              path.join(output, "result.json"),
              JSON.stringify(
                {
                  windowChecks,
                  watcherLatencyMs,
                  offCamera,
                  onCamera,
                  ...(offRecapturedAfterRollback ? { initialOffCamera, offRecapturedAfterRollback } : {}),
                  cameraDrift,
                  cameraSettlement: {
                    preSpawnSkipped: settlement.preSpawnSkipped,
                    unsettledSkipped: settlement.unsettledSkipped,
                    settledAtWindow: settlement.settledAtWindow,
                    stableWindows: settlement.stableWindows,
                  },
                  matched,
                  rollback: rec,
                  rustPngs,
                  cutoverMode,
                  allowLintFail,
                  parityLint,
                },
                null,
                2,
              ),
            );
            completed = true;
            if (rustPngs.length === 0) throw new Failure("the live host produced no timed Vulkan frame or PNG");
            assertCameraPoseDriftPassed(cameraDrift);
            assertParityLintPassed(parityLint, allowLintFail);
            // `--save-snapshot`: pair the host-written ARKVKSP2 snapshot with
            // this run's native reference so the offline loop can replay it.
            if (cliSaveSnapshot) {
              if (!existsSync(cliSaveSnapshot)) {
                throw new Failure(`--save-snapshot requested but the Rust host wrote no snapshot at ${cliSaveSnapshot} (${SNAPSHOT_DUMP_ENV} not honoured by this run)`);
              }
              const refPath = copyRendererOffToSnapshotRef(output, cliSaveSnapshot);
              console.log(JSON.stringify({ snapshot: cliSaveSnapshot, snapshotRef: refPath ?? null }));
            }
            proofPassed = true;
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
      if (captureD3d12 && existsSync(d3d12ManifestPath)) {
        const d3d12Capture = await step("batch-translate captured D3D12 DXIL shaders via ark-dxil-vk", () =>
          runDxilVkBatchTranslate({ captureDir: d3d12CaptureDir, spirvOutDir, passFilter, rtReadback }));
        writeFileSync(
          path.join(output, "result.json"),
          JSON.stringify({ mode: "capture-d3d12", windowChecks, watcherLatencyMs, captureCamera: null, d3d12Capture, allowLintFail }, null, 2),
        );
        completed = true;
        assertD3d12CapturePassed(d3d12Capture, allowLintFail);
        return;
      }
      throw new Failure(
        active.isAlive()
          ? (captureD3d12 ? "timed out waiting for D3D12 manifest.json capture flush" : "timed out waiting for TheIsland_WP A/B windows")
          : `client exited ${active.exitCode}`,
      );
    } finally {
      watcher.close();
      captureWatcher?.close();
    }
  } finally {
    await closeClientCleanly();
    if (needsSeedHarvest() && harvestBenchSave(path.join(output, "game"), benchSaveCacheDir)) {
      console.log(`[prove-renderer] harvested AsaBenchRenderer seed save to ${benchSaveCacheDir}`);
    }
    for (const proc of processes.reverse()) {
      if (proc.isAlive()) await proc.kill();
      proc.dispose();
    }
    rmSync(artifact, { force: true });
    rmSync(payload, { force: true });
    rmSync(deployedVkPipelineDll, { force: true });
    for (const file of readdirSync(win64)) {
      if (/^asa_client_payload\.active\.\d+\.\d+\.dll$/.test(file)) rmSync(path.join(win64, file));
    }
    if (proofPassed) {
      // Stage P1.5: archive the durable numbered screenshot + 100+ field
      // ledger record and print the regression gate. Best-effort: a ledger
      // write failure warns but never flips a passed proof.
      try {
        const snapshot = recordProgressSnapshot({
          progressDir: cli.progressDir,
          runDir: output,
          mode: realShaderCutover ? "real-shader-cutover" : cutoverMode ? "cutover" : "phase-2",
          phases: marks,
          telemetryWindowMs: PROVE_TELEMETRY_WINDOW_MS,
          seededSave: saveAlreadyCached,
          snapshotPath: cliSaveSnapshot ?? null,
        });
        if (snapshot) console.log(snapshot.report);
      } catch (err) {
        console.warn(`[progress] WARNING: failed to archive progress snapshot: ${String(err)}`);
      }
    }
    if (!completed) {
      // Non-zero exit / timeout / any incomplete run: surface the flight recorder
      // so a blind GPU crash (`exit 3` / `nvlddmkm 153`) is diagnosable offline.
      const crashBreadcrumb = readCrashBreadcrumb(crashBreadcrumbPath);
      const exitCode = client?.exitCode ?? null;
      const timedOut = client ? client.isAlive() : false;
      const diagnosis = formatCrashBreadcrumbDiagnosis(crashBreadcrumb, exitCode);
      console.log(diagnosis);
      try {
        writeFileSync(
          path.join(output, "result.json"),
          JSON.stringify(
            { mode: realShaderCutover ? "real-shader-cutover" : "capture-d3d12", completed, exitCode, timedOut, forcedExit, crashBreadcrumb, crashBreadcrumbDiagnosis: diagnosis, passAllowlist, minVramMb },
            null,
            2,
          ),
        );
      } catch { /* result.json is best-effort on the failure path */ }
    if (!captureD3d12 && !realShaderCutover && !parityLintRan && (existsSync(parityAuditPath) || existsSync(path.join(output, "renderer-off.png")))) {
      runParityLint(parityAuditPath, output, {
        nativePngPath: path.join(output, "renderer-off.png"),
        vulkanPngPath: path.join(output, cutoverMode ? "renderer-cutover-on.png" : "renderer-on.png"),
        baselinePngPath,
      });
    }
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
}

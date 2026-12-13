// Offline tests for `tools/vps.ts`, `tools/lib/*`, `tools/vps/*`, and the real `tools/bench/winclient.ts` preflight & watchdog.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash, generateKeyPairSync } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gunzipSync } from "node:zlib";
import {
  classifyFailure,
  createPhaseWatchdog,
  extractLastClientError,
  findInstalledMap,
  goldbergModsDir,
  linkWorkshopMods,
  listInstalledMaps,
  parseDiagLine,
  parseMemAvailableMb,
  patchEngineIniTimeouts,
  runPreflightChecks,
  wineSteamcmdDir,
} from "./bench/winclient.ts";
import { pingPcWarmClient, waitPcWarmReady } from "./lib/bench-ipc.ts";
import { parseVpsEnvJson, resolvePdbscanPath, stageTestmapName, STAGING_ARKFIX_SO } from "./lib/env.ts";
import { BUN_DELTA_UNPACK, packDeltaFiles } from "./lib/ssh.ts";
import { cmdShip } from "./vps/ship.ts";
import { STAGE_HOLD_ARGS } from "./vps/stage.ts";

/** Runs `vps.ts ship <args>` in-process and returns everything it printed. Throws if it tries to exit. */
async function captureShip(args: string[]): Promise<string> {
  const lines: string[] = [];
  const keep = { log: console.log, error: console.error, exit: process.exit };
  const grab = (...a: unknown[]) => void lines.push(a.map(String).join(" "));
  console.log = grab;
  console.error = grab;
  process.exit = ((code?: number) => {
    throw new Error(`ship ${args.join(" ")} exited ${code}: ${lines.join("\n")}`);
  }) as typeof process.exit;
  try {
    await cmdShip(args);
  } finally {
    Object.assign(console, { log: keep.log, error: keep.error });
    process.exit = keep.exit;
  }
  return lines.join("\n");
}
import {
  benchTestmapConfig,
  benchTestmapRemotePath,
  buildBenchTestmapUploadCommand,
  encodeBenchTestmapConfig,
  summarizeArkbenchWindow,
  waitDwellWindow,
  WATCH_RUN_SSH_MAX_CMD_BYTES,
} from "./vps/bench-testmap.ts";
import {
  BENCH_TESTMAP_MARKER,
  buildBenchTestmapRemoteScript,
  buildBenchTestmapWatchRunArgs,
  buildWineTestRunnerSnippet,
  cargoEnv,
  DEFAULT_DWELL_SECS,
  defaultTestTargets,
  devWorkspace,
  dllMembers,
  ensureWebNodeModules,
  formatBenchTestmapSummary,
  formatTestSummary,
  formatTimings,
  hasTscBin,
  isNonRetryableClientFailure,
  isProgressLine,
  linuxMembers,
  packWorkspaceFiles,
  parseBenchTestmapArgs,
  parseBenchTestmapOutput,
  parsePerfStatCsv,
  parsePreflightSnapshot,
  parsePrepareJson,
  parseProcStat,
  parsePromotePlan,
  parseReleaseStatusJson,
  parseSmapsRollup,
  payloadGitSha,
  planShip,
  remoteArtifactPath,
  resolveBuildCargoArgs,
  selectShipMode,
  SHIP_DLL_BUILD_ARGS,
  shouldRetryClientLaunch,
  stagingNeeds,
  suggestVerifyCommands,
  summarizeCargoTest,
  syncPrelude,
  targetSpec,
  withCargoPath,
  WORKSPACE_IDLE_HOURS,
} from "./vps.ts";
import {
  buildCanonicalChallenge,
  compressDllGzip9,
  createSigningChallenge,
  formatGzipRatio,
  signChallenge,
  signReleaseChallenges,
  verifySignedManifest,
} from "./publish-client-dll.ts";
import { DLL_RELEASE_CARGO_ARGS, STANDALONE_TARGET_DIR, standaloneTestCommand, WORKSPACE_TOML } from "./vps/build.ts";
import {
  BENCH_JSON_MARKER,
  buildSmokeRemoteCommand,
  buildStatusRemoteScript,
  buildStreamOriginUnit,
  buildWatchRunSshArgs,
  extractMarkedJson,
  formatBench,
  formatPlan,
  formatStatus,
  parseStreamOriginArgs,
  planStreamOrigin,
  portCollisions,
  STREAM_ORIGIN_PORT,
  STREAM_ORIGIN_UNIT,
  STREAM_STATUS_MARKER,
  statusVerdict,
  type BenchReport,
  type StreamOriginStatus,
} from "./vps/stream-origin.ts";
import { buildWarmTestmapUpSnippet, hasArkfixHotSwapSymbol } from "./vps/warm.ts";

const HEAD = "4f69639aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIVE = "671146fbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

describe("ship plan", () => {
  test("deploys only when HEAD is not live, builds the client only when client crates changed", () => {
    const same = planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates/panel/src/gate.rs"], skipClient: false });
    expect(same.deploy).toBe(false);
    expect(same.buildClient).toBe(false);

    const both = planShip({ headSha: HEAD, liveSha: LIVE, clientSha: "abc1234", changedSinceClient: ["crates/ark-render/src/hooks.rs", "crates/arkfix/src/lib.rs"], skipClient: false });
    expect(both.deploy).toBe(true);
    expect(both.buildClient).toBe(true);

    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates\\dxbc\\src\\spirv.rs"], skipClient: false }).buildClient).toBe(true);
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["../helpers/ark-contracts/src/lib.rs"], skipClient: false }).buildClient).toBe(true);
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates/arkpdb-tools/x.rs"], skipClient: false }).buildClient).toBe(false);
  });

  test("an unknown live payload commit builds the client (bytes decide publishing); --skip-client never builds", () => {
    expect(planShip({ headSha: HEAD, liveSha: null, clientSha: null, changedSinceClient: null, skipClient: false })).toMatchObject({ deploy: true, buildClient: true });
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: null, changedSinceClient: null, skipClient: true }).buildClient).toBe(false);
  });

  test("the payload note carries the commit it was built from", () => {
    expect(payloadGitSha("ship 4f69639 git=4f69639aaaaa")).toBe("4f69639aaaaa");
    expect(payloadGitSha("payload v12")).toBeNull();
    expect(payloadGitSha(undefined)).toBeNull();
  });
});

describe("rollout plan from the VPS", () => {
  const out = [
    "warning: something on stderr-ish stdout",
    JSON.stringify({
      changes: [
        { kind: "livemods", hash: "1".repeat(64), maps: ["TheIsland", "Gen2"], blocked: false, passed: false },
        { kind: "arkfix", hash: "2".repeat(64), maps: [], blocked: false, passed: false },
      ],
      canaries: ["TheIsland"],
      in_place: ["Gen2"],
      handover: [],
      current: ["Ragnarok"],
      refusals: ["livemods 111111111111 has no staging pass"],
    }),
    "",
  ].join("\n");

  test("stages only libraries that change somewhere and have no pass", () => {
    const p = parsePromotePlan(out)!;
    expect(p.canaries).toEqual(["TheIsland"]);
    expect(stagingNeeds(p)).toEqual({ stage: ["livemods"], blocked: [] });
  });

  test("a blocked changing build stops the ship; a blocked build no map needs does not", () => {
    const p = parsePromotePlan(out)!;
    p.changes[0].blocked = true;
    p.changes[1].blocked = true;
    expect(stagingNeeds(p)).toEqual({ stage: [], blocked: [`livemods ${"1".repeat(12)}`] });
  });

  test("an old ark without 'promote all' gives no plan rather than a crash", () => {
    expect(parsePromotePlan("unknown promote kind 'all'")).toBeNull();
    expect(parsePromotePlan("{not json")).toBeNull();
  });
});

test("timing table names every phase, skipped ones too", () => {
  const t = formatTimings([["build", 61234], ["stage", null], ["promote", 4100], ["client_publish", null], ["total", 66000]]);
  expect(t).toContain("build           61.23 s");
  expect(t).toContain("stage           skipped");
  expect(t.split("\n")).toHaveLength(5);
});

describe("remote workspaces & shared crates", () => {
  const MAIN = "C:/Users/Jk101/Projects/ark-render";
  test("the main checkout keeps the shared workspace, whatever the path spelling", () => {
    expect(devWorkspace(MAIN, MAIN)).toBe("/srv/ark/dev-build");
    expect(devWorkspace("C:\\Users\\Jk101\\Projects\\ark-render\\", MAIN)).toBe("/srv/ark/dev-build");
    expect(devWorkspace(MAIN, MAIN, "dll")).toBe("/srv/ark/dev-build-dll");
  });

  test("each worktree gets its own stable workspace", () => {
    const a = devWorkspace("C:/Users/Jk101/.t3/worktrees/ark-render/t3-aaa", MAIN);
    const b = devWorkspace("C:/Users/Jk101/.t3/worktrees/ark-render/t3-bbb", MAIN);
    expect(a).toMatch(/^\/srv\/ark\/dev-build-wt-[0-9a-f]{8}$/);
    expect(b).not.toBe(a);
    expect(devWorkspace("C:/Users/Jk101/.t3/worktrees/ark-render/t3-aaa", MAIN)).toBe(a);
    expect(devWorkspace("C:/Users/Jk101/.t3/worktrees/ark-render/t3-aaa", MAIN, "dll")).toBe(`${a}-dll`);
  });

  test("syncPrelude seeds worktree target from matching main workspace flavor and prunes after 4h", () => {
    expect(WORKSPACE_IDLE_HOURS).toBe(4);
    const linux = syncPrelude("/srv/ark/dev-build-wt-12345678", ["crates/arkfix"], "vps");
    expect(linux).toContain("'/srv/ark/dev-build/target'");
    expect(linux).toContain("-mmin +240");
    const dll = syncPrelude("/srv/ark/dev-build-wt-12345678-dll", ["crates/ark-render"], "vps");
    expect(dll).toContain("'/srv/ark/dev-build-dll/target'");
    expect(WORKSPACE_TOML).toContain("incremental = false");
    // A member's path dep with its own [workspace] (arkfix -> crates/ark-net-fast) goes to `exclude`,
    // or cargo fails with "multiple workspace roots found".
    expect(WORKSPACE_TOML).toContain("exclude = [@EXCLUDE@]");
    expect(linux).toContain(`grep -q '^\\[workspace\\]' "$m/Cargo.toml"`);
    expect(linux).toContain('NEW_TOML="${NEW_TOML/@EXCLUDE@/$EXCLUDE}"');
  });

  test("workspace sync packs exactly the given files (offline proof: pack from a temp repo, unpack into a temp VPS workspace)", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-workspace-sync-"));
    try {
      const src = join(root, "ark-render");
      const ws = join(root, "dev-build-wt-test");
      mkdirSync(join(src, "crates", "ark-render", "src"), { recursive: true });
      writeFileSync(join(src, "crates", "ark-render", "src", "lib.rs"), "// ase");

      const { buf, files } = packWorkspaceFiles(["crates/ark-render/src/lib.rs"], src);
      expect(files).toEqual(["crates/ark-render/src/lib.rs"]);
      const r = spawnSync(process.execPath, ["-e", BUN_DELTA_UNPACK, "--", "workspace", ws, "vps"], { input: buf, encoding: "utf8" });
      expect(r.status).toBe(0);
      expect(readFileSync(join(ws, "crates", "ark-render", "src", "lib.rs"), "utf8")).toBe("// ase");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("auto-derives Cargo.toml workspace & transitive path deps for ark-metrics, arkswarm, arkpdb, dll, panel, and future crates", () => {
    // Real repo checks: zero hardcoded whitelist needed for arkswarm, ark-metrics, arkpdb, panel, dll.
    const swarm = targetSpec("arkswarm");
    expect(swarm.packages).toEqual(["arkswarm"]);
    expect(swarm.members).toContain("crates/arkswarm");
    expect(swarm.members).toContain("../helpers/ark-metrics");
    expect(swarm.triple).toBeUndefined();
    expect(swarm.artifacts).toContainEqual({ pkg: "arkswarm", file: "arkswarm" });

    const metrics = targetSpec("ark-metrics");
    expect(metrics.packages).toEqual(["ark-metrics"]);
    expect(metrics.members).toEqual(["../helpers/ark-metrics"]);
    expect(metrics.triple).toBeUndefined();

    const pdb = targetSpec("arkpdb");
    expect(pdb.packages).toEqual(["arkpdb"]);
    expect(pdb.members).toEqual(["../games/evolved/arkpdb"]);
    expect(pdb.triple).toBeUndefined();

    const panel = targetSpec("panel");
    expect(panel.packages).toEqual(["ark-panel"]);
    expect(panel.members).toContain("../helpers/ark-metrics");
    expect(panel.members).toContain("../helpers/ark-contracts");
    expect(panel.members).toContain("crates/arkrcon");
    expect(panel.paths).toContain("crates/panel/static");
    expect(panel.artifacts).toContainEqual({ pkg: "ark-panel", file: "ark" });

    const dll = targetSpec("dll");
    expect(dll.packages).toEqual(["ark-loader", "ark-render"]);
    expect(dll.triple).toBe("x86_64-pc-windows-msvc");
    expect(dll.members).toContain("crates/ark-loader-abi");
    expect(dll.members).toContain("../games/evolved/arkpdb");
    expect(dll.members).toContain("crates/dxbc");
    expect(dll.paths).toContain("crates/ark-loader/signing-pubkey.txt");
    expect(dll.artifacts).toEqual([
      { pkg: "ark-loader", file: "d3d11.dll" },
      { pkg: "ark-render", file: "ark_payload.dll" },
    ]);
    expect(dll.testBins?.d3d11).toBe("ark-loader");
    expect(dll.testBins?.ark_payload).toBe("ark-render");
    expect(dllMembers()).toContain("crates/ark-loader");
    expect(dllMembers()).toContain("crates/ark-render");

    expect(linuxMembers()).toContain("crates/arkswarm");
    expect(linuxMembers()).toContain("../helpers/ark-metrics");
    expect(linuxMembers()).toContain("../games/evolved/arkpdb");
    expect(linuxMembers()).not.toContain("crates/ark-render");
    expect(linuxMembers()).not.toContain("crates/ark-loader");

    // Synthetic future workspace: proves a brand-new crate + transitive path dep works automatically.
    const dir = mkdtempSync(join(tmpdir(), "ark-auto-workspace-"));
    try {
      writeFileSync(
        join(dir, "Cargo.toml"),
        '[workspace]\nmembers = ["crates/core-shared", "crates/future-tool", "crates/win-widget"]\n',
      );
      mkdirSync(join(dir, "crates", "core-shared", "src"), { recursive: true });
      writeFileSync(join(dir, "crates", "core-shared", "Cargo.toml"), '[package]\nname = "core-shared"\n');
      mkdirSync(join(dir, "crates", "future-tool", "src"), { recursive: true });
      writeFileSync(
        join(dir, "crates", "future-tool", "Cargo.toml"),
        '[package]\nname = "future-tool"\n[[bin]]\nname = "ftool"\n[dependencies]\ncore-shared = { path = "../core-shared" }\n',
      );
      mkdirSync(join(dir, "crates", "win-widget", "src"), { recursive: true });
      writeFileSync(
        join(dir, "crates", "win-widget", "Cargo.toml"),
        '[package]\nname = "win-widget"\n[lib]\nname = "widget_dll"\ncrate-type = ["cdylib"]\n[dependencies]\ncore-shared = { path = "../core-shared" }\nwindows-sys = "0.59"\n',
      );

      const ft = targetSpec("future-tool", dir);
      expect(ft.packages).toEqual(["future-tool"]);
      expect(ft.members).toEqual(["crates/core-shared", "crates/future-tool"]);
      expect(ft.artifacts).toEqual([{ pkg: "future-tool", file: "ftool" }]);
      expect(ft.triple).toBeUndefined();

      const ww = targetSpec("win-widget", dir);
      expect(ww.triple).toBe("x86_64-pc-windows-msvc");
      expect(ww.members).toEqual(["crates/core-shared", "crates/win-widget"]);
      expect(ww.artifacts).toEqual([{ pkg: "win-widget", file: "widget_dll.dll" }]);
      expect(linuxMembers(dir)).toEqual(["crates/core-shared", "crates/future-tool"]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("cargoEnv enables CARGO_INCREMENTAL=0, SCCACHE_BASEDIRS, and --remap-path-prefix for both Linux and Windows", () => {
    const linuxEnv = cargoEnv(targetSpec("arkfix"), "fast");
    expect(linuxEnv).toContain("CARGO_INCREMENTAL=0");
    expect(linuxEnv).toContain('SCCACHE_BASEDIRS="$WS"');
    expect(linuxEnv).toContain("--remap-path-prefix=$WS=/arkws");
    expect(linuxEnv).toContain("-C force-frame-pointers=yes");

    const winEnv = cargoEnv(targetSpec("dll"), "release");
    expect(winEnv).toContain("CARGO_INCREMENTAL=0");
    expect(winEnv).toContain('SCCACHE_BASEDIRS="$WS"');
    expect(winEnv).toContain("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld");
    expect(winEnv).toContain("--remap-path-prefix=$WS=/arkws");
    expect(winEnv).toContain('CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="--remap-path-prefix=$WS=/arkws"');
    expect(winEnv).not.toMatch(/(?:^|\s)RUSTFLAGS=/);

    const wineSnippet = buildWineTestRunnerSnippet();
    expect(wineSnippet).toContain("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER");
    expect(wineSnippet).toContain("WINEDEBUG=-all");
    expect(wineSnippet).toContain("WINE_TEST_PREFIX");
    expect(wineSnippet).toContain("flock ");
  });

  test("ensureWebNodeModules creates a 0ms worktree junction to main checkout node_modules", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-web-junction-"));
    try {
      const mainRepo = join(root, "main");
      const wtRepo = join(root, "wt");
      const mainBin = join(mainRepo, "crates", "panel", "web", "node_modules", ".bin");
      mkdirSync(mainBin, { recursive: true });
      writeFileSync(join(mainBin, process.platform === "win32" ? "tsc.exe" : "tsc"), "stub");
      mkdirSync(join(wtRepo, "crates", "panel", "web"), { recursive: true });

      const first = ensureWebNodeModules(wtRepo, mainRepo);
      expect(first.action).toBe("junction");
      expect(hasTscBin(first.path)).toBe(true);

      const second = ensureWebNodeModules(wtRepo, mainRepo);
      expect(second.action).toBe("present");

      const emptyRoot = join(root, "empty");
      mkdirSync(join(emptyRoot, "crates", "panel", "web"), { recursive: true });
      expect(ensureWebNodeModules(emptyRoot, emptyRoot).action).toBe("missing");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("suggestVerifyCommands maps matched crates and web files to 1-line VPS commands", () => {
    const cmds = suggestVerifyCommands(
      ["crates/ark-loader/src/verify.rs", "crates/arkswarm/src/lib.rs", "crates/panel/web/src/App.tsx", "tools/vps/build.ts"],
      [],
    );
    expect(cmds).toContain("bun tools/vps.ts test arkswarm");
    expect(cmds).toContain("bun tools/vps.ts check ark-loader");
    expect(cmds).toContain("bun tools/vps.ts test ark-loader");
    expect(cmds).toContain("bun tools/vps.ts web check");
    expect(cmds).toContain("bun test tools/vps.test.ts");
  });
});

describe("env & bench-ipc helpers", () => {
  test("stageTestmapName normalizes map names consistently", () => {
    expect(stageTestmapName("TheIsland")).toBe("stage-theisland");
    expect(stageTestmapName("Valguero_P")).toBe("stage-valguerop");
    expect(stageTestmapName("Aberration_P")).toBe("stage-aberrationp");
  });

  test("resolvePdbscanPath falls back from worktree to main checkout", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-pdbscan-wt-"));
    try {
      const mainRepo = join(root, "main");
      const wtRepo = join(root, "wt");
      const binName = process.platform === "win32" ? "pdbscan.exe" : "pdbscan";
      mkdirSync(join(mainRepo, "target", "release"), { recursive: true });
      mkdirSync(wtRepo, { recursive: true });
      writeFileSync(join(mainRepo, "target", "release", binName), "stub");

      const fromWt = resolvePdbscanPath(wtRepo, mainRepo);
      expect(fromWt.exists).toBe(true);
      expect(fromWt.fromMainCheckout).toBe(true);
      expect(fromWt.path).toBe(join(mainRepo, "target", "release", binName));

      mkdirSync(join(wtRepo, "target", "release"), { recursive: true });
      writeFileSync(join(wtRepo, "target", "release", binName), "local");
      const fromLocal = resolvePdbscanPath(wtRepo, mainRepo);
      expect(fromLocal.exists).toBe(true);
      expect(fromLocal.fromMainCheckout).toBe(false);
      expect(fromLocal.path).toBe(join(wtRepo, "target", "release", binName));
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("event-driven waitPcWarmReady & pingPcWarmClient react via fs.watch without sleep polling", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-bench-ipc-"));
    try {
      const nowS = Math.floor(Date.now() / 1000);
      const waitP = waitPcWarmReady(dir, { timeoutMs: 3000 });
      setTimeout(() => {
        writeFileSync(
          join(dir, "ark-bench-status.json"),
          JSON.stringify({ serving: true, connected: true, in_body: true, map: "TheIsland", ticks: 42, unix_s: nowS }),
        );
      }, 30);
      const ready = await waitP;
      expect(ready?.map).toBe("TheIsland");
      expect(ready?.ticks).toBe(42);

      // Simulate warm client answering ping request when ark-bench-req.txt appears.
      const pingP = pingPcWarmClient(dir, 3000);
      setTimeout(() => {
        const req = join(dir, "ark-bench-req.txt");
        if (existsSync(req)) {
          const id = (Bun.file(req).text() as Promise<string>);
          id.then((txt) => {
            const m = txt.match(/^#id=(.+)/);
            if (m) {
              writeFileSync(
                join(dir, "ark-bench-res.json"),
                JSON.stringify({ id: m[1].trim(), ok: true, connected: true, in_body: true, map: "TheIsland", ticks: 99 }),
              );
            }
          });
        }
      }, 30);
      const ping = await pingP;
      expect(ping?.ok).toBe(true);
      expect(ping?.note).toContain("TheIsland");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

test("every remote command finds cargo without its own export PATH", () => {
  expect(withCargoPath("cargo test -- --list")).toBe('export PATH="$HOME/.cargo/bin:$PATH"; cargo test -- --list');
});

describe("test summary", () => {
  const out = [
    "[vps] sync: 1 changed (2048 B), 80 unchanged",
    "   Compiling arkfix v0.1.0 (/srv/ark/dev-build-wt-1/crates/arkfix)",
    "    Finished `fast` profile [unoptimized] target(s) in 41.20s",
    "     Running unittests src/lib.rs (target/fast/deps/arkfix-0123456789abcdef)",
    "running 41 tests",
    "test result: ok. 41 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s",
    "     Running unittests src/lib.rs (target/fast/deps/livemods-fedcba9876543210)",
    "test hitjudge::tests::rejects_far ... FAILED",
    "test result: FAILED. 87 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out; finished in 0.10s",
    "     Running unittests src/main.rs (target/fast/deps/ark-00aa11bb22cc33dd)",
    "test result: ok. 120 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.5s",
    "     Running tests/rollout.rs (target/fast/deps/rollout-99aa11bb22cc33dd)",
    "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.3s",
    "   Doc-tests arkfix",
    "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
  ].join("\n");

  test("one total per crate; integration tests count for their crate", () => {
    const s = summarizeCargoTest(out, ["arkfix", "livemods", "ark-panel"], { ark: "ark-panel" });
    expect(s.crates).toEqual([
      { crate: "arkfix", passed: 41, failed: 0, ignored: 0 },
      { crate: "livemods", passed: 87, failed: 1, ignored: 2 },
      { crate: "ark-panel", passed: 123, failed: 0, ignored: 1 },
    ]);
    expect(s.failures).toEqual(["livemods: hitjudge::tests::rejects_far"]);
  });

  test("prints a line per crate and each failure", () => {
    const text = formatTestSummary(summarizeCargoTest(out, ["arkfix", "livemods", "ark-panel"], { ark: "ark-panel" }));
    expect(text.split("\n")).toEqual([
      "arkfix: 41 passed",
      "livemods: 87 passed, 1 FAILED, 2 ignored",
      "ark-panel: 123 passed, 1 ignored",
      "  FAILED livemods: hitjudge::tests::rejects_far",
    ]);
  });

  test("live progress shows sync, timing, finish and errors, not every compile line", () => {
    expect(isProgressLine("[vps] sync: 1 changed (2048 B), 80 unchanged")).toBe(true);
    expect(isProgressLine("    Finished `fast` profile [unoptimized] target(s) in 41.20s")).toBe(true);
    expect(isProgressLine("error[E0425]: cannot find value `x` in this scope")).toBe(true);
    expect(isProgressLine("   Compiling arkfix v0.1.0 (/srv/ark/dev-build/crates/arkfix)")).toBe(false);
    expect(isProgressLine("test result: ok. 41 passed; 0 failed")).toBe(false);
  });
});

describe("winclient Workshop mods come from the shared SteamCMD folder", () => {
  test("every slot links every Workshop item and drops stale links", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-winclient-mods-"));
    try {
      const workshop = join(root, "Steam", "steamapps", "workshop", "content", "346110");
      for (const id of ["1404697612", "569786012"]) mkdirSync(join(workshop, id), { recursive: true });
      writeFileSync(join(workshop, "notes.txt"), "");
      const game = join(root, "slot", "game");
      const mods = goldbergModsDir(game);
      expect(mods.replace(/\\/g, "/")).toEndWith("Steamworks/Steamv132/Win64/steam_settings/mods");
      try {
        // A setup-time link to an item the shared folder no longer has.
        mkdirSync(mods, { recursive: true });
        symlinkSync(join(workshop, "2863707757"), join(mods, "2863707757"));
      } catch (e) {
        if (process.platform === "win32") return; // winclient runs on Linux; this Windows account has no symlink rights
        throw e;
      }
      expect(linkWorkshopMods(mods, workshop)).toEqual(["1404697612", "569786012"]);
      expect(readdirSync(mods).sort()).toEqual(["1404697612", "569786012"]);
      // Mod added on the server after setup: the next slot copy picks it up.
      mkdirSync(join(workshop, "731604991"));
      expect(linkWorkshopMods(mods, workshop)).toEqual(["1404697612", "569786012", "731604991"]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("a held staging copy is a LAN match like a resident one (arkswarm bots carry no Steam ticket)", () => {
    expect(STAGE_HOLD_ARGS("Extinction")).toEqual(["--owner", "staging", "--from-save", "Extinction", "--offpc-client", "--lan"]);
  });

  test("OPENARK_STEAMCMD_DIR is the SteamCMD root as a Wine Z: path", () => {
    expect(wineSteamcmdDir("/srv/ark/Steam/steamapps/workshop/content/346110")).toBe("Z:\\srv\\ark\\Steam");
  });
});

describe("real winclient.ts preflight & map discovery", () => {
  function makeFixtureGameDir(): string {
    const root = mkdtempSync(join(tmpdir(), "ark-winclient-map-test-"));
    const touch = (...parts: string[]) => {
      const p = join(root, ...parts);
      mkdirSync(join(p, ".."), { recursive: true });
      writeFileSync(p, "");
    };
    touch("ShooterGame", "Content", "Maps", "MainMenu.umap");
    touch("ShooterGame", "Content", "Maps", "ShooterEntry.umap");
    touch("ShooterGame", "Content", "Maps", "TheIslandSubMaps", "TheIsland.umap");
    touch("ShooterGame", "Content", "Maps", "TheIslandSubMaps", "A1_Far.umap");
    touch("ShooterGame", "Content", "Maps", "TheIsland_sharedassets", "Jungle.uasset");
    touch("ShooterGame", "Content", "Maps", "Aberration", "Aberration_P.umap");
    touch("ShooterGame", "Content", "Maps", "Aberration", "AB_A1_Far.umap");
    touch("ShooterGame", "Content", "Maps", "Extinction", "Extinction.umap");
    touch("ShooterGame", "Content", "Maps", "Genesis", "Genesis.umap");
    touch("ShooterGame", "Content", "Maps", "Genesis2", "Gen2.umap");
    touch("ShooterGame", "Content", "Maps", "Genesis2", "A1_Lights_Gardens_2.umap");
    touch("ShooterGame", "Content", "Maps", "ScorchedEarth", "ScorchedEarth_P.umap");
    touch("ShooterGame", "Content", "Maps", "PGARK", "PGARK.umap");
    touch("ShooterGame", "Content", "Maps", "TestMaps", "Gen1Test", "Dummy.uasset");
    touch("ShooterGame", "Content", "Mods", "1404697612", "AwesomeSpyglass.umap");
    return root;
  }

  test("lists installed maps, finds installed maps, and rejects missing maps with PREFLIGHT_FAIL", () => {
    const dir = makeFixtureGameDir();
    try {
      const dll = join(dir, "d3d11.dll");
      const meminfo = join(dir, "meminfo");
      writeFileSync(dll, "stub");
      writeFileSync(meminfo, "MemTotal:       65536000 kB\nMemAvailable:   16384000 kB\n");

      expect(listInstalledMaps(dir)).toEqual([
        "Aberration_P",
        "Extinction",
        "Gen2",
        "Genesis",
        "ScorchedEarth_P",
        "TheIsland",
      ]);

      for (const m of ["TheIsland", "Aberration_P", "Aberration", "Gen2", "Genesis2", "ScorchedEarth_P", "Extinction", "Genesis"]) {
        expect(findInstalledMap(m, dir)).not.toBeNull();
      }
      expect(findInstalledMap("Ragnarok", dir)).toBeNull();
      expect(findInstalledMap("MainMenu", dir)).toBeNull();
      expect(findInstalledMap("ShooterEntry", dir)).toBeNull();

      const pfFail = runPreflightChecks({
        map: "Ragnarok",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: meminfo,
        findFreeSlot: () => 1,
      });
      expect(pfFail.ok).toBe(false);
      if (!pfFail.ok) {
        expect(pfFail.exitCode).toBe(2);
        expect(pfFail.error).toContain("PREFLIGHT_FAIL");
        expect(pfFail.error).toContain("Ragnarok");
        expect(pfFail.error).toContain("TheIsland");
        expect(pfFail.error).not.toContain("AwesomeSpyglass");
        expect(pfFail.error).not.toContain("MainMenu");
      }

      const pfOk = runPreflightChecks({
        map: "TheIsland",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: meminfo,
        findFreeSlot: () => 2,
      });
      expect(pfOk.ok).toBe(true);
      if (pfOk.ok) {
        expect(pfOk.freeSlot).toBe(2);
        expect(pfOk.availRamMb).toBe(16000);
        expect(pfOk.summary).toContain("free_slot=2");
        expect(pfOk.summary).toContain("avail_ram=16000MiB");
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("enforces DLL presence, free RAM budget, slot availability, and warm reuse bypass", () => {
    const dir = makeFixtureGameDir();
    try {
      const dll = join(dir, "d3d11.dll");
      const lowMem = join(dir, "meminfo-low");
      const okMem = join(dir, "meminfo-ok");
      writeFileSync(lowMem, "MemAvailable:    2048000 kB\n");
      writeFileSync(okMem, "MemAvailable:    8192000 kB\n");

      expect(parseMemAvailableMb("MemTotal: 100 kB\nMemAvailable: 5242880 kB\n")).toBe(5120);

      // Missing DLL
      const noDll = runPreflightChecks({
        map: "TheIsland",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: okMem,
        findFreeSlot: () => 1,
      });
      expect(noDll.ok).toBe(false);
      if (!noDll.ok) expect(noDll.error).toContain("client DLL missing or empty");

      // Empty DLL
      writeFileSync(dll, "");
      const emptyDll = runPreflightChecks({
        map: "TheIsland",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: okMem,
        findFreeSlot: () => 1,
      });
      expect(emptyDll.ok).toBe(false);

      // Valid DLL, low RAM
      writeFileSync(dll, "valid-dll-bytes");
      const ramFail = runPreflightChecks({
        map: "TheIsland",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: lowMem,
        findFreeSlot: () => 1,
      });
      expect(ramFail.ok).toBe(false);
      if (!ramFail.ok) {
        expect(ramFail.exitCode).toBe(2);
        expect(ramFail.error).toContain("insufficient free RAM");
      }

      // All slots busy
      const busyFail = runPreflightChecks({
        map: "TheIsland",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: okMem,
        findFreeSlot: () => null,
      });
      expect(busyFail.ok).toBe(false);
      if (!busyFail.ok) expect(busyFail.error).toContain("all 4 client slots are busy");

      // Warm reuse succeeds even when no free slot and low RAM
      const warmOk = runPreflightChecks({
        map: "TheIsland",
        testmap: "stage-theisland",
        gameDir: dir,
        dllPath: dll,
        slots: 4,
        minAvailMb: 4096,
        meminfoPath: lowMem,
        isWarmHealthy: (tm) => tm === "stage-theisland",
        findFreeSlot: () => null,
      });
      expect(warmOk.ok).toBe(true);
      if (warmOk.ok) expect(warmOk.warmReuse).toBe("stage-theisland");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("dynamically detects DLC mod maps and SeekFree maps when added", () => {
    const dir = makeFixtureGameDir();
    try {
      mkdirSync(join(dir, "ShooterGame", "Content", "Mods", "Ragnarok"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "Ragnarok", "Ragnarok.umap"), "");
      mkdirSync(join(dir, "ShooterGame", "Content", "Mods", "987654321"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "987654321", "CustomIsland.umap"), "");
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "987654321", "CustomIsland_Sub.umap"), "");
      mkdirSync(join(dir, "ShooterGame", "SeekFreeContent", "Maps", "SeekMap"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "SeekFreeContent", "Maps", "SeekMap", "SeekMap.umap"), "");

      expect(findInstalledMap("Ragnarok", dir)).not.toBeNull();
      expect(findInstalledMap("CustomIsland", dir)).not.toBeNull();
      expect(findInstalledMap("SeekMap", dir)).not.toBeNull();
      const maps = listInstalledMaps(dir);
      expect(maps).toContain("Ragnarok");
      expect(maps).toContain("CustomIsland");
      expect(maps).toContain("SeekMap");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("patchEngineIniTimeouts updates existing section or appends cleanly", () => {
    const fresh = patchEngineIniTimeouts("");
    expect(fresh).toContain("[/Script/OnlineSubsystemUtils.IpNetDriver]\nInitialConnectTimeout=1800.0\nConnectionTimeout=1800.0");

    const updated = patchEngineIniTimeouts(
      "[/Script/OnlineSubsystemUtils.IpNetDriver]\r\nInitialConnectTimeout=300.0\r\nMaxClientRate=100000\r\n",
    );
    expect(updated).toContain("InitialConnectTimeout=1800.0");
    expect(updated).not.toContain("300.0");
    expect(updated).toContain("MaxClientRate=100000");
  });
});

describe("real winclient.ts phase-progress watchdog", () => {
  function runFeed(
    mode: "warm" | "run",
    events: Array<{ kind: string; msg: string; tMs?: number }>,
    budgets?: { bootS?: number; menuS?: number; joinS?: number; loadS?: number; silenceS?: number; runS?: number },
  ) {
    const wd = createPhaseWatchdog({ mode, startMs: 0, budgets });
    let lastOutcome = wd.checkDeadlines(0);
    for (let i = 0; i < events.length; i++) {
      const ev = events[i];
      lastOutcome = wd.onLine(JSON.stringify({ kind: ev.kind, msg: ev.msg }), ev.tMs ?? i * 100);
      if (lastOutcome.done) return lastOutcome;
    }
    return wd.onEof();
  }

  test("parseDiagLine redacts passwords and classifyFailure separates deterministic vs transient", () => {
    const ev = parseDiagLine(JSON.stringify({ kind: "join", msg: "open 127.0.0.1:7821?Password=supersecret\tnow" }));
    expect(ev?.kind).toBe("join");
    expect(ev?.safeMsg).toBe("open 127.0.0.1:7821?Password=*** now");
    expect(parseDiagLine("not json")).toBeNull();
    expect(parseDiagLine("{}")).toBeNull();

    expect(classifyFailure("travel_failure", "Missing map")).toMatchObject({ deterministic: true, exitCode: 2 });
    expect(classifyFailure("net_failure", "BuildIdMismatch")).toMatchObject({ deterministic: true, exitCode: 2 });
    expect(classifyFailure("net_failure", "ConnectionLost")).toMatchObject({ deterministic: false, exitCode: 1 });
    expect(classifyFailure("alive", "MainMenu, standalone", { joinSent: true })).toBeNull();
    expect(classifyFailure("bench", "the game shows MainMenu", { joinSent: true })).toMatchObject({
      deterministic: true,
      exitCode: 2,
    });
  });

  test("healthy warm-up progresses boot -> menu -> join_sent -> map_loading -> serve_ready", () => {
    const res = runFeed("warm", [
      { kind: "boot", msg: "ark_payload attached" },
      { kind: "bench", msg: "the game shows MainMenu, standalone, no body" },
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "alive", msg: "MainMenu, standalone, no body" },
      { kind: "hitch", msg: "frame hitch 2000ms" },
      { kind: "busy", msg: "game thread busy for 6 s" },
      { kind: "bench", msg: "the game shows TheIsland, joined to a server, in a body" },
      { kind: "serve_ready", msg: "TheIsland, joined to a server, in a body" },
    ]);
    expect(res.ok).toBe(true);
    expect(res.verdict).toBe("ok");
    expect(res.exitCode).toBe(0);
  });

  test("fails immediately with exit 2 on bounce back to MainMenu or deterministic errors", () => {
    const bounce = runFeed("warm", [
      { kind: "bench", msg: "the game shows MainMenu, standalone, no body" },
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "bench", msg: "the game shows MainMenu, standalone, no body" },
    ]);
    expect(bounce.verdict).toContain("DETERMINISTIC_FAIL: bounced back to MainMenu");
    expect(bounce.exitCode).toBe(2);

    const travel = runFeed("run", [
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "travel_failure", msg: "PackageMissing: Failed to load package /Game/Mods/Ragnarok/Ragnarok" },
    ]);
    expect(travel.verdict).toContain("DETERMINISTIC_FAIL: travel_failure");
    expect(travel.exitCode).toBe(2);

    // Transient ConnectionLost is exit 1 (retryable after >=30 s), not exit 2.
    const drop = runFeed("run", [
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "net_failure", msg: "ConnectionLost: Your connection to the host has been lost." },
    ]);
    expect(drop.verdict).toBe("net_failure: ConnectionLost: Your connection to the host has been lost.");
    expect(drop.exitCode).toBe(1);
  });

  test("continuous hitch/busy spam NEVER resets phase wall-clock deadlines", () => {
    // join_sent deadline (60 s) fires despite continuous hitch spam every 5 s.
    const wd = createPhaseWatchdog({ mode: "warm", startMs: 0, budgets: { joinS: 60 } });
    expect(wd.onLine(JSON.stringify({ kind: "join", msg: "open 127.0.0.1:7821" }), 1_000).done).toBe(false);
    for (let t = 5_000; t < 61_000; t += 5_000) {
      expect(wd.onLine(JSON.stringify({ kind: "hitch", msg: "frame hitch 2000ms" }), t).done).toBe(false);
    }
    const expired = wd.onLine(JSON.stringify({ kind: "hitch", msg: "frame hitch 2000ms" }), 61_000);
    expect(expired.done).toBe(true);
    if (expired.done) {
      expect(expired.exitCode).toBe(1);
      expect(expired.verdict).toContain("phase 'join_sent' timed out");
    }

    // map_loading deadline stays anchored to join_t + loadS even with repeated `busy` lines.
    const wdLoad = createPhaseWatchdog({ mode: "warm", startMs: 0, budgets: { joinS: 60, loadS: 600 } });
    wdLoad.onLine(JSON.stringify({ kind: "join", msg: "open 127.0.0.1:7821" }), 10_000);
    const started = wdLoad.onLine(JSON.stringify({ kind: "busy", msg: "game thread busy for 6 s" }), 20_000);
    expect(started.done).toBe(false);
    expect(started.phase).toBe("map_loading");
    for (let t = 50_000; t < 610_000; t += 30_000) {
      expect(wdLoad.onLine(JSON.stringify({ kind: "busy", msg: `game thread busy for ${t / 1000} s` }), t).done).toBe(false);
    }
    const loadTimeout = wdLoad.onLine(JSON.stringify({ kind: "busy", msg: "game thread busy for 600 s" }), 610_000);
    expect(loadTimeout.done).toBe(true);
    if (loadTimeout.done) {
      expect(loadTimeout.exitCode).toBe(1);
      expect(loadTimeout.verdict).toContain("phase 'map_loading' timed out after 600 s from join_sent");
    }
  });

  test("enforces silence timeout and extracts early-exit error hints", () => {
    const wd = createPhaseWatchdog({ mode: "warm", startMs: 0, budgets: { bootS: 120, silenceS: 90 } });
    expect(wd.checkDeadlines(89_999).done).toBe(false);
    const hung = wd.checkDeadlines(90_000);
    expect(hung.done).toBe(true);
    if (hung.done) {
      expect(hung.exitCode).toBe(1);
      expect(hung.verdict).toContain("no event from the game for 90 s");
    }

    const dir = mkdtempSync(join(tmpdir(), "ark-winclient-err-"));
    try {
      writeFileSync(join(dir, "ark-render-diag.jsonl"), JSON.stringify({ kind: "travel_failure", msg: "Missing map" }) + "\n");
      expect(extractLastClientError(dir)).toBe("travel_failure: Missing map");
      const eof = createPhaseWatchdog({ mode: "run", startMs: 0 }).onEof(dir);
      expect(eof.exitCode).toBe(2);
      expect(eof.verdict).toContain("DETERMINISTIC_FAIL:");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("retry wrapper never retries PREFLIGHT_FAIL or deterministic failures", () => {
    expect(isNonRetryableClientFailure(2, "")).toBe(true);
    expect(isNonRetryableClientFailure(1, "PREFLIGHT_FAIL: map 'Ragnarok' is not installed")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: DETERMINISTIC_FAIL: bounced back to MainMenu")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: PendingConnectionFailure: lost")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: Invalid password")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: Invalid authentication token")).toBe(true);

    expect(shouldRetryClientLaunch({ exitCode: 2, elapsedMs: 120_000, output: "PREFLIGHT_FAIL: map missing" })).toBe(false);
    expect(shouldRetryClientLaunch({ exitCode: 1, elapsedMs: 120_000, output: "DETERMINISTIC_FAIL: bounced back to MainMenu" })).toBe(false);
    expect(shouldRetryClientLaunch({ exitCode: 1, elapsedMs: 5_000, output: "net_failure: ConnectionLost" })).toBe(false);
    expect(shouldRetryClientLaunch({ exitCode: 1, elapsedMs: 180_000, output: "net_failure: ConnectionLost: host lost" })).toBe(true);
  });
});

describe("warm up staging hot-swap --arkfix auto-selection", () => {
  test("detects hot-swap symbol arkfix_activate_v1 in binary payloads", () => {
    expect(hasArkfixHotSwapSymbol(Buffer.from("\0arkfix_activate_v1\0"))).toBe(true);
    expect(hasArkfixHotSwapSymbol(Buffer.from("\0arkfix_legacy_init\0"))).toBe(false);
  });

  test("auto-selects /srv/ark/gate/staging/libarkfix.so when --arkfix is omitted", () => {
    const snippet = buildWarmTestmapUpSnippet({ tmName: "stage-theisland", mapArg: "TheIsland" });
    expect(snippet).toContain(STAGING_ARKFIX_SO);
    expect(snippet).toContain("arkfix_activate_v1");
    expect(snippet).toContain(`auto_arkfix=(--arkfix '${STAGING_ARKFIX_SO}')`);
    expect(snippet).toContain("testmap up 'stage-theisland'");
    expect(snippet).toContain('${auto_arkfix[@]+"${auto_arkfix[@]}"}');
  });

  test("honors explicit --arkfix override without auto-staging probe", () => {
    const snippet = buildWarmTestmapUpSnippet({
      tmName: "stage-theisland",
      mapArg: "TheIsland",
      arkfixSo: "/tmp/custom-arkfix.so",
    });
    expect(snippet).toContain("'--arkfix' '/tmp/custom-arkfix.so'");
    expect(snippet).not.toContain("auto_arkfix");
  });
});

describe("shared Bun delta unpacker & ark env parser", () => {
  test("BUN_DELTA_UNPACK workspace mode syncs deltas, skips unchanged, keeps Cargo.lock, and prunes deleted files", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-bun-delta-"));
    try {
      const src = join(root, "src");
      const ws = join(root, "ws");
      mkdirSync(join(src, "crates", "panel", "src", "testmap"), { recursive: true });
      writeFileSync(join(src, "Cargo.lock"), "new-lock");
      writeFileSync(join(src, "crates", "panel", "src", "main.rs"), "fn main() {}");
      writeFileSync(join(src, "crates", "panel", "src", "testmap", "mod.rs"), "// new");

      // Pre-seed workspace with existing Cargo.lock, unchanged main.rs, and a deleted file + nested dir.
      mkdirSync(join(ws, "crates", "panel", "src", "olddir"), { recursive: true });
      writeFileSync(join(ws, "Cargo.lock"), "existing-lock");
      writeFileSync(join(ws, "crates", "panel", "src", "main.rs"), "fn main() {}");
      writeFileSync(join(ws, "crates", "panel", "src", "testmap.rs"), "// deleted");
      writeFileSync(join(ws, "crates", "panel", "src", "olddir", "dead.rs"), "// dead");

      const { buf } = packDeltaFiles(src, ["Cargo.lock", "crates/panel/src/main.rs", "crates/panel/src/testmap/mod.rs"]);
      const r = spawnSync(process.execPath, ["-e", BUN_DELTA_UNPACK, "--", "workspace", ws, "vps"], {
        input: buf,
        encoding: "utf8",
      });
      expect(r.status).toBe(0);
      expect(r.stdout).toContain("[vps] sync: 1 changed");
      expect(r.stdout).toContain("2 unchanged");
      expect(r.stdout).toContain("2 pruned");
      expect(readFileSync(join(ws, "Cargo.lock"), "utf8")).toBe("existing-lock");
      expect(readFileSync(join(ws, "crates", "panel", "src", "testmap", "mod.rs"), "utf8")).toBe("// new");
      expect(existsSync(join(ws, "crates", "panel", "src", "testmap.rs"))).toBe(false);
      expect(existsSync(join(ws, "crates", "panel", "src", "olddir"))).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("BUN_DELTA_UNPACK mod mode syncs mod files and prunes stale files inside mod folder", () => {
    const root = mkdtempSync(join(tmpdir(), "ark-bun-mod-delta-"));
    try {
      const dist = join(root, "dist");
      const mods = join(root, "mods");
      mkdirSync(join(dist, "12345"), { recursive: true });
      mkdirSync(join(mods, "12345"), { recursive: true });
      writeFileSync(join(dist, "12345.mod"), "hdr");
      writeFileSync(join(dist, "12345", "keep.uasset"), "v2");
      writeFileSync(join(mods, "12345", "keep.uasset"), "v1");
      writeFileSync(join(mods, "12345", "stale.uasset"), "old");

      const { buf } = packDeltaFiles(dist, ["12345.mod", "12345/keep.uasset"]);
      const r = spawnSync(process.execPath, ["-e", BUN_DELTA_UNPACK, "--", "mod", mods, "12345", "nonexistent-tm"], {
        input: buf,
        encoding: "utf8",
      });
      expect(r.status).toBe(0);
      expect(r.stdout).toContain("[prove] mod 12345 sync: 2 changed, 0 unchanged");
      expect(readFileSync(join(mods, "12345", "keep.uasset"), "utf8")).toBe("v2");
      expect(existsSync(join(mods, "12345", "stale.uasset"))).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("parseVpsEnvJson parses ark env --json payload and defaults missing optional fields", () => {
    const parsed = parseVpsEnvJson(
      JSON.stringify({
        host: "play.example.com",
        mem_available_mb: 12000,
        mem_total_mb: 32000,
        swap_used_mb: 0,
        wine_installed_maps: ["TheIsland"],
        missing_cluster_maps: [],
        live_maps: [],
        warm_clients: [],
        payload: { version: 7, sha256: "abcdef123456", note: "ok", size: 999 },
        tools: { bun: "/usr/local/bin/bun", watch_run: "/usr/local/bin/watch-run" },
      }),
      "1.2.3.4",
    );
    expect(parsed?.host).toBe("play.example.com");
    expect(parsed?.tools.bun).toBe("/usr/local/bin/bun");
    expect(parsed?.payload?.version).toBe(7);

    const legacy = parseVpsEnvJson(JSON.stringify({ mem_available_mb: 8000 }), "1.2.3.4");
    expect(legacy?.host).toBe("1.2.3.4");
    expect(legacy?.tools).toEqual({});
    expect(legacy?.live_maps).toEqual([]);
    expect(parseVpsEnvJson("not json", "1.2.3.4")).toBeNull();
  });

  test("client DLL applies size-shrink ONLY with --release/--shrink, keeping inner-loop build dll fast, and ark-payload skips ark-loader", () => {
    const dll = targetSpec("dll");
    expect(dll.buildCargoArgs).toEqual(DLL_RELEASE_CARGO_ARGS);
    expect(resolveBuildCargoArgs(dll, { profile: "release", shrink: false })).toEqual([]);
    expect(resolveBuildCargoArgs(dll, { profile: "fast", shrink: false })).toEqual([]);
    expect(resolveBuildCargoArgs(dll, { profile: "release", shrink: true })).toEqual(DLL_RELEASE_CARGO_ARGS);
    expect(SHIP_DLL_BUILD_ARGS).toEqual(["ark-payload", "--release"]);

    // ark-payload compiles ONLY ark-render (skipping unchanged ark-loader d3d11.dll).
    const payload = targetSpec("ark-payload");
    expect(payload.packages).toEqual(["ark-render"]);
    expect(payload.triple).toBe("x86_64-pc-windows-msvc");
    expect(payload.artifacts).toEqual([{ pkg: "ark-render", file: "ark_payload.dll" }]);
    expect(payload.members).not.toContain("crates/ark-loader");
    expect(payload.members).toContain("crates/ark-render");
    expect(payload.members).toContain("crates/ark-loader-abi");
    expect(payload.buildCargoArgs).toEqual(DLL_RELEASE_CARGO_ARGS);
    expect(remoteArtifactPath("ark-payload", { profile: "release", workspace: "/srv/ark/dev-build-dll" })).toBe(
      "/srv/ark/dev-build-dll/target/x86_64-pc-windows-msvc/release/ark_payload.dll",
    );

    expect(dll.buildCargoArgs).toContain('profile.release.opt-level="s"');
    expect(dll.buildCargoArgs).toContain("profile.release.lto=false");
    expect(dll.buildCargoArgs).toContain('profile.release.strip="symbols"');
    expect(dll.buildCargoArgs).toContain("profile.release.codegen-units=16");
    expect(dll.buildCargoArgs).toContain('profile.release.panic="abort"');
    expect(dll.buildCargoArgs).toContain("profile.release.debug=false");
    expect(resolveBuildCargoArgs(targetSpec("livemods"), { profile: "release", shrink: true })).toEqual([]);
    expect(resolveBuildCargoArgs(targetSpec("arkfix"), { profile: "release", shrink: true })).toEqual([]);

    const winOut = [
      "     Running unittests src/lib.rs (target/x86_64-pc-windows-msvc/fast/deps/d3d11-abcdef0123456789.exe)",
      "test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s",
      "     Running unittests src/lib.rs (target/x86_64-pc-windows-msvc/fast/deps/ark_payload-0123456789abcdef.exe)",
      "test result: ok. 45 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.12s",
    ].join("\n");
    const winSummary = summarizeCargoTest(winOut, ["ark-loader", "ark-render"], dll.testBins);
    expect(winSummary.crates).toEqual([
      { crate: "ark-loader", passed: 12, failed: 0, ignored: 0 },
      { crate: "ark-render", passed: 45, failed: 0, ignored: 0 },
    ]);

    const sample = Buffer.from("ARK_PAYLOAD_BYTES_".repeat(256), "utf8");
    const gz = compressDllGzip9(sample);
    expect(gz.length).toBeLessThan(sample.length);
    expect(gunzipSync(gz).equals(sample)).toBe(true);
    expect(formatGzipRatio(1024 * 1000, 1024 * 400)).toBe("1000.0 KB raw -> 400.0 KB gzip (2.50x)");
  });
});

describe("atomic release challenge-sign, preflight parser, and ship dry-run", () => {
  test("SigningChallenge Ed25519 round-trip and pre-signed forward-rollback v(N+1) verification", () => {
    const kp = generateKeyPairSync("ed25519");
    const wrongKp = generateKeyPairSync("ed25519");
    const keys = { priv: kp.privateKey, pub: kp.publicKey };

    const v8Sha = createHash("sha256").update(Buffer.from("known-good-v8-payload")).digest("hex");
    const v9Sha = createHash("sha256").update(Buffer.from("new-release-v9-payload")).digest("hex");

    const chV9 = createSigningChallenge({
      version: 9,
      sha256: v9Sha,
      size: 2_172_928,
      abi: 1,
      min_loader: 1,
      built_at: 1_796_670_000,
      note: "ship 6608b05\nline2",
    });
    // Exact byte-for-byte match with ../helpers/ark-contracts/src/release.rs::SigningChallenge::new.
    expect(chV9.canonical).toBe(
      `ark-render-payload-v1\nversion=9\nsha256=${v9Sha}\nsize=2172928\nabi=1\nmin_loader=1\nbuilt_at=1796670000\nnote=ship 6608b05 line2\n`,
    );
    expect(buildCanonicalChallenge(chV9)).toBe(chV9.canonical);

    const chRollbackV10 = createSigningChallenge({
      version: 10,
      sha256: v8Sha,
      size: 1_995_500,
      abi: 1,
      min_loader: 1,
      built_at: 1_796_670_000,
      note: "rollback to v8 (from release 6608b05)",
    });

    // Sign single JSON challenge string (~180 B) and verify signature.
    const single = signChallenge(JSON.stringify(chV9), keys);
    expect(single.sig).toMatch(/^[0-9a-f]{128}$/);
    expect(single.manifest.url).toBe("/api/client/payload/v/9/dll");
    expect(verifySignedManifest(single.manifest, kp.publicKey)).toBe(true);
    expect(verifySignedManifest(single.manifest, wrongKp.publicKey)).toBe(false);
    expect(verifySignedManifest({ ...single.manifest, note: "tampered" }, kp.publicKey)).toBe(false);

    // Sign both v9 + forward-rollback v10 from `ark release prepare --json` shape.
    const prepareJson = JSON.stringify({
      manifest: {
        release_sha: "6608b05",
        signing_challenge: chV9,
        rollback_signing_challenge: chRollbackV10,
      },
      state: { release_sha: "6608b05", phase: "prepared" },
    });
    const pair = signReleaseChallenges(prepareJson, keys);
    expect(pair.primary?.challenge.version).toBe(9);
    expect(pair.rollback?.challenge.version).toBe(10);
    expect(pair.rollback?.manifest.sha256).toBe(v8Sha);
    expect(pair.rollback?.manifest.url).toBe("/api/client/payload/v/10/dll");
    expect(verifySignedManifest(pair.primary!.manifest, kp.publicKey)).toBe(true);
    expect(verifySignedManifest(pair.rollback!.manifest, kp.publicKey)).toBe(true);

    // Tampered canonical string or non-monotonic rollback version must be rejected.
    expect(() => signChallenge({ ...chV9, canonical: `${chV9.canonical}extra` }, keys)).toThrow(/canonical string/i);
    expect(() => signChallenge({ ...chV9, sha256: "not-a-sha" }, keys)).toThrow(/sha256/i);
    expect(() =>
      signReleaseChallenges(
        { signing_challenge: chV9, rollback_signing_challenge: { ...chRollbackV10, version: 9, canonical: undefined as never } },
        keys,
      ),
    ).toThrow(/forward-rollback version/i);
  });

  test("batched preflight parser, release prepare/status parsers, and atomic vs legacy mode selection", () => {
    const rawPreflight = [
      "some ssh banner line",
      JSON.stringify({
        repoTip: HEAD,
        liveRelease: { release_sha: "671146f", full_sha: LIVE, client_version: 8, client_sha256: "a".repeat(64) },
        payloadLatest: { version: 8, sha256: "a".repeat(64), note: "ship 671146f git=671146fbbbb", size: 2_000_000 },
        supportsRelease: true,
        supportsStaging: true,
        supportsThinPush: true,
        advertisePushOptions: true,
      }),
    ].join("\n");
    const snap = parsePreflightSnapshot(rawPreflight)!;
    expect(snap.repoTip).toBe(HEAD);
    expect(snap.liveRelease?.release_sha).toBe("671146f");
    expect(snap.payloadLatest?.version).toBe(8);
    expect(snap.supportsRelease).toBe(true);
    expect(snap.supportsStaging).toBe(true);
    expect(snap.supportsThinPush).toBe(true);
    expect(snap.advertisePushOptions).toBe(true);

    expect(parsePreflightSnapshot("no json here")).toBeNull();
    expect(parsePreflightSnapshot("{bad json")).toBeNull();

    // Mode selection: atomic when VPS supports ark release + thin push (or HEAD already pushed); legacy fallback otherwise.
    expect(selectShipMode(snap, { headSha: HEAD }).atomic).toBe(true);
    expect(selectShipMode({ ...snap, supportsRelease: false }, { headSha: HEAD }).atomic).toBe(false);
    expect(selectShipMode({ ...snap, repoTip: LIVE, supportsThinPush: false }, { headSha: HEAD }).atomic).toBe(false);
    // Already pushed -> no git push needed, so supportsThinPush=false still uses atomic release!
    expect(selectShipMode({ ...snap, repoTip: HEAD, supportsThinPush: false }, { headSha: HEAD }).atomic).toBe(true);
    expect(selectShipMode(snap, { headSha: HEAD, forceLegacy: true }).atomic).toBe(false);
    expect(selectShipMode(snap, { headSha: HEAD, maps: "TheIsland,Gen2" }).atomic).toBe(false);
    expect(selectShipMode(snap, { headSha: HEAD, maps: "all" }).atomic).toBe(true);

    // Prepare JSON parser tolerates preceding Cargo / sync stdout lines.
    const prepOut = [
      "[release] synced release-build: 2 changed, 140 unchanged (mtimes kept), 0 removed",
      "    Finished `release` profile [optimized] target(s) in 4.12s",
      JSON.stringify(
        {
          manifest: { release_sha: "6608b05", client_version: 9 },
          state: { release_sha: "6608b05", phase: "prepared", phase_elapsed_ms: {} },
        },
        null,
        2,
      ),
    ].join("\n");
    const prep = parsePrepareJson(prepOut);
    expect(prep?.manifest.release_sha).toBe("6608b05");
    expect(prep?.state.phase).toBe("prepared");
    expect(parsePrepareJson("no json")).toBeNull();

    const status = parseReleaseStatusJson(
      JSON.stringify(
        {
          state: {
            release_sha: "6608b05",
            phase: "live",
            phase_elapsed_ms: { staging: 1500, promoting_canary: 3400, promoting_cluster: 1200, cutting_over: 550 },
          },
          live: { release_sha: "6608b05" },
        },
        null,
        2,
      ),
    );
    expect(status?.state.phase).toBe("live");
    expect(status?.state.phase_elapsed_ms?.staging).toBe(1500);
    expect(status?.state.phase_elapsed_ms?.cutting_over).toBe(550);
  });

  test("ship --dry-run --offline and ship rollback --dry-run --offline emit aligned atomic release steps", async () => {
    // In-process: the dry run is pure planning plus local git reads, so no cold `bun vps.ts` subprocess
    // (it used to take 3 of them, ~7 s, behind a 20 s timeout). `bun tools/vps.ts ship ...` calls this same cmdShip.
    const out = await captureShip(["--dry-run", "--offline"]);
    expect(out).toContain("mode: atomic (ark release)");
    expect(out).toContain("git push ark -o release=1 HEAD:rust-renderer");
    expect(out).toContain("ark release prepare --sha ");
    expect(out).toContain("ark-payload --release --no-download");
    expect(out).toContain("challenge-sign on PC (<1 ms, 0 MB WAN)");
    expect(out).toContain("ark release start --sha ");
    expect(out).toContain("--client-mode swarm --skip-build");
    expect(out).toContain("ark release watch --sha ");
    expect(out).toContain("dry run (nothing changed)");

    const warm = await captureShip(["--dry-run", "--offline", "--with-client"]);
    expect(warm).toContain("--with-client: would ensure warm ShooterGame.exe");
    expect(warm).toContain("--client-mode warm --skip-build");

    const rb = await captureShip(["rollback", "--dry-run", "--offline", "--to", "6608b05"]);
    expect(rb).toContain("release rollback --to 6608b05");
  });
});

describe("bench-testmap CLI, watch-run command generation, and metric parsing", () => {
  test("GT CPU and world-tick tail use complete seconds inside the current dwell", () => {
    const raw = [
      "100 1 9000 9000 9000 0 0 0 120 9000",
      "101 1 8000 8000 8000 0 0 0 120 8000",
      "102 100 800 1100 1500 0 0 0 120 200",
      "103 120 900 1600 2100 0 0 0 120 310",
      "104 1 7000 7000 7000 0 0 0 120 7000",
    ].join("\n");
    expect(summarizeArkbenchWindow(raw, 100_200, 104_900)).toEqual({
      samples: 2, frames: 220, gt_cpu_ms: 0.26, work_p99_median_ms: 1.35, work_max_ms: 2.1,
    });
    expect(summarizeArkbenchWindow(raw, 200_000, 225_000)).toBeNull();
  });
  test("parseBenchTestmapArgs validates flags, defaults dwell=15 and cpu+ram, and derives stage alias", () => {
    const def = parseBenchTestmapArgs(["--map", "TheIsland"]);
    expect(def).toEqual({
      map: "TheIsland",
      testmap: "stage-theisland",
      cpu: true,
      ram: true,
      perf: false,
      dwell: DEFAULT_DWELL_SECS,
      json: false,
      dryRun: false,
    });

    const explicit = parseBenchTestmapArgs([
      "--map=Gen2",
      "--testmap=wave9-ram",
      "--ram",
      "--perf",
      "--dwell=30",
      "--json",
      "--dry-run",
    ]);
    expect(explicit).toEqual({
      map: "Gen2",
      testmap: "wave9-ram",
      cpu: false,
      ram: true,
      perf: true,
      dwell: 30,
      json: true,
      dryRun: true,
    });

    const onlyTestmap = parseBenchTestmapArgs(["--testmap", "stage-aberrationp", "--cpu", "--dwell", "5"]);
    expect(onlyTestmap.testmap).toBe("stage-aberrationp");
    expect(onlyTestmap.cpu).toBe(true);
    expect(onlyTestmap.ram).toBe(false);
    expect(onlyTestmap.perf).toBe(false);
    expect(onlyTestmap.dwell).toBe(5);

    expect(() => parseBenchTestmapArgs([])).toThrow(/requires --map/);
    expect(() => parseBenchTestmapArgs(["--map", "TheIsland", "--dwell", "0"])).toThrow(/--dwell/);
    expect(() => parseBenchTestmapArgs(["--map", "TheIsland", "--dwell", "999"])).toThrow(/--dwell/);
    expect(() => parseBenchTestmapArgs(["--map", "TheIsland", "--testmap", "bad;rm"])).toThrow(/Invalid testmap/);
    expect(() => parseBenchTestmapArgs(["--map", "TheIsland", "--bogus"])).toThrow(/Unknown bench-testmap option/);
  });

  test("buildBenchTestmapWatchRunArgs wraps remote Bun collector in watch-run ssh with zero shell sleeps", () => {
    const opts = parseBenchTestmapArgs(["--map", "TheIsland", "--testmap", "stage-theisland", "--cpu", "--ram", "--perf", "--dwell", "20"]);
    const argv = buildBenchTestmapWatchRunArgs(opts, "ark", "/srv/ark/bin/ark");
    expect(argv[0]).toBe("ssh");
    expect(argv).toContain("--stall");
    expect(argv[argv.indexOf("--stall") + 1]).toBe("50s");
    expect(argv).toContain("--timeout");
    expect(argv[argv.indexOf("--timeout") + 1]).toBe("110s");
    expect(argv).toContain("--kill-after");
    expect(argv).toContain("BatchMode=yes");
    expect(argv).toContain("ark");
    const remoteCmd = argv[argv.length - 1];
    expect(remoteCmd).toMatch(/^bun '\/tmp\/ark-bench-testmap\/collector-[0-9a-f]{16}\.js' [A-Za-z0-9+/=]+$/);
    // Read-only testmap inspection only; never touches live map units or runs shell sleep loops.
    const script = buildBenchTestmapRemoteScript();
    expect(script).toContain('"testmap", "status"');
    expect(script).toContain("smaps_rollup");
    expect(script).toContain("telemetry-latest.json");
    expect(script).toContain("server-diag.jsonl");
    expect(script).toContain("--timeout");
    expect(script).not.toMatch(/\bsleep\s+\d/);
  });

  test("bench-testmap transport survives watch-run ssh: tiny shell-safe command, lossless config, runnable collector", () => {
    // Regression: the old 13.4 KiB inline `bun -e '<script>'` was cut at watch-run ssh's ~6.1 KiB command
    // budget, so remote bash died on an unterminated quote in ~0.13 s and no --dwell window ever ran.
    const nasty = `It's "Island" $(rm -rf /) \`x\` \\ ; | & 'q' 中`;
    const opts = { ...parseBenchTestmapArgs(["--map", "TheIsland", "--cpu", "--ram", "--perf", "--dwell", "600"]), map: nasty };
    const argv = buildBenchTestmapWatchRunArgs(opts, "ark", "/srv/ark/bin/ark");
    const remoteCmd = argv[argv.length - 1];
    expect(Buffer.byteLength(remoteCmd)).toBeLessThan(WATCH_RUN_SSH_MAX_CMD_BYTES / 10);
    // Only the content-addressed path (quoted, fixed alphabet) and one base64 word: nothing a shell can reinterpret.
    expect(remoteCmd).toMatch(/^bun '[a-z0-9/._-]+' [A-Za-z0-9+/=]+$/);
    const b64 = remoteCmd.split(" ").pop()!;
    expect(JSON.parse(Buffer.from(b64, "base64").toString("utf8"))).toEqual(benchTestmapConfig(opts, "/srv/ark/bin/ark"));

    // The collector itself is static, so its remote path is stable per content and changes when the code does.
    const script = buildBenchTestmapRemoteScript();
    expect(Buffer.byteLength(script)).toBeGreaterThan(WATCH_RUN_SSH_MAX_CMD_BYTES); // would never fit inline
    expect(benchTestmapRemotePath(script)).toBe(benchTestmapRemotePath());
    expect(benchTestmapRemotePath(script + "\n")).not.toBe(benchTestmapRemotePath(script));
    const up = buildBenchTestmapUploadCommand(benchTestmapRemotePath(script));
    expect(up).toMatch(/^mkdir -p '\/tmp\/ark-bench-testmap' && cat > '.+\.js\.tmp' && mv -f '.+\.js\.tmp' '.+\.js'$/);

    // Run the real collector locally with the exact argv word: it must parse, decode the nasty config
    // losslessly, and emit its marker JSON (stub `ark` fails, so it takes the read-only error path).
    const dir = mkdtempSync(join(tmpdir(), "bench-testmap-"));
    try {
      const collector = join(dir, "collector.js");
      const stubArk = join(dir, "ark-stub.cmd");
      writeFileSync(collector, script);
      writeFileSync(stubArk, process.platform === "win32" ? "@exit /b 3\r\n" : "#!/bin/sh\nexit 3\n", { mode: 0o755 });
      const cfgB64 = encodeBenchTestmapConfig(benchTestmapConfig(opts, stubArk));
      const r = spawnSync(process.execPath, [collector, cfgB64], { encoding: "utf8", shell: false });
      const out = parseBenchTestmapOutput(r.stdout);
      expect(r.status).toBe(1);
      expect(out.ok).toBe(false);
      expect(out.map).toBe(nasty);
      expect(out.testmap).toBe("stage-theisland");
      expect(out.dwell_requested_s).toBe(600);
      expect(out.sections).toEqual({ cpu: true, ram: true, perf: true });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("waitDwellWindow runs the full dwell even when perf exits instantly, and waits for a slower perf", async () => {
    // Regression: unusable perf resolved at once and the old race ended a 5 s dwell after 0.05 s.
    // Lower bounds only (a timer never fires meaningfully early), so short windows stay flake-free.
    let t0 = performance.now();
    await waitDwellWindow(40, Promise.resolve("perf: command not found"));
    expect(performance.now() - t0).toBeGreaterThanOrEqual(35);
    t0 = performance.now();
    await waitDwellWindow(5, new Promise((r) => setTimeout(r, 40)));
    expect(performance.now() - t0).toBeGreaterThanOrEqual(35);
    t0 = performance.now();
    await waitDwellWindow(20, null);
    expect(performance.now() - t0).toBeGreaterThanOrEqual(15);
    // The collector ships this exact function (no race, no TS annotations left in the JS).
    const script = buildBenchTestmapRemoteScript();
    expect(script).toContain(`const waitDwellWindow = ${waitDwellWindow.toString()};`);
    expect(script).not.toContain("clearTimeout(timer)");
  });

  test("parseSmapsRollup, parseProcStat, and parsePerfStatCsv parse real Linux kernel formats", () => {
    const smaps = parseSmapsRollup([
      "00400000-7fffffff ---p 00000000 00:00 0 [rollup]",
      "Rss:              253850 kB",
      "Pss:              203264 kB",
      "Pss_Anon:         190000 kB",
      "Shared_Clean:       4684 kB",
      "Shared_Dirty:          0 kB",
      "Private_Clean:     12000 kB",
      "Private_Dirty:     12700 kB",
      "Swap:            1307955 kB",
      "SwapPss:         1200000 kB",
    ].join("\n"));
    expect(smaps.rss_mb).toBe(247.9);
    expect(smaps.pss_mb).toBe(198.5);
    expect(smaps.swap_mb).toBe(1277.3);
    expect(smaps.private_dirty_mb).toBe(12.4);
    expect(smaps.shared_clean_mb).toBe(4.57);

    // Process comm containing spaces & parentheses must not shift field offsets.
    const stat = parseProcStat(
      "28337 (ShooterGame (Server)) S 1 28337 28337 0 -1 4194304 12345 0 678 0 4200 1350 0 0 20 0 21 0 999999",
    );
    expect(stat).toEqual({
      pid: 28337,
      comm: "ShooterGame (Server)",
      state: "S",
      minflt: 12345,
      majflt: 678,
      utime_ticks: 4200,
      stime_ticks: 1350,
      threads: 21,
    });

    const perfOk = parsePerfStatCsv([
      "1502.34,msec,task-clock:u,1502340000,100.00,0.100,CPUs utilized",
      "412,,context-switches:u,1502340000,100.00,0.274,K/sec",
      "18,,cpu-migrations:u,1502340000,100.00,0.012,K/sec",
      "95,,page-faults:u,1502340000,100.00,0.063,K/sec",
      "5000000000,,cycles:u,1502340000,100.00,3.328,GHz",
      "6500000000,,instructions:u,1502340000,100.00,1.30,insn per cycle",
      "1000000000,,branches:u,1502340000,100.00,665.62,M/sec",
      "15000000,,branch-misses:u,1502340000,100.00,1.50,of all branches",
      "200000000,,cache-references:u,1502340000,100.00,133.12,M/sec",
      "8000000,,cache-misses:u,1502340000,100.00,4.00,of all cache refs",
    ].join("\n"));
    expect(perfOk.available).toBe(true);
    expect(perfOk.ipc).toBe(1.3);
    expect(perfOk.branch_miss_pct).toBe(1.5);
    expect(perfOk.cache_miss_pct).toBe(4);
    expect(perfOk.context_switches).toBe(412);

    const perfDenied = parsePerfStatCsv(
      "WARNING: perf not found for kernel 6.8.0-151\n<not supported>,,cycles\n",
    );
    expect(perfDenied.available).toBe(false);
    expect(perfDenied.note).toContain("perf not found");
  });

  test("parseBenchTestmapOutput and formatBenchTestmapSummary handle live metrics, perf fallback, and inactive errors", () => {
    const payload = {
      ok: true,
      testmap: "stage-theisland",
      map: "TheIsland",
      state: "online",
      unit: "ark-test-stage-theisland.service",
      pid: 711829,
      dwell_requested_s: 15,
      dwell_actual_s: 15.02,
      sections: { cpu: true, ram: true, perf: true },
      ram: {
        rss_mb: 247.9,
        pss_mb: 198.5,
        swap_mb: 1277.3,
        swap_pss_mb: 1200.0,
        private_dirty_mb: 12.4,
        shared_clean_mb: 4.57,
        total_rss_plus_swap_mb: 1525.2,
        rss_delta_mb: -1.2,
        pss_delta_mb: -0.8,
        swap_delta_mb: 0,
        peak_rss_mb: 250.1,
      },
      cpu: {
        user_pct: 1.45,
        sys_pct: 0.35,
        total_pct: 1.8,
        threads: 21,
        minor_faults_per_sec: 120.5,
        major_faults_per_sec: 0,
      },
      tick: {
        target_hz: 120,
        tick_hz: 3.0,
        mean_ms: 0.68,
        p50_ms: 0.62,
        p95_ms: 1.15,
        p99_ms: 2.1,
        max_ms: 4.3,
        hitches_100ms: 0,
        hitches_500ms: 0,
        world_clock_rate: 1.0,
        hottest_phase: "PrePhysics",
        diag_hitches_during_dwell: 0,
        online_players: 0,
        wild_dinos: 27235,
        tamed_dinos: 8,
        total_actors: 52667,
        uobject_count: 1618176,
      },
      perf: {
        available: false,
        note: "perf_event_paranoid=4",
        task_clock_ms: null,
        context_switches: null,
        cpu_migrations: null,
        page_faults: null,
        cycles: null,
        instructions: null,
        ipc: null,
        branches: null,
        branch_misses: null,
        branch_miss_pct: null,
        cache_references: null,
        cache_misses: null,
        cache_miss_pct: null,
        sched_run_ms: 270.4,
        sched_wait_ms: 3.2,
        voluntary_ctxt_switches: 48,
        nonvoluntary_ctxt_switches: 12,
      },
    };
    const parsed = parseBenchTestmapOutput(`some ssh banner\n${BENCH_TESTMAP_MARKER}\n${JSON.stringify(payload)}\n`);
    expect(parsed.ok).toBe(true);
    expect(parsed.pid).toBe(711829);

    const summary = formatBenchTestmapSummary(parsed);
    expect(summary).toContain("bench-testmap stage-theisland (TheIsland, state=online, pid=711829");
    expect(summary).toContain("RSS 247.9 MiB (-1.2 MiB)");
    expect(summary).toContain("PSS 198.5 MiB");
    expect(summary).toContain("total 1.80%");
    expect(summary).toContain("3.00 Hz (target 120 Hz)");
    expect(summary).toContain("proc fallback: sched-run=270.4ms");

    const errSummary = formatBenchTestmapSummary({
      ok: false,
      error: "testmap 'stage-theisland' is inactive",
      testmap: "stage-theisland",
      map: "TheIsland",
      state: "inactive",
      pid: null,
      dwell_requested_s: 15,
      dwell_actual_s: 0,
      sections: { cpu: true, ram: true, perf: false },
      ram: null,
      cpu: null,
      tick: null,
      perf: null,
    });
    expect(errSummary).toContain("ERROR — testmap 'stage-theisland' is inactive");
  });

  test("CLI bench-testmap --dry-run --json prints valid watch-run ssh plan without touching VPS", () => {
    const r = spawnSync(
      process.execPath,
      [join(import.meta.dir, "vps.ts"), "bench-testmap", "--map", "TheIsland", "--perf", "--dwell", "5", "--dry-run", "--json"],
      { encoding: "utf8" },
    );
    expect(r.status).toBe(0);
    const out = JSON.parse(r.stdout);
    expect(out.dry_run).toBe(true);
    expect(out.options.testmap).toBe("stage-theisland");
    expect(out.options.dwell).toBe(5);
    expect(out.options.perf).toBe(true);
    expect(out.command[0]).toBe("watch-run");
    expect(out.command[1]).toBe("ssh");
  });
});

describe("standalone crates (own [workspace]) such as ark-texwire", () => {
  test("ark-texwire resolves to a --manifest-path spec that never joins the shared workspace", () => {
    const tw = targetSpec("ark-texwire");
    expect(tw.manifestPath).toBe("crates/ark-texwire/Cargo.toml");
    expect(tw.packages).toEqual(["ark-texwire"]);
    expect(tw.members).toEqual([]);
    expect(tw.paths).toContain("crates/ark-texwire/Cargo.lock");
    expect(tw.paths).toContain("crates/ark-texwire/src");
    expect(tw.triple).toBeUndefined();
    expect(linuxMembers()).not.toContain("crates/ark-texwire");
    expect(targetSpec("ark-stream").manifestPath).toBeUndefined();
  });

  test("implicit src/main.rs binaries count as artifacts (ark-stream install path is the real binary)", () => {
    expect(targetSpec("ark-stream").artifacts).toEqual([{ pkg: "ark-stream", file: "ark-stream" }]);
    expect(remoteArtifactPath("ark-stream", { profile: "release" })).toMatch(/\/target\/release\/ark-stream$/);
    expect(targetSpec("panel").artifacts).toEqual([{ pkg: "ark-panel", file: "ark" }]);
  });

  test("standalone test command uses its own manifest, shared standalone target dir and dev/release profiles", () => {
    const tw = targetSpec("ark-texwire");
    const dev = standaloneTestCommand(tw, "fast");
    expect(dev).toContain("cargo test --manifest-path 'crates/ark-texwire/Cargo.toml' --no-fail-fast");
    expect(dev).toContain(`CARGO_TARGET_DIR="$WS/${STANDALONE_TARGET_DIR}"`);
    expect(dev).not.toContain("--profile fast");
    expect(dev).toContain("CARGO_INCREMENTAL=0");
    const rel = standaloneTestCommand(tw, "release", ["bcn"]);
    expect(rel).toContain(" --release --no-fail-fast -- 'bcn'");
    expect(() => standaloneTestCommand(targetSpec("ark-stream"), "fast")).toThrow();
  });

  test("synthetic repo: a crates/* package with its own [workspace] is discovered, others stay members", () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-standalone-"));
    try {
      writeFileSync(join(dir, "Cargo.toml"), '[workspace]\nmembers = ["crates/core"]\n');
      mkdirSync(join(dir, "crates", "core", "src"), { recursive: true });
      writeFileSync(join(dir, "crates", "core", "Cargo.toml"), '[package]\nname = "core"\n');
      mkdirSync(join(dir, "crates", "solo", "src"), { recursive: true });
      writeFileSync(join(dir, "crates", "solo", "Cargo.toml"), '[workspace]\n\n[package]\nname = "solo-tool"\n');
      mkdirSync(join(dir, "crates", "orphan", "src"), { recursive: true });
      writeFileSync(join(dir, "crates", "orphan", "Cargo.toml"), '[package]\nname = "orphan"\n');
      const solo = targetSpec("solo-tool", dir);
      expect(solo.manifestPath).toBe("crates/solo/Cargo.toml");
      expect(targetSpec("solo", dir).manifestPath).toBe("crates/solo/Cargo.toml");
      expect(() => targetSpec("orphan", dir)).toThrow(/Unknown build target 'orphan'.*solo-tool/);
      expect(linuxMembers(dir)).toEqual(["crates/core"]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("stream-origin plan/status/smoke", () => {
  test("default port 8792 clears every reserved map, ASA, panel, RCON and query port", () => {
    expect(STREAM_ORIGIN_PORT).toBe(8792);
    expect(portCollisions(8792)).toEqual([]);
    expect(portCollisions(8080)[0]).toContain("ark-panel");
    expect(portCollisions(8790)[0]).toContain("ASA");
    expect(portCollisions(32335)[0]).toContain("RCON");
    expect(portCollisions(7877, "udp")[0]).toContain("ASE map game ports");
    expect(portCollisions(17780)[0]).toContain("TCP RPC");
    expect(() => parseStreamOriginArgs(["plan", "--port", "8080"])).toThrow(/ark-panel/);
    expect(() => parseStreamOriginArgs(["plan", "--port", "80"])).toThrow(/1024\.\.65535/);
    expect(() => parseStreamOriginArgs(["deploy"])).toThrow(/plan\|status\|smoke/);
    expect(() => parseStreamOriginArgs(["plan", "--bogus"])).toThrow(/unknown/);
  });

  test("args parse with defaults and overrides", () => {
    const d = parseStreamOriginArgs(["smoke"]);
    expect(d).toMatchObject({ sub: "smoke", port: 8792, corpusMib: 512, workers: 8, requests: 250, cacheMb: 1024, maxConns: 512, json: false });
    const o = parseStreamOriginArgs(["status", "--port", "18792", "--json", "--dry-run", "--workers", "4"]);
    expect(o).toMatchObject({ sub: "status", port: 18792, json: true, dryRun: true, workers: 4 });
    expect(() => parseStreamOriginArgs(["plan", "--root", "relative/dir"])).toThrow(/absolute/);
  });

  test("unit is HTTP-only, isolated, capped, and never ordered against map units", () => {
    const unit = buildStreamOriginUnit(parseStreamOriginArgs(["plan"]));
    expect(unit).toContain(
      "ExecStart=/srv/ark/bin/ark-stream serve --root /srv/ark/thin-origin --bind none --http-bind 0.0.0.0:8792 --server-cache-mb 1024 --max-conns 512 --skip-sm4",
    );
    expect(unit).toContain("Restart=on-failure");
    expect(unit).toContain("MemoryMax=2304M");
    expect(unit).toContain("TasksMax=576");
    expect(unit).toContain("WantedBy=default.target");
    expect(unit).not.toMatch(/Before=|Requires=|PartOf=|ark-map|ShooterGameServer/);
    const v6 = buildStreamOriginUnit({ ...parseStreamOriginArgs(["plan"]), bindHost: "::" });
    expect(v6).toContain("--http-bind [::]:8792");
  });

  test("plan lists build, install, unit write, enable and verify commands without running them", () => {
    const p = planStreamOrigin(parseStreamOriginArgs(["plan"]), "ark");
    expect(p.unit_name).toBe(STREAM_ORIGIN_UNIT);
    expect(p.collisions).toEqual([]);
    expect(p.install_steps[0]).toBe("bun tools/vps.ts build ark-stream --release");
    expect(p.install_steps[1]).toContain("install -Dm755 ");
    expect(p.install_steps[1]).toContain("/target/release/ark-stream /srv/ark/bin/ark-stream");
    expect(p.install_steps[3]).toContain(`systemctl --user enable --now ${STREAM_ORIGIN_UNIT}`);
    expect(p.verify_steps).toContain("bun tools/vps.ts stream-origin status --port 8792");
    expect(formatPlan(p)).toContain("no collision");
  });

  test("status script is read-only and status verdicts cover free, foreign, unhealthy and healthy", () => {
    const script = buildStatusRemoteScript(8792);
    expect(script).toContain('"systemctl", ["--user", "show"');
    expect(script).toContain("/healthz");
    expect(script).not.toMatch(/\b(start|stop|restart|enable|disable|kill|writeFile|unlink)\b/);
    const wr = buildWatchRunSshArgs("bun -e x", { stallSec: 20, timeoutSec: 30 }, "ark");
    expect(wr.slice(0, 6)).toEqual(["ssh", "--stall", "20s", "--timeout", "30s", "--kill-after"]);
    expect(wr.slice(-3)).toEqual(["ark", "--", "bun -e x"]);

    const base: StreamOriginStatus = {
      unit: STREAM_ORIGIN_UNIT, port: 8792, installed: false, active_state: "inactive", sub_state: "dead", main_pid: 0,
      n_restarts: null, memory_current_mib: null, rss_mib: null, listeners: [], port_owner_is_unit: false,
      healthz: null, metrics: null, http_error: null,
    };
    expect(statusVerdict(base)).toEqual({ ok: true, summary: "not installed; tcp/8792 is free" });
    expect(statusVerdict({ ...base, listeners: ["LISTEN 0 128 0.0.0.0:8792 users:((\"x\",pid=9,fd=3))"] }).ok).toBe(false);
    const live = { ...base, installed: true, active_state: "active", sub_state: "running", main_pid: 42, port_owner_is_unit: true };
    expect(statusVerdict({ ...live, http_error: "/healthz HTTP 500" }).ok).toBe(false);
    const healthy = {
      ...live,
      healthz: { ok: true, files: 3, catalog_sha256: "abcdef0123456789", blocks: "v1", active_conns: 1, max_conns: 512, uptime_s: 9 },
      metrics: { requests: { total: 10, server_errors_5xx: 0 }, bytes_served: 2097152, latency_us: { p50: 80, p95: 400 }, block_cache: { hit_rate_pct: 75 }, per_map: [{ bucket: "theisland", requests: 7 }] },
    };
    expect(statusVerdict(healthy)).toEqual({ ok: true, summary: "active and healthy" });
    const text = formatStatus(healthy);
    expect(text).toContain("OK — active and healthy");
    expect(text).toContain("p50=80us");
    expect(text).toContain("theisland:7");

    const out = `noise\n${STREAM_STATUS_MARKER}\n${JSON.stringify(healthy)}\ntrailing`;
    expect(extractMarkedJson<StreamOriginStatus>(out, STREAM_STATUS_MARKER).main_pid).toBe(42);
    expect(() => extractMarkedJson("no marker", STREAM_STATUS_MARKER)).toThrow(/missing/);
  });

  test("smoke runs the release bench-http on loopback and formats its report", () => {
    const cmd = buildSmokeRemoteCommand({ corpusMib: 64, workers: 4, requests: 10 }, "/srv/ark/dev-build/target/release/ark-stream");
    expect(cmd).toBe("'nice' '-n' '5' '/srv/ark/dev-build/target/release/ark-stream' 'bench-http' '--json' '--corpus-mib' '64' '--workers' '4' '--requests' '10'");
    expect(BENCH_JSON_MARKER).toBe("___ARK_STREAM_BENCH_JSON___");
    const rep: BenchReport = {
      ok: true,
      corpus: { files: 100, bytes: 64 << 20, gen_ms: 300, grid_tiles: 68, asset_pairs: 32, big_file_mib: 16 },
      startup_ms: 12,
      parity: { checks: 200, passed: 200, failures: [] },
      phases: [{ name: "mixed", workers: 4, requests: 40, errors: 0, wall_ms: 10, rps: 4000, body_mib: 8, mb_s: 800, p50_ms: 0.5, p95_ms: 2, p99_ms: 3, max_ms: 4 }],
      blocks_wire_ratio: 2.1,
      warm_block_hit_rate_pct: 100,
      server: { mode: "child-process", pid: 1, rss_mib: 30, hwm_mib: 60, threads: 9, alive_at_end: true },
      crashes: 0,
      healthz: {},
      metrics: {},
    };
    const text = formatBench(rep);
    expect(text).toContain("PASS | parity 200/200 | crashes 0");
    expect(text).toContain("4000 req/s");
    expect(text).toContain("server RSS 30 MiB (peak 60 MiB, 9 threads)");
    expect(formatBench({ ...rep, ok: false, parity: { checks: 2, passed: 1, failures: ["416 x"] } })).toContain("PARITY FAIL: 416 x");
  });
});

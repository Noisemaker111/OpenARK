// Offline tests for `tools/vps.ts`, `tools/lib/*`, `tools/vps/*`, and the real `tools/bench/winclient.sh` bash preflight & watchdog.
import { describe, expect, test } from "bun:test";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pingPcWarmClient, waitPcWarmReady } from "./lib/bench-ipc.ts";
import { resolvePdbscanPath, stageTestmapName } from "./lib/env.ts";
import {
  defaultTestTargets,
  devWorkspace,
  formatTestSummary,
  formatTimings,
  isNonRetryableClientFailure,
  isProgressLine,
  linuxMembers,
  parsePromotePlan,
  payloadGitSha,
  planShip,
  shouldRetryClientLaunch,
  stagingNeeds,
  summarizeCargoTest,
  syncPrelude,
  targetSpec,
  withCargoPath,
} from "./vps.ts";

const REPO = resolve(import.meta.dir, "..");
const WINCLIENT_SH = join(REPO, "tools", "bench", "winclient.sh");
const HEAD = "4f69639aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIVE = "671146fbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

function findBash(): string {
  if (process.platform !== "win32") return "bash";
  for (const p of ["C:\\Program Files\\Git\\bin\\bash.exe", "C:\\Program Files\\Git\\usr\\bin\\bash.exe"]) {
    if (existsSync(p)) return p;
  }
  return "bash";
}

function toBashPath(p: string): string {
  const norm = p.replace(/\\/g, "/");
  const m = norm.match(/^([A-Za-z]):\/(.*)$/);
  return m ? `/${m[1].toLowerCase()}/${m[2]}` : norm;
}

function runBash(script: string, opts?: { input?: string; env?: Record<string, string> }) {
  return spawnSync(findBash(), ["-c", script], {
    input: opts?.input,
    encoding: "utf8",
    env: { ...process.env, ...opts?.env },
  });
}

function runBashUntilExit(
  script: string,
  opts: { env?: Record<string, string>; onStart: (stdin: NodeJS.WritableStream) => () => void },
): Promise<{ status: number | null; stdout: string; stderr: string }> {
  return new Promise((resolveDone) => {
    const p = spawn(findBash(), ["-c", script], {
      stdio: ["pipe", "pipe", "pipe"],
      env: { ...process.env, ...opts.env },
    });
    let stdout = "";
    let stderr = "";
    p.stdout.on("data", (d: Buffer) => (stdout += d.toString("utf8")));
    p.stderr.on("data", (d: Buffer) => (stderr += d.toString("utf8")));
    const stopFeed = opts.onStart(p.stdin);
    p.on("exit", (status) => {
      stopFeed();
      try {
        p.stdin.end();
      } catch {}
      resolveDone({ status, stdout, stderr });
    });
  });
}

describe("ship plan", () => {
  test("deploys only when HEAD is not live, builds the client only when client crates changed", () => {
    const same = planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates/panel/src/gate.rs"], skipClient: false });
    expect(same.deploy).toBe(false);
    expect(same.buildClient).toBe(false);

    const both = planShip({ headSha: HEAD, liveSha: LIVE, clientSha: "abc1234", changedSinceClient: ["crates/ark-render/src/hooks.rs", "crates/arkfix/src/lib.rs"], skipClient: false });
    expect(both.deploy).toBe(true);
    expect(both.buildClient).toBe(true);

    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates\\dxbc\\src\\spirv.rs"], skipClient: false }).buildClient).toBe(true);
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates/ark-contracts/src/lib.rs"], skipClient: false }).buildClient).toBe(true);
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

  test("syncPrelude seeds worktree target from matching main workspace flavor", () => {
    const linux = syncPrelude("/srv/ark/dev-build-wt-12345678", ["crates/arkfix"], "vps");
    expect(linux).toContain("'/srv/ark/dev-build/target'");
    expect(linux).toContain("-mmin +1440");
    const dll = syncPrelude("/srv/ark/dev-build-wt-12345678-dll", ["crates/ark-render"], "vps");
    expect(dll).toContain("'/srv/ark/dev-build-dll/target'");
  });

  test("automatically includes crates/ark-contracts and crates/ark-server-abi when present", () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-shared-crates-"));
    try {
      expect(linuxMembers(dir)).not.toContain("crates/ark-contracts");
      expect(targetSpec("dll", dir).members).not.toContain("crates/ark-contracts");
      expect(defaultTestTargets(dir)).not.toContain("ark-contracts");

      mkdirSync(join(dir, "crates", "ark-contracts"), { recursive: true });
      writeFileSync(join(dir, "crates", "ark-contracts", "Cargo.toml"), "[package]\nname='ark-contracts'\n");
      mkdirSync(join(dir, "crates", "ark-server-abi"), { recursive: true });
      writeFileSync(join(dir, "crates", "ark-server-abi", "Cargo.toml"), "[package]\nname='ark-server-abi'\n");

      expect(linuxMembers(dir)).toContain("crates/ark-contracts");
      expect(linuxMembers(dir)).toContain("crates/ark-server-abi");
      expect(targetSpec("arkfix", dir).members).toContain("crates/ark-contracts");
      expect(targetSpec("arkfix", dir).members).toContain("crates/ark-server-abi");
      expect(targetSpec("dll", dir).members).toContain("crates/ark-contracts");
      expect(targetSpec("dll", dir).members).not.toContain("crates/ark-server-abi");
      expect(defaultTestTargets(dir)).toContain("ark-contracts");
      expect(defaultTestTargets(dir)).toContain("ark-server-abi");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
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

describe("real winclient.sh map preflight (bash)", () => {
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
      const sh = toBashPath(WINCLIENT_SH);
      const game = toBashPath(dir);
      const dll = toBashPath(join(dir, "d3d11.dll"));
      writeFileSync(join(dir, "d3d11.dll"), "stub");

      const listRes = runBash(`WINCLIENT_SOURCE_ONLY=1 WINCLIENT_GAME="${game}" source "${sh}" && list_installed_maps`);
      expect(listRes.status).toBe(0);
      expect(listRes.stdout.trim().split(/\r?\n/)).toEqual([
        "Aberration_P",
        "Extinction",
        "Gen2",
        "Genesis",
        "ScorchedEarth_P",
        "TheIsland",
      ]);

      const checkRes = runBash(
        `WINCLIENT_SOURCE_ONLY=1 WINCLIENT_GAME="${game}" source "${sh}" && ` +
          `for m in TheIsland Aberration_P Aberration Gen2 Genesis2 ScorchedEarth_P Extinction Genesis; do find_installed_map "$m" >/dev/null || exit 1; done && ` +
          `! find_installed_map Ragnarok && ! find_installed_map MainMenu`,
      );
      expect(checkRes.status).toBe(0);

      const pfFail = runBash(
        `WINCLIENT_SOURCE_ONLY=1 WINCLIENT_GAME="${game}" WINCLIENT_DLL="${dll}" source "${sh}" && preflight Ragnarok`,
      );
      expect(pfFail.status).toBe(2);
      expect(pfFail.stderr).toContain("PREFLIGHT_FAIL");
      expect(pfFail.stderr).toContain("Ragnarok");
      expect(pfFail.stderr).toContain("TheIsland");
      expect(pfFail.stderr).not.toContain("AwesomeSpyglass");
      expect(pfFail.stderr).not.toContain("MainMenu");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("dynamically detects DLC mod maps and SeekFree maps when added", () => {
    const dir = makeFixtureGameDir();
    try {
      const sh = toBashPath(WINCLIENT_SH);
      const game = toBashPath(dir);
      mkdirSync(join(dir, "ShooterGame", "Content", "Mods", "Ragnarok"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "Ragnarok", "Ragnarok.umap"), "");
      mkdirSync(join(dir, "ShooterGame", "Content", "Mods", "987654321"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "987654321", "CustomIsland.umap"), "");
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "987654321", "CustomIsland_Sub.umap"), "");
      mkdirSync(join(dir, "ShooterGame", "SeekFreeContent", "Maps", "SeekMap"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "SeekFreeContent", "Maps", "SeekMap", "SeekMap.umap"), "");

      const r = runBash(
        `WINCLIENT_SOURCE_ONLY=1 WINCLIENT_GAME="${game}" source "${sh}" && ` +
          `find_installed_map Ragnarok >/dev/null && find_installed_map CustomIsland >/dev/null && find_installed_map SeekMap >/dev/null && list_installed_maps`,
      );
      expect(r.status).toBe(0);
      expect(r.stdout).toContain("Ragnarok");
      expect(r.stdout).toContain("SeekMap");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("real winclient.sh phase-progress watchdog (bash)", () => {
  const sh = toBashPath(WINCLIENT_SH);

  function watchCase(mode: "warm" | "run", events: Array<{ kind: string; msg: string }>, env?: Record<string, string>) {
    const input = events.map((e) => JSON.stringify(e)).join("\n") + "\n";
    return runBash(
      `WINCLIENT_SOURCE_ONLY=1 source "${sh}"; watch_client ${mode} /tmp 0; printf 'VERDICT=%s\\nCODE=%s\\n' "$WATCH_VERDICT" "$WATCH_EXIT_CODE"`,
      { input, env },
    );
  }

  test("healthy warm-up progresses boot -> menu -> join_sent -> map_loading -> serve_ready", () => {
    const r = watchCase("warm", [
      { kind: "boot", msg: "ark_payload attached" },
      { kind: "bench", msg: "the game shows MainMenu, standalone, no body" },
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "alive", msg: "MainMenu, standalone, no body" },
      { kind: "hitch", msg: "frame hitch 2000ms" },
      { kind: "busy", msg: "game thread busy for 6 s" },
      { kind: "bench", msg: "the game shows TheIsland, joined to a server, in a body" },
      { kind: "serve_ready", msg: "TheIsland, joined to a server, in a body" },
    ]);
    expect(r.status).toBe(0);
    expect(r.stdout).toContain("VERDICT=ok");
    expect(r.stdout).toContain("CODE=0");
  });

  test("fails immediately with exit 2 on bounce back to MainMenu or deterministic errors", () => {
    const bounce = watchCase("warm", [
      { kind: "bench", msg: "the game shows MainMenu, standalone, no body" },
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "bench", msg: "the game shows MainMenu, standalone, no body" },
    ]);
    expect(bounce.stdout).toContain("DETERMINISTIC_FAIL: bounced back to MainMenu");
    expect(bounce.stdout).toContain("CODE=2");

    const travel = watchCase("run", [
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "travel_failure", msg: "PackageMissing: Failed to load package /Game/Mods/Ragnarok/Ragnarok" },
    ]);
    expect(travel.stdout).toContain("DETERMINISTIC_FAIL: travel_failure");
    expect(travel.stdout).toContain("CODE=2");

    // Transient ConnectionLost is exit 1 (retryable after >=30 s), not exit 2.
    const drop = watchCase("run", [
      { kind: "join", msg: "open 127.0.0.1:7821" },
      { kind: "net_failure", msg: "ConnectionLost: Your connection to the host has been lost." },
    ]);
    expect(drop.stdout).toContain("VERDICT=net_failure: ConnectionLost");
    expect(drop.stdout).toContain("CODE=1");
  });

  test("continuous hitch spam NEVER resets phase wall-clock deadlines", async () => {
    const r = await runBashUntilExit(
      `WINCLIENT_SOURCE_ONLY=1 source "${sh}"; watch_client warm /tmp 0; printf 'VERDICT=%s\\nCODE=%s\\n' "$WATCH_VERDICT" "$WATCH_EXIT_CODE"`,
      {
        env: { WINCLIENT_JOIN_BUDGET_S: "1" },
        onStart: (stdin) => {
          stdin.write(JSON.stringify({ kind: "join", msg: "open 127.0.0.1:7821" }) + "\n");
          const iv = setInterval(() => {
            if (!stdin.destroyed) {
              stdin.write(JSON.stringify({ kind: "hitch", msg: "frame hitch 2000ms" }) + "\n");
            }
          }, 250);
          return () => clearInterval(iv);
        },
      },
    );
    expect(r.stdout).toContain("phase 'join_sent' timed out");
    expect(r.stdout).toContain("CODE=1");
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

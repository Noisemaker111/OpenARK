// Offline tests for `bun tools/vps.ts`: what ship deploys, builds, stages and publishes, and the test runner's workspaces and summaries.
import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  checkInstalledMap,
  createClientWatchdog,
  devWorkspace,
  formatTestSummary,
  formatTimings,
  isNonRetryableClientFailure,
  isProgressLine,
  listInstalledMaps,
  parsePromotePlan,
  payloadGitSha,
  planShip,
  shouldRetryClientLaunch,
  stagingNeeds,
  summarizeCargoTest,
  syncPrelude,
  withCargoPath,
} from "./vps.ts";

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

    // Windows paths from git on the PC still count.
    expect(planShip({ headSha: HEAD, liveSha: HEAD, clientSha: "abc1234", changedSinceClient: ["crates\\dxbc\\src\\spirv.rs"], skipClient: false }).buildClient).toBe(true);
    // A crate whose name starts like a client crate does not.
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

describe("remote workspaces", () => {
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

  test("a run prunes only idle worktree workspaces, never the shared or named ones", () => {
    const script = syncPrelude("/srv/ark/dev-build-wt-12345678", ["crates/arkfix"], "vps");
    expect(script).toContain("for d in /srv/ark/dev-build-wt-*; do");
    expect(script).toContain("-mmin +1440");
    expect(script).toContain('[ "$d" != "$WS" ]');
    expect(script).toContain("touch .last-used");
    // A new worktree workspace starts from the main one's compiled registry crates.
    expect(script).toContain("cp -a '/srv/ark/dev-build/target' \"$WS/target\"");
    expect(syncPrelude("/srv/ark/dev-build-wt-12345678-dll", [], "vps")).toContain("'/srv/ark/dev-build-dll/target'");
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

describe("winclient map preflight", () => {
  function makeFixtureGameDir(): string {
    const root = mkdtempSync(join(tmpdir(), "ark-winclient-map-test-"));
    const touch = (...parts: string[]) => {
      const p = join(root, ...parts);
      mkdirSync(join(p, ".."), { recursive: true });
      writeFileSync(p, "");
    };
    // Mirrors the real VPS client Content/Maps + Content/Mods layout (no Ragnarok installed).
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
    // Gameplay Workshop mod with a single entrypoint .umap must not appear as a playable map.
    touch("ShooterGame", "Content", "Mods", "1404697612", "AwesomeSpyglass.umap");
    return root;
  }

  test("passes on installed maps and fails instantly on missing maps with the installed list", () => {
    const dir = makeFixtureGameDir();
    try {
      expect(listInstalledMaps(dir)).toEqual(["Aberration_P", "Extinction", "Gen2", "Genesis", "ScorchedEarth_P", "TheIsland"]);

      for (const map of ["TheIsland", "Aberration_P", "Aberration", "Gen2", "Genesis2", "ScorchedEarth_P", "Extinction", "Genesis"]) {
        const res = checkInstalledMap(dir, map);
        expect(res.ok).toBe(true);
        expect(res.matchedPath).toBeTruthy();
      }

      const missing = checkInstalledMap(dir, "Ragnarok");
      expect(missing.ok).toBe(false);
      expect(missing.reason).toContain("PREFLIGHT_FAIL");
      expect(missing.reason).toContain("Ragnarok");
      expect(missing.reason).toContain("TheIsland");
      expect(missing.reason).toContain("Gen2");
      expect(missing.reason).not.toContain("AwesomeSpyglass");
      expect(missing.reason).not.toContain("MainMenu");

      expect(checkInstalledMap(dir, "MainMenu").ok).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("dynamically detects any DLC mod map or SeekFree map when installed (no hardcoded map list)", () => {
    const dir = makeFixtureGameDir();
    try {
      expect(checkInstalledMap(dir, "Ragnarok").ok).toBe(false);
      expect(checkInstalledMap(dir, "CustomIsland").ok).toBe(false);
      expect(checkInstalledMap(dir, "SeekMap").ok).toBe(false);

      mkdirSync(join(dir, "ShooterGame", "Content", "Mods", "Ragnarok"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "Ragnarok", "Ragnarok.umap"), "");
      mkdirSync(join(dir, "ShooterGame", "Content", "Mods", "987654321"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "987654321", "CustomIsland.umap"), "");
      writeFileSync(join(dir, "ShooterGame", "Content", "Mods", "987654321", "CustomIsland_Sub.umap"), "");
      mkdirSync(join(dir, "ShooterGame", "SeekFreeContent", "Maps", "SeekMap"), { recursive: true });
      writeFileSync(join(dir, "ShooterGame", "SeekFreeContent", "Maps", "SeekMap", "SeekMap.umap"), "");

      expect(checkInstalledMap(dir, "Ragnarok").ok).toBe(true);
      expect(checkInstalledMap(dir, "CustomIsland").ok).toBe(true);
      expect(checkInstalledMap(dir, "SeekMap").ok).toBe(true);
      expect(listInstalledMaps(dir)).toContain("Ragnarok");
      expect(listInstalledMaps(dir)).toContain("SeekMap");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("winclient phase-progress watchdog", () => {
  test("healthy warm-up progresses boot -> menu -> join_sent -> map_loading -> serve_ready", () => {
    const wd = createClientWatchdog("warm", 0);
    expect(wd.step({ kind: "boot", msg: "ark_payload attached" }, 2).phase).toBe("boot");
    expect(wd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 8).phase).toBe("menu");
    expect(wd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 10).phase).toBe("join_sent");
    // Stale alive/hitch/heartbeat repeating cached MainMenu during normal handshake must not false-fail.
    expect(wd.step({ kind: "alive", msg: "MainMenu, standalone, no body" }, 15).state).toBe("running");
    expect(wd.step({ kind: "hitch", msg: "frame hitch 2000ms" }, 17).state).toBe("running");
    expect(wd.step({ kind: "steam_ticket", msg: "signed Steam auth ticket" }, 19).state).toBe("running");
    // Blocking LoadMap transitions join_sent -> map_loading via `busy: game thread busy` every ~5 s.
    expect(wd.step({ kind: "busy", msg: "game thread busy for 6 s" }, 35).phase).toBe("map_loading");
    for (let t = 40; t <= 425; t += 5) {
      expect(wd.step({ kind: "busy", msg: `game thread busy for ${t - 29} s` }, t).state).toBe("running");
    }
    expect(wd.step({ kind: "bench", msg: "the game shows TheIsland, joined to a server, in a body" }, 430).state).toBe("running");
    const done = wd.step({ kind: "serve_ready", msg: "TheIsland, joined to a server, in a body" }, 431);
    expect(done).toEqual({ state: "ok", phase: "ready" });
  });

  test("continuous hitch/alive/heartbeat spam NEVER resets phase deadlines", () => {
    // Stuck in boot
    const bootWd = createClientWatchdog("warm", 0);
    for (let t = 2; t < 60; t += 2) {
      expect(bootWd.step({ kind: "hitch", msg: "frame hitch 2000ms" }, t).state).toBe("running");
    }
    const bootFail = bootWd.step({ kind: "hitch", msg: "frame hitch 2000ms" }, 60);
    expect(bootFail.state).toBe("failed");
    expect(bootFail.reason).toContain("phase 'boot' timed out");

    // Stuck in join_sent (exact bug class from 2026-12-07: hitch every 2 s forever)
    const joinWd = createClientWatchdog("warm", 0);
    joinWd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 8);
    joinWd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 10);
    for (let t = 12; t < 70; t += 2) {
      const kind = t % 10 === 0 ? "alive" : t % 6 === 0 ? "heartbeat" : "hitch";
      expect(joinWd.step({ kind, msg: "MainMenu, standalone, no body" }, t).state).toBe("running");
    }
    const joinFail = joinWd.step({ kind: "hitch", msg: "frame hitch 2000ms" }, 70);
    expect(joinFail.state).toBe("failed");
    expect(joinFail.reason).toContain("phase 'join_sent' timed out");

    // Stuck in map_loading spamming busy every 5 s past 600 s wall-clock total from join_sent
    const loadWd = createClientWatchdog("warm", 0, { loadS: 600 });
    loadWd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 8);
    loadWd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 10);
    for (let t = 40; t <= 605; t += 5) {
      expect(loadWd.step({ kind: "busy", msg: `game thread busy for ${t - 30} s` }, t).state).toBe("running");
    }
    const loadFail = loadWd.step({ kind: "busy", msg: "game thread busy for 580 s" }, 610);
    expect(loadFail.state).toBe("failed");
    expect(loadFail.reason).toContain("phase 'map_loading' timed out after 600 s from join_sent");
  });

  test("fails immediately (<1 s) on bounce back to MainMenu or deterministic travel/map/auth errors", () => {
    const bounceWd = createClientWatchdog("warm", 0);
    bounceWd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 7);
    bounceWd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 10);
    const bounced = bounceWd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 11);
    expect(bounced.state).toBe("failed");
    expect(bounced.deterministic).toBe(true);
    expect(bounced.reason).toContain("bounced back to MainMenu");

    const cases: Array<{ kind: string; msg: string }> = [
      { kind: "travel_failure", msg: "PackageMissing: Failed to load package /Game/Mods/Ragnarok/Ragnarok" },
      { kind: "net_failure", msg: "PendingConnectionFailure: Your connection to the host has been lost." },
      { kind: "net_failure", msg: "ConnectionTimeout: UNetConnection::Tick timed out" },
      { kind: "bench", msg: "Missing map Ragnarok" },
      { kind: "bench", msg: "Invalid authentication token" },
      { kind: "bench", msg: "There is already a player with this account connected" },
      { kind: "bench", msg: "unknown step 'bogus'" },
    ];
    for (const ev of cases) {
      const wd = createClientWatchdog("run", 0);
      wd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 5);
      wd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 8);
      const res = wd.step(ev, 9);
      expect(res.state).toBe("failed");
      expect(res.deterministic).toBe(true);
    }
  });

  test("run mode allows long in_world scripts past 600 s while still catching silence and bounce-back", () => {
    const wd = createClientWatchdog("run", 0);
    wd.step({ kind: "bench", msg: "the game shows MainMenu, standalone, no body" }, 8);
    wd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 10);
    for (let t = 35; t <= 415; t += 5) {
      expect(wd.step({ kind: "busy", msg: `game thread busy for ${t - 25} s` }, t).phase).toBe("map_loading");
    }
    expect(wd.step({ kind: "bench", msg: "the game shows TheIsland, joined to a server, no body" }, 420).phase).toBe("in_world");
    // Healthy `wait 1800` script in_world keeps emitting alive/heartbeat well past 600 s.
    for (let t = 450; t <= 1200; t += 30) {
      expect(wd.step({ kind: "alive", msg: "TheIsland, joined to a server, in a body" }, t).state).toBe("running");
    }
    // 90 s of total silence in_world still triggers hang detection.
    expect(wd.tick(1290).state).toBe("failed");

    // ConnectionLost from server restart is immediate failure, but transient (retryable after >=30 s).
    const dropWd = createClientWatchdog("run", 0);
    dropWd.step({ kind: "join", msg: "open 127.0.0.1:7821" }, 10);
    const drop = dropWd.step({ kind: "net_failure", msg: "ConnectionLost: Your connection to the host has been lost." }, 500);
    expect(drop.state).toBe("failed");
    expect(drop.deterministic).toBe(false);
  });

  test("retry wrapper never retries PREFLIGHT_FAIL or deterministic failures", () => {
    expect(isNonRetryableClientFailure(2, "")).toBe(true);
    expect(isNonRetryableClientFailure(1, "PREFLIGHT_FAIL: map 'Ragnarok' is not installed")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: DETERMINISTIC_FAIL: bounced back to MainMenu")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: PendingConnectionFailure: lost")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: Invalid password")).toBe(true);
    expect(isNonRetryableClientFailure(1, "FAILED: Invalid authentication token")).toBe(true);

    // Never retry deterministic failure even if it ran > 30 s.
    expect(shouldRetryClientLaunch({ exitCode: 2, elapsedMs: 120_000, output: "PREFLIGHT_FAIL: map missing" })).toBe(false);
    expect(shouldRetryClientLaunch({ exitCode: 1, elapsedMs: 120_000, output: "DETERMINISTIC_FAIL: bounced back to MainMenu" })).toBe(false);
    // Never retry fast crash (<30 s).
    expect(shouldRetryClientLaunch({ exitCode: 1, elapsedMs: 5_000, output: "net_failure: ConnectionLost" })).toBe(false);
    // Transient ConnectionLost after server restart (>=30 s) is retryable.
    expect(shouldRetryClientLaunch({ exitCode: 1, elapsedMs: 180_000, output: "net_failure: ConnectionLost: host lost" })).toBe(true);
  });
});

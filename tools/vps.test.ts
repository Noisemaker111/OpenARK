// Offline tests for `bun tools/vps.ts`: what ship deploys, builds, stages and publishes, and the test runner's workspaces and summaries.
import { describe, expect, test } from "bun:test";
import {
  devWorkspace,
  formatTestSummary,
  formatTimings,
  isProgressLine,
  parsePromotePlan,
  payloadGitSha,
  planShip,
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

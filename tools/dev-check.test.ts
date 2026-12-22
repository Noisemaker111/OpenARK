import { describe, expect, test } from "bun:test";
import { buildBatchedRemoteScript, parseBatchedRemoteOutput, parsePorcelainStatus, planDevChecks } from "./dev-check.ts";

describe("dev-check multi-platform planner", () => {
  test("a control edit touching ark-render + livemods plans api, hygiene, Windows client AND Linux server in one batch", () => {
    const plan = planDevChecks([
      "ark-render/crates/ark-render/src/pings.rs",
      "ark-render/crates/livemods/src/weapons/live.rs",
    ]);
    expect(plan.runApi).toBe(true);
    expect(plan.runHygiene).toBe(true);
    expect(plan.runPerf).toBe(true);
    expect(plan.winCrates).toEqual([{ workspace: "ark-render", crates: ["ark-render"] }]);
    expect(plan.linuxChecks).toEqual([{ workspace: "ark-render", checkCrates: ["livemods"], testCrates: ["livemods"] }]);
    expect(plan.remoteTasks.map((t) => t.id)).toEqual(["win-client", "linux-server"]);
    expect(plan.remoteTasks[0]!.needsPdb).toBe(true);
    expect(plan.remoteTasks[0]!.shell).toContain("CARGO_BUILD_TARGET=x86_64-pc-windows-msvc");
    expect(plan.remoteTasks[0]!.shell).toContain("-p ark-render --all-targets");
    expect(plan.remoteTasks[1]!.shell).toContain("cargo test --manifest-path ark-render/Cargo.toml -p livemods --profile fast --lib");
  });

  test("an ark-ui edit checks both Linux ark-ui tests AND Windows ark-render compatibility", () => {
    const plan = planDevChecks(["ark-render/crates/ark-ui/src/day_badge.rs"]);
    expect(plan.runApi).toBe(true);
    expect(plan.winCrates).toEqual([{ workspace: "ark-render", crates: ["ark-render"] }]);
    expect(plan.linuxChecks[0]!.testCrates).toContain("ark-ui");
  });

  test("a shared ark-contracts edit fans out to ark-render, ark-loader, ark-patcher, and ark-panel", () => {
    const plan = planDevChecks(["helpers/ark-contracts/src/lib.rs"]);
    expect(plan.winCrates).toEqual([
      { workspace: "ark-render", crates: ["ark-loader", "ark-render"] },
      { workspace: "installer", crates: ["ark-patcher"] },
    ]);
    expect(plan.linuxChecks[0]!.checkCrates).toContain("ark-panel");
  });

  test("a TypeScript tool edit plans root tsc + its sibling test without remote Rust work", () => {
    const plan = planDevChecks(["tools/ship-artifacts.ts"]);
    expect(plan.remoteTasks).toHaveLength(0);
    expect(plan.tsRoots).toEqual(["root"]);
    expect(plan.bunTests).toContain("tools/ship-artifacts.test.ts");
  });

  test("a panel web edit targets panel-web tsc without unnecessary Rust builds", () => {
    const plan = planDevChecks(["ark-render/crates/panel/web/src/App.tsx"]);
    expect(plan.tsRoots).toEqual(["panel-web"]);
    expect(plan.remoteTasks).toHaveLength(0);
  });

  test("parsePorcelainStatus preserves leading status space so unstaged ` M ark-render/...` is never truncated", () => {
    const status = [
      " M ark-render/crates/ark-render/src/pings.rs",
      "MM ark-render/crates/livemods/src/lib.rs",
      "?? ark-render/crates/livemods/src/ping_cooldown.rs",
      "R  tools/old.ts -> tools/new.ts",
    ].join("\n");
    expect(parsePorcelainStatus(status)).toEqual([
      "ark-render/crates/ark-render/src/pings.rs",
      "ark-render/crates/livemods/src/lib.rs",
      "ark-render/crates/livemods/src/ping_cooldown.rs",
      "tools/new.ts",
    ]);
  });

  test("batched remote script runs tasks in parallel and parses delimited sections cleanly", () => {
    const plan = planDevChecks([
      "ark-render/crates/ark-render/src/pings.rs",
      "ark-render/crates/livemods/src/auto_engrams/live.rs",
    ]);
    const script = buildBatchedRemoteScript(plan.remoteTasks);
    expect(script).toContain("PID_win_client=$!");
    expect(script).toContain("PID_linux_server=$!");
    expect(script).toContain('<<<DEVCHECK:START:win-client:$EC>>>');

    const sample = [
      "noise before",
      "<<<DEVCHECK:START:win-client:101>>>",
      "error: unused import `foo`",
      "<<<DEVCHECK:END:win-client>>>",
      "<<<DEVCHECK:START:linux-server:0>>>",
      "test result: ok. 12 passed; 0 failed",
      "<<<DEVCHECK:END:linux-server>>>",
    ].join("\n");
    const parsed = parseBatchedRemoteOutput(sample);
    expect(parsed).toEqual([
      { id: "win-client", exitCode: 101, output: "error: unused import `foo`\n" },
      { id: "linux-server", exitCode: 0, output: "test result: ok. 12 passed; 0 failed\n" },
    ]);
  });
});

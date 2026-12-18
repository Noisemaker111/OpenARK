import { describe, expect, test } from "bun:test";
import {
  DEFAULT_PLAY_FPS,
  DEFAULT_RECONNECT_TIMEOUT_S,
  PlayStepError,
  deltaCm,
  executePlaySteps,
  formatPlayJson,
  formatPlayTable,
  formatPos,
  parseEvents,
  parseGameState,
  parsePlayArgs,
  parsePlayStep,
  parsePlaySteps,
  type OpenArkRunner,
} from "./rig-play.ts";

const st = (phase: string, pos: [number, number, number] | null, extra: Record<string, unknown> = {}) =>
  JSON.stringify({
    ok: true,
    state: {
      phase, map: "TheIsland", server: "77.216.152.253:27015", location: pos, fps: 60,
      player: { level: 5, xp: 0, unspent_points: 0, engram_points: 0, stats: [["health", 100], ["food", 80]] },
      ...extra,
    },
  });

describe("step parsing", () => {
  test("every step kind parses, with documented defaults", () => {
    expect(parsePlayStep("join:77.216.152.253:27015")).toEqual({ kind: "join", target: "77.216.152.253:27015" });
    expect(parsePlayStep("spawn")).toEqual({ kind: "spawn" });
    expect(parsePlayStep("walk:2")).toEqual({ kind: "walk", seconds: 2, direction: "forward" });
    expect(parsePlayStep("walk:2.5:left")).toEqual({ kind: "walk", seconds: 2.5, direction: "left" });
    expect(parsePlayStep("look:90")).toEqual({ kind: "look", yaw: 90, pitch: null });
    expect(parsePlayStep("look:90:-10")).toEqual({ kind: "look", yaw: 90, pitch: -10 });
    expect(parsePlayStep("say:hello: there")).toEqual({ kind: "say", text: "hello: there" });
    expect(parsePlayStep("console:stat fps")).toEqual({ kind: "console", command: "stat fps" });
    expect(parsePlayStep("pos")).toEqual({ kind: "pos" });
    expect(parsePlayStep("state")).toEqual({ kind: "state" });
    expect(parsePlayStep("shot:C:\\shots\\a.png")).toEqual({ kind: "shot", path: "C:\\shots\\a.png" });
    expect(parsePlayStep("wait-reconnect")).toEqual({ kind: "wait-reconnect", timeoutS: DEFAULT_RECONNECT_TIMEOUT_S });
    expect(parsePlayStep("wait-reconnect:45")).toEqual({ kind: "wait-reconnect", timeoutS: 45 });
  });

  test("malformed steps fail with the step named", () => {
    for (const bad of ["join:noport", "join:host:99999", "walk:abc", "walk:0", "walk:2:sideways", "walk:", "look:", "look:abc", "say:", "console:", "shot:", "spawn:x", "pos:x", "wait-reconnect:0", "wait-reconnect:-5", "dance:2"]) {
      expect(() => parsePlayStep(bad), bad).toThrow();
    }
    expect(() => parsePlaySteps([])).toThrow(/at least one step/);
    expect(() => parsePlaySteps(["walk:2", "bogus"])).toThrow(/step 2 'bogus'/);
  });

  test("CLI flags: defaults, --flag=value, flags after steps, -- separator", () => {
    const cli = parsePlayArgs(["join:77.216.152.253:27015", "walk:2", "shot:test.png"]);
    expect(cli.fps).toBe(DEFAULT_PLAY_FPS);
    expect(cli.dryRun).toBe(false);
    expect(cli.json).toBe(false);
    expect(cli.steps.map((s) => s.kind)).toEqual(["join", "walk", "shot"]);

    const full = parsePlayArgs(["--slot=rig-2", "--owner", "me", "--fps", "120", "--password=pw", "--dry-run", "--json", "pos"]);
    expect(full).toMatchObject({ slot: "rig-2", owner: "me", fps: 120, password: "pw", dryRun: true, json: true });

    expect(() => parsePlayArgs(["--slot", "rig-9", "pos"])).toThrow(/--slot/);
    expect(() => parsePlayArgs(["--fps", "0", "pos"])).toThrow(/--fps/);
    expect(() => parsePlayArgs(["--bogus", "pos"])).toThrow(/unknown play flag/);
    expect(parsePlayArgs(["--", "say:--not-a-flag"]).steps).toEqual([{ kind: "say", text: "--not-a-flag" }]);
  });
});

describe("state parsing and math", () => {
  test("wrapped AgentResponse and bare GameState both read pos/fps/level/health", () => {
    const v = parseGameState(st("in_world", [1, 2, 3]));
    expect(v).toMatchObject({ phase: "in_world", map: "TheIsland", pos: [1, 2, 3], fps: 60, level: 5, health: 100 });
    expect(parseGameState(JSON.stringify({ phase: "main_menu", map: "MainMenu", fps: 30 })).pos).toBeNull();
    expect(() => parseGameState("not json")).toThrow(/did not answer JSON/);
  });

  test("delta_cm is the exact 3D hypot and pos prints exactly", () => {
    expect(deltaCm([0, 0, 0], [300, 400, 0])).toBe(500);
    expect(deltaCm([100, 500, 300], [400, 500, 700])).toBe(500);
    expect(deltaCm(null, [0, 0, 0])).toBeNull();
    expect(formatPos([1, 2.5, 3])).toBe("[1, 2.5, 3]");
    expect(formatPos(null)).toBe("(no position)");
  });

  test("streamed event lines and a single events object both parse", () => {
    expect(parseEvents('{"kind":"screen","value":"loading"}\n{"kind":"screen","value":"in_world"}\nnoise')).toEqual([
      { kind: "screen", value: "loading" }, { kind: "screen", value: "in_world" },
    ]);
    expect(parseEvents(JSON.stringify({ events: [{ kind: "disconnected" }], matched: null, stopped: "timeout" }))).toEqual([{ kind: "disconnected" }]);
  });
});

function scriptedRunner(states: string[], clock: { t: number }, calls: string[][], failOn?: (args: string[]) => boolean): OpenArkRunner {
  let si = 0;
  return (args) => {
    calls.push([...args]);
    if (failOn?.(args)) throw new Error(`boom stderr for ${args.join(" ")}`);
    if (args[0] === "game" && args[1] === "state") return states[Math.min(si++, states.length - 1)]!;
    if (args[1] === "move") clock.t += Number(args[args.indexOf("--ms") + 1] ?? 0);
    else if (args[1] === "events") {
      clock.t += 3600;
      return [
        JSON.stringify({ kind: "screen", value: "loading" }),
        JSON.stringify({ kind: "disconnected" }),
        JSON.stringify({ kind: "screen", value: "in_world" }),
      ].join("\n");
    } else if (args[1] === "join") clock.t += 5000;
    else clock.t += 100;
    return "ok";
  };
}

describe("execution against a mock runner", () => {
  test("join -> walk -> say -> shot -> wait-reconnect -> shot, with auto-spawn and exact delta", async () => {
    const world = st("in_world", [100, 200, 300]);
    const afterWalk = st("in_world", [100, 500, 300]);
    const states = [
      st("main_menu", null),                        // join probe
      st("character_creation", [0, 0, 0]),          // after join --wait
      world,                                        // after spawn + wait world
      world,                                        // final join state
      world,                                        // walk before
      afterWalk,                                    // walk after
      afterWalk,                                    // wait-reconnect before
      st("in_world", [400, 500, 700], { server: "77.216.152.253:27016" }), // reconnected elsewhere
    ];
    const clock = { t: 0 };
    const calls: string[][] = [];
    const report = await executePlaySteps(
      parsePlaySteps(["join:77.216.152.253:27015", "walk:2", "say:hello world", "shot:test.png", "wait-reconnect:30", "shot:after.png"]),
      { runner: scriptedRunner(states, clock, calls), now: () => clock.t, password: "secretpw" },
    );

    const flat = calls.map((c) => c.join(" "));
    expect(flat).toContain("game wait menu --timeout 120");
    expect(flat.some((c) => c.startsWith("game join 77.216.152.253:27015") && c.endsWith("--wait"))).toBe(true);
    expect(flat).toContain("game spawn");
    expect(flat).toContain("game wait world --timeout 120");
    expect(flat).toContain("game console t.MaxFPS 60");
    expect(flat).toContain("game move --forward 1 --ms 2000");
    expect(flat).toContain("game console say hello world");
    expect(flat).toContain("game screenshot test.png");
    expect(flat.some((c) => c.startsWith("game events --follow --until screen:in_world --timeout 30"))).toBe(true);

    const [join, walk, , , reconnect] = report.steps as typeof report.steps;
    expect(join!.data).toMatchObject({ pos: [100, 200, 300], fps: 60, level: 5, health: 100, map: "TheIsland", phase: "in_world" });
    expect(join!.data!.join_s).toBeGreaterThan(0);
    expect(walk!.data).toMatchObject({ pos: [100, 500, 300], moved_cm: 300 });
    expect(reconnect!.data).toMatchObject({ pos_before: [100, 500, 300], pos_after: [400, 500, 700], delta_cm: 500, reconnect_s: 3.6 });
    expect(report.ok).toBe(true);
    expect(report.steps).toHaveLength(6);
    // The password reaches the runner but never a printed command.
    expect(calls.some((c) => c.includes("secretpw"))).toBe(true);
    expect(JSON.stringify(report)).not.toContain("secretpw");
    expect(JSON.stringify(report)).toContain("***");

    const table = formatPlayTable(report);
    expect(table).toContain("delta 500 cm");
    expect(table.split("\n")).toHaveLength(7);
    const json = JSON.parse(formatPlayJson(report)) as typeof report;
    expect(json.steps[4]!.data).toMatchObject({ delta_cm: 500, reconnect_s: 3.6 });
  });

  test("a disconnect back to the menu is a failed join", async () => {
    const clock = { t: 0 };
    const calls: string[][] = [];
    await expect(executePlaySteps(parsePlaySteps(["join:127.0.0.1:27091", "walk:1"]), {
      runner: scriptedRunner([st("main_menu", [0, 0, 0])], clock, calls),
      now: () => clock.t, fps: 60,
    })).rejects.toThrow(/join ended in main_menu/);
    expect(calls.some(c => c.includes("move"))).toBe(false);
  });

  test("already in-world join skips wait menu; look/console/pos run their exact commands", async () => {
    const clock = { t: 0 };
    const calls: string[][] = [];
    const states = [st("in_world", [1, 2, 3])];
    const report = await executePlaySteps(
      parsePlaySteps(["join:10.0.0.1:27015", "look:90:-10", "console:stat fps", "pos"]),
      { runner: scriptedRunner(states, clock, calls), now: () => clock.t, fps: 120 },
    );
    const flat = calls.map((c) => c.join(" "));
    expect(flat.some((c) => c.includes("wait menu"))).toBe(false);
    expect(flat).toContain("game console t.MaxFPS 120");
    expect(flat).toContain("game look --yaw 90 --pitch -10");
    expect(flat).toContain("game console stat fps");
    expect(report.steps[3]!.data).toMatchObject({ pos: [1, 2, 3], fps: 60, level: 5, health: 100, phase: "in_world" });
    expect(report.steps[3]!.detail).toContain("[1, 2, 3]");
  });

  test("fail-fast: first failing step stops the run with index, command and stderr", async () => {
    const clock = { t: 0 };
    const calls: string[][] = [];
    const runner = scriptedRunner([st("in_world", [0, 0, 0])], clock, calls, (a) => a[2] === "say nope");
    let err: unknown;
    try {
      await executePlaySteps(parsePlaySteps(["walk:1", "say:nope", "shot:never.png"]), { runner, now: () => clock.t });
    } catch (e) { err = e; }
    expect(err).toBeInstanceOf(PlayStepError);
    const pe = err as PlayStepError;
    expect(pe.index).toBe(2);
    expect(pe.step).toBe("say:nope");
    expect(pe.command).toBe("game console say nope");
    expect(pe.message).toContain("boom stderr");
    expect(pe.results).toHaveLength(2);
    expect(pe.results[1]!.ok).toBe(false);
    expect(calls.map((c) => c.join(" ")).some((c) => c.includes("never.png"))).toBe(false);
  });

  test("wait-reconnect fails cleanly when the client lands on main_menu", async () => {
    const clock = { t: 0 };
    const calls: string[][] = [];
    let stateN = 0;
    const runner: OpenArkRunner = (args) => {
      calls.push([...args]);
      if (args[1] === "state") return stateN++ === 0 ? st("in_world", [0, 0, 0]) : st("main_menu", null);
      if (args[1] === "events") return JSON.stringify({ kind: "screen", value: "main_menu" });
      return "ok";
    };
    await expect(executePlaySteps(parsePlaySteps(["wait-reconnect:10"]), { runner, now: () => clock.t }))
      .rejects.toThrow(/dropped to main_menu without reconnecting/);
  });

  test("--dry-run prints resolved commands with zero runner calls", async () => {
    let ran = 0;
    const runner: OpenArkRunner = () => { ran++; throw new Error("dry-run must not run anything"); };
    const report = await executePlaySteps(
      parsePlaySteps(["join:77.216.152.253:27015", "walk:2", "shot:test.png", "wait-reconnect"]),
      { runner, dryRun: true, password: "secretpw", now: () => 0 },
    );
    expect(ran).toBe(0);
    expect(report.dryRun).toBe(true);
    const flat = report.steps.flatMap((s) => s.commands.map((c) => c.join(" ")));
    expect(flat).toContain("game join 77.216.152.253:27015 --password *** --wait");
    expect(flat).toContain("game move --forward 1 --ms 2000");
    expect(flat).toContain("game screenshot test.png");
    expect(flat.some((c) => c.startsWith("game events --follow --until screen:in_world --timeout 90"))).toBe(true);
    expect(JSON.stringify(report)).not.toContain("secretpw");
  });
});

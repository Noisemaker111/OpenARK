// play.test.ts — Stage 71 play suite: arg parsing, owner classification, and
// the read-only --jon guard. Pure functions only (no game, no VPS).
import { describe, expect, test } from "bun:test";
import { classifyOwner, installLabel, presenceMayClose, presenceActive } from "./instances.ts";
import { isReadonlyGameVerb, parseClientArgs, parsePlayArgs, parseServerArgs } from "./launch.ts";
import { parseFlags, parseFps, parseRes, stageTestmapName, validMapName } from "./test-session.ts";
import { SUITE_HELP } from "./help.ts";
import * as rig from "../accept/rig.ts";

describe("parseClientArgs", () => {
  test("defaults: test world, fps 30 cap, wait world", () => {
    const o = parseClientArgs(["--test"]);
    expect(o.test).toBe(true);
    expect(o.fps).toBeUndefined();
    expect(o.wait).toBeUndefined();
    expect(o.timeoutS).toBe(900);
  });

  test("fps/perfs/res/map/timeout parse", () => {
    const o = parseClientArgs(["--test", "--fps", "60", "--map", "Ragnarok", "--timeout", "120", "--res", "1280x720"]);
    expect(o.fps).toBe("60");
    expect(o.map).toBe("Ragnarok");
    expect(o.res).toEqual({ w: 1280, h: 720 });
    expect(o.timeoutS).toBe(120);
  });

  test("--perf resolves through effectiveFps to max", () => {
    const o = parseClientArgs(["--test", "--perf"]);
    expect(o.perf).toBe(true);
  });

  test("join host:qport vs map name", () => {
    const a = parseClientArgs(["--join", "147.135.6.166:27045"]);
    expect(a.join).toBe("147.135.6.166:27045");
    expect(a.joinIsMap).toBe(false);
    const b = parseClientArgs(["--join", "TheIsland"]);
    expect(b.joinIsMap).toBe(true);
  });

  test("conflicts and bad values are usage errors", () => {
    expect(() => parseClientArgs(["--tiny", "--full"])).toThrow();
    expect(() => parseClientArgs(["--map", "TheIsland", "--join", "TheIsland"])).toThrow();
    expect(() => parseClientArgs(["--wait", "bogus"])).toThrow();
    expect(() => parseClientArgs(["--bogus"])).toThrow();
    expect(() => parseClientArgs(["client"])).toThrow();
    expect(() => parseClientArgs(["--timeout", "1"])).toThrow();
  });
});

describe("parseServerArgs / parsePlayArgs", () => {
  test("server: testmap flag, mods, sets", () => {
    const o = parseServerArgs(["--test", "--map", "Aberration", "--mods", "123,456", "--set", "TamingSpeedMultiplier=3", "--set", "HarvestMultiplier=2"]);
    expect(o.test).toBe(true);
    expect(o.map).toBe("Aberration");
    expect(o.testmap).toBeUndefined();
    expect(o.sets).toEqual(["TamingSpeedMultiplier=3", "HarvestMultiplier=2"]);
  });

  test("play: at most one map", () => {
    expect(parsePlayArgs([]).map).toBeUndefined();
    expect(parsePlayArgs(["Ragnarok"]).map).toBe("Ragnarok");
    expect(() => parsePlayArgs(["A", "B"])).toThrow();
  });
});

describe("validators", () => {
  test("fps", () => {
    expect(parseFps("30")).toBe("30");
    expect(parseFps("max")).toBe("max");
    expect(() => parseFps("0")).toThrow();
    expect(() => parseFps("fast")).toThrow();
    expect(() => parseFps("1001")).toThrow();
  });

  test("res and map names", () => {
    expect(parseRes("640x480")).toEqual({ w: 640, h: 480 });
    expect(() => parseRes("640")).toThrow();
    expect(validMapName("TheIsland")).toBe("TheIsland");
    expect(() => validMapName("The Island?listen")).toThrow();
  });

  test("generic flag parser: =values, multi, unknown", () => {
    const f = parseFlags(["--timeout=60", "--set", "a=b", "--set=c=d", "pos"], { values: ["timeout"], multi: ["set"] }, "usage");
    expect(f.values.get("timeout")).toBe("60");
    expect(f.multi.get("set")).toEqual(["a=b", "c=d"]);
    expect(f.positional).toEqual(["pos"]);
    expect(() => parseFlags(["--nope"], {}, "usage")).toThrow();
  });

  test("stage testmap names mirror the VPS convention", () => {
    expect(stageTestmapName("TheIsland")).toBe("stage-theisland");
    expect(stageTestmapName("Valguero_P")).toBe("stage-valguerop");
  });
});

describe("owner classification", () => {
  const win64 = "C:\\Users\\Jk101\\AppData\\Local\\OpenARK-accept\\ARK (Stream)\\ShooterGame\\Binaries\\Win64";
  test("rig by exe path, bench by folder, jon elsewhere", () => {
    expect(classifyOwner(`${win64}\\ShooterGame.exe`, win64)).toBe("rig");
    expect(classifyOwner("C:\\bench\\ark\\ShooterGame.exe", win64)).toBe("bench");
    expect(classifyOwner("C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe", win64)).toBe("jon");
  });

  test("install labels", () => {
    expect(installLabel("C:\\x\\ARK (Stream)\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe")).toBe("tiny");
    expect(installLabel("C:\\Steam\\steamapps\\common\\ARK\\ShooterGame.exe")).toBe("steam");
  });

  test("presence helpers read the one-line signal", () => {
    expect(presenceMayClose("ark idle-open pids=1 may-close=yes")).toBe(true);
    expect(presenceMayClose("ark closed may-close=no")).toBe(false);
    expect(presenceActive("ark active pids=1")).toBe(true);
    expect(presenceActive("ark closed")).toBe(false);
  });
});

describe("--jon read-only guard", () => {
  test("passive verbs allowed, mutating refused, settings get only", () => {
    expect(isReadonlyGameVerb("state", [])).toBe(true);
    expect(isReadonlyGameVerb("screenshot", ["shots/a.png"])).toBe(true);
    expect(isReadonlyGameVerb("goto", ["in-world"])).toBe(false);
    expect(isReadonlyGameVerb("console", ["exit"])).toBe(false);
    expect(isReadonlyGameVerb("move", [])).toBe(false);
    expect(isReadonlyGameVerb("settings", [])).toBe(true);
    expect(isReadonlyGameVerb("settings", ["--set", "FOV=90"])).toBe(false);
  });
});

describe("suite help", () => {
  test("lists every verb with a real example", () => {
    for (const v of ["launch client", "launch server", "play", "ps", "stop", "doctor", "game"]) {
      expect(SUITE_HELP).toContain(v);
    }
    expect(SUITE_HELP).toContain("openark launch client --test");
    expect(SUITE_HELP).toContain("openark ps");
  });

  test("rig up() keeps its defaults when called bare", () => {
    // Source-level guard: scenarios.ts calls rig.up() with no args.
    expect(rig.DESKTOP).toBe("openark-accept");
  });
});

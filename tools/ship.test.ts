import { describe, expect, test } from "bun:test";
import { askedBuild, programsSent, usersSee } from "./ship.ts";
import { COMPILED } from "./server-build.ts";

describe("ship", () => {
  test("names one build, or only looks", () => {
    expect(askedBuild(["--dry-run"])).toBeNull();
    expect(askedBuild([])).toBe("newest");
    expect(askedBuild(["v0.1.30"])).toBe("v0.1.30");
    expect(askedBuild(["--every-merge"])).toBe("latest");
    expect(() => askedBuild(["--app"])).toThrow("--app is no build");
  });

  test("shows every program it sends, and one a build left out", () => {
    const all = Object.fromEntries(Object.keys(COMPILED).map((n) => [n, "a"]));
    expect(programsSent(all, null)).toContain("ark-restore  sent");
    const { "ark-restore": _, ...before } = all;
    expect(programsSent({ ...all, ark: "b" }, before)).toEqual(expect.arrayContaining(["ark-restore  new", "ark  changed", "arkswarm  same as now"]));
    expect(programsSent(before, all)).toContain("ark-restore  MISSING from this build");
  });

  test("tells what players would notice from the merges themselves", () => {
    expect(usersSee(["A fix (#1)\n\nUsers see: eggs hatch at 120x, and\nthe page says so.\n\nTests: 3", "Docs (#2)\n", ""])).toEqual(["eggs hatch at 120x, and the page says so."]);
  });
});

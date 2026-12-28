import { describe, expect, test } from "bun:test";
import { askedBuild, usersSee } from "./ship.ts";

describe("ship", () => {
  test("names one build, or only looks", () => {
    expect(askedBuild(["--dry-run"])).toBeNull();
    expect(askedBuild([])).toBe("newest");
    expect(askedBuild(["v0.1.30"])).toBe("v0.1.30");
    expect(askedBuild(["--every-merge"])).toBe("latest");
    expect(() => askedBuild(["--app"])).toThrow("--app is no build");
  });

  test("tells what players would notice from the merges themselves", () => {
    expect(usersSee(["A fix (#1)\n\nUsers see: eggs hatch at 120x, and\nthe page says so.\n\nTests: 3", "Docs (#2)\n", ""])).toEqual(["eggs hatch at 120x, and the page says so."]);
  });
});

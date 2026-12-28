import { describe, expect, test } from "bun:test";
import { COMPILED } from "./server-build.ts";
import { askedBuild, type Change, planText, programsSent, toldBy, untriedIn } from "./ship.ts";
import type { Lane } from "./ship-inputs.ts";

describe("ship", () => {
  test("releases main or one build, or only looks", () => {
    expect(askedBuild(["--dry-run"])).toBeNull();
    expect(askedBuild([])).toBe("newest");
    expect(askedBuild(["back"])).toBe("back");
    expect(askedBuild(["v0.1.30"])).toBe("v0.1.30");
    for (const bad of [["--app"], ["--every-merge"], ["latest"], ["v0.1.30", "--dry-run"]]) expect(() => askedBuild(bad)).toThrow("is no release");
  });

  test("shows every program it sends, and one a build left out", () => {
    const all = Object.fromEntries([...Object.keys(COMPILED), "OpenARK.exe"].map((n) => [n, "a"]));
    expect(programsSent(all, null)).toEqual(expect.arrayContaining(["ark-restore  sent", "OpenARK.exe  sent"]));
    const { "ark-restore": _, ...before } = all;
    expect(programsSent({ ...all, ark: "b" }, before)).toEqual(expect.arrayContaining(["ark-restore  new", "ark  changed", "arkswarm  same as now"]));
    expect(programsSent(before, all)).toContain("ark-restore  MISSING from this build");
  });

  const lanes: Record<Lane, string[]> = { app: ["ui"], mods: ["mods"], server: ["lib"], client: ["game"], panel: ["web"] };
  const change = (title: string, file: string, body = ""): Change => ({ title, body, files: [file] });

  test("tells Jon what players would get, and what nobody tried in the real game", () => {
    const text = planText(
      toldBy(
        [
          change("Hatch fix (#1)", "lib/a.rs", "Why.\n\nUsers see: eggs hatch at 120x, and\nthe page says so.\n\nNot run on a real game: no box has one."),
          change("Books (#2)", "mods/b.uasset", "**Never tried in the real game:** all of it."),
          change("Docs (#3)", "docs/x.md", "Never tried in the real game: words."),
          change("A window (#4)", "ui/main.blood"),
          change("name a constant", "ui/main.blood"),
          change("Map (#5)", "game/map.rs", "Users see: a paper map.\nUsers see: grey caves.\n\nNever tried in the real game: the map."),
          change("Release plumbing (#6)", "lib/b.rs", "Users see: nothing until a release."),
        ],
        lanes,
      ),
      "v0.1.20",
    );
    expect(text).toBe(
      [
        "PLAYERS WOULD GET",
        "The OpenARK app:",
        "  - A new app altogether takes the place of v0.1.20; the old one offers it as its update.",
        "  - A window",
        "  - and 1 smaller steps",
        "Mods:",
        "  - Books",
        "On the server:",
        "  - eggs hatch at 120x, and the page says so.",
        "In ARK on players' PCs:",
        "  - a paper map.",
        "  - grey caves.",
        "",
        "NEVER TRIED IN THE REAL GAME",
        "  - Hatch fix: Not run on a real game: no box has one.",
        "  - Books: Never tried in the real game: all of it.",
        "  - Map: Never tried in the real game: the map.",
        "  These do not say, so take them as never tried:",
        "  - A window",
      ].join("\n"),
    );
    expect(planText([])).toContain("nothing they do not have");
  });

  test("takes only what is about the real game, from where it says so", () => {
    expect(untriedIn("Tests: panel 20/20. Not run on a real game: this box has none.")).toBe("Not run on a real game: this box has none.");
    expect(untriedIn("- Not seen in the real game.")).toBe("- Not seen in the real game.");
    expect(untriedIn("The full score was not run here.")).toBeNull();
  });
});

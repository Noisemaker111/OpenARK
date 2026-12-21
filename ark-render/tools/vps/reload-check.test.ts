import { describe, expect, test } from "bun:test";
import { parseReloadCheckArgs, reloadCheckCommand } from "./reload-check.ts";

describe("vps reload-check", () => {
  test("forwards ark reload-check flags and adds the built libraries", () => {
    const a = parseReloadCheckArgs(["reloadchk", "--bots", "3", "--budget-ms", "120"]);
    expect(a).toEqual({ testmap: "reloadchk", toolsOnly: false, forward: ["--bots", "3", "--budget-ms", "120"] });
    expect(reloadCheckCommand("/w/ark", a, { arkfix: "/l/libarkfix.so", livemods: "/l/liblivemods.so" })).toBe(
      "'/w/ark' 'reload-check' 'reloadchk' '--arkfix' '/l/libarkfix.so' '--livemods' '/l/liblivemods.so' '--bots' '3' '--budget-ms' '120' 2>&1",
    );
  });

  test("--tools-only reloads what the testmap runs; a testmap name is required", () => {
    const a = parseReloadCheckArgs(["reloadchk", "--tools-only"]);
    expect(reloadCheckCommand("/w/ark", a)).toBe("'/w/ark' 'reload-check' 'reloadchk' 2>&1");
    expect(() => parseReloadCheckArgs([])).toThrow("usage");
    expect(() => parseReloadCheckArgs(["x", "--tools-only", "--libs", "/d"])).toThrow("exclusive");
  });
});

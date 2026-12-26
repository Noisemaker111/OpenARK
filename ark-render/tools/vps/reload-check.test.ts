import { describe, expect, test } from "bun:test";
import { parseReloadCheckArgs, reloadCheckCommand } from "./reload-check.ts";

describe("vps reload-check", () => {

  test("--tools-only reloads what the testmap runs; a testmap name is required", () => {
    const a = parseReloadCheckArgs(["reloadchk", "--tools-only"]);
    expect(reloadCheckCommand("/w/ark", a)).toBe("'/w/ark' 'reload-check' 'reloadchk' 2>&1");
    expect(() => parseReloadCheckArgs([])).toThrow("usage");
    expect(() => parseReloadCheckArgs(["x", "--tools-only", "--libs", "/d"])).toThrow("exclusive");
  });
});

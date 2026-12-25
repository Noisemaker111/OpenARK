import { describe, expect, test } from "bun:test";
import { evaluateJoin, parseTestResults } from "./installer-join.ts";
import { offeredAtLeast, tagVersion } from "./update-button.ts";

describe("installer-join evidence", () => {
  const patch = { "d3d11.dll": 346112, "ark-payload/payload-v999000000.dll": 8518656 };
  const base = {
    before: { game_dir_valid: true, perf_installed: false, tiny: { installed: false } },
    joinOut: { install: "full", no_launch: true, pid: 0 },
    launchOut: { install: "full", no_launch: true, pid: 0 },
    after: {
      perf_installed: true,
      ready_to_join: true,
      payload_versions: { bundled: 999000000, full: 999000000 },
      tiny: { installed: false },
      integrity_warnings: [],
    },
    patch,
  };

  test("a plain Steam game patched in place passes", () => {
    const v = evaluateJoin(base);
    expect(v.ok).toBe(true);
    expect(v.lines.join("\n")).toContain("chose full Steam install");
    expect(v.lines.join("\n")).toContain("tiny_installed=false");
  });

  test("choosing Tiny for a Steam owner fails loudly", () => {
    const v = evaluateJoin({ ...base, joinOut: { install: "tiny", no_launch: true } });
    expect(v.ok).toBe(false);
    expect(v.problems.join("\n")).toContain("join --no-launch: install=tiny");
  });

  test("a scratch that already had the patch is not the friend scenario", () => {
    const v = evaluateJoin({ ...base, before: { game_dir_valid: true, perf_installed: true, tiny: { installed: false } } });
    expect(v.ok).toBe(false);
    expect(v.problems.join("\n")).toContain("was not plain/unpatched");
  });

  test("missing patch files and a stale payload fail", () => {
    const v = evaluateJoin({ ...base, patch: { "d3d11.dll": null }, after: { ...base.after, ready_to_join: false, payload_versions: { bundled: 999000000, full: 999000000 } } });
    expect(v.ok).toBe(false);
    expect(v.problems.join("\n")).toContain("d3d11.dll missing");
  });

  test("cargo test result lines sum", () => {
    expect(parseTestResults("test result: ok. 231 passed; 0 failed; 3 ignored\ntest result: FAILED. 1 passed; 2 failed; 0 ignored\n")).toEqual({ passed: 232, failed: 2, ignored: 3 });
    expect(parseTestResults("no tests here")).toEqual({ passed: 0, failed: 0, ignored: 0 });
  });

});

describe("update-button", () => {
  test("tags compare by version, prefixes aside", () => {
    expect(tagVersion("payload-v0.1.19")).toBe("v0.1.19");
    expect(offeredAtLeast("v0.1.19", "v0.1.19")).toBe(true);
    expect(offeredAtLeast("payload-v0.2.0", "v0.1.19")).toBe(true);
    expect(offeredAtLeast("v0.1.18", "v0.1.19")).toBe(false);
    expect(offeredAtLeast("nightly", "v0.1.19")).toBe(false);
  });

});

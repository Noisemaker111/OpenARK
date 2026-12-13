// release-version.test.ts — vectors must match helpers/ark-contracts/src/release.rs tests
// (version_code_label_decode_agree_with_ts_mirror) exactly; that is the Rust/TS agreement check.
import { describe, expect, test } from "bun:test";
import { versionCode, versionDecode, versionLabel } from "./release-version.ts";

describe("one version across OpenARK (Rust mirror vectors)", () => {
  test("encode vX.Y.Z -> X*1e6 + Y*1e3 + Z", () => {
    expect(versionCode("v0.1.1")).toBe(1001);
    expect(versionCode("v0.1.0")).toBe(1000);
    expect(versionCode("v1.0.0")).toBe(1_000_000);
    expect(versionCode("1.2.3")).toBe(1_002_003);
    expect(versionCode(" v1.2.3 ")).toBe(1_002_003);
  });

  test("label/decode are the inverse; legacy 17 sorts below v0.1.1", () => {
    expect(versionLabel(1001)).toBe("v0.1.1");
    expect(versionLabel(1_002_003)).toBe("v1.2.3");
    expect(versionDecode(1_002_003)).toEqual({ major: 1, minor: 2, patch: 3 });
    expect(versionLabel(17)).toBe("v0.0.17");
    expect(versionCode("v0.1.1")).toBeGreaterThan(17);
  });

  test("rejects bare integers and out-of-range components", () => {
    for (const bad of ["1001", "v1.2", "v0.1000.0", "v0.1.1000", "v1.2.3-beta", ""]) {
      expect(() => versionCode(bad)).toThrow(/vX\.Y\.Z|< 1000/);
    }
    expect(() => versionLabel(-1)).toThrow(/non-negative/);
    expect(() => versionLabel(1.5)).toThrow(/non-negative/);
  });
});

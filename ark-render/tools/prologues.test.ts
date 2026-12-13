// Offline tests for `tools/prologues.ts`: every payload prologue pairs with its symbol, and planted bad cases fail.
import { describe, expect, test } from "bun:test";
import { join } from "node:path";
import { arkDir, scanPayload, scanPrologues, toTsv } from "./prologues.ts";

const scan = (text: string, more: { path: string; text: string }[] = []) => scanPrologues([{ path: "src/a.rs", text }, ...more]);

describe("prologue scanner", () => {
  test("every *PROLOGUE* const in the payload source pairs with a symbol", () => {
    const { prologues, errors } = scanPayload();
    expect(errors).toEqual([]);
    // 87 until Dec 13 2026, when the 9 vis_oracle unseen-skip hooks were removed.
    expect(prologues.length).toBeGreaterThanOrEqual(78);
    const panel = prologues.find((p) => p.name === "GET_MOD_DOWNLOAD_STATUS_PROLOGUE");
    expect(panel?.sym).toBe("?GetModDownloadStatus@SShooterLoadingScreen@@QEBA?AVFText@@XZ");
    // `sub rsp, 88h` is the imm32 form in the shipping exe (48 81 ec 88 00 00 00), not 48 83.
    expect(panel?.bytes.slice(10)).toEqual([0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00]);
    expect(prologues.find((p) => p.name === "PROLOGUE_FRUSTUM_CULL")?.offset).toBe(0xe0);
  });

  test("pairs PROLOGUE_X, X_PROLOGUE and bare PROLOGUE by name, [u8; N] types and comments inside arrays", () => {
    const { prologues, errors } = scan(
      [
        'const SYM: &str = "?A@@";',
        "const PROLOGUE: [u8; 2] = [0x40, 0x53];",
        'pub const SYM_B: &str =\n    "?B@@";',
        "pub const PROLOGUE_B: &[u8] = &[\n    0x48, // mov\n    0x89,\n];",
        "fn f() {\n        const C_PROLOGUE: [u8; 1] = [0xc3];\n}",
      ].join("\n"),
      [{ path: "src/b.rs", text: 'const SYM_C: &str = "?C@@";' }],
    );
    expect(errors).toEqual([]);
    expect(prologues.map((p) => [p.name, p.sym, p.bytes])).toEqual([
      ["PROLOGUE", "?A@@", [0x40, 0x53]],
      ["PROLOGUE_B", "?B@@", [0x48, 0x89]],
      ["C_PROLOGUE", "?C@@", [0xc3]],
    ]);
    expect(prologues[1]?.at).toBe("src/a.rs:5");
  });

  test("planted: a prologue with no symbol fails with the fix", () => {
    const { prologues, errors } = scan("const PROLOGUE_LOST: &[u8] = &[0x90];");
    expect(prologues).toEqual([]);
    expect(errors[0]).toContain("src/a.rs:1: PROLOGUE_LOST has no symbol (no const SYM_LOST)");
    expect(errors[0]).toContain("prologue-at:");
  });

  test("prologue-at pins a symbol plus a named or literal offset", () => {
    const { prologues, errors } = scan(
      [
        'const SYM_F: &str = "?F@@";',
        "const OFF_G: usize = 0x13E0;",
        "// prologue-at: SYM_F + OFF_G",
        "const PROLOGUE_G: &[u8] = &[0x4c];",
        "// what it is",
        "// prologue-at: SYM_F + 0xE0",
        "const PROLOGUE_H: &[u8] = &[0x4d];",
      ].join("\n"),
    );
    expect(errors).toEqual([]);
    expect(prologues.map((p) => [p.sym, p.offset])).toEqual([["?F@@", 0x13e0], ["?F@@", 0xe0]]);
    expect(toTsv(prologues).split("\n")[0]).toBe("PROLOGUE_G\tsrc/a.rs:4\t?F@@\t5088\t4c");
  });

  test("a symbol name defined differently in two files is ambiguous", () => {
    const { errors } = scanPrologues([
      { path: "src/a.rs", text: "const X_PROLOGUE: [u8; 1] = [0x90];" },
      { path: "src/b.rs", text: 'const SYM_X: &str = "?X1@@";' },
      { path: "src/c.rs", text: 'const SYM_X: &str = "?X2@@";' },
    ]);
    expect(errors[0]).toContain("SYM_X is defined differently in src/b.rs, src/c.rs");
  });

  test("arkDir looks where build.rs looks: ARK_DIR, then the Steam install, then ~/.openark/ase-dev/ARK", () => {
    const pdb = (g: string) => join(g, "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb");
    const dev = join("C:/u", ".openark", "ase-dev", "ARK");
    expect(arkDir({ ARK_DIR: "D:/ark", USERPROFILE: "C:/u" }, (p) => p === pdb("D:/ark"))).toBe("D:/ark");
    expect(arkDir({ USERPROFILE: "C:/u" }, (p) => p === pdb(dev))).toBe(dev);
    expect(arkDir({ USERPROFILE: "C:/u" }, () => false)).toBeUndefined();
  });
});

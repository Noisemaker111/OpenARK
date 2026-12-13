// The setup commands agents used to re-derive: `openark pdb`, `hygiene-check --rules/--raise`, check's bun install + test discovery.
import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { missingDeps, rootTests } from "./check.ts";
import { checkHygiene, unrecordedRaises } from "./openark-hygiene.ts";
import { fileRules, raiseCeiling } from "./openark-hygiene-rules.ts";
import { imageFor, localPdb, pdbscanArgs } from "./openark-pdb.ts";

function withDir(fn: (dir: string) => void) {
  const dir = mkdtempSync(path.join(os.tmpdir(), "openark-setup-"));
  try {
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
const write = (root: string, rel: string, text: string) => {
  mkdirSync(path.dirname(path.join(root, rel)), { recursive: true });
  writeFileSync(path.join(root, rel), text);
};
const lines = (n: number) => Array.from({ length: n }, () => "// x").join("\n");

describe("openark pdb", () => {
  test("short verbs map to pdbscan commands, the rest pass through, --out is pulled out", () => {
    expect(pdbscanArgs(["fields", "AActor", "--match", "Root"])).toEqual({ args: ["class", "AActor", "--match", "Root"] });
    expect(pdbscanArgs(["search", "UWorld::Tick", "--out", "x.txt"])).toEqual({ args: ["find", "UWorld::Tick"], out: "x.txt" });
    expect(pdbscanArgs(["sym", "0x10", "--out=y.txt"])).toEqual({ args: ["sym", "0x10"], out: "y.txt" });
    expect(pdbscanArgs(["vtable", "AActor"]).args).toEqual(["vtable", "AActor"]);
  });

  test("payload PDB pairs with its .dll (no .exe copy), worktree build before the main checkout", () => {
    withDir((dir) => {
      const [wt, main] = [path.join(dir, "wt"), path.join(dir, "main")];
      write(main, "target/release/ark_payload.pdb", "pdb");
      write(main, "target/release/ark_payload.dll", "MZ");
      const found = localPdb("payload", { repo: wt, main });
      expect(found.pdb).toBe(path.join(main, "target", "release", "ark_payload.pdb"));
      expect(imageFor(found.pdb!)).toBe(path.join(main, "target", "release", "ark_payload.dll"));
      write(wt, "target/release/ark_payload.pdb", "pdb");
      expect(localPdb("payload", { repo: wt, main }).pdb).toBe(path.join(wt, "target", "release", "ark_payload.pdb"));
      expect(localPdb("client", { arkDir: path.join(dir, "none") }).pdb).toBeUndefined();
    });
  });
});

describe("hygiene-check --rules / --raise", () => {
  const f = "ark-render/crates/x/src/big.rs";
  const fixture = (root: string, n: number, ceiling: number) => {
    write(root, f, lines(n));
    write(root, "tools/hygiene-oversize-baseline.json", JSON.stringify({ [f]: ceiling }));
  };

  test("a ceiling above origin/main fails unless --raise recorded it", () => {
    expect(unrecordedRaises({ a: 1300, b: 1200 }, { a: 1300, b: 1100 }, {})).toEqual(["b: 1100 -> 1200"]);
    expect(unrecordedRaises({ c: 1200 }, {}, {})).toEqual(["c: new -> 1200"]);
    expect(unrecordedRaises({ b: 1200 }, { b: 1100 }, { b: [{ from: 1100, to: 1200, why: "w", date: "d" }] })).toEqual([]);
    expect(unrecordedRaises({ b: 1000 }, { b: 1100 }, {})).toEqual([]);
    withDir((root) => {
      fixture(root, 1200, 1250);
      const v = checkHygiene(root, { mainBaseline: { [f]: 1150 } }).violations.join("\n");
      expect(v).toContain("ratchet:unrecorded-raise");
      expect(v).toContain(`${f}: 1150 -> 1250`);
    });
  });

  test("--raise writes the ceiling + ledger and refuses vague, lowering, strict or oversized raises", () => {
    withDir((root) => {
      fixture(root, 1200, 1150);
      expect(() => raiseCeiling(root, f, 1200, "x")).toThrow("real reason");
      expect(() => raiseCeiling(root, f, 1100, "lowering is tighten's job")).toThrow("--tighten");
      expect(() => raiseCeiling(root, f, 1400, "far above what the file needs")).toThrow("far above");
      write(root, "installer/src/a.rs", lines(1100));
      expect(() => raiseCeiling(root, "installer/src/a.rs", 1100, "installer is strict, split it")).toThrow("split it");
      expect(raiseCeiling(root, f, 1200, "seed table grows with measured cells", "2026-12-13")).toContain("1150 -> 1200");
      expect(JSON.parse(readFileSync(path.join(root, "tools/hygiene-oversize-baseline.json"), "utf8"))).toEqual({ [f]: 1200 });
      const r = fileRules(root, f);
      expect(r).toMatchObject({ lines: 1200, ceiling: 1200, headroom: 0, strict: false });
      expect(r.raises).toEqual([{ from: 1150, to: 1200, why: "seed table grows with measured cells", date: "2026-12-13" }]);
      expect(r.rules.some((x) => x.startsWith("rails:"))).toBe(true);
      expect(checkHygiene(root, { mainBaseline: { [f]: 1150 } }).violations.join("\n")).not.toContain("unrecorded-raise");
    });
  });
});

describe("check", () => {
  test("installs deps only where a lockfile has no node_modules; runs every root test file", () => {
    withDir((root) => {
      write(root, "bun.lock", "{}");
      write(root, "ark-render/bun.lock", "{}");
      mkdirSync(path.join(root, "ark-render", "node_modules"));
      expect(missingDeps(root)).toEqual(["."]);
      write(root, "tools/a.test.ts", "");
      write(root, "tools/kit/b.test.ts", "");
      write(root, "tools/c.ts", "");
      expect(rootTests(root).slice(0, 2)).toEqual(["tools/a.test.ts", "tools/kit/b.test.ts"]);
    });
  });
});

// The setup commands agents used to re-derive: `openark pdb`, `hygiene-check --rules`, check's bun install + test discovery.
import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { missingDeps } from "./check.ts";
import { checkHygiene } from "./openark-hygiene.ts";
import { fileRules } from "./openark-hygiene-rules.ts";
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

describe("hygiene-check --rules", () => {
  test("lists the pattern rules for a file and has no line cap", () => {
    withDir((root) => {
      const f = "ark-render/crates/x/src/big.rs";
      write(root, f, Array.from({ length: 5000 }, () => "// x").join("\n"));
      const r = fileRules(root, f);
      expect(r.exists).toBe(true);
      expect(r.rules.some((x) => x.startsWith("rails:"))).toBe(true);
      expect(r.rules.some((x) => x.startsWith("offsets:"))).toBe(true);
      expect(fileRules(root, "games/evolved/ark-server-abi/src/offsets.rs").rules.some((x) => x.startsWith("offsets:"))).toBe(false);
      expect(checkHygiene(root, { addedLines: [] }).violations.join("\n")).not.toContain(f);
    });
  });
});

describe("check", () => {
  test("installs deps only where a lockfile has no node_modules (test discovery: tools/gate/gate.test.ts)", () => {
    withDir((root) => {
      write(root, "bun.lock", "{}");
      write(root, "ark-render/bun.lock", "{}");
      mkdirSync(path.join(root, "ark-render", "node_modules"));
      expect(missingDeps(root)).toEqual(["."]);
    });
  });
});

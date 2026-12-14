import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { discoverWorkspace, includedAssets, pathsForCrate } from "./workspace.ts";

describe("files a crate includes from outside src/", () => {
  test("are found by scanning include_str!/include_bytes! and synced with the crate", () => {
    // Dec 14: livemods' parity_probe.rs includes ../../../../tools/parity/fixture.jsonl (the repo root's
    // tools/, outside ark-render); the hand-kept sync list missed it and Linux livemods tests broke.
    const root = mkdtempSync(join(tmpdir(), "vps-assets-"));
    try {
      const repo = join(root, "ark-render");
      const src = join(repo, "crates", "livemods", "src", "census");
      mkdirSync(src, { recursive: true });
      mkdirSync(join(root, "tools", "parity"), { recursive: true });
      writeFileSync(join(root, "tools", "parity", "fixture.jsonl"), "{}\n");
      writeFileSync(join(repo, "crates", "livemods", "desire.tsv"), "a\tb\n");
      writeFileSync(join(repo, "Cargo.toml"), '[workspace]\nmembers = ["crates/livemods"]\n');
      writeFileSync(join(repo, "crates", "livemods", "Cargo.toml"), '[package]\nname = "livemods"\n');
      writeFileSync(join(repo, "crates", "livemods", "src", "lib.rs"), 'const F: &str = include_str!("../../../../tools/parity/fixture.jsonl");\nmod census;\n');
      writeFileSync(join(src, "mod.rs"), 'const D: &[u8] = include_bytes!( "../../desire.tsv" );\nconst S: &str = include_str!("table.rs");\nconst M: &str = include_str!("../../missing.txt");\n');
      writeFileSync(join(src, "table.rs"), "\n");
      expect(includedAssets("crates/livemods", repo)).toEqual(["../tools/parity/fixture.jsonl", "crates/livemods/desire.tsv"]);
      const meta = discoverWorkspace(repo).byName.get("livemods")!;
      expect(pathsForCrate(meta)).toContain("../tools/parity/fixture.jsonl");
      expect(pathsForCrate(meta)).toContain("crates/livemods/src");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("the real livemods crate syncs the parity fixture it includes", () => {
    const meta = discoverWorkspace().byName.get("livemods")!;
    expect(meta.assets).toContain("../tools/parity/fixture.jsonl");
  });
});

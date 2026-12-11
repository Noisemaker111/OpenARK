// openark.test.ts — tests for tools/openark.ts (no network, no cargo).
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { REGISTRY, compileSearch, findArtifacts, findMatchesInText, openarkRoots, parseSymbols, pickRepo, summarizeCargoOutput, verifyCommands } from "./openark.ts";

describe("parseSymbols", () => {
  test("finds pub items, skips private and comments", () => {
    const src = [
      "pub fn alpha(x: u32) {}",
      "fn hidden() {}",
      "pub struct Beta { pub field: u32 }",
      "// pub fn commented_out() {}",
      "pub(crate) const GAMMA: u32 = 1;",
      "pub async fn delta() {}",
      "pub enum Epsilon { A }",
    ].join("\n");
    const hits = parseSymbols(src);
    expect(hits.map((h) => h.name)).toEqual(["alpha", "Beta", "GAMMA", "delta", "Epsilon"]);
    expect(hits[0]).toMatchObject({ kind: "fn", vis: "pub", line: 1 });
    expect(hits[2]?.vis).toBe("pub(crate)");
  });
});

describe("summarizeCargoOutput", () => {
  test("extracts results, errors with locations, warnings", () => {
    const out = [
      "warning: unused variable",
      "test result: ok. 3 passed; 0 failed; 0 ignored",
      "error[E0308]: mismatched types",
      " --> src/lib.rs:10:5",
      "error: could not compile",
    ].join("\n");
    const s = summarizeCargoOutput(out);
    expect(s.ok).toBe(false);
    expect(s.warnings).toBe(1);
    expect(s.testResults).toEqual(["test result: ok. 3 passed; 0 failed; 0 ignored"]);
    expect(s.errors).toContain("error[E0308]: mismatched types");
    expect(s.errors).toContain("--> src/lib.rs:10:5");
  });

  test("clean output is ok", () => {
    expect(summarizeCargoOutput("test result: ok. 5 passed; 0 failed").ok).toBe(true);
  });
});

describe("verifyCommands", () => {
  test("remote form bakes in working compute syntax; cross= need gates xwin only", () => {
    const cmds = verifyCommands("/repo/crates/ark-vk-pipeline/Cargo.toml", { xwin: true, local: false, cwd: "/repo" });
    expect(cmds).toHaveLength(2);
    expect(cmds[0]?.slice(0, 4)).toEqual(["compute", "run", "--no-paid", "--"]);
    expect(cmds[0]).not.toContain("--need");
    expect(cmds[1]).toContain("--need");
    expect(cmds[1]).toContain("cross=x86_64-pc-windows-msvc");
    expect(cmds[0]).toContain("RUSTFLAGS=-D warnings");
    expect(cmds[1]).toContain("xwin");
  });

  test("local form is plain cargo", () => {
    expect(verifyCommands("/repo/Cargo.toml", { xwin: false, local: true, cwd: "/repo" })).toEqual([
      ["cargo", "test", "--manifest-path", "Cargo.toml"],
    ]);
  });
});

describe("findArtifacts", () => {
  test("newest per extension wins; release/ beats deps/ unless --all", async () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-art-"));
    const rel = path.join(root, "target", "release");
    const deps = path.join(rel, "deps");
    mkdirSync(deps, { recursive: true });
    writeFileSync(path.join(deps, "widget.dll"), "old-deps");
    writeFileSync(path.join(rel, "widget.dll"), "new-release-dll-bytes");
    writeFileSync(path.join(rel, "libwidget.rlib"), "rlib-bytes");
    const prevCwd = process.cwd();
    process.chdir(root);
    try {
      const hits = await findArtifacts("widget");
      expect(hits.map((h) => h.ext).sort()).toEqual(["dll", "rlib"]);
      const dll = hits.find((h) => h.ext === "dll");
      expect(dll?.file).toContain(`${path.sep}target${path.sep}release${path.sep}widget.dll`);
      expect(dll?.sha256).toHaveLength(12);
      expect((await findArtifacts("widget", true)).filter((h) => h.ext === "dll")).toHaveLength(2);
      expect(await findArtifacts("missing-stem-xyz")).toEqual([]);
    } finally {
      process.chdir(prevCwd);
    }
  });
});

describe("search", () => {
  test("regex hits with line numbers, capped", () => {
    const text = "fn alpha() {}\nfn beta() {}\n// alpha again\nfn gamma() {}";
    const hits = findMatchesInText("src/lib.rs", text, "alpha|beta", 2);
    expect(hits.map((h) => h.line)).toEqual([1, 2]);
    expect(hits[0]?.text).toContain("fn alpha");
  });

  test("invalid regex falls back to literal", () => {
    expect(compileSearch("fn (unclosed").test("call fn (unclosed here")).toBe(true);
    expect(findMatchesInText("a.rs", "fn (unclosed\nfn closed", "fn (unclosed", 5)).toHaveLength(1);
  });

  test("no match returns empty", () => {
    expect(findMatchesInText("a.rs", "nothing here", "absent", 5)).toEqual([]);
  });
});

describe("REGISTRY", () => {
  test("every delegated script exists in its repo (skips absent sibling checkout)", () => {
    const roots = openarkRoots();
    expect(roots.asa).toBeTruthy();
    let checked = 0;
    for (const entry of REGISTRY) {
      for (const repo of ["asa", "ark"] as const) {
        const script = entry.script?.[repo];
        if (!script || !roots[repo]) continue;
        checked++;
        expect(existsSync(path.join(roots[repo] as string, script))).toBe(true);
      }
    }
    expect(checked).toBeGreaterThan(20);
  });

  test("names are unique; internal names do not collide with delegations except verify", () => {
    const names = REGISTRY.map((e) => e.name);
    expect(new Set(names).size).toBe(names.length);
    for (const internal of ["pack", "symbols", "files", "artifacts"]) {
      expect(names).not.toContain(internal);
    }
  });

  test("pickRepo prefers cwd repo, then flag, then first available", () => {
    const roots = openarkRoots();
    const grind = REGISTRY.find((e) => e.name === "grind");
    if (!grind || !roots.asa || !roots.ark) return;
    expect(pickRepo(grind, roots, null, path.join(roots.ark, "tools"))).toBe("ark");
    expect(pickRepo(grind, roots, "asa", path.join(roots.ark, "tools"))).toBe("asa");
    expect(pickRepo(grind, roots, null, "/somewhere/else")).toBe("asa");
  });
});

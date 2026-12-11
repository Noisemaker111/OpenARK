// openark.test.ts — tests for tools/openark.ts (no network, no cargo).
import { describe, expect, test } from "bun:test";
import { copyFileSync, existsSync, mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { REGISTRY, compileSearch, findArtifacts, findMatchesInText, openarkRoots, parseSymbols, pickRepo, summarizeCargoOutput, verifyCommands } from "./openark.ts";

test("handoff resumes in its own Git worktree and flags a checkpoint from another HEAD", () => {
  const temp = mkdtempSync(path.join(os.tmpdir(), "openark-handoff-"));
  const checkout = path.join(temp, "checkout");
  const sibling = path.join(temp, "sibling");
  const cliTools = path.join(temp, "cli", "tools");
  const script = path.join(cliTools, "openark.ts");
  const git = (...args: string[]) => {
    const result = Bun.spawnSync(["git", ...args], { cwd: checkout });
    if (result.exitCode !== 0) throw new Error(result.stderr.toString());
  };
  const handoff = (cwd: string, ...args: string[]) => {
    const result = Bun.spawnSync([process.execPath, script, "handoff", ...args, "--json"], { cwd });
    return { code: result.exitCode, report: JSON.parse(result.stdout.toString()) };
  };
  try {
    mkdirSync(cliTools, { recursive: true });
    for (const file of ["openark.ts", "openark-handoff.ts", "openark-release.ts"]) {
      copyFileSync(fileURLToPath(new URL(file, import.meta.url)), path.join(cliTools, file));
    }
    writeFileSync(path.join(cliTools, "../STATE.md"), [
      "## Master Phase & Track Board",
      "### Phase 1 · Translators",
      "- [x] **Phase 1 · Track 1 — Translate shaders.**",
      "### Phase 2 · Parity",
      "- [ ] **Phase 2 · Track 2 — Compare the rendered frame.**",
    ].join("\n"));
    mkdirSync(checkout);
    git("init", "-q");
    git("-c", "user.name=OpenARK test", "-c", "user.email=test@example.invalid",
      "commit", "--allow-empty", "-qm", "base");
    git("worktree", "add", "--detach", sibling);
    const notes = "## Next\nCheck the source linked in the phase board.";
    const file = path.join(temp, "notes.md");
    writeFileSync(file, notes);

    expect(handoff(checkout, "2", "2", "--save", file, "--dry-run").report.action).toBe("preview");
    expect(handoff(checkout, "2", "2").report.checkpoint).toBeNull();
    expect(handoff(checkout, "2", "2", "--save", file).report.action).toBe("saved");
    expect(handoff(checkout, "2", "2")).toMatchObject({
      code: 0, report: { action: "read", current: true, checkpoint: { notes } },
    });
    expect(handoff(sibling, "2", "2").report.checkpoint).toBeNull();
    expect(handoff(checkout, "1", "1", "--save", file)).toMatchObject({
      code: 2, report: { error: expect.stringContaining("already complete") },
    });
    git("-c", "user.name=OpenARK test", "-c", "user.email=test@example.invalid",
      "commit", "--allow-empty", "-qm", "new HEAD");
    expect(handoff(checkout, "2", "2").report).toMatchObject({
      current: false, checkpoint: { notes },
    });
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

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
    for (const entry of REGISTRY) {
      for (const repo of ["asa", "ark"] as const) {
        const script = entry.script?.[repo];
        if (!script || !roots[repo]) continue;
        expect(existsSync(path.join(roots[repo] as string, script))).toBe(true);
      }
    }
  });

  test("names are unique and internal names do not collide with delegations", () => {
    const names = REGISTRY.map((e) => e.name);
    expect(new Set(names).size).toBe(names.length);
    for (const internal of ["pack", "symbols", "files", "artifacts"]) {
      expect(names).not.toContain(internal);
    }
  });

  test("root dry runs select the requested engine and print the real invocation", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    const preview = run("ship", "--repo=ark", "--dry-run", "--json");
    expect(preview.exitCode).toBe(0);
    expect(JSON.parse(preview.stdout.toString())).toMatchObject({
      command: "ship",
      engine: "ase",
      cwd: path.join(cwd, "ark-render"),
      argv: [process.execPath, path.join(cwd, "ark-render", "tools", "vps.ts"), "ship", "--json"],
    });

    const wrongEngine = run("prove", "--engine=ase", "--dry-run", "--json");
    expect(wrongEngine.exitCode).toBe(2);
    expect(JSON.parse(wrongEngine.stdout.toString()).error).toBe("no prove implementation for engine ase");

    const verify = run("verify", "dxbc", "--engine=ase", "--local", "--dry-run", "--json");
    expect(verify.exitCode).toBe(0);
    expect(JSON.parse(verify.stdout.toString()).argv).toEqual([
      ["cargo", "test", "--manifest-path", "ark-render/crates/dxbc/Cargo.toml"],
    ]);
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

describe("release", () => {
  test("refuses non-main branch, dirty tree, or diverged origin/main; succeeds dry-run on clean main matching origin/main", () => {
    const temp = mkdtempSync(path.join(os.tmpdir(), "openark-release-"));
    const bare = path.join(temp, "origin.git");
    const repo = path.join(temp, "work");
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const git = (cwd: string, ...args: string[]) => {
      const r = Bun.spawnSync(["git", ...args], { cwd });
      if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
    };
    const runRelease = (...args: string[]) => {
      const r = Bun.spawnSync([process.execPath, script, "release", ...args, "--json"], { cwd: repo });
      return { code: r.exitCode, body: JSON.parse(r.stdout.toString()) };
    };
    try {
      mkdirSync(bare);
      mkdirSync(repo);
      git(bare, "init", "--bare", "-q");
      git(repo, "init", "-q", "-b", "main");
      git(repo, "remote", "add", "origin", bare);
      writeFileSync(path.join(repo, "README.md"), "hello\n");
      git(repo, "add", ".");
      git(repo, "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "init");
      git(repo, "push", "-qu", "origin", "main");

      // Clean main matching origin/main passes --dry-run for minor & patch
      const okPatch = runRelease("--bump", "patch", "--dry-run");
      expect(okPatch.code).toBe(0);
      expect(okPatch.body).toMatchObject({
        action: "dry-run",
        bump: "patch",
        branch: "main",
        clean: true,
        argv: ["gh", "workflow", "run", "release.yml", "--repo", "Noisemaker111/OpenARK", "--ref", "main", "-f", "bump=patch"],
      });

      // Invalid bump rejected
      const badBump = runRelease("--bump", "major", "--dry-run");
      expect(badBump.code).toBe(2);

      // Dirty working tree rejected
      writeFileSync(path.join(repo, "dirty.txt"), "uncommitted\n");
      const dirty = runRelease("--dry-run");
      expect(dirty.code).toBe(1);
      expect(dirty.body.error).toContain("dirty working tree");
      rmSync(path.join(repo, "dirty.txt"));

      // Ahead of origin/main rejected
      git(repo, "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "--allow-empty", "-qm", "unpushed");
      const diverged = runRelease("--dry-run");
      expect(diverged.code).toBe(1);
      expect(diverged.body.error).toContain("does not match origin/main");

      // Non-main branch rejected
      git(repo, "checkout", "-qb", "feature-branch");
      const wrongBranch = runRelease("--dry-run");
      expect(wrongBranch.code).toBe(1);
      expect(wrongBranch.body.error).toContain('branch "feature-branch"');
    } finally {
      rmSync(temp, { recursive: true, force: true });
    }
  });
});

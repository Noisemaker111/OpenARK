// openark.test.ts — tests for tools/openark.ts (no network, no cargo).
import { describe, expect, test } from "bun:test";
import { copyFileSync, existsSync, mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { FAST_CHECK_MANIFESTS, REGISTRY, compileSearch, dirSizeBytes, fastCheckCommands, findArtifacts, findMatchesInText, openarkRoots, parseMergedBranches, parseSymbols, parseWorktreeListPorcelain, pickRepo, selectPrunableWorktrees, summarizeCargoOutput, verifyCommands } from "./openark.ts";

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
    for (const file of ["openark.ts", "openark-handoff.ts"]) {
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

describe("prune-worktrees", () => {
  const porcelain = [
    "worktree /repo",
    "HEAD aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "branch refs/heads/main",
    "",
    "worktree /repo-wt-good",
    "HEAD bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    "branch refs/heads/t3/good",
    "",
    "worktree /repo-wt-dirty",
    "HEAD cccccccccccccccccccccccccccccccccccccccc",
    "branch refs/heads/t3/dirty",
    "",
    "worktree /repo-wt-unmerged",
    "HEAD dddddddddddddddddddddddddddddddddddddddd",
    "branch refs/heads/t3/unmerged",
    "",
    "worktree /repo-wt-current",
    "HEAD eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    "branch refs/heads/t3/current",
    "",
    "worktree /repo-wt-detached",
    "HEAD ffffffffffffffffffffffffffffffffffffffff",
    "detached",
    "",
    "worktree /repo-wt-locked",
    "HEAD 1111111111111111111111111111111111111111",
    "branch refs/heads/t3/locked",
    "locked",
    "",
  ].join("\n");

  test("parses porcelain blocks and merged branch lists", () => {
    const wts = parseWorktreeListPorcelain(porcelain);
    expect(wts).toHaveLength(7);
    expect(wts[0]).toMatchObject({ path: "/repo", branch: "main" });
    expect(wts[1]?.branch).toBe("t3/good");
    expect(wts[5]).toMatchObject({ branch: null, detached: true });
    expect(wts[6]?.locked).toBe(true);
    expect(parseMergedBranches("+ t3/good\n* main\n  t3/dirty\n  t3/current\n  t3/locked\n")).toEqual(new Set(["t3/good", "main", "t3/dirty", "t3/current", "t3/locked"]));
  });

  test("selects only clean merged non-main non-current unlocked branched worktrees (fail-closed)", () => {
    const { prunable, skipped } = selectPrunableWorktrees({
      worktrees: parseWorktreeListPorcelain(porcelain),
      mergedBranches: parseMergedBranches("+ t3/good\n* main\n  t3/dirty\n  t3/current\n  t3/locked\n"),
      mainPath: "/repo",
      currentPath: "/repo-wt-current",
      isClean: (p) => !p.endsWith("-dirty"),
    });
    expect(prunable.map((w) => w.path)).toEqual(["/repo-wt-good"]);
    const reasons = Object.fromEntries(skipped.map((s) => [s.path, s.reason]));
    expect(reasons["/repo"]).toBe("main checkout");
    expect(reasons["/repo-wt-dirty"]).toBe("dirty");
    expect(reasons["/repo-wt-unmerged"]).toBe("unmerged");
    expect(reasons["/repo-wt-current"]).toBe("current checkout");
    expect(reasons["/repo-wt-detached"]).toBe("detached (no branch)");
    expect(reasons["/repo-wt-locked"]).toBe("locked");
  });

  test("dirSizeBytes sums nested files", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-size-"));
    try {
      mkdirSync(path.join(root, "a", "b"), { recursive: true });
      writeFileSync(path.join(root, "a", "x.bin"), "12345");
      writeFileSync(path.join(root, "a", "b", "y.bin"), "123");
      expect(dirSizeBytes(root)).toBe(8);
      expect(dirSizeBytes(path.join(root, "missing"))).toBe(0);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("fast-check", () => {
  test("canonical --lib checks over the four workspaces, never toggling RUSTFLAGS", () => {
    expect(FAST_CHECK_MANIFESTS).toEqual([
      "asa-render/client/Cargo.toml",
      "asa-render/crates/ark-dxil-vk/Cargo.toml",
      "asa-render/crates/ark-swapchain-interop/Cargo.toml",
      "asa-render/crates/ark-patcher/Cargo.toml",
    ]);
    const local = fastCheckCommands("/repo");
    expect(local).toHaveLength(4);
    for (const [i, cmd] of local.entries()) {
      expect(cmd.slice(0, 3)).toEqual(["cargo", "check", "--lib"]);
      expect(cmd).toContain(FAST_CHECK_MANIFESTS[i]);
      expect(cmd.join(" ")).not.toContain("RUSTFLAGS");
    }
    const remote = fastCheckCommands("/repo", { remote: true });
    for (const cmd of remote) {
      expect(cmd.slice(0, 4)).toEqual(["compute", "run", "--no-paid", "--"]);
      expect(cmd).toContain("--lib");
      expect(cmd.join(" ")).not.toContain("RUSTFLAGS");
    }
  });

  test("CLI --dry-run previews commands without running cargo", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    const dry = run("fast-check", "--dry-run", "--json");
    expect(dry.exitCode).toBe(0);
    const plan = JSON.parse(dry.stdout.toString());
    expect(plan.rustflagsToggled).toBe(false);
    expect(plan.argv).toHaveLength(4);
    expect(plan.argv.join(" ")).not.toContain("RUSTFLAGS");
    const help = run("prune-worktrees", "--help");
    expect(help.exitCode).toBe(0);
    expect(help.stdout.toString()).toContain("prune-worktrees");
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

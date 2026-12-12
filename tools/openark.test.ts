// openark.test.ts — tests for tools/openark.ts (no network, no cargo).
import { describe, expect, test } from "bun:test";
import { copyFileSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { countRailPatterns, formatHygieneActionPlan, isRailsExemptPath, tightenRailsBaseline } from "./openark-hygiene.ts";
import { CUTOVER_LIVE_DLL_TARGETS, DEFAULT_MIN_AGE_MIN, FAST_CHECK_MANIFESTS, LIVE_DLL_TARGETS, NORTH_STAR_REQUIRED_MEMBERS, REAL_SHADER_LIVE_DLL_TARGETS, REGISTRY, buildLiveDllsPlan, checkHygiene, checkNorthStar, compileSearch, computeNextReleaseTag, defaultDxilSpirvLibDir, dirSizeBytes, fastCheckCommands, findArtifacts, findMatchesInText, formatSha256Manifest, isCleanGitTree, latestReleaseTag, mainCheckoutPath, openarkRoots, parseBuildLiveDllsArgs, parseMergedBranches, parsePruneWorktreesArgs, parseSymbols, parseVersionTag, parseWorktreeListPorcelain, pickRepo, planRelease, planSeedCopies, releaseMode, selectPrunableWorktrees, summarizeCargoOutput, verifyCommands, worktreeAgeMs, HYGIENE_DOC_FILES, HYGIENE_ENFORCED_DIRS, HYGIENE_ENFORCED_FILES, HYGIENE_MAX_LINES, type WorktreeEntry } from "./openark.ts";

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
    for (const file of ["openark.ts", "openark-handoff.ts", "openark-ops.ts", "openark-shared.ts", "openark-hygiene.ts"]) {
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

  // A brand-new worktree has HEAD == main (hence "merged") and a clean tree
  // before its first edit, so merged+clean alone would prune a live agent.
  const wt = (p: string, branch: string | null): WorktreeEntry => ({
    path: p, head: "a".repeat(40), branch, bare: false, detached: branch === null, locked: false, prunableByGit: false,
  });
  const freshFix = [
    wt("/repo", "main"),
    wt("/repo-wt-fresh", "t3/fresh"),
    wt("/repo-wt-good", "t3/good"),
    wt("/repo-wt-other", "t3/other"),
  ];
  const freshBase = {
    worktrees: freshFix,
    mergedBranches: new Set(["main", "t3/fresh", "t3/good", "t3/other"]),
    mainPath: "/repo",
    currentPath: "/repo",
    isClean: () => true,
  };
  const ageOf = (agesMin: Record<string, number>) => (p: string): number | null => {
    const mins = agesMin[p];
    return mins === undefined ? null : mins * 60_000;
  };

  test("fresh clean worktree at HEAD==main is skipped as too-fresh; old clean merged one is pruned", () => {
    const { prunable, skipped } = selectPrunableWorktrees({
      ...freshBase,
      minAgeMin: 30,
      ageMsOf: ageOf({ "/repo-wt-fresh": 5, "/repo-wt-good": 61, "/repo-wt-other": 30 }),
    });
    // good (61m) and other (exactly at the 30m boundary) prune; fresh (5m) does not.
    expect(prunable.map((w) => w.path).sort()).toEqual(["/repo-wt-good", "/repo-wt-other"]);
    expect(skipped.find((s) => s.path === "/repo-wt-fresh")).toMatchObject({ branch: "t3/fresh", reason: "too-fresh" });
  });

  test("unknown age fails closed as too-fresh, and --min-age-min 0 disables the guard", () => {
    const unknown = selectPrunableWorktrees({ ...freshBase, minAgeMin: 30, ageMsOf: () => null });
    expect(unknown.prunable).toEqual([]);
    expect(unknown.skipped.filter((s) => s.branch !== "main").map((s) => s.reason)).toEqual(["too-fresh", "too-fresh", "too-fresh"]);

    const disabled = selectPrunableWorktrees({
      ...freshBase, minAgeMin: 0, ageMsOf: ageOf({ "/repo-wt-fresh": 0, "/repo-wt-good": 0, "/repo-wt-other": 0 }),
    });
    expect(disabled.prunable.map((w) => w.branch).sort()).toEqual(["t3/fresh", "t3/good", "t3/other"]);
  });

  test("--branch targets ONLY that branch and bypasses freshness for it alone", () => {
    const { prunable, skipped } = selectPrunableWorktrees({
      ...freshBase,
      minAgeMin: 30,
      ageMsOf: ageOf({ "/repo-wt-fresh": 1, "/repo-wt-good": 61, "/repo-wt-other": 61 }),
      branchOnly: "t3/fresh",
    });
    expect(prunable.map((w) => w.path)).toEqual(["/repo-wt-fresh"]);
    const reasons = Object.fromEntries(skipped.map((s) => [s.path, s.reason]));
    expect(reasons["/repo-wt-good"]).toBe("not targeted branch");
    expect(reasons["/repo-wt-other"]).toBe("not targeted branch");

    // Targeting does not forgive unmerged/dirty: the named branch must still qualify.
    const unmerged = selectPrunableWorktrees({
      ...freshBase, mergedBranches: new Set(["main", "t3/good"]), minAgeMin: 30,
      ageMsOf: ageOf({ "/repo-wt-fresh": 1 }), branchOnly: "t3/fresh",
    });
    expect(unmerged.prunable).toEqual([]);
    expect(unmerged.skipped.find((s) => s.path === "/repo-wt-fresh")?.reason).toBe("unmerged");
  });

  test("worktreeAgeMs reads .git/file mtimes from disk (fresh vs aged), null when missing", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-wt-age-"));
    try {
      const fresh = path.join(root, "fresh");
      mkdirSync(path.join(fresh, "src"), { recursive: true });
      writeFileSync(path.join(fresh, ".git"), "gitdir: elsewhere\n");
      writeFileSync(path.join(fresh, "src", "a.ts"), "export const a = 1;\n");
      const freshAge = worktreeAgeMs(fresh);
      expect(freshAge).not.toBeNull();
      expect(freshAge as number).toBeLessThan(30 * 60_000);

      const twoHoursAgo = new Date(Date.now() - 2 * 60 * 60_000);
      utimesSync(path.join(fresh, ".git"), twoHoursAgo, twoHoursAgo);
      utimesSync(path.join(fresh, "src", "a.ts"), twoHoursAgo, twoHoursAgo);
      const aged = worktreeAgeMs(fresh);
      expect(aged).not.toBeNull();
      expect(aged as number).toBeGreaterThanOrEqual(119 * 60_000);
      expect(aged as number).toBeLessThan(121 * 60_000);

      expect(worktreeAgeMs(path.join(root, "missing"))).toBeNull();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("parsePruneWorktreesArgs: defaults (30m), --branch/--min-age-min both forms, malformed fails closed", () => {
    expect(DEFAULT_MIN_AGE_MIN).toBe(30);
    expect(parsePruneWorktreesArgs([])).toEqual({ apply: false, dryRun: false, branchOnly: null, minAgeMin: 30 });
    expect(parsePruneWorktreesArgs(["--apply", "--branch", "t3/x", "--min-age-min", "5"])).toEqual({ apply: true, dryRun: false, branchOnly: "t3/x", minAgeMin: 5 });
    expect(parsePruneWorktreesArgs(["--branch=t3/x", "--min-age-min=0", "--json"])).toEqual({ apply: false, dryRun: false, branchOnly: "t3/x", minAgeMin: 0 });
    expect(() => parsePruneWorktreesArgs(["--branch"])).toThrow(/--branch requires/);
    expect(() => parsePruneWorktreesArgs(["--min-age-min", "-1"])).toThrow(/--min-age-min requires/);
    expect(() => parsePruneWorktreesArgs(["--min-age-min=abc"])).toThrow(/--min-age-min requires/);
    expect(() => parsePruneWorktreesArgs(["--apply", "--dry-run"])).toThrow(/mutually exclusive/);
    expect(() => parsePruneWorktreesArgs(["bogus"])).toThrow(/unexpected argument/);
  });

  test("CLI on a real git repo: fresh HEAD==main worktree skipped by default, pruned only via --branch/--min-age-min 0", () => {
    const temp = mkdtempSync(path.join(os.tmpdir(), "openark-prune-cli-"));
    const repo = path.join(temp, "repo");
    const freshWt = path.join(temp, "fresh-wt");
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const git = (...a: string[]) => {
      const r = Bun.spawnSync(["git", ...a], { cwd: repo });
      if (r.exitCode !== 0) throw new Error(`git ${a.join(" ")}: ${r.stderr.toString()}`);
    };
    const prune = (...a: string[]) => {
      const r = Bun.spawnSync([process.execPath, script, "prune-worktrees", ...a], { cwd: repo });
      return { code: r.exitCode, out: JSON.parse(r.stdout.toString()), err: r.stderr.toString() };
    };
    try {
      mkdirSync(repo);
      git("init", "-q", "-b", "main");
      writeFileSync(path.join(repo, "README.md"), "# t\n");
      git("add", "README.md");
      git("-c", "user.name=OpenARK test", "-c", "user.email=test@example.invalid", "commit", "-qm", "base");
      git("branch", "t3/fresh"); // HEAD == main: merged + clean, yet brand-new
      git("worktree", "add", "-q", freshWt, "t3/fresh");

      const byDefault = prune("--json");
      expect(byDefault.code).toBe(0);
      expect(byDefault.out).toMatchObject({ dryRun: true, branchOnly: null, minAgeMin: 30, count: 0 });
      expect(byDefault.out.skipped).toContainEqual(expect.objectContaining({ branch: "t3/fresh", reason: "too-fresh" }));

      const targeted = prune("--json", "--branch", "t3/fresh");
      expect(targeted.code).toBe(0);
      expect(targeted.out).toMatchObject({ branchOnly: "t3/fresh", count: 1 });
      expect(targeted.out.prunable).toHaveLength(1);
      expect(targeted.out.prunable[0].branch).toBe("t3/fresh");
      expect(targeted.out.prunable[0].path.replace(/\\/g, "/")).toContain("fresh-wt");

      const zeroAge = prune("--json", "--min-age-min", "0");
      expect(zeroAge.out).toMatchObject({ minAgeMin: 0, count: 1 });

      const wrongTarget = prune("--json", "--branch", "t3/nope");
      expect(wrongTarget.out).toMatchObject({ branchOnly: "t3/nope", count: 0 });
      expect(wrongTarget.out.skipped).toContainEqual(expect.objectContaining({ branch: "t3/fresh", reason: "not targeted branch" }));

      // And the worktree is still on disk: dry-run never removes anything.
      expect(existsSync(freshWt)).toBe(true);
    } finally {
      rmSync(temp, { recursive: true, force: true });
    }
  });
});

describe("fast-check", () => {
  test("canonical --lib checks over the four workspaces, never toggling RUSTFLAGS", () => {
    expect(FAST_CHECK_MANIFESTS).toEqual([
      "client/Cargo.toml",
      "asa-render/crates/ark-dxil-vk/Cargo.toml",
      "client/renderer/Cargo.toml",
      "installer/Cargo.toml",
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

describe("build-live-dlls", () => {
  test("exactly the 4 prove binaries, exact cargo argv, never --target", () => {
    expect(LIVE_DLL_TARGETS.map((t) => t.output)).toEqual([
      "client/target/release/asa_client_loader.dll",
      "client/target/release/asa_client_prof.dll",
      "asa-render/crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll",
      "asa-render/client-stream/target/release/asa-client-stream.exe",
    ]);
    const plan = buildLiveDllsPlan("/repo", { env: {}, homeDir: "/home/test", mode: "real-shader" });
    expect(plan.mode).toBe("real-shader");
    expect(plan.outputs).toHaveLength(4);
    for (const t of plan.targets) {
      expect(t.argv).not.toContain("--target");
      expect(t.argv.join(" ")).not.toContain("--target");
      expect(t.argv.slice(0, 3)).toEqual(["cargo", "build", "--release"]);
      expect(t.outputAbs).toContain(`${path.sep}target${path.sep}release${path.sep}`);
    }
    expect(plan.targets[0]?.argv).toEqual(["cargo", "build", "--release", "-p", "asa-client-loader", "--lib", "--manifest-path", "client/Cargo.toml"]);
    expect(plan.targets[1]?.argv).toEqual(["cargo", "build", "--release", "-p", "asa-client-prof", "--lib", "--manifest-path", "client/Cargo.toml"]);
    expect(plan.targets[2]?.argv).toEqual(["cargo", "build", "--release", "-p", "ark-vk-pipeline", "--lib", "--manifest-path", "asa-render/crates/ark-vk-pipeline/Cargo.toml"]);
    expect(plan.targets[3]?.argv).toEqual(["cargo", "build", "--release", "-p", "asa-client-stream", "--manifest-path", "asa-render/client-stream/Cargo.toml"]);
  });

  test("ARK_DXIL_SPIRV_LIB_DIR defaults under $HOME/.cache/... and honors an existing value", () => {
    expect(defaultDxilSpirvLibDir({}, "/home/test")).toBe(path.join("/home/test", ".cache", "openark", "dxil-spirv-win64-lib"));
    expect(defaultDxilSpirvLibDir({ ARK_DXIL_SPIRV_LIB_DIR: "/custom/dxil" }, "/home/test")).toBe("/custom/dxil");
    const plan = buildLiveDllsPlan("/repo", { env: {}, homeDir: "/home/test", mode: "real-shader" });
    expect(plan.targets[2]?.env).toEqual({ ARK_DXIL_SPIRV_LIB_DIR: path.join("/home/test", ".cache", "openark", "dxil-spirv-win64-lib") });
    for (const t of [plan.targets[0], plan.targets[1], plan.targets[3]]) expect(t?.env).toEqual({});
    const custom = buildLiveDllsPlan("/repo", { env: { ARK_DXIL_SPIRV_LIB_DIR: "/custom/dxil" }, mode: "real-shader" });
    expect(custom.targets[2]?.env).toEqual({ ARK_DXIL_SPIRV_LIB_DIR: "/custom/dxil" });
  });

  test("parseBuildLiveDllsArgs: defaults to cutover, both --seed-from forms, modes, malformed fails closed", () => {
    expect(parseBuildLiveDllsArgs([])).toEqual({ dryRun: false, seedFrom: null, json: false, mode: "cutover" });
    expect(parseBuildLiveDllsArgs(["--dry-run", "--json"])).toEqual({ dryRun: true, seedFrom: null, json: true, mode: "cutover" });
    expect(parseBuildLiveDllsArgs(["--seed-from", "/main"])).toEqual({ dryRun: false, seedFrom: "/main", json: false, mode: "cutover" });
    expect(parseBuildLiveDllsArgs(["--seed-from=/main"])).toEqual({ dryRun: false, seedFrom: "/main", json: false, mode: "cutover" });
    expect(parseBuildLiveDllsArgs(["--cutover"]).mode).toBe("cutover");
    expect(parseBuildLiveDllsArgs(["--real-shader"]).mode).toBe("real-shader");
    expect(() => parseBuildLiveDllsArgs(["--cutover", "--real-shader"])).toThrow(/mutually exclusive/);
    expect(() => parseBuildLiveDllsArgs(["--seed-from"])).toThrow(/--seed-from requires/);
    expect(() => parseBuildLiveDllsArgs(["--seed-from", "--dry-run"])).toThrow(/--seed-from requires/);
    expect(() => parseBuildLiveDllsArgs(["--bogus"])).toThrow(/unexpected argument/);
  });

  test("seed copy plan: only loader+stream, only unchanged crates with present sources, never self/internal", () => {
    const copies = planSeedCopies("/repo", "/main", { exists: () => true, hasDiff: () => false });
    expect(copies.map((c) => c.id)).toEqual(["asa_client_loader", "asa_client_stream"]);
    expect(copies[0]?.from).toBe(path.join(path.resolve("/main"), "client/target/release/asa_client_loader.dll"));
    expect(copies[0]?.to).toBe(path.join(path.resolve("/repo"), "client/target/release/asa_client_loader.dll"));
    // Changed crate is not seeded.
    expect(planSeedCopies("/repo", "/main", { exists: () => true, hasDiff: (d) => d.includes("client-stream") }).map((c) => c.id)).toEqual(["asa_client_loader"]);
    // Missing source binary is not seeded; unknown diff (default probe) seeds nothing.
    expect(planSeedCopies("/repo", "/main", { exists: () => false, hasDiff: () => false })).toEqual([]);
    expect(planSeedCopies("/repo", "/main")).toEqual([]);
    // No seed root / seeding from itself never copies.
    expect(planSeedCopies("/repo", null, { exists: () => true, hasDiff: () => false })).toEqual([]);
    expect(planSeedCopies("/repo", "/repo", { exists: () => true, hasDiff: () => false })).toEqual([]);
    // Plan marks seeded targets so the runner skips their builds.
    const plan = buildLiveDllsPlan("/repo", { env: {}, seedFrom: "/main", exists: () => true, hasDiff: () => false, mode: "real-shader" });
    expect(plan.targets.map((t) => t.seeded)).toEqual([true, false, false, true]);
    expect(plan.seedCopies).toHaveLength(2);
  });

  test("mainCheckoutPath is the first worktree-list entry", () => {
    const wts = parseWorktreeListPorcelain("worktree /main\nHEAD aaa\nbranch refs/heads/main\n\nworktree /wt\nHEAD bbb\nbranch refs/heads/t3/x\n");
    expect(mainCheckoutPath(wts)).toBe("/main");
    expect(mainCheckoutPath([])).toBeNull();
  });

  test("CLI --dry-run prints the exact 4 target paths and no --target, without building", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    const dry = run("build-live-dlls", "--real-shader", "--dry-run");
    expect(dry.exitCode).toBe(0);
    const out = dry.stdout.toString();
    for (const name of ["asa_client_loader.dll", "asa_client_prof.dll", "ark_vk_pipeline.dll", "asa-client-stream.exe"]) {
      expect(out).toContain(name);
      expect(out).toContain(`${path.sep}target${path.sep}release${path.sep}${name}`);
    }
    expect(out).not.toContain("--target");
    const json = run("build-live-dlls", "--real-shader", "--dry-run", "--json", "--seed-from", cwd);
    expect(json.exitCode).toBe(0);
    const plan = JSON.parse(json.stdout.toString());
    expect(plan.outputs).toHaveLength(4);
    expect(plan.seedCopies).toEqual([]); // seeding from this checkout itself is a no-op
    expect(plan.targets.flatMap((t: { argv: string[] }) => t.argv)).not.toContain("--target");
    expect(plan.targets[2].env.ARK_DXIL_SPIRV_LIB_DIR).toContain(path.join(".cache", "openark", "dxil-spirv-win64-lib"));
    const help = run("build-live-dlls", "--help");
    expect(help.exitCode).toBe(0);
    expect(help.stdout.toString()).toContain("build-live-dlls");
  });

  test("cutover set is the default: exact 5 outputs, exact host/replay cargo argv, never --target", () => {
    expect(LIVE_DLL_TARGETS).toBe(REAL_SHADER_LIVE_DLL_TARGETS);
    expect(CUTOVER_LIVE_DLL_TARGETS.map((t) => t.output)).toEqual([
      "client/target/release/asa_client_loader.dll",
      "client/target/release/asa_client_prof.dll",
      "client/renderer/target/release/ark_renderer_host.dll",
      "client/renderer/target/release/ark_vk_replay.exe",
      "asa-render/client-stream/target/release/asa-client-stream.exe",
    ]);
    const plan = buildLiveDllsPlan("/repo", { env: {}, homeDir: "/home/test" });
    expect(plan.mode).toBe("cutover");
    expect(plan.outputs).toHaveLength(5);
    for (const t of plan.targets) {
      expect(t.argv).not.toContain("--target");
      expect(t.argv.join(" ")).not.toContain("--target");
      expect(t.argv.slice(0, 3)).toEqual(["cargo", "build", "--release"]);
    }
    expect(plan.targets[2]?.argv).toEqual(["cargo", "build", "--release", "-p", "ark-renderer-host", "--lib", "--manifest-path", "client/renderer/Cargo.toml"]);
    expect(plan.targets[3]?.argv).toEqual(["cargo", "build", "--release", "-p", "ark-vk-renderer", "--bin", "ark_vk_replay", "--manifest-path", "client/renderer/Cargo.toml"]);
    // No pipeline target in cutover mode, so no DXIL env is injected there.
    expect(plan.targets.every((t) => t.env.ARK_DXIL_SPIRV_LIB_DIR === undefined)).toBe(true);
    const explicit = buildLiveDllsPlan("/repo", { env: {}, mode: "cutover" });
    expect(explicit.mode).toBe("cutover");
    expect(explicit.outputs).toEqual(plan.outputs);
    // Cutover seeding: loader + host + replay + stream are seedable; prof is not.
    const seeded = buildLiveDllsPlan("/repo", { env: {}, seedFrom: "/main", exists: () => true, hasDiff: () => false, mode: "cutover" });
    expect(seeded.targets.map((t) => t.seeded)).toEqual([true, false, true, true, true]);
    expect(seeded.seedCopies.map((c) => c.id)).toEqual(["asa_client_loader", "ark_renderer_host", "ark_vk_replay", "asa_client_stream"]);
  });

  test("CLI --cutover --dry-run (and default) prints the 5 cutover paths and no --target, without building", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    for (const extra of [["--cutover"], []]) {
      const dry = run("build-live-dlls", ...extra, "--dry-run");
      expect(dry.exitCode).toBe(0);
      const out = dry.stdout.toString();
      for (const name of ["asa_client_loader.dll", "asa_client_prof.dll", "ark_renderer_host.dll", "ark_vk_replay.exe", "asa-client-stream.exe"]) {
        expect(out).toContain(name);
      }
      expect(out).toContain(`${path.sep}client${path.sep}renderer${path.sep}target${path.sep}release${path.sep}ark_renderer_host.dll`);
      expect(out).toContain(`${path.sep}client${path.sep}renderer${path.sep}target${path.sep}release${path.sep}ark_vk_replay.exe`);
      expect(out).not.toContain("--target");
      expect(out).not.toContain("ark_vk_pipeline.dll");
    }
    const json = run("build-live-dlls", "--cutover", "--dry-run", "--json", "--seed-from", cwd);
    expect(json.exitCode).toBe(0);
    const plan = JSON.parse(json.stdout.toString());
    expect(plan.mode).toBe("cutover");
    expect(plan.outputs).toHaveLength(5);
    expect(plan.seedCopies).toEqual([]);
    expect(plan.targets.flatMap((t: { argv: string[] }) => t.argv)).not.toContain("--target");
    expect(plan.targets[2].argv).toEqual(["cargo", "build", "--release", "-p", "ark-renderer-host", "--lib", "--manifest-path", "client/renderer/Cargo.toml"]);
    expect(plan.targets[3].argv).toEqual(["cargo", "build", "--release", "-p", "ark-vk-renderer", "--bin", "ark_vk_replay", "--manifest-path", "client/renderer/Cargo.toml"]);
  });
});

describe("north-star-check", () => {
  const validCargo = `[workspace]\nmembers = [\n    "crates/ark-vk-renderer",\n    "crates/ark-renderer-host",\n]\n`;
  const validNorthStar = "# OpenARK North Star Contract\n\n1. **`200+ FPS` (`<= 5.0 ms` GPU frame time)**\n";

  function fixture(opts: { northStar?: string | null; cargo?: string | null; renderDev?: boolean } = {}): string {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-northstar-"));
    if (opts.northStar !== null) writeFileSync(path.join(root, "AGENTS.md"), opts.northStar ?? validNorthStar);
    const asa = path.join(root, "asa-render"); mkdirSync(asa, { recursive: true }); mkdirSync(path.join(root, "client", "renderer"), { recursive: true });
    if (opts.cargo !== null) writeFileSync(path.join(root, "client", "renderer", "Cargo.toml"), opts.cargo ?? validCargo);
    if (opts.renderDev !== false) {
      const prof = path.join(root, "client", "crates", "asa-client-prof");
      mkdirSync(prof, { recursive: true });
      writeFileSync(path.join(prof, "render-dev.ts"), "export {};\n");
    }
    return root;
  }

  function withFixture(opts: Parameters<typeof fixture>[0], fn: (root: string) => void) {
    const root = fixture(opts);
    try {
      fn(root);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  test("valid fixture passes every check with no violations", () => {
    withFixture({}, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(true);
      expect(report.violations).toEqual([]);
      expect(report.checks.map((c) => c.id)).toEqual(["north-star-floor", "ark-vk-renderer-member", "ark-renderer-host-member", "render-dev-exists"]);
      expect(report.checks.every((c) => c.ok)).toBe(true);
    });
  });

  test("missing NORTH_STAR.md fails closed on north-star-floor only", () => {
    withFixture({ northStar: null }, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "north-star-floor")?.ok).toBe(false);
      expect(report.violations).toHaveLength(1);
      expect(report.violations[0]).toContain("north-star-floor");
    });
  });

  test("NORTH_STAR.md without the 200+ FPS / <= 5.0 ms floor text fails closed", () => {
    withFixture({ northStar: "# just vibes\n" }, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(false);
      const check = report.checks.find((c) => c.id === "north-star-floor");
      expect(check?.ok).toBe(false);
      expect(check?.detail).toContain("200+ FPS");
      expect(check?.detail).toContain("<= 5.0 ms");
    });
  });

  test("missing ark-vk-renderer / ark-renderer-host workspace members fail closed per-crate", () => {
    expect(NORTH_STAR_REQUIRED_MEMBERS).toEqual(["crates/ark-vk-renderer", "crates/ark-renderer-host"]);
    withFixture({ cargo: `[workspace]\nmembers = [\n    "crates/ark-renderer-host",\n]\n` }, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "ark-vk-renderer-member")?.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "ark-renderer-host-member")?.ok).toBe(true);
      expect(report.violations).toHaveLength(1);
    });
    withFixture({ cargo: `[workspace]\nmembers = [\n    "crates/ark-vk-renderer",\n]\n` }, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "ark-vk-renderer-member")?.ok).toBe(true);
      expect(report.checks.find((c) => c.id === "ark-renderer-host-member")?.ok).toBe(false);
      expect(report.violations).toHaveLength(1);
    });
    withFixture({ cargo: null }, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(false);
      expect(report.checks.filter((c) => c.id.endsWith("-member")).every((c) => !c.ok)).toBe(true);
      expect(report.violations).toHaveLength(2);
    });
  });

  test("missing render-dev.ts fails closed on render-dev-exists only", () => {
    withFixture({ renderDev: false }, (root) => {
      const report = checkNorthStar(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "render-dev-exists")?.ok).toBe(false);
      expect(report.violations).toHaveLength(1);
      expect(report.violations[0]).toContain("render-dev.ts");
    });
  });

  test("pure injected exists/readFile probes: empty root fails every check", () => {
    const report = checkNorthStar("/nope", { exists: () => false, readFile: () => "" });
    expect(report.ok).toBe(false);
    expect(report.checks).toHaveLength(4);
    expect(report.violations).toHaveLength(4);
  });

  test("CLI --json emits ok/checks/violations with exit code matching ok; --help works", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    const live = run("north-star-check", "--json");
    const report = JSON.parse(live.stdout.toString());
    expect(typeof report.ok).toBe("boolean");
    expect(report.checks.map((c: { id: string }) => c.id)).toEqual(["north-star-floor", "ark-vk-renderer-member", "ark-renderer-host-member", "render-dev-exists"]);
    expect(report.violations).toEqual(report.checks.filter((c: { ok: boolean }) => !c.ok).map((c: { id: string; detail: string }) => `${c.id}: ${c.detail}`));
    expect(live.exitCode).toBe(report.ok ? 0 : 1);

    const plain = run("north-star-check");
    expect(plain.exitCode).toBe(report.ok ? 0 : 1);
    expect(plain.stdout.toString()).toContain(report.ok ? "NORTH-STAR-CHECK PASS" : "NORTH-STAR-CHECK FAIL");

    const help = run("north-star-check", "--help");
    expect(help.exitCode).toBe(0);
    expect(help.stdout.toString()).toContain("north-star-check");

    const bad = run("north-star-check", "--bogus");
    expect(bad.exitCode).toBe(2);
  });
});

describe("hygiene-check", () => {
  function hygieneFixture(mutate?: (root: string) => void): string {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-hygiene-"));
    const write = (rel: string, text: string) => {
      const p = path.join(root, rel);
      mkdirSync(path.dirname(p), { recursive: true });
      writeFileSync(p, text);
    };
    for (const doc of HYGIENE_DOC_FILES) write(doc, "# clean\n");
    for (const f of HYGIENE_ENFORCED_FILES) write(f, "export {};\n");
    mutate?.(root);
    return root;
  }
  function withHygieneFixture(mutate: ((root: string) => void) | undefined, fn: (root: string) => void) {
    const root = hygieneFixture(mutate);
    try { fn(root); } finally { rmSync(root, { recursive: true, force: true }); }
  }
  const writeRel = (root: string, rel: string, text: string) => {
    const p = path.join(root, rel);
    mkdirSync(path.dirname(p), { recursive: true });
    writeFileSync(p, text);
  };

  test("clean fixture passes with no violations; absent enforced dirs are skipped", () => {
    withHygieneFixture(undefined, (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(true);
      expect(report.violations).toEqual([]);
      for (const dir of HYGIENE_ENFORCED_DIRS) {
        expect(report.checks.find((c) => c.id === `line-limit-dir:${dir}`)?.detail).toContain("not present yet (skipped)");
      }
    });
  });

  test("banned stale phrase in a scanned doc fails closed", () => {
    withHygieneFixture((root) => writeRel(root, "README.md", "the first live ASA pass-by-pass Vulkan proof\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "doc-drift:README.md")?.ok).toBe(false);
      expect(report.violations.join("\n")).toContain("pass-by-pass Vulkan proof");
    });
  });

  test(">1,000-line .rs in an enforced dir fails; generated/ files are skipped", () => {
    const big = Array.from({ length: HYGIENE_MAX_LINES + 1 }, () => "// x").join("\n");
    withHygieneFixture((root) => writeRel(root, `${HYGIENE_ENFORCED_DIRS[0]}/big.rs`, big), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.violations.join("\n")).toContain(`exceeds ${HYGIENE_MAX_LINES}-line limit`);
      expect(report.violations.join("\n")).toContain("big.rs");
    });
    withHygieneFixture((root) => writeRel(root, `${HYGIENE_ENFORCED_DIRS[0]}/generated/big.rs`, big), (root) => {
      expect(checkHygiene(root).ok).toBe(true);
    });
  });

  test("repo-wide ratchet: new oversize file fails, baselined file may shrink but not grow", () => {
    const lines = (n: number) => Array.from({ length: n }, () => "// x").join("\n");
    const f = "ark-render/crates/x/src/big.rs";
    const baseline = (ceiling: number) => JSON.stringify({ [f]: ceiling });
    withHygieneFixture((root) => writeRel(root, f, lines(HYGIENE_MAX_LINES + 5)), (root) => {
      expect(checkHygiene(root).violations.join("\n")).toContain("new oversize file");
    });
    withHygieneFixture((root) => { writeRel(root, f, lines(1200)); writeRel(root, "tools/hygiene-oversize-baseline.json", baseline(1300)); }, (root) => {
      expect(checkHygiene(root).ok).toBe(true);
    });
    withHygieneFixture((root) => { writeRel(root, f, lines(1400)); writeRel(root, "tools/hygiene-oversize-baseline.json", baseline(1300)); }, (root) => {
      expect(checkHygiene(root).violations.join("\n")).toContain("grew past its baseline ceiling 1300");
    });
    withHygieneFixture((root) => { writeRel(root, f, lines(900)); writeRel(root, "tools/hygiene-oversize-baseline.json", baseline(1300)); }, (root) => {
      expect(checkHygiene(root).violations.join("\n")).toContain("drop it from tools/hygiene-oversize-baseline.json");
    });
    withHygieneFixture((root) => writeRel(root, "tools/hygiene-oversize-baseline.json", baseline(1300)), (root) => {
      expect(checkHygiene(root).violations.join("\n")).toContain("baseline lists missing file(s)");
    });
  });

  test("rails ratchet: at-ceiling passes, growth/unbaselined fail, stale fails", () => { const f = "asa-render/crates/x/src/a.rs", one = "let _ = core::mem::transmute::<u8, u8>(0);\n", rb = (n: number) => JSON.stringify({ [f]: { transmute: n } }), base = "tools/hygiene-rails-baseline.json"; // compact: this file sits under the 1,000-line ratchet
    withHygieneFixture((root) => { writeRel(root, f, one); writeRel(root, base, rb(1)); }, (root) => expect(checkHygiene(root).ok).toBe(true));
    withHygieneFixture((root) => { writeRel(root, f, one + one); writeRel(root, base, rb(1)); }, (root) => { const r = checkHygiene(root); expect(r.violations.join("\n")).toContain("transmute count 2 exceeds ceiling 1"); expect(formatHygieneActionPlan(r)).toContain(`[rails:${f}] transmute count 2 exceeds ceiling 1`); expect(formatHygieneActionPlan(r)).toContain("Replace with helpers/game-toolkit (GamePtr/GameFn/OrigSlot)"); });
    withHygieneFixture((root) => writeRel(root, f, one), (root) => expect(checkHygiene(root).violations.join("\n")).toContain("transmute count 1 exceeds ceiling 0"));
    for (const setup of [0, 1]) withHygieneFixture((root) => { if (setup === 0) writeRel(root, f, "let _ = 0;\n"); writeRel(root, base, rb(setup === 0 ? 2 : 1)); }, (root) => expect(checkHygiene(root).violations.join("\n")).toContain("ratchet:stale-rails-baseline"));
  }); test("rails: helpers/games/test exempt; counter units; tighten lowers and drops", () => {
    const slop = "let _ = core::mem::transmute::<u8, u8>(0); let _ = x as *const u8;\n"; for (const p of ["helpers/game-toolkit/src/a.rs", "games/ascended/x/src/a.rs", "asa-render/crates/x/tests/a.rs", "asa-render/crates/x/src/a_tests.rs", "asa-render/crates/x/src/test_a.rs"]) withHygieneFixture((root) => writeRel(root, p, slop), (root) => expect(checkHygiene(root).ok).toBe(true));
    expect(countRailPatterns("// transmute as *const < 0x10000\nlet a = core::mem::transmute::<u8, u8>(0); let b = transmute_copy::<u8>(0);\nlet p = x as *const u8; let q = y as *mut u8;\nif (a < 0x10000 && b >= 0x10000 && c > 0x10000) {}\n   // transmute as *mut < 0x10000\nlet c = core::mem::transmute::<u8, u8>(0);")).toEqual({ transmute: 3, ptr_cast: 2, validity_literal: 3 }); expect(isRailsExemptPath("asa-render/crates/x/tests/a.rs")).toBe(true); expect(isRailsExemptPath("asa-render/crates/x/src/a.rs")).toBe(false);
    const [a, b, c, m] = ["asa-render/crates/x/src/a.rs", "asa-render/crates/x/src/b.rs", "asa-render/crates/x/src/c.rs", "asa-render/crates/x/src/missing.rs"], one2 = "let _ = core::mem::transmute::<u8, u8>(0);\n"; withHygieneFixture((root) => { writeRel(root, a, one2); writeRel(root, b, one2 + one2 + one2); writeRel(root, c, "let _ = 0;\n"); writeRel(root, "tools/hygiene-rails-baseline.json", JSON.stringify({ [a]: { transmute: 5 }, [b]: { transmute: 1 }, [c]: { transmute: 2 }, [m]: { ptr_cast: 1 } })); }, (root) => { const r = tightenRailsBaseline(root); expect(r).toMatchObject({ before: 4, after: 2 }); expect(r.removed).toContain(c); expect(JSON.parse(readFileSync(path.join(root, "tools/hygiene-rails-baseline.json"), "utf8"))).toEqual({ [a]: { transmute: 1 }, [b]: { transmute: 1 } }); expect(checkHygiene(root).violations.join("\n")).toContain("transmute count 3 exceeds ceiling 1"); });
  });

  test("stray docs/ or nested AGENTS.md fails closed on root-docs-only", () => {
    withHygieneFixture((root) => writeRel(root, "docs/EXTRA.md", "# stray\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "root-docs-only")?.ok).toBe(false);
      expect(report.violations.join("\n")).toContain("docs/EXTRA.md");
    });
    withHygieneFixture((root) => writeRel(root, "asa-render/AGENTS.md", "# nested\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.violations.join("\n")).toContain("asa-render/AGENTS.md");
    });
  });

  test("failed report formats Fix these / How to do that with concrete steps; clean report is ALL GATES PASS", () => {
    const big = Array.from({ length: HYGIENE_MAX_LINES + 1 }, () => "// x").join("\n");
    withHygieneFixture((root) => {
      writeRel(root, "docs/EXTRA.md", "# stray\n");
      writeRel(root, "README.md", "pass-by-pass Vulkan proof\n");
      writeRel(root, `${HYGIENE_ENFORCED_DIRS[0]}/big.rs`, big);
    }, (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      const plan = formatHygieneActionPlan(report);
      expect(plan.startsWith("Fix these:\n1. ")).toBe(true);
      expect(plan).toContain("[root-docs-only] stray markdown docs/EXTRA.md");
      expect(plan).toContain("git rm docs/EXTRA.md");
      expect(plan).toContain('Edit README.md -> remove banned phrase "pass-by-pass Vulkan proof"');
      expect(plan).toContain(`Split ${HYGIENE_ENFORCED_DIRS[0]}/big.rs (${HYGIENE_MAX_LINES + 1} lines) into cohesive domain modules <= ${HYGIENE_MAX_LINES} lines`);
      expect(plan).toContain("\nHow to do that:\n1. ");
      const capped = formatHygieneActionPlan(report, 1);
      expect(capped).not.toContain("2. [");
      expect(capped).toContain("git rm docs/EXTRA.md");
    });
    withHygieneFixture(undefined, (root) => {
      const plan = formatHygieneActionPlan(checkHygiene(root));
      expect(plan).toContain("ALL GATES PASS");
      expect(plan).not.toContain("Fix these:");
    });
  });

  test("CLI --json on the real repo passes; --help works; --bogus fails", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    const live = run("hygiene-check", "--json");
    const report = JSON.parse(live.stdout.toString());
    expect(report.ok).toBe(true);
    expect(live.exitCode).toBe(0);
    expect(run("hygiene-check", "--help").stdout.toString()).toContain("hygiene-check");
    expect(run("hygiene-check", "--bogus").exitCode).toBe(2);
  });
});

describe("release", () => {
  test("semver bump: first tag is v0.1.0, then patch/minor from the latest vX.Y.Z", () => {
    expect(parseVersionTag(" v1.2.3 ")).toEqual({ major: 1, minor: 2, patch: 3 });
    expect(parseVersionTag("v1.2")).toBeNull();
    expect(parseVersionTag("v1.2.3-beta")).toBeNull();
    expect(parseVersionTag("1.2.3")).toBeNull();
    expect(computeNextReleaseTag(null, "patch")).toBe("v0.1.0");
    expect(computeNextReleaseTag(null, "minor")).toBe("v0.1.0");
    expect(computeNextReleaseTag("", "patch")).toBe("v0.1.0");
    expect(computeNextReleaseTag("v0.1.0", "patch")).toBe("v0.1.1");
    expect(computeNextReleaseTag("v0.1.0", "minor")).toBe("v0.2.0");
    expect(computeNextReleaseTag("v1.2.3", "patch")).toBe("v1.2.4");
    expect(computeNextReleaseTag("v1.2.3", "minor")).toBe("v1.3.0");
    expect(() => computeNextReleaseTag("release-1", "patch")).toThrow(/invalid latest release tag/);
    expect(() => computeNextReleaseTag("v1.2.3", "major" as never)).toThrow(/invalid release bump/);
  });

  test("latestReleaseTag picks the highest strict vX.Y.Z and ignores everything else", () => {
    expect(latestReleaseTag(["v0.9.9", "v1.0.0", "v0.10.0", "nightly", "v9.9.9-beta", "  v1.0.1  ", "v1.0"])).toBe("v1.0.1");
    expect(latestReleaseTag([])).toBeNull();
    expect(latestReleaseTag(["nope", "v2"])).toBeNull();
  });

  test("formatSha256Manifest emits the standard two-space sha256sum line", () => {
    const sha = "AB".repeat(32);
    expect(formatSha256Manifest(sha)).toBe(`${sha.toLowerCase()}  OpenARK.exe\n`);
    expect(formatSha256Manifest(` ${sha} `, "OpenARK.exe")).toBe(`${sha.toLowerCase()}  OpenARK.exe\n`);
    expect(() => formatSha256Manifest("abc")).toThrow(/invalid SHA-256/);
    expect(() => formatSha256Manifest("zz".repeat(32))).toThrow(/invalid SHA-256/);
    expect(() => formatSha256Manifest(sha, "dir/OpenARK.exe")).toThrow(/invalid manifest filename/);
    expect(() => formatSha256Manifest(sha, "bad name.exe")).toThrow(/invalid manifest filename/);
  });

  test("isCleanGitTree is true only for empty porcelain status", () => {
    expect(isCleanGitTree("")).toBe(true);
    expect(isCleanGitTree("\n")).toBe(true);
    expect(isCleanGitTree(" M tools/openark.ts\n")).toBe(false);
    expect(isCleanGitTree("?? new-file\n")).toBe(false);
  });

  test("rehearsal vs publish: dry-run, --rehearsal and non-main never publish; live main demands clean+gh", () => {
    const base = { bump: "minor" as const, latestTag: "v0.1.0", headSha: "abc1234", clean: true, ghReady: true };
    expect(releaseMode({ branch: "main" })).toBe("publish");
    expect(releaseMode({ branch: "main", dryRun: true })).toBe("rehearsal");
    expect(releaseMode({ branch: "main", rehearsal: true })).toBe("rehearsal");
    expect(releaseMode({ branch: "t3/topic" })).toBe("rehearsal");
    expect(releaseMode({ branch: "HEAD" })).toBe("rehearsal");
    expect(releaseMode({ branch: null })).toBe("rehearsal");

    const live = planRelease({ ...base, branch: "main" });
    expect(live).toMatchObject({ mode: "publish", rehearsal: false, nextTag: "v0.2.0", errors: [] });
    expect(live.workflowCommand).toBe("gh workflow run release.yml --ref main -f bump=minor -f dry_run=false");
    expect(live.publishCommand).toBe(live.workflowCommand);

    const blocked = planRelease({ ...base, branch: "main", clean: false, ghReady: false });
    expect(blocked.mode).toBe("publish");
    expect(blocked.errors).toEqual(["git working tree is not clean", "gh CLI not found on PATH"]);

    const preview = planRelease({ ...base, branch: "main", clean: false, ghReady: false, dryRun: true });
    expect(preview).toMatchObject({ mode: "rehearsal", rehearsal: true, errors: [] });
    expect(preview.workflowCommand).toContain("dry_run=true");
    expect(preview.publishCommand).toContain("dry_run=false");

    const offMain = planRelease({ ...base, branch: "t3/topic" });
    expect(offMain.mode).toBe("rehearsal");
    expect(offMain.errors).toEqual([]);
  });

  test("CLI --dry-run prints next tag, commit SHA and workflow command without mutating anything", () => {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const run = (...args: string[]) => Bun.spawnSync([process.execPath, script, ...args], { cwd });
    const dry = run("release", "--bump", "minor", "--dry-run", "--json");
    expect(dry.exitCode).toBe(0);
    const plan = JSON.parse(dry.stdout.toString());
    expect(plan.nextTag).toMatch(/^v\d+\.\d+\.\d+$/);
    expect(plan.headSha).toMatch(/^[0-9a-f]{40}$/);
    expect(plan.mode).toBe("rehearsal");
    expect(plan.workflowCommand).toContain("gh workflow run release.yml");
    expect(plan.workflowCommand).toContain("bump=minor");
    expect(plan.workflowCommand).toContain("dry_run=true");
    expect(plan.publishCommand).toContain("dry_run=false");

    const patched = run("release", "--bump=patch", "--dry-run");
    expect(patched.exitCode).toBe(0);
    expect(patched.stdout.toString()).toContain("next tag:");

    const bad = run("release", "--bump", "major", "--dry-run");
    expect(bad.exitCode).toBe(2);

    const help = run("release", "--help");
    expect(help.exitCode).toBe(0);
    expect(help.stdout.toString()).toContain("release");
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

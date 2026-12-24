// openark.test.ts — tests for tools/openark.ts (no network, no cargo).
import { describe, expect, test } from "bun:test";
import { copyFileSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { CAPABILITY_COMMAND_SOURCES, CAPABILITY_MAP_HEADING, countRailPatterns, countStringHeuristicContains, formatHygieneActionPlan, isHeuristicsScopedPath, isRailsExemptPath, tightenHeuristicsBaseline, tightenRailsBaseline } from "./openark-hygiene.ts";
import { DEFAULT_MIN_AGE_MIN, FAST_CHECK_MANIFESTS, REGISTRY, shortHelp, unknownCommandMessage, checkHygiene, compileSearch, computeNextReleaseTag, dirSizeBytes, fastCheckCommands, findArtifacts, findMatchesInText, formatSha256Manifest, isCleanGitTree, isPatchEquivalent, latestReleaseTag, openarkRoots, readDispatchFlags, parseMergedBranches, parsePruneWorktreesArgs, parseSymbols, parseVersionTag, parseWorktreeListPorcelain, pickRepo, planRelease, releaseMode, selectPrunableWorktrees, summarizeCargoOutput, verifyCommands, worktreeAgeMs, HYGIENE_DOC_FILES, type WorktreeEntry } from "./openark.ts";

/** Drives real git + bun processes end to end (~5-10 s on Windows, more while cargo builds); bun's 5 s default fails it. */
const REAL_GIT_MS = 60_000;

test("handoff lists and reads ephemeral handoff docs with --list, <slug>, and --json", () => {
  const temp = mkdtempSync(path.join(os.tmpdir(), "openark-handoff-"));
  const cliTools = path.join(temp, "cli", "tools");
  const script = path.join(cliTools, "openark.ts");
  const docs = path.join(temp, "handoffs");
  const env = { ...process.env, OPENARK_HANDOFF_DIR: docs };
  const handoff = (...args: string[]) => {
    const result = Bun.spawnSync([process.execPath, script, "handoff", ...args], { cwd: cliTools, env });
    return { code: result.exitCode, out: result.stdout.toString(), err: result.stderr.toString() };
  };
  try {
    mkdirSync(cliTools, { recursive: true });
    for (const file of ["openark.ts", "openark-handoff.ts", "openark-ops.ts", "openark-shared.ts", "openark-hygiene.ts", "openark-native.ts", "offset-lint.ts", "stock-drift.ts"]) {
      copyFileSync(fileURLToPath(new URL(file, import.meta.url)), path.join(cliTools, file));
    }
    const panelDistDst = path.join(temp, "cli", "ark-render", "tools", "lib", "panel-dist.ts");
    mkdirSync(path.dirname(panelDistDst), { recursive: true });
    copyFileSync(fileURLToPath(new URL("../ark-render/tools/lib/panel-dist.ts", import.meta.url)), panelDistDst);
    mkdirSync(docs, { recursive: true });
    writeFileSync(path.join(docs, "nightly-parity.md"), "# Nightly parity\nOWNED FILES: tools/parity/**\n");

    const listJson = handoff("--list", "--json");
    expect(listJson.code).toBe(0);
    const listed = JSON.parse(listJson.out);
    expect(listed.dir).toBe(docs);
    expect(listed.handoffs.map((h: { slug: string }) => h.slug)).toEqual(["nightly-parity"]);
    expect(listed.note).toContain("inline prompt");

    const readJson = handoff("nightly-parity", "--json");
    expect(readJson.code).toBe(0);
    expect(JSON.parse(readJson.out)).toMatchObject({
      slug: "nightly-parity",
      text: expect.stringContaining("OWNED FILES: tools/parity/**"),
    });

    const readPlain = handoff("nightly-parity");
    expect(readPlain.code).toBe(0);
    expect(readPlain.out).toContain("# Nightly parity");

    const listPlain = handoff("--list");
    expect(listPlain.code).toBe(0);
    expect(listPlain.out).toContain("nightly-parity");
    expect(listPlain.out).toContain("inline prompt");

    const missing = handoff("nope", "--json");
    expect(missing.code).toBe(1);
    expect(JSON.parse(missing.out).error).toContain("no handoff doc");

    const traversal = handoff("../STATE", "--json");
    expect(traversal.code).toBe(2);
    expect(JSON.parse(traversal.out).error).toContain("invalid slug");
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
    expect(cmds[0]).not.toContain("RUSTFLAGS");
    expect(cmds[1]).not.toContain("RUSTFLAGS");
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

  test("isPatchEquivalent: all '-' cherry lines are landed; empty, mixed, or '+' lines fail closed", () => {
    expect(isPatchEquivalent("- aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n- bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n")).toBe(true);
    expect(isPatchEquivalent("- aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n")).toBe(true);
    expect(isPatchEquivalent("+ aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")).toBe(false);
    expect(isPatchEquivalent("+ aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n- bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n")).toBe(false);
    expect(isPatchEquivalent("")).toBe(false);
    expect(isPatchEquivalent("  \n")).toBe(false);
  });

  test("CLI prunes a cherry-picked worker branch that is patch-equivalent on main", () => {
    const temp = mkdtempSync(path.join(os.tmpdir(), "openark-prune-cherry-"));
    const repo = path.join(temp, "repo");
    const wt = path.join(temp, "worker-wt");
    const script = fileURLToPath(new URL("openark.ts", import.meta.url));
    const git = (cwd: string, ...a: string[]) => {
      const r = Bun.spawnSync(["git", ...a], { cwd });
      if (r.exitCode !== 0) throw new Error(`git ${a.join(" ")}: ${r.stderr.toString()}`);
      return r.stdout.toString();
    };
    const prune = (...a: string[]) => {
      const r = Bun.spawnSync([process.execPath, script, "prune-worktrees", ...a], { cwd: repo });
      return { code: r.exitCode, out: JSON.parse(r.stdout.toString()), err: r.stderr.toString() };
    };
    try {
      mkdirSync(repo);
      git(repo, "init", "-q", "-b", "main");
      git(repo, "config", "user.name", "OpenARK test");
      git(repo, "config", "user.email", "test@example.invalid");
      const noHooks = path.join(temp, "no-hooks");
      mkdirSync(noHooks, { recursive: true });
      git(repo, "config", "core.hooksPath", noHooks);
      writeFileSync(path.join(repo, "f.txt"), "base\n");
      git(repo, "add", "-A");
      git(repo, "commit", "-qm", "base");
      git(repo, "worktree", "add", "-q", "-b", "t3/worker", wt);
      writeFileSync(path.join(wt, "g.txt"), "worker\n");
      git(wt, "add", "-A");
      git(wt, "commit", "-qm", "worker change");
      git(repo, "cherry-pick", "--no-commit", "t3/worker");
      git(repo, "commit", "-qm", "landed cherry copy");
      expect(git(repo, "branch", "--merged", "main")).not.toContain("t3/worker");
      expect(git(repo, "cherry", "main", "t3/worker")).toMatch(/^- /m);

      const dry = prune("--json", "--branch", "t3/worker");
      expect(dry.code).toBe(0);
      expect(dry.out).toMatchObject({ branchOnly: "t3/worker", count: 1 });
      expect(dry.out.prunable[0].branch).toBe("t3/worker");

      const applied = prune("--json", "--apply", "--branch", "t3/worker");
      expect(applied.code).toBe(0);
      expect(applied.out.count).toBe(1);
      expect(applied.out.failures).toBeUndefined();
      expect(existsSync(wt)).toBe(false);
      expect(git(repo, "branch", "--list", "t3/worker").trim()).toBe("");
    } finally {
      rmSync(temp, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);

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
  }, REAL_GIT_MS);
});

describe("fast-check", () => {
  test("canonical --lib checks over installer + helpers + ark-render only (no ASA manifests), never toggling RUSTFLAGS", () => {
    expect(FAST_CHECK_MANIFESTS).toEqual([
      "helpers/game-toolkit/Cargo.toml",
      "installer/Cargo.toml",
      "ark-render/Cargo.toml",
    ]);
    const local = fastCheckCommands("/repo");
    expect(local).toHaveLength(3);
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
    expect(plan.argv).toHaveLength(3);
    expect(plan.argv.join(" ")).not.toContain("RUSTFLAGS");
    const help = run("prune-worktrees", "--help");
    expect(help.exitCode).toBe(0);
    expect(help.stdout.toString()).toContain("prune-worktrees");
  });
});

describe("hygiene-check", () => {
  const mapRow = (row: string) => `# clean\n\n${CAPABILITY_MAP_HEADING}\n\n| Side | Task | How | Code |\n|---|---|---|---|\n${row}\n\n## Next\n`;
  const CLEAN_README = mapRow("| Client | Run the tools | Automatic | `tools/openark.ts` |");
  function hygieneFixture(mutate?: (root: string) => void): string {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-hygiene-"));
    const write = (rel: string, text: string) => {
      const p = path.join(root, rel);
      mkdirSync(path.dirname(p), { recursive: true });
      writeFileSync(p, text);
    };
    for (const doc of HYGIENE_DOC_FILES) write(doc, doc === "README.md" ? CLEAN_README : "# clean\n");
    write("tools/openark.ts", "export {};\n"); // the clean README's capability row points here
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

  test("clean fixture passes with no violations", () => {
    withHygieneFixture(undefined, (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(true);
      expect(report.violations).toEqual([]);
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

  test("stale ember-router/ docs fail closed", () => {
    withHygieneFixture((root) => writeRel(root, "AGENTS.md", "Use parallel $0 Ember workers (ember-router/muse-ember-1.1, high).\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "doc-drift:AGENTS.md")?.ok).toBe(false);
      expect(report.violations.join("\n")).toContain("ember-router/");
    });
  });

  test("rails ratchet: at-ceiling passes, growth/unbaselined fail, stale fails", () => { const f = "ark-render/crates/x/src/a.rs", one = "let _ = core::mem::transmute::<u8, u8>(0);\n", rb = (n: number) => JSON.stringify({ [f]: { transmute: n } }), base = "tools/hygiene-rails-baseline.json";
    withHygieneFixture((root) => { writeRel(root, f, one); writeRel(root, base, rb(1)); }, (root) => expect(checkHygiene(root).ok).toBe(true));
    withHygieneFixture((root) => { writeRel(root, f, one + one); writeRel(root, base, rb(1)); }, (root) => { const r = checkHygiene(root); expect(r.violations.join("\n")).toContain("transmute count 2 exceeds ceiling 1"); expect(formatHygieneActionPlan(r)).toContain(`[rails:${f}] transmute count 2 exceeds ceiling 1`); expect(formatHygieneActionPlan(r)).toContain("Replace with helpers/game-toolkit (GamePtr/GameFn/OrigSlot)"); });
    withHygieneFixture((root) => writeRel(root, f, one), (root) => expect(checkHygiene(root).violations.join("\n")).toContain("transmute count 1 exceeds ceiling 0"));
    for (const setup of [0, 1]) withHygieneFixture((root) => { if (setup === 0) writeRel(root, f, "let _ = 0;\n"); writeRel(root, base, rb(setup === 0 ? 2 : 1)); }, (root) => expect(checkHygiene(root).violations.join("\n")).toContain("ratchet:stale-rails-baseline"));
  }); test("rails: helpers/games/test exempt; counter units; tighten lowers and drops", () => {
    const slop = "let _ = core::mem::transmute::<u8, u8>(0); let _ = x as *const u8;\n"; for (const p of ["helpers/game-toolkit/src/a.rs", "games/ascended/x/src/a.rs", "ark-render/crates/x/tests/a.rs", "ark-render/crates/x/src/a_tests.rs", "ark-render/crates/x/src/test_a.rs"]) withHygieneFixture((root) => writeRel(root, p, slop), (root) => expect(checkHygiene(root).ok).toBe(true));
    expect(countRailPatterns("// transmute as *const < 0x10000\nlet a = core::mem::transmute::<u8, u8>(0); let b = transmute_copy::<u8>(0);\nlet p = x as *const u8; let q = y as *mut u8;\nif (a < 0x10000 && b >= 0x10000 && c > 0x10000) {}\n   // transmute as *mut < 0x10000\nlet c = core::mem::transmute::<u8, u8>(0);")).toEqual({ transmute: 3, ptr_cast: 2, validity_literal: 3 }); expect(isRailsExemptPath("ark-render/crates/x/tests/a.rs")).toBe(true); expect(isRailsExemptPath("ark-render/crates/x/src/a.rs")).toBe(false);
    const [a, b, c, m] = ["ark-render/crates/x/src/a.rs", "ark-render/crates/x/src/b.rs", "ark-render/crates/x/src/c.rs", "ark-render/crates/x/src/missing.rs"], one2 = "let _ = core::mem::transmute::<u8, u8>(0);\n"; withHygieneFixture((root) => { writeRel(root, a, one2); writeRel(root, b, one2 + one2 + one2); writeRel(root, c, "let _ = 0;\n"); writeRel(root, "tools/hygiene-rails-baseline.json", JSON.stringify({ [a]: { transmute: 5 }, [b]: { transmute: 1 }, [c]: { transmute: 2 }, [m]: { ptr_cast: 1 } })); }, (root) => { const r = tightenRailsBaseline(root); expect(r).toMatchObject({ before: 4, after: 2 }); expect(r.removed).toContain(c); expect(JSON.parse(readFileSync(path.join(root, "tools/hygiene-rails-baseline.json"), "utf8"))).toEqual({ [a]: { transmute: 1 }, [b]: { transmute: 1 } }); expect(checkHygiene(root).violations.join("\n")).toContain("transmute count 3 exceeds ceiling 1"); });
  });

  test("heuristics ratchet: at-ceiling passes, growth/unbaselined/stale fail; tests/comments/exclusions", () => {
    const f = "games/evolved/ark-server/src/a.rs";
    const one = 'let a = name.contains("crate");\n';
    const hb = (n: number) => JSON.stringify({ [f]: n });
    const base = "tools/hygiene-heuristics-baseline.json";
    withHygieneFixture((root) => { writeRel(root, f, one); writeRel(root, base, hb(1)); }, (root) => expect(checkHygiene(root).ok).toBe(true));
    withHygieneFixture((root) => { writeRel(root, f, one + one); writeRel(root, base, hb(1)); }, (root) => {
      const r = checkHygiene(root);
      expect(r.violations.join("\n")).toContain("string-literal .contains count 2 exceeds ceiling 1");
      const plan = formatHygieneActionPlan(r);
      expect(plan).toContain(`[heuristics:${f}] string-literal .contains count 2 exceeds ceiling 1`);
      expect(plan).toContain("cdo_compiler token helpers");
    });
    withHygieneFixture((root) => writeRel(root, f, one), (root) => expect(checkHygiene(root).violations.join("\n")).toContain("string-literal .contains count 1 exceeds ceiling 0"));
    for (const setup of [0, 1]) withHygieneFixture((root) => {
      if (setup === 0) writeRel(root, f, "let _ = 0;\n");
      writeRel(root, base, setup === 0 ? hb(2) : hb(0));
    }, (root) => expect(checkHygiene(root).violations.join("\n")).toContain("ratchet:stale-heuristics-baseline"));

    const sample = [
      'let a = x.contains("foo"); let b = x.contains("bar");',
      "// x.contains(\"comment\")",
      '/// doc x.contains("doc")',
      "let c = x.contains('\\''); let d = x.contains('\\\\');",
      'let e = x.contains("::") || x.contains(".") || x.contains("/") || x.contains("\\\\");',
      "#[cfg(test)]",
      "mod tests {",
      '    fn t() { let x = y.contains("test"); }',
      "}",
      'let g = x.contains("after");',
    ].join("\n");
    expect(countStringHeuristicContains(sample)).toBe(3);
    expect(countStringHeuristicContains('let x = y.contains("r#ok");')).toBe(1);
    expect(isHeuristicsScopedPath(f)).toBe(true);
    for (const p of ["games/evolved/ark-server/src/tests.rs", "games/evolved/ark-server/src/a_test.rs", "games/evolved/ark-server/src/test_a.rs", "games/evolved/ark-server/tests/a.rs", "games/evolved/ark-server-abi/src/a.rs"]) expect(isHeuristicsScopedPath(p)).toBe(false);

    const [a, b, c, m] = ["games/evolved/ark-server/src/a.rs", "games/evolved/ark-server/src/b.rs", "games/evolved/ark-server/src/c.rs", "games/evolved/ark-server/src/missing.rs"];
    withHygieneFixture((root) => {
      writeRel(root, a, one);
      writeRel(root, b, one + one + one);
      writeRel(root, c, "let _ = 0;\n");
      writeRel(root, base, JSON.stringify({ [a]: 5, [b]: 1, [c]: 2, [m]: 1 }));
    }, (root) => {
      const r = tightenHeuristicsBaseline(root);
      expect(r).toMatchObject({ before: 4, after: 2 });
      expect(r.removed).toContain(c);
      expect(r.removed).toContain(m);
      expect(JSON.parse(readFileSync(path.join(root, base), "utf8"))).toEqual({ [a]: 1, [b]: 1 });
      expect(checkHygiene(root).violations.join("\n")).toContain("string-literal .contains count 3 exceeds ceiling 1");
    });
  });

  test("fstring: a hand-built FString over Rust memory outside ue/ fails with the fix; null, ue/ and comments pass", () => {
    const f = "ark-render/crates/ark-render/src/mod_panel.rs";
    const planted = "static EMPTY: [u16; 1] = [0];\nlet e = crate::ue::FString {\n    data: EMPTY.as_ptr().cast_mut(),\n    num: 1,\n    max: 1,\n};\n";
    withHygieneFixture((root) => writeRel(root, f, planted), (root) => {
      const r = checkHygiene(root);
      expect(r.violations.join("\n")).toContain(`${f}:2: hand-built FString over Rust memory (data: EMPTY.as_ptr().cast_mut())`);
      expect(formatHygieneActionPlan(r)).toContain("OwnedFString::new(s).into_by_value() for by-value FString params");
    });
    const fine = [
      "let a = FString { data: std::ptr::null_mut(), num: 0, max: 0 };",
      "let b = FString { num: 0, max: 0, data: core::ptr::null() };",
      "// FString { data: buf.as_mut_ptr(), num: 1, max: 1 } crashed",
      "let c = FakeFString { data: s.as_ptr() as usize, num: 5, max: 8 };",
    ].join("\n");
    withHygieneFixture((root) => {
      writeRel(root, f, fine);
      writeRel(root, "ark-render/crates/ark-render/src/ue/fstring.rs", "Self { data: buf.as_ptr().cast_mut(), num: 1, max: 1 }; FString { data, num: 1, max: 1 }");
    }, (root) => expect(checkHygiene(root).ok).toBe(true));
  });

  test("capability map: missing section, missing path, fake commands fail; real commands pass", () => {
    const sources = (root: string) => {
      writeRel(root, CAPABILITY_COMMAND_SOURCES.openark, `const R = [\n  { name: "dev", group: "run" },\n  { name: "vps", group: "server" },\n];\nconst I = {\n  "hygiene-check": { blurb: "x" },\n};\n`);
      writeRel(root, CAPABILITY_COMMAND_SOURCES.vps, `switch (sub) {\n    case "ship":\n    case "run":\n}\n`);
      writeRel(root, `${CAPABILITY_COMMAND_SOURCES.ark}/cmds/cluster.rs`, `const NAME: &'static str = "players";\n`);
      writeRel(root, `${CAPABILITY_COMMAND_SOURCES.ark}/cmds/mod.rs`, `    sh("restore-map", "x", &[], shell::restore_map),\n`);
      writeRel(root, `${CAPABILITY_COMMAND_SOURCES.exe}/mods.rs`, `const NAME: &'static str = "mods status";\n`);
      writeRel(root, CAPABILITY_COMMAND_SOURCES.exeFlags, `"--json" => {}\n`);
      writeRel(root, CAPABILITY_COMMAND_SOURCES.scripts, JSON.stringify({ scripts: { bench: "x" } }));
    };
    const failing = (row: string) => (root: string) => { sources(root); writeRel(root, "README.md", mapRow(row)); };
    const detail = (root: string) => checkHygiene(root).checks.find((c) => c.id === "capability-map")!;
    withHygieneFixture((root) => writeRel(root, "README.md", "# no map\n"), (root) => expect(detail(root).detail).toContain(`no "${CAPABILITY_MAP_HEADING}" section`));
    withHygieneFixture(failing("| Server | Real | `ark`, `ark players`, `ark restore-map <map>`, `openark vps run x y`, `openark hygiene-check`, `OpenARK.exe mods status`, `OpenARK.exe --json`, `OpenARK.exe mcp`, `bun run bench`, `PUT /api/settings` | `tools/openark.ts` |"), (root) => expect(detail(root).ok).toBe(true));
    withHygieneFixture(failing("| Client | Gone | Automatic | `tools/gone.ts` |"), (root) => { const r = checkHygiene(root); expect(r.violations.join("\n")).toContain("path `tools/gone.ts` does not exist"); expect(formatHygieneActionPlan(r)).toContain("[capability-map] README.md:"); });
    withHygieneFixture(failing("| Client | Fake | `openark nope`, `openark vps nope`, `ark nope`, `OpenARK.exe mods nope`, `bun run nope` | `tools/openark.ts` |"), (root) => {
      const d = detail(root).detail;
      for (const s of ['openark "nope"', 'vps "nope"', 'ark "nope"', 'OpenARK.exe "mods nope"', 'package.json script "nope"']) expect(d).toContain(s);
    });
    withHygieneFixture(failing("| Elsewhere | Odd | Automatic | none |"), (root) => { const d = detail(root).detail; expect(d).toContain('side "Elsewhere"'); expect(d).toContain("Code cell names no `path`"); });
  });

  test("docs/ is allowed; stray root markdown or nested AGENTS.md fails closed on root-docs-only", () => {
    withHygieneFixture((root) => writeRel(root, "docs/research.md", "# research\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(true);
      expect(report.checks.find((c) => c.id === "root-docs-only")?.ok).toBe(true);
    });
    withHygieneFixture((root) => writeRel(root, ".agents/skills/movement-port/SKILL.md", "# skill\n"), (root) => {
      expect(checkHygiene(root).checks.find((c) => c.id === "root-docs-only")?.ok).toBe(true);
    });
    withHygieneFixture((root) => writeRel(root, ".agents/skills/movement-port/notes.md", "# notes\n"), (root) => {
      expect(checkHygiene(root).checks.find((c) => c.id === "root-docs-only")?.ok).toBe(false);
    });
    withHygieneFixture((root) => writeRel(root, "STATE.md", "# diary\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.checks.find((c) => c.id === "root-docs-only")?.ok).toBe(false);
      expect(report.violations.join("\n")).toContain("STATE.md");
    });
    withHygieneFixture((root) => writeRel(root, "ark-render/AGENTS.md", "# nested\n"), (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      expect(report.violations.join("\n")).toContain("ark-render/AGENTS.md");
    });
  });

  test("failed report formats Fix these / How to do that with concrete steps; clean report is ALL GATES PASS", () => {
    withHygieneFixture((root) => {
      writeRel(root, "EXTRA.md", "# stray\n");
      writeRel(root, "README.md", "pass-by-pass Vulkan proof\n");
    }, (root) => {
      const report = checkHygiene(root);
      expect(report.ok).toBe(false);
      const plan = formatHygieneActionPlan(report);
      expect(plan.startsWith("Fix these:\n1. ")).toBe(true);
      expect(plan).toContain("[root-docs-only] stray markdown EXTRA.md");
      expect(plan).toContain("move EXTRA.md into docs/ or remove it");
      expect(plan).toContain('Edit README.md -> remove banned phrase "pass-by-pass Vulkan proof"');
      expect(plan).toContain("\nHow to do that:\n1. ");
      const capped = formatHygieneActionPlan(report, 1);
      expect(capped).not.toContain("2. [");
      expect(capped).toContain("move EXTRA.md into docs/ or remove it");
    });
    withHygieneFixture(undefined, (root) => {
      const plan = formatHygieneActionPlan(checkHygiene(root));
      expect(plan).toContain("ALL GATES PASS");
      expect(plan).not.toContain("Fix these:");
    });
  });

  test("stale panel static/dist fails hygiene-check; fresh mtime fixture passes", () => {
    withHygieneFixture((root) => {
      const old = new Date(Date.now() - 60_000);
      const fresh = new Date(Date.now());
      writeRel(root, "ark-render/crates/panel/web/src/App.tsx", "export const App = () => null;\n");
      writeRel(root, "ark-render/crates/panel/static/dist/index.html", "<html></html>\n");
      writeRel(root, "ark-render/crates/panel/static/dist/assets/app.js", "console.log(1);\n");
      writeRel(root, "ark-render/crates/panel/static/dist/assets/app.css", "body{}\n");
      utimesSync(path.join(root, "ark-render/crates/panel/web/src/App.tsx"), fresh, fresh);
      for (const rel of ["index.html", "assets/app.js", "assets/app.css"]) {
        utimesSync(path.join(root, "ark-render/crates/panel/static/dist", rel), old, old);
      }
    }, (root) => {
      const stale = checkHygiene(root);
      expect(stale.ok).toBe(false);
      expect(stale.checks.find((c) => c.id === "panel-dist")?.ok).toBe(false);
      expect(stale.violations.join("\n")).toContain("openark vps web build");

      const newer = new Date(Date.now() + 5_000);
      for (const rel of ["index.html", "assets/app.js", "assets/app.css"]) {
        utimesSync(path.join(root, "ark-render/crates/panel/static/dist", rel), newer, newer);
      }
      const ok = checkHygiene(root);
      expect(ok.ok).toBe(true);
      expect(ok.checks.find((c) => c.id === "panel-dist")?.ok).toBe(true);
    });
  });

  test("hardcoded default passwords or salts in production blood/panel/*.blood fail hygiene-check; tests and random/empty code pass", () => {
    withHygieneFixture((root) => {
      writeRel(root, "blood/panel/main.blood", 'let m = MapRecord { rcon_password: "SomeHardcodedPW" }\n');
      writeRel(root, "blood/panel/friends.blood", 'set_config(CFG_ADMIN_PASSWORD, "AdminSecretPW")?\n');
      writeRel(root, "blood/panel/boot.blood", 'seed_defaults("Cluster", "JoinPW", "AdminPW", "0123456789abcdef")?\n');
    }, (root) => {
      const bad = checkHygiene(root);
      expect(bad.ok).toBe(false);
      const v = bad.violations.join("\n");
      expect(v).toContain("panel-secret:blood/panel/main.blood:1");
      expect(v).toContain("panel-secret:blood/panel/friends.blood:1");
      expect(v).toContain("panel-secret:blood/panel/boot.blood:1");
    });

    withHygieneFixture((root) => {
      writeRel(root, "blood/panel/main.blood", 'let m = MapRecord { rcon_password: "" }\n');
      writeRel(root, "blood/panel/friends.blood", 'set_config(CFG_ADMIN_PASSWORD, admin_password)?\n');
      writeRel(root, "blood/panel/panel_tests.blood", 'seed_defaults("Test", "JoinPW", "AdminPW", "0123456789abcdef")?\n');
    }, (root) => {
      const ok = checkHygiene(root);
      expect(ok.ok).toBe(true);
      expect(ok.checks.find((c) => c.id === "panel-secret:scan")?.ok).toBe(true);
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
    expect(roots.ark).toBeTruthy();
    for (const entry of REGISTRY) {
      for (const repo of ["ark"] as const) {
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

    const unknown = run("prove", "--dry-run", "--json");
    expect(unknown.exitCode).toBe(2);
    expect(JSON.parse(unknown.stdout.toString()).error).toContain('unknown command "prove"');
    const removed = run("build-live-dlls", "--dry-run", "--json");
    expect(removed.exitCode).toBe(2);
    expect(JSON.parse(removed.stdout.toString()).error).toContain('unknown command "build-live-dlls"');

    const verify = run("verify", "dxbc", "--engine=ase", "--local", "--dry-run", "--json");
    expect(verify.exitCode).toBe(0);
    expect(JSON.parse(verify.stdout.toString()).argv).toEqual([
      ["cargo", "test", "--manifest-path", "ark-render/crates/dxbc/Cargo.toml"],
    ]);
  });

  test("pickRepo prefers cwd repo, then flag, then first available (ASE-only)", () => {
    const roots = openarkRoots();
    const grind = REGISTRY.find((e) => e.name === "grind");
    if (!grind || !roots.ark) return;
    expect(pickRepo(grind, roots, null, path.join(roots.ark, "tools"))).toBe("ark");
    expect(pickRepo(grind, roots, "ark", path.join(roots.ark, "tools"))).toBe("ark");
    expect(pickRepo(grind, roots, null, "/somewhere/else")).toBe("ark");
  });

  test("no ASA delegations or removed internal commands remain registered", () => {
    const names = REGISTRY.map((e) => e.name);
    for (const gone of ["manifest", "perf", "prove", "play", "pulse", "recon", "rcon", "save", "setup-server", "issues", "tool"] as const) {
      expect(names).not.toContain(gone);
    }
    expect(names).toContain("usage");
    // `server` is the ASE panel's command table over HTTPS now, not the removed ASA tool.
    expect(REGISTRY.find((e) => e.name === "server")?.script).toEqual({ ark: "../tools/server-mcp.ts" });
    // `parity` is the ASE world-parity A/B (Stage 55), not the removed ASA tool.
    expect(REGISTRY.find((e) => e.name === "parity")?.script).toEqual({ ark: "../tools/parity/run.ts" });
  });
});

describe("dev (live payload hot-swap)", async () => {
  const { bootFacts, parseSwapLog, releasedCode } = await import("./dev.ts");

  test("version code is the highest release + 1 and ignores dev builds", () => {
    expect(releasedCode(["v0.1.10", "v0.1.11", "junk"], [{ version: 1005, note: "payload v0.1.5" }])).toBe(1011);
    expect(releasedCode(["v0.1.10"], [{ version: 1012, note: "dev abc123+dirty" }, { version: 1011, note: "x" }])).toBe(1011);
  });

  test("swap log: staged then active with restart notes, keyed by version + sha", () => {
    const log = [
      "[+  10ms] loader: local swap staged v1012 (sha256 aaaaaaaaaaaa) replacing v1011; swaps between frames",
      "[+  12ms] payload: v1012 (tag=standard, mode=stream_only, hotswap=true) activated with 88 hooks",
      "[+  13ms] loader: hot-swapped payload v1011 -> v1012 (sha256 aaaaaaaaaaaa, 88 hooks, tag=standard) in 41.20 ms; 1 startup-only renderer/allocator changes apply on next launch",
    ].join("\n");
    expect(parseSwapLog(log, 1012, "aaaaaaaaaaaa")).toEqual({
      staged: true,
      result: { kind: "active", ms: 41.2, hooks: 88, startupOnly: 1, mode: "stream_only" },
    });
    // Another sha (an older build or a remote join swap) never counts as this run.
    expect(parseSwapLog(log, 1012, "bbbbbbbbbbbb")).toEqual({ staged: false, result: null });
  });

  test("swap log: refused, skipped and failed end the wait", () => {
    expect(parseSwapLog("loader: local swap REFUSED v1012: signature invalid", 1012, "a").result).toEqual({ kind: "refused", why: "signature invalid" });
    expect(parseSwapLog("loader: local swap skipped: v1012 is older than active v1013", 1012, "a").result?.kind).toBe("skipped");
    // The same bytes already active are running now: live, not skipped (a rerun of dev on an unchanged payload).
    expect(parseSwapLog("loader: local swap skipped: v1012 with the same bytes is already active", 1012, "a").result).toMatchObject({ kind: "active", same: true });
    expect(parseSwapLog("loader: hot-swap to v1012 FAILED (self-check 3); rolling back to v1011", 1012, "a").result).toEqual({ kind: "failed", why: "self-check 3" });
  });

  test("boot facts come from the latest attach only", () => {
    const old = "loader: v1 attached (x)\nloader: local swap watcher on C:\\x\npayload: v1010 (tag=standard, mode=both, hotswap=false) activated with 1 hooks";
    const now = "loader: v1 attached (x)\npayload: v1011 (tag=standard, mode=stream_only, hotswap=false) activated with 90 hooks";
    expect(bootFacts(`${old}\n${now}`)).toEqual({ mode: "stream_only", watcher: false });
    expect(bootFacts(old)).toEqual({ mode: "both", watcher: true });
  });

  test("after the swap: loader rollback and new UE4 crash files end the settle", async () => {
    const { newCrashFiles, parseRollback } = await import("./dev.ts");
    const diag = [
      '{"t_ms":1,"kind":"heartbeat","msg":"hb"}',
      '{"t_ms":2,"kind":"payload_rollback","msg":"v1015 failed hot-swap (self-check 3); rolled back to v1014","failed_version":1015}',
    ].join("\n");
    expect(parseRollback(diag)).toBe("v1015 failed hot-swap (self-check 3); rolled back to v1014");
    expect(parseRollback('{"kind":"heartbeat","msg":"payload_rollback is only a word here"}')).toBeNull();
    const files = [
      { name: "12.13-00.34.54.crashstack", mtimeMs: 100 },
      { name: "Dump-552827408.dmp", mtimeMs: 2000 },
      { name: "12.13-14.55.03.crashstack", mtimeMs: 2045 },
      { name: "ShooterGame.log", mtimeMs: 3000 },
    ];
    expect(newCrashFiles(files, 1000)).toEqual(["Dump-552827408.dmp", "12.13-14.55.03.crashstack"]);
    expect(newCrashFiles(files, 5000)).toEqual([]);
  });
});

describe("dev --server (live server hot-swap)", async () => {
  const { applyHow, formatLiveTable, liveMembers, parseMapFacts, parsePromoteOutput } = await import("../ark-render/tools/vps/live.ts");

  test("maps whose host can hot-swap take it in place; every other map goes through the seamless handover", () => {
    const facts = parseMapFacts([
      '{"map":"Aberration_P","pid":41,"alive":true,"receipt":{"hot_swap":true,"pid":41}}',
      '{"map":"Gen2","pid":42,"alive":true,"receipt":{"hot_swap":false,"pid":42}}',
      '{"map":"Ragnarok","pid":43,"alive":true,"receipt":{"hot_swap":true,"pid":7}}',
      '{"map":"Genesis","pid":44,"alive":true,"receipt":null}',
      "noise",
    ].join("\n"));
    expect(facts.map((f) => f.hotSwap)).toEqual([true, false, false, false]);
    expect(applyHow("Aberration_P", facts)).toBe("hot swap in place");
    expect(applyHow("Ragnarok", facts)).toBe("seamless handover (arkfix receipt is from pid 7, server is 43)");
    expect(applyHow("Extinction", facts)).toContain("seamless handover");
  });

  test("promote output becomes one result per map; a halted rollout fails the rest", () => {
    const ok = [
      "[promote] Aberration_P: livemods 8a37a0b585ea live in gen 2 after 2729 ms (0 restart)",
      "[promote] Aberration_P: arkfix 123602157047 live in gen 2 after 0 ms (0 restart)",
      "[promote] Aberration_P: canary_ok (empty map)",
      "[promote] TheIsland: handover TheIsland (diff, 2 player(s)): warm 61000 ms | pause 120 ms | save 40 ms | delta 310 ms | swap 900 ms (delta load 640 ms) | rcon 950 ms | out 1420 ms | back 2/2 in 31000 ms | nothing lost",
      "[promote] TheIsland: saved_and_applied (2 player(s) moved to the new server)",
    ].join("\n");
    const r = parsePromoteOutput(ok, ["Aberration_P", "TheIsland"]);
    expect(r.get("Aberration_P")).toEqual({ state: "live", reason: "livemods gen 2 in 2729 ms, arkfix gen 2 in 0 ms; canary check passed" });
    expect(r.get("TheIsland")).toEqual({
      state: "live",
      reason: "handover (diff, 2 player(s), players out 1420 ms, back 2/2 in 31000 ms; nothing lost); 2 player(s) moved to the new server",
    });
    const halted = "error: PROMOTE HALTED on Ragnarok (CANARY): RCON stopped answering — rolled back & blocked: 123602157047";
    const h = parsePromoteOutput(halted, ["Ragnarok", "Gen2"]);
    expect(h.get("Ragnarok")).toEqual({ state: "failed", reason: "RCON stopped answering — rolled back & blocked: 123602157047" });
    expect(h.get("Gen2")!.reason).toContain("halted");
  });

  test("vps panel: install, same and rolled-back results; anything else is a failure with the tail", async () => {
    const { parsePanelInstall, panelInstallScript } = await import("../ark-render/tools/vps/panel.ts");
    const a = "a".repeat(64), b = "b".repeat(64);
    expect(parsePanelInstall(`noise\nPANEL_OK ${a} ${b} 812\n`)).toEqual({ state: "installed", oldHash: a, newHash: b, restartMs: 812, detail: "" });
    expect(parsePanelInstall(`PANEL_SAME ${b} ${b}`).state).toBe("same");
    const rb = parsePanelInstall(`journal: bind failed\nPANEL_ROLLED_BACK - ${b}`);
    expect(rb.state).toBe("rolled-back");
    expect(rb.detail).toContain("bind failed");
    expect(parsePanelInstall("built panel missing: x").state).toBe("failed");
    const dry = panelInstallScript("/g/ark", "/g/arkswarm", true);
    expect(dry.indexOf("exit 0", dry.indexOf("would install"))).toBeLessThan(dry.indexOf("install -m 755"));
    expect(dry).toContain("systemctl --no-ask-password restart ark-panel"); // ark's polkit rule (deploy/cpu-priority.sh) allows it
    expect(dry).not.toContain('kill -TERM "$old"'); // the SIGTERM-MainPID fallback died with that rule's arrival
  });

  test("the live workspace keeps repo-root crates out of the ark-render members", () => {
    expect(liveMembers(["crates/arkfix", "../helpers/game-toolkit", "..\\games/evolved/ark-server-abi", "crates/arkfix"])).toEqual(["crates/arkfix"]);
  });

  test("final table lines up target | version | state | at | reason", () => {
    const t = formatLiveTable([
      { target: "client tiny", version: "v0.1.14 2afbcabecfe6", state: "live", reason: "swapped", at: 4.1 },
      { target: "server Gen2", version: "arkfix 1", state: "restart-needed", reason: "no receipt" },
    ]).split("\n");
    expect(t[0]).toBe("  target      | version              | state          | at   | reason");
    expect(t[1]).toBe("  client tiny | v0.1.14 2afbcabecfe6 | live           | 4.1s | swapped");
    expect(t[2]).toBe("  server Gen2 | arkfix 1             | restart-needed | -    | no receipt");
  });
});

describe("dispatch flags", () => {
  test("a command that owns its flags keeps `--` for its own parser; others drop it", () => {
    const args = ["run", "wild-removal", "--json", "--", "--seconds", "150"];
    expect(readDispatchFlags(args, true).rest).toEqual(["run", "wild-removal", "--json", "--", "--seconds", "150"]);
    expect(readDispatchFlags(args, false).rest).toEqual(["run", "wild-removal", "--json", "--seconds", "150"]);
    expect(readDispatchFlags(args, true).json).toBe(true);
  });
});

describe("openark help steers", () => {
  test("--help fits one screen, lists every command, and its examples are real commands", () => {
    const help = shortHelp();
    const lines = help.split("\n");
    expect(lines.length).toBeLessThanOrEqual(25);
    for (const e of REGISTRY) expect(help).toContain(e.name);
    const names = new Set(help.slice(help.indexOf("All commands:")).split(/\s+/));
    for (const [, word] of help.matchAll(/^ {2}openark ([a-z-]+)/gm)) expect(names.has(word!)).toBe(true);
  });

  test("a typo names the nearest command", () => {
    expect(unknownCommandMessage("hvae")).toContain('unknown command "hvae"');
    expect(unknownCommandMessage("lookpu")).toContain("Did you mean `openark lookup`?");
    expect(unknownCommandMessage("zzzzzzzz")).not.toContain("Did you mean");
  });

  test("every openark command AGENTS.md names exists", async () => {
    const doc = await Bun.file(new URL("../AGENTS.md", import.meta.url)).text();
    const known = new Set(shortHelp().slice(shortHelp().indexOf("All commands:")).split(/\s+/));
    const named = [...doc.matchAll(/`openark ([a-z][a-z-]*)/g)].map((m) => m[1]!);
    expect(named.length).toBeGreaterThan(0);
    expect(named.filter((n) => !known.has(n))).toEqual([]);
  });
});

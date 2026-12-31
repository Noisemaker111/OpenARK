// gate/prepush.test.ts — affected-test dependency graph and exact result-cache semantics.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { indexRepoGraph, scanTsSource } from "./affected.ts";
import { createCacheContext, readCachedResult, readStaticCache, repoStateFingerprint, staticCacheKey, suiteCacheKey, writeCachedResult, writeStaticCache } from "./cache.ts";
import { changedBetween, cleanCheckoutAt } from "./plan.ts";
import { relevantStaticSuites } from "../check.ts";
import type { Suite, SuiteResult } from "./run.ts";

const repo = path.resolve(import.meta.dir, "../..");

function tempRepo(build: (root: string) => void): string {
  const root = mkdtempSync(path.join(os.tmpdir(), "openark-prepush-"));
  write(root, "package.json", '{"name":"fixture","private":true}\n');
  write(root, "tsconfig.json", "{}\n");
  write(root, "bun.lock", "{}\n");
  build(root);
  return root;
}

function write(root: string, rel: string, text: string) {
  mkdirSync(path.dirname(path.join(root, rel)), { recursive: true });
  writeFileSync(path.join(root, rel), text);
}

function git(root: string, args: string[]): { code: number; out: string; err: string } {
  const p = Bun.spawnSync(["git", ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
  return { code: p.exitCode ?? 1, out: p.stdout.toString(), err: p.stderr.toString() };
}

function initGit(root: string) {
  expect(git(root, ["init", "-q", "-b", "main"]).code).toBe(0);
  expect(git(root, ["config", "user.email", "test@example.com"]).code).toBe(0);
  expect(git(root, ["config", "user.name", "Test"]).code).toBe(0);
}

/** Explicit baseline for env-sensitivity tests so ambient CI/GitHub/agent variables cannot
 *  already equal the variant a test expects to differ from it. */
function testEnv(overrides: Record<string, string | undefined> = {}): Record<string, string | undefined> {
  return {
    ...process.env,
    CI: "false",
    GITHUB_ACTIONS: "false",
    OPENARK_CHECK_NO_CACHE: "0",
    OPENARK_CLI_RUNTIME: "native",
    OPENARK_USE_BUN: "0",
    ...overrides,
  };
}

describe("affected TypeScript tests", () => {
  test("follows imports, cross-process entrypoints, directories and configs without selecting unrelated tests", () => {
    const root = tempRepo((r) => {
      write(r, "src/shared.ts", "export const shared = 1;\n");
      write(r, "src/other.ts", "export const other = 2;\n");
      write(r, "src/gone.ts", "export const gone = 3;\n");
      write(r, "tests/a.test.ts", 'import { shared } from "../src/shared.ts";\nconsole.log(shared);\n');
      write(r, "tests/b.test.ts", 'import { other } from "../src/other.ts";\nconsole.log(other);\n');
      write(r, "tests/deleted.test.ts", 'import { gone } from "../src/gone.ts";\nconsole.log(gone);\n');
      write(r, "tools/entry.ts", 'export const REGISTRY = [{ name: "run", group: "x", blurb: "x", script: { ark: "../tools/delegate.ts" } }];\n');
      write(r, "tools/delegate.ts", "export const delegated = 1;\n");
      write(r, "tests/c.test.ts", 'const script = path.join(ROOT, "tools", "entry.ts");\nrun(script, ["run"]);\n');
      write(r, "tests/d.test.ts", 'const script = path.join(ROOT, "tools", "entry.ts");\nrun(script, ["other"]);\n');
      write(r, "data/sub/file.txt", "one\n");
      write(r, "tests/e.test.ts", 'const dir = "data/sub";\nread(dir);\n');
      write(r, "docs/note.md", "note\n");
    });
    try {
      rmSync(path.join(root, "src/gone.ts"));
      const g = indexRepoGraph(root);
      expect(g.affected(["src/shared.ts"])).toEqual(["tests/a.test.ts"]);
      expect(g.affected(["src/other.ts"])).toEqual(["tests/b.test.ts"]);
      expect(g.affected(["src/gone.ts"])).toEqual(["tests/deleted.test.ts"]);
      expect(g.affected(["tools/delegate.ts"])).toEqual(["tests/c.test.ts"]);
      expect(g.affected(["data/sub/file.txt"])).toEqual(["tests/e.test.ts"]);
      expect(g.affected(["data/sub/new.txt"])).toEqual(["tests/e.test.ts"]);
      expect(g.affected(["docs/note.md"])).toEqual([]);
      expect(g.affected(["package.json"]).sort()).toEqual([
        "tests/a.test.ts", "tests/b.test.ts", "tests/c.test.ts", "tests/d.test.ts", "tests/deleted.test.ts", "tests/e.test.ts",
      ]);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("the previous native CLI smoke failure: server-mcp.ts selects openark-native.test.ts", () => {
    const g = indexRepoGraph(repo);
    expect(g.affected(["tools/server-mcp.ts"])).toContain("tools/openark-native.test.ts");
    expect(g.affected(["tools/server-mcp.ts"])).toContain("tools/server-mcp.test.ts");
    expect(g.affected(["tools/openark-native.ts"])).toContain("tools/openark-native.test.ts");
    expect(g.affected(["tools/openark.ts"])).toContain("tools/openark-native.test.ts");
    expect(g.affected(["blood/cli/main.blood"])).toContain("tools/openark-native.test.ts");
    expect(g.affected(["blood-ark-core/main.blood"])).toContain("tools/openark-native.test.ts");
    expect(g.affected(["workspace.blood"])).toContain("tools/openark-native.test.ts");
    expect(g.affected(["package.lock"])).toContain("tools/openark-native.test.ts");
  });

  test("lexer ignores quotes/comments inside regex literals", () => {
    const scan = scanTsSource('const r = /["\'`]\\//; // comment "unterminated\nimport x from "./shared";\n');
    expect(scan.literals.map((l) => l.value)).toContain("./shared");
    expect(scan.code).not.toContain("unterminated");
  });

  test("static lint selection matches relevant config and skips unrelated lints", () => {
    const mk = (name: string): Suite => ({ name, cmd: ["x"], cwd: repo, timeoutMs: 1000 });
    const suites = [
      "lint hygiene-check", "lint tsc (root)", "lint tsc (ark-render)",
      "lint prologues", "lint symbols", "lint repo-check", "lint portmap (stock tags)",
    ].map(mk);
    expect(relevantStaticSuites(suites, ["tools/server-mcp.ts"]).map((s) => s.name)).toEqual([
      "lint tsc (root)", "lint repo-check",
    ]);
    expect(relevantStaticSuites(suites, ["ark-render/tools/vps.ts"]).map((s) => s.name)).toEqual([
      "lint tsc (ark-render)", "lint repo-check",
    ]);
    expect(relevantStaticSuites(suites, ["ark-render/crates/ark-render/src/lib.rs"]).map((s) => s.name)).toEqual([
      "lint prologues", "lint symbols", "lint repo-check", "lint portmap (stock tags)",
    ]);
    expect(relevantStaticSuites(suites, ["README.md"]).map((s) => s.name)).toEqual([
      "lint repo-check",
    ]);
  });
});

describe("exact successful result cache", () => {
  function fixture() {
    const root = tempRepo((r) => {
      write(r, "src/shared.ts", "export const value = 1;\n");
      write(r, "tests/a.test.ts", 'import { value } from "../src/shared.ts";\nconsole.log(value);\n');
    });
    initGit(root);
    git(root, ["add", "-A"]);
    git(root, ["commit", "-qm", "initial"]);
    return root;
  }

  const suiteFor = (root: string, outfile = "/tmp/run-a/out.xml"): Suite => ({
    name: "ts   tests/a.test.ts",
    cmd: [process.execPath, "test", "./tests/a.test.ts", "--timeout", "60000", "--reporter=junit", `--reporter-outfile=${outfile}`],
    cwd: root,
    env: { LOCALAPPDATA: "/tmp/sandbox/localappdata", APPDATA: "/tmp/sandbox/appdata", TEMP: "/tmp/sandbox/tmp" },
    timeoutMs: 300_000,
  });

  const passing = (): SuiteResult => ({
    name: "ts   tests/a.test.ts",
    ok: true,
    ms: 42,
    counts: { pass: 2, fail: 0, skip: 0, times: [{ test: "a", ms: 10 }] },
    output: "",
    timedOut: false,
  });

  test("reuses an exact pass across manual/land paths, and misses on input, env, or tool changes", () => {
    const root = fixture();
    try {
      const env = testEnv({ PATH: process.env.PATH ?? "", OPENARK_CHECK_CACHE_DIR: path.join(root, "cache") });
      const g1 = indexRepoGraph(root);
      const c1 = createCacheContext(root, g1, { env });
      const s1 = suiteFor(root, "/tmp/run-one/out.xml");
      const k1 = suiteCacheKey(c1, s1, { kind: "test", testFile: "tests/a.test.ts" })!;
      expect(k1).toBeString();
      expect(writeCachedResult(c1, k1, s1, passing())).toBe(true);

      // Different sandbox/junit path (the land invocation) reuses the exact result.
      const c2 = createCacheContext(root, g1, { env: { ...env } });
      const s2 = suiteFor(root, "/tmp/run-two/out.xml");
      const k2 = suiteCacheKey(c2, s2, { kind: "test", testFile: "tests/a.test.ts" })!;
      expect(k2).toBe(k1);
      expect(readCachedResult(c2, k2, s2)).toMatchObject({ ok: true, cached: true, counts: { pass: 2, fail: 0 } });

      // Source change misses.
      writeFileSync(path.join(root, "src/shared.ts"), "export const value = 2;\n");
      const g3 = indexRepoGraph(root);
      const c3 = createCacheContext(root, g3, { env });
      const k3 = suiteCacheKey(c3, s1, { kind: "test", testFile: "tests/a.test.ts" })!;
      expect(k3).not.toBe(k1);
      expect(readCachedResult(c3, k3, s1)).toBeNull();

      // Environment dependency change misses.
      const c4 = createCacheContext(root, g3, { env: { ...env, OPENARK_CLI_RUNTIME: "bun" } });
      expect(suiteCacheKey(c4, s1, { kind: "test", testFile: "tests/a.test.ts" })).not.toBe(k3);

      // Tool dependency change (same PATH, different blood binary content) misses.
      const bin = path.join(root, "bin");
      mkdirSync(bin, { recursive: true });
      const blood = path.join(bin, "blood");
      writeFileSync(blood, "#!/bin/sh\necho blood-1\n");
      chmodSync(blood, 0o755);
      const envTool = { ...env, PATH: `${bin}:${env.PATH}` };
      const c5 = createCacheContext(root, g3, { env: envTool });
      const k5 = suiteCacheKey(c5, s1, { kind: "test", testFile: "tests/a.test.ts" })!;
      writeFileSync(blood, "#!/bin/sh\necho blood-2\n");
      const c6 = createCacheContext(root, g3, { env: envTool });
      expect(suiteCacheKey(c6, s1, { kind: "test", testFile: "tests/a.test.ts" })).not.toBe(k5);

      // Failed results are never stored; corrupt cache entries miss instead of passing.
      const failing = { ...passing(), ok: false, counts: { pass: 1, fail: 1, skip: 0, times: [] } };
      expect(writeCachedResult(c5, k5, s1, failing)).toBe(false);
      expect(readCachedResult(c5, k5, s1)).toBeNull();
      writeCachedResult(c1, k1, s1, passing());
      const file = path.join(root, "cache", `v1-${k1}.json`);
      writeFileSync(file, readFileSync(file, "utf8").replace('"fail":0', '"fail":1'));
      expect(readCachedResult(c1, k1, s1)).toBeNull();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("cache key and repo fingerprint are identical before and after committing the same tree", () => {
    const root = tempRepo((r) => {
      write(r, "src/shared.ts", "export const value = 1;\n");
      write(r, "tests/a.test.ts", 'import { value } from "../src/shared.ts";\n');
    });
    try {
      initGit(root);
      const before = repoStateFingerprint(root);
      expect(before).toBeString();
      const gBefore = indexRepoGraph(root);
      const s = suiteFor(root);
      const env = testEnv({ OPENARK_CHECK_CACHE_DIR: path.join(root, "cache") });
      const kBefore = suiteCacheKey(createCacheContext(root, gBefore, { env }), s, { kind: "test", testFile: "tests/a.test.ts" });
      git(root, ["add", "-A"]);
      git(root, ["commit", "-qm", "commit"]);
      expect(repoStateFingerprint(root)).toBe(before);
      const kAfter = suiteCacheKey(createCacheContext(root, indexRepoGraph(root), { env }), s, { kind: "test", testFile: "tests/a.test.ts" });
      expect(kAfter).toBe(kBefore);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("static repo keys change on any tracked working-tree change", () => {
    const root = fixture();
    try {
      const env = testEnv({ OPENARK_CHECK_CACHE_DIR: path.join(root, "cache") });
      const suite: Suite = { name: "lint tsc (root)", cmd: ["bunx", "tsc"], cwd: root, timeoutMs: 1000 };
      const k1 = suiteCacheKey(createCacheContext(root, indexRepoGraph(root), { env }), suite, { kind: "repo" })!;
      writeFileSync(path.join(root, "src/shared.ts"), "export const value = 9;\n");
      const k2 = suiteCacheKey(createCacheContext(root, indexRepoGraph(root), { env }), suite, { kind: "repo" })!;
      expect(k2).not.toBe(k1);
      const r: SuiteResult = { name: suite.name, ok: true, ms: 1, output: "", timedOut: false };
      expect(writeCachedResult(createCacheContext(root, indexRepoGraph(root), { env }), k2, suite, r)).toBe(true);
      expect(readCachedResult(createCacheContext(root, indexRepoGraph(root), { env }), k2, suite)?.cached).toBe(true);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("explicit base/head validation", () => {
  test("changedBetween diffs two commits and fails closed on invalid or unrelated revisions", () => {
    const root = tempRepo((r) => write(r, "a.txt", "a\n"));
    try {
      initGit(root);
      git(root, ["add", "-A"]);
      git(root, ["commit", "-qm", "A"]);
      const a = git(root, ["rev-parse", "HEAD"]).out.trim();
      writeFileSync(path.join(root, "b.txt"), "b\n");
      git(root, ["add", "-A"]);
      git(root, ["commit", "-qm", "B"]);
      const b = git(root, ["rev-parse", "HEAD"]).out.trim();
      expect(changedBetween(root, a, b)).toEqual(["b.txt"]);
      expect(changedBetween(root, b, b)).toEqual([]);
      expect(() => changedBetween(root, "deadbeef", b)).toThrow();
      expect(cleanCheckoutAt(root, b)).toEqual({ ok: true });
      writeFileSync(path.join(root, "b.txt"), "dirty\n");
      expect(cleanCheckoutAt(root, b).ok).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("static job result cache (hygiene-check)", () => {
  test("reuses exact pass, ignores harness-only env changes, invalidates env/tool/repo changes, and fails closed on bad entries", () => {
    const root = tempRepo((r) => {
      write(r, ".gitignore", "cache/\n");
      write(r, "src/shared.ts", "export const value = 1;\n");
      write(r, "tests/a.test.ts", 'import { value } from "../src/shared.ts";\n');
    });
    initGit(root);
    git(root, ["add", "-A"]);
    git(root, ["commit", "-qm", "initial"]);
    try {
      const env = testEnv({
        PATH: process.env.PATH ?? "",
        OPENARK_CHECK_CACHE_DIR: path.join(root, "cache"),
        OPENCODE_SERVER_PASSWORD: "base-secret",
        T3CODE_BOX_UNIT: "instabox:base:000",
        INVOCATION_ID: "base-invocation",
      });
      const k1 = staticCacheKey(root, "hygiene-check", "text", env)!;
      expect(k1).toBeString();
      expect(writeStaticCache(root, "hygiene-check", k1, "HYGIENE-CHECK PASS\n", 12, env)).toBe(true);
      expect(readStaticCache(root, "hygiene-check", k1, env)).toEqual({ output: "HYGIENE-CHECK PASS\n", ms: 12 });

      // Harness session ids and a recreated box's random suffix do not change inputs.
      const harnessA = { ...env, OPENCODE_SERVER_PASSWORD: "one", T3CODE_BOX_UNIT: "instabox:abc:111", INVOCATION_ID: "a" };
      const harnessB = { ...env, OPENCODE_SERVER_PASSWORD: "two", T3CODE_BOX_UNIT: "instabox:abc:222", INVOCATION_ID: "b" };
      expect(staticCacheKey(root, "hygiene-check", "text", harnessA)).toBe(staticCacheKey(root, "hygiene-check", "text", harnessB));
      expect(staticCacheKey(root, "hygiene-check", "text", harnessA)).toBe(k1);
      // A semantic worker-checkout change still invalidates.
      expect(staticCacheKey(root, "hygiene-check", "text", { ...env, T3CODE_BOX_UNIT: "" })).not.toBe(k1);

      // Relevant environment, tool content, and repo changes invalidate. Both CI states are
      // explicit: ambient GitHub Actions sets CI=true before the fixture starts.
      expect(staticCacheKey(root, "hygiene-check", "text", { ...env, CI: "false" })).toBe(k1);
      expect(staticCacheKey(root, "hygiene-check", "text", { ...env, CI: "true" })).not.toBe(k1);
      const bin = path.join(root, "bin");
      mkdirSync(bin, { recursive: true });
      const tool = path.join(bin, "blood");
      writeFileSync(tool, "#!/bin/sh\necho one\n");
      chmodSync(tool, 0o755);
      const envTool = { ...env, PATH: `${bin}:${env.PATH}` };
      const kTool1 = staticCacheKey(root, "hygiene-check", "text", envTool)!;
      writeFileSync(tool, "#!/bin/sh\necho two\n");
      expect(staticCacheKey(root, "hygiene-check", "text", envTool)).not.toBe(kTool1);
      writeFileSync(path.join(root, "src/shared.ts"), "export const value = 7;\n");
      expect(staticCacheKey(root, "hygiene-check", "text", env)).not.toBe(k1);

      // Different mode is a different key; missing/corrupt/mismatched records miss.
      expect(staticCacheKey(root, "hygiene-check", "json", env)).not.toBe(staticCacheKey(root, "hygiene-check", "text", env));
      expect(readStaticCache(root, "wrong-name", k1, env)).toBeNull();
      const file = path.join(root, "cache", `static-v1-${k1}.json`);
      writeFileSync(file, "{not json");
      expect(readStaticCache(root, "hygiene-check", k1, env)).toBeNull();
      expect(staticCacheKey(root, "hygiene-check", "text", { ...env, OPENARK_CHECK_NO_CACHE: "1" })).toBeNull();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("content-filtered static key ignores unrelated content edits, but path additions and read-file edits invalidate", () => {
    const root = tempRepo((r) => {
      write(r, ".gitignore", "cache/\n");
      write(r, "README.md", "# docs\n");
      write(r, "truth/score.ts", "export const score = 1;\n");
    });
    initGit(root);
    git(root, ["add", "-A"]);
    git(root, ["commit", "-qm", "initial"]);
    try {
      const env = testEnv({ OPENARK_CHECK_CACHE_DIR: path.join(root, "cache") });
      const opts = { content: (f: string) => f.endsWith(".md") };
      const k1 = staticCacheKey(root, "hygiene-check", "text", env, opts)!;
      writeFileSync(path.join(root, "truth/score.ts"), "export const score = 2;\n");
      expect(staticCacheKey(root, "hygiene-check", "text", env, opts)).toBe(k1);
      writeFileSync(path.join(root, "README.md"), "# changed\n");
      const k2 = staticCacheKey(root, "hygiene-check", "text", env, opts)!;
      expect(k2).not.toBe(k1);
      write(root, "truth/extra.ts", "export const extra = 1;\n");
      expect(staticCacheKey(root, "hygiene-check", "text", env, opts)).not.toBe(k2);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

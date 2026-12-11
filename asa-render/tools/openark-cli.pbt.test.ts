// openark-cli.pbt.test.ts — Stage 3F · Agent 3F.1: deep @anomaly/tear property
// bug-hunt on tools/openark.ts release-tag + prune-worktrees selection
// (ZERO GPU / ZERO cargo). Placed in asa-render/tools/ so it resolves
// @anomaly/tear from asa-render/node_modules. Every property here was run
// against the pre-fix code first; the shrunk `tpbt1_...` counterexamples it
// caught are pinned as deterministic tests below, and the properties stay as
// permanent regression coverage.

import { describe, expect, test } from "bun:test";
import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";
import {
  computeNextReleaseTag,
  parseVersionTag,
  selectPrunableWorktrees,
  type Semver,
  type WorktreeEntry,
} from "../../tools/openark.ts";

const SEMVER_RE = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const MAX_SAFE = Number.MAX_SAFE_INTEGER;

function compareSemver(a: Semver, b: Semver): number {
  if (a.major !== b.major) return a.major - b.major;
  if (a.minor !== b.minor) return a.minor - b.minor;
  return a.patch - b.patch;
}

// ============================================================================
// 1. parseVersionTag / computeNextReleaseTag — monotone semver or clean throw
// ============================================================================

const tagPiece = gen.constantFrom(
  "0", "1", "2", "9", "10", "01", "00", "007", "abc", "", "-1", "1e3", " 1", "1 ",
  "9007199254740991", "9007199254740992", "9007199254740993",
  "999999999999999999999999", "18446744073709551615",
  "999999999999999999999999999999999999999999999999",
);
const tagGen = gen
  .record({
    prefix: gen.constantFrom("v", "V", "", "release-", " v", "v ", "vv"),
    major: tagPiece,
    minor: tagPiece,
    patch: tagPiece,
    suffix: gen.constantFrom("", "-beta", ".1", "-rc.1", " ", "x"),
    shape: gen.int({ min: 0, max: 2 }), // 0=vX.Y.Z, 1=vX.Y, 2=vX
  })
  .map((t) => {
    if (t.shape === 1) return `${t.prefix}${t.major}.${t.minor}${t.suffix}`;
    if (t.shape === 2) return `${t.prefix}${t.major}${t.suffix}`;
    return `${t.prefix}${t.major}.${t.minor}.${t.patch}${t.suffix}`;
  });

const bumpGen = gen.constantFrom("patch" as const, "minor" as const);

function expectNextTag(tag: string | null | undefined, bump: "patch" | "minor"): void {
  const parsed = typeof tag === "string" ? parseVersionTag(tag) : null;
  let out: string;
  try {
    out = computeNextReleaseTag(tag as never, bump);
  } catch (err) {
    // A clean throw is only acceptable when no monotone successor exists:
    // unparseable tag, or the bumped component is already at MAX_SAFE.
    const empty = tag === null || tag === undefined || (typeof tag === "string" && tag.trim() === "");
    expect(empty, "empty-tag-must-not-throw").toBe(false);
    const overflow =
      parsed !== null &&
      (bump === "patch" ? parsed.patch >= MAX_SAFE : parsed.minor >= MAX_SAFE);
    expect(parsed === null || overflow, "throw-only-when-unparseable-or-overflow").toBe(true);
    expect(err instanceof Error, "clean-error-throw").toBe(true);
    return;
  }
  expect(out, "next-tag-is-canonical-semver").toMatch(SEMVER_RE);
  expect(out).not.toContain("NaN");
  expect(out).not.toContain("Infinity");
  const next = parseVersionTag(out);
  expect(next, "next-tag-reparses").not.toBeNull();
  if (!tag || (typeof tag === "string" && tag.trim() === "")) {
    expect(out).toBe("v0.1.0");
    return;
  }
  // Returned ⇒ input must have parsed and the successor must be strictly greater.
  expect(parsed, "returned-implies-input-parsed").not.toBeNull();
  expect(compareSemver(next!, parsed!), "strictly-monotone").toBeGreaterThan(0);
  // Components stay within the exactly-representable safe range.
  expect(Number.isSafeInteger(next!.major) && Number.isSafeInteger(next!.minor) && Number.isSafeInteger(next!.patch), "safe-integers").toBe(true);
}

describe("release tag properties (Stage 3F.1)", () => {
  propTest(
    "parseVersionTag: never throws; non-null only for canonical safe-integer vX.Y.Z",
    { maxRuns: 250 },
    property(tagGen, (tag) => {
      let parsed: Semver | null = null;
      let threw = false;
      try {
        parsed = parseVersionTag(tag);
      } catch {
        threw = true;
      }
      expect(threw, "parse-never-throws").toBe(false);
      const m = SEMVER_RE.exec(tag.trim());
      if (parsed !== null) {
        expect(m, "accepted-implies-canonical-shape").not.toBeNull();
        expect(Number.isSafeInteger(parsed.major) && parsed.major >= 0, "safe-major").toBe(true);
        expect(Number.isSafeInteger(parsed.minor) && parsed.minor >= 0, "safe-minor").toBe(true);
        expect(Number.isSafeInteger(parsed.patch) && parsed.patch >= 0, "safe-patch").toBe(true);
        // Canonical round-trip: formatting the parse reproduces the trimmed tag.
        expect(`v${parsed.major}.${parsed.minor}.${parsed.patch}`).toBe(tag.trim());
      } else {
        // Rejected ⇒ either non-canonical shape or an unsafe (>MAX_SAFE) component.
        const loose = /^v(\d+)\.(\d+)\.(\d+)$/.exec(tag.trim());
        if (loose && m) {
          const unsafe = [loose[1], loose[2], loose[3]].some((c) => !Number.isSafeInteger(Number(c)));
          expect(unsafe, "rejected-canonical-only-when-unsafe").toBe(true);
        }
      }
    }),
  );

  propTest(
    "computeNextReleaseTag: canonical strictly-monotone successor or a clean throw — never vNaN/vInfinity",
    { maxRuns: 250 },
    property(tagGen, bumpGen, (tag, bump) => expectNextTag(tag, bump)),
  );

  propTest(
    "computeNextReleaseTag: null/undefined/empty/whitespace first-release tags yield v0.1.0",
    { maxRuns: 100 },
    property(
      gen.option(gen.constantFrom("", "   ", "\t\n")),
      gen.bool(),
      (tag, useNullish) => {
        const input = useNullish ? (tag === null ? null : undefined) : tag;
        expect(computeNextReleaseTag(input as never, "patch")).toBe("v0.1.0");
      },
    ),
  );
});

// ============================================================================
// 2. selectPrunableWorktrees — never main/current/dirty/unmerged/locked/fresh
// ============================================================================

const WT_PATHS = ["/repo", "/wt-a", "/wt-b", "/wt-c"] as const;
const MIN_30 = 30 * 60_000;

interface WtSpec {
  branchName: string | null;
  detached: boolean;
  locked: boolean;
  bare: boolean;
  clean: boolean;
  cleanThrows: boolean;
  merged: boolean;
  exists: boolean;
  ageMs: number | null | undefined;
}

const ageGen = gen.constantFrom<number | null | undefined>(
  null, undefined, NaN, -1000, 0, 1, MIN_30 - 1, MIN_30, MIN_30 + 1, 61 * 60_000, Infinity,
);

const wtSpecGen = gen.record({
  branchName: gen.constantFrom<string | null>("main", "t3/good", "t3/fresh", "feature/x", null),
  detached: gen.bool(),
  locked: gen.bool(),
  bare: gen.bool(),
  clean: gen.bool(),
  cleanThrows: gen.bool(),
  merged: gen.bool(),
  exists: gen.bool(),
  ageMs: ageGen,
});

const minAgeModeGen = gen.constantFrom("omit", "zero", "thirty", "nan", "negative", "infinity");

function specToEntry(spec: WtSpec, path: string): WorktreeEntry {
  const detached = spec.detached || spec.branchName === null;
  return {
    path,
    head: "a".repeat(40),
    branch: spec.branchName,
    bare: spec.bare,
    detached,
    locked: spec.locked,
    prunableByGit: false,
  };
}

describe("selectPrunableWorktrees properties (Stage 3F.1)", () => {
  propTest(
    "selection: prunable set exactly equals the fail-closed eligible set",
    { maxRuns: 250 },
    property(
      gen.array(wtSpecGen, { minLength: 1, maxLength: 4 }),
      gen.constantFrom(...WT_PATHS),
      gen.option(gen.constantFrom("main", "t3/good", "t3/fresh", "feature/x")),
      minAgeModeGen,
      (specs, currentPath, branchOnlyOpt, minAgeMode) => {
        const worktrees = specs.map((s, i) => specToEntry(s, WT_PATHS[i]!));
        const cleanByPath = new Map<string, WtSpec>(specs.map((s, i): [string, WtSpec] => [WT_PATHS[i]!, s]));
        const mergedBranches = new Set<string>(["main"]);
        specs.forEach((s) => {
          if (s.merged && s.branchName) mergedBranches.add(s.branchName);
        });
        const branchOnly = branchOnlyOpt ?? null;
        const minAgeOpts: { minAgeMin?: number } =
          minAgeMode === "omit" ? {}
          : minAgeMode === "zero" ? { minAgeMin: 0 }
          : minAgeMode === "thirty" ? { minAgeMin: 30 }
          : minAgeMode === "nan" ? { minAgeMin: NaN }
          : minAgeMode === "negative" ? { minAgeMin: -5 }
          : { minAgeMin: Infinity };

        const { prunable, skipped } = selectPrunableWorktrees({
          worktrees,
          mergedBranches,
          mainPath: "/repo",
          currentPath,
          isClean: (p: string) => {
            const s = cleanByPath.get(p);
            if (s?.cleanThrows) throw new Error("git status exploded");
            return s?.clean ?? false;
          },
          exists: (p: string) => cleanByPath.get(p)?.exists ?? false,
          ageMsOf: (p: string) => (cleanByPath.get(p)?.ageMs ?? null) as number | null,
          branchOnly,
          ...minAgeOpts,
        });

        // Partition: every entry is prunable xor skipped, exactly once.
        expect(prunable.length + skipped.length, "partition").toBe(worktrees.length);
        expect(new Set([...prunable.map((w) => w.path), ...skipped.map((s) => s.path)]).size, "disjoint").toBe(worktrees.length);

        const effMinAgeMs: number | undefined =
          minAgeMode === "omit" ? undefined
          : minAgeMode === "zero" ? 0
          : minAgeMode === "thirty" ? MIN_30
          : minAgeMode === "nan" ? Infinity // invalid min-age must fail closed
          : minAgeMode === "negative" ? -5 * 60_000
          : Infinity;

        const eligible = (w: WorktreeEntry): boolean => {
          const s = cleanByPath.get(w.path)!;
          if (s.bare || s.locked || w.detached || !w.branch) return false;
          if (w.branch === "main") return false;
          if (w.path === "/repo" || w.path === currentPath) return false;
          if (branchOnly !== null && w.branch !== branchOnly) return false;
          if (!mergedBranches.has(w.branch)) return false;
          if (!s.exists || s.cleanThrows || !s.clean) return false;
          if (branchOnly !== null && w.branch === branchOnly) return true;
          if (effMinAgeMs === undefined || effMinAgeMs <= 0) return true;
          const age = s.ageMs;
          return typeof age === "number" && Number.isFinite(age) && age >= effMinAgeMs;
        };

        expect(
          prunable.map((w) => w.path).sort(),
          "prunable-equals-eligible",
        ).toEqual(worktrees.filter(eligible).map((w) => w.path).sort());

        // Belt-and-braces invariants on every selected entry.
        for (const w of prunable) {
          expect(w.path).not.toBe("/repo");
          expect(w.path).not.toBe(currentPath);
          expect(w.branch).not.toBe("main");
          expect(w.locked).toBe(false);
          expect(w.bare).toBe(false);
        }
      },
    ),
  );
});

// ============================================================================
// Pinned counterexamples (shrunk tpbt1_ tokens from the pre-fix hunt)
// ============================================================================

const wt = (path: string, branch: string | null, extra: Partial<WorktreeEntry> = {}): WorktreeEntry => ({
  path, head: "a".repeat(40), branch, bare: false, detached: branch === null, locked: false, prunableByGit: false, ...extra,
});

describe("pinned openark-cli counterexamples (Stage 3F.1)", () => {
  test("pinned: huge version components never yield v1e21-style tags", () => {
    expect(parseVersionTag("v999999999999999999999999.0.0")).toBeNull();
    expect(parseVersionTag("v9007199254740992.0.0")).toBeNull();
    expect(parseVersionTag(`v${"9".repeat(400)}.0.0`)).toBeNull();
    expect(() => computeNextReleaseTag("v999999999999999999999999.0.0", "patch")).toThrow(/invalid latest release tag/);
    // Bumping a component already at MAX_SAFE_INTEGER must fail closed.
    expect(() => computeNextReleaseTag(`v0.0.${MAX_SAFE}`, "patch")).toThrow(/overflow|invalid/);
    expect(() => computeNextReleaseTag(`v0.${MAX_SAFE}.0`, "minor")).toThrow(/overflow|invalid/);
  });

  test("pinned: leading-zero components are non-canonical and rejected", () => {
    expect(parseVersionTag("v01.2.3")).toBeNull();
    expect(parseVersionTag("v1.02.3")).toBeNull();
    expect(parseVersionTag("v1.2.003")).toBeNull();
    expect(parseVersionTag("v0.0.0")).toEqual({ major: 0, minor: 0, patch: 0 });
  });

  test("pinned: NaN/undefined age fails closed as too-fresh (never pruned)", () => {
    const base = {
      worktrees: [wt("/repo", "main"), wt("/wt-a", "t3/fresh")],
      mergedBranches: new Set(["main", "t3/fresh"]),
      mainPath: "/repo",
      currentPath: "/repo",
      isClean: () => true,
      minAgeMin: 30,
    };
    expect(selectPrunableWorktrees({ ...base, ageMsOf: () => NaN }).prunable).toEqual([]);
    expect(selectPrunableWorktrees({ ...base, ageMsOf: () => undefined as never }).prunable).toEqual([]);
    expect(selectPrunableWorktrees({ ...base, ageMsOf: () => null }).prunable).toEqual([]);
  });

  test("pinned: NaN min-age fails closed instead of disabling the freshness guard", () => {
    const { prunable } = selectPrunableWorktrees({
      worktrees: [wt("/repo", "main"), wt("/wt-a", "t3/fresh")],
      mergedBranches: new Set(["main", "t3/fresh"]),
      mainPath: "/repo",
      currentPath: "/repo",
      isClean: () => true,
      ageMsOf: () => 0,
      minAgeMin: NaN,
    });
    expect(prunable).toEqual([]);
  });

  test("pinned: a worktree on branch main is never selected (branch -d main guard)", () => {
    const { prunable } = selectPrunableWorktrees({
      worktrees: [wt("/repo", "main"), wt("/wt-a", "main")],
      mergedBranches: new Set(["main"]),
      mainPath: "/repo",
      currentPath: "/repo",
      isClean: () => true,
      ageMsOf: () => 61 * 60_000,
      minAgeMin: 30,
    });
    expect(prunable).toEqual([]);
  });

  test("pinned: throwing clean/exists/age probes never crash selection and never select", () => {
    const base = {
      worktrees: [wt("/repo", "main"), wt("/wt-a", "t3/good")],
      mergedBranches: new Set(["main", "t3/good"]),
      mainPath: "/repo",
      currentPath: "/repo",
      minAgeMin: 30,
    };
    expect(
      selectPrunableWorktrees({ ...base, isClean: () => { throw new Error("boom"); }, ageMsOf: () => 61 * 60_000 }).prunable,
    ).toEqual([]);
    expect(
      selectPrunableWorktrees({ ...base, isClean: () => true, exists: () => { throw new Error("boom"); }, ageMsOf: () => 61 * 60_000 }).prunable,
    ).toEqual([]);
    expect(
      selectPrunableWorktrees({ ...base, isClean: () => true, ageMsOf: () => { throw new Error("boom"); } }).prunable,
    ).toEqual([]);
  });
});

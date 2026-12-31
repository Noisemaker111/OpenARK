import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  blockCoverage,
  checkAnswerVerdicts,
  checkStagedScripts,
  fetchScripts,
  scriptCommitFromScore,
  stageScriptEvidence,
  validateAnswerVerdictsText,
  validateScriptVerdictsText,
} from "./list-publication";

const roots: string[] = [];
afterEach(() => {
  while (roots.length > 0) rmSync(roots.pop()!, { recursive: true, force: true });
});
function tempRoot(label: string): string {
  const root = mkdtempSync(join(tmpdir(), `list-publication-${label}-`));
  roots.push(root);
  return root;
}

function git(cwd: string, ...args: string[]): string {
  const result = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (result.exitCode !== 0) throw new Error(`git ${args.join(" ")} failed: ${result.stderr}`);
  return result.stdout.toString().trim();
}

const OLD = "a".repeat(40);
const VERDICTS = [
  "/Game/Package\tScriptA\texact\t3\t3\t1\t\t",
  "/Game/Package\tScriptB\tpartly\t2\t2\t1\t\t",
].join("\n") + "\n";
const CLIENT_VERDICTS = [
  "/Game/Package\tClientScript\texact\t4\t4\t1\t\t",
].join("\n") + "\n";

function evidence(score: string = JSON.stringify({ commit: OLD, at: "2026-01-01T00:00:00Z", said: "2 scripts: 1 exact, 1 partly" })): {
  dir: string;
  root: string;
} {
  const root = tempRoot("evidence");
  const dir = join(root, "evidence");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "score.json"), score);
  writeFileSync(join(dir, "verdicts.tsv"), VERDICTS);
  return { root, dir };
}

function fixtureRepo(withBranch = true): { root: string; work: string; old: string } {
  const root = tempRoot("repo");
  const origin = join(root, "origin.git");
  const work = join(root, "work");
  git(root, "init", "-q", "--bare", origin);
  git(root, "init", "-q", work);
  git(work, "config", "user.email", "test@example.com");
  git(work, "config", "user.name", "Test");
  git(work, "symbolic-ref", "HEAD", "refs/heads/main");
  writeFileSync(join(work, "README"), "fixture\n");
  git(work, "add", "README");
  git(work, "commit", "-qm", "source");
  const old = git(work, "rev-parse", "HEAD");
  git(work, "remote", "add", "origin", origin);
  git(work, "push", "-q", "-u", "origin", "main");
  if (withBranch) {
    git(work, "checkout", "-q", "--orphan", "script-verdicts");
    git(work, "rm", "-q", "-rf", ".");
    writeFileSync(join(work, "score.json"), JSON.stringify({ commit: old, at: "2026-01-01T00:00:00Z", said: "2 scripts" }));
    writeFileSync(join(work, "verdicts.tsv"), VERDICTS);
    writeFileSync(join(work, "client-verdicts.tsv"), CLIENT_VERDICTS);
    git(work, "add", "score.json", "verdicts.tsv", "client-verdicts.tsv");
    git(work, "commit", "-qm", "script verdicts");
    git(work, "push", "-q", "origin", "script-verdicts");
    git(work, "checkout", "-q", "main");
    writeFileSync(join(work, "README"), "newer main than script verdicts\n");
    git(work, "commit", "-qam", "advance main");
    git(work, "push", "-q", "origin", "main");
  }
  return { root, work, old };
}

describe("script verdict evidence", () => {
  test("fetches exact old source evidence and removes stale duplicate paths", () => {
    const { root, work, old } = fixtureRepo();
    mkdirSync(join(work, "stock-answers"), { recursive: true });
    mkdirSync(join(work, "client-answers"), { recursive: true });
    writeFileSync(join(work, "stock-answers/script-verdicts.tsv"), "STALE SERVER\n");
    writeFileSync(join(work, "client-answers/script-verdicts.tsv"), "STALE CLIENT\n");
    const evidenceDir = join(root, "fetched");
    expect(fetchScripts("server", work, evidenceDir)).toBe(old);
    expect(git(work, "rev-parse", "HEAD")).not.toBe(old);
    expect(readFileSync(join(work, "stock-answers/script-verdicts.tsv"), "utf8")).toBe(VERDICTS);
    expect(existsSync(join(work, "client-answers/script-verdicts.tsv"))).toBe(false);
    checkStagedScripts("server", evidenceDir, work);

    writeFileSync(join(work, "client-answers/script-verdicts.tsv"), "STALE CLIENT\n");
    expect(fetchScripts("client", work, evidenceDir)).toBe(old);
    expect(readFileSync(join(work, "stock-answers/script-verdicts.tsv"), "utf8")).toBe(VERDICTS);
    expect(readFileSync(join(work, "client-answers/script-verdicts.tsv"), "utf8")).toBe(CLIENT_VERDICTS);
    checkStagedScripts("client", evidenceDir, work);

    writeFileSync(join(work, "stock-answers/script-verdicts.tsv"), "TAMPERED\n");
    expect(() => checkStagedScripts("client", evidenceDir, work)).toThrow(/does not match fetched/);
  });

  test("failed fetch is an explicit error and does not stage stale files", () => {
    const { work } = fixtureRepo(false);
    mkdirSync(join(work, "stock-answers"), { recursive: true });
    writeFileSync(join(work, "stock-answers/script-verdicts.tsv"), "STALE\n");
    expect(() => fetchScripts("server", work, join(tempRoot("fetched"), "evidence"))).toThrow(/could not fetch script-verdicts/);
    expect(readFileSync(join(work, "stock-answers/script-verdicts.tsv"), "utf8")).toBe("STALE\n");
  });

  test("missing, invalid, conflicting and empty evidence is rejected", () => {
    const valid = evidence();
    expect(stageScriptEvidence("server", valid.dir, valid.root)).toBe(OLD);

    expect(() => scriptCommitFromScore("")).toThrow(/empty/);
    expect(() => scriptCommitFromScore("{")).toThrow(/not valid JSON/);
    expect(() => scriptCommitFromScore("[]")).toThrow(/not a JSON object/);
    expect(() => scriptCommitFromScore("{}")).toThrow(/has no commit/);
    expect(() => scriptCommitFromScore(JSON.stringify({ commit: "abc" }))).toThrow(/not a full git commit/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", "")).toThrow(/is empty/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", "/Game/P\tFoo\texact\t1\n")).toThrow(/expected 8/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", "/Game/P\tFoo\tbogus\t1\t1\t1\t\t\n")).toThrow(/invalid state/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", "/Game/P\t\tcarries\t0\t\t\tA\tB\n")).toThrow(/no script verdicts/);

    const noVerdicts = evidence();
    rmSync(join(noVerdicts.dir, "verdicts.tsv"));
    expect(() => validateScriptEvidenceText(noVerdicts.dir)).toThrow(/no verdicts.tsv/);

    const emptyVerdicts = evidence();
    writeFileSync(join(emptyVerdicts.dir, "verdicts.tsv"), "");
    expect(() => stageScriptEvidence("server", emptyVerdicts.dir, emptyVerdicts.root)).toThrow(/verdicts.tsv is empty/);

    const missingClient = evidence();
    expect(() => stageScriptEvidence("client", missingClient.dir, missingClient.root)).toThrow(/no client-verdicts.tsv/);
    writeFileSync(join(missingClient.dir, "client-verdicts.tsv"), "");
    expect(() => stageScriptEvidence("client", missingClient.dir, missingClient.root)).toThrow(/client-verdicts.tsv is empty/);
  });

  test("rejects impossible script counts and conflicting duplicate keys while allowing carries", () => {
    const row = (pkg: string, script: string, state: string, asked: string, need: string, runs: string, why = "", more = ""): string =>
      `${pkg}\t${script}\t${state}\t${asked}\t${need}\t${runs}\t${why}\t${more}\n`;
    const carries = row("/Game/P", "", "carries", "2", "", "", "/Game/P|/Game/Base", "Bone");
    expect(validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "exact", "3", "3", "1"))).toBe(1);
    expect(validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "exact", "3", "3", "1") + carries)).toBe(2);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "exact", "3", "4", "1"))).toThrow(/exact with mismatched steps/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "exact", "3", "3", "0"))).toThrow(/no probes/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "exact", "0", "0", "1"))).toThrow(/no probes/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "partly", "4", "3", "1"))).toThrow(/mismatched steps/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "partly", "2", "2", "x"))).toThrow(/invalid runs count/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "partly", "x", "2", "1"))).toThrow(/invalid asked count/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "", "carries", "x", "", "", "A", "B"))).toThrow(/invalid count/);
    expect(() => validateScriptVerdictsText("verdicts.tsv", row("/Game/P", "Foo", "carries", "0", "", "", "A", "B"))).toThrow(/carries row with a script/);
    expect(() => validateScriptVerdictsText(
      "verdicts.tsv",
      row("/Game/P", "Foo", "exact", "3", "3", "1") + row("/Game/P", "Foo", "partly", "3", "3", "1"),
    )).toThrow(/conflicting duplicate key/);
  });

  test("is stricter about answer verdict evidence", () => {
    const header = "function\tcolumn\tsame\tdiffer\tnot_asked\treason\tblocks_reached\tblocks_total";
    expect(validateAnswerVerdictsText(`${header}\nA\tx\t1\t0\t0\t\t2\t2\n`)).toBe(1);
    expect(validateAnswerVerdictsText(`${header}\n# f2cfb1ee92da94c4\nA\tx\t1\t0\t0\t\t2\t2\n`)).toBe(1);
    expect(() => validateAnswerVerdictsText("")).toThrow(/empty/);
    expect(() => validateAnswerVerdictsText("function\tcolumn\n")).toThrow(/invalid header/);
    expect(() => validateAnswerVerdictsText(`${header}\n`)).toThrow(/no rows/);
    expect(() => validateAnswerVerdictsText(`${header}\n# f2cfb1ee92da94c4\n`)).toThrow(/no rows/);
    expect(() => validateAnswerVerdictsText(`${header}\n# not-a-code\nA\tx\t1\t0\t0\t\t2\t2\n`)).toThrow(/expected 8/);
    expect(() => validateAnswerVerdictsText(`${header}\n#\nA\tx\t1\t0\t0\t\t2\t2\n`)).toThrow(/expected 8/);
    expect(() => validateAnswerVerdictsText(`${header}\nA\tx\t1\t0\n`)).toThrow(/expected 8/);
    expect(() => validateAnswerVerdictsText(`${header}\nA\tx\t1\tnope\t0\t\t2\t2\n`)).toThrow(/invalid count/);
    const root = tempRoot("answers");
    expect(() => checkAnswerVerdicts(join(root, "missing.tsv"))).toThrow(/missing answer verdicts/);
  });

  test("accepts real shader verdict metadata and rows after the standard answer header", () => {
    const header = "function\tcolumn\tsame\tdiffer\tnot_asked\treason\tblocks_reached\tblocks_total\n";
    const shaders = readFileSync(resolve(import.meta.dir, "../client-answers/shader-verdicts.tsv"), "utf8");
    expect(validateAnswerVerdictsText(`${header}${shaders}`)).toBeGreaterThan(0);
    expect(() => validateAnswerVerdictsText(`${header}${shaders.replace("# ", "# malformed ")}`)).toThrow();
  });
});

function validateScriptEvidenceText(evidenceDir: string): void {
  // Stage on a throwaway root so the source evidence validation runs unchanged.
  stageScriptEvidence("server", evidenceDir, tempRoot("stage"));
}

describe("client function coverage summary", () => {
  const marks = [
    "exact\tHUD\tClass::GoodBlock",
    "exact\tshared\tClass::GoodBlock",
    "exact\tHUD\tClass::FullBlock",
    "exact\tHUD\tClass::FullFrame",
    "exact\tHUD\tClass::PartialFrame",
    "exact\tHUD\tClass::Conflict",
    "exact\tHUD\tClass::UnitConflict",
    "exact\tHUD\tClass::Blank",
    "exact\tHUD\tClass::Missing",
    "exact\tscript\t/Game/Pkg::Script",
    "there\tHUD\tClass::NotExact",
    "344 partly\tHUD\tof the content",
  ].join("\n") + "\n";
  const verdicts = [
    "function\tcolumn\tsame\tdiffer\tnot_asked\treason\tblocks_reached\tblocks_total",
    "# f2cfb1ee92da94c4",
    "Class::GoodBlock\tfirst\t1\t0\t0\t\t3\t5",
    "Class::GoodBlock\tsecond\t1\t0\t0\t\t3\t5",
    "Class::FullBlock\tvalue\t1\t0\t0\t\t5\t5",
    "Class::FullFrame\teffect...\t1\t0\t0\t\t2\t2",
    "Class::PartialFrame\teffect...\t1\t0\t0\t\t1\t3",
    "Class::Conflict\tfirst\t1\t0\t0\t\t2\t4",
    "Class::Conflict\tsecond\t1\t0\t0\t\t3\t4",
    "Class::UnitConflict\teffect...\t1\t0\t0\t\t1\t2",
    "Class::UnitConflict\tother\t1\t0\t0\t\t1\t2",
    "Class::Blank\tvalue\t1\t0\t0\t\t\t",
    "/Game/SomePackage\tClass::GoodBlock\t0\t1\t0\t\t\t",
    "Class::NotExact\tvalue\t0\t1\t0\t\t1\t1",
  ].join("\n") + "\n";

  test("deduplicates keys and rows, separates units, excludes conflicts and counts unknowns", () => {
    const summary = blockCoverage(marks, verdicts, { commit: "b".repeat(40), scriptCommit: "c".repeat(40), at: "2026-01-01T00:00:00Z" });
    expect(summary.markedExactKeys).toBe(8);
    expect(summary.exactKeysWithCoverage).toBe(4);
    expect(summary.partialKeys).toBe(2);
    expect(summary.completeKeys).toBe(2);
    expect(summary.unknownKeys).toBe(4);
    expect(summary.conflictingKeys).toBe(2);
    expect(summary.units.basicBlocks).toEqual({ functions: 2, partial: 1, complete: 1, reached: 8, total: 10, percent: 80 });
    expect(summary.units.entryPlusEdges).toEqual({ functions: 2, partial: 1, complete: 1, reached: 3, total: 5, percent: 60 });
    expect("reached" in summary).toBe(false);
    expect(summary.basis).toContain("not summed");
    expect(summary.basis).toContain("partial, not wrong");
    expect(summary.commit).toBe("b".repeat(40));
    expect(summary.scriptCommit).toBe("c".repeat(40));
  });

  test("rejects invalid verdict evidence before summarizing", () => {
    expect(() => blockCoverage(marks, "not a verdict table\n")).toThrow(/invalid header/);
  });
});

test("server-list publication wires exact script evidence and coverage", () => {
  const workflow = readFileSync(resolve(import.meta.dir, "../.github/workflows/server-list.yml"), "utf8");
  expect(workflow).toContain("bun tools/list-publication.ts fetch-scripts");
  expect(workflow).toContain("bun tools/list-publication.ts check-scripts");
  expect(workflow).toContain("bun tools/list-publication.ts check-verdicts");
  expect(workflow).toContain("bun tools/list-publication.ts coverage");
  expect(workflow).toContain("scriptCommit");
  expect(workflow).toContain("coverage.json");
  expect(workflow).not.toContain("if git fetch -q origin script-verdicts");
});

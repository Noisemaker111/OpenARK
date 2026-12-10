import { expect, test } from "bun:test";
import { findTestFiles, planSteps, repoCheckFindings, summarizeBunTest, summarizeRepoCheck } from "./check.ts";

test("check.ts plans every tools test file as its own step, plus tsc and repo-check", () => {
  const files = findTestFiles();
  expect(files).toContain("tools/vps.test.ts");
  expect(files).toContain("tools/bench/hidden-launch.test.ts");
  expect(files).toContain("tools/check.test.ts");
  const names = planSteps().map((s) => s.name);
  expect(names.filter((n) => n.endsWith(".test.ts"))).toHaveLength(files.length);
  expect(names).toContain("repo-check");
  expect(names.some((n) => n.startsWith("tsc"))).toBe(true);
});

test("summaries read bun test and repo-check output", () => {
  expect(summarizeBunTest(" 58 pass\n 0 fail\n")).toBe("58 pass / 0 fail");
  expect(summarizeRepoCheck('{"errors":[],"warnings":[],"dumbWaits":0,"docsBroken":0}')).toBe("0 code findings, 0 dumb waits, 0 broken doc refs");
  const j = JSON.stringify({ errors: ["stale worktree: /tmp/wt", "doc drift: a.md:1 -> x"], warnings: ["unmerged branch: b", "no LF line endings: x"] });
  expect(repoCheckFindings(j)).toEqual({ code: ["doc drift: a.md:1 -> x", "no LF line endings: x"], hygiene: ["stale worktree: /tmp/wt"] });
  expect(summarizeRepoCheck('{"errors":[],"warnings":[],"dumbWaits":0,"docsBroken":0}\n(node:1) [MODULE_TYPELESS_PACKAGE_JSON] Warning\n')).toBe(
    "0 code findings, 0 dumb waits, 0 broken doc refs",
  );
  expect(summarizeRepoCheck("garbage")).toBe("unparsed output");
});

// Stage 57: the hygiene-baseline merge driver unions keys / keeps the lower ceiling, and two
// branches that both edit the baseline and an append-hot tick list merge with zero conflicts.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  BASELINE_MERGE_DRIVER,
  baselineDriverCommand,
  ensureBaselineMergeDriver,
  formatBaseline,
  mergeBaselineObjects,
  parseBaseline,
  runBaselineMergeDriver,
} from "./merge-baseline.ts";

/** Drives real git + bun processes end to end (~5-10 s on Windows, more while cargo builds); bun's 5 s default fails it. */
const REAL_GIT_MS = 60_000;

const keepAll = () => true;
const scriptPath = fileURLToPath(new URL("./merge-baseline.ts", import.meta.url));

describe("mergeBaselineObjects", () => {
  test("unions keys added on either side and keeps the lower ceiling on both-changed keys", () => {
    const ancestor = { "a.rs": 1500, "b.rs": 1600 };
    const ours = { "a.rs": 1400, "b.rs": 1600, "d.rs": 1800 };
    const theirs = { "a.rs": 1450, "b.rs": 1500, "e.rs": 1900 };
    expect(mergeBaselineObjects(ancestor, ours, theirs, keepAll)).toEqual({
      "a.rs": 1400, "b.rs": 1500, "d.rs": 1800, "e.rs": 1900,
    });
  });

  test("a deletion on either side stays deleted; both-added keeps the lower ceiling", () => {
    const ancestor = { "a.rs": 1500, "gone.rs": 1700 };
    expect(mergeBaselineObjects(ancestor, { "a.rs": 1500 }, { "a.rs": 1400, "gone.rs": 1700 }, keepAll))
      .toEqual({ "a.rs": 1400 });
    expect(mergeBaselineObjects(ancestor, { "a.rs": 1500, "gone.rs": 1700 }, { "a.rs": 1500 }, keepAll))
      .toEqual({ "a.rs": 1500 });
    expect(mergeBaselineObjects({}, { "n.rs": 1300 }, { "n.rs": 1200 }, keepAll)).toEqual({ "n.rs": 1200 });
  });

  test("keep() drops gone or no-longer-oversize files; format is sorted one-space JSON", () => {
    const merged = mergeBaselineObjects({}, { "b.rs": 1200, "a.rs": 1200 }, { "c.rs": 1200 }, (r) => r !== "b.rs");
    expect(merged).toEqual({ "a.rs": 1200, "c.rs": 1200 });
    expect(formatBaseline({ "b.rs": 2, "a.rs": 1 })).toBe('{\n "a.rs": 1,\n "b.rs": 2\n}\n');
    expect(parseBaseline("")).toEqual({});
    expect(() => parseBaseline('{"a.rs": "big"}')).toThrow("not a positive number");
    expect(() => parseBaseline("[1]")).toThrow("not a JSON object");
  });

  test("driver command quotes the bun and script paths for git's shell", () => {
    expect(baselineDriverCommand("C:\\some dir\\tools\\merge-baseline.ts", "C:\\bun.exe"))
      .toBe('"C:/bun.exe" "C:/some dir/tools/merge-baseline.ts" %O %A %B %P');
  });
});

describe("runBaselineMergeDriver", () => {
  test("merges %A in place, drops visibly-<=1,000-line files, defers unseen files, exits 0", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-driver-"));
    try {
      const big = `${Array.from({ length: 1200 }, () => "// x").join("\n")}\n`;
      writeFileSync(path.join(root, "big.rs"), big);
      writeFileSync(path.join(root, "small.rs"), "// x\n");
      const files: Record<string, string> = {};
      for (const [name, obj] of [
        ["ancestor", { "big.rs": 1500, "gone.rs": 1500, "small.rs": 1500 }],
        ["ours", { "big.rs": 1400, "gone.rs": 1500, "small.rs": 1500 }],
        ["theirs", { "big.rs": 1500, "gone.rs": 1500, "small.rs": 1500, "big.rs ": 1500 }],
      ] as const) {
        const clean = Object.fromEntries(Object.entries(obj).map(([k, v]) => [k.trim(), v]));
        files[name] = path.join(root, name);
        writeFileSync(files[name]!, JSON.stringify(clean, null, 1));
      }
      // Root resolution uses git; run with cwd=root inside a git repo so big.rs resolves.
      const init = spawnSync("git", ["init", "-q"], { cwd: root });
      expect(init.status).toBe(0);
      const code = runBaselineMergeDriver([files.ancestor!, files.ours!, files.theirs!], root);
      expect(code).toBe(0);
      // big.rs: lower ceiling wins. small.rs: visibly <= cap, dropped. gone.rs: unseen (the
      // mid-merge invisibility limit) — kept for hygiene-check --tighten to judge on disk.
      expect(JSON.parse(readFileSync(files.ours!, "utf8"))).toEqual({ "big.rs": 1400, "gone.rs": 1500 });
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("malformed JSON exits 1 without touching %A (git reports a normal conflict)", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-driver-"));
    try {
      const ours = path.join(root, "ours");
      writeFileSync(ours, "not json");
      writeFileSync(path.join(root, "b"), "{}");
      expect(runBaselineMergeDriver([path.join(root, "missing"), ours, path.join(root, "b")], root)).toBe(1);
      expect(readFileSync(ours, "utf8")).toBe("not json");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

function git(cwd: string, args: string[]): { code: number; out: string } {
  const r = spawnSync("git", args, { cwd, encoding: "utf8" });
  return { code: r.status ?? 1, out: `${r.stdout ?? ""}${r.stderr ?? ""}` };
}
const gitOk = (cwd: string, args: string[]) => {
  const r = git(cwd, args);
  if (r.code !== 0) throw new Error(`git ${args.join(" ")} failed: ${r.out}`);
  return r.out.trim();
};

describe("ensureBaselineMergeDriver", () => {
  test("registers, is idempotent, and --check writes nothing; non-git dirs skip", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-reg-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      const dry = ensureBaselineMergeDriver(root, { check: true, scriptPath });
      expect(dry.action).toBe("would-register");
      expect(git(root, ["config", "--get", `merge.${BASELINE_MERGE_DRIVER}.driver`]).code).not.toBe(0);

      const first = ensureBaselineMergeDriver(root, { scriptPath });
      expect(first.action).toBe("registered");
      expect(gitOk(root, ["config", "--get", `merge.${BASELINE_MERGE_DRIVER}.driver`])).toBe(first.driver!);
      expect(gitOk(root, ["config", "--get", `merge.${BASELINE_MERGE_DRIVER}.name`])).toContain("lower ceiling");

      expect(ensureBaselineMergeDriver(root, { scriptPath }).action).toBe("present");
      expect(ensureBaselineMergeDriver(root, { check: true, scriptPath }).action).toBe("present");

      const plainRoot = mkdtempSync(path.join(os.tmpdir(), "openark-plain-"));
      try {
        expect(ensureBaselineMergeDriver(plainRoot, { scriptPath }).action).toBe("skipped");
        expect(existsSync(path.join(plainRoot, ".git"))).toBe(false);
      } finally {
        rmSync(plainRoot, { recursive: true, force: true });
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("two branches edit the baseline and the tick list (Stage 57 done-when proof)", () => {
  test("merges with zero conflicts: baseline union/min/drop + both tick insertions survive", () => {
    const root = mkdtempSync(path.join(os.tmpdir(), "openark-merge-"));
    try {
      gitOk(root, ["init", "-q", "-b", "main"]);
      gitOk(root, ["config", "user.name", "OpenARK test"]);
      gitOk(root, ["config", "user.email", "test@example.invalid"]);
      const baselineRel = "tools/hygiene-oversize-baseline.json";
      const writeBaseline = (obj: Record<string, number>) => {
        mkdirSync(path.dirname(path.join(root, baselineRel)), { recursive: true });
        writeFileSync(path.join(root, baselineRel), formatBaseline(obj));
      };
      const oversize = (name: string, lines = 1200) =>
        writeFileSync(path.join(root, name), `${Array.from({ length: lines }, () => "// x").join("\n")}\n`);
      const tickText = (extra?: { after: string; line: string }) =>
        [
          "fn tick() {",
          "    crate::one::tick();",
          ...(extra?.after === "one" ? [`    ${extra.line}`] : []),
          "    crate::two::tick();",
          "    crate::three::tick();",
          ...(extra?.after === "three" ? [`    ${extra.line}`] : []),
          "}",
          "",
        ].join("\n");
      const commitAll = (msg: string) => {
        gitOk(root, ["add", "-A"]);
        gitOk(root, ["commit", "-qm", msg]);
      };

      writeBaseline({ "a.rs": 1500, "b.rs": 1600, "c.rs": 1700 });
      oversize("a.rs"); oversize("b.rs"); oversize("c.rs");
      writeFileSync(path.join(root, "tick.rs"), tickText());
      writeFileSync(path.join(root, ".gitattributes"), `${baselineRel} merge=${BASELINE_MERGE_DRIVER}\n`);
      commitAll("base");

      // Branch A: tighten a, add d.rs, insert a tick call after `one`.
      gitOk(root, ["checkout", "-qb", "t3/a"]);
      writeBaseline({ "a.rs": 1400, "b.rs": 1600, "c.rs": 1700, "d.rs": 1800 });
      oversize("d.rs");
      writeFileSync(path.join(root, "tick.rs"), tickText({ after: "one", line: "crate::alpha::tick();" }));
      commitAll("a");

      // Branch B (from base): tighten b, drop c (and shrink its file), add e.rs, insert after `three`.
      gitOk(root, ["checkout", "-qb", "t3/b", "main"]);
      writeBaseline({ "a.rs": 1500, "b.rs": 1500, "e.rs": 1900 });
      oversize("e.rs");
      writeFileSync(path.join(root, "c.rs"), "// shrunk\n");
      writeFileSync(path.join(root, "tick.rs"), tickText({ after: "three", line: "crate::omega::tick();" }));
      commitAll("b");

      gitOk(root, ["checkout", "-q", "t3/a"]);
      expect(ensureBaselineMergeDriver(root, { scriptPath }).action).toBe("registered");
      const merge = git(root, ["merge", "--no-edit", "t3/b"]);
      expect(merge.code).toBe(0);
      expect(merge.out).not.toContain("CONFLICT");
      expect(gitOk(root, ["status", "--porcelain"])).toBe("");
      const mergedBaseline = JSON.parse(readFileSync(path.join(root, baselineRel), "utf8"));
      expect(mergedBaseline).toEqual({ "a.rs": 1400, "b.rs": 1500, "d.rs": 1800, "e.rs": 1900 });
      const tick = readFileSync(path.join(root, "tick.rs"), "utf8");
      expect(tick).not.toContain("<<<<<<<");
      expect(tick.indexOf("crate::one::tick")).toBeLessThan(tick.indexOf("crate::alpha::tick"));
      expect(tick.indexOf("crate::alpha::tick")).toBeLessThan(tick.indexOf("crate::two::tick"));
      expect(tick.indexOf("crate::three::tick")).toBeLessThan(tick.indexOf("crate::omega::tick"));
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }, REAL_GIT_MS);
});

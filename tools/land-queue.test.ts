import { describe, expect, setDefaultTimeout, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { enqueue, gitIn, hotfixWhy, LAND_PUSH_MARKER, oldCommits, primaryCheckoutRoot, queued, rebaseOnMoved, stackOnto, takeQueue, verdictFor } from "./land-queue.ts";

// Each scratch repo is ~20 git processes; on Windows that is several seconds.
setDefaultTimeout(60_000);

// Scratch repos must not run the PC's global lefthook on every commit/push (~seconds each on
// Windows; it timed this file out at 60 s under Cargo load, Dec 14). `core.hooksPath` below
// points at an empty dir per repo; LEFTHOOK=0 covers git calls spawned deep inside land-queue.
process.env.LEFTHOOK = "0";

/** A scratch repo with a bare origin, main pushed, and a worker branch per change (each off origin/main). */
function scratch() {
  const dir = mkdtempSync(join(tmpdir(), "land-queue-"));
  const origin = join(dir, "origin.git");
  const work = join(dir, "work");
  const run = (cwd: string, ...a: string[]) => {
    const r = gitIn(cwd)(a);
    if (r.code !== 0) throw new Error(`git ${a.join(" ")}: ${r.out}`);
    return r.out;
  };
  run(dir, "init", "-q", "--bare", "-b", "main", origin);
  run(dir, "init", "-q", "-b", "main", work);
  const noHooks = join(dir, "no-hooks");
  mkdirSync(noHooks, { recursive: true }); // empty hooks dir: no lefthook (or any hook) in scratch repos
  for (const [k, v] of [["user.name", "t"], ["user.email", "t@t"], ["commit.gpgsign", "false"], ["core.autocrlf", "false"], ["core.hooksPath", noHooks]]) run(work, "config", k!, v!);
  writeFileSync(join(work, "a.txt"), "a1\na2\na3\n");
  writeFileSync(join(work, "b.txt"), "b1\n");
  writeFileSync(join(work, ".gitignore"), "target/\n"); // as in the real repo: the queue lives in target/
  run(work, "add", ".");
  run(work, "commit", "-q", "-m", "base");
  run(work, "remote", "add", "origin", origin);
  run(work, "push", "-q", "origin", "main");
  /** A worker's ready SHA: a branch off origin/main with one commit writing `file`. */
  const worker = (name: string, file: string, text: string, msg = name) => {
    run(work, "checkout", "-q", "-b", name, "origin/main");
    writeFileSync(join(work, file), text);
    run(work, "commit", "-q", "-am", msg);
    const sha = run(work, "rev-parse", "HEAD");
    run(work, "checkout", "-q", "main");
    return sha;
  };
  return { dir, origin, work, run, worker, queue: join(work, "target", "land-queue.jsonl") };
}

describe("land queue", () => {
  test("3 queued SHAs land in one run: two stack, the conflicting one is dropped and named, one push", () => {
    const s = scratch();
    const a = s.worker("w1", "a.txt", "A-one\na2\na3\n");
    const b = s.worker("w2", "b.txt", "b1\nB-two\n");
    const c = s.worker("w3", "a.txt", "C-three\na2\na3\n"); // same line as w1
    for (const sha of [a, b, c]) enqueue(s.queue, { sha, at: "2026-12-14T19:00:00Z" });
    expect(queued(s.queue)).toHaveLength(3);

    // One land: take everything, stack in queue order, one push.
    const taken = takeQueue(s.queue, join(s.work, "target", "land", "queue-r1.jsonl"));
    expect(taken.map((e) => e.sha)).toEqual([a, b, c]);
    expect(queued(s.queue)).toHaveLength(0);
    const r = stackOnto(s.work, taken);
    expect(r.applied).toEqual([
      { sha: a, how: "fast-forward", commits: 1 },
      { sha: b, how: "rebased", commits: 1 },
    ]);
    expect(r.dropped).toEqual([{ sha: c, why: "conflicts with the stack in a.txt" }]);
    expect(s.run(s.work, "status", "--porcelain")).toBe(""); // the aborted pick left nothing behind
    expect(s.run(s.work, "rev-parse", "HEAD~1")).toBe(a); // w1 kept its SHA (its check pass is reused)
    s.run(s.work, "push", "-q", "origin", "main:main");
    expect(s.run(s.work, "log", "--format=%s", "origin/main")).toBe("w2\nw1\nbase");
  });

  test("a slice with commits written over an hour ago, or cut from a main that moved on long ago, is refused", () => {
    const s = scratch();
    const now = Date.now() / 1000, hours = (h: number) => now + h * 3600;
    // A fresh slice whose branch base main moved past 90 min ago: refused until rebased.
    const fresh = s.worker("w1", "b.txt", "b1\nfresh\n");
    process.env.GIT_COMMITTER_DATE = `@${Math.round(hours(-1.5))}`;
    writeFileSync(join(s.work, "c.txt"), "moved\n");
    s.run(s.work, "add", "c.txt");
    s.run(s.work, "commit", "-q", "-m", "main moved");
    delete process.env.GIT_COMMITTER_DATE;
    // A helper's commit from 2 h ago, re-integrated onto a branch from current main: refused (no stacked integration).
    s.run(s.work, "checkout", "-q", "-b", "integrator", "main");
    writeFileSync(join(s.work, "a.txt"), "old\na2\na3\n");
    s.run(s.work, "commit", "-q", "-am", "helper work", `--date=@${Math.round(hours(-2))}`);
    const old = s.run(s.work, "rev-parse", "HEAD");
    s.run(s.work, "checkout", "-q", "main");
    const r = stackOnto(s.work, [{ sha: old, at: "" }, { sha: fresh, at: "" }], now);
    expect(r.applied).toEqual([]);
    expect(r.dropped[0].why).toMatch(/^commit \w{10} "helper work" was written 120 min ago; slices land within 60 min/);
    expect(r.dropped[1].why).toMatch(/^its branch is based on a main that moved on 90 min ago/);
    // The same fresh slice rebased onto current main lands.
    s.run(s.work, "checkout", "-q", "w1");
    s.run(s.work, "rebase", "-q", "main");
    const rebased = s.run(s.work, "rev-parse", "HEAD");
    s.run(s.work, "checkout", "-q", "main");
    expect(stackOnto(s.work, [{ sha: rebased, at: "" }], now).applied).toEqual([{ sha: rebased, how: "fast-forward", commits: 1 }]);
    expect(oldCommits(gitIn(s.work), "origin/main..main", now)).toBeNull();
  });

  test("a SHA already on main (landed under another SHA or earlier) is reported, not re-applied", () => {
    const s = scratch();
    const a = s.worker("w1", "a.txt", "A\na2\na3\n");
    expect(stackOnto(s.work, [{ sha: a, at: "" }]).applied).toHaveLength(1);
    const again = stackOnto(s.work, [{ sha: a, at: "" }, { sha: "deadbeef", at: "" }]);
    expect(again.already).toEqual([a]);
    expect(again.dropped).toEqual([{ sha: "deadbeef", why: "no such commit in this repository" }]);
  });

  test("an append after the take starts a new queue for the next land; duplicates land once", () => {
    const s = scratch();
    enqueue(s.queue, { sha: "1111", at: "" });
    enqueue(s.queue, { sha: "1111", at: "" });
    const first = takeQueue(s.queue, join(s.work, "target", "land", "q1.jsonl"));
    expect(first.map((e) => e.sha)).toEqual(["1111"]);
    enqueue(s.queue, { sha: "2222", at: "" });
    expect(queued(s.queue).map((e) => e.sha)).toEqual(["2222"]);
    expect(takeQueue(s.queue, join(s.work, "target", "land", "q2.jsonl")).map((e) => e.sha)).toEqual(["2222"]);
    expect(takeQueue(s.queue, join(s.work, "target", "land", "q3.jsonl"))).toEqual([]);
  });

  test("a half-written line is skipped, not fatal", () => {
    const s = scratch();
    enqueue(s.queue, { sha: "aaaa", at: "" });
    writeFileSync(s.queue, `${JSON.stringify({ sha: "aaaa", at: "" })}\n{"sha":"bb`);
    expect(queued(s.queue).map((e) => e.sha)).toEqual(["aaaa"]);
  });
});

describe("primaryCheckoutRoot", () => {
  test("any linked worktree resolves to the primary checkout; outside git it falls back to cwd", () => {
    const s = scratch();
    const wt = join(s.dir, "worker-wt");
    s.run(s.work, "worktree", "add", "-q", "-b", "t3/worker-wt", wt, "main");
    const norm = (p: string) => resolve(p).replace(/\\/g, "/").toLowerCase();
    expect(norm(primaryCheckoutRoot(wt))).toBe(norm(s.work));
    expect(norm(primaryCheckoutRoot(s.work))).toBe(norm(s.work));

    const outside = mkdtempSync(join(tmpdir(), "land-queue-nogit-"));
    try {
      expect(primaryCheckoutRoot(outside)).toBe(outside);
    } finally {
      rmSync(outside, { recursive: true, force: true });
    }
  });
});

describe("hotfix trailer", () => {
  test("a Hotfix: trailer names why; anything else waits for the train", () => {
    expect(hotfixWhy("arkfix: fix crash on handover\n\nHotfix: maps crash on save since v0.1.15\nCo-Authored-By: x")).toBe("maps crash on save since v0.1.15");
    expect(hotfixWhy("arkfix: faster ticks\n\nnot a hotfix: just faster")).toBeNull();
    expect(hotfixWhy("Hotfix:   \n")).toBeNull();
  });
});

describe("origin/main moved during the gate", () => {
  /** main carries a gated stack (a.txt line 1); then another session pushes `file`/`text` straight to origin. */
  function moved(file: string, text: string) {
    const s = scratch();
    const gatedOn = s.run(s.work, "rev-parse", "origin/main");
    writeFileSync(join(s.work, "a.txt"), "STACK\na2\na3\n");
    s.run(s.work, "commit", "-q", "-am", "stack");
    s.worker("other", file, text, "pushed straight to main");
    s.run(s.work, "push", "-q", "origin", "other:main");
    s.run(s.work, "fetch", "-q", "origin", "main");
    const onto = s.run(s.work, "rev-parse", "origin/main");
    return { s, gatedOn, onto, before: s.run(s.work, "rev-parse", "HEAD"), m: rebaseOnMoved(s.work, gatedOn, onto) };
  }

  test("other files: the stack is rebased with no new gate", () => {
    const { s, onto, m } = moved("b.txt", "b1\nother\n");
    expect(m).toEqual({ moved: 1, theirs: ["b.txt"], overlap: [] });
    expect(s.run(s.work, "rev-parse", "HEAD~1")).toBe(onto);
    expect(s.run(s.work, "log", "-1", "--format=%s")).toBe("stack");
  });

  test("a file the stack changes, another hunk: rebased, and the overlap asks for a new gate", () => {
    const { s, onto, m } = moved("a.txt", "a1\na2\nOTHER\n");
    expect(m.overlap).toEqual(["a.txt"]);
    expect(m.conflict).toBeUndefined();
    expect(s.run(s.work, "rev-parse", "HEAD~1")).toBe(onto);
  });

  test("the same lines: the rebase is aborted, the stack untouched, the file named", () => {
    const { s, before, m } = moved("a.txt", "OTHER\na2\na3\n");
    expect(m.conflict).toEqual(["a.txt"]);
    expect(s.run(s.work, "rev-parse", "HEAD")).toBe(before);
    expect(s.run(s.work, "status", "--porcelain")).toBe("");
  });
});

describe(".githooks/pre-push", () => {
  test("a push to main without land's marker is refused with 'use openark land'; land's push and tags go through", () => {
    const s = scratch();
    const hooks = resolve(import.meta.dir, "..", ".githooks");
    writeFileSync(join(s.work, "b.txt"), "b1\nnew\n");
    s.run(s.work, "commit", "-q", "-am", "next");
    const push = (env: Record<string, string>, ...ref: string[]) => {
      const p = Bun.spawnSync(["git", "-c", `core.hooksPath=${hooks}`, "push", "-q", "origin", ...ref], { cwd: s.work, stdout: "pipe", stderr: "pipe", env: { ...process.env, [LAND_PUSH_MARKER]: "", ...env } });
      return { code: p.exitCode, err: p.stderr.toString() };
    };
    const bare = push({}, "main:main");
    expect(bare.code).not.toBe(0);
    expect(bare.err).toContain("use openark land");
    s.run(s.work, "tag", "v9.9.9");
    expect(push({}, "v9.9.9").code).toBe(0);
    expect(push({ [LAND_PUSH_MARKER]: "run-1" }, "main:main").code).toBe(0);
    expect(s.run(s.origin, "log", "-1", "--format=%s", "main")).toBe("next");
  });
});

describe("land --queue --wait reads each SHA's own verdict from the land result", () => {
  const r = (at: string, batch: object, extra: object = {}) => JSON.stringify({ run: `r-${at}`, stage: "land", event: "result", at, ms: 1, ok: true, batch, ...extra });
  test("landed, already on main, dropped with why, failed gate; results before the queue time are ignored", () => {
    const lines = [
      r("2026-12-21T01:00:00Z", { landed: ["aaa"], dropped: [] }),
      "{half-written",
      r("2026-12-21T02:00:00Z", { landed: [], dropped: [{ sha: "bbb", why: "conflicts with the stack in x.rs" }], failed: ["ccc"] }, { ok: false, why: "gate FAILED" }),
      r("2026-12-21T03:00:00Z", { landed: ["aaa"], dropped: [], already: ["ddd"] }),
    ];
    const since = "2026-12-21T01:30:00Z";
    expect(verdictFor(lines, "aaa", since)).toMatchObject({ kind: "landed", run: "r-2026-12-21T03:00:00Z" });
    expect(verdictFor(lines, "bbb", since)?.text).toContain("conflicts with the stack in x.rs");
    expect(verdictFor(lines, "ccc", since)).toMatchObject({ kind: "failed" });
    expect(verdictFor(lines, "ddd", since)).toMatchObject({ kind: "already" });
    expect(verdictFor(lines, "eee", since)).toBeNull();
  });
});

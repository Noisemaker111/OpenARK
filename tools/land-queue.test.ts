import { describe, expect, setDefaultTimeout, test } from "bun:test";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { droppedLine, enqueue, gitIn, hotfixWhy, LAND_PUSH_MARKER, queued, rebaseOnMoved, stackOnto, takeQueue } from "./land-queue.ts";

// Each scratch repo is ~20 git processes; on Windows that is several seconds.
setDefaultTimeout(60_000);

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
  for (const [k, v] of [["user.name", "t"], ["user.email", "t@t"], ["commit.gpgsign", "false"], ["core.autocrlf", "false"]]) run(work, "config", k!, v!);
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
    expect(r.dropped).toEqual([{ sha: c, why: "conflicts in a.txt" }]);
    expect(droppedLine(r.dropped[0]!)).toBe(`DROPPED ${c.slice(0, 10)}: conflicts in a.txt; rebase it on origin/main (openark ready) and queue it again`);
    expect(s.run(s.work, "status", "--porcelain")).toBe(""); // the aborted pick left nothing behind
    expect(s.run(s.work, "rev-parse", "HEAD~1")).toBe(a); // w1 kept its SHA (its check pass is reused)
    s.run(s.work, "push", "-q", "origin", "main:main");
    expect(s.run(s.work, "log", "--format=%s", "origin/main")).toBe("w2\nw1\nbase");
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

describe("the real land with a dropped SHA", () => {
  // Dec 14: a batch whose only SHA (1183e692) conflicted in arksave.rs printed "nothing to land" and exited 0.
  test("a batch whose only SHA conflicts exits 1 naming it, and main stays on origin/main", () => {
    const s = scratch();
    const dropped = s.worker("w1", "a.txt", "MINE\na2\na3\n");
    s.worker("other", "a.txt", "THEIRS\na2\na3\n", "landed first");
    s.run(s.work, "push", "-q", "origin", "other:main");
    enqueue(s.queue, { sha: dropped, at: "" });
    const land = join(import.meta.dir, "land.ts");
    const p = Bun.spawnSync([process.execPath, land], { cwd: s.work, stdout: "pipe", stderr: "pipe", env: { ...process.env, OPENARK_LAND_ROOT: s.work } });
    const err = p.stderr.toString();
    expect(p.exitCode).toBe(1);
    expect(err).toContain(`DROPPED ${dropped.slice(0, 10)}: conflicts in a.txt; rebase it on origin/main`);
    expect(err).toContain("1 queued SHA(s) dropped; nothing else to land");
    expect(p.stdout.toString()).not.toContain("nothing to land");
    expect(s.run(s.work, "rev-parse", "main")).toBe(s.run(s.work, "rev-parse", "origin/main"));
    const lines = readFileSync(join(s.work, "target", "land-runs.jsonl"), "utf8").trim().split("\n").map((l) => JSON.parse(l));
    expect(lines.at(-1)).toMatchObject({ event: "result", ok: false, batch: { landed: [], dropped: [{ sha: dropped, why: "conflicts in a.txt" }] } });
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

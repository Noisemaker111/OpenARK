import { describe, expect, setDefaultTimeout, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { enqueue, gitIn, hotfixWhy, queued, stackOnto, takeQueue } from "./land-queue.ts";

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
  return { dir, work, run, worker, queue: join(work, "target", "land-queue.jsonl") };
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

describe("hotfix trailer", () => {
  test("a Hotfix: trailer names why; anything else waits for the train", () => {
    expect(hotfixWhy("arkfix: fix crash on handover\n\nHotfix: maps crash on save since v0.1.15\nCo-Authored-By: x")).toBe("maps crash on save since v0.1.15");
    expect(hotfixWhy("arkfix: faster ticks\n\nnot a hotfix: just faster")).toBeNull();
    expect(hotfixWhy("Hotfix:   \n")).toBeNull();
  });
});

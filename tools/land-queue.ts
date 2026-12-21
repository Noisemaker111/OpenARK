// The land queue: workers' ready SHAs wait in target/land-queue.jsonl and one land takes them all.
//
// Jon, Dec 14: the Lead landed each thread the moment it finished (28 lands in a day), and another
// finished while one was landing. `openark land --queue <sha>` appends the SHA and returns at once;
// a land run takes EVERYTHING queued in one atomic rename, stacks the SHAs in queue order on main
// (fast-forward when it can, else cherry-pick the branch's own commits; one that conflicts is dropped
// and named, the rest go on) and runs one gate for the whole stack. When a land ends it releases its
// lock first and then looks at the queue, and a queuer appends first and then looks at the lock, so a
// SHA queued while a land runs is always taken by that land's successor (land.ts starts it).
import { spawn } from "node:child_process";
import { appendFileSync, closeSync, existsSync, mkdirSync, openSync, readFileSync, renameSync } from "node:fs";
import { dirname } from "node:path";

export interface QueueEntry { sha: string; at: string; by?: string }

export function enqueue(file: string, e: QueueEntry): void {
  mkdirSync(dirname(file), { recursive: true });
  appendFileSync(file, JSON.stringify(e) + "\n");
}

function parse(text: string): QueueEntry[] {
  const out: QueueEntry[] = [];
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    try {
      const v = JSON.parse(line) as QueueEntry;
      if (typeof v.sha === "string" && v.sha) out.push(v);
    } catch {
      // a half-written line from a queuer that died mid-append: nothing to land
    }
  }
  return out;
}

/**
 * The primary checkout root for `cwd`: the first worktree in `git worktree list --porcelain`
 * (the main working tree). Falls back to `cwd` when git fails or reports no worktree.
 * `openark land --queue` uses this so a worker worktree queues into and starts land in the primary checkout.
 */
export function primaryCheckoutRoot(cwd: string): string {
  const list = gitIn(cwd)(["worktree", "list", "--porcelain"]);
  if (list.code === 0) {
    for (const line of list.out.split(/\r?\n/)) {
      if (line.startsWith("worktree ")) {
        const p = line.slice("worktree ".length).trim();
        if (p) return p;
      }
    }
  }
  return cwd;
}

/** SHAs waiting in the queue (not yet taken by a land). */
export function queued(file: string): QueueEntry[] {
  try {
    return parse(readFileSync(file, "utf8"));
  } catch {
    return [];
  }
}

/**
 * Takes every queued entry: renames the queue to `archive` (atomic, so an append after it starts a new
 * queue for the next land) and returns its entries, oldest first, each SHA once.
 */
export function takeQueue(file: string, archive: string): QueueEntry[] {
  if (!existsSync(file)) return [];
  mkdirSync(dirname(archive), { recursive: true });
  try {
    renameSync(file, archive); // Bun and libuv open with FILE_SHARE_DELETE, so a queuer mid-append does not block it
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") return [];
    throw e;
  }
  const seen = new Set<string>();
  return parse(readFileSync(archive, "utf8")).filter((e) => !seen.has(e.sha) && seen.add(e.sha));
}

type Git = (args: string[]) => { code: number; out: string };
export function gitIn(cwd: string): Git {
  return (args) => {
    const p = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe", env: { ...process.env, GIT_EDITOR: "true" } });
    return { code: p.exitCode ?? 1, out: (p.stdout.toString() + p.stderr.toString()).trim() };
  };
}

/**
 * Slices land within an hour of being written, from a branch cut off a current origin/main (Jon, Dec 20: an
 * integrator cherry-picking helpers' stacked branches cost a long serial merge; owners land their own slices).
 */
export const SLICE_MAX_AGE_MIN = 60;

/** Commits in `range` written more than `maxMin` minutes before `now`: stacked, long-lived or re-integrated work. */
export function oldCommits(git: Git, range: string, now: number, maxMin = SLICE_MAX_AGE_MIN): string | null {
  for (const line of git(["log", "--no-merges", "--format=%H %at %s", range]).out.split("\n").filter(Boolean)) {
    const [sha, at, ...subject] = line.split(" ");
    const age = Math.round((now - Number(at)) / 60);
    if (age > maxMin)
      return `commit ${sha.slice(0, 10)} "${subject.join(" ").slice(0, 60)}" was written ${age} min ago; slices land within ${maxMin} min of being written. Redo it as a fresh commit on a branch from origin/main (no stacked branches, no integrating another worker's commits)`;
  }
  return null;
}

/** Why the slice ending at `id` may not land on HEAD, or null: its branch base is stale or it carries old commits. */
export function staleSliceWhy(git: Git, id: string, now: number, maxMin = SLICE_MAX_AGE_MIN): string | null {
  const base = git(["merge-base", id, "HEAD"]).out;
  // The first main commit after the branch's base: when main moved past it.
  const passed = git(["rev-list", "--first-parent", "--reverse", `${base}..HEAD`]).out.split("\n").filter(Boolean)[0];
  if (passed) {
    const behind = Math.round((now - Number(git(["log", "-1", "--format=%ct", passed]).out)) / 60);
    if (behind > maxMin)
      return `its branch is based on a main that moved on ${behind} min ago; branch from origin/main (git rebase origin/main) and land within ${maxMin} min`;
  }
  return oldCommits(git, `${base}..${id}`, now, maxMin);
}

export interface StackResult {
  /** Landed into the stack: `fast-forward` keeps the worker's SHA (and its recorded check pass). */
  applied: { sha: string; how: "fast-forward" | "rebased"; commits: number }[];
  /** Already in main (an earlier land carried the same commits). */
  already: string[];
  dropped: { sha: string; why: string }[];
}

/**
 * Stacks each queued SHA on the checked-out branch, in order. A SHA whose commits conflict with what is
 * already stacked is dropped (the cherry-pick is aborted, so the branch is exactly as before it) and
 * named with the conflicting files; the rest go on.
 */
export function stackOnto(cwd: string, entries: QueueEntry[], now = Date.now() / 1000): StackResult {
  const git = gitIn(cwd);
  const r: StackResult = { applied: [], already: [], dropped: [] };
  for (const { sha } of entries) {
    const full = git(["rev-parse", "--verify", "--quiet", `${sha}^{commit}`]);
    if (full.code !== 0) {
      r.dropped.push({ sha, why: "no such commit in this repository" });
      continue;
    }
    const id = full.out;
    if (git(["merge-base", "--is-ancestor", id, "HEAD"]).code === 0) {
      r.already.push(sha);
      continue;
    }
    const stale = staleSliceWhy(git, id, now);
    if (stale) {
      r.dropped.push({ sha, why: stale });
      continue;
    }
    if (git(["merge-base", "--is-ancestor", "HEAD", id]).code === 0) {
      const n = Number(git(["rev-list", "--count", `HEAD..${id}`]).out);
      const ff = git(["merge", "--ff-only", "-q", id]);
      if (ff.code === 0) r.applied.push({ sha, how: "fast-forward", commits: n });
      else r.dropped.push({ sha, why: `fast-forward failed: ${ff.out.split("\n").slice(-3).join(" ")}` });
      continue;
    }
    // The branch's own commits, minus any whose patch is already on HEAD (landed earlier under another SHA).
    const commits = git(["rev-list", "--reverse", "--no-merges", "--right-only", "--cherry-pick", `HEAD...${id}`]).out.split("\n").filter(Boolean);
    if (!commits.length) {
      r.already.push(sha);
      continue;
    }
    const pick = git(["cherry-pick", "--allow-empty", ...commits]);
    if (pick.code === 0) {
      r.applied.push({ sha, how: "rebased", commits: commits.length });
      continue;
    }
    const files = git(["diff", "--name-only", "--diff-filter=U"]).out.split("\n").filter(Boolean);
    git(["cherry-pick", "--abort"]);
    r.dropped.push({ sha, why: files.length ? `conflicts with the stack in ${files.join(", ")}` : `cherry-pick failed: ${pick.out.split("\n").slice(-3).join(" ")}` });
  }
  return r;
}

export interface Moved {
  /** Commits origin/main gained since the stack was gated. */
  moved: number;
  theirs: string[];
  /** Files both the stack and those commits change: the gate must run again on the rebased stack. */
  overlap: string[];
  /** The rebase stopped on these files (aborted, the branch is as before). */
  conflict?: string[];
}

/**
 * origin/main moved from `base` to `onto` while the stack (HEAD, on top of `base`) was in its gate (Dec 14,
 * land 9: another session pushed straight to main mid-land and the push was refused). Rebases the stack onto
 * `onto`; only an overlap in files needs a new gate, other files cannot change what the gate proved.
 */
export function rebaseOnMoved(cwd: string, base: string, onto: string): Moved {
  const git = gitIn(cwd);
  const names = (range: string[]) => git(["diff", "--name-only", ...range]).out.split("\n").filter(Boolean);
  const theirs = names([base, onto]);
  const ours = new Set(names([base, "HEAD"]));
  const r: Moved = { moved: Number(git(["rev-list", "--count", `${base}..${onto}`]).out) || 0, theirs, overlap: theirs.filter((f) => ours.has(f)) };
  const rb = git(["rebase", "-q", "--onto", onto, base]);
  if (rb.code !== 0) {
    r.conflict = git(["diff", "--name-only", "--diff-filter=U"]).out.split("\n").filter(Boolean);
    git(["rebase", "--abort"]);
    if (!r.conflict.length) r.conflict = [rb.out.split("\n").slice(-2).join(" ")];
  }
  return r;
}

/** The env var land sets on its push to main; `.githooks/pre-push` refuses a main push without it. */
export const LAND_PUSH_MARKER = "OPENARK_LAND_PUSH";

/** Starts `cmd` in the background with its output in `log`; it outlives this process. */
export function spawnDetached(cmd: string[], cwd: string, log: string): number | undefined {
  mkdirSync(dirname(log), { recursive: true });
  const fd = openSync(log, "a");
  try {
    const p = spawn(cmd[0]!, cmd.slice(1), { cwd, detached: true, stdio: ["ignore", fd, fd], windowsHide: true });
    p.unref();
    return p.pid;
  } finally {
    closeSync(fd);
  }
}

/** The `Hotfix: <why>` trailer of a commit message (a crash or data-loss fix; `train status` lists it first, Jon says when it ships). */
export function hotfixWhy(message: string): string | null {
  const m = /^Hotfix:[ \t]*(\S.*)$/im.exec(message);
  return m ? m[1]!.trim() : null;
}

export type Verdict = { kind: "landed" | "already" | "dropped" | "failed" | "waiting"; text: string; run?: string };

/** What the first land result written at or after `since` says about `sha` (ledger lines, newest last), or null. */
export function verdictFor(lines: string[], sha: string, since: string): Verdict | null {
  for (const line of lines) {
    let e: { run?: string; event?: string; at?: string; ok?: boolean; why?: string; batch?: { landed?: string[]; dropped?: { sha: string; why: string }[]; already?: string[]; failed?: string[]; waiting?: string[] } };
    try {
      e = JSON.parse(line);
    } catch {
      continue;
    }
    if (e.event !== "result" || !e.batch || (e.at ?? "") < since) continue;
    const b = e.batch;
    if (b.landed?.includes(sha)) return { kind: "landed", run: e.run, text: `landed on origin/main (land run ${e.run})` };
    if (b.already?.includes(sha)) return { kind: "already", run: e.run, text: `already on main (land run ${e.run})` };
    const d = b.dropped?.find((x) => x.sha === sha);
    if (d) return { kind: "dropped", run: e.run, text: `dropped from the batch: ${d.why} (land run ${e.run})` };
    if (b.waiting?.includes(sha)) return { kind: "waiting", run: e.run, text: `waits for a live game: it changes client code, and lands by itself after its live swap into Jon's game (bun tools/gate/live-wait.ts status; land run ${e.run})` };
    if (b.failed?.includes(sha)) return { kind: "failed", run: e.run, text: `the batch's gate failed: ${e.why ?? "see target/land/"}; main was put back (land run ${e.run})` };
  }
  return null;
}

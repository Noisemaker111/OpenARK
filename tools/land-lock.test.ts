import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type LandEvent, pidAlive, readLock, releaseLock, runState, takeLock } from "./land-lock.ts";

const tmp = () => join(mkdtempSync(join(tmpdir(), "land-lock-")), "land.lock");
/**
 * A private land state dir (lock + queue) for spawning the real tools/land.ts.
 *
 * land.ts resolves its state to the PRIMARY checkout (via `git worktree list`), so a test
 * running in a linked worktree (or racing a real primary-checkout test) would otherwise create,
 * queue into, and delete the live primary land.lock/land-queue.jsonl — and could silently skip
 * or fail when they already exist. OPENARK_LAND_STATE_DIR points land.ts at this scratch dir
 * instead; git operations (rev-parse) still work because every worktree shares the repository.
 */
const isolatedLandState = () => {
  const base = mkdtempSync(join(tmpdir(), "land-state-"));
  const stateDir = join(base, "target");
  mkdirSync(stateDir, { recursive: true });
  return {
    base,
    stateDir,
    lock: join(stateDir, "land.lock"),
    queue: join(stateDir, "land-queue.jsonl"),
    // NO_START: whatever the lock says, these queues never start a real land on the shared repository.
    env: { ...process.env, OPENARK_LAND_STATE_DIR: stateDir, OPENARK_LAND_NO_START: "1" },
    cleanup: () => rmSync(base, { recursive: true, force: true }),
  };
};
const me = (pid: number, run = "r1") => ({ pid, run, at: "2026-12-14T17:44:25Z" });

describe("one land per checkout", () => {
  test("a second land refuses at once while the first one's pid is alive, naming it", () => {
    const f = tmp();
    expect(takeLock(f, me(process.pid)).ok).toBe(true);
    const second = takeLock(f, me(process.pid + 1, "r2"));
    expect(second.ok).toBe(false);
    if (!second.ok) expect(second.why).toMatch(new RegExp(`pid ${process.pid}, run r1`));
    releaseLock(f);
    expect(existsSync(f)).toBe(false);
    expect(takeLock(f, me(process.pid, "r3")).ok).toBe(true);
  });

  test("a killed land's lock (pid gone) is taken over", () => {
    const f = tmp();
    writeFileSync(f, JSON.stringify(me(4242)));
    expect(takeLock(f, me(process.pid, "r2"), () => false).ok).toBe(true);
    expect(readLock(f)?.run).toBe("r2");
  });

  test("an unreadable lock counts as held (another land is between create and write)", () => {
    const f = tmp();
    writeFileSync(f, "");
    expect(takeLock(f, me(process.pid), () => false).ok).toBe(false);
  });

  test("release leaves another land's lock alone", () => {
    const f = tmp();
    takeLock(f, me(process.pid));
    releaseLock(f, process.pid + 1);
    expect(readLock(f)?.pid).toBe(process.pid);
  });

  test("pidAlive: this process yes, a spent child no", () => {
    expect(pidAlive(process.pid)).toBe(true);
    const p = Bun.spawnSync([process.execPath, "-e", "0"]);
    expect(pidAlive(p.pid)).toBe(false);
  });

  test("the real land refuses in well under a second while a live land holds the lock (isolated state, any checkout)", () => {
    const root = resolve(import.meta.dir, "..");
    const iso = isolatedLandState(); // never the primary checkout's live land.lock, worktree or not
    // A live stand-in holder: this test process.
    expect(takeLock(iso.lock, me(process.pid, "test-holder")).ok).toBe(true);
    try {
      const t = performance.now();
      const p = Bun.spawnSync([process.execPath, join(root, "tools", "land.ts")], { cwd: root, env: iso.env, stdout: "pipe", stderr: "pipe" });
      expect(p.exitCode).toBe(1);
      expect(p.stderr.toString()).toMatch(/another openark land is running here: pid \d+, run test-holder/);
      expect(performance.now() - t).toBeLessThan(5000);
    } finally {
      releaseLock(iso.lock);
      iso.cleanup();
    }
  });
});

describe("land state from its ledger", () => {
  const at = "2026-12-14T17:44:25Z";
  const ev: LandEvent[] = [
    { run: "a", stage: "prepare", event: "start", at, pid: 1 },
    { run: "a", stage: "prepare", event: "end", at, ms: 900, ok: true },
    { run: "a", stage: "check", event: "start", at, pid: 1 },
    { run: "a", stage: "parity", event: "start", at, pid: 1 },
    { run: "a", stage: "check", event: "end", at, ms: 87000, ok: false },
    { run: "b", stage: "prepare", event: "start", at, pid: 2 },
  ];
  test("a land whose check failed while parity still runs is not finished", () => {
    expect(runState(ev, "a")).toEqual({ done: false, ok: undefined, running: ["parity"], failed: ["check"] });
  });
  test("its result line says it ended and how", () => {
    const done = [...ev, { run: "a", stage: "parity", event: "end", at, ms: 1, ok: true }, { run: "a", stage: "land", event: "result", at, ms: 2, ok: false, why: "gate FAILED" }] as LandEvent[];
    expect(runState(done, "a")).toEqual({ done: true, ok: false, running: [], failed: ["check"] });
  });
});

describe("land --queue", () => {
  test("while a land holds the lock it queues the SHA and returns at once, starting no second land", () => {
    const root = resolve(import.meta.dir, "..");
    const iso = isolatedLandState(); // scratch lock/queue: works in linked worktrees, never touches the primary checkout's live ones
    const { lock, queue } = iso;
    expect(takeLock(lock, me(process.pid, "test-holder")).ok).toBe(true);
    try {
      const head = Bun.spawnSync(["git", "rev-parse", "HEAD"], { cwd: root }).stdout.toString().trim();
      const t = performance.now();
      const p = Bun.spawnSync([process.execPath, join(root, "tools", "land.ts"), "--queue", head], { cwd: root, env: iso.env, stdout: "pipe", stderr: "pipe" });
      expect(p.exitCode).toBe(0);
      expect(p.stdout.toString()).toMatch(/queued [0-9a-f]{10} .*\(1 waiting\)/);
      expect(p.stdout.toString()).toMatch(/land run test-holder \(pid \d+\) is running/);
      expect(performance.now() - t).toBeLessThan(5000);
      expect(readFileSync(queue, "utf8")).toContain(`"sha":"${head}"`);
      const bad = Bun.spawnSync([process.execPath, join(root, "tools", "land.ts"), "--queue", "not-a-commit"], { cwd: root, env: iso.env, stdout: "pipe", stderr: "pipe" });
      expect(bad.exitCode).toBe(1);
      expect(bad.stderr.toString()).toContain("not-a-commit is not a commit");
    } finally {
      releaseLock(lock);
      iso.cleanup();
    }
  });

  test("--queue A B enqueues both; one invalid SHA enqueues none; bare --queue exits 2", () => {
    const root = resolve(import.meta.dir, "..");
    const iso = isolatedLandState(); // scratch lock/queue: works in linked worktrees, never touches the primary checkout's live ones
    const { lock, queue } = iso;
    expect(takeLock(lock, me(process.pid, "test-holder")).ok).toBe(true);
    try {
      const gitSha = (...a: string[]) => Bun.spawnSync(["git", ...a], { cwd: root, stdout: "pipe" }).stdout.toString().trim();
      // A second real commit object without relying on history: compute boxes check out shallow (no HEAD~1).
      const head = gitSha("rev-parse", "HEAD");
      const prev = gitSha("-c", "user.name=t", "-c", "user.email=t@t", "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "land-lock test: second queued SHA");
      const p = Bun.spawnSync([process.execPath, join(root, "tools", "land.ts"), "--queue", head, prev], { cwd: root, env: iso.env, stdout: "pipe", stderr: "pipe" });
      expect(`exit ${p.exitCode}: ${p.stderr.toString()}`).toBe("exit 0: ");
      expect(p.stdout.toString()).toContain(`queued ${head.slice(0, 10)}`);
      expect(p.stdout.toString()).toContain(`queued ${prev.slice(0, 10)}`);
      expect(p.stdout.toString()).toContain("(2 waiting)");
      const lines = () => readFileSync(queue, "utf8").trim().split("\n");
      expect(lines()).toHaveLength(2);
      expect(lines().join("\n")).toContain(`"sha":"${head}"`);
      expect(lines().join("\n")).toContain(`"sha":"${prev}"`);

      const bad = Bun.spawnSync([process.execPath, join(root, "tools", "land.ts"), "--queue", head, "not-a-commit"], { cwd: root, env: iso.env, stdout: "pipe", stderr: "pipe" });
      expect(bad.exitCode).toBe(1);
      expect(bad.stderr.toString()).toContain("not-a-commit is not a commit");
      expect(lines()).toHaveLength(2); // nothing enqueued when any SHA is invalid

      const bare = Bun.spawnSync([process.execPath, join(root, "tools", "land.ts"), "--queue"], { cwd: root, env: iso.env, stdout: "pipe", stderr: "pipe" });
      expect(bare.exitCode).toBe(2);
      expect(lines()).toHaveLength(2);
    } finally {
      releaseLock(lock);
      iso.cleanup();
    }
  }, 60_000);
});
